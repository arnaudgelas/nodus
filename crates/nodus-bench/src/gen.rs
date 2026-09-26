//! Deterministic synthetic graph generators (T-005 item (a)).
//!
//! Every generator is a pure function of `(parameters, seed)`. Binary generators return a
//! [`EdgeList`]; the hypergraph generator returns a [`HyperList`]. Edge lists are
//! **deduplicated and sorted**, so the same `(generator, seed)` yields byte-identical input
//! to the engine every run — which is what makes the memory numbers in `docs/memory-model.md`
//! re-runnable rather than merely reproducible in distribution.

use crate::rng::Rng;
use std::collections::HashSet;

/// A binary edge list over vertex slots `0..n_vertices`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeList {
    /// Number of distinct vertices the edges may address (`0..n_vertices`).
    pub n_vertices: u64,
    /// `(source, target)` pairs, sorted, distinct.
    pub edges: Vec<(u64, u64)>,
}

/// A hypergraph: for each hyperedge, the vertex slots that are members of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HyperList {
    /// Number of distinct vertices the memberships may address.
    pub n_vertices: u64,
    /// One entry per hyperedge: its members (sorted, distinct).
    pub edges: Vec<Vec<u64>>,
}

impl HyperList {
    /// Total memberships — the nnz of the incidence matrix, and the quantity
    /// `bytes per edge` is normalised by for hyper relations.
    pub fn memberships(&self) -> usize {
        self.edges.iter().map(Vec::len).sum()
    }
}

/// Which synthetic family to generate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// Erdős–Rényi `G(n, m)`: `m` edges drawn uniformly without replacement.
    ErdosRenyi,
    /// Barabási–Albert preferential attachment: heavy-tailed degrees.
    PowerLaw,
    /// 2-D 4-neighbour grid: bounded degree, strong locality.
    Grid,
}

impl Family {
    /// Parse a CLI spelling.
    pub fn parse(s: &str) -> Option<Family> {
        match s {
            "er" | "erdos-renyi" => Some(Family::ErdosRenyi),
            "pa" | "power-law" | "barabasi-albert" => Some(Family::PowerLaw),
            "grid" => Some(Family::Grid),
            _ => None,
        }
    }

    /// The name used in JSON records.
    pub fn name(self) -> &'static str {
        match self {
            Family::ErdosRenyi => "erdos_renyi",
            Family::PowerLaw => "power_law",
            Family::Grid => "grid",
        }
    }
}

/// Generate `family` with roughly `n_edges` edges over `n_vertices` vertices.
///
/// `Grid` ignores `n_edges` and instead sizes the grid so its edge count is as close to
/// `n_edges` as a square-ish grid allows (the returned list says what it actually built).
pub fn generate(family: Family, n_vertices: u64, n_edges: u64, seed: u64) -> EdgeList {
    match family {
        Family::ErdosRenyi => erdos_renyi(n_vertices, n_edges, seed),
        Family::PowerLaw => power_law(n_vertices, n_edges, seed),
        Family::Grid => grid_for_edges(n_edges),
    }
}

/// Erdős–Rényi `G(n, m)`: `m` distinct ordered pairs `(s, t)`, `s != t`, drawn uniformly.
///
/// Rejection sampling against a `HashSet`; `m` is clamped to `n * (n - 1)` so the loop
/// always terminates. Density above ~30 % of the possible pairs is refused rather than
/// sampled by rejection (the harness never needs it and the loop would thrash).
pub fn erdos_renyi(n: u64, m: u64, seed: u64) -> EdgeList {
    assert!(n >= 2, "erdos_renyi needs at least 2 vertices");
    let max_pairs = n.saturating_mul(n - 1);
    let m = m.min(max_pairs);
    assert!(
        (m as f64) <= 0.3 * (max_pairs as f64),
        "erdos_renyi: {m} edges over {n} vertices is too dense for rejection sampling"
    );
    let mut rng = Rng::new(seed ^ 0x45_52_00_00);
    let mut seen: HashSet<(u64, u64)> = HashSet::with_capacity(m as usize * 2);
    let mut edges = Vec::with_capacity(m as usize);
    while (edges.len() as u64) < m {
        let s = rng.below(n);
        let t = rng.below(n);
        if s == t {
            continue;
        }
        if seen.insert((s, t)) {
            edges.push((s, t));
        }
    }
    edges.sort_unstable();
    EdgeList { n_vertices: n, edges }
}

/// Barabási–Albert preferential attachment, directed new -> old.
///
/// Starts from a clique of `k + 1` vertices, then each new vertex attaches `k` edges to
/// existing vertices chosen with probability proportional to current degree (implemented
/// with the standard repeated-endpoint array, which is exactly degree-proportional).
/// `k` is derived from the requested edge count: `k = round(n_edges / n_vertices)`,
/// at least 1.
pub fn power_law(n: u64, m: u64, seed: u64) -> EdgeList {
    assert!(n >= 4, "power_law needs at least 4 vertices");
    let k = ((m as f64 / n as f64).round() as u64).clamp(1, n - 1);
    let mut rng = Rng::new(seed ^ 0x50_41_00_00);
    // Repeated-endpoint array: each vertex appears once per incident edge, so a uniform
    // draw from it is a degree-proportional draw over vertices.
    let mut endpoints: Vec<u64> = Vec::with_capacity((2 * k * n) as usize);
    let mut seen: HashSet<(u64, u64)> = HashSet::new();
    let mut edges: Vec<(u64, u64)> = Vec::new();

    // Seed clique over 0..=k.
    for a in 0..=k {
        for b in 0..=k {
            if a != b && seen.insert((a, b)) {
                edges.push((a, b));
                endpoints.push(a);
                endpoints.push(b);
            }
        }
    }

    for v in (k + 1)..n {
        let mut attached: HashSet<u64> = HashSet::new();
        let mut tries = 0u32;
        while (attached.len() as u64) < k && tries < 64 * k as u32 {
            tries += 1;
            let idx = rng.below(endpoints.len() as u64) as usize;
            let target = endpoints[idx];
            if target == v || !attached.insert(target) {
                continue;
            }
            if seen.insert((v, target)) {
                edges.push((v, target));
                endpoints.push(v);
                endpoints.push(target);
            }
        }
    }
    edges.sort_unstable();
    EdgeList { n_vertices: n, edges }
}

/// A `rows x cols` 4-neighbour grid, edges in both directions.
pub fn grid(rows: u64, cols: u64) -> EdgeList {
    assert!(rows >= 1 && cols >= 1, "grid needs positive dimensions");
    let idx = |r: u64, c: u64| r * cols + c;
    let mut edges = Vec::new();
    for r in 0..rows {
        for c in 0..cols {
            let v = idx(r, c);
            if r + 1 < rows {
                let w = idx(r + 1, c);
                edges.push((v, w));
                edges.push((w, v));
            }
            if c + 1 < cols {
                let w = idx(r, c + 1);
                edges.push((v, w));
                edges.push((w, v));
            }
        }
    }
    edges.sort_unstable();
    EdgeList {
        n_vertices: rows * cols,
        edges,
    }
}

/// The square-ish grid whose (bidirectional) edge count is closest to `n_edges` from below.
///
/// A `s x s` grid has `4 * s * (s - 1)` directed edges, so `s ≈ sqrt(n_edges / 4) + 1/2`.
pub fn grid_for_edges(n_edges: u64) -> EdgeList {
    let mut s = (((n_edges as f64) / 4.0).sqrt().round() as u64).max(2);
    while 4 * s * (s - 1) > n_edges && s > 2 {
        s -= 1;
    }
    grid(s, s)
}

/// How hyperedge sizes are drawn (T-005 item (a): "a controllable hyperedge-size
/// distribution").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeDist {
    /// Every hyperedge has exactly this many members.
    Fixed(u32),
    /// Uniform on `[lo, hi]` inclusive.
    Uniform(u32, u32),
    /// Zipf-like: `P(size = s) ∝ s^-alpha` on `[lo, hi]`, `alpha` in hundredths so the
    /// variant stays `Eq`/`Copy` and round-trips through the CLI without float parsing
    /// surprises.
    Zipf {
        /// Smallest hyperedge size.
        lo: u32,
        /// Largest hyperedge size.
        hi: u32,
        /// Exponent times 100 (e.g. `250` = 2.5).
        alpha_x100: u32,
    },
}

impl SizeDist {
    /// Parse `fixed:3`, `uniform:2:8`, `zipf:2:64:250`.
    pub fn parse(s: &str) -> Option<SizeDist> {
        let parts: Vec<&str> = s.split(':').collect();
        match parts.as_slice() {
            ["fixed", k] => k.parse().ok().map(SizeDist::Fixed),
            ["uniform", lo, hi] => Some(SizeDist::Uniform(lo.parse().ok()?, hi.parse().ok()?)),
            ["zipf", lo, hi, a] => Some(SizeDist::Zipf {
                lo: lo.parse().ok()?,
                hi: hi.parse().ok()?,
                alpha_x100: a.parse().ok()?,
            }),
            _ => None,
        }
    }

    /// The JSON/table spelling.
    pub fn label(self) -> String {
        match self {
            SizeDist::Fixed(k) => format!("fixed:{k}"),
            SizeDist::Uniform(lo, hi) => format!("uniform:{lo}:{hi}"),
            SizeDist::Zipf { lo, hi, alpha_x100 } => format!("zipf:{lo}:{hi}:{alpha_x100}"),
        }
    }

    /// Mean size, used to size a generator run to a membership budget.
    pub fn mean(self) -> f64 {
        match self {
            SizeDist::Fixed(k) => k as f64,
            SizeDist::Uniform(lo, hi) => (lo as f64 + hi as f64) / 2.0,
            SizeDist::Zipf { lo, hi, alpha_x100 } => {
                let a = alpha_x100 as f64 / 100.0;
                let (mut num, mut den) = (0.0, 0.0);
                for s in lo..=hi {
                    let w = (s as f64).powf(-a);
                    num += s as f64 * w;
                    den += w;
                }
                num / den
            }
        }
    }

    fn draw(self, rng: &mut Rng) -> u32 {
        match self {
            SizeDist::Fixed(k) => k,
            SizeDist::Uniform(lo, hi) => {
                if hi <= lo {
                    lo
                } else {
                    lo + rng.below((hi - lo + 1) as u64) as u32
                }
            }
            SizeDist::Zipf { lo, hi, alpha_x100 } => {
                let a = alpha_x100 as f64 / 100.0;
                let weights: Vec<f64> = (lo..=hi).map(|s| (s as f64).powf(-a)).collect();
                let total: f64 = weights.iter().sum();
                let mut u = rng.unit() * total;
                for (i, w) in weights.iter().enumerate() {
                    u -= w;
                    if u <= 0.0 {
                        return lo + i as u32;
                    }
                }
                hi
            }
        }
    }
}

/// A hypergraph with `n_edges` hyperedges over `n_vertices` vertices, sizes drawn from
/// `dist`, members drawn uniformly without replacement within a hyperedge.
pub fn hypergraph(n_vertices: u64, n_edges: u64, dist: SizeDist, seed: u64) -> HyperList {
    assert!(n_vertices >= 2, "hypergraph needs at least 2 vertices");
    let mut rng = Rng::new(seed ^ 0x48_59_00_00);
    let mut edges = Vec::with_capacity(n_edges as usize);
    for _ in 0..n_edges {
        let size = (dist.draw(&mut rng) as u64).min(n_vertices).max(1);
        let mut members: Vec<u64> = Vec::with_capacity(size as usize);
        let mut guard = 0u32;
        while (members.len() as u64) < size && guard < 64 * size as u32 {
            guard += 1;
            let v = rng.below(n_vertices);
            if !members.contains(&v) {
                members.push(v);
            }
        }
        members.sort_unstable();
        edges.push(members);
    }
    HyperList { n_vertices, edges }
}

/// Size a hypergraph run to a membership budget: how many hyperedges of mean size
/// `dist.mean()` give about `memberships` memberships.
pub fn hyperedges_for_memberships(memberships: u64, dist: SizeDist) -> u64 {
    ((memberships as f64) / dist.mean()).round().max(1.0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generators_are_deterministic_by_seed() {
        for family in [Family::ErdosRenyi, Family::PowerLaw, Family::Grid] {
            let a = generate(family, 1000, 4000, 42);
            let b = generate(family, 1000, 4000, 42);
            assert_eq!(a, b, "{} differed between two runs of the same seed", family.name());
        }
        assert_ne!(erdos_renyi(1000, 4000, 1), erdos_renyi(1000, 4000, 2));
    }

    #[test]
    fn erdos_renyi_yields_exactly_m_distinct_non_self_edges() {
        let g = erdos_renyi(500, 2000, 9);
        assert_eq!(g.edges.len(), 2000);
        let set: HashSet<_> = g.edges.iter().copied().collect();
        assert_eq!(set.len(), 2000, "duplicate edges");
        assert!(g.edges.iter().all(|&(s, t)| s != t), "self loop");
        assert!(g.edges.iter().all(|&(s, t)| s < 500 && t < 500));
        assert!(g.edges.windows(2).all(|w| w[0] <= w[1]), "not sorted");
    }

    #[test]
    fn power_law_degrees_are_heavier_tailed_than_erdos_renyi() {
        let n = 5_000u64;
        let m = 20_000u64;
        let degree_max = |g: &EdgeList| {
            let mut d = vec![0u32; n as usize];
            for &(s, _) in &g.edges {
                d[s as usize] += 1;
            }
            for &(_, t) in &g.edges {
                d[t as usize] += 1;
            }
            *d.iter().max().unwrap()
        };
        let er = degree_max(&erdos_renyi(n, m, 3));
        let pa = degree_max(&power_law(n, m, 3));
        assert!(pa > 3 * er, "power-law max degree {pa} not far above ER's {er}");
    }

    #[test]
    fn grid_has_the_expected_shape() {
        let g = grid(4, 5);
        assert_eq!(g.n_vertices, 20);
        // 4*5 grid: 4*(5-1) horizontal + 5*(4-1) vertical undirected = 16 + 15 = 31, doubled.
        assert_eq!(g.edges.len(), 62);
        let set: HashSet<_> = g.edges.iter().copied().collect();
        assert_eq!(set.len(), 62);
    }

    #[test]
    fn grid_for_edges_stays_within_budget() {
        for budget in [100u64, 1_000, 10_000, 1_000_000] {
            let g = grid_for_edges(budget);
            assert!(g.edges.len() as u64 <= budget, "grid overshot {budget}");
            assert!(g.edges.len() as u64 * 2 > budget, "grid undershot {budget} badly");
        }
    }

    #[test]
    fn hyperedge_sizes_follow_the_requested_distribution() {
        let h = hypergraph(10_000, 5_000, SizeDist::Fixed(4), 11);
        assert!(h.edges.iter().all(|e| e.len() == 4));
        assert_eq!(h.memberships(), 20_000);

        let u = hypergraph(10_000, 20_000, SizeDist::Uniform(2, 8), 11);
        assert!(u.edges.iter().all(|e| (2..=8).contains(&e.len())));
        let mean = u.memberships() as f64 / u.edges.len() as f64;
        assert!((mean - 5.0).abs() < 0.2, "uniform 2..8 mean was {mean}");

        let z = hypergraph(10_000, 20_000, SizeDist::Zipf { lo: 2, hi: 64, alpha_x100: 250 }, 11);
        let mean_z = z.memberships() as f64 / z.edges.len() as f64;
        assert!(mean_z < 5.0, "zipf(2.5) mean {mean_z} should be small");
        assert!(z.edges.iter().any(|e| e.len() > 8), "zipf produced no large hyperedge");
    }

    #[test]
    fn hyperedges_for_memberships_hits_the_budget() {
        let d = SizeDist::Uniform(2, 8);
        let n = hyperedges_for_memberships(100_000, d);
        let h = hypergraph(50_000, n, d, 5);
        let got = h.memberships() as f64;
        assert!((got - 100_000.0).abs() / 100_000.0 < 0.05, "memberships {got}");
    }
}
