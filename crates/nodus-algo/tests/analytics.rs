//! T-070/T-071/T-072: oracle-differential tests for the live-induced view and the native
//! GraphBLAS analytics on it. Every algorithm is checked against an independent naive Rust
//! oracle (`HashSet`/union-find/dense power iteration) over ≥ 30 fixed-seed random databases
//! built through real `Database::commit`s -- several sizes, self-loops, disconnected
//! components, deleted vertices (freed slots + cascade) and removed edges spread over ≥ 2
//! levels under `CompactionPolicy::SizeTiered { fanout: 3, min_levels: 3 }` as well as
//! `EveryCommit`. Plus the no-pinning assertion (T-072), a concurrent-writer run, and the
//! scale timings recorded in `docs/V0-SCAFFOLD-STATUS.md` §30.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Instant;

use graphblas::Context;
use nodus_core::hyper_relation::HyperRelation;
use nodus_core::id::{EdgeId, VertexId};
use nodus_core::level::CompactionPolicy;
use nodus_core::relation::{IdentifiedRelation, StructuralRelation};
use nodus_core::snapshot::{Database, Snapshot, SnapshotError, WorkingSnapshot};

use nodus_algo::hyper_analytics::{self, Side};
use nodus_algo::{analytics, LiveView, PageRankOptions, QueryError};

// ---------------------------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------------------------

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 11
    }
    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound.max(1) as u64) as usize
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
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

/// The reference state of one binary relation, kept in slots (what the view reports).
#[derive(Default, Clone)]
struct RefGraph {
    /// Live vertex slots.
    live: BTreeSet<u64>,
    /// Directed edges between live slots (structural pattern; parallel edges collapsed).
    edges: BTreeSet<(u64, u64)>,
}

impl RefGraph {
    fn out(&self, v: u64) -> Vec<u64> {
        self.edges.range((v, 0)..=(v, u64::MAX)).map(|&(_, t)| t).collect()
    }
    /// Undirected simple adjacency (no self-loops).
    fn undirected(&self) -> BTreeMap<u64, BTreeSet<u64>> {
        let mut adj: BTreeMap<u64, BTreeSet<u64>> = self.live.iter().map(|&v| (v, BTreeSet::new())).collect();
        for &(s, t) in &self.edges {
            if s != t {
                adj.entry(s).or_default().insert(t);
                adj.entry(t).or_default().insert(s);
            }
        }
        adj
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Structural,
    Identified,
}

/// Builds a random database: `n` vertices allocated in the first commit, then `commits`
/// commits of `ops` random operations each (add 55 % incl. ~8 % self-loops, remove 30 %,
/// vertex delete 15 % of commits), under `policy`. Returns the database and the reference.
fn random_db(seed: u64, n: usize, commits: usize, ops: usize, policy: CompactionPolicy, kind: Kind) -> (Database, RefGraph, Vec<VertexId>) {
    let mut rng = Lcg(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(17));
    let db = Database::with_policy(policy);
    let ctx = Context::new();
    let ids: Vec<VertexId> = db
        .commit_and_return(|w| {
            match kind {
                Kind::Structural => w.insert_structural("r", StructuralRelation::new(&ctx).unwrap())?,
                Kind::Identified => w.insert_identified("r", IdentifiedRelation::new(&ctx).unwrap())?,
            }
            Ok((0..n).map(|_| w.vertex_allocator_mut().allocate_id()).collect())
        })
        .unwrap();
    let mut reference = RefGraph { live: (0..n as u64).collect(), edges: BTreeSet::new() };
    // Identified: every parallel edge id per pair, so removals can name one.
    let mut parallel: HashMap<(u64, u64), Vec<EdgeId>> = HashMap::new();

    for _ in 0..commits {
        db.commit(|w| {
            let verts = w.vertex_allocator().clone();
            let mut edges = w.edge_allocator().clone();
            for _ in 0..ops {
                if n == 0 {
                    break;
                }
                let s = ids[rng.below(n)];
                let t = if rng.chance(8) { s } else { ids[rng.below(n)] };
                let (ss, ts) = (s.slot(), t.slot());
                if !reference.live.contains(&ss) || !reference.live.contains(&ts) {
                    continue;
                }
                if rng.chance(65) {
                    match kind {
                        Kind::Structural => {
                            w.structural_mut("r").unwrap().add_edge(&verts, s, t)?;
                        }
                        Kind::Identified => {
                            let e = w.identified_mut("r").unwrap().add_edge(&verts, &mut edges, s, t)?;
                            parallel.entry((ss, ts)).or_default().push(e);
                        }
                    }
                    reference.edges.insert((ss, ts));
                } else {
                    match kind {
                        Kind::Structural => {
                            w.structural_mut("r").unwrap().remove_edge(&verts, s, t)?;
                            reference.edges.remove(&(ss, ts));
                        }
                        Kind::Identified => {
                            if let Some(list) = parallel.get_mut(&(ss, ts)) {
                                if let Some(e) = list.pop() {
                                    w.identified_mut("r").unwrap().remove_edge(&verts, s, t, e)?;
                                    if list.is_empty() {
                                        reference.edges.remove(&(ss, ts));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            // Vertex deletion: cascade in the relation, then free the slot.
            if n > 0 && rng.chance(15) {
                let v = ids[rng.below(n)];
                if reference.live.contains(&v.slot()) {
                    let slot = verts.resolve(v).unwrap();
                    match kind {
                        Kind::Structural => w.structural_mut("r").unwrap().on_vertex_deleted(slot)?,
                        Kind::Identified => w.identified_mut("r").unwrap().on_vertex_deleted(slot)?,
                    }
                    w.vertex_allocator_mut().free(slot);
                    reference.live.remove(&v.slot());
                    reference.edges.retain(|&(a, b)| a != v.slot() && b != v.slot());
                    parallel.retain(|&(a, b), _| a != v.slot() && b != v.slot());
                }
            }
            *w.edge_allocator_mut() = edges;
            Ok(())
        })
        .unwrap();
    }
    (db, reference, ids)
}

const TIERED: CompactionPolicy = CompactionPolicy::SizeTiered { fanout: 3, min_levels: 3 };

/// Sizes × policies × kinds the oracle suites sweep, with the seed for each.
fn cases() -> Vec<(u64, usize, usize, usize, CompactionPolicy, Kind)> {
    let mut out = Vec::new();
    let mut seed = 1;
    for &(n, commits, ops) in &[(0usize, 2usize, 0usize), (1, 3, 4), (6, 4, 8), (25, 6, 30), (80, 8, 120)] {
        for &policy in &[CompactionPolicy::EveryCommit, TIERED] {
            for &kind in &[Kind::Structural, Kind::Identified] {
                out.push((seed, n, commits, ops, policy, kind));
                seed += 1;
            }
        }
    }
    out
}

fn view_of(db: &Database, kind: Kind) -> (Arc<Snapshot>, LiveView) {
    let snap = db.read();
    let view = match kind {
        Kind::Structural => LiveView::structural(&snap, "r").unwrap(),
        Kind::Identified => LiveView::identified(&snap, "r").unwrap(),
    };
    (snap, view)
}

// ---------------------------------------------------------------------------------------------
// T-072: the view itself
// ---------------------------------------------------------------------------------------------

#[test]
fn live_view_pattern_matches_reference_across_seeds_and_policies() {
    let mut checked = 0;
    for (seed, n, commits, ops, policy, kind) in cases() {
        for rep in 0..3 {
            let (db, reference, _) = random_db(seed * 100 + rep, n, commits, ops, policy, kind);
            let (snap, view) = view_of(&db, kind);
            let live: Vec<u64> = reference.live.iter().copied().collect();
            assert_eq!(view.rows().slots(), &live[..], "seed {seed}: live slots");
            assert!(view.is_square());
            assert_eq!(view.nnz(), reference.edges.len() as u64, "seed {seed}: nnz");
            let (ri, ci, _) = view.matrix().extract_tuples().unwrap();
            let got: BTreeSet<(u64, u64)> = ri.into_iter().zip(ci).map(|(r, c)| (view.row_slot(r), view.col_slot(c))).collect();
            assert_eq!(got, reference.edges, "seed {seed}: pattern");
            if policy == TIERED && n >= 25 {
                // The tiered cases really do have several levels live (the point of the sweep).
                let levels = match kind {
                    Kind::Structural => snap.structural("r").unwrap().levels().len(),
                    Kind::Identified => snap.identified("r").unwrap().levels().len(),
                };
                assert!(levels >= 2, "seed {seed}: expected >= 2 levels under tiering, got {levels}");
            }
            checked += 1;
        }
    }
    assert!(checked >= 60);
}

#[test]
fn live_view_holds_no_arc_snapshot_and_is_static_send() {
    fn assert_static_send<T: 'static + Send>() {}
    assert_static_send::<LiveView>();

    let (db, _, _) = random_db(7, 30, 4, 40, TIERED, Kind::Structural);
    let snap = db.read();
    assert_eq!(Arc::strong_count(&snap), 2, "db + this test");
    let view = LiveView::structural(&snap, "r").unwrap();
    assert_eq!(Arc::strong_count(&snap), 2, "building a view must not clone the Arc<Snapshot>");
    drop(snap);
    // The database moves on; the view is unaffected and still usable.
    db.commit(|w| {
        let verts = w.vertex_allocator().clone();
        let a = verts.id_from_index(0);
        let b = verts.id_from_index(1);
        w.structural_mut("r").unwrap().add_edge(&verts, a, b)?;
        Ok(())
    })
    .unwrap();
    let after = db.read();
    assert_eq!(Arc::strong_count(&after), 2);
    let _ = analytics::degree_stats(&view).unwrap();
    let _ = analytics::connected_components(&view).unwrap();
}

#[test]
fn live_view_errors_for_unknown_names_and_hyper_kernels_refuse_square_views() {
    let (db, _, _) = random_db(3, 5, 2, 5, CompactionPolicy::EveryCommit, Kind::Structural);
    let snap = db.read();
    assert!(matches!(LiveView::structural(&snap, "nope"), Err(QueryError::UnknownRelation(_))));
    assert!(matches!(LiveView::identified(&snap, "r"), Err(QueryError::UnknownRelation(_))));
    assert!(matches!(LiveView::hyper(&snap, "r", &["a"]), Err(QueryError::UnknownHyperRelation(_))));
    let view = LiveView::relation(&snap, "r").unwrap();
    assert!(matches!(hyper_analytics::hyperdegree(&view), Err(QueryError::ViewNotSquare)));
    assert!(matches!(analytics::bfs(&view, 999), Err(QueryError::SlotNotInView(999))));
}

// ---------------------------------------------------------------------------------------------
// T-070 oracles
// ---------------------------------------------------------------------------------------------

/// BFS oracle: levels by queue over out-edges; parent = smallest-slot predecessor one level up.
fn oracle_bfs(g: &RefGraph, src: u64) -> (BTreeMap<u64, u64>, BTreeMap<u64, u64>) {
    let mut level = BTreeMap::new();
    let mut parent = BTreeMap::new();
    level.insert(src, 0u64);
    parent.insert(src, src);
    let mut queue = VecDeque::from([src]);
    while let Some(v) = queue.pop_front() {
        let lv = level[&v];
        for t in g.out(v) {
            if let std::collections::btree_map::Entry::Vacant(e) = level.entry(t) {
                e.insert(lv + 1);
                queue.push_back(t);
            }
        }
    }
    for (&v, &lv) in &level {
        if v == src {
            continue;
        }
        let p = g
            .edges
            .iter()
            .filter(|&&(s, t)| t == v && level.get(&s) == Some(&(lv - 1)))
            .map(|&(s, _)| s)
            .min()
            .unwrap();
        parent.insert(v, p);
    }
    (level, parent)
}

#[test]
fn oracle_bfs_levels_and_parents_across_seeds() {
    let mut runs = 0;
    for (seed, n, commits, ops, policy, kind) in cases() {
        let (db, reference, _) = random_db(seed, n, commits, ops, policy, kind);
        let (_snap, view) = view_of(&db, kind);
        let sources: Vec<u64> = reference.live.iter().copied().take(4).collect();
        for src in sources {
            let got = analytics::bfs(&view, src).unwrap();
            let (level, parent) = oracle_bfs(&reference, src);
            let got_level: BTreeMap<u64, u64> = got.level.iter().copied().collect();
            let got_parent: BTreeMap<u64, u64> = got.parent.iter().copied().collect();
            assert_eq!(got_level, level, "seed {seed} src {src}: levels");
            assert_eq!(got_parent, parent, "seed {seed} src {src}: parents");
            assert!(got.level.windows(2).all(|w| w[0].0 < w[1].0), "ascending by slot");
            runs += 1;
        }
    }
    assert!(runs >= 30, "ran {runs}");
}

fn oracle_components(g: &RefGraph) -> BTreeMap<u64, u64> {
    let mut parent: BTreeMap<u64, u64> = g.live.iter().map(|&v| (v, v)).collect();
    fn find(p: &mut BTreeMap<u64, u64>, mut v: u64) -> u64 {
        while p[&v] != v {
            let gp = p[&p[&v]];
            p.insert(v, gp);
            v = gp;
        }
        v
    }
    for &(s, t) in &g.edges {
        let (a, b) = (find(&mut parent, s), find(&mut parent, t));
        if a != b {
            parent.insert(a.max(b), a.min(b));
        }
    }
    let roots: Vec<u64> = g.live.iter().map(|&v| find(&mut parent, v)).collect();
    // Label = minimum slot in the component.
    let mut min_of_root: BTreeMap<u64, u64> = BTreeMap::new();
    for (&v, &r) in g.live.iter().zip(&roots) {
        let e = min_of_root.entry(r).or_insert(v);
        *e = (*e).min(v);
    }
    g.live.iter().zip(&roots).map(|(&v, &r)| (v, min_of_root[&r])).collect()
}

#[test]
fn oracle_connected_components_across_seeds() {
    let mut runs = 0;
    for (seed, n, commits, ops, policy, kind) in cases() {
        for rep in 0..2 {
            let (db, reference, _) = random_db(seed * 31 + rep, n, commits, ops, policy, kind);
            let (_snap, view) = view_of(&db, kind);
            let got: BTreeMap<u64, u64> = analytics::connected_components(&view).unwrap().into_iter().collect();
            assert_eq!(got, oracle_components(&reference), "seed {seed}");
            runs += 1;
        }
    }
    assert!(runs >= 30);
}

/// Dense power iteration with the same dangling handling and stopping rule as the kernel.
fn oracle_pagerank(g: &RefGraph, opts: PageRankOptions) -> (BTreeMap<u64, f64>, u32) {
    let verts: Vec<u64> = g.live.iter().copied().collect();
    let n = verts.len();
    if n == 0 {
        return (BTreeMap::new(), 0);
    }
    let pos: HashMap<u64, usize> = verts.iter().enumerate().map(|(i, &v)| (v, i)).collect();
    let mut outdeg = vec![0usize; n];
    let mut in_edges: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(s, t) in &g.edges {
        outdeg[pos[&s]] += 1;
        in_edges[pos[&t]].push(pos[&s]);
    }
    let d = opts.damping;
    let mut r = vec![1.0 / n as f64; n];
    let mut iters = 0;
    while iters < opts.max_iterations {
        iters += 1;
        let dangling: f64 = (0..n).filter(|&i| outdeg[i] == 0).map(|i| r[i]).sum();
        let teleport = (1.0 - d) / n as f64 + d * dangling / n as f64;
        let mut next = vec![teleport; n];
        for i in 0..n {
            for &j in &in_edges[i] {
                next[i] += d * r[j] / outdeg[j] as f64;
            }
        }
        let delta: f64 = (0..n).map(|i| (next[i] - r[i]).abs()).sum();
        r = next;
        if delta < opts.tolerance {
            break;
        }
    }
    (verts.into_iter().zip(r).collect(), iters)
}

#[test]
fn oracle_pagerank_within_1e6_l1_across_seeds() {
    let opts = PageRankOptions { damping: 0.85, tolerance: 1e-9, max_iterations: 200 };
    let mut runs = 0;
    for (seed, n, commits, ops, policy, kind) in cases() {
        for rep in 0..2 {
            let (db, reference, _) = random_db(seed * 53 + rep, n, commits, ops, policy, kind);
            let (_snap, view) = view_of(&db, kind);
            let got = analytics::pagerank(&view, opts).unwrap();
            let (expected, iters) = oracle_pagerank(&reference, opts);
            assert_eq!(got.ranks.len(), expected.len(), "seed {seed}: vertex count");
            assert_eq!(got.iterations, iters, "seed {seed}: iteration count");
            let l1: f64 = got.ranks.iter().map(|&(v, r)| (r - expected[&v]).abs()).sum();
            assert!(l1 < 1e-6, "seed {seed}: L1 {l1}");
            if !expected.is_empty() {
                let total: f64 = got.ranks.iter().map(|&(_, r)| r).sum();
                assert!((total - 1.0).abs() < 1e-9, "seed {seed}: ranks sum {total}");
            }
            runs += 1;
        }
    }
    assert!(runs >= 30);
}

fn oracle_triangles(g: &RefGraph) -> u64 {
    let adj = g.undirected();
    let mut count = 0u64;
    for (&u, nu) in &adj {
        for &v in nu.range(u + 1..) {
            for &w in adj[&v].range(v + 1..) {
                if nu.contains(&w) {
                    count += 1;
                }
            }
        }
    }
    count
}

#[test]
fn oracle_triangle_count_across_seeds() {
    let mut runs = 0;
    let mut nonzero = 0;
    for (seed, n, commits, ops, policy, kind) in cases() {
        for rep in 0..2 {
            let (db, reference, _) = random_db(seed * 71 + rep, n, commits, ops, policy, kind);
            let (_snap, view) = view_of(&db, kind);
            let expected = oracle_triangles(&reference);
            assert_eq!(analytics::triangle_count(&view).unwrap(), expected, "seed {seed}");
            runs += 1;
            if expected > 0 {
                nonzero += 1;
            }
        }
    }
    assert!(runs >= 30);
    assert!(nonzero >= 10, "the sweep should contain graphs with triangles, had {nonzero}");
}

#[test]
fn oracle_degree_stats_across_seeds() {
    let mut runs = 0;
    for (seed, n, commits, ops, policy, kind) in cases() {
      for rep in 0..2 {
        let (db, reference, _) = random_db(seed * 97 + rep, n, commits, ops, policy, kind);
        let (_snap, view) = view_of(&db, kind);
        let got = analytics::degree_stats(&view).unwrap();
        let mut out: BTreeMap<u64, u64> = reference.live.iter().map(|&v| (v, 0)).collect();
        let mut inn = out.clone();
        for &(s, t) in &reference.edges {
            *out.get_mut(&s).unwrap() += 1;
            *inn.get_mut(&t).unwrap() += 1;
        }
        assert_eq!(got.out_degree.iter().copied().collect::<BTreeMap<_, _>>(), out, "seed {seed}: out");
        assert_eq!(got.in_degree.iter().copied().collect::<BTreeMap<_, _>>(), inn, "seed {seed}: in");
        let live = reference.live.len() as u64;
        if live > 0 {
            assert_eq!(got.out.min, *out.values().min().unwrap());
            assert_eq!(got.out.max, *out.values().max().unwrap());
            assert_eq!(got.in_.max, *inn.values().max().unwrap());
            let mean = reference.edges.len() as f64 / live as f64;
            assert!((got.out.mean - mean).abs() < 1e-12 && (got.in_.mean - mean).abs() < 1e-12);
            assert_eq!(got.out.histogram.iter().sum::<u64>(), live);
            assert_eq!(got.in_.histogram.iter().sum::<u64>(), live);
            assert_eq!(got.out.histogram[0], out.values().filter(|&&d| d == 0).count() as u64);
        } else {
            assert!(got.out.histogram.is_empty());
        }
        runs += 1;
      }
    }
    assert!(runs >= 30);
}

#[test]
fn hand_built_graph_self_loop_and_two_components() {
    // 0 -> 1 -> 2 -> 0 (triangle), 2 -> 2 (self-loop), 3 -> 4, 5 isolated; 6 deleted.
    let db = Database::with_policy(TIERED);
    let ctx = Context::new();
    let ids = db
        .commit_and_return(|w| {
            w.insert_structural("r", StructuralRelation::new(&ctx).unwrap())?;
            Ok((0..7).map(|_| w.vertex_allocator_mut().allocate_id()).collect::<Vec<_>>())
        })
        .unwrap();
    for &(s, t) in &[(0, 1), (1, 2), (2, 0), (2, 2), (3, 4), (6, 0), (0, 6)] {
        db.commit(|w| {
            let verts = w.vertex_allocator().clone();
            w.structural_mut("r").unwrap().add_edge(&verts, ids[s], ids[t])?;
            Ok(())
        })
        .unwrap();
    }
    db.commit(|w| {
        let slot = w.vertex_allocator().resolve(ids[6]).unwrap();
        w.structural_mut("r").unwrap().on_vertex_deleted(slot)?;
        w.vertex_allocator_mut().free(slot);
        Ok(())
    })
    .unwrap();
    let snap = db.read();
    assert!(snap.structural("r").unwrap().levels().len() >= 2, "tiered: several levels live");
    let view = LiveView::structural(&snap, "r").unwrap();
    assert_eq!(view.rows().slots(), &[0, 1, 2, 3, 4, 5]);
    assert_eq!(view.nnz(), 5);

    let bfs = analytics::bfs(&view, 0).unwrap();
    assert_eq!(bfs.level, vec![(0, 0), (1, 1), (2, 2)]);
    assert_eq!(bfs.parent, vec![(0, 0), (1, 0), (2, 1)]);
    let cc = analytics::connected_components(&view).unwrap();
    assert_eq!(cc, vec![(0, 0), (1, 0), (2, 0), (3, 3), (4, 3), (5, 5)]);
    assert_eq!(analytics::triangle_count(&view).unwrap(), 1);
    let deg = analytics::degree_stats(&view).unwrap();
    assert_eq!(deg.out_degree, vec![(0, 1), (1, 1), (2, 2), (3, 1), (4, 0), (5, 0)]);
    assert_eq!(deg.in_degree, vec![(0, 1), (1, 1), (2, 2), (3, 0), (4, 1), (5, 0)]);
    assert_eq!(deg.out.histogram, vec![2, 3, 1]); // degree 0: 4,5 ; degree 1: 0,1,3 ; degree 2: 2
    let pr = analytics::pagerank(&view, PageRankOptions::default()).unwrap();
    let total: f64 = pr.ranks.iter().map(|&(_, r)| r).sum();
    assert!((total - 1.0).abs() < 1e-9);
    // Vertex 4 only receives from 3 (a dangling-fed chain); vertex 5 gets teleport only.
    let rank: BTreeMap<u64, f64> = pr.ranks.iter().copied().collect();
    assert!(rank[&4] > rank[&5] && rank[&2] > rank[&5]);
}

#[test]
fn empty_and_single_vertex_relations() {
    let ctx = Context::new();
    let db = Database::new();
    db.commit(|w| w.insert_structural("r", StructuralRelation::new(&ctx).unwrap())).unwrap();
    let snap = db.read();
    let view = LiveView::structural(&snap, "r").unwrap();
    assert_eq!(view.n_rows(), 0);
    assert!(analytics::connected_components(&view).unwrap().is_empty());
    assert_eq!(analytics::triangle_count(&view).unwrap(), 0);
    let pr = analytics::pagerank(&view, PageRankOptions::default()).unwrap();
    assert!(pr.ranks.is_empty() && pr.iterations == 0);
    let deg = analytics::degree_stats(&view).unwrap();
    assert!(deg.out_degree.is_empty() && deg.out.histogram.is_empty());

    db.commit(|w| {
        w.vertex_allocator_mut().allocate_id();
        Ok(())
    })
    .unwrap();
    let snap = db.read();
    let view = LiveView::structural(&snap, "r").unwrap();
    assert_eq!(view.n_rows(), 1);
    assert_eq!(analytics::bfs(&view, 0).unwrap().level, vec![(0, 0)]);
    assert_eq!(analytics::connected_components(&view).unwrap(), vec![(0, 0)]);
    let pr = analytics::pagerank(&view, PageRankOptions::default()).unwrap();
    assert!((pr.ranks[0].1 - 1.0).abs() < 1e-12);
}

// ---------------------------------------------------------------------------------------------
// T-071 oracles
// ---------------------------------------------------------------------------------------------

/// Reference hypergraph in slots: hyperedge slot -> member vertex slots (union of both roles).
#[derive(Default, Clone)]
struct RefHyper {
    live: BTreeSet<u64>,
    members: BTreeMap<u64, BTreeSet<u64>>,
}

impl RefHyper {
    /// Only hyperedges with a live member are in the view.
    fn visible(&self) -> BTreeMap<u64, BTreeSet<u64>> {
        self.members
            .iter()
            .map(|(&e, m)| (e, m.iter().copied().filter(|v| self.live.contains(v)).collect::<BTreeSet<u64>>()))
            .filter(|(_, m)| !m.is_empty())
            .collect()
    }
}

fn random_hyper_db(seed: u64, n: usize, m: usize, commits: usize, policy: CompactionPolicy) -> (Database, RefHyper) {
    let mut rng = Lcg(seed.wrapping_mul(0xD1B5_4A32_D192_ED03).wrapping_add(5));
    let db = Database::with_policy(policy);
    let ctx = Context::new();
    let ids: Vec<VertexId> = db
        .commit_and_return(|w| {
            w.insert_hyper("h", HyperRelation::new(&ctx, &["a", "b"]).unwrap())?;
            Ok((0..n).map(|_| w.vertex_allocator_mut().allocate_id()).collect())
        })
        .unwrap();
    let mut reference = RefHyper { live: (0..n as u64).collect(), members: BTreeMap::new() };
    let mut edge_ids: Vec<EdgeId> = Vec::new();
    for c in 0..commits {
        db.commit(|w| {
            let verts = w.vertex_allocator().clone();
            let mut edges = w.edge_allocator().clone();
            let h = w.hyper_mut("h").unwrap();
            // Create hyperedges (front-loaded), each with 1..=5 random members in random roles.
            let create = if c == 0 { m } else { m / 4 };
            for _ in 0..create {
                if n == 0 {
                    break;
                }
                let e = h.create_hyperedge(&mut edges)?;
                let size = 1 + rng.below(5);
                for _ in 0..size {
                    let v = ids[rng.below(n)];
                    if !reference.live.contains(&v.slot()) {
                        continue;
                    }
                    let role = if rng.chance(50) { "a" } else { "b" };
                    h.add_member(&verts, &edges, e, role, v)?;
                    reference.members.entry(e.slot()).or_default().insert(v.slot());
                }
                edge_ids.push(e);
            }
            // Remove some memberships and delete some hyperedges.
            for _ in 0..(m / 3) {
                if edge_ids.is_empty() || n == 0 {
                    break;
                }
                let e = edge_ids[rng.below(edge_ids.len())];
                if !reference.members.contains_key(&e.slot()) {
                    continue;
                }
                if rng.chance(30) {
                    h.delete_hyperedge(&edges, e)?;
                    reference.members.remove(&e.slot());
                } else {
                    let v = ids[rng.below(n)];
                    if reference.live.contains(&v.slot()) {
                        h.remove_member(&verts, &edges, e, "a", v)?;
                        h.remove_member(&verts, &edges, e, "b", v)?;
                        reference.members.get_mut(&e.slot()).unwrap().remove(&v.slot());
                    }
                }
            }
            // Occasionally delete a vertex.
            if n > 0 && rng.chance(25) {
                let v = ids[rng.below(n)];
                if reference.live.contains(&v.slot()) {
                    let slot = verts.resolve(v).unwrap();
                    h.on_vertex_deleted(slot)?;
                    w.vertex_allocator_mut().free(slot);
                    reference.live.remove(&v.slot());
                    for mem in reference.members.values_mut() {
                        mem.remove(&v.slot());
                    }
                }
            }
            *w.edge_allocator_mut() = edges;
            Ok(())
        })
        .unwrap();
    }
    (db, reference)
}

fn hyper_cases() -> Vec<(u64, usize, usize, usize, CompactionPolicy)> {
    let mut out = Vec::new();
    let mut seed = 1000;
    for &(n, m, commits) in &[(0usize, 0usize, 2usize), (1, 2, 3), (8, 6, 4), (30, 25, 6), (60, 60, 8)] {
        for &policy in &[CompactionPolicy::EveryCommit, TIERED] {
            for _ in 0..4 {
                out.push((seed, n, m, commits, policy));
                seed += 1;
            }
        }
    }
    out
}

fn oracle_union_find(items: &BTreeSet<u64>, adjacent: impl Fn(u64, u64) -> bool) -> BTreeMap<u64, u64> {
    let list: Vec<u64> = items.iter().copied().collect();
    let mut label: BTreeMap<u64, u64> = list.iter().map(|&v| (v, v)).collect();
    // Repeated relaxation to the minimum label over adjacent pairs (small inputs).
    loop {
        let mut changed = false;
        for i in 0..list.len() {
            for j in (i + 1)..list.len() {
                if adjacent(list[i], list[j]) {
                    let m = label[&list[i]].min(label[&list[j]]);
                    if label[&list[i]] != m || label[&list[j]] != m {
                        label.insert(list[i], m);
                        label.insert(list[j], m);
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    label
}

#[test]
fn oracle_hyperdegree_and_view_pattern_across_seeds() {
    let mut runs = 0;
    for (seed, n, m, commits, policy) in hyper_cases() {
        let (db, reference) = random_hyper_db(seed, n, m, commits, policy);
        let snap = db.read();
        let view = LiveView::hyper(&snap, "h", &["a", "b"]).unwrap();
        let visible = reference.visible();
        assert!(!view.is_square());
        assert_eq!(view.rows().slots(), &reference.live.iter().copied().collect::<Vec<_>>()[..], "seed {seed}: rows");
        assert_eq!(view.cols().slots(), &visible.keys().copied().collect::<Vec<_>>()[..], "seed {seed}: cols");
        let deg = hyper_analytics::hyperdegree(&view).unwrap();
        let mut vdeg: BTreeMap<u64, u64> = reference.live.iter().map(|&v| (v, 0)).collect();
        for mem in visible.values() {
            for v in mem {
                *vdeg.get_mut(v).unwrap() += 1;
            }
        }
        assert_eq!(deg.vertex_degree.iter().copied().collect::<BTreeMap<_, _>>(), vdeg, "seed {seed}: vertex hyperdegree");
        let esize: BTreeMap<u64, u64> = visible.iter().map(|(&e, mem)| (e, mem.len() as u64)).collect();
        assert_eq!(deg.edge_size.iter().copied().collect::<BTreeMap<_, _>>(), esize, "seed {seed}: edge sizes");
        if !visible.is_empty() {
            assert!(deg.edge.min >= 1);
        }
        runs += 1;
    }
    assert!(runs >= 30);
}

#[test]
fn oracle_s_components_both_sides_across_seeds() {
    let mut runs = 0;
    for (seed, n, m, commits, policy) in hyper_cases() {
        let (db, reference) = random_hyper_db(seed, n, m, commits, policy);
        let snap = db.read();
        let view = LiveView::hyper(&snap, "h", &["a", "b"]).unwrap();
        let visible = reference.visible();
        for s in 1..=3u64 {
            // Vertices: share >= s hyperedges.
            let shared_edges = |u: u64, v: u64| visible.values().filter(|mem| mem.contains(&u) && mem.contains(&v)).count() as u64 >= s;
            let expected_v = oracle_union_find(&reference.live, shared_edges);
            let got_v: BTreeMap<u64, u64> = hyper_analytics::s_components(&view, s, Side::Vertices, u64::MAX).unwrap().into_iter().collect();
            assert_eq!(got_v, expected_v, "seed {seed} s={s}: vertex side");
            // Hyperedges: share >= s vertices.
            let edge_set: BTreeSet<u64> = visible.keys().copied().collect();
            let shared_vertices = |e: u64, f: u64| visible[&e].intersection(&visible[&f]).count() as u64 >= s;
            let expected_e = oracle_union_find(&edge_set, shared_vertices);
            let got_e: BTreeMap<u64, u64> = hyper_analytics::s_components(&view, s, Side::Hyperedges, u64::MAX).unwrap().into_iter().collect();
            assert_eq!(got_e, expected_e, "seed {seed} s={s}: hyperedge side");
        }
        runs += 1;
    }
    assert!(runs >= 30);
}

#[test]
fn oracle_two_section_clustering_across_seeds() {
    let mut runs = 0;
    let mut nonzero = 0;
    for (seed, n, m, commits, policy) in hyper_cases() {
        let (db, reference) = random_hyper_db(seed, n, m, commits, policy);
        let snap = db.read();
        let view = LiveView::hyper(&snap, "h", &["a", "b"]).unwrap();
        let visible = reference.visible();
        // 2-section adjacency.
        let mut adj: BTreeMap<u64, BTreeSet<u64>> = reference.live.iter().map(|&v| (v, BTreeSet::new())).collect();
        for mem in visible.values() {
            for &u in mem {
                for &v in mem {
                    if u != v {
                        adj.get_mut(&u).unwrap().insert(v);
                    }
                }
            }
        }
        let got = hyper_analytics::hyper_clustering(&view, u64::MAX).unwrap();
        assert_eq!(got.coefficient.len(), reference.live.len());
        let mut eligible = 0;
        let mut sum = 0.0;
        for &(v, cc) in &got.coefficient {
            let nv = &adj[&v];
            let expected = if nv.len() >= 2 {
                let mut closed = 0u64;
                for &u in nv {
                    for &w in nv.range(u + 1..) {
                        if adj[&u].contains(&w) {
                            closed += 1;
                        }
                    }
                }
                let pairs = (nv.len() * (nv.len() - 1) / 2) as f64;
                eligible += 1;
                let e = closed as f64 / pairs;
                sum += e;
                e
            } else {
                0.0
            };
            assert!((cc - expected).abs() < 1e-12, "seed {seed} v={v}: {cc} vs {expected}");
            if cc > 0.0 {
                nonzero += 1;
            }
        }
        match got.mean_over_eligible {
            Some(mean) => assert!((mean - sum / eligible as f64).abs() < 1e-12),
            None => assert_eq!(eligible, 0),
        }
        runs += 1;
    }
    assert!(runs >= 30);
    assert!(nonzero > 0);
}

#[test]
fn hyper_guard_refuses_with_an_estimate_and_frontier_size_bounds_it() {
    let (db, reference) = random_hyper_db(4242, 30, 25, 4, TIERED);
    let snap = db.read();
    let view = LiveView::hyper(&snap, "h", &["a", "b"]).unwrap();
    let visible = reference.visible();
    let sum_e2: u128 = visible.values().map(|m| (m.len() * m.len()) as u128).sum();
    match hyper_analytics::s_components(&view, 1, Side::Vertices, 0) {
        Err(QueryError::CardinalityGuardExceeded { estimate, budget }) => {
            assert_eq!(estimate, sum_e2, "estimate is Σ|e|²");
            assert_eq!(budget, 0);
        }
        other => panic!("expected a guard refusal, got {other:?}"),
    }
    assert!(matches!(hyper_analytics::hyper_clustering(&view, 0), Err(QueryError::CardinalityGuardExceeded { .. })));
    // With the default budget the same computation runs.
    assert!(hyper_analytics::s_components(&view, 1, Side::Vertices, hyper_analytics::DEFAULT_BUDGET).is_ok());
}

// ---------------------------------------------------------------------------------------------
// Concurrency: kernels on a view while the writer commits (the view is independent of it).
// ---------------------------------------------------------------------------------------------

#[test]
fn kernels_run_concurrently_with_commits_and_still_match_the_snapshot_they_were_built_from() {
    let (db, reference, ids) = random_db(99, 60, 6, 100, TIERED, Kind::Structural);
    let db = Arc::new(db);
    let snap = db.read();
    let view = LiveView::structural(&snap, "r").unwrap();
    drop(snap);
    let expected_cc = oracle_components(&reference);
    let (expected_pr, _) = oracle_pagerank(&reference, PageRankOptions::default());
    let expected_tc = oracle_triangles(&reference);
    let live: Vec<u64> = reference.live.iter().copied().collect();

    let writer = {
        let db = Arc::clone(&db);
        let ids = ids.clone();
        std::thread::spawn(move || {
            let mut rng = Lcg(12345);
            for _ in 0..40 {
                db.commit(|w| {
                    let verts = w.vertex_allocator().clone();
                    for _ in 0..20 {
                        let s = ids[rng.below(ids.len())];
                        let t = ids[rng.below(ids.len())];
                        if verts.resolve(s).is_ok() && verts.resolve(t).is_ok() {
                            let _ = w.structural_mut("r").unwrap().add_edge(&verts, s, t)?;
                        }
                    }
                    Ok(())
                })
                .unwrap();
            }
        })
    };
    let analyst = std::thread::spawn(move || {
        for round in 0..6 {
            let got: BTreeMap<u64, u64> = analytics::connected_components(&view).unwrap().into_iter().collect();
            assert_eq!(got, expected_cc, "round {round}: cc");
            let pr = analytics::pagerank(&view, PageRankOptions::default()).unwrap();
            let l1: f64 = pr.ranks.iter().map(|&(v, r)| (r - expected_pr[&v]).abs()).sum();
            assert!(l1 < 1e-6, "round {round}: pr l1 {l1}");
            assert_eq!(analytics::triangle_count(&view).unwrap(), expected_tc, "round {round}: tc");
            let src = live[round % live.len()];
            let (lv, _) = oracle_bfs(&reference, src);
            let got_lv: BTreeMap<u64, u64> = analytics::bfs(&view, src).unwrap().level.into_iter().collect();
            assert_eq!(got_lv, lv, "round {round}: bfs");
        }
    });
    writer.join().unwrap();
    analyst.join().unwrap();
    assert!(db.read().epoch() > 7);
}

// ---------------------------------------------------------------------------------------------
// Timings (recorded in docs/V0-SCAFFOLD-STATUS.md §30). Debug builds are ~10x slower; the
// numbers in the doc are from `cargo test --release`.
// ---------------------------------------------------------------------------------------------

fn bulk_graph(edges: usize, vertices: usize) -> (Database, Vec<VertexId>) {
    let db = Database::new();
    let ctx = Context::new();
    let ids = db
        .commit_and_return(|w| {
            w.insert_structural("r", StructuralRelation::new(&ctx).unwrap())?;
            let ids: Vec<VertexId> = (0..vertices).map(|_| w.vertex_allocator_mut().allocate_id()).collect();
            let verts = w.vertex_allocator().clone();
            let rel = w.structural_mut("r").unwrap();
            let mut rng = Lcg(2024);
            for _ in 0..edges {
                let s = ids[rng.below(vertices)];
                let t = ids[rng.below(vertices)];
                rel.add_edge(&verts, s, t)?;
            }
            Ok(ids)
        })
        .unwrap();
    (db, ids)
}

fn time_kernels(edges: usize, vertices: usize) {
    let (db, _ids) = bulk_graph(edges, vertices);
    let snap = db.read();
    let t = Instant::now();
    let view = LiveView::structural(&snap, "r").unwrap();
    let build = t.elapsed();
    drop(snap);
    let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
    println!("[timing] edges={} vertices={} nnz={} (profile: {profile})", edges, vertices, view.nnz());
    println!("[timing] view build (merge + build + wait): {build:?}");
    let t = Instant::now();
    let bfs = analytics::bfs(&view, 0).unwrap();
    println!("[timing] BFS from slot 0: {:?} (reached {}, max level {})", t.elapsed(), bfs.level.len(), bfs.level.iter().map(|&(_, l)| l).max().unwrap_or(0));
    let t = Instant::now();
    let cc = analytics::connected_components(&view).unwrap();
    let ncomp = cc.iter().map(|&(_, l)| l).collect::<HashSet<_>>().len();
    println!("[timing] CC (incl. symmetrise): {:?} ({ncomp} components)", t.elapsed());
    let t = Instant::now();
    let pr = analytics::pagerank(&view, PageRankOptions::default()).unwrap();
    println!("[timing] PageRank: {:?} ({} iterations, last delta {:.3e})", t.elapsed(), pr.iterations, pr.last_delta);
    let t = Instant::now();
    let tc = analytics::triangle_count(&view).unwrap();
    println!("[timing] triangle count: {:?} ({tc} triangles)", t.elapsed());
    let t = Instant::now();
    let deg = analytics::degree_stats(&view).unwrap();
    println!("[timing] degree stats: {:?} (out max {}, mean {:.3})", t.elapsed(), deg.out.max, deg.out.mean);
}

#[test]
fn timing_analytics_at_scale() {
    time_kernels(100_000, 10_000);
    if std::env::var_os("NODUS_TIMING_LARGE").is_some() {
        time_kernels(1_000_000, 100_000);
    }
}
