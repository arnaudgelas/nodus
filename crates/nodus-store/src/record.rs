//! Log record format (D-23): length-prefixed, CRC32C-checked, typed, with `Begin`/`Commit`
//! transaction framing.
//!
//! # On-disk layout
//!
//! Each record is a self-describing, self-checksummed unit:
//!
//! ```text
//!  byte offset   size    field
//!  0             4       total_len (u32, little-endian)
//!  4             4       crc32c    (u32, little-endian)
//!  8             1       kind      (u8)
//!  9             total_len - 5   payload (kind-specific)
//! ```
//!
//! `total_len` covers everything *after* the length field itself, i.e.
//! `total_len = 4 (crc) + 1 (kind) + payload.len()`. A reader therefore needs exactly two
//! reads to pull a whole record off disk: 4 bytes to learn `total_len`, then `total_len`
//! more bytes. `crc32c` is computed over `kind ++ payload` (not over the length field or
//! itself), so a corrupted length prefix and a corrupted body are both caught: a bad length
//! either reads garbage that fails the CRC or runs past the available bytes (both handled by
//! [`crate::segment::scan_one`] as a torn record, never as a panic or an out-of-bounds read).
//!
//! # Record kinds
//!
//! - [`RecordKind::Begin`] / [`RecordKind::Commit`] carry a `txn_id: u64` payload (8 bytes)
//!   and frame a transaction. A transaction's data records are only meaningful once its
//!   `Commit` has been durably observed; see [`crate::log::Log::replay`] for how a torn tail
//!   (a `Begin` with no matching `Commit`, even if every individual record's bytes are
//!   individually well-formed) is truncated away.
//! - [`RecordKind::Data`] carries `txn_id: u64` followed by an opaque application payload
//!   (arbitrary bytes; `nodus-store` does not interpret them — that is the caller's
//!   operation encoding, out of scope for D-23).
//!
//! The header is deliberately minimal: this is a WAL of *operations*, never of column or
//! matrix images (`05-persistence.md` §3: "columns and matrices remain checkpoint-only").

/// Fixed size of the length prefix, in bytes.
pub const LEN_PREFIX_SIZE: usize = 4;
/// Fixed size of the CRC32C field, in bytes.
pub const CRC_SIZE: usize = 4;
/// Fixed size of the kind tag, in bytes.
pub const KIND_SIZE: usize = 1;
/// Bytes of fixed header that follow the length prefix (crc + kind).
pub const POST_LEN_HEADER_SIZE: usize = CRC_SIZE + KIND_SIZE;

/// The type of a log record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordKind {
    /// Opens a transaction. Payload: `txn_id: u64` (little-endian).
    Begin,
    /// Closes a transaction durably. Payload: `txn_id: u64` (little-endian). Once a
    /// `Commit` record has been read back successfully, every `Data` record between the
    /// matching `Begin` and this `Commit` is considered durable.
    Commit,
    /// One unit of transaction data. Payload: `txn_id: u64` followed by an opaque,
    /// caller-defined byte string (the encoded operation).
    Data,
}

impl RecordKind {
    fn to_tag(self) -> u8 {
        match self {
            RecordKind::Begin => 0,
            RecordKind::Commit => 1,
            RecordKind::Data => 2,
        }
    }

    fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            0 => Some(RecordKind::Begin),
            1 => Some(RecordKind::Commit),
            2 => Some(RecordKind::Data),
            _ => None,
        }
    }
}

/// A decoded log record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// The record's kind.
    pub kind: RecordKind,
    /// The transaction this record belongs to (present in every kind D-23 defines).
    pub txn_id: u64,
    /// The kind-specific payload with `txn_id` already stripped off: empty for
    /// `Begin`/`Commit`, the opaque operation bytes for `Data`.
    pub body: Vec<u8>,
}

impl Record {
    /// Builds a `Begin` record for `txn_id`.
    pub fn begin(txn_id: u64) -> Self {
        Record {
            kind: RecordKind::Begin,
            txn_id,
            body: Vec::new(),
        }
    }

    /// Builds a `Commit` record for `txn_id`.
    pub fn commit(txn_id: u64) -> Self {
        Record {
            kind: RecordKind::Commit,
            txn_id,
            body: Vec::new(),
        }
    }

    /// Builds a `Data` record for `txn_id` carrying opaque application `body` bytes.
    pub fn data(txn_id: u64, body: Vec<u8>) -> Self {
        Record {
            kind: RecordKind::Data,
            txn_id,
            body,
        }
    }

    /// Encodes this record into its on-disk byte representation.
    pub fn encode(&self) -> Vec<u8> {
        let mut kind_and_payload = Vec::with_capacity(KIND_SIZE + 8 + self.body.len());
        kind_and_payload.push(self.kind.to_tag());
        kind_and_payload.extend_from_slice(&self.txn_id.to_le_bytes());
        kind_and_payload.extend_from_slice(&self.body);

        let crc = crate::crc32c::crc32c(&kind_and_payload);
        // `total_len` covers everything after the length field: the CRC field plus
        // `kind_and_payload` (which already includes the 1-byte kind tag) -- see the
        // module docs' layout table.
        let total_len = (CRC_SIZE + kind_and_payload.len()) as u32;

        let mut out = Vec::with_capacity(LEN_PREFIX_SIZE + total_len as usize);
        out.extend_from_slice(&total_len.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&kind_and_payload);
        out
    }
}

/// Why decoding a candidate record at a given buffer offset did not yield a valid record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TornReason {
    /// Fewer than [`LEN_PREFIX_SIZE`] bytes remain: cannot even read the length prefix.
    TruncatedLengthPrefix,
    /// The length prefix was read, but fewer than `total_len` bytes remain: the record
    /// body (or its tail) was never fully written/flushed.
    TruncatedBody,
    /// A full record's worth of bytes was present, but its CRC32C did not match: a byte
    /// somewhere in `kind ++ payload` was corrupted (or the length prefix pointed at
    /// garbage that happens to be long enough).
    ChecksumMismatch,
    /// A full, checksum-valid record was present, but its kind tag is not one D-23
    /// defines. Treated the same as a torn/corrupt record: never trusted, never panics.
    UnknownKind,
}

/// The outcome of attempting to decode one record starting at a buffer offset.
#[derive(Debug)]
pub enum DecodeOutcome {
    /// A valid record, plus the number of bytes it occupied (including its header).
    Valid {
        /// The decoded record.
        record: Record,
        /// Total bytes consumed from the input, including the length/crc/kind header.
        consumed: usize,
    },
    /// No valid record could be decoded here; this is the torn point.
    Torn(TornReason),
}

/// Attempts to decode exactly one record starting at `buf[0]`.
///
/// This never panics and never reads past the end of `buf`, regardless of what garbage
/// `buf` contains — a corrupted or truncated length prefix is reported as
/// [`TornReason::TruncatedLengthPrefix`]/[`TornReason::TruncatedBody`], never treated as a
/// (potentially huge) allocation request or an out-of-bounds slice.
pub fn decode_one(buf: &[u8]) -> DecodeOutcome {
    if buf.len() < LEN_PREFIX_SIZE {
        return DecodeOutcome::Torn(TornReason::TruncatedLengthPrefix);
    }
    let total_len =
        u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    let record_end = LEN_PREFIX_SIZE + total_len;
    if total_len < POST_LEN_HEADER_SIZE || buf.len() < record_end {
        return DecodeOutcome::Torn(TornReason::TruncatedBody);
    }

    let crc_bytes = &buf[LEN_PREFIX_SIZE..LEN_PREFIX_SIZE + CRC_SIZE];
    let stored_crc = u32::from_le_bytes([crc_bytes[0], crc_bytes[1], crc_bytes[2], crc_bytes[3]]);
    let kind_and_payload = &buf[LEN_PREFIX_SIZE + CRC_SIZE..record_end];

    let actual_crc = crate::crc32c::crc32c(kind_and_payload);
    if actual_crc != stored_crc {
        return DecodeOutcome::Torn(TornReason::ChecksumMismatch);
    }

    let kind_tag = kind_and_payload[0];
    let kind = match RecordKind::from_tag(kind_tag) {
        Some(k) => k,
        None => return DecodeOutcome::Torn(TornReason::UnknownKind),
    };
    if kind_and_payload.len() < KIND_SIZE + 8 {
        return DecodeOutcome::Torn(TornReason::TruncatedBody);
    }
    let txn_id = u64::from_le_bytes(
        kind_and_payload[KIND_SIZE..KIND_SIZE + 8]
            .try_into()
            .expect("slice of length 8"),
    );
    let body = kind_and_payload[KIND_SIZE + 8..].to_vec();

    DecodeOutcome::Valid {
        record: Record { kind, txn_id, body },
        consumed: record_end,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_begin_commit_data() {
        for rec in [
            Record::begin(7),
            Record::commit(7),
            Record::data(7, b"hello".to_vec()),
            Record::data(9, Vec::new()),
        ] {
            let bytes = rec.encode();
            match decode_one(&bytes) {
                DecodeOutcome::Valid { record, consumed } => {
                    assert_eq!(record, rec);
                    assert_eq!(consumed, bytes.len());
                }
                DecodeOutcome::Torn(reason) => panic!("expected valid record, got {reason:?}"),
            }
        }
    }

    #[test]
    fn detects_truncated_length_prefix() {
        assert!(matches!(
            decode_one(&[1, 2]),
            DecodeOutcome::Torn(TornReason::TruncatedLengthPrefix)
        ));
        assert!(matches!(
            decode_one(&[]),
            DecodeOutcome::Torn(TornReason::TruncatedLengthPrefix)
        ));
    }

    #[test]
    fn detects_truncated_body() {
        let bytes = Record::data(1, b"payload".to_vec()).encode();
        for cut in LEN_PREFIX_SIZE..bytes.len() {
            assert!(
                matches!(
                    decode_one(&bytes[..cut]),
                    DecodeOutcome::Torn(TornReason::TruncatedBody)
                ),
                "expected TruncatedBody when cut to {cut} bytes"
            );
        }
    }

    #[test]
    fn detects_checksum_mismatch() {
        let mut bytes = Record::data(1, b"payload".to_vec()).encode();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xFF;
        assert!(matches!(
            decode_one(&bytes),
            DecodeOutcome::Torn(TornReason::ChecksumMismatch)
        ));
    }

    #[test]
    fn detects_unknown_kind() {
        let mut bytes = Record::begin(1).encode();
        bytes[LEN_PREFIX_SIZE + CRC_SIZE] = 0xEE; // corrupt the kind tag
        // Recompute nothing: this is meant to also fail CRC in practice (kind is covered
        // by the checksum), so build a case where CRC still matches by re-signing.
        let kind_and_payload = bytes[LEN_PREFIX_SIZE + CRC_SIZE..].to_vec();
        let new_crc = crate::crc32c::crc32c(&kind_and_payload);
        bytes[LEN_PREFIX_SIZE..LEN_PREFIX_SIZE + CRC_SIZE].copy_from_slice(&new_crc.to_le_bytes());
        assert!(matches!(
            decode_one(&bytes),
            DecodeOutcome::Torn(TornReason::UnknownKind)
        ));
    }
}
