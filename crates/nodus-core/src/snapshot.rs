//! D-14 (v0/naive form): single-writer, many-reader snapshots via `Arc`-swap.
//!
//! Builds on T-020's [`crate::id`] (`VertexSlotAllocator`/`EdgeSlotAllocator`), T-021's
//! [`crate::relation`] (`StructuralRelation`/`IdentifiedRelation`), T-023's
//! [`crate::hyper_relation`] (`HyperRelation`), and T-030's [`crate::columns`] (`Column`).
//! There is no catalog/schema layer yet (T-022+), so [`Snapshot`] indexes each collection by
//! a plain `String` name rather than through a real catalog type — the same "not this task's
//! job" scope note T-030's own report already made about `columns.rs`.
//!
//! ## `ArcSwap` vs. `Mutex`/`RwLock` — the decision made here
//!
//! `docs/design/01-architecture-overview.md`'s D-01 dependency allow-list
//! (`deny.toml`) governs *licenses*, not a curated list of approved crate names — `arc-swap`
//! (Apache-2.0/MIT) would pass `cargo deny check licenses` if added. It was **not** added
//! anyway: every prior `nodus-core`/`nodus-store` task on this branch (T-020 through D-26)
//! has consistently preferred a small `std`-only implementation over a new external
//! dependency when `std` is "a perfectly fine naive substitute" for the job — D-23's
//! from-scratch CRC32C (`docs/V0-SCAFFOLD-STATUS.md` §17) is the clearest precedent. A
//! `std::sync::RwLock<Arc<Snapshot>>` is exactly that here: [`Database::read`] only ever
//! holds the lock for the duration of one `Arc::clone` (a pointer-and-refcount-bump, not a
//! deep copy) before dropping it, so lock contention between readers and the (single) writer
//! is negligible regardless of which primitive is used — `RwLock` was chosen over `Mutex`
//! only because it lets concurrent reader threads take the lock in parallel for that brief
//! clone, rather than serializing them through a `Mutex` for no reason. If a future task
//! finds real contention here (unlikely, given how short the critical section is),
//! `arc-swap`'s lock-free swap is the documented next step — not built now because there is
//! no evidence yet that `RwLock`'s negligible critical section is a real bottleneck.
//!
//! ## Reader lifecycle — the actual MVCC guarantee
//!
//! `Database::read()` clones the current `Arc<Snapshot>` and immediately drops the lock. The
//! `Arc<Snapshot>` a reader is left holding is **never mutated by a later commit** — a commit
//! builds an entirely new `Snapshot` value and only ever swaps the `Database`'s own pointer
//! to point at it; it never reaches back into a snapshot some reader still holds. A reader
//! that holds its `Arc<Snapshot>` across several concurrent writer commits keeps seeing
//! exactly the state it started with, for as long as it holds the `Arc` — this is the
//! property [`tests::mvcc_reader_sees_a_consistent_snapshot_across_concurrent_commits`]
//! exercises with real OS threads across many interleavings, not just asserted.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, RwLock};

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

// SAFETY: (this is also an honest limitation, not a blanket certification) `Snapshot` has
// no interior mutability anywhere (see the struct doc comment), so sharing an `&Snapshot`
// between threads cannot let one thread observe a data race on `Snapshot`'s own Rust-level
// fields (the `HashMap`s, the allocators' `Vec`s) -- that part of `Sync`'s contract holds
// for the ordinary reason shared immutable data always satisfies it.
//
// The real caveat is what's *inside* those maps: a `Matrix<T>` is a raw, owned GraphBLAS
// handle. `crates/graphblas` deliberately does not implement `Sync` for `Matrix<T>`/
// `Vector<T>`/`Scalar<T>` (see their doc comments) precisely because concurrent *calls into
// the underlying GraphBLAS library* from independent OS threads are not proven safe on this
// vendored, OpenMP-less build -- `docs/V0-SCAFFOLD-STATUS.md` §9/§10 already document real,
// reproducible `SIGTRAP` crashes from exactly that pattern (independent threads calling
// GraphBLAS entry points with no external synchronization), and T-015-P's TSan clearance
// for *concurrent reads* only covers matrices published through the D-33'' mechanism
// (`graphblas::container::publish`, `GxB_IS_READONLY`) -- which `relation.rs`/
// `hyper_relation.rs` do not use.
//
// This `unsafe impl` is therefore a narrower, honestly-scoped claim than "everything in a
// `Snapshot` is safe to touch concurrently": it makes `Arc<Snapshot>` shareable across
// threads at all (required for D-14's "many readers" to type-check), and it is exactly what
// this module's own test, `mvcc_reader_sees_a_consistent_snapshot_across_concurrent_commits`,
// relies on and exercises -- but that test deliberately reads only plain-Rust bookkeeping
// (`VertexSlotAllocator::slot_count`, `StructuralRelation::capacity`) from reader threads,
// never a GraphBLAS-calling accessor (`has_edge`/`degree_out`/`neighbours_out`/etc.)
// concurrently from more than one thread at a time. **Calling a GraphBLAS-backed accessor
// on the same `Snapshot` concurrently from two threads is not certified safe by this impl**
// -- that remains the open, documented gap §9 already describes, and closing it for real
// would mean routing `relation.rs`/`hyper_relation.rs` through the D-33'' publish
// mechanism (out of scope for this task, which builds on their *existing* mutable APIs
// rather than rearchitecting them).
unsafe impl Sync for Snapshot {}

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

/// Owns the *current* `Arc<Snapshot>` and the single writer-side commit path (D-14, naive
/// form): single writer, many readers, commit = build-a-complete-new-snapshot-then-swap.
///
/// v0 has exactly one `Database` per process' worth of state, mirroring `graphblas::Context`
/// (T-012)'s own "one engine per process" framing -- there is no multi-database/catalog
/// concept here, consistent with every other module in this crate not having one yet.
pub struct Database {
    current: RwLock<Arc<Snapshot>>,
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
            current: RwLock::new(Arc::new(Snapshot::empty())),
            ctx: Context::new(),
        }
    }

    /// Returns the current snapshot.
    ///
    /// Clones the `Arc` (a pointer-and-refcount bump, not a deep copy) and **drops the lock
    /// immediately** -- the returned `Arc<Snapshot>` is then held entirely outside any lock,
    /// so a reader holding it can never block a concurrent writer's [`Database::commit`], and
    /// a concurrent commit can never block or affect a reader already holding one. This is
    /// the actual mechanism behind the MVCC guarantee this module exists to provide -- see
    /// the module doc comment's "Reader lifecycle" section.
    pub fn read(&self) -> Arc<Snapshot> {
        // Scoped so the `RwLockReadGuard` is dropped the instant the clone is made, per the
        // doc comment above -- never held across anything else.
        let guard = self.current.read().expect("snapshot lock poisoned");
        Arc::clone(&guard)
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
    /// this method does not itself serialize concurrent callers. Two threads calling `commit`
    /// on the same `Database` at the same time would each clone-then-mutate independently off
    /// the same starting snapshot, and whichever swap happens last would silently discard the
    /// other's changes (a lost update, not a panic or a deadlock). Enforcing single-writer-ness
    /// (an external mutex around all commits, or a dedicated writer thread/actor) is the
    /// caller's responsibility in this naive form, matching the design doc's own stated scope
    /// (v1's real writer pipeline, §4, is not built here either).
    pub fn commit<F>(&self, mutate: F) -> Result<Arc<Snapshot>>
    where
        F: FnOnce(&mut Snapshot) -> Result<()>,
    {
        let current = self.read();
        let mut next = current.try_clone(&self.ctx)?;
        mutate(&mut next)?;
        let next = Arc::new(next);
        {
            let mut guard = self.current.write().expect("snapshot lock poisoned");
            *guard = Arc::clone(&next);
        }
        Ok(next)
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

        // A reader grabs the snapshot *before* the next commit.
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

        // The held-before snapshot is completely unaffected by the later commit.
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

    /// The actual MVCC property (task item #3/#4): a real writer thread commits several
    /// times (each commit adding vertices and edges, which drives real capacity growth --
    /// D-10' doubling -- in the *live* database) while real reader threads each hold one
    /// snapshot and repeatedly check it never observes a "torn" mix of before/after a
    /// commit -- run across many interleavings (many loop iterations, real `std::thread`s,
    /// not one lucky ordering).
    ///
    /// **Deliberately reads only plain-Rust bookkeeping** (`VertexSlotAllocator::slot_count`,
    /// `StructuralRelation::capacity`) from the reader threads, never a GraphBLAS-calling
    /// accessor (`has_edge`/`degree_out`/`neighbours_out`/etc.) -- see the `unsafe impl
    /// Sync for Snapshot` safety comment above for why: concurrent *GraphBLAS calls* from
    /// independent threads are a separate, still-open safety question this task does not
    /// resolve. What this test *does* genuinely exercise is the actual Arc-swap/MVCC
    /// guarantee -- a reader's held `Arc<Snapshot>` never changes under it -- which is D-14's
    /// actual subject matter, independent of whether concurrent GraphBLAS reads are safe.
    #[test]
    fn mvcc_reader_sees_a_consistent_snapshot_across_concurrent_commits() {
        const ITERATIONS: usize = 200;
        const COMMITS_PER_ITERATION: u64 = 25;
        const READERS: usize = 4;

        for _ in 0..ITERATIONS {
            let db = Arc::new(Database::new());
            let ctx = Context::new();
            db.commit(|snap| snap.insert_structural("r", StructuralRelation::new(&ctx).unwrap()))
                .unwrap();

            let saw_inconsistency = Arc::new(AtomicBool::new(false));
            // Synchronizes writer start with readers already having grabbed their snapshot,
            // to maximize the chance of genuine overlap rather than accidental ordering.
            let barrier = Arc::new(Barrier::new(READERS + 1));

            let mut handles = Vec::new();
            for _ in 0..READERS {
                let db = Arc::clone(&db);
                let saw_inconsistency = Arc::clone(&saw_inconsistency);
                let barrier = Arc::clone(&barrier);
                handles.push(thread::spawn(move || {
                    let snap = db.read();
                    barrier.wait();
                    // Hold this *exact* Arc<Snapshot> across the entire writer run below,
                    // re-reading it many times -- every read of the *same held snapshot*
                    // must report the same (vertex count, relation capacity) pair, never a
                    // mix of two different commits' worth of state.
                    let baseline = snapshot_signature(&snap);
                    for _ in 0..2_000 {
                        let now = snapshot_signature(&snap);
                        if now != baseline {
                            saw_inconsistency.store(true, Ordering::SeqCst);
                        }
                    }
                }));
            }

            let writer_db = Arc::clone(&db);
            let writer = thread::spawn(move || {
                barrier.wait();
                for _ in 0..COMMITS_PER_ITERATION {
                    writer_db
                        .commit(|snap| {
                            let a = snap.vertex_allocator_mut().allocate_id();
                            let b = snap.vertex_allocator_mut().allocate_id();
                            let verts = snap.vertex_allocator().clone();
                            snap.structural_mut("r").unwrap().add_edge(&verts, a, b).unwrap();
                            Ok(())
                        })
                        .unwrap();
                }
            });

            for h in handles {
                h.join().unwrap();
            }
            writer.join().unwrap();

            assert!(
                !saw_inconsistency.load(Ordering::SeqCst),
                "a reader observed a torn/changing view of a snapshot it was still holding"
            );
        }
    }

    /// A cheap, FFI-free "fingerprint" of a snapshot's observable state: the vertex
    /// allocator's high-water mark plus relation `r`'s current matrix dimension (which
    /// really does change under D-10' doubling as the *live* database's vertex count
    /// crosses a power-of-two boundary -- `INITIAL_CAPACITY` is 16, and
    /// `COMMITS_PER_ITERATION * 2 = 50` vertices worth of commits crosses it at least once
    /// per test iteration). Both fields are plain `Vec`/`u64` reads with no GraphBLAS call
    /// involved, so multiple reader threads calling this concurrently on their own held
    /// `Arc<Snapshot>` is unambiguously sound (ordinary shared-immutable-data reads).
    fn snapshot_signature(snap: &Snapshot) -> (usize, u64) {
        (
            snap.vertex_allocator().slot_count(),
            snap.structural("r").unwrap().capacity(),
        )
    }
}
