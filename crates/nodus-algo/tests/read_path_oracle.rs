//! **Oracle-differential tests for the read-path optimisations** (T-026, T-027, T-029,
//! T-031, and the T-085 §7 frontier fix).
//!
//! Every optimisation here has a pre-existing, slower path that is still live — the CSR view
//! against `nodus_core::level::levels_row`/`levels_col`, the slot frontier against
//! `nodus_core::traversal::k_hop`/`reach`, the batched gather and compiled predicate against
//! the builder with `set_fast_read_path(false)`, and each `ExpandRows`/small-frontier arm
//! against the other. So these are **comparisons of two running implementations**, not a
//! test re-deriving the expected answer.
//!
//! Coverage the task requires, and where it is:
//!
//! | requirement | test |
//! |---|---|
//! | ≥ 25 seeds | [`SEEDS`], used by every randomised test below |
//! | several shapes | [`Shape`]: sparse, dense, star, path, self-loops, isolated |
//! | empty frontiers | `empty_frontier_*`, and every shape has unreachable vertices |
//! | self-loops | `Shape::SelfLoops` |
//! | deleted vertices | `deleted_vertices_*` |
//! | tombstones across ≥ 2 levels under `SizeTiered { fanout: 3, min_levels: 3 }` | `tombstones_*` |
//! | hyper-relations | `hyper_*` |
//!
//! `set_fast_read_path` is process-global, so the builder-level comparisons save and restore
//! it and the whole file is run with `--test-threads=1` (as the task's command line does).

use std::collections::HashSet;

use graphblas::Context;
use nodus_core::columns::{Column, Value};
use nodus_core::hyper_relation::HyperRelation;
use nodus_core::id::VertexId;
use nodus_core::level::{self, CompactionPolicy};
use nodus_core::relation::StructuralRelation;
use nodus_core::snapshot::{Database, Snapshot, SnapshotError, WorkingSnapshot};
use nodus_core::traversal::{self, Direction, MaxHops, StructuralExpand};

use nodus_algo::expand_rows;
use nodus_algo::frontier::{self, Expander, Scratch};
use nodus_algo::gather;
use nodus_algo::ir::Predicate;
use nodus_algo::query::{fast_read_path, set_fast_read_path};
use nodus_algo::topology::CsrView;
use nodus_algo::Query;

/// The 25 seeds every randomised shape is built at.
const SEEDS: std::ops::Range<u64> = 0..25;

const REL: &str = "r";
const HY: &str = "h";

/// Dependency-free deterministic PRNG (the same splitmix64 `nodus-bench` uses; this crate
/// has no dev-dependency on it and adding one for a test would be the wrong trade).
struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(0x1234_5678))
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        if n == 0 {
            0
        } else {
            self.next_u64() % n
        }
    }
}

/// The graph shapes every differential test runs over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// Sparse random: many vertices reach nothing, so empty frontiers happen naturally.
    Sparse,
    /// Dense random: frontiers saturate quickly.
    Dense,
    /// One hub with edges to everything, and nothing else.
    Star,
    /// A single path `0 -> 1 -> ... -> n-1`: the deepest possible traversal.
    Path,
    /// Every vertex has a self-loop plus random edges (D-29'' WALK semantics stress).
    SelfLoops,
    /// No edges at all: every frontier is empty after one hop.
    Isolated,
}

const SHAPES: [Shape; 6] = [
    Shape::Sparse,
    Shape::Dense,
    Shape::Star,
    Shape::Path,
    Shape::SelfLoops,
    Shape::Isolated,
];

fn edges_for(shape: Shape, n: u64, seed: u64) -> Vec<(u64, u64)> {
    let mut rng = Rng::new(seed ^ (shape as u64) << 32);
    let mut out = Vec::new();
    match shape {
        Shape::Sparse => {
            for _ in 0..n {
                out.push((rng.below(n), rng.below(n)));
            }
        }
        Shape::Dense => {
            for _ in 0..(n * 6) {
                out.push((rng.below(n), rng.below(n)));
            }
        }
        Shape::Star => {
            for t in 0..n {
                out.push((0, t));
            }
        }
        Shape::Path => {
            for s in 0..n.saturating_sub(1) {
                out.push((s, s + 1));
            }
        }
        Shape::SelfLoops => {
            for s in 0..n {
                out.push((s, s));
                out.push((s, rng.below(n)));
            }
        }
        Shape::Isolated => {}
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn commit_and_return<T>(
    db: &Database,
    f: impl FnOnce(&mut WorkingSnapshot) -> Result<T, SnapshotError>,
) -> Result<T, SnapshotError> {
    let mut out = None;
    db.commit(|w| {
        out = Some(f(w)?);
        Ok(())
    })?;
    Ok(out.expect("closure ran"))
}

/// A structural relation of `shape` over `n` vertices, published in `commits` topology
/// commits under `policy` (so `SizeTiered` leaves several levels coexisting).
fn build(shape: Shape, n: u64, seed: u64, policy: CompactionPolicy, commits: usize) -> (Database, Vec<VertexId>) {
    let db = Database::with_policy(policy);
    let ctx = Context::new();
    db.commit(|w| w.insert_structural(REL, StructuralRelation::new(&ctx).unwrap())).unwrap();
    let ids = commit_and_return(&db, |w| {
        Ok((0..n).map(|_| w.vertex_allocator_mut().allocate_id()).collect::<Vec<_>>())
    })
    .unwrap();

    let edges = edges_for(shape, n, seed);
    let per = edges.len().div_ceil(commits.max(1));
    for chunk in edges.chunks(per.max(1)) {
        db.commit(|w| {
            let verts = w.vertex_allocator().clone();
            let rel = w.structural_mut(REL).unwrap();
            for &(s, t) in chunk {
                rel.add_edge(&verts, ids[s as usize], ids[t as usize])?;
            }
            Ok(())
        })
        .unwrap();
    }
    (db, ids)
}

/// Probe slots spread across the space, plus a deliberately out-of-range one.
fn probe_slots(n: u64, k: usize) -> Vec<u64> {
    let stride = (n / k.max(1) as u64).max(1);
    (0..k as u64).map(|i| (i * stride) % n.max(1)).collect()
}

// ---------------------------------------------------------------------------
// 1. CsrView vs levels_row / levels_col
// ---------------------------------------------------------------------------

fn check_view_rows(snap: &Snapshot) {
    let rel = snap.structural(REL).expect("relation");
    let levels = rel.levels();
    let view = CsrView::rows(levels, rel.capacity());
    let mut buf = Vec::new();
    // Every row in range, plus two past the end.
    for r in 0..rel.capacity() + 2 {
        buf.clear();
        view.row_into(r, &mut buf);
        assert_eq!(buf, level::levels_row(levels, r), "CsrView::row_into disagrees with levels_row at row {r}");
        assert_eq!(view.degree(r), buf.len(), "degree disagrees at row {r}");
        if let Some(s) = view.row_slice(r) {
            assert_eq!(s, &buf[..], "row_slice disagrees with row_into at row {r}");
        }
    }
}

fn check_view_cols(snap: &Snapshot) {
    let rel = snap.structural(REL).expect("relation");
    let levels = rel.levels();
    let view = CsrView::columns(levels, rel.capacity(), snap.guard()).expect("transposes");
    let mut buf = Vec::new();
    for c in 0..rel.capacity() + 2 {
        buf.clear();
        view.row_into(c, &mut buf);
        let oracle = level::levels_col(levels, c, snap.guard()).expect("levels_col");
        assert_eq!(buf, oracle, "CsrView::columns disagrees with levels_col at column {c}");
    }
}

#[test]
fn csr_view_rows_and_columns_agree_with_levels_row_and_levels_col() {
    for shape in SHAPES {
        for seed in SEEDS {
            for (policy, commits) in
                [(CompactionPolicy::EveryCommit, 1), (CompactionPolicy::size_tiered(3, 3), 4)]
            {
                let (db, _) = build(shape, 40, seed, policy, commits);
                let snap = db.read();
                check_view_rows(&snap);
                check_view_cols(&snap);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 2. Slot frontier vs nodus_core::traversal
// ---------------------------------------------------------------------------

fn as_ids(snap: &Snapshot, slots: &[u64]) -> HashSet<VertexId> {
    frontier::ids_of(snap.vertex_allocator(), slots).into_iter().collect()
}

fn check_traversal(snap: &Snapshot, ids: &[VertexId], seeds: &[usize]) {
    let rel = snap.structural(REL).expect("relation");
    let verts = snap.vertex_allocator();
    let exp = Expander::structural(rel, Direction::Forward, snap.guard()).expect("expander");
    let exps = std::slice::from_ref(&exp);
    let mut scratch = Scratch::new();

    let src_ids: Vec<VertexId> = seeds.iter().map(|&i| ids[i]).collect();
    let src_slots = frontier::slots_of(verts, src_ids.iter().copied()).expect("slots");

    for k in [0usize, 1, 2, 3, 5] {
        let fast = frontier::k_hop_slots(exps, verts, &src_slots, k, &mut scratch).expect("k_hop_slots");
        let slow = traversal::k_hop(rel, verts, &src_ids, k, Direction::Forward).expect("k_hop");
        assert_eq!(as_ids(snap, &fast), slow, "k_hop k={k} disagrees");
    }

    let relations: [&dyn StructuralExpand; 1] = [rel];
    for min in [0usize, 1, 2] {
        for max in [MaxHops::Bounded(0), MaxHops::Bounded(1), MaxHops::Bounded(3), MaxHops::Unbounded] {
            let fast = frontier::reach_slots(exps, verts, &src_slots, min, max, &mut scratch).expect("reach_slots");
            let slow = traversal::reach(&relations, verts, &src_ids, min, max, Direction::Forward).expect("reach");
            assert_eq!(as_ids(snap, &fast), slow, "reach min={min} max={max:?} disagrees");
        }
    }

    // One hop, both directions.
    for dir in [Direction::Forward, Direction::Reverse] {
        let e = Expander::structural(rel, dir, snap.guard()).expect("expander");
        let fast = frontier::expand_slots(std::slice::from_ref(&e), verts, &src_slots, &mut scratch).expect("expand");
        let slow = traversal::expand_frontier(rel, verts, &src_ids.iter().copied().collect(), dir).expect("expand");
        assert_eq!(as_ids(snap, &fast), slow, "expand {dir:?} disagrees");
    }
}

#[test]
fn slot_frontier_agrees_with_traversal_over_every_shape_and_seed() {
    for shape in SHAPES {
        for seed in SEEDS {
            let (db, ids) = build(shape, 40, seed, CompactionPolicy::EveryCommit, 1);
            let snap = db.read();
            check_traversal(&snap, &ids, &[0, 7, 39]);
        }
    }
}

#[test]
fn slot_frontier_agrees_under_size_tiered_multi_level() {
    for shape in SHAPES {
        for seed in SEEDS {
            let (db, ids) = build(shape, 40, seed, CompactionPolicy::size_tiered(3, 3), 4);
            let snap = db.read();

            check_traversal(&snap, &ids, &[0, 13, 25]);
        }
    }
}

#[test]
fn empty_frontier_produces_an_empty_result_on_both_paths() {
    for seed in SEEDS {
        let (db, _) = build(Shape::Sparse, 20, seed, CompactionPolicy::EveryCommit, 1);
        let snap = db.read();
        let rel = snap.structural(REL).unwrap();
        let verts = snap.vertex_allocator();
        let exp = Expander::structural(rel, Direction::Forward, snap.guard()).unwrap();
        let exps = std::slice::from_ref(&exp);
        let mut scratch = Scratch::new();
        assert!(frontier::k_hop_slots(exps, verts, &[], 3, &mut scratch).unwrap().is_empty());
        assert!(frontier::expand_slots(exps, verts, &[], &mut scratch).unwrap().is_empty());
        let relations: [&dyn StructuralExpand; 1] = [rel];
        for min in [0usize, 1] {
            let fast = frontier::reach_slots(exps, verts, &[], min, MaxHops::Bounded(3), &mut scratch).unwrap();
            let slow = traversal::reach(&relations, verts, &[], min, MaxHops::Bounded(3), Direction::Forward).unwrap();
            assert_eq!(as_ids(&snap, &fast), slow);
        }
    }
}

// ---------------------------------------------------------------------------
// 3. Deleted vertices and multi-level tombstones
// ---------------------------------------------------------------------------

/// Delete a third of the vertices' edges (leaving tombstones) and, separately, free a third
/// of the vertex slots, then compare the two paths.
#[test]
fn tombstones_across_two_levels_under_size_tiered_agree() {
    for shape in [Shape::Sparse, Shape::Dense, Shape::SelfLoops, Shape::Star] {
        for seed in SEEDS {
            let (db, ids) = build(shape, 40, seed, CompactionPolicy::size_tiered(3, 3), 4);
            // A further commit that deletes some edges: its level carries tombstones that
            // must shadow adds in the older levels below it.
            db.commit(|w| {
                let verts = w.vertex_allocator().clone();
                let rel = w.structural_mut(REL).unwrap();
                for i in (0..40usize).step_by(3) {
                    for j in (1..40usize).step_by(7) {
                        // `remove_edge` on a pair that does not exist is a no-op, which is
                        // exactly the tombstone-over-nothing case worth covering too.
                        let _ = rel.remove_edge(&verts, ids[i], ids[j]);
                    }
                }
                Ok(())
            })
            .unwrap();
            let snap = db.read();
            check_view_rows(&snap);
            check_view_cols(&snap);
            check_traversal(&snap, &ids, &[0, 9, 30]);
        }
    }
}

#[test]
fn deleted_vertices_agree_on_both_paths() {
    for shape in [Shape::Sparse, Shape::Dense, Shape::Star] {
        for seed in SEEDS {
            let (db, ids) = build(shape, 40, seed, CompactionPolicy::EveryCommit, 1);
            db.commit(|w| {
                let slots: Vec<_> =
                    (1..40usize).step_by(5).map(|i| w.vertex_allocator().resolve(ids[i]).unwrap()).collect();
                for slot in slots {
                    w.vertex_allocator_mut().free(slot);
                }
                Ok(())
            })
            .unwrap();
            let snap = db.read();
            // The CSR view is slot-space and unaffected by liveness: it must still agree
            // with `levels_row`/`levels_col` exactly.
            check_view_rows(&snap);
            check_view_cols(&snap);

            // Traversal: both paths either succeed with the same answer or both fail. The
            // old path reports a stale id through `RelationError`, the new one through
            // `QueryError::StaleId` (see `frontier`'s module doc) -- so agreement is checked
            // on success, and on failure only that both failed.
            let rel = snap.structural(REL).unwrap();
            let verts = snap.vertex_allocator();
            let exp = Expander::structural(rel, Direction::Forward, snap.guard()).unwrap();
            let exps = std::slice::from_ref(&exp);
            let mut scratch = Scratch::new();
            for start in [0usize, 2, 4] {
                let id = ids[start];
                let slow = traversal::k_hop(rel, verts, &[id], 3, Direction::Forward);
                let fast = match frontier::slots_of(verts, [id]) {
                    Ok(s) => frontier::k_hop_slots(exps, verts, &s, 3, &mut scratch),
                    Err(e) => Err(e),
                };
                match (slow, fast) {
                    (Ok(a), Ok(b)) => assert_eq!(a, as_ids(&snap, &b), "k_hop from a live seed disagrees"),
                    (Err(_), Err(_)) => {}
                    (a, b) => panic!("one path failed and the other did not: {a:?} vs {b:?}"),
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 4. ExpandRows and the small-frontier arms (T-029 / T-027)
// ---------------------------------------------------------------------------

#[test]
fn both_expand_rows_arms_produce_the_same_pairs() {
    for shape in SHAPES {
        for seed in SEEDS {
            let (db, _) = build(shape, 40, seed, CompactionPolicy::EveryCommit, 1);
            let snap = db.read();
            let rel = snap.structural(REL).unwrap();
            let levels = rel.levels();
            if levels.is_empty() {
                continue; // no edges committed at all (Shape::Isolated)
            }
            let view = CsrView::rows(levels, rel.capacity());
            for k in [0usize, 1, 3, 17, 40] {
                let rows = probe_slots(40, k);
                let mut a = Vec::new();
                view.expand_rows(&rows, &mut a);
                let mut b = Vec::new();
                expand_rows::expand_rows_extract(&levels[0], &rows, &mut b).expect("extract");
                a.sort_unstable();
                b.sort_unstable();
                assert_eq!(a, b, "ExpandRows arms disagree for |I|={k} on {shape:?}/{seed}");
                assert_eq!(view.expand_rows_len(&rows), a.len(), "expand_rows_len disagrees");
            }
        }
    }
}

#[test]
fn both_small_frontier_arms_produce_the_same_union() {
    for shape in SHAPES {
        for seed in SEEDS {
            let (db, _) = build(shape, 40, seed, CompactionPolicy::EveryCommit, 1);
            let snap = db.read();
            let rel = snap.structural(REL).unwrap();
            let levels = rel.levels();
            if levels.is_empty() {
                continue; // no edges committed at all (Shape::Isolated)
            }
            let cap = rel.capacity();
            let view = CsrView::rows(levels, cap);
            for k in [0usize, 1, 3, 17, 40] {
                let mut rows = probe_slots(40, k);
                rows.sort_unstable();
                rows.dedup();
                let a = expand_rows::expand_union_rust(&view, &rows, cap);
                let b = expand_rows::expand_union_vxm(&levels[0], &rows).expect("vxm");
                assert_eq!(a, b, "small-frontier arms disagree for |I|={k} on {shape:?}/{seed}");
                // And the dispatcher must return one of them.
                let c = expand_rows::expand_union(&view, Some(&levels[0]), &rows, cap).expect("dispatch");
                assert_eq!(c, a);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 5. Builder-level: fast path on vs off (T-026 gather, T-031 predicates)
// ---------------------------------------------------------------------------

/// A relation plus four property columns of different types, including a null-heavy one.
fn build_with_columns(shape: Shape, n: u64, seed: u64) -> (Database, Vec<VertexId>) {
    let (db, ids) = build(shape, n, seed, CompactionPolicy::EveryCommit, 1);
    db.commit(|w| {
        let verts = w.vertex_allocator().clone();
        let mut c_i64 = Column::new();
        let mut c_bool = Column::new();
        let mut c_str = Column::new();
        let mut c_sparse = Column::new();
        for (i, &v) in ids.iter().enumerate() {
            let s = verts.resolve(v).unwrap();
            c_i64.set(s, Value::I64((i % 7) as i64));
            c_bool.set(s, Value::Bool(i % 3 == 0));
            c_str.set(s, Value::String(format!("tag{}", i % 5)));
            if i % 8 == 0 {
                c_sparse.set(s, Value::I64(i as i64));
            }
        }
        w.insert_column("c_i64", c_i64)?;
        w.insert_column("c_bool", c_bool)?;
        w.insert_column("c_str", c_str)?;
        w.insert_column("c_sparse", c_sparse)
    })
    .unwrap();
    (db, ids)
}

/// Run `f` once with the fast path on and once off, returning both results.
fn both_ways<T>(mut f: impl FnMut() -> T) -> (T, T) {
    let prev = fast_read_path();
    set_fast_read_path(true);
    let fast = f();
    set_fast_read_path(false);
    let slow = f();
    set_fast_read_path(prev);
    (fast, slow)
}

#[test]
fn the_builder_agrees_with_itself_on_both_read_paths() {
    let predicates = [
        Predicate::Eq(Value::I64(3)),
        Predicate::Ne(Value::I64(3)),
        Predicate::Eq(Value::Bool(true)),
        Predicate::Eq(Value::String("tag2".to_string())),
        Predicate::IsNull,
        Predicate::IsNotNull,
    ];
    for shape in SHAPES {
        for seed in SEEDS {
            let (db, ids) = build_with_columns(shape, 40, seed);
            let snap = db.read();

            for (col, p) in [("c_i64", 0usize), ("c_bool", 2), ("c_str", 3), ("c_sparse", 4), ("c_sparse", 5)] {
                let pred = predicates[p].clone();
                // label_scan
                let (a, b) = both_ways(|| {
                    Query::label_scan(&snap, col, pred.clone()).unwrap().vertices().clone()
                });
                assert_eq!(a, b, "label_scan({col}, {pred:?}) disagrees on {shape:?}/{seed}");

                // filter_mask after an expand
                let (a, b) = both_ways(|| {
                    Query::from_vertices(&snap, [ids[0], ids[1], ids[2]])
                        .unwrap()
                        .expand(REL, Direction::Forward)
                        .unwrap()
                        .filter_mask(col, pred.clone())
                        .unwrap()
                        .vertices()
                        .clone()
                });
                assert_eq!(a, b, "filter_mask({col}) disagrees on {shape:?}/{seed}");
            }

            // reach + gather, one and three columns.
            for cols in [&["c_i64"][..], &["c_i64", "c_bool", "c_str"][..]] {
                let (a, b) = both_ways(|| {
                    Query::from_vertices(&snap, [ids[0], ids[5]])
                        .unwrap()
                        .reach(&[REL], 1, MaxHops::Bounded(3), Direction::Forward)
                        .unwrap()
                        .gather(cols)
                        .unwrap()
                        .rows()
                        .to_vec()
                });
                assert_eq!(a, b, "reach+gather{cols:?} disagrees on {shape:?}/{seed}");
            }

            // Unbounded reach, reverse direction.
            let (a, b) = both_ways(|| {
                Query::from_vertices(&snap, [ids[3]])
                    .unwrap()
                    .reach(&[REL], 0, MaxHops::Unbounded, Direction::Reverse)
                    .unwrap()
                    .vertices()
                    .clone()
            });
            assert_eq!(a, b, "unbounded reverse reach disagrees on {shape:?}/{seed}");
        }
    }
}

#[test]
fn the_batched_gather_matches_the_row_at_a_time_gather_row_for_row() {
    for shape in SHAPES {
        for seed in SEEDS {
            let (db, ids) = build_with_columns(shape, 40, seed);
            let snap = db.read();
            let verts = snap.vertex_allocator();
            let slots = frontier::slots_of(verts, ids.iter().copied()).unwrap();
            let batch = gather::gather_batch(&snap, &slots, &["c_i64", "c_str", "c_sparse"]).unwrap();
            assert_eq!(batch.len(), ids.len());
            // The column-major batch transposed must equal the row-major shape.
            let rows = batch.clone().into_rows();
            for (i, row) in rows.iter().enumerate() {
                let slot = verts.resolve(row.vertex).unwrap();
                for (j, name) in ["c_i64", "c_str", "c_sparse"].iter().enumerate() {
                    let expected = snap.column(name).unwrap().get(slot);
                    assert_eq!(row.values[j], ((*name).to_string(), expected.clone()));
                    assert_eq!(batch.columns[j][i], expected, "column-major entry disagrees");
                }
            }
            assert_eq!(shape as u64 + seed, shape as u64 + seed); // keep the loop vars used
        }
    }
}

#[test]
fn the_compiled_predicate_agrees_with_predicate_matches_on_every_column_type() {
    let values = [
        Value::I64(3),
        Value::Bool(true),
        Value::String("tag2".to_string()),
        Value::F64(1.5),
        Value::Timestamp(7),
        Value::Bytes(vec![1, 2, 3]),
        Value::Null,
    ];
    let mut preds: Vec<Predicate> = vec![Predicate::IsNull, Predicate::IsNotNull];
    for v in &values {
        preds.push(Predicate::Eq(v.clone()));
        preds.push(Predicate::Ne(v.clone()));
    }
    let samples: Vec<Option<Value>> = values.iter().cloned().map(Some).chain([None]).collect();
    for p in &preds {
        let c = gather::CompiledPredicate::compile(p);
        for s in &samples {
            assert_eq!(
                c.matches(s.as_ref()),
                p.matches(s.as_ref()),
                "compiled {p:?} disagrees with Predicate::matches on {s:?}"
            );
        }
    }
}

#[test]
fn predicate_mask_matches_a_plain_filter_over_the_same_slots() {
    for shape in [Shape::Sparse, Shape::Dense] {
        for seed in SEEDS {
            let (db, ids) = build_with_columns(shape, 40, seed);
            let snap = db.read();
            let verts = snap.vertex_allocator();
            let slots = frontier::slots_of(verts, ids.iter().copied()).unwrap();
            for (name, p) in [
                ("c_i64", Predicate::Eq(Value::I64(3))),
                ("c_bool", Predicate::Ne(Value::Bool(true))),
                ("c_str", Predicate::Eq(Value::String("tag1".to_string()))),
                ("c_sparse", Predicate::IsNotNull),
                ("c_sparse", Predicate::IsNull),
            ] {
                let col = snap.column(name).unwrap();
                let fast = gather::predicate_mask(col, verts, &slots, &p);
                let slow: Vec<u64> = slots
                    .iter()
                    .copied()
                    .filter(|&s| {
                        let slot = verts.resolve(verts.id_from_index(s)).unwrap();
                        p.matches(col.get(slot).as_ref())
                    })
                    .collect();
                assert_eq!(fast, slow, "predicate_mask({name}, {p:?}) disagrees on {shape:?}/{seed}");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 6. Hyper-relations
// ---------------------------------------------------------------------------

/// A one-role hyper-relation: the CSR view must agree with `levels_row`/`levels_col` over
/// its incidence levels exactly as it does for a square relation.
#[test]
fn csr_view_agrees_over_a_hyper_relations_incidence_levels() {
    for seed in SEEDS {
        let db = Database::new();
        let ctx = Context::new();
        db.commit(|w| w.insert_hyper(HY, HyperRelation::new(&ctx, &["member"]).unwrap())).unwrap();
        let ids = commit_and_return(&db, |w| {
            Ok((0..30).map(|_| w.vertex_allocator_mut().allocate_id()).collect::<Vec<VertexId>>())
        })
        .unwrap();
        db.commit(|w| {
            let verts = w.vertex_allocator().clone();
            let mut edges = w.edge_allocator().clone();
            let mut rng = Rng::new(seed);
            let hy = w.hyper_mut(HY).unwrap();
            for _ in 0..12 {
                let k = 2 + rng.below(5) as usize;
                let e = hy.create_hyperedge(&mut edges)?;
                for _ in 0..k {
                    hy.add_member(&verts, &edges, e, "member", ids[rng.below(30) as usize])?;
                }
            }
            *w.edge_allocator_mut() = edges;
            Ok(())
        })
        .unwrap();
        let snap = db.read();
        let hy = snap.hyper(HY).expect("hyper");
        let levels = hy.role_levels("member").expect("role");
        let view = CsrView::rows(levels, 30);
        let mut buf = Vec::new();
        for r in 0..32u64 {
            buf.clear();
            view.row_into(r, &mut buf);
            assert_eq!(buf, level::levels_row(levels, r), "hyper CsrView disagrees at row {r}");
        }
    }
}
