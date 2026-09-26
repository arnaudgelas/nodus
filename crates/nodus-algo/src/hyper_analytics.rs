//! T-071: hypergraph analytics on a **hyper** [`LiveView`] (`H`: live vertices × incident
//! hyperedges, BOOL incidence over the union of the roles the view was built with). Native
//! GraphBLAS, oracle-tested (`tests/analytics.rs`); the same guard/remap conventions as
//! [`crate::analytics`].
//!
//! The one dense-block product these kernels need -- `H·Hᵀ` (vertex × vertex, "share a
//! hyperedge") or `Hᵀ·H` (hyperedge × hyperedge, "share a vertex") -- goes through the
//! D-13'' cardinality guard exactly as the matrix-form co-membership does
//! (`docs/design/04-query-and-operators.md` §4): the work is `Σ_e |e|²` for `H·Hᵀ` and
//! `Σ_v d(v)²` for `Hᵀ·H`, computed from the view's own column/row counts *before* the
//! `mxm`, and refused with [`QueryError::CardinalityGuardExceeded`] (estimate returned) when
//! it exceeds the caller's budget. The default budget is `10⁸` entries (`DEFAULT_BUDGET`).

use graphblas::descriptor::{Descriptor, Predefined};
use graphblas::ops::{self, IndexUnaryOp, Monoid, Semiring, UnaryOp};
use graphblas::{Matrix, Scalar};

use crate::analytics::{cc_on_symmetric, dense_degrees, summarize, DegreeSummary};
use crate::error::{QueryError, Result};
use crate::live_view::LiveView;

/// The default `Σ|e|²` / `Σd(v)²` budget (D-13'').
pub const DEFAULT_BUDGET: u64 = 100_000_000;

fn require_hyper(view: &LiveView) -> Result<()> {
    if view.is_square() {
        // A square view works algebraically, but the slot maps would be misread; refuse.
        return Err(QueryError::ViewNotSquare);
    }
    Ok(())
}

/// Hyperdegrees.
#[derive(Debug, Clone, PartialEq)]
pub struct HyperDegrees {
    /// `(vertex slot, number of incident hyperedges)` for every live vertex, ascending.
    pub vertex_degree: Vec<(u64, u64)>,
    /// `(hyperedge slot, number of member vertices)` for every hyperedge in the view.
    pub edge_size: Vec<(u64, u64)>,
    /// Summary of the vertex hyperdegrees.
    pub vertex: DegreeSummary,
    /// Summary of the hyperedge sizes.
    pub edge: DegreeSummary,
}

/// **Hyperdegree** per vertex (row entry count of `H`) and per hyperedge (column entry
/// count). A vertex playing two listed roles in one hyperedge counts that hyperedge once
/// (the view unions roles).
pub fn hyperdegree(view: &LiveView) -> Result<HyperDegrees> {
    require_hyper(view)?;
    let vd = dense_degrees(view, view.matrix(), view.n_rows(), false)?;
    let es = dense_degrees(view, view.matrix(), view.n_cols(), true)?;
    Ok(HyperDegrees {
        vertex_degree: vd.iter().enumerate().map(|(i, &d)| (view.row_slot(i as u64), d)).collect(),
        edge_size: es.iter().enumerate().map(|(i, &d)| (view.col_slot(i as u64), d)).collect(),
        vertex: summarize(&vd),
        edge: summarize(&es),
    })
}

/// Which side of the incidence an s-component computation is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// Components of **vertices**: `u ~ v` iff they share at least `s` hyperedges (`H·Hᵀ`).
    Vertices,
    /// Components of **hyperedges** (the s-line graph): `e ~ f` iff they share at least `s`
    /// vertices (`Hᵀ·H`).
    Hyperedges,
}

/// The guarded co-occurrence product: `H·Hᵀ` (`Side::Vertices`) or `Hᵀ·H`
/// (`Side::Hyperedges`) as an INT64 count matrix under `PLUS_PAIR`, after the D-13'' check.
fn cooccurrence(view: &LiveView, side: Side, budget: u64) -> Result<(Matrix<i64>, u64)> {
    let (dim, work_counts, desc) = match side {
        Side::Vertices => (view.n_rows(), dense_degrees(view, view.matrix(), view.n_cols(), true)?, Predefined::TransposeSecond),
        Side::Hyperedges => (view.n_cols(), dense_degrees(view, view.matrix(), view.n_rows(), false)?, Predefined::TransposeFirst),
    };
    let estimate: u128 = work_counts.iter().map(|&c| u128::from(c) * u128::from(c)).sum();
    if estimate > u128::from(budget) {
        return Err(QueryError::CardinalityGuardExceeded { estimate, budget });
    }
    let ctx = view.ctx();
    let m = view.with_guard(|| {
        let mut m = Matrix::<i64>::new(ctx, dim, dim)?;
        ops::mxm(&mut m, None, None, Semiring::plus_pair_int64(ctx), view.matrix(), view.matrix(), Some(desc.as_raw(ctx)))?;
        m.wait()?;
        Ok(m)
    })?;
    Ok((m, dim))
}

/// **s-connected components** (Aksoy et al. 2020, "Hypernetwork science via high-order
/// hypergraph walks"): two vertices (or two hyperedges, per `side`) are `s`-adjacent when
/// they share at least `s` hyperedges (vertices), and the s-components are the connected
/// components of that adjacency. Computed as the guarded co-occurrence product thresholded
/// with `select(VALUEGE, s)` and then the same min-label kernel as
/// [`crate::analytics::connected_components`] (the product is symmetric by construction, so
/// no symmetrisation step). `s = 0` is treated as `s = 1`.
///
/// Returns `(slot, label)` for every row (vertices) or column (hyperedges) of the view,
/// ascending by slot, the label being the smallest slot in the component. Note the
/// diagonal (`|e ∩ e| = |e|`) is left in: it never links two different elements, and a
/// hyperedge smaller than `s` is simply its own singleton component.
pub fn s_components(view: &LiveView, s: u64, side: Side, budget: u64) -> Result<Vec<(u64, u64)>> {
    require_hyper(view)?;
    let s = s.max(1);
    let (m, dim) = cooccurrence(view, side, budget)?;
    let ctx = view.ctx();
    let thresholded = view.with_guard(|| {
        let mut thr = Scalar::<i64>::new(ctx)?;
        thr.set_element(s as i64)?;
        let mut t = Matrix::<i64>::new(ctx, dim, dim)?;
        ops::select(&mut t, None, None, IndexUnaryOp::valuege_int64(ctx), &m, &thr, None)?;
        t.wait()?;
        Ok(t)
    })?;
    let labels = cc_on_symmetric(view, &thresholded, dim)?;
    let slot = |i: u64| match side {
        Side::Vertices => view.row_slot(i),
        Side::Hyperedges => view.col_slot(i),
    };
    Ok(labels.into_iter().enumerate().map(|(i, l)| (slot(i as u64), slot(l as u64))).collect())
}

/// Per-vertex clustering coefficients of a hypergraph.
#[derive(Debug, Clone, PartialEq)]
pub struct HyperClustering {
    /// `(vertex slot, coefficient in [0, 1])` for every live vertex, ascending by slot.
    pub coefficient: Vec<(u64, f64)>,
    /// Mean of the coefficients over vertices with at least two 2-section neighbours
    /// (`None` if there are none).
    pub mean_over_eligible: Option<f64>,
}

/// **Clustering coefficient of a hypergraph, 2-section definition.** Let the 2-section
/// (clique expansion) of `H` be the simple graph `G` on the vertices with `u ~ v` iff `u ≠ v`
/// share at least one hyperedge, and `N(v) = { u : u ~ v }`. Then
///
/// ```text
/// cc(v) = |{ {u, w} ⊆ N(v) : u ~ w }| / C(|N(v)|, 2)      if |N(v)| ≥ 2,   else 0
/// ```
///
/// -- the ordinary local clustering coefficient of `G`. Stated plainly: this measures
/// closure in the clique expansion, so every hyperedge of size `k` contributes a `k`-clique
/// and vertices whose hyperedges are all large score close to 1 by construction; it is
/// **not** the Estrada–Rodríguez-Velázquez hyper-triangle coefficient or the Aksoy
/// s-walk one. Chosen because it is the definition every hypergraph library's `clustering`
/// exposes by default and because it is the one the naive oracle can state in one line.
///
/// Computation: `M = H·Hᵀ` (guarded, `Σ_e |e|²`), `G = pattern(offdiag(M))`,
/// `deg = rowsum(G)`, `C<G> = G·G` under `PLUS_PAIR` (a second guard on `Σ_v deg(v)²`),
/// `cc(v) = rowsum(C)(v) / (deg(v)·(deg(v) − 1))` -- since `rowsum(C)(v) = Σ_{u ∈ N(v)}
/// |N(u) ∩ N(v)|` counts each closed pair twice and `C(deg, 2) = deg·(deg−1)/2`, the twos
/// cancel.
pub fn hyper_clustering(view: &LiveView, budget: u64) -> Result<HyperClustering> {
    require_hyper(view)?;
    let n = view.n_rows();
    let (m, _) = cooccurrence(view, Side::Vertices, budget)?;
    let ctx = view.ctx();
    let g = view.with_guard(|| {
        let mut zero = Scalar::<i64>::new(ctx)?;
        zero.set_element(0)?; // OFFDIAG(i, j, y): keep j != i + y
        let mut off = Matrix::<i64>::new(ctx, n, n)?;
        ops::select(&mut off, None, None, IndexUnaryOp::offdiag(ctx), &m, &zero, None)?;
        let mut g = Matrix::<bool>::new(ctx, n, n)?;
        ops::apply(&mut g, None, None, UnaryOp::identity_bool(ctx), &off, None)?;
        g.wait()?;
        Ok(g)
    })?;
    let deg = dense_degrees(view, &g, n, false)?;
    let estimate: u128 = deg.iter().map(|&c| u128::from(c) * u128::from(c)).sum();
    if estimate > u128::from(budget) {
        return Err(QueryError::CardinalityGuardExceeded { estimate, budget });
    }
    let c = view.with_guard(|| {
        let mut c = Matrix::<i64>::new(ctx, n, n)?;
        let mut desc = Descriptor::new(ctx)?;
        desc.set_mask_structural()?;
        ops::mxm(&mut c, Some(&g), None, Semiring::plus_pair_int64(ctx), &g, &g, Some(desc.as_raw()))?;
        c.wait()?;
        Ok(c)
    })?;
    // Row sums of `C` are counts of *values*, not entries: reduce the INT64 matrix itself.
    let closed = view.with_guard(|| {
        let mut rs = graphblas::Vector::<i64>::new(ctx, n)?;
        ops::matrix_reduce_to_vector(&mut rs, None, None, Monoid::plus_int64(ctx), &c, None)?;
        let (idx, vals) = rs.extract_tuples()?;
        let mut out = vec![0u64; n as usize];
        for (i, v) in idx.into_iter().zip(vals) {
            out[i as usize] = v as u64;
        }
        Ok(out)
    })?;
    let mut coefficient = Vec::with_capacity(n as usize);
    let mut sum = 0.0;
    let mut eligible = 0u64;
    for i in 0..n as usize {
        let d = deg[i];
        let cc = if d >= 2 {
            let v = closed[i] as f64 / (d as f64 * (d as f64 - 1.0));
            sum += v;
            eligible += 1;
            v
        } else {
            0.0
        };
        coefficient.push((view.row_slot(i as u64), cc));
    }
    let mean_over_eligible = if eligible > 0 { Some(sum / eligible as f64) } else { None };
    Ok(HyperClustering { coefficient, mean_over_eligible })
}
