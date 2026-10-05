//! The durable tail manifest (`TAIL`): a lower bound on the last segment index, so that
//! deleting a suffix of final segments is detected (`05-persistence.md` §3a).
//!
//! Segment files carry no header, so the segment format is unchanged and old logs stay
//! readable. Instead a small side file records how far the log has *provably* rolled:
//!
//! ```text
//! "NDLT" | version u32 LE | tail_index u64 LE | has_sealed u8 | sealed_commit u64 LE | crc32c u32 LE
//! ```
//!
//! * `tail_index`: the highest segment index that was durably created before any record was
//!   appended to it. Recovery requires a segment with at least that index.
//! * `sealed_commit`: the last committed transaction ID in segments below `tail_index`
//!   (all fsynced when the manifest was written). Recovery requires the log to still reach it.
//!
//! **Fsync discipline** (`Log::roll`): create the new segment and fsync the directory; then
//! write `TAIL.tmp`, fsync it, rename over `TAIL`, fsync the directory; only then append to
//! the new segment. So the manifest never claims a segment that was not durable, and never
//! lags a segment that holds data except in the crashed-in-between case, which `open`
//! repairs. A log without `TAIL` (legacy, or never rolled) is accepted as before. `reset`
//! removes `TAIL` (durably) before removing segments.
//!
//! A torn *record* is unaffected: the manifest says nothing about bytes inside a segment.

use crate::crc32c::crc32c;
use crate::log_io;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// File name of the manifest inside the log directory.
pub const TAIL_FILE: &str = "TAIL";
const TAIL_TMP: &str = "TAIL.tmp";
const MAGIC: &[u8; 4] = b"NDLT";
/// Current manifest format version. A larger version is rejected (it may promise more than
/// this reader can verify).
pub const TAIL_VERSION: u32 = 1;
const LEN: usize = 4 + 4 + 8 + 1 + 8 + 4;

/// Decoded manifest contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tail {
    /// Lowest acceptable last-segment index.
    pub tail_index: u64,
    /// Last committed transaction ID in segments below `tail_index`, if any.
    pub sealed_commit: Option<u64>,
}

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

impl Tail {
    /// Serializes to the versioned, CRC-protected wire form.
    pub fn encode(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(LEN);
        b.extend_from_slice(MAGIC);
        b.extend_from_slice(&TAIL_VERSION.to_le_bytes());
        b.extend_from_slice(&self.tail_index.to_le_bytes());
        b.push(self.sealed_commit.is_some() as u8);
        b.extend_from_slice(&self.sealed_commit.unwrap_or(0).to_le_bytes());
        let crc = crc32c(&b);
        b.extend_from_slice(&crc.to_le_bytes());
        b
    }

    /// Parses and validates (magic, version, length, checksum) a manifest.
    pub fn decode(b: &[u8]) -> io::Result<Tail> {
        if b.len() < 8 || &b[..4] != MAGIC {
            return Err(bad("log tail manifest is corrupt (bad magic)"));
        }
        let version = u32::from_le_bytes(b[4..8].try_into().unwrap());
        if version > TAIL_VERSION {
            return Err(bad(format!(
                "log tail manifest version {version} is newer than supported version {TAIL_VERSION}"
            )));
        }
        if b.len() != LEN {
            return Err(bad("log tail manifest is corrupt (bad length)"));
        }
        let crc = u32::from_le_bytes(b[LEN - 4..].try_into().unwrap());
        if crc != crc32c(&b[..LEN - 4]) {
            return Err(bad("log tail manifest is corrupt (checksum mismatch)"));
        }
        let tail_index = u64::from_le_bytes(b[8..16].try_into().unwrap());
        let sealed = u64::from_le_bytes(b[17..25].try_into().unwrap());
        let sealed_commit = match b[16] {
            0 => None,
            1 => Some(sealed),
            _ => return Err(bad("log tail manifest is corrupt (bad flag)")),
        };
        if tail_index == 0 {
            return Err(bad("log tail manifest is corrupt (tail index 0)"));
        }
        Ok(Tail { tail_index, sealed_commit })
    }
}

fn path(dir: &Path) -> PathBuf {
    dir.join(TAIL_FILE)
}

/// Reads the manifest, `Ok(None)` if absent.
pub fn read(dir: &Path) -> io::Result<Option<Tail>> {
    match fs::read(path(dir)) {
        Ok(b) => Tail::decode(&b).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Durably publishes `tail` (tmp write + fsync + rename + directory fsync).
pub fn write(dir: &Path, tail: Tail) -> io::Result<()> {
    let tmp = dir.join(TAIL_TMP);
    let mut f = log_io::create_truncate(&tmp)?;
    log_io::append(&mut f, &tmp, &tail.encode())?;
    log_io::fsync(&f, &tmp)?;
    drop(f);
    log_io::rename(&tmp, &path(dir))?;
    log_io::sync_dir(dir)
}

/// Durably removes the manifest if present (used by `reset`, before segments go away).
pub fn remove(dir: &Path) -> io::Result<()> {
    if path(dir).exists() {
        log_io::remove_file(&path(dir))?;
        log_io::sync_dir(dir)?;
    }
    Ok(())
}

/// Rejects a log whose last present segment is below the manifest's tail.
pub fn check_present(tail: Option<Tail>, last_present: u64) -> io::Result<()> {
    if let Some(t) = tail {
        if last_present < t.tail_index {
            return Err(bad(format!(
                "log tail truncated: manifest records segment {} but the last segment present is {}; final log segment(s) were deleted",
                t.tail_index, last_present
            )));
        }
    }
    Ok(())
}

/// Rejects a log whose committed history no longer reaches the manifest's sealed commit.
pub fn check_sealed(tail: Option<Tail>, last_commit: Option<u64>) -> io::Result<()> {
    if let Some(Tail { sealed_commit: Some(s), .. }) = tail {
        if last_commit.is_none_or(|c| c < s) {
            return Err(bad(format!(
                "log tail truncated: committed transaction {s} recorded in the manifest is missing from the log"
            )));
        }
    }
    Ok(())
}
