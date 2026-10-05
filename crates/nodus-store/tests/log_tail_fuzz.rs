//! Sweep/fuzz tests for the durable tail manifest (`TAIL`): deleting any suffix of final
//! segments is rejected with a clear error; corrupting or version-bumping the manifest is
//! rejected without panics; legacy (manifest-less) logs and torn last records still work.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use nodus_store::log::replay;
use nodus_store::segment::{list_segments, segment_file_name};
use nodus_store::tail::{Tail, TAIL_FILE, TAIL_VERSION};
use nodus_store::{Log, LogConfig};

static COUNTER: AtomicU64 = AtomicU64::new(0);
fn temp_dir() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("nodus-tailfuzz-{}-{n}", std::process::id()));
    fs::create_dir_all(&d).unwrap();
    d
}

fn build(threshold: u64, txns: u64) -> PathBuf {
    let dir = temp_dir();
    let mut log = Log::open(&dir, LogConfig { segment_size_threshold: threshold }).unwrap();
    for id in 1..=txns {
        log.append_transaction(id, &[vec![id as u8; 3 + (id as usize % 5)]]).unwrap();
    }
    dir
}

fn cfg() -> LogConfig {
    LogConfig { segment_size_threshold: 50 }
}

fn assert_tail_err(dir: &Path, tag: &str) {
    let e = replay(dir).expect_err(tag);
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidData, "{tag}: {e}");
    let e = Log::open(dir, cfg()).err().unwrap_or_else(|| panic!("{tag}: open accepted"));
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidData, "{tag}: {e}");
}

#[test]
fn deleting_any_suffix_of_segments_is_rejected() {
    let base = build(50, 12);
    let segs = list_segments(&base).unwrap();
    assert!(segs.len() >= 4, "{}", segs.len());
    let n = segs.len();
    for keep in 1..n {
        // Keep segments 1..=keep, delete the rest (a suffix).
        let dir = temp_dir();
        for (i, p) in &segs {
            if *i as usize <= keep {
                fs::copy(p, dir.join(segment_file_name(*i))).unwrap();
            }
        }
        fs::copy(base.join(TAIL_FILE), dir.join(TAIL_FILE)).unwrap();
        assert_tail_err(&dir, &format!("keep={keep}"));
        let msg = replay(&dir).unwrap_err().to_string();
        assert!(msg.contains("log tail truncated"), "{msg}");
    }
    // Control: nothing deleted is fine.
    assert!(replay(&base).is_ok());
    drop(Log::open(&base, cfg()).unwrap());
}

#[test]
fn deleting_all_segments_is_rejected_but_a_stale_manifest_lag_is_not() {
    let dir = build(50, 12);
    let segs = list_segments(&dir).unwrap();
    // Roll back the manifest to an older tail (a crash between segment create and
    // manifest publish): all segments present, so it is accepted and caught up by open.
    let old = Tail { tail_index: 2, sealed_commit: None };
    fs::write(dir.join(TAIL_FILE), old.encode()).unwrap();
    let before = replay(&dir).unwrap().records.len();
    drop(Log::open(&dir, cfg()).unwrap());
    let t = Tail::decode(&fs::read(dir.join(TAIL_FILE)).unwrap()).unwrap();
    assert_eq!(t.tail_index, segs.last().unwrap().0);
    assert_eq!(replay(&dir).unwrap().records.len(), before);
    for (_, p) in &segs {
        fs::remove_file(p).unwrap();
    }
    assert_tail_err(&dir, "all deleted");
}

#[test]
fn corrupted_manifest_is_rejected_for_every_bit_flip_and_truncation() {
    let dir = build(50, 12);
    let path = dir.join(TAIL_FILE);
    let good = fs::read(&path).unwrap();
    for byte in 0..good.len() {
        for bit in 0..8 {
            let mut b = good.clone();
            b[byte] ^= 1 << bit;
            fs::write(&path, &b).unwrap();
            // CRC32C detects every single-bit flip; never a panic.
            assert!(Tail::decode(&b).is_err(), "flip {byte}.{bit} decoded");
            assert_tail_err(&dir, &format!("flip {byte}.{bit}"));
        }
    }
    for cut in 0..good.len() {
        fs::write(&path, &good[..cut]).unwrap();
        assert_tail_err(&dir, &format!("cut {cut}"));
    }
    fs::write(&path, &good).unwrap();
    assert!(replay(&dir).is_ok());
}

#[test]
fn newer_manifest_version_is_rejected_clearly() {
    let dir = build(50, 12);
    let path = dir.join(TAIL_FILE);
    let mut b = fs::read(&path).unwrap();
    b[4..8].copy_from_slice(&(TAIL_VERSION + 1).to_le_bytes());
    fs::write(&path, &b).unwrap();
    let e = replay(&dir).unwrap_err();
    assert!(e.to_string().contains("newer than supported"), "{e}");
    assert!(Log::open(&dir, cfg()).is_err());
}

#[test]
fn stale_tmp_manifest_is_ignored_and_overwritten() {
    let dir = temp_dir();
    fs::write(dir.join("TAIL.tmp"), b"garbage from a crashed publish").unwrap();
    let mut log = Log::open(&dir, cfg()).unwrap();
    for id in 1..=8u64 {
        log.append_transaction(id, &[vec![1; 6]]).unwrap();
    }
    assert!(list_segments(&dir).unwrap().len() >= 2);
    assert!(replay(&dir).is_ok());
}

#[test]
fn seeded_sweep_random_suffix_deletion_and_torn_tail() {
    let mut x = 0x1234_5678_9abc_def0u64;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    for round in 0..60 {
        let txns = 6 + next() % 14;
        let thr = 30 + next() % 80;
        let dir = build(thr, txns);
        let segs = list_segments(&dir).unwrap();
        let last = segs.last().unwrap();
        // Torn last record: any cut inside the last segment is tolerated.
        let full = fs::read(&last.1).unwrap();
        let cut = (next() as usize) % (full.len() + 1);
        fs::write(&last.1, &full[..cut]).unwrap();
        let c = LogConfig { segment_size_threshold: thr };
        assert!(replay(&dir).is_ok(), "round {round} cut {cut}");
        drop(Log::open(&dir, c).unwrap_or_else(|e| panic!("round {round}: {e}")));
        // Deleting a suffix of >= 1 segments (keeping at least segment 1) is always caught,
        // provided a manifest exists (the log rolled at least once).
        let segs = list_segments(&dir).unwrap();
        if segs.len() >= 2 {
            let k = (1 + (next() as usize) % (segs.len() - 1)).min(segs.len() - 1);
            for (_, p) in &segs[segs.len() - k..] {
                fs::remove_file(p).unwrap();
            }
            let e = replay(&dir).expect_err(&format!("round {round} k={k}"));
            assert!(e.to_string().contains("log tail truncated"), "{e}");
        }
    }
}
