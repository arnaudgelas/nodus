//! The D-27 query builder, re-exported through facade types.
//!
//! [`VertexQuery`]/[`RowQuery`]/[`HyperEdgeQuery`] wrap `nodus_algo`'s type-state builder
//! one-to-one (same method names, same semantics, same recorded [`PlanOp`] IR); the only
//! differences are that every error is a [`crate::Error`] and no signature names a
//! `nodus_core::snapshot::Snapshot` or a GraphBLAS type. [`QuerySpec`] is the *owned* form of
//! the same chain -- what a binding that cannot hold a borrow (Python) builds up and hands
//! to [`crate::Snapshot::execute`], which replays it through the typed builder so the plan
//! it reports is the engine's own.

use std::collections::HashSet;

use nodus_algo::query::{Query, RowSet, VertexSet};
use nodus_core::snapshot::Snapshot as CoreSnapshot;
use nodus_core::{EdgeId, VertexId};

use crate::error::Result;

pub use nodus_algo::ir::{ComembershipForm, PlanOp, Predicate, RoleOp};
pub use nodus_algo::plan::{BridgeKind, Executor, Plan, PlanStep, StepKind};
pub use nodus_algo::join::JoinKind;
pub use nodus_algo::query::Row;
pub use nodus_core::traversal::{Direction, MaxHops};

/// A set-valued query (a vertex set), borrowing the snapshot it runs against.
pub struct VertexQuery<'s> {
    inner: Query<'s, VertexSet>,
}

/// A row-valued query (after [`VertexQuery::gather`]).
pub struct RowQuery<'s> {
    inner: Query<'s, RowSet>,
}

impl std::fmt::Debug for VertexQuery<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.inner.fmt(f)
    }
}

impl std::fmt::Debug for RowQuery<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.inner.fmt(f)
    }
}

fn sorted(set: &HashSet<VertexId>) -> Vec<VertexId> {
    let mut v: Vec<VertexId> = set.iter().copied().collect();
    v.sort();
    v
}

impl<'s> VertexQuery<'s> {
    pub(crate) fn from_vertices(snapshot: &'s CoreSnapshot, ids: impl IntoIterator<Item = VertexId>) -> Result<Self> {
        Ok(VertexQuery { inner: Query::from_vertices(snapshot, ids)? })
    }

    pub(crate) fn label_scan(snapshot: &'s CoreSnapshot, column: &str, predicate: Predicate) -> Result<Self> {
        Ok(VertexQuery { inner: Query::label_scan(snapshot, column, predicate)? })
    }

    /// One hop over `relation` in `dir`.
    pub fn expand(self, relation: &str, dir: Direction) -> Result<Self> {
        Ok(VertexQuery { inner: self.inner.expand(relation, dir)? })
    }

    /// `Reach(current, relations, min, max)` (D-29'').
    pub fn reach(self, relations: &[&str], min: usize, max: MaxHops, dir: Direction) -> Result<Self> {
        Ok(VertexQuery { inner: self.inner.reach(relations, min, max, dir)? })
    }

    /// Hyper-expand: `from_role` members of the touched hyperedges -> their `to_role` members.
    pub fn hyper_expand(self, hyper: &str, from_role: &str, to_role: &str) -> Result<Self> {
        Ok(VertexQuery { inner: self.inner.hyper_expand(hyper, from_role, to_role)? })
    }

    /// Co-membership (D-13''), frontier or guarded matrix form.
    pub fn comembership(self, hyper: &str, role_a: &str, role_b: &str, form: ComembershipForm) -> Result<Self> {
        Ok(VertexQuery { inner: self.inner.comembership(hyper, role_a, role_b, form)? })
    }

    /// Keep only vertices whose `column` matches `predicate`.
    pub fn filter_mask(self, column: &str, predicate: Predicate) -> Result<Self> {
        Ok(VertexQuery { inner: self.inner.filter_mask(column, predicate)? })
    }

    /// Set intersection with `other`.
    pub fn intersect(self, other: &VertexQuery<'s>) -> Self {
        VertexQuery { inner: self.inner.intersect(&other.inner) }
    }

    /// Set union with `other`.
    pub fn union(self, other: &VertexQuery<'s>) -> Self {
        VertexQuery { inner: self.inner.union(&other.inner) }
    }

    /// The current vertex set, sorted.
    pub fn vertices(&self) -> Vec<VertexId> {
        sorted(self.inner.vertices())
    }

    /// The plan so far (the engine's IR).
    pub fn plan(&self) -> &[PlanOp] {
        self.inner.plan()
    }

    /// Ids -> column gathers -> rows (T-026).
    pub fn gather(self, columns: &[&str]) -> Result<RowQuery<'s>> {
        Ok(RowQuery { inner: self.inner.gather(columns)? })
    }

    /// The cardinality of the current vertex set.
    pub fn count(self) -> usize {
        self.inner.count()
    }
}

impl<'s> RowQuery<'s> {
    /// Keep only the named (already gathered) columns.
    pub fn project(self, columns: &[&str]) -> Result<Self> {
        Ok(RowQuery { inner: self.inner.project(columns)? })
    }

    /// Keep only the first `n` rows.
    pub fn limit(self, n: usize) -> Self {
        RowQuery { inner: self.inner.limit(n) }
    }

    /// The rows.
    pub fn rows(&self) -> &[Row] {
        self.inner.rows()
    }

    /// The columns the rows carry, in order.
    pub fn columns(&self) -> &[String] {
        self.inner.columns()
    }

    /// The plan so far.
    pub fn plan(&self) -> &[PlanOp] {
        self.inner.plan()
    }

    /// The number of rows.
    pub fn count(self) -> usize {
        self.inner.count()
    }

    /// Hash join with `right` on `self.left_key == right.right_key` (D-28). `kind` picks inner,
    /// left, right or full outer; an unmatched row of a preserved side is returned with a
    /// padded (`None`) other side. Builds the hash table from the smaller input. A null key
    /// never matches. [`crate::Error::UngatheredColumn`] if a key column was not gathered.
    pub fn join(&self, right: &RowQuery<'_>, left_key: &str, right_key: &str, kind: JoinKind) -> Result<JoinedRows> {
        let r = nodus_algo::join::hash_join_with(
            &self.inner,
            &right.inner,
            left_key,
            right_key,
            kind,
            nodus_algo::join::BuildSide::Auto,
        )?;
        Ok(JoinedRows {
            left_columns: r.left_columns().to_vec(),
            right_columns: r.right_columns().to_vec(),
            rows: r.rows().iter().map(|o| JoinedRow { left: o.left.clone(), right: o.right.clone() }).collect(),
        })
    }

    /// D-28 `Collect` bridge: the rows' vertices become a vertex set again.
    pub fn collect(self) -> VertexQuery<'s> {
        VertexQuery { inner: self.inner.collect() }
    }
}

/// One output row of [`RowQuery::join`]: `None` on a side means that side was padded (it is
/// an all-`None` row over that side's columns).
#[derive(Debug, Clone, PartialEq)]
pub struct JoinedRow {
    /// The left row, or `None` for an unmatched right row.
    pub left: Option<Row>,
    /// The right row, or `None` for an unmatched left row.
    pub right: Option<Row>,
}

/// The result of [`RowQuery::join`].
#[derive(Debug, Clone, PartialEq)]
pub struct JoinedRows {
    rows: Vec<JoinedRow>,
    left_columns: Vec<String>,
    right_columns: Vec<String>,
}

impl JoinedRows {
    /// The joined rows (order: left-driven for inner/left/full, with full's unmatched right
    /// rows appended; right-driven for right).
    pub fn rows(&self) -> &[JoinedRow] {
        &self.rows
    }

    /// The number of rows.
    pub fn count(&self) -> usize {
        self.rows.len()
    }

    /// The left input's columns (what a padded left row is all-`None` over).
    pub fn left_columns(&self) -> &[String] {
        &self.left_columns
    }

    /// The right input's columns.
    pub fn right_columns(&self) -> &[String] {
        &self.right_columns
    }
}

/// A hyperedge-valued query: role constraints on hyperedges of one type (D-27 §5).
pub struct HyperEdgeQuery<'s> {
    inner: nodus_algo::HyperEdgeQuery<'s>,
}

impl<'s> HyperEdgeQuery<'s> {
    pub(crate) fn from_role(snapshot: &'s CoreSnapshot, hyper: &str, role: &str, v: VertexId) -> Result<Self> {
        Ok(HyperEdgeQuery { inner: nodus_algo::HyperEdgeQuery::from_role(snapshot, hyper, role, v)? })
    }

    /// AND: keep hyperedges where, additionally, `v` plays `role`.
    pub fn and_role(self, role: &str, v: VertexId) -> Result<Self> {
        Ok(HyperEdgeQuery { inner: self.inner.and_role(role, v)? })
    }

    /// OR: also include hyperedges where `v` plays `role`.
    pub fn or_role(self, role: &str, v: VertexId) -> Result<Self> {
        Ok(HyperEdgeQuery { inner: self.inner.or_role(role, v)? })
    }

    /// The qualifying hyperedges, sorted.
    pub fn edges(&self) -> Vec<EdgeId> {
        let mut v: Vec<EdgeId> = self.inner.edges().iter().copied().collect();
        v.sort();
        v
    }

    /// The vertices playing `role` in any qualifying hyperedge, sorted.
    pub fn members(&self, role: &str) -> Result<Vec<VertexId>> {
        Ok(sorted(&self.inner.members(role)?))
    }

    /// The plan so far.
    pub fn plan(&self) -> &[RoleOp] {
        self.inner.plan()
    }

    /// Number of qualifying hyperedges.
    pub fn count(self) -> usize {
        self.inner.count()
    }
}

// --- owned form ---------------------------------------------------------------------------

/// Where an owned [`QuerySpec`] starts.
#[derive(Debug, Clone, PartialEq)]
pub enum QuerySource {
    /// Explicit vertices.
    Vertices(Vec<VertexId>),
    /// Every vertex whose `column` matches `predicate`.
    LabelScan {
        /// The column scanned.
        column: String,
        /// The predicate.
        predicate: Predicate,
    },
}

/// One step of an owned [`QuerySpec`]; each maps to exactly one builder method.
#[derive(Debug, Clone, PartialEq)]
pub enum QueryStep {
    /// [`VertexQuery::expand`].
    Expand {
        /// The relation.
        relation: String,
        /// The direction.
        dir: Direction,
    },
    /// [`VertexQuery::reach`].
    Reach {
        /// The relations.
        relations: Vec<String>,
        /// Minimum walk length.
        min: usize,
        /// Maximum walk length.
        max: MaxHops,
        /// The direction.
        dir: Direction,
    },
    /// [`VertexQuery::hyper_expand`].
    HyperExpand {
        /// The hyper-relation.
        hyper: String,
        /// The role the frontier plays.
        from_role: String,
        /// The role the result plays.
        to_role: String,
    },
    /// [`VertexQuery::comembership`].
    Comembership {
        /// The hyper-relation.
        hyper: String,
        /// The role the frontier plays.
        role_a: String,
        /// The role a co-member plays.
        role_b: String,
        /// Frontier or guarded matrix form.
        form: ComembershipForm,
    },
    /// [`VertexQuery::filter_mask`].
    FilterMask {
        /// The column.
        column: String,
        /// The predicate.
        predicate: Predicate,
    },
    /// [`VertexQuery::intersect`] with the result of `other`.
    Intersect {
        /// The other operand.
        other: Box<QuerySpec>,
    },
    /// [`VertexQuery::union`] with the result of `other`.
    Union {
        /// The other operand.
        other: Box<QuerySpec>,
    },
    /// [`VertexQuery::gather`].
    Gather {
        /// The columns.
        columns: Vec<String>,
    },
    /// [`RowQuery::project`].
    Project {
        /// The columns.
        columns: Vec<String>,
    },
    /// [`RowQuery::limit`].
    Limit {
        /// The row cap.
        n: usize,
    },
    /// [`RowQuery::collect`].
    Collect,
}

/// An owned query: a source plus steps. Built by bindings; run by [`crate::Snapshot::execute`].
#[derive(Debug, Clone, PartialEq)]
pub struct QuerySpec {
    /// Where the query starts.
    pub source: QuerySource,
    /// The steps, in order.
    pub steps: Vec<QueryStep>,
}

impl QuerySpec {
    /// A spec starting from explicit vertices.
    pub fn from_vertices(ids: Vec<VertexId>) -> Self {
        QuerySpec { source: QuerySource::Vertices(ids), steps: Vec::new() }
    }

    /// A spec starting from a label scan.
    pub fn label_scan(column: &str, predicate: Predicate) -> Self {
        QuerySpec { source: QuerySource::LabelScan { column: column.to_string(), predicate }, steps: Vec::new() }
    }

    /// Append a step.
    pub fn push(mut self, step: QueryStep) -> Self {
        self.steps.push(step);
        self
    }

    /// Whether the spec ends in the row-valued state (a `Gather` not followed by `Collect`).
    pub fn ends_in_rows(&self) -> bool {
        let mut rows = false;
        for s in &self.steps {
            match s {
                QueryStep::Gather { .. } => rows = true,
                QueryStep::Collect => rows = false,
                _ => {}
            }
        }
        rows
    }
}

/// An owned join of two row-valued [`QuerySpec`]s: what a binding builds for
/// [`RowQuery::join`]. Run by [`crate::Snapshot::execute_join`], which replays both operands
/// through the typed builder and then makes the very same `RowQuery::join` call.
#[derive(Debug, Clone, PartialEq)]
pub struct JoinSpec {
    /// The left operand (must end row-valued).
    pub left: QuerySpec,
    /// The right operand (must end row-valued).
    pub right: QuerySpec,
    /// The left key column.
    pub left_key: String,
    /// The right key column.
    pub right_key: String,
    /// Inner, left, right or full outer.
    pub kind: JoinKind,
}

/// The result of executing a [`QuerySpec`].
#[derive(Debug, Clone, PartialEq)]
pub struct QueryResult {
    /// The final vertex set (sorted) -- for a row-valued result, the rows' vertices.
    pub vertices: Vec<VertexId>,
    /// The rows, if the spec ended in the row-valued state.
    pub rows: Option<Vec<Row>>,
    /// The engine's recorded plan (identical to what the typed builder records).
    pub plan: Vec<PlanOp>,
}

impl QueryResult {
    /// `rows.len()` for a row-valued result, else `vertices.len()`.
    pub fn count(&self) -> usize {
        self.rows.as_ref().map_or(self.vertices.len(), Vec::len)
    }
}

enum State<'s> {
    V(VertexQuery<'s>),
    R(RowQuery<'s>),
}

fn source<'s>(snapshot: &'s CoreSnapshot, src: &QuerySource) -> Result<VertexQuery<'s>> {
    match src {
        QuerySource::Vertices(ids) => VertexQuery::from_vertices(snapshot, ids.iter().copied()),
        QuerySource::LabelScan { column, predicate } => VertexQuery::label_scan(snapshot, column, predicate.clone()),
    }
}

fn shape_error(step: &QueryStep, need: &str) -> crate::Error {
    crate::Error::UngatheredColumn(format!("{step:?} needs a {need} query at this point in the spec"))
}

fn run<'s>(snapshot: &'s CoreSnapshot, spec: &QuerySpec) -> Result<State<'s>> {
    let mut state = State::V(source(snapshot, &spec.source)?);
    for step in &spec.steps {
        state = match (state, step) {
            (State::V(q), QueryStep::Expand { relation, dir }) => State::V(q.expand(relation, *dir)?),
            (State::V(q), QueryStep::Reach { relations, min, max, dir }) => {
                let names: Vec<&str> = relations.iter().map(String::as_str).collect();
                State::V(q.reach(&names, *min, *max, *dir)?)
            }
            (State::V(q), QueryStep::HyperExpand { hyper, from_role, to_role }) => {
                State::V(q.hyper_expand(hyper, from_role, to_role)?)
            }
            (State::V(q), QueryStep::Comembership { hyper, role_a, role_b, form }) => {
                State::V(q.comembership(hyper, role_a, role_b, *form)?)
            }
            (State::V(q), QueryStep::FilterMask { column, predicate }) => {
                State::V(q.filter_mask(column, predicate.clone())?)
            }
            (State::V(q), QueryStep::Intersect { other }) => State::V(q.intersect(&run_to_vertices(snapshot, other)?)),
            (State::V(q), QueryStep::Union { other }) => State::V(q.union(&run_to_vertices(snapshot, other)?)),
            (State::V(q), QueryStep::Gather { columns }) => {
                let names: Vec<&str> = columns.iter().map(String::as_str).collect();
                State::R(q.gather(&names)?)
            }
            (State::R(q), QueryStep::Project { columns }) => {
                let names: Vec<&str> = columns.iter().map(String::as_str).collect();
                State::R(q.project(&names)?)
            }
            (State::R(q), QueryStep::Limit { n }) => State::R(q.limit(*n)),
            (State::R(q), QueryStep::Collect) => State::V(q.collect()),
            (State::V(_), s) => return Err(shape_error(s, "row-valued")),
            (State::R(_), s) => return Err(shape_error(s, "vertex-valued")),
        };
    }
    Ok(state)
}

/// A nested operand (`Intersect`/`Union`) must end vertex-valued; a row-valued one is
/// collected first, which the recorded plan shows.
fn run_to_vertices<'s>(snapshot: &'s CoreSnapshot, spec: &QuerySpec) -> Result<VertexQuery<'s>> {
    Ok(match run(snapshot, spec)? {
        State::V(q) => q,
        State::R(q) => q.collect(),
    })
}

pub(crate) fn execute(snapshot: &CoreSnapshot, spec: &QuerySpec) -> Result<QueryResult> {
    Ok(match run(snapshot, spec)? {
        State::V(q) => QueryResult { vertices: q.vertices(), rows: None, plan: q.plan().to_vec() },
        State::R(q) => {
            let mut vertices: Vec<VertexId> = q.rows().iter().map(|r| r.vertex).collect();
            vertices.sort();
            QueryResult { vertices, rows: Some(q.rows().to_vec()), plan: q.plan().to_vec() }
        }
    })
}

pub(crate) fn execute_join(snapshot: &CoreSnapshot, spec: &JoinSpec) -> Result<JoinedRows> {
    let operand = |s: &QuerySpec| match run(snapshot, s)? {
        State::R(q) => Ok(q),
        State::V(_) => Err(crate::Error::UngatheredColumn("a join operand must end row-valued (gather first)".into())),
    };
    let (l, r) = (operand(&spec.left)?, operand(&spec.right)?);
    l.join(&r, &spec.left_key, &spec.right_key, spec.kind)
}

/// Render a plan in D-28's executor-phase view (`Plan::build` + `pretty_print`).
pub fn explain(plan: &[PlanOp]) -> String {
    Plan::build(plan).pretty_print()
}
