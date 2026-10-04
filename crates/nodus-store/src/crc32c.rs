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

/// Slice-by-8 lookup tables: `TABLES[0]` is the classic byte-at-a-time table and
/// `TABLES[k][i]` is the CRC of byte `i` followed by `k` zero bytes, which lets the main
/// loop fold eight input bytes per iteration with eight independent lookups.
static TABLES: [[u32; 256]; 8] = build_tables();

const fn build_tables() -> [[u32; 256]; 8] {
    let mut t = [[0u32; 256]; 8];
    let mut byte = 0usize;
    while byte < 256 {
        let mut crc = byte as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ POLY } else { crc >> 1 };
            bit += 1;
        }
        t[0][byte] = crc;
        byte += 1;
    }
    let mut k = 1;
    while k < 8 {
        let mut i = 0;
        while i < 256 {
            let prev = t[k - 1][i];
            t[k][i] = (prev >> 8) ^ t[0][(prev & 0xFF) as usize];
            i += 1;
        }
        k += 1;
    }
    t
}

/// Folds `data` into the running (pre-inversion) CRC state `crc`.
#[inline]
fn update(mut crc: u32, data: &[u8]) -> u32 {
    // `as_chunks` would silence this lint but is newer than the workspace MSRV.
    #[allow(clippy::chunks_exact_to_as_chunks)]
    let mut chunks = data.chunks_exact(8);
    for c in &mut chunks {
        let lo = u32::from_le_bytes([c[0], c[1], c[2], c[3]]) ^ crc;
        let hi = u32::from_le_bytes([c[4], c[5], c[6], c[7]]);
        crc = TABLES[7][(lo & 0xFF) as usize]
            ^ TABLES[6][((lo >> 8) & 0xFF) as usize]
            ^ TABLES[5][((lo >> 16) & 0xFF) as usize]
            ^ TABLES[4][(lo >> 24) as usize]
            ^ TABLES[3][(hi & 0xFF) as usize]
            ^ TABLES[2][((hi >> 8) & 0xFF) as usize]
            ^ TABLES[1][((hi >> 16) & 0xFF) as usize]
            ^ TABLES[0][(hi >> 24) as usize];
    }
    for &b in chunks.remainder() {
        crc = (crc >> 8) ^ TABLES[0][((crc ^ b as u32) & 0xFF) as usize];
    }
    crc
}

/// Incremental CRC state for bounded-memory checkpoint serialization.
pub(crate) struct Crc32c(u32);

impl Crc32c {
    pub(crate) fn new() -> Self {
        Self(0xFFFF_FFFF)
    }
    pub(crate) fn update(&mut self, data: &[u8]) {
        self.0 = update(self.0, data);
    }
    pub(crate) fn finish(&self) -> u32 {
        self.0 ^ 0xFFFF_FFFF
    }
}

/// Computes the CRC32C checksum of `data`.
///
/// This is the standard CRC32C definition: initial value `0xFFFF_FFFF`, reflected
/// input/output, final XOR `0xFFFF_FFFF`. Matches the value used by iSCSI, ext4, and
/// every other CRC32C implementation (e.g. `crc32c("123456789") == 0xE306_9283`, checked
/// in this module's tests). Portable safe Rust, slice-by-8.
pub fn crc32c(data: &[u8]) -> u32 {
    update(0xFFFF_FFFF, data) ^ 0xFFFF_FFFF
}

/// Computes the CRC32C checksum over two concatenated byte slices without allocating,
/// since log records are checksummed as `kind_byte ++ payload` and callers otherwise
/// have to build a temporary `Vec` just to hash it.
pub fn crc32c_two(a: &[u8], b: &[u8]) -> u32 {
    update(update(0xFFFF_FFFF, a), b) ^ 0xFFFF_FFFF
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

    /// Bit-at-a-time reference straight from the definition.
    fn reference(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ POLY } else { crc >> 1 };
            }
        }
        crc ^ 0xFFFF_FFFF
    }

    #[test]
    fn matches_bitwise_reference_over_lengths_and_alignments() {
        // xorshift64 so the test needs no RNG dependency.
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut buf = vec![0u8; 4096 + 16];
        for b in buf.iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = x as u8;
        }
        for len in (0..300).chain([511, 512, 513, 1000, 4095, 4096]) {
            for off in 0..9 {
                let s = &buf[off..off + len];
                assert_eq!(crc32c(s), reference(s), "len {len} off {off}");
                let mid = len / 3;
                assert_eq!(crc32c_two(&s[..mid], &s[mid..]), reference(s), "two len {len} off {off}");
            }
        }
    }

    #[test]
    fn incremental_matches_whole_input_at_chunk_boundaries() {
        let data: Vec<u8> = (0..20003).map(|i| (i * 37) as u8).collect();
        for size in [1, 3, 7, 8, 9, 1024, 8192] {
            let mut crc = Crc32c::new();
            crc.update(&[]);
            for chunk in data.chunks(size) {
                crc.update(chunk);
            }
            assert_eq!(crc.finish(), crc32c(&data), "chunk size {size}");
        }
    }

    /// `cargo test -p nodus-store --release --lib crc32c_throughput -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn crc32c_throughput() {
        fn bytewise(data: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for &b in data {
                crc = (crc >> 8) ^ TABLES[0][((crc ^ b as u32) & 0xFF) as usize];
            }
            crc ^ 0xFFFF_FFFF
        }
        let buf: Vec<u8> = (0..64u32 << 20).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
        // Best of 5: the box is often shared with other builds.
        let best = |f: &dyn Fn(&[u8]) -> u32| {
            (0..5)
                .map(|_| {
                    let t = std::time::Instant::now();
                    let r = std::hint::black_box(f(std::hint::black_box(&buf)));
                    (t.elapsed(), r)
                })
                .min_by_key(|x| x.0)
                .unwrap()
        };
        let (t1, a) = best(&bytewise);
        let (t2, b) = best(&crc32c);
        assert_eq!(a, b);
        let mb = buf.len() as f64 / 1e6;
        eprintln!("bytewise {:.0} MB/s, slice-by-8 {:.0} MB/s", mb / t1.as_secs_f64(), mb / t2.as_secs_f64());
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
