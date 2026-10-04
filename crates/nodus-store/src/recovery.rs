//! Recovery/replay (D-26) — the parts that don't require a real checkpoint to exist yet.
//!
//! `docs/design/05-persistence.md` §4 describes recovery as:
//!
//! ```text
//! MANIFEST → load checkpoint → replay log (batched setElement + one wait per matrix,
//! or container append + rebuild — measured) → rebuild indexes → Database::check()
//! ```
//!
//! Neither the checkpoint format (D-24) nor v0's own `save`/`load` are built yet (see
//! `docs/V0-SCAFFOLD-STATUS.md`), so this module only builds the pieces of D-26 that don't
//! need a real checkpoint:
//!
//! - [`RecoveryPlan`]: the ordered sequence of committed transactions' [`Record`]s to
//!   replay, starting from "empty state" ([`RecoveryPlan::from_empty`]) rather than a real
//!   checkpoint. `from_checkpoint(...)` is the documented extension point for once D-24
//!   lands — see that method's doc comment.
//! - A memory check before replay starts ([`MemoryLimit`]), a coarse proxy for "recovery
//!   runs with a memory check" per the design doc, not a precise memory predictor.
//! - [`Recovery`]: applies a plan's records via a fallible caller callback, with the
//!   design doc's retry-then-`NeedsReopen` policy for apply-time failures, and a read-only
//!   mode that reports what *would* be applied without ever invoking the callback.
//!
//! # What this is not
//!
//! Replay here is ordinary WAL replay: records are applied one at a time, in log order, via an
//! opaque caller callback — there is no matrix of any kind in this module, no pending/base split,
//! and no threshold-triggered matrix-matrix accumulation step. See `crates/nodus-
//! store/src/lib.rs`'s module doc comment and `docs/V0-SCAFFOLD-STATUS.md` §18 for the same note
//! recorded elsewhere.

use crate::log::{replay, Log, ReplayResult, TornSegment};
use crate::record::{Record, RecordKind};
use crate::segment::list_segments;
use std::fmt;
use std::path::Path;

/// A coarse upper bound on total log size (summed across all segment files) that recovery
/// is willing to attempt to replay, expressed in bytes.
///
/// This is **not** a memory predictor — it does not account for how large the in-memory
/// representation of a decoded record or an applied operation ends up being, only for how
/// many bytes of log currently exist on disk. It exists so recovery has *some* real,
/// checkable gate before attempting to load an arbitrarily large log into memory (D-26:
/// "recovery runs with a memory check"), rather than none at all. A tighter, real memory
/// predictor is future work once there is a concrete operation encoding and applied-state
/// representation to measure against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryLimit(pub u64);

impl Default for MemoryLimit {
    fn default() -> Self {
        // 1 GiB is an arbitrary, generous default consistent with `LogConfig::default`'s
        // own "generous, arbitrary, callers override for tests/real deployments" stance.
        MemoryLimit(1024 * 1024 * 1024)
    }
}

/// Errors [`RecoveryPlan::from_empty`] (and therefore [`Recovery::from_empty`]) can return
/// before replay is even attempted.
#[derive(Debug)]
pub enum RecoveryPlanError {
    /// The log's total on-disk size exceeds the configured [`MemoryLimit`]; replay was
    /// refused rather than attempted.
    LogTooLarge {
        /// Total bytes across all segment files.
        total_bytes: u64,
        /// The configured limit that was exceeded.
        limit_bytes: u64,
    },
    /// Listing or reading the log's segment files failed at the OS level.
    Io(std::io::Error),
}

impl fmt::Display for RecoveryPlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RecoveryPlanError::LogTooLarge {
                total_bytes,
                limit_bytes,
            } => write!(
                f,
                "log is {total_bytes} bytes, exceeding the {limit_bytes}-byte recovery \
                 memory-check limit; refusing to replay"
            ),
            RecoveryPlanError::Io(err) => write!(f, "recovery I/O error: {err}"),
        }
    }
}

impl std::error::Error for RecoveryPlanError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            RecoveryPlanError::Io(err) => Some(err),
            RecoveryPlanError::LogTooLarge { .. } => None,
        }
    }
}

impl From<std::io::Error> for RecoveryPlanError {
    fn from(err: std::io::Error) -> Self {
        RecoveryPlanError::Io(err)
    }
}

/// Sums the on-disk byte size of every segment file in `dir`. Used as the coarse
/// pre-replay memory check ([`MemoryLimit`]).
fn total_log_bytes(dir: &Path) -> std::io::Result<u64> {
    let segments = list_segments(dir)?;
    let mut total = 0u64;
    for (_, path) in segments {
        total += std::fs::metadata(&path)?.len();
    }
    Ok(total)
}

/// The ordered sequence of committed transactions' [`Record`]s to replay, plus enough
/// context (a starting point, and whatever the underlying [`replay`] saw of a torn tail)
/// for a caller to report on the recovery it is about to attempt.
///
/// Only produces already-committed records: [`crate::log::replay`] (D-23) already handles
/// torn-tail truncation (a `Begin` with no matching `Commit`) and dangling/malformed
/// records; this type builds on that rather than reimplementing it.
#[derive(Debug)]
pub struct RecoveryPlan {
    records: Vec<Record>,
    torn_segment: Option<TornSegment>,
    last_txn_id: Option<u64>,
}

impl RecoveryPlan {
    /// Builds a recovery plan starting from **empty state** — i.e. "there is no
    /// checkpoint; the log is the entire history" — after checking the log's total
    /// on-disk size against `memory_limit`.
    ///
    /// See [`Self::from_checkpoint`] for the D-24-backed alternative, now that a real
    /// checkpoint loader exists.
    pub fn from_empty(log: &Log, memory_limit: MemoryLimit) -> Result<Self, RecoveryPlanError> {
        Self::plan_from(log, memory_limit, None)
    }

    /// Builds a recovery plan starting from a **real checkpoint's watermark** (D-24,
    /// `crate::checkpoint`), rather than from empty state: only the log's committed `Data`
    /// records whose `txn_id` is *greater than* `watermark_txn_id` are included, since
    /// everything at or below that watermark is already reflected in the checkpoint's own
    /// loaded state (per `crate::checkpoint::LoadedCheckpoint::watermark_txn_id`'s doc
    /// comment) — replaying it again on top would be redundant at best (and wrong for a
    /// non-idempotent apply).
    ///
    /// This is exactly the extension point the previous version of this doc comment
    /// sketched, now that D-24 has settled how a checkpoint records "log position as of
    /// this checkpoint" (a plain `txn_id` watermark in `MANIFEST` — see
    /// `crate::checkpoint`'s own module doc comment). This function does not itself load a
    /// checkpoint or apply anything on top of it — it only produces the filtered *plan*;
    /// the caller is responsible for actually restoring the checkpoint's state (e.g. via
    /// `crate::checkpoint::CheckpointStore::load`) before running this plan through
    /// [`Recovery::run`], exactly the same separation `from_empty`/[`Recovery::run`] already
    /// have (a `RecoveryPlan` is just an ordered record list; applying it to real state is
    /// the caller's `apply` callback's job).
    pub fn from_checkpoint(
        watermark_txn_id: u64,
        log: &Log,
        memory_limit: MemoryLimit,
    ) -> Result<Self, RecoveryPlanError> {
        Self::plan_from(log, memory_limit, Some(watermark_txn_id))
    }

    fn plan_from(
        log: &Log,
        memory_limit: MemoryLimit,
        watermark_txn_id: Option<u64>,
    ) -> Result<Self, RecoveryPlanError> {
        let total_bytes = total_log_bytes(log.dir())?;
        if total_bytes > memory_limit.0 {
            return Err(RecoveryPlanError::LogTooLarge {
                total_bytes,
                limit_bytes: memory_limit.0,
            });
        }

        let ReplayResult {
            records,
            torn_segment,
            ..
        } = replay(log.dir())?;

        // Framing is not applied as an operation. An empty starting state has no
        // watermark: transaction zero is a valid committed transaction too. Only
        // checkpoint recovery excludes IDs at or below its actual watermark.
        let last_txn_id = records.iter().map(|r| r.txn_id).max();
        let records: Vec<Record> = records
            .into_iter()
            .filter(|r| r.kind == RecordKind::Data && watermark_txn_id.is_none_or(|id| r.txn_id > id))
            .collect();

        Ok(RecoveryPlan {
            records,
            torn_segment,
            last_txn_id,
        })
    }

    /// The highest committed transaction ID found in the log (including transactions at or
    /// below a checkpoint watermark), or `None` for an empty log. A writer resuming after
    /// recovery must allocate IDs above `max(watermark, last_txn_id)`.
    pub fn last_txn_id(&self) -> Option<u64> {
        self.last_txn_id
    }

    /// The ordered `Data` records of every committed transaction, in on-disk (commit)
    /// order.
    pub fn records(&self) -> &[Record] {
        &self.records
    }

    /// Set if the underlying replay stopped early because a segment contained a torn
    /// record (see [`crate::log::ReplayResult::torn_segment`]). Recovery can still proceed
    /// with the transactions found before the torn point; this is exposed so a caller can
    /// report/log it.
    pub fn torn_segment(&self) -> Option<&TornSegment> {
        self.torn_segment.as_ref()
    }
}

/// Whether a [`Recovery`] actually invokes its apply callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryMode {
    /// Applies records for real via the caller's callback.
    ReadWrite,
    /// Never invokes the apply callback. Placeholder for the real distinction once a
    /// writer/apply-target exists: for now, "read-only" means "report what would be
    /// applied, in order, without touching anything" (see [`Recovery::run`]).
    ReadOnly,
}

/// The outcome of a [`Recovery::run`] call, parameterized by the apply callback's error
/// type `E`.
#[derive(Debug)]
pub enum RecoveryOutcome<E> {
    /// Every record in the plan was applied successfully (all first-try, or recovered on
    /// a first-failure retry).
    Complete {
        /// Number of records applied (equal to the plan's record count).
        applied: usize,
    },
    /// [`RecoveryMode::ReadOnly`]: the apply callback was never invoked. `would_apply`
    /// lists the records, in order, that a [`RecoveryMode::ReadWrite`] run would have
    /// applied.
    ReadOnlyReport {
        /// The records that would have been applied, in order.
        would_apply: Vec<Record>,
    },
    /// An apply-time failure after a durable commit that did not clear on retry. Per D-26
    /// (`05-persistence.md` §4): "the writer first retries the apply once ... only if the
    /// retry also fails does the database enter `NeedsReopen`". Modeled here at the level
    /// that's actually buildable without real writer/snapshot machinery: retry the same
    /// callback once, and report `NeedsReopen` rather than panicking or silently dropping
    /// the failure if it fails again.
    NeedsReopen {
        /// Number of records successfully applied before the failing one.
        applied: usize,
        /// Index (into the plan's record list) of the record that failed both the
        /// original attempt and the retry.
        failed_at: usize,
        /// The error from the retry attempt (the one that actually caused
        /// `NeedsReopen`; the first attempt's error is not retained separately — a
        /// deterministic apply callback is expected to fail the same way twice, and
        /// this keeps the outcome shape simple).
        error: E,
    },
}

/// Applies a [`RecoveryPlan`]'s records, either for real (`ReadWrite`) or as a
/// report-only dry run (`ReadOnly`), implementing D-26's apply-time failure policy.
pub struct Recovery {
    plan: RecoveryPlan,
    mode: RecoveryMode,
}

impl Recovery {
    /// Builds a [`Recovery`] for `plan` in the given `mode`.
    pub fn new(plan: RecoveryPlan, mode: RecoveryMode) -> Self {
        Recovery { plan, mode }
    }

    /// Convenience combining [`RecoveryPlan::from_empty`] with [`Recovery::new`].
    pub fn from_empty(
        log: &Log,
        memory_limit: MemoryLimit,
        mode: RecoveryMode,
    ) -> Result<Self, RecoveryPlanError> {
        let plan = RecoveryPlan::from_empty(log, memory_limit)?;
        Ok(Recovery::new(plan, mode))
    }

    /// The plan this recovery was built from.
    pub fn plan(&self) -> &RecoveryPlan {
        &self.plan
    }

    /// The mode this recovery was built in.
    pub fn mode(&self) -> RecoveryMode {
        self.mode
    }

    /// Runs recovery: applies `apply` to each record in the plan, in order.
    ///
    /// - In [`RecoveryMode::ReadOnly`], `apply` is **never called** — this returns
    ///   [`RecoveryOutcome::ReadOnlyReport`] immediately with the records that would have
    ///   been applied. This is a placeholder for the real read-only distinction once a
    ///   writer/apply-target exists (right now there is nothing for "read-only" to protect
    ///   against calling, since there is no real apply target yet); the meaningful,
    ///   testable guarantee today is exactly this: read-only recovery cannot invoke a
    ///   "write" because it invokes nothing at all.
    /// - In [`RecoveryMode::ReadWrite`], each record is applied via `apply`. On failure,
    ///   the same record is retried exactly once. If the retry succeeds, recovery
    ///   continues with the next record. If the retry also fails, recovery stops and
    ///   returns [`RecoveryOutcome::NeedsReopen`] — it does not panic, and it does not
    ///   silently skip the record and continue.
    pub fn run<E>(&self, mut apply: impl FnMut(&Record) -> Result<(), E>) -> RecoveryOutcome<E> {
        if self.mode == RecoveryMode::ReadOnly {
            return RecoveryOutcome::ReadOnlyReport {
                would_apply: self.plan.records.clone(),
            };
        }

        let records = &self.plan.records;
        for (index, record) in records.iter().enumerate() {
            if apply(record).is_ok() {
                continue;
            }
            // Retry once, per D-26's "retries the apply once ... only if the retry also
            // fails does the database enter NeedsReopen".
            match apply(record) {
                Ok(()) => continue,
                Err(error) => {
                    return RecoveryOutcome::NeedsReopen {
                        applied: index,
                        failed_at: index,
                        error,
                    };
                }
            }
        }

        RecoveryOutcome::Complete {
            applied: records.len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::LogConfig;
    use crate::test_util::temp_dir;
    use std::cell::RefCell;

    fn seeded_log(dir: &Path) {
        let mut log = Log::open(dir, LogConfig::default()).unwrap();
        log.append_transaction(1, &[b"a".to_vec(), b"b".to_vec()])
            .unwrap();
        log.append_transaction(2, &[b"c".to_vec()]).unwrap();
        log.append_transaction(3, &[b"d".to_vec(), b"e".to_vec()])
            .unwrap();
    }

    #[test]
    fn plan_from_empty_collects_data_records_in_commit_order() {
        let dir = temp_dir();
        seeded_log(&dir);
        let log = Log::open(&dir, LogConfig::default()).unwrap();

        let plan = RecoveryPlan::from_empty(&log, MemoryLimit::default()).unwrap();
        assert!(plan.torn_segment().is_none());
        let bodies: Vec<&[u8]> = plan.records().iter().map(|r| r.body.as_slice()).collect();
        assert_eq!(
            bodies,
            vec![
                b"a".as_slice(),
                b"b".as_slice(),
                b"c".as_slice(),
                b"d".as_slice(),
                b"e".as_slice()
            ]
        );
        assert!(plan.records().iter().all(|r| r.kind == RecordKind::Data));
    }

    #[test]
    fn transaction_zero_replays_from_empty_but_not_checkpoint_zero() {
        let dir = temp_dir();
        let mut log = Log::open(&dir, LogConfig { segment_size_threshold: 1 }).unwrap();
        // Interleave across segment boundaries and commit in ID order.
        for record in [
            Record::begin(0), Record::begin(10),
            Record::data(10, b"later".to_vec()), Record::data(0, b"zero".to_vec()),
            Record::commit(0), Record::commit(10),
        ] {
            log.append(&record).unwrap();
        }
        drop(log);
        let log = Log::open(&dir, LogConfig::default()).unwrap();
        let from_empty = RecoveryPlan::from_empty(&log, MemoryLimit::default()).unwrap();
        assert_eq!(from_empty.records(), &[
            Record::data(0, b"zero".to_vec()), Record::data(10, b"later".to_vec()),
        ]);
        let checkpoint = RecoveryPlan::from_checkpoint(0, &log, MemoryLimit::default()).unwrap();
        assert_eq!(checkpoint.records(), &[Record::data(10, b"later".to_vec())]);
        let applied: RefCell<Vec<u64>> = RefCell::new(Vec::new());
        let recovery = Recovery::from_empty(&log, MemoryLimit::default(), RecoveryMode::ReadWrite).unwrap();
        let outcome = recovery.run(|record| -> Result<(), ()> {
            applied.borrow_mut().push(record.txn_id);
            Ok(())
        });
        assert!(matches!(outcome, RecoveryOutcome::Complete { applied: 2 }));
        assert_eq!(*applied.borrow(), vec![0, 10]);
    }

    #[test]
    fn plan_from_empty_refuses_when_log_exceeds_memory_limit() {
        let dir = temp_dir();
        seeded_log(&dir);
        let log = Log::open(&dir, LogConfig::default()).unwrap();

        let actual_bytes = total_log_bytes(&dir).unwrap();
        assert!(actual_bytes > 0);

        let err = RecoveryPlan::from_empty(&log, MemoryLimit(actual_bytes - 1)).unwrap_err();
        match err {
            RecoveryPlanError::LogTooLarge {
                total_bytes,
                limit_bytes,
            } => {
                assert_eq!(total_bytes, actual_bytes);
                assert_eq!(limit_bytes, actual_bytes - 1);
            }
            other => panic!("expected LogTooLarge, got {other:?}"),
        }
    }

    #[test]
    fn plan_from_empty_succeeds_exactly_at_the_limit() {
        let dir = temp_dir();
        seeded_log(&dir);
        let log = Log::open(&dir, LogConfig::default()).unwrap();
        let actual_bytes = total_log_bytes(&dir).unwrap();

        // Exactly-at-limit must be allowed (the check is "exceeds", not "reaches").
        assert!(RecoveryPlan::from_empty(&log, MemoryLimit(actual_bytes)).is_ok());
    }

    #[test]
    fn recovery_read_write_applies_every_record_in_order_on_the_happy_path() {
        let dir = temp_dir();
        seeded_log(&dir);
        let log = Log::open(&dir, LogConfig::default()).unwrap();
        let recovery =
            Recovery::from_empty(&log, MemoryLimit::default(), RecoveryMode::ReadWrite).unwrap();

        let applied_bodies: RefCell<Vec<Vec<u8>>> = RefCell::new(Vec::new());
        let outcome = recovery.run(|record: &Record| -> Result<(), ()> {
            applied_bodies.borrow_mut().push(record.body.clone());
            Ok(())
        });

        match outcome {
            RecoveryOutcome::Complete { applied } => assert_eq!(applied, 5),
            other => panic!("expected Complete, got {other:?}"),
        }
        assert_eq!(
            *applied_bodies.borrow(),
            vec![
                b"a".to_vec(),
                b"b".to_vec(),
                b"c".to_vec(),
                b"d".to_vec(),
                b"e".to_vec()
            ]
        );
    }

    #[test]
    fn recovery_retries_once_and_succeeds_on_retry() {
        let dir = temp_dir();
        seeded_log(&dir);
        let log = Log::open(&dir, LogConfig::default()).unwrap();
        let recovery =
            Recovery::from_empty(&log, MemoryLimit::default(), RecoveryMode::ReadWrite).unwrap();

        // Fails deterministically on the record whose body is `c` (the 3rd record) on its
        // *first* attempt only, succeeds on retry (and on every other record). Matched by
        // content rather than a call-sequence counter, since a retry calls `apply` again
        // for the *same* record — a naive "Nth call" counter would misalign after a retry.
        let attempts_on_c: RefCell<u32> = RefCell::new(0);
        let applied_count: RefCell<usize> = RefCell::new(0);
        let outcome = recovery.run(|record: &Record| -> Result<(), String> {
            if record.body == b"c" {
                let mut attempts = attempts_on_c.borrow_mut();
                *attempts += 1;
                if *attempts == 1 {
                    return Err("transient failure".to_string());
                }
            }
            *applied_count.borrow_mut() += 1;
            Ok(())
        });

        match outcome {
            RecoveryOutcome::Complete { applied } => assert_eq!(applied, 5),
            other => panic!("expected Complete (retry-succeeds path), got {other:?}"),
        }
        // 5 records, one retried once: 6 calls to apply total, 5 of them "successful".
        assert_eq!(*applied_count.borrow(), 5);
        assert_eq!(*attempts_on_c.borrow(), 2);
    }

    #[test]
    fn recovery_needs_reopen_when_retry_also_fails() {
        let dir = temp_dir();
        seeded_log(&dir);
        let log = Log::open(&dir, LogConfig::default()).unwrap();
        let recovery =
            Recovery::from_empty(&log, MemoryLimit::default(), RecoveryMode::ReadWrite).unwrap();

        // Fails permanently starting at the 4th record (index 3).
        let mut seen = 0usize;
        let call_count: RefCell<u32> = RefCell::new(0);
        let outcome = recovery.run(|_record: &Record| -> Result<(), &'static str> {
            let index = seen;
            seen += 1;
            *call_count.borrow_mut() += 1;
            if index >= 3 {
                Err("permanent failure")
            } else {
                Ok(())
            }
        });

        match outcome {
            RecoveryOutcome::NeedsReopen {
                applied,
                failed_at,
                error,
            } => {
                assert_eq!(applied, 3);
                assert_eq!(failed_at, 3);
                assert_eq!(error, "permanent failure");
            }
            other => panic!("expected NeedsReopen, got {other:?}"),
        }
        // Records 0,1,2 applied once each (3 calls); record 3 attempted twice (original +
        // retry) before giving up; records after it are never attempted.
        assert_eq!(*call_count.borrow(), 5);
    }

    #[test]
    fn read_only_recovery_never_invokes_the_apply_callback() {
        let dir = temp_dir();
        seeded_log(&dir);
        let log = Log::open(&dir, LogConfig::default()).unwrap();
        let recovery =
            Recovery::from_empty(&log, MemoryLimit::default(), RecoveryMode::ReadOnly).unwrap();

        let invoked = RefCell::new(false);
        let outcome = recovery.run(|_record: &Record| -> Result<(), ()> {
            *invoked.borrow_mut() = true;
            Ok(())
        });

        assert!(
            !*invoked.borrow(),
            "read-only recovery must never invoke the apply callback"
        );
        match outcome {
            RecoveryOutcome::ReadOnlyReport { would_apply } => {
                let bodies: Vec<&[u8]> = would_apply.iter().map(|r| r.body.as_slice()).collect();
                assert_eq!(
                    bodies,
                    vec![
                        b"a".as_slice(),
                        b"b".as_slice(),
                        b"c".as_slice(),
                        b"d".as_slice(),
                        b"e".as_slice()
                    ]
                );
            }
            other => panic!("expected ReadOnlyReport, got {other:?}"),
        }
    }

    #[test]
    fn plan_from_checkpoint_only_includes_records_committed_after_the_watermark() {
        let dir = temp_dir();
        seeded_log(&dir); // txn 1: a,b ; txn 2: c ; txn 3: d,e
        let log = Log::open(&dir, LogConfig::default()).unwrap();

        // Watermark at txn 1: everything in txn 1 is "already in the checkpoint"; only txn
        // 2 and 3's records should remain.
        let plan = RecoveryPlan::from_checkpoint(1, &log, MemoryLimit::default()).unwrap();
        let bodies: Vec<&[u8]> = plan.records().iter().map(|r| r.body.as_slice()).collect();
        assert_eq!(bodies, vec![b"c".as_slice(), b"d".as_slice(), b"e".as_slice()]);
        assert!(plan.records().iter().all(|r| r.txn_id > 1));
    }

    #[test]
    fn plan_from_checkpoint_at_the_latest_committed_txn_replays_nothing() {
        let dir = temp_dir();
        seeded_log(&dir);
        let log = Log::open(&dir, LogConfig::default()).unwrap();

        let plan = RecoveryPlan::from_checkpoint(3, &log, MemoryLimit::default()).unwrap();
        assert!(plan.records().is_empty());
    }

    #[test]
    fn plan_from_checkpoint_watermark_zero_matches_from_empty_when_ids_start_above_zero() {
        let dir = temp_dir();
        seeded_log(&dir);
        let log = Log::open(&dir, LogConfig::default()).unwrap();

        let from_checkpoint = RecoveryPlan::from_checkpoint(0, &log, MemoryLimit::default()).unwrap();
        let from_empty = RecoveryPlan::from_empty(&log, MemoryLimit::default()).unwrap();
        let a: Vec<&[u8]> = from_checkpoint.records().iter().map(|r| r.body.as_slice()).collect();
        let b: Vec<&[u8]> = from_empty.records().iter().map(|r| r.body.as_slice()).collect();
        assert_eq!(a, b);
    }

    #[test]
    fn plan_from_empty_still_returns_committed_records_before_a_torn_segment() {
        use crate::segment::segment_file_name;

        let dir = temp_dir();
        {
            let mut log = Log::open(&dir, LogConfig::default()).unwrap();
            log.append_transaction(1, &[b"first".to_vec()]).unwrap();
            log.append_transaction(2, &[b"second".to_vec()]).unwrap();
        }
        // `Log::open` truncates a torn tail, so the log is opened first and damaged after (a
        // torn segment that appears while the handle is open, e.g. bit rot).
        let log = Log::open(&dir, LogConfig::default()).unwrap();
        let path = dir.join(segment_file_name(1));
        let mut bytes = std::fs::read(&path).unwrap();
        let corrupt_at = bytes.len() - 5;
        bytes[corrupt_at] ^= 0xFF;
        std::fs::write(&path, &bytes).unwrap();

        let plan = RecoveryPlan::from_empty(&log, MemoryLimit::default()).unwrap();
        assert!(plan.torn_segment().is_some());
        assert_eq!(plan.records().len(), 1);
        assert_eq!(plan.records()[0].body, b"first".to_vec());
    }
}
