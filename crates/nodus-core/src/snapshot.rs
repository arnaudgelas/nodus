//! D-14: single-writer, many-reader snapshots via `Arc`-swap, with `Snapshot` now backed by
//! the D-33''/T-019'' **published** (read-only, genuinely `Sync`) relation forms (T-034).
//!
//! What *has* changed relative to the previous version of this module is [`Database::read`]: it
//! is O(1) again (a cheap `Arc::clone`), not O(current state size).
//!
//! Builds on T-020's [`crate::id`] (`VertexSlotAllocator`/`EdgeSlotAllocator`), T-021's
//! [`crate::relation`] (`StructuralRelation`/`IdentifiedRelation`, and their new T-034
//! published counterparts), T-023's [`crate::hyper_relation`] (`HyperRelation`/
//! `PublishedHyperRelation`), and T-030's [`crate::columns`] (`Column`). There is no
//! catalog/schema layer yet (T-022+), so both [`Snapshot`] and [`WorkingSnapshot`] index each
//! collection by a plain `String` name rather than through a real catalog type — the same
//! "not this task's job" scope note T-030's own report already made about `columns.rs`.
//!
//! ## Published (read-only) relation forms — the real fix for `Database::read`'s cost (T-034)
//!
//! An earlier version of this module found `unsafe impl Sync for Snapshot {}` unsound (see
//! `docs/V0-SCAFFOLD-STATUS.md` §19's Addendum) and, as a stopgap ("Option B"), made
//! `Snapshot` genuinely not `Sync` and made `Database::read()` return an owned, O(current
//! state size) deep clone instead of a shared `Arc<Snapshot>`. That Addendum explicitly named
//! "Option A" — routing relation storage through the D-33''/T-019'' `PublishedMatrix`
//! mechanism, restoring a cheap `Arc<Snapshot>` — as the architecturally correct fix, deferred
//! because it was too large to land safely alongside a bug fix. **This module now implements
//! Option A**, split per relation kind (see "Scope of this task" below for exactly which):
//!
//! - [`crate::relation::StructuralRelation`]/[`crate::relation::IdentifiedRelation`] and
//!   [`crate::hyper_relation::HyperRelation`] keep their existing **mutable** API exactly as
//!   it was — untouched, still used by [`WorkingSnapshot`] (the type a
//!   [`Database::commit`] mutation closure actually operates on).
//! - Each gained a **published, read-only counterpart** —
//!   [`crate::relation::PublishedStructuralRelation`],
//!   [`crate::relation::PublishedIdentifiedRelation`],
//!   [`crate::hyper_relation::PublishedHyperRelation`] — wrapping a
//!   `graphblas::container::PublishedMatrix<T>` (or one per role, for hyper-relations)
//!   instead of a plain, unpublished `graphblas::Matrix<T>`, and exposing exactly the *read*
//!   methods this module needs. `PublishedMatrix<T>` is genuinely `Sync` (see
//!   `crates/graphblas/src/container.rs`'s own audited `unsafe impl`, added the task before
//!   this one), so every one of these published wrapper types is `Sync` **for free**, via
//!   ordinary auto-trait derivation — no `unsafe impl Sync` anywhere in `relation.rs`,
//!   `hyper_relation.rs`, or this module.
//! - [`Snapshot`] now holds the *published* forms. [`Database::commit`]'s mutation closure
//!   still operates on the mutable forms, via a separate [`WorkingSnapshot`] built by calling
//!   `to_mutable()` on every relation in the current `Arc<Snapshot>` (real `GrB_Matrix_dup`
//!   under the hood, `PublishedMatrix::dup_to_owned` — **not** the destructive
//!   `PublishedMatrix::unpublish`, since the published matrix a `to_mutable()` call reads from
//!   may still be shared with concurrent readers via `Arc<Snapshot>` and must be left
//!   untouched). After `mutate` runs, every relation in the `WorkingSnapshot` is published
//!   back (`.publish(ctx)`) into a fresh [`Snapshot`], which is what actually gets swapped in.
//!   This is exactly the D-33'' lifecycle `docs/design/03-topology-storage.md` §2 describes:
//!   unload → owned reload → mutate → republish (here, "unload" is the non-destructive
//!   dup-based variant, for the reason just given).
//!
//! ## Scope of this task (T-034): what got the full treatment, honestly stated
//!
//! **All three relation kinds got the full published-form treatment** —
//! `StructuralRelation`, `IdentifiedRelation`, and `HyperRelation` each have a working
//! `Published*` counterpart, and [`Snapshot`] stores all three in published form. This turned
//! out feasible in one task (rather than needing to scope down to just `StructuralRelation`,
//! which the task anticipated as a fallback) because the read APIs involved are small and, for
//! `IdentifiedRelation` specifically, don't even touch the matrix at all (its
//! `edges_between`/`has_edge`/`neighbours_*`/`degree_*` are answered entirely by the
//! `by_st`/`by_ts` side tables — see [`crate::relation::PublishedIdentifiedRelation`]'s doc
//! comment). `HyperRelation`'s published form (`PublishedHyperRelation`) follows the same
//! pattern as `StructuralRelation`'s, once per declared role.
//!
//! ## `Snapshot: Sync` — the real justification, re-derived, not reasserted
//!
//! `Snapshot`'s fields are now: `VertexSlotAllocator`, `EdgeSlotAllocator` (both plain
//! `Vec`-backed data, `id.rs`'s own tests/impls confirm no interior mutability), `HashMap<
//! String, PublishedStructuralRelation>`, `HashMap<String, PublishedIdentifiedRelation>`,
//! `HashMap<String, PublishedHyperRelation>` (all three now `Sync`, see above), and
//! `HashMap<String, Column>` (`Column`, T-030, is already ordinary owned Rust data with no
//! GraphBLAS handle and no interior mutability). **Every field of `Snapshot` is `Sync`, so
//! `Snapshot` itself is `Sync` via Rust's ordinary auto-trait derivation — no `unsafe impl`
//! anywhere in this module, unconditional or otherwise.** This is a stronger, more honest
//! position than the original (unsound) `unsafe impl Sync for Snapshot {}` this branch
//! shipped and then had to walk back twice: this time nothing needs to be manually asserted,
//! because the type genuinely satisfies `Sync`'s auto-trait rules on its own — the actual
//! interior-mutability/thread-safety work was already done and audited once, inside
//! `graphblas::container::PublishedMatrix`'s own `unsafe impl`, and every type in this crate
//! that wraps one merely inherits that already-justified guarantee instead of re-asserting it.
//!
//! ## `Mutex<Arc<Snapshot>>` — the storage, and why it's a cheap `Arc::clone` again
//!
//! `Database` stores `Mutex<Arc<Snapshot>>`. Because `Snapshot: Sync` again (for real, see
//! above), `Arc<Snapshot>: Send + Sync` holds (as `Arc<T>` requires `T: Send + Sync`, and
//! `Snapshot` also has no non-`Send` field — every field here is plain owned data or a
//! `PublishedMatrix`, itself `Send`), so `Mutex<Arc<Snapshot>>` can be shared across threads
//! and handed out via a cheap pointer-refcount bump exactly like D-14's original design
//! intended. [`Database::read`] takes the lock only long enough to clone the `Arc` and returns
//! it — O(1), not O(current state size).

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use graphblas::Context;

use crate::columns::Column;
use crate::hyper_relation::{HyperRelation, HyperRelationError, PublishedHyperRelation};
use crate::id::{EdgeSlotAllocator, VertexSlotAllocator};
use crate::relation::{
    CommitStats, IdentifiedRelation, PublishedIdentifiedRelation, PublishedStructuralRelation,
    RelationError, StructuralRelation, WorkingStructuralRelation,
};

/// Errors that can arise while building, mutating, or publishing a snapshot.
///
/// Wraps the existing per-module error types (T-021/T-023's `RelationError`/
/// `HyperRelationError`) rather than inventing a parallel error hierarchy — a snapshot
/// operation fails for exactly the same underlying reasons a relation/hyper-relation
/// operation does (a real GraphBLAS error, or a stale id), plus the two cases specific to
/// this module (naming collisions/lookups).
#[derive(Debug)]
pub enum SnapshotError {
    /// A binary-edge relation operation failed (publish/`to_mutable` during commit, or a
    /// caller's mutation closure).
    Relation(RelationError),
    /// A hyper-relation operation failed (publish/`to_mutable` during commit, or a caller's
    /// mutation closure).
    HyperRelation(HyperRelationError),
    /// A caller tried to insert a structural/identified/hyper relation or column under a
    /// name that already exists in this snapshot.
    NameAlreadyExists(String),
    /// A caller looked up a structural/identified/hyper relation or column by a name this
    /// snapshot doesn't have.
    UnknownName(String),
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SnapshotError::Relation(e) => write!(f, "relation error: {e}"),
            SnapshotError::HyperRelation(e) => write!(f, "hyper-relation error: {e}"),
            SnapshotError::NameAlreadyExists(n) => write!(f, "name already exists: {n:?}"),
            SnapshotError::UnknownName(n) => write!(f, "unknown name: {n:?}"),
        }
    }
}

impl std::error::Error for SnapshotError {}

impl From<RelationError> for SnapshotError {
    fn from(e: RelationError) -> Self {
        SnapshotError::Relation(e)
    }
}

impl From<HyperRelationError> for SnapshotError {
    fn from(e: HyperRelationError) -> Self {
        SnapshotError::HyperRelation(e)
    }
}

/// Convenience alias for a `Result` with [`SnapshotError`] as the error type.
pub type Result<T> = std::result::Result<T, SnapshotError>;

/// An immutable, **published**, genuinely-`Sync` bundle of the entire database's state at one
/// point in time (D-14, T-034). See the module doc comment's "`Snapshot: Sync`" section for
/// the field-by-field justification.
///
/// No catalog/schema layer exists yet (T-022+), so relations/hyper-relations/columns are
/// indexed by a plain `String` name here — a real catalog would replace this indexing, not
/// the snapshot/commit mechanism itself.
pub struct Snapshot {
    vertex_allocator: VertexSlotAllocator,
    edge_allocator: EdgeSlotAllocator,
    structural: HashMap<String, PublishedStructuralRelation>,
    identified: HashMap<String, PublishedIdentifiedRelation>,
    hyper: HashMap<String, PublishedHyperRelation>,
    columns: HashMap<String, Column>,
    /// Number of commits that produced this snapshot (0 for [`Snapshot::empty`]). Stamped on
    /// every level a commit creates (`Level::epoch`, D-15').
    epoch: u64,
    /// **The single, database-wide `Arc<RwLock<()>>` every relation in this `Snapshot`
    /// shares** -- see [`crate::relation::PublishedStructuralRelation`]'s doc comment for the
    /// full, empirically-found reason this exists: this vendored, OpenMP-less GraphBLAS
    /// build is not safe for a thread running the container publish/unpublish/dup lifecycle
    /// concurrently with another thread's GraphBLAS work, even against unrelated matrices
    /// (an independent check ruled out the broader reading that *any* two GraphBLAS calls
    /// race on unrelated objects -- see the linked comment) -- so a per-relation-*name* lock
    /// (this task's first attempt) is not enough -- every relation's read methods and every
    /// relation's write-side `to_mutable`/`publish` calls must contend for the *identical*
    /// lock. Created once ([`Snapshot::empty`]) and threaded forward, `Arc::clone`d (never
    /// recreated), for as long as this `Database` exists.
    guard: std::sync::Arc<std::sync::RwLock<()>>,
}

impl fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Snapshot")
            .field("vertices", &self.vertex_allocator.slot_count())
            .field("edges_minted", &self.edge_allocator.slot_count())
            .field("structural_relations", &self.structural.len())
            .field("identified_relations", &self.identified.len())
            .field("hyper_relations", &self.hyper.len())
            .field("columns", &self.columns.len())
            .field("epoch", &self.epoch)
            .finish()
    }
}

impl Snapshot {
    /// An empty snapshot: no relations, hyper-relations, or columns declared yet, and both
    /// slot allocators fresh (no vertex/edge ever allocated).
    pub fn empty() -> Self {
        Self {
            vertex_allocator: VertexSlotAllocator::new(),
            edge_allocator: EdgeSlotAllocator::new(),
            structural: HashMap::new(),
            identified: HashMap::new(),
            hyper: HashMap::new(),
            columns: HashMap::new(),
            epoch: 0,
            guard: std::sync::Arc::new(std::sync::RwLock::new(())),
        }
    }

    /// The commit epoch of this snapshot (number of commits so far).
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Builds a [`WorkingSnapshot`] a [`Database::commit`] mutation closure can actually
    /// mutate.
    ///
    /// - **Structural relations (D-15'/D-16' Stage 1):** `to_working()` -- O(#levels) `Arc`
    ///   clones of the published levels, **no GraphBLAS call, no copy**. The working form
    ///   reads those levels in place and records this commit's changes separately (see
    ///   [`WorkingStructuralRelation`]).
    /// - **Identified and hyper relations (not yet on levels):** still T-034's
    ///   `to_mutable()` -- real `GrB_Matrix_dup` (O(nnz)) under `self.guard`'s exclusive
    ///   lock, **not** the destructive `PublishedMatrix::unpublish`, because `self` may still
    ///   be reachable through a concurrently-held `Arc<Snapshot>`.
    pub fn to_working(&self, ctx: &Context) -> Result<WorkingSnapshot> {
        let mut structural = HashMap::with_capacity(self.structural.len());
        for (name, rel) in &self.structural {
            structural.insert(name.clone(), rel.to_working());
        }
        let mut identified = HashMap::with_capacity(self.identified.len());
        for (name, rel) in &self.identified {
            identified.insert(name.clone(), rel.to_mutable(ctx)?);
        }
        let mut hyper = HashMap::with_capacity(self.hyper.len());
        for (name, rel) in &self.hyper {
            hyper.insert(name.clone(), rel.to_mutable(ctx)?);
        }
        Ok(WorkingSnapshot {
            vertex_allocator: self.vertex_allocator.clone(),
            edge_allocator: self.edge_allocator.clone(),
            structural,
            identified,
            hyper,
            columns: self.columns.clone(),
            epoch: self.epoch,
            guard: std::sync::Arc::clone(&self.guard),
        })
    }

    /// The vertex id allocator as it stood at this snapshot's commit.
    pub fn vertex_allocator(&self) -> &VertexSlotAllocator {
        &self.vertex_allocator
    }

    /// The edge id allocator (shared, per D-12, by binary edges and hyperedges alike) as it
    /// stood at this snapshot's commit.
    pub fn edge_allocator(&self) -> &EdgeSlotAllocator {
        &self.edge_allocator
    }

    /// Looks up a published structural relation by name.
    pub fn structural(&self, name: &str) -> Option<&PublishedStructuralRelation> {
        self.structural.get(name)
    }

    /// Looks up a published identified relation by name.
    pub fn identified(&self, name: &str) -> Option<&PublishedIdentifiedRelation> {
        self.identified.get(name)
    }

    /// Looks up a published hyper-relation by name.
    pub fn hyper(&self, name: &str) -> Option<&PublishedHyperRelation> {
        self.hyper.get(name)
    }

    /// Looks up a property column by name.
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.get(name)
    }

    /// Every declared structural relation, by name. Added for D-24 (checkpoint save,
    /// `nodus-store`'s `checkpoint` module): a checkpoint writer needs to enumerate *every*
    /// relation/column a snapshot holds, not just look one up by a name it already knows --
    /// there is no catalog type yet (see this module's own doc comment) for the writer to
    /// get that list from any other way.
    pub fn structural_iter(&self) -> impl Iterator<Item = (&str, &PublishedStructuralRelation)> {
        self.structural.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Every declared identified relation, by name. See [`Self::structural_iter`].
    pub fn identified_iter(&self) -> impl Iterator<Item = (&str, &PublishedIdentifiedRelation)> {
        self.identified.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Every declared hyper-relation, by name. See [`Self::structural_iter`].
    pub fn hyper_iter(&self) -> impl Iterator<Item = (&str, &PublishedHyperRelation)> {
        self.hyper.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Every declared property column, by name. See [`Self::structural_iter`].
    pub fn column_iter(&self) -> impl Iterator<Item = (&str, &Column)> {
        self.columns.iter().map(|(k, v)| (k.as_str(), v))
    }
}

/// The **mutable** working copy a [`Database::commit`] mutation closure actually operates on
/// (T-034). Identified/hyper relations here are the ordinary mutable [`IdentifiedRelation`]/
/// [`HyperRelation`] (their existing APIs unchanged); structural relations are the D-15'/
/// D-16' [`WorkingStructuralRelation`] (same method names as [`StructuralRelation`], so a
/// closure calling `structural_mut(..).add_edge(..)` is unchanged, but backed by the
/// published levels plus this commit's write-set rather than a duplicated matrix). A `WorkingSnapshot` is never shared
/// across threads (it lives entirely inside one [`Database::commit`] call, on the thread that
/// called it) and has no `Sync` requirement — its whole purpose is to be a private,
/// exclusively-owned place to run real mutations before republishing.
pub struct WorkingSnapshot {
    vertex_allocator: VertexSlotAllocator,
    edge_allocator: EdgeSlotAllocator,
    /// D-15'/D-16' Stage 1: the writer's level-based working form, not an owned matrix.
    structural: HashMap<String, WorkingStructuralRelation>,
    identified: HashMap<String, IdentifiedRelation>,
    hyper: HashMap<String, HyperRelation>,
    columns: HashMap<String, Column>,
    /// Epoch of the snapshot this was built from; the commit publishing this produces
    /// epoch `+ 1`.
    epoch: u64,
    /// The same database-wide `Arc<RwLock<()>>` the [`Snapshot`] this was built from carries
    /// (or a fresh one, for [`Self::empty`]) -- threaded into every relation [`Self::publish`]
    /// produces. See [`Snapshot`]'s own `guard` field doc comment.
    guard: std::sync::Arc<std::sync::RwLock<()>>,
}

impl WorkingSnapshot {
    /// An empty working snapshot — mostly useful for tests; a real caller gets one from
    /// [`Snapshot::to_working`] inside [`Database::commit`].
    pub fn empty() -> Self {
        Self {
            vertex_allocator: VertexSlotAllocator::new(),
            edge_allocator: EdgeSlotAllocator::new(),
            structural: HashMap::new(),
            identified: HashMap::new(),
            hyper: HashMap::new(),
            columns: HashMap::new(),
            epoch: 0,
            guard: std::sync::Arc::new(std::sync::RwLock::new(())),
        }
    }

    /// Publishes every relation in this working copy (D-33''/T-019'' publication) into a
    /// fresh, immutable, genuinely-`Sync` [`Snapshot`] — the reverse of
    /// [`Snapshot::to_working`], and the last step of [`Database::commit`]'s write lifecycle.
    /// Every relation's `publish()` call below is handed a clone of `self.guard` -- the same
    /// underlying lock, not a fresh one -- so it contends correctly against any reader still
    /// holding the *previous* generation of this `Snapshot`. See [`Snapshot`]'s `guard` field
    /// doc comment for why this must be a single shared lock, not one per relation.
    ///
    /// **D-15'/D-16' Stage 1:** structural relations go through
    /// [`WorkingStructuralRelation::publish`] -- Rust merge outside the guard, O(1) container
    /// load inside it, untouched relations reuse their level `Arc` -- and report where their
    /// time went in `stats`. Identified/hyper relations still take T-034's O(nnz)
    /// `container::publish` route under the exclusive guard.
    pub fn publish(self, ctx: &Context) -> Result<Snapshot> {
        let mut stats = CommitStats::default();
        self.publish_with_stats(ctx, &mut stats)
    }

    /// [`Self::publish`], accumulating [`CommitStats`].
    pub fn publish_with_stats(self, ctx: &Context, stats: &mut CommitStats) -> Result<Snapshot> {
        let epoch = self.epoch + 1;
        let mut structural = HashMap::with_capacity(self.structural.len());
        for (name, rel) in self.structural {
            structural.insert(name, rel.publish(epoch, stats)?);
        }
        let mut identified = HashMap::with_capacity(self.identified.len());
        for (name, rel) in self.identified {
            identified.insert(name, rel.publish(ctx, std::sync::Arc::clone(&self.guard))?);
        }
        let mut hyper = HashMap::with_capacity(self.hyper.len());
        for (name, rel) in self.hyper {
            hyper.insert(name, rel.publish(ctx, std::sync::Arc::clone(&self.guard))?);
        }
        Ok(Snapshot {
            vertex_allocator: self.vertex_allocator,
            edge_allocator: self.edge_allocator,
            structural,
            identified,
            hyper,
            columns: self.columns,
            epoch,
            guard: self.guard,
        })
    }

    /// The vertex id allocator.
    pub fn vertex_allocator(&self) -> &VertexSlotAllocator {
        &self.vertex_allocator
    }

    /// The edge id allocator.
    pub fn edge_allocator(&self) -> &EdgeSlotAllocator {
        &self.edge_allocator
    }

    /// A mutable handle to the vertex allocator.
    pub fn vertex_allocator_mut(&mut self) -> &mut VertexSlotAllocator {
        &mut self.vertex_allocator
    }

    /// A mutable handle to the edge allocator.
    pub fn edge_allocator_mut(&mut self) -> &mut EdgeSlotAllocator {
        &mut self.edge_allocator
    }

    /// Looks up a structural relation by name (its D-15' working form).
    pub fn structural(&self, name: &str) -> Option<&WorkingStructuralRelation> {
        self.structural.get(name)
    }

    /// A mutable handle to a structural relation by name (its D-15' working form -- same
    /// `add_edge`/`remove_edge`/... method names as [`StructuralRelation`]).
    pub fn structural_mut(&mut self, name: &str) -> Option<&mut WorkingStructuralRelation> {
        self.structural.get_mut(name)
    }

    /// Declares a new, named structural relation. Fails if `name` is already declared (as
    /// any of structural/identified/hyper -- one flat namespace, since there's no catalog yet
    /// to enforce this more richly). The given [`StructuralRelation`] (typically a fresh
    /// `StructuralRelation::new`, or a checkpoint's `from_entries`) is adopted as this
    /// commit's write-set for the new relation ([`WorkingStructuralRelation::from_relation`],
    /// O(its nnz)); the commit then publishes it as the relation's first level.
    pub fn insert_structural(&mut self, name: impl Into<String>, rel: StructuralRelation) -> Result<()> {
        let name = name.into();
        self.check_name_free(&name)?;
        let working = WorkingStructuralRelation::from_relation(&rel, std::sync::Arc::clone(&self.guard))?;
        self.structural.insert(name, working);
        Ok(())
    }

    /// Looks up an identified relation by name.
    pub fn identified(&self, name: &str) -> Option<&IdentifiedRelation> {
        self.identified.get(name)
    }

    /// A mutable handle to an identified relation by name.
    pub fn identified_mut(&mut self, name: &str) -> Option<&mut IdentifiedRelation> {
        self.identified.get_mut(name)
    }

    /// Declares a new, named identified relation. See [`Self::insert_structural`]'s doc
    /// comment on the shared-namespace/name-collision rule.
    pub fn insert_identified(&mut self, name: impl Into<String>, rel: IdentifiedRelation) -> Result<()> {
        let name = name.into();
        self.check_name_free(&name)?;
        self.identified.insert(name, rel);
        Ok(())
    }

    /// Looks up a hyper-relation by name.
    pub fn hyper(&self, name: &str) -> Option<&HyperRelation> {
        self.hyper.get(name)
    }

    /// A mutable handle to a hyper-relation by name.
    pub fn hyper_mut(&mut self, name: &str) -> Option<&mut HyperRelation> {
        self.hyper.get_mut(name)
    }

    /// Declares a new, named hyper-relation. See [`Self::insert_structural`]'s doc comment
    /// on the shared-namespace/name-collision rule.
    pub fn insert_hyper(&mut self, name: impl Into<String>, rel: HyperRelation) -> Result<()> {
        let name = name.into();
        self.check_name_free(&name)?;
        self.hyper.insert(name, rel);
        Ok(())
    }

    /// Looks up a property column by name.
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.get(name)
    }

    /// A mutable handle to a property column by name.
    pub fn column_mut(&mut self, name: &str) -> Option<&mut Column> {
        self.columns.get_mut(name)
    }

    /// Declares a new, named property column, starting empty (`Column::new`). See
    /// [`Self::insert_structural`]'s doc comment on the shared-namespace/name-collision rule.
    pub fn insert_column(&mut self, name: impl Into<String>, column: Column) -> Result<()> {
        let name = name.into();
        self.check_name_free(&name)?;
        self.columns.insert(name, column);
        Ok(())
    }

    fn check_name_free(&self, name: &str) -> Result<()> {
        if self.structural.contains_key(name)
            || self.identified.contains_key(name)
            || self.hyper.contains_key(name)
            || self.columns.contains_key(name)
        {
            return Err(SnapshotError::NameAlreadyExists(name.to_string()));
        }
        Ok(())
    }
}

/// Owns the *current* [`Snapshot`] and the single writer-side commit path (D-14): single
/// writer, many readers, commit = build-a-mutable-working-copy -> mutate -> republish -> swap.
///
/// v0 has exactly one `Database` per process' worth of state, mirroring `graphblas::Context`
/// (T-012)'s own "one engine per process" framing -- there is no multi-database/catalog
/// concept here, consistent with every other module in this crate not having one yet.
///
/// Storage is `Mutex<Arc<Snapshot>>` -- see the module doc comment's "`Mutex<Arc<Snapshot>>`"
/// section for why this is sound again now that `Snapshot` is genuinely `Sync`.
pub struct Database {
    current: Mutex<Arc<Snapshot>>,
    ctx: Context,
}

impl Default for Database {
    fn default() -> Self {
        Self::new()
    }
}

impl Database {
    /// A fresh database, starting from [`Snapshot::empty`].
    pub fn new() -> Self {
        Self {
            current: Mutex::new(Arc::new(Snapshot::empty())),
            ctx: Context::new(),
        }
    }

    /// Returns the current snapshot, shared. O(1): a `Mutex`-protected `Arc::clone`, not a
    /// deep copy -- restored to D-14's original design intent now that `Snapshot` is
    /// genuinely `Sync` (see the module doc comment). The returned `Arc<Snapshot>` is safe to
    /// hand to another thread and to call any of `Snapshot`'s read accessors on concurrently
    /// with other readers doing the same, and independently of whatever the writer does next
    /// (a later [`Database::commit`] only ever swaps the `Mutex`'s pointer; it never mutates
    /// the `Snapshot` this call already handed out).
    pub fn read(&self) -> Arc<Snapshot> {
        Arc::clone(&self.current.lock().expect("snapshot lock poisoned"))
    }

    /// Commits a batch of mutations, publishing a brand-new snapshot atomically.
    ///
    /// **Cost model, stated plainly (the naive-form limitation this module is explicit about
    /// paying for now):** every call to `commit` still deep-copies the *entire current
    /// snapshot's* relations into a mutable [`WorkingSnapshot`] (every relation's/
    /// hyper-relation's matrix via real `GrB_Matrix_dup`, every column, both slot allocators)
    /// before `mutate` even runs -- **O(current state size), not O(changes in this
    /// transaction)** -- and pays the mirror-image cost again publishing every relation back
    /// afterward. A database with a million-edge relation pays for duplicating (and
    /// republishing) that whole relation on every single commit, even a commit that adds one
    /// edge to an unrelated, tiny relation. This is *exactly* the cost
    /// `docs/design/06-concurrency-v1.md` §2's `Base + Δ⁺/Δ⁻` incremental-fold design
    /// (D-15/D-16) exists to eliminate -- currently (see this
    /// module's own doc comment) -- so it is not fixed here. **What *did* change: only
    /// `commit`'s cost is O(state) now -- [`Database::read`] is back to O(1)**, unlike the
    /// version of this module immediately before T-034 (see the module doc comment's
    /// "Published (read-only) relation forms" section).
    ///
    /// Single-writer is assumed, exactly as D-14 specifies ("single writer, many readers") --
    /// this method does not itself serialize concurrent callers against each other for
    /// correctness of the *mutation*: building the working copy and publishing the result both
    /// happen outside the lock (they only ever read the still-shared, immutable `Arc<Snapshot>`
    /// they started from, or touch data nothing else can reach yet), and the lock is taken only
    /// to read the starting `Arc` and, at the very end, to swap the finished one in. Two
    /// overlapping `commit` calls would each build a working copy off whichever snapshot was
    /// current when each one started, mutate independently, and whichever finishes and swaps
    /// last would silently discard the other's changes (a lost update, not a panic/deadlock).
    /// Enforcing single-writer-ness (an external mutex around all commits, or a dedicated
    /// writer thread/actor) is the caller's responsibility in this naive form, matching the
    /// design doc's own stated scope (v1's real writer pipeline, §4, is not built here either).
    ///
    /// Returns `Ok(())` on success; a caller that wants the freshly-committed state should
    /// call [`Database::read`] afterwards (now an O(1) `Arc::clone`).
    pub fn commit<F>(&self, mutate: F) -> Result<()>
    where
        F: FnOnce(&mut WorkingSnapshot) -> Result<()>,
    {
        self.commit_with_stats(mutate).map(|_| ())
    }

    /// [`Self::commit`], returning [`CommitStats`] (where the commit's time went, in
    /// particular how much of it held the database-wide exclusive guard). Informational.
    pub fn commit_with_stats<F>(&self, mutate: F) -> Result<CommitStats>
    where
        F: FnOnce(&mut WorkingSnapshot) -> Result<()>,
    {
        let mut stats = CommitStats::default();
        let current = self.read();
        let mut working = current.to_working(&self.ctx)?;
        drop(current);
        mutate(&mut working)?;
        let published = working.publish_with_stats(&self.ctx, &mut stats)?;
        let mut guard = self.current.lock().expect("snapshot lock poisoned");
        *guard = Arc::new(published);
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Barrier;
    use std::thread;

    #[test]
    fn empty_database_has_no_vertices_and_no_relations() {
        let db = Database::new();
        let snap = db.read();
        assert_eq!(snap.vertex_allocator().slot_count(), 0);
        assert_eq!(snap.edge_allocator().slot_count(), 0);
        assert!(snap.structural("people").is_none());
    }

    #[test]
    fn commit_publishes_a_new_snapshot_old_reader_keeps_the_old_one() {
        let db = Database::new();
        let ctx = Context::new();

        db.commit(|snap| {
            snap.insert_structural("knows", StructuralRelation::new(&ctx).unwrap())
        })
        .unwrap();

        // A reader grabs a shared `Arc<Snapshot>` *before* the next commit.
        let before = db.read();
        assert_eq!(before.vertex_allocator().slot_count(), 0);

        db.commit(|snap| {
            let a = snap.vertex_allocator_mut().allocate_id();
            let b = snap.vertex_allocator_mut().allocate_id();
            let verts = snap.vertex_allocator().clone();
            snap.structural_mut("knows")
                .unwrap()
                .add_edge(&verts, a, b)
                .unwrap();
            Ok(())
        })
        .unwrap();

        // The reader's earlier `Arc<Snapshot>` is completely unaffected by the later commit --
        // `commit` only ever swaps the `Mutex`'s pointer, never mutates the `Snapshot` this
        // `Arc` points to.
        assert_eq!(before.vertex_allocator().slot_count(), 0);
        assert!(before.structural("knows").unwrap().capacity() > 0);

        // A fresh read sees the new state.
        let after = db.read();
        assert_eq!(after.vertex_allocator().slot_count(), 2);
    }

    #[test]
    fn insert_with_a_name_already_taken_is_rejected() {
        let db = Database::new();
        let ctx = Context::new();
        db.commit(|snap| snap.insert_structural("knows", StructuralRelation::new(&ctx).unwrap()))
            .unwrap();
        let err = db
            .commit(|snap| snap.insert_structural("knows", StructuralRelation::new(&ctx).unwrap()))
            .unwrap_err();
        assert!(matches!(err, SnapshotError::NameAlreadyExists(n) if n == "knows"));
    }

    /// Compile-time evidence for the module doc comment's "`Snapshot: Sync`" section: if
    /// `Snapshot` were not actually `Sync`, this function would fail to type-check (`Arc<T>:
    /// Send` requires `T: Send + Sync`, and passing an `Arc<Snapshot>` across a real
    /// `thread::spawn` boundary, as every test below does, requires exactly that). Kept as an
    /// explicit, named assertion rather than relying only on the tests below happening to
    /// compile.
    fn assert_sync<T: Sync>() {}
    #[test]
    fn snapshot_is_sync_by_construction_no_unsafe_impl_needed() {
        assert_sync::<Snapshot>();
    }

    /// Replaces the pre-T-034 `each_reader_gets_an_independent_correct_clone_verified_via_
    /// graphblas_accessors` test, which exercised the *previous* design's actual guarantee
    /// (every reader gets its own independent deep clone, because sharing was unsound). That
    /// guarantee no longer applies -- readers now share **one** `Arc<Snapshot>** -- so this
    /// test exercises the new design's real guarantee instead: many reader threads calling
    /// real, GraphBLAS-backed accessors (`PublishedStructuralRelation::has_edge`/
    /// `degree_out`, backed by a `PublishedMatrix<bool>`) **concurrently against the exact
    /// same shared `Arc<Snapshot>`/`PublishedMatrix`**, while a writer thread keeps
    /// committing (which never mutates that shared snapshot -- each commit produces and swaps
    /// in a brand new one). Checked against a writer-appended log for correctness, same
    /// rigor as `PublishedMatrix`'s own concurrent test: not just "doesn't crash".
    #[test]
    fn readers_share_one_arc_snapshot_concurrent_graphblas_accessors_are_correct() {
        const ITERATIONS: usize = 50;
        const COMMITS_PER_ITERATION: u64 = 20;
        const READS_PER_READER: usize = 30;
        const READERS: usize = 4;

        for _ in 0..ITERATIONS {
            let db = Arc::new(Database::new());
            let ctx = Context::new();
            db.commit(|snap| snap.insert_structural("r", StructuralRelation::new(&ctx).unwrap()))
                .unwrap();

            // Writer-appended log of every `(a, b)` edge actually committed so far, guarded
            // by its own `Mutex` -- readers use it to know a *lower bound* on what the
            // just-taken `Arc<Snapshot>` must contain (see the ordering note in the reader
            // loop below).
            let edges_committed: Arc<Mutex<Vec<(crate::id::VertexId, crate::id::VertexId)>>> =
                Arc::new(Mutex::new(Vec::new()));
            let saw_problem = Arc::new(AtomicBool::new(false));
            // Synchronizes writer start with readers already spawned, to maximize the chance
            // of genuine overlap rather than accidental ordering.
            let barrier = Arc::new(Barrier::new(READERS + 1));

            let mut handles = Vec::new();
            for _ in 0..READERS {
                let db = Arc::clone(&db);
                let edges_committed = Arc::clone(&edges_committed);
                let saw_problem = Arc::clone(&saw_problem);
                let barrier = Arc::clone(&barrier);
                // One `Arc<Snapshot>`, shared by *every* reader thread (via `Arc::clone`
                // below) -- the concrete case this test exists to prove sound: many threads
                // calling real GraphBLAS-backed accessors concurrently against the exact same
                // `PublishedMatrix`, not each against its own independently-owned copy (that
                // was the pre-T-034 design's guarantee; this one is stronger).
                let shared = db.read();
                handles.push(thread::spawn(move || {
                    barrier.wait();
                    let shared_verts = shared.vertex_allocator();
                    for _ in 0..READS_PER_READER {
                        // Capture the "known committed" log *before* taking a fresh snapshot:
                        // the writer only appends to the log after its commit has already
                        // landed (see the writer loop below), so anything in `known` at this
                        // point happened-before this `db.read()` call in program order on this
                        // thread -- and commits are monotonic (only ever add vertices/edges,
                        // never remove), so the snapshot taken next is guaranteed to contain
                        // at least everything in `known`. Capturing the two in the other order
                        // would let a commit race in between and record an edge the snapshot
                        // (taken first) could legitimately not have yet -- a false failure,
                        // not a real one.
                        let known = edges_committed.lock().expect("log lock poisoned").clone();
                        let snap = db.read();
                        let verts = snap.vertex_allocator();
                        let rel = snap.structural("r").expect("relation r must exist");

                        // Every read below runs against `snap`'s *own* `PublishedMatrix` --
                        // freshly cloned this iteration, potentially the very same underlying
                        // `Arc<Snapshot>` another reader thread also holds right now if no
                        // commit has landed in between.
                        for &(a, b) in &known {
                            match rel.has_edge(verts, a, b) {
                                Ok(true) => {}
                                _ => saw_problem.store(true, Ordering::SeqCst),
                            }
                            match rel.degree_out(verts, a) {
                                Ok(d) if d >= 1 => {}
                                _ => saw_problem.store(true, Ordering::SeqCst),
                            }
                        }

                        // Also exercise `shared` -- the *one* `Arc<Snapshot>` every reader
                        // thread in this iteration holds -- concurrently from all `READERS`
                        // threads at once. `shared` is a fixed, possibly-stale snapshot (taken
                        // once, before any reader thread started), so it is only checked for
                        // internal self-consistency (every edge it reports must have degree
                        // >= 1, and vice versa), never against the writer's growing log --
                        // that is the property genuinely at stake here (concurrent access to
                        // one shared `PublishedMatrix` is safe and self-consistent), not
                        // "shared is up to date".
                        if let Some(shared_rel) = shared.structural("r") {
                            for slot in 0..shared_verts.slot_count().min(64) as u64 {
                                let v = shared_verts.id(crate::id::Slot::from_index(slot));
                                match (
                                    shared_rel.degree_out(shared_verts, v),
                                    shared_rel.neighbours_out(shared_verts, v),
                                ) {
                                    (Ok(d), Ok(n)) if d as usize == n.len() => {}
                                    _ => saw_problem.store(true, Ordering::SeqCst),
                                }
                            }
                        }
                    }
                }));
            }

            let writer_db = Arc::clone(&db);
            let writer_edges = Arc::clone(&edges_committed);
            let writer = thread::spawn(move || {
                barrier.wait();
                for _ in 0..COMMITS_PER_ITERATION {
                    let mut committed = None;
                    writer_db
                        .commit(|snap| {
                            let a = snap.vertex_allocator_mut().allocate_id();
                            let b = snap.vertex_allocator_mut().allocate_id();
                            let verts = snap.vertex_allocator().clone();
                            snap.structural_mut("r").unwrap().add_edge(&verts, a, b).unwrap();
                            committed = Some((a, b));
                            Ok(())
                        })
                        .unwrap();
                    // Appended only *after* `commit` has returned successfully -- see the
                    // ordering note in the reader loop above for why this order matters.
                    writer_edges
                        .lock()
                        .expect("log lock poisoned")
                        .push(committed.expect("mutate always sets committed"));
                }
            });

            for h in handles {
                h.join().unwrap();
            }
            writer.join().unwrap();

            assert!(
                !saw_problem.load(Ordering::SeqCst),
                "a reader's freshly-read shared Arc<Snapshot> was missing or misreported an \
                 edge that was already committed before the read was taken"
            );
        }
    }

    // ---------------------------------------------------------------------------------
    // D-15'/D-16' Stage 1 (`docs/V0-SCAFFOLD-STATUS.md` §24): oracle-differential, MVCC,
    // level reuse, and the informational commit-latency measurement.
    // ---------------------------------------------------------------------------------

    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0 >> 33
        }
        fn below(&mut self, bound: usize) -> usize {
            (self.next() % bound as u64) as usize
        }
    }

    type Ref = std::collections::HashSet<(crate::id::VertexId, crate::id::VertexId)>;

    /// Every accessor of the published relation must agree with the reference set exactly,
    /// for every vertex pair and every vertex, in both directions.
    fn assert_matches_reference(snap: &Snapshot, name: &str, ids: &[crate::id::VertexId], reference: &Ref, ctx_msg: &str) {
        let verts = snap.vertex_allocator();
        let rel = snap.structural(name).expect("relation must exist");
        assert_eq!(rel.levels().len(), 1, "{ctx_msg}: Stage 1 keeps exactly one level after every commit");
        for &s in ids {
            let mut expected_out: Vec<_> = ids.iter().copied().filter(|&t| reference.contains(&(s, t))).collect();
            let mut expected_in: Vec<_> = ids.iter().copied().filter(|&t| reference.contains(&(t, s))).collect();
            expected_out.sort();
            expected_in.sort();
            for &t in ids {
                assert_eq!(
                    rel.has_edge(verts, s, t).unwrap(),
                    reference.contains(&(s, t)),
                    "{ctx_msg}: has_edge({s:?},{t:?})"
                );
            }
            let mut out = rel.neighbours_out(verts, s).unwrap();
            out.sort();
            assert_eq!(out, expected_out, "{ctx_msg}: neighbours_out({s:?})");
            let mut inn = rel.neighbours_in(verts, s).unwrap();
            inn.sort();
            assert_eq!(inn, expected_in, "{ctx_msg}: neighbours_in({s:?})");
            assert_eq!(rel.degree_out(verts, s).unwrap(), expected_out.len() as u64, "{ctx_msg}: degree_out({s:?})");
            assert_eq!(rel.degree_in(verts, s).unwrap(), expected_in.len() as u64, "{ctx_msg}: degree_in({s:?})");
        }
    }

    /// **Mandatory per the design doc:** randomized add/remove-edge commits against the
    /// level-based `Database` and an independent `HashSet` reference, every accessor checked
    /// after every commit, 60 fixed seeds, deletions weighted as heavily as insertions (that
    /// is where merge bugs live), plus in-commit reads (the closure's `has_edge`/`neighbours`
    /// over base+write-set) and occasional vertex-delete cascades. A second, never-touched
    /// relation rides along to exercise the untouched-level reuse path.
    #[test]
    fn oracle_level_commits_match_reference_hashset_across_60_seeds() {
        const SEEDS: u64 = 60;
        const VERTICES: usize = 12;
        const COMMITS: usize = 14;
        const OPS_PER_COMMIT: usize = 24;

        for seed in 0..SEEDS {
            let mut rng = Lcg(0x1E5E_1000_0000_0000u64 ^ seed);
            let db = Database::new();
            let ctx = Context::new();
            let mut ids = Vec::new();
            db.commit(|w| {
                w.insert_structural("r", StructuralRelation::new(&ctx).unwrap())?;
                w.insert_structural("untouched", StructuralRelation::new(&ctx).unwrap())?;
                for _ in 0..VERTICES {
                    ids.push(w.vertex_allocator_mut().allocate_id());
                }
                Ok(())
            })
            .unwrap();
            let mut reference: Ref = Ref::new();

            for commit_no in 0..COMMITS {
                let mut reference_next = reference.clone();
                // Empty commits happen too (checks the "nothing changed -> reuse" path).
                let ops = if rng.below(8) == 0 { 0 } else { OPS_PER_COMMIT };
                let mut vertex_cascade: Option<crate::id::VertexId> = None;
                let stats = db
                    .commit_with_stats(|w| {
                        let verts = w.vertex_allocator().clone();
                        let rel = w.structural_mut("r").unwrap();
                        for _ in 0..ops {
                            let s = ids[rng.below(VERTICES)];
                            let t = ids[rng.below(VERTICES)];
                            match rng.below(5) {
                                0 | 1 => {
                                    let inserted = rel.add_edge(&verts, s, t).unwrap();
                                    assert_eq!(inserted, reference_next.insert((s, t)), "seed {seed}: add_edge return");
                                }
                                2 | 3 => {
                                    let removed = rel.remove_edge(&verts, s, t).unwrap();
                                    assert_eq!(removed, reference_next.remove(&(s, t)), "seed {seed}: remove_edge return");
                                }
                                _ => {
                                    // In-commit reads over base + write-set.
                                    assert_eq!(rel.has_edge(&verts, s, t).unwrap(), reference_next.contains(&(s, t)), "seed {seed}: in-commit has_edge");
                                    let mut out = rel.neighbours_out(&verts, s).unwrap();
                                    out.sort();
                                    let mut exp: Vec<_> = ids.iter().copied().filter(|&x| reference_next.contains(&(s, x))).collect();
                                    exp.sort();
                                    assert_eq!(out, exp, "seed {seed}: in-commit neighbours_out");
                                    let mut inn = rel.neighbours_in(&verts, t).unwrap();
                                    inn.sort();
                                    let mut exp: Vec<_> = ids.iter().copied().filter(|&x| reference_next.contains(&(x, t))).collect();
                                    exp.sort();
                                    assert_eq!(inn, exp, "seed {seed}: in-commit neighbours_in");
                                }
                            }
                        }
                        // Occasionally cascade-delete every edge touching one vertex (the
                        // slot stays allocated; we only exercise the relation's cascade).
                        if ops > 0 && rng.below(4) == 0 {
                            let v = ids[rng.below(VERTICES)];
                            let slot = verts.resolve(v).unwrap();
                            rel.on_vertex_deleted(slot).unwrap();
                            reference_next.retain(|&(a, b)| a != v && b != v);
                            vertex_cascade = Some(v);
                        }
                        Ok(())
                    })
                    .unwrap();
                reference = reference_next;
                let snap = db.read();
                let msg = format!("seed {seed}, commit {commit_no}, cascade {vertex_cascade:?}");
                assert_matches_reference(&snap, "r", &ids, &reference, &msg);
                assert_eq!(snap.epoch(), commit_no as u64 + 2, "{msg}: epoch");
                // The untouched relation is always reused, never re-merged.
                assert!(stats.relations_reused >= 1, "{msg}: untouched relation must be reused");
                assert!(snap.structural("untouched").unwrap().levels()[0].adds_nnz() == 0);
            }
        }
    }

    /// Untouched relations share their `Arc<Level>` with the previous snapshot (pointer
    /// equality) -- a commit that changes one relation costs the others nothing and copies
    /// nothing; a touched relation gets a brand-new level while the old one stays intact for
    /// whoever still holds it.
    #[test]
    fn untouched_relation_reuses_the_same_arc_level_touched_one_gets_a_new_level() {
        let db = Database::new();
        let ctx = Context::new();
        let mut ab = None;
        db.commit(|w| {
            w.insert_structural("a", StructuralRelation::new(&ctx).unwrap())?;
            w.insert_structural("b", StructuralRelation::new(&ctx).unwrap())?;
            let x = w.vertex_allocator_mut().allocate_id();
            let y = w.vertex_allocator_mut().allocate_id();
            ab = Some((x, y));
            Ok(())
        })
        .unwrap();
        let (x, y) = ab.unwrap();
        let before = db.read();
        let stats = db
            .commit_with_stats(|w| {
                let verts = w.vertex_allocator().clone();
                w.structural_mut("a").unwrap().add_edge(&verts, x, y).unwrap();
                Ok(())
            })
            .unwrap();
        let after = db.read();
        assert_eq!(stats.relations_merged, 1);
        assert_eq!(stats.relations_reused, 1);
        assert!(Arc::ptr_eq(&before.structural("b").unwrap().levels()[0], &after.structural("b").unwrap().levels()[0]));
        assert!(!Arc::ptr_eq(&before.structural("a").unwrap().levels()[0], &after.structural("a").unwrap().levels()[0]));
        // The old level is intact and still readable while `before` is alive.
        assert!(!before.structural("a").unwrap().has_edge(before.vertex_allocator(), x, y).unwrap());
        assert!(after.structural("a").unwrap().has_edge(after.vertex_allocator(), x, y).unwrap());
        assert_eq!(after.structural("a").unwrap().levels()[0].epoch(), 2);
        assert_eq!(after.structural("b").unwrap().levels()[0].epoch(), 1);
    }

    /// **The MVCC property, under real concurrency:** several reader threads each pin one
    /// `Arc<Snapshot>` and keep calling real GraphBLAS-backed accessors on it while the writer
    /// performs many commits that add *and delete* edges. Every pinned snapshot must keep
    /// reporting *exactly* the edge set it was taken at (checked against a captured reference,
    /// not just self-consistency), for as long as the reader holds it -- and the freshest
    /// snapshot must match the writer's log. Same shape as
    /// `readers_share_one_arc_snapshot_concurrent_graphblas_accessors_are_correct` above.
    #[test]
    fn reader_holding_an_arc_snapshot_across_commits_with_deletes_sees_exactly_its_own_level() {
        const ITERATIONS: usize = 20;
        const COMMITS: usize = 25;
        const READERS: usize = 4;
        const VERTICES: usize = 10;
        const ROUNDS_PER_READER: usize = 40;

        for iter in 0..ITERATIONS {
            let db = Arc::new(Database::new());
            let ctx = Context::new();
            let mut ids = Vec::new();
            db.commit(|w| {
                w.insert_structural("r", StructuralRelation::new(&ctx).unwrap())?;
                for _ in 0..VERTICES {
                    ids.push(w.vertex_allocator_mut().allocate_id());
                }
                Ok(())
            })
            .unwrap();
            let ids = Arc::new(ids);
            // Writer log: after each commit, the exact reference set that snapshot holds.
            let log: Arc<Mutex<Vec<Ref>>> = Arc::new(Mutex::new(vec![Ref::new()]));
            let saw_problem = Arc::new(AtomicBool::new(false));
            let barrier = Arc::new(Barrier::new(READERS + 1));

            // Seed a few edges so the pinned snapshots are non-trivial, and record them.
            let mut rng = Lcg(0xA11C_E000 ^ iter as u64);
            {
                let mut reference = Ref::new();
                db.commit(|w| {
                    let verts = w.vertex_allocator().clone();
                    for _ in 0..12 {
                        let s = ids[rng.below(VERTICES)];
                        let t = ids[rng.below(VERTICES)];
                        w.structural_mut("r").unwrap().add_edge(&verts, s, t).unwrap();
                        reference.insert((s, t));
                    }
                    Ok(())
                })
                .unwrap();
                log.lock().unwrap().push(reference);
            }

            let mut handles = Vec::new();
            for reader_no in 0..READERS {
                let db = Arc::clone(&db);
                let ids = Arc::clone(&ids);
                let log = Arc::clone(&log);
                let saw_problem = Arc::clone(&saw_problem);
                let barrier = Arc::clone(&barrier);
                // Pin: a snapshot and the exact reference set it must keep reporting.
                let pinned = db.read();
                let pinned_ref = log.lock().unwrap().last().unwrap().clone();
                handles.push(thread::spawn(move || {
                    barrier.wait();
                    for round in 0..ROUNDS_PER_READER {
                        // (1) The pinned snapshot never changes, whatever the writer does.
                        let verts = pinned.vertex_allocator();
                        let rel = pinned.structural("r").unwrap();
                        for &s in ids.iter() {
                            let mut out = rel.neighbours_out(verts, s).unwrap();
                            out.sort();
                            let mut exp: Vec<_> = ids.iter().copied().filter(|&t| pinned_ref.contains(&(s, t))).collect();
                            exp.sort();
                            if out != exp || rel.degree_in(verts, s).unwrap() != ids.iter().filter(|&&t| pinned_ref.contains(&(t, s))).count() as u64 {
                                saw_problem.store(true, Ordering::SeqCst);
                            }
                            let t = ids[(reader_no + round) % VERTICES];
                            if rel.has_edge(verts, s, t).unwrap() != pinned_ref.contains(&(s, t)) {
                                saw_problem.store(true, Ordering::SeqCst);
                            }
                        }
                        // (2) A fresh snapshot matches *some* logged state at or after the
                        // log length captured before the read (commits are logged after
                        // they land, so the fresh snapshot is at least that new).
                        let known_len = log.lock().unwrap().len();
                        let fresh = db.read();
                        let fresh_epoch = fresh.epoch() as usize; // == number of commits == log index + 1
                        let expected = {
                            let l = log.lock().unwrap();
                            // epoch e corresponds to log[e - 1]; the log may lag by at most
                            // the commits that landed since `known_len` was read.
                            if fresh_epoch < known_len || fresh_epoch > l.len() {
                                None
                            } else {
                                Some(l[fresh_epoch - 1].clone())
                            }
                        };
                        if let Some(expected) = expected {
                            let verts = fresh.vertex_allocator();
                            let rel = fresh.structural("r").unwrap();
                            for &s in ids.iter() {
                                let mut out = rel.neighbours_out(verts, s).unwrap();
                                out.sort();
                                let mut exp: Vec<_> = ids.iter().copied().filter(|&t| expected.contains(&(s, t))).collect();
                                exp.sort();
                                if out != exp {
                                    saw_problem.store(true, Ordering::SeqCst);
                                }
                            }
                        }
                    }
                }));
            }

            let writer_db = Arc::clone(&db);
            let writer_ids = Arc::clone(&ids);
            let writer_log = Arc::clone(&log);
            let writer = thread::spawn(move || {
                barrier.wait();
                let mut rng = Lcg(0xB0B0_0000 ^ iter as u64);
                let mut reference = writer_log.lock().unwrap().last().unwrap().clone();
                for _ in 0..COMMITS {
                    let mut next = reference.clone();
                    writer_db
                        .commit(|w| {
                            let verts = w.vertex_allocator().clone();
                            let rel = w.structural_mut("r").unwrap();
                            for _ in 0..6 {
                                let s = writer_ids[rng.below(VERTICES)];
                                let t = writer_ids[rng.below(VERTICES)];
                                if rng.below(2) == 0 {
                                    rel.add_edge(&verts, s, t).unwrap();
                                    next.insert((s, t));
                                } else {
                                    rel.remove_edge(&verts, s, t).unwrap();
                                    next.remove(&(s, t));
                                }
                            }
                            Ok(())
                        })
                        .unwrap();
                    reference = next;
                    // Logged only after the commit landed (see the reader's ordering note).
                    writer_log.lock().unwrap().push(reference.clone());
                }
            });

            for h in handles {
                h.join().unwrap();
            }
            writer.join().unwrap();
            assert!(!saw_problem.load(Ordering::SeqCst), "iteration {iter}: a pinned or fresh snapshot misreported its edge set");

            // Final state matches the writer's last logged reference exactly.
            let final_snap = db.read();
            let final_ref = log.lock().unwrap().last().unwrap().clone();
            assert_matches_reference(&final_snap, "r", &ids, &final_ref, &format!("iteration {iter}: final"));
        }
    }

    /// **Informational, not a hard assertion:** commit latency at 10^5 edges (10^6 with
    /// `NODUS_TIMING_LARGE=1`) for a single-edge add and a single-edge delete, and the fraction
    /// of it spent holding the database-wide exclusive guard (the only time readers'
    /// GraphBLAS-backed accessors are blocked). Prints, and only asserts the structural facts:
    /// one level after each commit, the merged level's `nnz` is right, the guarded time is
    /// bounded far below the total. Run with `--nocapture` (and `--release`) for the numbers
    /// quoted in `docs/V0-SCAFFOLD-STATUS.md` §24.
    #[test]
    fn timing_commit_latency_and_guarded_fraction_at_scale() {
        let edges: u64 = if std::env::var_os("NODUS_TIMING_LARGE").is_some() { 1_000_000 } else { 100_000 };
        let vertices: u64 = (edges / 10).max(1024);
        let db = Database::new();
        let ctx = Context::new();
        let mut ids = Vec::with_capacity(vertices as usize);
        let t_bulk = std::time::Instant::now();
        let bulk_stats = db
            .commit_with_stats(|w| {
                w.insert_structural("big", StructuralRelation::new(&ctx).unwrap())?;
                for _ in 0..vertices {
                    ids.push(w.vertex_allocator_mut().allocate_id());
                }
                let verts = w.vertex_allocator().clone();
                let rel = w.structural_mut("big").unwrap();
                let mut rng = Lcg(0x7177_1000);
                let mut n = 0u64;
                while n < edges {
                    let s = ids[rng.below(vertices as usize)];
                    let t = ids[rng.below(vertices as usize)];
                    if rel.add_edge(&verts, s, t).unwrap() {
                        n += 1;
                    }
                }
                Ok(())
            })
            .unwrap();
        let bulk_total = t_bulk.elapsed();
        let nnz = db.read().structural("big").unwrap().levels()[0].adds_nnz();
        assert_eq!(nnz, edges);

        // Single-edge add commit against the 10^5/10^6-edge relation.
        let a = ids[0];
        let b = ids[1];
        let (add_total, add_stats) = {
            let t = std::time::Instant::now();
            let st = db
                .commit_with_stats(|w| {
                    let verts = w.vertex_allocator().clone();
                    // Pick a pair not yet present.
                    let rel = w.structural_mut("big").unwrap();
                    let mut k = 2;
                    loop {
                        if rel.add_edge(&verts, a, ids[k]).unwrap() {
                            break;
                        }
                        k += 1;
                    }
                    Ok(())
                })
                .unwrap();
            (t.elapsed(), st)
        };
        let after_add = db.read();
        assert_eq!(after_add.structural("big").unwrap().levels().len(), 1);
        assert_eq!(after_add.structural("big").unwrap().levels()[0].adds_nnz(), edges + 1);

        // Single-edge delete commit.
        let (del_total, del_stats) = {
            let t = std::time::Instant::now();
            let st = db
                .commit_with_stats(|w| {
                    let verts = w.vertex_allocator().clone();
                    let rel = w.structural_mut("big").unwrap();
                    // Delete the edge we just added (known present) -- and `b` may or may not
                    // be a neighbour; only the known one counts.
                    let outs = rel.neighbours_out(&verts, a).unwrap();
                    assert!(!outs.is_empty());
                    assert!(rel.remove_edge(&verts, a, outs[0]).unwrap());
                    let _ = b;
                    Ok(())
                })
                .unwrap();
            (t.elapsed(), st)
        };
        let after_del = db.read();
        assert_eq!(after_del.structural("big").unwrap().levels()[0].adds_nnz(), edges);
        // The reader that pinned `after_add` still sees its own level.
        assert_eq!(after_add.structural("big").unwrap().levels()[0].adds_nnz(), edges + 1);

        let pct = |g: std::time::Duration, t: std::time::Duration| 100.0 * g.as_secs_f64() / t.as_secs_f64().max(1e-12);
        println!("[timing] edges={edges} vertices={vertices} (profile: {})", if cfg!(debug_assertions) { "debug" } else { "release" });
        println!(
            "[timing] bulk-load commit: total={bulk_total:?} merge+copy(unguarded)={:?} guarded={:?} ({:.3}% of total)",
            bulk_stats.unguarded, bulk_stats.guarded, pct(bulk_stats.guarded, bulk_total)
        );
        println!(
            "[timing] single-edge ADD commit @ nnz={edges}: total={add_total:?} merge+copy(unguarded)={:?} guarded={:?} ({:.3}% of total)",
            add_stats.unguarded, add_stats.guarded, pct(add_stats.guarded, add_total)
        );
        println!(
            "[timing] single-edge DELETE commit @ nnz={}: total={del_total:?} merge+copy(unguarded)={:?} guarded={:?} ({:.3}% of total)",
            edges + 1, del_stats.unguarded, del_stats.guarded, pct(del_stats.guarded, del_total)
        );
        // Structural sanity only: the guard is held for the O(1) load, so it must be a small
        // fraction of a commit that merges 10^5+ entries. Generous bound, not a benchmark.
        assert!(add_stats.guarded < add_total / 2, "guarded time should be a small fraction of the commit");
        assert!(del_stats.guarded < del_total / 2, "guarded time should be a small fraction of the commit");
    }
}
