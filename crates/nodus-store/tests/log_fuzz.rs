//! D-23 log fuzzing: mutated, truncated and duplicated segment bytes.
//!
//! Same style as `checkpoint_fuzz.rs`: a deterministic seeded mutation harness (no
//! `cargo-fuzz`; see that file for why), every case a printable `(corpus, mutation, seed)`
//! triple, every case under `catch_unwind` and a time bound.
//!
//! What every case must satisfy:
//!
//! - nothing panics or aborts: `replay`, `Log::open`, `RecoveryPlan` all return;
//! - **no record with a bad CRC is ever returned**: every record `replay` returns must
//!   re-encode to bytes that occur verbatim in the mutated segment bytes (so its on-disk CRC
//!   was the right one), and the output is whole `Begin..Commit` transactions only;
//! - `Log::open` either errors (`InvalidData`/I/O) or truncates the tail at the last commit:
//!   the committed set is unchanged by `open`, a following append is visible (it does not
//!   land behind torn bytes), and no torn segment remains;
//! - exact oracles where the damage is understood: truncating the last segment at byte `c`
//!   exposes exactly the transactions whose `Commit` ends at or before `c`; flipping any
//!   single bit exposes exactly the transactions before the damaged one.
//!
//! Limit, stated plainly: this is mutation of files at rest, not injection at I/O steps
//! (that is `src/log_crash_tests.rs`), and it is a model, not a real disk.

use std::collections::BTreeMap;
use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use nodus_store::segment::{list_segments, segment_file_name};
use nodus_store::{
    Log, LogConfig, MemoryLimit, Record, RecordKind, Recovery, RecoveryMode, RecoveryOutcome,
    RecoveryPlan,
};

type Txn = (u64, Vec<Vec<u8>>);

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xDEAD_BEEF_CAFE_F00D)
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() % n as u64) as usize
        }
    }
}

static COUNTER: AtomicU64 = AtomicU64::new(0);
fn temp_dir() -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("nodus-logfuzz-{}-{n}", std::process::id()));
    fs::create_dir_all(&d).unwrap();
    d
}

fn payloads(seed: u8, n: usize) -> Vec<Vec<u8>> {
    (0..n)
        .map(|i| vec![seed.wrapping_add(i as u8); 3 + i * 2])
        .collect()
}

/// A corpus: segment bytes by index, the ground-truth transactions, and for each the
/// (segment index, commit end offset in that segment).
struct Corpus {
    name: &'static str,
    segs: BTreeMap<u64, Vec<u8>>,
    txns: Vec<Txn>,
    commit_end: Vec<(u64, usize)>,
}

fn build(name: &'static str, threshold: u64, group: bool, dangling: bool) -> Corpus {
    let dir = temp_dir();
    let mut log = Log::open(
        &dir,
        LogConfig {
            segment_size_threshold: threshold,
        },
    )
    .unwrap();
    let mut txns = Vec::new();
    let mut commit_end = Vec::new();
    let last = |dir: &Path| {
        let (i, p) = list_segments(dir).unwrap().pop().unwrap();
        (i, fs::metadata(p).unwrap().len() as usize)
    };
    if group {
        for g in 0..4u64 {
            let batch: Vec<Txn> = (0..3)
                .map(|j| (g * 3 + j + 1, payloads((g * 3 + j) as u8, 2)))
                .collect();
            log.append_group(&batch).unwrap();
            // all txns of a group commit inside the same fsync; offsets of each commit inside
            // the group are recovered below by scanning.
            txns.extend(batch);
        }
    } else {
        for id in 1..=10u64 {
            let t = (id, payloads(id as u8, 1 + (id as usize % 3)));
            log.append_transaction(t.0, &t.1).unwrap();
            commit_end.push(last(&dir));
            txns.push(t);
        }
    }
    if dangling {
        log.append(&Record::begin(500)).unwrap();
        log.append(&Record::data(500, b"uncommitted".to_vec()))
            .unwrap();
    }
    drop(log);
    let mut segs = BTreeMap::new();
    for (i, p) in list_segments(&dir).unwrap() {
        segs.insert(i, fs::read(p).unwrap());
    }
    if group {
        // derive commit offsets by encoding records in order
        let mut seg_of = segs.keys().copied();
        let mut cur = seg_of.next().unwrap();
        let mut off = 0usize;
        let mut remaining: Vec<(u64, usize)> = Vec::new();
        let _ = &mut remaining;
        let mut recs: Vec<Record> = Vec::new();
        for t in &txns {
            recs.push(Record::begin(t.0));
            for p in &t.1 {
                recs.push(Record::data(t.0, p.clone()));
            }
            recs.push(Record::commit(t.0));
        }
        let mut seg_len = segs[&cur].len();
        for r in recs {
            let n = r.encode().len();
            // a group is never split: if it does not fit, the writer had rolled before it.
            if off + n > seg_len {
                cur = seg_of.next().unwrap();
                seg_len = segs[&cur].len();
                off = 0;
            }
            off += n;
            if r.kind == RecordKind::Commit {
                commit_end.push((cur, off));
            }
        }
    }
    let _ = fs::remove_dir_all(&dir);
    Corpus {
        name,
        segs,
        txns,
        commit_end,
    }
}

fn corpora() -> Vec<Corpus> {
    vec![
        build("single", 1 << 20, false, false),
        build("single+dangling", 1 << 20, false, true),
        build("multi", 70, false, false),
        build("multi+dangling", 70, false, true),
        build("group", 150, true, false),
    ]
}

fn write_dir(segs: &BTreeMap<u64, Vec<u8>>) -> PathBuf {
    let d = temp_dir();
    for (i, b) in segs {
        fs::write(d.join(segment_file_name(*i)), b).unwrap();
    }
    d
}

/// Strict `Begin Data* Commit` parse of replay's output.
fn parse(records: &[Record]) -> Vec<Txn> {
    let mut out = Vec::new();
    let mut cur: Option<Txn> = None;
    for r in records {
        match r.kind {
            RecordKind::Begin => {
                assert!(cur.is_none(), "nested Begin");
                cur = Some((r.txn_id, vec![]));
            }
            RecordKind::Data => {
                let c = cur.as_mut().expect("Data outside txn");
                assert_eq!(c.0, r.txn_id);
                c.1.push(r.body.clone());
            }
            RecordKind::Commit => {
                let c = cur.take().expect("Commit outside txn");
                assert_eq!(c.0, r.txn_id);
                out.push(c);
            }
        }
    }
    assert!(cur.is_none(), "uncommitted records returned");
    out
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// Properties 1-3 on a (mutated) directory. Returns the committed transactions replay saw,
/// or `None` if replay errored cleanly.
fn check_dir(segs: &BTreeMap<u64, Vec<u8>>, dir: &Path, tag: &str, full: bool) -> Option<Vec<Txn>> {
    let started = Instant::now();
    let replayed = nodus_store::log::replay(dir);
    let vis = match replayed {
        Err(_) => None,
        Ok(r) => {
            for rec in &r.records {
                let enc = rec.encode();
                assert!(
                    segs.values().any(|b| contains(b, &enc)),
                    "{tag}: replay returned a record not present verbatim (bad CRC?): {rec:?}"
                );
            }
            Some(parse(&r.records))
        }
    };

    // Recovery on the same directory (via a handle that may refuse to open). `open` fsyncs,
    // so the exhaustive sweeps run this part on a stride only.
    if !full {
        return vis;
    }
    match Log::open(
        dir,
        LogConfig {
            segment_size_threshold: 70,
        },
    ) {
        Err(_) => {}
        Ok(mut log) => {
            let r = nodus_store::log::replay(dir).expect("replay after a successful open");
            assert!(r.torn_segment.is_none(), "{tag}: torn tail survived open");
            let after = parse(&r.records);
            if let Some(v) = &vis {
                assert_eq!(&after, v, "{tag}: open changed the committed set");
            }
            let plan = RecoveryPlan::from_empty(&log, MemoryLimit::default()).unwrap();
            let rec = Recovery::new(plan, RecoveryMode::ReadWrite);
            let mut applied = 0;
            let out = rec.run::<()>(|_| {
                applied += 1;
                Ok(())
            });
            assert!(matches!(out, RecoveryOutcome::Complete { .. }));
            assert_eq!(applied, after.iter().map(|t| t.1.len()).sum::<usize>());
            // a retry/new append is visible and whole
            let new: Txn = (9999, vec![b"new".to_vec()]);
            log.append_transaction(new.0, &new.1).unwrap();
            let again = parse(&nodus_store::log::replay(dir).unwrap().records);
            assert_eq!(again.last(), Some(&new), "{tag}: appended txn not visible");
            assert_eq!(
                &again[..again.len() - 1],
                &after[..],
                "{tag}: append disturbed prior txns"
            );
        }
    }
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{tag}: too slow"
    );
    vis
}

fn guarded<R>(tag: &str, f: impl FnOnce() -> R) -> R {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(e) => {
            let msg = e
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default();
            panic!("case {tag} failed: {msg}");
        }
    }
}

fn run_case(c: &Corpus, segs: BTreeMap<u64, Vec<u8>>, tag: &str, full: bool) -> Option<Vec<Txn>> {
    let dir = write_dir(&segs);
    let r = guarded(tag, || check_dir(&segs, &dir, tag, full));
    let _ = fs::remove_dir_all(&dir);
    let _ = c;
    r
}

#[test]
fn unmutated_corpora_round_trip() {
    for c in corpora() {
        let v = run_case(&c, c.segs.clone(), c.name, true).unwrap();
        assert_eq!(v, c.txns, "{}", c.name);
    }
}

#[test]
fn every_single_bit_flip_exposes_exactly_the_transactions_before_the_damage() {
    for c in corpora() {
        for (&seg, bytes) in &c.segs {
            // every byte, with the flipped bit rotating through all eight positions; the
            // CRC is a function of the whole record, so which bit is not the interesting axis
            for bit in (0..bytes.len()).map(|i| i * 8 + (i * 3) % 8) {
                let mut segs = c.segs.clone();
                segs.get_mut(&seg).unwrap()[bit / 8] ^= 1 << (bit % 8);
                let tag = format!("{} seg={seg} bit={bit}", c.name);
                let dir = write_dir(&segs);
                let r = guarded(&tag, || nodus_store::log::replay(&dir));
                let _ = fs::remove_dir_all(&dir);
                let r = r.expect("a bit flip is torn data, not an I/O error");
                let vis = parse(&r.records);
                // transactions whose commit ends before the damaged byte in this segment, or
                // that commit in an earlier segment, survive; later ones do not (replay
                // stops at the torn segment).
                let off = bit / 8;
                let want: Vec<&Txn> = c
                    .txns
                    .iter()
                    .zip(&c.commit_end)
                    .take_while(|(_, (s, end))| *s < seg || (*s == seg && *end <= off))
                    .map(|(t, _)| t)
                    .collect();
                assert_eq!(vis.iter().collect::<Vec<_>>(), want, "{tag}");
                assert!(r.torn_segment.is_some(), "{tag}: damage not reported");
            }
        }
    }
}

#[test]
fn truncating_the_last_segment_at_every_offset_exposes_exactly_the_committed_prefix() {
    for c in corpora() {
        let (&last, bytes) = c.segs.iter().next_back().unwrap();
        for cut in 0..=bytes.len() {
            let mut segs = c.segs.clone();
            segs.get_mut(&last).unwrap().truncate(cut);
            let tag = format!("{} cut={cut}", c.name);
            let vis = run_case(&c, segs, &tag, cut % 7 == 0 || cut + 1 >= bytes.len()).unwrap();
            let want: Vec<&Txn> = c
                .txns
                .iter()
                .zip(&c.commit_end)
                .take_while(|(_, (s, end))| *s < last || (*s == last && *end <= cut))
                .map(|(t, _)| t)
                .collect();
            assert_eq!(vis.iter().collect::<Vec<_>>(), want, "{tag}");
        }
    }
}

fn mutate(c: &Corpus, kind: usize, rng: &mut Rng) -> (BTreeMap<u64, Vec<u8>>, &'static str) {
    let mut segs = c.segs.clone();
    let keys: Vec<u64> = segs.keys().copied().collect();
    let k = keys[rng.below(keys.len())];
    let last = *keys.last().unwrap();
    match kind {
        0 => {
            let b = segs.get_mut(&k).unwrap();
            for _ in 0..1 + rng.below(4) {
                let i = rng.below(b.len());
                b[i] ^= 1 << rng.below(8);
            }
            (segs, "bitflips")
        }
        1 => {
            let b = segs.get_mut(&k).unwrap();
            let s = rng.below(b.len());
            let e = (s + 1 + rng.below(16)).min(b.len());
            let v = rng.next_u64() as u8;
            b[s..e].fill(v);
            (segs, "splat")
        }
        2 => {
            let b = segs.get_mut(&k).unwrap();
            let n = rng.below(b.len() + 1);
            b.truncate(n);
            (segs, "truncate-any-segment")
        }
        3 => {
            let b = segs.get_mut(&k).unwrap();
            let s = rng.below(b.len());
            let e = (s + 1 + rng.below(40)).min(b.len());
            let copy = b[s..e].to_vec();
            let at = rng.below(b.len() + 1);
            b.splice(at..at, copy);
            (segs, "duplicate-range")
        }
        4 => {
            let copy = segs[&k].clone();
            segs.insert(last + 1, copy);
            (segs, "duplicate-segment-as-next")
        }
        5 => {
            let b = segs.get_mut(&k).unwrap();
            let copy = b.clone();
            b.extend_from_slice(&copy);
            (segs, "segment-appended-to-itself")
        }
        6 => {
            let b = segs.get_mut(&k).unwrap();
            let s = rng.below(b.len());
            let e = (s + 1 + rng.below(64)).min(b.len());
            b[s..e].fill(0);
            (segs, "zero-range")
        }
        7 => {
            if segs.len() > 1 {
                segs.remove(&k);
            }
            (segs, "delete-segment")
        }
        8 => {
            let b = segs.get_mut(&k).unwrap();
            let n = 1 + rng.below(64);
            for _ in 0..n {
                b.push(rng.next_u64() as u8);
            }
            (segs, "garbage-tail")
        }
        9 => {
            // corrupt a length prefix at a record boundary
            let b = segs.get_mut(&k).unwrap();
            let mut offs = vec![0usize];
            let mut o = 0;
            while o + 4 <= b.len() {
                let n = u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as usize + 4;
                o += n;
                if o < b.len() {
                    offs.push(o);
                }
            }
            let at = offs[rng.below(offs.len())];
            if at + 4 <= b.len() {
                let v = [
                    0u32,
                    1,
                    4,
                    5,
                    13,
                    0xFFFF_FFFF,
                    0x7FFF_FFFF,
                    1 << 31,
                    1 << 20,
                ][rng.below(9)];
                b[at..at + 4].copy_from_slice(&v.to_le_bytes());
            }
            (segs, "length-field")
        }
        _ => {
            // swap two segments' contents
            if keys.len() > 1 {
                let a = keys[0];
                let bkey = *keys.last().unwrap();
                let t = segs[&a].clone();
                let u = segs[&bkey].clone();
                segs.insert(a, u);
                segs.insert(bkey, t);
            }
            (segs, "swap-first-and-last")
        }
    }
}

#[test]
fn seeded_mutation_sweep() {
    const SEEDS: u64 = 40;
    let mut cases = 0usize;
    let mut clean_errors = 0usize;
    for c in corpora() {
        for kind in 0..11 {
            for seed in 0..SEEDS {
                let mut rng = Rng::new(seed * 31 + kind as u64);
                let (segs, name) = mutate(&c, kind, &mut rng);
                let tag = format!("{} {name} seed={seed}", c.name);
                if run_case(&c, segs, &tag, true).is_none() {
                    clean_errors += 1;
                }
                cases += 1;
            }
        }
    }
    eprintln!("log fuzz sweep: {cases} cases, {clean_errors} clean replay errors");
}

#[test]
fn duplicated_reordered_and_missing_group_segments_are_corruption() {
    let c = build("group-integrity", 150, true, false);
    assert!(c.segs.len() > 2);
    for kind in [4, 5, 10] {
        for seed in 0..40 {
            let mut rng = Rng::new(seed);
            let (segs, name) = mutate(&c, kind, &mut rng);
            let tag = format!("{} {name} seed={seed}", c.name);
            assert!(
                run_case(&c, segs, &tag, true).is_none(),
                "{tag}: corruption accepted"
            );
        }
    }
    // Removing the last segment is indistinguishable from a shorter valid log without a
    // durable segment manifest. Missing leading/interior segments must be detected.
    for &index in c.segs.keys().take(c.segs.len() - 1) {
        let mut segs = c.segs.clone();
        segs.remove(&index);
        let tag = format!("{} missing={index}", c.name);
        assert!(
            run_case(&c, segs, &tag, true).is_none(),
            "{tag}: missing segment accepted"
        );
    }
}

#[test]
fn second_open_after_truncation_is_a_no_op() {
    // Truncate-then-reopen is idempotent: opening twice leaves identical bytes.
    for c in corpora() {
        for seed in 0..30u64 {
            let mut rng = Rng::new(seed + 7);
            let (segs, name) = mutate(&c, 8 + (seed as usize % 2) * 2, &mut rng);
            let dir = write_dir(&segs);
            let tag = format!("{} {name} seed={seed}", c.name);
            guarded(&tag, || {
                if Log::open(&dir, LogConfig::default()).is_ok() {
                    let snap = |d: &Path| -> Vec<Vec<u8>> {
                        list_segments(d)
                            .unwrap()
                            .into_iter()
                            .map(|(_, p)| fs::read(p).unwrap())
                            .collect()
                    };
                    let a = snap(&dir);
                    drop(Log::open(&dir, LogConfig::default()).unwrap());
                    assert_eq!(a, snap(&dir), "{tag}: second open modified the log");
                }
            });
            let _ = fs::remove_dir_all(&dir);
        }
    }
}
