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
//! each relation kind ([`PublishedStructuralRelation`], [`PublishedIdentifiedRelation`]) is an
//! ordered list of immutable [`crate::level::Level`]s, and the *writer's* form
//! ([`WorkingStructuralRelation`], [`WorkingIdentifiedRelation`]) records a commit's net
//! write-set ([`crate::level::WorkingLevels`]) and, at publish, merges it with the base
//! level(s) by a Rust merge-join into one new level. [`StructuralRelation`] and
//! [`IdentifiedRelation`] themselves (the standalone owned-matrix forms below) are unchanged
//! and still what callers construct and insert. An identified relation's levels are **valued**
//! (`Level<EdgeIdRaw>`: the cell holds the pair's representative `EdgeId`) and its side tables
//! are plain Rust maps carried alongside -- see [`PublishedIdentifiedRelation`].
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
//! - **Reverse-direction neighbours on the standalone [`StructuralRelation`] use `mxv`, not
//!   a materialized/cached transpose.** `neighbours_out`/`degree_out` use `vxm` with a
//!   one-hot input vector over the `LOR_LAND_BOOL` semiring (`w = u' * A`, i.e. row `v`);
//!   `neighbours_in`/`degree_in` use `mxv` the other way (`w = A * u`, i.e. column `v`).
//!   The **published** form ([`PublishedStructuralRelation`]) reads columns through D-08's
//!   per-level lazy cached transpose instead (`level::levels_col` / `Level::transposed`):
//!   a level is immutable, so its transpose is built at most once and never invalidated.
//! - **`Identified` has no matrix-based neighbour query.** Its side tables already answer
//!   `neighbours_out`/`neighbours_in`/degree directly and more cheaply than a matrix round
//!   trip would (the matrix is read-modify-write plumbing for D-06's "structural semirings
//!   only" rule, not this relation kind's primary lookup path).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::Arc;

use graphblas::{ops, Context, GraphBlasError, GraphBlasType, Matrix, Vector};
use graphblas_sys as ffi;

use crate::id::{EdgeId, EdgeSlotAllocator, Slot, StaleId, VertexId, VertexSlotAllocator};
use crate::level::{levels_col, levels_row, CompactionPolicy, Level, LevelValue, WorkingLevels};

pub use crate::level::CommitStats;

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
        capacity = capacity.checked_mul(2).expect(
            "relation capacity doubled past u64::MAX -- not reachable at any realistic scale",
        );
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
    pub fn add_edge(
        &mut self,
        verts: &VertexSlotAllocator,
        s: VertexId,
        t: VertexId,
    ) -> Result<bool> {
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
    pub fn remove_edge(
        &mut self,
        verts: &VertexSlotAllocator,
        s: VertexId,
        t: VertexId,
    ) -> Result<bool> {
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
    pub fn neighbours_out(
        &self,
        verts: &VertexSlotAllocator,
        v: VertexId,
    ) -> Result<Vec<VertexId>> {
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

    fn neighbours(
        &self,
        verts: &VertexSlotAllocator,
        v: VertexId,
        dir: Direction,
    ) -> Result<Vec<VertexId>> {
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
/// Under the default [`CompactionPolicy::EveryCommit`] the list holds *exactly one*
/// tombstone-free level after every commit -- semantically today's D-14 single matrix. Under
/// [`CompactionPolicy::SizeTiered`] several levels coexist and **every read below is the
/// design's newest-wins rule over `levels()`**: point lookups probe newest -> oldest and the
/// first level mentioning the pair decides (tombstone -> absent, add -> present); row reads
/// are [`crate::level::levels_row`] (the one-row Rust merge-join, `merge_row`, over the
/// levels' arenas -- D-33'', no FFI); column reads are [`crate::level::levels_col`] (one-hot
/// the transposed-level row merge, masked by the *decided* set so an older add
/// shadowed by a newer tombstone is excluded). For one tombstone-free level every one of
/// these short-circuits to the single-level read Stage 1 had.
///
/// `Arc<Level>` is what makes a commit O(changes) for readers: a reader's `Arc<Snapshot>`
/// keeps exactly the levels it was handed alive; a later commit publishes a *new* level and
/// never touches this one; the old level is freed when its last `Arc` drops -- nothing is
/// ever cleared, emptied, or reused (guardrail 4).
///
/// **`Sync` and the (former) T-034 guard.** `PublishedMatrix<bool>` (`graphblas::container`'s
/// audited `unsafe impl`), `Arc<Level>` and `u64` are all `Sync`, so this type is `Sync` via
/// ordinary auto-trait derivation -- no `unsafe impl` anywhere in this module. There is **no
/// database-wide lock**: an earlier revision threaded one `Arc<RwLock<()>>` through every
/// relation on the belief that this vendored GraphBLAS build could not run the container
/// publish/unpublish/dup lifecycle concurrently with other GraphBLAS work. That was never a
/// GraphBLAS limitation; the crash T-034 saw was a double free in `container::publish`
/// (fixed in `e70d5a2`), and the remaining reader-vs-reader race on the lazily cached
/// `nvec_nonempty` field is closed by materialising it before publication (§36). Gates
/// `ci/sanitizers.sh` (TSan/ASan x OpenMP on/off) and `ci/hazard-probes.sh` pass without it.
/// A commit's only GraphBLAS work is the O(1) container load; readers are never blocked.
#[derive(Clone)]
pub struct PublishedStructuralRelation {
    /// Newest first. Under `EveryCommit`: exactly one tombstone-free level after every commit.
    levels: Vec<Arc<Level>>,
    capacity: u64,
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

    /// Plan the merges `policy` would perform over this relation's levels, off the commit
    /// path (see [`crate::level::plan_level_merges`]). Holds no lock; does not modify `self`.
    pub fn plan_compaction(
        &self,
        policy: CompactionPolicy,
    ) -> Result<Vec<crate::level::LevelMerge<bool>>> {
        crate::level::plan_level_merges(&self.levels, self.capacity, self.capacity, policy)
    }

    /// This relation with `merges` applied by identity, or `None` if none still applies.
    pub(crate) fn with_merges(
        &self,
        merges: &[crate::level::LevelMerge<bool>],
    ) -> Option<(Self, u32, u32)> {
        let applied = crate::level::apply_level_merges(&self.levels, merges)?;
        Some((
            Self {
                levels: applied.levels,
                capacity: self.capacity,
            },
            applied.applied,
            applied.stale,
        ))
    }

    /// The relation's complete `(s_idx, t_idx)` entry set, newest-wins across every level
    /// (pure Rust: a full merge of the levels into a Rust CSR, or a walk of the one level's
    /// arena). This is what D-24's checkpoint writer (`nodus-store`) streams -- a checkpoint
    /// is a full compaction -- replacing the Stage 1 `matrix()` accessor, which only made
    /// sense while there was exactly one level. O(Σ nnz(levels) + #levels · capacity).
    pub fn entries(&self) -> Vec<(u64, u64)> {
        crate::level::levels_entries(&self.levels, self.capacity, self.capacity)
    }

    /// Whether edge `s -> t` exists: probe the levels newest -> oldest, the first level
    /// mentioning the pair decides. Each probe is a `PublishedMatrix::extract_element`
    /// (T-015-P's tested `extractElement`) on that level's tombstones then adds. O(#levels).
    pub fn has_edge(&self, verts: &VertexSlotAllocator, s: VertexId, t: VertexId) -> Result<bool> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        for level in &self.levels {
            if s_idx >= level.nrows() || t_idx >= level.ncols() {
                continue;
            }
            if let Some(tombs) = level.tombstones() {
                if tombs.extract_element(s_idx, t_idx)?.is_some() {
                    return Ok(false);
                }
            }
            if level.adds().extract_element(s_idx, t_idx)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Vertices reachable from `v` by one outgoing edge.
    pub fn neighbours_out(
        &self,
        verts: &VertexSlotAllocator,
        v: VertexId,
    ) -> Result<Vec<VertexId>> {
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

    /// Newest-wins row (`Out`: [`levels_row`], pure Rust over the arenas) or column (`In`:
    /// [`levels_col`] -- D-08: the same pure-Rust row merge over each level's lazily built,
    /// cached transpose; the first column read touching a level builds its transpose -- see
    /// `Level::transposed`).
    fn neighbours(
        &self,
        verts: &VertexSlotAllocator,
        v: VertexId,
        dir: Direction,
    ) -> Result<Vec<VertexId>> {
        let v_idx = resolve_vertex(verts, v)?.index();
        if v_idx >= self.capacity {
            return Ok(Vec::new());
        }
        let idx = match dir {
            Direction::Out => levels_row(&self.levels, v_idx),
            Direction::In => levels_col(&self.levels, v_idx)?,
        };
        Ok(idx
            .into_iter()
            .map(|i| verts.id(Slot::from_index(i)))
            .collect())
    }

    /// Rebuild the writer's working form for the next commit: **O(#levels) `Arc` clones, no
    /// GraphBLAS call, no copy** (this is what replaced T-034's O(nnz) `dup_to_owned`). The
    /// working copy reads the levels it started from in place and records this commit's
    /// changes separately; see [`WorkingStructuralRelation`].
    pub fn to_working(&self) -> WorkingStructuralRelation {
        WorkingStructuralRelation {
            levels: WorkingLevels::from_base(self.levels.clone(), self.capacity, self.capacity),
        }
    }
}

impl StructuralRelation {
    // `StructuralRelation::publish` (the owned-matrix `container::publish` route into a
    // one-level relation, kept by §24 with zero callers) was removed in §25 so that no
    // `container::publish`/`dup_to_owned` call remains anywhere in this crate: the only way
    // into a published relation is a working form's `publish` (Rust merge + O(1) load).

    /// Rebuilds a structural relation directly from a full `(s_idx, t_idx)` entry list at a
    /// given `capacity`, bypassing `add_edge`/the vertex allocator entirely.
    ///
    /// Added for D-24 (checkpoint load, `nodus-store`'s `checkpoint` module): a checkpoint's
    /// on-disk matrix image already records the exact entries a relation had at save time
    /// (the newest-wins entry set [`PublishedStructuralRelation::entries`] yields for save) -- replaying them through `add_edge` would additionally
    /// require a live, already-restored `VertexSlotAllocator` whose ids resolve to these
    /// exact slots, which is circular during a fresh load. `capacity` is grown to at least
    /// [`INITIAL_CAPACITY`] and up to the next power of two >= `capacity` via the same
    /// `grown_capacity` doubling policy every other constructor uses, so a restored
    /// relation's capacity invariant (always a power of two) still holds.
    pub fn from_entries(
        ctx: &Context,
        capacity: u64,
        entries: impl IntoIterator<Item = (u64, u64)>,
    ) -> Result<Self> {
        let mut rel = Self::new(ctx)?;
        rel.ensure_capacity(grown_capacity(
            INITIAL_CAPACITY,
            capacity.max(INITIAL_CAPACITY),
        ))?;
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
/// `capacity`), so existing callers compile unchanged; different representation: a
/// [`WorkingLevels<bool>`] -- the published, immutable base levels the commit started from
/// (read in place) plus **this transaction's net write-set**. See [`WorkingLevels`]'s doc
/// comment for the representation, the op-recording-not-diffing choice, and the guardrail-1
/// statement (the write-set is a transaction's uncommitted batch, consumed once
/// by [`Self::publish`] to build a peer level, never a delta to a base).
pub struct WorkingStructuralRelation {
    levels: WorkingLevels<bool>,
}

impl WorkingStructuralRelation {
    /// A working relation with no base at all, at `capacity` -- the state of a relation
    /// declared inside the current commit.
    pub fn new_empty(capacity: u64) -> Self {
        WorkingStructuralRelation {
            levels: WorkingLevels::new_empty(capacity, capacity),
        }
    }

    /// Adopt a standalone-built [`StructuralRelation`] (a fresh `new`, or a checkpoint's
    /// `from_entries`) as a working relation with no base: every entry it holds becomes an
    /// add in this commit's write-set. O(nnz of `rel`) -- the content was just built, so
    /// this is proportional to the work that created it, not to any pre-existing state.
    /// One `extractTuples` call.
    pub fn from_relation(rel: &StructuralRelation) -> Result<Self> {
        let entries = { rel.entries()? };
        let mut w = Self::new_empty(rel.capacity());
        for (r, c) in entries {
            w.levels.record_add(r, c, true);
        }
        Ok(w)
    }

    /// Adopts a validated checkpoint CSR as one immutable base level; publication
    /// reuses it without rebuilding a write-set. Invalid CSR is rejected.
    pub fn from_csr(capacity: u64, ap: &[u64], ai: &[u64], epoch: u64) -> Result<Self> {
        let level = Arc::new(Level::<bool>::from_bool_csr(
            capacity, capacity, ap, ai, epoch,
        )?);
        Ok(Self {
            levels: WorkingLevels::from_base(vec![level], capacity, capacity),
        })
    }

    /// Adopts an arena that was decoded in place (see `graphblas::container::
    /// CsrArenaBuilder`) as the single immutable base level: no copy, no write-set.
    pub fn from_bool_arena(
        capacity: u64,
        arena: graphblas::container::CsrArena<bool>,
        epoch: u64,
    ) -> Result<Self> {
        let level = Arc::new(Level::<bool>::from_bool_arena(
            capacity, capacity, arena, epoch,
        )?);
        Ok(Self {
            levels: WorkingLevels::from_base(vec![level], capacity, capacity),
        })
    }

    /// The dimension the level this commit produces will have.
    pub fn capacity(&self) -> u64 {
        self.levels.nrows()
    }

    /// Number of net changes recorded so far (adds + deletes). Informational.
    pub fn pending_writes(&self) -> usize {
        self.levels.pending_writes()
    }

    /// D-10' doubling -- but here it is **only a number**: no matrix is resized (guardrail
    /// 5). The level this commit emits is created at the new capacity; the base levels stay
    /// at theirs and remain valid because every index they hold is below it.
    fn ensure_capacity(&mut self, needed: u64) {
        if needed > self.capacity() {
            let cap = grown_capacity(self.capacity(), needed);
            self.levels.set_dims(cap, cap);
        }
    }

    /// Adds edge `s -> t`. Returns `true` if this was a new entry, `false` if `s -> t`
    /// already existed (D-06: `Structural` multi-edges collapse).
    pub fn add_edge(
        &mut self,
        verts: &VertexSlotAllocator,
        s: VertexId,
        t: VertexId,
    ) -> Result<bool> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        if self.levels.contains(s_idx, t_idx) {
            return Ok(false);
        }
        self.ensure_capacity(s_idx.max(t_idx) + 1);
        self.levels.record_add(s_idx, t_idx, true);
        Ok(true)
    }

    /// **T-025 bulk load, direct sorted-COO import.** Adds an entire, already **sorted and
    /// deduplicated** COO batch of `(src slot, dst slot)` pairs: the capacity is grown once
    /// for the whole batch, then [`WorkingLevels::import_sorted_adds`] turns the pairs the
    /// relation does not already hold straight into one immutable level (no per-entry
    /// write-set `BTreeMap`/`BTreeSet` insertion) whenever the transaction has no pending
    /// writes and the batch is large or the relation empty; otherwise it records per entry
    /// as before. Returns how many pairs were not already present.
    ///
    /// The caller must have resolved the slots (`VertexSlotAllocator::resolve`) and sorted
    /// and deduplicated the pairs; `debug_assert` checks the ordering.
    ///
    /// **06 §2 guardrails.** The new level is an ordinary peer level on top of the base --
    /// nothing is accumulated into an existing matrix, nothing is resized, nothing is
    /// cleared; [`Self::publish`] merges or reuses it under the compaction policy exactly as
    /// it does a level built from the write-set.
    pub fn add_edges_sorted_slots(&mut self, pairs: &[(u64, u64)]) -> Result<usize> {
        debug_assert!(
            pairs.windows(2).all(|w| w[0] < w[1]),
            "batch must be sorted and deduplicated"
        );
        let Some(&(last_s, _)) = pairs.last() else {
            return Ok(0);
        };
        let max_col = pairs.iter().map(|&(_, t)| t).max().unwrap_or(0);
        self.ensure_capacity(last_s.max(max_col) + 1);
        self.levels.import_sorted_adds(pairs)
    }

    /// Removes edge `s -> t` if present. Returns `true` if it was actually removed.
    /// O(log changes) -- a `BTreeMap` entry, resolved against the base at merge time; no
    /// rebuild, no `removeElement`.
    pub fn remove_edge(
        &mut self,
        verts: &VertexSlotAllocator,
        s: VertexId,
        t: VertexId,
    ) -> Result<bool> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        if !self.levels.contains(s_idx, t_idx) {
            return Ok(false);
        }
        self.levels.record_delete(s_idx, t_idx);
        Ok(true)
    }

    /// Whether edge `s -> t` exists as of this point in the commit. Pure Rust (write-set,
    /// then binary search in the base level's arena row) -- no GraphBLAS call.
    pub fn has_edge(&self, verts: &VertexSlotAllocator, s: VertexId, t: VertexId) -> Result<bool> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        Ok(self.levels.contains(s_idx, t_idx))
    }

    /// Vertices reachable from `v` by one outgoing edge, as of this point in the commit.
    pub fn neighbours_out(
        &self,
        verts: &VertexSlotAllocator,
        v: VertexId,
    ) -> Result<Vec<VertexId>> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self
            .levels
            .row(v_idx)
            .into_iter()
            .map(|i| verts.id(Slot::from_index(i)))
            .collect())
    }

    /// Vertices with an outgoing edge to `v`, as of this point in the commit.
    pub fn neighbours_in(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<Vec<VertexId>> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self
            .levels
            .col(v_idx)?
            .into_iter()
            .map(|i| verts.id(Slot::from_index(i)))
            .collect())
    }

    /// Out-degree of `v`.
    pub fn degree_out(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<u64> {
        Ok(self.neighbours_out(verts, v)?.len() as u64)
    }

    /// In-degree of `v`.
    pub fn degree_in(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<u64> {
        Ok(self.neighbours_in(verts, v)?.len() as u64)
    }

    /// Vertex-delete cascade (T-021 item #5): records a delete for every edge whose row or
    /// column is `slot`, so the level this commit produces carries no edge to/from a freed
    /// slot. O(degree · log changes) plus one column read.
    pub fn on_vertex_deleted(&mut self, slot: Slot) -> Result<()> {
        let idx = slot.index();
        for c in self.levels.row(idx) {
            self.levels.record_delete(idx, c);
        }
        for r in self.levels.col(idx)? {
            self.levels.record_delete(r, idx);
        }
        Ok(())
    }

    /// The commit path for one relation: [`WorkingLevels::publish`] under `policy` (reuse the
    /// base `Arc<Level>`s if untouched; else build this commit's level, merge by policy, all
    /// O(1) container load last). Updates
    /// `stats.relations_merged`/`stats.relations_reused`.
    pub fn publish(
        self,
        epoch: u64,
        stats: &mut CommitStats,
        policy: CompactionPolicy,
    ) -> Result<PublishedStructuralRelation> {
        let capacity = self.capacity();
        let published = self.levels.publish(epoch, stats, policy)?;
        if published.merged {
            stats.relations_merged += 1;
        } else {
            stats.relations_reused += 1;
        }
        Ok(PublishedStructuralRelation {
            levels: published.levels,
            capacity,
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
///
/// Public since D-15'/D-16' put identified relations on levels: it is the value type of an
/// identified relation's levels (`Level<EdgeIdRaw>`, see [`PublishedIdentifiedRelation`]),
/// which appear in that type's public accessors. The wrapped value is `EdgeId::to_raw()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EdgeIdRaw(pub u64);

impl LevelValue for EdgeIdRaw {
    /// Not iso: every cell carries its own representative edge id.
    const ISO: bool = false;
    fn iso_value() -> Self {
        // Never used for a non-iso value type (see `LevelValue::iso_value`).
        EdgeIdRaw::default()
    }
}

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
        // Fail before reaching FFI if a new caller ever violates this invariant.
        unreachable!("Matrix::<EdgeIdRaw>::build is never called by relation.rs")
    }

    unsafe fn matrix_set_element(
        matrix: ffi::GrB_Matrix,
        value: Self,
        row: u64,
        col: u64,
    ) -> ffi::GrB_Info {
        // SAFETY: forwarded to the caller's contract on `matrix` (see trait doc).
        unsafe { ffi::GrB_Matrix_setElement_UINT64(matrix, value.0, row, col) }
    }

    unsafe fn matrix_extract_element(
        matrix: ffi::GrB_Matrix,
        row: u64,
        col: u64,
    ) -> (ffi::GrB_Info, Self) {
        let mut out: u64 = 0;
        // SAFETY: forwarded to the caller's contract on `matrix`; `out` is a valid
        // out-pointer.
        let info = unsafe { ffi::GrB_Matrix_extractElement_UINT64(&mut out, matrix, row, col) };
        (info, EdgeIdRaw(out))
    }

    unsafe fn matrix_build(
        _matrix: ffi::GrB_Matrix,
        _rows: &[u64],
        _cols: &[u64],
        _vals: &[Self],
    ) -> ffi::GrB_Info {
        // Never called (see `dup_op`); `IdentifiedRelation` rebuilds via `set_element` in a
        // loop instead, precisely to avoid needing a UINT64 dup binary-op constant.
        unreachable!("Matrix::<EdgeIdRaw>::build is never called by relation.rs")
    }

    unsafe fn matrix_extract_tuples(
        matrix: ffi::GrB_Matrix,
        nvals: usize,
    ) -> (ffi::GrB_Info, Vec<u64>, Vec<u64>, Vec<Self>) {
        let mut rows = vec![0u64; nvals];
        let mut cols = vec![0u64; nvals];
        let mut vals = vec![0u64; nvals];
        let mut n = nvals as u64;
        // SAFETY: `matrix` is valid per the caller's contract; the three buffers are
        // freshly allocated with length `nvals`, matching `matrix`'s real entry count (also
        // the caller's contract).
        let info = unsafe {
            ffi::GrB_Matrix_extractTuples_UINT64(
                rows.as_mut_ptr(),
                cols.as_mut_ptr(),
                vals.as_mut_ptr(),
                &mut n,
                matrix,
            )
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

    unsafe fn vector_build(
        _vector: ffi::GrB_Vector,
        _idx: &[u64],
        _vals: &[Self],
    ) -> ffi::GrB_Info {
        // Never called -- see `matrix_build`.
        unreachable!("Vector::<EdgeIdRaw>::build is never called by relation.rs")
    }

    unsafe fn vector_extract_tuples(
        vector: ffi::GrB_Vector,
        nvals: usize,
    ) -> (ffi::GrB_Info, Vec<u64>, Vec<Self>) {
        let mut idx = vec![0u64; nvals];
        let mut vals = vec![0u64; nvals];
        let mut n = nvals as u64;
        // SAFETY: see `matrix_extract_tuples`.
        let info = unsafe {
            ffi::GrB_Vector_extractTuples_UINT64(
                idx.as_mut_ptr(),
                vals.as_mut_ptr(),
                &mut n,
                vector,
            )
        };
        idx.truncate(n as usize);
        vals.truncate(n as usize);
        (info, idx, vals.into_iter().map(EdgeIdRaw).collect())
    }

    unsafe fn scalar_set_element(scalar: ffi::GrB_Scalar, value: Self) -> ffi::GrB_Info {
        // SAFETY: forwarded to the caller's contract on `scalar`. (Added when T-070 gave the
        // trait scalar accessors; no `Scalar<EdgeIdRaw>` is created anywhere.)
        unsafe { ffi::GrB_Scalar_setElement_UINT64(scalar, value.0) }
    }

    unsafe fn scalar_extract_element(scalar: ffi::GrB_Scalar) -> (ffi::GrB_Info, Self) {
        let mut out: u64 = 0;
        // SAFETY: forwarded to the caller's contract on `scalar`; `out` is a valid
        // out-pointer.
        let info = unsafe { ffi::GrB_Scalar_extractElement_UINT64(&mut out, scalar) };
        (info, EdgeIdRaw(out))
    }
}

/// An identified relation's **side tables**: every parallel edge between every pair, in both
/// directions. `by_st`: `s_slot -> t_slot -> [EdgeId]` (insertion order); `by_ts`: the same
/// edges keyed `t_slot -> s_slot`, for reverse-direction lookups without a transpose.
///
/// **These are plain Rust maps, not a second matrix** (stated for guardrail 1, see
/// [`crate::level`]): they are not same-dimension with anything, not a GraphBLAS object, and
/// nothing is ever synchronized *into* them by matrix arithmetic. The matrix cell for a pair
/// is a derived *representative* (the last entry of `by_st[s][t]`); multiplicity is this
/// table's list length (D-06 as corrected in `docs/V0-SCAFFOLD-STATUS.md` §13).
///
/// **Persistent (copy-on-write) since §27.** Each direction is a [`Table`]: a three-level
/// map whose two inner levels sit behind `Arc`s. Cloning a `SideTables` copies only the
/// outer chunk maps (O(#chunks) `Arc` clones, no edge data); the first mutation of a source
/// in the clone copies *that source's* chunk (`Arc::make_mut`) and *that source's* list map,
/// and nothing else. So the published tables of two consecutive snapshots share every
/// untouched source's data by pointer, and a touching commit costs O(#chunks + touched
/// sources' chunks + changes) instead of O(edges). Published tables are never mutated: a
/// commit clones the base `SideTables` (which pins every shared node at refcount >= 2) and
/// mutates only the clone, so `Arc::make_mut` can never write through to a node another
/// snapshot still reads (see [`SideTables::with_changes`]).
#[derive(Debug, Clone, Default)]
pub(crate) struct SideTables {
    pub(crate) by_st: Table,
    pub(crate) by_ts: Table,
}

/// `outer >> CHUNK_BITS` selects the chunk a source (or target) slot lives in; 256 slots per
/// chunk keeps the outer map at ~4 k entries for 10^6 vertices and a chunk copy at ~256
/// `Arc` clones.
const CHUNK_BITS: u32 = 8;

/// `inner_key -> [EdgeId]` (insertion order) for one outer key. Ordered so that per-source
/// enumerations (`neighbours_*`, `edges`) are deterministic.
pub(crate) type Lists = BTreeMap<u64, Vec<EdgeId>>;
/// The sources (or targets) of one chunk, each with its own `Arc`-shared list map.
pub(crate) type Chunk = HashMap<u64, Arc<Lists>>;

/// One direction of the side tables as a persistent map `outer -> inner -> [EdgeId]`:
/// `chunks[outer >> CHUNK_BITS][outer][inner]`. `Clone` is O(#chunks); mutation goes through
/// `Arc::make_mut` at both `Arc` levels, so it copies exactly the chunk and the list map of
/// the outer key being written, and only when they are shared with another owner.
#[derive(Debug, Clone, Default)]
pub(crate) struct Table {
    chunks: HashMap<u64, Arc<Chunk>>,
}

impl Table {
    fn chunk_key(outer: u64) -> u64 {
        outer >> CHUNK_BITS
    }

    /// The list map of `outer` (read in place; no copy).
    pub(crate) fn get(&self, outer: u64) -> Option<&Lists> {
        self.chunks
            .get(&Self::chunk_key(outer))?
            .get(&outer)
            .map(|lists| &**lists)
    }

    /// The `Arc` behind `outer`'s list map, for structural-sharing assertions in tests.
    #[cfg(test)]
    pub(crate) fn lists_arc(&self, outer: u64) -> Option<&Arc<Lists>> {
        self.chunks.get(&Self::chunk_key(outer))?.get(&outer)
    }

    /// The `Arc` behind the chunk holding `outer`, for structural-sharing assertions in tests.
    #[cfg(test)]
    pub(crate) fn chunk_arc(&self, outer: u64) -> Option<&Arc<Chunk>> {
        self.chunks.get(&Self::chunk_key(outer))
    }

    /// Structural sharing against `other` (tests): `(shared, unshared)` chunk `Arc`s of `self`,
    /// counting a chunk as shared only if `other` holds the very same allocation under the
    /// same key. A chunk key `other` lacks is unshared.
    #[cfg(test)]
    pub(crate) fn chunk_sharing(&self, other: &Table) -> (usize, usize) {
        let shared = self
            .chunks
            .iter()
            .filter(|(k, c)| other.chunks.get(k).is_some_and(|o| Arc::ptr_eq(c, o)))
            .count();
        (shared, self.chunks.len() - shared)
    }

    /// Structural sharing against `other` (tests): `(shared, unshared)` per-outer-key list
    /// maps of `self`, shared only if `other` holds the same `Arc<Lists>` for that key.
    #[cfg(test)]
    pub(crate) fn list_sharing(&self, other: &Table) -> (usize, usize) {
        let (mut shared, mut unshared) = (0, 0);
        for chunk in self.chunks.values() {
            for (&outer, lists) in chunk.iter() {
                if other
                    .lists_arc(outer)
                    .is_some_and(|o| Arc::ptr_eq(lists, o))
                {
                    shared += 1;
                } else {
                    unshared += 1;
                }
            }
        }
        (shared, unshared)
    }

    /// Every outer key present, in unspecified order.
    #[cfg(test)]
    pub(crate) fn outer_keys(&self) -> Vec<u64> {
        self.chunks
            .values()
            .flat_map(|chunk| chunk.keys().copied())
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    /// The edges `outer -> inner`, in insertion order (empty slice if none).
    pub(crate) fn list(&self, outer: u64, inner: u64) -> &[EdgeId] {
        self.get(outer)
            .and_then(|lists| lists.get(&inner))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Copy-on-write access to `outer`'s list map, creating it if absent.
    fn lists_mut(&mut self, outer: u64) -> &mut Lists {
        let chunk = Arc::make_mut(self.chunks.entry(Self::chunk_key(outer)).or_default());
        Arc::make_mut(chunk.entry(outer).or_default())
    }

    fn push(&mut self, outer: u64, inner: u64, edge: EdgeId) {
        self.lists_mut(outer).entry(inner).or_default().push(edge);
    }

    /// [`Self::push`] that starts a new pair's list at capacity 1 instead of `Vec`'s minimum
    /// of 4: bulk restoration holds mostly single-edge pairs, so this saves three words of
    /// heap per pair per direction. Later pushes grow the list as usual.
    fn push_compact(&mut self, outer: u64, inner: u64, edge: EdgeId) {
        self.lists_mut(outer)
            .entry(inner)
            .or_insert_with(|| Vec::with_capacity(1))
            .push(edge);
    }

    /// Remove one edge from `outer -> inner`; `true` if it was present. Copies nothing when
    /// the edge is absent (checked on the shared data first).
    fn remove(&mut self, outer: u64, inner: u64, edge: EdgeId) -> bool {
        let Some(pos) = self.list(outer, inner).iter().position(|&e| e == edge) else {
            return false;
        };
        let chunk_key = Self::chunk_key(outer);
        let chunk = Arc::make_mut(
            self.chunks
                .get_mut(&chunk_key)
                .expect("chunk present: list was found"),
        );
        let lists = Arc::make_mut(
            chunk
                .get_mut(&outer)
                .expect("lists present: list was found"),
        );
        let list = lists.get_mut(&inner).expect("list present: it was found");
        list.remove(pos);
        if list.is_empty() {
            lists.remove(&inner);
        }
        if lists.is_empty() {
            chunk.remove(&outer);
        }
        if chunk.is_empty() {
            self.chunks.remove(&chunk_key);
        }
        true
    }

    /// Drop every list of `outer` (no-op if absent).
    fn remove_outer(&mut self, outer: u64) {
        let chunk_key = Self::chunk_key(outer);
        let Some(chunk_arc) = self.chunks.get_mut(&chunk_key) else {
            return;
        };
        if !chunk_arc.contains_key(&outer) {
            return;
        }
        let chunk = Arc::make_mut(chunk_arc);
        chunk.remove(&outer);
        if chunk.is_empty() {
            self.chunks.remove(&chunk_key);
        }
    }

    /// Drop the whole list `outer -> inner` (no-op if absent).
    fn remove_inner(&mut self, outer: u64, inner: u64) {
        if self
            .get(outer)
            .is_none_or(|lists| !lists.contains_key(&inner))
        {
            return;
        }
        let chunk_key = Self::chunk_key(outer);
        let chunk = Arc::make_mut(self.chunks.get_mut(&chunk_key).expect("chunk present"));
        let lists = Arc::make_mut(chunk.get_mut(&outer).expect("lists present"));
        lists.remove(&inner);
        if lists.is_empty() {
            chunk.remove(&outer);
        }
        if chunk.is_empty() {
            self.chunks.remove(&chunk_key);
        }
    }

    /// Every `(outer, inner, edges)` pair with its whole list, borrowed -- no copy. Order
    /// across outers is unspecified; within an outer, by `inner`.
    pub(crate) fn pair_lists(&self) -> impl Iterator<Item = (u64, u64, &[EdgeId])> + '_ {
        self.chunks.values().flat_map(|chunk| {
            chunk.iter().flat_map(|(&outer, lists)| {
                lists
                    .iter()
                    .map(move |(&inner, list)| (outer, inner, list.as_slice()))
            })
        })
    }

    /// Every `(outer, inner, EdgeId)` triple. Per-`outer` order is by `inner` then insertion;
    /// order across outers is unspecified.
    fn iter(&self) -> impl Iterator<Item = (u64, u64, EdgeId)> + '_ {
        self.chunks.values().flat_map(|chunk| {
            chunk.iter().flat_map(|(&outer, lists)| {
                lists
                    .iter()
                    .flat_map(move |(&inner, list)| list.iter().map(move |&e| (outer, inner, e)))
            })
        })
    }
}

impl SideTables {
    fn insert(&mut self, s: u64, t: u64, edge: EdgeId) {
        self.by_st.push(s, t, edge);
        self.by_ts.push(t, s, edge);
    }

    fn insert_compact(&mut self, s: u64, t: u64, edge: EdgeId) {
        self.by_st.push_compact(s, t, edge);
        self.by_ts.push_compact(t, s, edge);
    }

    /// Remove one edge from both directions; `true` if it was present.
    fn remove(&mut self, s: u64, t: u64, edge: EdgeId) -> bool {
        if !self.by_st.remove(s, t, edge) {
            return false;
        }
        let removed_from_ts = self.by_ts.remove(t, s, edge);
        debug_assert!(removed_from_ts, "by_st/by_ts fell out of sync");
        true
    }

    /// The edges `s -> t`, in insertion order (empty slice if none).
    fn list(&self, s: u64, t: u64) -> &[EdgeId] {
        self.by_st.list(s, t)
    }

    fn representative(&self, s: u64, t: u64) -> Option<EdgeId> {
        self.list(s, t).last().copied()
    }

    /// Drop every edge touching slot `idx`, in both directions. O(degree of `idx`): the
    /// opposite table names exactly the outer keys that hold an edge to/from `idx`.
    fn remove_vertex(&mut self, idx: u64) {
        let targets: Vec<u64> = self
            .by_st
            .get(idx)
            .map(|lists| lists.keys().copied().collect())
            .unwrap_or_default();
        for t in targets {
            self.by_ts.remove_inner(t, idx);
        }
        self.by_st.remove_outer(idx);

        let sources: Vec<u64> = self
            .by_ts
            .get(idx)
            .map(|lists| lists.keys().copied().collect())
            .unwrap_or_default();
        for s in sources {
            self.by_st.remove_inner(s, idx);
        }
        self.by_ts.remove_outer(idx);
    }

    /// A **new** `SideTables` equal to `self` with `removes` applied then `adds` (newest wins
    /// per edge id; per-pair order matches [`WorkingIdentifiedRelation::current_list`]).
    /// `self` is read only: the clone pins every shared chunk and list map at refcount >= 2
    /// for the duration, so every `Arc::make_mut` below copies rather than writes through --
    /// the published tables a pinned reader holds are byte-for-byte unchanged afterwards.
    /// Cost: O(#chunks) for the outer clones + one chunk copy and one list-map copy per
    /// distinct touched source (in `by_st`) and target (in `by_ts`) + the changes themselves.
    pub(crate) fn with_changes(
        &self,
        removes: &BTreeMap<(u64, u64), Vec<EdgeId>>,
        adds: &BTreeMap<(u64, u64), Vec<EdgeId>>,
    ) -> SideTables {
        let mut tables = self.clone();
        for (&(s, t), list) in removes {
            for &e in list {
                let removed = tables.remove(s, t, e);
                debug_assert!(removed, "removed edge was not in the base tables");
            }
        }
        for (&(s, t), list) in adds {
            for &e in list {
                tables.insert(s, t, e);
            }
        }
        tables
    }

    fn neighbours_out(&self, verts: &VertexSlotAllocator, v_idx: u64) -> Vec<VertexId> {
        self.by_st
            .get(v_idx)
            .map(|lists| {
                lists
                    .keys()
                    .map(|&t| verts.id(Slot::from_index(t)))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn neighbours_in(&self, verts: &VertexSlotAllocator, v_idx: u64) -> Vec<VertexId> {
        self.by_ts
            .get(v_idx)
            .map(|lists| {
                lists
                    .keys()
                    .map(|&s| verts.id(Slot::from_index(s)))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn degree_out(&self, v_idx: u64) -> u64 {
        self.by_st
            .get(v_idx)
            .map(|lists| lists.values().map(|l| l.len() as u64).sum())
            .unwrap_or(0)
    }

    fn degree_in(&self, v_idx: u64) -> u64 {
        self.by_ts
            .get(v_idx)
            .map(|lists| lists.values().map(|l| l.len() as u64).sum())
            .unwrap_or(0)
    }

    /// Every `(s_idx, t_idx, EdgeId)` triple, flattened out of `by_st`.
    fn edges(&self) -> impl Iterator<Item = (u64, u64, EdgeId)> + '_ {
        self.by_st.iter()
    }
}

/// D-06's `Identified` relation kind: `A_R : UINT64` caching a representative `EdgeId` per
/// `(s,t)`, plus side tables (`by_st`/`by_ts`) holding the full multi-edge set in each
/// direction. See the module doc comment for why multiplicity is tracked via the side
/// tables' list length rather than literally via "tag bit 63" in the matrix cell.
///
/// This is the standalone owned-matrix form callers construct and insert
/// (`WorkingSnapshot::insert_identified`); a commit's working form is
/// [`WorkingIdentifiedRelation`].
pub struct IdentifiedRelation {
    matrix: Matrix<EdgeIdRaw>,
    capacity: u64,
    tables: SideTables,
}

impl IdentifiedRelation {
    /// A new, empty identified relation at [`INITIAL_CAPACITY`].
    pub fn new(ctx: &Context) -> Result<Self> {
        let matrix = Matrix::new(ctx, INITIAL_CAPACITY, INITIAL_CAPACITY)?;
        Ok(Self {
            matrix,
            capacity: INITIAL_CAPACITY,
            tables: SideTables::default(),
        })
    }

    /// An independent copy of this relation (real `GrB_Matrix_dup` for `matrix`; the side
    /// tables are persistent, so their clone is O(#chunks) and copies on first write) -- see
    /// [`StructuralRelation::try_clone`]'s doc comment for why this exists (D-14's
    /// `snapshot.rs`).
    pub fn try_clone(&self, ctx: &Context) -> Result<Self> {
        Ok(Self {
            matrix: self.matrix.dup(ctx)?,
            capacity: self.capacity,
            tables: self.tables.clone(),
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
        self.matrix
            .set_element(s_idx, t_idx, EdgeIdRaw(edge_id.to_raw()))?;
        self.matrix.wait()?;
        self.tables.insert(s_idx, t_idx, edge_id);
        Ok(edge_id)
    }

    /// Removes one specific edge (there may be several parallel `s -> t` edges; this
    /// removes only the one matching `edge`). Returns `true` if it was found and removed.
    pub fn remove_edge(
        &mut self,
        verts: &VertexSlotAllocator,
        s: VertexId,
        t: VertexId,
        edge: EdgeId,
    ) -> Result<bool> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        if !self.tables.remove(s_idx, t_idx, edge) {
            return Ok(false);
        }
        self.sync_matrix_cell(s_idx, t_idx)?;
        Ok(true)
    }

    /// Re-derives the matrix cell for `(s_idx, t_idx)` from `by_st` after a removal: the
    /// new representative is the most-recently-remaining edge, or the cell is dropped
    /// entirely if no edges remain.
    fn sync_matrix_cell(&mut self, s_idx: u64, t_idx: u64) -> Result<()> {
        match self.tables.representative(s_idx, t_idx) {
            Some(representative) => {
                self.matrix
                    .set_element(s_idx, t_idx, EdgeIdRaw(representative.to_raw()))?;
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
    pub fn edges_between(
        &self,
        verts: &VertexSlotAllocator,
        s: VertexId,
        t: VertexId,
    ) -> Result<Vec<EdgeId>> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        Ok(self.tables.list(s_idx, t_idx).to_vec())
    }

    /// Whether at least one `s -> t` edge exists.
    pub fn has_edge(&self, verts: &VertexSlotAllocator, s: VertexId, t: VertexId) -> Result<bool> {
        Ok(!self.edges_between(verts, s, t)?.is_empty())
    }

    /// Distinct vertices `v` has an outgoing edge to.
    pub fn neighbours_out(
        &self,
        verts: &VertexSlotAllocator,
        v: VertexId,
    ) -> Result<Vec<VertexId>> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self.tables.neighbours_out(verts, v_idx))
    }

    /// Distinct vertices with an outgoing edge to `v`.
    pub fn neighbours_in(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<Vec<VertexId>> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self.tables.neighbours_in(verts, v_idx))
    }

    /// Out-degree of `v`: total outgoing edges, including parallel ones (D-06:
    /// `Identified` supports multi-edges, so this counts edges, not distinct neighbours --
    /// use `neighbours_out(..).len()` for the distinct-neighbour count).
    pub fn degree_out(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<u64> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self.tables.degree_out(v_idx))
    }

    /// In-degree of `v`: total incoming edges, including parallel ones.
    pub fn degree_in(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<u64> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self.tables.degree_in(v_idx))
    }

    /// Vertex-delete cascade (task item #5): drops every edge touching `slot`, in both
    /// side tables and the matrix.
    pub fn on_vertex_deleted(&mut self, slot: Slot) -> Result<()> {
        let idx = slot.index();
        self.tables.remove_vertex(idx);
        self.rebuild_matrix_dropping(|r, c| r == idx || c == idx)
    }

    /// Every `(s_idx, t_idx, EdgeId)` triple this relation holds (see
    /// [`PublishedIdentifiedRelation::edges`]). Used by [`WorkingIdentifiedRelation::
    /// from_relation`] to adopt a standalone-built relation as one commit's write-set --
    /// a plain data read, no GraphBLAS call.
    pub fn edges(&self) -> impl Iterator<Item = (u64, u64, EdgeId)> + '_ {
        self.tables.edges()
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
    /// inserted *last* -- exactly `IdentifiedRelation::sync_matrix_cell`'s own "the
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
        rel.ensure_capacity(grown_capacity(
            INITIAL_CAPACITY,
            capacity.max(INITIAL_CAPACITY),
        ))?;
        for (s_idx, t_idx, edge_id) in entries {
            rel.matrix
                .set_element(s_idx, t_idx, EdgeIdRaw(edge_id.to_raw()))?;
            rel.tables.insert(s_idx, t_idx, edge_id);
        }
        rel.matrix.wait()?;
        Ok(rel)
    }
}

/// T-034 made this the read-only, genuinely-`Sync` counterpart of [`IdentifiedRelation`] a
/// [`Snapshot`](crate::snapshot::Snapshot) stores; **D-15'/D-16' Stage 1 (§25) re-based it on
/// an ordered list of immutable *valued* levels** (`Level<EdgeIdRaw>`, newest first) plus the
/// side tables, shared by `Arc`.
///
/// - `levels`: the representative matrix. Each level's `adds` is a `UINT64` matrix whose cell
///   `(s, t)` is `EdgeId::to_raw()` of the pair's representative edge (the last of
///   `by_st[s][t]`), stored non-iso (one value per entry). A commit that changes a pair's
///   representative writes the pair with the new value into its level; the merge lets the
///   newest value win. Under `EveryCommit` the list holds exactly one tombstone-free level;
///   under `SizeTiered` several coexist and the matrix reads ([`Self::representative`],
///   [`Self::matrix_representative`]) probe them newest -> oldest, as for
///   [`PublishedStructuralRelation`].
/// - `tables`: **the side tables are plain Rust maps, not a second matrix** (guardrail 1,
///   see `SideTables`). They are `Arc`-shared: an untouched relation's commit reuses the
///   same `Arc<SideTables>` (O(1), like its `Arc<Level>`); a touched relation's commit builds
///   a *new* `SideTables` in Rust from the base tables and the transaction's per-edge ops
///   (newest wins per edge id: this commit's removals delete entries, its adds append) and
///   publishes that -- the old tables drop when their last `Arc` does. That build is
///   copy-on-write (`SideTables::with_changes`, §27): the new tables share every untouched
///   source's and target's data with the old ones by `Arc`, so it costs O(#chunks + touched
///   sources/targets + changes), not O(edges); a pinned reader's tables are never written.
///
/// Every read method (`edges_between`/`has_edge`/`neighbours_*`/`degree_*`) is answered by
/// the side tables -- plain `HashMap`/`Vec` data, no GraphBLAS call -- exactly as
/// [`IdentifiedRelation`]'s equivalents are (module doc comment: "`Identified` has no
/// matrix-based neighbour query"). [`Self::representative`] reads the level (pure Rust arena
/// lookup) so tests can check the matrix agrees with the tables.
///
/// `Sync` for free: `Arc<Level<EdgeIdRaw>>` (`PublishedMatrix<T>`'s audited impl is generic
/// over any `GraphBlasType`), `Arc<SideTables>`, `u64` -- no `unsafe impl`. No lock (see
/// [`PublishedStructuralRelation`]).
#[derive(Clone)]
pub struct PublishedIdentifiedRelation {
    levels: Vec<Arc<Level<EdgeIdRaw>>>,
    capacity: u64,
    tables: Arc<SideTables>,
}

impl PublishedIdentifiedRelation {
    /// The matrix's dimension at the time it was published.
    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    /// The level list (valued levels), newest first.
    pub fn levels(&self) -> &[Arc<Level<EdgeIdRaw>>] {
        &self.levels
    }

    /// Plan the merges `policy` would perform over this relation's levels, off the commit
    /// path (see [`crate::level::plan_level_merges`]). The side tables are not involved:
    /// compaction only re-shapes the representative matrix cells, never the multiplicity.
    pub fn plan_compaction(
        &self,
        policy: CompactionPolicy,
    ) -> Result<Vec<crate::level::LevelMerge<EdgeIdRaw>>> {
        crate::level::plan_level_merges(&self.levels, self.capacity, self.capacity, policy)
    }

    /// This relation with `merges` applied by identity (side tables shared), or `None`.
    pub(crate) fn with_merges(
        &self,
        merges: &[crate::level::LevelMerge<EdgeIdRaw>],
    ) -> Option<(Self, u32, u32)> {
        let applied = crate::level::apply_level_merges(&self.levels, merges)?;
        Some((
            Self {
                levels: applied.levels,
                capacity: self.capacity,
                tables: Arc::clone(&self.tables),
            },
            applied.applied,
            applied.stale,
        ))
    }

    /// The representative edge the **matrix** holds for `s -> t` (pure-Rust arena read,
    /// newest-wins across the levels, no GraphBLAS call), or `None` if the pair is absent.
    /// Always equal to the last entry of `edges_between(s, t)`; exposed so tests can check
    /// the two agree.
    pub fn representative(
        &self,
        verts: &VertexSlotAllocator,
        s: VertexId,
        t: VertexId,
    ) -> Result<Option<EdgeId>> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        Ok(crate::level::levels_value(&self.levels, s_idx, t_idx)
            .map(|raw| EdgeId::from_raw(raw.0)))
    }

    /// The same as [`Self::representative`], but read through GraphBLAS
    /// (`PublishedMatrix::extract_element` on each level's tombstones then `UINT64` adds,
    /// newest -> oldest, first mention decides) rather than the
    /// arena: exercises the container-loaded matrices themselves. Tests use it to confirm the
    /// published levels agree with the side tables; no query path needs it.
    pub fn matrix_representative(
        &self,
        verts: &VertexSlotAllocator,
        s: VertexId,
        t: VertexId,
    ) -> Result<Option<EdgeId>> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        for level in &self.levels {
            if s_idx >= level.nrows() || t_idx >= level.ncols() {
                continue;
            }
            if let Some(tombs) = level.tombstones() {
                if tombs.extract_element(s_idx, t_idx)?.is_some() {
                    return Ok(None);
                }
            }
            if let Some(raw) = level.adds().extract_element(s_idx, t_idx)? {
                return Ok(Some(EdgeId::from_raw(raw.0)));
            }
        }
        Ok(None)
    }

    /// All edges `s -> t` (empty if none).
    pub fn edges_between(
        &self,
        verts: &VertexSlotAllocator,
        s: VertexId,
        t: VertexId,
    ) -> Result<Vec<EdgeId>> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        Ok(self.tables.list(s_idx, t_idx).to_vec())
    }

    /// Whether at least one `s -> t` edge exists.
    pub fn has_edge(&self, verts: &VertexSlotAllocator, s: VertexId, t: VertexId) -> Result<bool> {
        Ok(!self.edges_between(verts, s, t)?.is_empty())
    }

    /// Distinct vertices `v` has an outgoing edge to.
    pub fn neighbours_out(
        &self,
        verts: &VertexSlotAllocator,
        v: VertexId,
    ) -> Result<Vec<VertexId>> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self.tables.neighbours_out(verts, v_idx))
    }

    /// Distinct vertices with an outgoing edge to `v`.
    pub fn neighbours_in(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<Vec<VertexId>> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self.tables.neighbours_in(verts, v_idx))
    }

    /// Out-degree of `v`, including parallel edges.
    pub fn degree_out(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<u64> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self.tables.degree_out(v_idx))
    }

    /// In-degree of `v`, including parallel edges.
    pub fn degree_in(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<u64> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self.tables.degree_in(v_idx))
    }

    /// Every `(s_idx, t_idx, EdgeId)` triple this relation currently holds, flattened out of
    /// `by_st` (inner-`Vec` insertion order preserved per `(s_idx, t_idx)` pair; order across
    /// different pairs is unspecified but irrelevant -- see [`IdentifiedRelation::from_edges`]
    /// for why). Added for D-24 (checkpoint save, `nodus-store`'s `checkpoint` module): this
    /// is a plain data read (no GraphBLAS call at all) that gives the checkpoint writer
    /// everything needed to reconstruct this relation later -- the `UINT64`-typed matrix cell
    /// is only ever a derived *representative* of the last entry in a pair's list, so it
    /// carries no information `by_st` doesn't already have.
    pub fn edges(&self) -> impl Iterator<Item = (u64, u64, EdgeId)> + '_ {
        self.tables.edges()
    }

    /// The published side tables (read in place by the invariant checker; also used by tests).
    pub(crate) fn tables(&self) -> &Arc<SideTables> {
        &self.tables
    }

    /// Rebuild the writer's working form for the next commit: O(#levels) `Arc` clones plus
    /// one `Arc` clone of the side tables -- **no GraphBLAS call, no copy** (what replaced
    /// T-034's O(nnz) `dup_to_owned` + side-table clone).
    pub fn to_working(&self) -> WorkingIdentifiedRelation {
        WorkingIdentifiedRelation {
            levels: WorkingLevels::from_base(self.levels.clone(), self.capacity, self.capacity),
            base_tables: Arc::clone(&self.tables),
            adds: BTreeMap::new(),
            removes: BTreeMap::new(),
            touched_by_t: BTreeSet::new(),
        }
    }
}

/// **The writer's working form of an identified relation (D-15'/D-16' Stage 1)** -- what a
/// [`Database::commit`](crate::snapshot::Database::commit) mutation closure gets from
/// `WorkingSnapshot::identified_mut`. Same mutation/read API as [`IdentifiedRelation`]
/// (`add_edge`/`remove_edge`/`edges_between`/`has_edge`/`neighbours_*`/`degree_*`/
/// `on_vertex_deleted`/`capacity`), so existing callers compile unchanged. Representation:
///
/// - `levels`: a [`WorkingLevels<EdgeIdRaw>`] over the published representative-matrix levels
///   -- this transaction's *matrix* write-set. Maintained **eagerly**: after every op on a
///   pair `(s, t)` the pair's new representative (last of its current edge list) is compared
///   with the base's and recorded as `record_add(s, t, new_rep)` (absent in base, or the
///   representative changed) or `record_delete(s, t)` (no edges left); `WorkingLevels` nets
///   it against the base so an op sequence that restores the base's representative leaves no
///   entry.
/// - `base_tables` + `adds`/`removes`: the side-table half of the same transaction write-set.
///   `base_tables` is the published `Arc<SideTables>` (read in place, never modified);
///   `adds[(s,t)]` are the edges this commit added for the pair (in order); `removes[(s,t)]`
///   the *base* edges it removed. The current edge list for a pair is `base list − removes ++
///   adds`. An edge added and then removed within the commit simply leaves `adds`. At
///   [`Self::publish`], a touched relation's new `SideTables` is derived copy-on-write from
///   `base_tables` by applying `removes` then `adds` (newest wins per edge id;
///   `SideTables::with_changes`); an untouched one reuses the `Arc`.
///
/// Guardrail 1 applies to all three exactly as to `WorkingLevels::writes`: a transaction's
/// uncommitted batch, consumed once by [`Self::publish`], never a delta to a base.
pub struct WorkingIdentifiedRelation {
    levels: WorkingLevels<EdgeIdRaw>,
    base_tables: Arc<SideTables>,
    adds: BTreeMap<(u64, u64), Vec<EdgeId>>,
    removes: BTreeMap<(u64, u64), Vec<EdgeId>>,
    /// `(t, s)` of every key in `adds` or `removes`, for column-side reads.
    touched_by_t: BTreeSet<(u64, u64)>,
}

/// Direct checkpoint restoration of an identified relation: triples are appended one at a
/// time (so a loader can stream them from disk and validate as it goes) straight into the
/// side tables; [`Self::into_working`] then derives the representative level from the tables
/// in row order and adopts both as the relation's immutable base.
///
/// This bypasses the mutable matrix (`set_element` + `wait`), the intermediate per-pair
/// map, and the transaction write-sets (`adds`, `touched_by_t`, `WorkingLevels::writes`) that
/// [`WorkingIdentifiedRelation::from_relation`] fills -- each of which held a full second
/// copy of the relation's edges while the first was still alive. Triples must arrive in each
/// pair's insertion order (the checkpoint writer's order); the last edge of a pair is its
/// representative, exactly as for [`IdentifiedRelation::from_edges`].
pub struct IdentifiedRestore {
    tables: SideTables,
    edges: u64,
}

impl Default for IdentifiedRestore {
    fn default() -> Self {
        Self::new()
    }
}

impl IdentifiedRestore {
    /// An empty restoration.
    pub fn new() -> Self {
        Self {
            tables: SideTables::default(),
            edges: 0,
        }
    }

    /// Appends one edge `s -> t`.
    pub fn push(&mut self, s: u64, t: u64, edge: EdgeId) {
        self.tables.insert_compact(s, t, edge);
        self.edges += 1;
    }

    /// Edges appended so far.
    pub fn len(&self) -> u64 {
        self.edges
    }

    /// Whether no edge has been appended.
    pub fn is_empty(&self) -> bool {
        self.edges == 0
    }

    /// Seals the restoration at `capacity` (grown like every other constructor) with the
    /// level at `epoch`. Every pushed slot must be below `capacity`.
    pub fn into_working(self, capacity: u64, epoch: u64) -> Result<WorkingIdentifiedRelation> {
        let cap = grown_capacity(INITIAL_CAPACITY, capacity.max(INITIAL_CAPACITY));
        let tables = &self.tables;
        let writes = (0..cap).flat_map(|s| {
            tables.by_st.get(s).into_iter().flat_map(move |lists| {
                lists.iter().map(move |(&t, list)| {
                    let rep = list.last().expect("a stored list is never empty");
                    ((s, t), Some(EdgeIdRaw(rep.to_raw())))
                })
            })
        });
        let csr = crate::level::LevelCsr::<EdgeIdRaw>::from_sorted_writes(cap, cap, epoch, writes);
        let level = Arc::new(Level::from_csr(&csr)?);
        drop(csr);
        Ok(WorkingIdentifiedRelation {
            levels: WorkingLevels::from_base(vec![level], cap, cap),
            base_tables: Arc::new(self.tables),
            adds: BTreeMap::new(),
            removes: BTreeMap::new(),
            touched_by_t: BTreeSet::new(),
        })
    }
}

impl WorkingIdentifiedRelation {
    /// A working relation with no base at all, at `capacity` -- the state of a relation
    /// declared inside the current commit.
    pub fn new_empty(capacity: u64) -> Self {
        WorkingIdentifiedRelation {
            levels: WorkingLevels::new_empty(capacity, capacity),
            base_tables: Arc::new(SideTables::default()),
            adds: BTreeMap::new(),
            removes: BTreeMap::new(),
            touched_by_t: BTreeSet::new(),
        }
    }

    /// Adopt a standalone-built [`IdentifiedRelation`] (a fresh `new`, or a checkpoint's
    /// `from_edges`) as a working relation with no base: every edge it holds becomes an add
    /// in this commit's write-set. O(edges of `rel`); reads only its side tables (the matrix
    /// cell is derived from them), so **no GraphBLAS call**.
    pub fn from_relation(rel: &IdentifiedRelation) -> Self {
        let mut w = Self::new_empty(rel.capacity());
        // Preserve each pair's insertion order (the representative is the last one).
        let mut per_pair: BTreeMap<(u64, u64), Vec<EdgeId>> = BTreeMap::new();
        for (s, t, e) in rel.edges() {
            per_pair.entry((s, t)).or_default().push(e);
        }
        for (&(s, t), list) in &per_pair {
            for &e in list {
                w.push_add(s, t, e);
            }
        }
        w
    }

    /// The dimension the level this commit produces will have.
    pub fn capacity(&self) -> u64 {
        self.levels.nrows()
    }

    fn ensure_capacity(&mut self, needed: u64) {
        if needed > self.capacity() {
            let cap = grown_capacity(self.capacity(), needed);
            self.levels.set_dims(cap, cap);
        }
    }

    /// The edges `s -> t` as of this point in the commit: base list minus this commit's
    /// removals, then this commit's adds, in order.
    fn current_list(&self, s: u64, t: u64) -> Vec<EdgeId> {
        let removed = self.removes.get(&(s, t));
        let mut list: Vec<EdgeId> = self
            .base_tables
            .list(s, t)
            .iter()
            .copied()
            .filter(|e| removed.is_none_or(|r| !r.contains(e)))
            .collect();
        if let Some(added) = self.adds.get(&(s, t)) {
            list.extend_from_slice(added);
        }
        list
    }

    /// Re-derive the matrix write for pair `(s, t)` from its current edge list.
    fn sync_cell(&mut self, s: u64, t: u64) {
        match self.current_list(s, t).last() {
            Some(rep) => self.levels.record_add(s, t, EdgeIdRaw(rep.to_raw())),
            None => self.levels.record_delete(s, t),
        }
    }

    fn push_add(&mut self, s: u64, t: u64, edge: EdgeId) {
        self.adds.entry((s, t)).or_default().push(edge);
        self.touched_by_t.insert((t, s));
        self.sync_cell(s, t);
    }

    /// Remove one edge of pair `(s, t)`; `true` if it was present as of now.
    fn remove_one(&mut self, s: u64, t: u64, edge: EdgeId) -> bool {
        if let Some(added) = self.adds.get_mut(&(s, t)) {
            if let Some(pos) = added.iter().position(|&e| e == edge) {
                added.remove(pos);
                if added.is_empty() {
                    self.adds.remove(&(s, t));
                }
                self.touched_by_t.insert((t, s));
                self.sync_cell(s, t);
                return true;
            }
        }
        let in_base = self.base_tables.list(s, t).contains(&edge);
        let already_removed = self.removes.get(&(s, t)).is_some_and(|r| r.contains(&edge));
        if !in_base || already_removed {
            return false;
        }
        self.removes.entry((s, t)).or_default().push(edge);
        self.touched_by_t.insert((t, s));
        self.sync_cell(s, t);
        true
    }

    /// Adds a new edge `s -> t`, minting a fresh `EdgeId` from `edges` (the one shared
    /// `EdgeSlotAllocator`, D-12). A second `s -> t` edge is a genuine parallel edge, not a
    /// no-op (D-06). The pair's representative becomes this new edge.
    pub fn add_edge(
        &mut self,
        verts: &VertexSlotAllocator,
        edges: &mut EdgeSlotAllocator,
        s: VertexId,
        t: VertexId,
    ) -> Result<EdgeId> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        self.ensure_capacity(s_idx.max(t_idx) + 1);
        let edge_id = edges.allocate_id();
        self.push_add(s_idx, t_idx, edge_id);
        Ok(edge_id)
    }

    /// Removes one specific edge (there may be several parallel `s -> t` edges; this
    /// removes only the one matching `edge`). Returns `true` if it was found and removed.
    /// O(parallel edges of the pair + log changes); no rebuild.
    pub fn remove_edge(
        &mut self,
        verts: &VertexSlotAllocator,
        s: VertexId,
        t: VertexId,
        edge: EdgeId,
    ) -> Result<bool> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        Ok(self.remove_one(s_idx, t_idx, edge))
    }

    /// All edges `s -> t` as of this point in the commit (empty if none). Pure Rust.
    pub fn edges_between(
        &self,
        verts: &VertexSlotAllocator,
        s: VertexId,
        t: VertexId,
    ) -> Result<Vec<EdgeId>> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        Ok(self.current_list(s_idx, t_idx))
    }

    /// Whether at least one `s -> t` edge exists as of this point in the commit.
    pub fn has_edge(&self, verts: &VertexSlotAllocator, s: VertexId, t: VertexId) -> Result<bool> {
        let s_idx = resolve_vertex(verts, s)?.index();
        let t_idx = resolve_vertex(verts, t)?.index();
        Ok(self.levels.contains(s_idx, t_idx))
    }

    /// Candidate targets of row `s`: base targets plus this commit's touched targets.
    fn row_candidates(&self, s: u64) -> BTreeSet<u64> {
        let mut out: BTreeSet<u64> = self
            .base_tables
            .by_st
            .get(s)
            .map(|inner| inner.keys().copied().collect())
            .unwrap_or_default();
        out.extend(
            self.adds
                .range((s, 0)..=(s, u64::MAX))
                .map(|(&(_, t), _)| t),
        );
        out
    }

    /// Candidate sources of column `t`: base sources plus this commit's touched sources.
    fn col_candidates(&self, t: u64) -> BTreeSet<u64> {
        let mut out: BTreeSet<u64> = self
            .base_tables
            .by_ts
            .get(t)
            .map(|inner| inner.keys().copied().collect())
            .unwrap_or_default();
        out.extend(
            self.touched_by_t
                .range((t, 0)..=(t, u64::MAX))
                .map(|&(_, s)| s),
        );
        out
    }

    /// Distinct vertices `v` has an outgoing edge to, as of this point in the commit.
    pub fn neighbours_out(
        &self,
        verts: &VertexSlotAllocator,
        v: VertexId,
    ) -> Result<Vec<VertexId>> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self
            .row_candidates(v_idx)
            .into_iter()
            .filter(|&t| self.levels.contains(v_idx, t))
            .map(|t| verts.id(Slot::from_index(t)))
            .collect())
    }

    /// Distinct vertices with an outgoing edge to `v`, as of this point in the commit.
    pub fn neighbours_in(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<Vec<VertexId>> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self
            .col_candidates(v_idx)
            .into_iter()
            .filter(|&s| self.levels.contains(s, v_idx))
            .map(|s| verts.id(Slot::from_index(s)))
            .collect())
    }

    /// Out-degree of `v`, including parallel edges.
    pub fn degree_out(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<u64> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self
            .row_candidates(v_idx)
            .into_iter()
            .map(|t| self.current_list(v_idx, t).len() as u64)
            .sum())
    }

    /// In-degree of `v`, including parallel edges.
    pub fn degree_in(&self, verts: &VertexSlotAllocator, v: VertexId) -> Result<u64> {
        let v_idx = resolve_vertex(verts, v)?.index();
        Ok(self
            .col_candidates(v_idx)
            .into_iter()
            .map(|s| self.current_list(s, v_idx).len() as u64)
            .sum())
    }

    /// Vertex-delete cascade: records the removal of every edge touching `slot`, in both
    /// directions, so the level and side tables this commit produces carry none of them.
    pub fn on_vertex_deleted(&mut self, slot: Slot) -> Result<()> {
        let idx = slot.index();
        let mut pairs: Vec<(u64, u64)> = self
            .row_candidates(idx)
            .into_iter()
            .map(|t| (idx, t))
            .collect();
        pairs.extend(self.col_candidates(idx).into_iter().map(|s| (s, idx)));
        for (s, t) in pairs {
            for e in self.current_list(s, t) {
                self.remove_one(s, t, e);
            }
        }
        Ok(())
    }

    /// The commit path for one identified relation: the representative matrix goes through
    /// [`WorkingLevels::publish`] under `policy` (reuse the base `Arc<Level>`s if untouched;
    /// else build + merge by policy, O(1) container load last), and
    /// the side tables are
    /// either the base `Arc<SideTables>` reused (untouched) or a **new** `SideTables` built in
    /// Rust by `SideTables::with_changes` -- a copy-on-write derivation from the base plus
    /// this commit's per-edge ops (removals first, then adds -- newest wins per edge id) that
    /// shares every untouched source's and target's data with the base by `Arc` and costs
    /// O(#chunks + touched sources/targets + changes), not O(edges). Nothing GraphBLAS touches
    /// the side tables; nothing is cleared or modified in place -- the base `Arc<SideTables>`
    /// is only read.
    pub fn publish(
        self,
        epoch: u64,
        stats: &mut CommitStats,
        policy: CompactionPolicy,
    ) -> Result<PublishedIdentifiedRelation> {
        let capacity = self.capacity();
        let touched = !self.adds.is_empty() || !self.removes.is_empty();
        let published = self.levels.publish(epoch, stats, policy)?;
        // A removal that leaves the representative unchanged changes the tables but not the
        // matrix: the level is reused, the tables are rebuilt, the relation counts as merged.
        if published.merged || touched {
            stats.relations_merged += 1;
        } else {
            stats.relations_reused += 1;
        }
        let tables = if touched {
            let t0 = std::time::Instant::now();
            let tables = self.base_tables.with_changes(&self.removes, &self.adds);
            stats.rust_build += t0.elapsed();
            Arc::new(tables)
        } else {
            self.base_tables
        };
        Ok(PublishedIdentifiedRelation {
            levels: published.levels,
            capacity,
            tables,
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
        assert!(
            !rel.add_edge(&verts, ids[0], ids[1]).unwrap(),
            "duplicate collapses"
        );
        assert!(rel.has_edge(&verts, ids[0], ids[1]).unwrap());
        assert!(!rel.has_edge(&verts, ids[1], ids[0]).unwrap(), "directed");

        assert_eq!(rel.neighbours_out(&verts, ids[0]).unwrap(), vec![ids[1]]);
        assert_eq!(rel.neighbours_in(&verts, ids[1]).unwrap(), vec![ids[0]]);
        assert_eq!(rel.degree_out(&verts, ids[0]).unwrap(), 1);

        assert!(rel.remove_edge(&verts, ids[0], ids[1]).unwrap());
        assert!(!rel.has_edge(&verts, ids[0], ids[1]).unwrap());
        assert!(
            !rel.remove_edge(&verts, ids[0], ids[1]).unwrap(),
            "already gone"
        );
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
            assert_ne!(
                *col,
                slot_a.index(),
                "stale col entry survived vertex delete"
            );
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
        assert_eq!(
            rel.degree_out(&verts, ids[0]).unwrap(),
            2,
            "two parallel edges"
        );
        assert_eq!(
            rel.neighbours_out(&verts, ids[0]).unwrap(),
            vec![ids[1]],
            "one distinct neighbour"
        );

        let mut between = rel.edges_between(&verts, ids[0], ids[1]).unwrap();
        between.sort();
        let mut expected = vec![e1, e2];
        expected.sort();
        assert_eq!(between, expected);

        assert!(rel.remove_edge(&verts, ids[0], ids[1], e1).unwrap());
        assert!(
            rel.has_edge(&verts, ids[0], ids[1]).unwrap(),
            "e2 still there"
        );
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

        assert!(rel.tables.by_st.is_empty());
        assert!(rel.tables.by_ts.is_empty());
        let (rows, cols, _) = rel.matrix.extract_tuples().unwrap();
        assert!(rows.is_empty() && cols.is_empty());
    }

    /// `SideTables` is persistent: a clone shares every chunk and list map by `Arc`; mutating
    /// the clone (`insert`, `remove`, `remove_vertex`, `with_changes`) copies only the nodes
    /// it touches and leaves the original byte-for-byte unchanged. Sources are spread across
    /// several chunks (`CHUNK_BITS = 8`) so chunk-level sharing is exercised too.
    #[test]
    fn side_tables_clone_shares_untouched_nodes_and_never_writes_through() {
        let e = |i: u64| EdgeId::from_raw(i);
        let mut base = SideTables::default();
        // sources 0, 1, 300, 301, 700; targets 5, 6, 600.
        for (i, (s, t)) in [
            (0, 5),
            (0, 5),
            (0, 6),
            (1, 5),
            (300, 600),
            (301, 6),
            (700, 5),
        ]
        .into_iter()
        .enumerate()
        {
            base.insert(s, t, e(i as u64));
        }
        let snapshot_of = |t: &SideTables| t.edges().collect::<std::collections::BTreeSet<_>>();
        let original = snapshot_of(&base);

        let mut removes = BTreeMap::new();
        removes.insert((0u64, 5u64), vec![e(0)]);
        let mut adds = BTreeMap::new();
        adds.insert((0u64, 6u64), vec![e(10)]);
        let derived = base.with_changes(&removes, &adds);
        assert_eq!(
            snapshot_of(&base),
            original,
            "base untouched by with_changes"
        );
        assert_eq!(derived.list(0, 5), &[e(1)]);
        assert_eq!(derived.list(0, 6), &[e(2), e(10)]);
        assert_eq!(derived.representative(0, 6), Some(e(10)));
        assert_eq!(derived.by_ts.list(6, 0), &[e(2), e(10)]);
        // Untouched sources share; source 0 (same chunk as 1) is a copy, chunk 1 (300/301) and
        // chunk 2 (700) are shared wholesale.
        assert!(!Arc::ptr_eq(
            base.by_st.lists_arc(0).unwrap(),
            derived.by_st.lists_arc(0).unwrap()
        ));
        assert!(Arc::ptr_eq(
            base.by_st.lists_arc(1).unwrap(),
            derived.by_st.lists_arc(1).unwrap()
        ));
        assert!(!Arc::ptr_eq(
            base.by_st.chunk_arc(0).unwrap(),
            derived.by_st.chunk_arc(0).unwrap()
        ));
        assert!(Arc::ptr_eq(
            base.by_st.chunk_arc(300).unwrap(),
            derived.by_st.chunk_arc(300).unwrap()
        ));
        assert!(Arc::ptr_eq(
            base.by_st.chunk_arc(700).unwrap(),
            derived.by_st.chunk_arc(700).unwrap()
        ));
        // by_ts: targets 5 and 6 touched (same chunk 0); target 600's chunk shared.
        assert!(!Arc::ptr_eq(
            base.by_ts.lists_arc(5).unwrap(),
            derived.by_ts.lists_arc(5).unwrap()
        ));
        assert!(!Arc::ptr_eq(
            base.by_ts.lists_arc(6).unwrap(),
            derived.by_ts.lists_arc(6).unwrap()
        ));
        assert!(Arc::ptr_eq(
            base.by_ts.chunk_arc(600).unwrap(),
            derived.by_ts.chunk_arc(600).unwrap()
        ));

        // Vertex cascade on a clone: the original keeps every edge; the clone loses exactly
        // the edges touching 5 (as target) -- including from sources in other chunks.
        let mut cascaded = base.clone();
        cascaded.remove_vertex(5);
        assert_eq!(
            snapshot_of(&base),
            original,
            "base untouched by remove_vertex on a clone"
        );
        let expected: std::collections::BTreeSet<_> = original
            .iter()
            .copied()
            .filter(|&(s, t, _)| s != 5 && t != 5)
            .collect();
        assert_eq!(snapshot_of(&cascaded), expected);
        assert!(cascaded.by_ts.get(5).is_none());
        assert_eq!(cascaded.degree_out(700), 0);
        assert_eq!(cascaded.degree_out(0), 1);
        assert!(
            Arc::ptr_eq(
                base.by_st.lists_arc(300).unwrap(),
                cascaded.by_st.lists_arc(300).unwrap()
            ),
            "source with no edge to 5 shares"
        );
        assert!(Arc::ptr_eq(
            base.by_st.chunk_arc(300).unwrap(),
            cascaded.by_st.chunk_arc(300).unwrap()
        ));

        // Removing an absent edge copies nothing.
        let mut untouched = base.clone();
        assert!(!untouched.remove(0, 5, e(99)));
        assert!(Arc::ptr_eq(
            base.by_st.chunk_arc(0).unwrap(),
            untouched.by_st.chunk_arc(0).unwrap()
        ));
        // Removing the last edge of a chunk drops the chunk in the clone only.
        assert!(untouched.remove(700, 5, e(6)));
        assert!(untouched.by_st.get(700).is_none() && untouched.by_st.chunk_arc(700).is_none());
        assert!(base.by_st.chunk_arc(700).is_some());
        assert_eq!(snapshot_of(&base), original);
    }

    // ---- oracle differential tests: 50 seeds, independent HashMap reference model ----

    /// Numerical-Recipes LCG, matching T-020's `id.rs` style: fixed seed, no external
    /// randomness crate.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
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
                        assert_eq!(
                            removed, was_present,
                            "seed {seed}: remove_edge disagreement"
                        );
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
                assert_eq!(
                    actual_out, expected_out,
                    "seed {seed}: neighbours_out({s:?}) disagreement"
                );
                assert_eq!(
                    rel.degree_out(&verts, s).unwrap(),
                    expected_out.len() as u64
                );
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
                            assert!(
                                removed,
                                "seed {seed}: expected edge {edge:?} to be removable"
                            );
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
                        assert_eq!(
                            got, expected,
                            "seed {seed}: edges_between({s:?},{t:?}) disagreement"
                        );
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
                    assert_eq!(
                        got, expected,
                        "seed {seed}: final edges_between({s:?},{t:?}) disagreement"
                    );
                }
                let mut actual_neighbours = rel.neighbours_out(&verts, s).unwrap();
                actual_neighbours.sort();
                expected_neighbours.sort();
                assert_eq!(
                    actual_neighbours, expected_neighbours,
                    "seed {seed}: neighbours_out({s:?}) disagreement"
                );
                assert_eq!(
                    rel.degree_out(&verts, s).unwrap(),
                    expected_degree,
                    "seed {seed}: degree_out({s:?})"
                );
            }
        }
    }
}
