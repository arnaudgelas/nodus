//! D-24: the v0 checkpoint format (`docs/design/05-persistence.md` §1) -- a full,
//! point-in-time serialization of a [`nodus_core::snapshot::Snapshot`], and the extension
//! point [`crate::recovery::RecoveryPlan::from_checkpoint`] was left waiting for.
//!
//! A checkpoint here is a **full, point-in-time serialization** written from scratch on every
//! [`CheckpointStore::save`] call -- there is no pending/base split, no threshold, and no matrix-
//! matrix fold of any kind. `grep -i "delta\|Δ\|fold\|threshold"` over this module's actual code
//! (as opposed to this doc comment) returns nothing. D-24's own "incremental by construction"
//! bullet (reusing an unchanged matrix/column chunk from the previous checkpoint rather than
//! rewriting it) is explicitly **not** implemented here -- every `save` call rewrites everything,
//! exactly as the design doc itself says is acceptable ("under uniform random writes every object
//! is dirty and a checkpoint is a full rewrite -- the plan says so"). This is an honest,
//! documented simplification (see `docs/V0-SCAFFOLD-STATUS.md`), not a stand-in for the fold
//! mechanism -- the two are unrelated in shape and purpose (durable full serialization vs.
//! incremental read/write concurrency).
//!
//! # Directory layout
//!
//! ```text
//! <db>/
//!   MANIFEST              <- written last, by atomic rename; names the current checkpoint
//!   snap/
//!     <N>/
//!       catalog           <- names + kinds of every relation/hyper-relation/column (a
//!                            stand-in for a real catalog -- see "The catalog stand-in" below)
//!       generations       <- vertex/edge SlotAllocator generation + free-list vectors
//!       rel/<name>.grbmat   <- structural relations: a CSR image (Ap/Ai only -- BOOL, so
//!                              existence is the only information an entry carries)
//!       rel/<name>.idmat    <- identified relations: a flat (s, t, EdgeId) triple list
//!       inc/<name>__<role>.grbmat <- one CSR image per hyper-relation role
//!       col/<name>.col      <- one file per property column
//! ```
//!
//! This follows `docs/design/05-persistence.md` §1's directory shape (`snap/<N>/{catalog,
//! generations, rel/, inc/, col/}`) with two documented simplifications, both flagged
//! honestly rather than silently substituted:
//!
//! - **One file per relation/column, not the design doc's literal per-array split**
//!   (`rel/<R>.{ap,ah,ai,ax}`). Each `.grbmat`/`.idmat`/`.col` file is a single
//!   self-describing, versioned container for that relation/column's arrays -- functionally
//!   the same information, packaged more simply. `Ah` (the hypersparse present-vector list)
//!   is not persisted at all: two passes merge each immutable level row newest-wins,
//!   writing cumulative `Ap` counts first and sorted `Ai` columns second. No complete
//!   pair list, CSR arrays, or serialized matrix body is allocated during production save.
//!   Row scratch is bounded by the largest merged row; checksums are incremental beneath
//!   a buffered writer. Identified triples and sparse column values also stream. The on-disk
//!   format is always dense CSR (`Ap` has exactly `nrows + 1` entries), never hypersparse,
//!   regardless of what format the live `PublishedMatrix` happened to be in. This avoids needing to persist or
//!   reconstruct hypersparse bookkeeping. Loading validates the dense CSR (including
//!   strictly sorted, duplicate-free rows), copies its arrays into an iso BOOL arena,
//!   and adopts one immutable level directly; it does not expand pairs or rebuild a
//!   GraphBLAS mutable matrix or a transaction write-set. The tradeoff: a checkpoint of a very large, very sparse
//!   (hypersparse) relation stores a dense `Ap` sized to its full row capacity rather than a
//!   compact present-vector list -- acceptable for v0's stated scope (a first, honest save/
//!   load implementation), not optimized for that case.
//! - **A checkpoint is a full compaction (D-15'/D-16' Stage 2).** Under
//!   `CompactionPolicy::SizeTiered` a live relation may hold several immutable levels
//!   (adds + tombstones each); the checkpoint stores the *merged*, newest-wins view -- the
//!   same `merge_levels(.., older_levels_remain = false)` Rust merge-join a full compaction
//!   runs, into the one dense CSR per relation/role this format always had. So
//!   [`FORMAT_VERSION`] is unchanged, a checkpoint never contains a tombstone, and a loaded
//!   snapshot starts with exactly one level per relation whatever policy produced it (its
//!   levels' epochs restart at 1 -- nothing depends on them yet). The alternative --
//!   serialising levels individually with a version bump -- would preserve the level
//!   structure across restarts at the cost of a new format; not needed while nothing reads
//!   level boundaries back.
//! - **No `labels/` directory.** The design doc's layout includes `labels/<name>` (BOOL
//!   vector index arrays for vertex labels), but `nodus-core` has no label concept at all
//!   yet (confirmed by reading `id.rs`/`relation.rs`/`hyper_relation.rs`/`columns.rs`/
//!   `snapshot.rs` in full -- there is no vertex-label type anywhere in this branch). There
//!   is nothing to checkpoint here yet; this is a gap inherited from `nodus-core`'s current
//!   scope, not something this task worked around.
//!
//! ## The catalog stand-in
//!
//! `docs/V0-SCAFFOLD-STATUS.md` §9/§18 already note `nodus-core` has no real catalog type
//! (labels/relation-types/roles/columns with inferred types, per `docs/design/02-data-
//! model.md` §6's eventual schema layer). `Catalog` here is **not** that -- it is the
//! minimal stand-in the design doc's own §1 anticipates needing before a real catalog
//! exists: just the set of relation/hyper-relation/column **names**, their **kind**
//! (structural/identified/hyper, plus a hyper-relation's declared role names), and the
//! capacity/dimension each needs to be reconstructed. It is sufficient to round-trip a
//! [`nodus_core::snapshot::Snapshot`] exactly (this module's own tests confirm that), but it
//! is not a schema (no inferred column types beyond what [`nodus_core::columns::Column`]
//! itself already tracks per entry, no constraints, no indexes) and should not be mistaken
//! for the real thing a future catalog layer would add.
//!
//! ## Compression
//!
//! **Plain, uncompressed arrays.** `deny.toml`'s D-01 allow-list has no compression crate
//! (`zstd`, the design doc's own suggestion, is not present), and adding one is a real
//! licence/supply-chain review this task's scope does not call for just to get a `save`/
//! `load` round trip working. Every array here is fixed-width `u64`/`u32`/`bool`/`i64`/`f64`
//! or a length-prefixed byte string, written directly -- an honest, working first pass, at
//! the documented cost of larger on-disk checkpoints than a zstd-framed version would
//! produce. Revisiting this (adding `zstd` to `deny.toml`'s allow-list and this crate's
//! dependencies) is future work, not done here.
//!
//! ## Versioning
//!
//! Every file (including `MANIFEST`) starts with a 4-byte magic tag identifying the file
//! kind and a `u32` format version, and (version 2, D-24 gap (b)) ends with a 4-byte CRC32C
//! of everything before it, verified in `read_file_bounded` before any field is parsed
//! (mismatch is [`CheckpointError::ChecksumMismatch`]). [`FORMAT_VERSION`] is the only version this module
//! knows how to read; an unrecognized magic or a version other than
//! [`FORMAT_VERSION`] is a [`CheckpointError`] (`BadMagic`/`UnsupportedVersion`), never a
//! guess -- see `wire::read_header` and its call sites.
//!
//! ## Durability: `MANIFEST` by atomic rename
//!
//! [`CheckpointStore::save`] writes and fsyncs every `snap/<N>/*` file, fsyncs the
//! directories (children first, up to the store root), then stages `MANIFEST`'s new content
//! in a temporary file in the root, fsyncs it, [`std::fs::rename`]s it into place, and fsyncs
//! the root again. All I/O goes through `crate::ckpt_io`, which a test build can crash at
//! any step. A crash before the rename leaves the previous `MANIFEST` untouched; a crash at
//! or after it leaves the new, fully durable checkpoint. The precise guarantee, and what is
//! not guaranteed, is `docs/format.md` section 12.
//!
//! ## Store exclusion
//!
//! A persistent `.checkpoint.lock` file coordinates cooperating processes. Open-time
//! GC and saves hold an exclusive OS file lock; loads hold a shared lock until all
//! checkpoint files have been read. The lock file is never removed by GC.
//!
//! ## Orphan GC on open
//!
//! [`CheckpointStore::open`] (and every subsequent [`CheckpointStore::save`]) deletes any
//! `snap/<N>` directory not referenced by the current `MANIFEST` -- exactly the crash
//! scenario D-24 names: a checkpoint's `snap/<N>/*` files were written, but the process died
//! before `MANIFEST` was renamed to point at them. See
//! `checkpoint_open_deletes_an_orphaned_checkpoint_dir` for the crash simulated for real
//! (a `snap/<N>` directory written, with no corresponding `MANIFEST` update).

use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use graphblas::Context;

use nodus_core::columns::{Column, Value};
use nodus_core::hyper_relation::{HyperRelationError, WorkingHyperRelation};
use nodus_core::id::{EdgeId, EdgeSlotAllocator, SlotAllocator, VertexSlotAllocator};
use nodus_core::relation::{IdentifiedRelation, RelationError, WorkingStructuralRelation};
use nodus_core::snapshot::{Snapshot, SnapshotError, WorkingSnapshot};

/// The only checkpoint format version this module can read or write.
///
/// Version 2 (D-24 gap (b)) appends a 4-byte little-endian CRC32C trailer to every file,
/// `MANIFEST` included, covering all preceding bytes of that file. Version 1 files (no
/// trailer) are rejected with [`CheckpointError::UnsupportedVersion`]: no v1 checkpoint was
/// ever deployed, so there is no migration path (`docs/format.md` §13).
pub const FORMAT_VERSION: u32 = 2;

/// Size of the CRC32C trailer closing every checkpoint file.
const CRC_LEN: usize = 4;

const MAGIC_MANIFEST: [u8; 4] = *b"NDCM";
const MAGIC_CATALOG: [u8; 4] = *b"NDCT";
const MAGIC_GENERATIONS: [u8; 4] = *b"NDGN";
const MAGIC_BOOL_MATRIX: [u8; 4] = *b"NDMX";
const MAGIC_IDENTIFIED: [u8; 4] = *b"NDID";
const MAGIC_COLUMN: [u8; 4] = *b"NDCL";

/// Errors from building, saving, or loading a checkpoint.
#[derive(Debug)]
pub enum CheckpointError {
    /// An I/O error (reading/writing/renaming a checkpoint file).
    Io(io::Error),
    /// A file's magic tag did not match what was expected for that file kind -- either the
    /// wrong file was read, or the bytes are not a checkpoint file at all.
    BadMagic {
        /// The magic tag this file kind should have started with.
        expected: [u8; 4],
        /// The magic tag actually found.
        found: [u8; 4],
    },
    /// A file's format version is not one this module knows how to read.
    UnsupportedVersion {
        /// The version the file declared.
        found: u32,
        /// The highest version this build knows how to read ([`FORMAT_VERSION`]).
        max_known: u32,
    },
    /// A file's CRC32C trailer does not match its contents: a bit flip, torn write or other
    /// corruption anywhere in the file. Reported before any parsing of the payload.
    ChecksumMismatch {
        /// Which file (path or `MANIFEST`).
        what: String,
        /// The checksum stored in the file's trailer.
        stored: u32,
        /// The checksum computed over the file's bytes.
        computed: u32,
    },
    /// A file was structurally too short/inconsistent to decode (e.g. truncated mid-array).
    Corrupt(String),
    /// A checkpoint file, or the checkpoint as a whole, is larger than the caller's
    /// [`crate::recovery::MemoryLimit`] allows to be read into memory. T-083: a corrupted
    /// length field must never turn into an unbounded allocation, and a genuinely huge but
    /// well-formed checkpoint must be refused rather than OOM the process.
    TooLarge {
        /// How many bytes the load would have needed.
        bytes: u64,
        /// The limit in force.
        limit: u64,
    },
    /// A binary-edge relation operation failed while rebuilding it from a checkpoint.
    Relation(RelationError),
    /// A hyper-relation operation failed while rebuilding it from a checkpoint.
    HyperRelation(HyperRelationError),
    /// A snapshot-level operation failed (name collision, publish failure) while rebuilding.
    Snapshot(SnapshotError),
}

impl fmt::Display for CheckpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CheckpointError::Io(e) => write!(f, "checkpoint I/O error: {e}"),
            CheckpointError::BadMagic { expected, found } => write!(
                f,
                "bad checkpoint file magic: expected {expected:?}, found {found:?}"
            ),
            CheckpointError::UnsupportedVersion { found, max_known } => write!(
                f,
                "checkpoint file format version {found} is not supported (this build only \
                 knows versions up to {max_known})"
            ),
            CheckpointError::ChecksumMismatch { what, stored, computed } => write!(
                f,
                "checkpoint checksum mismatch in {what}: stored crc32c {stored:#010x}, \
                 computed {computed:#010x}"
            ),
            CheckpointError::Corrupt(msg) => write!(f, "corrupt checkpoint file: {msg}"),
            CheckpointError::TooLarge { bytes, limit } => write!(
                f,
                "checkpoint needs {bytes} bytes of memory, over the {limit}-byte limit"
            ),
            CheckpointError::Relation(e) => write!(f, "relation error: {e}"),
            CheckpointError::HyperRelation(e) => write!(f, "hyper-relation error: {e}"),
            CheckpointError::Snapshot(e) => write!(f, "snapshot error: {e}"),
        }
    }
}

impl std::error::Error for CheckpointError {}

impl From<io::Error> for CheckpointError {
    fn from(e: io::Error) -> Self {
        CheckpointError::Io(e)
    }
}
impl From<RelationError> for CheckpointError {
    fn from(e: RelationError) -> Self {
        CheckpointError::Relation(e)
    }
}
impl From<HyperRelationError> for CheckpointError {
    fn from(e: HyperRelationError) -> Self {
        CheckpointError::HyperRelation(e)
    }
}
impl From<SnapshotError> for CheckpointError {
    fn from(e: SnapshotError) -> Self {
        CheckpointError::Snapshot(e)
    }
}

/// Convenience alias for a `Result` with [`CheckpointError`] as the error type.
pub type Result<T> = std::result::Result<T, CheckpointError>;

/// The smallest capacity any relation kind is ever created with
/// (`nodus_core::relation::INITIAL_CAPACITY` and the two hyper-relation equivalents are all
/// 16). Used by [`checked_capacity`] to bound a checkpoint's declared dimensions.
const MIN_CAPACITY: u64 = 16;

/// T-083: a whole checkpoint file, read from an in-memory slice with every length prefix
/// bounded by the bytes actually remaining.
///
/// Before this, every reader was a `BufReader<File>` and every length-prefixed field did
/// `vec![0u8; len]` / `Vec::with_capacity(len)` straight off an attacker-controlled `u64`.
/// A single flipped byte in a length field was an instant multi-exabyte allocation -- an
/// abort, not an error. Reading the file into memory first (it is already bounded by what is
/// on disk, and by [`CheckpointStore::load_with_limit`]'s memory limit) makes
/// "bytes remaining" a real quantity every decoder can check against.
struct Rd<'a> {
    buf: &'a [u8],
    pos: usize,
    /// For error messages.
    what: String,
}

impl<'a> Rd<'a> {
    fn new(buf: &'a [u8], what: impl Into<String>) -> Self {
        Rd { buf, pos: 0, what: what.into() }
    }

    fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    fn corrupt(&self, msg: impl std::fmt::Display) -> CheckpointError {
        CheckpointError::Corrupt(format!("{}: {msg}", self.what))
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.remaining() {
            return Err(self.corrupt(format!(
                "truncated: need {n} more bytes at offset {}, {} remain",
                self.pos,
                self.remaining()
            )));
        }
        let out = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(out)
    }

    /// A length prefix of `count` elements of `elem` bytes each, rejected unless the bytes
    /// are actually there. This is the single choke point T-083 exists to install.
    fn checked_count(&self, count: u64, elem: usize) -> Result<usize> {
        let need = count.saturating_mul(elem as u64);
        if need > self.remaining() as u64 {
            return Err(self.corrupt(format!(
                "length prefix claims {count} elements of {elem} bytes ({need} bytes) but \
                 only {} bytes remain",
                self.remaining()
            )));
        }
        Ok(count as usize)
    }
}

/// A relation capacity read off disk, validated. Capacity only ever grows by doubling from
/// [`MIN_CAPACITY`] until it covers a slot index, so a genuine capacity is always less than
/// `2 * max(MIN_CAPACITY, slot_count)`. A corrupted one would otherwise become a
/// `Level`-sized `Ap` array of that many words at publish time.
fn checked_capacity(what: &str, capacity: u64, slot_count: u64) -> Result<u64> {
    let bound = slot_count.max(MIN_CAPACITY).saturating_mul(2);
    if capacity == 0 || capacity > bound {
        return Err(CheckpointError::Corrupt(format!(
            "{what}: capacity {capacity} is not in 1..={bound} for an allocator with \
             {slot_count} slots"
        )));
    }
    Ok(capacity)
}

// -----------------------------------------------------------------------------------------
// Wire format primitives: fixed-width little-endian integers, length-prefixed byte strings.
// No external (de)serialization crate -- see the module doc comment's "Compression" section
// for why this crate keeps avoiding new dependencies where a small amount of hand-written
// code suffices, the same judgment call `record.rs`'s CRC32C made.
// -----------------------------------------------------------------------------------------
mod wire {
    use super::*;

    pub fn write_header(
        w: &mut (impl Write + ?Sized),
        magic: [u8; 4],
        version: u32,
    ) -> io::Result<()> {
        w.write_all(&magic)?;
        w.write_all(&version.to_le_bytes())
    }

    pub fn read_header(r: &mut Rd<'_>, expected_magic: [u8; 4]) -> Result<u32> {
        let magic: [u8; 4] = r.take(4)?.try_into().expect("took exactly 4 bytes");
        if magic != expected_magic {
            return Err(CheckpointError::BadMagic {
                expected: expected_magic,
                found: magic,
            });
        }
        let version = read_u32(r)?;
        if version != FORMAT_VERSION {
            return Err(CheckpointError::UnsupportedVersion {
                found: version,
                max_known: FORMAT_VERSION,
            });
        }
        Ok(version)
    }

    pub fn write_u32(w: &mut (impl Write + ?Sized), v: u32) -> io::Result<()> {
        w.write_all(&v.to_le_bytes())
    }
    pub fn read_u32(r: &mut Rd<'_>) -> Result<u32> {
        Ok(u32::from_le_bytes(r.take(4)?.try_into().expect("took exactly 4 bytes")))
    }
    pub fn write_u64(w: &mut (impl Write + ?Sized), v: u64) -> io::Result<()> {
        w.write_all(&v.to_le_bytes())
    }
    pub fn read_u64(r: &mut Rd<'_>) -> Result<u64> {
        Ok(u64::from_le_bytes(r.take(8)?.try_into().expect("took exactly 8 bytes")))
    }
    pub fn write_i64(w: &mut (impl Write + ?Sized), v: i64) -> io::Result<()> {
        w.write_all(&v.to_le_bytes())
    }
    pub fn read_i64(r: &mut Rd<'_>) -> Result<i64> {
        Ok(i64::from_le_bytes(r.take(8)?.try_into().expect("took exactly 8 bytes")))
    }
    pub fn write_f64(w: &mut (impl Write + ?Sized), v: f64) -> io::Result<()> {
        w.write_all(&v.to_le_bytes())
    }
    pub fn read_f64(r: &mut Rd<'_>) -> Result<f64> {
        Ok(f64::from_le_bytes(r.take(8)?.try_into().expect("took exactly 8 bytes")))
    }
    pub fn write_bool(w: &mut (impl Write + ?Sized), v: bool) -> io::Result<()> {
        w.write_all(&[v as u8])
    }
    pub fn read_bool(r: &mut Rd<'_>) -> Result<bool> {
        Ok(r.take(1)?[0] != 0)
    }
    pub fn write_bytes(w: &mut (impl Write + ?Sized), bytes: &[u8]) -> io::Result<()> {
        write_u64(w, bytes.len() as u64)?;
        w.write_all(bytes)
    }
    /// T-083: the length is bounded by the bytes actually remaining before any allocation.
    pub fn read_bytes(r: &mut Rd<'_>) -> Result<Vec<u8>> {
        let raw = read_u64(r)?;
        let len = r.checked_count(raw, 1)?;
        Ok(r.take(len)?.to_vec())
    }
    pub fn write_str(w: &mut (impl Write + ?Sized), s: &str) -> io::Result<()> {
        write_bytes(w, s.as_bytes())
    }
    pub fn read_str(r: &mut Rd<'_>) -> Result<String> {
        let bytes = read_bytes(r)?;
        String::from_utf8(bytes)
            .map_err(|e| CheckpointError::Corrupt(format!("string is not valid UTF-8: {e}")))
    }
    pub fn write_u64_vec(w: &mut (impl Write + ?Sized), v: &[u64]) -> io::Result<()> {
        write_u64(w, v.len() as u64)?;
        for &x in v {
            write_u64(w, x)?;
        }
        Ok(())
    }
    /// T-083: bounded before `Vec::with_capacity`, so a corrupted length is an error and
    /// not an allocation.
    pub fn read_u64_vec(r: &mut Rd<'_>) -> Result<Vec<u64>> {
        let raw = read_u64(r)?;
        let len = r.checked_count(raw, 8)?;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push(read_u64(r)?);
        }
        Ok(out)
    }
    pub fn write_u32_vec(w: &mut (impl Write + ?Sized), v: &[u32]) -> io::Result<()> {
        write_u64(w, v.len() as u64)?;
        for &x in v {
            write_u32(w, x)?;
        }
        Ok(())
    }
    /// T-083: bounded before `Vec::with_capacity`.
    pub fn read_u32_vec(r: &mut Rd<'_>) -> Result<Vec<u32>> {
        let raw = read_u64(r)?;
        let len = r.checked_count(raw, 4)?;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push(read_u32(r)?);
        }
        Ok(out)
    }
}
use wire::*;

/// Builds a dense CSR `(Ap, Ai)` pair (`Ap.len() == nrows + 1`) from an unordered `(row,
/// col)` pair list -- the canonical on-disk representation [`write_bool_matrix`] writes.
#[cfg(test)]
fn build_csr(nrows: u64, mut pairs: Vec<(u64, u64)>) -> (Vec<u64>, Vec<u64>) {
    pairs.sort_unstable();
    let mut ap = vec![0u64; nrows as usize + 1];
    for &(r, _) in &pairs {
        ap[(r + 1) as usize] += 1;
    }
    for i in 1..ap.len() {
        ap[i] += ap[i - 1];
    }
    let ai = pairs.into_iter().map(|(_, c)| c).collect();
    (ap, ai)
}

/// Validates dense CSR pointers and strictly increasing column indices before loading
/// the arrays directly into an immutable arena.
///
/// T-083: every `Ap` value read off disk is validated before it is used as a slice index.
/// The previous version indexed `ai[start..end]` directly, so a single flipped byte in `Ap`
/// was a panic (slice index out of range), not an error.
fn validate_csr(what: &str, ap: &[u64], ai: &[u64], ncols: u64) -> Result<()> {
    if ap.first().copied().unwrap_or(0) != 0 {
        return Err(CheckpointError::Corrupt(format!("{what}: Ap[0] != 0")));
    }
    if ap.last().copied().unwrap_or(0) != ai.len() as u64 {
        return Err(CheckpointError::Corrupt(format!(
            "{what}: Ap[last] = {:?} but Ai has {} entries",
            ap.last(),
            ai.len()
        )));
    }
    for row in 0..ap.len().saturating_sub(1) {
        let start = ap[row];
        let end = ap[row + 1];
        if end < start || end > ai.len() as u64 {
            return Err(CheckpointError::Corrupt(format!(
                "{what}: Ap is not monotone in range at row {row}: {start} then {end} \
                 (Ai has {} entries)",
                ai.len()
            )));
        }
        let columns = &ai[start as usize..end as usize];
        if columns.windows(2).any(|w| w[0] >= w[1]) {
            return Err(CheckpointError::Corrupt(format!("{what}: columns are not strictly increasing at row {row}")));
        }
        for &col in columns {
            if col >= ncols {
                return Err(CheckpointError::Corrupt(format!(
                    "{what}: column index {col} >= ncols {ncols}"
                )));
            }
        }
    }
    Ok(())
}

/// Writes dense CSR directly from immutable newest-first levels in two passes.
/// Scratch is bounded by the largest merged row and level count, not matrix nnz.
fn write_bool_matrix(
    path: &Path,
    nrows: u64,
    levels: &[std::sync::Arc<nodus_core::level::Level<bool>>],
) -> Result<()> {
    write_checked_stream(path, |w| {
        write_header(w, MAGIC_BOOL_MATRIX, FORMAT_VERSION)?;
        write_u64(w, nrows)?;
        write_u64(w, nrows + 1)?;
        write_u64(w, 0)?;
        let mut nnz = 0u64;
        for row in 0..nrows {
            nnz += nodus_core::level::levels_row(levels, row).len() as u64;
            write_u64(w, nnz)?;
        }
        write_u64(w, nnz)?;
        for row in 0..nrows {
            for col in nodus_core::level::levels_row(levels, row) {
                write_u64(w, col)?;
            }
        }
        Ok(())
    })?;
    Ok(())
}

/// Reads a `.grbmat` file into validated `(Ap, Ai)` arrays, with `expect_nrows`/`ncols` from the
/// (already validated) catalog: a matrix image whose own `nrows` disagrees with the catalog
/// is corrupt, not a `debug_assert!`.
fn read_bool_matrix(path: &Path, expect_nrows: u64, ncols: u64, limit: u64) -> Result<(Vec<u64>, Vec<u64>)> {
    let bytes = read_file_bounded(path, limit, MAGIC_BOOL_MATRIX)?;
    let mut r = Rd::new(&bytes, format!("matrix image {path:?}"));
    read_header(&mut r, MAGIC_BOOL_MATRIX)?;
    let nrows = read_u64(&mut r)?;
    if nrows != expect_nrows {
        return Err(r.corrupt(format!(
            "image declares {nrows} rows but the catalog declares {expect_nrows}"
        )));
    }
    let ap = read_u64_vec(&mut r)?;
    let ai = read_u64_vec(&mut r)?;
    if ap.len() as u64 != nrows + 1 {
        return Err(r.corrupt(format!(
            "Ap has {} entries, expected {}",
            ap.len(),
            nrows + 1
        )));
    }
    validate_csr(&r.what, &ap, &ai, ncols)?;
    Ok((ap, ai))
}

fn write_identified_matrix<I: Iterator<Item = (u64, u64, EdgeId)>>(
    path: &Path,
    edges: impl Fn() -> I,
) -> Result<()> {
    write_checked_stream(path, |w| {
        write_header(w, MAGIC_IDENTIFIED, FORMAT_VERSION)?;
        write_u64(w, edges().count() as u64)?;
        for (s, t, e) in edges() {
            write_u64(w, s)?;
            write_u64(w, t)?;
            write_u64(w, e.to_raw())?;
        }
        Ok(())
    })?;
    Ok(())
}

fn read_identified_matrix(path: &Path, capacity: u64, limit: u64) -> Result<Vec<(u64, u64, EdgeId)>> {
    let bytes = read_file_bounded(path, limit, MAGIC_IDENTIFIED)?;
    let mut r = Rd::new(&bytes, format!("identified image {path:?}"));
    read_header(&mut r, MAGIC_IDENTIFIED)?;
    let raw_n = read_u64(&mut r)?;
    let n = r.checked_count(raw_n, 24)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let s = read_u64(&mut r)?;
        let t = read_u64(&mut r)?;
        let raw = read_u64(&mut r)?;
        if s >= capacity || t >= capacity {
            return Err(r.corrupt(format!("edge ({s}, {t}) is outside capacity {capacity}")));
        }
        out.push((s, t, EdgeId::from_raw(raw)));
    }
    Ok(out)
}

/// The `Value` tag byte used in a column's on-disk entries. `Null` is never written (see
/// [`Column::iter_present`]'s own doc comment: it only ever yields currently-valid entries).
const VALUE_TAG_BOOL: u8 = 0;
const VALUE_TAG_I64: u8 = 1;
const VALUE_TAG_F64: u8 = 2;
const VALUE_TAG_STRING: u8 = 3;
const VALUE_TAG_BYTES: u8 = 4;
const VALUE_TAG_TIMESTAMP: u8 = 5;

fn write_value(w: &mut (impl Write + ?Sized), value: &Value) -> io::Result<()> {
    match value {
        Value::Null => unreachable!("Column::iter_present never yields Value::Null"),
        Value::Bool(b) => {
            w.write_all(&[VALUE_TAG_BOOL])?;
            write_bool(w, *b)
        }
        Value::I64(i) => {
            w.write_all(&[VALUE_TAG_I64])?;
            write_i64(w, *i)
        }
        Value::F64(f) => {
            w.write_all(&[VALUE_TAG_F64])?;
            write_f64(w, *f)
        }
        Value::String(s) => {
            w.write_all(&[VALUE_TAG_STRING])?;
            write_str(w, s)
        }
        Value::Bytes(b) => {
            w.write_all(&[VALUE_TAG_BYTES])?;
            write_bytes(w, b)
        }
        Value::Timestamp(t) => {
            w.write_all(&[VALUE_TAG_TIMESTAMP])?;
            write_i64(w, *t)
        }
    }
}

fn read_value(r: &mut Rd<'_>) -> Result<Value> {
    let tag = [r.take(1)?[0]];
    Ok(match tag[0] {
        VALUE_TAG_BOOL => Value::Bool(read_bool(r)?),
        VALUE_TAG_I64 => Value::I64(read_i64(r)?),
        VALUE_TAG_F64 => Value::F64(read_f64(r)?),
        VALUE_TAG_STRING => Value::String(read_str(r)?),
        VALUE_TAG_BYTES => Value::Bytes(read_bytes(r)?),
        VALUE_TAG_TIMESTAMP => Value::Timestamp(read_i64(r)?),
        other => {
            return Err(CheckpointError::Corrupt(format!(
                "unknown value tag {other}"
            )))
        }
    })
}

fn write_column(path: &Path, column: &Column) -> Result<()> {
    write_checked_stream(path, |w| {
        write_header(w, MAGIC_COLUMN, FORMAT_VERSION)?;
        write_u64(w, column.iter_present().count() as u64)?;
        for (idx, value) in column.iter_present() {
            write_u64(w, idx)?;
            write_value(w, &value)?;
        }
        Ok(())
    })?;
    Ok(())
}

/// Reads a `.col` file. `max_slot` is the vertex allocator's slot count: a column entry at
/// a slot the allocator never handed out is corrupt, and -- T-083 -- would otherwise make
/// `Column::set_at_index` allocate chunks all the way out to that index.
fn read_column(path: &Path, max_slot: u64, limit: u64) -> Result<Column> {
    let bytes = read_file_bounded(path, limit, MAGIC_COLUMN)?;
    let mut r = Rd::new(&bytes, format!("column {path:?}"));
    read_header(&mut r, MAGIC_COLUMN)?;
    let raw_n = read_u64(&mut r)?;
    // The smallest an entry can be is 8 bytes of index + 1 tag byte + 1 payload byte.
    let n = r.checked_count(raw_n, 10)?;
    let mut column = Column::new();
    for _ in 0..n {
        let idx = read_u64(&mut r)?;
        if idx >= max_slot {
            return Err(r.corrupt(format!(
                "entry at slot {idx}, but the vertex allocator has only {max_slot} slots"
            )));
        }
        let value = read_value(&mut r)?;
        column.set_at_index(idx, value);
    }
    Ok(column)
}

/// One relation/hyper-relation/column's worth of catalog metadata -- see the module doc
/// comment's "The catalog stand-in" section.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StructuralEntry {
    name: String,
    capacity: u64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
struct IdentifiedEntry {
    name: String,
    capacity: u64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
struct HyperEntry {
    name: String,
    roles: Vec<String>,
    vertex_capacity: u64,
    edge_capacity: u64,
}

/// The checkpoint's catalog stand-in: see the module doc comment's "The catalog stand-in"
/// section for exactly what this is (and, explicitly, is not).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Catalog {
    structural: Vec<StructuralEntry>,
    identified: Vec<IdentifiedEntry>,
    hyper: Vec<HyperEntry>,
    columns: Vec<String>,
}

// V2 stores names literally in filenames. Validate the entire catalog before
// joining any paths or touching checkpoint files; changing the encoding needs v3.
fn validate_catalog(catalog: &Catalog) -> Result<()> {
    use std::collections::HashSet;
    fn name(value: &str) -> Result<()> {
        if value.is_empty() || matches!(value, "." | "..")
            || value.chars().any(|c| c.is_control() || matches!(c, '/' | '\\')) {
            return Err(CheckpointError::Corrupt(format!("unsafe checkpoint name {value:?}")));
        }
        Ok(())
    }
    let mut names = HashSet::new();
    let mut files = HashSet::new();
    let mut declare = |value: &str| -> Result<()> {
        name(value)?;
        if !names.insert(value.to_owned()) {
            return Err(CheckpointError::Corrupt(format!("duplicate catalog name {value:?}")));
        }
        Ok(())
    };
    // ASCII case folding also catches aliases on the usual case-insensitive macOS
    // volume. Literal v2 names are retained for accepted catalogs.
    let mut file = |path: String| -> Result<()> {
        if !files.insert(path.to_ascii_lowercase()) {
            return Err(CheckpointError::Corrupt(format!("ambiguous checkpoint filename {path:?}")));
        }
        Ok(())
    };
    for e in &catalog.structural {
        declare(&e.name)?;
        file(format!("rel/{}.grbmat", e.name))?;
    }
    for e in &catalog.identified {
        declare(&e.name)?;
        file(format!("rel/{}.idmat", e.name))?;
    }
    for e in &catalog.hyper {
        declare(&e.name)?;
        if e.roles.is_empty() {
            return Err(CheckpointError::Corrupt("hyper-relation has no roles".into()));
        }
        let mut roles = HashSet::new();
        for role in &e.roles {
            name(role)?;
            if !roles.insert(role) {
                return Err(CheckpointError::Corrupt(format!("duplicate hyper role {role:?}")));
            }
            file(format!("inc/{}__{role}.grbmat", e.name))?;
        }
    }
    for column in &catalog.columns {
        declare(column)?;
        file(format!("col/{column}.col"))?;
    }
    Ok(())
}

// A CRC-valid catalog can still name two spellings of one filesystem object.
// Detect aliases before reconstruction, so one relation cannot impersonate another.
fn validate_catalog_files(dir: &Path, catalog: &Catalog) -> Result<()> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    #[cfg(unix)]
    let mut identities = std::collections::HashSet::new();
    if !fs::symlink_metadata(dir)?.file_type().is_dir() {
        return Err(CheckpointError::Corrupt("snapshot path is not a plain directory".into()));
    }
    for sub in ["rel", "inc", "col"] {
        match fs::symlink_metadata(dir.join(sub)) {
            Ok(metadata) if !metadata.file_type().is_dir() =>
                return Err(CheckpointError::Corrupt(format!("checkpoint directory {sub:?} is not a plain directory"))),
            Ok(_) => {},
            // Empty directories need not survive a checkpoint directory copy.
            // If the catalog uses this directory, the object metadata checks fail.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {},
            Err(e) => return Err(e.into()),
        }
    }
    let mut check = |path: PathBuf| -> Result<()> {
        let metadata = fs::symlink_metadata(&path)?;
        if !metadata.file_type().is_file() {
            return Err(CheckpointError::Corrupt(format!("checkpoint object {path:?} is not a plain file")));
        }
        #[cfg(unix)]
        if !identities.insert((metadata.dev(), metadata.ino())) {
            return Err(CheckpointError::Corrupt(format!("checkpoint object {path:?} aliases another catalog entry")));
        }
        Ok(())
    };
    for e in &catalog.structural { check(dir.join("rel").join(format!("{}.grbmat", e.name)))?; }
    for e in &catalog.identified { check(dir.join("rel").join(format!("{}.idmat", e.name)))?; }
    for e in &catalog.hyper {
        for role in &e.roles { check(dir.join("inc").join(format!("{}__{role}.grbmat", e.name)))?; }
    }
    for name in &catalog.columns { check(dir.join("col").join(format!("{name}.col")))?; }
    Ok(())
}

fn snapshot_catalog(snapshot: &Snapshot) -> Catalog {
    Catalog {
        structural: snapshot.structural_iter().map(|(name, rel)| StructuralEntry {
            name: name.to_owned(), capacity: rel.capacity(),
        }).collect(),
        identified: snapshot.identified_iter().map(|(name, rel)| IdentifiedEntry {
            name: name.to_owned(), capacity: rel.capacity(),
        }).collect(),
        hyper: snapshot.hyper_iter().map(|(name, rel)| HyperEntry {
            name: name.to_owned(), roles: rel.roles().map(str::to_owned).collect(),
            vertex_capacity: rel.vertex_capacity(), edge_capacity: rel.edge_capacity(),
        }).collect(),
        columns: snapshot.column_iter().map(|(name, _)| name.to_owned()).collect(),
    }
}

fn write_catalog(path: &Path, catalog: &Catalog) -> Result<()> {
    write_checked_stream(path, |mut w| {
        write_header(&mut w, MAGIC_CATALOG, FORMAT_VERSION)?;

    write_u64(&mut w, catalog.structural.len() as u64)?;
    for e in &catalog.structural {
        write_str(&mut w, &e.name)?;
        write_u64(&mut w, e.capacity)?;
    }

    write_u64(&mut w, catalog.identified.len() as u64)?;
    for e in &catalog.identified {
        write_str(&mut w, &e.name)?;
        write_u64(&mut w, e.capacity)?;
    }

        write_u64(&mut w, catalog.hyper.len() as u64)?;
        for e in &catalog.hyper {
            write_str(&mut w, &e.name)?;
            write_u64(&mut w, e.roles.len() as u64)?;
            for role in &e.roles {
                write_str(&mut w, role)?;
            }
            write_u64(&mut w, e.vertex_capacity)?;
            write_u64(&mut w, e.edge_capacity)?;
        }

    write_u64(&mut w, catalog.columns.len() as u64)?;
    for name in &catalog.columns {
        write_str(&mut w, name)?;
    }

        Ok(())
    })?;
    Ok(())
}

fn read_catalog(path: &Path, limit: u64) -> Result<Catalog> {
    let bytes = read_file_bounded(path, limit, MAGIC_CATALOG)?;
    let mut r = Rd::new(&bytes, format!("catalog {path:?}"));
    read_header(&mut r, MAGIC_CATALOG)?;

    // The smallest a catalog record can be is an 8-byte empty-string length plus 8 bytes of
    // capacity; bounding every count by that is enough to make each `with_capacity` safe.
    let raw = read_u64(&mut r)?;
    let n = r.checked_count(raw, 16)? as u64;
    let mut structural = Vec::with_capacity(n as usize);
    for _ in 0..n {
        let name = read_str(&mut r)?;
        let capacity = read_u64(&mut r)?;
        structural.push(StructuralEntry { name, capacity });
    }

    let raw = read_u64(&mut r)?;
    let n = r.checked_count(raw, 16)? as u64;
    let mut identified = Vec::with_capacity(n as usize);
    for _ in 0..n {
        let name = read_str(&mut r)?;
        let capacity = read_u64(&mut r)?;
        identified.push(IdentifiedEntry { name, capacity });
    }

    let raw = read_u64(&mut r)?;
    let n = r.checked_count(raw, 32)? as u64;
    let mut hyper = Vec::with_capacity(n as usize);
    for _ in 0..n {
        let name = read_str(&mut r)?;
        let raw = read_u64(&mut r)?;
    let n_roles = r.checked_count(raw, 8)? as u64;
        let mut roles = Vec::with_capacity(n_roles as usize);
        for _ in 0..n_roles {
            roles.push(read_str(&mut r)?);
        }
        let vertex_capacity = read_u64(&mut r)?;
        let edge_capacity = read_u64(&mut r)?;
        hyper.push(HyperEntry {
            name,
            roles,
            vertex_capacity,
            edge_capacity,
        });
    }

    let raw = read_u64(&mut r)?;
    let n = r.checked_count(raw, 8)? as u64;
    let mut columns = Vec::with_capacity(n as usize);
    for _ in 0..n {
        columns.push(read_str(&mut r)?);
    }

    let catalog = Catalog { structural, identified, hyper, columns };
    validate_catalog(&catalog)?;
    Ok(catalog)
}

fn write_generations(
    path: &Path,
    vertices: &VertexSlotAllocator,
    edges: &EdgeSlotAllocator,
) -> Result<()> {
    write_checked_stream(path, |mut w| {
        write_header(&mut w, MAGIC_GENERATIONS, FORMAT_VERSION)?;
        write_u32_vec(&mut w, vertices.gens())?;
        write_u64_vec(&mut w, vertices.free_list())?;
        write_u32_vec(&mut w, edges.gens())?;
        write_u64_vec(&mut w, edges.free_list())?;
        Ok(())
    })?;
    Ok(())
}

fn read_generations(path: &Path, limit: u64) -> Result<(VertexSlotAllocator, EdgeSlotAllocator)> {
    let bytes = read_file_bounded(path, limit, MAGIC_GENERATIONS)?;
    let mut r = Rd::new(&bytes, format!("generations {path:?}"));
    read_header(&mut r, MAGIC_GENERATIONS)?;
    let v_gens = read_u32_vec(&mut r)?;
    let v_free = read_u64_vec(&mut r)?;
    let e_gens = read_u32_vec(&mut r)?;
    let e_free = read_u64_vec(&mut r)?;
    // T-083: a restored allocator has to satisfy D-05's and SS32.6's own invariants, or the
    // first `SlotAllocator::id`/`allocate` call on it panics or hands out an aliasing id.
    // Found by the mutation sweep: a single flipped byte in `gens` produced a generation of
    // 2^32-1, and `Id::new_unchecked`'s range assert aborted the process.
    for (what, gens, free) in [
        ("vertex", &v_gens, &v_free),
        ("edge", &e_gens, &e_free),
    ] {
        let mut on_free = std::collections::HashSet::with_capacity(free.len());
        for &idx in free.iter() {
            if idx as usize >= gens.len() {
                return Err(r.corrupt(format!(
                    "{what} free list names slot {idx} but only {} slots exist",
                    gens.len()
                )));
            }
            if !on_free.insert(idx) {
                return Err(r.corrupt(format!("{what} free list names slot {idx} twice")));
            }
        }
        for (idx, &g) in gens.iter().enumerate() {
            if g > nodus_core::MAX_GEN {
                return Err(r.corrupt(format!(
                    "{what} slot {idx} has generation {g}, over MAX_GEN ({})",
                    nodus_core::MAX_GEN
                )));
            }
            // SS32.6: even = live, odd = free or retired; a live slot is never on the free
            // list, and an odd slot is on it unless it was retired at MAX_GEN.
            let live = g % 2 == 0;
            let listed = on_free.contains(&(idx as u64));
            if live && listed {
                return Err(r.corrupt(format!(
                    "{what} slot {idx} has a live (even) generation {g} but is on the free list"
                )));
            }
            if !live && !listed && g != nodus_core::MAX_GEN {
                return Err(r.corrupt(format!(
                    "{what} slot {idx} has a free (odd) generation {g} but is not on the \
                     free list and is not retired"
                )));
            }
        }
    }
    Ok((
        SlotAllocator::from_parts(v_gens, v_free),
        SlotAllocator::from_parts(e_gens, e_free),
    ))
}

/// Read a whole checkpoint file into memory, refusing anything over `limit`. T-083: this is
/// the only place a checkpoint file's bytes enter the process, so it is the only place a
/// memory bound has to be enforced.
fn read_file_bounded(path: &Path, limit: u64, magic: [u8; 4]) -> Result<Vec<u8>> {
    let meta = fs::metadata(path)?;
    if meta.len() > limit {
        return Err(CheckpointError::TooLarge { bytes: meta.len(), limit });
    }
    let mut bytes = fs::read(path)?;
    // Verify before any parsing: the 8-byte header first (so an old or foreign file gets a
    // versioned/magic error rather than a checksum one), then the CRC32C trailer over every
    // preceding byte. Only after both pass does a caller see the payload.
    let what = format!("{path:?}");
    let mut r = Rd::new(&bytes, what.clone());
    read_header(&mut r, magic)?;
    if bytes.len() < 8 + CRC_LEN {
        return Err(CheckpointError::Corrupt(format!("{what}: too short to hold a checksum trailer")));
    }
    let body_len = bytes.len() - CRC_LEN;
    let stored = u32::from_le_bytes(bytes[body_len..].try_into().expect("4 bytes"));
    let computed = crate::crc32c::crc32c(&bytes[..body_len]);
    if stored != computed {
        return Err(CheckpointError::ChecksumMismatch { what, stored, computed });
    }
    bytes.truncate(body_len);
    Ok(bytes)
}

/// Appends the CRC32C trailer to `body` and writes the whole file.
/// Hash only accepted bytes, beneath the buffer so CRC folds full chunks rather
/// than one scalar at a time. The trailer is written outside the checksum writer.
struct CheckedWriter<W> {
    inner: W,
    crc: crate::crc32c::Crc32c,
}
impl<W: Write> Write for CheckedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(bytes)?;
        self.crc.update(&bytes[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn write_checked_stream(
    path: &Path,
    body: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> io::Result<()> {
    crate::ckpt_io::write_synced_with(path, |file| {
        let checked = CheckedWriter {
            inner: file,
            crc: crate::crc32c::Crc32c::new(),
        };
        let mut buffered = std::io::BufWriter::new(checked);
        body(&mut buffered)?;
        buffered.flush()?;
        let checked = buffered.into_inner().map_err(|e| e.into_error())?;
        let crc = checked.crc.finish();
        checked.inner.write_all(&crc.to_le_bytes())
    })
}

/// Writes `content` to a temporary file in `dir` and atomically renames it to `final_name`
/// -- see the module doc comment's "Durability: `MANIFEST` by atomic rename" section. Used
/// only for `MANIFEST` itself; every other checkpoint file is written directly (a crash
/// before `MANIFEST` is renamed leaves those files as an orphan `snap/<N>` directory, which
/// [`CheckpointStore::gc_orphans`] cleans up -- they never need to be individually atomic,
/// only `MANIFEST`'s pointer to the (fully-written-by-then) directory does).
fn atomic_write(dir: &Path, final_name: &str, content: &[u8]) -> io::Result<()> {
    use crate::ckpt_io;
    let tmp_path = dir.join(format!("{MANIFEST_TMP_PREFIX}{}", std::process::id()));
    ckpt_io::write_synced(&tmp_path, content)?;
    ckpt_io::rename(&tmp_path, &dir.join(final_name))?;
    // The rename is the commit point, but is only durable once the directory is synced.
    ckpt_io::sync_dir(dir)?;
    Ok(())
}

/// Prefix of the temporary file `MANIFEST` is staged in; GC removes leftovers.
const MANIFEST_TMP_PREFIX: &str = ".MANIFEST.tmp-";

/// The `MANIFEST` file's decoded content: which `snap/<N>` directory is current, and the
/// log watermark that checkpoint was taken at (see [`crate::recovery::RecoveryPlan::
/// from_checkpoint`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ManifestData {
    snapshot_id: u64,
    watermark_txn_id: u64,
}

fn encode_manifest(data: ManifestData) -> Vec<u8> {
    let mut buf = Vec::new();
    write_header(&mut buf, MAGIC_MANIFEST, FORMAT_VERSION).expect("writing to a Vec cannot fail");
    write_u64(&mut buf, data.snapshot_id).expect("writing to a Vec cannot fail");
    write_u64(&mut buf, data.watermark_txn_id).expect("writing to a Vec cannot fail");
    let crc = crate::crc32c::crc32c(&buf);
    buf.extend_from_slice(&crc.to_le_bytes());
    buf
}

/// Decodes an already CRC-verified, trailer-stripped `MANIFEST` body (see
/// `read_file_bounded`).
fn decode_manifest(bytes: &[u8]) -> Result<ManifestData> {
    let mut r = Rd::new(bytes, "MANIFEST");
    read_header(&mut r, MAGIC_MANIFEST)?;
    let snapshot_id = read_u64(&mut r)?;
    let watermark_txn_id = read_u64(&mut r)?;
    Ok(ManifestData {
        snapshot_id,
        watermark_txn_id,
    })
}

/// A checkpoint loaded from disk: the reconstructed [`Snapshot`] plus the metadata
/// [`crate::recovery::RecoveryPlan::from_checkpoint`] needs.
#[derive(Debug)]
pub struct LoadedCheckpoint {
    snapshot_id: u64,
    watermark_txn_id: u64,
    snapshot: Snapshot,
}

impl LoadedCheckpoint {
    /// The checkpoint's sequence number (`snap/<N>`'s `N`).
    pub fn snapshot_id(&self) -> u64 {
        self.snapshot_id
    }

    /// The log transaction id this checkpoint was taken at -- every transaction with a
    /// `txn_id` at or below this watermark is already reflected in [`Self::snapshot`], so
    /// replaying it again during recovery would be redundant (and, for a non-idempotent
    /// apply, wrong). See [`crate::recovery::RecoveryPlan::from_checkpoint`].
    pub fn watermark_txn_id(&self) -> u64 {
        self.watermark_txn_id
    }

    /// The reconstructed snapshot.
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// Consumes this checkpoint, returning just the reconstructed snapshot.
    pub fn into_snapshot(self) -> Snapshot {
        self.snapshot
    }
}

/// A directory of checkpoints (D-24): `MANIFEST` names the current one, `snap/<N>/` holds
/// each checkpoint's files. See the module doc comment for the full format.
pub struct CheckpointStore {
    root: PathBuf,
}

impl CheckpointStore {
    /// Opens (creating if necessary) a checkpoint store rooted at `root`, then runs orphan
    /// GC: any `snap/<N>` not referenced by the current `MANIFEST` (or, if there is no
    /// `MANIFEST` yet, every `snap/<N>`) is deleted. See the module doc comment's "Orphan GC
    /// on open" section.
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(&root)?;
        let store = CheckpointStore { root };
        let _lock = store.lock(false)?;
        store.gc_orphans()?;
        Ok(store)
    }

    // Each operation opens a separate handle: a shared File handle would make
    // locks from threads of the same process alias on some platforms. Closing the
    // handle releases its lock, including on error or process termination.
    fn lock(&self, shared: bool) -> Result<fs::File> {
        let file = fs::OpenOptions::new().read(true).write(true).create(true)
            .truncate(false).open(self.root.join(".checkpoint.lock"))?;
        if shared { file.lock_shared()?; } else { file.lock()?; }
        Ok(file)
    }

    fn manifest_path(&self) -> PathBuf {
        self.root.join("MANIFEST")
    }

    fn snap_root(&self) -> PathBuf {
        self.root.join("snap")
    }

    fn snap_dir(&self, id: u64) -> PathBuf {
        self.snap_root().join(id.to_string())
    }

    fn validate_snap_root(&self) -> Result<()> {
        match fs::symlink_metadata(self.snap_root()) {
            Ok(metadata) if !metadata.file_type().is_dir() =>
                Err(CheckpointError::Corrupt("snap path is not a plain directory".into())),
            Ok(_) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    fn read_manifest(&self) -> Result<Option<ManifestData>> {
        let path = self.manifest_path();
        if !path.exists() {
            return Ok(None);
        }
        // A 28-byte file (24 + CRC32C trailer); anything bigger is not a MANIFEST this build wrote.
        let bytes = read_file_bounded(&path, 4096, MAGIC_MANIFEST)?;
        Ok(Some(decode_manifest(&bytes)?))
    }

    /// Deletes every `snap/<N>` directory not referenced by the current `MANIFEST`.
    fn gc_orphans(&self) -> Result<()> {
        self.validate_snap_root()?;
        let current = self.read_manifest()?.map(|m| m.snapshot_id);
        // Leftover staged MANIFESTs from a crashed save.
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if entry.file_name().to_str().is_some_and(|n| n.starts_with(MANIFEST_TMP_PREFIX)) {
                fs::remove_file(entry.path())?;
            }
        }
        let snap_root = self.snap_root();
        if !snap_root.exists() {
            return Ok(());
        }
        for entry in fs::read_dir(&snap_root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let id: Option<u64> = name.to_str().and_then(|s| s.parse().ok());
            let keep = matches!((id, current), (Some(id), Some(current)) if id == current);
            if !keep {
                fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(())
    }

    /// Writes a complete checkpoint of `snapshot`, then atomically publishes it as current
    /// (see the module doc comment's "Durability" section), then GCs the previous
    /// checkpoint's now-orphaned directory. `watermark_txn_id` is whatever the caller
    /// considers "every committed transaction up to and including this one is already
    /// reflected in `snapshot`" -- typically the highest `txn_id` a D-23 [`crate::log::Log`]
    /// has durably committed at the moment `snapshot` was read; `0` if there is no log in
    /// use yet (v0's own save/load semantics, `docs/design/05-persistence.md` §2, has no
    /// log at all).
    ///
    /// Returns the new checkpoint's sequence number.
    pub fn save(&self, snapshot: &Snapshot, watermark_txn_id: u64) -> Result<u64> {
        validate_catalog(&snapshot_catalog(snapshot))?;
        let _lock = self.lock(false)?;
        self.validate_snap_root()?;
        let next_id = self.read_manifest()?.map(|m| m.snapshot_id + 1).unwrap_or(0);
        let dir = self.snap_dir(next_id);
        // A leftover directory with this id (a crashed earlier save whose open-time GC did
        // not run) must not contribute stray files to the new checkpoint.
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
        use crate::ckpt_io;
        ckpt_io::create_dir_all(&dir.join("rel"))?;
        ckpt_io::create_dir_all(&dir.join("inc"))?;
        ckpt_io::create_dir_all(&dir.join("col"))?;

        let mut catalog = Catalog::default();

        for (name, rel) in snapshot.structural_iter() {
            let capacity = rel.capacity();
            write_bool_matrix(
                &dir.join("rel").join(format!("{name}.grbmat")),
                capacity,
                rel.levels(),
            )?;
            catalog.structural.push(StructuralEntry {
                name: name.to_string(),
                capacity,
            });
        }

        for (name, rel) in snapshot.identified_iter() {
            write_identified_matrix(&dir.join("rel").join(format!("{name}.idmat")), || {
                rel.edges()
            })?;
            catalog.identified.push(IdentifiedEntry {
                name: name.to_string(),
                capacity: rel.capacity(),
            });
        }

        for (name, rel) in snapshot.hyper_iter() {
            let roles: Vec<String> = rel.roles().map(String::from).collect();
            for role in &roles {
                let levels = rel
                    .role_levels(role)
                    .expect("role_levels must exist for every name rel.roles() yields");
                write_bool_matrix(
                    &dir.join("inc").join(format!("{name}__{role}.grbmat")),
                    rel.vertex_capacity(),
                    levels,
                )?;
            }
            catalog.hyper.push(HyperEntry {
                name: name.to_string(),
                roles,
                vertex_capacity: rel.vertex_capacity(),
                edge_capacity: rel.edge_capacity(),
            });
        }

        for (name, column) in snapshot.column_iter() {
            write_column(&dir.join("col").join(format!("{name}.col")), column)?;
            catalog.columns.push(name.to_string());
        }

        write_catalog(&dir.join("catalog"), &catalog)?;
        write_generations(
            &dir.join("generations"),
            snapshot.vertex_allocator(),
            snapshot.edge_allocator(),
        )?;

        // Every file is fsynced; now make the directory entries durable, children first, so
        // that by the time MANIFEST can name `snap/<N>` the whole tree is reachable after a
        // power loss.
        for sub in ["rel", "inc", "col"] {
            ckpt_io::sync_dir(&dir.join(sub))?;
        }
        ckpt_io::sync_dir(&dir)?;
        ckpt_io::sync_dir(&self.snap_root())?;
        ckpt_io::sync_dir(&self.root)?;

        let manifest_bytes = encode_manifest(ManifestData {
            snapshot_id: next_id,
            watermark_txn_id,
        });
        atomic_write(&self.root, "MANIFEST", &manifest_bytes)?;

        // The previous checkpoint (if any) is now superseded; clean it up. Also catches any
        // other stray/orphaned directories, same as `open`'s own GC.
        self.gc_orphans()?;

        Ok(next_id)
    }

    /// Loads the checkpoint `MANIFEST` currently points at, reconstructing a real
    /// [`Snapshot`] (via [`WorkingSnapshot`] -> `publish`, exactly the same lifecycle a
    /// live [`nodus_core::snapshot::Database::commit`] goes through). Returns `Ok(None)` if
    /// no checkpoint has ever been saved to this store (no `MANIFEST` yet).
    pub fn load(&self, ctx: &Context) -> Result<Option<LoadedCheckpoint>> {
        self.load_with_limit(ctx, crate::recovery::MemoryLimit::default())
    }

    /// [`Self::load`] with an explicit memory bound (T-083). No single checkpoint file may
    /// exceed `limit` bytes, and no length prefix inside one may claim more bytes than that
    /// file actually has. A mutated checkpoint therefore produces a typed
    /// [`CheckpointError`] -- `BadMagic`, `UnsupportedVersion`, `Corrupt`, `TooLarge` or
    /// `Io` -- and never a panic, a hang, or an unbounded allocation.
    pub fn load_with_limit(
        &self,
        ctx: &Context,
        limit: crate::recovery::MemoryLimit,
    ) -> Result<Option<LoadedCheckpoint>> {
        let _lock = self.lock(true)?;
        self.validate_snap_root()?;
        let limit = limit.0;
        let Some(manifest) = self.read_manifest()? else {
            return Ok(None);
        };
        let dir = self.snap_dir(manifest.snapshot_id);
        let catalog = read_catalog(&dir.join("catalog"), limit)?;
        validate_catalog_files(&dir, &catalog)?;
        let (vertex_allocator, edge_allocator) = read_generations(&dir.join("generations"), limit)?;
        let v_slots = vertex_allocator.slot_count() as u64;
        let e_slots = edge_allocator.slot_count() as u64;

        let mut working = WorkingSnapshot::empty();
        *working.vertex_allocator_mut() = vertex_allocator;
        *working.edge_allocator_mut() = edge_allocator;

        for entry in &catalog.structural {
            let cap = checked_capacity(&format!("structural {:?}", entry.name), entry.capacity, v_slots)?;
            let (ap, ai) = read_bool_matrix(
                &dir.join("rel").join(format!("{}.grbmat", entry.name)),
                cap,
                cap,
                limit,
            )?;
            let rel = WorkingStructuralRelation::from_csr(cap, &ap, &ai, 1)?;
            working.insert_working_structural(entry.name.clone(), rel)?;
        }

        for entry in &catalog.identified {
            let cap = checked_capacity(&format!("identified {:?}", entry.name), entry.capacity, v_slots)?;
            let triples = read_identified_matrix(
                &dir.join("rel").join(format!("{}.idmat", entry.name)),
                cap,
                limit,
            )?;
            let rel = IdentifiedRelation::from_edges(ctx, cap, triples)?;
            working.insert_identified(entry.name.clone(), rel)?;
        }

        for entry in &catalog.hyper {
            let vcap = checked_capacity(
                &format!("hyper {:?} vertex", entry.name),
                entry.vertex_capacity,
                v_slots,
            )?;
            let ecap = checked_capacity(
                &format!("hyper {:?} edge", entry.name),
                entry.edge_capacity,
                e_slots,
            )?;
            let role_refs: Vec<&str> = entry.roles.iter().map(String::as_str).collect();
            let mut rel = WorkingHyperRelation::new_empty(&role_refs, vcap, ecap)?;
            for role in &entry.roles {
                let (ap, ai) = read_bool_matrix(
                    &dir.join("inc").join(format!("{}__{}.grbmat", entry.name, role)),
                    vcap,
                    ecap,
                    limit,
                )?;
                rel.restore_role_csr(role, &ap, &ai, 1)?;
            }
            working.insert_working_hyper(entry.name.clone(), rel)?;
        }

        for name in &catalog.columns {
            let column = read_column(&dir.join("col").join(format!("{name}.col")), v_slots, limit)?;
            working.insert_column(name.clone(), column)?;
        }

        let snapshot = working.publish(ctx)?;

        // `docs/design/05-persistence.md` §1's load pipeline ends in `Database::check()`, and
        // §4's recovery pipeline does too. T-082 made that step real, so run it: a checkpoint
        // whose files are individually well-formed but mutually inconsistent -- a `generations`
        // file that kills the edge slot an identified relation's side tables still name, a
        // matrix entry on a freed vertex -- is *silent wrong data*, which T-083 says the
        // loader must never return. Found by the mutation sweep (a one-byte splat in
        // `generations` produced exactly that), so this is the answer to it and not a
        // precaution. Cost is O(state), on a path that is already O(state).
        let report = snapshot.check();
        if !report.is_clean() {
            return Err(CheckpointError::Corrupt(format!(
                "the reconstructed snapshot fails Database::check():\n{report}"
            )));
        }

        Ok(Some(LoadedCheckpoint {
            snapshot_id: manifest.snapshot_id,
            watermark_txn_id: manifest.watermark_txn_id,
            snapshot,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nodus_core::id::VertexId;
    use nodus_core::{HyperRelation, StructuralRelation};
    use nodus_core::snapshot::Database;

    fn temp_dir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "nodus-store-checkpoint-test-{}-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            n
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn bool_csr_loader_rejects_malformed_and_unsorted_rows() {
        let dir = temp_dir("malformed-csr");
        let path = dir.join("matrix.grbmat");
        for (ap, ai) in [
            (vec![1, 1], vec![]),
            (vec![0, 3], vec![0, 1]),
            (vec![0, 2], vec![2, 1]),
            (vec![0, 2], vec![1, 1]),
            (vec![0, 1], vec![3]),
            (vec![0, 1, 1], vec![0]),
        ] {
            let mut bytes = Vec::new();
            write_header(&mut bytes, MAGIC_BOOL_MATRIX, FORMAT_VERSION).unwrap();
            write_u64(&mut bytes, 1).unwrap();
            write_u64_vec(&mut bytes, &ap).unwrap();
            write_u64_vec(&mut bytes, &ai).unwrap();
            if path.exists() {
                fs::remove_file(&path).unwrap();
            }
            write_checked_stream(&path, |w| w.write_all(&bytes)).unwrap();
            assert!(matches!(read_bool_matrix(&path, 1, 3, 1 << 20), Err(CheckpointError::Corrupt(_))));
        }
        fs::remove_file(&path).unwrap();
        let mut bytes = Vec::new();
        write_header(&mut bytes, MAGIC_BOOL_MATRIX, FORMAT_VERSION).unwrap();
        write_u64(&mut bytes, 1).unwrap();
        write_u64_vec(&mut bytes, &[0, 2]).unwrap();
        write_u64_vec(&mut bytes, &[0, 2]).unwrap();
        write_checked_stream(&path, |w| w.write_all(&bytes)).unwrap();
        assert_eq!(read_bool_matrix(&path, 1, 3, 1 << 20).unwrap(), (vec![0, 2], vec![0, 2]));
        fs::remove_dir_all(dir).unwrap();
    }

    /// Builds a small, non-trivial database: a structural relation, an identified relation
    /// (with a genuine parallel edge), a two-role hyper-relation, and a couple of property
    /// columns of different types -- enough surface for a real oracle-differential
    /// save/load comparison, not just "it loads without error".
    fn build_sample_database() -> (Database, Vec<VertexId>) {
        build_sample_database_with(Database::new())
    }

    fn build_sample_database_with(db: Database) -> (Database, Vec<VertexId>) {
        let ctx = Context::new();

        db.commit(|snap| {
            snap.insert_structural("knows", StructuralRelation::new(&ctx).unwrap())?;
            snap.insert_identified("sent", IdentifiedRelation::new(&ctx).unwrap())?;
            snap.insert_hyper(
                "meeting",
                HyperRelation::new(&ctx, &["organizer", "attendee"]).unwrap(),
            )?;
            snap.insert_column("age", Column::new())?;
            snap.insert_column("nickname", Column::new())?;
            Ok(())
        })
        .unwrap();

        let mut ids = Vec::new();
        db.commit(|snap| {
            for _ in 0..6 {
                ids.push(snap.vertex_allocator_mut().allocate_id());
            }
            Ok(())
        })
        .unwrap();

        db.commit(|snap| {
            let verts = snap.vertex_allocator().clone();
            snap.structural_mut("knows").unwrap().add_edge(&verts, ids[0], ids[1]).unwrap();
            snap.structural_mut("knows").unwrap().add_edge(&verts, ids[1], ids[2]).unwrap();
            snap.structural_mut("knows").unwrap().add_edge(&verts, ids[0], ids[2]).unwrap();

            let mut edges = snap.edge_allocator().clone();
            let e1 = snap
                .identified_mut("sent")
                .unwrap()
                .add_edge(&verts, &mut edges, ids[0], ids[1])
                .unwrap();
            let e2 = snap
                .identified_mut("sent")
                .unwrap()
                .add_edge(&verts, &mut edges, ids[0], ids[1]) // parallel edge, same pair
                .unwrap();
            assert_ne!(e1, e2);
            *snap.edge_allocator_mut() = edges;

            let mut edges = snap.edge_allocator().clone();
            let meeting = snap.hyper_mut("meeting").unwrap().create_hyperedge(&mut edges).unwrap();
            snap.hyper_mut("meeting")
                .unwrap()
                .add_member(&verts, &edges, meeting, "organizer", ids[3])
                .unwrap();
            snap.hyper_mut("meeting")
                .unwrap()
                .add_member(&verts, &edges, meeting, "attendee", ids[4])
                .unwrap();
            snap.hyper_mut("meeting")
                .unwrap()
                .add_member(&verts, &edges, meeting, "attendee", ids[5])
                .unwrap();
            *snap.edge_allocator_mut() = edges;

            snap.column_mut("age")
                .unwrap()
                .set(verts.resolve(ids[0]).unwrap(), Value::I64(30));
            snap.column_mut("age")
                .unwrap()
                .set(verts.resolve(ids[1]).unwrap(), Value::I64(41));
            snap.column_mut("nickname").unwrap().set(
                verts.resolve(ids[2]).unwrap(),
                Value::String("robin".to_string()),
            );

            Ok(())
        })
        .unwrap();

        // T-082's `--check` pass on the fixture itself: if a helper ever builds a database
        // that is already structurally invalid, every test built on it is measuring nothing.
        db.check().assert_clean();

        (db, ids)
    }

    /// Compares a freshly-loaded snapshot against the original database's live snapshot
    /// (the oracle) across every entity this session's other checkpoint-adjacent modules use
    /// as their own correctness bar: same edges, same parallel-edge ids, same hyper-relation
    /// memberships, same column values, same slot-allocator generation state.
    fn assert_equivalent(original: &Snapshot, loaded: &Snapshot, ids: &[VertexId]) {
        // T-082: both sides must be structurally valid before any field-by-field comparison
        // is meaningful. (`CheckpointStore::load` also refuses a non-clean reconstruction, so
        // this is belt-and-braces on the `loaded` side and the real check on the `original`.)
        original.check().assert_clean();
        loaded.check().assert_clean();
        assert_eq!(loaded.epoch(), 1);
        for (_, relation) in loaded.structural_iter() {
            assert_eq!(relation.levels().len(), 1);
            assert_eq!(relation.levels()[0].epoch(), 1);
            assert!(relation.levels()[0].tombstones().is_none());
        }
        for (_, relation) in loaded.hyper_iter() {
            for role in relation.roles() {
                let levels = relation.role_levels(role).unwrap();
                assert_eq!(levels.len(), 1);
                assert_eq!(levels[0].epoch(), 1);
                assert!(levels[0].tombstones().is_none());
            }
        }

        let verts = original.vertex_allocator();
        let loaded_verts = loaded.vertex_allocator();
        assert_eq!(verts.slot_count(), loaded_verts.slot_count());
        assert_eq!(verts.gens(), loaded_verts.gens());
        assert_eq!(verts.free_list(), loaded_verts.free_list());

        let edges = original.edge_allocator();
        let loaded_edges = loaded.edge_allocator();
        assert_eq!(edges.gens(), loaded_edges.gens());
        assert_eq!(edges.free_list(), loaded_edges.free_list());

        let knows = original.structural("knows").unwrap();
        let loaded_knows = loaded.structural("knows").unwrap();
        for &a in ids {
            for &b in ids {
                assert_eq!(
                    knows.has_edge(verts, a, b).unwrap(),
                    loaded_knows.has_edge(loaded_verts, a, b).unwrap(),
                    "knows.has_edge({a:?},{b:?}) mismatch"
                );
            }
            assert_eq!(
                knows.degree_out(verts, a).unwrap(),
                loaded_knows.degree_out(loaded_verts, a).unwrap()
            );
        }

        let sent = original.identified("sent").unwrap();
        let loaded_sent = loaded.identified("sent").unwrap();
        let mut original_edges: Vec<_> = sent.edges_between(verts, ids[0], ids[1]).unwrap();
        let mut loaded_edges_between: Vec<_> = loaded_sent.edges_between(loaded_verts, ids[0], ids[1]).unwrap();
        original_edges.sort();
        loaded_edges_between.sort();
        assert_eq!(original_edges, loaded_edges_between);
        assert_eq!(original_edges.len(), 2, "sanity: the parallel edge must round-trip");

        let meeting = original.hyper("meeting").unwrap();
        let loaded_meeting = loaded.hyper("meeting").unwrap();
        assert_eq!(
            meeting.roles().collect::<Vec<_>>(),
            loaded_meeting.roles().collect::<Vec<_>>()
        );
        // Find the meeting hyperedge via the organizer's incident list (only one exists).
        let organizer_incident = meeting.incident(verts, edges, ids[3], "organizer").unwrap();
        assert_eq!(organizer_incident.len(), 1);
        let meeting_edge = organizer_incident[0];
        let loaded_organizer_incident = loaded_meeting
            .incident(loaded_verts, loaded_edges, ids[3], "organizer")
            .unwrap();
        assert_eq!(loaded_organizer_incident, vec![meeting_edge]);
        let mut original_attendees = meeting.members(verts, edges, meeting_edge, "attendee").unwrap();
        let mut loaded_attendees = loaded_meeting
            .members(loaded_verts, loaded_edges, meeting_edge, "attendee")
            .unwrap();
        original_attendees.sort();
        loaded_attendees.sort();
        assert_eq!(original_attendees, loaded_attendees);
        assert_eq!(original_attendees, vec![ids[4], ids[5]]);

        let age = original.column("age").unwrap();
        let loaded_age = loaded.column("age").unwrap();
        let slot0 = verts.resolve(ids[0]).unwrap();
        let slot1 = verts.resolve(ids[1]).unwrap();
        let slot2 = verts.resolve(ids[2]).unwrap();
        let loaded_slot0 = loaded_verts.resolve(ids[0]).unwrap();
        let loaded_slot1 = loaded_verts.resolve(ids[1]).unwrap();
        let loaded_slot2 = loaded_verts.resolve(ids[2]).unwrap();
        assert_eq!(age.get(slot0), Some(Value::I64(30)));
        assert_eq!(age.get(slot0), loaded_age.get(loaded_slot0));
        assert_eq!(age.get(slot1), loaded_age.get(loaded_slot1));
        assert_eq!(age.get(slot2), None);
        assert_eq!(age.get(slot2), loaded_age.get(loaded_slot2));

        let nickname = original.column("nickname").unwrap();
        let loaded_nickname = loaded.column("nickname").unwrap();
        assert_eq!(nickname.get(slot2), Some(Value::String("robin".to_string())));
        assert_eq!(nickname.get(slot2), loaded_nickname.get(loaded_slot2));
    }

    #[test]
    fn save_then_load_round_trips_an_equivalent_snapshot() {
        let (db, ids) = build_sample_database();
        let original = db.read();

        let dir = temp_dir("roundtrip");
        let store = CheckpointStore::open(&dir).unwrap();
        let saved_id = store.save(&original, 42).unwrap();
        assert_eq!(saved_id, 0);

        let ctx = Context::new();
        let loaded = store.load(&ctx).unwrap().expect("a checkpoint was just saved");
        assert_eq!(loaded.snapshot_id(), 0);
        assert_eq!(loaded.watermark_txn_id(), 42);

        assert_equivalent(&original, loaded.snapshot(), &ids);
    }

    #[test]
    fn checked_writer_hashes_only_bytes_accepted_by_short_writes() {
        struct ShortWriter(Vec<u8>);
        impl Write for ShortWriter {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                let n = bytes.len().min(3);
                self.0.extend_from_slice(&bytes[..n]);
                Ok(n)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let body = b"a checksum must count short writes exactly once";
        let mut checked = CheckedWriter {
            inner: ShortWriter(Vec::new()),
            crc: crate::crc32c::Crc32c::new(),
        };
        checked.write_all(body).unwrap();
        assert_eq!(checked.inner.0, body);
        assert_eq!(checked.crc.finish(), crate::crc32c::crc32c(body));
    }

    fn append_test_crc(body: &mut Vec<u8>) {
        let crc = crate::crc32c::crc32c(body);
        body.extend_from_slice(&crc.to_le_bytes());
    }

    fn assert_legacy_bool_bytes(path: &Path, nrows: u64, pairs: Vec<(u64, u64)>) {
        let (ap, ai) = build_csr(nrows, pairs);
        let mut expected = Vec::new();
        write_header(&mut expected, MAGIC_BOOL_MATRIX, FORMAT_VERSION).unwrap();
        write_u64(&mut expected, nrows).unwrap();
        write_u64_vec(&mut expected, &ap).unwrap();
        write_u64_vec(&mut expected, &ai).unwrap();
        append_test_crc(&mut expected);
        assert_eq!(fs::read(path).unwrap(), expected, "{path:?}");
    }

    /// **D-15'/D-16' Stage 2: a checkpoint is a full compaction.** The same sample database
    /// built under `SizeTiered { fanout: 1, min_levels: 8 }` (adjacent levels merge only as a
    /// run of eight exactly-equal sizes, so nothing merges here), then pushed through several
    /// more commits that add *and delete* across all three kinds -- so at save time relations
    /// hold several live levels, some carrying tombstones that shadow entries an older level
    /// still physically holds. The checkpoint must store the newest-wins merged view: loading
    /// it yields an equivalent snapshot with exactly one tombstone-free level per relation /
    /// role, under the unchanged `FORMAT_VERSION`.
    #[test]
    fn save_then_load_round_trips_under_size_tiered_with_several_live_levels() {
        use nodus_core::level::CompactionPolicy;
        let (db, ids) = build_sample_database_with(Database::with_policy(CompactionPolicy::SizeTiered { fanout: 1, min_levels: 8 }));
        // More commits: adds and deletes that must be resolved newest-wins at save time.
        db.commit(|snap| {
            let verts = snap.vertex_allocator().clone();
            let knows = snap.structural_mut("knows").unwrap();
            knows.add_edge(&verts, ids[2], ids[3]).unwrap();
            knows.add_edge(&verts, ids[3], ids[4]).unwrap();
            Ok(())
        })
        .unwrap();
        db.commit(|snap| {
            let verts = snap.vertex_allocator().clone();
            let edges = snap.edge_allocator().clone();
            // Delete an edge the oldest level holds (structural), one of the two parallel
            // edges (identified: representative changes, matrix cell overridden), and a
            // membership (hyper: a tombstone in the attendee role).
            assert!(snap.structural_mut("knows").unwrap().remove_edge(&verts, ids[0], ids[2]).unwrap());
            let sent = snap.identified_mut("sent").unwrap();
            let both = sent.edges_between(&verts, ids[0], ids[1]).unwrap();
            assert_eq!(both.len(), 2);
            assert!(sent.remove_edge(&verts, ids[0], ids[1], both[1]).unwrap());
            let meeting = snap.hyper_mut("meeting").unwrap();
            let m = meeting.incident(&verts, &edges, ids[3], "organizer").unwrap()[0];
            assert!(meeting.remove_member(&verts, &edges, m, "attendee", ids[5]).unwrap());
            Ok(())
        })
        .unwrap();
        db.commit(|snap| {
            let verts = snap.vertex_allocator().clone();
            let edges = snap.edge_allocator().clone();
            snap.structural_mut("knows").unwrap().add_edge(&verts, ids[4], ids[0]).unwrap();
            let meeting = snap.hyper_mut("meeting").unwrap();
            let m = meeting.incident(&verts, &edges, ids[3], "organizer").unwrap()[0];
            meeting.add_member(&verts, &edges, m, "attendee", ids[2]).unwrap();
            Ok(())
        })
        .unwrap();

        let original = db.read();
        let knows = original.structural("knows").unwrap();
        assert!(knows.levels().len() >= 4, "several live levels at save time, got {}", knows.levels().len());
        assert!(knows.levels().iter().any(|l| l.tombstones().is_some()), "a live level carries a tombstone");
        assert!(original.identified("sent").unwrap().levels().len() >= 2);
        assert!(original.hyper("meeting").unwrap().role_levels("attendee").unwrap().len() >= 3);
        // The shadowed entries are still physically in the oldest levels.
        let verts = original.vertex_allocator();
        let (i0, i2) = (verts.resolve(ids[0]).unwrap().index(), verts.resolve(ids[2]).unwrap().index());
        assert!(knows.levels().last().unwrap().adds_contains(i0, i2));
        assert!(!knows.has_edge(verts, ids[0], ids[2]).unwrap());

        let dir = temp_dir("roundtrip-tiered");
        let store = CheckpointStore::open(&dir).unwrap();
        store.save(&original, 7).unwrap();
        // The streaming writer preserves every v2 byte, including its CRC trailer,
        // against the former pair-list/CSR encoder with real tombstones and roles.
        let saved = store.snap_dir(0);
        for (name, rel) in original.structural_iter() {
            assert_legacy_bool_bytes(
                &saved.join("rel").join(format!("{name}.grbmat")),
                rel.capacity(),
                rel.entries(),
            );
        }
        for (name, rel) in original.hyper_iter() {
            for role in rel.roles() {
                assert_legacy_bool_bytes(
                    &saved.join("inc").join(format!("{name}__{role}.grbmat")),
                    rel.vertex_capacity(),
                    rel.role_entries(role).unwrap(),
                );
            }
        }
        for (name, rel) in original.identified_iter() {
            let triples: Vec<_> = rel.edges().collect();
            let mut expected = Vec::new();
            write_header(&mut expected, MAGIC_IDENTIFIED, FORMAT_VERSION).unwrap();
            write_u64(&mut expected, triples.len() as u64).unwrap();
            for (s, t, e) in triples {
                write_u64(&mut expected, s).unwrap();
                write_u64(&mut expected, t).unwrap();
                write_u64(&mut expected, e.to_raw()).unwrap();
            }
            append_test_crc(&mut expected);
            assert_eq!(
                fs::read(saved.join("rel").join(format!("{name}.idmat"))).unwrap(),
                expected
            );
        }
        for (name, column) in original.column_iter() {
            let entries: Vec<_> = column.iter_entries().collect();
            let mut expected = Vec::new();
            write_header(&mut expected, MAGIC_COLUMN, FORMAT_VERSION).unwrap();
            write_u64(&mut expected, entries.len() as u64).unwrap();
            for (idx, value) in entries {
                write_u64(&mut expected, idx).unwrap();
                write_value(&mut expected, &value).unwrap();
            }
            append_test_crc(&mut expected);
            assert_eq!(
                fs::read(saved.join("col").join(format!("{name}.col"))).unwrap(),
                expected
            );
        }

        let ctx = Context::new();
        let loaded = store.load(&ctx).unwrap().expect("a checkpoint was just saved");
        let snap = loaded.snapshot();

        // One tombstone-free level per relation/role after load: the checkpoint held the
        // merged view.
        assert_eq!(snap.structural("knows").unwrap().levels().len(), 1);
        assert!(snap.structural("knows").unwrap().levels()[0].tombstones().is_none());
        assert_eq!(snap.identified("sent").unwrap().levels().len(), 1);
        for role in ["organizer", "attendee"] {
            let levels = snap.hyper("meeting").unwrap().role_levels(role).unwrap();
            assert_eq!(levels.len(), 1, "{role}");
            assert!(levels[0].tombstones().is_none(), "{role}");
        }

        // Equivalent to the multi-level original across every accessor the shared oracle
        // checks, plus the entries this test changed after the shared builder ran.
        let lv = snap.vertex_allocator();
        let le = snap.edge_allocator();
        let lknows = snap.structural("knows").unwrap();
        for &a in &ids {
            for &b in &ids {
                assert_eq!(knows.has_edge(verts, a, b).unwrap(), lknows.has_edge(lv, a, b).unwrap(), "has_edge({a:?},{b:?})");
            }
            let mut o = knows.neighbours_in(verts, a).unwrap();
            let mut l = lknows.neighbours_in(lv, a).unwrap();
            o.sort();
            l.sort();
            assert_eq!(o, l, "neighbours_in({a:?})");
            assert_eq!(knows.neighbours_out(verts, a).unwrap(), lknows.neighbours_out(lv, a).unwrap(), "neighbours_out({a:?})");
        }
        assert!(!lknows.has_edge(lv, ids[0], ids[2]).unwrap(), "the deleted edge stays deleted through the checkpoint");
        assert!(lknows.has_edge(lv, ids[4], ids[0]).unwrap());
        assert_eq!(knows.entries(), lknows.entries());

        let sent = original.identified("sent").unwrap();
        let lsent = snap.identified("sent").unwrap();
        assert_eq!(sent.edges_between(verts, ids[0], ids[1]).unwrap(), lsent.edges_between(lv, ids[0], ids[1]).unwrap());
        assert_eq!(lsent.edges_between(lv, ids[0], ids[1]).unwrap().len(), 1);
        assert_eq!(sent.representative(verts, ids[0], ids[1]).unwrap(), lsent.matrix_representative(lv, ids[0], ids[1]).unwrap());

        let meeting = original.hyper("meeting").unwrap();
        let lmeeting = snap.hyper("meeting").unwrap();
        let m = meeting.incident(verts, original.edge_allocator(), ids[3], "organizer").unwrap()[0];
        assert_eq!(lmeeting.incident(lv, le, ids[3], "organizer").unwrap(), vec![m]);
        let mut att = meeting.members(verts, original.edge_allocator(), m, "attendee").unwrap();
        let mut latt = lmeeting.members(lv, le, m, "attendee").unwrap();
        att.sort();
        latt.sort();
        assert_eq!(att, latt);
        assert_eq!(latt, vec![ids[2], ids[4]], "ids[5] removed, ids[2] added, across levels");
        for role in ["organizer", "attendee"] {
            assert_eq!(meeting.role_entries(role), lmeeting.role_entries(role), "{role} entries");
        }
    }

    #[test]
    fn unsafe_names_and_filename_collisions_fail_before_save_changes_any_files() {
        let dir = temp_dir("unsafe-names");
        let store = CheckpointStore::open(&dir).unwrap();
        store.save(&Snapshot::empty(), 0).unwrap();
        let before = fs::read(dir.join("MANIFEST")).unwrap();
        let outside = dir.with_file_name(format!("{}-outside.grbmat", dir.file_name().unwrap().to_str().unwrap()));
        fs::write(&outside, b"outside sentinel").unwrap();
        let absolute = outside.with_extension("").to_string_lossy().into_owned();
        let traversal = format!("../../../../{}", outside.file_stem().unwrap().to_str().unwrap());
        let ctx = Context::new();
        for scenario in 0..7 {
            let db = Database::new();
            db.commit(|w| {
                match scenario {
                    0 => w.insert_structural(&absolute, StructuralRelation::new(&ctx).unwrap())?,
                    1 => w.insert_structural(&traversal, StructuralRelation::new(&ctx).unwrap())?,
                    2 => w.insert_column("../bad", Column::new())?,
                    3 => w.insert_identified("..\\bad", IdentifiedRelation::new(&ctx).unwrap())?,
                    4 => w.insert_hyper("hyper", HyperRelation::new(&ctx, &["../role"]).unwrap())?,
                    5 => {
                        w.insert_hyper("a__b", HyperRelation::new(&ctx, &["c"]).unwrap())?;
                        w.insert_hyper("a", HyperRelation::new(&ctx, &["b__c"]).unwrap())?;
                    }
                    _ => {
                        w.insert_structural("Case", StructuralRelation::new(&ctx).unwrap())?;
                        w.insert_structural("case", StructuralRelation::new(&ctx).unwrap())?;
                    }
                }
                Ok(())
            }).unwrap();
            assert!(matches!(store.save(&db.read(), 1), Err(CheckpointError::Corrupt(_))), "scenario {scenario}");
            assert_eq!(fs::read(dir.join("MANIFEST")).unwrap(), before);
            assert!(!dir.join("snap/1").exists(), "preflight must precede checkpoint creation");
            assert_eq!(fs::read(&outside).unwrap(), b"outside sentinel");
        }
        fs::remove_file(outside).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_snap_root_cannot_escape_store_gc_or_save() {
        let outside = temp_dir("outside-snap");
        fs::create_dir(outside.join("0")).unwrap();
        fs::write(outside.join("0/sentinel"), b"keep").unwrap();
        let dir = temp_dir("symlink-snap");
        let store = CheckpointStore::open(&dir).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("snap")).unwrap();
        assert!(matches!(CheckpointStore::open(&dir), Err(CheckpointError::Corrupt(_))));
        assert!(matches!(store.save(&Snapshot::empty(), 0), Err(CheckpointError::Corrupt(_))));
        assert!(matches!(store.load(&Context::new()), Err(CheckpointError::Corrupt(_))));
        assert_eq!(fs::read(outside.join("0/sentinel")).unwrap(), b"keep");
    }

    #[cfg(unix)]
    #[test]
    fn catalog_objects_cannot_alias_or_follow_symlinks() {
        let ctx = Context::new();
        let db = Database::new();
        db.commit(|w| {
            w.insert_structural("first", StructuralRelation::new(&ctx).unwrap())?;
            w.insert_structural("second", StructuralRelation::new(&ctx).unwrap())?;
            Ok(())
        }).unwrap();
        for symlink in [false, true] {
            let dir = temp_dir("object-alias");
            let store = CheckpointStore::open(&dir).unwrap();
            store.save(&db.read(), 0).unwrap();
            let first = dir.join("snap/0/rel/first.grbmat");
            let second = dir.join("snap/0/rel/second.grbmat");
            fs::remove_file(&second).unwrap();
            if symlink { std::os::unix::fs::symlink(&first, &second).unwrap(); }
            else { fs::hard_link(&first, &second).unwrap(); }
            assert!(matches!(store.load(&ctx), Err(CheckpointError::Corrupt(_))));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn unicode_filename_alias_cannot_overwrite_data_or_publish_a_checkpoint() {
        let dir = temp_dir("unicode-alias");
        let store = CheckpointStore::open(&dir).unwrap();
        store.save(&Snapshot::empty(), 0).unwrap();
        let before = fs::read(dir.join("MANIFEST")).unwrap();
        let composed = "\u{00e9}";
        let decomposed = "e\u{301}";
        let probe = dir.join(composed);
        fs::write(&probe, b"probe").unwrap();
        let aliases = dir.join(decomposed).exists();
        fs::remove_file(probe).unwrap();
        let ctx = Context::new();
        let db = Database::new();
        db.commit(|w| {
            w.insert_structural(composed, StructuralRelation::new(&ctx).unwrap())?;
            w.insert_structural(decomposed, StructuralRelation::new(&ctx).unwrap())?;
            Ok(())
        }).unwrap();
        let result = store.save(&db.read(), 1);
        if aliases {
            assert!(matches!(result, Err(CheckpointError::Io(ref e)) if e.kind() == io::ErrorKind::AlreadyExists));
            assert_eq!(fs::read(dir.join("MANIFEST")).unwrap(), before);
            assert_eq!(store.load(&ctx).unwrap().unwrap().snapshot_id(), 0);
            // The failed checkpoint is unpublished; reopen removes it safely.
            CheckpointStore::open(&dir).unwrap();
            assert!(!dir.join("snap/1").exists());
            // A forged, CRC-valid catalog must not load one physical matrix twice.
            let base = dir.join("snap/0");
            fs::remove_file(base.join("catalog")).unwrap();
            let catalog = Catalog { structural: vec![
                StructuralEntry { name: composed.into(), capacity: 1 },
                StructuralEntry { name: decomposed.into(), capacity: 1 },
            ], ..Catalog::default() };
            write_catalog(&base.join("catalog"), &catalog).unwrap();
            write_bool_matrix(&base.join("rel").join(format!("{composed}.grbmat")), 1, &[]).unwrap();
            assert!(matches!(store.load(&ctx), Err(CheckpointError::Corrupt(_))));
        } else {
            // Filesystems with distinct spellings preserve both Unicode names.
            assert_eq!(result.unwrap(), 1);
            let loaded = store.load(&ctx).unwrap().unwrap();
            assert!(loaded.snapshot().structural(composed).is_some());
            assert!(loaded.snapshot().structural(decomposed).is_some());
        }
    }

    #[test]
    fn malicious_catalog_is_rejected_before_object_paths_are_read() {
        let dir = temp_dir("unsafe-catalog");
        let store = CheckpointStore::open(&dir).unwrap();
        store.save(&Snapshot::empty(), 0).unwrap();
        let ctx = Context::new();
        for catalog in [
            Catalog { columns: vec!["../../outside".into()], ..Catalog::default() },
            Catalog { structural: vec![StructuralEntry { name: "/outside".into(), capacity: 1 }], ..Catalog::default() },
            Catalog { hyper: vec![
                HyperEntry { name: "a__b".into(), roles: vec!["c".into()], vertex_capacity: 1, edge_capacity: 1 },
                HyperEntry { name: "a".into(), roles: vec!["b__c".into()], vertex_capacity: 1, edge_capacity: 1 },
            ], ..Catalog::default() },
        ] {
            // CRC-valid hostile catalog, without any corresponding object files.
            let path = dir.join("snap/0/catalog");
            fs::remove_file(&path).unwrap();
            write_catalog(&path, &catalog).unwrap();
            assert!(matches!(store.load(&ctx), Err(CheckpointError::Corrupt(_))));
        }
    }

    #[test]
    fn simultaneous_thread_saves_open_gc_and_loads_are_serialized() {
        let dir = temp_dir("concurrent-threads");
        CheckpointStore::open(&dir).unwrap().save(&Snapshot::empty(), 0).unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let dir = &dir;
                let barrier = barrier.clone();
                scope.spawn(move || {
                    let (db, _) = build_sample_database();
                    let ctx = Context::new();
                    barrier.wait();
                    for _ in 0..3 {
                        let store = CheckpointStore::open(dir).unwrap();
                        store.save(&db.read(), 7).unwrap();
                        let loaded = store.load(&ctx).unwrap().unwrap();
                        assert_eq!(loaded.watermark_txn_id(), 7);
                        assert_eq!(loaded.snapshot().structural_iter().count(), 1);
                    }
                });
            }
        });
        let store = CheckpointStore::open(&dir).unwrap();
        assert_eq!(store.load(&Context::new()).unwrap().unwrap().snapshot_id(), 12);
    }

    #[test]
    #[ignore = "helper launched by concurrent_checkpoint_processes"]
    fn concurrent_checkpoint_process_helper() {
        let Some(dir) = std::env::var_os("NODUS_CHECKPOINT_PROCESS_TEST") else { return };
        let (db, _) = build_sample_database();
        let ctx = Context::new();
        for _ in 0..3 {
            let store = CheckpointStore::open(&dir).unwrap();
            store.save(&db.read(), 7).unwrap();
            assert_eq!(store.load(&ctx).unwrap().unwrap().watermark_txn_id(), 7);
        }
    }

    #[test]
    fn concurrent_checkpoint_processes() {
        let dir = temp_dir("concurrent-processes");
        CheckpointStore::open(&dir).unwrap().save(&Snapshot::empty(), 7).unwrap();
        let mut children = Vec::new();
        for _ in 0..3 {
            children.push(std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "checkpoint::tests::concurrent_checkpoint_process_helper", "--ignored"])
                .env("NODUS_CHECKPOINT_PROCESS_TEST", &dir)
                .stdout(std::process::Stdio::null()).spawn().unwrap());
        }
        let ctx = Context::new();
        for _ in 0..20 {
            let store = CheckpointStore::open(&dir).unwrap();
            assert_eq!(store.load(&ctx).unwrap().unwrap().watermark_txn_id(), 7);
        }
        for mut child in children { assert!(child.wait().unwrap().success()); }
        let store = CheckpointStore::open(&dir).unwrap();
        assert_eq!(store.load(&ctx).unwrap().unwrap().snapshot_id(), 9);
    }

    #[test]
    fn load_on_a_never_saved_store_returns_none() {
        let dir = temp_dir("empty");
        let store = CheckpointStore::open(&dir).unwrap();
        let ctx = Context::new();
        assert!(store.load(&ctx).unwrap().is_none());
    }

    #[test]
    fn second_save_supersedes_the_first_and_gcs_it() {
        let (db, _ids) = build_sample_database();
        let dir = temp_dir("supersede");
        let store = CheckpointStore::open(&dir).unwrap();

        let first = store.save(&db.read(), 1).unwrap();
        assert!(dir.join("snap").join(first.to_string()).exists());

        db.commit(|snap| {
            let a = snap.vertex_allocator_mut().allocate_id();
            let b = snap.vertex_allocator_mut().allocate_id();
            let verts = snap.vertex_allocator().clone();
            snap.structural_mut("knows").unwrap().add_edge(&verts, a, b).unwrap();
            Ok(())
        })
        .unwrap();

        let second = store.save(&db.read(), 2).unwrap();
        assert_eq!(second, first + 1);
        assert!(
            !dir.join("snap").join(first.to_string()).exists(),
            "the superseded checkpoint's directory must be GC'd"
        );
        assert!(dir.join("snap").join(second.to_string()).exists());

        let ctx = Context::new();
        let loaded = store.load(&ctx).unwrap().unwrap();
        assert_eq!(loaded.snapshot_id(), second);
        assert_eq!(loaded.watermark_txn_id(), 2);
    }

    /// The real test D-24 asks for: write two checkpoints, simulate a crash *before* the
    /// second's `MANIFEST` rename (an orphan `snap/<N>` directory left behind with no
    /// `MANIFEST` ever pointing at it), confirm `open()` cleans it up.
    #[test]
    fn checkpoint_open_deletes_an_orphaned_checkpoint_dir() {
        let (db, _ids) = build_sample_database();
        let dir = temp_dir("orphan");

        let first_id = {
            let store = CheckpointStore::open(&dir).unwrap();
            store.save(&db.read(), 1).unwrap()
        };

        // Simulate a crash between writing a second checkpoint's files and renaming
        // MANIFEST to point at it: write the files directly (bypassing `save`, which would
        // also perform the rename), leaving MANIFEST still pointing at `first_id`.
        let orphan_id = first_id + 1;
        let orphan_dir = dir.join("snap").join(orphan_id.to_string());
        fs::create_dir_all(orphan_dir.join("rel")).unwrap();
        fs::write(orphan_dir.join("catalog"), b"not a real catalog file, just needs to exist").unwrap();
        assert!(orphan_dir.exists());
        assert!(dir.join("snap").join(first_id.to_string()).exists());

        // Reopening the store must GC the orphan without disturbing the real, referenced
        // checkpoint.
        let store = CheckpointStore::open(&dir).unwrap();
        assert!(!orphan_dir.exists(), "orphaned checkpoint dir must be deleted on open");
        assert!(
            dir.join("snap").join(first_id.to_string()).exists(),
            "the checkpoint MANIFEST actually references must survive GC"
        );

        let ctx = Context::new();
        let loaded = store.load(&ctx).unwrap().unwrap();
        assert_eq!(loaded.snapshot_id(), first_id);
    }

    #[test]
    fn loading_a_bad_magic_file_is_a_clear_error_not_a_panic() {
        let (db, _ids) = build_sample_database();
        let dir = temp_dir("badmagic");
        let store = CheckpointStore::open(&dir).unwrap();
        let id = store.save(&db.read(), 0).unwrap();

        let catalog_path = dir.join("snap").join(id.to_string()).join("catalog");
        fs::write(&catalog_path, b"XXXXnonsense").unwrap();

        let ctx = Context::new();
        let err = store.load(&ctx).unwrap_err();
        assert!(matches!(err, CheckpointError::BadMagic { .. }), "got {err:?} instead");
    }

    #[test]
    fn loading_an_unknown_format_version_is_a_clear_error_not_a_guess() {
        let (db, _ids) = build_sample_database();
        let dir = temp_dir("badversion");
        let store = CheckpointStore::open(&dir).unwrap();
        let id = store.save(&db.read(), 0).unwrap();

        let catalog_path = dir.join("snap").join(id.to_string()).join("catalog");
        let mut bytes = fs::read(&catalog_path).unwrap();
        // Bytes 4..8 are the format version (little-endian u32); corrupt it to something
        // this build has never heard of.
        bytes[4..8].copy_from_slice(&999u32.to_le_bytes());
        fs::write(&catalog_path, bytes).unwrap();

        let ctx = Context::new();
        let err = store.load(&ctx).unwrap_err();
        match err {
            CheckpointError::UnsupportedVersion { found, max_known } => {
                assert_eq!(found, 999);
                assert_eq!(max_known, FORMAT_VERSION);
            }
            other => panic!("expected UnsupportedVersion, got {other:?}"),
        }
    }

    #[test]
    fn empty_snapshot_round_trips_to_an_empty_snapshot() {
        let db = Database::new();
        let dir = temp_dir("empty-db");
        let store = CheckpointStore::open(&dir).unwrap();
        store.save(&db.read(), 0).unwrap();

        let ctx = Context::new();
        let loaded = store.load(&ctx).unwrap().unwrap();
        assert_eq!(loaded.snapshot().vertex_allocator().slot_count(), 0);
        assert_eq!(loaded.snapshot().edge_allocator().slot_count(), 0);
        assert!(loaded.snapshot().structural_iter().next().is_none());
        assert!(loaded.snapshot().column_iter().next().is_none());
    }

    /// Integration test for D-26's extension point: a checkpoint's own
    /// [`LoadedCheckpoint::watermark_txn_id`] feeds directly into
    /// [`crate::recovery::RecoveryPlan::from_checkpoint`] to recover starting from a real
    /// checkpoint rather than only [`crate::recovery::RecoveryPlan::from_empty`].
    #[test]
    fn loaded_checkpoint_watermark_wires_into_recovery_plan_from_checkpoint() {
        use crate::log::{Log, LogConfig};
        use crate::recovery::{MemoryLimit, RecoveryPlan};

        let (db, _ids) = build_sample_database();
        let checkpoint_dir = temp_dir("recovery-checkpoint");
        let log_dir = temp_dir("recovery-log");

        // A log whose first two transactions (txn 1, 2) are exactly what's already reflected
        // in the checkpoint about to be taken, plus a third (txn 3) committed *after*.
        {
            let mut log = Log::open(&log_dir, LogConfig::default()).unwrap();
            log.append_transaction(1, &[b"already-checkpointed-1".to_vec()]).unwrap();
            log.append_transaction(2, &[b"already-checkpointed-2".to_vec()]).unwrap();
        }

        let store = CheckpointStore::open(&checkpoint_dir).unwrap();
        let watermark = 2;
        store.save(&db.read(), watermark).unwrap();

        {
            let mut log = Log::open(&log_dir, LogConfig::default()).unwrap();
            log.append_transaction(3, &[b"after-checkpoint".to_vec()]).unwrap();
        }

        let ctx = Context::new();
        let loaded = store.load(&ctx).unwrap().unwrap();
        assert_eq!(loaded.watermark_txn_id(), watermark);

        let log = Log::open(&log_dir, LogConfig::default()).unwrap();
        let plan = RecoveryPlan::from_checkpoint(loaded.watermark_txn_id(), &log, MemoryLimit::default()).unwrap();
        let bodies: Vec<&[u8]> = plan.records().iter().map(|r| r.body.as_slice()).collect();
        assert_eq!(
            bodies,
            vec![b"after-checkpoint".as_slice()],
            "only the transaction committed after the checkpoint's watermark should replay"
        );
    }

    // ---- crash injection (D-24 write protocol; docs/format.md section 12) ----

    use crate::ckpt_io::fault::{self, Op, Plan, Tear};

    #[derive(Clone, Copy, Debug)]
    enum Power {
        /// Process crash only: every completed step is visible.
        None,
        /// Power loss: files written but not fsynced are cut to half their length, and
        /// renames whose directory was not fsynced are undone.
        Truncate,
        /// Power loss: files written but not fsynced vanish, renames not fsynced are undone.
        Vanish,
    }

    fn apply_power_loss(state: &fault::State, power: Power) {
        match power {
            Power::None => {}
            Power::Truncate | Power::Vanish => {
                for p in &state.unsynced_files {
                    if let Ok(bytes) = fs::read(p) {
                        if matches!(power, Power::Vanish) {
                            fs::remove_file(p).unwrap();
                        } else {
                            fs::write(p, &bytes[..bytes.len() / 2]).unwrap();
                        }
                    }
                }
                for (dst, old) in state.pending_renames.iter().rev() {
                    match old {
                        Some(b) => fs::write(dst, b).unwrap(),
                        None => {
                            let _ = fs::remove_file(dst);
                        }
                    }
                }
            }
        }
    }

    /// Database after `extra` more vertices than the sample, so old and new checkpoints are
    /// distinguishable by slot count as well as by id/watermark.
    fn db_with_extra(db: &Database) {
        db.commit(|snap| {
            let a = snap.vertex_allocator_mut().allocate_id();
            let b = snap.vertex_allocator_mut().allocate_id();
            let verts = snap.vertex_allocator().clone();
            snap.structural_mut("knows").unwrap().add_edge(&verts, a, b).unwrap();
            Ok(())
        })
        .unwrap();
    }

    fn stray_entries(dir: &Path) -> Vec<String> {
        let mut v = Vec::new();
        for e in fs::read_dir(dir).unwrap() {
            let n = e.unwrap().file_name().to_string_lossy().into_owned();
            if n.starts_with(".MANIFEST.tmp-") {
                v.push(n);
            }
        }
        v
    }

    /// Crashes a save at every injectable step (and tears/empties the write at every write
    /// step, and applies both power-loss models), then checks the invariants.
    #[allow(clippy::needless_range_loop)]
    fn crash_matrix(with_baseline: bool) {
        let (db, _ids) = build_sample_database();
        let old_snap = db.read();
        let old_slots = old_snap.vertex_allocator().slot_count();
        db_with_extra(&db);
        let new_snap = db.read();
        let new_slots = new_snap.vertex_allocator().slot_count();
        assert!(new_slots > old_slots);

        let fresh = |tag: &str| -> (PathBuf, CheckpointStore, u64) {
            let dir = temp_dir(tag);
            let store = CheckpointStore::open(&dir).unwrap();
            let base_id = if with_baseline {
                store.save(&old_snap, 1).unwrap()
            } else {
                0
            };
            (dir, store, base_id)
        };

        // Trace a clean save to learn the step list.
        let (dir, store, _) = fresh("crash-trace");
        fault::install(None);
        store.save(&new_snap, 2).unwrap();
        let trace = fault::take();
        let steps = trace.trace.clone();
        assert_eq!(trace.steps, steps.len());
        assert!(
            trace.unsynced_files.is_empty() && trace.pending_renames.is_empty(),
            "a completed save must leave nothing un-fsynced: files {:?}, renames {:?}",
            trace.unsynced_files,
            trace.pending_renames
        );
        assert!(trace.unsynced_dirs.is_empty(), "unsynced dirs: {:?}", trace.unsynced_dirs);
        let _ = dir;

        // Protocol shape: every write is followed by its own fsync; the tail is
        // write(tmp), fsync(tmp), rename, sync_dir(root).
        for (i, (op, path)) in steps.iter().enumerate() {
            if *op == Op::Write {
                assert_eq!((steps[i + 1].0, &steps[i + 1].1), (Op::Fsync, path));
            }
        }
        let n = steps.len();
        let rename_idx = n - 2;
        assert_eq!(steps[rename_idx].0, Op::Rename);
        assert_eq!(steps[n - 1].0, Op::SyncDir);
        assert_eq!(steps[n - 3].0, Op::Fsync);
        assert_eq!(steps[n - 4].0, Op::Write);
        // Every directory that gained entries is fsynced before the MANIFEST is staged.
        let synced_before_manifest: Vec<&PathBuf> =
            steps[..n - 4].iter().filter(|(o, _)| *o == Op::SyncDir).map(|(_, p)| p).collect();
        assert_eq!(synced_before_manifest.len(), 6, "rel, inc, col, snap/N, snap, root");

        let mut cases = 0usize;
        let mut loaded_new = 0usize;
        let mut loaded_old = 0usize;
        let ctx = Context::new();
        for crash_at in 0..n {
            let is_write = steps[crash_at].0 == Op::Write;
            let tears: &[Tear] = if is_write { &[Tear::None, Tear::Half, Tear::Empty] } else { &[Tear::None] };
            for &tear in tears {
                for power in [Power::None, Power::Truncate, Power::Vanish] {
                    let (dir, store, base_id) = fresh("crash-case");
                    fault::install(Some(Plan { crash_at, tear }));
                    let r = store.save(&new_snap, 2);
                    let state = fault::take();
                    assert!(r.is_err(), "crash at step {crash_at} ({:?}) must fail the save", steps[crash_at]);
                    assert!(state.crashed);
                    drop(store);
                    apply_power_loss(&state, power);

                    // "Restart": reopen (runs orphan GC) and load.
                    let ctx_msg = format!("crash_at {crash_at} {:?} tear {tear:?} power {power:?}", steps[crash_at]);
                    let store = CheckpointStore::open(&dir).unwrap_or_else(|e| panic!("open failed: {e}; {ctx_msg}"));
                    let loaded = store.load(&ctx).unwrap_or_else(|e| panic!("load failed: {e}; {ctx_msg}"));
                    match loaded {
                        None => assert!(!with_baseline, "baseline checkpoint lost; {ctx_msg}"),
                        Some(l) => {
                            let report = l.snapshot().check();
                            assert!(report.is_clean(), "{report}; {ctx_msg}");
                            let slots = l.snapshot().vertex_allocator().slot_count();
                            if l.snapshot_id() == base_id && with_baseline {
                                assert_eq!((l.watermark_txn_id(), slots), (1, old_slots), "{ctx_msg}");
                                loaded_old += 1;
                            } else {
                                // The new checkpoint: it must be whole, and only reachable
                                // once the rename has happened.
                                assert_eq!(l.watermark_txn_id(), 2, "{ctx_msg}");
                                assert_eq!(slots, new_slots, "{ctx_msg}");
                                assert!(crash_at > rename_idx, "half-written checkpoint loaded; {ctx_msg}");
                                loaded_new += 1;
                            }
                        }
                    }
                    // Before the rename nothing may have published the new checkpoint.
                    if crash_at <= rename_idx {
                        assert!(
                            matches!(&loaded_state(&store, &ctx), Some(id) if with_baseline && *id == base_id)
                                || (!with_baseline && loaded_state(&store, &ctx).is_none()),
                            "{ctx_msg}"
                        );
                    }
                    // Orphan GC: only the live checkpoint's directory (or none) remains.
                    let live = store.read_manifest().unwrap().map(|m| m.snapshot_id);
                    let mut dirs: Vec<String> = fs::read_dir(dir.join("snap"))
                        .map(|rd| {
                            rd.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                                .collect()
                        })
                        .unwrap_or_default();
                    dirs.sort();
                    assert_eq!(dirs, live.map(|i| vec![i.to_string()]).unwrap_or_default(), "{ctx_msg}");
                    assert!(stray_entries(&dir).is_empty(), "{ctx_msg}");

                    // And the store is usable: a retry save succeeds and loads clean.
                    let id = store.save(&new_snap, 3).unwrap();
                    let l = store.load(&ctx).unwrap().unwrap();
                    assert_eq!((l.snapshot_id(), l.watermark_txn_id()), (id, 3), "{ctx_msg}");
                    assert!(l.snapshot().check().is_clean(), "{ctx_msg}");
                    cases += 1;
                }
            }
        }
        // Sanity that the matrix actually exercised both outcomes where possible.
        assert!(loaded_old > 0 || !with_baseline);
        assert!(loaded_new > 0, "crash after the rename must load the new checkpoint");
        eprintln!("[crash] baseline={with_baseline}: {n} steps, {cases} cases, old={loaded_old} new={loaded_new}");
    }

    fn loaded_state(store: &CheckpointStore, ctx: &Context) -> Option<u64> {
        store.load(ctx).unwrap().map(|l| l.snapshot_id())
    }

    #[test]
    fn crash_at_every_step_of_a_save_over_an_existing_checkpoint() {
        crash_matrix(true);
    }

    #[test]
    fn crash_at_every_step_of_the_first_save() {
        crash_matrix(false);
    }

    #[test]
    fn open_removes_a_stale_staged_manifest() {
        let (db, _) = build_sample_database();
        let dir = temp_dir("stale-tmp");
        let store = CheckpointStore::open(&dir).unwrap();
        store.save(&db.read(), 1).unwrap();
        fs::write(dir.join(".MANIFEST.tmp-99999"), b"torn").unwrap();
        CheckpointStore::open(&dir).unwrap();
        assert!(stray_entries(&dir).is_empty());
    }
}
