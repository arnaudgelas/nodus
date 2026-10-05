//! `nodus-store`: durability primitives for `nodus`.
//!
//! T-001's placeholder crate gets its first real content here: the D-23 append-only log
//! (`docs/design/05-persistence.md` §3). v0 itself only needs `save`/load` checkpoints (§2,
//! not built yet); this crate's log is the v1 write-ahead log, built now because it is
//! self-contained and does not depend on the checkpoint format landing first.
//!
//! # What this is not
//!
//! See `docs/V0-SCAFFOLD-STATUS.md` for the explicit record of this.
//!
//! # Module map
//!
//! - [`crc32c`]: from-scratch CRC32C (Castagnoli), used to checksum every record.
//! - [`record`]: the on-disk record format (length prefix, CRC, kind, payload) and its
//!   `Begin`/`Data`/`Commit` transaction framing.
//! - [`segment`]: segment file naming, discovery, and per-segment torn-write scanning.
//! - [`fsync`]: the durable-flush helper (`F_FULLFSYNC` on macOS, plain `fsync` elsewhere).
//! - [`log`]: [`log::Log`] (append, with rollover) and [`log::replay`] (torn-tail-safe,
//!   transaction-aware replay) tying the above together.
//! - [`recovery`]: D-26 recovery/replay — [`recovery::RecoveryPlan`] (the ordered
//!   committed-transaction records to replay, either from empty state or, now that D-24
//!   exists, [`recovery::RecoveryPlan::from_checkpoint`]) and [`recovery::Recovery`]
//!   (apply-time retry-then-`NeedsReopen` policy, a pre-replay memory check, and a read-only
//!   recovery mode).
//! - [`checkpoint`]: D-24 — the v0 checkpoint format (`docs/design/05-persistence.md` §1):
//!   [`checkpoint::CheckpointStore`] saves a full, point-in-time
//!   [`nodus_core::snapshot::Snapshot`] to disk (`MANIFEST` by atomic rename, versioned
//!   files, orphan GC on open) and loads it back.

pub mod checkpoint;
pub(crate) mod ckpt_io;
pub mod crc32c;
pub mod fsync;
pub mod log;
pub(crate) mod log_io;
pub mod record;
pub mod recovery;
pub mod segment;
pub mod tail;

#[cfg(test)]
mod log_crash_tests;
#[cfg(test)]
mod log_reset_tests;

pub use checkpoint::{CheckpointError, CheckpointStore, LoadedCheckpoint, FORMAT_VERSION};
pub use log::{Log, LogConfig, ReplayResult, TornSegment};
pub use record::{Record, RecordKind};
pub use recovery::{
    MemoryLimit, Recovery, RecoveryMode, RecoveryOutcome, RecoveryPlan, RecoveryPlanError,
};

/// Placeholder public item kept from the original T-001 scaffold so the crate's very first
/// public symbol doesn't disappear out from under any doc/build tooling that already
/// referenced it; real functionality lives in the modules above.
pub fn placeholder() {}

/// Shared test-only helpers used across this crate's unit tests.
#[cfg(test)]
pub(crate) mod test_util {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// Creates and returns a fresh, process- and call-unique temporary directory.
    ///
    /// This crate takes no dev-dependency on a `tempfile`-style crate (consistent with its
    /// zero-new-dependency approach to D-23 overall — see the `crc32c` module docs); a
    /// counter plus the process id is enough uniqueness for tests run with
    /// `--test-threads=1` as this workspace's verification command does, and is still
    /// collision-free under higher parallelism since each call gets its own counter value.
    pub fn temp_dir() -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "nodus-store-test-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            n
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }
}
