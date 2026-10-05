//! The append-only log itself (D-23): ties [`crate::segment`] files and [`crate::record`]
//! encoding together into `append` (with fsync and rollover) and `replay` (torn-tail-safe,
//! transaction-aware) operations.
//!
//! No matrix of any kind is touched by this crate.

use crate::log_io;
use crate::record::{Record, RecordKind};
use crate::segment::{list_segments, open_segment_with_path, scan_file, ScanResult};
use crate::tail::{self, Tail};
use std::collections::{HashMap, HashSet};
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
    transactions: TransactionState,
    /// Bytes of committed log across every segment (earlier segments plus the kept prefix
    /// of the current one), maintained incrementally so a caller can enforce a log bound
    /// without a directory scan per commit.
    total_bytes: u64,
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
        validate_segment_sequence(&existing)?;
        let manifest = tail::read(&dir)?;
        tail::check_present(manifest, existing.last().map_or(0, |(i, _)| *i))?;
        // Validate one segment at a time; opening must not materialize the entire log.
        let mut transactions = TransactionState::default();
        if let Some((_, earlier)) = existing.split_last() {
            for (index, path) in earlier {
                let scan = scan_file(path)?;
                for record in &scan.records {
                    transactions.accept(record)?;
                }
                if scan.torn.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("log segment {index} is corrupt but is not the last segment"),
                    ));
                }
            }
        }
        tail::check_sealed(manifest, transactions.last_commit)?;
        let sealed_commit = transactions.last_commit;
        let mut earlier_bytes = 0u64;
        if let Some((_, earlier)) = existing.split_last() {
            for (_, path) in earlier {
                earlier_bytes += std::fs::metadata(path)?.len();
            }
        }
        let current_index = existing.last().map(|(index, _)| *index).unwrap_or(1);
        let (current_file, current_path) = open_segment_with_path(&dir, current_index)?;
        let len = current_file.metadata()?.len();
        let scan = scan_file(&current_path)?;
        let keep = scan.last_commit_end as u64;
        // Reject logical corruption before repairing the tail. EOF may still leave an
        // incomplete transaction, as with an interrupted append.
        let mut validated = transactions.clone();
        for record in &scan.records {
            validated.accept(record)?;
        }
        if keep < len {
            log_io::truncate(&current_path, keep)?;
            log_io::fsync_path(&current_path)?;
        }
        // The manifest lags if a previous run died between creating a segment and
        // publishing it (or the log predates the manifest): catch it up.
        if current_index >= 2 && manifest.is_none_or(|m| m.tail_index < current_index) {
            tail::write(&dir, Tail { tail_index: current_index, sealed_commit })?;
        }
        let mut offset = 0u64;
        for record in &scan.records {
            offset += record.encode().len() as u64;
            if offset > keep {
                break;
            }
            transactions.accept(record)?;
        }
        Ok(Log {
            dir,
            config,
            current_index,
            current_file,
            current_path,
            current_size: keep.min(len),
            poisoned: false,
            transactions,
            total_bytes: earlier_bytes + keep.min(len),
        })
    }

    /// Bytes of log currently on disk across all segments (committed prefix only).
    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    /// `true` once an I/O error has poisoned this handle; every later append fails until
    /// the log is reopened.
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    /// Discards the whole log and restarts at segment 1 with fresh framing state.
    ///
    /// **Caller contract:** every committed transaction in this log must already be
    /// reflected in a durably published checkpoint whose watermark is at least the last
    /// committed transaction ID; transaction IDs appended afterwards must keep increasing
    /// past that watermark. Segments are removed newest first with a directory fsync after
    /// each removal, so a crash or power loss at any point leaves a valid prefix of the
    /// old sequence (whose records the watermark filters out on replay), never a gap.
    /// On any I/O error the handle is poisoned; reopening heals it.
    pub fn reset(&mut self) -> io::Result<()> {
        if self.poisoned {
            return Err(io::Error::other(
                "log handle poisoned by an earlier I/O error; reopen the log",
            ));
        }
        let result = self.reset_inner();
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn reset_inner(&mut self) -> io::Result<()> {
        // The manifest goes first: any later crash leaves a valid prefix of segments.
        tail::remove(&self.dir)?;
        let segments = list_segments(&self.dir)?;
        for (_, path) in segments.iter().rev() {
            log_io::remove_file(path)?;
            log_io::sync_dir(&self.dir)?;
        }
        let (file, path) = open_segment_with_path(&self.dir, 1)?;
        self.current_index = 1;
        self.current_file = file;
        self.current_path = path;
        self.current_size = 0;
        self.total_bytes = 0;
        self.transactions = TransactionState::default();
        Ok(())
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

    /// Appends `record` to the log: encode, write, durably flush ([`crate::fsync::durable_flush`] —
    /// `F_FULLFSYNC` on macOS, plain `fsync` elsewhere), rolling over to a new segment
    /// first if the current one has already reached the configured size threshold.
    ///
    /// A record is never split across two segment files: rollover is checked *before*
    /// writing, based on the current segment's size so far, not the size it would become.
    ///
    /// Begin IDs and Commit IDs must each strictly increase; gaps and interleaving are
    /// supported. The latest uncommitted Begin may restart after a crash. Data/Commit
    /// must reference an open Begin. Invalid framing returns
    /// `InvalidData` before writing and leaves the handle usable.
    /// On any I/O error the handle is poisoned (see [`Log::open`]) and every later append
    /// fails until the log is reopened.
    pub fn append(&mut self, record: &Record) -> io::Result<()> {
        let mut next = self.transactions.clone();
        next.accept(record)?;
        self.append_bytes(&record.encode())?;
        self.transactions = next;
        Ok(())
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
        let mut next = self.transactions.clone();
        let mut buf = Vec::new();
        for (txn_id, payloads) in txns {
            next.accept(&Record::begin(*txn_id))?;
            buf.extend_from_slice(&Record::begin(*txn_id).encode());
            for payload in payloads {
                buf.extend_from_slice(&Record::data(*txn_id, payload.clone()).encode());
            }
            next.accept(&Record::commit(*txn_id))?;
            buf.extend_from_slice(&Record::commit(*txn_id).encode());
        }
        self.append_bytes(&buf)?;
        self.transactions = next;
        Ok(())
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
        self.total_bytes += encoded.len() as u64;
        Ok(())
    }

    fn roll(&mut self) -> io::Result<()> {
        // Nothing on `self` changes until the new segment exists and is durable in its
        // directory, so a failed roll leaves a consistent (poisoned) handle.
        let next = self.current_index + 1;
        let (file, path) = open_segment_with_path(&self.dir, next)?;
        // Publish the new tail durably before any record lands in the new segment.
        tail::write(
            &self.dir,
            Tail { tail_index: next, sealed_commit: self.transactions.last_commit },
        )?;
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
    validate_segment_sequence(&segments)?;
    let manifest = tail::read(dir)?;
    tail::check_present(manifest, segments.last().map_or(0, |(i, _)| *i))?;
    let mut raw_records = Vec::new();
    let mut raw_valid_record_count = 0;
    let mut torn_segment = None;

    for (_, path) in &segments {
        let ScanResult { records, torn, .. } = scan_file(path)?;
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

    if torn_segment.is_none() {
        let last_commit = raw_records
            .iter()
            .filter(|r| r.kind == RecordKind::Commit)
            .map(|r| r.txn_id)
            .next_back();
        tail::check_sealed(manifest, last_commit)?;
    }
    let records = truncate_to_last_commit(raw_records)?;

    Ok(ReplayResult {
        records,
        raw_valid_record_count,
        torn_segment,
    })
}

/// Existing logs start at segment 1 and have no pruning protocol. Missing leading or
/// interior segments therefore indicate corruption; a missing final segment cannot be
/// detected without a separately durable manifest.
fn validate_segment_sequence(segments: &[(u64, PathBuf)]) -> io::Result<()> {
    for (offset, (index, _)) in segments.iter().enumerate() {
        if *index != offset as u64 + 1 {
            return Err(invalid_log("missing or out-of-order log segment"));
        }
    }
    Ok(())
}

fn invalid_log(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// IDs may have gaps and transactions may interleave, but both Begin and Commit IDs
/// must increase (except a restart of the latest uncommitted Begin). This also makes
/// the checkpoint transaction watermark safe.
/// A dangling transaction at EOF is allowed; malformed framing is not a torn write.
#[derive(Clone, Default)]
struct TransactionState {
    last_begin: Option<u64>,
    last_commit: Option<u64>,
    open: HashSet<u64>,
}

impl TransactionState {
    fn accept(&mut self, record: &Record) -> io::Result<()> {
        match record.kind {
            RecordKind::Begin => {
                let retry = self.last_begin == Some(record.txn_id)
                    && self.open.contains(&record.txn_id)
                    && self.last_commit.is_none_or(|id| record.txn_id > id);
                if self.last_begin.is_some_and(|id| record.txn_id <= id) && !retry {
                    return Err(invalid_log("transaction Begin IDs must increase unless retrying the latest uncommitted transaction"));
                }
                self.last_begin = Some(record.txn_id);
                self.open.insert(record.txn_id);
                Ok(())
            }
            RecordKind::Data => {
                if !self.open.contains(&record.txn_id) {
                    return Err(invalid_log("Data without an open transaction"));
                }
                Ok(())
            }
            RecordKind::Commit => {
                if self.last_commit.is_some_and(|id| record.txn_id <= id) {
                    return Err(invalid_log("transaction Commit IDs must strictly increase"));
                }
                if !self.open.remove(&record.txn_id) {
                    return Err(invalid_log("Commit without an open transaction"));
                }
                self.last_commit = Some(record.txn_id);
                Ok(())
            }
        }
    }
}

/// Returns only whole transactions; rejects duplicate/reordered IDs and invalid framing.
fn truncate_to_last_commit(records: Vec<Record>) -> io::Result<Vec<Record>> {
    let mut state = TransactionState::default();
    let mut committed = Vec::new();
    let mut open: HashMap<u64, Vec<Record>> = HashMap::new();
    for record in records {
        state.accept(&record)?;
        match record.kind {
            RecordKind::Begin => {
                open.insert(record.txn_id, vec![record]);
            }
            RecordKind::Data => {
                open.get_mut(&record.txn_id).unwrap().push(record);
            }
            RecordKind::Commit => {
                let mut buf = open.remove(&record.txn_id).unwrap();
                buf.push(record);
                committed.extend(buf);
            }
        }
    }
    Ok(committed)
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
        assert_eq!(
            bodies,
            vec![b"a".as_slice(), b"b".as_slice(), b"c".as_slice()]
        );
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
        assert_eq!(
            segments[0].1.file_name().unwrap(),
            segment_file_name(1).as_str()
        );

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
            log.append_transaction(1, &[b"committed".to_vec()]).unwrap();
            // Simulate a crash mid-transaction: Begin + Data written and fsync'd, but the
            // process dies before the Commit record is appended.
            log.append(&Record::begin(2)).unwrap();
            log.append(&Record::data(2, b"never-committed".to_vec()))
                .unwrap();
        }

        let result = replay(&dir).unwrap();
        assert!(
            result.torn_segment.is_none(),
            "records were individually valid"
        );
        // Only txn 1's begin+data+commit should survive; txn 2's begin+data are dropped.
        assert_eq!(result.records.len(), 3);
        assert!(result.records.iter().all(|r| r.txn_id == 1));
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
        assert_eq!(torn.reason, crate::record::TornReason::ChecksumMismatch);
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

    fn assert_corrupt_directory(dir: &Path) {
        let before: Vec<_> = list_segments(dir)
            .unwrap()
            .iter()
            .map(|(_, path)| std::fs::read(path).unwrap())
            .collect();
        assert_eq!(replay(dir).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            Log::open(dir, LogConfig::default()).err().unwrap().kind(),
            io::ErrorKind::InvalidData
        );
        let after: Vec<_> = list_segments(dir)
            .unwrap()
            .iter()
            .map(|(_, path)| std::fs::read(path).unwrap())
            .collect();
        assert_eq!(before, after, "open must not repair logical corruption");
    }

    #[test]
    fn duplicate_deleted_and_swapped_segments_are_rejected() {
        for mutation in 0..5 {
            let dir = temp_dir();
            let mut log = Log::open(
                &dir,
                LogConfig {
                    segment_size_threshold: 40,
                },
            )
            .unwrap();
            for id in 1..=3 {
                log.append_group(&[(id, vec![vec![id as u8]])]).unwrap();
            }
            drop(log);
            let segments = list_segments(&dir).unwrap();
            match mutation {
                0 => {
                    // Explicit byte copy keeps this corruption fixture portable under Miri.
                    std::fs::write(
                        dir.join(segment_file_name(4)),
                        std::fs::read(&segments[0].1).unwrap(),
                    )
                    .unwrap();
                }
                1 => {
                    std::fs::remove_file(&segments[1].1).unwrap();
                }
                2 => {
                    std::fs::remove_file(&segments[0].1).unwrap();
                }
                3 => {
                    let first = std::fs::read(&segments[0].1).unwrap();
                    let last = std::fs::read(&segments[2].1).unwrap();
                    std::fs::write(&segments[0].1, last).unwrap();
                    std::fs::write(&segments[2].1, first).unwrap();
                }
                _ => {
                    let mut bytes = std::fs::read(&segments[2].1).unwrap();
                    bytes.extend_from_within(..);
                    std::fs::write(&segments[2].1, bytes).unwrap();
                }
            }
            assert_corrupt_directory(&dir);
        }
    }

    #[test]
    fn malformed_framing_and_nonmonotonic_ids_are_rejected() {
        let cases = [
            vec![Record::begin(1), Record::commit(1), Record::begin(1)],
            vec![Record::begin(2), Record::commit(2), Record::begin(1)],
            vec![Record::data(1, vec![])],
            vec![Record::commit(1)],
            vec![
                Record::begin(1),
                Record::begin(2),
                Record::commit(2),
                Record::commit(1),
            ],
        ];
        for records in cases {
            let dir = temp_dir();
            let bytes: Vec<_> = records.iter().flat_map(Record::encode).collect();
            std::fs::write(dir.join(segment_file_name(1)), bytes).unwrap();
            assert_corrupt_directory(&dir);
        }
    }

    #[test]
    fn interleaved_transactions_and_id_gaps_remain_supported() {
        let dir = temp_dir();
        let mut log = Log::open(
            &dir,
            LogConfig {
                segment_size_threshold: 1,
            },
        )
        .unwrap();
        for record in [
            Record::begin(0),
            Record::begin(10),
            Record::data(10, vec![10]),
            Record::data(0, vec![0]),
            Record::commit(0),
            Record::commit(10),
        ] {
            log.append(&record).unwrap();
        }
        drop(log);
        assert_eq!(replay(&dir).unwrap().records.len(), 6);
        let mut log = Log::open(&dir, LogConfig::default()).unwrap();
        let before = std::fs::metadata(list_segments(&dir).unwrap().last().unwrap().1.clone())
            .unwrap()
            .len();
        assert_eq!(
            log.append_transaction(10, &[]).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            std::fs::metadata(list_segments(&dir).unwrap().last().unwrap().1.clone())
                .unwrap()
                .len(),
            before
        );
        assert_eq!(
            log.append_group(&[(20, vec![]), (20, vec![])])
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            replay(&dir).unwrap().records.len(),
            6,
            "invalid groups write no prefix"
        );
        log.append_group(&[(20, vec![]), (30, vec![])]).unwrap();
        assert_eq!(replay(&dir).unwrap().records.len(), 10);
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
