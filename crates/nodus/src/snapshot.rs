//! [`Snapshot`]: the immutable read handle, plus [`CsrView`], the level-merged CSR export.

use std::sync::Arc;

use nodus_core::level::{merge_levels, Level, LevelInput};
use nodus_core::relation::EdgeIdRaw;
use nodus_core::snapshot::Snapshot as CoreSnapshot;
use nodus_core::{EdgeId, Value, VertexId, MAX_GEN};

use crate::database::{label_column, RelationKind, LABEL_COLUMN_PREFIX};
use crate::error::{Error, Result};
use crate::query::{HyperEdgeQuery, Predicate, QueryResult, QuerySpec, Row, VertexQuery};

/// An immutable, point-in-time view of the whole database. Cheap to clone (`Arc`); safe to
/// share across threads; never changes after it is taken, however many commits follow.
#[derive(Clone)]
pub struct Snapshot {
    core: Arc<CoreSnapshot>,
}

impl std::fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.core.fmt(f)
    }
}

impl Snapshot {
    pub(crate) fn from_arc(core: Arc<CoreSnapshot>) -> Self {
        Snapshot { core }
    }

    pub(crate) fn core(&self) -> &Arc<CoreSnapshot> {
        &self.core
    }

    /// Number of commits that produced this snapshot (0 for an empty database).
    pub fn epoch(&self) -> u64 {
        self.core.epoch()
    }

    // --- schema -------------------------------------------------------------------------

    /// Which kind of relation `name` is, if declared.
    pub fn relation_kind(&self, name: &str) -> Option<RelationKind> {
        if self.core.structural(name).is_some() {
            Some(RelationKind::Structural)
        } else if self.core.identified(name).is_some() {
            Some(RelationKind::Identified)
        } else if self.core.hyper(name).is_some() {
            Some(RelationKind::Hyper)
        } else {
            None
        }
    }

    /// Every declared binary relation (structural and identified), sorted by name.
    pub fn relations(&self) -> Vec<(String, RelationKind)> {
        let mut out: Vec<(String, RelationKind)> = self
            .core
            .structural_iter()
            .map(|(n, _)| (n.to_string(), RelationKind::Structural))
            .chain(self.core.identified_iter().map(|(n, _)| (n.to_string(), RelationKind::Identified)))
            .collect();
        out.sort();
        out
    }

    /// Every declared hyper-relation type, sorted by name.
    pub fn hyper_relations(&self) -> Vec<String> {
        let mut out: Vec<String> = self.core.hyper_iter().map(|(n, _)| n.to_string()).collect();
        out.sort();
        out
    }

    /// The roles of hyper-relation `hyper`, in declaration order.
    pub fn roles(&self, hyper: &str) -> Result<Vec<String>> {
        let rel = self.core.hyper(hyper).ok_or_else(|| Error::UnknownName(hyper.to_string()))?;
        Ok(rel.roles().map(str::to_string).collect())
    }

    /// Every property column (label-backing columns excluded), sorted by name.
    pub fn columns(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .core
            .column_iter()
            .map(|(n, _)| n.to_string())
            .filter(|n| !n.starts_with(LABEL_COLUMN_PREFIX))
            .collect();
        out.sort();
        out
    }

    /// Every label ever set on some vertex, sorted.
    pub fn labels(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .core
            .column_iter()
            .filter_map(|(n, _)| n.strip_prefix(LABEL_COLUMN_PREFIX).map(str::to_string))
            .collect();
        out.sort();
        out
    }

    // --- vertices -----------------------------------------------------------------------

    /// Whether `v` is a live vertex in this snapshot. Besides the generation check every
    /// other method performs, this also rejects an id whose slot is on the free list -- the
    /// one way to hold such an id is from an aborted transaction that reused a freed slot
    /// (O(free-list length); the free list is only long after many deletions).
    pub fn contains_vertex(&self, v: VertexId) -> bool {
        is_live(self.core.vertex_allocator(), v)
    }

    /// Number of live vertices.
    pub fn vertex_count(&self) -> usize {
        self.vertices().len()
    }

    /// Every live vertex, in slot order. O(slots ever allocated).
    pub fn vertices(&self) -> Vec<VertexId> {
        let alloc = self.core.vertex_allocator();
        let mut free = vec![false; alloc.slot_count()];
        for &f in alloc.free_list() {
            free[f as usize] = true;
        }
        alloc
            .gens()
            .iter()
            .enumerate()
            .filter(|&(i, &g)| !free[i] && g < MAX_GEN)
            .map(|(i, _)| alloc.id_from_index(i as u64))
            .collect()
    }

    /// The row/column index `v` occupies in every matrix of this snapshot (its slot).
    pub fn slot_of(&self, v: VertexId) -> Result<u64> {
        Ok(self.core.vertex_allocator().resolve(v)?.index())
    }

    /// The live vertex at slot `index`, if any.
    pub fn vertex_at_slot(&self, index: u64) -> Option<VertexId> {
        let alloc = self.core.vertex_allocator();
        if index as usize >= alloc.slot_count() || alloc.free_list().contains(&index) {
            return None;
        }
        Some(alloc.id_from_index(index))
    }

    /// The column index a hyperedge occupies in every incidence matrix (its slot).
    pub fn hyperedge_slot_of(&self, e: EdgeId) -> Result<u64> {
        Ok(self.core.edge_allocator().resolve(e)?.index())
    }

    /// The live hyperedge at slot `index`, if any. The inverse of
    /// [`Snapshot::hyperedge_slot_of`]; `EdgeId`s are shared by identified edges and
    /// hyperedges (D-12), so a returned id is only a hyperedge if the slot came from a
    /// hyper-relation's incidence.
    pub fn hyperedge_at_slot(&self, index: u64) -> Option<EdgeId> {
        let alloc = self.core.edge_allocator();
        if index as usize >= alloc.slot_count() || alloc.free_list().contains(&index) {
            return None;
        }
        Some(alloc.id_from_index(index))
    }

    // --- labels and properties ----------------------------------------------------------

    /// Whether `v` carries `label`.
    pub fn has_label(&self, v: VertexId, label: &str) -> Result<bool> {
        let slot = self.core.vertex_allocator().resolve(v)?;
        Ok(self
            .core
            .column(&label_column(label))
            .and_then(|c| c.get(slot))
            .is_some_and(|val| val == Value::Bool(true)))
    }

    /// The labels of `v`, sorted.
    pub fn labels_of(&self, v: VertexId) -> Result<Vec<String>> {
        let slot = self.core.vertex_allocator().resolve(v)?;
        let mut out: Vec<String> = self
            .core
            .column_iter()
            .filter_map(|(n, c)| {
                let label = n.strip_prefix(LABEL_COLUMN_PREFIX)?;
                (c.get(slot) == Some(Value::Bool(true))).then(|| label.to_string())
            })
            .collect();
        out.sort();
        Ok(out)
    }

    /// The value of `column` at `v`, or `None` if unset.
    pub fn get_property(&self, v: VertexId, column: &str) -> Result<Option<Value>> {
        let slot = self.core.vertex_allocator().resolve(v)?;
        let col = self.core.column(column).ok_or_else(|| Error::UnknownName(column.to_string()))?;
        Ok(col.get(slot))
    }

    // --- binary relations ---------------------------------------------------------------

    /// Vertices `v` has an outgoing edge to in `relation` (structural or identified).
    pub fn neighbours_out(&self, relation: &str, v: VertexId) -> Result<Vec<VertexId>> {
        let verts = self.core.vertex_allocator();
        match self.relation_kind(relation) {
            Some(RelationKind::Structural) => Ok(self.core.structural(relation).expect("kind").neighbours_out(verts, v)?),
            Some(RelationKind::Identified) => Ok(self.core.identified(relation).expect("kind").neighbours_out(verts, v)?),
            Some(RelationKind::Hyper) => Err(Error::WrongRelationKind { name: relation.into(), expected: "binary" }),
            None => Err(Error::UnknownName(relation.to_string())),
        }
    }

    /// Vertices with an edge into `v` in `relation`.
    pub fn neighbours_in(&self, relation: &str, v: VertexId) -> Result<Vec<VertexId>> {
        let verts = self.core.vertex_allocator();
        match self.relation_kind(relation) {
            Some(RelationKind::Structural) => Ok(self.core.structural(relation).expect("kind").neighbours_in(verts, v)?),
            Some(RelationKind::Identified) => Ok(self.core.identified(relation).expect("kind").neighbours_in(verts, v)?),
            Some(RelationKind::Hyper) => Err(Error::WrongRelationKind { name: relation.into(), expected: "binary" }),
            None => Err(Error::UnknownName(relation.to_string())),
        }
    }

    /// Out-degree of `v` in `relation`.
    pub fn degree_out(&self, relation: &str, v: VertexId) -> Result<u64> {
        let verts = self.core.vertex_allocator();
        match self.relation_kind(relation) {
            Some(RelationKind::Structural) => Ok(self.core.structural(relation).expect("kind").degree_out(verts, v)?),
            Some(RelationKind::Identified) => Ok(self.core.identified(relation).expect("kind").degree_out(verts, v)?),
            Some(RelationKind::Hyper) => Err(Error::WrongRelationKind { name: relation.into(), expected: "binary" }),
            None => Err(Error::UnknownName(relation.to_string())),
        }
    }

    /// In-degree of `v` in `relation`.
    pub fn degree_in(&self, relation: &str, v: VertexId) -> Result<u64> {
        let verts = self.core.vertex_allocator();
        match self.relation_kind(relation) {
            Some(RelationKind::Structural) => Ok(self.core.structural(relation).expect("kind").degree_in(verts, v)?),
            Some(RelationKind::Identified) => Ok(self.core.identified(relation).expect("kind").degree_in(verts, v)?),
            Some(RelationKind::Hyper) => Err(Error::WrongRelationKind { name: relation.into(), expected: "binary" }),
            None => Err(Error::UnknownName(relation.to_string())),
        }
    }

    /// Whether `s -> t` exists in `relation`.
    pub fn has_edge(&self, relation: &str, s: VertexId, t: VertexId) -> Result<bool> {
        let verts = self.core.vertex_allocator();
        match self.relation_kind(relation) {
            Some(RelationKind::Structural) => Ok(self.core.structural(relation).expect("kind").has_edge(verts, s, t)?),
            Some(RelationKind::Identified) => Ok(self.core.identified(relation).expect("kind").has_edge(verts, s, t)?),
            Some(RelationKind::Hyper) => Err(Error::WrongRelationKind { name: relation.into(), expected: "binary" }),
            None => Err(Error::UnknownName(relation.to_string())),
        }
    }

    /// Every identified edge `s -> t` in `relation` (parallel edges included).
    pub fn edges_between(&self, relation: &str, s: VertexId, t: VertexId) -> Result<Vec<EdgeId>> {
        let verts = self.core.vertex_allocator();
        match self.relation_kind(relation) {
            Some(RelationKind::Identified) => Ok(self.core.identified(relation).expect("kind").edges_between(verts, s, t)?),
            Some(_) => Err(Error::WrongRelationKind { name: relation.into(), expected: "identified" }),
            None => Err(Error::UnknownName(relation.to_string())),
        }
    }

    // --- hyper-relations ----------------------------------------------------------------

    /// Hyperedges of type `hyper` in which `v` plays `role`.
    pub fn incident(&self, hyper: &str, v: VertexId, role: &str) -> Result<Vec<EdgeId>> {
        let rel = self.core.hyper(hyper).ok_or_else(|| Error::UnknownName(hyper.to_string()))?;
        rel.incident(self.core.vertex_allocator(), self.core.edge_allocator(), v, role)
            .map_err(|e| Error::from(e).with_hyper(hyper))
    }

    /// Vertices playing `role` in hyperedge `e` of type `hyper`.
    pub fn members(&self, hyper: &str, e: EdgeId, role: &str) -> Result<Vec<VertexId>> {
        let rel = self.core.hyper(hyper).ok_or_else(|| Error::UnknownName(hyper.to_string()))?;
        rel.members(self.core.vertex_allocator(), self.core.edge_allocator(), e, role)
            .map_err(|e| Error::from(e).with_hyper(hyper))
    }

    /// Whether `v` plays `role` in hyperedge `e` of type `hyper`.
    pub fn is_member(&self, hyper: &str, e: EdgeId, role: &str, v: VertexId) -> Result<bool> {
        let rel = self.core.hyper(hyper).ok_or_else(|| Error::UnknownName(hyper.to_string()))?;
        rel.is_member(self.core.vertex_allocator(), self.core.edge_allocator(), e, role, v)
            .map_err(|e| Error::from(e).with_hyper(hyper))
    }

    // --- queries ------------------------------------------------------------------------

    /// Start a query from explicit vertices (D-27 builder).
    pub fn from_vertices(&self, ids: impl IntoIterator<Item = VertexId>) -> Result<VertexQuery<'_>> {
        VertexQuery::from_vertices(&self.core, ids)
    }

    /// Start a query from every vertex whose `column` matches `predicate` (label scan).
    pub fn label_scan(&self, column: &str, predicate: Predicate) -> Result<VertexQuery<'_>> {
        VertexQuery::label_scan(&self.core, column, predicate)
    }

    /// Start a query from every vertex carrying `label`.
    pub fn with_label(&self, label: &str) -> Result<VertexQuery<'_>> {
        self.label_scan(&label_column(label), Predicate::Eq(Value::Bool(true)))
    }

    /// Start a hyperedge-valued query: hyperedges of type `hyper` where `v` plays `role`
    /// (D-27 §5 role intersection).
    pub fn hyperedges_where(&self, hyper: &str, role: &str, v: VertexId) -> Result<HyperEdgeQuery<'_>> {
        HyperEdgeQuery::from_role(&self.core, hyper, role, v)
    }

    /// Execute an owned [`QuerySpec`] (the form the Python builder produces) against this
    /// snapshot. Replays the spec through the same typed builder [`Snapshot::from_vertices`]
    /// returns, so the recorded plan is the engine's own IR.
    pub fn execute(&self, spec: &QuerySpec) -> Result<QueryResult> {
        crate::query::execute(&self.core, spec)
    }

    /// `Reach(sources, relations, min, max)` (D-29''): every vertex reachable by a walk of
    /// length in `min..=max` over the structural union of `relations`, deduplicated.
    pub fn reach(
        &self,
        relations: &[&str],
        sources: impl IntoIterator<Item = VertexId>,
        min: usize,
        max: crate::query::MaxHops,
        dir: crate::query::Direction,
    ) -> Result<Vec<VertexId>> {
        Ok(self.from_vertices(sources)?.reach(relations, min, max, dir)?.vertices())
    }

    /// Gather: the named `columns` for each of `ids`, one [`Row`] per live vertex, in slot
    /// order.
    pub fn gather(&self, ids: impl IntoIterator<Item = VertexId>, columns: &[&str]) -> Result<Vec<Row>> {
        Ok(self.from_vertices(ids)?.gather(columns)?.rows().to_vec())
    }

    // --- CSR export ---------------------------------------------------------------------

    /// The adjacency matrix of a binary relation as CSR (rows/columns are vertex slots).
    /// Zero-copy when the relation holds a single tombstone-free level (always the case under
    /// [`nodus_core::CompactionPolicy::EveryCommit`]); otherwise the levels are merged once
    /// into fresh arrays. See [`CsrView`].
    pub fn csr(&self, relation: &str) -> Result<CsrView> {
        match self.relation_kind(relation) {
            Some(RelationKind::Structural) => {
                let rel = self.core.structural(relation).expect("kind");
                Ok(CsrView::from_levels(Arc::clone(&self.core), rel.levels(), rel.capacity(), rel.capacity()))
            }
            Some(RelationKind::Identified) => {
                let rel = self.core.identified(relation).expect("kind");
                Ok(CsrView::from_identified_levels(Arc::clone(&self.core), rel.levels(), rel.capacity()))
            }
            Some(RelationKind::Hyper) => Err(Error::WrongRelationKind { name: relation.into(), expected: "binary" }),
            None => Err(Error::UnknownName(relation.to_string())),
        }
    }

    /// The incidence matrix `H_{hyper,role}` as CSR: rows are vertex slots, columns are
    /// hyperedge slots. Same zero-copy rule as [`Snapshot::csr`].
    pub fn incidence_csr(&self, hyper: &str, role: &str) -> Result<CsrView> {
        let rel = self.core.hyper(hyper).ok_or_else(|| Error::UnknownName(hyper.to_string()))?;
        let levels = rel
            .role_levels(role)
            .ok_or_else(|| Error::UnknownRole { hyper: hyper.to_string(), role: role.to_string() })?;
        Ok(CsrView::from_levels(
            Arc::clone(&self.core),
            levels,
            rel.vertex_capacity(),
            rel.edge_capacity(),
        ))
    }
}

/// See [`Snapshot::contains_vertex`].
pub(crate) fn is_live<K>(alloc: &nodus_core::SlotAllocator<K>, id: nodus_core::Id<K>) -> bool {
    match alloc.resolve(id) {
        Ok(slot) => !alloc.free_list().contains(&slot.index()),
        Err(_) => false,
    }
}

enum CsrBacking {
    /// One tombstone-free `bool` level: `Ap`/`Ai` are read straight out of the published
    /// arena (64-bit, `GxB_SPARSE`, as every commit-produced level is built).
    Level(Arc<Level<bool>>),
    /// Same, for an identified relation's `EdgeIdRaw` level. `Ax` (the representative edge
    /// ids) is copied into `values` because `EdgeIdRaw` is not `#[repr(transparent)]`.
    IdentifiedLevel(Arc<Level<EdgeIdRaw>>),
    /// Several levels (or tombstones present): merged once into fresh Rust arrays.
    Merged {
        ap: Vec<u64>,
        ai: Vec<u64>,
    },
}

/// A CSR view of one matrix of a [`Snapshot`]: `indptr` (`nrows + 1` entries), `indices`
/// (`nnz` entries, sorted within each row), both `u64`. For an identified relation
/// [`CsrView::values`] holds the representative `EdgeId` (raw) per entry.
///
/// **Zero-copy contract.** [`CsrView::is_zero_copy`] is `true` when `indptr`/`indices` are
/// the engine's own published arrays (the memory GraphBLAS reads through `GxB_IS_READONLY`,
/// D-33''), kept alive by the `Arc<Snapshot>` this view holds. It is `false` when the relation
/// had more than one level or any tombstone -- then a Rust merge-join (`merge_levels`) ran
/// once and the view owns the result. Under the default `EveryCommit` policy every relation
/// has exactly one tombstone-free level after every commit, so the view is always zero-copy;
/// under `SizeTiered` it depends on the level list at the time the snapshot was taken.
/// Either way the arrays are immutable for the life of the view.
pub struct CsrView {
    _snapshot: Arc<CoreSnapshot>,
    backing: CsrBacking,
    nrows: u64,
    ncols: u64,
    values: Option<Vec<u64>>,
    levels: usize,
}

impl std::fmt::Debug for CsrView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CsrView")
            .field("nrows", &self.nrows)
            .field("ncols", &self.ncols)
            .field("nnz", &self.nnz())
            .field("zero_copy", &self.is_zero_copy())
            .field("levels", &self.levels)
            .finish()
    }
}

impl CsrView {
    fn from_levels(snapshot: Arc<CoreSnapshot>, levels: &[Arc<Level<bool>>], nrows: u64, ncols: u64) -> Self {
        if levels.len() == 1 && levels[0].tombstones().is_none() && arena_is_plain_u64(&levels[0]) {
            let level = Arc::clone(&levels[0]);
            let (nrows, ncols) = (level.nrows(), level.ncols());
            return CsrView { _snapshot: snapshot, backing: CsrBacking::Level(level), nrows, ncols, values: None, levels: 1 };
        }
        let inputs: Vec<LevelInput<'_, bool>> = levels.iter().map(|l| LevelInput::from_level(l)).collect();
        let csr = merge_levels(&inputs, nrows, ncols, 0, false);
        CsrView {
            _snapshot: snapshot,
            backing: CsrBacking::Merged { ap: csr.adds_ap, ai: csr.adds_ai },
            nrows,
            ncols,
            values: None,
            levels: levels.len(),
        }
    }

    fn from_identified_levels(snapshot: Arc<CoreSnapshot>, levels: &[Arc<Level<EdgeIdRaw>>], capacity: u64) -> Self {
        if levels.len() == 1 && levels[0].tombstones().is_none() && arena_is_plain_u64(&levels[0]) {
            let level = Arc::clone(&levels[0]);
            let (nrows, ncols) = (level.nrows(), level.ncols());
            let values = level.adds().arena().ax().iter().map(|e| e.0).collect();
            return CsrView {
                _snapshot: snapshot,
                backing: CsrBacking::IdentifiedLevel(level),
                nrows,
                ncols,
                values: Some(values),
                levels: 1,
            };
        }
        let inputs: Vec<LevelInput<'_, EdgeIdRaw>> = levels.iter().map(|l| LevelInput::from_level(l)).collect();
        let csr = merge_levels(&inputs, capacity, capacity, 0, false);
        let values = csr.adds_ax.iter().map(|e| e.0).collect();
        CsrView {
            _snapshot: snapshot,
            backing: CsrBacking::Merged { ap: csr.adds_ap, ai: csr.adds_ai },
            nrows: capacity,
            ncols: capacity,
            values: Some(values),
            levels: levels.len(),
        }
    }

    /// Matrix shape `(nrows, ncols)`.
    pub fn shape(&self) -> (u64, u64) {
        (self.nrows, self.ncols)
    }

    /// Number of stored entries.
    pub fn nnz(&self) -> usize {
        self.indices().len()
    }

    /// How many levels the relation had; 1 whenever the view is zero-copy.
    pub fn level_count(&self) -> usize {
        self.levels
    }

    /// Whether `indptr`/`indices` alias the engine's published arrays (see the type docs).
    pub fn is_zero_copy(&self) -> bool {
        !matches!(self.backing, CsrBacking::Merged { .. })
    }

    /// Row pointers, `nrows + 1` entries.
    pub fn indptr(&self) -> &[u64] {
        match &self.backing {
            CsrBacking::Level(l) => l.adds().arena().ap().as_u64_slice().expect("checked 64-bit at construction"),
            CsrBacking::IdentifiedLevel(l) => l.adds().arena().ap().as_u64_slice().expect("checked 64-bit at construction"),
            CsrBacking::Merged { ap, .. } => ap,
        }
    }

    /// Column indices, `nnz` entries, sorted within each row.
    pub fn indices(&self) -> &[u64] {
        match &self.backing {
            CsrBacking::Level(l) => l.adds().arena().ai().as_u64_slice().expect("checked 64-bit at construction"),
            CsrBacking::IdentifiedLevel(l) => l.adds().arena().ai().as_u64_slice().expect("checked 64-bit at construction"),
            CsrBacking::Merged { ai, .. } => ai,
        }
    }

    /// Per-entry values: the raw representative `EdgeId` for an identified relation, `None`
    /// for boolean (structural / incidence) matrices, whose entries are all `true`.
    pub fn values(&self) -> Option<&[u64]> {
        self.values.as_deref()
    }

    /// Heap addresses of `indptr` and `indices`, for zero-copy verification by a caller
    /// that wraps them in a foreign array type (the Python binding's test compares these with
    /// NumPy's `__array_interface__['data']`).
    pub fn data_ptrs(&self) -> (usize, usize) {
        (self.indptr().as_ptr() as usize, self.indices().as_ptr() as usize)
    }
}

/// Whether a level's adds arena is `GxB_SPARSE` (no `Ah`) with 64-bit `Ap`/`Ai`, i.e. a plain
/// CSR whose arrays can be handed out as `&[u64]`. True of every level a commit builds
/// (`CsrArena::from_csr`); false only for a level adopted from a matrix GraphBLAS itself
/// chose 32-bit or hypersparse storage for, which no facade path produces.
fn arena_is_plain_u64<V: nodus_core::LevelValue>(level: &Level<V>) -> bool {
    let arena = level.adds().arena();
    arena.ah().is_none() && arena.ap().as_u64_slice().is_some() && arena.ai().as_u64_slice().is_some()
}
