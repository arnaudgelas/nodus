//! Hypergraph read-path and traversal/gather split, with oracle correctness checks.
//!
//! `split.rs` and `readpath.rs` measure binary graphs only. This module measures the hyper
//! operators of `docs/design/04-query-and-operators.md` on a hypergraph loaded from a HIF
//! JSON file or from Benson's simplex format ([`crate::hyperfmt`]):
//!
//! | op | public API measured | raw topology work (the "matrix" half) |
//! |---|---|---|
//! | `members` | `PublishedHyperRelation::members` | `levels_col` (D-08 transposed row) |
//! | `incident` | `PublishedHyperRelation::incident` | `levels_row` |
//! | `comembership_frontier_k` | `Query::comembership(.., Frontier)` on a k-vertex set | `levels_row` per vertex + `levels_col` per incident hyperedge |
//! | `hyper_expand_k` | `Query::hyper_expand` on the same set (same code path as above; measured separately) | same |
//! | `role_and` | `HyperEdgeQuery::from_role(v1).and_role(v2)` | two `levels_row` + sorted-merge intersection |
//! | `comembership_matrix` | `Query::comembership(.., Matrix{budget})` | (one `mxm`; whole call) |
//!
//! Method, as in `split.rs`: the *same* work is run twice, once stopping at raw slot indices
//! (topology) and once through the public API (total); the gather share is
//! `1 - topology/total`. Everything is warmed first. For the expand operators a third loop,
//! `slot`, dedups the raw slots into a sorted `Vec<u64>` with no ids and no `HashSet`. That
//! is **a benchmark-local lower bound, not an engine code path**: the engine has no
//! slot-level hyper frontier (binary relations do, `nodus_algo::frontier`), and the `slot`
//! column says what one would buy, no more.
//!
//! # Oracle
//!
//! The oracle is the input [`HyperList`] itself plus an inverted index built here from it,
//! with no GraphBLAS involved. Before any timing, every operator's result is compared to
//! the oracle's: `members` for every hyperedge, `incident` for every vertex (a strided
//! sample of at most `--oracle-cap` of each when the data is larger, and the record says
//! `sampled`), `comembership`/`hyper_expand` for the timed frontiers, the matrix form against the
//! frontier form (or, when over budget, that the refusal is exactly the cardinality guard),
//! and `role_and`/`role_or`/`members` on co-member pairs. Any mismatch aborts with a non-zero
//! exit; a run that printed numbers has passed its checks.
//!
//! Repeats: `--reps R` repeats the whole timing block R times in-process and reports the
//! median, min and max over reps of each per-call mean.

use std::collections::HashSet;
use std::path::Path;
use std::time::Instant;

use nodus_algo::{ComembershipForm, HyperEdgeQuery, Query, QueryError};
use nodus_core::id::{EdgeId, VertexId};
use nodus_core::{level, CompactionPolicy, Database, Snapshot};

use crate::build::{self, Kind, REL};
use crate::followups::{flag, has, parse_flag, Stat};
use crate::gen::HyperList;
use crate::meter;
use crate::rng::Rng;

const USAGE: &str = "\
nodus-bench hyperpath --path FILE [--calls N] [--reps R] [--frontier K] [--json]
                      [--matrix-budget B] [--oracle-cap N] [--no-matrix]
    FILE is HIF JSON, or the -nverts.txt of a Benson simplex dataset.
";

/// One operator's result over `reps` repetitions. Times are ns per call.
#[derive(Debug, Clone)]
pub struct OpRow {
    /// Operator name.
    pub op: String,
    /// Frontier size (1 for single-vertex / single-hyperedge ops).
    pub k: usize,
    /// Calls per repetition.
    pub calls: usize,
    /// Mean result size (vertices or hyperedges), from the oracle pass.
    pub result_mean: f64,
    /// Public-API time.
    pub total: Stat,
    /// Raw topology time (zeros when the operator has no separable half).
    pub topo: Stat,
    /// Benchmark-local slot-level dedup path (`n == 0` when not applicable).
    pub slot: Stat,
    /// Gather share `1 - topo/total` per repetition.
    pub gather: Stat,
}

/// One oracle check's outcome.
#[derive(Debug, Clone)]
pub struct Check {
    /// What was compared.
    pub name: String,
    /// Items compared.
    pub checked: u64,
    /// Items that differed.
    pub mismatches: u64,
    /// `Some(n)` when only a stride sample of the population (size `n`) was compared.
    pub sampled_of: Option<u64>,
}

/// The oracle: an inverted index of the input, independent of the engine.
struct Oracle<'a> {
    h: &'a HyperList,
    /// vertex slot -> hyperedge indices containing it (ascending).
    inc: Vec<Vec<u32>>,
}

impl<'a> Oracle<'a> {
    fn new(h: &'a HyperList) -> Self {
        let mut inc: Vec<Vec<u32>> = vec![Vec::new(); h.n_vertices as usize];
        for (i, e) in h.edges.iter().enumerate() {
            for &v in e {
                inc[v as usize].push(i as u32);
            }
        }
        Oracle { h, inc }
    }

    /// Vertices sharing a hyperedge with any of `f` (including `f`'s members themselves).
    fn expand(&self, f: &[u64]) -> Vec<u64> {
        let mut seen: HashSet<u32> = HashSet::new();
        let mut out: Vec<u64> = Vec::new();
        for &v in f {
            for &e in &self.inc[v as usize] {
                if seen.insert(e) {
                    out.extend(self.h.edges[e as usize].iter().copied());
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    fn sum_sq(&self) -> u128 {
        self.h.edges.iter().map(|e| (e.len() as u128) * (e.len() as u128)).sum()
    }
}

fn sorted_slots(ids: impl IntoIterator<Item = VertexId>) -> Vec<u64> {
    let mut v: Vec<u64> = ids.into_iter().map(VertexId::slot).collect();
    v.sort_unstable();
    v
}

fn intersect_sorted(a: &[u64], b: &[u64]) -> Vec<u64> {
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out
}

/// Evenly strided sample of `0..n` (all of it when `n <= cap`).
fn strided(n: usize, cap: usize) -> Vec<usize> {
    if n <= cap {
        return (0..n).collect();
    }
    let step = n as f64 / cap as f64;
    (0..cap).map(|i| ((i as f64 * step) as usize).min(n - 1)).collect()
}

struct Workload {
    /// Hyperedges to probe `members` with (indices).
    edges: Vec<usize>,
    /// Non-isolated vertices to probe `incident` with.
    verts: Vec<usize>,
    /// Frontier sets of size 1, as slots.
    f1: Vec<Vec<u64>>,
    /// Frontier sets of size k, as slots.
    fk: Vec<Vec<u64>>,
    /// Co-member pairs (both are members of one hyperedge), as slots.
    pairs: Vec<(u64, u64)>,
}

fn workload(h: &HyperList, o: &Oracle, calls: usize, k: usize, seed: u64) -> Workload {
    let nz: Vec<usize> = (0..h.n_vertices as usize).filter(|&v| !o.inc[v].is_empty()).collect();
    let edges_ok: Vec<usize> = (0..h.edges.len()).collect();
    let mut rng = Rng::new(seed);
    let verts: Vec<usize> = strided(nz.len(), calls).into_iter().map(|i| nz[i]).collect();
    let edges: Vec<usize> = strided(edges_ok.len(), calls);
    let f1 = verts.iter().map(|&v| vec![v as u64]).collect();
    let fk = (0..calls)
        .map(|_| {
            let mut s: Vec<u64> = (0..k).map(|_| nz[rng.below(nz.len() as u64) as usize] as u64).collect();
            s.sort_unstable();
            s.dedup();
            s
        })
        .collect();
    let mut pairs = Vec::new();
    for &ei in &strided(h.edges.len(), calls * 4) {
        let e = &h.edges[ei];
        if e.len() >= 2 && pairs.len() < calls {
            let a = rng.below(e.len() as u64) as usize;
            let mut b = rng.below(e.len() as u64 - 1) as usize;
            if b >= a {
                b += 1;
            }
            pairs.push((e[a], e[b]));
        }
    }
    Workload { edges, verts, f1, fk, pairs }
}

struct Ctx<'s> {
    snap: &'s Snapshot,
    vids: &'s [VertexId],
    eids: Vec<EdgeId>,
    role: &'static str,
}

fn push(checks: &mut Vec<Check>, name: &str, checked: u64, mism: u64, sampled_of: Option<u64>) {
    checks.push(Check { name: name.into(), checked, mismatches: mism, sampled_of });
}

/// Compare every operator to the oracle. Returns the checks and the mean result sizes
/// `(members, incident, comembership_1, comembership_k, role_and)`.
#[allow(clippy::too_many_arguments)]
fn verify(c: &Ctx, o: &Oracle, w: &Workload, oracle_cap: usize, matrix_budget: u64, matrix: bool) -> Result<(Vec<Check>, [f64; 5]), String> {
    let snap = c.snap;
    let rel = snap.hyper(REL).ok_or("relation missing")?;
    let (verts, edges) = (snap.vertex_allocator(), snap.edge_allocator());
    let mut checks = Vec::new();

    // members, every hyperedge (or a stride sample).
    let sample = strided(o.h.edges.len(), oracle_cap);
    let mut bad = 0u64;
    for &i in &sample {
        let got = sorted_slots(rel.members(verts, edges, c.eids[i], c.role).map_err(|e| e.to_string())?);
        if got != o.h.edges[i] {
            bad += 1;
        }
    }
    push(&mut checks, "members", sample.len() as u64, bad, (sample.len() < o.h.edges.len()).then_some(o.h.edges.len() as u64));
    let members_mean = w.edges.iter().map(|&i| o.h.edges[i].len()).sum::<usize>() as f64 / w.edges.len().max(1) as f64;

    // incident, every vertex (or a stride sample); compared as hyperedge slot sets.
    let sample = strided(o.h.n_vertices as usize, oracle_cap);
    let mut bad = 0u64;
    for &v in &sample {
        let mut got: Vec<u64> = rel
            .incident(verts, edges, c.vids[v], c.role)
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(EdgeId::slot)
            .collect();
        got.sort_unstable();
        let want: Vec<u64> = o.inc[v].iter().map(|&e| u64::from(e)).collect();
        if got != want {
            bad += 1;
        }
    }
    push(&mut checks, "incident", sample.len() as u64, bad, (sample.len() < o.h.n_vertices as usize).then_some(o.h.n_vertices));
    let incident_mean = w.verts.iter().map(|&v| o.inc[v].len()).sum::<usize>() as f64 / w.verts.len().max(1) as f64;

    // co-membership (frontier) and hyper_expand, size 1 and size k.
    let mut sizes = [0f64; 2];
    for (slot, (name, fs)) in [("1", &w.f1), ("k", &w.fk)].into_iter().enumerate() {
        let (mut bad_c, mut bad_h, mut tot) = (0u64, 0u64, 0f64);
        for f in fs {
            let want = o.expand(f);
            tot += want.len() as f64;
            let ids: Vec<VertexId> = f.iter().map(|&s| c.vids[s as usize]).collect();
            let q = Query::from_vertices(snap, ids.clone()).map_err(|e| e.to_string())?
                .comembership(REL, c.role, c.role, ComembershipForm::Frontier)
                .map_err(|e| e.to_string())?;
            if sorted_slots(q.vertices().iter().copied()) != want {
                bad_c += 1;
            }
            let q = Query::from_vertices(snap, ids).map_err(|e| e.to_string())?
                .hyper_expand(REL, c.role, c.role)
                .map_err(|e| e.to_string())?;
            if sorted_slots(q.vertices().iter().copied()) != want {
                bad_h += 1;
            }
        }
        sizes[slot] = tot / fs.len().max(1) as f64;
        push(&mut checks, &format!("comembership_frontier_{name}"), fs.len() as u64, bad_c, None);
        push(&mut checks, &format!("hyper_expand_{name}"), fs.len() as u64, bad_h, None);
    }

    // matrix form: equal to the oracle when within budget, exactly the guard when over.
    if matrix {
        let est = o.sum_sq();
        let (mut bad, mut n) = (0u64, 0u64);
        for f in w.f1.iter().chain(w.fk.iter()).take(8) {
            let ids: Vec<VertexId> = f.iter().map(|&s| c.vids[s as usize]).collect();
            let r = Query::from_vertices(snap, ids).map_err(|e| e.to_string())?
                .comembership(REL, c.role, c.role, ComembershipForm::Matrix { budget: matrix_budget });
            n += 1;
            match r {
                Ok(q) => {
                    if est > u128::from(matrix_budget) || sorted_slots(q.vertices().iter().copied()) != o.expand(f) {
                        bad += 1;
                    }
                }
                Err(QueryError::CardinalityGuardExceeded { estimate, budget }) => {
                    if est <= u128::from(matrix_budget) || estimate != est || budget != matrix_budget {
                        bad += 1;
                    }
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        push(&mut checks, if est > u128::from(matrix_budget) { "matrix_guard_refusal" } else { "comembership_matrix" }, n, bad, None);
    }

    // role intersection on co-member pairs.
    let (mut bad_and, mut bad_or, mut bad_mem, mut tot) = (0u64, 0u64, 0u64, 0f64);
    for &(a, b) in &w.pairs {
        let (ia, ib) = (&o.inc[a as usize], &o.inc[b as usize]);
        let and: Vec<u64> = intersect_sorted(&ia.iter().map(|&e| u64::from(e)).collect::<Vec<_>>(), &ib.iter().map(|&e| u64::from(e)).collect::<Vec<_>>());
        let mut or: Vec<u64> = ia.iter().chain(ib.iter()).map(|&e| u64::from(e)).collect();
        or.sort_unstable();
        or.dedup();
        tot += and.len() as f64;
        let q = HyperEdgeQuery::from_role(snap, REL, c.role, c.vids[a as usize]).map_err(|e| e.to_string())?
            .and_role(c.role, c.vids[b as usize]).map_err(|e| e.to_string())?;
        let mut got: Vec<u64> = q.edges().iter().map(|e| e.slot()).collect();
        got.sort_unstable();
        if got != and || and.is_empty() {
            bad_and += 1;
        }
        let want_members = {
            let mut m: Vec<u64> = and.iter().flat_map(|&e| o.h.edges[e as usize].iter().copied()).collect();
            m.sort_unstable();
            m.dedup();
            m
        };
        if sorted_slots(q.members(c.role).map_err(|e| e.to_string())?) != want_members {
            bad_mem += 1;
        }
        let q = HyperEdgeQuery::from_role(snap, REL, c.role, c.vids[a as usize]).map_err(|e| e.to_string())?
            .or_role(c.role, c.vids[b as usize]).map_err(|e| e.to_string())?;
        let mut got: Vec<u64> = q.edges().iter().map(|e| e.slot()).collect();
        got.sort_unstable();
        if got != or {
            bad_or += 1;
        }
    }
    let np = w.pairs.len() as u64;
    push(&mut checks, "role_and", np, bad_and, None);
    push(&mut checks, "role_and_members", np, bad_mem, None);
    push(&mut checks, "role_or", np, bad_or, None);
    let and_mean = tot / w.pairs.len().max(1) as f64;
    Ok((checks, [members_mean, incident_mean, sizes[0], sizes[1], and_mean]))
}

fn ns(t: std::time::Duration, calls: usize) -> f64 {
    t.as_secs_f64() * 1e9 / calls.max(1) as f64
}

/// Raw slot-level frontier expansion over `levels_row`/`levels_col`, no ids. Incident
/// hyperedges are deduplicated before their members are read (the API does the same, with a
/// `HashSet`); with `dedup` the member slots are also sorted and deduplicated into the final
/// vertex set, which is the benchmark-local "slot" path.
fn raw_expand(levels: &[std::sync::Arc<nodus_core::Level<bool>>], guard: &std::sync::RwLock<()>, f: &[u64], dedup: bool) -> Vec<u64> {
    let mut inc: Vec<u64> = Vec::new();
    for &v in f {
        inc.extend(level::levels_row(levels, v));
    }
    if f.len() > 1 {
        inc.sort_unstable();
        inc.dedup();
    }
    let mut out: Vec<u64> = Vec::new();
    for e in inc {
        out.extend(level::levels_col(levels, e, guard).expect("levels_col"));
    }
    if dedup {
        out.sort_unstable();
        out.dedup();
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn time_all(c: &Ctx, w: &Workload, o_sizes: [f64; 5], k: usize, reps: usize, matrix: bool, matrix_budget: u64, sum_sq: u128) -> Vec<OpRow> {
    let snap = c.snap;
    let rel = snap.hyper(REL).expect("relation");
    let (verts, edges) = (snap.vertex_allocator(), snap.edge_allocator());
    let levels = rel.role_levels(c.role).expect("role");
    let guard = snap.guard();
    let sink = |x: usize| {
        std::hint::black_box(x);
    };

    // Warm everything (also builds the D-08 transposes `members` needs).
    for &i in &w.edges {
        sink(rel.members(verts, edges, c.eids[i], c.role).expect("members").len());
        sink(level::levels_col(levels, i as u64, guard).expect("levels_col").len());
    }
    for &v in &w.verts {
        sink(rel.incident(verts, edges, c.vids[v], c.role).expect("incident").len());
    }
    let expand_sets = |fs: &Vec<Vec<u64>>| -> Vec<Vec<VertexId>> { fs.iter().map(|f| f.iter().map(|&s| c.vids[s as usize]).collect()).collect() };
    let id1 = expand_sets(&w.f1);
    let idk = expand_sets(&w.fk);
    let comem = |ids: &Vec<VertexId>| -> usize {
        Query::from_vertices(snap, ids.iter().copied())
            .and_then(|q| q.comembership(REL, c.role, c.role, ComembershipForm::Frontier))
            .expect("comembership")
            .vertices()
            .len()
    };
    let hexp = |ids: &Vec<VertexId>| -> usize {
        Query::from_vertices(snap, ids.iter().copied())
            .and_then(|q| q.hyper_expand(REL, c.role, c.role))
            .expect("hyper_expand")
            .vertices()
            .len()
    };
    let role_and = |a: u64, b: u64| -> usize {
        HyperEdgeQuery::from_role(snap, REL, c.role, c.vids[a as usize])
            .and_then(|q| q.and_role(c.role, c.vids[b as usize]))
            .expect("role_and")
            .count()
    };
    for ids in id1.iter().chain(idk.iter()) {
        sink(comem(ids));
        sink(hexp(ids));
    }
    for f in w.f1.iter().chain(w.fk.iter()) {
        sink(raw_expand(levels, guard, f, true).len());
    }
    for &(a, b) in &w.pairs {
        sink(role_and(a, b));
    }

    struct Acc {
        total: Vec<f64>,
        topo: Vec<f64>,
        slot: Vec<f64>,
        gather: Vec<f64>,
    }
    let mut accs: Vec<(String, usize, usize, f64, Acc)> = Vec::new();
    let mut new_acc = |name: &str, k: usize, calls: usize, mean: f64| {
        accs.push((name.into(), k, calls, mean, Acc { total: vec![], topo: vec![], slot: vec![], gather: vec![] }));
        accs.len() - 1
    };
    let i_mem = new_acc("members", 1, w.edges.len(), o_sizes[0]);
    let i_inc = new_acc("incident", 1, w.verts.len(), o_sizes[1]);
    let i_c1 = new_acc("comembership_frontier", 1, w.f1.len(), o_sizes[2]);
    let i_ck = new_acc("comembership_frontier", k, w.fk.len(), o_sizes[3]);
    let i_h1 = new_acc("hyper_expand", 1, w.f1.len(), o_sizes[2]);
    let i_hk = new_acc("hyper_expand", k, w.fk.len(), o_sizes[3]);
    let i_ra = new_acc("role_and", 2, w.pairs.len(), o_sizes[4]);

    let record = |accs: &mut Vec<(String, usize, usize, f64, Acc)>, i: usize, total: f64, topo: f64, slot: Option<f64>| {
        let a = &mut accs[i].4;
        a.total.push(total);
        a.topo.push(topo);
        if let Some(s) = slot {
            a.slot.push(s);
        }
        a.gather.push(if total > 0.0 { (1.0 - topo / total).clamp(0.0, 1.0) } else { 0.0 });
    };

    let mut matrix_ns: Vec<f64> = Vec::new();
    for _ in 0..reps {
        // members
        let t = Instant::now();
        for &i in &w.edges {
            sink(level::levels_col(levels, i as u64, guard).expect("levels_col").len());
        }
        let topo = ns(t.elapsed(), w.edges.len());
        let t = Instant::now();
        for &i in &w.edges {
            sink(rel.members(verts, edges, c.eids[i], c.role).expect("members").len());
        }
        record(&mut accs, i_mem, ns(t.elapsed(), w.edges.len()), topo, None);
        // incident
        let t = Instant::now();
        for &v in &w.verts {
            sink(level::levels_row(levels, v as u64).len());
        }
        let topo = ns(t.elapsed(), w.verts.len());
        let t = Instant::now();
        for &v in &w.verts {
            sink(rel.incident(verts, edges, c.vids[v], c.role).expect("incident").len());
        }
        record(&mut accs, i_inc, ns(t.elapsed(), w.verts.len()), topo, None);
        // expand operators
        for (idx_c, idx_h, fs, ids) in [(i_c1, i_h1, &w.f1, &id1), (i_ck, i_hk, &w.fk, &idk)] {
            let t = Instant::now();
            for f in fs {
                sink(raw_expand(levels, guard, f, false).len());
            }
            let topo = ns(t.elapsed(), fs.len());
            let t = Instant::now();
            for f in fs {
                sink(raw_expand(levels, guard, f, true).len());
            }
            let slot = ns(t.elapsed(), fs.len());
            let t = Instant::now();
            for q in ids {
                sink(comem(q));
            }
            record(&mut accs, idx_c, ns(t.elapsed(), ids.len()), topo, Some(slot));
            let t = Instant::now();
            for q in ids {
                sink(hexp(q));
            }
            record(&mut accs, idx_h, ns(t.elapsed(), ids.len()), topo, Some(slot));
        }
        // role intersection
        let t = Instant::now();
        for &(a, b) in &w.pairs {
            let ra = level::levels_row(levels, a);
            let rb = level::levels_row(levels, b);
            sink(intersect_sorted(&ra, &rb).len());
        }
        let topo = ns(t.elapsed(), w.pairs.len());
        let t = Instant::now();
        for &(a, b) in &w.pairs {
            sink(role_and(a, b));
        }
        record(&mut accs, i_ra, ns(t.elapsed(), w.pairs.len()), topo, None);
        // matrix form (only when the guard admits it)
        if matrix && sum_sq <= u128::from(matrix_budget) {
            let n = id1.len().min(3);
            let t = Instant::now();
            for ids in &id1[..n] {
                let r = Query::from_vertices(snap, ids.iter().copied())
                    .and_then(|q| q.comembership(REL, c.role, c.role, ComembershipForm::Matrix { budget: matrix_budget }))
                    .expect("matrix form");
                sink(r.vertices().len());
            }
            matrix_ns.push(ns(t.elapsed(), n));
        }
    }

    let mut rows: Vec<OpRow> = accs
        .into_iter()
        .map(|(op, k, calls, mean, a)| OpRow {
            op,
            k,
            calls,
            result_mean: mean,
            total: Stat::of(&a.total),
            topo: Stat::of(&a.topo),
            slot: Stat::of(&a.slot),
            gather: Stat::of(&a.gather),
        })
        .collect();
    if !matrix_ns.is_empty() {
        rows.push(OpRow {
            op: "comembership_matrix".into(),
            k: 1,
            calls: id1.len().min(3),
            result_mean: o_sizes[2],
            total: Stat::of(&matrix_ns),
            topo: Stat::default(),
            slot: Stat::default(),
            gather: Stat::default(),
        });
    }
    rows
}

fn fmt_ns(x: f64) -> String {
    if x >= 1e6 {
        format!("{:.2} ms", x / 1e6)
    } else if x >= 1e3 {
        format!("{:.2} us", x / 1e3)
    } else {
        format!("{x:.0} ns")
    }
}

fn jstr(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// CLI entry: `hyperpath`.
pub fn cli(args: &[String]) -> Result<(), String> {
    if has(args, "--help") || has(args, "-h") {
        print!("{USAGE}");
        return Ok(());
    }
    let path = flag(args, "--path").ok_or(USAGE)?;
    let calls: usize = parse_flag(args, "--calls", 200)?;
    let reps: usize = parse_flag(args, "--reps", 3)?;
    let k: usize = parse_flag(args, "--frontier", 16)?;
    let oracle_cap: usize = parse_flag(args, "--oracle-cap", 200_000)?;
    let matrix_budget: u64 = parse_flag(args, "--matrix-budget", 50_000_000)?;
    let json = has(args, "--json");
    let matrix = !has(args, "--no-matrix");

    let t0 = Instant::now();
    let h = crate::load::load_hif(Path::new(path)).map_err(|e| e.to_string())?;
    let load_ms = t0.elapsed().as_secs_f64() * 1e3;
    let t0 = Instant::now();
    let db = Database::with_policy(CompactionPolicy::EveryCommit);
    let vids = build::hyper(&db, &h, 1).map_err(|e| e.to_string())?;
    let build_ms = t0.elapsed().as_secs_f64() * 1e3;
    let snap = db.read();
    let eids: Vec<EdgeId> = (0..h.edges.len() as u64).map(|i| snap.edge_allocator().id_from_index(i)).collect();
    let role = Kind::Hyper.roles()[0];
    let ctx = Ctx { snap: &snap, vids: &vids, eids, role };
    let o = Oracle::new(&h);
    let w = workload(&h, &o, calls, k, 1);
    let sum_sq = o.sum_sq();

    let (checks, sizes) = verify(&ctx, &o, &w, oracle_cap, matrix_budget, matrix)?;
    let failed: Vec<&Check> = checks.iter().filter(|c| c.mismatches > 0).collect();
    let rows = time_all(&ctx, &w, sizes, k, reps, matrix, matrix_budget, sum_sq);
    let rss = meter::peak_rss_bytes();
    let dataset = Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let memberships = h.memberships();

    if json {
        println!(
            "{{\"record\":\"hyperpath_meta\",\"dataset\":\"{}\",\"vertices\":{},\"hyperedges\":{},\"memberships\":{},\"mean_edge_size\":{:.3},\"sum_sq_edge_size\":{},\"calls\":{},\"reps\":{},\"frontier_k\":{},\"matrix_budget\":{},\"load_ms\":{:.1},\"build_ms\":{:.1},\"peak_rss\":{}}}",
            jstr(&dataset), h.n_vertices, h.edges.len(), memberships, memberships as f64 / h.edges.len().max(1) as f64, sum_sq, calls, reps, k, matrix_budget, load_ms, build_ms, rss
        );
        for c in &checks {
            println!(
                "{{\"record\":\"hyperpath_check\",\"dataset\":\"{}\",\"name\":\"{}\",\"checked\":{},\"mismatches\":{},\"sampled_of\":{}}}",
                jstr(&dataset), c.name, c.checked, c.mismatches, c.sampled_of.map_or("null".to_string(), |n| n.to_string())
            );
        }
        for r in &rows {
            println!(
                "{{\"record\":\"hyperpath_op\",\"dataset\":\"{}\",\"op\":\"{}\",\"k\":{},\"calls\":{},\"result_mean\":{:.2},\"total_ns\":{},\"topology_ns\":{},\"slot_ns\":{},\"gather_share\":{}}}",
                jstr(&dataset), r.op, r.k, r.calls, r.result_mean, r.total.json(), r.topo.json(), r.slot.json(), r.gather.json()
            );
        }
    } else {
        println!(
            "# {dataset}: V={} hyperedges={} memberships={} mean_size={:.2} sum_size^2={sum_sq} calls={calls} reps={reps} k={k} load={load_ms:.0}ms build={build_ms:.0}ms rss={:.0}MB",
            h.n_vertices, h.edges.len(), memberships, memberships as f64 / h.edges.len().max(1) as f64, rss as f64 / 1e6
        );
        for c in &checks {
            println!(
                "oracle {:<26} checked {:>8}{} mismatches {}",
                c.name, c.checked, c.sampled_of.map_or(String::new(), |n| format!(" (sample of {n})")), c.mismatches
            );
        }
        println!("{:<24} {:>3} {:>16} {:>16} {:>12} {:>13} {:>10}", "op", "k", "total med[min-max]", "topology med", "slot med", "gather share", "result");
        for r in &rows {
            println!(
                "{:<24} {:>3} {:>9} [{}-{}] {:>12} {:>12} {:>12.0}% {:>10.1}",
                r.op, r.k, fmt_ns(r.total.med), fmt_ns(r.total.min), fmt_ns(r.total.max), fmt_ns(r.topo.med),
                if r.slot.n > 0 { fmt_ns(r.slot.med) } else { "-".into() }, r.gather.med * 100.0, r.result_mean
            );
        }
    }
    if !failed.is_empty() {
        return Err(format!("oracle mismatch: {}", failed.iter().map(|c| format!("{} ({}/{})", c.name, c.mismatches, c.checked)).collect::<Vec<_>>().join(", ")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oracle_agrees_on_a_generated_hypergraph() {
        let _g = meter::meter_guard();
        let h = crate::gen::hypergraph(300, 200, crate::gen::SizeDist::Uniform(2, 6), 3);
        let db = Database::with_policy(CompactionPolicy::EveryCommit);
        let vids = build::hyper(&db, &h, 1).unwrap();
        let snap = db.read();
        let eids: Vec<EdgeId> = (0..h.edges.len() as u64).map(|i| snap.edge_allocator().id_from_index(i)).collect();
        let ctx = Ctx { snap: &snap, vids: &vids, eids, role: Kind::Hyper.roles()[0] };
        let o = Oracle::new(&h);
        let w = workload(&h, &o, 20, 4, 1);
        let (checks, _) = verify(&ctx, &o, &w, 1000, 50_000_000, true).unwrap();
        assert!(checks.iter().all(|c| c.mismatches == 0), "{checks:?}");
        assert!(checks.iter().any(|c| c.name == "role_and" && c.checked > 0));
        let rows = time_all(&ctx, &w, [0.0; 5], 4, 2, true, 50_000_000, o.sum_sq());
        assert!(rows.iter().any(|r| r.op == "comembership_matrix"));
        assert!(rows.iter().all(|r| r.total.n >= 1));
    }

    #[test]
    fn a_wrong_answer_is_detected() {
        let _g = meter::meter_guard();
        let h = crate::gen::hypergraph(100, 60, crate::gen::SizeDist::Fixed(3), 5);
        let db = Database::with_policy(CompactionPolicy::EveryCommit);
        let vids = build::hyper(&db, &h, 1).unwrap();
        let snap = db.read();
        let eids: Vec<EdgeId> = (0..h.edges.len() as u64).map(|i| snap.edge_allocator().id_from_index(i)).collect();
        let ctx = Ctx { snap: &snap, vids: &vids, eids, role: Kind::Hyper.roles()[0] };
        // An oracle built from a *different* hypergraph must disagree with the engine.
        let mut other = h.clone();
        other.edges[0].pop();
        let o = Oracle::new(&other);
        let w = workload(&other, &o, 20, 4, 1);
        let (checks, _) = verify(&ctx, &o, &w, 1000, 50_000_000, false).unwrap();
        assert!(checks.iter().any(|c| c.mismatches > 0));
    }
}
