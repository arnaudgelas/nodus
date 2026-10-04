//! `Log::reset` (log truncation after a durable checkpoint) crashed at every step: the
//! directory must always reopen, replay must expose only transactions at or below the
//! (pretend) checkpoint watermark, so a watermark-filtered plan is empty, and appends above
//! the watermark are visible afterwards. Simulated crashes, same model as
//! `log_crash_tests.rs`.

use crate::log::{replay, Log, LogConfig};
use crate::log_io::fault::{self, Plan, Tear};
use crate::record::RecordKind;
use crate::recovery::{MemoryLimit, RecoveryPlan};
use crate::segment::list_segments;
use crate::test_util::temp_dir;
use std::fs;
use std::path::Path;

fn payloads(seed: u8, n: usize) -> Vec<Vec<u8>> {
    (0..n).map(|i| vec![seed.wrapping_add(i as u8); 5 + i]).collect()
}

fn seed(dir: &Path, cfg: LogConfig) {
    let mut log = Log::open(dir, cfg).unwrap();
    for id in 1..=4u64 {
        log.append_transaction(id, &payloads(id as u8, 2)).unwrap();
    }
    assert!(list_segments(dir).unwrap().len() > 1);
}

fn committed_ids(dir: &Path) -> Vec<u64> {
    replay(dir)
        .unwrap()
        .records
        .iter()
        .filter(|r| r.kind == RecordKind::Commit)
        .map(|r| r.txn_id)
        .collect()
}

#[test]
fn reset_after_checkpoint_survives_a_crash_at_every_step() {
    let cfg = LogConfig { segment_size_threshold: 40 };
    let dir = temp_dir();
    seed(&dir, cfg);
    let mut log = Log::open(&dir, cfg).unwrap();
    fault::install(None);
    log.reset().unwrap();
    let total = fault::take().steps;
    assert!(total >= 6, "{total}");
    drop(log);
    assert_eq!(list_segments(&dir).unwrap().len(), 1);
    assert_eq!(Log::open(&dir, cfg).unwrap().total_bytes(), 0);

    for crash_at in 0..total {
        for lose_unsynced in [false, true] {
            let tag = format!("reset crash_at={crash_at} lose_unsynced={lose_unsynced}");
            let dir = temp_dir();
            seed(&dir, cfg);
            let mut log = Log::open(&dir, cfg).unwrap();
            fault::install(Some(Plan { crash_at, tear: Tear::None }));
            let res = log.reset();
            let state = fault::take();
            assert!(res.is_err(), "{tag}");
            assert!(log.is_poisoned(), "{tag}");
            assert!(log.append_transaction(5, &payloads(5, 1)).is_err(), "{tag}");
            drop(log);
            if lose_unsynced {
                // Segment creations whose directory entry was not fsynced vanish.
                for p in &state.created_unsynced {
                    let _ = fs::remove_file(p);
                }
            }
            let mut log = Log::open(&dir, cfg).unwrap_or_else(|e| panic!("{tag}: reopen failed: {e}"));
            let plan = RecoveryPlan::from_checkpoint(4, &log, MemoryLimit::default()).unwrap();
            assert!(plan.records().is_empty(), "{tag}");
            log.append_transaction(5, &payloads(5, 1)).unwrap();
            drop(log);
            let ids: Vec<u64> = committed_ids(&dir).into_iter().filter(|id| *id > 4).collect();
            assert_eq!(ids, vec![5], "{tag}");
        }
    }
}
