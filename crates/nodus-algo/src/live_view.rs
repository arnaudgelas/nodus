//! T-072: the **live-induced view** -- an *owned*, compacted, dense-re-indexed BOOL copy of
//! one relation's live structure, built from a [`Snapshot`] and then independent of it
//! (`docs/design/04-query-and-operators.md` §8, `docs/design/06-concurrency-v1.md` §3/§5:
//! "open snapshot → extract live view → **drop the snapshot** → run the analytics on the
//! private copy → remap results").
//!
//! ## What a view is
//!
//! - **Binary relation** (structural or identified, by name): a square `n × n` BOOL matrix
//!   over the relation's **live vertex slots**, `n = |live slots|`, where live means "allocated
//!   and not on the allocator's free list" at the snapshot. Row/column `k` of the view is
//!   vertex slot [`LiveView::row_slot`]`(k)`, ascending in slot order. For an identified
//!   relation the view is the *structural* pattern -- one entry per `(s, t)` pair, parallel
//!   edges collapsed (the only matrix the levels store is the representative-edge one; there
//!   is no weight matrix yet, see [`crate::analytics`] on SSSP).
//! - **Hyper-relation** (by name, plus a non-empty list of roles): a `n × m` BOOL incidence
//!   matrix `H` -- rows are live vertex slots as above, columns are the **hyperedge slots that
//!   have at least one member in any of the listed roles**, ascending in slot order. Listing
//!   several roles unions their incidences (`H_{T,r1} ∨ H_{T,r2}`: "is a member in either
//!   role"), which is what co-membership across roles (D-13'') and s-components (T-071) want.
//!   Columns are induced from the incidence rather than from the edge allocator because the
//!   edge allocator is shared by every relation kind (D-12) and would make the view
//!   mostly-empty; a hyperedge that exists but has no member in the listed roles therefore
//!   has no column (its hyperdegree would be 0 and it belongs to no s-component anyway).
//!
//! ## How it is built (and what it does *not* touch)
//!
//! 1. The relation's level list is merged **in Rust** -- `level::levels_entries`, the same
//!    newest-wins merge-join the checkpoint writer and `role_matrix_owned` use (D-16'): no
//!    GraphBLAS call, no guard, O(Σ nnz + #levels · capacity). This is a *read* of immutable
//!    levels; nothing on the commit path is involved.
//! 2. Slots are re-indexed densely (two `Vec<u64>` maps, both directions) and entries whose
//!    row or column is not live are dropped (a cascade-deleted vertex's edges are already gone
//!    from the merged view; the filter is cheap and makes the invariant hold by construction).
//! 3. The owned `Matrix<bool>` is created and filled with **one `GrB_Matrix_build` + `wait`**
//!    -- under the database-wide guard's **shared `read()` lock**, obtained through
//!    [`Snapshot::guard`]. That lock is the T-034 rule (`docs/V0-SCAFFOLD-STATUS.md` §20): on
//!    this vendored OpenMP-less build a thread doing GraphBLAS work must not overlap another
//!    thread's container publish/dup lifecycle, which every commit runs under the same lock's
//!    `write()`. The lock is held for the build only.
//!
//! ## No pinning -- enforced by type, not by convention
//!
//! [`LiveView::structural`]/[`identified`](LiveView::identified)/[`hyper`](LiveView::hyper)
//! take `&Snapshot`, so a view **cannot** clone the caller's `Arc<Snapshot>`; and `LiveView`
//! holds no reference, no `Arc<Level>`, no `PublishedMatrix` -- only its own `Matrix<bool>`,
//! its slot maps, a `Context` (a zero-sized init token) and an `Arc<RwLock<()>>` clone of the
//! guard. The guard is created once per `Database` and lives as long as it does, so holding
//! it pins no level and no epoch (D-05 v1 slot retirement is what this protects). `LiveView`
//! is `'static` and `Send`; the tests assert `Arc::strong_count` of the source snapshot is
//! unchanged while a view built from it is alive.
//!
//! ## Why the view keeps the guard at all
//!
//! Every analytics kernel in [`crate::analytics`]/[`crate::hyper_analytics`] runs its GraphBLAS
//! work through [`LiveView::with_guard`], which takes the **shared** lock for one bounded
//! stretch (one BFS/CC/PageRank iteration, one `mxm`) and releases it. Readers of the
//! `Database` are never blocked by it (shared with shared); a concurrent commit's O(1)
//! container load waits for at most one such stretch. The alternative -- running the kernels
//! unguarded, as the existing matrix-form co-membership does after its `role_matrix_owned`
//! call -- is exactly the overlap §20 found to crash this build. Stated plainly: on this
//! build, long analytics do not pin the snapshot but do briefly and repeatedly exclude the
//! writer's publish step; with an OpenMP build and a per-`GxB_Context` thread budget (D-18)
//! that exclusion could be dropped, and `with_guard` is the one place to do it.

use std::sync::{Arc, RwLock};

use graphblas::{Context, Matrix};

use nodus_core::level;
use nodus_core::snapshot::Snapshot;

use crate::error::{QueryError, Result};

/// Sentinel in `SlotMap::dense_of_slot` for "this slot is not in the view".
const NONE: u64 = u64::MAX;

/// A dense re-indexing of a set of slots: `dense_of_slot[slot]` and `slot_of_dense[dense]`,
/// both plain `Vec<u64>`, ascending in slot order (so dense order is slot order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotMap {
    slot_of_dense: Vec<u64>,
    dense_of_slot: Vec<u64>,
}

impl SlotMap {
    /// From an ascending list of slots (`capacity` bounds the reverse map).
    fn from_sorted_slots(slots: Vec<u64>, capacity: u64) -> Self {
        debug_assert!(slots.windows(2).all(|w| w[0] < w[1]), "slots must be strictly ascending");
        let mut dense_of_slot = vec![NONE; capacity as usize];
        for (dense, &slot) in slots.iter().enumerate() {
            if let Some(cell) = dense_of_slot.get_mut(slot as usize) {
                *cell = dense as u64;
            }
        }
        SlotMap { slot_of_dense: slots, dense_of_slot }
    }

    /// The live vertex slots of `snapshot`: every slot the allocator ever handed out minus
    /// its free list, ascending.
    fn live_vertices(snapshot: &Snapshot) -> Self {
        let alloc = snapshot.vertex_allocator();
        let n = alloc.slot_count();
        let mut live = vec![true; n];
        for &f in alloc.free_list() {
            if let Some(cell) = live.get_mut(f as usize) {
                *cell = false;
            }
        }
        let slots: Vec<u64> = (0..n as u64).filter(|&s| live[s as usize]).collect();
        Self::from_sorted_slots(slots, n as u64)
    }

    /// Number of slots in the view.
    pub fn len(&self) -> usize {
        self.slot_of_dense.len()
    }

    /// `true` if the view has no slots.
    pub fn is_empty(&self) -> bool {
        self.slot_of_dense.is_empty()
    }

    /// The original slot at dense index `dense`. Panics if out of range.
    pub fn slot(&self, dense: u64) -> u64 {
        self.slot_of_dense[dense as usize]
    }

    /// The dense index of original `slot`, or `None` if the slot is not in the view.
    pub fn dense(&self, slot: u64) -> Option<u64> {
        match self.dense_of_slot.get(slot as usize) {
            Some(&d) if d != NONE => Some(d),
            _ => None,
        }
    }

    /// The slots in dense order (ascending).
    pub fn slots(&self) -> &[u64] {
        &self.slot_of_dense
    }
}

/// Which relation kind a [`LiveView`] was induced from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewKind {
    /// A `StructuralRelation` (BOOL adjacency).
    Structural,
    /// An `IdentifiedRelation`'s structural pattern (parallel edges collapsed).
    Identified,
    /// A `HyperRelation`'s incidence over the union of these roles.
    Hyper {
        /// The roles whose incidences were unioned, in the order given.
        roles: Vec<String>,
    },
}

/// The live-induced view -- see the module doc comment. Owns everything it holds.
pub struct LiveView {
    ctx: Context,
    guard: Arc<RwLock<()>>,
    matrix: Matrix<bool>,
    rows: SlotMap,
    cols: SlotMap,
    nnz: u64,
    relation: String,
    kind: ViewKind,
    /// The snapshot epoch the view was induced from (informational; nothing is pinned).
    epoch: u64,
}

impl std::fmt::Debug for LiveView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveView")
            .field("relation", &self.relation)
            .field("kind", &self.kind)
            .field("rows", &self.rows.len())
            .field("cols", &self.cols.len())
            .field("nnz", &self.nnz)
            .field("epoch", &self.epoch)
            .finish()
    }
}

impl LiveView {
    /// The view of structural relation `name`. `QueryError::UnknownRelation` if absent.
    pub fn structural(snapshot: &Snapshot, name: &str) -> Result<Self> {
        let rel = snapshot.structural(name).ok_or_else(|| QueryError::UnknownRelation(name.to_string()))?;
        let entries = rel.entries();
        Self::square(snapshot, name, ViewKind::Structural, entries)
    }

    /// The view of identified relation `name` (structural pattern, parallel edges collapsed).
    pub fn identified(snapshot: &Snapshot, name: &str) -> Result<Self> {
        let rel = snapshot.identified(name).ok_or_else(|| QueryError::UnknownRelation(name.to_string()))?;
        let cap = rel.capacity();
        let entries = level::levels_entries(rel.levels(), cap, cap);
        Self::square(snapshot, name, ViewKind::Identified, entries)
    }

    /// The view of whichever of structural/identified relation `name` exists (structural
    /// first). `QueryError::UnknownRelation` if neither does.
    pub fn relation(snapshot: &Snapshot, name: &str) -> Result<Self> {
        if snapshot.structural(name).is_some() {
            Self::structural(snapshot, name)
        } else {
            Self::identified(snapshot, name)
        }
    }

    /// The incidence view of hyper-relation `name` over the union of `roles` (at least one).
    /// `QueryError::UnknownHyperRelation`/`UnknownRole` on a bad name; an empty `roles` list
    /// is rejected as `UnknownRole { role: "" }`.
    pub fn hyper(snapshot: &Snapshot, name: &str, roles: &[&str]) -> Result<Self> {
        let hyper = snapshot.hyper(name).ok_or_else(|| QueryError::UnknownHyperRelation(name.to_string()))?;
        if roles.is_empty() {
            return Err(QueryError::UnknownRole { hyper: name.to_string(), role: String::new() });
        }
        let mut entries: Vec<(u64, u64)> = Vec::new();
        for role in roles {
            let role_entries = hyper
                .role_entries(role)
                .ok_or_else(|| QueryError::UnknownRole { hyper: name.to_string(), role: role.to_string() })?;
            entries.extend(role_entries);
        }
        entries.sort_unstable();
        entries.dedup();

        let rows = SlotMap::live_vertices(snapshot);
        // Columns: the hyperedge slots with at least one live member in the listed roles.
        let mut col_slots: Vec<u64> = entries
            .iter()
            .filter(|&&(v, _)| rows.dense(v).is_some())
            .map(|&(_, e)| e)
            .collect();
        col_slots.sort_unstable();
        col_slots.dedup();
        let col_capacity = col_slots.last().map_or(0, |&m| m + 1);
        let cols = SlotMap::from_sorted_slots(col_slots, col_capacity);

        let kind = ViewKind::Hyper { roles: roles.iter().map(|r| r.to_string()).collect() };
        Self::build(snapshot, name, kind, rows, cols, entries)
    }

    fn square(snapshot: &Snapshot, name: &str, kind: ViewKind, entries: Vec<(u64, u64)>) -> Result<Self> {
        let rows = SlotMap::live_vertices(snapshot);
        let cols = rows.clone();
        Self::build(snapshot, name, kind, rows, cols, entries)
    }

    /// Steps 2 and 3 of the module doc comment: re-index, then one guarded `build`.
    fn build(
        snapshot: &Snapshot,
        name: &str,
        kind: ViewKind,
        rows: SlotMap,
        cols: SlotMap,
        entries: Vec<(u64, u64)>,
    ) -> Result<Self> {
        let mut ri: Vec<u64> = Vec::with_capacity(entries.len());
        let mut ci: Vec<u64> = Vec::with_capacity(entries.len());
        for (r, c) in entries {
            if let (Some(dr), Some(dc)) = (rows.dense(r), cols.dense(c)) {
                ri.push(dr);
                ci.push(dc);
            }
        }
        let vals = vec![true; ri.len()];
        let ctx = Context::new();
        let guard = Arc::clone(snapshot.guard());
        let matrix = {
            let _read = guard.read().expect("database guard poisoned");
            let mut m = Matrix::<bool>::new(&ctx, rows.len() as u64, cols.len() as u64)?;
            if !ri.is_empty() {
                m.build(&ri, &ci, &vals)?;
            }
            m.wait()?;
            m
        };
        let nnz = ri.len() as u64;
        Ok(LiveView { ctx, guard, matrix, rows, cols, nnz, relation: name.to_string(), kind, epoch: snapshot.epoch() })
    }

    /// The owned matrix (`rows × cols`, BOOL, dense-indexed).
    pub fn matrix(&self) -> &Matrix<bool> {
        &self.matrix
    }

    /// The GraphBLAS context the view's kernels use.
    pub fn ctx(&self) -> &Context {
        &self.ctx
    }

    /// Row dimension (live vertices).
    pub fn n_rows(&self) -> u64 {
        self.rows.len() as u64
    }

    /// Column dimension (live vertices for a binary relation; incident hyperedges for a hyper
    /// view).
    pub fn n_cols(&self) -> u64 {
        self.cols.len() as u64
    }

    /// Number of stored entries.
    pub fn nnz(&self) -> u64 {
        self.nnz
    }

    /// `true` for a binary-relation view (rows and columns are the same slot map).
    pub fn is_square(&self) -> bool {
        !matches!(self.kind, ViewKind::Hyper { .. })
    }

    /// The row (vertex) slot map.
    pub fn rows(&self) -> &SlotMap {
        &self.rows
    }

    /// The column slot map (vertices, or hyperedges for a hyper view).
    pub fn cols(&self) -> &SlotMap {
        &self.cols
    }

    /// Original vertex slot of dense row `dense`.
    pub fn row_slot(&self, dense: u64) -> u64 {
        self.rows.slot(dense)
    }

    /// Original slot (vertex or hyperedge) of dense column `dense`.
    pub fn col_slot(&self, dense: u64) -> u64 {
        self.cols.slot(dense)
    }

    /// Dense row of vertex slot `slot`, if live.
    pub fn dense_row(&self, slot: u64) -> Option<u64> {
        self.rows.dense(slot)
    }

    /// Dense column of `slot`, if in the view.
    pub fn dense_col(&self, slot: u64) -> Option<u64> {
        self.cols.dense(slot)
    }

    /// The relation name the view was induced from.
    pub fn relation_name(&self) -> &str {
        &self.relation
    }

    /// Which relation kind the view was induced from.
    pub fn kind(&self) -> &ViewKind {
        &self.kind
    }

    /// The epoch of the snapshot the view was induced from (informational).
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Run `f` under the database-wide guard's **shared** lock (see the module doc comment,
    /// "Why the view keeps the guard at all"). Every GraphBLAS call a kernel makes goes
    /// through here, in bounded stretches.
    pub fn with_guard<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let _read = self.guard.read().expect("database guard poisoned");
        f()
    }
}
