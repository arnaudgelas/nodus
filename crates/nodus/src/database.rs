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

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use nodus_core::snapshot::{Snapshot as CoreSnapshot, WorkingSnapshot};
use nodus_core::{
    Column, CommitStats, CompactionPolicy, CompactionReport, Compactor, Context, EdgeId, EdgeSlotAllocator, HyperRelation,
    IdentifiedRelation, SlotReusePolicy, SnapshotRegistry, StructuralRelation, Value, VertexId, VertexSlotAllocator,
};
use nodus_core::maintenance::compact_pass;
use nodus_store::{CheckpointStore, Log, LogConfig, MemoryLimit, Record, RecoveryPlan};

use crate::error::{Error, Result};
use crate::snapshot::Snapshot;
use crate::wal::{decode_ops, encode_ops, WalOp};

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

#[cfg(test)]
pub(crate) type CkptHook = Arc<dyn Fn(&'static str) + Send + Sync>;
#[cfg(test)]
pub(crate) type FlushHook = Arc<dyn Fn(usize) + Send + Sync>;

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
    /// Write-ahead log state; `None` for an in-memory database, and while a durable
    /// database is still replaying its log on open.
    wal: Mutex<Option<Wal>>,
    /// Cheap mirror of `wal.is_some()` so a transaction can decide whether to record ops
    /// without taking the `wal` lock (the commit path holds it).
    durable: AtomicBool,
    /// Set (with a reason) once the database can no longer guarantee that memory matches the
    /// log; see [`Error::NeedsReopen`].
    failed: Mutex<Option<String>>,
    /// `true` for a database opened with [`DurableOptions::read_only`]: every write and
    /// checkpoint is refused with [`Error::ReadOnly`] and nothing on disk is modified.
    read_only: AtomicBool,
    /// The shared directory lock a read-only database holds for its lifetime.
    read_lock: Mutex<Option<std::fs::File>>,
    /// Group-commit queue; set once, after replay, for a database opened with
    /// [`DurableOptions::group_commit`].
    group: std::sync::OnceLock<GroupQueue>,
    /// `true` while a checkpoint is being written. Two saves must never interleave: an older
    /// checkpoint published after a newer one, with the log already reset, would lose commits.
    /// Taken (in order) *before* the writer slot and the wal lock, never while holding either
    /// except by `try`.
    ckpt_busy: Mutex<bool>,
    ckpt_cv: Condvar,
    /// Test hook for [`Database::checkpoint_concurrent`]: called with the phase name
    /// (`"captured"`, `"saved"`) outside every lock.
    #[cfg(test)]
    ckpt_hook: Mutex<Option<CkptHook>>,
    /// Test hook run by a group-commit leader after it took its batch and before it writes
    /// it; receives the batch size.
    #[cfg(test)]
    flush_hook: Mutex<Option<FlushHook>>,
}

/// Counters of the group-commit pipeline ([`Database::group_commit_stats`]).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct GroupCommitStats {
    /// Log writes (each one `write` + one fsync) the pipeline has made.
    pub groups: u64,
    /// Committed transactions those writes carried. `transactions / groups` is the mean
    /// group size; equal counts mean no batching ever happened.
    pub transactions: u64,
}

/// One commit waiting for (or in) a group flush. Its snapshot is fully built but not visible
/// to readers until its group is durable.
struct PendingCommit {
    seq: u64,
    /// The encoded transaction; `None` for a transaction that changed nothing (it is ordered
    /// behind earlier commits but writes no record).
    body: Option<Vec<u8>>,
    snapshot: Arc<CoreSnapshot>,
}

struct GroupState {
    pending: Vec<PendingCommit>,
    /// Sequence number of the most recently enqueued commit.
    last_seq: u64,
    /// Highest sequence number that is durable and installed as the current snapshot.
    durable_seq: u64,
    /// A leader is writing a batch.
    flushing: bool,
    /// The newest enqueued snapshot while some commit is not yet durable: the base the next
    /// writer builds on (it is the committed state; readers see only durable states).
    head: Option<Arc<CoreSnapshot>>,
    /// Set once a flush failed: the in-memory head is ahead of the log, so every later commit
    /// and every waiter in the failed batch is refused ([`Error::NeedsReopen`]).
    failed: Option<String>,
    stats: GroupCommitStats,
}

struct GroupQueue {
    state: Mutex<GroupState>,
    cv: Condvar,
}

/// Holds [`Inner::ckpt_busy`] until dropped.
struct CkptToken<'a>(&'a Inner);

impl Drop for CkptToken<'_> {
    fn drop(&mut self) {
        *self.0.ckpt_busy.lock().expect("checkpoint lock poisoned") = false;
        self.0.ckpt_cv.notify_one();
    }
}

/// What a [`Database::checkpoint_concurrent`] run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConcurrentCheckpoint {
    /// The checkpoint's sequence number.
    pub id: u64,
    /// The last transaction the checkpoint covers (recovery replays only IDs above it).
    pub watermark: u64,
    /// `true` if the log was discarded afterwards. `false` means commits landed while the
    /// checkpoint was being written, so the log still holds them (and, redundantly, the
    /// transactions the checkpoint already covers); it is shortened by the next checkpoint
    /// that finds the log fully covered, which the log-bound path takes synchronously.
    pub log_reset: bool,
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
    fn refuse_if_failed(&self) -> Result<()> {
        match &*self.failed.lock().expect("failed lock poisoned") {
            Some(reason) => Err(Error::NeedsReopen(reason.clone())),
            None => Ok(()),
        }
    }

    fn mark_failed(&self, reason: String) {
        let mut f = self.failed.lock().expect("failed lock poisoned");
        if f.is_none() {
            *f = Some(reason);
        }
    }

    fn ckpt_acquire(&self) -> CkptToken<'_> {
        let mut busy = self.ckpt_busy.lock().expect("checkpoint lock poisoned");
        while *busy {
            busy = self.ckpt_cv.wait(busy).expect("checkpoint lock poisoned");
        }
        *busy = true;
        CkptToken(self)
    }

    fn ckpt_try_acquire(&self) -> Option<CkptToken<'_>> {
        let mut busy = self.ckpt_busy.lock().expect("checkpoint lock poisoned");
        if *busy {
            return None;
        }
        *busy = true;
        Some(CkptToken(self))
    }

    #[cfg(test)]
    fn ckpt_phase(&self, phase: &'static str) {
        let hook = self.ckpt_hook.lock().expect("hook lock poisoned").clone();
        if let Some(hook) = hook {
            hook(phase);
        }
    }

    fn acquire_writer(&self) {
        let mut busy = self.writer_busy.lock().expect("writer lock poisoned");
        while *busy {
            busy = self.writer_cv.wait(busy).expect("writer lock poisoned");
        }
        *busy = true;
    }

    fn release_writer(&self) {
        *self.writer_busy.lock().expect("writer lock poisoned") = false;
        self.writer_cv.notify_one();
    }

    /// Makes `published` the current snapshot and records it in the reader-epoch ledger.
    fn install(&self, published: CoreSnapshot) {
        self.install_arc(Arc::new(published));
    }

    fn install_arc(&self, published: Arc<CoreSnapshot>) {
        self.registry.register(&published);
        *self.current.lock().expect("snapshot lock poisoned") = published;
    }

    /// The state a new writer builds on: the newest committed snapshot. With group commit
    /// that can be ahead of the readers' current snapshot (committed, flush pending).
    fn writer_base(&self) -> Arc<CoreSnapshot> {
        if let Some(g) = self.group.get() {
            if let Some(head) = &g.state.lock().expect("group lock poisoned").head {
                return Arc::clone(head);
            }
        }
        Arc::clone(&self.current.lock().expect("snapshot lock poisoned"))
    }

    fn begin_txn(self: &Arc<Self>, recording: bool) -> WriteTxn {
        let base = Snapshot::from_arc(self.writer_base());
        let core = base.core();
        let structural: Vec<String> = core.structural_iter().map(|(n, _)| n.to_string()).collect();
        let identified: Vec<String> = core.identified_iter().map(|(n, _)| n.to_string()).collect();
        let hyper: Vec<String> = core.hyper_iter().map(|(n, _)| n.to_string()).collect();
        let columns: Vec<String> = core.column_iter().map(|(n, _)| n.to_string()).collect();
        let mut working = core.to_working();
        let slot_reuse = *self.slot_reuse.lock().expect("policy lock poisoned");
        if slot_reuse == SlotReusePolicy::EpochRetired {
            let oldest = self.registry.oldest_live_epoch().unwrap_or_else(|| core.epoch());
            working.begin_slot_retirement(slot_reuse, oldest);
        }
        WriteTxn {
            db: Arc::clone(self),
            working: Some(working),
            structural,
            identified,
            hyper,
            columns,
            ops: Vec::new(),
            recording,
            tainted: false,
        }
    }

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
                wal: Mutex::new(None),
                durable: AtomicBool::new(false),
                failed: Mutex::new(None),
                read_only: AtomicBool::new(false),
                read_lock: Mutex::new(None),
                group: std::sync::OnceLock::new(),
                ckpt_busy: Mutex::new(false),
                ckpt_cv: Condvar::new(),
                #[cfg(test)]
                ckpt_hook: Mutex::new(None),
                #[cfg(test)]
                flush_hook: Mutex::new(None),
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
        if wal_has_segments(path.as_ref()) {
            return Err(Error::Recovery(
                "this directory holds a write-ahead log; `load` would silently ignore committed \
                 transactions. Use `Database::open`"
                    .into(),
            ));
        }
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
        let path = path.as_ref();
        if self.is_durable() {
            let same = matches!((std::fs::canonicalize(path), self.durable_root()), (Ok(a), Some(b)) if a == b);
            if same {
                return self.checkpoint();
            }
        }
        if wal_has_segments(path) {
            return Err(Error::Recovery(
                "the target directory holds a write-ahead log; saving a standalone checkpoint over \
                 it would make the next `open` replay stale transactions"
                    .into(),
            ));
        }
        let store = CheckpointStore::open(path)?;
        let snap = self.snapshot_unchecked();
        Ok(store.save(snap.core(), 0)?)
    }

    /// Opens (creating if needed) a **durable** database in the directory `path` with default
    /// [`DurableOptions`]. See [`Database::open_with`].
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(path, DurableOptions::default())
    }

    /// Opens a durable database: loads the latest checkpoint, replays every committed log
    /// transaction above the checkpoint's watermark into the loaded state, then installs the
    /// write-ahead log so later commits are durable before they are published.
    ///
    /// One opener per directory (an exclusive lock file); a second `open` of the same
    /// directory fails with [`Error::Io`]. Opening repairs a torn log tail (an interrupted
    /// final commit is dropped).
    ///
    /// Durability scope: a commit that returned `Ok` had its log record written and
    /// flushed (`F_FULLFSYNC` on macOS, `fsync` elsewhere) before it was published. This is
    /// verified by simulated crashes and torn-tail sweeps in this repository's tests, not by
    /// killing real processes or cutting power, and it trusts the disk's flush. A directory
    /// that is not a log directory this build wrote, or a log whose final segment was
    /// deleted, cannot always be told apart from a shorter valid log.
    pub fn open_with(path: impl AsRef<Path>, opts: DurableOptions) -> Result<Self> {
        if opts.read_only {
            return Self::open_read_only_with(path.as_ref(), &opts);
        }
        let root = path.as_ref();
        std::fs::create_dir_all(root)?;
        let root = std::fs::canonicalize(root)?;
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join(".nodus.lock"))?;
        lock.try_lock().map_err(|e| match e {
            std::fs::TryLockError::WouldBlock => Error::Io(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "database directory is already open",
            )),
            std::fs::TryLockError::Error(e) => Error::Io(e),
        })?;
        let ctx = Context::new();
        let store = CheckpointStore::open(&root)?;
        let (snapshot, watermark) = match store.load(&ctx)? {
            Some(loaded) => {
                let w = loaded.watermark_txn_id();
                (loaded.into_snapshot(), w)
            }
            None => (CoreSnapshot::empty(), 0),
        };
        let log = Log::open(root.join(WAL_DIR), LogConfig { segment_size_threshold: opts.segment_size_bytes })?;
        let plan = RecoveryPlan::from_checkpoint(watermark, &log, MemoryLimit(opts.recovery_memory_limit))
            .map_err(|e| Error::Recovery(e.to_string()))?;
        let last_txn = plan.last_txn_id().unwrap_or(0).max(watermark);
        let db = Self::from_core(snapshot, CompactionPolicy::EveryCommit, ctx);
        db.replay_records(plan.records())?;
        let checkpoint_bytes = dir_size(&root.join("snap"));
        let wal = Wal { log, store: Arc::new(store), root, opts, next_txn: last_txn + 1, checkpoint_bytes, _lock: lock };
        // A log already past its bound (a crash before the checkpoint that would have
        // truncated it) is checkpointed right away.
        let over_bound = wal.log.total_bytes() > wal.bound();
        let group = wal.opts.group_commit;
        *db.inner.wal.lock().expect("wal lock poisoned") = Some(wal);
        if group {
            let _ = db.inner.group.set(GroupQueue {
                state: Mutex::new(GroupState {
                    pending: Vec::new(),
                    last_seq: 0,
                    durable_seq: 0,
                    flushing: false,
                    head: None,
                    failed: None,
                    stats: GroupCommitStats::default(),
                }),
                cv: Condvar::new(),
            });
        }
        db.inner.durable.store(true, Ordering::Release);
        if over_bound {
            db.checkpoint()?;
        }
        Ok(db)
    }

    /// Opens an existing durable directory **read-only**: [`Database::open_with`] with
    /// [`DurableOptions::read_only`] set. See that field for exactly what is and is not
    /// guaranteed.
    pub fn open_read_only(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(path, DurableOptions { read_only: true, ..DurableOptions::default() })
    }

    fn open_read_only_with(root: &Path, opts: &DurableOptions) -> Result<Self> {
        // Never created: a missing directory is an error, not an empty database.
        let root = std::fs::canonicalize(root)?;
        // A shared lock excludes a read-write opener (which holds it exclusively) and allows
        // other read-only openers. A directory that never had a writer has no lock file; that
        // is tolerated (nothing can be appending to it) and nothing is created.
        let lock = match std::fs::OpenOptions::new().read(true).open(root.join(".nodus.lock")) {
            Ok(f) => {
                f.try_lock_shared().map_err(|e| match e {
                    std::fs::TryLockError::WouldBlock => Error::Io(std::io::Error::new(
                        std::io::ErrorKind::WouldBlock,
                        "database directory is open read-write elsewhere",
                    )),
                    std::fs::TryLockError::Error(e) => Error::Io(e),
                })?;
                Some(f)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(Error::Io(e)),
        };
        let ctx = Context::new();
        let store = CheckpointStore::open(&root)?;
        let (snapshot, watermark) = match store.load(&ctx)? {
            Some(loaded) => {
                let w = loaded.watermark_txn_id();
                (loaded.into_snapshot(), w)
            }
            None => (CoreSnapshot::empty(), 0),
        };
        let records = read_only_log_records(&root.join(WAL_DIR), watermark, opts.recovery_memory_limit)?;
        let db = Self::from_core(snapshot, CompactionPolicy::EveryCommit, ctx);
        db.replay_records(&records)?;
        db.inner.read_only.store(true, Ordering::Release);
        // The lock must outlive the database handle: park it in a `Wal`-free holder.
        if let Some(lock) = lock {
            *db.inner.read_lock.lock().expect("lock poisoned") = Some(lock);
        }
        Ok(db)
    }

    /// Replays committed log records (already filtered to those above the checkpoint
    /// watermark) into the loaded state in **batches**: up to [`REPLAY_BATCH_TXNS`]
    /// transactions (or [`REPLAY_BATCH_BYTES`] of log body) are applied to one working copy
    /// and published once, instead of one publish per transaction. Each batch is retried
    /// once from a clean copy before recovery gives up.
    ///
    /// Only the final state is guaranteed identical to per-transaction replay (a test
    /// compares them); intermediate snapshots are never visible during `open`, and
    /// [`Snapshot::epoch`] is not preserved (see the status doc).
    fn replay_records(&self, records: &[Record]) -> Result<()> {
        let mut start = 0;
        while start < records.len() {
            let mut end = start;
            let mut bytes = 0usize;
            while end < records.len() && end - start < REPLAY_BATCH_TXNS && (end == start || bytes < REPLAY_BATCH_BYTES) {
                bytes += records[end].body.len();
                end += 1;
            }
            self.replay_batch(&records[start..end]).map_err(|e| {
                Error::Recovery(format!("replay stopped in the batch of log records {start}..{end}: {e}"))
            })?;
            start = end;
        }
        Ok(())
    }

    fn replay_batch(&self, records: &[Record]) -> Result<()> {
        let decoded = records.iter().map(|r| decode_ops(&r.body)).collect::<Result<Vec<_>>>()?;
        self.inner.acquire_writer();
        let result = self.apply_batch(&decoded).or_else(|_| self.apply_batch(&decoded));
        self.inner.release_writer();
        result
    }

    fn apply_batch(&self, decoded: &[Vec<WalOp>]) -> Result<()> {
        let mut t = self.inner.begin_txn(false);
        let applied = decoded.iter().try_for_each(|ops| apply_ops(&mut t, ops));
        // Take the working copy out before any early return so dropping `t` does not
        // release the writer slot this caller holds.
        let working = t.working.take();
        applied?;
        let working = working.ok_or(Error::TransactionFinished)?;
        let policy = *self.inner.policy.lock().expect("policy lock poisoned");
        let published = working.publish_with_policy(&self.inner.ctx, &mut CommitStats::default(), policy)?;
        self.inner.install(published);
        Ok(())
    }

    /// Group-commit counters, or `None` unless opened with [`DurableOptions::group_commit`].
    pub fn group_commit_stats(&self) -> Option<GroupCommitStats> {
        self.inner.group.get().map(|g| g.state.lock().expect("group lock poisoned").stats)
    }

    #[cfg(test)]
    pub(crate) fn test_pending_len(&self) -> usize {
        self.inner.group.get().expect("group commit").state.lock().unwrap().pending.len()
    }

    #[cfg(test)]
    pub(crate) fn test_set_ckpt_hook(&self, hook: Option<CkptHook>) {
        *self.inner.ckpt_hook.lock().unwrap() = hook;
    }

    #[cfg(test)]
    pub(crate) fn test_set_flush_hook(&self, hook: FlushHook) {
        *self.inner.flush_hook.lock().unwrap() = Some(hook);
    }

    /// `true` for a database opened read-only ([`Database::open_read_only`]).
    pub fn is_read_only(&self) -> bool {
        self.inner.read_only.load(Ordering::Acquire)
    }

    /// `true` for a database opened with [`Database::open`] / [`Database::open_with`].
    pub fn is_durable(&self) -> bool {
        self.inner.durable.load(Ordering::Acquire)
    }

    fn durable_root(&self) -> Option<PathBuf> {
        self.inner.wal.lock().ok()?.as_ref().map(|w| w.root.clone())
    }

    /// `Some(reason)` once the database is in the [`Error::NeedsReopen`] state: reads keep
    /// working on the last published snapshot, every write is refused.
    pub fn needs_reopen(&self) -> Option<String> {
        self.inner.failed.lock().expect("failed lock poisoned").clone()
    }

    /// Bytes of write-ahead log currently on disk (`None` for an in-memory database).
    pub fn wal_bytes(&self) -> Option<u64> {
        self.inner.wal.lock().ok()?.as_ref().map(|w| w.log.total_bytes())
    }

    /// Checkpoints a durable database now: saves the current snapshot with the last
    /// committed transaction as its watermark, then discards the log. Takes the writer slot,
    /// so it waits for an open write transaction and blocks new ones until it finishes;
    /// readers are unaffected. Returns the checkpoint's sequence number.
    pub fn checkpoint(&self) -> Result<u64> {
        self.check_fork()?;
        if self.is_read_only() {
            return Err(Error::ReadOnly);
        }
        if !self.is_durable() {
            return Err(Error::Recovery("not a durable database; use `save(path)` or open with `Database::open`".into()));
        }
        self.inner.refuse_if_failed()?;
        // Waits for a running concurrent checkpoint first, holding nothing meanwhile.
        let _token = self.inner.ckpt_acquire();
        self.inner.acquire_writer();
        let result = {
            let mut guard = self.inner.wal.lock().expect("wal lock poisoned");
            match guard.as_mut() {
                Some(wal) => self.inner.checkpoint_locked(wal),
                None => Err(Error::Recovery("write-ahead log is not installed".into())),
            }
        };
        self.inner.release_writer();
        result
    }

    /// Checkpoints without blocking writers for the duration of the save.
    ///
    /// Takes a consistent `(snapshot, watermark)` pair under the log lock (a moment, not the
    /// save), writes the checkpoint with **no** writer slot and no log lock held -- commits,
    /// group flushes and readers proceed meanwhile -- and then, under the log lock again,
    /// discards the log **only if** no commit landed in between
    /// ([`ConcurrentCheckpoint::log_reset`]). Otherwise the log is left whole: recovery loads
    /// the new checkpoint and skips every logged transaction at or below its watermark, so
    /// nothing is lost or applied twice, but the log is not shortened.
    ///
    /// This is deliberately weaker than the design's per-segment watermark: removing only the
    /// covered prefix of the log needs the log to tolerate missing leading segments, which
    /// is a log-format change this lane does not make. Under sustained writes the log is
    /// still bounded by the synchronous log-bound checkpoint, which does reset it. At most
    /// one checkpoint of any kind runs at a time; a second caller waits for the first, and the
    /// log-bound path skips its checkpoint while one is in flight (the log may then briefly
    /// exceed its bound).
    pub fn checkpoint_concurrent(&self) -> Result<ConcurrentCheckpoint> {
        self.check_fork()?;
        if self.is_read_only() {
            return Err(Error::ReadOnly);
        }
        if !self.is_durable() {
            return Err(Error::Recovery("not a durable database; use `save(path)` or open with `Database::open`".into()));
        }
        self.inner.refuse_if_failed()?;
        let _token = self.inner.ckpt_acquire();
        let (snap, watermark, store) = {
            let guard = self.inner.wal.lock().expect("wal lock poisoned");
            let wal = guard.as_ref().ok_or_else(|| Error::Recovery("write-ahead log is not installed".into()))?;
            self.inner.refuse_if_failed()?;
            // Under the log lock the current snapshot and `next_txn` agree: the commit paths
            // install a snapshot and advance the counter without releasing it.
            let snap = Snapshot::from_arc(Arc::clone(&self.inner.current.lock().expect("snapshot lock poisoned")));
            (snap, wal.next_txn - 1, Arc::clone(&wal.store))
        };
        #[cfg(test)]
        self.inner.ckpt_phase("captured");
        // A failed save changes nothing: the previous checkpoint and the whole log stay.
        let id = store.save(snap.core(), watermark)?;
        drop(snap);
        #[cfg(test)]
        self.inner.ckpt_phase("saved");
        let mut guard = self.inner.wal.lock().expect("wal lock poisoned");
        let wal = guard.as_mut().ok_or_else(|| Error::Recovery("write-ahead log is not installed".into()))?;
        wal.checkpoint_bytes = dir_size(&wal.root.join("snap"));
        let log_reset = wal.next_txn - 1 == watermark;
        if log_reset {
            if let Err(e) = wal.log.reset() {
                let reason = format!("log reset failed after checkpoint {id}: {e}");
                self.inner.mark_failed(reason.clone());
                return Err(Error::NeedsReopen(reason));
            }
        }
        Ok(ConcurrentCheckpoint { id, watermark, log_reset })
    }

    /// [`Database::checkpoint_concurrent`] on a new thread, so the caller does not wait for
    /// the save either. Join the handle for the outcome. The thread keeps the database (and
    /// its directory lock) alive until it finishes.
    pub fn spawn_checkpoint(&self) -> std::thread::JoinHandle<Result<ConcurrentCheckpoint>> {
        let db = self.clone();
        std::thread::Builder::new()
            .name("nodus-checkpoint".into())
            .spawn(move || db.checkpoint_concurrent())
            .expect("spawn checkpoint thread")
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
    /// before mutation, schema construction, and commit.
    ///
    /// **Acquired snapshots are not guarded and not supported across a fork.** A
    /// [`Snapshot`] (and views derived from it) carries no owner pid, so it cannot refuse;
    /// reading one in a forked child is outside the contract (GraphBLAS/OpenMP runtime
    /// state is not fork-safe). Reopen or load a `Database` in the child instead. Real-fork
    /// tests (`tests/fork_process.rs`) pin the guarded paths and the current unguarded
    /// behaviour.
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
    /// [`Database::check_fork`]), and with the [`Error::ReadOnly`] message on a read-only
    /// database; [`Database::try_write`] returns the error instead.
    pub fn write(&self) -> WriteTxn {
        if let Err(e) = self.check_fork() {
            panic!("{e}");
        }
        if self.is_read_only() {
            panic!("{}", Error::ReadOnly);
        }
        self.inner.acquire_writer();
        self.begin()
    }

    /// Begins a write transaction, or returns [`Error::WriterBusy`] if one is already open.
    pub fn try_write(&self) -> Result<WriteTxn> {
        self.check_fork()?;
        if self.is_read_only() {
            return Err(Error::ReadOnly);
        }
        self.inner.refuse_if_failed()?;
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
        if self.is_read_only() {
            return Err(Error::ReadOnly);
        }
        self.inner.refuse_if_failed()?;
        Ok(self.write())
    }

    fn begin(&self) -> WriteTxn {
        let recording = self.inner.durable.load(Ordering::Acquire);
        self.inner.begin_txn(recording)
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

/// Subdirectory of a durable database's root that holds the log segments.
pub(crate) const WAL_DIR: &str = "wal";

/// Tuning for a durable database ([`Database::open_with`]).
#[derive(Debug, Clone)]
pub struct DurableOptions {
    /// Log segment rollover threshold in bytes (default 16 MiB).
    pub segment_size_bytes: u64,
    /// The log may grow to this percentage of the current checkpoint's size (default 10,
    /// D-23 "Bound") before a commit forces a checkpoint and waits for it.
    pub log_bound_percent: u64,
    /// Floor for the bound, so a tiny or absent checkpoint does not checkpoint on every
    /// commit (default 4 MiB).
    pub min_log_bound_bytes: u64,
    /// Refuse to replay a log larger than this many bytes (default: the store's
    /// [`MemoryLimit`] default).
    pub recovery_memory_limit: u64,
    /// After a failed apply of an already-durable commit, how long to wait for outstanding
    /// readers of the current snapshot to drain before the single retry (default 100 ms).
    pub drain_wait: Duration,
    /// Open the directory **read-only** (default `false`; see [`Database::open_read_only`]).
    ///
    /// Loads the latest checkpoint and replays the committed log tail into memory, exactly as
    /// a read-write open would, but never appends to, truncates, or resets the log, never
    /// writes a checkpoint, and creates nothing (a missing directory is an error). A torn
    /// tail is ignored in memory rather than repaired on disk. Writes and checkpoints return
    /// [`Error::ReadOnly`]. A shared lock on `.nodus.lock` keeps a read-write opener out for
    /// as long as the handle lives (and a read-write opener keeps this open out).
    ///
    /// Limits: the checkpoint store's own open still garbage-collects orphaned snapshot
    /// directories (leftovers of a crashed checkpoint that no `MANIFEST` references) and
    /// creates its `.checkpoint.lock`, so a read-only open needs a writable directory and
    /// is not a guarantee of byte-for-byte unmodified files. The in-memory view is the state
    /// at open time; it does not follow a writer that opens afterwards.
    pub read_only: bool,
    /// Group commit (default `false`): concurrent committers share log writes and fsyncs.
    ///
    /// Still a single writer: transactions are built one at a time, but a committer no longer
    /// holds the writer slot while its record is flushed. It enqueues its (fully built)
    /// snapshot, releases the slot, and waits; the next writer builds on that committed state
    /// while one waiter -- the leader -- writes every queued record with one write and one
    /// fsync. A commit returns `Ok` only after its record is flushed *and* its snapshot is
    /// published, so durable-before-publish still holds, and readers only ever see durable
    /// states (intermediate states of a group are skipped). One writer sees no benefit and
    /// pays one extra queue hop; the gain needs several threads committing at once.
    ///
    /// Differences from the default path: the snapshot is built *before* the record is
    /// written (a build failure aborts that transaction cleanly instead of using the
    /// retry-then-`NeedsReopen` path); a failed flush puts the database in
    /// [`Error::NeedsReopen`] for every commit in or behind the failed group; the log-bound
    /// checkpoint runs on the leader (other writers keep building meanwhile). Combining this
    /// with [`SlotReusePolicy::EpochRetired`] is not tested.
    pub group_commit: bool,
}

impl Default for DurableOptions {
    fn default() -> Self {
        DurableOptions {
            segment_size_bytes: 16 * 1024 * 1024,
            log_bound_percent: 10,
            min_log_bound_bytes: 4 * 1024 * 1024,
            recovery_memory_limit: MemoryLimit::default().0,
            drain_wait: Duration::from_millis(100),
            read_only: false,
            group_commit: false,
        }
    }
}

/// Write-ahead-log state of a durable database. Always accessed under `Inner::wal`, and only
/// by the holder of the writer slot.
pub(crate) struct Wal {
    log: Log,
    store: Arc<CheckpointStore>,
    root: PathBuf,
    opts: DurableOptions,
    /// ID the next committed transaction gets; always above the checkpoint watermark and
    /// every ID already in the log.
    next_txn: u64,
    /// Size on disk of the current checkpoint (0 if none), the base of the log bound.
    checkpoint_bytes: u64,
    /// Held for the lifetime of the database: one opener per directory.
    _lock: std::fs::File,
}

impl Wal {
    fn bound(&self) -> u64 {
        let pct = self.checkpoint_bytes.saturating_mul(self.opts.log_bound_percent) / 100;
        pct.max(self.opts.min_log_bound_bytes)
    }
}

fn dir_size(path: &Path) -> u64 {
    let mut total = 0;
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            match entry.metadata() {
                Ok(m) if m.is_dir() => total += dir_size(&entry.path()),
                Ok(m) => total += m.len(),
                Err(_) => {}
            }
        }
    }
    total
}

fn wal_has_segments(root: &Path) -> bool {
    nodus_store::segment::list_segments(&root.join(WAL_DIR)).map(|s| !s.is_empty()).unwrap_or(false)
}

/// Most transactions applied to one working copy (and published once) during replay.
const REPLAY_BATCH_TXNS: usize = 256;
/// A replay batch also closes once its log bodies total this many bytes.
const REPLAY_BATCH_BYTES: usize = 16 * 1024 * 1024;

/// The committed `Data` records above `watermark` found in the log directory `wal_dir`,
/// without opening a [`Log`] (which would repair the tail on disk). A directory with no log
/// yields no records. A torn record anywhere but the last segment is corruption, as in
/// [`Log::open`].
fn read_only_log_records(wal_dir: &Path, watermark: u64, limit: u64) -> Result<Vec<Record>> {
    let segments = match nodus_store::segment::list_segments(wal_dir) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::Io(e)),
    };
    let mut total = 0u64;
    for (_, path) in &segments {
        total += std::fs::metadata(path)?.len();
    }
    if total > limit {
        return Err(Error::Recovery(format!(
            "log is {total} bytes, exceeding the {limit}-byte recovery memory-check limit; refusing to replay"
        )));
    }
    let replayed = nodus_store::log::replay(wal_dir)?;
    if let Some(torn) = &replayed.torn_segment {
        if segments.last().map(|(_, p)| p) != Some(&torn.path) {
            return Err(Error::Recovery(format!(
                "log segment {} is corrupt but is not the last segment",
                torn.path.display()
            )));
        }
    }
    Ok(replayed
        .records
        .into_iter()
        .filter(|r| r.kind == nodus_store::RecordKind::Data && r.txn_id > watermark)
        .collect())
}

#[cfg(test)]
thread_local! {
    /// Test failpoint: how many upcoming snapshot-publish attempts on this thread fail.
    pub(crate) static FAIL_PUBLISHES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn publish_attempt(
    db: &Inner,
    working: WorkingSnapshot,
    policy: CompactionPolicy,
    stats: &mut CommitStats,
) -> Result<CoreSnapshot> {
    #[cfg(test)]
    if FAIL_PUBLISHES.with(|c| {
        let n = c.get();
        c.set(n.saturating_sub(1));
        n > 0
    }) {
        return Err(Error::Internal("injected publish failure".into()));
    }
    Ok(working.publish_with_policy(&db.ctx, stats, policy)?)
}

fn drift(what: &str) -> Error {
    Error::Recovery(format!("replay drifted from the logged execution: {what}"))
}

/// Re-executes logged operations through the ordinary [`WriteTxn`] methods.
fn apply_ops(t: &mut WriteTxn, ops: &[WalOp]) -> Result<()> {
    for op in ops {
        match op {
            WalOp::DeclareRelation(n) => t.declare_relation(n)?,
            WalOp::DeclareIdentified(n) => t.declare_identified_relation(n)?,
            WalOp::DeclareHyper { name, roles } => {
                let roles: Vec<&str> = roles.iter().map(String::as_str).collect();
                t.declare_hyper_relation(name, &roles)?
            }
            WalOp::DeclareColumn(n) => t.declare_column(n)?,
            WalOp::AddVertex { expected } => {
                if t.add_vertex()?.to_raw() != *expected {
                    return Err(drift("add_vertex minted a different id"));
                }
            }
            WalOp::RemoveVertex(v) => t.remove_vertex(VertexId::from_raw(*v))?,
            WalOp::SetProperty { v, column, value } => t.set_property(VertexId::from_raw(*v), column, value.clone())?,
            WalOp::AddEdge { relation, s, t: d } => {
                t.add_edge(relation, VertexId::from_raw(*s), VertexId::from_raw(*d))?;
            }
            WalOp::AddEdgesBatch { relation, edges } => {
                let edges: Vec<(VertexId, VertexId)> =
                    edges.iter().map(|&(s, d)| (VertexId::from_raw(s), VertexId::from_raw(d))).collect();
                t.add_edges_batch(relation, &edges)?;
            }
            WalOp::RemoveEdge { relation, s, t: d } => {
                t.remove_edge(relation, VertexId::from_raw(*s), VertexId::from_raw(*d))?;
            }
            WalOp::AddIdentifiedEdge { relation, s, t: d, expected } => {
                let e = t.add_identified_edge(relation, VertexId::from_raw(*s), VertexId::from_raw(*d))?;
                if e.to_raw() != *expected {
                    return Err(drift("add_identified_edge minted a different id"));
                }
            }
            WalOp::RemoveIdentifiedEdge { relation, s, t: d, edge } => {
                t.remove_identified_edge(relation, VertexId::from_raw(*s), VertexId::from_raw(*d), EdgeId::from_raw(*edge))?;
            }
            WalOp::CreateHyperedge { hyper, expected } => {
                let e = t.add_hyperedge(hyper, &[])?;
                if e.to_raw() != *expected {
                    return Err(drift("add_hyperedge minted a different id"));
                }
            }
            WalOp::AddMember { hyper, e, role, v } => {
                t.add_member(hyper, EdgeId::from_raw(*e), role, VertexId::from_raw(*v))?;
            }
            WalOp::RemoveMember { hyper, e, role, v } => {
                t.remove_member(hyper, EdgeId::from_raw(*e), role, VertexId::from_raw(*v))?;
            }
            WalOp::RemoveHyperedge { hyper, e } => t.remove_hyperedge(hyper, EdgeId::from_raw(*e))?,
        }
    }
    Ok(())
}

/// A fresh working copy of the current snapshot with `ops` applied. Does not touch the
/// writer slot, the log, or the published snapshot.
fn rebuild_from_ops(db: &Arc<Inner>, ops: &[WalOp]) -> Result<WorkingSnapshot> {
    let mut t = db.begin_txn(false);
    let applied = apply_ops(&mut t, ops);
    // Take the working copy out first so dropping `t` never releases the caller's writer slot.
    let working = t.working.take();
    applied?;
    working.ok_or(Error::TransactionFinished)
}

impl Inner {
    /// Blocks until commit `seq` is durable and published, becoming the flush leader when no
    /// one else is flushing. Returns [`Error::NeedsReopen`] if a flush failed first.
    fn wait_durable(&self, seq: u64) -> Result<()> {
        let g = self.group.get().expect("group queue installed");
        let mut st = g.state.lock().expect("group lock poisoned");
        loop {
            if st.durable_seq >= seq {
                return Ok(());
            }
            if let Some(reason) = &st.failed {
                return Err(Error::NeedsReopen(format!("this commit's group was not made durable: {reason}")));
            }
            if st.flushing {
                st = g.cv.wait(st).expect("group lock poisoned");
                continue;
            }
            st.flushing = true;
            let batch = std::mem::take(&mut st.pending);
            drop(st);
            self.flush_group(g, batch);
            st = g.state.lock().expect("group lock poisoned");
        }
    }

    /// Leader: writes `batch` with one write and one fsync, then publishes the newest of its
    /// snapshots and wakes the waiters. Holds the wal lock throughout, so a checkpoint sees
    /// the installed snapshot and the next transaction ID in agreement.
    fn flush_group(&self, g: &GroupQueue, batch: Vec<PendingCommit>) {
        #[cfg(test)]
        {
            let hook = self.flush_hook.lock().expect("hook lock poisoned").clone();
            if let Some(hook) = hook {
                hook(batch.len());
            }
        }
        let outcome = (|| -> std::result::Result<(), String> {
            let mut guard = self.wal.lock().expect("wal lock poisoned");
            let wal = guard.as_mut().ok_or_else(|| "write-ahead log is not installed".to_string())?;
            let first_id = wal.next_txn;
            let mut txns: Vec<(u64, Vec<Vec<u8>>)> = Vec::new();
            let mut incoming = 0u64;
            for p in &batch {
                if let Some(body) = &p.body {
                    incoming += body.len() as u64;
                    txns.push((first_id + txns.len() as u64, vec![body.clone()]));
                }
            }
            if !txns.is_empty() {
                self.enforce_log_bound(wal, incoming).map_err(|e| format!("log-bound checkpoint failed: {e}"))?;
                wal.log.append_group(&txns).map_err(|e| format!("log append failed: {e}"))?;
                wal.next_txn += txns.len() as u64;
            }
            let last = batch.last().expect("flush of a non-empty batch");
            let mut st = g.state.lock().expect("group lock poisoned");
            self.install_arc(Arc::clone(&last.snapshot));
            st.durable_seq = last.seq;
            if !txns.is_empty() {
                st.stats.groups += 1;
                st.stats.transactions += txns.len() as u64;
            }
            if st.durable_seq == st.last_seq {
                st.head = None;
            }
            Ok(())
        })();
        let mut st = g.state.lock().expect("group lock poisoned");
        st.flushing = false;
        if let Err(reason) = outcome {
            self.mark_failed(reason.clone());
            st.failed = Some(reason);
        }
        drop(st);
        g.cv.notify_all();
    }

    /// Waits (bounded) until nobody but the database itself holds the current snapshot.
    fn wait_for_readers(&self, max: Duration) {
        let start = Instant::now();
        loop {
            let held = Arc::strong_count(&self.current.lock().expect("snapshot lock poisoned")) > 1;
            if !held || start.elapsed() >= max {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Backpressure (D-23 "Bound"): if appending `incoming` bytes would push the log past
    /// its bound, checkpoint first. The caller (the writer) blocks until it completes.
    fn enforce_log_bound(&self, wal: &mut Wal, incoming: u64) -> Result<()> {
        let used = wal.log.total_bytes();
        if used > 0 && used + incoming + 64 > wal.bound() {
            // Skipped (not waited for) while a concurrent checkpoint is mid-save: waiting
            // here would hold the log lock the checkpoint needs to finish.
            if let Some(_token) = self.ckpt_try_acquire() {
                self.checkpoint_locked(wal)?;
            }
        }
        Ok(())
    }

    /// Saves the current snapshot as a checkpoint whose watermark is the last committed
    /// transaction, then discards the log. Caller holds the writer slot (so the current
    /// snapshot is exactly the state after the last logged transaction) and the wal lock.
    fn checkpoint_locked(&self, wal: &mut Wal) -> Result<u64> {
        self.refuse_if_failed()?;
        let snap = Snapshot::from_arc(Arc::clone(&self.current.lock().expect("snapshot lock poisoned")));
        let watermark = wal.next_txn - 1;
        // A failed save changes nothing: the old checkpoint and the log are both intact.
        let id = wal.store.save(snap.core(), watermark)?;
        wal.checkpoint_bytes = dir_size(&wal.root.join("snap"));
        if let Err(e) = wal.log.reset() {
            let reason = format!("log reset failed after checkpoint {id}: {e}");
            self.mark_failed(reason.clone());
            return Err(Error::NeedsReopen(reason));
        }
        Ok(id)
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
    /// Successful mutations in execution order, recorded only for a durable database.
    ops: Vec<WalOp>,
    recording: bool,
    /// An engine fault (`Error::Internal`) hit a mutating call that may have partially
    /// changed the working state without a matching op: a durable commit is refused.
    tainted: bool,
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
        if self.db.group.get().is_some() {
            // Releases the writer slot itself, before waiting for durability.
            return self.commit_grouped(working);
        }
        let result = self.commit_working(working);
        self.release_writer();
        result
    }

    /// Group-commit lifecycle: build the snapshot, enqueue it behind earlier commits, release
    /// the writer slot, then wait until a leader has flushed and published it.
    fn commit_grouped(&mut self, working: WorkingSnapshot) -> Result<CommitStats> {
        let db = Arc::clone(&self.db);
        let policy = *db.policy.lock().expect("policy lock poisoned");
        let mut stats = CommitStats::default();
        let enqueued = (|| -> Result<u64> {
            db.refuse_if_failed()?;
            if self.tainted {
                return Err(Error::Internal(
                    "a mutation failed with an engine fault part-way through this transaction; \
                     it cannot be made durable and was not committed"
                        .into(),
                ));
            }
            let snapshot = Arc::new(publish_attempt(&db, working, policy, &mut stats)?);
            let body = (!self.ops.is_empty()).then(|| encode_ops(&self.ops));
            let g = db.group.get().expect("group queue installed");
            let mut st = g.state.lock().expect("group lock poisoned");
            if let Some(reason) = &st.failed {
                return Err(Error::NeedsReopen(reason.clone()));
            }
            st.last_seq += 1;
            let seq = st.last_seq;
            st.head = Some(Arc::clone(&snapshot));
            st.pending.push(PendingCommit { seq, body, snapshot });
            Ok(seq)
        })();
        // The next writer may now build on this commit; our own wait happens without the slot.
        self.release_writer();
        db.wait_durable(enqueued?)?;
        Ok(stats)
    }

    /// The commit lifecycle. In-memory: build the new snapshot, swap it in. Durable
    /// (write-ahead): the transaction's operations are appended to the log and made durable
    /// **before** the new snapshot is published, so a published state is never newer than
    /// the log. If building the snapshot fails after the commit is durable, the apply is
    /// retried once from the base snapshot (after current readers drain, bounded by
    /// [`DurableOptions::drain_wait`]); a second failure puts the database in the
    /// [`Error::NeedsReopen`] state.
    fn commit_working(&mut self, working: WorkingSnapshot) -> Result<CommitStats> {
        let db = Arc::clone(&self.db);
        let policy = *db.policy.lock().expect("policy lock poisoned");
        let mut stats = CommitStats::default();
        let mut guard = db.wal.lock().expect("wal lock poisoned");
        let Some(wal) = guard.as_mut() else {
            drop(guard);
            let published = working.publish_with_policy(&db.ctx, &mut stats, policy)?;
            db.install(published);
            return Ok(stats);
        };
        db.refuse_if_failed()?;
        if self.tainted {
            return Err(Error::Internal(
                "a mutation failed with an engine fault part-way through this transaction; \
                 it cannot be made durable and was not committed"
                    .into(),
            ));
        }
        if self.ops.is_empty() {
            let published = working.publish_with_policy(&db.ctx, &mut stats, policy)?;
            db.install(published);
            return Ok(stats);
        }
        let body = encode_ops(&self.ops);
        // Backpressure: a log that would exceed its bound forces a checkpoint first, and this
        // writer waits for it (D-23 "Bound").
        db.enforce_log_bound(wal, body.len() as u64)?;
        let id = wal.next_txn;
        if let Err(e) = wal.log.append_transaction(id, &[body]) {
            // Whether the record reached the disk is unknown, and the handle is poisoned.
            db.mark_failed(format!("log append failed: {e}"));
            return Err(Error::Io(e));
        }
        wal.next_txn += 1;
        // Durable from here on. Publishing may fail; the log is already the truth.
        match publish_attempt(&db, working, policy, &mut stats) {
            Ok(published) => {
                db.install(published);
                Ok(stats)
            }
            Err(first) => {
                db.wait_for_readers(wal.opts.drain_wait);
                let mut retry_stats = CommitStats::default();
                let retried = rebuild_from_ops(&db, &self.ops)
                    .and_then(|w| publish_attempt(&db, w, policy, &mut retry_stats));
                match retried {
                    Ok(published) => {
                        db.install(published);
                        Ok(retry_stats)
                    }
                    Err(second) => {
                        let reason = format!(
                            "commit {id} is durable but applying it failed twice ({first}; then {second})"
                        );
                        db.mark_failed(reason.clone());
                        Err(Error::NeedsReopen(reason))
                    }
                }
            }
        }
    }

    fn log(&mut self, op: WalOp) {
        if self.recording {
            self.ops.push(op);
        }
    }

    /// Flags the transaction as unsafe to make durable when an engine fault (as opposed to
    /// a caller error, which is always detected before any mutation) hit a mutating call.
    fn note<T>(&mut self, r: Result<T>) -> Result<T> {
        if matches!(r, Err(Error::Internal(_))) {
            self.tainted = true;
        }
        r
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
        self.log(WalOp::DeclareRelation(name.to_string()));
        Ok(())
    }

    /// Declares an identified relation (every edge has its own `EdgeId`; parallel edges).
    pub fn declare_identified_relation(&mut self, name: &str) -> Result<()> {
        self.db.check_fork()?;
        let ctx = &self.db.ctx;
        let rel = IdentifiedRelation::new(ctx)?;
        self.w()?.insert_identified(name, rel)?;
        self.identified.push(name.to_string());
        self.log(WalOp::DeclareIdentified(name.to_string()));
        Ok(())
    }

    /// Declares a hyper-relation type with the given roles (at least one, no duplicates).
    pub fn declare_hyper_relation(&mut self, name: &str, roles: &[&str]) -> Result<()> {
        self.db.check_fork()?;
        let ctx = &self.db.ctx;
        let rel = HyperRelation::new(ctx, roles)?;
        self.w()?.insert_hyper(name, rel)?;
        self.hyper.push(name.to_string());
        self.log(WalOp::DeclareHyper { name: name.to_string(), roles: roles.iter().map(|r| r.to_string()).collect() });
        Ok(())
    }

    /// Declares an empty property column. Columns are also created on first
    /// [`WriteTxn::set_property`]; declaring one explicitly only matters for a column that
    /// should exist before any vertex has a value in it (so queries naming it do not fail
    /// with [`Error::UnknownName`]).
    pub fn declare_column(&mut self, name: &str) -> Result<()> {
        self.w()?.insert_column(name, Column::new())?;
        self.columns.push(name.to_string());
        self.log(WalOp::DeclareColumn(name.to_string()));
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
        let id = self.w()?.vertex_allocator_mut().allocate_id();
        self.log(WalOp::AddVertex { expected: id.to_raw() });
        Ok(id)
    }

    /// Removes a vertex: every edge and hyperedge membership it takes part in (in every
    /// relation) is removed, its property values are cleared, and its id becomes stale.
    pub fn remove_vertex(&mut self, v: VertexId) -> Result<()> {
        let slot = self.w()?.vertex_allocator().resolve(v)?;
        let w = self.working.as_mut().ok_or(Error::TransactionFinished)?;
        let cascade = (|| -> Result<()> {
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
        })();
        // An engine fault mid-cascade leaves a partial removal that no op can describe.
        if cascade.is_err() {
            self.tainted = true;
        }
        cascade?;
        self.log(WalOp::RemoveVertex(v.to_raw()));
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
        let op = self.recording.then(|| WalOp::SetProperty { v: v.to_raw(), column: column.to_string(), value: value.clone() });
        let w = self.w()?;
        let slot = w.vertex_allocator().resolve(v)?;
        w.column_mut(column).expect("declared").set(slot, value);
        if let Some(op) = op {
            self.ops.push(op);
        }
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
        let r = with_allocators(w, |w, verts, _| {
            Ok(w.structural_mut(relation).expect("declared").add_edge(verts, s, t)?)
        });
        let r = self.note(r)?;
        self.log(WalOp::AddEdge { relation: relation.to_string(), s: s.to_raw(), t: t.to_raw() });
        Ok(r)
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
        let added = w.structural_mut(relation).expect("declared").add_edges_sorted_slots(&pairs)?;
        if self.recording {
            let edges = edges.iter().map(|&(s, t)| (s.to_raw(), t.to_raw())).collect();
            self.ops.push(WalOp::AddEdgesBatch { relation: relation.to_string(), edges });
        }
        Ok(added)
    }

    /// **T-025 bulk load, hyperedges.** Creates one hyperedge per entry of `hyperedges`, each
    /// entry being the same `(role, members)` list [`WriteTxn::add_hyperedge`] takes, with a
    /// single allocator borrow for the whole batch. Returns the new ids in order.
    /// Same guardrails as [`WriteTxn::add_edges_batch`].
    pub fn add_hyperedges_batch(&mut self, hyper: &str, hyperedges: &[&[(&str, &[VertexId])]]) -> Result<Vec<EdgeId>> {
        self.expect_kind(hyper, RelationKind::Hyper)?;
        let recording = self.recording;
        let mut steps: Vec<WalOp> = Vec::new();
        let w = self.w()?;
        let r = with_allocators(w, |w, verts, edges| {
            let rel = w.hyper_mut(hyper).expect("declared");
            let mut out = Vec::with_capacity(hyperedges.len());
            // Memberships are gathered per role as resolved `(vertex slot, hyperedge slot)`
            // pairs and imported once per role, sorted: a direct COO import, not one write-set
            // entry per membership. The new hyperedges are fresh, so there is nothing to
            // collide with except a duplicate member within one hyperedge (deduplicated).
            let mut per_role: Vec<(&str, Vec<(u64, u64)>)> = Vec::new();
            // Member steps are logged only once the role imports below succeed, so the log
            // never records memberships the working state does not hold.
            let mut member_steps: Vec<WalOp> = Vec::new();
            for members in hyperedges {
                let e = rel.create_hyperedge(edges).map_err(|e| Error::from(e).with_hyper(hyper))?;
                if recording {
                    steps.push(WalOp::CreateHyperedge { hyper: hyper.to_string(), expected: e.to_raw() });
                }
                for (role, vs) in members.iter() {
                    if vs.is_empty() {
                        continue;
                    }
                    let pairs = match per_role.iter().position(|(r, _)| r == role) {
                        Some(i) => &mut per_role[i].1,
                        None => {
                            per_role.push((role, Vec::new()));
                            &mut per_role.last_mut().expect("just pushed").1
                        }
                    };
                    for &v in vs.iter() {
                        pairs.push((verts.resolve(v)?.index(), e.slot()));
                        if recording {
                            member_steps.push(WalOp::AddMember {
                                hyper: hyper.to_string(),
                                e: e.to_raw(),
                                role: role.to_string(),
                                v: v.to_raw(),
                            });
                        }
                    }
                }
                out.push(e);
            }
            for (role, mut pairs) in per_role {
                pairs.sort_unstable();
                pairs.dedup();
                rel.import_role_memberships(role, &pairs).map_err(|e| Error::from(e).with_hyper(hyper))?;
            }
            steps.extend(member_steps);
            Ok(out)
        });
        // Steps that succeeded are logged even when a later one failed: the working state
        // keeps them, so the log must too.
        self.ops.extend(steps);
        self.note(r)
    }

    /// Removes the structural edge `s -> t` from `relation`. Returns `false` if absent.
    pub fn remove_edge(&mut self, relation: &str, s: VertexId, t: VertexId) -> Result<bool> {
        self.expect_kind(relation, RelationKind::Structural)?;
        let w = self.w()?;
        let r = with_allocators(w, |w, verts, _| {
            Ok(w.structural_mut(relation).expect("declared").remove_edge(verts, s, t)?)
        });
        let r = self.note(r)?;
        self.log(WalOp::RemoveEdge { relation: relation.to_string(), s: s.to_raw(), t: t.to_raw() });
        Ok(r)
    }

    /// Adds an identified edge `s -> t` to `relation`, minting its `EdgeId`. A second call
    /// with the same endpoints adds a parallel edge.
    pub fn add_identified_edge(&mut self, relation: &str, s: VertexId, t: VertexId) -> Result<EdgeId> {
        self.expect_kind(relation, RelationKind::Identified)?;
        let w = self.w()?;
        let r = with_allocators(w, |w, verts, edges| {
            Ok(w.identified_mut(relation).expect("declared").add_edge(verts, edges, s, t)?)
        });
        let e = self.note(r)?;
        self.log(WalOp::AddIdentifiedEdge { relation: relation.to_string(), s: s.to_raw(), t: t.to_raw(), expected: e.to_raw() });
        Ok(e)
    }

    /// Removes one identified edge (`edge`, between `s` and `t`). Returns `false` if absent.
    pub fn remove_identified_edge(&mut self, relation: &str, s: VertexId, t: VertexId, edge: EdgeId) -> Result<bool> {
        self.expect_kind(relation, RelationKind::Identified)?;
        let w = self.w()?;
        let r = with_allocators(w, |w, verts, _| {
            Ok(w.identified_mut(relation).expect("declared").remove_edge(verts, s, t, edge)?)
        });
        let r = self.note(r)?;
        self.log(WalOp::RemoveIdentifiedEdge { relation: relation.to_string(), s: s.to_raw(), t: t.to_raw(), edge: edge.to_raw() });
        Ok(r)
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
        let recording = self.recording;
        let mut steps: Vec<WalOp> = Vec::new();
        let w = self.w()?;
        let r = with_allocators(w, |w, verts, edges| {
            let rel = w.hyper_mut(hyper).expect("declared");
            let e = rel.create_hyperedge(edges).map_err(|e| Error::from(e).with_hyper(hyper))?;
            if recording {
                steps.push(WalOp::CreateHyperedge { hyper: hyper.to_string(), expected: e.to_raw() });
            }
            for (role, vs) in members {
                for &v in vs.iter() {
                    rel.add_member(verts, edges, e, role, v).map_err(|e| Error::from(e).with_hyper(hyper))?;
                    if recording {
                        steps.push(WalOp::AddMember {
                            hyper: hyper.to_string(),
                            e: e.to_raw(),
                            role: role.to_string(),
                            v: v.to_raw(),
                        });
                    }
                }
            }
            Ok(e)
        });
        // A failure part-way (a stale member) keeps the hyperedge and the members added so
        // far in the working state, so those steps are logged too.
        self.ops.extend(steps);
        self.note(r)
    }

    /// Adds `v` as a `role` member of hyperedge `e`. Returns `false` if already a member.
    pub fn add_member(&mut self, hyper: &str, e: EdgeId, role: &str, v: VertexId) -> Result<bool> {
        self.expect_kind(hyper, RelationKind::Hyper)?;
        let w = self.w()?;
        let r = with_allocators(w, |w, verts, edges| {
            w.hyper_mut(hyper)
                .expect("declared")
                .add_member(verts, edges, e, role, v)
                .map_err(|e| Error::from(e).with_hyper(hyper))
        });
        let r = self.note(r)?;
        self.log(WalOp::AddMember { hyper: hyper.to_string(), e: e.to_raw(), role: role.to_string(), v: v.to_raw() });
        Ok(r)
    }

    /// Removes `v`'s `role` membership in hyperedge `e`. Returns `false` if absent.
    pub fn remove_member(&mut self, hyper: &str, e: EdgeId, role: &str, v: VertexId) -> Result<bool> {
        self.expect_kind(hyper, RelationKind::Hyper)?;
        let w = self.w()?;
        let r = with_allocators(w, |w, verts, edges| {
            w.hyper_mut(hyper)
                .expect("declared")
                .remove_member(verts, edges, e, role, v)
                .map_err(|e| Error::from(e).with_hyper(hyper))
        });
        let r = self.note(r)?;
        self.log(WalOp::RemoveMember { hyper: hyper.to_string(), e: e.to_raw(), role: role.to_string(), v: v.to_raw() });
        Ok(r)
    }

    /// Deletes hyperedge `e` (every membership in every role) and frees its id.
    pub fn remove_hyperedge(&mut self, hyper: &str, e: EdgeId) -> Result<()> {
        self.expect_kind(hyper, RelationKind::Hyper)?;
        let w = self.w()?;
        let r = with_allocators(w, |w, _, edges| {
            w.hyper_mut(hyper)
                .expect("declared")
                .delete_hyperedge(edges, e)
                .map_err(|e| Error::from(e).with_hyper(hyper))?;
            let slot = edges.resolve(e)?;
            edges.free(slot);
            Ok(())
        });
        self.note(r)?;
        self.log(WalOp::RemoveHyperedge { hyper: hyper.to_string(), e: e.to_raw() });
        Ok(())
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

    // These unit tests inject the pid source because this crate forbids `unsafe`; real
    // `fork(2)` coverage is in `tests/fork_process.rs`. Tests assume NODUS_ALLOW_FORK is not set in the environment.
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
