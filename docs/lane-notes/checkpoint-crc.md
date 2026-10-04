# Lane: checkpoint CRC (D-24 gap (b))

Branch `lane/checkpoint-crc` (from f20a980). Scope: `crates/nodus-store`, `docs/format.md`.

## Decisions
- FORMAT_VERSION 1 -> 2. Every checkpoint file (and MANIFEST) ends in a 4-byte LE CRC32C over all
  preceding bytes. MANIFEST is now 28 bytes.
- v1 files are rejected: `UnsupportedVersion { found: 1, max_known: 2 }`. No migration (nothing
  deployed). Documented in format.md section 13.
- Check order per file (`read_file_bounded`): size limit, magic, version, min length, CRC, then
  parsing. Header first so old/foreign files get a versioned error, not a checksum one.
- New `CheckpointError::ChecksumMismatch { what, stored, computed }`. Exhaustive matches on
  `CheckpointError` elsewhere in the workspace need a new arm (workspace tests pass, none found).
- Save assembles each file in a Vec then writes once (was BufWriter); still not streaming.

## Tests
- `checkpoint_fuzz.rs`: sweep now half raw / half resealed (trailer recomputed so parser guards
  stay fuzzed); named length-field/duplication cases and the length-field test reseal;
  `every_single_bit_flip_is_detected` (all 8 bits of header/trailer bytes, one rotating bit per
  payload byte, all corpora; past-header flips must be ChecksumMismatch, including column value
  payloads); `a_version_1_checkpoint_is_rejected_with_a_versioned_error`.

## Open
- crc32c.rs is byte-at-a-time (478 MB/s): ~55% of structural save time at 1e6 edges. Slice-by-8
  or hardware CRC is a local follow-up.
- No fsync of checkpoint files (unchanged). Zstd and streaming save untouched.
- decision-log D-24 gap (b) and V0-SCAFFOLD-STATUS 38.3 (states bit flip in a value payload is
  undetectable) need updating by the orchestrator.
