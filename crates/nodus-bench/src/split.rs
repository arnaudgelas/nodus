//! Task item 3: the **matrix / gather split** per query class.
//!
//! `docs/design/02-data-model.md` §6 says gather's time is "reported separately from matrix
//! time; simple queries are expected to be gather-bound and the plan says so rather than
//! hiding it". D-24's "gather-bound workloads" option (`06-concurrency-v1.md` §6) and the
//! S-05 finding both hang on which classes actually are. This module measures it.
//!
//! # What counts as which
//!
//! - **Matrix / topology work**: producing raw `u64` slot indices out of the level list —
//!   `level::levels_row` (a newest-wins k-way merge over the levels' own `Ap/Ai` arrays,
//!   pure Rust per D-33'') and `level::levels_col` (the same over the D-08 transposes, or a
//!   per-level `mxv` when the cache is off). Nothing is turned into an id and nothing typed
//!   is built.
//! - **Gather / materialisation**: everything the public API does on top of those slots —
//!   `SlotAllocator::id` per slot, the `Vec<VertexId>`/`Vec<Value>` that gets returned,
//!   frontier set bookkeeping, `Column::get` per slot.
//!
//! Both halves are timed by running the *same* work twice: once stopping after the slot
//! indices, once going all the way. The difference is the gather half. That is a real
//! subtraction of two measured times, not a model — its cost is that the topology half is
//! counted in both, so the split is reported as (topology, total) and the gather share is
//! `1 - topology/total`.
//!
//! **Both loops are warmed before either is timed.** Without that the loop that runs first
//! pays every cache miss and the split inverts: an early version measured a 1-hop topology
//! read at 387 ns and the full call that contains it at 184 ns, purely from ordering. The
//! warm-up pass below is not a nicety.

use crate::build::{Kind, REL};
use nodus_core::{level, Column, Snapshot, Value, VertexId};
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// One query class's split.
#[derive(Debug, Clone)]
pub struct Split {
    /// Class name, as it appears in the report.
    pub class: &'static str,
    /// Calls timed.
    pub calls: u32,
    /// Mean total time per call.
    pub total: Duration,
    /// Mean time per call spent producing raw slot indices.
    pub topology: Duration,
    /// Result size (mean), so a fast class is not mistaken for an empty one.
    pub result_size: f64,
}

impl Split {
    /// Share of the total spent outside the topology read.
    pub fn gather_fraction(&self) -> f64 {
        let t = self.total.as_secs_f64();
        if t <= 0.0 {
            0.0
        } else {
            (1.0 - self.topology.as_secs_f64() / t).clamp(0.0, 1.0)
        }
    }

    /// Whether this class is gather-bound on this evidence (more than half its time is
    /// outside the topology read).
    pub fn gather_bound(&self) -> bool {
        self.gather_fraction() > 0.5
    }
}

fn mean(d: Duration, n: u32) -> Duration {
    d.checked_div(n.max(1)).unwrap_or_default()
}

/// Probe vertices: `calls` slots spread evenly across the vertex space, so the sample is not
/// concentrated in one region of the CSR.
fn probes(n_vertices: u64, calls: u32) -> Vec<u64> {
    let stride = (n_vertices / calls as u64).max(1);
    (0..calls as u64).map(|i| (i * stride) % n_vertices).collect()
}

/// 1-hop out-neighbours of a `Structural` relation.
pub fn one_hop(snap: &Snapshot, calls: u32) -> Split {
    let rel = snap.structural(REL).expect("structural relation");
    let verts = snap.vertex_allocator();
    let levels = rel.levels();
    let ps = probes(verts.gens().len() as u64, calls);

    // Warm both halves before timing either (see the module doc).
    for &p in &ps {
        std::hint::black_box(level::levels_row(levels, p));
        std::hint::black_box(rel.neighbours_out(verts, verts.id_from_index(p)).expect("neighbours_out"));
    }

    let mut topo = Duration::ZERO;
    let mut size = 0usize;
    for &p in &ps {
        let t = Instant::now();
        let row = level::levels_row(levels, p);
        topo += t.elapsed();
        size += row.len();
        std::hint::black_box(row);
    }

    let mut total = Duration::ZERO;
    for &p in &ps {
        let id = verts.id_from_index(p);
        let t = Instant::now();
        let ns = rel.neighbours_out(verts, id).expect("neighbours_out");
        total += t.elapsed();
        std::hint::black_box(ns);
    }

    Split {
        class: "1_hop_neighbours",
        calls,
        total: mean(total, calls),
        topology: mean(topo, calls),
        result_size: size as f64 / calls as f64,
    }
}

/// Reverse neighbours — the D-08 path (`levels_col` over the cached transposes).
///
/// Transposes are built before timing starts, so this measures the steady-state reverse
/// read, not the one-time build.
pub fn reverse_neighbours(snap: &Snapshot, calls: u32) -> Split {
    let rel = snap.structural(REL).expect("structural relation");
    let verts = snap.vertex_allocator();
    let levels = rel.levels();
    let ps = probes(verts.gens().len() as u64, calls);

    // Warm the D-08 cache and both halves (see the module doc).
    for &p in &ps {
        std::hint::black_box(level::levels_col(levels, p, snap.guard()).expect("levels_col"));
        std::hint::black_box(rel.neighbours_in(verts, verts.id_from_index(p)).expect("neighbours_in"));
    }

    let mut topo = Duration::ZERO;
    let mut size = 0usize;
    for &p in &ps {
        let t = Instant::now();
        let col = level::levels_col(levels, p, snap.guard()).expect("levels_col");
        topo += t.elapsed();
        size += col.len();
        std::hint::black_box(col);
    }

    let mut total = Duration::ZERO;
    for &p in &ps {
        let id = verts.id_from_index(p);
        let t = Instant::now();
        let ns = rel.neighbours_in(verts, id).expect("neighbours_in");
        total += t.elapsed();
        std::hint::black_box(ns);
    }

    Split {
        class: "reverse_neighbours_d08",
        calls,
        total: mean(total, calls),
        topology: mean(topo, calls),
        result_size: size as f64 / calls as f64,
    }
}

/// BFS-style traversal: a 3-hop masked expansion from each probe.
///
/// The topology half runs the identical expansion over raw slots with a `Vec<bool>` visited
/// mask; the full half runs it over `VertexId`s with a `HashSet`, which is what
/// `nodus_core::traversal::k_hop` does.
pub fn bfs(snap: &Snapshot, calls: u32, hops: usize) -> Split {
    let rel = snap.structural(REL).expect("structural relation");
    let verts = snap.vertex_allocator();
    let levels = rel.levels();
    let n = verts.gens().len() as u64;
    let ps = probes(n, calls);

    // Warm both halves (see the module doc).
    for &p in &ps {
        std::hint::black_box(level::levels_row(levels, p));
        std::hint::black_box(
            nodus_core::k_hop(rel, verts, &[verts.id_from_index(p)], hops, nodus_core::Direction::Forward)
                .expect("k_hop"),
        );
    }

    let mut topo = Duration::ZERO;
    let mut size = 0usize;
    let mut seen = vec![false; n as usize];
    for &p in &ps {
        seen.iter_mut().for_each(|s| *s = false);
        let t = Instant::now();
        let mut frontier = vec![p];
        seen[p as usize] = true;
        let mut reached = 0usize;
        for _ in 0..hops {
            let mut next = Vec::new();
            for &v in &frontier {
                for w in level::levels_row(levels, v) {
                    if !seen[w as usize] {
                        seen[w as usize] = true;
                        next.push(w);
                    }
                }
            }
            reached += next.len();
            if next.is_empty() {
                break;
            }
            frontier = next;
        }
        topo += t.elapsed();
        size += reached;
        std::hint::black_box(&frontier);
    }

    let mut total = Duration::ZERO;
    for &p in &ps {
        let id = verts.id_from_index(p);
        let t = Instant::now();
        let reached = nodus_core::k_hop(rel, verts, &[id], hops, nodus_core::Direction::Forward).expect("k_hop");
        total += t.elapsed();
        std::hint::black_box(reached);
    }

    Split {
        class: "bfs_3_hop",
        calls,
        total: mean(total, calls),
        topology: mean(topo, calls),
        result_size: size as f64 / calls as f64,
    }
}

/// Co-membership on a hyper-backed relation: the vertices sharing a hyperedge with the
/// probe, via one row read (incident hyperedges) plus one column read per hyperedge.
pub fn comembership(snap: &Snapshot, kind: Kind, calls: u32) -> Split {
    let rel = snap.hyper(REL).expect("hyper relation");
    let verts = snap.vertex_allocator();
    let role = kind.roles()[0];
    let levels = rel.role_levels(role).expect("role");
    let ps = probes(verts.gens().len() as u64, calls);

    // Warm the D-08 cache and the rows actually probed, so the timing is steady-state.
    for &p in &ps {
        for e in level::levels_row(levels, p) {
            std::hint::black_box(level::levels_col(levels, e, snap.guard()).expect("levels_col"));
        }
    }

    let mut topo = Duration::ZERO;
    let mut total = Duration::ZERO;
    let mut size = 0usize;
    for &p in &ps {
        let t = Instant::now();
        let incident = level::levels_row(levels, p);
        let mut slots: Vec<u64> = Vec::new();
        for e in &incident {
            slots.extend(level::levels_col(levels, *e, snap.guard()).expect("levels_col"));
        }
        topo += t.elapsed();

        // The gather half: slots -> deduplicated ids.
        let set: HashSet<VertexId> = slots.iter().map(|&s| verts.id_from_index(s)).collect();
        total += t.elapsed();
        size += set.len();
        std::hint::black_box(set);
    }

    Split {
        class: "co_membership",
        calls,
        total: mean(total, calls),
        topology: mean(topo, calls),
        result_size: size as f64 / calls as f64,
    }
}

/// Property gather: 1-hop neighbours, then one `I64` column value per neighbour.
pub fn property_gather(snap: &Snapshot, column: &Column, calls: u32) -> Split {
    let rel = snap.structural(REL).expect("structural relation");
    let verts = snap.vertex_allocator();
    let levels = rel.levels();
    let ps = probes(verts.gens().len() as u64, calls);

    for &p in &ps {
        for w in level::levels_row(levels, p) {
            std::hint::black_box(column.get(verts.resolve(verts.id_from_index(w)).expect("live slot")));
        }
    }

    let mut topo = Duration::ZERO;
    let mut total = Duration::ZERO;
    let mut size = 0usize;
    for &p in &ps {
        let t = Instant::now();
        let row = level::levels_row(levels, p);
        topo += t.elapsed();

        // The gather half: slot index -> id -> validated slot -> typed value. `Slot` is not
        // publicly constructible from a raw index (by design — see `Slot::from_index`), so
        // the id round-trip below *is* the public gather path, not a detour around one.
        let mut vals: Vec<Option<Value>> = Vec::with_capacity(row.len());
        for &w in &row {
            let slot = verts.resolve(verts.id_from_index(w)).expect("live slot");
            vals.push(column.get(slot));
        }
        total += t.elapsed();
        size += vals.len();
        std::hint::black_box(vals);
    }

    Split {
        class: "property_gather",
        calls,
        total: mean(total, calls),
        topology: mean(topo, calls),
        result_size: size as f64 / calls as f64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build;
    use crate::gen;
    use nodus_core::CompactionPolicy;

    #[test]
    fn every_class_reports_a_split_with_a_non_empty_result() {
        let g = gen::erdos_renyi(2_000, 20_000, 1);
        let (db, _) = build::build_binary(CompactionPolicy::EveryCommit, Kind::Structural, &g, 1).unwrap();
        let snap = db.read();

        let mut col = Column::new();
        for i in 0..2_000u64 {
            col.set_at_index(i, Value::I64(i as i64));
        }

        let splits = vec![
            one_hop(&snap, 64),
            reverse_neighbours(&snap, 64),
            bfs(&snap, 8, 3),
            property_gather(&snap, &col, 64),
        ];
        for s in &splits {
            assert!(s.result_size > 0.0, "{} returned nothing", s.class);
            assert!(s.total > Duration::ZERO, "{} took no time", s.class);
            assert!((0.0..=1.0).contains(&s.gather_fraction()), "{} fraction out of range", s.class);
        }
    }

    #[test]
    fn co_membership_splits_on_a_two_role_incidence_relation() {
        let g = gen::erdos_renyi(2_000, 20_000, 2);
        let (db, _) = build::build_binary(CompactionPolicy::EveryCommit, Kind::Incidence, &g, 1).unwrap();
        let snap = db.read();
        let s = comembership(&snap, Kind::Incidence, 32);
        assert!(s.result_size > 0.0);
        assert!(s.total >= s.topology, "total must include the topology half");
    }
}
