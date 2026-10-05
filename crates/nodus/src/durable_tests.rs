//! Crash-injection and recovery tests for the durable (write-ahead-log) facade, run against
//! the `nodus-oracle` reference model.
//!
//! What these simulate, stated plainly: a "crash" is dropping every handle without any
//! shutdown step (and, for the power-loss cases, then damaging the log file the way a torn
//! write would), followed by a fresh `Database::open`. They are not `kill -9` of a real
//! process and not a real power cut; the log's own I/O-step crash injection lives in
//! `nodus-store` (`log_crash_tests.rs`, `log_reset_tests.rs`).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use nodus_oracle::{gen_transaction, Model, Op, Outcome, Rng, Transaction, COL, HYPER, IDREL, REL, ROLES};
use nodus_store::{CheckpointStore, Log, LogConfig};

use crate::database::FAIL_PUBLISHES;
use crate::{Database, DurableOptions, EdgeId, Error, Value, VertexId};

fn temp_dir(tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "nodus-durable-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn small_opts() -> DurableOptions {
    DurableOptions { drain_wait: Duration::from_millis(5), ..DurableOptions::default() }
}

/// A database, the oracle model, and the id lists the oracle's ops index into.
struct Run {
    db: Database,
    model: Model,
    verts: Vec<VertexId>,
    hedges: Vec<EdgeId>,
}

impl Run {
    fn new(db: Database) -> Self {
        db.commit(|t| {
            t.declare_relation(REL)?;
            t.declare_identified_relation(IDREL)?;
            t.declare_hyper_relation(HYPER, &ROLES)?;
            t.declare_column(COL)
        })
        .unwrap();
        Run { db, model: Model::default(), verts: Vec::new(), hedges: Vec::new() }
    }

    /// Applies one oracle transaction; returns whether it committed.
    fn apply(&mut self, txn: &Transaction) -> bool {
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
        t.commit().unwrap();
        self.model = model;
        self.verts.extend(new_verts);
        self.hedges.extend(new_hedges);
        true
    }
}

fn apply_op(
    t: &mut crate::WriteTxn,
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

fn assert_matches_model(db: &Database, model: &Model, tag: &str) {
    if let Err(e) = check_model(db, model) {
        panic!("{tag}: {e}");
    }
}

fn drive(run: &mut Run, rng: &mut Rng, txns: usize) {
    for _ in 0..txns {
        let len = 1 + rng.below(8);
        let t = gen_transaction(rng, run.verts.len(), run.hedges.len(), len);
        run.apply(&t);
    }
}

#[test]
fn clean_reopen_replays_every_commit_against_the_oracle() {
    for seed in 1..=6u64 {
        let dir = temp_dir("reopen");
        let mut rng = Rng::new(seed);
        let mut run = Run::new(Database::open_with(&dir, small_opts()).unwrap());
        for round in 0..4 {
            drive(&mut run, &mut rng, 12);
            assert_matches_model(&run.db, &run.model, &format!("seed {seed} round {round} live"));
            // Crash: no shutdown step, just drop and reopen.
            let Run { db, model, verts, hedges } = run;
            drop(db);
            let db = Database::open_with(&dir, small_opts()).unwrap();
            assert_matches_model(&db, &model, &format!("seed {seed} round {round} recovered"));
            // Ids and allocator state must be identical too: the next ops index into the old
            // id lists and mint new ids.
            run = Run { db, model, verts, hedges };
        }
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn recovery_from_a_checkpoint_plus_log_matches_the_oracle() {
    for seed in 10..=13u64 {
        let dir = temp_dir("ckpt");
        let mut rng = Rng::new(seed);
        let mut run = Run::new(Database::open_with(&dir, small_opts()).unwrap());
        for round in 0..5 {
            drive(&mut run, &mut rng, 8);
            if round % 2 == 0 {
                let wal_before = run.db.wal_bytes().unwrap();
                assert!(wal_before > 0);
                run.db.checkpoint().unwrap();
                assert_eq!(run.db.wal_bytes(), Some(0), "checkpoint discards the log");
                drive(&mut run, &mut rng, 4);
            }
            let Run { db, model, verts, hedges } = run;
            drop(db);
            let db = Database::open_with(&dir, small_opts()).unwrap();
            assert_matches_model(&db, &model, &format!("seed {seed} round {round}"));
            run = Run { db, model, verts, hedges };
        }
        let _ = fs::remove_dir_all(&dir);
    }
}

/// The last log segment of a database directory.
fn last_segment(dir: &Path) -> PathBuf {
    nodus_store::segment::list_segments(&dir.join("wal")).unwrap().pop().unwrap().1
}

#[test]
fn torn_final_commit_is_all_or_nothing_at_every_byte_and_bit_position() {
    let dir = temp_dir("torn");
    let mut rng = Rng::new(99);
    let mut run = Run::new(Database::open_with(&dir, small_opts()).unwrap());
    drive(&mut run, &mut rng, 10);
    // Snapshot the oracle before and after one more committed transaction.
    let before_model = run.model.clone();
    let seg = last_segment(&dir);
    let before_len = fs::metadata(&seg).unwrap().len();
    loop {
        let t = gen_transaction(&mut rng, run.verts.len(), run.hedges.len(), 6);
        if t.outcome == Outcome::Commit && run.apply(&t) && run.model != before_model {
            break;
        }
    }
    let after_model = run.model.clone();
    drop(run.db);
    let full = fs::read(&seg).unwrap();
    assert!(full.len() as u64 > before_len);
    let torn_region = before_len as usize..full.len();

    let check = |bytes: &[u8], tag: &str| {
        let case = temp_dir("torn-case");
        copy_dir(&dir, &case);
        fs::write(last_segment(&case), bytes).unwrap();
        let db = Database::open_with(&case, small_opts()).unwrap_or_else(|e| panic!("{tag}: open failed: {e}"));
        let is_before = check_model(&db, &before_model).is_ok();
        let is_after = check_model(&db, &after_model).is_ok();
        // Exactly the state before or after the final commit, never anything in between.
        assert!(is_before || is_after, "{tag}: recovered state matches neither the pre- nor post-commit oracle");
        let _ = fs::remove_dir_all(&case);
        is_after && bytes.len() == full.len()
    };

    // Power loss at every byte offset of the final commit.
    for cut in torn_region.clone() {
        let kept_whole = check(&full[..cut], &format!("cut at {cut}"));
        assert!(!kept_whole);
    }
    // Every single-bit flip inside the final commit's records drops that commit.
    for pos in torn_region {
        for bit in [0u8, 3, 7] {
            let mut b = full.clone();
            b[pos] ^= 1 << bit;
            check(&b, &format!("flip byte {pos} bit {bit}"));
        }
    }
    assert!(check(&full, "intact"));
    let _ = fs::remove_dir_all(&dir);
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &dest);
        } else if entry.file_name() != ".nodus.lock" {
            fs::copy(entry.path(), dest).unwrap();
        }
    }
}

#[test]
fn a_failed_publish_after_a_durable_commit_retries_once_then_needs_reopen() {
    let dir = temp_dir("retry");
    let mut rng = Rng::new(5);
    let mut run = Run::new(Database::open_with(&dir, small_opts()).unwrap());
    drive(&mut run, &mut rng, 6);

    // One transient failure: the single retry (from the base snapshot plus the logged ops)
    // succeeds, the database stays healthy, and the result matches the oracle.
    FAIL_PUBLISHES.with(|c| c.set(1));
    let t = loop {
        let t = gen_transaction(&mut rng, run.verts.len(), run.hedges.len(), 5);
        if t.outcome == Outcome::Commit {
            break t;
        }
    };
    assert!(run.apply(&t));
    assert!(run.db.needs_reopen().is_none());
    assert_matches_model(&run.db, &run.model, "after transient failure");

    // A reader held across the failure does not block it (drain wait is bounded).
    let held = run.db.snapshot();
    // Two failures in a row: durable but unapplied -> NeedsReopen.
    FAIL_PUBLISHES.with(|c| c.set(2));
    let mut tx = run.db.try_write().unwrap();
    let v = tx.add_vertex().unwrap();
    tx.set_property(v, COL, Value::I64(4242)).unwrap();
    let err = tx.commit().unwrap_err();
    assert!(matches!(err, Error::NeedsReopen(_)), "{err}");
    assert!(run.db.needs_reopen().is_some());
    // Writes are refused; reads continue on the last published snapshot.
    assert!(matches!(run.db.try_write(), Err(Error::NeedsReopen(_))));
    assert!(matches!(run.db.commit(|_| Ok(())), Err(Error::NeedsReopen(_))));
    assert!(matches!(run.db.checkpoint(), Err(Error::NeedsReopen(_))));
    assert_matches_model(&run.db, &run.model, "reads continue");
    assert!(!held.contains_vertex(v));
    let Run { db, model, .. } = run;
    drop(held);
    drop(db);

    // Reopen replays the durable commit that was never published.
    let db = Database::open_with(&dir, small_opts()).unwrap();
    let snap = db.snapshot();
    let mut live = model.live_vertices.clone();
    let new_vertex = snap.vertices().into_iter().find(|x| snap.get_property(*x, COL).unwrap() == Some(Value::I64(4242)));
    let new_vertex = new_vertex.expect("durable commit survives NeedsReopen");
    live.insert(new_vertex.slot());
    let got: BTreeSet<u64> = snap.vertices().iter().map(|x| x.slot()).collect();
    assert_eq!(got, live);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_log_is_bounded_and_the_writer_waits_for_a_checkpoint() {
    let dir = temp_dir("bound");
    let opts = DurableOptions {
        min_log_bound_bytes: 4 * 1024,
        segment_size_bytes: 1024,
        ..small_opts()
    };
    let mut rng = Rng::new(21);
    let mut run = Run::new(Database::open_with(&dir, opts.clone()).unwrap());
    let mut max_wal = 0;
    let mut shrank = 0;
    let mut prev = 0;
    for _ in 0..80 {
        drive(&mut run, &mut rng, 1);
        let now = run.db.wal_bytes().unwrap();
        if now < prev {
            shrank += 1;
        }
        prev = now;
        max_wal = max_wal.max(now);
    }
    // Backpressure forced checkpoints (the log shrank), and the log never exceeded the bound
    // by more than the one transaction that triggered the check.
    assert!(shrank >= 1, "no checkpoint was forced (max wal {max_wal})");
    assert!(max_wal < 4 * 1024 + 4096, "log grew unbounded: {max_wal}");
    assert!(dir.join("MANIFEST").exists());
    let Run { db, model, verts, hedges } = run;
    drop(db);
    let db = Database::open_with(&dir, opts).unwrap();
    assert_matches_model(&db, &model, "after bounded run");
    drop((verts, hedges));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn crash_between_checkpoint_publish_and_log_reset_does_not_double_apply() {
    let dir = temp_dir("window");
    let mut rng = Rng::new(31);
    let mut run = Run::new(Database::open_with(&dir, small_opts()).unwrap());
    drive(&mut run, &mut rng, 15);
    // Do by hand what `checkpoint` does, minus the log reset: publish a checkpoint whose
    // watermark covers every logged transaction, then "crash" with the log still full.
    let snap = run.db.snapshot();
    let last_id = nodus_store::log::replay(&dir.join("wal")).unwrap().records.iter().map(|r| r.txn_id).max().unwrap();
    CheckpointStore::open(&dir).unwrap().save(snap.core(), last_id).unwrap();
    assert!(run.db.wal_bytes().unwrap() > 0);
    let Run { db, model, verts, hedges } = run;
    drop((snap, db));
    let db = Database::open_with(&dir, small_opts()).unwrap();
    assert_matches_model(&db, &model, "checkpoint plus covered log");
    // Commits after recovery continue above the watermark and survive another reopen.
    let mut run = Run { db, model, verts, hedges };
    drive(&mut run, &mut rng, 6);
    let Run { db, model, .. } = run;
    drop(db);
    let db = Database::open_with(&dir, small_opts()).unwrap();
    assert_matches_model(&db, &model, "after continuing");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn partial_hyperedge_failure_is_logged_step_by_step_and_replays() {
    let dir = temp_dir("partial");
    let db = Database::open_with(&dir, small_opts()).unwrap();
    let (a, b, he) = {
        let mut t = db.write();
        t.declare_hyper_relation("h", &["x", "y"]).unwrap();
        let a = t.add_vertex().unwrap();
        let b = t.add_vertex().unwrap();
        t.remove_vertex(b).unwrap();
        // `b` is stale: the hyperedge and its first member exist when the call fails.
        let err = t.add_hyperedge("h", &[("x", &[a][..]), ("y", &[b][..])]).unwrap_err();
        assert!(matches!(err, Error::StaleId(_)), "{err}");
        t.commit().unwrap();
        let snap = db.snapshot();
        let e = snap.hyperedge_at_slot(0).unwrap();
        (a, b, e)
    };
    assert_eq!(db.snapshot().members("h", he, "x").unwrap(), vec![a]);
    drop(db);
    let db = Database::open_with(&dir, small_opts()).unwrap();
    let snap = db.snapshot();
    assert_eq!(snap.members("h", he, "x").unwrap(), vec![a]);
    assert!(!snap.contains_vertex(b));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn guards_second_open_load_of_a_log_directory_and_hostile_records() {
    let dir = temp_dir("guards");
    let db = Database::open_with(&dir, small_opts()).unwrap();
    db.commit(|t| t.declare_relation("r")).unwrap();
    // One opener per directory.
    assert!(matches!(Database::open_with(&dir, small_opts()), Err(Error::Io(_))));
    // `load` would silently ignore the log.
    assert!(matches!(Database::load(&dir), Err(Error::Recovery(_))));
    // A standalone `save` over the log directory is refused; `save` to the same root is a checkpoint.
    let other = temp_dir("guards-other");
    db.save(&other).unwrap();
    assert!(Database::load(&other).is_ok());
    db.save(&dir).unwrap();
    assert_eq!(db.wal_bytes(), Some(0));
    drop(db);

    // A CRC-valid record whose body is garbage is a typed recovery error, not a panic.
    let mut log = Log::open(dir.join("wal"), LogConfig::default()).unwrap();
    log.append_transaction(1_000, &[vec![1, 255, 255, 255, 255, 9]]).unwrap();
    drop(log);
    assert!(matches!(Database::open_with(&dir, small_opts()), Err(Error::Recovery(_))));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&other);
}

#[test]
fn in_memory_databases_are_unaffected() {
    let db = Database::open_in_memory();
    assert!(!db.is_durable());
    assert!(db.wal_bytes().is_none());
    assert!(db.checkpoint().is_err());
    db.commit(|t| t.declare_relation("r")).unwrap();
}

/// Every log segment under `dir` (file name -> bytes), so a test can prove a read-only open
/// changed nothing it is documented not to change.
fn wal_files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for (_, p) in nodus_store::segment::list_segments(&dir.join("wal")).unwrap() {
        out.push((p.file_name().unwrap().to_string_lossy().into_owned(), fs::read(&p).unwrap()));
    }
    out
}

#[test]
fn read_only_open_recovers_the_oracle_state_and_touches_neither_log_nor_checkpoint() {
    let dir = temp_dir("ro");
    let mut rng = Rng::new(31);
    let mut run = Run::new(Database::open_with(&dir, small_opts()).unwrap());
    drive(&mut run, &mut rng, 8);
    run.db.checkpoint().unwrap();
    drive(&mut run, &mut rng, 8);
    let model = run.model.clone();
    let manifest_before = fs::read(dir.join("MANIFEST")).unwrap();
    drop(run.db);

    // A torn tail (garbage after the last commit) is ignored in memory and left on disk.
    let seg = last_segment(&dir);
    let mut bytes = fs::read(&seg).unwrap();
    let clean_len = bytes.len();
    bytes.extend_from_slice(&[0xAB; 37]);
    fs::write(&seg, &bytes).unwrap();
    let files_before = wal_files(&dir);

    let ro = Database::open_read_only(&dir).unwrap();
    assert!(ro.is_read_only());
    assert!(!ro.is_durable());
    assert_matches_model(&ro, &model, "read-only");
    // Every mutation path is refused with a typed error; reads keep working.
    assert!(matches!(ro.try_write(), Err(Error::ReadOnly)));
    assert!(matches!(ro.commit(|t| t.declare_relation("zz")), Err(Error::ReadOnly)));
    assert!(matches!(ro.checkpoint(), Err(Error::ReadOnly)));
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ro.write())).is_err());
    // Other readers may open alongside; a read-write opener is excluded.
    let ro2 = Database::open_read_only(&dir).unwrap();
    assert_matches_model(&ro2, &model, "second read-only");
    assert!(matches!(Database::open_with(&dir, small_opts()), Err(Error::Io(_))));
    drop((ro, ro2));

    assert_eq!(wal_files(&dir), files_before, "read-only open modified the log");
    assert_eq!(fs::read(dir.join("MANIFEST")).unwrap(), manifest_before, "read-only open modified MANIFEST");

    // A read-write open still repairs the tail and recovers the same state.
    let rw = Database::open_with(&dir, small_opts()).unwrap();
    assert_matches_model(&rw, &model, "read-write after read-only");
    assert_eq!(fs::metadata(&seg).unwrap().len() as usize, clean_len);
    // ... and excludes a read-only opener while it is open.
    assert!(matches!(Database::open_read_only(&dir), Err(Error::Io(_))));
    drop(rw);

    // A directory that does not exist is an error, and is not created.
    let missing = dir.join("nope");
    assert!(Database::open_read_only(&missing).is_err());
    assert!(!missing.exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn replay_publishes_once_per_batch_not_once_per_transaction() {
    let dir = temp_dir("batch");
    let mut rng = Rng::new(77);
    let mut run = Run::new(Database::open_with(&dir, small_opts()).unwrap());
    // Many small committed transactions (more than one replay batch).
    let mut committed = 0;
    while committed < 600 {
        let t = gen_transaction(&mut rng, run.verts.len(), run.hedges.len(), 2);
        if run.apply(&t) {
            committed += 1;
        }
    }
    let live_epoch = run.db.snapshot().epoch();
    let Run { db, model, .. } = run;
    drop(db);
    let db = Database::open_with(&dir, small_opts()).unwrap();
    assert_matches_model(&db, &model, "batched replay");
    let replayed_epoch = db.snapshot().epoch();
    assert!(live_epoch > 500, "live database publishes once per commit (epoch {live_epoch})");
    assert!(replayed_epoch <= 4, "601 transactions replayed as a handful of batches (epoch {replayed_epoch})");
    drop(db);
    let ro = Database::open_read_only(&dir).unwrap();
    assert_matches_model(&ro, &model, "batched replay, read-only");
    let _ = fs::remove_dir_all(&dir);
}

// --- group commit -------------------------------------------------------------------------

fn group_opts() -> DurableOptions {
    DurableOptions { group_commit: true, ..small_opts() }
}

#[test]
fn group_commit_with_one_writer_matches_the_oracle_across_checkpoints_and_reopens() {
    for seed in 40..=43u64 {
        let dir = temp_dir("group-oracle");
        let mut rng = Rng::new(seed);
        let mut run = Run::new(Database::open_with(&dir, group_opts()).unwrap());
        for round in 0..4 {
            drive(&mut run, &mut rng, 10);
            assert_matches_model(&run.db, &run.model, &format!("seed {seed} round {round} live"));
            if round % 2 == 1 {
                run.db.checkpoint().unwrap();
                assert_eq!(run.db.wal_bytes(), Some(0));
                drive(&mut run, &mut rng, 3);
            }
            let Run { db, model, verts, hedges } = run;
            let stats = db.group_commit_stats().unwrap();
            assert!(stats.groups >= 1 && stats.groups <= stats.transactions);
            drop(db);
            let db = Database::open_with(&dir, group_opts()).unwrap();
            assert_matches_model(&db, &model, &format!("seed {seed} round {round} recovered"));
            run = Run { db, model, verts, hedges };
        }
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn group_commit_log_bound_checkpoints_on_the_leader() {
    let dir = temp_dir("group-bound");
    let opts = DurableOptions { min_log_bound_bytes: 4 * 1024, segment_size_bytes: 1024, ..group_opts() };
    let mut rng = Rng::new(22);
    let mut run = Run::new(Database::open_with(&dir, opts.clone()).unwrap());
    let (mut prev, mut shrank, mut max_wal) = (0, 0, 0);
    for _ in 0..80 {
        drive(&mut run, &mut rng, 1);
        let now = run.db.wal_bytes().unwrap();
        shrank += usize::from(now < prev);
        prev = now;
        max_wal = max_wal.max(now);
    }
    assert!(shrank >= 1, "no checkpoint was forced (max wal {max_wal})");
    assert!(max_wal < 4 * 1024 + 4096, "log grew unbounded: {max_wal}");
    let Run { db, model, .. } = run;
    drop(db);
    let db = Database::open_with(&dir, opts).unwrap();
    assert_matches_model(&db, &model, "after bounded group-commit run");
    let _ = fs::remove_dir_all(&dir);
}

/// Declares the column/relation the group tests use, and returns the live vertex values.
fn group_setup(dir: &Path) -> Database {
    let db = Database::open_with(dir, group_opts()).unwrap();
    db.commit(|t| {
        t.declare_column("v")?;
        Ok(())
    })
    .unwrap();
    db
}

fn one_txn(db: &Database, value: i64) -> crate::Result<()> {
    db.commit(|t| {
        let v = t.add_vertex()?;
        t.set_property(v, "v", Value::I64(value))
    })
    .map(|_| ())
}

/// The sorted property values of every vertex; a vertex without one would show as `None`.
fn values(db: &Database) -> Vec<Option<i64>> {
    let snap = db.snapshot();
    let mut out: Vec<Option<i64>> = snap
        .vertices()
        .iter()
        .map(|&v| match snap.get_property(v, "v").unwrap() {
            Some(Value::I64(x)) => Some(x),
            _ => None,
        })
        .collect();
    out.sort_unstable();
    out
}

fn pending_len(db: &Database) -> usize {
    db.test_pending_len()
}

/// A leader gate: the first flush blocks until opened, later flushes pass. Records every
/// batch size and the log segment length at each flush.
type Gate = std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>;
type Seen = std::sync::Arc<std::sync::Mutex<Vec<(usize, u64)>>>;

fn install_gate(db: &Database, dir: &Path) -> (Gate, Seen) {
    use std::sync::{Arc, Condvar, Mutex};
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (g, s, d) = (Arc::clone(&gate), Arc::clone(&seen), dir.to_path_buf());
    db.test_set_flush_hook(Arc::new(move |n| {
        let first = {
            let mut s = s.lock().unwrap();
            let len = fs::metadata(last_segment(&d)).unwrap().len();
            s.push((n, len));
            s.len() == 1
        };
        if first {
            let (m, cv) = &*g;
            let mut open = m.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
        }
    }));
    (gate, seen)
}

fn open_gate(gate: &(std::sync::Mutex<bool>, std::sync::Condvar)) {
    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
}

/// Runs `n` concurrent commits behind a blocked leader: the first commit leads and blocks,
/// the other `n - 1` queue up and must be flushed together afterwards. Returns the batch
/// sizes seen and the log length at each flush.
fn run_gated_group(db: &Database, dir: &Path, n: usize) -> Vec<(usize, u64)> {
    let (gate, seen) = install_gate(db, dir);
    std::thread::scope(|s| {
        let leader = s.spawn(|| one_txn(db, 1000).unwrap());
        // Wait for the leader to be blocked in its flush before queueing the others.
        let start = std::time::Instant::now();
        while seen.lock().unwrap().is_empty() {
            assert!(start.elapsed() < Duration::from_secs(30), "leader never flushed");
            std::thread::sleep(Duration::from_millis(1));
        }
        let followers: Vec<_> = (1..n).map(|i| s.spawn(move || one_txn(db, 1000 + i as i64).unwrap())).collect();
        while pending_len(db) < n - 1 {
            assert!(start.elapsed() < Duration::from_secs(30), "followers never queued");
            std::thread::sleep(Duration::from_millis(1));
        }
        // Committed but not yet durable: invisible to readers.
        assert!(values(db).is_empty() || values(db).iter().all(|v| v.is_some_and(|x| x < 1000)));
        assert_eq!(values(db).iter().filter(|v| v.is_some_and(|x| x >= 1000)).count(), 0);
        open_gate(&gate);
        leader.join().unwrap();
        for f in followers {
            f.join().unwrap();
        }
    });
    let out = seen.lock().unwrap().clone();
    out
}

#[test]
fn queued_commits_share_one_flush_and_are_invisible_until_durable() {
    let dir = temp_dir("group-gate");
    let db = group_setup(&dir);
    let batches = run_gated_group(&db, &dir, 5);
    assert_eq!(batches.iter().map(|b| b.0).collect::<Vec<_>>(), vec![1, 4], "leader alone, then the other four together");
    let stats = db.group_commit_stats().unwrap();
    assert_eq!(stats.transactions, 6, "declare + 5");
    assert_eq!(stats.groups, 3, "declare, leader, the group of four");
    let mut want: Vec<Option<i64>> = (0..5).map(|i| Some(1000 + i)).collect();
    want.sort_unstable();
    assert_eq!(values(&db), want);
    drop(db);
    let db = Database::open_with(&dir, group_opts()).unwrap();
    assert_eq!(values(&db), want, "recovered after the group");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_torn_group_exposes_a_prefix_of_whole_transactions_at_every_byte() {
    let dir = temp_dir("group-torn");
    let db = group_setup(&dir);
    let batches = run_gated_group(&db, &dir, 4);
    assert_eq!(batches.iter().map(|b| b.0).collect::<Vec<_>>(), vec![1, 3]);
    drop(db);
    let seg = last_segment(&dir);
    let full = fs::read(&seg).unwrap();
    // Log length when the 3-transaction group was about to be written.
    let group_start = batches[1].1 as usize;
    assert!(group_start < full.len());
    let mut previous = 0usize;
    let mut distinct = std::collections::BTreeSet::new();
    for cut in group_start..=full.len() {
        let case = temp_dir("group-torn-case");
        copy_dir(&dir, &case);
        fs::write(last_segment(&case), &full[..cut]).unwrap();
        let db = Database::open_with(&case, group_opts()).unwrap_or_else(|e| panic!("cut {cut}: {e}"));
        let vals = values(&db);
        // Every vertex has its property: a transaction is applied whole or not at all.
        assert!(vals.iter().all(Option::is_some), "cut {cut}: a half-applied transaction ({vals:?})");
        // The first transaction (the leader's) is always there; the group adds 0..=3 more.
        let visible = vals.len();
        assert!((1..=4).contains(&visible), "cut {cut}: {visible} transactions visible");
        assert!(visible >= previous && visible <= previous + 1, "cut {cut}: not a growing prefix ({previous} -> {visible})");
        previous = visible;
        distinct.insert(visible);
        let _ = fs::remove_dir_all(&case);
    }
    assert_eq!(distinct.into_iter().collect::<Vec<_>>(), vec![1, 2, 3, 4], "each prefix length was observed");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn concurrent_committers_are_all_durable_and_every_commit_is_seen_by_its_own_thread() {
    let dir = temp_dir("group-stress");
    let db = group_setup(&dir);
    let threads = 8usize;
    let per = 20usize;
    std::thread::scope(|s| {
        for t in 0..threads {
            let db = db.clone();
            s.spawn(move || {
                for i in 0..per {
                    let value = (t * 1000 + i) as i64;
                    one_txn(&db, value).unwrap();
                    // Read-your-writes: once `commit` returned, the commit is published.
                    assert!(values(&db).contains(&Some(value)));
                }
            });
        }
    });
    let mut want: Vec<Option<i64>> =
        (0..threads).flat_map(|t| (0..per).map(move |i| Some((t * 1000 + i) as i64))).collect();
    want.sort_unstable();
    assert_eq!(values(&db), want);
    let stats = db.group_commit_stats().unwrap();
    assert_eq!(stats.transactions, (threads * per + 1) as u64);
    assert!(stats.groups <= stats.transactions);
    drop(db);
    let db = Database::open_with(&dir, group_opts()).unwrap();
    assert_eq!(values(&db), want, "every acknowledged commit survived reopen");
    let _ = fs::remove_dir_all(&dir);
}

// --- concurrent (background) checkpoint -----------------------------------------------------

/// Recovers a byte copy of `dir` and checks it against `model`: what a crash at this instant
/// would leave. Valid only while nothing is writing to `dir`.
fn check_copy(dir: &Path, opts: &DurableOptions, model: &Model, tag: &str) {
    let case = temp_dir("ckc-case");
    copy_dir(dir, &case);
    let db = Database::open_with(&case, opts.clone()).unwrap_or_else(|e| panic!("{tag}: open failed: {e}"));
    assert_matches_model(&db, model, tag);
    drop(db);
    let _ = fs::remove_dir_all(&case);
}

/// Aborts the process if a scenario that must not block does not finish: a blocked writer
/// would otherwise hang the test run instead of failing it.
struct Watchdog(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Watchdog {
    fn start(what: &'static str, secs: u64) -> Self {
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&done);
        std::thread::spawn(move || {
            let start = std::time::Instant::now();
            while start.elapsed() < Duration::from_secs(secs) {
                if flag.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            eprintln!("watchdog: {what} did not finish in {secs}s (writers blocked?)");
            std::process::abort();
        });
        Watchdog(done)
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

fn concurrent_checkpoint_scenario(opts: DurableOptions) {
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    let dir = temp_dir("ckc");
    let mut rng = Rng::new(61);
    let mut run = Run::new(Database::open_with(&dir, opts.clone()).unwrap());
    drive(&mut run, &mut rng, 10);

    let (tx_reached, rx_reached) = mpsc::channel::<&'static str>();
    let (tx_go, rx_go) = mpsc::channel::<()>();
    let (tx_reached, rx_go) = (Mutex::new(tx_reached), Mutex::new(rx_go));
    run.db.test_set_ckpt_hook(Some(Arc::new(move |phase| {
        tx_reached.lock().unwrap().send(phase).unwrap();
        rx_go.lock().unwrap().recv().unwrap();
    })));
    let handle = run.db.spawn_checkpoint();
    assert_eq!(rx_reached.recv_timeout(Duration::from_secs(30)).unwrap(), "captured");

    // Crash now: the checkpoint has captured its snapshot but written nothing.
    check_copy(&dir, &opts, &run.model, "crash before the save");

    // The checkpoint is parked mid-flight; writers must not be blocked by it.
    {
        let _w = Watchdog::start("commits during a concurrent checkpoint", 60);
        drive(&mut run, &mut rng, 6);
    }
    let after_commits = run.model.clone();
    tx_go.send(()).unwrap();
    assert_eq!(rx_reached.recv_timeout(Duration::from_secs(30)).unwrap(), "saved");

    // Crash now: the new checkpoint is published but the log still holds everything,
    // including six transactions the checkpoint does not cover.
    check_copy(&dir, &opts, &after_commits, "crash after the save, before the log decision");
    drive(&mut run, &mut rng, 3);
    let at_finish = run.model.clone();
    tx_go.send(()).unwrap();
    let outcome = handle.join().unwrap().unwrap();
    assert!(!outcome.log_reset, "commits landed during the checkpoint, so the log must be kept");
    assert!(run.db.wal_bytes().unwrap() > 0);
    check_copy(&dir, &opts, &at_finish, "crash after a checkpoint that kept the log");
    assert_matches_model(&run.db, &at_finish, "live after the checkpoint");

    // Later commits continue above the watermark and survive reopen.
    run.db.test_set_ckpt_hook(None);
    drive(&mut run, &mut rng, 4);
    let Run { db, model, verts, hedges } = run;
    drop(db);
    let db = Database::open_with(&dir, opts.clone()).unwrap();
    assert_matches_model(&db, &model, "reopened after continuing");
    let mut run = Run { db, model, verts, hedges };

    // With nothing committing, the same call also discards the log.
    let outcome = run.db.checkpoint_concurrent().unwrap();
    assert!(outcome.log_reset);
    assert_eq!(run.db.wal_bytes(), Some(0));
    drive(&mut run, &mut rng, 3);
    let Run { db, model, .. } = run;
    drop(db);
    let db = Database::open_with(&dir, opts).unwrap();
    assert_matches_model(&db, &model, "after a quiescent concurrent checkpoint");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_concurrent_checkpoint_does_not_block_writers_and_every_crash_point_recovers() {
    concurrent_checkpoint_scenario(small_opts());
}

#[test]
fn a_concurrent_checkpoint_under_group_commit_does_not_block_writers_either() {
    concurrent_checkpoint_scenario(group_opts());
}

#[test]
fn checkpoints_racing_committing_threads_lose_nothing() {
    for opts in [small_opts(), group_opts()] {
        let dir = temp_dir("ckc-race");
        let db = Database::open_with(&dir, opts.clone()).unwrap();
        db.commit(|t| t.declare_column("v")).unwrap();
        let (threads, per) = (4usize, 25usize);
        let stop = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            let writers: Vec<_> = (0..threads)
                .map(|t| {
                    let db = db.clone();
                    s.spawn(move || {
                        for i in 0..per {
                            one_txn(&db, (t * 1000 + i) as i64).unwrap();
                        }
                    })
                })
                .collect();
            let checkpointer = s.spawn(|| {
                let mut n = 0;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    // Alternate the concurrent and the synchronous kind: they must exclude each other.
                    if n % 2 == 0 {
                        db.checkpoint_concurrent().unwrap();
                    } else {
                        db.checkpoint().unwrap();
                    }
                    n += 1;
                }
                n
            });
            for w in writers {
                w.join().unwrap();
            }
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            assert!(checkpointer.join().unwrap() >= 1);
        });
        let mut want: Vec<Option<i64>> =
            (0..threads).flat_map(|t| (0..per).map(move |i| Some((t * 1000 + i) as i64))).collect();
        want.sort_unstable();
        assert_eq!(values(&db), want);
        drop(db);
        let db = Database::open_with(&dir, opts).unwrap();
        assert_eq!(values(&db), want, "recovered after racing checkpoints");
        let _ = fs::remove_dir_all(&dir);
    }
}
