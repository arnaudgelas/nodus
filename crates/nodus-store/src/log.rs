//! The append-only log itself (D-23): ties [`crate::segment`] files and [`crate::record`]
//! encoding together into `append` (with fsync and rollover) and `replay` (torn-tail-safe,
//! transaction-aware) operations.
//!
//! No matrix of any kind is touched by this crate.

use crate::log_io;
use crate::record::{Record, RecordKind};
use crate::segment::{list_segments, open_segment_with_path, scan_file, ScanResult};
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

/// Configuration for a [`Log`].
#[derive(Debug, Clone, Copy)]
pub struct LogConfig {
    /// Once the current segment's size reaches or exceeds this many bytes, the *next*
    /// append starts a new segment file instead of growing the current one. A record is
    /// never split across two segments.
    pub segment_size_threshold: u64,
}

impl Default for LogConfig {
    fn default() -> Self {
        // 64 MiB is an arbitrary, generous default (D-23's own bound is expressed relative
        // to checkpoint size, which this crate does not know about — that enforcement is a
        // caller/integration concern per `05-persistence.md` §3's "log ≤ 10% of checkpoint
        // size ... forces a checkpoint"). Tests use much smaller thresholds to exercise
        // rollover without writing 64 MiB of fixtures.
        LogConfig {
            segment_size_threshold: 64 * 1024 * 1024,
        }
    }
}

/// A handle to an open, appendable log directory.
pub struct Log {
    dir: PathBuf,
    config: LogConfig,
    current_index: u64,
    current_file: File,
    current_path: PathBuf,
    current_size: u64,
    /// Set by the first I/O error of an append. After a failed write or fsync the on-disk
    /// state of the tail is unknown (a partial record may be there, and a later append
    /// would land behind it where replay never looks), so the handle refuses further
    /// appends; reopening truncates the tail back to the last commit.
    poisoned: bool,
}

impl Log {
    /// Opens (creating if necessary) the log in `dir`, resuming at the last existing
    /// segment (or starting segment `1` if the directory is empty/new).
    ///
    /// **Torn-tail truncation (D-23).** The last segment is scanned and cut back to the end
    /// of its last `Commit` record, then fsynced: a torn record, or a transaction that
    /// never committed, is removed from disk so that new appends follow a clean tail. (A
    /// handle that only replayed and then appended would put the new records behind the
    /// torn bytes, where replay stops, and lose them.) The truncation is idempotent, so a
    /// crash during it is repaired by the next `open`. Earlier segments are never modified;
    /// if one of them is itself torn, `open` fails with `InvalidData` instead of appending
    /// behind a corruption it cannot repair.
    pub fn open(dir: impl AsRef<Path>, config: LogConfig) -> io::Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        let existing = list_segments(&dir)?;
        if let Some((_, earlier)) = existing.split_last() {
            for (index, path) in earlier {
                if scan_file(path)?.torn.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("log segment {index} is corrupt but is not the last segment"),
                    ));
                }
            }
        }
        let current_index = existing.last().map(|(index, _)| *index).unwrap_or(1);
        let (current_file, current_path) = open_segment_with_path(&dir, current_index)?;
        let len = current_file.metadata()?.len();
        let scan = scan_file(&current_path)?;
        let keep = scan.last_commit_end as u64;
        if keep < len {
            log_io::truncate(&current_path, keep)?;
            log_io::fsync_path(&current_path)?;
        }
        Ok(Log {
            dir,
            config,
            current_index,
            current_file,
            current_path,
            current_size: keep.min(len),
            poisoned: false,
        })
    }

    /// The segment index currently being appended to.
    pub fn current_segment_index(&self) -> u64 {
        self.current_index
    }

    /// The directory this log's segments live in — used by [`crate::recovery`] to locate
    /// the segments to replay and to size-check them before replay.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Appends `record` to the log: encode, write, durably flush ([`durable_flush`] —
    /// `F_FULLFSYNC` on macOS, plain `fsync` elsewhere), rolling over to a new segment
    /// first if the current one has already reached the configured size threshold.
    ///
    /// A record is never split across two segment files: rollover is checked *before*
    /// writing, based on the current segment's size so far, not the size it would become.
    ///
    /// On any I/O error the handle is poisoned (see [`Log::open`]) and every later append
    /// fails until the log is reopened.
    pub fn append(&mut self, record: &Record) -> io::Result<()> {
        self.append_bytes(&record.encode())
    }

    /// Convenience for appending a whole transaction (`Begin`, then one `Data` record per
    /// entry in `payloads`, then `Commit`) as a unit, each individually flushed.
    pub fn append_transaction(&mut self, txn_id: u64, payloads: &[Vec<u8>]) -> io::Result<()> {
        self.append(&Record::begin(txn_id))?;
        for payload in payloads {
            self.append(&Record::data(txn_id, payload.clone()))?;
        }
        self.append(&Record::commit(txn_id))?;
        Ok(())
    }

    /// Group commit (D-23: "`fsync` per commit **or group commit**"): appends every
    /// transaction in `txns` (each `Begin`, its `Data` records, `Commit`) with **one**
    /// write and **one** fsync, never splitting the group across segments. Returns once the
    /// whole group is durable. A crash mid-group can leave any prefix of the group's
    /// records on disk; replay exposes only the transactions whose `Commit` survived, so the
    /// visible transactions are always a prefix of `txns`, and none is visible unless it is
    /// whole.
    pub fn append_group(&mut self, txns: &[(u64, Vec<Vec<u8>>)]) -> io::Result<()> {
        let mut buf = Vec::new();
        for (txn_id, payloads) in txns {
            buf.extend_from_slice(&Record::begin(*txn_id).encode());
            for payload in payloads {
                buf.extend_from_slice(&Record::data(*txn_id, payload.clone()).encode());
            }
            buf.extend_from_slice(&Record::commit(*txn_id).encode());
        }
        self.append_bytes(&buf)
    }

    fn append_bytes(&mut self, encoded: &[u8]) -> io::Result<()> {
        if self.poisoned {
            return Err(io::Error::other(
                "log handle poisoned by an earlier I/O error; reopen the log",
            ));
        }
        let result = self.append_bytes_inner(encoded);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn append_bytes_inner(&mut self, encoded: &[u8]) -> io::Result<()> {
        if self.current_size >= self.config.segment_size_threshold {
            self.roll()?;
        }
        log_io::append(&mut self.current_file, &self.current_path, encoded)?;
        log_io::fsync(&self.current_file, &self.current_path)?;
        self.current_size += encoded.len() as u64;
        Ok(())
    }

    fn roll(&mut self) -> io::Result<()> {
        // Nothing on `self` changes until the new segment exists and is durable in its
        // directory, so a failed roll leaves a consistent (poisoned) handle.
        let next = self.current_index + 1;
        let (file, path) = open_segment_with_path(&self.dir, next)?;
        self.current_index = next;
        self.current_file = file;
        self.current_path = path;
        self.current_size = 0;
        Ok(())
    }
}

/// What a torn segment looked like during [`replay`].
#[derive(Debug, Clone)]
pub struct TornSegment {
    /// The segment file that contained the torn/corrupt record.
    pub path: PathBuf,
    /// Why the scan stopped there.
    pub reason: crate::record::TornReason,
    /// How many valid (checksum-passing, well-formed) records preceded the torn point in
    /// that segment.
    pub valid_records_in_segment: usize,
}

/// The result of replaying an entire log directory.
#[derive(Debug)]
pub struct ReplayResult {
    /// Every record from every fully-committed transaction, across all segments, in
    /// on-disk order. Records belonging to a transaction with no matching `Commit` (an
    /// in-flight write at crash time) are **not** included, per D-23's "a torn tail is
    /// truncated to the last valid `Commit`".
    pub records: Vec<Record>,
    /// Total number of raw, individually-valid records found across all segments before
    /// any transaction-completeness filtering (i.e. what a per-segment scan reported,
    /// summed) — useful for diagnostics/tests distinguishing "torn mid-record" from "torn
    /// mid-transaction".
    pub raw_valid_record_count: usize,
    /// Set if scanning stopped early because a segment contained a torn/corrupt record.
    /// Segments after a torn one are not scanned (a torn record should only ever occur in
    /// the last-written segment; anything after it existing at all would itself be
    /// unexpected, so replay stops rather than silently skipping ahead).
    pub torn_segment: Option<TornSegment>,
}

/// Replays every segment in `dir` in order, decoding records and truncating any trailing
/// incomplete transaction — this is what makes replay safe to run against a log that was
/// mid-write when the process crashed.
///
/// Per-segment torn-write detection is [`crate::segment::scan_file`]; this function adds
/// the transaction-framing layer on top: even a segment that scans as 100% valid bytes can
/// still end with a `Begin` (and maybe some `Data`) that never got its `Commit` durably
/// written, and those records are dropped here, not handed to the caller.
pub fn replay(dir: &Path) -> io::Result<ReplayResult> {
    let segments = list_segments(dir)?;
    let mut raw_records = Vec::new();
    let mut raw_valid_record_count = 0;
    let mut torn_segment = None;

    for (_, path) in &segments {
        let ScanResult {
            records,
            torn,
            ..
        } = scan_file(path)?;
        let in_segment = records.len();
        raw_valid_record_count += in_segment;
        raw_records.extend(records);
        if let Some(reason) = torn {
            torn_segment = Some(TornSegment {
                path: path.clone(),
                reason,
                valid_records_in_segment: in_segment,
            });
            break;
        }
    }

    let records = truncate_to_last_commit(raw_records);

    Ok(ReplayResult {
        records,
        raw_valid_record_count,
        torn_segment,
    })
}

/// Drops any records belonging to a transaction that never reached a `Commit` record.
///
/// Transactions may interleave in principle (the format has no rule against it), so this
/// tracks each open transaction's buffered records by `txn_id` independently and only
/// moves a transaction's records into the committed output once its `Commit` is seen.
/// `Data`/`Commit` records with no matching open `Begin` are dropped as malformed rather
/// than guessed at — `05-persistence.md` §3 already guarantees "constraints are validated
/// before logging", so a well-behaved writer never produces one; seeing one only happens
/// via a torn `Begin` that still coincidentally passed its own CRC, which
/// [`crate::segment::scan_bytes`] would in practice have already caught upstream.
fn truncate_to_last_commit(records: Vec<Record>) -> Vec<Record> {
    let mut open: HashMap<u64, Vec<Record>> = HashMap::new();
    let mut committed: Vec<Record> = Vec::new();

    for record in records {
        match record.kind {
            RecordKind::Begin => {
                open.insert(record.txn_id, vec![record]);
            }
            RecordKind::Data => {
                if let Some(buf) = open.get_mut(&record.txn_id) {
                    buf.push(record);
                }
            }
            RecordKind::Commit => {
                if let Some(mut buf) = open.remove(&record.txn_id) {
                    buf.push(record);
                    committed.extend(buf);
                }
            }
        }
    }

    committed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::segment::segment_file_name;
    use crate::test_util::temp_dir;

    #[test]
    fn append_and_replay_round_trip() {
        let dir = temp_dir();
        {
            let mut log = Log::open(&dir, LogConfig::default()).unwrap();
            log.append_transaction(1, &[b"a".to_vec(), b"b".to_vec()])
                .unwrap();
            log.append_transaction(2, &[b"c".to_vec()]).unwrap();
        }

        let result = replay(&dir).unwrap();
        assert!(result.torn_segment.is_none());
        assert_eq!(result.records.len(), 7); // begin+2data+commit, begin+1data+commit
        let bodies: Vec<&[u8]> = result
            .records
            .iter()
            .filter(|r| r.kind == RecordKind::Data)
            .map(|r| r.body.as_slice())
            .collect();
        assert_eq!(bodies, vec![b"a".as_slice(), b"b".as_slice(), b"c".as_slice()]);
    }

    #[test]
    fn reopen_resumes_last_segment() {
        let dir = temp_dir();
        {
            let mut log = Log::open(&dir, LogConfig::default()).unwrap();
            log.append_transaction(1, &[b"a".to_vec()]).unwrap();
        }
        {
            let mut log = Log::open(&dir, LogConfig::default()).unwrap();
            assert_eq!(log.current_segment_index(), 1);
            log.append_transaction(2, &[b"b".to_vec()]).unwrap();
        }
        let result = replay(&dir).unwrap();
        assert_eq!(result.records.len(), 6);
    }

    #[test]
    fn rollover_creates_new_segment_at_threshold() {
        let dir = temp_dir();
        // Small threshold: each record here is well under it individually, but several
        // together exceed it, forcing at least one rollover.
        let config = LogConfig {
            segment_size_threshold: 40,
        };
        let mut log = Log::open(&dir, config).unwrap();
        for txn in 0..10u64 {
            log.append_transaction(txn, &[vec![b'x'; 8]]).unwrap();
        }
        let segments = list_segments(&dir).unwrap();
        assert!(
            segments.len() > 1,
            "expected rollover to produce multiple segments, got {segments:?}"
        );
        assert_eq!(segments[0].1.file_name().unwrap(), segment_file_name(1).as_str());

        // And nothing was lost or duplicated across the rollover.
        let result = replay(&dir).unwrap();
        assert_eq!(result.records.len(), 10 * 3); // begin+data+commit per txn
        assert!(result.torn_segment.is_none());
    }

    #[test]
    fn replay_truncates_dangling_begin_with_no_commit() {
        let dir = temp_dir();
        {
            let mut log = Log::open(&dir, LogConfig::default()).unwrap();
            log.append_transaction(1, &[b"committed".to_vec()])
                .unwrap();
            // Simulate a crash mid-transaction: Begin + Data written and fsync'd, but the
            // process dies before the Commit record is appended.
            log.append(&Record::begin(2)).unwrap();
            log.append(&Record::data(2, b"never-committed".to_vec()))
                .unwrap();
        }

        let result = replay(&dir).unwrap();
        assert!(result.torn_segment.is_none(), "records were individually valid");
        // Only txn 1's begin+data+commit should survive; txn 2's begin+data are dropped.
        assert_eq!(result.records.len(), 3);
        assert!(result
            .records
            .iter()
            .all(|r| r.txn_id == 1));
    }

    #[test]
    fn replay_stops_at_torn_record_and_still_returns_prior_valid_transactions() {
        let dir = temp_dir();
        {
            let mut log = Log::open(&dir, LogConfig::default()).unwrap();
            log.append_transaction(1, &[b"first".to_vec()]).unwrap();
            log.append_transaction(2, &[b"second".to_vec()]).unwrap();
        }

        // Corrupt a byte inside the second transaction's data record's payload, simulating
        // a torn sector write that flipped a bit without being an outright truncation.
        let path = dir.join(segment_file_name(1));
        let mut bytes = std::fs::read(&path).unwrap();
        let corrupt_at = bytes.len() - 5;
        bytes[corrupt_at] ^= 0xFF;
        std::fs::write(&path, &bytes).unwrap();

        let result = replay(&dir).unwrap();
        assert!(result.torn_segment.is_some());
        let torn = result.torn_segment.unwrap();
        assert_eq!(
            torn.reason,
            crate::record::TornReason::ChecksumMismatch
        );
        // The first transaction, written entirely before the corruption, must still come
        // back intact -- corruption must not discard everything.
        assert_eq!(result.records.len(), 3);
        assert_eq!(result.records[0].txn_id, 1);
    }

    #[test]
    fn replay_on_truncated_file_returns_only_the_valid_prefix() {
        let dir = temp_dir();
        {
            let mut log = Log::open(&dir, LogConfig::default()).unwrap();
            log.append_transaction(1, &[b"first".to_vec()]).unwrap();
            log.append_transaction(2, &[b"second".to_vec()]).unwrap();
        }

        let path = dir.join(segment_file_name(1));
        let bytes = std::fs::read(&path).unwrap();
        // Truncate mid-way through the second transaction's records (but not mid-way
        // through the first), simulating a crash that cut a write short.
        let truncated_len = bytes.len() - 3;
        std::fs::write(&path, &bytes[..truncated_len]).unwrap();

        let result = replay(&dir).unwrap();
        assert!(result.torn_segment.is_some());
        assert_eq!(result.records.len(), 3);
        assert_eq!(result.records[0].txn_id, 1);
    }

    // ---- property-style test: many records across multiple segments, fixed-seed LCG ----

    /// Same tiny deterministic LCG as `nodus-core`'s tests (`id.rs`/`relation.rs`/
    /// `columns.rs`/`traversal.rs`/`hyper_relation.rs`): Numerical-Recipes constants, no
    /// external randomness crate, fully reproducible.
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

    #[test]
    fn property_many_records_across_segments_replay_in_order() {
        let dir = temp_dir();
        let config = LogConfig {
            segment_size_threshold: 512,
        };
        let mut rng = Lcg(0x5EED_57DA_0000_0001u64);

        // Ground truth: every payload we ever wrote, in commit order.
        let mut expected: Vec<Vec<u8>> = Vec::new();

        {
            let mut log = Log::open(&dir, config).unwrap();
            for txn in 0..200u64 {
                let payload_count = 1 + rng.next_below(3);
                let mut payloads = Vec::new();
                for _ in 0..payload_count {
                    let len = rng.next_below(24);
                    let payload: Vec<u8> = (0..len).map(|_| rng.next_below(256) as u8).collect();
                    payloads.push(payload);
                }
                log.append_transaction(txn, &payloads).unwrap();
                expected.extend(payloads);
            }
        }

        let segments = list_segments(&dir).unwrap();
        assert!(
            segments.len() > 1,
            "property test should exercise rollover, got {} segment(s)",
            segments.len()
        );

        let result = replay(&dir).unwrap();
        assert!(result.torn_segment.is_none());
        let actual: Vec<Vec<u8>> = result
            .records
            .iter()
            .filter(|r| r.kind == RecordKind::Data)
            .map(|r| r.body.clone())
            .collect();
        assert_eq!(actual, expected);
    }
}
