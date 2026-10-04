//! Segment files: the log is split across sequentially-named files with rollover once the
//! current segment exceeds a configured size threshold (D-23, `05-persistence.md` §3).
//!
//! Naming is a simple zero-padded sequential scheme: `0000000001.log`,
//! `0000000002.log`, ... (10 digits is enough for 10 billion segments; a design-doc
//! ambiguity resolved by judgment call — the doc only says "a simple sequential naming
//! scheme (e.g. `0000000001.log`, ...) is fine", without pinning the width or extension).

use crate::record::{decode_one, DecodeOutcome, Record, TornReason};
use crate::log_io;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// Filename extension used for segment files.
pub const SEGMENT_EXTENSION: &str = "log";
/// Width of the zero-padded sequence number in a segment filename.
const SEQUENCE_WIDTH: usize = 10;

/// Returns the filename (not full path) for segment number `index` (1-based).
pub fn segment_file_name(index: u64) -> String {
    format!("{index:0width$}.{SEGMENT_EXTENSION}", width = SEQUENCE_WIDTH)
}

/// Parses a segment sequence number out of a filename, if it matches the naming scheme.
pub fn parse_segment_index(file_name: &str) -> Option<u64> {
    let stem = file_name.strip_suffix(&format!(".{SEGMENT_EXTENSION}"))?;
    if stem.len() != SEQUENCE_WIDTH || !stem.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    stem.parse().ok()
}

/// Lists existing segment files in `dir`, sorted by ascending sequence number.
///
/// Non-segment files (anything not matching the naming scheme) are ignored, so a log
/// directory can safely hold other files (e.g. this crate's callers may colocate checkpoint
/// data per `05-persistence.md` §1) without confusing segment discovery.
pub fn list_segments(dir: &Path) -> io::Result<Vec<(u64, PathBuf)>> {
    let mut segments = Vec::new();
    if !dir.exists() {
        return Ok(segments);
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some(index) = parse_segment_index(name) {
            segments.push((index, entry.path()));
        }
    }
    segments.sort_by_key(|(index, _)| *index);
    Ok(segments)
}

/// Opens (creating if necessary) the segment file for `index` in append mode.
///
/// The segment's directory entry (and, if `dir` itself was just created, `dir`'s entry in
/// its parent) is made durable before returning: without that, a power loss could drop a
/// segment whose records were individually fsynced. The directory is synced on every open,
/// not only on creation, so a segment created by a run that died before its own directory
/// fsync is still made durable by the next run.
pub fn open_segment_for_append(dir: &Path, index: u64) -> io::Result<File> {
    open_segment_with_path(dir, index).map(|(f, _)| f)
}

/// [`open_segment_for_append`], also returning the segment's path.
pub(crate) fn open_segment_with_path(dir: &Path, index: u64) -> io::Result<(File, PathBuf)> {
    let dir_existed = dir.exists();
    log_io::create_dir_all(dir)?;
    let path = dir.join(segment_file_name(index));
    let (file, _created) = log_io::open_append(&path)?;
    log_io::sync_dir(dir)?;
    if !dir_existed {
        if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
            log_io::sync_dir(parent)?;
        }
    }
    Ok((file, path))
}

/// The result of scanning a segment file's bytes for valid records.
#[derive(Debug)]
pub struct ScanResult {
    /// Records successfully decoded, in file order.
    pub records: Vec<Record>,
    /// Number of bytes from the start of the file that make up valid records (i.e. the
    /// offset of the torn point, or the whole file length if nothing was torn).
    pub valid_bytes: usize,
    /// Why scanning stopped: `None` if it reached end-of-file cleanly (every byte belongs
    /// to some valid record), `Some(reason)` if a torn/corrupt record was found.
    pub torn: Option<TornReason>,
    /// Byte offset just past the last valid `Commit` record (0 if there is none): the
    /// point a torn or uncommitted tail is truncated back to (D-23).
    pub last_commit_end: usize,
}

/// Scans a whole segment's bytes, decoding records until end-of-file or a torn record.
///
/// This never returns an error and never discards valid records preceding a torn one: it
/// always returns every record it could decode plus a description of why it stopped, which
/// is exactly the "stop at the first record that fails its CRC check or is truncated,
/// reporting how many valid records were found" behaviour D-23 asks for.
pub fn scan_bytes(bytes: &[u8]) -> ScanResult {
    let mut records = Vec::new();
    let mut offset = 0usize;
    let mut last_commit_end = 0usize;
    loop {
        if offset == bytes.len() {
            return ScanResult {
                records,
                valid_bytes: offset,
                torn: None,
                last_commit_end,
            };
        }
        match decode_one(&bytes[offset..]) {
            DecodeOutcome::Valid { record, consumed } => {
                offset += consumed;
                if record.kind == crate::record::RecordKind::Commit {
                    last_commit_end = offset;
                }
                records.push(record);
            }
            DecodeOutcome::Torn(reason) => {
                return ScanResult {
                    records,
                    valid_bytes: offset,
                    torn: Some(reason),
                    last_commit_end,
                };
            }
        }
    }
}

/// Reads and scans a segment file from disk.
pub fn scan_file(path: &Path) -> io::Result<ScanResult> {
    let mut file = File::open(path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(scan_bytes(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::temp_dir;

    #[test]
    fn segment_naming_round_trips() {
        assert_eq!(segment_file_name(1), "0000000001.log");
        assert_eq!(segment_file_name(42), "0000000042.log");
        assert_eq!(parse_segment_index("0000000001.log"), Some(1));
        assert_eq!(parse_segment_index("0000000042.log"), Some(42));
        assert_eq!(parse_segment_index("not-a-segment.txt"), None);
        assert_eq!(parse_segment_index("1.log"), None); // wrong width
    }

    #[test]
    fn list_segments_sorted_and_filtered() {
        let dir = temp_dir();
        fs::write(dir.join(segment_file_name(3)), b"").unwrap();
        fs::write(dir.join(segment_file_name(1)), b"").unwrap();
        fs::write(dir.join(segment_file_name(2)), b"").unwrap();
        fs::write(dir.join("MANIFEST"), b"").unwrap();
        let segments = list_segments(&dir).unwrap();
        let indices: Vec<u64> = segments.iter().map(|(i, _)| *i).collect();
        assert_eq!(indices, vec![1, 2, 3]);
    }

    #[test]
    fn list_segments_on_missing_dir_is_empty() {
        let dir = temp_dir().join("does-not-exist");
        assert!(list_segments(&dir).unwrap().is_empty());
    }

    #[test]
    fn scan_bytes_stops_at_truncated_tail() {
        let r1 = Record::begin(1).encode();
        let r2 = Record::commit(1).encode();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&r1);
        bytes.extend_from_slice(&r2);
        let torn_point = bytes.len();
        bytes.extend_from_slice(&[9, 9, 9]); // a lone, truncated length prefix's worth of junk

        let result = scan_bytes(&bytes);
        assert_eq!(result.records.len(), 2);
        assert_eq!(result.valid_bytes, torn_point);
        assert_eq!(result.torn, Some(TornReason::TruncatedLengthPrefix));
    }
}
