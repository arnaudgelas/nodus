//! The typed builder (D-27, T-090's engine-side half): a chain of methods over an existing,
//! **immutable/published** [`Snapshot`] that compiles straight down to calls into
//! `nodus-core`'s `relation`/`hyper_relation`/`traversal`/`columns` modules, recording a
//! [`PlanOp`] per step. No joins, no aggregation beyond [`Query::count`], no text language --
//! see [`crate`]'s doc comment for the full scope statement.
//!
//! ## Type-state, and why this pass uses it instead of runtime-only validation
//!
//! A variable is either **set-valued** (a `HashSet<VertexId>`, per §2 of the design doc) or a
//! **row set** (post-[`Query::gather`], a `Vec<Row>`) -- never both, and the row-set-only
//! operators (`project`, `limit`) make no sense before a `gather`, exactly the kind of
//! nonsensical plan task item 3 asks to make hard to build. Two marker types,
//! [`VertexSet`] and [`RowSet`], are threaded through `Query<'s, State>` purely as
//! `PhantomData` -- they carry no data and are never constructed outside this module -- so
//! that `.gather()`/`.count()` are inherent methods on `Query<'s, VertexSet>` and
//! `.project()`/`.limit()` are inherent methods on `Query<'s, RowSet>`. A caller cannot
//! spell `query.project(...)` before `query.gather(...)` at all: it is a compile error, not a
//! `QueryError` variant. This was cheap here (two markers, no generic proliferation) because
//! v0's operator set has exactly two "shapes" of intermediate result -- the type-state
//! approach a full relational/row-oriented v1 planner would need (D-28's two-executor
//! bridges) is a different, larger problem this module does not attempt.
//!
//! What *is* still a runtime [`QueryError`] rather than a type error: naming a relation,
//! hyper-relation, role, or column that doesn't exist in this particular [`Snapshot`] --
//! catching that at compile time would require the builder to be generic over the snapshot's
//! schema, which no part of this codebase has (T-032's catalog is out of scope, per
//! `columns.rs`'s own doc comment). That is judged the right line: *shape* mistakes (calling
//! a row-set method on a vertex set) are compile errors; *name* mistakes are a clear,
//! immediate `Err`, not a panic and not a silently empty result.

use std::collections::HashSet;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};

use nodus_core::columns::Value;
use nodus_core::id::VertexId;
use nodus_core::snapshot::Snapshot;
use nodus_core::traversal::{self, Direction, MaxHops, StructuralExpand};

use crate::comembership;
use crate::error::{QueryError, Result};
use crate::frontier::{self, Expander, Scratch};
use crate::gather;
use crate::ir::{ComembershipForm, PlanOp, Predicate};

/// **The T-026/T-027/T-029/T-031 read-path switch.**
///
/// `true` (the default) runs `.expand`/`.reach`/`.gather`/`.label_scan`/`.filter_mask`
/// through the slot-indexed frontier ([`crate::frontier`]), the CSR view
/// ([`crate::topology`]) and the batched gather ([`crate::gather`]). `false` restores the
/// pre-existing path: `nodus_core::traversal`'s `HashSet<VertexId>` frontier and the
/// row-at-a-time gather.
///
/// This exists so the oracle-differential tests are a *real* comparison of two live code
/// paths over the same snapshot rather than a re-implementation of the old one, and so a
/// regression can be bisected against the slow path in the field. It is process-global and
/// deliberately coarse: the two paths are required to agree, so which one runs is never
/// semantically observable (see [`crate::frontier`]'s module doc for the one difference, an
/// error *wrapper*, that is).
static FAST_READ_PATH: AtomicBool = AtomicBool::new(true);

/// Enable (default) or disable the fast read path. Returns the previous setting.
pub fn set_fast_read_path(enabled: bool) -> bool {
    FAST_READ_PATH.swap(enabled, Ordering::Relaxed)
}

/// Whether the fast read path is currently enabled.
pub fn fast_read_path() -> bool {
    FAST_READ_PATH.load(Ordering::Relaxed)
}

/// Marker: the query's current result is a vertex set.
#[derive(Debug)]
pub struct VertexSet(());
/// Marker: the query's current result is a row batch (post-[`Query::gather`]).
#[derive(Debug)]
pub struct RowSet(());

/// One gathered row (T-026): the vertex it came from, plus one `(column name, value)` pair
/// per column named in `.gather`/surviving `.project`, in that order. `value` is `None` for a
/// column with no entry at this vertex's slot (never written, or explicitly null) --
/// `Column::get`'s own convention, carried through unchanged.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// The vertex this row was gathered for.
    pub vertex: VertexId,
    /// `(column name, value)` pairs, in gather/project order.
    pub values: Vec<(String, Option<Value>)>,
}

impl Row {
    /// The value of `column` in this row, or `None` if the column has no entry *or* was not
    /// gathered/survived a project (both read as "nothing here" -- use
    /// [`Row::has_column`] to distinguish "not gathered" from "gathered as null" if that
    /// matters).
    pub fn get(&self, column: &str) -> Option<&Value> {
        self.values.iter().find(|(name, _)| name == column).and_then(|(_, v)| v.as_ref())
    }

    /// Whether this row has a `(column, _)` entry at all (regardless of whether the value
    /// itself is null).
    pub fn has_column(&self, column: &str) -> bool {
        self.values.iter().any(|(name, _)| name == column)
    }
}

/// A relation or identified-relation, looked up by name in the snapshot, as a trait object
/// usable by [`traversal::expand_frontier`]/[`traversal::reach`]. Small private helper so
/// `.expand`/`.reach` share one lookup path.
fn lookup_expandable<'s>(snapshot: &'s Snapshot, name: &str) -> Result<&'s dyn StructuralExpand> {
    if let Some(r) = snapshot.structural(name) {
        return Ok(r as &dyn StructuralExpand);
    }
    if let Some(r) = snapshot.identified(name) {
        return Ok(r as &dyn StructuralExpand);
    }
    Err(QueryError::UnknownRelation(name.to_string()))
}

/// The query builder. `'s` ties every borrowed piece of state (the snapshot, and hence every
/// `PublishedStructuralRelation`/`PublishedHyperRelation`/`Column` reference it hands back
/// through `neighbours_out`/`incident`/`get`) to one immutable [`Snapshot`] -- exactly the "no
/// pending/delta/threshold shape" boundary this task operates under: there is no mutation
/// path here at all, only reads through the snapshot's already-published, read-only matrices.
pub struct Query<'s, State> {
    snapshot: &'s Snapshot,
    vertices: HashSet<VertexId>,
    plan: Vec<PlanOp>,
    rows: Vec<Row>,
    /// The columns currently present on `rows` -- only meaningful once in the [`RowSet`]
    /// state (empty before [`Query::gather`]); tracked explicitly (rather than re-derived
    /// from `plan`'s `Gather`/`Project` history each time) so `.project` can validate against
    /// what the row set *actually carries right now*, correctly rejecting a column a prior
    /// `.project` already dropped even though an earlier `.gather` once fetched it.
    columns: Vec<String>,
    _state: PhantomData<State>,
}

impl<State> std::fmt::Debug for Query<'_, State> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Query")
            .field("vertices", &self.vertices)
            .field("plan", &self.plan)
            .field("rows", &self.rows)
            .field("columns", &self.columns)
            .finish()
    }
}

impl<'s> Query<'s, VertexSet> {
    /// Source operator: label scan (D-09, generalised to any property column -- see the
    /// module doc comment on why `nodus-core` has no separate label vector yet). Every
    /// vertex whose `column` entry (by raw slot index, translated back to a `VertexId` via
    /// [`nodus_core::id::SlotAllocator::id_from_index`]) matches `predicate`.
    pub fn label_scan(snapshot: &'s Snapshot, column: &str, predicate: Predicate) -> Result<Self> {
        let col = snapshot.column(column).ok_or_else(|| QueryError::UnknownColumn(column.to_string()))?;
        let verts = snapshot.vertex_allocator();
        let mut vertices = HashSet::new();
        if fast_read_path() {
            // T-031: the predicate is compiled once, then one typed comparison per entry.
            for idx in gather::label_scan_slots(col, &predicate) {
                vertices.insert(verts.id_from_index(idx));
            }
        } else {
            for (idx, value) in col.iter_entries() {
                if predicate.matches(Some(&value)) {
                    vertices.insert(verts.id_from_index(idx));
                }
            }
        }
        Ok(Query {
            snapshot,
            vertices,
            plan: vec![PlanOp::LabelScan { column: column.to_string(), predicate }],
            rows: Vec::new(),
            columns: Vec::new(),
            _state: PhantomData,
        })
    }

    /// Source: an explicit, caller-supplied vertex set -- e.g. "Alice" and "Bob" in the
    /// role-intersection golden query, which start from known ids rather than a scan.
    pub fn from_vertices(snapshot: &'s Snapshot, ids: impl IntoIterator<Item = VertexId>) -> Result<Self> {
        let verts = snapshot.vertex_allocator();
        let mut vertices = HashSet::new();
        for id in ids {
            verts.resolve(id)?;
            vertices.insert(id);
        }
        let count = vertices.len();
        Ok(Query {
            snapshot,
            vertices,
            plan: vec![PlanOp::FromVertices { count }],
            rows: Vec::new(),
            columns: Vec::new(),
            _state: PhantomData,
        })
    }

    /// Set expand: one hop over `relation` (a structural or identified relation, looked up by
    /// name) in `dir`.
    pub fn expand(mut self, relation: &str, dir: Direction) -> Result<Self> {
        if fast_read_path() {
            let verts = self.snapshot.vertex_allocator();
            let exp = Expander::lookup(self.snapshot, relation, dir)?;
            let src = frontier::slots_of(verts, self.vertices.iter().copied())?;
            let mut scratch = Scratch::new();
            let out = frontier::expand_slots(std::slice::from_ref(&exp), verts, &src, &mut scratch)?;
            self.vertices = frontier::ids_of(verts, &out).into_iter().collect();
        } else {
            let rel = lookup_expandable(self.snapshot, relation)?;
            self.vertices = traversal::expand_frontier(rel, self.snapshot.vertex_allocator(), &self.vertices, dir)?;
        }
        self.plan.push(PlanOp::Expand { relation: relation.to_string(), dir });
        Ok(self)
    }

    /// `Reach(current, relations, min, max)`, D-29''.
    pub fn reach(mut self, relations: &[&str], min: usize, max: MaxHops, dir: Direction) -> Result<Self> {
        if fast_read_path() {
            let verts = self.snapshot.vertex_allocator();
            let mut exps = Vec::with_capacity(relations.len());
            for &name in relations {
                exps.push(Expander::lookup(self.snapshot, name, dir)?);
            }
            let src = frontier::slots_of(verts, self.vertices.iter().copied())?;
            let mut scratch = Scratch::new();
            let out = frontier::reach_slots(&exps, verts, &src, min, max, &mut scratch)?;
            self.vertices = frontier::ids_of(verts, &out).into_iter().collect();
        } else {
            let mut refs: Vec<&dyn StructuralExpand> = Vec::with_capacity(relations.len());
            for &name in relations {
                refs.push(lookup_expandable(self.snapshot, name)?);
            }
            let sources: Vec<VertexId> = self.vertices.iter().copied().collect();
            self.vertices = traversal::reach(&refs, self.snapshot.vertex_allocator(), &sources, min, max, dir)?;
        }
        self.plan.push(PlanOp::Reach {
            relations: relations.iter().map(|s| s.to_string()).collect(),
            min,
            max,
            dir,
        });
        Ok(self)
    }

    /// Hyper-expand: `mxv(H_{T,to}, vxm(v, H_{T,from}))` for every `v` in the current set,
    /// unioned (the same per-frontier-union generalisation `traversal.rs` uses for `Reach`).
    pub fn hyper_expand(mut self, hyper: &str, from_role: &str, to_role: &str) -> Result<Self> {
        self.vertices = comembership::hyper_expand_set(self.snapshot, hyper, from_role, to_role, &self.vertices)?;
        self.plan.push(PlanOp::HyperExpand {
            hyper: hyper.to_string(),
            from_role: from_role.to_string(),
            to_role: to_role.to_string(),
        });
        Ok(self)
    }

    /// Co-membership, D-13'': vertices that co-occur with a member of the current set in a
    /// hyperedge of type `hyper`, one playing `role_a`, the other `role_b`. `form` selects
    /// the frontier (always allowed) or guarded-matrix form.
    pub fn comembership(mut self, hyper: &str, role_a: &str, role_b: &str, form: ComembershipForm) -> Result<Self> {
        self.vertices = match form {
            ComembershipForm::Frontier => {
                comembership::hyper_expand_set(self.snapshot, hyper, role_a, role_b, &self.vertices)?
            }
            ComembershipForm::Matrix { budget } => {
                comembership::comembership_matrix_set(self.snapshot, hyper, role_a, role_b, &self.vertices, budget)?
            }
        };
        self.plan.push(PlanOp::Comembership {
            hyper: hyper.to_string(),
            role_a: role_a.to_string(),
            role_b: role_b.to_string(),
            form,
        });
        Ok(self)
    }

    /// Mask filter: keep only vertices whose `column` entry matches `predicate`.
    pub fn filter_mask(mut self, column: &str, predicate: Predicate) -> Result<Self> {
        let col = self.snapshot.column(column).ok_or_else(|| QueryError::UnknownColumn(column.to_string()))?;
        let verts = self.snapshot.vertex_allocator();
        if fast_read_path() {
            // T-031: one compiled comparison per row instead of a `Predicate::matches`
            // dispatch inside the `retain` closure.
            let compiled = gather::CompiledPredicate::compile(&predicate);
            self.vertices.retain(|&v| {
                let slot = match verts.resolve(v) {
                    Ok(s) => s,
                    Err(_) => return false,
                };
                compiled.matches(col.get(slot).as_ref())
            });
        } else {
            self.vertices.retain(|&v| {
                let slot = match verts.resolve(v) {
                    Ok(s) => s,
                    Err(_) => return false,
                };
                predicate.matches(col.get(slot).as_ref())
            });
        }
        self.plan.push(PlanOp::FilterMask { column: column.to_string(), predicate });
        Ok(self)
    }

    /// Set intersection (`eWiseMult`'s `LOR_LAND`) with `other`'s current vertex set.
    pub fn intersect(mut self, other: &Query<'s, VertexSet>) -> Self {
        self.vertices = self.vertices.intersection(&other.vertices).copied().collect();
        self.plan.push(PlanOp::Intersect { other: other.plan.clone() });
        self
    }

    /// Set union (`eWiseAdd`'s `LOR`) with `other`'s current vertex set.
    pub fn union(mut self, other: &Query<'s, VertexSet>) -> Self {
        self.vertices = self.vertices.union(&other.vertices).copied().collect();
        self.plan.push(PlanOp::Union { other: other.plan.clone() });
        self
    }

    /// The current vertex set, for inspection/testing (oracle-differential comparisons
    /// against direct primitive calls).
    pub fn vertices(&self) -> &HashSet<VertexId> {
        &self.vertices
    }

    /// The plan so far.
    pub fn plan(&self) -> &[PlanOp] {
        &self.plan
    }

    /// Terminal: ids -> column gathers -> typed rows (T-026). Rows are ordered by ascending
    /// vertex slot index for determinism (a `HashSet` has none of its own).
    pub fn gather(self, columns: &[&str]) -> Result<Query<'s, RowSet>> {
        let verts = self.snapshot.vertex_allocator();
        let rows = if fast_read_path() {
            // T-026: slots -> ids by shift -> one batched pass per column -> typed rows.
            let slots = frontier::slots_of(verts, self.vertices.iter().copied())?;
            gather::gather_batch(self.snapshot, &slots, columns)?.into_rows()
        } else {
            let mut cols = Vec::with_capacity(columns.len());
            for &name in columns {
                let col = self.snapshot.column(name).ok_or_else(|| QueryError::UnknownColumn(name.to_string()))?;
                cols.push((name, col));
            }
            let mut ordered: Vec<VertexId> = self.vertices.iter().copied().collect();
            ordered.sort_by_key(|&v| verts.resolve(v).map(|s| s.index()).unwrap_or(u64::MAX));

            let mut rows = Vec::with_capacity(ordered.len());
            for v in ordered {
                let slot = verts.resolve(v)?;
                let values = cols.iter().map(|(name, col)| ((*name).to_string(), col.get(slot))).collect();
                rows.push(Row { vertex: v, values });
            }
            rows
        };

        let mut plan = self.plan;
        let column_names: Vec<String> = columns.iter().map(|s| s.to_string()).collect();
        plan.push(PlanOp::Gather { columns: column_names.clone() });
        Ok(Query {
            snapshot: self.snapshot,
            vertices: self.vertices,
            plan,
            rows,
            columns: column_names,
            _state: PhantomData,
        })
    }

    /// Terminal: the cardinality of the current vertex set.
    pub fn count(self) -> usize {
        self.vertices.len()
    }
}

impl<'s> Query<'s, RowSet> {
    /// Terminal-preserving: keep only the named columns of an already-gathered row set.
    /// `QueryError::UngatheredColumn` if a requested name wasn't among the columns
    /// [`Query::gather`] fetched.
    pub fn project(mut self, columns: &[&str]) -> Result<Self> {
        for &name in columns {
            if !self.columns.iter().any(|c| c == name) {
                return Err(QueryError::UngatheredColumn(name.to_string()));
            }
        }
        for row in &mut self.rows {
            row.values.retain(|(name, _)| columns.contains(&name.as_str()));
        }
        self.columns.retain(|c| columns.contains(&c.as_str()));
        self.plan.push(PlanOp::Project { columns: columns.iter().map(|s| s.to_string()).collect() });
        Ok(self)
    }

    /// Terminal-preserving: keep only the first `n` rows.
    pub fn limit(mut self, n: usize) -> Self {
        self.rows.truncate(n);
        self.plan.push(PlanOp::Limit { n });
        self
    }

    /// The gathered/projected/limited rows.
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The columns this row set currently carries, in gather/project order -- e.g. so
    /// [`crate::join::hash_join`] can validate a requested key column was actually gathered
    /// before building the join, the same check [`Query::project`] already does.
    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    /// The plan so far.
    pub fn plan(&self) -> &[PlanOp] {
        &self.plan
    }

    /// Terminal: the number of rows.
    pub fn count(self) -> usize {
        self.rows.len()
    }

    /// D-28's `Collect` bridge (rows → set): the surviving rows' `vertex` field becomes a
    /// vertex-set frontier again, so an algebraic (set-valued) operator chain can continue
    /// after a row-valued filter/project/join step. This is the reverse of the implicit
    /// bridge `.gather()` already performs (set → rows, D-28's `Bind`) -- unlike `Bind`,
    /// `Collect` had no equivalent at all in D-27; it is new with this pass. Infallible:
    /// every row already carries a `vertex` field resolved against this same snapshot, so
    /// there is nothing left to look up or that can fail.
    pub fn collect(self) -> Query<'s, VertexSet> {
        let vertices: HashSet<VertexId> = self.rows.iter().map(|r| r.vertex).collect();
        let mut plan = self.plan;
        plan.push(PlanOp::Collect);
        Query { snapshot: self.snapshot, vertices, plan, rows: Vec::new(), columns: Vec::new(), _state: PhantomData }
    }
}
