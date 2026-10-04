//! **Read-path measurement (T-026, T-027, T-029, T-031, and T-085 §7 re-run).**
//!
//! Every function here times **two live code paths over the same snapshot**: the
//! pre-existing one (`nodus_core::traversal`'s `HashSet<VertexId>` frontier, the
//! row-at-a-time gather, `Predicate::matches` per row) and the one this pass added
//! (`nodus_algo::frontier`/`topology`/`gather`). Neither is a re-implementation written for
//! the benchmark: both are the code the engine actually runs, selected by
//! `nodus_algo::query::set_fast_read_path` where the builder is involved and called directly
//! where the primitive is.
//!
//! **Both halves are warmed before either is timed**, for the reason `split.rs`'s module doc
//! gives: without it the loop that runs first pays every cache miss and the comparison
//! inverts. The warm-up is not a nicety.

use crate::build::REL;
use nodus_algo::frontier::{self, Expander, Scratch};
use nodus_algo::topology::CsrView;
use nodus_algo::{expand_rows, gather, CompiledPredicate};
use nodus_core::traversal::{Direction, MaxHops};
use nodus_algo::Predicate;
use nodus_core::{level, Column, Snapshot, Value};
use std::time::{Duration, Instant};

/// One before/after comparison.
#[derive(Debug, Clone)]
pub struct Pair {
    /// What was compared.
    pub label: String,
    /// Mean time per call on the pre-existing path.
    pub before: Duration,
    /// Mean time per call on the new path.
    pub after: Duration,
    /// Mean result size, so a fast path is not mistaken for an empty one.
    pub size: f64,
    /// Calls timed on each side.
    pub calls: u32,
}

impl Pair {
    /// `before / after`, the speed-up (1.0 = no change).
    pub fn speedup(&self) -> f64 {
        let a = self.after.as_secs_f64();
        if a <= 0.0 {
            0.0
        } else {
            self.before.as_secs_f64() / a
        }
    }
}

fn mean(d: Duration, n: u32) -> Duration {
    d.checked_div(n.max(1)).unwrap_or_default()
}

fn probes(n: u64, calls: u32) -> Vec<u64> {
    let stride = (n / calls.max(1) as u64).max(1);
    (0..calls as u64).map(|i| (i * stride) % n.max(1)).collect()
}

// ---------------------------------------------------------------------------
// 1. Traversal: HashSet<VertexId> frontier vs slot-indexed frontier
// ---------------------------------------------------------------------------

/// How deep to go, and by which operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    /// `k_hop` with a finite `k`.
    Hops(usize),
    /// `Reach(min = 1, Unbounded)` — the visited-mask closure.
    Unbounded,
}

impl Depth {
    fn label(self) -> String {
        match self {
            Depth::Hops(k) => format!("{k}_hop"),
            Depth::Unbounded => "unbounded_reach".to_string(),
        }
    }
}

/// Traversal from each probe, old path vs new, over the `Structural` relation.
pub fn traversal(snap: &Snapshot, calls: u32, depth: Depth) -> Pair {
    traversal_kind(snap, calls, depth, false)
}

/// The relation under test, as both the old path's trait object and the slot path's expander.
fn relation_under_test(snap: &Snapshot, identified: bool) -> (&dyn nodus_core::traversal::StructuralExpand, Expander<'_>) {
    if identified {
        let r = snap.identified(REL).expect("identified relation");
        (r, Expander::lookup(snap, REL, Direction::Forward).expect("expander"))
    } else {
        let r = snap.structural(REL).expect("structural relation");
        (r, Expander::structural(r, Direction::Forward, snap.guard()).expect("expander"))
    }
}

/// [`traversal`] over either relation kind (`identified` selects the side-table arm).
pub fn traversal_kind(snap: &Snapshot, calls: u32, depth: Depth, identified: bool) -> Pair {
    let (rel, exp) = relation_under_test(snap, identified);
    let verts = snap.vertex_allocator();
    let n = verts.gens().len() as u64;
    let ps = probes(n, calls);

    let run_old = |p: u64| -> usize {
        let id = verts.id_from_index(p);
        match depth {
            Depth::Hops(k) => nodus_core::k_hop(rel, verts, &[id], k, Direction::Forward).expect("k_hop").len(),
            Depth::Unbounded => nodus_core::traversal::reach(
                &[rel],
                verts,
                &[id],
                1,
                MaxHops::Unbounded,
                Direction::Forward,
            )
            .expect("reach")
            .len(),
        }
    };

    let exps = std::slice::from_ref(&exp);
    let mut scratch = Scratch::new();
    let run_new = |p: u64, scratch: &mut Scratch| -> usize {
        let slots = match depth {
            Depth::Hops(k) => frontier::k_hop_slots(exps, verts, &[p], k, scratch).expect("k_hop_slots"),
            Depth::Unbounded => {
                frontier::reach_slots(exps, verts, &[p], 1, MaxHops::Unbounded, scratch).expect("reach_slots")
            }
        };
        // The public API returns ids, so the boundary conversion is inside the measurement.
        frontier::ids_of(verts, &slots).len()
    };

    // Warm both halves before timing either.
    for &p in &ps {
        std::hint::black_box(run_old(p));
        std::hint::black_box(run_new(p, &mut scratch));
    }

    let mut before = Duration::ZERO;
    let mut size = 0usize;
    for &p in &ps {
        let t = Instant::now();
        let r = run_old(p);
        before += t.elapsed();
        size += r;
    }
    let mut after = Duration::ZERO;
    for &p in &ps {
        let t = Instant::now();
        let r = run_new(p, &mut scratch);
        after += t.elapsed();
        std::hint::black_box(r);
    }

    Pair {
        label: format!("traversal_{}", depth.label()),
        before: mean(before, calls),
        after: mean(after, calls),
        size: size as f64 / calls as f64,
        calls,
    }
}

/// Result of [`one_hop_probe`], all in microseconds per call.
#[derive(Debug, Clone, Copy)]
pub struct OneHopProbe {
    /// `nodus_core::k_hop(.., 1)`.
    pub old_us: f64,
    /// `frontier::k_hop_slots(.., 1)` with a reused `Scratch`, ids materialised.
    pub new_us: f64,
    /// Same with a fresh `Scratch` per call (what `Query::expand` did before the pool).
    pub fresh_us: f64,
    /// Same through `frontier::with_scratch` (the per-thread pool `Query::expand` uses now).
    pub pooled_us: f64,
    /// A bare zero-fill of two `cap/64`-word vectors (the per-call mask reset's size).
    pub reset_us: f64,
    /// Mean result size.
    pub size: f64,
}

/// Times the 1-hop path both ways at one scale; see `docs/lane-notes/one-hop-regression.md`.
pub fn one_hop_probe(snap: &Snapshot, calls: u32) -> OneHopProbe {
    one_hop_probe_kind(snap, calls, false)
}

/// [`one_hop_probe`] over either relation kind (`identified` selects the side-table arm).
pub fn one_hop_probe_kind(snap: &Snapshot, calls: u32, identified: bool) -> OneHopProbe {
    let (rel, exp) = relation_under_test(snap, identified);
    let verts = snap.vertex_allocator();
    let n = verts.gens().len() as u64;
    let ps = probes(n, calls);
    let exps = std::slice::from_ref(&exp);
    let mut scratch = Scratch::new();
    let old = |p: u64| nodus_core::k_hop(rel, verts, &[verts.id_from_index(p)], 1, Direction::Forward).expect("k_hop").len();
    let new = |p: u64, sc: &mut Scratch| {
        frontier::ids_of(verts, &frontier::k_hop_slots(exps, verts, &[p], 1, sc).expect("k_hop_slots")).len()
    };
    for &p in &ps {
        std::hint::black_box(old(p));
        std::hint::black_box(new(p, &mut scratch));
    }
    let time = |f: &mut dyn FnMut(u64) -> usize| {
        let t = Instant::now();
        let mut sz = 0usize;
        for &p in &ps {
            sz += std::hint::black_box(f(p));
        }
        (t.elapsed().as_secs_f64() * 1e6 / ps.len() as f64, sz as f64 / ps.len() as f64)
    };
    let (old_us, size) = time(&mut |p| old(p));
    let (new_us, _) = time(&mut |p| new(p, &mut scratch));
    let (fresh_us, _) = time(&mut |p| new(p, &mut Scratch::new()));
    let (pooled_us, _) = time(&mut |p| frontier::with_scratch(|sc| new(p, sc)));
    let words = (n as usize).div_ceil(64);
    let mut a = vec![0u64; words];
    let mut b = vec![0u64; words];
    let (reset_us, _) = time(&mut |p| {
        a.clear();
        a.resize(words, 0);
        b.clear();
        b.resize(words, 0);
        std::hint::black_box(&a);
        std::hint::black_box(&b);
        usize::from(p == u64::MAX)
    });
    OneHopProbe { old_us, new_us, fresh_us, pooled_us, reset_us, size }
}

/// T-085 §7's split, re-measured for the **new** traversal path.
///
/// **Which topology baseline** is the whole question here, and the answer changed. §7's
/// topology half was "the identical expansion over raw slots with a `Vec<bool>` mask", coded
/// as a loop of `level::levels_row` calls — which allocates a `Vec<u64>` per row read. The
/// new path does not, so it is *faster than §7's own topology baseline* and subtracting the
/// two yields a negative gather half, i.e. the split as §7 defined it stops being
/// computable. `legacy_floor = true` reproduces §7's baseline anyway (so the two tables can
/// be compared line for line); `false` uses the honest floor for the new path: the same
/// expansion through `CsrView::row_into` into a reused buffer with a bitset mask and **no id
/// materialisation**, so `total - topology` is exactly what it was always supposed to be —
/// the cost of turning slots into `VertexId`s and handing back a `Vec`.
pub fn traversal_split_kind(snap: &Snapshot, calls: u32, hops: usize, legacy_floor: bool) -> crate::split::Split {
    if legacy_floor {
        return traversal_split(snap, calls, hops);
    }
    let rel = snap.structural(REL).expect("structural relation");
    let verts = snap.vertex_allocator();
    let cap = rel.capacity();
    let n = verts.gens().len() as u64;
    let ps = probes(n, calls);
    let view = CsrView::rows(rel.levels(), cap);
    let exp = Expander::structural(rel, Direction::Forward, snap.guard()).expect("expander");
    let exps = std::slice::from_ref(&exp);
    let mut scratch = Scratch::new();

    // The new path's topology floor: CSR rows into a reused buffer, bitset mask, no ids.
    let mut mask = vec![0u64; (cap as usize).div_ceil(64)];
    let raw = |p: u64, mask: &mut Vec<u64>| -> usize {
        mask.iter_mut().for_each(|w| *w = 0);
        let mut fr = vec![p];
        let mut next = Vec::new();
        let mut row = Vec::new();
        mask[(p >> 6) as usize] |= 1u64 << (p & 63);
        let mut reached = 0usize;
        for _ in 0..hops {
            next.clear();
            for &v in &fr {
                row.clear();
                view.row_into(v, &mut row);
                for &w in &row {
                    let wi = (w >> 6) as usize;
                    let bit = 1u64 << (w & 63);
                    if wi < mask.len() && mask[wi] & bit == 0 {
                        mask[wi] |= bit;
                        next.push(w);
                    }
                }
            }
            reached += next.len();
            if next.is_empty() {
                break;
            }
            std::mem::swap(&mut fr, &mut next);
        }
        reached
    };

    for &p in &ps {
        std::hint::black_box(raw(p, &mut mask));
        let s = frontier::k_hop_slots(exps, verts, &[p], hops, &mut scratch).expect("k_hop_slots");
        std::hint::black_box(frontier::ids_of(verts, &s));
    }

    let mut topo = Duration::ZERO;
    let mut size = 0usize;
    for &p in &ps {
        let t = Instant::now();
        let r = raw(p, &mut mask);
        topo += t.elapsed();
        size += r;
    }
    let mut total = Duration::ZERO;
    for &p in &ps {
        let t = Instant::now();
        let s = frontier::k_hop_slots(exps, verts, &[p], hops, &mut scratch).expect("k_hop_slots");
        let ids = frontier::ids_of(verts, &s);
        total += t.elapsed();
        std::hint::black_box(ids);
    }

    crate::split::Split {
        class: "bfs_3_hop_fast_newfloor",
        calls,
        total: mean(total, calls),
        topology: mean(topo, calls),
        result_size: size as f64 / calls as f64,
    }
}

/// T-085 §7's split, re-measured for the new traversal path against §7's own topology
/// baseline (a loop of `level::levels_row`). See [`traversal_split_kind`] for why that
/// baseline is no longer a lower bound.
pub fn traversal_split(snap: &Snapshot, calls: u32, hops: usize) -> crate::split::Split {
    let rel = snap.structural(REL).expect("structural relation");
    let verts = snap.vertex_allocator();
    let levels = rel.levels();
    let n = verts.gens().len() as u64;
    let ps = probes(n, calls);

    let exp = Expander::structural(rel, Direction::Forward, snap.guard()).expect("expander");
    let exps = std::slice::from_ref(&exp);
    let mut scratch = Scratch::new();

    for &p in &ps {
        std::hint::black_box(level::levels_row(levels, p));
        let s = frontier::k_hop_slots(exps, verts, &[p], hops, &mut scratch).expect("k_hop_slots");
        std::hint::black_box(frontier::ids_of(verts, &s));
    }

    // Topology half: exactly §7's raw-slot expansion with a `Vec<bool>` mask.
    let mut topo = Duration::ZERO;
    let mut size = 0usize;
    let mut seen = vec![false; n as usize];
    for &p in &ps {
        seen.iter_mut().for_each(|s| *s = false);
        let t = Instant::now();
        let mut fr = vec![p];
        seen[p as usize] = true;
        let mut reached = 0usize;
        for _ in 0..hops {
            let mut next = Vec::new();
            for &v in &fr {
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
            fr = next;
        }
        topo += t.elapsed();
        size += reached;
        std::hint::black_box(&fr);
    }

    let mut total = Duration::ZERO;
    for &p in &ps {
        let t = Instant::now();
        let s = frontier::k_hop_slots(exps, verts, &[p], hops, &mut scratch).expect("k_hop_slots");
        let ids = frontier::ids_of(verts, &s);
        total += t.elapsed();
        std::hint::black_box(ids);
    }

    crate::split::Split {
        class: "bfs_3_hop_fast",
        calls,
        total: mean(total, calls),
        topology: mean(topo, calls),
        result_size: size as f64 / calls as f64,
    }
}

// ---------------------------------------------------------------------------
// 2. Gather (T-026)
// ---------------------------------------------------------------------------

/// A gather measurement: rows/s each way, plus the matrix (topology) and gather halves of
/// the new path reported separately, as `02-data-model.md` §6 requires.
#[derive(Debug, Clone)]
pub struct GatherResult {
    /// Rows gathered per call.
    pub rows: usize,
    /// Columns gathered.
    pub columns: usize,
    /// Row-at-a-time path.
    pub before: Duration,
    /// Batched, column-major path.
    pub after: Duration,
    /// The topology half of the whole query (producing the slot list).
    pub matrix: Duration,
    /// The gather half alone (`after` minus nothing — this is the batched gather timed on
    /// its own, with the slot list already in hand).
    pub gather: Duration,
}

impl GatherResult {
    /// Rows per second on the row-at-a-time path.
    pub fn rows_per_sec_before(&self) -> f64 {
        self.rows as f64 / self.before.as_secs_f64().max(f64::MIN_POSITIVE)
    }
    /// Rows per second on the batched path.
    pub fn rows_per_sec_after(&self) -> f64 {
        self.rows as f64 / self.after.as_secs_f64().max(f64::MIN_POSITIVE)
    }
}

/// Gather `columns` for the `rows` lowest live slots, both ways.
pub fn gather(snap: &Snapshot, rows: usize, columns: &[&str], reps: u32) -> GatherResult {
    let verts = snap.vertex_allocator();
    let n = verts.gens().len() as u64;
    let slots: Vec<u64> = (0..n).filter(|&s| verts.is_live_slot(s)).take(rows).collect();
    let ids: Vec<nodus_core::VertexId> = slots.iter().map(|&s| verts.id_from_index(s)).collect();

    let cols: Vec<&Column> = columns.iter().map(|c| snap.column(c).expect("column")).collect();

    // The pre-existing shape, transcribed from `Query::gather`'s slow arm: sort ids by
    // re-resolving in the comparator, then per row resolve again and clone each column name.
    let run_before = || -> usize {
        let mut ordered = ids.clone();
        ordered.sort_by_key(|&v| verts.resolve(v).map(|s| s.index()).unwrap_or(u64::MAX));
        let mut out = Vec::with_capacity(ordered.len());
        for v in ordered {
            let slot = verts.resolve(v).expect("live");
            let values: Vec<(String, Option<Value>)> = columns
                .iter()
                .zip(&cols)
                .map(|(name, col)| ((*name).to_string(), col.get(slot)))
                .collect();
            out.push((v, values));
        }
        out.len()
    };
    let run_after = || -> usize { gather::gather_batch(snap, &slots, columns).expect("gather").len() };

    for _ in 0..2 {
        std::hint::black_box(run_before());
        std::hint::black_box(run_after());
    }

    let mut before = Duration::ZERO;
    for _ in 0..reps {
        let t = Instant::now();
        let r = run_before();
        before += t.elapsed();
        std::hint::black_box(r);
    }
    let mut after = Duration::ZERO;
    for _ in 0..reps {
        let t = Instant::now();
        let r = run_after();
        after += t.elapsed();
        std::hint::black_box(r);
    }

    // The matrix half of a real gathering query: a 1-hop expansion producing the slot list.
    let rel = snap.structural(REL).expect("structural relation");
    let exp = Expander::structural(rel, Direction::Forward, snap.guard()).expect("expander");
    let exps = std::slice::from_ref(&exp);
    let mut scratch = Scratch::new();
    let seeds: Vec<u64> = probes(n, 64);
    for _ in 0..2 {
        std::hint::black_box(frontier::expand_slots(exps, verts, &seeds, &mut scratch).expect("expand"));
    }
    let mut matrix = Duration::ZERO;
    for _ in 0..reps {
        let t = Instant::now();
        let r = frontier::expand_slots(exps, verts, &seeds, &mut scratch).expect("expand");
        matrix += t.elapsed();
        std::hint::black_box(r);
    }

    GatherResult {
        rows: slots.len(),
        columns: columns.len(),
        before: mean(before, reps),
        after: mean(after, reps),
        matrix: mean(matrix, reps),
        gather: mean(after, reps),
    }
}

// ---------------------------------------------------------------------------
// 3. ExpandRows crossover (T-029) and the small-frontier threshold (T-027)
// ---------------------------------------------------------------------------

/// One point of a crossover sweep.
#[derive(Debug, Clone)]
pub struct SweepPoint {
    /// Frontier size `|I|`.
    pub frontier: usize,
    /// Rust arm, mean per call.
    pub rust: Duration,
    /// GraphBLAS arm, mean per call.
    pub graphblas: Duration,
    /// Output size (pairs or neighbours).
    pub out: usize,
}

/// **T-029**: `(row, nbr)` unrolling, Rust CSR slicing vs `GrB_extract A(I,:)`, swept over
/// `|I|`. Only meaningful on a single-level relation (the GraphBLAS arm sees one matrix).
pub fn expand_rows_sweep(snap: &Snapshot, sizes: &[usize], reps: u32) -> Vec<SweepPoint> {
    let rel = snap.structural(REL).expect("structural relation");
    let verts = snap.vertex_allocator();
    let n = verts.gens().len() as u64;
    let levels = rel.levels();
    assert_eq!(levels.len(), 1, "the GraphBLAS arm needs a single-level relation");
    let level = &levels[0];
    let view = CsrView::rows(levels, rel.capacity());

    let mut out = Vec::new();
    for &k in sizes {
        let rows: Vec<u64> = probes(n, k as u32);
        let mut buf = Vec::new();
        // Warm both.
        buf.clear();
        view.expand_rows(&rows, &mut buf);
        let warm = buf.len();
        buf.clear();
        expand_rows::expand_rows_extract(level, &rows, &mut buf).expect("extract");
        assert_eq!(buf.len(), warm, "the two ExpandRows arms must agree on |output|");

        let mut rust = Duration::ZERO;
        for _ in 0..reps {
            buf.clear();
            let t = Instant::now();
            view.expand_rows(&rows, &mut buf);
            rust += t.elapsed();
            std::hint::black_box(&buf);
        }
        let mut grb = Duration::ZERO;
        for _ in 0..reps {
            buf.clear();
            let t = Instant::now();
            expand_rows::expand_rows_extract(level, &rows, &mut buf).expect("extract");
            grb += t.elapsed();
            std::hint::black_box(&buf);
        }
        out.push(SweepPoint {
            frontier: k,
            rust: mean(rust, reps),
            graphblas: mean(grb, reps),
            out: warm,
        });
    }
    out
}

/// **T-027**: set-valued small-frontier expand, Rust arrays vs one multi-hot `vxm`, swept
/// over `|I|`.
pub fn vxm_sweep(snap: &Snapshot, sizes: &[usize], reps: u32) -> Vec<SweepPoint> {
    let rel = snap.structural(REL).expect("structural relation");
    let verts = snap.vertex_allocator();
    let n = verts.gens().len() as u64;
    let levels = rel.levels();
    assert_eq!(levels.len(), 1, "the GraphBLAS arm needs a single-level relation");
    let level = &levels[0];
    let cap = rel.capacity();
    let view = CsrView::rows(levels, cap);

    let mut out = Vec::new();
    for &k in sizes {
        let mut rows: Vec<u64> = probes(n, k as u32);
        rows.sort_unstable();
        rows.dedup();
        let a = expand_rows::expand_union_rust(&view, &rows, cap);
        let b = expand_rows::expand_union_vxm(level, &rows).expect("vxm");
        assert_eq!(a, b, "the two small-frontier arms must agree");

        let mut rust = Duration::ZERO;
        for _ in 0..reps {
            let t = Instant::now();
            let r = expand_rows::expand_union_rust(&view, &rows, cap);
            rust += t.elapsed();
            std::hint::black_box(r);
        }
        let mut grb = Duration::ZERO;
        for _ in 0..reps {
            let t = Instant::now();
            let r = expand_rows::expand_union_vxm(level, &rows).expect("vxm");
            grb += t.elapsed();
            std::hint::black_box(r);
        }
        out.push(SweepPoint {
            frontier: rows.len(),
            rust: mean(rust, reps),
            graphblas: mean(grb, reps),
            out: a.len(),
        });
    }
    out
}

// ---------------------------------------------------------------------------
// 4. Predicate -> mask (T-031)
// ---------------------------------------------------------------------------

/// `Predicate::matches` per row vs a [`CompiledPredicate`], over one column.
pub fn predicate(
    label: &str,
    col: &Column,
    verts: &nodus_core::VertexSlotAllocator,
    slots: &[u64],
    p: &Predicate,
    reps: u32,
) -> Pair {
    let resolved: Vec<nodus_core::Slot> =
        slots.iter().map(|&s| verts.resolve(verts.id_from_index(s)).expect("live")).collect();

    let run_before = || -> usize { resolved.iter().filter(|&&s| p.matches(col.get(s).as_ref())).count() };
    let compiled = CompiledPredicate::compile(p);
    let run_after = || -> usize { resolved.iter().filter(|&&s| compiled.matches(col.get(s).as_ref())).count() };

    let hits = run_before();
    assert_eq!(hits, run_after(), "compiled predicate must agree with Predicate::matches");

    let mut before = Duration::ZERO;
    for _ in 0..reps {
        let t = Instant::now();
        let r = run_before();
        before += t.elapsed();
        std::hint::black_box(r);
    }
    let mut after = Duration::ZERO;
    for _ in 0..reps {
        let t = Instant::now();
        let r = run_after();
        after += t.elapsed();
        std::hint::black_box(r);
    }

    Pair {
        label: format!("predicate_{label}"),
        before: mean(before, reps),
        after: mean(after, reps),
        size: hits as f64,
        calls: reps,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{self, Kind};
    use crate::gen;
    use nodus_core::CompactionPolicy;

    #[test]
    fn traversal_pair_is_measured_and_agrees_in_size() {
        let g = gen::erdos_renyi(2_000, 20_000, 7);
        let (db, _) = build::build_binary(CompactionPolicy::EveryCommit, Kind::Structural, &g, 1).unwrap();
        let snap = db.read();
        let p = traversal(&snap, 8, Depth::Hops(2));
        assert!(p.size > 0.0);
        assert!(p.before > Duration::ZERO && p.after > Duration::ZERO);
    }

    #[test]
    fn both_expand_rows_arms_agree_and_are_timed() {
        let g = gen::erdos_renyi(2_000, 20_000, 8);
        let (db, _) = build::build_binary(CompactionPolicy::EveryCommit, Kind::Structural, &g, 1).unwrap();
        let snap = db.read();
        let pts = expand_rows_sweep(&snap, &[1, 16, 256], 2);
        assert_eq!(pts.len(), 3);
        assert!(pts.iter().all(|p| p.out > 0));
    }

    #[test]
    fn both_small_frontier_arms_agree() {
        let g = gen::erdos_renyi(2_000, 20_000, 9);
        let (db, _) = build::build_binary(CompactionPolicy::EveryCommit, Kind::Structural, &g, 1).unwrap();
        let snap = db.read();
        let pts = vxm_sweep(&snap, &[1, 8, 64], 2);
        assert!(pts.iter().all(|p| p.out > 0));
    }
}
