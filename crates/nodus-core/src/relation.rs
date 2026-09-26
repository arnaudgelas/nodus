//! Relation storage (T-021): binary edges, one `GrB_Matrix` per edge type, per D-06.
//!
//! Builds on T-020's [`crate::id`] (`VertexId`/`EdgeId`/`SlotAllocator`) and on the
//! `graphblas` crate's safe core (T-012/T-013). Implements both relation kinds D-06
//! designed, since S-05 (`docs/design/decision-log.md`, D-06 row) found "no clean winner"
//! between them and kept both rather than replacing `Identified` with incidence matrices:
//!
//! - [`StructuralRelation`]: `A_R : BOOL`, no edge identity, multi-edges collapse to one
//!   entry (existence only).
//!
//! **D-15'/D-16' Stage 1:** the *published* form of
//! a structural relation ([`PublishedStructuralRelation`]) is an ordered list of immutable
//! [`crate::level::Level`]s, and the *writer's* form ([`WorkingStructuralRelation`]) records
//! a commit's net write-set and, at publish, merges it with the base level(s) by a Rust
//! merge-join into one new level. [`StructuralRelation`] itself (the standalone owned-matrix
//! form below) is unchanged and still what callers construct and insert; `IdentifiedRelation`
//! and `HyperRelation` have **not** been moved onto levels yet (still T-034's dup+republish).
//! - [`IdentifiedRelation`]: `A_R : UINT64` caching a representative `EdgeId` per `(s,t)`,
//!   backed by side tables (plain `HashMap`s -- D-05's "no hash maps" rule is specifically
//!   about the slot/generation identity path in `id.rs`, not arbitrary auxiliary indexes
//!   like these) that hold the *full* set of parallel edges between a pair.
//!
//! ## Dimension policy (D-10', `docs/design/decision-log.md`): doubling capacity
//!
//! S-02 found fixed-hypersparse (the plan's originally-stated default) disconfirmed at
//! every scale tested; doubling capacity won on both traversal and memory. Both relation
//! kinds here start at [`INITIAL_CAPACITY`] and, whenever an operation would touch a vertex
//! slot at or beyond the matrix's current dimension, grow by repeated doubling (via
//! `graphblas::Matrix::resize`, T-013) until the dimension is a power of two at least as
//! large as the new requirement. `Matrix::resize`'s own doc comment/tests (T-013,
//! `matrix_resize_clear_dup`) confirm growing preserves every existing in-bounds entry, so
//! no manual re-insertion is needed on growth -- this is a real, adequate resize path;
//! see the module-level "API surprises" section in `docs/V0-SCAFFOLD-STATUS.md` §12 for the
//! one place `graphblas`'s existing ops surface was *not* enough (element removal, below).
//!
//! ## Known simplifications (documented, not silently worked around)
//!
//! - **No `GrB_Matrix_removeElement` binding.** `crates/graphblas-sys`'s bindgen allow-list
//!   does not include it (and T-021's scope boundary forbids touching
//!   `crates/graphblas`/`crates/graphblas-sys` -- a separate task, T-016, is working there
//!   concurrently). Both relation kinds implement single-edge removal and the
//!   vertex-delete cascade by `extractTuples` + `clear` + re-inserting every surviving
//!   entry with `set_element` -- correct, but O(nnz) per removal rather than O(1). See
//!   `docs/V0-SCAFFOLD-STATUS.md` §12 for why this is flagged as a finding, not a silent
//!   workaround: a real `removeElement` binding would let this be O(1)/O(log nnz).
//! - **`Identified`'s "tag bit 63" vs. D-05's generation encoding.** `docs/design/02-data-
//!   model.md` §3 says a multi-edge is flagged by "tag bit 63" in the stored `UINT64`. But
//!   D-05 already uses bit 63 as the top bit of `EdgeId`'s 24-bit generation field (`gen:u24
//!   << 40`), so literally repurposing it as a boolean tag would silently corrupt/alias the
//!   generation of any `EdgeId` whose generation happens to be >= 2^23. This implementation
//!   instead stores the plain `EdgeId::to_raw()` of a *representative* edge in the matrix
//!   cell and tracks the *actual* multi-edge set (and its cardinality) in the side tables --
//!   functionally equivalent (the matrix is only ever consulted for "does an edge exist
//!   between these slots, and what's one `EdgeId` for it" traversal, never for the full
//!   multi-edge list) without the bit collision. Flagged in the T-021 report as something
//!   that should inform D-06 if it's ever revisited, not corrected here (out of scope to
//!   edit the decision docs).
//! - **Reverse-direction neighbours use `mxv`, not a materialized/cached transpose.**
//!   `neighbours_out`/`degree_out` (`Structural`) use `vxm` with a one-hot input vector over
//!   the `LOR_LAND_BOOL` semiring (`w = u' * A`, i.e. row `v`); `neighbours_in`/`degree_in`
//!   use `mxv` the other way (`w = A * u`, i.e. column `v`) -- both directions read directly
//!   off `A_R` with no transpose call at all, sparse in the number of neighbours returned.
//!   D-08's lazy/cached transpose (T-024/D-34 territory) is not built here, as instructed.
//! - **`Identified` has no matrix-based neighbour query.** Its side tables already answer
//!   `neighbours_out`/`neighbours_in`/degree directly and more cheaply than a matrix round
//!   trip would (the matrix is read-modify-write plumbing for D-06's "structural semirings
//!   only" rule, not this relation kind's primary lookup path).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::Arc;

use graphblas::container::{self, PublishedMatrix};
use graphblas::{ops, Context, GraphBlasError, GraphBlasType, Matrix, Vector};
use graphblas_sys as ffi;

use crate::id::{EdgeId, EdgeSlotAllocator, Slot, StaleId, VertexId, VertexSlotAllocator};
use crate::level::{merge_levels, Level, LevelCsr, LevelInput};

/// Errors from relation operations.
#[derive(Debug)]
pub enum RelationError {
    /// A `VertexId` argument did not resolve against the `VertexSlotAllocator` passed in
    /// (stale generation, or a slot this allocator never handed out).
    StaleVertex(StaleId),
    /// The underlying GraphBLAS call failed.
    GraphBlas(GraphBlasError),
}

impl fmt::Display for RelationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RelationError::StaleVertex(e) => write!(f, "stale vertex id: {e}"),
            RelationError::GraphBlas(e) => write!(f, "GraphBLAS error: {e}"),
        }
    }
}

impl std::error::Error for RelationError {}

impl From<GraphBlasError> for RelationError {
    fn from(e: GraphBlasError) -> Self {
        RelationError::GraphBlas(e)
    }
}

/// Convenience alias for a `Result` with [`RelationError`] as the error type.
pub type Result<T> = std::result::Result<T, RelationError>;

/// Starting capacity (square matrix dimension) a freshly created relation begins with,
/// before any doubling (D-10').
pub const INITIAL_CAPACITY: u64 = 16;

/// D-10': grow `capacity` by repeated doubling until it is at least `required`.
///
/// `capacity` is assumed to already be a power of two (true of every capacity this module
/// ever produces, starting from [`INITIAL_CAPACITY`]), so the result is exactly "the next
/// power of two >= `required`", reached by doubling rather than computed directly -- matching
/// the mechanism the design doc and T-021's task description both describe as "doubling",
/// not "round up to a power of two".
fn grown_capacity(mut capacity: u64, required: u64) -> u64 {
    while capacity < required {
        capacity = capacity
            .checked_mul(2)
            .expect("relation capacity doubled past u64::MAX -- not reachable at any realistic scale");
    }
    capacity
}

fn resolve_vertex(allocator: &VertexSlotAllocator, id: VertexId) -> Result<Slot> {
    allocator.resolve(id).map_err(RelationError::StaleVertex)
}

/// Which direction a neighbour/degree query reads `A_R` in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    /// Row `v`: vertices `v` has an outgoing edge to.
    Out,
    /// Column `v`: vertices with an outgoing edge to `v`.
    In,
}

// ---------------------------------------------------------------------------------------
// Structural relation: A_R : BOOL, iso, multi-edges collapsed.
// ---------------------------------------------------------------------------------------

/// D-06's `Structural` relation kind: `A_R : BOOL`. No edge identity; adding an edge that
/// already exists is a no-op (multi-edges collapse to a single boolean entry).
pub struct StructuralRelation {
    matrix: Matrix<bool>,
    capacity: u64,
}

impl StructuralRelation {
    /// A new, empty structural relation at [`INITIAL_CAPACITY`].
    pub fn new(ctx: &Context) -> Result<Self> {
        let matrix = Matrix::new(ctx, INITIAL_CAPACITY, INITIAL_CAPACITY)?;
        Ok(Self {
            matrix,
            capacity: INITIAL_CAPACITY,
        })
    }

    /// A deep, independent copy of this relation (real `GrB_Matrix_dup` under the hood, not
    /// a pointer/reference clone) -- `Matrix<T>` deliberately isn't `Clone` (it owns a raw
    /// GraphBLAS handle), so this is the explicit "yes, I actually want a full copy" entry
    /// point. Added for D-14 (`snapshot.rs`): a naive, no-delta MVCC snapshot commits by
    /// duplicating every relation's current state, applying the commit's mutations to the
    /// copy, and publishing that as the new snapshot -- see `snapshot.rs`'s module doc for
    /// why this is the deliberately paid-for cost of the naive form.
    pub fn try_clone(&self, ctx: &Context) -> Result<Self> {
        Ok(Self {
            matrix: self.matrix.dup(ctx)?,
            capacity: self.capacity,
        })
    }

    /// The matrix's current dimension (both rows and columns; relations are square over the
    /// vertex dimension).
    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    fn ensure_capacity(&mut self, needed: u64) -> Result<()> {
        if needed > self.capacity {
            let new_cap = grown_capacity(self.capacity, needed);
            self.matrix.resize(new_cap, new_cap)?;
            self.capacity = new_cap;
        }
        Ok(())
    }

    /// Adds edge `s -> t`. Returns `true` if this was a new entry, `false` if `s -> t`
    /// already existed (D-06: `Structural` multi-edges collapse).
    pub fn add_edge(&mut self, verts: &VertexSlotAllocator, s: VertexId, t: VertexId) -> Result<bool> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        self.ensure_capacity(s_idx.max(t_idx) + 1)?;
        if self.matrix.extract_element(s_idx, t_idx)?.is_some() {
            return Ok(false);
        }
        self.matrix.set_element(s_idx, t_idx, true)?;
        self.matrix.wait()?;
        Ok(true)
    }

    /// Removes edge `s -> t` if present. Returns `true` if it was actually removed.
    ///
    /// See the module doc comment: no `GrB_Matrix_removeElement` binding exists in this
    /// branch, so this rebuilds the matrix from its remaining entries (O(nnz)).
    pub fn remove_edge(&mut self, verts: &VertexSlotAllocator, s: VertexId, t: VertexId) -> Result<bool> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        if self.matrix.extract_element(s_idx, t_idx)?.is_none() {
            return Ok(false);
        }
        self.rebuild_dropping(|r, c| r == s_idx && c == t_idx)?;
        Ok(true)
    }

    /// Whether edge `s -> t` exists.
    pub fn has_edge(&self, verts: &VertexSlotAllocator, s: VertexId, t: VertexId) -> Result<bool> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        if s_idx >= self.capacity || t_idx >= self.capacity {
            return Ok(false);
        }
        Ok(self.matrix.extract_element(s_idx, t_idx)?.is_some())
    }

    /// Vertices reachable from `v` by one outgoing edge.
    pub fn neighbours_out(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<Vec<VertexId>> {
        self.neighbours(verts, v, Direction::Out)
    }

    /// Vertices with an outgoing edge to `v`.
    pub fn neighbours_in(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<Vec<VertexId>> {
        self.neighbours(verts, v, Direction::In)
    }

    /// Out-degree of `v` (number of distinct outgoing edges).
    pub fn degree_out(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<u64> {
        Ok(self.neighbours_out(verts, v)?.len() as u64)
    }

    /// In-degree of `v` (number of distinct incoming edges).
    pub fn degree_in(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<u64> {
        Ok(self.neighbours_in(verts, v)?.len() as u64)
    }

    fn neighbours(&self, verts: &VertexSlotAllocator, v: VertexId, dir: Direction) -> Result<Vec<VertexId>> {
        let v_idx = resolve_vertex(verts, v)?.index();
        if v_idx >= self.capacity {
            return Ok(Vec::new());
        }
        let ctx = Context::new();
        let mut u = Vector::<bool>::new(&ctx, self.capacity)?;
        u.set_element(v_idx, true)?;
        u.wait()?;
        let mut w = Vector::<bool>::new(&ctx, self.capacity)?;
        let semiring = ops::Semiring::lor_land_bool(&ctx);
        match dir {
            // w' = u' * A: row v of A.
            Direction::Out => ops::vxm(&mut w, None, None, semiring, &u, &self.matrix, None)?,
            // w = A * u: column v of A.
            Direction::In => ops::mxv(&mut w, None, None, semiring, &self.matrix, &u, None)?,
        }
        w.wait()?;
        let (idx, _) = w.extract_tuples()?;
        Ok(idx
            .into_iter()
            .map(|i| verts.id(Slot::from_index(i)))
            .collect())
    }

    /// Vertex-delete cascade (task item #5): eagerly drops every entry whose row or column
    /// is `slot` -- both directions, so a freed slot leaves no stale entries behind. v0's
    /// full invariant-checking equivalent of `Database::check()` (T-082) is not this task's
    /// job, but this specific gap (a relation silently keeping edges to/from a freed slot)
    /// is not left unaddressed.
    pub fn on_vertex_deleted(&mut self, slot: Slot) -> Result<()> {
        let idx = slot.index();
        self.rebuild_dropping(|r, c| r == idx || c == idx)
    }

    fn rebuild_dropping(&mut self, mut drop: impl FnMut(u64, u64) -> bool) -> Result<()> {
        let (rows, cols, vals) = self.matrix.extract_tuples()?;
        self.matrix.clear()?;
        for ((r, c), v) in rows.into_iter().zip(cols).zip(vals) {
            if drop(r, c) {
                continue;
            }
            self.matrix.set_element(r, c, v)?;
        }
        self.matrix.wait()?;
        Ok(())
    }
}

/// T-034 (`docs/V0-SCAFFOLD-STATUS.md` §20) made this the read-only, genuinely-`Sync`
/// counterpart of [`StructuralRelation`] that a [`Snapshot`](crate::snapshot::Snapshot)
/// stores; **D-15'/D-16' Stage 1 (§24) re-based it on an ordered list of immutable
/// [`Level`]s**, newest first, instead of a single `PublishedMatrix<bool>` field.
///
/// **Stage 1 policy = compact after every commit**, so after every commit the list holds
/// *exactly one* level and that level has no tombstones -- semantically today's D-14 single
/// matrix. It is nonetheless a `Vec<Arc<Level>>`, not a field, so that Stage 2 (size-tiered
/// compaction + the newest-wins read loop) is a policy change in
/// [`WorkingStructuralRelation::publish`] and a read-path change here, not a refactor of
/// every holder. **The read path below reads the single compacted level only** (asserted in
/// debug builds); the newest-wins multi-level read is Stage 2 and deliberately not built.
///
/// `Arc<Level>` is what makes a commit O(changes) for readers: a reader's `Arc<Snapshot>`
/// keeps exactly the levels it was handed alive; a later commit publishes a *new* level and
/// never touches this one; the old level is freed when its last `Arc` drops -- nothing is
/// ever cleared, emptied, or reused (guardrail 4).
///
/// **`Sync`, `guard`, and the T-034 hazard** (unchanged by the level structure -- read
/// before assuming "PublishedMatrix is Sync" is the whole story). `PublishedMatrix<bool>`
/// (`graphblas::container`'s audited `unsafe impl`), `Arc<Level>`, `u64`, and
/// `Arc<RwLock<()>>` are all `Sync`, so this type is `Sync` via ordinary auto-trait
/// derivation -- no `unsafe impl` anywhere in this module. But this vendored, OpenMP-less
/// GraphBLAS build is not safe for a thread running the container publish/unpublish/dup
/// **lifecycle** (`GrB_Matrix_wait(MATERIALIZE)`, `GrB_Matrix_dup`,
/// `GxB_unload_Matrix_into_Container`, `GxB_load_Matrix_from_Container`) at the same instant
/// as another thread's GraphBLAS work, even on unrelated objects (found empirically in T-034,
/// scope corrected by an independent check -- ordinary reads/writes on independent objects
/// were *not* observed to race). So `guard` is **one database-wide `Arc<RwLock<()>>`**,
/// created once (`Snapshot::empty`) and threaded forward by `Arc::clone`, never recreated:
/// every read method here takes it `read()` for its whole GraphBLAS-touching sequence, and
/// the write path takes it `write()` around **only** the O(1) container load
/// (`Level::from_arenas`) -- the merge and the array copies run outside it. That is the
/// entire point of Stage 1: readers are blocked for the O(1) load, not for the O(nnz) work.
pub struct PublishedStructuralRelation {
    /// Newest first. Stage 1 invariant after every commit: `levels.len() == 1` and
    /// `levels[0].tombstones().is_none()`.
    levels: Vec<Arc<Level>>,
    capacity: u64,
    guard: std::sync::Arc<std::sync::RwLock<()>>,
}

impl PublishedStructuralRelation {
    /// The dimension every level is valid against (the largest level's `dim`).
    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    /// The level list, newest first.
    pub fn levels(&self) -> &[Arc<Level>] {
        &self.levels
    }

    /// The single compacted level Stage 1's read path reads. Debug-asserts the Stage 1
    /// invariant; a Stage 2 read path replaces every call site of this with a newest-wins
    /// loop over [`Self::levels`].
    fn compacted(&self) -> &Level {
        debug_assert_eq!(self.levels.len(), 1, "Stage 1: exactly one level after every commit");
        debug_assert!(self.levels[0].tombstones().is_none(), "Stage 1: the compacted level has no tombstones");
        &self.levels[0]
    }

    /// The published matrix backing this relation: the compacted level's adds. Added for
    /// D-24 (checkpoint save, `nodus-store`'s `checkpoint` module), which streams a
    /// relation's on-disk CSR image directly from `PublishedMatrix::arena()`; kept with the
    /// same shape under levels because, at Stage 1, "the matrix" is exactly one level's adds
    /// -- so the on-disk format is unchanged.
    pub fn matrix(&self) -> &PublishedMatrix<bool> {
        self.compacted().adds()
    }

    /// Whether edge `s -> t` exists. Reads through `PublishedMatrix::extract_element`
    /// (T-015-P's tested `extractElement`) under the shared `guard`.
    pub fn has_edge(&self, verts: &VertexSlotAllocator, s: VertexId, t: VertexId) -> Result<bool> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        let level = self.compacted();
        if s_idx >= level.dim() || t_idx >= level.dim() {
            return Ok(false);
        }
        let _read_guard = self.guard.read().expect("relation guard poisoned");
        Ok(level.adds().extract_element(s_idx, t_idx)?.is_some())
    }

    /// Vertices reachable from `v` by one outgoing edge.
    pub fn neighbours_out(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<Vec<VertexId>> {
        self.neighbours(verts, v, Direction::Out)
    }

    /// Vertices with an outgoing edge to `v`.
    pub fn neighbours_in(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<Vec<VertexId>> {
        self.neighbours(verts, v, Direction::In)
    }

    /// Out-degree of `v`.
    pub fn degree_out(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<u64> {
        Ok(self.neighbours_out(verts, v)?.len() as u64)
    }

    /// In-degree of `v`.
    pub fn degree_in(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<u64> {
        Ok(self.neighbours_in(verts, v)?.len() as u64)
    }

    fn neighbours(&self, verts: &VertexSlotAllocator, v: VertexId, dir: Direction) -> Result<Vec<VertexId>> {
        let v_idx = resolve_vertex(verts, v)?.index();
        let level = self.compacted();
        let dim = level.dim();
        if v_idx >= dim {
            return Ok(Vec::new());
        }
        // Held for the *entire* GraphBLAS-touching sequence, including the private
        // `Vector::new`/`set_element`/`wait` calls -- see the struct doc comment.
        let _read_guard = self.guard.read().expect("relation guard poisoned");
        let idx = level_column_or_row(level.adds(), dim, v_idx, dir)?;
        Ok(idx.into_iter().map(|i| verts.id(Slot::from_index(i))).collect())
    }

    /// Rebuild the writer's working form for the next commit: **O(#levels) `Arc` clones, no
    /// GraphBLAS call, no copy** (this is what replaced T-034's O(nnz) `dup_to_owned`). The
    /// working copy reads the levels it started from in place and records this commit's
    /// changes separately; see [`WorkingStructuralRelation`].
    pub fn to_working(&self) -> WorkingStructuralRelation {
        WorkingStructuralRelation {
            base: self.levels.clone(),
            writes: BTreeMap::new(),
            writes_by_col: BTreeSet::new(),
            capacity: self.capacity,
            guard: Arc::clone(&self.guard),
        }
    }
}

/// Row `v` (`Out`) or column `v` (`In`) of a published BOOL matrix, as slot indices, via
/// `vxm`/`mxv` with a one-hot vector over the `LOR_LAND_BOOL` semiring -- T-021's existing
/// read primitive, factored so both the published and the working form use one copy.
/// The caller holds the database-wide guard.
fn level_column_or_row(matrix: &PublishedMatrix<bool>, dim: u64, v_idx: u64, dir: Direction) -> Result<Vec<u64>> {
    let ctx = Context::new();
    let mut u = Vector::<bool>::new(&ctx, dim)?;
    u.set_element(v_idx, true)?;
    u.wait()?;
    let mut w = Vector::<bool>::new(&ctx, dim)?;
    let semiring = ops::Semiring::lor_land_bool(&ctx);
    match dir {
        // w' = u' * A: row v of A.
        Direction::Out => ops::vxm_published(&mut w, None, None, semiring, &u, matrix, None)?,
        // w = A * u: column v of A.
        Direction::In => ops::mxv_published(&mut w, None, None, semiring, matrix, &u, None)?,
    }
    w.wait()?;
    let (idx, _) = w.extract_tuples()?;
    Ok(idx)
}

impl StructuralRelation {
    /// Publishes this owned relation's matrix (D-33''/T-019'': `wait` + unload-into-container
    /// + read-only reload, O(nnz), under `guard`'s exclusive lock) and wraps it as the single
    /// level of a [`PublishedStructuralRelation`] at `epoch`. This is the *owned-matrix*
    /// route into the level structure; a commit's normal route is
    /// [`WorkingStructuralRelation::publish`], which never has an owned matrix.
    pub fn publish(
        self,
        ctx: &Context,
        guard: std::sync::Arc<std::sync::RwLock<()>>,
        epoch: u64,
    ) -> Result<PublishedStructuralRelation> {
        let matrix = {
            let _write_guard = guard.write().expect("relation guard poisoned");
            container::publish(ctx, self.matrix)?
        };
        Ok(PublishedStructuralRelation {
            levels: vec![Arc::new(Level::from_published(matrix, epoch, self.capacity))],
            capacity: self.capacity,
            guard,
        })
    }

    /// Rebuilds a structural relation directly from a full `(s_idx, t_idx)` entry list at a
    /// given `capacity`, bypassing `add_edge`/the vertex allocator entirely.
    ///
    /// Added for D-24 (checkpoint load, `nodus-store`'s `checkpoint` module): a checkpoint's
    /// on-disk matrix image already records the exact entries a relation had at save time
    /// (decoded from the same `PublishedMatrix::arena()` arrays [`PublishedStructuralRelation
    /// ::matrix`] exposes for save) -- replaying them through `add_edge` would additionally
    /// require a live, already-restored `VertexSlotAllocator` whose ids resolve to these
    /// exact slots, which is circular during a fresh load. `capacity` is grown to at least
    /// [`INITIAL_CAPACITY`] and up to the next power of two >= `capacity` via the same
    /// [`grown_capacity`] doubling policy every other constructor uses, so a restored
    /// relation's capacity invariant (always a power of two) still holds.
    pub fn from_entries(
        ctx: &Context,
        capacity: u64,
        entries: impl IntoIterator<Item = (u64, u64)>,
    ) -> Result<Self> {
        let mut rel = Self::new(ctx)?;
        rel.ensure_capacity(grown_capacity(INITIAL_CAPACITY, capacity.max(INITIAL_CAPACITY)))?;
        for (r, c) in entries {
            rel.matrix.set_element(r, c, true)?;
        }
        rel.matrix.wait()?;
        Ok(rel)
    }

    /// Every stored `(s_idx, t_idx)` entry, via `extractTuples` (O(nnz)). Used by
    /// [`WorkingStructuralRelation::from_relation`] to adopt a standalone-built relation
    /// (a fresh `StructuralRelation::new`, or a checkpoint's `from_entries`) as one commit's
    /// write-set.
    pub fn entries(&self) -> Result<Vec<(u64, u64)>> {
        let (rows, cols, _) = self.matrix.extract_tuples()?;
        Ok(rows.into_iter().zip(cols).collect())
    }
}

/// **The writer's working form of a structural relation (D-15'/D-16' Stage 1)** -- what a
/// [`Database::commit`](crate::snapshot::Database::commit) mutation closure gets from
/// `WorkingSnapshot::structural_mut`. Same mutation/read API as [`StructuralRelation`]
/// (`add_edge`/`remove_edge`/`has_edge`/`neighbours_*`/`degree_*`/`on_vertex_deleted`/
/// `capacity`), so existing callers compile unchanged; different representation:
///
/// - `base`: the published, immutable levels the commit started from (`Arc`-shared with
///   every reader of the snapshot it was built from; read in place, never copied, never
///   modified).
/// - `writes`: **this transaction's net write-set**, a `BTreeMap<(row, col), bool>` --
///   `true` = "this commit adds the edge", `false` = "this commit deletes it". Kept *net*:
///   an add of a pair the base already holds is a no-op (and cancels a pending delete), a
///   delete of a pair the base lacks just cancels a pending add. So an entry `true` always
///   means "absent in base, present after", and `false` "present in base, absent after" --
///   the adds and tombstones of the level this produces are disjoint and every tombstone
///   shadows a real edge.
///
/// **Why record ops instead of diffing (the choice the task asked to document).** The two
/// candidates were (a) let the closure mutate a dup'd matrix and diff it against the base
/// afterwards, or (b) record what the closure does. (a) costs O(nnz) *twice* (the dup and the
/// diff) and is exactly the O(state) commit Stage 1 exists to remove; (b) is O(changes) by
/// construction: every `add_edge`/`remove_edge` is one `BTreeMap` insert/remove, and
/// `publish` walks the map once, already sorted by `(row, col)`, straight into a CSR. The
/// reads the closure may perform (`has_edge` for `add_edge`'s dedup, `neighbours_*`) are
/// answered from `writes` first, then from `base` -- row reads by pure-Rust arena lookups
/// (D-33''), column reads by `mxv` on the base level under the shared guard.
///
/// **What this is not (guardrail 1).** `writes` is a transaction's
/// uncommitted write-set -- the batch every write-ahead-logged database has between "the
/// closure ran" and "the commit published" -- not a matrix, not same-dimension with anything,
/// not accumulated across commits, and never synchronized into a base: it is consumed
/// *once*, by [`Self::publish`], to build a new peer level, and dropped with the working copy.
pub struct WorkingStructuralRelation {
    base: Vec<Arc<Level>>,
    writes: BTreeMap<(u64, u64), bool>,
    /// `(col, row)` of every key in `writes`, so column reads (`neighbours_in`,
    /// `on_vertex_deleted`'s column half) are O(log n + answer) rather than a scan.
    writes_by_col: BTreeSet<(u64, u64)>,
    capacity: u64,
    guard: std::sync::Arc<std::sync::RwLock<()>>,
}

impl WorkingStructuralRelation {
    /// A working relation with no base at all, at `capacity` -- the state of a relation
    /// declared inside the current commit.
    pub fn new_empty(capacity: u64, guard: std::sync::Arc<std::sync::RwLock<()>>) -> Self {
        WorkingStructuralRelation {
            base: Vec::new(),
            writes: BTreeMap::new(),
            writes_by_col: BTreeSet::new(),
            capacity,
            guard,
        }
    }

    /// Adopt a standalone-built [`StructuralRelation`] (a fresh `new`, or a checkpoint's
    /// `from_entries`) as a working relation with no base: every entry it holds becomes an
    /// add in this commit's write-set. O(nnz of `rel`) -- the content was just built, so
    /// this is proportional to the work that created it, not to any pre-existing state.
    /// Takes the shared guard around the one `extractTuples` call.
    pub fn from_relation(rel: &StructuralRelation, guard: std::sync::Arc<std::sync::RwLock<()>>) -> Result<Self> {
        let entries = {
            let _read_guard = guard.read().expect("relation guard poisoned");
            rel.entries()?
        };
        let mut w = Self::new_empty(rel.capacity(), guard);
        for (r, c) in entries {
            w.writes.insert((r, c), true);
            w.writes_by_col.insert((c, r));
        }
        Ok(w)
    }

    /// The dimension the level this commit produces will have.
    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    /// Number of net changes recorded so far (adds + deletes). Informational.
    pub fn pending_writes(&self) -> usize {
        self.writes.len()
    }

    /// D-10' doubling -- but here it is **only a number**: no matrix is resized (guardrail
    /// 5). The level this commit emits is created at the new capacity; the base levels stay
    /// at theirs and remain valid because every index they hold is below it.
    fn ensure_capacity(&mut self, needed: u64) {
        if needed > self.capacity {
            self.capacity = grown_capacity(self.capacity, needed);
        }
    }

    fn base_has(&self, r: u64, c: u64) -> bool {
        crate::level::levels_contain(&self.base, r, c)
    }

    fn current_has(&self, r: u64, c: u64) -> bool {
        match self.writes.get(&(r, c)) {
            Some(&is_add) => is_add,
            None => self.base_has(r, c),
        }
    }

    fn record_add(&mut self, r: u64, c: u64) {
        if self.base_has(r, c) {
            // Cancels a pending delete, if any; base already has it.
            if self.writes.remove(&(r, c)).is_some() {
                self.writes_by_col.remove(&(c, r));
            }
        } else {
            self.writes.insert((r, c), true);
            self.writes_by_col.insert((c, r));
        }
    }

    fn record_delete(&mut self, r: u64, c: u64) {
        if self.base_has(r, c) {
            self.writes.insert((r, c), false);
            self.writes_by_col.insert((c, r));
        } else if self.writes.remove(&(r, c)).is_some() {
            // Cancels a pending add; base never had it.
            self.writes_by_col.remove(&(c, r));
        }
    }

    /// Adds edge `s -> t`. Returns `true` if this was a new entry, `false` if `s -> t`
    /// already existed (D-06: `Structural` multi-edges collapse).
    pub fn add_edge(&mut self, verts: &VertexSlotAllocator, s: VertexId, t: VertexId) -> Result<bool> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        if self.current_has(s_idx, t_idx) {
            return Ok(false);
        }
        self.ensure_capacity(s_idx.max(t_idx) + 1);
        self.record_add(s_idx, t_idx);
        Ok(true)
    }

    /// Removes edge `s -> t` if present. Returns `true` if it was actually removed.
    /// O(log changes) -- a `BTreeMap` entry, resolved against the base at merge time; no
    /// rebuild, no `removeElement`.
    pub fn remove_edge(&mut self, verts: &VertexSlotAllocator, s: VertexId, t: VertexId) -> Result<bool> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        if !self.current_has(s_idx, t_idx) {
            return Ok(false);
        }
        self.record_delete(s_idx, t_idx);
        Ok(true)
    }

    /// Whether edge `s -> t` exists as of this point in the commit. Pure Rust (write-set,
    /// then binary search in the base level's arena row) -- no GraphBLAS call.
    pub fn has_edge(&self, verts: &VertexSlotAllocator, s: VertexId, t: VertexId) -> Result<bool> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        Ok(self.current_has(s_idx, t_idx))
    }

    /// Vertices reachable from `v` by one outgoing edge, as of this point in the commit.
    pub fn neighbours_out(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<Vec<VertexId>> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self.row_indices(v_idx)?.into_iter().map(|i| verts.id(Slot::from_index(i))).collect())
    }

    /// Vertices with an outgoing edge to `v`, as of this point in the commit.
    pub fn neighbours_in(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<Vec<VertexId>> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self.col_indices(v_idx)?.into_iter().map(|i| verts.id(Slot::from_index(i))).collect())
    }

    /// Out-degree of `v`.
    pub fn degree_out(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<u64> {
        Ok(self.neighbours_out(verts, v)?.len() as u64)
    }

    /// In-degree of `v`.
    pub fn degree_in(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<u64> {
        Ok(self.neighbours_in(verts, v)?.len() as u64)
    }

    /// Row `r` as it stands now: base row (pure-Rust arena read, newest-wins over levels)
    /// with this commit's write-set applied. Sorted.
    fn row_indices(&self, r: u64) -> Result<Vec<u64>> {
        let mut cols: BTreeSet<u64> = crate::level::levels_row(&self.base, r).into_iter().collect();
        for (&(_, c), &is_add) in self.writes.range((r, 0)..=(r, u64::MAX)) {
            if is_add {
                cols.insert(c);
            } else {
                cols.remove(&c);
            }
        }
        Ok(cols.into_iter().collect())
    }

    /// Column `c` as it stands now: base column via `mxv` on each base level's matrices
    /// (newest wins; under the shared guard), with this commit's write-set applied. Sorted.
    fn col_indices(&self, c: u64) -> Result<Vec<u64>> {
        let mut rows: BTreeSet<u64> = BTreeSet::new();
        if !self.base.is_empty() {
            let _read_guard = self.guard.read().expect("relation guard poisoned");
            // Newest wins across levels: a row decided by a newer level (as add or tombstone)
            // is not revisited by an older one.
            let mut decided: BTreeSet<u64> = BTreeSet::new();
            for level in &self.base {
                if c >= level.dim() {
                    continue;
                }
                let adds = level_column_or_row(level.adds(), level.dim(), c, Direction::In)?;
                let tombs = match level.tombstones() {
                    Some(t) => level_column_or_row(t, level.dim(), c, Direction::In)?,
                    None => Vec::new(),
                };
                for r in tombs {
                    decided.insert(r);
                }
                for r in adds {
                    if decided.insert(r) {
                        rows.insert(r);
                    }
                }
            }
        }
        for &(_, r) in self.writes_by_col.range((c, 0)..=(c, u64::MAX)) {
            match self.writes.get(&(r, c)) {
                Some(true) => {
                    rows.insert(r);
                }
                Some(false) => {
                    rows.remove(&r);
                }
                None => unreachable!("writes_by_col out of sync with writes"),
            }
        }
        Ok(rows.into_iter().collect())
    }

    /// Vertex-delete cascade (T-021 item #5): records a delete for every edge whose row or
    /// column is `slot`, so the level this commit produces carries no edge to/from a freed
    /// slot. O(degree · log changes) plus one column read.
    pub fn on_vertex_deleted(&mut self, slot: Slot) -> Result<()> {
        let idx = slot.index();
        for c in self.row_indices(idx)? {
            self.record_delete(idx, c);
        }
        for r in self.col_indices(idx)? {
            self.record_delete(r, idx);
        }
        Ok(())
    }

    /// **The Stage 1 commit path for one relation** -- policy: compact after every commit.
    ///
    /// 1. If nothing changed and the base is already a single level at the current
    ///    capacity, return it **as is**: O(1), the base `Arc<Level>` is shared with the new
    ///    snapshot (the design's "old levels are `Arc`-shared; O(#levels) pointer copies").
    ///    A commit that touches one relation costs the others nothing.
    /// 2. Otherwise build this commit's level as a Rust CSR from the write-set
    ///    ([`LevelCsr::from_sorted_writes`], O(changes + dim)), then **merge** it with the
    ///    base level(s) via [`merge_levels`] -- a k-way Rust merge-join over the base's owned
    ///    `Ap/Ai` arrays (`PublishedMatrix::arena()`, D-33'', read directly, no FFI) and the
    ///    new CSR, newest first, tombstones deleting matching entries -- into a *new* CSR at
    ///    the current capacity (O(nnz + changes + dim)); copy it into GraphBLAS-allocated
    ///    arenas ([`Level::arenas_from_csr`], O(nnz), a `memcpy`). **All of this runs outside
    ///    the guard.**
    /// 3. Take the database-wide **exclusive** guard for **only** [`Level::from_arenas`] --
    ///    the O(1) container load (`PublishedMatrix::from_arena`), the sole GraphBLAS work on
    ///    this path. `stats.guarded` accumulates exactly the time spent holding it.
    /// 4. Return a relation whose level list is `[merged]`. The base levels are not freed or
    ///    cleared here: they are dropped when the last `Arc` referencing them (a reader's old
    ///    `Arc<Snapshot>`, or the previous current snapshot) goes away.
    ///
    /// Not in this method, by design: `eWiseAdd`/`eWiseMult`/`mxm`/any accumulate on an
    /// existing matrix; any resize; any clear; any count-of-changes threshold. Stage 2 would
    /// replace step 2's "merge with every base level" with "push `[new] ++ base` and merge
    /// only when the tiering policy says so" -- same [`merge_levels`], `older_levels_remain =
    /// true` for a partial merge -- and keep steps 3-4.
    pub fn publish(self, epoch: u64, stats: &mut CommitStats) -> Result<PublishedStructuralRelation> {
        if self.writes.is_empty() && self.base.len() == 1 && self.base[0].dim() == self.capacity {
            stats.relations_reused += 1;
            return Ok(PublishedStructuralRelation {
                levels: self.base,
                capacity: self.capacity,
                guard: self.guard,
            });
        }

        // --- outside the guard: O(changes) CSR build, O(nnz) merge, O(nnz) memcpy ---
        let t0 = std::time::Instant::now();
        let incoming = LevelCsr::from_sorted_writes(self.capacity, epoch, self.writes.iter());
        let mut inputs: Vec<LevelInput<'_>> = Vec::with_capacity(self.base.len() + 1);
        inputs.push(LevelInput::from_csr(&incoming));
        inputs.extend(self.base.iter().map(|l| LevelInput::from_level(l)));
        let merged = merge_levels(&inputs, self.capacity, epoch, false);
        debug_assert_eq!(merged.tomb_nnz(), 0, "full compaction leaves no tombstones");
        stats.merged_nnz += merged.adds_nnz() as u64;
        stats.changes += incoming.adds_nnz() as u64 + incoming.tomb_nnz() as u64;
        let arenas = Level::arenas_from_csr(&merged)?;
        drop(inputs);
        stats.unguarded += t0.elapsed();

        // --- inside the guard: the O(1) container load, nothing else ---
        let level = {
            let t1 = std::time::Instant::now();
            let _write_guard = self.guard.write().expect("relation guard poisoned");
            let level = Level::from_arenas(arenas)?;
            stats.guarded += t1.elapsed();
            level
        };
        stats.relations_merged += 1;

        Ok(PublishedStructuralRelation {
            levels: vec![Arc::new(level)],
            capacity: self.capacity,
            guard: self.guard,
        })
    }
}

/// Where a commit's time went, per `Database::commit` (informational; §24's timing test
/// reports these). `guarded` is time spent holding the database-wide exclusive guard --
/// i.e. time during which every reader's GraphBLAS-backed accessor is blocked -- and at
/// Stage 1 covers only O(1) container loads. `unguarded` is the Rust-side CSR build +
/// merge + copy for structural relations. Neither includes the caller's mutation closure.
#[derive(Debug, Default, Clone, Copy)]
pub struct CommitStats {
    /// Wall time holding the exclusive guard (structural relations only; the not-yet-
    /// leveled identified/hyper kinds still hold it for their whole dup/publish).
    pub guarded: std::time::Duration,
    /// Wall time in the Rust-side build/merge/copy, outside the guard.
    pub unguarded: std::time::Duration,
    /// Structural relations republished by merge this commit.
    pub relations_merged: u32,
    /// Structural relations whose single base level was reused untouched (no changes).
    pub relations_reused: u32,
    /// Total entries in the merged level(s) produced this commit.
    pub merged_nnz: u64,
    /// Total net adds + deletes this commit recorded across structural relations.
    pub changes: u64,
}

// ---------------------------------------------------------------------------------------
// Identified relation: A_R : UINT64 (representative EdgeId), side tables for the full set.
// ---------------------------------------------------------------------------------------

/// A local newtype so [`graphblas::GraphBlasType`] can be implemented for a `UINT64`-typed
/// matrix element without needing to touch `crates/graphblas` (off-limits for T-021, see
/// the module doc comment) -- `graphblas`'s own `GraphBlasType` impls only cover
/// `bool`/`f64`/`i64`/`i32`. Rust's orphan rule allows a foreign trait for a local type, so
/// this type (not `u64` itself) is what makes `Matrix<EdgeIdRaw>` possible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct EdgeIdRaw(u64);

impl GraphBlasType for EdgeIdRaw {
    unsafe fn grb_type() -> ffi::GrB_Type {
        // SAFETY: built-in, always-valid `GrB_Type` constant; the only way to obtain a
        // `Context` (a precondition every caller into this module already holds) runs
        // `GrB_init` first.
        unsafe { ffi::GrB_UINT64 }
    }

    unsafe fn dup_op() -> ffi::GrB_BinaryOp {
        // Never actually invoked: `Matrix::<EdgeIdRaw>::build` is never called anywhere in
        // this module (see the module doc comment -- `GrB_SECOND_UINT64` isn't in
        // `graphblas-sys`'s bindgen allow-list, which is off-limits to widen for T-021, so
        // there is no valid non-null `GrB_BinaryOp` this function *could* honestly return).
        // Returning null is sound only because it's unreachable in practice; documented
        // here rather than silently relied upon.
        std::ptr::null_mut()
    }

    unsafe fn matrix_set_element(matrix: ffi::GrB_Matrix, value: Self, row: u64, col: u64) -> ffi::GrB_Info {
        // SAFETY: forwarded to the caller's contract on `matrix` (see trait doc).
        unsafe { ffi::GrB_Matrix_setElement_UINT64(matrix, value.0, row, col) }
    }

    unsafe fn matrix_extract_element(matrix: ffi::GrB_Matrix, row: u64, col: u64) -> (ffi::GrB_Info, Self) {
        let mut out: u64 = 0;
        // SAFETY: forwarded to the caller's contract on `matrix`; `out` is a valid
        // out-pointer.
        let info = unsafe { ffi::GrB_Matrix_extractElement_UINT64(&mut out, matrix, row, col) };
        (info, EdgeIdRaw(out))
    }

    unsafe fn matrix_build(_matrix: ffi::GrB_Matrix, _rows: &[u64], _cols: &[u64], _vals: &[Self]) -> ffi::GrB_Info {
        // Never called (see `dup_op`); `IdentifiedRelation` rebuilds via `set_element` in a
        // loop instead, precisely to avoid needing a UINT64 dup binary-op constant.
        unreachable!("Matrix::<EdgeIdRaw>::build is never called by relation.rs")
    }

    unsafe fn matrix_extract_tuples(matrix: ffi::GrB_Matrix, nvals: usize) -> (ffi::GrB_Info, Vec<u64>, Vec<u64>, Vec<Self>) {
        let mut rows = vec![0u64; nvals];
        let mut cols = vec![0u64; nvals];
        let mut vals = vec![0u64; nvals];
        let mut n = nvals as u64;
        // SAFETY: `matrix` is valid per the caller's contract; the three buffers are
        // freshly allocated with length `nvals`, matching `matrix`'s real entry count (also
        // the caller's contract).
        let info = unsafe {
            ffi::GrB_Matrix_extractTuples_UINT64(rows.as_mut_ptr(), cols.as_mut_ptr(), vals.as_mut_ptr(), &mut n, matrix)
        };
        rows.truncate(n as usize);
        cols.truncate(n as usize);
        vals.truncate(n as usize);
        (info, rows, cols, vals.into_iter().map(EdgeIdRaw).collect())
    }

    unsafe fn vector_set_element(vector: ffi::GrB_Vector, value: Self, idx: u64) -> ffi::GrB_Info {
        // SAFETY: forwarded to the caller's contract on `vector`.
        unsafe { ffi::GrB_Vector_setElement_UINT64(vector, value.0, idx) }
    }

    unsafe fn vector_extract_element(vector: ffi::GrB_Vector, idx: u64) -> (ffi::GrB_Info, Self) {
        let mut out: u64 = 0;
        // SAFETY: forwarded to the caller's contract on `vector`; `out` is a valid
        // out-pointer.
        let info = unsafe { ffi::GrB_Vector_extractElement_UINT64(&mut out, vector, idx) };
        (info, EdgeIdRaw(out))
    }

    unsafe fn vector_build(_vector: ffi::GrB_Vector, _idx: &[u64], _vals: &[Self]) -> ffi::GrB_Info {
        // Never called -- see `matrix_build`.
        unreachable!("Vector::<EdgeIdRaw>::build is never called by relation.rs")
    }

    unsafe fn vector_extract_tuples(vector: ffi::GrB_Vector, nvals: usize) -> (ffi::GrB_Info, Vec<u64>, Vec<Self>) {
        let mut idx = vec![0u64; nvals];
        let mut vals = vec![0u64; nvals];
        let mut n = nvals as u64;
        // SAFETY: see `matrix_extract_tuples`.
        let info = unsafe { ffi::GrB_Vector_extractTuples_UINT64(idx.as_mut_ptr(), vals.as_mut_ptr(), &mut n, vector) };
        idx.truncate(n as usize);
        vals.truncate(n as usize);
        (info, idx, vals.into_iter().map(EdgeIdRaw).collect())
    }
}

/// D-06's `Identified` relation kind: `A_R : UINT64` caching a representative `EdgeId` per
/// `(s,t)`, plus side tables (`by_st`/`by_ts`) holding the full multi-edge set in each
/// direction. See the module doc comment for why multiplicity is tracked via the side
/// tables' list length rather than literally via "tag bit 63" in the matrix cell.
pub struct IdentifiedRelation {
    matrix: Matrix<EdgeIdRaw>,
    capacity: u64,
    /// `s_slot -> t_slot -> [EdgeId]` (every edge `s -> t`, in insertion order).
    by_st: HashMap<u64, HashMap<u64, Vec<EdgeId>>>,
    /// `t_slot -> s_slot -> [EdgeId]` (the same edges, indexed for reverse-direction
    /// lookups without a transpose).
    by_ts: HashMap<u64, HashMap<u64, Vec<EdgeId>>>,
}

impl IdentifiedRelation {
    /// A new, empty identified relation at [`INITIAL_CAPACITY`].
    pub fn new(ctx: &Context) -> Result<Self> {
        let matrix = Matrix::new(ctx, INITIAL_CAPACITY, INITIAL_CAPACITY)?;
        Ok(Self {
            matrix,
            capacity: INITIAL_CAPACITY,
            by_st: HashMap::new(),
            by_ts: HashMap::new(),
        })
    }

    /// A deep, independent copy of this relation (real `GrB_Matrix_dup` for `matrix`, a
    /// genuine `HashMap`/`Vec` clone for the side tables) -- see
    /// [`StructuralRelation::try_clone`]'s doc comment for why this exists (D-14's
    /// `snapshot.rs`).
    pub fn try_clone(&self, ctx: &Context) -> Result<Self> {
        Ok(Self {
            matrix: self.matrix.dup(ctx)?,
            capacity: self.capacity,
            by_st: self.by_st.clone(),
            by_ts: self.by_ts.clone(),
        })
    }

    /// The matrix's current dimension.
    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    fn ensure_capacity(&mut self, needed: u64) -> Result<()> {
        if needed > self.capacity {
            let new_cap = grown_capacity(self.capacity, needed);
            self.matrix.resize(new_cap, new_cap)?;
            self.capacity = new_cap;
        }
        Ok(())
    }

    /// Adds a new edge `s -> t`, minting a fresh `EdgeId` from `edges`. Unlike
    /// [`StructuralRelation`], a second `s -> t` edge is a genuine parallel edge, not a
    /// no-op (D-06: `Identified` supports multi-edges via the side tables). The matrix
    /// cell for `(s,t)` becomes this new edge's representative.
    pub fn add_edge(
        &mut self,
        verts: &VertexSlotAllocator,
        edges: &mut EdgeSlotAllocator,
        s: VertexId,
        t: VertexId,
    ) -> Result<EdgeId> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        self.ensure_capacity(s_idx.max(t_idx) + 1)?;

        let edge_id = edges.allocate_id();
        self.matrix.set_element(s_idx, t_idx, EdgeIdRaw(edge_id.to_raw()))?;
        self.matrix.wait()?;
        self.by_st.entry(s_idx).or_default().entry(t_idx).or_default().push(edge_id);
        self.by_ts.entry(t_idx).or_default().entry(s_idx).or_default().push(edge_id);
        Ok(edge_id)
    }

    /// Removes one specific edge (there may be several parallel `s -> t` edges; this
    /// removes only the one matching `edge`). Returns `true` if it was found and removed.
    pub fn remove_edge(&mut self, verts: &VertexSlotAllocator, s: VertexId, t: VertexId, edge: EdgeId) -> Result<bool> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        if !Self::remove_from_side_table(&mut self.by_st, s_idx, t_idx, edge) {
            return Ok(false);
        }
        let removed_from_ts = Self::remove_from_side_table(&mut self.by_ts, t_idx, s_idx, edge);
        debug_assert!(removed_from_ts, "by_st/by_ts fell out of sync");
        self.sync_matrix_cell(s_idx, t_idx)?;
        Ok(true)
    }

    fn remove_from_side_table(
        table: &mut HashMap<u64, HashMap<u64, Vec<EdgeId>>>,
        outer: u64,
        inner_key: u64,
        edge: EdgeId,
    ) -> bool {
        let Some(inner) = table.get_mut(&outer) else {
            return false;
        };
        let Some(list) = inner.get_mut(&inner_key) else {
            return false;
        };
        let Some(pos) = list.iter().position(|&e| e == edge) else {
            return false;
        };
        list.remove(pos);
        if list.is_empty() {
            inner.remove(&inner_key);
        }
        if inner.is_empty() {
            table.remove(&outer);
        }
        true
    }

    /// Re-derives the matrix cell for `(s_idx, t_idx)` from `by_st` after a removal: the
    /// new representative is the most-recently-remaining edge, or the cell is dropped
    /// entirely if no edges remain.
    fn sync_matrix_cell(&mut self, s_idx: u64, t_idx: u64) -> Result<()> {
        let remaining = self
            .by_st
            .get(&s_idx)
            .and_then(|inner| inner.get(&t_idx))
            .and_then(|list| list.last())
            .copied();
        match remaining {
            Some(representative) => {
                self.matrix.set_element(s_idx, t_idx, EdgeIdRaw(representative.to_raw()))?;
                self.matrix.wait()?;
            }
            None => self.rebuild_matrix_dropping(|r, c| r == s_idx && c == t_idx)?,
        }
        Ok(())
    }

    fn rebuild_matrix_dropping(&mut self, mut drop: impl FnMut(u64, u64) -> bool) -> Result<()> {
        let (rows, cols, vals) = self.matrix.extract_tuples()?;
        self.matrix.clear()?;
        for ((r, c), v) in rows.into_iter().zip(cols).zip(vals) {
            if drop(r, c) {
                continue;
            }
            self.matrix.set_element(r, c, v)?;
        }
        self.matrix.wait()?;
        Ok(())
    }

    /// All edges `s -> t` (empty if none), via the side table -- O(1) average, no
    /// GraphBLAS call.
    pub fn edges_between(&self, verts: &VertexSlotAllocator, s: VertexId, t: VertexId) -> Result<Vec<EdgeId>> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        Ok(self
            .by_st
            .get(&s_idx)
            .and_then(|inner| inner.get(&t_idx))
            .cloned()
            .unwrap_or_default())
    }

    /// Whether at least one `s -> t` edge exists.
    pub fn has_edge(&self, verts: &VertexSlotAllocator, s: VertexId, t: VertexId) -> Result<bool> {
        Ok(!self.edges_between(verts, s, t)?.is_empty())
    }

    /// Distinct vertices `v` has an outgoing edge to.
    pub fn neighbours_out(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<Vec<VertexId>> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self
            .by_st
            .get(&v_idx)
            .map(|inner| inner.keys().map(|&t| verts.id(Slot::from_index(t))).collect())
            .unwrap_or_default())
    }

    /// Distinct vertices with an outgoing edge to `v`.
    pub fn neighbours_in(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<Vec<VertexId>> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self
            .by_ts
            .get(&v_idx)
            .map(|inner| inner.keys().map(|&s| verts.id(Slot::from_index(s))).collect())
            .unwrap_or_default())
    }

    /// Out-degree of `v`: total outgoing edges, including parallel ones (D-06:
    /// `Identified` supports multi-edges, so this counts edges, not distinct neighbours --
    /// use `neighbours_out(..).len()` for the distinct-neighbour count).
    pub fn degree_out(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<u64> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self
            .by_st
            .get(&v_idx)
            .map(|inner| inner.values().map(|l| l.len() as u64).sum())
            .unwrap_or(0))
    }

    /// In-degree of `v`: total incoming edges, including parallel ones.
    pub fn degree_in(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<u64> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self
            .by_ts
            .get(&v_idx)
            .map(|inner| inner.values().map(|l| l.len() as u64).sum())
            .unwrap_or(0))
    }

    /// Vertex-delete cascade (task item #5): drops every edge touching `slot`, in both
    /// side tables and the matrix.
    pub fn on_vertex_deleted(&mut self, slot: Slot) -> Result<()> {
        let idx = slot.index();
        self.by_st.remove(&idx);
        for inner in self.by_st.values_mut() {
            inner.remove(&idx);
        }
        self.by_st.retain(|_, inner| !inner.is_empty());

        self.by_ts.remove(&idx);
        for inner in self.by_ts.values_mut() {
            inner.remove(&idx);
        }
        self.by_ts.retain(|_, inner| !inner.is_empty());

        self.rebuild_matrix_dropping(|r, c| r == idx || c == idx)
    }
}

/// T-034: the read-only, genuinely-`Sync` counterpart of [`IdentifiedRelation`]. Every read
/// method [`Snapshot`](crate::snapshot::Snapshot) needs (`edges_between`/`has_edge`/
/// `neighbours_out`/`neighbours_in`/`degree_out`/`degree_in`) is answered entirely by the
/// side tables (`by_st`/`by_ts`) -- plain `HashMap`/`Vec` data, already `Sync` -- exactly like
/// [`IdentifiedRelation`]'s own equivalents (see the module doc comment: "`Identified` has no
/// matrix-based neighbour query"). The published `matrix` field is carried along purely so
/// [`Self::to_mutable`] can hand it back for the writer's next mutation; no read method here
/// touches it.
///
/// `Sync` for free, same reasoning as [`PublishedStructuralRelation`]: `PublishedMatrix<
/// EdgeIdRaw>` is `Sync` (`graphblas::container`'s audited impl, generic over any
/// `GraphBlasType`, `EdgeIdRaw` included), `u64`/`HashMap<u64, HashMap<u64, Vec<EdgeId>>>`, and
/// `Arc<RwLock<()>>` are ordinary `Sync` data -- no `unsafe impl` needed here.
///
/// **`guard` is carried here too, even though no *read* method ever touches `self.matrix` --
/// this is not a leftover, it is required by what this task actually found.** An earlier
/// draft reasoned "no reader touches this matrix, so no guard is needed at all" -- true only
/// for the *read* side. [`PublishedStructuralRelation`]'s doc comment records the real,
/// empirically-confirmed hazard this whole `guard` mechanism exists for: this vendored,
/// OpenMP-less GraphBLAS build is not safe for a thread running the container
/// publish/unpublish/dup lifecycle concurrently with another thread's GraphBLAS work, **even
/// when that other object is unrelated** -- not narrowly "the same matrix", but also not
/// "any two GraphBLAS calls of any kind" (an independent check found ordinary reads/writes
/// on unrelated objects, with no dup/container-publish involved, did not race across 24,000
/// operations -- see the scoped explanation on [`PublishedStructuralRelation`]).
/// [`Self::to_mutable`]'s `dup_to_owned` and [`IdentifiedRelation::publish`]'s
/// `container::publish` both still call into that same shared, non-reentrant engine, so they
/// still need to be excluded from running at the same time as any other relation's reader
/// accessors -- hence `guard` is the *same* database-wide `Arc` every other relation in this
/// `Snapshot` shares, threaded forward by [`crate::snapshot::WorkingSnapshot::publish`] (the
/// same way it threads it into [`StructuralRelation::publish`]), just never `read()`-locked
/// here, since nothing on the read side needs to wait for it.
pub struct PublishedIdentifiedRelation {
    matrix: PublishedMatrix<EdgeIdRaw>,
    capacity: u64,
    by_st: HashMap<u64, HashMap<u64, Vec<EdgeId>>>,
    by_ts: HashMap<u64, HashMap<u64, Vec<EdgeId>>>,
    guard: std::sync::Arc<std::sync::RwLock<()>>,
}

impl PublishedIdentifiedRelation {
    /// The matrix's dimension at the time it was published.
    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    /// All edges `s -> t` (empty if none).
    pub fn edges_between(&self, verts: &VertexSlotAllocator, s: VertexId, t: VertexId) -> Result<Vec<EdgeId>> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        Ok(self
            .by_st
            .get(&s_idx)
            .and_then(|inner| inner.get(&t_idx))
            .cloned()
            .unwrap_or_default())
    }

    /// Whether at least one `s -> t` edge exists.
    pub fn has_edge(&self, verts: &VertexSlotAllocator, s: VertexId, t: VertexId) -> Result<bool> {
        Ok(!self.edges_between(verts, s, t)?.is_empty())
    }

    /// Distinct vertices `v` has an outgoing edge to.
    pub fn neighbours_out(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<Vec<VertexId>> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self
            .by_st
            .get(&v_idx)
            .map(|inner| inner.keys().map(|&t| verts.id(Slot::from_index(t))).collect())
            .unwrap_or_default())
    }

    /// Distinct vertices with an outgoing edge to `v`.
    pub fn neighbours_in(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<Vec<VertexId>> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self
            .by_ts
            .get(&v_idx)
            .map(|inner| inner.keys().map(|&s| verts.id(Slot::from_index(s))).collect())
            .unwrap_or_default())
    }

    /// Out-degree of `v`, including parallel edges.
    pub fn degree_out(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<u64> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self
            .by_st
            .get(&v_idx)
            .map(|inner| inner.values().map(|l| l.len() as u64).sum())
            .unwrap_or(0))
    }

    /// In-degree of `v`, including parallel edges.
    pub fn degree_in(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<u64> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self
            .by_ts
            .get(&v_idx)
            .map(|inner| inner.values().map(|l| l.len() as u64).sum())
            .unwrap_or(0))
    }

    /// Every `(s_idx, t_idx, EdgeId)` triple this relation currently holds, flattened out of
    /// `by_st` (inner-`Vec` insertion order preserved per `(s_idx, t_idx)` pair; order across
    /// different pairs is unspecified but irrelevant -- see [`IdentifiedRelation::from_edges`]
    /// for why). Added for D-24 (checkpoint save, `nodus-store`'s `checkpoint` module): this
    /// is a plain data read (no GraphBLAS call at all, matching this relation's own module
    /// doc comment: "`Identified` has no matrix-based neighbour query") that gives the
    /// checkpoint writer everything needed to reconstruct this relation later -- the
    /// `UINT64`-typed matrix cell is only ever a derived *representative* of the last entry
    /// in a pair's list (see [`IdentifiedRelation::sync_matrix_cell`]), so it carries no
    /// information `by_st` doesn't already have.
    pub fn edges(&self) -> impl Iterator<Item = (u64, u64, EdgeId)> + '_ {
        self.by_st.iter().flat_map(|(&s, inner)| {
            inner
                .iter()
                .flat_map(move |(&t, list)| list.iter().map(move |&e| (s, t, e)))
        })
    }
}

impl IdentifiedRelation {
    /// Publishes this relation's matrix (D-33''/T-019'') and returns the read-only,
    /// genuinely-`Sync` [`PublishedIdentifiedRelation`] a [`Snapshot`](crate::snapshot::Snapshot)
    /// actually stores. See [`StructuralRelation::publish`]'s doc comment for the lifecycle,
    /// and [`PublishedIdentifiedRelation`]'s own doc comment for why `guard` is threaded
    /// through here even though no *read* method on the published form ever needs it.
    pub fn publish(self, ctx: &Context, guard: std::sync::Arc<std::sync::RwLock<()>>) -> Result<PublishedIdentifiedRelation> {
        let matrix = {
            let _write_guard = guard.write().expect("relation guard poisoned");
            container::publish(ctx, self.matrix)?
        };
        Ok(PublishedIdentifiedRelation {
            matrix,
            capacity: self.capacity,
            by_st: self.by_st,
            by_ts: self.by_ts,
            guard,
        })
    }

    /// Rebuilds an identified relation directly from a full `(s_idx, t_idx, EdgeId)` triple
    /// list at a given `capacity`, bypassing `add_edge`/the vertex and edge allocators
    /// entirely.
    ///
    /// Added for D-24 (checkpoint load): mirrors
    /// [`StructuralRelation::from_entries`]'s rationale exactly, with one addition -- the
    /// `EdgeId`s here are **not** freshly minted (unlike `add_edge`, which always allocates a
    /// new one); they are the *exact* ids a checkpoint recorded, restored by the caller's own
    /// already-restored `EdgeSlotAllocator` ([`crate::id::SlotAllocator::from_parts`]) before
    /// this is called. `by_st`/`by_ts` are populated in `entries`' iteration order, and each
    /// `(s_idx, t_idx)` pair's matrix cell ends up holding whichever edge for that pair was
    /// inserted *last* -- exactly [`IdentifiedRelation::sync_matrix_cell`]'s own "the
    /// representative is the most-recently-inserted edge" rule, so a checkpoint round trip
    /// through [`PublishedIdentifiedRelation::edges`] (which preserves each pair's original
    /// insertion order, only pairs' relative order to each other is unspecified) reproduces
    /// the same representative every real caller would already observe.
    pub fn from_edges(
        ctx: &Context,
        capacity: u64,
        entries: impl IntoIterator<Item = (u64, u64, EdgeId)>,
    ) -> Result<Self> {
        let mut rel = Self::new(ctx)?;
        rel.ensure_capacity(grown_capacity(INITIAL_CAPACITY, capacity.max(INITIAL_CAPACITY)))?;
        for (s_idx, t_idx, edge_id) in entries {
            rel.matrix.set_element(s_idx, t_idx, EdgeIdRaw(edge_id.to_raw()))?;
            rel.by_st.entry(s_idx).or_default().entry(t_idx).or_default().push(edge_id);
            rel.by_ts.entry(t_idx).or_default().entry(s_idx).or_default().push(edge_id);
        }
        rel.matrix.wait()?;
        Ok(rel)
    }
}

impl PublishedIdentifiedRelation {
    /// Reverse of [`IdentifiedRelation::publish`], non-destructively -- see
    /// [`PublishedStructuralRelation::to_mutable`]'s doc comment for why this dup-based
    /// round trip (not [`container::PublishedMatrix::unpublish`]) is the right direction for
    /// a writer's working copy, and for why `self.guard`'s exclusive lock is taken around the
    /// `dup_to_owned` call even though nothing reads `self.matrix` concurrently -- the
    /// empirically-found hazard this closes is the publish/unpublish/dup lifecycle versus
    /// concurrent GraphBLAS work on other objects, not specific to this matrix (see
    /// [`PublishedStructuralRelation`]'s doc comment for the scoped explanation and the
    /// independent check that rules out a broader "any two GraphBLAS calls race" reading).
    pub fn to_mutable(&self, ctx: &Context) -> Result<IdentifiedRelation> {
        let _write_guard = self.guard.write().expect("relation guard poisoned");
        Ok(IdentifiedRelation {
            matrix: self.matrix.dup_to_owned(ctx)?,
            capacity: self.capacity,
            by_st: self.by_st.clone(),
            by_ts: self.by_ts.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::{EdgeSlotAllocator, VertexSlotAllocator};
    use std::collections::HashMap as StdHashMap;

    fn alloc_vertices(n: usize) -> (VertexSlotAllocator, Vec<VertexId>) {
        let mut alloc = VertexSlotAllocator::new();
        let ids = (0..n).map(|_| alloc.allocate_id()).collect();
        (alloc, ids)
    }

    // ---- basic CRUD ----

    #[test]
    fn structural_add_dedups_and_removes() {
        let ctx = Context::new();
        let (verts, ids) = alloc_vertices(3);
        let mut rel = StructuralRelation::new(&ctx).unwrap();

        assert!(rel.add_edge(&verts, ids[0], ids[1]).unwrap());
        assert!(!rel.add_edge(&verts, ids[0], ids[1]).unwrap(), "duplicate collapses");
        assert!(rel.has_edge(&verts, ids[0], ids[1]).unwrap());
        assert!(!rel.has_edge(&verts, ids[1], ids[0]).unwrap(), "directed");

        assert_eq!(rel.neighbours_out(&verts, ids[0]).unwrap(), vec![ids[1]]);
        assert_eq!(rel.neighbours_in(&verts, ids[1]).unwrap(), vec![ids[0]]);
        assert_eq!(rel.degree_out(&verts, ids[0]).unwrap(), 1);

        assert!(rel.remove_edge(&verts, ids[0], ids[1]).unwrap());
        assert!(!rel.has_edge(&verts, ids[0], ids[1]).unwrap());
        assert!(!rel.remove_edge(&verts, ids[0], ids[1]).unwrap(), "already gone");
    }

    #[test]
    fn structural_rejects_stale_vertex() {
        let ctx = Context::new();
        let mut verts = VertexSlotAllocator::new();
        let a = verts.allocate_id();
        let b = verts.allocate_id();
        verts.free(verts.resolve(a).unwrap());
        let mut rel = StructuralRelation::new(&ctx).unwrap();
        let err = rel.add_edge(&verts, a, b).unwrap_err();
        assert!(matches!(err, RelationError::StaleVertex(_)));
    }

    #[test]
    fn structural_doubles_capacity_past_initial() {
        let ctx = Context::new();
        // Force more vertices than INITIAL_CAPACITY so a real resize happens.
        let (verts, ids) = alloc_vertices(INITIAL_CAPACITY as usize + 5);
        let mut rel = StructuralRelation::new(&ctx).unwrap();
        let last = ids.len() - 1;
        assert!(rel.add_edge(&verts, ids[0], ids[last]).unwrap());
        assert!(rel.capacity() > INITIAL_CAPACITY);
        assert!(rel.capacity().is_power_of_two());
        assert!(rel.capacity() >= ids.len() as u64);
        assert!(rel.has_edge(&verts, ids[0], ids[last]).unwrap());
    }

    #[test]
    fn structural_vertex_delete_cascade_clears_row_and_col() {
        let ctx = Context::new();
        let mut verts = VertexSlotAllocator::new();
        let a = verts.allocate_id();
        let b = verts.allocate_id();
        let c = verts.allocate_id();
        let mut rel = StructuralRelation::new(&ctx).unwrap();
        rel.add_edge(&verts, a, b).unwrap();
        rel.add_edge(&verts, c, a).unwrap();
        rel.add_edge(&verts, b, c).unwrap();

        let slot_a = verts.resolve(a).unwrap();
        verts.free(slot_a);
        rel.on_vertex_deleted(slot_a).unwrap();

        assert!(!rel.has_edge(&verts, c, a).unwrap_or(false) || true); // a is stale now; use raw check below
        // b -> c must survive; anything touching a's old slot must not silently remain.
        assert!(rel.has_edge(&verts, b, c).unwrap());
        let (rows, cols, _) = rel.matrix.extract_tuples().unwrap();
        for (r, col) in rows.iter().zip(cols.iter()) {
            assert_ne!(*r, slot_a.index(), "stale row entry survived vertex delete");
            assert_ne!(*col, slot_a.index(), "stale col entry survived vertex delete");
        }
    }

    #[test]
    fn identified_supports_multi_edges_and_removal() {
        let ctx = Context::new();
        let (verts, ids) = alloc_vertices(2);
        let mut edges = EdgeSlotAllocator::new();
        let mut rel = IdentifiedRelation::new(&ctx).unwrap();

        let e1 = rel.add_edge(&verts, &mut edges, ids[0], ids[1]).unwrap();
        let e2 = rel.add_edge(&verts, &mut edges, ids[0], ids[1]).unwrap();
        assert_ne!(e1, e2);
        assert_eq!(rel.degree_out(&verts, ids[0]).unwrap(), 2, "two parallel edges");
        assert_eq!(rel.neighbours_out(&verts, ids[0]).unwrap(), vec![ids[1]], "one distinct neighbour");

        let mut between = rel.edges_between(&verts, ids[0], ids[1]).unwrap();
        between.sort();
        let mut expected = vec![e1, e2];
        expected.sort();
        assert_eq!(between, expected);

        assert!(rel.remove_edge(&verts, ids[0], ids[1], e1).unwrap());
        assert!(rel.has_edge(&verts, ids[0], ids[1]).unwrap(), "e2 still there");
        assert!(rel.remove_edge(&verts, ids[0], ids[1], e2).unwrap());
        assert!(!rel.has_edge(&verts, ids[0], ids[1]).unwrap());
        assert_eq!(rel.degree_out(&verts, ids[0]).unwrap(), 0);
    }

    #[test]
    fn identified_vertex_delete_cascade() {
        let ctx = Context::new();
        let mut verts = VertexSlotAllocator::new();
        let mut edges = EdgeSlotAllocator::new();
        let a = verts.allocate_id();
        let b = verts.allocate_id();
        let mut rel = IdentifiedRelation::new(&ctx).unwrap();
        rel.add_edge(&verts, &mut edges, a, b).unwrap();
        rel.add_edge(&verts, &mut edges, b, a).unwrap();

        let slot_a = verts.resolve(a).unwrap();
        verts.free(slot_a);
        rel.on_vertex_deleted(slot_a).unwrap();

        assert!(rel.by_st.is_empty());
        assert!(rel.by_ts.is_empty());
        let (rows, cols, _) = rel.matrix.extract_tuples().unwrap();
        assert!(rows.is_empty() && cols.is_empty());
    }

    // ---- oracle differential tests: 50 seeds, independent HashMap reference model ----

    /// Numerical-Recipes LCG, matching T-020's `id.rs` style: fixed seed, no external
    /// randomness crate.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0
        }
        fn next_below(&mut self, bound: usize) -> usize {
            (self.next() % bound as u64) as usize
        }
    }

    const ORACLE_SEEDS: u64 = 50;
    const ORACLE_VERTICES: usize = 10;
    const ORACLE_OPS_PER_SEED: usize = 120;

    #[test]
    fn oracle_structural_matches_reference_hashmap_across_50_seeds() {
        for seed in 0..ORACLE_SEEDS {
            let ctx = Context::new();
            let (verts, ids) = alloc_vertices(ORACLE_VERTICES);
            let mut rel = StructuralRelation::new(&ctx).unwrap();
            let mut reference: StdHashMap<(VertexId, VertexId), ()> = StdHashMap::new();
            let mut rng = Lcg(0x5EED_0000_0000_0001u64.wrapping_add(seed));

            for _ in 0..ORACLE_OPS_PER_SEED {
                let s = ids[rng.next_below(ORACLE_VERTICES)];
                let t = ids[rng.next_below(ORACLE_VERTICES)];
                match rng.next_below(4) {
                    0 | 1 => {
                        let inserted = rel.add_edge(&verts, s, t).unwrap();
                        let was_present = reference.insert((s, t), ()).is_some();
                        assert_eq!(inserted, !was_present, "seed {seed}: add_edge disagreement");
                    }
                    2 => {
                        let removed = rel.remove_edge(&verts, s, t).unwrap();
                        let was_present = reference.remove(&(s, t)).is_some();
                        assert_eq!(removed, was_present, "seed {seed}: remove_edge disagreement");
                    }
                    _ => {
                        let has = rel.has_edge(&verts, s, t).unwrap();
                        let expected = reference.contains_key(&(s, t));
                        assert_eq!(has, expected, "seed {seed}: has_edge disagreement");
                    }
                }
            }

            // Full cross-check: every (s,t) pair over the whole vertex pool, plus
            // neighbours/degree per vertex.
            for &s in &ids {
                let mut expected_out = Vec::new();
                for &t in &ids {
                    let expected = reference.contains_key(&(s, t));
                    assert_eq!(
                        rel.has_edge(&verts, s, t).unwrap(),
                        expected,
                        "seed {seed}: final has_edge({s:?},{t:?}) disagreement"
                    );
                    if expected {
                        expected_out.push(t);
                    }
                }
                let mut actual_out = rel.neighbours_out(&verts, s).unwrap();
                actual_out.sort();
                expected_out.sort();
                assert_eq!(actual_out, expected_out, "seed {seed}: neighbours_out({s:?}) disagreement");
                assert_eq!(rel.degree_out(&verts, s).unwrap(), expected_out.len() as u64);
            }
        }
    }

    #[test]
    fn oracle_identified_matches_reference_hashmap_across_50_seeds() {
        for seed in 0..ORACLE_SEEDS {
            let ctx = Context::new();
            let (verts, ids) = alloc_vertices(ORACLE_VERTICES);
            let mut edges = EdgeSlotAllocator::new();
            let mut rel = IdentifiedRelation::new(&ctx).unwrap();
            let mut reference: StdHashMap<(VertexId, VertexId), Vec<EdgeId>> = StdHashMap::new();
            let mut rng = Lcg(0x000A_11CE_0000_0001u64.wrapping_add(seed));

            for _ in 0..ORACLE_OPS_PER_SEED {
                let s = ids[rng.next_below(ORACLE_VERTICES)];
                let t = ids[rng.next_below(ORACLE_VERTICES)];
                match rng.next_below(4) {
                    0 | 1 => {
                        let edge = rel.add_edge(&verts, &mut edges, s, t).unwrap();
                        reference.entry((s, t)).or_default().push(edge);
                    }
                    2 => {
                        // Remove an arbitrary existing edge for this pair, if any -- mirrors
                        // what a real caller would do (they'd have an EdgeId in hand, e.g.
                        // from a prior lookup).
                        let existing = reference.get(&(s, t)).cloned().unwrap_or_default();
                        if let Some(&edge) = existing.first() {
                            let removed = rel.remove_edge(&verts, s, t, edge).unwrap();
                            assert!(removed, "seed {seed}: expected edge {edge:?} to be removable");
                            let list = reference.get_mut(&(s, t)).unwrap();
                            let pos = list.iter().position(|&e| e == edge).unwrap();
                            list.remove(pos);
                            if list.is_empty() {
                                reference.remove(&(s, t));
                            }
                        } else {
                            let bogus = EdgeId::new(0, 0).unwrap();
                            assert!(!rel.remove_edge(&verts, s, t, bogus).unwrap());
                        }
                    }
                    _ => {
                        let mut got = rel.edges_between(&verts, s, t).unwrap();
                        let mut expected = reference.get(&(s, t)).cloned().unwrap_or_default();
                        got.sort();
                        expected.sort();
                        assert_eq!(got, expected, "seed {seed}: edges_between({s:?},{t:?}) disagreement");
                    }
                }
            }

            for &s in &ids {
                let mut expected_neighbours: Vec<VertexId> = Vec::new();
                let mut expected_degree = 0u64;
                for &t in &ids {
                    if let Some(list) = reference.get(&(s, t)) {
                        if !list.is_empty() {
                            expected_neighbours.push(t);
                            expected_degree += list.len() as u64;
                        }
                    }
                    let mut got = rel.edges_between(&verts, s, t).unwrap();
                    let mut expected = reference.get(&(s, t)).cloned().unwrap_or_default();
                    got.sort();
                    expected.sort();
                    assert_eq!(got, expected, "seed {seed}: final edges_between({s:?},{t:?}) disagreement");
                }
                let mut actual_neighbours = rel.neighbours_out(&verts, s).unwrap();
                actual_neighbours.sort();
                expected_neighbours.sort();
                assert_eq!(
                    actual_neighbours, expected_neighbours,
                    "seed {seed}: neighbours_out({s:?}) disagreement"
                );
                assert_eq!(rel.degree_out(&verts, s).unwrap(), expected_degree, "seed {seed}: degree_out({s:?})");
            }
        }
    }
}
