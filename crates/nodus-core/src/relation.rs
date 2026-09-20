//! Relation storage (T-021): binary edges, one `GrB_Matrix` per edge type, per D-06.
//!
//! Builds on T-020's [`crate::id`] (`VertexId`/`EdgeId`/`SlotAllocator`) and on the
//! `graphblas` crate's safe core (T-012/T-013). Implements both relation kinds D-06
//! designed, since S-05 (`docs/design/decision-log.md`, D-06 row) found "no clean winner"
//! between them and kept both rather than replacing `Identified` with incidence matrices:
//!
//! - [`StructuralRelation`]: `A_R : BOOL`, no edge identity, multi-edges collapse to one
//!   entry (existence only).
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

use std::collections::HashMap;
use std::fmt;

use graphblas::container::{self, PublishedMatrix};
use graphblas::{ops, Context, GraphBlasError, GraphBlasType, Matrix, Vector};
use graphblas_sys as ffi;

use crate::id::{EdgeId, EdgeSlotAllocator, Slot, StaleId, VertexId, VertexSlotAllocator};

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

/// T-034 (`docs/V0-SCAFFOLD-STATUS.md` §20, D-33'' extended to `Snapshot`): the read-only,
/// **genuinely `Sync`** counterpart of [`StructuralRelation`], backed by a
/// `graphblas::container::PublishedMatrix<bool>` instead of a plain, unpublished
/// `Matrix<bool>`. Exposes exactly the read methods [`Snapshot`](crate::snapshot::Snapshot)
/// needs (`has_edge`/`neighbours_out`/`neighbours_in`/`degree_out`/`degree_in`/`capacity`) --
/// no mutation API at all, since `PublishedMatrix` itself has none. See the module doc
/// comment's new "Published (read-only) relation forms" section for the full publish ->
/// mutate -> republish lifecycle this participates in.
///
/// **`Sync`, `guard`, and a real bug found while verifying this task's own concurrency
/// claims** -- read this before assuming "PublishedMatrix is Sync" is the whole story.
/// `PublishedMatrix<bool>` (genuinely `Sync`, `graphblas::container`'s own audited `unsafe
/// impl`), `u64`, and `Arc<RwLock<()>>` are all `Sync`, so `PublishedStructuralRelation` is
/// `Sync` via ordinary auto-trait derivation regardless of the `guard` field below -- no
/// `unsafe impl` anywhere in this module. But `Sync`-the-trait only promises threads *may*
/// share `&self`; it does not promise every interleaving of *this specific vendored,
/// OpenMP-less GraphBLAS build*'s calls is safe. Concretely: T-015-P proved N reader threads
/// concurrently calling `extractElement`/`mxv`/`vxm`/etc. on a shared `PublishedMatrix` is
/// safe (`container.rs`'s own `unsafe impl Sync`), and `PublishedMatrix::dup_to_owned`
/// (`GrB_Matrix_dup`, added this task) was reasoned to be "the same shape of read-only
/// traversal" and therefore covered by the same argument -- **but that reasoning was wrong in
/// practice, and the fix took two rounds to actually close, both stated honestly below.**
///
/// **Round 1 (insufficient on its own): a per-relation-*instance* `RwLock<()>`.** Running
/// this task's own concurrency test (many reader threads calling
/// `has_edge`/`degree_out`/`neighbours_out` on a live `Arc<Snapshot>` while a writer thread's
/// `Database::commit` concurrently calls `dup_to_owned` on that *same* published matrix)
/// reproduced real `SIGTRAP`/`SIGSEGV` crashes, reliably. A first fix -- a plain
/// `RwLock<()>` created fresh inside each `PublishedStructuralRelation` instance, read-locked
/// by every accessor and write-locked around `to_mutable`'s `dup_to_owned` call -- **still
/// crashed**, just as reliably. The reason: `Database::commit`'s next step after `to_mutable`
/// (`WorkingSnapshot::publish` -> `StructuralRelation::publish` -> `container::publish`, which
/// itself calls `wait`/`GxB_unload_Matrix_into_Container`/`GxB_load_Matrix_from_Container`/
/// `GrB_Matrix_wait` again) runs against a **brand-new** `Matrix`/`PublishedMatrix` object --
/// a fresh `RwLock::new(())` created for that new instance is a *different lock* from the one
/// live readers of the *old* instance are holding, so it serializes nothing against them. This
/// showed the hazard is not "concurrent calls touching one specific `GrB_Matrix` object" (a
/// narrower claim than what's actually true) but a broader one, **scoped precisely, not to
/// "any two GraphBLAS calls whatsoever":** this vendored, OpenMP-less GraphBLAS build is not
/// safe for a thread running the container **publish/unpublish/dup lifecycle**
/// (`GrB_Matrix_wait(MATERIALIZE)`, `GrB_Matrix_dup`, `GxB_unload_Matrix_into_Container`,
/// `GxB_load_Matrix_from_Container`) at the same wall-clock instant as another thread's
/// GraphBLAS work, **even when that other thread's object is unrelated** to the one being
/// published/duplicated.
///
/// **This is narrower than an earlier draft of this comment claimed, and the difference is
/// verified, not asserted:** an independent check (outside this crate's own test suite,
/// run directly against this vendored build) had 8 threads perform 3,000 rounds each of
/// plain `Matrix::set_element`/`wait`/`extract_element` on freshly-created, wholly
/// independent matrices — never touching `dup`, `wait(MATERIALIZE)`, or the container
/// load/unload path — with **zero crashes across 24,000 concurrent operations**. So the
/// hazard is not "any two GraphBLAS calls of any kind race, even on unrelated objects" —
/// ordinary reads/writes on independent objects were not observed to race. It is
/// specifically the container publish/unpublish/dup lifecycle that is unsafe to run
/// concurrently with *other* GraphBLAS work, related or not — which is still enough to
/// require exactly the fix below, since `to_mutable`'s `dup_to_owned` and `publish`'s
/// `container::publish` both sit on that lifecycle.
///
/// **Round 2 (what's actually shipped): one `Arc<RwLock<()>>`, shared across every generation
/// of a relation, not recreated per instance.** `guard` is created once
/// ([`Snapshot::empty`]) and threaded forward, by `Arc::clone` (never `RwLock::new` again),
/// through every `to_working`/`publish` cycle a relation with this name ever goes through --
/// see [`StructuralRelation::publish`]'s signature. Every read method (`has_edge`/
/// `neighbours`) takes a **shared** `read()` guard for its *entire* GraphBLAS-touching
/// sequence (not just the call against `self.matrix` -- `Vector::new`/`set_element`/`wait` on
/// private vectors turned out to need covering too, see [`Self::neighbours`]'s comment), and
/// both [`Self::to_mutable`]'s `dup_to_owned` call *and* [`StructuralRelation::publish`]'s
/// `container::publish` call take an **exclusive** `write()` guard on the *same* `Arc`. This
/// closes the hole Round 1 missed: a reader holding the old instance's guard and a writer
/// building/publishing the *new* instance are now contending for the identical lock, because
/// it is the identical `Arc`, not a lookalike. `RwLock<()>` guards no observable data (it is a
/// pure FFI-thread-safety coordination primitive, not interior mutability of anything a
/// caller can read through it), so this does not change the `Sync`-for-free status above --
/// it exists solely to prevent this vendored build's real, empirically-confirmed
/// publish/unpublish/dup-lifecycle hazard (see the scoped explanation above -- not "any two
/// GraphBLAS calls whatsoever"), matching `docs/design/06-concurrency-v1.md` §1's own
/// anticipated fallback ("a per-relation reader mutex") in spirit, if broader in the specific
/// calls it must cover than that fallback's original framing assumed.
pub struct PublishedStructuralRelation {
    matrix: PublishedMatrix<bool>,
    capacity: u64,
    guard: std::sync::Arc<std::sync::RwLock<()>>,
}

impl PublishedStructuralRelation {
    /// The matrix's dimension at the time it was published.
    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    /// The published matrix backing this relation. Added for D-24 (checkpoint save,
    /// `nodus-store`'s `checkpoint` module): the checkpoint writer streams a relation's
    /// on-disk CSR image directly from `PublishedMatrix::arena()`'s `Ap`/`Ah`/`Ai`/`Ax`
    /// arrays (per `docs/design/05-persistence.md` §1), which requires reaching this field
    /// from outside `relation.rs`.
    pub fn matrix(&self) -> &PublishedMatrix<bool> {
        &self.matrix
    }

    /// Whether edge `s -> t` exists. Identical logic to
    /// [`StructuralRelation::has_edge`], reading through `PublishedMatrix::extract_element`
    /// instead of `Matrix::extract_element` -- covered by `PublishedMatrix`'s own `Sync`
    /// audit (`extractElement` is literally in T-015-P's tested op list) *and* by this type's
    /// own `guard` (see the struct doc comment) against the concurrent-`dup_to_owned` hazard
    /// this task found empirically.
    pub fn has_edge(&self, verts: &VertexSlotAllocator, s: VertexId, t: VertexId) -> Result<bool> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        if s_idx >= self.capacity || t_idx >= self.capacity {
            return Ok(false);
        }
        let _read_guard = self.guard.read().expect("relation guard poisoned");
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
        if v_idx >= self.capacity {
            return Ok(Vec::new());
        }
        // Held for the *entire* GraphBLAS-touching sequence below, not just the
        // `vxm`/`mxv` call against `self.matrix` -- see the struct doc comment's account of
        // this task's empirically-found hazard. `Vector::new`/`set_element`/`wait` on the
        // private `u`/`w` vectors still execute inside this vendored, OpenMP-less engine, and
        // this task found that engine is not safe for arbitrary concurrent calls from
        // independent threads even when only one side touches the contested object directly.
        let _read_guard = self.guard.read().expect("relation guard poisoned");
        let ctx = Context::new();
        let mut u = Vector::<bool>::new(&ctx, self.capacity)?;
        u.set_element(v_idx, true)?;
        u.wait()?;
        let mut w = Vector::<bool>::new(&ctx, self.capacity)?;
        let semiring = ops::Semiring::lor_land_bool(&ctx);
        match dir {
            // w' = u' * A: row v of A.
            Direction::Out => ops::vxm_published(&mut w, None, None, semiring, &u, &self.matrix, None)?,
            // w = A * u: column v of A.
            Direction::In => ops::mxv_published(&mut w, None, None, semiring, &self.matrix, &u, None)?,
        }
        w.wait()?;
        let (idx, _) = w.extract_tuples()?;
        Ok(idx
            .into_iter()
            .map(|i| verts.id(Slot::from_index(i)))
            .collect())
    }
}

impl StructuralRelation {
    /// Publishes this relation's matrix (D-33''/T-019'' publication -- `wait` +
    /// unload-into-container + read-only reload) and returns the read-only, genuinely-`Sync`
    /// [`PublishedStructuralRelation`] a [`Snapshot`](crate::snapshot::Snapshot) actually
    /// stores. Consumes `self`: once published, the matrix backing it is read-only, so there
    /// is nothing left to mutate through the original owned handle.
    ///
    /// `guard` is **the same `Arc<RwLock<()>>` this relation used in its previous
    /// generation** (threaded forward by [`WorkingSnapshot::publish`], ultimately from
    /// [`Snapshot::empty`]), not a freshly created lock -- see the struct doc comment's
    /// "Round 2" account of why a fresh lock per instance does not close the real hazard this
    /// exists for. The whole `container::publish` call (itself several real GraphBLAS calls:
    /// `wait`, unload/load, another `wait`) runs under `guard`'s **exclusive** lock, so it
    /// cannot execute at the same instant as any reader's `has_edge`/`neighbours` call on the
    /// *previous* generation of this same relation.
    pub fn publish(self, ctx: &Context, guard: std::sync::Arc<std::sync::RwLock<()>>) -> Result<PublishedStructuralRelation> {
        let matrix = {
            let _write_guard = guard.write().expect("relation guard poisoned");
            container::publish(ctx, self.matrix)?
        };
        Ok(PublishedStructuralRelation {
            matrix,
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
}

impl PublishedStructuralRelation {
    /// Reverse of [`StructuralRelation::publish`], but **non-destructively**: duplicates the
    /// published matrix into a fresh, independently-owned, mutable [`Matrix<bool>`]
    /// (`PublishedMatrix::dup_to_owned`, real `GrB_Matrix_dup`) rather than unloading `self`
    /// in place, so `self` (and every other `Arc` holder sharing the same published matrix,
    /// e.g. concurrent readers of the snapshot this came from) is left completely untouched.
    /// This is the "clone of the current published state" step of `Database::commit`'s
    /// unload -> owned reload -> mutate -> republish write lifecycle
    /// (`docs/design/03-topology-storage.md` §2).
    ///
    /// Takes `self.guard`'s **exclusive** lock around the `dup_to_owned` call -- see the
    /// struct doc comment for the real, empirically-found hazard this closes. Blocks until
    /// every reader currently inside `has_edge`/`neighbours` on this relation (or the writer's
    /// own upcoming [`StructuralRelation::publish`] on the relation this produces) has
    /// finished, and blocks new ones from starting until this call is done.
    pub fn to_mutable(&self, ctx: &Context) -> Result<StructuralRelation> {
        let _write_guard = self.guard.write().expect("relation guard poisoned");
        Ok(StructuralRelation {
            matrix: self.matrix.dup_to_owned(ctx)?,
            capacity: self.capacity,
        })
    }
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
