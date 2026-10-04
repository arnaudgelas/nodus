//! Weighted SSSP (T-070 leftover): oracle-differential tests. The oracle is a plain Rust
//! edge-list Bellman-Ford over a `Vec<(u64, u64, f64)>` built from the test's own reference
//! graph -- it shares no code with the GraphBLAS `MIN_PLUS` kernel. Weights are integer-valued
//! so `f64` sums are exact and results compare with `==`.

use std::collections::{BTreeMap, BTreeSet};

use graphblas::Context;
use nodus_core::columns::{Column, Value};
use nodus_core::id::VertexId;
use nodus_core::relation::StructuralRelation;
use nodus_core::snapshot::{Database, SnapshotError, WorkingSnapshot};

use nodus_algo::{edge_weights, sssp, LiveView, QueryError, WeightSide};

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 11
    }
    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound.max(1) as u64) as usize
    }
}

trait CommitAndReturn {
    fn commit_and_return<T>(&self, mutate: impl FnOnce(&mut WorkingSnapshot) -> Result<T, SnapshotError>) -> Result<T, SnapshotError>;
}
impl CommitAndReturn for Database {
    fn commit_and_return<T>(&self, mutate: impl FnOnce(&mut WorkingSnapshot) -> Result<T, SnapshotError>) -> Result<T, SnapshotError> {
        let mut out = None;
        self.commit(|w| {
            out = Some(mutate(w)?);
            Ok(())
        })?;
        Ok(out.expect("mutate ran"))
    }
}

struct Fixture {
    db: Database,
    ids: Vec<VertexId>,
    edges: BTreeSet<(u64, u64)>,
    /// Weight per vertex slot; `None` = no value written.
    weight: BTreeMap<u64, Option<i64>>,
}

/// `n` vertices, ~`m` random edges (self-loops allowed), column `"wt"` holding an `I64`
/// weight in `lo..=hi` per vertex (every 7th vertex left without a value when `holes`).
fn fixture(seed: u64, n: usize, m: usize, lo: i64, hi: i64, holes: bool, as_f64: bool) -> Fixture {
    let mut rng = Lcg(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(3));
    let db = Database::new();
    let ctx = Context::new();
    let mut edges = BTreeSet::new();
    let mut weight = BTreeMap::new();
    let ids = db
        .commit_and_return(|w| {
            w.insert_structural("r", StructuralRelation::new(&ctx).unwrap())?;
            let ids: Vec<VertexId> = (0..n).map(|_| w.vertex_allocator_mut().allocate_id()).collect();
            let verts = w.vertex_allocator().clone();
            let mut col = Column::new();
            for (i, &v) in ids.iter().enumerate() {
                if holes && i % 7 == 3 {
                    weight.insert(v.slot(), None);
                    continue;
                }
                let x = lo + rng.below((hi - lo + 1) as usize) as i64;
                weight.insert(v.slot(), Some(x));
                let val = if as_f64 { Value::F64(x as f64) } else { Value::I64(x) };
                col.set(verts.resolve(v).unwrap(), val);
            }
            w.insert_column("wt", col)?;
            if n > 0 {
                for _ in 0..m {
                    let (s, t) = (ids[rng.below(n)], ids[rng.below(n)]);
                    w.structural_mut("r").unwrap().add_edge(&verts, s, t)?;
                    edges.insert((s.slot(), t.slot()));
                }
            }
            Ok(ids)
        })
        .unwrap();
    Fixture { db, ids, edges, weight }
}

enum Oracle {
    Dist(BTreeMap<u64, f64>),
    NegativeCycle,
}

/// Textbook edge-list Bellman-Ford with an explicit n-th-pass cycle check.
fn oracle(f: &Fixture, side: WeightSide, source: u64) -> Oracle {
    let list: Vec<(u64, u64, f64)> = f
        .edges
        .iter()
        .filter_map(|&(u, v)| {
            let end = if side == WeightSide::Target { v } else { u };
            f.weight[&end].map(|w| (u, v, w as f64))
        })
        .collect();
    let n = f.ids.len();
    let mut dist: BTreeMap<u64, f64> = BTreeMap::new();
    dist.insert(source, 0.0);
    for pass in 1..=n {
        let mut changed = false;
        for &(u, v, w) in &list {
            if let Some(&du) = dist.get(&u) {
                if dist.get(&v).map_or(true, |&dv| du + w < dv) {
                    dist.insert(v, du + w);
                    changed = true;
                }
            }
        }
        if !changed {
            return Oracle::Dist(dist);
        }
        if pass == n {
            return Oracle::NegativeCycle;
        }
    }
    Oracle::Dist(dist)
}

fn run(f: &Fixture, side: WeightSide, source: usize) -> (Result<Vec<(u64, f64)>, QueryError>, Oracle) {
    let snap = f.db.read();
    let view = LiveView::structural(&snap, "r").unwrap();
    let w = edge_weights(&view, &snap, "wt", side).unwrap();
    let got = sssp(&view, &w, f.ids[source].slot()).map(|r| r.distance);
    (got, oracle(f, side, f.ids[source].slot()))
}

fn check(f: &Fixture, side: WeightSide, source: usize, tag: &str) -> bool {
    let (got, want) = run(f, side, source);
    match (got, want) {
        (Ok(d), Oracle::Dist(m)) => {
            assert_eq!(d, m.into_iter().collect::<Vec<_>>(), "{tag}");
            false
        }
        (Err(QueryError::NegativeCycle), Oracle::NegativeCycle) => true,
        (g, _) => panic!("{tag}: kernel and oracle disagree on negative-cycle status: {g:?}"),
    }
}

#[test]
fn nonnegative_weights_match_the_oracle_on_both_sides() {
    let mut n_cases = 0;
    for (k, &(n, m)) in [(1usize, 0usize), (1, 2), (6, 8), (25, 40), (80, 160), (80, 60)].iter().enumerate() {
        for rep in 0..3u64 {
            for &holes in &[false, true] {
                let f = fixture(10 * k as u64 + rep, n, m, 0, 9, holes, rep == 2);
                for &side in &[WeightSide::Target, WeightSide::Source] {
                    let cycle = check(&f, side, (rep as usize * 5) % n, &format!("n={n} m={m} rep={rep} holes={holes} {side:?}"));
                    assert!(!cycle, "non-negative weights cannot make a negative cycle");
                    n_cases += 1;
                }
            }
        }
    }
    assert!(n_cases >= 60);
}

#[test]
fn negative_weights_agree_with_oracle_including_cycle_detection() {
    let (mut cycles, mut clean) = (0, 0);
    for seed in 0..60u64 {
        let n = [5usize, 12, 30][seed as usize % 3];
        // Mostly-positive with some negatives: both outcomes occur.
        let f = fixture(1000 + seed, n, n * 2, -3, 12, seed % 4 == 0, false);
        let side = if seed % 2 == 0 { WeightSide::Target } else { WeightSide::Source };
        if check(&f, side, seed as usize % n, &format!("neg seed={seed}")) {
            cycles += 1;
        } else {
            clean += 1;
        }
    }
    assert!(cycles >= 5 && clean >= 5, "need both outcomes exercised: cycles={cycles} clean={clean}");
}

#[test]
fn hand_built_graph_unreachable_negative_edge_and_negative_cycle() {
    // 0 -> 1 -> 2, 3 isolated; weight = cost of entering the target: w(0)=0,w(1)=5,w(2)=-2,w(3)=1.
    let db = Database::new();
    let ctx = Context::new();
    let ids = db
        .commit_and_return(|w| {
            w.insert_structural("r", StructuralRelation::new(&ctx).unwrap())?;
            let ids: Vec<VertexId> = (0..4).map(|_| w.vertex_allocator_mut().allocate_id()).collect();
            let verts = w.vertex_allocator().clone();
            let mut col = Column::new();
            for (&v, x) in ids.iter().zip([0i64, 5, -2, 1]) {
                col.set(verts.resolve(v).unwrap(), Value::I64(x));
            }
            w.insert_column("wt", col)?;
            for (a, b) in [(0usize, 1usize), (1, 2)] {
                w.structural_mut("r").unwrap().add_edge(&verts, ids[a], ids[b])?;
            }
            Ok(ids)
        })
        .unwrap();
    let snap = db.read();
    let view = LiveView::structural(&snap, "r").unwrap();
    let w = edge_weights(&view, &snap, "wt", WeightSide::Target).unwrap();
    let r = sssp(&view, &w, ids[0].slot()).unwrap();
    assert_eq!(r.distance, vec![(ids[0].slot(), 0.0), (ids[1].slot(), 5.0), (ids[2].slot(), 3.0)]);
    // vertex 3 is unreachable: absent, not infinity.
    assert!(r.distance.iter().all(|&(s, _)| s != ids[3].slot()));
    // From the isolated vertex only itself is reachable.
    assert_eq!(sssp(&view, &w, ids[3].slot()).unwrap().distance, vec![(ids[3].slot(), 0.0)]);
    drop(snap);

    // Add 2 -> 1: cycle 1 -> 2 -> 1 costs -2 + 5 = 3 (positive). Then make it negative by
    // lowering w(1) to -5: cycle cost -2 + -5 = -7 -> negative cycle reachable from 0, but
    // *not* from vertex 3, which cannot reach it.
    db.commit(|w| {
        let verts = w.vertex_allocator().clone();
        w.structural_mut("r").unwrap().add_edge(&verts, ids[2], ids[1])?;
        let slot = verts.resolve(ids[1]).unwrap();
        w.column_mut("wt").unwrap().set(slot, Value::I64(-5));
        Ok(())
    })
    .unwrap();
    let snap = db.read();
    let view = LiveView::structural(&snap, "r").unwrap();
    let w = edge_weights(&view, &snap, "wt", WeightSide::Target).unwrap();
    assert!(matches!(sssp(&view, &w, ids[0].slot()), Err(QueryError::NegativeCycle)));
    assert_eq!(sssp(&view, &w, ids[3].slot()).unwrap().distance, vec![(ids[3].slot(), 0.0)]);
}

#[test]
fn negative_self_loop_is_a_negative_cycle() {
    let db = Database::new();
    let ctx = Context::new();
    let a = db
        .commit_and_return(|w| {
            w.insert_structural("r", StructuralRelation::new(&ctx).unwrap())?;
            let a = w.vertex_allocator_mut().allocate_id();
            let verts = w.vertex_allocator().clone();
            let mut col = Column::new();
            col.set(verts.resolve(a).unwrap(), Value::I64(-1));
            w.insert_column("wt", col)?;
            w.structural_mut("r").unwrap().add_edge(&verts, a, a)?;
            Ok(a)
        })
        .unwrap();
    let snap = db.read();
    let view = LiveView::structural(&snap, "r").unwrap();
    let w = edge_weights(&view, &snap, "wt", WeightSide::Target).unwrap();
    assert!(matches!(sssp(&view, &w, a.slot()), Err(QueryError::NegativeCycle)));
}

#[test]
fn missing_weights_drop_edges_and_bad_inputs_are_errors() {
    let f = fixture(5, 20, 40, 0, 9, true, false);
    let snap = f.db.read();
    let view = LiveView::structural(&snap, "r").unwrap();
    let w = edge_weights(&view, &snap, "wt", WeightSide::Target).unwrap();
    let expect_dropped = f.edges.iter().filter(|&&(_, t)| f.weight[&t].is_none()).count() as u64;
    assert_eq!(w.dropped_edges(), expect_dropped);
    assert!(expect_dropped > 0);

    assert!(matches!(edge_weights(&view, &snap, "nope", WeightSide::Target), Err(QueryError::UnknownColumn(_))));
    assert!(matches!(sssp(&view, &w, 9_999), Err(QueryError::SlotNotInView(9_999))));
    drop(snap);

    // A string column is not a weight; neither is a NaN float.
    for bad in [Value::String("x".into()), Value::F64(f64::NAN), Value::Bool(true)] {
        let db = Database::new();
        let ctx = Context::new();
        db.commit(|w| {
            w.insert_structural("r", StructuralRelation::new(&ctx).unwrap())?;
            let a = w.vertex_allocator_mut().allocate_id();
            let verts = w.vertex_allocator().clone();
            let mut col = Column::new();
            col.set(verts.resolve(a).unwrap(), bad.clone());
            w.insert_column("wt", col)?;
            Ok(())
        })
        .unwrap();
        let snap = db.read();
        let view = LiveView::structural(&snap, "r").unwrap();
        assert!(matches!(edge_weights(&view, &snap, "wt", WeightSide::Target), Err(QueryError::NonNumericWeight(_))), "{bad:?}");
    }
}
