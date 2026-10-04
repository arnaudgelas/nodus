//! [`Database`] (open in-memory / `save` / `load`) and [`WriteTxn`] (the single-writer
//! mutation API).
//!
//! The facade owns its own `Mutex<Arc<Snapshot>>` rather than wrapping
//! `nodus_core::Database`, for one reason: the core type has no constructor from an existing
//! `Snapshot`, and [`Database::load`] must install the snapshot a checkpoint produced. The
//! commit lifecycle is otherwise identical to `nodus_core::Database::commit_with_stats`
//! (`Snapshot::to_working` -> mutate -> `WorkingSnapshot::publish_with_policy` -> swap the
//! `Arc`), using the same public core methods. What the facade adds on top is a real
//! single-writer guarantee: [`Database::write`] hands out at most one open [`WriteTxn`] at a
//! time (the core documents that overlapping commits are a lost update and leaves exclusion
//! to the caller).

use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};

use nodus_core::snapshot::{Snapshot as CoreSnapshot, WorkingSnapshot};
use nodus_core::{
    Column, CommitStats, CompactionPolicy, CompactionReport, Compactor, Context, EdgeId, EdgeSlotAllocator, HyperRelation,
    IdentifiedRelation, SlotReusePolicy, SnapshotRegistry, StructuralRelation, Value, VertexId, VertexSlotAllocator,
};
use nodus_core::maintenance::compact_pass;
use nodus_store::CheckpointStore;

use crate::error::{Error, Result};
use crate::snapshot::Snapshot;

/// Prefix of the property column that backs a label. `nodus-core` has no label vector
/// distinct from a property column (D-09 is realised as a `Bool` column per label), so the
/// facade reserves this prefix: `set_label(v, "Person")` writes `true` into the column
/// `"@label:Person"`. Plans show the column name (`PlanOp::LabelScan { column: "@label:Person", .. }`).
pub const LABEL_COLUMN_PREFIX: &str = "@label:";

/// The column name backing `label`.
pub fn label_column(label: &str) -> String {
    format!("{LABEL_COLUMN_PREFIX}{label}")
}

/// S-01 fork guard, pure form: refuse when `owner != current` unless `allow` (the value of
/// `NODUS_ALLOW_FORK`) is truthy. Same truthy set as the Python binding.
fn fork_check(owner: u32, current: u32, allow: Option<&str>) -> Result<()> {
    if owner == current || matches!(allow.map(str::trim), Some("1" | "on" | "true" | "yes")) {
        return Ok(());
    }
    Err(Error::ForkUnsafe { owner, current })
}

struct Inner {
    /// The pid that opened this database (S-01). Compared against the current pid on entry
    /// to the fallible operations; opening a database in a forked child records the child's
    /// pid, so open-after-fork is unaffected.
    owner_pid: u32,
    /// Where "the current pid" comes from; `std::process::id` outside tests.
    pid_source: fn() -> u32,
    current: Mutex<Arc<CoreSnapshot>>,
    /// `true` while a [`WriteTxn`] is open. Paired with `writer_cv` so [`Database::write`]
    /// can block until the open transaction commits or drops.
    writer_busy: Mutex<bool>,
    writer_cv: Condvar,
    policy: Mutex<CompactionPolicy>,
    /// Opt-in epoch retirement of freed slots; see [`SlotReusePolicy`].
    slot_reuse: Mutex<SlotReusePolicy>,
    /// Reader-pinning ledger (weak refs to every published snapshot) epoch retirement reads.
    registry: SnapshotRegistry,
    ctx: Context,
}

/// One compaction pass over `inner`'s current snapshot (plan off-lock, compare-and-swap).
fn compact_inner(inner: &Arc<Inner>, policy: CompactionPolicy) -> std::result::Result<CompactionReport, nodus_core::SnapshotError> {
    compact_pass(
        || Arc::clone(&inner.current.lock().expect("snapshot lock poisoned")),
        |expected, next| {
            let mut guard = inner.current.lock().expect("snapshot lock poisoned");
            if Arc::ptr_eq(&guard, expected) {
                inner.registry.register(&next);
                *guard = next;
                true
            } else {
                false
            }
        },
        policy,
    )
}

impl Inner {
    fn check_fork(&self) -> Result<()> {
        let current = (self.pid_source)();
        if current == self.owner_pid {
            return Ok(());
        }
        fork_check(self.owner_pid, current, std::env::var("NODUS_ALLOW_FORK").ok().as_deref())
    }
}

/// An embedded hypergraph database: one current, immutable, shareable [`Snapshot`], a single
/// writer, and checkpoint save/load. Cheap to clone (a handle over shared state); every clone
/// sees the same database.
#[derive(Clone)]
pub struct Database {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Database {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Database").field("snapshot", self.snapshot().core()).finish()
    }
}

impl Default for Database {
    fn default() -> Self {
        Self::open_in_memory()
    }
}

impl Database {
    fn from_core(snapshot: CoreSnapshot, policy: CompactionPolicy, ctx: Context) -> Self {
        let first = Arc::new(snapshot);
        let registry = SnapshotRegistry::new();
        registry.register(&first);
        Database {
            inner: Arc::new(Inner {
                owner_pid: std::process::id(),
                pid_source: std::process::id,
                current: Mutex::new(first),
                writer_busy: Mutex::new(false),
                writer_cv: Condvar::new(),
                policy: Mutex::new(policy),
                slot_reuse: Mutex::new(SlotReusePolicy::Immediate),
                registry,
                ctx,
            }),
        }
    }

    /// A fresh, empty, in-memory database compacting after every commit
    /// ([`CompactionPolicy::EveryCommit`]).
    pub fn open_in_memory() -> Self {
        Self::with_policy(CompactionPolicy::EveryCommit)
    }

    /// A fresh, empty, in-memory database with an explicit [`CompactionPolicy`].
    pub fn with_policy(policy: CompactionPolicy) -> Self {
        Self::from_core(CoreSnapshot::empty(), policy, Context::new())
    }

    /// Opens the checkpoint store at `path` and loads the current checkpoint. A directory
    /// with no checkpoint yet (or that does not exist) yields an empty database, so
    /// `load` followed by `save` is the ordinary open-or-create sequence.
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let ctx = Context::new();
        let store = CheckpointStore::open(path)?;
        let snapshot = match store.load(&ctx)? {
            Some(loaded) => loaded.into_snapshot(),
            None => CoreSnapshot::empty(),
        };
        Ok(Self::from_core(snapshot, CompactionPolicy::EveryCommit, ctx))
    }

    /// Writes the current snapshot as a new checkpoint under `path` (D-24: `MANIFEST` by
    /// atomic rename, previous checkpoint GC'd). Returns the checkpoint sequence number.
    /// Readers and an open [`WriteTxn`] are not blocked; the checkpoint is of the snapshot
    /// current when this is called.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<u64> {
        self.check_fork()?;
        let store = CheckpointStore::open(path)?;
        let snap = self.snapshot_unchecked();
        Ok(store.save(snap.core(), 0)?)
    }

    /// The compaction policy every commit applies. Panics on inherited child use
    /// as described in [`Database::check_fork`].
    pub fn policy(&self) -> CompactionPolicy {
        if let Err(e) = self.check_fork() {
            panic!("{e}");
        }
        *self.inner.policy.lock().expect("policy lock poisoned")
    }

    /// Change the compaction policy for subsequent commits. Panics on inherited child
    /// use as described in [`Database::check_fork`].
    pub fn set_policy(&self, policy: CompactionPolicy) {
        if let Err(e) = self.check_fork() {
            panic!("{e}");
        }
        *self.inner.policy.lock().expect("policy lock poisoned") = policy;
    }

    /// The slot-reuse policy every commit applies (default [`SlotReusePolicy::Immediate`]).
    pub fn slot_reuse(&self) -> SlotReusePolicy {
        if let Err(e) = self.check_fork() {
            panic!("{e}");
        }
        *self.inner.slot_reuse.lock().expect("policy lock poisoned")
    }

    /// Opt in to (or out of) epoch retirement of freed slots for subsequent commits: with
    /// [`SlotReusePolicy::EpochRetired`] a freed slot is not reused until no snapshot a reader
    /// still holds can see it live. Slots already pending stay pending until a later
    /// `EpochRetired` commit releases them. Panics on inherited child use.
    pub fn set_slot_reuse(&self, slot_reuse: SlotReusePolicy) {
        if let Err(e) = self.check_fork() {
            panic!("{e}");
        }
        *self.inner.slot_reuse.lock().expect("policy lock poisoned") = slot_reuse;
    }

    /// The number of distinct published snapshots still alive, the current one included. `1`
    /// means no reader is pinning an older one.
    pub fn live_snapshots(&self) -> usize {
        self.inner.registry.live_snapshots()
    }

    /// One compaction pass **off the commit path**: plan `policy`'s merges against the current
    /// snapshot with no lock held, then publish a same-epoch, same-content snapshot with the
    /// merged levels spliced in. Reads, pinned snapshots and open transactions are unaffected;
    /// merges a concurrent commit invalidated are discarded. [`CompactionPolicy::EveryCommit`]
    /// means full compaction. Pair with [`CompactionPolicy::Deferred`] to keep commits cheap.
    pub fn compact_with(&self, policy: CompactionPolicy) -> Result<CompactionReport> {
        self.check_fork()?;
        Ok(compact_inner(&self.inner, policy)?)
    }

    /// Full compaction of every relation ([`Database::compact_with`] with `EveryCommit`).
    pub fn compact(&self) -> Result<CompactionReport> {
        self.compact_with(CompactionPolicy::EveryCommit)
    }

    /// Start a background [`Compactor`] running [`Database::compact_with`]`(policy)` every
    /// `interval` (and on [`Compactor::wake`]). It holds only a weak reference to the database
    /// state and ends when the last handle drops.
    pub fn spawn_compactor(&self, policy: CompactionPolicy, interval: std::time::Duration) -> Compactor {
        let weak = Arc::downgrade(&self.inner);
        Compactor::spawn(interval, move || weak.upgrade().map(|inner| compact_inner(&inner, policy)))
    }

    /// S-01: [`Error::ForkUnsafe`] if this process is not the one that opened the database
    /// (it inherited the handle across `fork()`), unless `NODUS_ALLOW_FORK` is `1`/`on`/
    /// `true`/`yes`. Opening a database in the child is fine and records the child's pid.
    /// Checked by [`Database::save`], [`Database::try_write`], [`Database::try_snapshot`]
    /// and (as a panic, since they cannot return an error) [`Database::write`],
    /// [`Database::snapshot`], [`Database::policy`], [`Database::set_policy`] and
    /// [`Database::commit`] via `write`. Transactions acquired before a fork also check
    /// before mutation, schema construction, and commit. A read-only handle
    /// obtained before the fork (a [`Snapshot`]) is not itself guarded.
    pub fn check_fork(&self) -> Result<()> {
        self.inner.check_fork()
    }

    /// Like [`Database::snapshot`] but returns [`Error::ForkUnsafe`] instead of panicking
    /// when used from a forked child.
    pub fn try_snapshot(&self) -> Result<Snapshot> {
        self.check_fork()?;
        Ok(self.snapshot_unchecked())
    }

    /// The current snapshot. O(1) (an `Arc` clone); the returned handle never changes,
    /// however many commits follow. Panics with the [`Error::ForkUnsafe`] message when used
    /// from a forked child (see [`Database::check_fork`]; use [`Database::try_snapshot`] to
    /// get the error instead).
    pub fn snapshot(&self) -> Snapshot {
        if let Err(e) = self.check_fork() {
            panic!("{e}");
        }
        self.snapshot_unchecked()
    }

    fn snapshot_unchecked(&self) -> Snapshot {
        let arc = Arc::clone(&self.inner.current.lock().expect("snapshot lock poisoned"));
        Snapshot::from_arc(arc)
    }

    /// Begins a write transaction, **blocking** until any other open transaction on this
    /// database has committed or dropped. Use [`Database::try_write`] to fail instead of
    /// waiting (the Python binding does, so a transaction opened inside another on the same
    /// thread raises instead of deadlocking).
    ///
    /// Panics with the [`Error::ForkUnsafe`] message from a forked child (see
    /// [`Database::check_fork`]); [`Database::try_write`] returns the error instead.
    pub fn write(&self) -> WriteTxn {
        if let Err(e) = self.check_fork() {
            panic!("{e}");
        }
        let mut busy = self.inner.writer_busy.lock().expect("writer lock poisoned");
        while *busy {
            busy = self.inner.writer_cv.wait(busy).expect("writer lock poisoned");
        }
        *busy = true;
        drop(busy);
        self.begin()
    }

    /// Begins a write transaction, or returns [`Error::WriterBusy`] if one is already open.
    pub fn try_write(&self) -> Result<WriteTxn> {
        self.check_fork()?;
        let mut busy = self.inner.writer_busy.lock().expect("writer lock poisoned");
        if *busy {
            return Err(Error::WriterBusy);
        }
        *busy = true;
        drop(busy);
        Ok(self.begin())
    }

    /// [`Database::write`] that returns the fork error instead of panicking.
    fn try_write_blocking(&self) -> Result<WriteTxn> {
        self.check_fork()?;
        Ok(self.write())
    }

    fn begin(&self) -> WriteTxn {
        let base = self.snapshot_unchecked();
        let core = base.core();
        let structural: Vec<String> = core.structural_iter().map(|(n, _)| n.to_string()).collect();
        let identified: Vec<String> = core.identified_iter().map(|(n, _)| n.to_string()).collect();
        let hyper: Vec<String> = core.hyper_iter().map(|(n, _)| n.to_string()).collect();
        let columns: Vec<String> = core.column_iter().map(|(n, _)| n.to_string()).collect();
        let mut working = core.to_working();
        let slot_reuse = *self.inner.slot_reuse.lock().expect("policy lock poisoned");
        if slot_reuse == SlotReusePolicy::EpochRetired {
            let oldest = self.inner.registry.oldest_live_epoch().unwrap_or_else(|| core.epoch());
            working.begin_slot_retirement(slot_reuse, oldest);
        }
        WriteTxn {
            db: Arc::clone(&self.inner),
            working: Some(working),
            structural,
            identified,
            hyper,
            columns,
        }
    }

    /// Runs `f` inside a write transaction and commits it if `f` returns `Ok`; a failing `f`
    /// aborts (nothing is published). Blocks like [`Database::write`].
    pub fn commit<F>(&self, f: F) -> Result<CommitStats>
    where
        F: FnOnce(&mut WriteTxn) -> Result<()>,
    {
        let mut txn = self.try_write_blocking()?;
        f(&mut txn)?;
        txn.commit()
    }
}

/// Which kind a relation name refers to, in a transaction or a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RelationKind {
    /// `A_R : BOOL`, no edge identity, parallel edges collapse (D-06 `Structural`).
    Structural,
    /// `A_R : UINT64` of representative edge ids plus side tables; parallel edges are
    /// distinct `EdgeId`s (D-06 `Identified`).
    Identified,
    /// A role-typed hyper-relation: one incidence matrix `H_{T,r}` per role (D-11).
    Hyper,
}

/// One write transaction: a private working copy of the database that becomes the new
/// current snapshot on [`WriteTxn::commit`] and is discarded on drop/[`WriteTxn::abort`].
/// Reads inside the transaction see its own uncommitted writes. An inherited transaction
/// refuses mutation/schema/commit after a fork, unless `NODUS_ALLOW_FORK` opts out. Dropping
/// a refused inherited transaction intentionally leaks its working state and a database
/// reference in the child until exit, avoiding inherited locks and GraphBLAS destruction.
///
/// Ids: vertices are minted by [`WriteTxn::add_vertex`]; binary identified edges and
/// hyperedges share one `EdgeId` space (D-12). Every id stays valid until the entity it
/// names is removed, after which it is [`Error::StaleId`] everywhere.
pub struct WriteTxn {
    db: Arc<Inner>,
    /// `None` once committed/aborted.
    working: Option<WorkingSnapshot>,
    structural: Vec<String>,
    identified: Vec<String>,
    hyper: Vec<String>,
    columns: Vec<String>,
}

impl Drop for WriteTxn {
    fn drop(&mut self) {
        if self.db.check_fork().is_err() {
            // Child-only leak: inherited locks and GraphBLAS destruction may deadlock.
            // Leave working state and one Inner Arc alive until process exit, without
            // touching the writer mutex. This changes nothing in the owner's process.
            if let Some(working) = self.working.take() {
                std::mem::forget(working);
            }
            std::mem::forget(Arc::clone(&self.db));
            return;
        }
        if self.working.take().is_some() {
            self.release_writer();
        }
    }
}

/// Runs `f` with the working snapshot's two slot allocators temporarily moved out (O(1),
/// `mem::take`) so a relation method can borrow them while the relation itself is borrowed
/// mutably from the same `WorkingSnapshot`. Always restores them, including when `f` errs.
fn with_allocators<T>(
    w: &mut WorkingSnapshot,
    f: impl FnOnce(&mut WorkingSnapshot, &VertexSlotAllocator, &mut EdgeSlotAllocator) -> Result<T>,
) -> Result<T> {
    let verts = std::mem::take(w.vertex_allocator_mut());
    let mut edges = std::mem::take(w.edge_allocator_mut());
    let out = f(w, &verts, &mut edges);
    *w.vertex_allocator_mut() = verts;
    *w.edge_allocator_mut() = edges;
    out
}

impl WriteTxn {
    fn release_writer(&self) {
        if self.db.check_fork().is_err() {
            return;
        }
        *self.db.writer_busy.lock().expect("writer lock poisoned") = false;
        self.db.writer_cv.notify_one();
    }

    fn w(&mut self) -> Result<&mut WorkingSnapshot> {
        self.db.check_fork()?;
        self.working.as_mut().ok_or(Error::TransactionFinished)
    }

    fn w_ref(&self) -> Result<&WorkingSnapshot> {
        self.db.check_fork()?;
        self.working.as_ref().ok_or(Error::TransactionFinished)
    }

    /// Publishes this transaction's changes as the database's new current snapshot. Returns
    /// where the commit's time went (informational).
    pub fn commit(mut self) -> Result<CommitStats> {
        self.db.check_fork()?;
        let working = self.working.take().ok_or(Error::TransactionFinished)?;
        let policy = *self.db.policy.lock().expect("policy lock poisoned");
        let mut stats = CommitStats::default();
        let result = working.publish_with_policy(&self.db.ctx, &mut stats, policy);
        let published = match result {
            Ok(p) => p,
            Err(e) => {
                self.release_writer();
                return Err(e.into());
            }
        };
        let published = Arc::new(published);
        self.db.registry.register(&published);
        *self.db.current.lock().expect("snapshot lock poisoned") = published;
        self.release_writer();
        Ok(stats)
    }

    /// Discards every change made in this transaction. Dropping the transaction does the
    /// same; this just makes it explicit.
    pub fn abort(self) {
        drop(self);
    }

    // --- schema -------------------------------------------------------------------------

    /// Which kind of relation `name` is, if declared.
    pub fn relation_kind(&self, name: &str) -> Option<RelationKind> {
        if self.structural.iter().any(|n| n == name) {
            Some(RelationKind::Structural)
        } else if self.identified.iter().any(|n| n == name) {
            Some(RelationKind::Identified)
        } else if self.hyper.iter().any(|n| n == name) {
            Some(RelationKind::Hyper)
        } else {
            None
        }
    }

    /// Declares a structural (boolean, no edge identity) relation.
    pub fn declare_relation(&mut self, name: &str) -> Result<()> {
        self.db.check_fork()?;
        let ctx = &self.db.ctx;
        let rel = StructuralRelation::new(ctx)?;
        self.w()?.insert_structural(name, rel)?;
        self.structural.push(name.to_string());
        Ok(())
    }

    /// Declares an identified relation (every edge has its own `EdgeId`; parallel edges).
    pub fn declare_identified_relation(&mut self, name: &str) -> Result<()> {
        self.db.check_fork()?;
        let ctx = &self.db.ctx;
        let rel = IdentifiedRelation::new(ctx)?;
        self.w()?.insert_identified(name, rel)?;
        self.identified.push(name.to_string());
        Ok(())
    }

    /// Declares a hyper-relation type with the given roles (at least one, no duplicates).
    pub fn declare_hyper_relation(&mut self, name: &str, roles: &[&str]) -> Result<()> {
        self.db.check_fork()?;
        let ctx = &self.db.ctx;
        let rel = HyperRelation::new(ctx, roles)?;
        self.w()?.insert_hyper(name, rel)?;
        self.hyper.push(name.to_string());
        Ok(())
    }

    /// Declares an empty property column. Columns are also created on first
    /// [`WriteTxn::set_property`]; declaring one explicitly only matters for a column that
    /// should exist before any vertex has a value in it (so queries naming it do not fail
    /// with [`Error::UnknownName`]).
    pub fn declare_column(&mut self, name: &str) -> Result<()> {
        self.w()?.insert_column(name, Column::new())?;
        self.columns.push(name.to_string());
        Ok(())
    }

    fn ensure_column(&mut self, name: &str) -> Result<()> {
        if self.columns.iter().any(|c| c == name) {
            return Ok(());
        }
        self.declare_column(name)
    }

    // --- vertices -----------------------------------------------------------------------

    /// Mints a new vertex.
    pub fn add_vertex(&mut self) -> Result<VertexId> {
        Ok(self.w()?.vertex_allocator_mut().allocate_id())
    }

    /// Removes a vertex: every edge and hyperedge membership it takes part in (in every
    /// relation) is removed, its property values are cleared, and its id becomes stale.
    pub fn remove_vertex(&mut self, v: VertexId) -> Result<()> {
        let slot = self.w()?.vertex_allocator().resolve(v)?;
        let w = self.working.as_mut().ok_or(Error::TransactionFinished)?;
        for name in &self.structural {
            w.structural_mut(name).expect("declared").on_vertex_deleted(slot)?;
        }
        for name in &self.identified {
            w.identified_mut(name).expect("declared").on_vertex_deleted(slot)?;
        }
        for name in &self.hyper {
            w.hyper_mut(name).expect("declared").on_vertex_deleted(slot)?;
        }
        for name in &self.columns {
            w.column_mut(name).expect("declared").set(slot, Value::Null);
        }
        w.vertex_allocator_mut().free(slot);
        Ok(())
    }

    /// Whether `v` is a live vertex of this transaction's state.
    pub fn contains_vertex(&self, v: VertexId) -> bool {
        self.w_ref().map(|w| w.vertex_allocator().resolve(v).is_ok()).unwrap_or(false)
    }

    // --- labels and properties ----------------------------------------------------------

    /// Gives `v` the label `label` (creating the label on first use).
    pub fn set_label(&mut self, v: VertexId, label: &str) -> Result<()> {
        self.set_property(v, &label_column(label), Value::Bool(true))
    }

    /// Removes `label` from `v` (a no-op if it does not have it).
    pub fn remove_label(&mut self, v: VertexId, label: &str) -> Result<()> {
        self.db.check_fork()?;
        let col = label_column(label);
        if !self.columns.contains(&col) {
            return Ok(());
        }
        self.set_property(v, &col, Value::Null)
    }

    /// Whether `v` carries `label`, as of this point in the transaction.
    pub fn has_label(&self, v: VertexId, label: &str) -> Result<bool> {
        Ok(matches!(self.get_property(v, &label_column(label))?, Some(Value::Bool(true))))
    }

    /// Sets `column` at `v` to `value` (`Value::Null` clears it). The column is created on
    /// first use.
    pub fn set_property(&mut self, v: VertexId, column: &str, value: Value) -> Result<()> {
        self.ensure_column(column)?;
        let w = self.w()?;
        let slot = w.vertex_allocator().resolve(v)?;
        w.column_mut(column).expect("declared").set(slot, value);
        Ok(())
    }

    /// Reads `column` at `v` as of this point in the transaction (`None` = no value).
    pub fn get_property(&self, v: VertexId, column: &str) -> Result<Option<Value>> {
        let w = self.w_ref()?;
        let slot = w.vertex_allocator().resolve(v)?;
        let col = w.column(column).ok_or_else(|| Error::UnknownName(column.to_string()))?;
        Ok(col.get(slot))
    }

    // --- binary edges -------------------------------------------------------------------

    /// Adds the structural edge `s -> t` to `relation`. Returns `false` if it was already
    /// present.
    pub fn add_edge(&mut self, relation: &str, s: VertexId, t: VertexId) -> Result<bool> {
        self.expect_kind(relation, RelationKind::Structural)?;
        let w = self.w()?;
        with_allocators(w, |w, verts, _| {
            Ok(w.structural_mut(relation).expect("declared").add_edge(verts, s, t)?)
        })
    }

    /// **T-025 bulk load.** Adds every `(src, dst)` pair to structural relation `relation` in
    /// one pass: both endpoints of every pair are resolved, the batch is sorted and
    /// deduplicated, the level's dimension is grown once, and the pairs go into this
    /// transaction's write-set in ascending order. Returns how many pairs were not already
    /// present.
    ///
    /// This is the path an importer should use. It is not a different storage path: the
    /// write-set is the same one [`WriteTxn::add_edge`] fills, and the commit builds **one
    /// new level** from it (06 section 2 -- nothing is accumulated into an existing matrix,
    /// nothing is resized in place, nothing is cleared). What it saves is per-edge overhead:
    /// one existence probe instead of two, one capacity check for the batch instead of one
    /// per edge, and ascending insertion order into the write-set's `BTreeMap` instead of
    /// whatever order the caller had. See `docs/V0-SCAFFOLD-STATUS.md` section 34 for the
    /// measured speedup at 10^5 and 10^6 edges.
    pub fn add_edges_batch(&mut self, relation: &str, edges: &[(VertexId, VertexId)]) -> Result<usize> {
        self.expect_kind(relation, RelationKind::Structural)?;
        let w = self.w()?;
        let mut pairs: Vec<(u64, u64)> = Vec::with_capacity(edges.len());
        {
            let verts = w.vertex_allocator();
            for &(s, t) in edges {
                pairs.push((verts.resolve(s)?.index(), verts.resolve(t)?.index()));
            }
        }
        pairs.sort_unstable();
        pairs.dedup();
        Ok(w.structural_mut(relation).expect("declared").add_edges_sorted_slots(&pairs))
    }

    /// **T-025 bulk load, hyperedges.** Creates one hyperedge per entry of `hyperedges`, each
    /// entry being the same `(role, members)` list [`WriteTxn::add_hyperedge`] takes, with a
    /// single allocator borrow for the whole batch. Returns the new ids in order.
    /// Same guardrails as [`WriteTxn::add_edges_batch`].
    pub fn add_hyperedges_batch(&mut self, hyper: &str, hyperedges: &[&[(&str, &[VertexId])]]) -> Result<Vec<EdgeId>> {
        self.expect_kind(hyper, RelationKind::Hyper)?;
        let w = self.w()?;
        with_allocators(w, |w, verts, edges| {
            let rel = w.hyper_mut(hyper).expect("declared");
            let mut out = Vec::with_capacity(hyperedges.len());
            for members in hyperedges {
                let e = rel.create_hyperedge(edges).map_err(|e| Error::from(e).with_hyper(hyper))?;
                for (role, vs) in members.iter() {
                    for &v in vs.iter() {
                        rel.add_member(verts, edges, e, role, v).map_err(|e| Error::from(e).with_hyper(hyper))?;
                    }
                }
                out.push(e);
            }
            Ok(out)
        })
    }

    /// Removes the structural edge `s -> t` from `relation`. Returns `false` if absent.
    pub fn remove_edge(&mut self, relation: &str, s: VertexId, t: VertexId) -> Result<bool> {
        self.expect_kind(relation, RelationKind::Structural)?;
        let w = self.w()?;
        with_allocators(w, |w, verts, _| {
            Ok(w.structural_mut(relation).expect("declared").remove_edge(verts, s, t)?)
        })
    }

    /// Adds an identified edge `s -> t` to `relation`, minting its `EdgeId`. A second call
    /// with the same endpoints adds a parallel edge.
    pub fn add_identified_edge(&mut self, relation: &str, s: VertexId, t: VertexId) -> Result<EdgeId> {
        self.expect_kind(relation, RelationKind::Identified)?;
        let w = self.w()?;
        with_allocators(w, |w, verts, edges| {
            Ok(w.identified_mut(relation).expect("declared").add_edge(verts, edges, s, t)?)
        })
    }

    /// Removes one identified edge (`edge`, between `s` and `t`). Returns `false` if absent.
    pub fn remove_identified_edge(&mut self, relation: &str, s: VertexId, t: VertexId, edge: EdgeId) -> Result<bool> {
        self.expect_kind(relation, RelationKind::Identified)?;
        let w = self.w()?;
        with_allocators(w, |w, verts, _| {
            Ok(w.identified_mut(relation).expect("declared").remove_edge(verts, s, t, edge)?)
        })
    }

    /// Whether `s -> t` exists in `relation` (structural or identified), as of now.
    pub fn has_edge(&self, relation: &str, s: VertexId, t: VertexId) -> Result<bool> {
        let w = self.w_ref()?;
        let verts = w.vertex_allocator();
        match self.relation_kind(relation) {
            Some(RelationKind::Structural) => Ok(w.structural(relation).expect("declared").has_edge(verts, s, t)?),
            Some(RelationKind::Identified) => Ok(w.identified(relation).expect("declared").has_edge(verts, s, t)?),
            Some(RelationKind::Hyper) => Err(Error::WrongRelationKind { name: relation.into(), expected: "binary" }),
            None => Err(Error::UnknownName(relation.to_string())),
        }
    }

    // --- hyperedges ---------------------------------------------------------------------

    /// Creates a hyperedge of type `hyper` with the given `(role, members)` groups. A role
    /// may appear more than once; a vertex may play several roles. Returns the hyperedge id.
    pub fn add_hyperedge(&mut self, hyper: &str, members: &[(&str, &[VertexId])]) -> Result<EdgeId> {
        self.expect_kind(hyper, RelationKind::Hyper)?;
        let w = self.w()?;
        with_allocators(w, |w, verts, edges| {
            let rel = w.hyper_mut(hyper).expect("declared");
            let e = rel.create_hyperedge(edges).map_err(|e| Error::from(e).with_hyper(hyper))?;
            for (role, vs) in members {
                for &v in vs.iter() {
                    rel.add_member(verts, edges, e, role, v).map_err(|e| Error::from(e).with_hyper(hyper))?;
                }
            }
            Ok(e)
        })
    }

    /// Adds `v` as a `role` member of hyperedge `e`. Returns `false` if already a member.
    pub fn add_member(&mut self, hyper: &str, e: EdgeId, role: &str, v: VertexId) -> Result<bool> {
        self.expect_kind(hyper, RelationKind::Hyper)?;
        let w = self.w()?;
        with_allocators(w, |w, verts, edges| {
            w.hyper_mut(hyper)
                .expect("declared")
                .add_member(verts, edges, e, role, v)
                .map_err(|e| Error::from(e).with_hyper(hyper))
        })
    }

    /// Removes `v`'s `role` membership in hyperedge `e`. Returns `false` if absent.
    pub fn remove_member(&mut self, hyper: &str, e: EdgeId, role: &str, v: VertexId) -> Result<bool> {
        self.expect_kind(hyper, RelationKind::Hyper)?;
        let w = self.w()?;
        with_allocators(w, |w, verts, edges| {
            w.hyper_mut(hyper)
                .expect("declared")
                .remove_member(verts, edges, e, role, v)
                .map_err(|e| Error::from(e).with_hyper(hyper))
        })
    }

    /// Deletes hyperedge `e` (every membership in every role) and frees its id.
    pub fn remove_hyperedge(&mut self, hyper: &str, e: EdgeId) -> Result<()> {
        self.expect_kind(hyper, RelationKind::Hyper)?;
        let w = self.w()?;
        with_allocators(w, |w, _, edges| {
            w.hyper_mut(hyper)
                .expect("declared")
                .delete_hyperedge(edges, e)
                .map_err(|e| Error::from(e).with_hyper(hyper))?;
            let slot = edges.resolve(e)?;
            edges.free(slot);
            Ok(())
        })
    }

    /// The `role` members of hyperedge `e`, as of now.
    pub fn members(&self, hyper: &str, e: EdgeId, role: &str) -> Result<Vec<VertexId>> {
        self.expect_kind(hyper, RelationKind::Hyper)?;
        let w = self.w_ref()?;
        w.hyper(hyper)
            .expect("declared")
            .members(w.vertex_allocator(), w.edge_allocator(), e, role)
            .map_err(|e| Error::from(e).with_hyper(hyper))
    }

    fn expect_kind(&self, name: &str, expected: RelationKind) -> Result<()> {
        self.db.check_fork()?;
        match self.relation_kind(name) {
            Some(k) if k == expected => Ok(()),
            Some(_) => Err(Error::WrongRelationKind {
                name: name.to_string(),
                expected: match expected {
                    RelationKind::Structural => "structural",
                    RelationKind::Identified => "identified",
                    RelationKind::Hyper => "hyper",
                },
            }),
            None => Err(Error::UnknownName(name.to_string())),
        }
    }
}

#[cfg(test)]
mod fork_guard_tests {
    use super::*;

    #[test]
    fn pure_check_refuses_other_pid_unless_opted_out() {
        assert!(fork_check(7, 7, None).is_ok());
        assert!(matches!(fork_check(7, 8, None), Err(Error::ForkUnsafe { owner: 7, current: 8 })));
        assert!(matches!(fork_check(7, 8, Some("0")), Err(Error::ForkUnsafe { .. })));
        assert!(matches!(fork_check(7, 8, Some("")), Err(Error::ForkUnsafe { .. })));
        for v in ["1", "on", "true", "yes", " 1 "] {
            assert!(fork_check(7, 8, Some(v)).is_ok(), "{v:?}");
        }
    }

    thread_local! {
        static PRETEND_CHILD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    fn switching_pid() -> u32 {
        std::process::id().wrapping_add(PRETEND_CHILD.with(|child| u32::from(child.get())))
    }

    #[test]
    fn inherited_transaction_refuses_before_locks_and_drops_without_blocking() {
        if std::env::var_os("NODUS_ALLOW_FORK").is_some() { return; }
        // A dedicated thread gives the injected PID its own state. A channel deadline
        // makes an accidental inherited-mutex acquisition a failing test, not a hang.
        let (done, received) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            for refuse_commit in [false, true] {
                let mut db = Database::open_in_memory();
                pretend_pid(&mut db, switching_pid);
                db.commit(|t| t.declare_relation("existing")).unwrap();
                let mut txn = db.try_write().unwrap();
                let v = txn.add_vertex().unwrap();
                assert!(txn.contains_vertex(v));
                PRETEND_CHILD.with(|child| child.set(true));

                assert!(matches!(txn.add_vertex(), Err(Error::ForkUnsafe { .. })));
                assert!(!txn.contains_vertex(v));
                assert!(matches!(txn.get_property(v, "missing"), Err(Error::ForkUnsafe { .. })));
                assert!(matches!(txn.remove_label(v, "missing"), Err(Error::ForkUnsafe { .. })));
                assert!(matches!(txn.add_edge("missing", v, v), Err(Error::ForkUnsafe { .. })));
                assert!(matches!(txn.declare_relation("s"), Err(Error::ForkUnsafe { .. })));
                assert!(matches!(txn.declare_identified_relation("i"), Err(Error::ForkUnsafe { .. })));
                // Invalid roles normally fail constructor validation: fork refusal must
                // precede even that, and any constructor's GraphBLAS calls.
                assert!(matches!(txn.declare_hyper_relation("h", &[]), Err(Error::ForkUnsafe { .. })));
                assert!(matches!(txn.declare_column("c"), Err(Error::ForkUnsafe { .. })));

                let inner = Arc::clone(&db.inner);
                let busy = inner.writer_busy.lock().unwrap();
                let policy = inner.policy.lock().unwrap();
                let current = inner.current.lock().unwrap();
                assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| db.policy())).is_err());
                assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| db.set_policy(CompactionPolicy::EveryCommit))).is_err());
                if refuse_commit {
                    assert!(matches!(txn.commit(), Err(Error::ForkUnsafe { .. })));
                } else {
                    txn.abort();
                }
                // Refused child drop must neither acquire nor alter the parent's lock.
                assert!(*busy);
                drop(current);
                drop(policy);
                drop(busy);
                PRETEND_CHILD.with(|child| child.set(false));
            }
            done.send(()).unwrap();
        });
        received.recv_timeout(std::time::Duration::from_secs(5))
            .expect("inherited transaction refusal/drop blocked or failed");
        worker.join().unwrap();
    }

    #[test]
    #[ignore = "requires NODUS_ALLOW_FORK=1 in an isolated test process"]
    fn inherited_transaction_opt_out_preserves_mutation_commit_and_abort() {
        assert!(fork_check(1, 2, std::env::var("NODUS_ALLOW_FORK").ok().as_deref()).is_ok());
        let mut db = Database::open_in_memory();
        pretend_pid(&mut db, switching_pid);
        let mut txn = db.try_write().unwrap();
        PRETEND_CHILD.with(|child| child.set(true));
        txn.declare_relation("r").unwrap();
        txn.declare_identified_relation("i").unwrap();
        txn.declare_hyper_relation("h", &["member"]).unwrap();
        let a = txn.add_vertex().unwrap();
        let b = txn.add_vertex().unwrap();
        txn.add_edge("r", a, b).unwrap();
        txn.commit().unwrap();
        db.set_policy(CompactionPolicy::EveryCommit);
        assert_eq!(db.policy(), CompactionPolicy::EveryCommit);
        db.try_write().unwrap().abort();
        assert!(!*db.inner.writer_busy.lock().unwrap());
        assert!(db.snapshot().contains_vertex(a));
        PRETEND_CHILD.with(|child| child.set(false));
    }

    // A real fork needs `libc` (or `unsafe`), which this crate forbids; the pid source is
    // injected instead. Tests assume NODUS_ALLOW_FORK is not set in the environment.
    fn pretend_pid(db: &mut Database, pid: fn() -> u32) {
        let inner = Arc::get_mut(&mut db.inner).expect("unique handle");
        inner.pid_source = pid;
    }

    #[test]
    fn database_operations_refuse_in_a_pretend_child() {
        if std::env::var_os("NODUS_ALLOW_FORK").is_some() {
            return;
        }
        let mut db = Database::open_in_memory();
        db.commit(|t| t.declare_relation("r")).unwrap();
        let dir = std::env::temp_dir().join(format!("nodus-forkguard-{}", std::process::id()));
        // same pid: fine
        db.try_write().unwrap().abort();
        db.save(&dir).unwrap();

        pretend_pid(&mut db, || std::process::id().wrapping_add(1));
        assert!(matches!(db.check_fork(), Err(Error::ForkUnsafe { .. })));
        assert!(matches!(db.try_write(), Err(Error::ForkUnsafe { .. })));
        assert!(matches!(db.try_snapshot(), Err(Error::ForkUnsafe { .. })));
        assert!(matches!(db.save(&dir), Err(Error::ForkUnsafe { .. })));
        assert!(matches!(db.commit(|_| Ok(())), Err(Error::ForkUnsafe { .. })));
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| db.snapshot())).is_err();
        assert!(panicked);
        // the refusal did not leave the writer lock held
        pretend_pid(&mut db, std::process::id);
        db.try_write().unwrap().abort();

        // open-after-fork: a database opened by the child records the child's pid
        let child = Database::open_in_memory();
        child.try_snapshot().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }
}
