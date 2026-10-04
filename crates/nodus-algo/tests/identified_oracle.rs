//! Oracle-differential tests for the `Identified` (side-table) expander arm
//! (`Expander::Tables`) and for the per-thread scratch pool behind `Query::expand`/`reach`.
//!
//! Same method as `read_path_oracle.rs`: the slot-frontier path against the still-live
//! `nodus_core::traversal` path over the same snapshot. `read_path_oracle.rs` covers the
//! `Structural` arm only; this file covers `Tables`, at a scale (10^5 vertices, 6 x 10^5
//! edges, parallel edges and self-loops included) where an O(|V|)-per-call cost would show.

use std::collections::HashSet;

use graphblas::Context;
use nodus_core::id::VertexId;
use nodus_core::level::CompactionPolicy;
use nodus_core::relation::{IdentifiedRelation, StructuralRelation};
use nodus_core::snapshot::{Database, Snapshot};
use nodus_core::traversal::{self, Direction, MaxHops, StructuralExpand};

use nodus_algo::frontier::{self, Expander, Scratch};
use nodus_algo::query::{fast_read_path, set_fast_read_path};
use nodus_algo::Query;

const REL: &str = "r";

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// An `Identified` relation over `n` vertices with `m` random edges (parallel edges and
/// self-loops arise naturally), in `commits` commits.
fn build_identified(n: u64, m: usize, seed: u64, commits: usize) -> (Database, Vec<VertexId>) {
    let db = Database::with_policy(CompactionPolicy::EveryCommit);
    let ctx = Context::new();
    db.commit(|w| w.insert_identified(REL, IdentifiedRelation::new(&ctx).unwrap())).unwrap();
    let mut ids = Vec::new();
    db.commit(|w| {
        ids = (0..n).map(|_| w.vertex_allocator_mut().allocate_id()).collect();
        Ok(())
    })
    .unwrap();
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let edges: Vec<(usize, usize)> =
        (0..m).map(|_| ((rng.next() % n) as usize, (rng.next() % n) as usize)).collect();
    for chunk in edges.chunks(m.div_ceil(commits)) {
        db.commit(|w| {
            let verts = w.vertex_allocator().clone();
            let mut eal = w.edge_allocator().clone();
            {
                let rel = w.identified_mut(REL).unwrap();
                for &(s, t) in chunk {
                    rel.add_edge(&verts, &mut eal, ids[s], ids[t])?;
                }
            }
            *w.edge_allocator_mut() = eal;
            Ok(())
        })
        .unwrap();
    }
    (db, ids)
}

fn as_ids(snap: &Snapshot, slots: &[u64]) -> HashSet<VertexId> {
    frontier::ids_of(snap.vertex_allocator(), slots).into_iter().collect()
}

fn check(snap: &Snapshot, ids: &[VertexId], seeds: &[usize], deep: bool) {
    let rel = snap.identified(REL).expect("relation");
    let verts = snap.vertex_allocator();
    let src_ids: Vec<VertexId> = seeds.iter().map(|&i| ids[i]).collect();
    let src = frontier::slots_of(verts, src_ids.iter().copied()).unwrap();
    let relations: [&dyn StructuralExpand; 1] = [rel];
    let mut scratch = Scratch::new();
    for dir in [Direction::Forward, Direction::Reverse] {
        let exp = Expander::lookup(snap, REL, dir).unwrap();
        let exps = std::slice::from_ref(&exp);
        let ks: &[usize] = if deep { &[0, 1, 2, 3] } else { &[0, 1, 2, 3, 5] };
        for &k in ks {
            let fast = frontier::k_hop_slots(exps, verts, &src, k, &mut scratch).unwrap();
            let slow = traversal::k_hop(rel, verts, &src_ids, k, dir).unwrap();
            assert_eq!(as_ids(snap, &fast), slow, "k_hop k={k} {dir:?}");
        }
        let fast = frontier::expand_slots(exps, verts, &src, &mut scratch).unwrap();
        let slow = traversal::expand_frontier(rel, verts, &src_ids.iter().copied().collect(), dir).unwrap();
        assert_eq!(as_ids(snap, &fast), slow, "expand {dir:?}");
        let maxes: &[MaxHops] = if deep {
            &[MaxHops::Bounded(2)]
        } else {
            &[MaxHops::Bounded(1), MaxHops::Bounded(3), MaxHops::Unbounded]
        };
        for min in [0usize, 1, 2] {
            for &max in maxes {
                let fast = frontier::reach_slots(exps, verts, &src, min, max, &mut scratch).unwrap();
                let slow = traversal::reach(&relations, verts, &src_ids, min, max, dir).unwrap();
                assert_eq!(as_ids(snap, &fast), slow, "reach min={min} max={max:?} {dir:?}");
            }
        }
    }
}

#[test]
fn tables_arm_agrees_with_traversal_small_shapes_and_seeds() {
    for seed in 0..25 {
        for (n, m, commits) in [(40u64, 20usize, 1usize), (40, 160, 1), (40, 400, 3), (8, 100, 2)] {
            let (db, ids) = build_identified(n, m, seed, commits);
            let snap = db.read();
            check(&snap, &ids, &[0, (n / 2) as usize, n as usize - 1], false);
        }
    }
}

#[test]
fn tables_arm_agrees_with_traversal_at_1e5_vertices() {
    let (db, ids) = build_identified(100_000, 600_000, 7, 2);
    let snap = db.read();
    check(&snap, &ids, &[0, 31_337, 99_999], true);
}

/// The pooled scratch must give the same answers as a fresh one whatever ran before it on this
/// thread: interleave a large dense-promoting closure, a tiny 1-hop, a different relation of a
/// different capacity, and an error, and compare `Query` (pooled) against the slow path.
#[test]
fn pooled_scratch_is_transparent_across_calls_sizes_and_errors() {
    let prev = fast_read_path();
    let (db_big, ids_big) = build_identified(30_000, 150_000, 3, 1);
    let (db_small, ids_small) = build_identified(20, 40, 4, 1);
    let ctx = Context::new();
    let sdb = Database::with_policy(CompactionPolicy::EveryCommit);
    sdb.commit(|w| w.insert_structural(REL, StructuralRelation::new(&ctx).unwrap())).unwrap();

    let run = |db: &Database, ids: &[VertexId], fast: bool, unbounded: bool| -> HashSet<VertexId> {
        set_fast_read_path(fast);
        let snap = db.read();
        let q = Query::from_vertices(&snap, ids[..2].iter().copied()).unwrap();
        let q = if unbounded {
            q.reach(&[REL], 1, MaxHops::Unbounded, Direction::Forward).unwrap()
        } else {
            q.expand(REL, Direction::Forward).unwrap()
        };
        q.vertices().iter().copied().collect()
    };
    for round in 0..4 {
        for (db, ids) in [(&db_big, &ids_big), (&db_small, &ids_small), (&db_big, &ids_big)] {
            for unbounded in [true, false, true] {
                assert_eq!(run(db, ids, true, unbounded), run(db, ids, false, unbounded), "round {round}");
            }
        }
        // An unknown relation errors before/while building; the pool must survive it.
        set_fast_read_path(true);
        let snap = db_small.read();
        assert!(Query::from_vertices(&snap, ids_small[..1].iter().copied())
            .unwrap()
            .expand("missing", Direction::Forward)
            .is_err());
    }
    set_fast_read_path(prev);
}
