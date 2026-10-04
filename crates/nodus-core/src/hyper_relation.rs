//! Role-typed hypergraph storage (T-023), per D-11.
//!
//! Builds directly on T-020's [`crate::id`] (`VertexId`/`EdgeId`/`SlotAllocator`) and T-021's
//! [`crate::relation`] conventions (doubling capacity via `graphblas::Matrix::resize`, the
//! `extractTuples` -> `clear` -> re-`set_element` removal workaround for the missing
//! `GrB_Matrix_removeElement` binding, the oracle-differential-test style) -- see that
//! module's doc comment and `docs/V0-SCAFFOLD-STATUS.md` §13 for the reasoning behind each of
//! those, not repeated here.
//!
//! ## The model (D-11, `docs/design/02-data-model.md` §4)
//!
//! A hyperedge type `T` declares roles `r_1..r_k`. Storage is **one incidence matrix per
//! (type, role)**: `H_{T,r} : V x E_T`, `BOOL`. A hyperedge `e` of type `T` is a column index
//! shared across every `H_{T,r}` for that type; the vertices playing role `r` in `e` are the
//! nonzeros of column `e` in `H_{T,r}`. [`HyperRelation`] is one type `T`'s worth of this: it
//! holds one `Matrix<bool>` per declared role, all sharing the same row dimension (vertices)
//! and the same column dimension (this type's hyperedges).
//!
//! **D-15'/D-16' Stage 1:** the
//! *published* form ([`PublishedHyperRelation`]) holds **one immutable level list per role**
//! (`Vec<Arc<Level<bool>>>`, see [`crate::level`]) and the *writer's* form
//! ([`WorkingHyperRelation`]) one [`crate::level::WorkingLevels`] per role; a commit merges
//! each touched role's write-set with its base level by the same Rust merge-join structural
//! relations use. [`HyperRelation`] itself (the standalone owned-matrix form below) is
//! unchanged and still what callers construct and insert.
//!
//! Per Q-04, a `UINT32` membership ordinal/weight is explicitly optional in the design and
//! left for a later task -- this module implements the plain `BOOL` iso form only. The
//! extension point is [`HyperRelation`]'s per-role `Matrix<bool>`: a future task that needs
//! ordinals would change the element type to `UINT32` following the exact pattern
//! `relation.rs`'s `EdgeIdRaw` already established for `UINT64` (a local newtype + a
//! from-scratch `GraphBlasType` impl, since `graphblas`'s own impls don't cover it and this
//! task's scope boundary forbids widening `crates/graphblas` itself).
//!
//! ## The `EdgeId`-sharing decision (D-12) -- read this before calling `create_hyperedge`
//!
//! D-12 says binary edges and hyperedges share **one** `EdgeId` space. T-021 already
//! established the shape of "one space" in code, not just in the type system: `EdgeSlotAllocator`
//! (`SlotAllocator<EdgeKind>`) is a single instance **passed in by the caller** to
//! `IdentifiedRelation::add_edge`, never owned per-relation -- specifically so that once
//! `HyperRelation` existed, it could mint from the *same* allocator instance rather than a
//! separate one that merely shares the `Id<EdgeKind>` type.
//!
//! This module takes that seriously: [`HyperRelation::create_hyperedge`] takes
//! `&mut EdgeSlotAllocator` and mints via `allocate_id()`, exactly like
//! `IdentifiedRelation::add_edge` does -- **the same allocator instance**, not a look-alike
//! second one. Whatever owns the catalog/database (T-024+) must hand every relation (binary
//! and hyper alike) `&mut`/`&` access to the *one* `EdgeSlotAllocator` it owns. A separate
//! allocator instance -- even one that also produces `Id<EdgeKind>` values -- would let a
//! binary edge and a hyperedge be minted with the *same* packed `(gen, slot)` value, which is
//! exactly the aliasing D-12 exists to prevent (e.g. it would break any future code that uses
//! a bare `EdgeId` as a lookup key across *both* binary relations and hyper-relations, since
//! two semantically different edges would compare equal).
//!
//! A second consequence, worth flagging explicitly: because the allocator is shared, a given
//! `HyperRelation`'s column indices (its hyperedges' slot values) are **not densely packed
//! from 0** -- they are whatever slice of the global `EdgeId` slot space this type's
//! hyperedges happened to be minted into, interleaved with every other relation (binary or
//! hyper) drawing from the same allocator. This module uses the raw slot value directly as
//! the column index -- exactly the same convention `relation.rs` uses for `VertexId`'s slot as
//! a row/column index into `A_R` -- rather than maintaining a second, densely-packed local
//! column numbering. That keeps the "one id space, used directly, no translation layer" shape
//! for edges the same as it already is for vertices, at the cost of a hyper-relation's column
//! *dimension* potentially being much larger than its hyperedge *count* (sparse columns). This
//! is the same trade-off D-10' already accepted for vertices (doubling capacity over a shared
//! slot space, not a fixed dense range), so no new policy is introduced here -- it is simply
//! applied to the other axis of the matrix as well. `Matrix::resize`'s doubling growth handles
//! this the same way it already handles a sparse, slot-indexed vertex dimension in
//! `relation.rs`.
//!
//! ## Known simplifications (documented, not silently worked around)
//!
//! - **No `GrB_Matrix_removeElement` binding** (same finding as T-021, `docs/V0-SCAFFOLD-
//!   STATUS.md` §13, item 1): [`HyperRelation::remove_member`], [`HyperRelation::delete_hyperedge`],
//!   and [`HyperRelation::on_vertex_deleted`] all rebuild the affected role matrix/matrices via
//!   `extractTuples` -> `clear` -> re-`set_element`, i.e. O(nnz) per call, not O(1)/O(log nnz).
//! - **Deleting a hyperedge does not free its `EdgeId` slot.** Exactly like
//!   `StructuralRelation`/`IdentifiedRelation::on_vertex_deleted` take an already-freed `Slot`
//!   rather than freeing it themselves, [`HyperRelation::delete_hyperedge`] only clears the
//!   hyperedge's column from every role's matrix; whether/when to call
//!   `EdgeSlotAllocator::free` on that id is the caller's (T-022's cascade policy's) decision,
//!   not this module's.
//! - **Vertex-delete awareness is local to this relation**, same scope statement T-021's
//!   report made: [`HyperRelation::on_vertex_deleted`] guarantees *this* hyper-relation keeps
//!   no stale membership row for a freed vertex slot; wiring "delete this vertex" to *every*
//!   relation and hyper-relation in a database (D-11's per-type drop-hyperedge-vs-drop-
//!   membership cascade policy) is T-022 territory, not solved here.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use graphblas::{ops, Context, GraphBlasError, Matrix, Vector};

use crate::id::{EdgeId, EdgeSlotAllocator, Slot, StaleId, VertexId, VertexSlotAllocator};
use crate::level::{levels_col, levels_row, CommitStats, CompactionPolicy, Level, LevelMerge, WorkingLevels};
use crate::relation::RelationError;

/// Errors from hyper-relation operations.
#[derive(Debug)]
pub enum HyperRelationError {
    /// A `VertexId` argument did not resolve against the `VertexSlotAllocator` passed in.
    StaleVertex(StaleId),
    /// An `EdgeId` (hyperedge) argument did not resolve against the `EdgeSlotAllocator`
    /// passed in.
    StaleEdge(StaleId),
    /// A role name not among those this `HyperRelation` was constructed with.
    UnknownRole(String),
    /// [`HyperRelation::new`] was given the same role name twice.
    DuplicateRole(String),
    /// [`HyperRelation::new`] was given no roles at all -- a hyperedge type with zero roles
    /// isn't a hypergraph type per D-11 (there would be no incidence matrix at all).
    NoRoles,
    /// The underlying GraphBLAS call failed.
    GraphBlas(GraphBlasError),
}

impl fmt::Display for HyperRelationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HyperRelationError::StaleVertex(e) => write!(f, "stale vertex id: {e}"),
            HyperRelationError::StaleEdge(e) => write!(f, "stale hyperedge id: {e}"),
            HyperRelationError::UnknownRole(r) => write!(f, "unknown role: {r:?}"),
            HyperRelationError::DuplicateRole(r) => write!(f, "duplicate role: {r:?}"),
            HyperRelationError::NoRoles => write!(f, "a hyperedge type must declare at least one role"),
            HyperRelationError::GraphBlas(e) => write!(f, "GraphBLAS error: {e}"),
        }
    }
}

impl std::error::Error for HyperRelationError {}

impl From<GraphBlasError> for HyperRelationError {
    fn from(e: GraphBlasError) -> Self {
        HyperRelationError::GraphBlas(e)
    }
}

/// The shared level machinery (`crate::level`) reports through `RelationError`; a
/// hyper-relation's working form maps it onto its own error type.
impl From<RelationError> for HyperRelationError {
    fn from(e: RelationError) -> Self {
        match e {
            RelationError::StaleVertex(s) => HyperRelationError::StaleVertex(s),
            RelationError::GraphBlas(g) => HyperRelationError::GraphBlas(g),
        }
    }
}

/// Convenience alias for a `Result` with [`HyperRelationError`] as the error type.
pub type Result<T> = std::result::Result<T, HyperRelationError>;

/// Starting row (vertex) dimension a freshly created `HyperRelation` begins with.
pub const INITIAL_VERTEX_CAPACITY: u64 = 16;
/// Starting column (hyperedge) dimension a freshly created `HyperRelation` begins with.
pub const INITIAL_EDGE_CAPACITY: u64 = 16;

/// D-10': grow `capacity` by repeated doubling until it is at least `required`. Duplicated
/// from `relation.rs`'s private helper of the same shape rather than made `pub(crate)` there,
/// per this task's scope boundary (`relation.rs` is not to be touched, only added alongside).
fn grown_capacity(mut capacity: u64, required: u64) -> u64 {
    while capacity < required {
        capacity = capacity
            .checked_mul(2)
            .expect("hyper-relation capacity doubled past u64::MAX -- not reachable at any realistic scale");
    }
    capacity
}

fn resolve_vertex(allocator: &VertexSlotAllocator, id: VertexId) -> Result<u64> {
    allocator
        .resolve(id)
        .map(|slot| slot.index())
        .map_err(HyperRelationError::StaleVertex)
}

fn resolve_edge(allocator: &EdgeSlotAllocator, id: EdgeId) -> Result<u64> {
    allocator
        .resolve(id)
        .map(|slot| slot.index())
        .map_err(HyperRelationError::StaleEdge)
}

/// D-11's role-typed hypergraph storage for one hyperedge type `T`: one `Matrix<bool>` per
/// declared role, all sharing the same row (vertex) and column (this type's hyperedges)
/// dimensions. See the module doc comment for the `EdgeId`-sharing decision and the
/// known simplifications.
pub struct HyperRelation {
    /// Role name -> that role's incidence matrix `H_{T,r} : V x E_T`.
    role_matrices: HashMap<String, Matrix<bool>>,
    /// Declared role names, in the order given to [`HyperRelation::new`] -- kept separately
    /// from `role_matrices` (a `HashMap`) purely so [`HyperRelation::roles`] and internal
    /// per-role rebuild loops have a deterministic order; storage/query correctness never
    /// depends on this order.
    role_order: Vec<String>,
    /// Current row dimension (shared by every role's matrix).
    vertex_capacity: u64,
    /// Current column dimension (shared by every role's matrix).
    edge_capacity: u64,
}

impl HyperRelation {
    /// A new hyper-relation for a hyperedge type declaring exactly these roles (order
    /// preserved for [`HyperRelation::roles`]). Fails if `roles` is empty or contains a
    /// duplicate name.
    pub fn new(ctx: &Context, roles: &[&str]) -> Result<Self> {
        if roles.is_empty() {
            return Err(HyperRelationError::NoRoles);
        }
        let mut role_matrices = HashMap::with_capacity(roles.len());
        let mut role_order = Vec::with_capacity(roles.len());
        for &role in roles {
            if role_matrices.contains_key(role) {
                return Err(HyperRelationError::DuplicateRole(role.to_string()));
            }
            let matrix = Matrix::new(ctx, INITIAL_VERTEX_CAPACITY, INITIAL_EDGE_CAPACITY)?;
            role_matrices.insert(role.to_string(), matrix);
            role_order.push(role.to_string());
        }
        Ok(Self {
            role_matrices,
            role_order,
            vertex_capacity: INITIAL_VERTEX_CAPACITY,
            edge_capacity: INITIAL_EDGE_CAPACITY,
        })
    }

    /// A deep, independent copy of this hyper-relation: every role's matrix is duplicated via
    /// real `GrB_Matrix_dup` (`Matrix<T>` isn't `Clone` -- it owns a raw GraphBLAS handle), and
    /// `role_order` (a plain `Vec<String>`) is cloned normally. See
    /// [`crate::relation::StructuralRelation::try_clone`]'s doc comment for why this exists
    /// (D-14's `snapshot.rs`).
    pub fn try_clone(&self, ctx: &Context) -> Result<Self> {
        let mut role_matrices = HashMap::with_capacity(self.role_matrices.len());
        for (role, matrix) in &self.role_matrices {
            role_matrices.insert(role.clone(), matrix.dup(ctx)?);
        }
        Ok(Self {
            role_matrices,
            role_order: self.role_order.clone(),
            vertex_capacity: self.vertex_capacity,
            edge_capacity: self.edge_capacity,
        })
    }

    /// This type's declared role names, in declaration order.
    pub fn roles(&self) -> impl Iterator<Item = &str> {
        self.role_order.iter().map(String::as_str)
    }

    /// The current row (vertex) dimension, shared by every role's matrix.
    pub fn vertex_capacity(&self) -> u64 {
        self.vertex_capacity
    }

    /// The current column (hyperedge) dimension, shared by every role's matrix.
    pub fn edge_capacity(&self) -> u64 {
        self.edge_capacity
    }

    fn matrix(&self, role: &str) -> Result<&Matrix<bool>> {
        self.role_matrices
            .get(role)
            .ok_or_else(|| HyperRelationError::UnknownRole(role.to_string()))
    }

    fn matrix_mut(&mut self, role: &str) -> Result<&mut Matrix<bool>> {
        self.role_matrices
            .get_mut(role)
            .ok_or_else(|| HyperRelationError::UnknownRole(role.to_string()))
    }

    fn ensure_vertex_capacity(&mut self, needed: u64) -> Result<()> {
        if needed > self.vertex_capacity {
            let new_cap = grown_capacity(self.vertex_capacity, needed);
            for matrix in self.role_matrices.values_mut() {
                matrix.resize(new_cap, self.edge_capacity)?;
            }
            self.vertex_capacity = new_cap;
        }
        Ok(())
    }

    fn ensure_edge_capacity(&mut self, needed: u64) -> Result<()> {
        if needed > self.edge_capacity {
            let new_cap = grown_capacity(self.edge_capacity, needed);
            for matrix in self.role_matrices.values_mut() {
                matrix.resize(self.vertex_capacity, new_cap)?;
            }
            self.edge_capacity = new_cap;
        }
        Ok(())
    }

    /// Creates a new, empty hyperedge (no members in any role yet) by minting a fresh
    /// `EdgeId` from the caller-supplied, **shared** `EdgeSlotAllocator` -- see the module
    /// doc comment's "`EdgeId`-sharing decision" section for why this must be the same
    /// allocator instance binary-edge relations mint from, not a separate one.
    ///
    /// Incremental construction (create, then [`HyperRelation::add_member`] per role) was
    /// chosen over one "create with all memberships at once" call: it matches
    /// `IdentifiedRelation::add_edge`'s one-edge-at-a-time shape, needs no variable-arity
    /// "roles -> vertex sets" argument type, and callers that *do* want to add every member
    /// atomically can simply call `add_member` in a loop right after this returns -- there is
    /// no GraphBLAS-level reason incremental construction is less correct or efficient here
    /// (each `add_member` only ever touches one role's matrix).
    pub fn create_hyperedge(&mut self, edges: &mut EdgeSlotAllocator) -> Result<EdgeId> {
        let id = edges.allocate_id();
        // A fresh allocation's slot is exactly `id.slot()`; reserve column capacity for it
        // up front so every subsequent `add_member` on this hyperedge is a pure matrix write.
        self.ensure_edge_capacity(id.slot() + 1)?;
        Ok(id)
    }

    /// Adds `vertex` as a member of `hyperedge` in `role`. Returns `true` if this was a new
    /// membership, `false` if `vertex` already played `role` in `hyperedge` (idempotent, like
    /// `StructuralRelation::add_edge`'s collapse-on-duplicate).
    pub fn add_member(
        &mut self,
        verts: &VertexSlotAllocator,
        edges: &EdgeSlotAllocator,
        hyperedge: EdgeId,
        role: &str,
        vertex: VertexId,
    ) -> Result<bool> {
        self.matrix(role)?;
        let v_idx = resolve_vertex(verts, vertex)?;
        let e_idx = resolve_edge(edges, hyperedge)?;
        self.ensure_vertex_capacity(v_idx + 1)?;
        self.ensure_edge_capacity(e_idx + 1)?;
        let matrix = self.matrix_mut(role)?;
        if matrix.extract_element(v_idx, e_idx)?.is_some() {
            return Ok(false);
        }
        matrix.set_element(v_idx, e_idx, true)?;
        matrix.wait()?;
        Ok(true)
    }

    /// Removes `vertex`'s membership in `role` of `hyperedge`, if present. Returns `true` if
    /// it was actually removed.
    pub fn remove_member(
        &mut self,
        verts: &VertexSlotAllocator,
        edges: &EdgeSlotAllocator,
        hyperedge: EdgeId,
        role: &str,
        vertex: VertexId,
    ) -> Result<bool> {
        let v_idx = resolve_vertex(verts, vertex)?;
        let e_idx = resolve_edge(edges, hyperedge)?;
        let present = self.matrix(role)?.extract_element(v_idx, e_idx)?.is_some();
        if !present {
            return Ok(false);
        }
        self.rebuild_role_dropping(role, |r, c| r == v_idx && c == e_idx)?;
        Ok(true)
    }

    /// Whether `vertex` plays `role` in `hyperedge`.
    pub fn is_member(
        &self,
        verts: &VertexSlotAllocator,
        edges: &EdgeSlotAllocator,
        hyperedge: EdgeId,
        role: &str,
        vertex: VertexId,
    ) -> Result<bool> {
        let v_idx = resolve_vertex(verts, vertex)?;
        let e_idx = resolve_edge(edges, hyperedge)?;
        if v_idx >= self.vertex_capacity || e_idx >= self.edge_capacity {
            return Ok(false);
        }
        Ok(self.matrix(role)?.extract_element(v_idx, e_idx)?.is_some())
    }

    /// Deletes `hyperedge`: clears its column from **every** role's matrix (the Phase P
    /// prototype's `remove_hyperedge` got this right in Python -- see
    /// `docs/phase-p-decision-records/P002-P003-REPORT.md` -- this is the same requirement,
    /// freshly implemented in Rust against the real `graphblas` crate rather than ported).
    /// Does **not** free `hyperedge`'s slot in `edges` -- see the module doc comment's "known
    /// simplifications" section.
    pub fn delete_hyperedge(&mut self, edges: &EdgeSlotAllocator, hyperedge: EdgeId) -> Result<()> {
        let e_idx = resolve_edge(edges, hyperedge)?;
        let roles: Vec<String> = self.role_order.clone();
        for role in roles {
            self.rebuild_role_dropping(&role, |_, c| c == e_idx)?;
        }
        Ok(())
    }

    fn rebuild_role_dropping(&mut self, role: &str, mut drop: impl FnMut(u64, u64) -> bool) -> Result<()> {
        let matrix = self.matrix_mut(role)?;
        let (rows, cols, vals) = matrix.extract_tuples()?;
        matrix.clear()?;
        for ((r, c), v) in rows.into_iter().zip(cols).zip(vals) {
            if drop(r, c) {
                continue;
            }
            matrix.set_element(r, c, v)?;
        }
        matrix.wait()?;
        Ok(())
    }

    /// `incident(v, T, r) = vxm(v, H_{T,r})`: the hyperedges (of this type) in which `v` plays
    /// `role`, via `graphblas::ops::vxm` directly (T-013's wrapper, no transpose involved --
    /// the row-vector-times-matrix direction already reads row `v`).
    pub fn incident(
        &self,
        verts: &VertexSlotAllocator,
        edges: &EdgeSlotAllocator,
        vertex: VertexId,
        role: &str,
    ) -> Result<Vec<EdgeId>> {
        let v_idx = resolve_vertex(verts, vertex)?;
        let matrix = self.matrix(role)?;
        if v_idx >= self.vertex_capacity {
            return Ok(Vec::new());
        }
        let ctx = Context::new();
        let mut u = Vector::<bool>::new(&ctx, self.vertex_capacity)?;
        u.set_element(v_idx, true)?;
        u.wait()?;
        let mut w = Vector::<bool>::new(&ctx, self.edge_capacity)?;
        let semiring = ops::Semiring::lor_land_bool(&ctx);
        // w' = u' * H_{T,r}: row v of H_{T,r}.
        ops::vxm(&mut w, None, None, semiring, &u, matrix, None)?;
        w.wait()?;
        let (idx, _) = w.extract_tuples()?;
        Ok(idx.into_iter().map(|i| edges.id(Slot::from_index(i))).collect())
    }

    /// `members(e, T, r) = mxv(H_{T,r}, e)`: the vertices playing `role` in hyperedge `e`, via
    /// `graphblas::ops::mxv` directly.
    pub fn members(
        &self,
        verts: &VertexSlotAllocator,
        edges: &EdgeSlotAllocator,
        hyperedge: EdgeId,
        role: &str,
    ) -> Result<Vec<VertexId>> {
        let e_idx = resolve_edge(edges, hyperedge)?;
        let matrix = self.matrix(role)?;
        if e_idx >= self.edge_capacity {
            return Ok(Vec::new());
        }
        let ctx = Context::new();
        let mut u = Vector::<bool>::new(&ctx, self.edge_capacity)?;
        u.set_element(e_idx, true)?;
        u.wait()?;
        let mut w = Vector::<bool>::new(&ctx, self.vertex_capacity)?;
        let semiring = ops::Semiring::lor_land_bool(&ctx);
        // w = H_{T,r} * e: column e of H_{T,r}.
        ops::mxv(&mut w, None, None, semiring, matrix, &u, None)?;
        w.wait()?;
        let (idx, _) = w.extract_tuples()?;
        Ok(idx.into_iter().map(|i| verts.id(Slot::from_index(i))).collect())
    }

    /// Vertex-delete awareness (task item #5): drops every membership row for `slot` across
    /// **every** role's matrix, so a freed vertex slot leaves no stale membership behind in
    /// this hyper-relation. Full cross-relation cascade policy (drop the hyperedge entirely
    /// vs. just this membership, per D-11 §4's per-type policy) is T-022's job, not this
    /// module's -- see the module doc comment.
    pub fn on_vertex_deleted(&mut self, slot: Slot) -> Result<()> {
        let idx = slot.index();
        let roles: Vec<String> = self.role_order.clone();
        for role in roles {
            self.rebuild_role_dropping(&role, |r, _| r == idx)?;
        }
        Ok(())
    }
}

/// T-034 made this the read-only, genuinely-`Sync` counterpart of [`HyperRelation`] a
/// [`Snapshot`](crate::snapshot::Snapshot) stores; **D-15'/D-16' Stage 1 (§25) re-based it on
/// one immutable level list per declared role** (`Vec<Arc<Level<bool>>>`, newest first, each
/// level `vertex_capacity x edge_capacity`).
///
/// **Per-role level lists, not one level holding one CSR per role** (the choice the task left
/// open, documented here): each role's incidence matrix `H_{T,r}` is its own relation-shaped
/// object -- same read primitives (`vxm`/`mxv` on one BOOL matrix), same merge -- so a role
/// simply reuses [`crate::level::WorkingLevels`] and [`crate::level::merge_levels`] directly,
/// rectangular. The roles are tied together only by sharing the column (hyperedge) dimension
/// and the hyperedge id space (D-12, the shared `EdgeSlotAllocator`): `delete_hyperedge`
/// records one tombstone per role for the hyperedge's column (one entry per present member),
/// `remove_member` a single tombstone in one role. A role untouched by a commit reuses its
/// `Arc<Level>` even when sibling roles merged. Under `EveryCommit` every role holds exactly
/// one tombstone-free level after every commit; under `SizeTiered` several coexist per role
/// and every read below is the newest-wins rule over `role_levels(role)`: `is_member` probes
/// newest -> oldest (first mention decides), `incident` is [`levels_row`] (one-row Rust
/// merge-join over the arenas), `members` is [`levels_col`] (row merge over each level's
/// cached transpose, decided-set masked).
///
/// `Sync` for free (`HashMap<String, Vec<Arc<Level<bool>>>>`, `Vec<String>`, `u64`); no
/// database-wide lock exists -- see [`crate::relation::PublishedStructuralRelation`]'s doc
/// comment for why the earlier one was removed.
#[derive(Clone)]
pub struct PublishedHyperRelation {
    role_levels: HashMap<String, Vec<Arc<Level<bool>>>>,
    role_order: Vec<String>,
    vertex_capacity: u64,
    edge_capacity: u64,
}

impl PublishedHyperRelation {
    /// This type's declared role names, in declaration order.
    pub fn roles(&self) -> impl Iterator<Item = &str> {
        self.role_order.iter().map(String::as_str)
    }

    /// The row (vertex) dimension at the time this was published.
    pub fn vertex_capacity(&self) -> u64 {
        self.vertex_capacity
    }

    /// The column (hyperedge) dimension at the time this was published.
    pub fn edge_capacity(&self) -> u64 {
        self.edge_capacity
    }

    /// The level list of `role`, newest first, or `None` if `role` isn't declared here.
    pub fn role_levels(&self, role: &str) -> Option<&[Arc<Level<bool>>]> {
        self.role_levels.get(role).map(Vec::as_slice)
    }

    /// Plan, per role, the merges `policy` would perform over that role's levels, off the
    /// commit path (see [`crate::level::plan_level_merges`]). Roles with nothing to merge are
    /// omitted. Holds no lock; does not modify `self`.
    pub fn plan_compaction(&self, policy: CompactionPolicy) -> std::result::Result<Vec<(String, Vec<LevelMerge>)>, RelationError> {
        let mut out = Vec::new();
        for role in &self.role_order {
            let merges = crate::level::plan_level_merges(&self.role_levels[role], self.vertex_capacity, self.edge_capacity, policy)?;
            if !merges.is_empty() {
                out.push((role.clone(), merges));
            }
        }
        Ok(out)
    }

    /// This relation with the per-role `merges` applied by identity, or `None` if none still
    /// applies. Returns `(relation, applied, stale)`.
    pub(crate) fn with_merges(&self, merges: &[(String, Vec<LevelMerge>)]) -> Option<(Self, u32, u32)> {
        let mut role_levels = self.role_levels.clone();
        let (mut applied, mut stale) = (0, 0);
        for (role, m) in merges {
            let Some(current) = self.role_levels.get(role) else {
                stale += m.len() as u32;
                continue;
            };
            match crate::level::apply_level_merges(current, m) {
                Some(a) => {
                    applied += a.applied;
                    stale += a.stale;
                    role_levels.insert(role.clone(), a.levels);
                }
                None => stale += m.len() as u32,
            }
        }
        (applied > 0).then(|| {
            (
                Self {
                    role_levels,
                    role_order: self.role_order.clone(),
                    vertex_capacity: self.vertex_capacity,
                    edge_capacity: self.edge_capacity,
                },
                applied,
                stale,
            )
        })
    }

    fn levels(&self, role: &str) -> Result<&[Arc<Level<bool>>]> {
        self.role_levels
            .get(role)
            .map(Vec::as_slice)
            .ok_or_else(|| HyperRelationError::UnknownRole(role.to_string()))
    }

    /// The complete `(vertex_idx, hyperedge_idx)` incidence set of `role`, newest-wins across
    /// its levels (pure Rust: a full merge into a Rust CSR, or a walk of the one level's
    /// arena), or `None` if `role` isn't declared here. This is what D-24's checkpoint writer
    /// (`nodus-store`'s `checkpoint` module) streams into its `inc/<T>/<r>` files -- a
    /// checkpoint is a full compaction -- replacing the Stage 1 `role_matrix()` accessor,
    /// which only made sense while a role had exactly one level.
    pub fn role_entries(&self, role: &str) -> Option<Vec<(u64, u64)>> {
        self.role_levels
            .get(role)
            .map(|levels| crate::level::levels_entries(levels, self.vertex_capacity, self.edge_capacity))
    }

    /// An **owned**, mutable copy of `role`'s incidence matrix as it stands newest-wins
    /// across its levels, `vertex_capacity x edge_capacity`, or `None` if `role` isn't
    /// declared here. A **read-side** helper for query operators that need a whole matrix as
    /// an `mxm` operand (`nodus-algo`'s D-13'' matrix-form co-membership); no commit path
    /// uses it. For one tombstone-free level this is a `GrB_Matrix_dup` of the published
    /// matrix; otherwise the levels are merged in Rust and the result built into a fresh
    /// matrix (`GrB_Matrix_build`).
    pub fn role_matrix_owned(&self, ctx: &Context, role: &str) -> Result<Option<Matrix<bool>>> {
        let Some(levels) = self.role_levels.get(role) else {
            return Ok(None);
        };
        if levels.len() == 1
            && levels[0].tombstones().is_none()
            && levels[0].nrows() == self.vertex_capacity
            && levels[0].ncols() == self.edge_capacity
        {
            return Ok(Some(levels[0].adds().dup_to_owned(ctx)?));
        }
        let entries = crate::level::levels_entries(levels, self.vertex_capacity, self.edge_capacity);
        let mut m = Matrix::<bool>::new(ctx, self.vertex_capacity, self.edge_capacity)?;
        if !entries.is_empty() {
            let rows: Vec<u64> = entries.iter().map(|&(r, _)| r).collect();
            let cols: Vec<u64> = entries.iter().map(|&(_, c)| c).collect();
            let vals = vec![true; entries.len()];
            m.build(&rows, &cols, &vals)?;
        }
        m.wait()?;
        Ok(Some(m))
    }

    /// Whether `vertex` plays `role` in `hyperedge`: probe `role`'s levels newest -> oldest,
    /// the first level mentioning the cell decides (tombstone -> `false`, add -> `true`).
    /// Each probe is a `PublishedMatrix::extract_element`.
    pub fn is_member(
        &self,
        verts: &VertexSlotAllocator,
        edges: &EdgeSlotAllocator,
        hyperedge: EdgeId,
        role: &str,
        vertex: VertexId,
    ) -> Result<bool> {
        let v_idx = resolve_vertex(verts, vertex)?;
        let e_idx = resolve_edge(edges, hyperedge)?;
        let levels = self.levels(role)?;
        for level in levels {
            if v_idx >= level.nrows() || e_idx >= level.ncols() {
                continue;
            }
            if let Some(tombs) = level.tombstones() {
                if tombs.extract_element(v_idx, e_idx)?.is_some() {
                    return Ok(false);
                }
            }
            if level.adds().extract_element(v_idx, e_idx)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// `incident(v, T, r)`: the hyperedges (of this type) in which `v` plays `role` -- row
    /// `v` of `H_{T,r}`, newest-wins across the role's levels ([`levels_row`], the one-row
    /// Rust merge-join over the published arenas, D-33'').
    pub fn incident(
        &self,
        verts: &VertexSlotAllocator,
        edges: &EdgeSlotAllocator,
        vertex: VertexId,
        role: &str,
    ) -> Result<Vec<EdgeId>> {
        let v_idx = resolve_vertex(verts, vertex)?;
        let levels = self.levels(role)?;
        if v_idx >= self.vertex_capacity {
            return Ok(Vec::new());
        }
        let idx = levels_row(levels, v_idx);
        Ok(idx.into_iter().map(|i| edges.id(Slot::from_index(i))).collect())
    }

    /// `members(e, T, r)`: the vertices playing `role` in hyperedge `e` -- column `e`,
    /// newest-wins across the role's levels ([`levels_col`] -- D-08: row `e` of each level's
    /// lazily built, cached transpose `H_{T,r}ᵀ`, the same one-row Rust merge-join as
    /// [`Self::incident`]; the first `members` call touching a level builds its transpose).
    pub fn members(
        &self,
        verts: &VertexSlotAllocator,
        edges: &EdgeSlotAllocator,
        hyperedge: EdgeId,
        role: &str,
    ) -> Result<Vec<VertexId>> {
        let e_idx = resolve_edge(edges, hyperedge)?;
        let levels = self.levels(role)?;
        if e_idx >= self.edge_capacity {
            return Ok(Vec::new());
        }
        let idx = levels_col(levels, e_idx)?;
        Ok(idx.into_iter().map(|i| verts.id(Slot::from_index(i))).collect())
    }

    /// **Slot-level frontier expansion** (`hyper_expand` / frontier co-membership): the
    /// distinct vertices playing `to_role` in any hyperedge in which some vertex of `frontier`
    /// plays `from_role`, as ids in ascending slot order.
    ///
    /// Works on raw slots end to end: incident hyperedge slots are gathered from
    /// [`levels_row`], deduplicated by sorting, their member slots gathered from
    /// [`levels_col`] and deduplicated the same way, and ids are minted only for the final
    /// distinct vertices. No `HashSet`, no `EdgeId` per incident edge, no id re-resolution
    /// per hyperedge. Every frontier vertex must resolve (stale ids are an error, as for
    /// [`Self::incident`]); hyperedge slots come from the levels themselves, which the
    /// invariant checker guarantees name live slots.
    pub fn expand_frontier(
        &self,
        verts: &VertexSlotAllocator,
        frontier: impl IntoIterator<Item = VertexId>,
        from_role: &str,
        to_role: &str,
    ) -> Result<Vec<VertexId>> {
        let from = self.levels(from_role)?;
        let to = self.levels(to_role)?;
        let mut edge_slots: Vec<u64> = Vec::new();
        for v in frontier {
            let v_idx = resolve_vertex(verts, v)?;
            if v_idx < self.vertex_capacity {
                edge_slots.extend(levels_row(from, v_idx));
            }
        }
        edge_slots.sort_unstable();
        edge_slots.dedup();
        let mut member_slots: Vec<u64> = Vec::new();
        for e in edge_slots {
            if e < self.edge_capacity {
                member_slots.extend(levels_col(to, e)?);
            }
        }
        member_slots.sort_unstable();
        member_slots.dedup();
        Ok(member_slots.into_iter().map(|i| verts.id(Slot::from_index(i))).collect())
    }

    /// The distinct vertices playing `role` across `hyperedges`, ascending by slot -- the
    /// slot-level form of unioning [`Self::members`] over a set of hyperedges (see
    /// [`Self::expand_frontier`]). Every hyperedge id must resolve.
    pub fn members_union(
        &self,
        verts: &VertexSlotAllocator,
        edges: &EdgeSlotAllocator,
        hyperedges: impl IntoIterator<Item = EdgeId>,
        role: &str,
    ) -> Result<Vec<VertexId>> {
        let levels = self.levels(role)?;
        let mut member_slots: Vec<u64> = Vec::new();
        for e in hyperedges {
            let e_idx = resolve_edge(edges, e)?;
            if e_idx < self.edge_capacity {
                member_slots.extend(levels_col(levels, e_idx)?);
            }
        }
        member_slots.sort_unstable();
        member_slots.dedup();
        Ok(member_slots.into_iter().map(|i| verts.id(Slot::from_index(i))).collect())
    }

    /// Rebuild the writer's working form for the next commit: **O(#roles · #levels) `Arc`
    /// clones, no GraphBLAS call, no copy** (what replaced T-034's per-role O(nnz)
    /// `dup_to_owned`).
    pub fn to_working(&self) -> WorkingHyperRelation {
        let roles = self
            .role_levels
            .iter()
            .map(|(role, levels)| {
                (
                    role.clone(),
                    WorkingLevels::from_base(levels.clone(), self.vertex_capacity, self.edge_capacity),
                )
            })
            .collect();
        WorkingHyperRelation {
            roles,
            role_order: self.role_order.clone(),
            vertex_capacity: self.vertex_capacity,
            edge_capacity: self.edge_capacity,
        }
    }
}

impl HyperRelation {
    /// Every role's stored `(v_idx, e_idx)` entries, via `extractTuples` (O(nnz)), in role
    /// declaration order. Used by [`WorkingHyperRelation::from_relation`] to adopt a
    /// standalone-built hyper-relation (a fresh `new`, or a checkpoint's `from_role_entries`)
    /// as one commit's write-set.
    pub fn role_entries(&self) -> Result<RoleEntries> {
        let mut out = Vec::with_capacity(self.role_order.len());
        for role in &self.role_order {
            let (rows, cols, _) = self.matrix(role)?.extract_tuples()?;
            out.push((role.clone(), rows.into_iter().zip(cols).collect()));
        }
        Ok(out)
    }

    /// Rebuilds a hyper-relation directly from a per-role `(v_idx, e_idx)` entry list at
    /// given capacities, bypassing `add_member`/the vertex and edge allocators entirely.
    ///
    /// Added for D-24 (checkpoint load): mirrors
    /// [`crate::relation::StructuralRelation::from_entries`]'s rationale. `roles` declares
    /// this hyper-relation's roles (in order, exactly as [`HyperRelation::new`] would);
    /// `entries` supplies each role's membership pairs, keyed by role name -- a role
    /// declared in `roles` with no corresponding `entries` key is left with no memberships
    /// (equivalent to an empty `Vec`), matching a freshly-created role that nothing has
    /// populated yet.
    pub fn from_role_entries(
        ctx: &Context,
        roles: &[&str],
        vertex_capacity: u64,
        edge_capacity: u64,
        entries: impl IntoIterator<Item = (String, Vec<(u64, u64)>)>,
    ) -> Result<Self> {
        let mut rel = Self::new(ctx, roles)?;
        rel.ensure_vertex_capacity(grown_capacity(
            INITIAL_VERTEX_CAPACITY,
            vertex_capacity.max(INITIAL_VERTEX_CAPACITY),
        ))?;
        rel.ensure_edge_capacity(grown_capacity(
            INITIAL_EDGE_CAPACITY,
            edge_capacity.max(INITIAL_EDGE_CAPACITY),
        ))?;
        for (role, pairs) in entries {
            let matrix = rel.matrix_mut(&role)?;
            for (v_idx, e_idx) in pairs {
                matrix.set_element(v_idx, e_idx, true)?;
            }
            matrix.wait()?;
        }
        Ok(rel)
    }
}

/// Per-role `(v_idx, e_idx)` membership lists, in role declaration order -- the shape
/// [`HyperRelation::role_entries`] returns and [`HyperRelation::from_role_entries`] accepts.
pub type RoleEntries = Vec<(String, Vec<(u64, u64)>)>;

/// **The writer's working form of a hyper-relation (D-15'/D-16' Stage 1)** -- what a
/// [`Database::commit`](crate::snapshot::Database::commit) mutation closure gets from
/// `WorkingSnapshot::hyper_mut`. Same mutation/read API as [`HyperRelation`]
/// (`create_hyperedge`/`add_member`/`remove_member`/`is_member`/`delete_hyperedge`/
/// `incident`/`members`/`on_vertex_deleted`/`roles`/`vertex_capacity`/`edge_capacity`), so
/// existing callers compile unchanged. Representation: **one [`WorkingLevels<bool>`] per
/// role** (the role's published base levels, read in place, plus this transaction's net
/// write-set for that role), all sharing the row (vertex) and column (hyperedge) dimensions
/// this commit will emit levels at. See [`WorkingLevels`]'s doc comment for the write-set's
/// representation and the guardrail-1 statement.
///
/// `create_hyperedge` still mints from the caller's **shared** `EdgeSlotAllocator` (D-12 --
/// the same instance binary-edge relations mint from; see the module doc comment) and only
/// grows the column dimension *number* (guardrail 5: no matrix is resized). `delete_hyperedge`
/// reads the hyperedge's column in every role (write-set + the base levels' column read) and records a delete per present member -- the tombstone-per-role the design
/// describes.
pub struct WorkingHyperRelation {
    roles: HashMap<String, WorkingLevels<bool>>,
    role_order: Vec<String>,
    vertex_capacity: u64,
    edge_capacity: u64,
}

impl WorkingHyperRelation {
    /// A working hyper-relation with no base at all, declaring `roles`, at the given
    /// capacities -- the state of a hyper-relation declared inside the current commit.
    pub fn new_empty(
        roles: &[&str],
        vertex_capacity: u64,
        edge_capacity: u64,
    ) -> Result<Self> {
        if roles.is_empty() {
            return Err(HyperRelationError::NoRoles);
        }
        let mut role_levels = HashMap::with_capacity(roles.len());
        let mut role_order = Vec::with_capacity(roles.len());
        for &role in roles {
            if role_levels.contains_key(role) {
                return Err(HyperRelationError::DuplicateRole(role.to_string()));
            }
            role_levels.insert(role.to_string(), WorkingLevels::new_empty(vertex_capacity, edge_capacity));
            role_order.push(role.to_string());
        }
        Ok(WorkingHyperRelation {
            roles: role_levels,
            role_order,
            vertex_capacity,
            edge_capacity,
        })
    }

    /// Adopt a standalone-built [`HyperRelation`] (a fresh `new`, or a checkpoint's
    /// `from_role_entries`) as a working hyper-relation with no base: every membership it
    /// holds becomes an add in this commit's write-set for its role. O(Σ nnz of `rel`'s
    /// roles); one `extractTuples` per role.
    pub fn from_relation(rel: &HyperRelation) -> Result<Self> {
        let entries = {
            rel.role_entries()?
        };
        let roles: Vec<&str> = rel.roles().collect();
        let mut w = Self::new_empty(&roles, rel.vertex_capacity(), rel.edge_capacity())?;
        for (role, pairs) in entries {
            let levels = w.role_mut(&role)?;
            for (v, e) in pairs {
                levels.record_add(v, e, true);
            }
        }
        Ok(w)
    }

    /// Restores a role from a validated checkpoint CSR as one immutable base level.
    /// Publication reuses the level without expanding memberships into a write-set.
    pub fn restore_role_csr(&mut self, role: &str, ap: &[u64], ai: &[u64], epoch: u64) -> Result<()> {
        self.role(role)?;
        let level = Arc::new(Level::<bool>::from_bool_csr(self.vertex_capacity, self.edge_capacity, ap, ai, epoch)?);
        self.roles.insert(role.to_owned(), WorkingLevels::from_base(vec![level], self.vertex_capacity, self.edge_capacity));
        Ok(())
    }

    /// [`Self::restore_role_csr`] for an arena decoded in place: adopted without a copy.
    pub fn restore_role_arena(&mut self, role: &str, arena: graphblas::container::CsrArena<bool>, epoch: u64) -> Result<()> {
        self.role(role)?;
        let level = Arc::new(Level::<bool>::from_bool_arena(self.vertex_capacity, self.edge_capacity, arena, epoch)?);
        self.roles.insert(role.to_owned(), WorkingLevels::from_base(vec![level], self.vertex_capacity, self.edge_capacity));
        Ok(())
    }

    /// This type's declared role names, in declaration order.
    pub fn roles(&self) -> impl Iterator<Item = &str> {
        self.role_order.iter().map(String::as_str)
    }

    /// The row (vertex) dimension the levels this commit produces will have.
    pub fn vertex_capacity(&self) -> u64 {
        self.vertex_capacity
    }

    /// The column (hyperedge) dimension the levels this commit produces will have.
    pub fn edge_capacity(&self) -> u64 {
        self.edge_capacity
    }

    fn role(&self, role: &str) -> Result<&WorkingLevels<bool>> {
        self.roles
            .get(role)
            .ok_or_else(|| HyperRelationError::UnknownRole(role.to_string()))
    }

    fn role_mut(&mut self, role: &str) -> Result<&mut WorkingLevels<bool>> {
        self.roles
            .get_mut(role)
            .ok_or_else(|| HyperRelationError::UnknownRole(role.to_string()))
    }

    /// D-10' doubling of either dimension -- **only numbers** (guardrail 5): every role's
    /// emitted level is created at the new dimensions; base levels stay at theirs.
    fn ensure_capacities(&mut self, vertices_needed: u64, edges_needed: u64) {
        let mut changed = false;
        if vertices_needed > self.vertex_capacity {
            self.vertex_capacity = grown_capacity(self.vertex_capacity, vertices_needed);
            changed = true;
        }
        if edges_needed > self.edge_capacity {
            self.edge_capacity = grown_capacity(self.edge_capacity, edges_needed);
            changed = true;
        }
        if changed {
            for levels in self.roles.values_mut() {
                levels.set_dims(self.vertex_capacity, self.edge_capacity);
            }
        }
    }

    /// Creates a new, empty hyperedge (no members in any role yet) by minting a fresh
    /// `EdgeId` from the caller-supplied, **shared** `EdgeSlotAllocator` (D-12 -- see the
    /// module doc comment). Reserves column capacity for it (a number only).
    pub fn create_hyperedge(&mut self, edges: &mut EdgeSlotAllocator) -> Result<EdgeId> {
        let id = edges.allocate_id();
        self.ensure_capacities(0, id.slot() + 1);
        Ok(id)
    }

    /// Adds `vertex` as a member of `hyperedge` in `role`. Returns `true` if this was a new
    /// membership, `false` if `vertex` already played `role` in `hyperedge`.
    pub fn add_member(
        &mut self,
        verts: &VertexSlotAllocator,
        edges: &EdgeSlotAllocator,
        hyperedge: EdgeId,
        role: &str,
        vertex: VertexId,
    ) -> Result<bool> {
        self.role(role)?;
        let v_idx = resolve_vertex(verts, vertex)?;
        let e_idx = resolve_edge(edges, hyperedge)?;
        self.ensure_capacities(v_idx + 1, e_idx + 1);
        let levels = self.role_mut(role)?;
        if levels.contains(v_idx, e_idx) {
            return Ok(false);
        }
        levels.record_add(v_idx, e_idx, true);
        Ok(true)
    }

    /// **Direct sorted-COO membership import** for one role: `pairs` are `(vertex slot,
    /// hyperedge slot)`, already resolved, sorted and deduplicated. Capacities grow once for
    /// the whole batch and the memberships the role lacks become one immutable level through
    /// [`WorkingLevels::import_sorted_adds`] -- no per-membership write-set entry. Returns how
    /// many were not already present.
    pub fn import_role_memberships(&mut self, role: &str, pairs: &[(u64, u64)]) -> Result<usize> {
        self.role(role)?;
        let Some(max_v) = pairs.iter().map(|&(v, _)| v).max() else { return Ok(0) };
        let max_e = pairs.iter().map(|&(_, e)| e).max().unwrap_or(0);
        self.ensure_capacities(max_v + 1, max_e + 1);
        Ok(self.role_mut(role)?.import_sorted_adds(pairs)?)
    }

    /// Removes `vertex`'s membership in `role` of `hyperedge`, if present. Returns `true` if
    /// it was actually removed. O(log changes): one write-set entry (a single tombstone in
    /// the level this commit produces for `role`); no rebuild.
    pub fn remove_member(
        &mut self,
        verts: &VertexSlotAllocator,
        edges: &EdgeSlotAllocator,
        hyperedge: EdgeId,
        role: &str,
        vertex: VertexId,
    ) -> Result<bool> {
        let v_idx = resolve_vertex(verts, vertex)?;
        let e_idx = resolve_edge(edges, hyperedge)?;
        let levels = self.role_mut(role)?;
        if !levels.contains(v_idx, e_idx) {
            return Ok(false);
        }
        levels.record_delete(v_idx, e_idx);
        Ok(true)
    }

    /// Whether `vertex` plays `role` in `hyperedge`, as of this point in the commit. Pure
    /// Rust (write-set, then binary search in the base level's arena row).
    pub fn is_member(
        &self,
        verts: &VertexSlotAllocator,
        edges: &EdgeSlotAllocator,
        hyperedge: EdgeId,
        role: &str,
        vertex: VertexId,
    ) -> Result<bool> {
        let v_idx = resolve_vertex(verts, vertex)?;
        let e_idx = resolve_edge(edges, hyperedge)?;
        Ok(self.role(role)?.contains(v_idx, e_idx))
    }

    /// Deletes `hyperedge`: records the removal of every membership in its column across
    /// **every** role -- one tombstone per present member per role in the levels this commit
    /// produces. Does **not** free `hyperedge`'s slot in `edges` (see the module doc comment).
    pub fn delete_hyperedge(&mut self, edges: &EdgeSlotAllocator, hyperedge: EdgeId) -> Result<()> {
        let e_idx = resolve_edge(edges, hyperedge)?;
        for role in self.role_order.clone() {
            let members = self.role(&role)?.col(e_idx)?;
            let levels = self.role_mut(&role)?;
            for v in members {
                levels.record_delete(v, e_idx);
            }
        }
        Ok(())
    }

    /// `incident(v, T, r)`: the hyperedges in which `v` plays `role`, as of this point in the
    /// commit (pure-Rust row read over base + write-set).
    pub fn incident(
        &self,
        verts: &VertexSlotAllocator,
        edges: &EdgeSlotAllocator,
        vertex: VertexId,
        role: &str,
    ) -> Result<Vec<EdgeId>> {
        let v_idx = resolve_vertex(verts, vertex)?;
        Ok(self
            .role(role)?
            .row(v_idx)
            .into_iter()
            .map(|i| edges.id(Slot::from_index(i)))
            .collect())
    }

    /// `members(e, T, r)`: the vertices playing `role` in hyperedge `e`, as of this point in
    /// the commit (column read over the base levels, plus the
    /// write-set).
    pub fn members(
        &self,
        verts: &VertexSlotAllocator,
        edges: &EdgeSlotAllocator,
        hyperedge: EdgeId,
        role: &str,
    ) -> Result<Vec<VertexId>> {
        let e_idx = resolve_edge(edges, hyperedge)?;
        Ok(self
            .role(role)?
            .col(e_idx)?
            .into_iter()
            .map(|i| verts.id(Slot::from_index(i)))
            .collect())
    }

    /// Vertex-delete awareness: records the removal of every membership of `slot` across
    /// **every** role, so no level this commit produces keeps a stale row for a freed vertex.
    pub fn on_vertex_deleted(&mut self, slot: Slot) -> Result<()> {
        let idx = slot.index();
        for levels in self.roles.values_mut() {
            for e in levels.row(idx) {
                levels.record_delete(idx, e);
            }
        }
        Ok(())
    }

    /// The commit path for one hyper-relation: every role goes through
    /// [`WorkingLevels::publish`] independently under `policy` (reuse its base `Arc<Level>`s
    /// if untouched; else build + merge by policy, O(1) container load
    /// inside it). The relation counts as merged in `stats` if any role merged.
    pub fn publish(self, epoch: u64, stats: &mut CommitStats, policy: CompactionPolicy) -> Result<PublishedHyperRelation> {
        let mut role_levels = HashMap::with_capacity(self.roles.len());
        let mut any_merged = false;
        for (role, levels) in self.roles {
            let published = levels.publish(epoch, stats, policy)?;
            any_merged |= published.merged;
            role_levels.insert(role, published.levels);
        }
        if any_merged {
            stats.relations_merged += 1;
        } else {
            stats.relations_reused += 1;
        }
        Ok(PublishedHyperRelation {
            role_levels,
            role_order: self.role_order,
            vertex_capacity: self.vertex_capacity,
            edge_capacity: self.edge_capacity,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap as StdHashMap, HashSet};

    fn alloc_vertices(n: usize) -> (VertexSlotAllocator, Vec<VertexId>) {
        let mut alloc = VertexSlotAllocator::new();
        let ids = (0..n).map(|_| alloc.allocate_id()).collect();
        (alloc, ids)
    }

    // ---- basic CRUD ----

    #[test]
    fn rejects_zero_or_duplicate_roles() {
        let ctx = Context::new();
        assert!(matches!(HyperRelation::new(&ctx, &[]), Err(HyperRelationError::NoRoles)));
        assert!(matches!(
            HyperRelation::new(&ctx, &["buyer", "buyer"]),
            Err(HyperRelationError::DuplicateRole(_))
        ));
    }

    #[test]
    fn create_add_query_and_delete_a_hyperedge() {
        let ctx = Context::new();
        let (verts, ids) = alloc_vertices(3);
        let mut edges = EdgeSlotAllocator::new();
        let mut rel = HyperRelation::new(&ctx, &["buyer", "seller"]).unwrap();

        let sale = rel.create_hyperedge(&mut edges).unwrap();
        assert!(rel.add_member(&verts, &edges, sale, "buyer", ids[0]).unwrap());
        assert!(!rel.add_member(&verts, &edges, sale, "buyer", ids[0]).unwrap(), "idempotent");
        assert!(rel.add_member(&verts, &edges, sale, "seller", ids[1]).unwrap());

        assert!(rel.is_member(&verts, &edges, sale, "buyer", ids[0]).unwrap());
        assert!(!rel.is_member(&verts, &edges, sale, "seller", ids[0]).unwrap());

        assert_eq!(rel.members(&verts, &edges, sale, "buyer").unwrap(), vec![ids[0]]);
        assert_eq!(rel.members(&verts, &edges, sale, "seller").unwrap(), vec![ids[1]]);
        assert_eq!(rel.incident(&verts, &edges, ids[0], "buyer").unwrap(), vec![sale]);
        assert!(rel.incident(&verts, &edges, ids[2], "buyer").unwrap().is_empty());

        assert!(rel.remove_member(&verts, &edges, sale, "buyer", ids[0]).unwrap());
        assert!(!rel.is_member(&verts, &edges, sale, "buyer", ids[0]).unwrap());
        assert!(!rel.remove_member(&verts, &edges, sale, "buyer", ids[0]).unwrap(), "already gone");

        rel.delete_hyperedge(&edges, sale).unwrap();
        assert!(!rel.is_member(&verts, &edges, sale, "seller", ids[1]).unwrap());
        assert!(rel.members(&verts, &edges, sale, "seller").unwrap().is_empty());
    }

    #[test]
    fn unknown_role_is_an_error() {
        let ctx = Context::new();
        let (verts, ids) = alloc_vertices(1);
        let mut edges = EdgeSlotAllocator::new();
        let mut rel = HyperRelation::new(&ctx, &["buyer"]).unwrap();
        let e = rel.create_hyperedge(&mut edges).unwrap();
        let err = rel.add_member(&verts, &edges, e, "seller", ids[0]).unwrap_err();
        assert!(matches!(err, HyperRelationError::UnknownRole(r) if r == "seller"));
    }

    #[test]
    fn stale_vertex_and_edge_ids_are_rejected() {
        let ctx = Context::new();
        let mut verts = VertexSlotAllocator::new();
        let v = verts.allocate_id();
        let slot = verts.resolve(v).unwrap();
        verts.free(slot);
        let mut edges = EdgeSlotAllocator::new();
        let mut rel = HyperRelation::new(&ctx, &["buyer"]).unwrap();
        let e = rel.create_hyperedge(&mut edges).unwrap();

        let err = rel.add_member(&verts, &edges, e, "buyer", v).unwrap_err();
        assert!(matches!(err, HyperRelationError::StaleVertex(_)));

        let (verts2, ids2) = alloc_vertices(1);
        let e_slot = edges.resolve(e).unwrap();
        edges.free(e_slot);
        let err = rel.add_member(&verts2, &edges, e, "buyer", ids2[0]).unwrap_err();
        assert!(matches!(err, HyperRelationError::StaleEdge(_)));
    }

    #[test]
    fn shares_the_same_edge_id_space_as_binary_edges() {
        // D-12: minting from the same EdgeSlotAllocator a binary-edge relation also mints
        // from must never hand out a colliding (gen, slot) pair.
        let mut edges = EdgeSlotAllocator::new();
        let binary_edge = edges.allocate_id(); // as IdentifiedRelation::add_edge would mint
        let ctx = Context::new();
        let mut rel = HyperRelation::new(&ctx, &["buyer"]).unwrap();
        let hyperedge = rel.create_hyperedge(&mut edges).unwrap();
        assert_ne!(binary_edge, hyperedge, "distinct mints from a shared allocator must differ");
        assert_eq!(hyperedge.slot(), binary_edge.slot() + 1, "second mint takes the next slot");
    }

    #[test]
    fn doubles_both_dimensions_past_initial_capacity() {
        let ctx = Context::new();
        let (verts, ids) = alloc_vertices(INITIAL_VERTEX_CAPACITY as usize + 5);
        let mut edges = EdgeSlotAllocator::new();
        let mut rel = HyperRelation::new(&ctx, &["r"]).unwrap();

        // Force enough hyperedges that the column dimension must double too.
        let mut last_edge = rel.create_hyperedge(&mut edges).unwrap();
        for _ in 0..(INITIAL_EDGE_CAPACITY + 5) {
            last_edge = rel.create_hyperedge(&mut edges).unwrap();
        }
        let last_vertex = *ids.last().unwrap();
        assert!(rel.add_member(&verts, &edges, last_edge, "r", last_vertex).unwrap());

        assert!(rel.vertex_capacity() > INITIAL_VERTEX_CAPACITY);
        assert!(rel.vertex_capacity().is_power_of_two());
        assert!(rel.edge_capacity() > INITIAL_EDGE_CAPACITY);
        assert!(rel.edge_capacity().is_power_of_two());
        assert!(rel.is_member(&verts, &edges, last_edge, "r", last_vertex).unwrap());
    }

    #[test]
    fn vertex_delete_cascade_clears_membership_in_every_role() {
        let ctx = Context::new();
        let mut verts = VertexSlotAllocator::new();
        let a = verts.allocate_id();
        let b = verts.allocate_id();
        let mut edges = EdgeSlotAllocator::new();
        let mut rel = HyperRelation::new(&ctx, &["buyer", "seller"]).unwrap();
        let sale = rel.create_hyperedge(&mut edges).unwrap();
        rel.add_member(&verts, &edges, sale, "buyer", a).unwrap();
        rel.add_member(&verts, &edges, sale, "seller", b).unwrap();

        let slot_a = verts.resolve(a).unwrap();
        verts.free(slot_a);
        rel.on_vertex_deleted(slot_a).unwrap();

        // b's membership in "seller" must survive; a's must be gone everywhere.
        assert_eq!(rel.members(&verts, &edges, sale, "seller").unwrap(), vec![b]);
        for role in ["buyer", "seller"] {
            let matrix = rel.matrix(role).unwrap();
            let (rows, _, _) = matrix.extract_tuples().unwrap();
            assert!(!rows.contains(&slot_a.index()), "stale row survived vertex delete in {role}");
        }
    }

    // ---- oracle differential tests: 50 seeds, independent HashMap<(EdgeId, RoleName), HashSet<VertexId>> reference ----

    /// Same fixed-seed LCG style as `id.rs`/`relation.rs` -- no external randomness crate.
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
    const ORACLE_VERTICES: usize = 8;
    const ORACLE_OPS_PER_SEED: usize = 120;
    const ROLES: [&str; 2] = ["buyer", "seller"];

    #[test]
    fn oracle_matches_reference_hashmap_across_50_seeds() {
        for seed in 0..ORACLE_SEEDS {
            let ctx = Context::new();
            let (verts, ids) = alloc_vertices(ORACLE_VERTICES);
            let mut edges = EdgeSlotAllocator::new();
            let mut rel = HyperRelation::new(&ctx, &ROLES).unwrap();
            // Independent reference model: (hyperedge, role) -> the set of member vertices.
            // A hyperedge is present in `hyperedges` even with all-empty role sets (it still
            // "exists" until deleted) so the oracle can still call incident/members on it.
            let mut reference: StdHashMap<(EdgeId, &str), HashSet<VertexId>> = StdHashMap::new();
            let mut hyperedges: Vec<EdgeId> = Vec::new();
            let mut rng = Lcg(0xFEED_FACE_0000_0001u64.wrapping_add(seed));

            for _ in 0..ORACLE_OPS_PER_SEED {
                match rng.next_below(6) {
                    0 => {
                        // create_hyperedge
                        let e = rel.create_hyperedge(&mut edges).unwrap();
                        for role in ROLES {
                            reference.insert((e, role), HashSet::new());
                        }
                        hyperedges.push(e);
                    }
                    1 | 2 if !hyperedges.is_empty() => {
                        // add_member
                        let e = hyperedges[rng.next_below(hyperedges.len())];
                        let role = ROLES[rng.next_below(ROLES.len())];
                        let v = ids[rng.next_below(ORACLE_VERTICES)];
                        let added = rel.add_member(&verts, &edges, e, role, v).unwrap();
                        let was_new = reference.get_mut(&(e, role)).unwrap().insert(v);
                        assert_eq!(added, was_new, "seed {seed}: add_member disagreement");
                    }
                    3 if !hyperedges.is_empty() => {
                        // remove_member
                        let e = hyperedges[rng.next_below(hyperedges.len())];
                        let role = ROLES[rng.next_below(ROLES.len())];
                        let v = ids[rng.next_below(ORACLE_VERTICES)];
                        let removed = rel.remove_member(&verts, &edges, e, role, v).unwrap();
                        let was_present = reference.get_mut(&(e, role)).unwrap().remove(&v);
                        assert_eq!(removed, was_present, "seed {seed}: remove_member disagreement");
                    }
                    4 if !hyperedges.is_empty() => {
                        // delete_hyperedge
                        let i = rng.next_below(hyperedges.len());
                        let e = hyperedges.remove(i);
                        rel.delete_hyperedge(&edges, e).unwrap();
                        for role in ROLES {
                            reference.get_mut(&(e, role)).unwrap().clear();
                        }
                    }
                    _ => {
                        // is_member query (also covers the empty-hyperedges-list branches above)
                        if !hyperedges.is_empty() {
                            let e = hyperedges[rng.next_below(hyperedges.len())];
                            let role = ROLES[rng.next_below(ROLES.len())];
                            let v = ids[rng.next_below(ORACLE_VERTICES)];
                            let got = rel.is_member(&verts, &edges, e, role, v).unwrap();
                            let expected = reference[&(e, role)].contains(&v);
                            assert_eq!(got, expected, "seed {seed}: is_member disagreement");
                        }
                    }
                }
            }

            // Full cross-check: every live hyperedge x role x vertex, plus incident/members.
            for &e in &hyperedges {
                for role in ROLES {
                    let expected_set = &reference[&(e, role)];
                    let mut expected: Vec<VertexId> = expected_set.iter().copied().collect();
                    expected.sort();
                    let mut got = rel.members(&verts, &edges, e, role).unwrap();
                    got.sort();
                    assert_eq!(got, expected, "seed {seed}: final members({e:?}, {role}) disagreement");
                    for &v in &ids {
                        assert_eq!(
                            rel.is_member(&verts, &edges, e, role, v).unwrap(),
                            expected_set.contains(&v),
                            "seed {seed}: final is_member({e:?}, {role}, {v:?}) disagreement"
                        );
                    }
                }
            }
            for &v in &ids {
                for role in ROLES {
                    let mut expected: Vec<EdgeId> = hyperedges
                        .iter()
                        .copied()
                        .filter(|e| reference[&(*e, role)].contains(&v))
                        .collect();
                    expected.sort();
                    let mut got = rel.incident(&verts, &edges, v, role).unwrap();
                    got.sort();
                    assert_eq!(got, expected, "seed {seed}: final incident({v:?}, {role}) disagreement");
                }
            }
        }
    }

    /// The direct COO import and the slot-level frontier path are checked against the
    /// per-membership API: same published memberships, and `expand_frontier` /
    /// `members_union` equal to the `HashSet` composition of `incident` and `members`.
    #[test]
    fn direct_import_and_slot_level_frontier_match_the_per_membership_api() {
        let (verts, ids) = alloc_vertices(300);
        let mut edges = EdgeSlotAllocator::new();
        let mut oracle_edges = EdgeSlotAllocator::new();
        let roles = ["from", "to"];
        let mut direct = WorkingHyperRelation::new_empty(&roles, 16, 16).unwrap();
        let mut oracle = WorkingHyperRelation::new_empty(&roles, 16, 16).unwrap();
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut batches: StdHashMap<&str, Vec<(u64, u64)>> = StdHashMap::new();
        let mut hyperedges = Vec::new();
        for _ in 0..400 {
            let e = direct.create_hyperedge(&mut edges).unwrap();
            assert_eq!(oracle.create_hyperedge(&mut oracle_edges).unwrap(), e);
            for role in roles {
                for _ in 0..(1 + next() % 5) {
                    let v = ids[(next() % 300) as usize];
                    oracle.add_member(&verts, &edges, e, role, v).unwrap();
                    batches.entry(role).or_default().push((verts.resolve(v).unwrap().index(), e.slot()));
                }
            }
            hyperedges.push(e);
        }
        for role in roles {
            let mut pairs = batches.remove(role).unwrap();
            pairs.sort_unstable();
            pairs.dedup();
            let added = direct.import_role_memberships(role, &pairs).unwrap();
            assert_eq!(added, pairs.len());
        }
        let mut stats = CommitStats::default();
        let direct = direct.publish(2, &mut stats, CompactionPolicy::EveryCommit).unwrap();
        let oracle = oracle.publish(2, &mut stats, CompactionPolicy::EveryCommit).unwrap();
        for role in roles {
            assert_eq!(direct.role_entries(role), oracle.role_entries(role), "role {role}");
        }
        for frontier_size in [1usize, 3, 40] {
            for start in [0usize, 7, 100, 250] {
                let frontier: Vec<VertexId> = (0..frontier_size).map(|i| ids[(start + i * 3) % 300]).collect();
                let mut want: HashSet<VertexId> = HashSet::new();
                let mut inc: HashSet<EdgeId> = HashSet::new();
                for &v in &frontier {
                    inc.extend(oracle.incident(&verts, &edges, v, "from").unwrap());
                }
                for &e in &inc {
                    want.extend(oracle.members(&verts, &edges, e, "to").unwrap());
                }
                let got = direct.expand_frontier(&verts, frontier.iter().copied(), "from", "to").unwrap();
                assert_eq!(got.iter().copied().collect::<HashSet<_>>(), want);
                assert_eq!(got.len(), want.len(), "result is already deduplicated");
                let union = direct.members_union(&verts, &edges, inc.iter().copied(), "to").unwrap();
                assert_eq!(union, got);
            }
        }
        assert!(matches!(
            direct.expand_frontier(&verts, [ids[0]], "nope", "to"),
            Err(HyperRelationError::UnknownRole(_))
        ));
    }
}
