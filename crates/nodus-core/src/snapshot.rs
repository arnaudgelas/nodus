//! D-14 (v0/naive form): single-writer, many-reader snapshots via `Arc`-swap.
//!
//! Builds on T-020's [`crate::id`] (`VertexSlotAllocator`/`EdgeSlotAllocator`), T-021's
//! [`crate::relation`] (`StructuralRelation`/`IdentifiedRelation`), T-023's
//! [`crate::hyper_relation`] (`HyperRelation`), and T-030's [`crate::columns`] (`Column`).
//! There is no catalog/schema layer yet (T-022+), so [`Snapshot`] indexes each collection by
//! a plain `String` name rather than through a real catalog type — the same "not this task's
//! job" scope note T-030's own report already made about `columns.rs`.
//!
//! ## Post-hoc soundness fix — read this before assuming `Snapshot` is `Sync`
//!
//! An earlier version of this module shared a single `Snapshot` across reader threads behind
//! `Arc<Snapshot>`, backed by an `unsafe impl Sync for Snapshot {}`. Independent verification
//! found that impl unsound: `Snapshot`'s own safe public accessors
//! (`structural(name).has_edge(..)`/`degree_out(..)`/`neighbours_out(..)`, and the equivalent
//! `IdentifiedRelation`/`HyperRelation` methods) call into a plain, unpublished
//! `graphblas::Matrix<T>`, and `crates/graphblas` deliberately does **not** implement `Sync`
//! for `Matrix<T>` (T-012) — concurrent calls into this vendored, OpenMP-less GraphBLAS build
//! from independent threads reproduce real `SIGTRAP` crashes
//! (`docs/V0-SCAFFOLD-STATUS.md` §9/§10). `unsafe impl Sync for Snapshot` overrode Rust's
//! correct auto-trait inference to make `Arc<Snapshot>` type-check for cross-thread handoff,
//! but never made that crossing actually safe — it just hid the unsoundness from the
//! compiler behind a manual trait impl the old MVCC test never actually exercised (it only
//! read plain-Rust bookkeeping fields concurrently, never a GraphBLAS-backed accessor).
//!
//! **The fix landed here is Option B (a safe stopgap), not Option A (the architecturally
//! correct fix).** Option A would route [`crate::relation`]/[`crate::hyper_relation`]'s
//! storage through the D-33''/T-019'' read-only `PublishedMatrix` mechanism
//! (`crates/graphblas/src/container.rs`), which T-015-P's TSan harness proved sound for
//! *concurrent reads of a published matrix* — but that mechanism's own `PublishedMatrix`
//! does not yet implement `Sync` either (see its doc comment: "v0 has no `Arc`-based sharing
//! story yet — that's v1, D-16"), and wiring `relation.rs`/`hyper_relation.rs` onto it is a
//! multi-hundred-line rewrite of both modules' storage representation and every accessor,
//! plus the commit-path publish/unpublish lifecycle — too large a change to land soundly
//! (and safely for other in-flight work on those modules) inside this bug-fix task. That
//! remains real, open follow-up work; it is not done here.
//!
//! Option B, actually taken: **`Snapshot` is no longer shared across threads at all**, so it
//! has no `Sync` requirement to satisfy and none is claimed. There is no `unsafe impl Sync`
//! anywhere in this module any more.
//!
//! ## `Mutex<Snapshot>`, not `RwLock<Arc<Snapshot>>` — the decision made here
//!
//! The struct-level docs on [`Snapshot`] explain *why* it is safe to construct an owned copy
//! (no interior mutability). The reason the storage below is a plain `std::sync::Mutex`
//! rather than the previous `RwLock<Arc<Snapshot>>` is a hard type-system consequence of that
//! fix, not a style preference: `Arc<T>` is `Send`/`Sync` **only when `T: Send + Sync`**, so
//! once `Snapshot` is honestly not `Sync`, `Arc<Snapshot>` cannot cross a thread boundary at
//! all any more (not even indirectly, e.g. via a `RwLock<Arc<Snapshot>>` field, since
//! `RwLock<T>: Sync` itself requires `T: Send + Sync`). `Mutex<T>`, by contrast, is `Sync`
//! whenever `T: Send` — it does not additionally require `T: Sync`, precisely because a
//! `Mutex` only ever lets *one* thread touch its contents at a time, which is exactly the
//! guarantee `Snapshot`'s GraphBLAS-backed fields need. So `Database` now stores a bare
//! `Mutex<Snapshot>` (no `Arc` in the storage at all): every [`Database::read`] and
//! [`Database::commit`] takes the lock, does a real `Snapshot::try_clone`
//! (`GrB_Matrix_dup`-based deep clone) while holding it, and drops the lock — see each
//! method's doc comment for the exact critical section. `arc-swap` was considered (and
//! rejected, per D-01's license-only allow-list plus this branch's "prefer `std` when it's a
//! perfectly fine naive substitute" precedent, D-23's from-scratch CRC32C being the clearest
//! example) for the *original* cheap-Arc-handoff design; it is moot now, since there is no
//! shareable pointer left to lock-freely swap — reintroducing it is exactly what Option A's
//! `PublishedMatrix`-backed redesign would need to revisit.
//!
//! ## Reader lifecycle — the actual guarantee, honestly restated
//!
//! `Database::read()` takes the lock, deep-clones the current `Snapshot`, and drops the lock
//! before returning the clone to the caller. That clone is **fully independent, owned data**:
//! no later commit can mutate it (there is nothing shared left to mutate), and it involves no
//! `Sync` requirement on `Snapshot` at all, because nothing is ever shared. This is a
//! deliberate, explicit performance regression relative to D-14's original design intent
//! (`Arc`-based "cheap handoff, no copy" reads) traded for actual soundness —
//! [`tests::mvcc_reader_owns_an_independent_clone_across_concurrent_commits`] exercises the
//! property this stopgap actually provides: each reader's owned clone is unaffected by, and
//! independent of, concurrent writer commits, verified with real OS threads across many
//! interleavings.

use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;

use graphblas::Context;

use crate::columns::Column;
use crate::hyper_relation::{HyperRelation, HyperRelationError};
use crate::id::{EdgeSlotAllocator, VertexSlotAllocator};
use crate::relation::{IdentifiedRelation, RelationError, StructuralRelation};

/// Errors that can arise while building or committing a [`Snapshot`].
///
/// Wraps the existing per-module error types (T-021/T-023's `RelationError`/
/// `HyperRelationError`) rather than inventing a parallel error hierarchy — a snapshot
/// operation fails for exactly the same underlying reasons a relation/hyper-relation
/// operation does (a real GraphBLAS error, or a stale id), plus the two cases specific to
/// this module (naming collisions/lookups).
#[derive(Debug)]
pub enum SnapshotError {
    /// A binary-edge relation operation failed (deep-clone during commit, or a caller's
    /// mutation closure).
    Relation(RelationError),
    /// A hyper-relation operation failed (deep-clone during commit, or a caller's mutation
    /// closure).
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

/// An immutable bundle of the entire database's state at one point in time (D-14).
///
/// Genuinely immutable: every field is a plain, owned value with **no interior
/// mutability** anywhere in this type or the types it holds (`StructuralRelation`,
/// `IdentifiedRelation`, `HyperRelation`, `Column`, `SlotAllocator` are all ordinary owned
/// structs — none of them wrap a `Cell`/`RefCell`/`Mutex`/atomic). An `&Snapshot` (or the
/// `Arc<Snapshot>` a reader holds) therefore cannot observe a later writer's changes under
/// any circumstance, by construction, not by convention: there is no shared mutable cell
/// inside a `Snapshot` a writer could reach through even if it tried.
///
/// No catalog/schema layer exists yet (T-022+), so relations/hyper-relations/columns are
/// indexed by a plain `String` name here — a real catalog would replace this indexing, not
/// the snapshot/commit mechanism itself.
pub struct Snapshot {
    vertex_allocator: VertexSlotAllocator,
    edge_allocator: EdgeSlotAllocator,
    structural: HashMap<String, StructuralRelation>,
    identified: HashMap<String, IdentifiedRelation>,
    hyper: HashMap<String, HyperRelation>,
    columns: HashMap<String, Column>,
}

// `Matrix<T>` (inside `StructuralRelation`/`IdentifiedRelation`/`HyperRelation`) has no
// `Debug` impl of its own (it's a raw GraphBLAS handle with no defined textual form), so
// `Snapshot` cannot derive `Debug`. A manual, summary-only impl is enough for test
// assertions/error messages (`Result::unwrap_err` requires the `Ok` type, here
// `Arc<Snapshot>`, to be `Debug`) without pretending a matrix's contents have a meaningful
// text form.
impl fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Snapshot")
            .field("vertices", &self.vertex_allocator.slot_count())
            .field("edges_minted", &self.edge_allocator.slot_count())
            .field("structural_relations", &self.structural.len())
            .field("identified_relations", &self.identified.len())
            .field("hyper_relations", &self.hyper.len())
            .field("columns", &self.columns.len())
            .finish()
    }
}

// NOTE (post-D-14 soundness fix -- see `docs/V0-SCAFFOLD-STATUS.md` §19 "Addendum"): there
// used to be an `unsafe impl Sync for Snapshot {}` right here. It was **wrong** and has been
// removed, not merely re-documented. `Snapshot` really does have no interior mutability at
// the Rust-struct level (the `HashMap`s/`Vec`s), but that is not the whole of what `Sync`
// promises: it promises that `&Snapshot`'s entire *safe* public API -- including
// `structural(name).has_edge(..)`/`degree_out(..)`/`neighbours_out(..)` and the equivalent
// `IdentifiedRelation`/`HyperRelation` accessors, all of which call into the vendored,
// OpenMP-less GraphBLAS build through a plain, unpublished `Matrix<T>` -- is safe to invoke
// concurrently from two threads sharing one `&Snapshot`. It is not: `crates/graphblas`
// deliberately does not implement `Sync` for `Matrix<T>` (T-012), specifically because
// concurrent calls into this GraphBLAS build from independent threads reproduce real
// `SIGTRAP` crashes (`docs/V0-SCAFFOLD-STATUS.md` §9/§10). `unsafe impl Sync for Snapshot`
// silently overrode that correct auto-trait inference so `Arc<Snapshot>` would compile for
// cross-thread reader handoff -- it did not make the crossing sound, it just hid the
// unsoundness from the compiler. The only thing that made the old
// `mvcc_reader_sees_a_consistent_snapshot_across_concurrent_commits` test pass was that it
// happened to call only plain-Rust bookkeeping accessors from its reader threads, never a
// GraphBLAS-backed one -- see that test's current doc comment (renamed
// `mvcc_reader_owns_an_independent_clone_across_concurrent_commits`) for what replaced it
// and why.
//
// Fix chosen: Option B from the task that found this (a safe stopgap, not the
// architecturally-correct fix -- see the status doc for why Option A, routing
// `relation.rs`/`hyper_relation.rs` through the D-33''/T-019'' `PublishedMatrix` mechanism,
// was judged too large a refactor to land soundly in this task). `Snapshot` is simply never
// shared across threads any more: `Database::read()` now hands each caller an **owned, deep
// clone** (`Snapshot::try_clone`, already implemented, real `GrB_Matrix_dup` under the hood)
// instead of a shared `Arc<Snapshot>`. A type nothing ever shares across threads has no
// `Sync` requirement to begin with, so none is asserted here -- correctly: `Snapshot` is not
// `Sync`, and nothing in this module claims otherwise any more.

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
        }
    }

    /// A deep, independent copy of every piece of state in this snapshot: both slot
    /// allocators (plain `Vec` clones), and a real `GrB_Matrix_dup` of every relation's,
    /// hyper-relation's underlying matrix (via `StructuralRelation::try_clone`/
    /// `IdentifiedRelation::try_clone`/`HyperRelation::try_clone`) and a plain `Vec`/`HashMap`
    /// clone of every column (`Column` already derives `Clone` — pure Rust data, no
    /// GraphBLAS handle). This is the naive cost D-14 is explicit about paying: **every**
    /// commit does this once, over the *entire current state*, not just the parts a
    /// transaction actually touches — see [`Database::commit`]'s doc comment for the cost
    /// model stated plainly.
    pub fn try_clone(&self, ctx: &Context) -> Result<Self> {
        let mut structural = HashMap::with_capacity(self.structural.len());
        for (name, rel) in &self.structural {
            structural.insert(name.clone(), rel.try_clone(ctx)?);
        }
        let mut identified = HashMap::with_capacity(self.identified.len());
        for (name, rel) in &self.identified {
            identified.insert(name.clone(), rel.try_clone(ctx)?);
        }
        let mut hyper = HashMap::with_capacity(self.hyper.len());
        for (name, rel) in &self.hyper {
            hyper.insert(name.clone(), rel.try_clone(ctx)?);
        }
        Ok(Self {
            vertex_allocator: self.vertex_allocator.clone(),
            edge_allocator: self.edge_allocator.clone(),
            structural,
            identified,
            hyper,
            columns: self.columns.clone(),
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

    /// A mutable handle to the vertex allocator -- only meaningful inside a
    /// [`Database::commit`] mutation closure, which operates on a private, not-yet-published
    /// copy of the snapshot.
    pub fn vertex_allocator_mut(&mut self) -> &mut VertexSlotAllocator {
        &mut self.vertex_allocator
    }

    /// A mutable handle to the edge allocator -- see
    /// [`Snapshot::vertex_allocator_mut`]'s doc comment.
    pub fn edge_allocator_mut(&mut self) -> &mut EdgeSlotAllocator {
        &mut self.edge_allocator
    }

    /// Looks up a structural relation by name.
    pub fn structural(&self, name: &str) -> Option<&StructuralRelation> {
        self.structural.get(name)
    }

    /// A mutable handle to a structural relation by name -- see
    /// [`Snapshot::vertex_allocator_mut`]'s doc comment on when this is meaningful.
    pub fn structural_mut(&mut self, name: &str) -> Option<&mut StructuralRelation> {
        self.structural.get_mut(name)
    }

    /// Declares a new, named structural relation, starting empty. Fails if `name` is
    /// already declared (as any of structural/identified/hyper -- one flat namespace, since
    /// there's no catalog yet to enforce this more richly).
    pub fn insert_structural(&mut self, name: impl Into<String>, rel: StructuralRelation) -> Result<()> {
        let name = name.into();
        self.check_name_free(&name)?;
        self.structural.insert(name, rel);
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

    /// Declares a new, named identified relation. See [`Snapshot::insert_structural`]'s doc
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

    /// Declares a new, named hyper-relation. See [`Snapshot::insert_structural`]'s doc
    /// comment on the shared-namespace/name-collision rule.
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
    /// [`Snapshot::insert_structural`]'s doc comment on the shared-namespace/name-collision
    /// rule.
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

/// Owns the *current* [`Snapshot`] and the single writer-side commit path (D-14, naive
/// form): single writer, many readers, commit = build-a-complete-new-snapshot-then-swap.
///
/// v0 has exactly one `Database` per process' worth of state, mirroring `graphblas::Context`
/// (T-012)'s own "one engine per process" framing -- there is no multi-database/catalog
/// concept here, consistent with every other module in this crate not having one yet.
///
/// Storage is a bare `Mutex<Snapshot>`, not the `Arc<Snapshot>`-behind-a-lock this used to
/// be -- see the module doc comment's "`Mutex<Snapshot>`, not `RwLock<Arc<Snapshot>>`"
/// section for exactly why that's a forced consequence of `Snapshot` genuinely not being
/// `Sync`, not a style choice.
pub struct Database {
    current: Mutex<Snapshot>,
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
            current: Mutex::new(Snapshot::empty()),
            ctx: Context::new(),
        }
    }

    /// Returns an owned, independent copy of the current snapshot.
    ///
    /// **Post-soundness-fix behavior (see the module doc comment's "Post-hoc soundness fix"
    /// and "Reader lifecycle" sections, and `docs/V0-SCAFFOLD-STATUS.md` §19):** this used
    /// to hand out a cheap `Arc::clone` of a shared `Snapshot`. It no longer does, because
    /// `Snapshot` is not actually `Sync` -- sharing one across reader threads was unsound for
    /// any caller touching a GraphBLAS-backed accessor concurrently. Instead, `read()` takes
    /// the lock just long enough to call [`Snapshot::try_clone`] on the current snapshot (a
    /// real, `GrB_Matrix_dup`-based deep clone of every relation/hyper-relation, per
    /// `Database::commit`'s cost-model doc comment below) and **drops the lock before
    /// returning** -- so the returned clone is fully independent of the live `Database` and
    /// of every other reader, and a concurrent [`Database::commit`] can neither block nor
    /// affect it once it's been handed back. This is a deliberate performance regression
    /// relative to D-14's original "cheap Arc handoff, no copy" intent, traded for actual
    /// soundness; see the module doc comment for what closing it for real (Option A) would
    /// require.
    pub fn read(&self) -> Result<Snapshot> {
        // Scoped so the `MutexGuard` is dropped the instant the clone finishes -- never held
        // across anything else.
        let guard = self.current.lock().expect("snapshot lock poisoned");
        guard.try_clone(&self.ctx)
    }

    /// Commits a batch of mutations, publishing a brand-new snapshot atomically.
    ///
    /// **Cost model, stated plainly (the naive-form limitation this task is explicit about
    /// paying for now):** every call to `commit` deep-clones the *entire current snapshot*
    /// (every relation's/hyper-relation's matrix via real `GrB_Matrix_dup`, every column, both
    /// slot allocators) before `mutate` even runs -- **O(current state size), not O(changes
    /// in this transaction)**. A database with a million-edge relation pays for duplicating
    /// that whole relation on every single commit, even a commit that adds one edge to an
    /// unrelated, tiny relation. This is *exactly* the cost `docs/design/06-concurrency-v1.md`
    /// §2's `Base + Δ⁺/Δ⁻` incremental-fold design (D-15/D-16) exists to eliminate --
    /// currently (see this module's own doc comment) -- so it is
    /// not fixed here. D-14's naive form is deliberately just "plain MVCC pointer-swapping,"
    /// not an optimized version of it.
    ///
    /// Single-writer is assumed, exactly as D-14 specifies ("single writer, many readers") --
    /// this method does not itself serialize concurrent callers against each other for
    /// correctness of the *mutation*: the deep-clone-to-build-a-working-copy step below is
    /// taken under the lock (so it never races a concurrent commit's own clone-or-swap), but
    /// the `mutate` closure itself runs *outside* the lock, so two overlapping `commit` calls
    /// would each mutate independently off whichever snapshot was current when each one took
    /// its clone, and whichever finishes and swaps last would silently discard the other's
    /// changes (a lost update, not a panic or a deadlock). Enforcing single-writer-ness (an
    /// external mutex around all commits, or a dedicated writer thread/actor) is the caller's
    /// responsibility in this naive form, matching the design doc's own stated scope (v1's
    /// real writer pipeline, §4, is not built here either).
    ///
    /// Returns `Ok(())` on success -- there is no cheap `Arc<Snapshot>` left to hand back for
    /// free (see the module doc comment); a caller that wants the freshly-committed state
    /// should call [`Database::read`] afterwards, which pays its own documented clone cost.
    pub fn commit<F>(&self, mutate: F) -> Result<()>
    where
        F: FnOnce(&mut Snapshot) -> Result<()>,
    {
        let mut next = {
            let guard = self.current.lock().expect("snapshot lock poisoned");
            guard.try_clone(&self.ctx)?
        };
        mutate(&mut next)?;
        let mut guard = self.current.lock().expect("snapshot lock poisoned");
        *guard = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Barrier};
    use std::thread;

    #[test]
    fn empty_database_has_no_vertices_and_no_relations() {
        let db = Database::new();
        let snap = db.read().unwrap();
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

        // A reader grabs an owned clone *before* the next commit.
        let before = db.read().unwrap();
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

        // The reader's earlier owned clone is completely unaffected by the later commit --
        // it was never shared with the writer to begin with.
        assert_eq!(before.vertex_allocator().slot_count(), 0);
        assert!(before.structural("knows").unwrap().capacity() > 0);

        // A fresh read sees the new state.
        let after = db.read().unwrap();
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

    /// Replaces the pre-fix `mvcc_reader_sees_a_consistent_snapshot_across_concurrent_commits`
    /// test, which only ever proved the *type-level* `Arc<Snapshot>`-sharing mechanism worked
    /// -- it deliberately read only plain-Rust bookkeeping fields
    /// (`VertexSlotAllocator::slot_count`/`StructuralRelation::capacity`) from its reader
    /// threads, so it never actually exercised the hazard the (now-removed) `unsafe impl Sync
    /// for Snapshot` was supposed to certify.
    ///
    /// This test exercises the property this module's fix actually provides (Option B, see
    /// the module doc comment): a real writer thread commits many times (each commit adding
    /// two vertices and one edge to relation `r`) while several real reader threads each call
    /// [`Database::read`] repeatedly, taking their **own independent owned clone** every
    /// time, and call genuinely GraphBLAS-backed accessors --
    /// [`StructuralRelation::has_edge`]/[`StructuralRelation::degree_out`] -- concurrently
    /// from those separate threads, on their own separately-owned snapshots. That is exactly
    /// the concurrent-access pattern that was previously untested and unsound (many threads
    /// touching GraphBLAS-backed state at the same time): it is sound here specifically
    /// *because* no `Snapshot` is ever shared between threads any more -- each thread's
    /// `has_edge`/`degree_out` calls run against a matrix only that thread owns, so there is
    /// no concurrent access to any single `Matrix<T>` for GraphBLAS's own (non-`Sync`) API to
    /// object to. Also asserts the clones are *correct*, not just "don't crash": every edge a
    /// reader can prove (via a shared, writer-appended log) was committed before it took its
    /// clone must actually be present with the right degree in that clone.
    #[test]
    fn each_reader_gets_an_independent_correct_clone_verified_via_graphblas_accessors() {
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
            // by its own `Mutex` -- readers use it to know a *lower bound* on what a
            // just-taken clone must contain (see the ordering note in the reader loop below).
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
                handles.push(thread::spawn(move || {
                    barrier.wait();
                    for _ in 0..READS_PER_READER {
                        // Capture the "known committed" log *before* taking the clone: the
                        // writer only appends to the log after its commit has already landed
                        // (see the writer loop below), so anything in `known` at this point
                        // happened-before this `db.read()` call in program order on this
                        // thread -- and commits are monotonic (only ever add vertices/edges,
                        // never remove), so the clone taken next is guaranteed to contain at
                        // least everything in `known`. Capturing the two in the other order
                        // would let a commit race in between and record an edge the clone
                        // (taken first) could legitimately not have yet -- a false failure,
                        // not a real one.
                        let known = edges_committed.lock().expect("log lock poisoned").clone();
                        let snap = db.read().expect("snapshot clone failed");
                        let verts = snap.vertex_allocator();
                        let rel = snap.structural("r").expect("relation r must exist");
                        for (a, b) in known {
                            // Real GraphBLAS-backed accessors, called concurrently from
                            // multiple reader threads -- each against its *own* independently
                            // cloned `Matrix<bool>`, never a `Matrix` any other thread can
                            // also reach. This is the property the old, removed `unsafe impl
                            // Sync for Snapshot` claimed but never actually made safe.
                            match rel.has_edge(verts, a, b) {
                                Ok(true) => {}
                                _ => saw_problem.store(true, Ordering::SeqCst),
                            }
                            match rel.degree_out(verts, a) {
                                Ok(d) if d >= 1 => {}
                                _ => saw_problem.store(true, Ordering::SeqCst),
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
                "a reader's independently-cloned snapshot was missing or misreported an edge \
                 that was already committed before the clone was taken"
            );
        }
    }
}
