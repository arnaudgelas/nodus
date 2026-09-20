//! CRC32C (Castagnoli) checksum, implemented from scratch.
//!
//! # Dependency-vs-from-scratch decision
//!
//! D-23 (`docs/design/05-persistence.md` §3) calls for CRC32C-checked log records. At the
//! time this was written no CRC32C crate was present in `deny.toml`'s D-01 allow-list (the
//! workspace's dependency graph has never pulled one in), and pulling in a brand-new
//! dependency means a fresh licence/supply-chain review even for a crate under an allowed
//! licence. CRC32C is a small, completely specified, table-driven algorithm (Castagnoli
//! polynomial, reflected, with the standard `0xFFFF_FFFF` init/final-xor) with no tricky
//! edge cases, so implementing it directly here avoids that review entirely and keeps
//! `nodus-store`'s dependency footprint at zero non-workspace crates for its core log path.
//! The tradeoff: we own this ~80-line module (including its self-test against the published
//! test vector) rather than getting SIMD-accelerated throughput for free from a crate such
//! as `crc32c` or `crc32fast`. For log records (small, one CRC per record, not a hot
//! bulk-checksum path like the checkpoint format's zstd streams) a lookup-table
//! implementation is fast enough; if profiling ever shows otherwise, swapping in an
//! approved crate later is a one-module change.

/// Reflected CRC32C (Castagnoli) polynomial, 0x1EDC6F41 bit-reversed.
const POLY: u32 = 0x82F6_3B78;

/// Precomputed 256-entry lookup table for the reflected CRC32C polynomial.
const TABLE: [u32; 256] = build_table();

const fn build_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut byte = 0usize;
    while byte < 256 {
        let mut crc = byte as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ POLY
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[byte] = crc;
        byte += 1;
    }
    table
}

/// Computes the CRC32C checksum of `data`.
///
/// This is the standard CRC32C definition: initial value `0xFFFF_FFFF`, reflected
/// input/output, final XOR `0xFFFF_FFFF`. Matches the value used by iSCSI, ext4, and
/// every other CRC32C implementation (e.g. `crc32c("123456789") == 0xE306_9283`, checked
/// in this module's tests).
pub fn crc32c(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        let idx = ((crc ^ b as u32) & 0xFF) as usize;
        crc = (crc >> 8) ^ TABLE[idx];
    }
    crc ^ 0xFFFF_FFFF
}

/// Computes the CRC32C checksum over two concatenated byte slices without allocating,
/// since log records are checksummed as `kind_byte ++ payload` and callers otherwise
/// have to build a temporary `Vec` just to hash it.
pub fn crc32c_two(a: &[u8], b: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in a.iter().chain(b.iter()) {
        let idx = ((crc ^ byte as u32) & 0xFF) as usize;
        crc = (crc >> 8) ^ TABLE[idx];
    }
    crc ^ 0xFFFF_FFFF
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Published CRC32C test vector (RFC 3720 §12.1, "iSCSI CRC" test case, and reused by
    /// essentially every CRC32C implementation as its canonical self-check).
    #[test]
    fn known_test_vector() {
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
    }

    #[test]
    fn empty_input() {
        assert_eq!(crc32c(b""), 0);
    }

    #[test]
    fn two_slice_matches_concatenated() {
        let a = b"hello, ";
        let b = b"world!";
        let mut concat = Vec::new();
        concat.extend_from_slice(a);
        concat.extend_from_slice(b);
        assert_eq!(crc32c_two(a, b), crc32c(&concat));
    }

    #[test]
    fn single_bit_flip_changes_checksum() {
        let original = b"the quick brown fox jumps over the lazy dog";
        let mut mutated = *original;
        mutated[10] ^= 0x01;
        assert_ne!(crc32c(original), crc32c(&mutated));
    }
}
