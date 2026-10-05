//! Real process-kill crash tests for the durable (write-ahead-log) facade (Unix only).
//!
//! The crash evidence in `src/durable_tests.rs` is simulated (drop the handles, damage the log
//! file). This file replaces that with a real `SIGKILL`.
//!
//! # Protocol
//!
//! The parent re-executes this very test binary (`child_main`, selected by environment
//! variables) as a child process. The child opens a durable database in a temp directory and
//! runs a deterministic stream of oracle transactions (seeded `nodus_oracle::gen_transaction`),
//! with small `DurableOptions` so the log bound forces automatic checkpoints inside commits,
//! plus explicit `Database::checkpoint` calls at seed-derived points. It reports over its
//! stdout pipe, one flushed line each (lines not starting with `@` are libtest noise):
//!
//! - `@B n`  commit number `n` is about to be made durable (written before `commit`);
//! - `@C n`  commit `n` returned `Ok` (the acknowledgement);
//! - `@P` / `@Q`  an explicit checkpoint starts / returned.
//!
//! The parent `SIGKILL`s the child at a randomised point (a random delay, the N-th message plus
//! a random sub-millisecond spin, or shortly after a `@P` so the kill lands inside a
//! checkpoint), then reopens the directory in-process and checks it against the oracle:
//!
//! 1. recovery succeeds (no `Error::Recovery`; the dead process released the directory lock);
//! 2. with `acked` = highest `@C` and `started` = highest `@B`, the recovered state equals the
//!    oracle model after exactly `k` commits for some `acked <= k <= started` (every
//!    acknowledged commit present; at most the single in-flight commit extra; never a partial
//!    commit, because each model state is a whole-transaction state);
//! 3. the read API agrees with the model, vertex and structural-edge counts agree, and a
//!    second reopen yields the same state (recovery is idempotent);
//! 4. the recovered database accepts further oracle transactions and checkpoints (ids and
//!    allocator state continue exactly as the model predicts) and survives another reopen.
//!
//! The expected model after each commit count comes from an in-memory replay of the same seed
//! in the parent, so the child never has to ship its state.
//!
//! # What this does NOT prove
//!
//! `SIGKILL` kills the process, not the machine. Written-but-unsynced data lives in the OS page
//! cache and survives it, so this test cannot detect a missing `fsync`/`F_FULLFSYNC`, a disk
//! that lies about flush, or reordering of un-synced writes -- that is power-cut territory and
//! is still unproven. What it does exercise for real: the process dying at an arbitrary
//! instruction (between and inside write syscalls, mid-checkpoint file creation, mid
//! `MANIFEST` publish, mid log reset), lock release, and recovery from the exact bytes left
//! behind. Kill points are randomised but the OS schedule is not seedable: a seed reproduces
//! the workload and the kill *plan*, not the exact interleaving. Only single-writer, single
//! child workloads are covered.
//!
//! Run the default (eight seeds, bounded) with `cargo test -p nodus --test kill_process`.
//! Long run (`NODUS_KILL_SEEDS` seeds from `NODUS_KILL_START`; defaults 300 from 1000):
//! `cargo test -p nodus --release --test kill_process -- --ignored --nocapture long_kill_campaign`.
#![cfg(unix)]

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use nodus::{Database, DurableOptions, EdgeId, Value, VertexId};
use nodus_oracle::{gen_transaction, Model, Op, Outcome, Rng, Transaction, COL, HYPER, IDREL, REL, ROLES};

const ENV_DIR: &str = "NODUS_KILL_CHILD_DIR";
const ENV_SEED: &str = "NODUS_KILL_CHILD_SEED";
/// Transactions the child attempts (aborts included) if it is never killed.
const CHILD_TXNS: usize = 220;

fn opts() -> DurableOptions {
    DurableOptions {
        drain_wait: Duration::from_millis(5),
        // tiny bound so the log fills and commits trigger automatic checkpoints often
        min_log_bound_bytes: 3 * 1024,
        log_bound_percent: 1,
        segment_size_bytes: 2 * 1024,
        ..DurableOptions::default()
    }
}

/// Database, oracle model, and the id lists the oracle's ops index into.
struct Run {
    db: Database,
    model: Model,
    verts: Vec<VertexId>,
    hedges: Vec<EdgeId>,
}

impl Run {
    fn new(db: Database) -> Self {
        Run { db, model: Model::default(), verts: Vec::new(), hedges: Vec::new() }
    }

    /// Commit number 1 of every run: the schema.
    fn declare(&self) {
        self.db
            .commit(|t| {
                t.declare_relation(REL)?;
                t.declare_identified_relation(IDREL)?;
                t.declare_hyper_relation(HYPER, &ROLES)?;
                t.declare_column(COL)
            })
            .unwrap();
    }

    /// Applies one oracle transaction; `before_commit` runs just before the durable commit.
    /// Returns whether it committed.
    fn apply(&mut self, txn: &Transaction, before_commit: &mut dyn FnMut()) -> bool {
        let mut t = self.db.try_write().unwrap();
        let mut model = self.model.clone();
        let (mut new_verts, mut new_hedges) = (Vec::new(), Vec::new());
        for op in &txn.ops {
            apply_op(&mut t, op, &mut model, &self.verts, &mut new_verts, &self.hedges, &mut new_hedges);
        }
        if txn.outcome == Outcome::Abort {
            t.abort();
            return false;
        }
        before_commit();
        t.commit().unwrap();
        self.model = model;
        self.verts.extend(new_verts);
        self.hedges.extend(new_hedges);
        true
    }
}

fn apply_op(
    t: &mut nodus::WriteTxn,
    op: &Op,
    model: &mut Model,
    base_verts: &[VertexId],
    new_verts: &mut Vec<VertexId>,
    base_hedges: &[EdgeId],
    new_hedges: &mut Vec<EdgeId>,
) {
    let vert = |i: usize, new: &Vec<VertexId>| {
        if i < base_verts.len() { Some(base_verts[i]) } else { new.get(i - base_verts.len()).copied() }
    };
    let hedge = |i: usize, new: &Vec<EdgeId>| {
        if i < base_hedges.len() { Some(base_hedges[i]) } else { new.get(i - base_hedges.len()).copied() }
    };
    match *op {
        Op::AddVertex => {
            let id = t.add_vertex().unwrap();
            model.live_vertices.insert(id.slot());
            new_verts.push(id);
        }
        Op::RemoveVertex(i) => {
            let Some(id) = vert(i, new_verts) else { return };
            if !t.contains_vertex(id) {
                return;
            }
            let slot = id.slot();
            t.remove_vertex(id).unwrap();
            model.remove_vertex(slot);
        }
        Op::AddEdge(i, j) => {
            let (Some(a), Some(b)) = (vert(i, new_verts), vert(j, new_verts)) else { return };
            if !t.contains_vertex(a) || !t.contains_vertex(b) {
                return;
            }
            t.add_edge(REL, a, b).unwrap();
            model.structural.insert((a.slot(), b.slot()));
        }
        Op::RemoveEdge(i, j) => {
            let (Some(a), Some(b)) = (vert(i, new_verts), vert(j, new_verts)) else { return };
            if !t.contains_vertex(a) || !t.contains_vertex(b) {
                return;
            }
            t.remove_edge(REL, a, b).unwrap();
            model.structural.remove(&(a.slot(), b.slot()));
        }
        Op::AddIdentifiedEdge(i, j) => {
            let (Some(a), Some(b)) = (vert(i, new_verts), vert(j, new_verts)) else { return };
            if !t.contains_vertex(a) || !t.contains_vertex(b) {
                return;
            }
            let e = t.add_identified_edge(IDREL, a, b).unwrap();
            model.identified.entry((a.slot(), b.slot())).or_default().push(e.to_raw());
        }
        Op::RemoveIdentifiedEdge(i, j) => {
            let (Some(a), Some(b)) = (vert(i, new_verts), vert(j, new_verts)) else { return };
            if !t.contains_vertex(a) || !t.contains_vertex(b) {
                return;
            }
            let key = (a.slot(), b.slot());
            let Some(list) = model.identified.get_mut(&key) else { return };
            let Some(raw) = list.pop() else { return };
            if list.is_empty() {
                model.identified.remove(&key);
            }
            t.remove_identified_edge(IDREL, a, b, EdgeId::from_raw(raw)).unwrap();
        }
        Op::CreateHyperedge => {
            let h = t.add_hyperedge(HYPER, &[]).unwrap();
            model.live_hyperedges.insert(h.slot());
            new_hedges.push(h);
        }
        Op::AddMember { h, role, v } => {
            let (Some(he), Some(vid)) = (hedge(h, new_hedges), vert(v, new_verts)) else { return };
            if !t.contains_vertex(vid) || !model.live_hyperedges.contains(&he.slot()) || t.members(HYPER, he, ROLES[0]).is_err() {
                return;
            }
            t.add_member(HYPER, he, ROLES[role], vid).unwrap();
            model.hyper.entry((he.slot(), role)).or_default().insert(vid.slot());
        }
        Op::RemoveMember { h, role, v } => {
            let (Some(he), Some(vid)) = (hedge(h, new_hedges), vert(v, new_verts)) else { return };
            if !t.contains_vertex(vid) || !model.live_hyperedges.contains(&he.slot()) || t.members(HYPER, he, ROLES[0]).is_err() {
                return;
            }
            t.remove_member(HYPER, he, ROLES[role], vid).unwrap();
            if let Some(set) = model.hyper.get_mut(&(he.slot(), role)) {
                set.remove(&vid.slot());
            }
        }
        Op::DeleteHyperedge(h) => {
            let Some(he) = hedge(h, new_hedges) else { return };
            if !model.live_hyperedges.contains(&he.slot()) || t.members(HYPER, he, ROLES[0]).is_err() {
                return;
            }
            t.remove_hyperedge(HYPER, he).unwrap();
            model.remove_hyperedge(he.slot());
        }
        Op::SetProperty(i, x) => {
            let Some(id) = vert(i, new_verts) else { return };
            if !t.contains_vertex(id) {
                return;
            }
            t.set_property(id, COL, Value::I64(x)).unwrap();
            model.props.insert(id.slot(), x);
        }
        Op::ClearProperty(i) => {
            let Some(id) = vert(i, new_verts) else { return };
            if !t.contains_vertex(id) {
                return;
            }
            t.set_property(id, COL, Value::Null).unwrap();
            model.props.remove(&id.slot());
        }
        Op::SetPolicy(_) => {}
    }
}

/// Compares a database's published state against the oracle model.
fn check_model(db: &Database, model: &Model) -> Result<(), String> {
    macro_rules! ens {
        ($a:expr, $b:expr, $($msg:tt)*) => {
            if $a != $b {
                return Err(format!("{}: {:?} != {:?}", format!($($msg)*), $a, $b));
            }
        };
    }
    let snap = db.snapshot();
    let live: BTreeSet<u64> = snap.vertices().iter().map(|v| v.slot()).collect();
    ens!(live, model.live_vertices, "live vertices");
    for &s in &model.live_vertices {
        let v = snap.vertex_at_slot(s).unwrap();
        let out: BTreeSet<u64> = snap.neighbours_out(REL, v).unwrap().iter().map(|x| x.slot()).collect();
        let want_out: BTreeSet<u64> = model.out(s).into_iter().collect();
        ens!(out, want_out, "out({s})");
        let inn: BTreeSet<u64> = snap.neighbours_in(REL, v).unwrap().iter().map(|x| x.slot()).collect();
        let want_in: BTreeSet<u64> = model.inn(s).into_iter().collect();
        ens!(inn, want_in, "in({s})");
        let prop = snap.get_property(v, COL).unwrap();
        let want = model.props.get(&s).map(|&x| Value::I64(x));
        ens!(prop, want, "prop({s})");
        for &t in &model.live_vertices {
            let tv = snap.vertex_at_slot(t).unwrap();
            let mut got: Vec<u64> = snap.edges_between(IDREL, v, tv).unwrap().iter().map(|e| e.to_raw()).collect();
            got.sort_unstable();
            let mut want: Vec<u64> = model.identified.get(&(s, t)).cloned().unwrap_or_default();
            want.sort_unstable();
            ens!(got, want, "identified({s},{t})");
        }
    }
    for &h in &model.live_hyperedges {
        let Some(e) = snap.hyperedge_at_slot(h) else { return Err(format!("hyperedge slot {h} not live")) };
        for (r, role) in ROLES.iter().enumerate() {
            let got: BTreeSet<u64> = snap.members(HYPER, e, role).unwrap().iter().map(|x| x.slot()).collect();
            let want: BTreeSet<u64> = model.members(h, r).into_iter().collect();
            ens!(got, want, "members({h},{role})");
        }
    }
    Ok(())
}


fn send(line: &str) {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{line}").unwrap();
    out.flush().unwrap();
}

/// The child: runs only when the parent set the environment; a plain `cargo test` skips it.
#[test]
fn child_main() {
    let (Some(dir), Ok(seed)) = (std::env::var_os(ENV_DIR), std::env::var(ENV_SEED)) else { return };
    let seed: u64 = seed.parse().unwrap();
    let mut rng = Rng::new(seed);
    // separate stream for checkpoint cadence so the op stream is identical in the parent
    let mut plan = Rng::new(seed ^ 0x5EED_C0DE);
    let mut run = Run::new(Database::open_with(PathBuf::from(dir), opts()).unwrap());
    let mut committed = 0u64;
    send("@B 1");
    run.declare();
    committed += 1;
    send("@C 1");
    for _ in 0..CHILD_TXNS {
        let len = 1 + rng.below(8);
        let t = gen_transaction(&mut rng, run.verts.len(), run.hedges.len(), len);
        let n = committed + 1;
        if run.apply(&t, &mut || send(&format!("@B {n}"))) {
            committed = n;
            send(&format!("@C {n}"));
        }
        if plan.chance(15) {
            send("@P");
            run.db.checkpoint().unwrap();
            send("@Q");
        }
    }
    send("@DONE");
}

type State = (Model, Vec<VertexId>, Vec<EdgeId>);

/// The expected state after each commit count `0..=N`, from an in-memory replay.
fn expected(seed: u64) -> Vec<State> {
    let mut rng = Rng::new(seed);
    let mut run = Run::new(Database::open_in_memory());
    let snap = |r: &Run| (r.model.clone(), r.verts.clone(), r.hedges.clone());
    let mut states = vec![snap(&run)];
    run.declare();
    states.push(snap(&run));
    for _ in 0..CHILD_TXNS {
        let len = 1 + rng.below(8);
        let t = gen_transaction(&mut rng, run.verts.len(), run.hedges.len(), len);
        if run.apply(&t, &mut || {}) {
            states.push(snap(&run));
        }
    }
    states
}

#[derive(Debug, Clone, Copy)]
enum Plan {
    /// Kill this long after the first message.
    Delay(Duration),
    /// Kill this many microseconds after the n-th `@B` (inside that commit's fsync window).
    AfterBegin(usize, u64),
    /// Kill this many microseconds after the n-th `@P` (inside the checkpoint).
    InCheckpoint(usize, u64),
}

fn make_plan(rng: &mut Rng) -> Plan {
    match rng.below(3) {
        0 => Plan::Delay(Duration::from_micros(rng.below(400_000) as u64)),
        1 => Plan::AfterBegin(1 + rng.below(40), rng.below(5000) as u64),
        _ => Plan::InCheckpoint(1 + rng.below(4), rng.below(6000) as u64),
    }
}

#[derive(Default, Debug)]
struct Seen {
    acked: u64,
    started: u64,
    in_checkpoint: bool,
    killed_by_signal: bool,
    recovered_k: u64,
}

impl Seen {
    /// Folds one protocol line in; returns `true` for `@DONE`.
    fn note(&mut self, line: &str) -> bool {
        let mut it = line[1..].split(' ');
        match (it.next(), it.next().and_then(|n| n.parse::<u64>().ok())) {
            (Some("B"), Some(n)) => self.started = self.started.max(n),
            (Some("C"), Some(n)) => self.acked = self.acked.max(n),
            (Some("P"), _) => self.in_checkpoint = true,
            (Some("Q"), _) => self.in_checkpoint = false,
            (Some("DONE"), _) => return true,
            _ => {}
        }
        false
    }
}

fn spin(us: u64) {
    let t = Instant::now();
    while t.elapsed() < Duration::from_micros(us) {
        std::hint::spin_loop();
    }
}

fn run_child_and_kill(dir: &Path, seed: u64, plan: Plan) -> Seen {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_main", "--nocapture", "--test-threads=1"])
        .env(ENV_DIR, dir)
        .env(ENV_SEED, seed.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn child");
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel::<String>();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if line.starts_with('@') && tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut o = Seen::default();
    let (mut ps, mut begins) = (0usize, 0usize);
    let start = Instant::now();
    let mut first_seen = None::<Instant>;
    loop {
        let timeout = match (plan, first_seen) {
            (Plan::Delay(d), Some(t0)) => d.saturating_sub(t0.elapsed()),
            _ => Duration::from_millis(50),
        };
        match rx.recv_timeout(timeout) {
            Ok(line) => {
                first_seen.get_or_insert_with(Instant::now);
                if o.note(&line) {
                    break;
                }
                if line == "@P" {
                    ps += 1;
                }
                if line.starts_with("@B") {
                    begins += 1;
                }
                match plan {
                    Plan::AfterBegin(n, us) if line.starts_with("@B") && begins >= n => {
                        spin(us);
                        break;
                    }
                    Plan::InCheckpoint(n, us) if line == "@P" && ps >= n => {
                        spin(us);
                        break;
                    }
                    _ => {}
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if matches!(plan, Plan::Delay(_)) && first_seen.is_some() {
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(60), "child made no progress for 60 s (seed {seed})");
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let _ = child.kill(); // SIGKILL on Unix; harmless if it already exited
    let status = child.wait().unwrap();
    use std::os::unix::process::ExitStatusExt;
    o.killed_by_signal = status.signal() == Some(libc::SIGKILL);
    // lines written before the kill are still in the pipe: drain them for exact counts
    reader.join().unwrap();
    for line in rx.try_iter() {
        o.note(&line);
    }
    o
}

fn recovered_k(db: &Database, states: &[State], lo: u64, hi: u64) -> Result<u64, String> {
    let mut errs = Vec::new();
    for k in lo..=hi {
        let Some((model, _, _)) = states.get(k as usize) else { return Err(format!("k={k} beyond oracle")) };
        match check_model(db, model) {
            Ok(()) => return Ok(k),
            Err(e) => errs.push(format!("k={k}: {e}")),
        }
    }
    Err(format!("state matches no commit count in {lo}..={hi} (partial or lost commit): {}", errs.join(" | ")))
}

fn counts_agree(db: &Database, model: &Model) -> Result<(), String> {
    let snap = db.snapshot();
    if snap.vertex_count() != model.live_vertices.len() {
        return Err(format!("vertex_count {} != {}", snap.vertex_count(), model.live_vertices.len()));
    }
    if snap.relation_kind(REL).is_some() {
        let nnz = snap.csr(REL).map_err(|e| e.to_string())?.nnz();
        if nnz != model.structural.len() {
            return Err(format!("structural nnz {nnz} != {}", model.structural.len()));
        }
    }
    Ok(())
}

fn verify(dir: &Path, seed: u64, states: &[State], o: &mut Seen) -> Result<(), String> {
    let db = Database::open_with(dir, opts()).map_err(|e| format!("recovery open failed: {e}"))?;
    if let Some(r) = db.needs_reopen() {
        return Err(format!("needs_reopen after recovery: {r}"));
    }
    let k = recovered_k(&db, states, o.acked, o.started.max(o.acked))?;
    o.recovered_k = k;
    let (model, verts, hedges) = states[k as usize].clone();
    counts_agree(&db, &model)?;
    drop(db);
    // idempotent recovery: a second reopen sees the same state
    let db = Database::open_with(dir, opts()).map_err(|e| format!("second open failed: {e}"))?;
    check_model(&db, &model).map_err(|e| format!("second reopen differs: {e}"))?;
    // the recovered database keeps working: further transactions continue the id space
    let mut run = Run { db, model, verts, hedges };
    let mut rng = Rng::new(seed ^ 0xA11CE);
    for i in 0..12 {
        let len = 1 + rng.below(6);
        let t = gen_transaction(&mut rng, run.verts.len(), run.hedges.len(), len);
        run.apply(&t, &mut || {});
        if i % 8 == 7 {
            run.db.checkpoint().map_err(|e| format!("post-recovery checkpoint: {e}"))?;
        }
    }
    check_model(&run.db, &run.model).map_err(|e| format!("post-recovery commits diverge: {e}"))?;
    let Run { db, model, .. } = run;
    drop(db);
    let db = Database::open_with(dir, opts()).map_err(|e| format!("post-recovery reopen failed: {e}"))?;
    check_model(&db, &model).map_err(|e| format!("post-recovery reopen differs: {e}"))
}

fn campaign(seeds: std::ops::Range<u64>) {
    let base = std::env::temp_dir().join(format!("nodus-kill-{}", std::process::id()));
    let (mut runs, mut signalled, mut mid_ckpt, mut present, mut absent) = (0, 0, 0, 0, 0);
    let mut failures = Vec::new();
    for seed in seeds {
        let states = expected(seed);
        let plan = make_plan(&mut Rng::new(seed ^ 0xB10C));
        let dir = base.join(format!("seed-{seed}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut o = run_child_and_kill(&dir, seed, plan);
        runs += 1;
        signalled += usize::from(o.killed_by_signal);
        mid_ckpt += usize::from(o.in_checkpoint && o.killed_by_signal);
        match verify(&dir, seed, &states, &mut o) {
            Ok(()) => {
                if o.started > o.acked {
                    if o.recovered_k == o.started {
                        present += 1;
                    } else {
                        absent += 1;
                    }
                }
                let _ = std::fs::remove_dir_all(&dir);
            }
            Err(e) => failures.push(format!("seed {seed} plan {plan:?} saw {o:?} dir {}: {e}", dir.display())),
        }
    }
    println!(
        "kill campaign: {runs} runs, {signalled} SIGKILLed ({mid_ckpt} during an explicit checkpoint), \
         {} finished before the kill; in-flight commit recovered present {present} / absent {absent}",
        runs - signalled
    );
    if failures.is_empty() {
        let _ = std::fs::remove_dir_all(&base);
    }
    assert!(failures.is_empty(), "crash-recovery failures:\n{}", failures.join("\n"));
}

/// Default bounded run: eight seeds, a few seconds.
#[test]
fn sigkill_recovers_every_acknowledged_commit() {
    if std::env::var_os(ENV_DIR).is_some() {
        return; // never recurse inside the child
    }
    campaign(1..9);
}

/// Long campaign; see the module docs for the command.
#[test]
#[ignore = "long: cargo test -p nodus --release --test kill_process -- --ignored --nocapture long_kill_campaign"]
fn long_kill_campaign() {
    if std::env::var_os(ENV_DIR).is_some() {
        return;
    }
    let n: u64 = std::env::var("NODUS_KILL_SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(300);
    let start: u64 = std::env::var("NODUS_KILL_START").ok().and_then(|s| s.parse().ok()).unwrap_or(1000);
    campaign(start..start + n);
}
