//! D-23 log-side crash injection and crash-during-replay tests.
//!
//! Every mutating I/O step the log makes ([`crate::log_io`]) is crashed in turn, under the
//! same three models the checkpoint tests use (process crash; power loss with unfsynced
//! data truncated; power loss with unfsynced data lost). These are *simulated* crashes: an
//! injected error plus a post-hoc mutation of the files, not `kill -9` of a real process.

use crate::log::{replay, Log, LogConfig};
use crate::log_io::fault::{self, Op, Plan, Tear};
use crate::record::{Record, RecordKind};
use crate::recovery::{MemoryLimit, Recovery, RecoveryMode, RecoveryOutcome, RecoveryPlan};
use crate::segment::{list_segments, segment_file_name};
use crate::test_util::temp_dir;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

type Txn = (u64, Vec<Vec<u8>>);

#[derive(Clone, Copy, Debug)]
enum Power {
    /// Process crash only: every completed step is visible.
    None,
    /// Power loss: unfsynced appended bytes are cut to half of the unsynced part;
    /// the directory entries of created files survive.
    Truncate,
    /// Power loss: unfsynced appended bytes are lost, files whose directory entry was not
    /// fsynced vanish, and truncations not fsynced are undone.
    Lost,
}

fn apply_power_loss(state: &fault::State, power: Power) {
    match power {
        Power::None => {}
        Power::Truncate => {
            for (p, synced) in &state.unsynced {
                if let Ok(bytes) = fs::read(p) {
                    let len = bytes.len() as u64;
                    if len > *synced {
                        let keep = *synced + (len - *synced) / 2;
                        fs::write(p, &bytes[..keep as usize]).unwrap();
                    }
                }
            }
        }
        Power::Lost => {
            for (p, synced) in &state.unsynced {
                if let Ok(bytes) = fs::read(p) {
                    let keep = (*synced as usize).min(bytes.len());
                    fs::write(p, &bytes[..keep]).unwrap();
                }
            }
            for (p, old) in state.pending_truncs.iter().rev() {
                fs::write(p, old).unwrap();
            }
            // A rename whose directory entry was not fsynced reverts to the old target.
            for (p, old) in state.pending_renames.iter().rev() {
                match old {
                    Some(b) => fs::write(p, b).unwrap(),
                    None => {
                        let _ = fs::remove_file(p);
                    }
                }
            }
            for p in &state.created_unsynced {
                let _ = fs::remove_file(p);
            }
        }
    }
}

fn payloads(seed: u8, n: usize) -> Vec<Vec<u8>> {
    (0..n).map(|i| vec![seed.wrapping_add(i as u8); 5 + i]).collect()
}

/// The whole transactions visible to replay, in order. Asserts framing is exact: a
/// transaction is `Begin, Data*, Commit` contiguous, never partial.
fn visible(dir: &Path) -> Vec<Txn> {
    let result = replay(dir).unwrap();
    let mut out: Vec<Txn> = Vec::new();
    let mut cur: Option<Txn> = None;
    for r in result.records {
        match r.kind {
            RecordKind::Begin => {
                assert!(cur.is_none(), "nested Begin in committed output");
                cur = Some((r.txn_id, Vec::new()));
            }
            RecordKind::Data => {
                let c = cur.as_mut().expect("Data outside a transaction");
                assert_eq!(c.0, r.txn_id);
                c.1.push(r.body);
            }
            RecordKind::Commit => {
                let c = cur.take().expect("Commit without Begin");
                assert_eq!(c.0, r.txn_id);
                out.push(c);
            }
        }
    }
    assert!(cur.is_none(), "uncommitted transaction leaked into replay output");
    out
}

struct Scenario {
    name: &'static str,
    threshold: u64,
    /// Done with no faults before the plan is installed; returns the durable baseline.
    setup: fn(&Path, LogConfig) -> Vec<Txn>,
    /// Run under the plan. Every txn it attempts is listed in `attempted` (in order) before
    /// the call; it pushes into `acked` the ids whose append returned Ok.
    run: fn(&Path, LogConfig, &mut Vec<Txn>, &mut Vec<u64>) -> io::Result<()>,
}

fn fresh_setup(_: &Path, _: LogConfig) -> Vec<Txn> {
    Vec::new()
}

fn one_txn_setup(dir: &Path, cfg: LogConfig) -> Vec<Txn> {
    let mut log = Log::open(dir, cfg).unwrap();
    let t = (1, payloads(1, 2));
    log.append_transaction(t.0, &t.1).unwrap();
    vec![t]
}

fn run_multi_record(dir: &Path, cfg: LogConfig, att: &mut Vec<Txn>, acked: &mut Vec<u64>) -> io::Result<()> {
    let mut log = Log::open(dir, cfg)?;
    att.push((2, payloads(2, 4)));
    log.append_transaction(2, &att[0].1)?;
    acked.push(2);
    Ok(())
}

fn run_rollover(dir: &Path, cfg: LogConfig, att: &mut Vec<Txn>, acked: &mut Vec<u64>) -> io::Result<()> {
    let mut log = Log::open(dir, cfg)?;
    for id in 2..=4u64 {
        att.push((id, payloads(id as u8, 2)));
        log.append_transaction(id, &att.last().unwrap().1)?;
        acked.push(id);
    }
    Ok(())
}

fn run_group(dir: &Path, cfg: LogConfig, att: &mut Vec<Txn>, acked: &mut Vec<u64>) -> io::Result<()> {
    let mut log = Log::open(dir, cfg)?;
    let g1: Vec<Txn> = (2..=4u64).map(|id| (id, payloads(id as u8, 2))).collect();
    att.extend(g1.clone());
    log.append_group(&g1)?;
    acked.extend(2..=4u64);
    let g2: Vec<Txn> = (5..=6u64).map(|id| (id, payloads(id as u8, 1))).collect();
    att.extend(g2.clone());
    log.append_group(&g2)?; // threshold is small: this one rolls over
    acked.extend(5..=6u64);
    Ok(())
}

/// Baseline txns 1 and 2, then a torn tail: a dangling uncommitted txn 3 (Begin + Data)
/// followed by half of a record.
fn torn_tail_setup(dir: &Path, cfg: LogConfig) -> Vec<Txn> {
    let mut log = Log::open(dir, cfg).unwrap();
    let base = vec![(1, payloads(1, 2)), (2, payloads(2, 1))];
    for t in &base {
        log.append_transaction(t.0, &t.1).unwrap();
    }
    log.append(&Record::begin(3)).unwrap();
    log.append(&Record::data(3, b"never-committed".to_vec())).unwrap();
    drop(log);
    let (_, path) = list_segments(dir).unwrap().pop().unwrap();
    let half = Record::data(3, vec![9; 40]).encode();
    let mut f = fs::OpenOptions::new().append(true).open(path).unwrap();
    io::Write::write_all(&mut f, &half[..half.len() / 2]).unwrap();
    base
}

fn run_after_torn_tail(dir: &Path, cfg: LogConfig, att: &mut Vec<Txn>, acked: &mut Vec<u64>) -> io::Result<()> {
    let mut log = Log::open(dir, cfg)?;
    att.push((4, payloads(4, 2)));
    log.append_transaction(4, &att[0].1)?;
    acked.push(4);
    Ok(())
}

/// Runs the scenario once with no crash, returns the ops of its injectable steps.
fn count_steps(sc: &Scenario) -> Vec<Op> {
    let dir = temp_dir();
    let cfg = LogConfig { segment_size_threshold: sc.threshold };
    (sc.setup)(&dir, cfg);
    fault::install(None);
    let (mut att, mut acked) = (Vec::new(), Vec::new());
    (sc.run)(&dir, cfg, &mut att, &mut acked).unwrap();
    let st = fault::take();
    assert!(!st.crashed);
    st.trace.iter().map(|(o, _)| *o).collect()
}

fn check_case(sc: &Scenario, crash_at: usize, tear: Tear, power: Power, total_steps: usize) {
    let tag = format!("{} crash_at={crash_at} tear={tear:?} power={power:?}", sc.name);
    let dir = temp_dir();
    let cfg = LogConfig { segment_size_threshold: sc.threshold };
    let baseline = (sc.setup)(&dir, cfg);
    fault::install(Some(Plan { crash_at, tear }));
    let (mut att, mut acked) = (Vec::new(), Vec::new());
    let res = (sc.run)(&dir, cfg, &mut att, &mut acked);
    let state = fault::take();
    assert_eq!(res.is_err(), crash_at < total_steps, "{tag}: crash must fail the run iff it fires");
    apply_power_loss(&state, power);

    // A crash is a fresh process: no fault layer from here on.
    fault::install(None);

    // 1. Only whole transactions, in order, as a prefix of baseline ++ attempted; nothing
    //    that was never attempted (a dangling Begin without Commit) is visible.
    let universe: Vec<Txn> = baseline.iter().cloned().chain(att.iter().cloned()).collect();
    let vis = visible(&dir);
    assert!(vis.len() <= universe.len(), "{tag}: more txns visible than attempted: {vis:?}");
    assert_eq!(vis[..], universe[..vis.len()], "{tag}: visible txns are not a whole-txn prefix");
    // 2. Everything acknowledged (append returned Ok => fsynced) or in the baseline survives.
    for t in baseline.iter().chain(att.iter().filter(|t| acked.contains(&t.0))) {
        assert!(vis.iter().any(|v| v == t), "{tag}: durable txn {} lost", t.0);
    }

    // 3. Reopen: torn tail is truncated; the committed set is unchanged.
    {
        let mut log = Log::open(&dir, cfg).unwrap_or_else(|e| panic!("{tag}: reopen failed: {e}"));
        let r = replay(&dir).unwrap();
        assert!(r.torn_segment.is_none(), "{tag}: torn tail survived reopen");
        assert_eq!(visible(&dir), vis, "{tag}: reopen changed the committed set");
        // Every byte left is a whole record of a committed txn, except possibly an
        // uncommitted prefix in an *earlier* segment; the last segment ends at a Commit.
        let (_, last) = list_segments(&dir).unwrap().pop().unwrap();
        let sc_last = crate::segment::scan_file(&last).unwrap();
        assert_eq!(sc_last.last_commit_end, fs::metadata(&last).unwrap().len() as usize, "{tag}: tail not at a commit boundary");

        // 4. A retry works: re-append every attempted txn that is not visible, plus a new one.
        let mut expect = vis.clone();
        for t in att.iter().skip(vis.len().saturating_sub(baseline.len())) {
            log.append_transaction(t.0, &t.1).unwrap_or_else(|e| panic!("{tag}: retry failed: {e}"));
            expect.push(t.clone());
        }
        let extra = (1000, payloads(77, 3));
        log.append_transaction(extra.0, &extra.1).unwrap();
        expect.push(extra);
        assert_eq!(visible(&dir), expect, "{tag}: retry not visible");
    }
    // 5. And a further reopen+replay is stable.
    drop(Log::open(&dir, cfg).unwrap());
    assert!(replay(&dir).unwrap().torn_segment.is_none());
    let _ = fs::remove_dir_all(&dir);
}

fn matrix(sc: &Scenario) {
    let ops = count_steps(sc);
    let n = ops.len();
    assert!(n > 0);
    for crash_at in 0..=n {
        // A tear only means something at a write step; elsewhere one case is enough.
        let tears: &[Tear] = if ops.get(crash_at) == Some(&Op::Write) {
            &[Tear::None, Tear::Half, Tear::Empty]
        } else {
            &[Tear::None]
        };
        for power in [Power::None, Power::Truncate, Power::Lost] {
            for &tear in tears {
                check_case(sc, crash_at, tear, power, n);
            }
        }
    }
}

const ROLL: u64 = 60;

#[test]
fn crash_at_every_step_fresh_log_append() {
    matrix(&Scenario { name: "fresh", threshold: 1 << 20, setup: fresh_setup, run: run_multi_record });
}

#[test]
fn crash_at_every_step_multi_record_commit() {
    matrix(&Scenario { name: "multi", threshold: 1 << 20, setup: one_txn_setup, run: run_multi_record });
}

#[test]
fn crash_at_every_step_segment_rollover() {
    matrix(&Scenario { name: "rollover", threshold: ROLL, setup: one_txn_setup, run: run_rollover });
}

#[test]
fn crash_at_every_step_group_commit() {
    matrix(&Scenario { name: "group", threshold: ROLL, setup: one_txn_setup, run: run_group });
}

#[test]
fn crash_at_every_step_torn_tail_truncation() {
    matrix(&Scenario { name: "torn", threshold: 1 << 20, setup: torn_tail_setup, run: run_after_torn_tail });
}

#[test]
fn crash_at_every_step_torn_tail_in_a_rolled_segment() {
    matrix(&Scenario { name: "torn-rolled", threshold: 30, setup: torn_tail_setup, run: run_after_torn_tail });
}

#[test]
fn trace_shapes() {
    // multi-record commit: every record write is followed by its fsync, and open syncs the dir.
    let sc = Scenario { name: "t", threshold: 1 << 20, setup: one_txn_setup, run: run_multi_record };
    let dir = temp_dir();
    let cfg = LogConfig { segment_size_threshold: sc.threshold };
    (sc.setup)(&dir, cfg);
    fault::install(None);
    (sc.run)(&dir, cfg, &mut Vec::new(), &mut Vec::new()).unwrap();
    let ops: Vec<Op> = fault::take().trace.iter().map(|(o, _)| *o).collect();
    let mut expect = vec![Op::Mkdir, Op::Create, Op::SyncDir];
    for _ in 0..(1 + 4 + 1) {
        expect.extend([Op::Write, Op::Fsync]);
    }
    assert_eq!(ops, expect);

    // group commit: exactly one write and one fsync for the whole group.
    let dir = temp_dir();
    let mut log = Log::open(&dir, cfg).unwrap();
    fault::install(None);
    log.append_group(&[(1, payloads(1, 2)), (2, payloads(2, 2))]).unwrap();
    let ops: Vec<Op> = fault::take().trace.iter().map(|(o, _)| *o).collect();
    assert_eq!(ops, vec![Op::Write, Op::Fsync]);

    // rollover: new segment is created and its directory entry synced before the write.
    let dir = temp_dir();
    let mut log = Log::open(&dir, LogConfig { segment_size_threshold: 1 }).unwrap();
    log.append_transaction(1, &[vec![1]]).unwrap();
    fault::install(None);
    log.append(&Record::begin(2)).unwrap();
    let ops: Vec<Op> = fault::take().trace.iter().map(|(o, _)| *o).collect();
    // then the tail manifest is published (tmp + fsync + rename + dir fsync) before the write.
    assert_eq!(
        ops,
        vec![
            Op::Mkdir, Op::Create, Op::SyncDir, // segment 2 durable
            Op::Create, Op::Write, Op::Fsync, Op::Rename, Op::SyncDir, // TAIL durable
            Op::Write, Op::Fsync,
        ]
    );

    // torn-tail truncation: truncate then fsync, then proceed.
    let dir = temp_dir();
    let cfg = LogConfig::default();
    torn_tail_setup(&dir, cfg);
    fault::install(None);
    drop(Log::open(&dir, cfg).unwrap());
    let ops: Vec<Op> = fault::take().trace.iter().map(|(o, _)| *o).collect();
    assert_eq!(ops, vec![Op::Mkdir, Op::Create, Op::SyncDir, Op::Truncate, Op::Fsync]);
}

// ---- regression tests for bugs these tests found ----

#[test]
fn regression_append_after_torn_tail_is_not_lost() {
    // Before the fix `Log::open` kept the torn bytes, so a record appended after a crash sat
    // behind them and replay (which stops at the first torn record) never saw it.
    let dir = temp_dir();
    let cfg = LogConfig::default();
    torn_tail_setup(&dir, cfg);
    let mut log = Log::open(&dir, cfg).unwrap();
    log.append_transaction(4, &[b"after".to_vec()]).unwrap();
    let ids: Vec<u64> = visible(&dir).iter().map(|t| t.0).collect();
    assert_eq!(ids, vec![1, 2, 4]);
}

#[test]
fn regression_failed_append_poisons_the_handle() {
    // Before the fix a handle kept appending after a failed/partial write, landing records
    // behind a torn one.
    let dir = temp_dir();
    let cfg = LogConfig::default();
    let mut log = Log::open(&dir, cfg).unwrap();
    log.append_transaction(1, &[b"a".to_vec()]).unwrap();
    log.append(&Record::begin(2)).unwrap();
    fault::install(Some(Plan { crash_at: 0, tear: Tear::Half }));
    assert!(log.append(&Record::data(2, vec![5; 30])).is_err());
    fault::install(None);
    assert!(log.append_transaction(3, &[b"b".to_vec()]).is_err(), "poisoned handle must refuse");
    drop(log);
    let mut log = Log::open(&dir, cfg).unwrap();
    log.append_transaction(3, &[b"b".to_vec()]).unwrap();
    let ids: Vec<u64> = visible(&dir).iter().map(|t| t.0).collect();
    assert_eq!(ids, vec![1, 3]);
}

#[test]
fn regression_failed_roll_does_not_skip_a_segment_index() {
    let dir = temp_dir();
    let mut log = Log::open(&dir, LogConfig { segment_size_threshold: 1 }).unwrap();
    log.append_transaction(1, &[vec![1]]).unwrap(); // rolls a few times already
    let idx = log.current_segment_index();
    fault::install(Some(Plan { crash_at: 1, tear: Tear::None })); // Create of next segment
    assert!(log.append(&Record::begin(2)).is_err());
    fault::install(None);
    assert_eq!(log.current_segment_index(), idx);
}

#[test]
fn regression_valid_records_in_segment_is_per_segment() {
    let dir = temp_dir();
    let cfg = LogConfig { segment_size_threshold: 40 };
    let mut log = Log::open(&dir, cfg).unwrap();
    for t in 0..6u64 {
        log.append_transaction(t, &[vec![1; 8]]).unwrap();
    }
    drop(log);
    let (_, last) = list_segments(&dir).unwrap().pop().unwrap();
    let mut bytes = fs::read(&last).unwrap();
    let n = bytes.len();
    bytes[n - 1] ^= 0xFF;
    fs::write(&last, &bytes).unwrap();
    let r = replay(&dir).unwrap();
    let torn = r.torn_segment.unwrap();
    let in_last = crate::segment::scan_file(&last).unwrap().records.len();
    assert_eq!(torn.valid_records_in_segment, in_last);
}

#[test]
fn open_refuses_to_append_behind_a_corrupt_earlier_segment() {
    let dir = temp_dir();
    let cfg = LogConfig { segment_size_threshold: 40 };
    let mut log = Log::open(&dir, cfg).unwrap();
    for t in 0..6u64 {
        log.append_transaction(t, &[vec![1; 8]]).unwrap();
    }
    drop(log);
    let first = dir.join(segment_file_name(1));
    let mut bytes = fs::read(&first).unwrap();
    bytes[9] ^= 0xFF;
    fs::write(&first, bytes).unwrap();
    let err = Log::open(&dir, cfg).err().expect("must refuse");
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
}

// ---- crash during replay itself (recovery applying records) ----

/// A deterministic, idempotent apply target: state keyed by (txn_id, body).
#[derive(Default, Clone, PartialEq, Debug)]
struct State(BTreeMap<(u64, Vec<u8>), u32>);

fn recovery_log() -> (PathBuf, Log) {
    let dir = temp_dir();
    let cfg = LogConfig { segment_size_threshold: 50 };
    let mut log = Log::open(&dir, cfg).unwrap();
    for id in 1..=5u64 {
        log.append_transaction(id, &payloads(id as u8, 1 + (id as usize % 3))).unwrap();
    }
    // plus a torn tail, as after a crash
    let (_, last) = list_segments(&dir).unwrap().pop().unwrap();
    let half = Record::data(6, vec![1; 30]).encode();
    let mut f = fs::OpenOptions::new().append(true).open(last).unwrap();
    io::Write::write_all(&mut f, &half[..10]).unwrap();
    drop(f);
    let log = Log::open(&dir, cfg).unwrap();
    (dir, log)
}

fn dir_bytes(dir: &Path) -> Vec<(String, Vec<u8>)> {
    list_segments(dir)
        .unwrap()
        .into_iter()
        .map(|(_, p)| (p.file_name().unwrap().to_string_lossy().into_owned(), fs::read(p).unwrap()))
        .collect()
}

fn full_state(plan: &RecoveryPlan) -> State {
    let mut st = State::default();
    for r in plan.records() {
        *st.0.entry((r.txn_id, r.body.clone())).or_default() = 1;
    }
    st
}

#[test]
fn crash_at_every_applied_record_then_rerun_converges() {
    let (dir, log) = recovery_log();
    let before = dir_bytes(&dir);
    for watermark in [0u64, 2, 4] {
        let plan = RecoveryPlan::from_checkpoint(watermark, &log, MemoryLimit::default()).unwrap();
        let n = plan.records().len();
        assert!(n > 0);
        let want = full_state(&plan);
        let rec = Recovery::new(plan, RecoveryMode::ReadWrite);

        // Reference: no failure.
        let mut st = State::default();
        let out = rec.run::<()>(|r| {
            *st.0.entry((r.txn_id, r.body.clone())).or_default() = 1;
            Ok(())
        });
        assert!(matches!(out, RecoveryOutcome::Complete { applied } if applied == n));
        assert_eq!(st, want);

        for k in 0..n {
            // (a) the apply of record k fails twice (original + retry): NeedsReopen, with the
            // first k records applied and the failing record not applied.
            let mut st = State::default();
            let mut calls_on_k = 0;
            let out = rec.run(|r| {
                let idx = rec.plan().records().iter().position(|x| x == r).unwrap();
                if idx == k {
                    calls_on_k += 1;
                    return Err("injected apply failure");
                }
                *st.0.entry((r.txn_id, r.body.clone())).or_default() = 1;
                Ok(())
            });
            assert_eq!(calls_on_k, 2, "exactly one retry (D-26)");
            match out {
                RecoveryOutcome::NeedsReopen { applied, failed_at, error } => {
                    assert_eq!((applied, failed_at, error), (k, k, "injected apply failure"));
                }
                other => panic!("watermark {watermark} k={k}: {other:?}"),
            }
            assert_eq!(st.0.len(), k, "records after the failure must not be applied");

            // (b) the crash left the log untouched; recovery is read-only on disk.
            assert_eq!(dir_bytes(&dir), before);

            // (c) re-run recovery on the partially applied state with an idempotent apply:
            // converges to the full state. Re-run from empty state: same.
            let mut partial = st.clone();
            let out = rec.run::<()>(|r| {
                *partial.0.entry((r.txn_id, r.body.clone())).or_default() = 1;
                Ok(())
            });
            assert!(matches!(out, RecoveryOutcome::Complete { applied } if applied == n));
            assert_eq!(partial, want, "re-run on partial state must converge");

            // (d) reopen (as NeedsReopen demands) and re-plan: same plan.
            let relog = Log::open(&dir, LogConfig { segment_size_threshold: 50 }).unwrap();
            let replan = RecoveryPlan::from_checkpoint(watermark, &relog, MemoryLimit::default()).unwrap();
            assert_eq!(replan.records(), rec.plan().records());
            assert!(replan.torn_segment().is_none(), "open already truncated the torn tail");
        }

        // A transient failure: fails once at k, retry succeeds -> Complete, state exact.
        for k in 0..n {
            let mut st = State::default();
            let mut failed = false;
            let mut calls = 0;
            let out = rec.run(|r| {
                calls += 1;
                let idx = rec.plan().records().iter().position(|x| x == r).unwrap();
                if idx == k && !failed {
                    failed = true;
                    return Err(());
                }
                *st.0.entry((r.txn_id, r.body.clone())).or_default() += 1;
                Ok(())
            });
            assert!(matches!(out, RecoveryOutcome::Complete { applied } if applied == n));
            assert_eq!(calls, n + 1);
            assert_eq!(st, want);
        }

        // Read-only recovery never invokes apply, even on a log with a torn tail, and
        // reports exactly the records a read-write run would apply.
        let ro = Recovery::new(
            RecoveryPlan::from_checkpoint(watermark, &log, MemoryLimit::default()).unwrap(),
            RecoveryMode::ReadOnly,
        );
        let mut invoked = false;
        let out = ro.run::<()>(|_| {
            invoked = true;
            Ok(())
        });
        assert!(!invoked);
        match out {
            RecoveryOutcome::ReadOnlyReport { would_apply } => assert_eq!(would_apply, rec.plan().records()),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(dir_bytes(&dir), before, "recovery never writes the log");
}

#[test]
fn recovery_memory_check_refuses_before_applying_and_read_only_is_still_available_after_a_failed_run() {
    let (dir, log) = recovery_log();
    let total: u64 = dir_bytes(&dir).iter().map(|(_, b)| b.len() as u64).sum();
    assert!(RecoveryPlan::from_empty(&log, MemoryLimit(total - 1)).is_err());
    // After a NeedsReopen the documented escape is read-only mode over the same log.
    let rec = Recovery::from_empty(&log, MemoryLimit::default(), RecoveryMode::ReadWrite).unwrap();
    assert!(matches!(rec.run(|_| Err::<(), _>(())), RecoveryOutcome::NeedsReopen { applied: 0, failed_at: 0, .. }));
    let ro = Recovery::from_empty(&log, MemoryLimit::default(), RecoveryMode::ReadOnly).unwrap();
    assert!(matches!(ro.run::<()>(|_| unreachable!()), RecoveryOutcome::ReadOnlyReport { .. }));
}

fn tail_present(dir: &Path) -> Option<crate::tail::Tail> {
    crate::tail::read(dir).unwrap()
}

fn expect_tail_error(dir: &Path, tag: &str) {
    let e = replay(dir).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::InvalidData, "{tag}: {e}");
    assert!(e.to_string().contains("log tail truncated"), "{tag}: {e}");
    let e = Log::open(dir, LogConfig { segment_size_threshold: ROLL }).err().unwrap_or_else(|| panic!("{tag}: open accepted a deleted suffix"));
    assert_eq!(e.kind(), io::ErrorKind::InvalidData, "{tag}: {e}");
    assert!(e.to_string().contains("log tail truncated"), "{tag}: {e}");
}

/// After a crash at every step of a multi-segment run (all power models), whatever the
/// manifest durably promises, deleting the promised final segment is rejected, while the
/// crashed state itself always recovers; deleting nothing keeps recovering.
#[test]
fn crash_at_every_step_then_deleting_the_final_segment_is_detected() {
    for sc in [
        Scenario { name: "rollover", threshold: ROLL, setup: one_txn_setup, run: run_rollover },
        Scenario { name: "group", threshold: ROLL, setup: one_txn_setup, run: run_group },
    ] {
        let ops = count_steps(&sc);
        let n = ops.len();
        for crash_at in 0..=n {
            for power in [Power::None, Power::Truncate, Power::Lost] {
                let tag = format!("{} crash_at={crash_at} power={power:?}", sc.name);
                let dir = temp_dir();
                let cfg = LogConfig { segment_size_threshold: sc.threshold };
                (sc.setup)(&dir, cfg);
                fault::install(Some(Plan { crash_at, tear: Tear::None }));
                let (mut att, mut acked) = (Vec::new(), Vec::new());
                let _ = (sc.run)(&dir, cfg, &mut att, &mut acked);
                let state = fault::take();
                apply_power_loss(&state, power);
                fault::install(None);

                // Recovers (crashed state is never mistaken for a deleted suffix).
                let before = visible(&dir);
                drop(Log::open(&dir, cfg).unwrap_or_else(|e| panic!("{tag}: {e}")));
                assert_eq!(visible(&dir), before, "{tag}");

                // After open the manifest covers the last segment.
                let segs = list_segments(&dir).unwrap();
                let last = segs.last().unwrap().0;
                if last >= 2 {
                    let t = tail_present(&dir).unwrap_or_else(|| panic!("{tag}: no TAIL after open"));
                    assert_eq!(t.tail_index, last, "{tag}");
                    // Delete the final segment: detected, in replay and open.
                    let victim = &segs.last().unwrap().1;
                    let saved = fs::read(victim).unwrap();
                    fs::remove_file(victim).unwrap();
                    expect_tail_error(&dir, &tag);
                    // Restoring it heals the log (no state was lost in the manifest).
                    fs::write(victim, saved).unwrap();
                    assert_eq!(visible(&dir), before, "{tag}");
                    // Deleting every segment from 2 on is detected as well.
                    for (_, p) in segs.iter().skip(1) {
                        fs::remove_file(p).unwrap();
                    }
                    expect_tail_error(&dir, &tag);
                }
                let _ = fs::remove_dir_all(&dir);
            }
        }
    }
}

/// The tail manifest never changes what a torn last record means: with a manifest present
/// (rolled log), a torn last record is still repaired by `open`, at every cut offset.
#[test]
fn torn_last_record_is_tolerated_with_a_manifest() {
    let cfg = LogConfig { segment_size_threshold: ROLL };
    let dir = temp_dir();
    {
        let mut log = Log::open(&dir, cfg).unwrap();
        for id in 1..=4u64 {
            log.append_transaction(id, &payloads(id as u8, 2)).unwrap();
        }
    }
    let segs = list_segments(&dir).unwrap();
    assert!(segs.len() >= 2 && tail_present(&dir).is_some());
    let last = segs.last().unwrap().1.clone();
    let full = fs::read(&last).unwrap();
    for cut in 0..=full.len() {
        fs::write(&last, &full[..cut]).unwrap();
        let before = visible(&dir);
        drop(Log::open(&dir, cfg).unwrap_or_else(|e| panic!("cut={cut}: {e}")));
        assert_eq!(visible(&dir), before, "cut={cut}");
    }
}

/// A log from before the manifest existed (multi-segment, no `TAIL`) opens, replays, and is
/// upgraded by `open`; afterwards deleting the final segment is detected.
#[test]
fn legacy_log_without_manifest_is_accepted_then_upgraded() {
    let cfg = LogConfig { segment_size_threshold: ROLL };
    let dir = temp_dir();
    {
        let mut log = Log::open(&dir, cfg).unwrap();
        for id in 1..=4u64 {
            log.append_transaction(id, &payloads(id as u8, 2)).unwrap();
        }
    }
    fs::remove_file(dir.join(crate::tail::TAIL_FILE)).unwrap();
    let before = visible(&dir);
    drop(Log::open(&dir, cfg).unwrap());
    let last = list_segments(&dir).unwrap().last().unwrap().clone();
    assert_eq!(tail_present(&dir).unwrap().tail_index, last.0);
    fs::remove_file(&last.1).unwrap();
    expect_tail_error(&dir, "legacy");
    assert!(!before.is_empty());
}

/// `reset` removes the manifest first, so a crash at any step of it leaves a log that opens.
#[test]
fn reset_with_a_manifest_reopens_after_a_crash_at_every_step() {
    let cfg = LogConfig { segment_size_threshold: ROLL };
    let seed = |dir: &Path| {
        let mut log = Log::open(dir, cfg).unwrap();
        for id in 1..=4u64 {
            log.append_transaction(id, &payloads(id as u8, 2)).unwrap();
        }
        assert!(tail_present(dir).is_some());
        log
    };
    let dir = temp_dir();
    let mut log = seed(&dir);
    fault::install(None);
    log.reset().unwrap();
    let total = fault::take().steps;
    assert!(tail_present(&dir).is_none());
    for crash_at in 0..total {
        for power in [Power::None, Power::Lost] {
            let tag = format!("reset crash_at={crash_at} power={power:?}");
            let dir = temp_dir();
            let mut log = seed(&dir);
            fault::install(Some(Plan { crash_at, tear: Tear::None }));
            assert!(log.reset().is_err(), "{tag}");
            let state = fault::take();
            apply_power_loss(&state, power);
            fault::install(None);
            drop(log);
            drop(Log::open(&dir, cfg).unwrap_or_else(|e| panic!("{tag}: {e}")));
            replay(&dir).unwrap_or_else(|e| panic!("{tag}: {e}"));
        }
    }
}
