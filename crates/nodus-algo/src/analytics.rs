//! T-070: graph analytics on a [`LiveView`] -- **native GraphBLAS implementations**, not
//! LAGraph. LAGraph is not vendored in this workspace (`vendor/` holds SuiteSparse:GraphBLAS
//! only; `docs/design/04-query-and-operators.md` §8 named LAGraph as the reference), so the
//! "ε-equal to LAGraph" target is met instead against naive Rust oracles in
//! `crates/nodus-algo/tests/analytics.rs`. Every kernel here is the textbook GraphBLAS
//! formulation LAGraph itself uses (cited per function); the difference is that nothing is
//! tuned (no push/pull switching, no bitmap heuristics).
//!
//! Every kernel:
//! - takes a square [`LiveView`] (a hyper view is refused with
//!   [`QueryError::ViewNotSquare`]) and works purely on the view's **private** matrix and its
//!   own private vectors -- no snapshot, no level, no published matrix is touched;
//! - runs its GraphBLAS calls in bounded stretches under [`LiveView::with_guard`] (a plain
//!   call now -- the database-wide lock it used to take was removed);
//! - returns results **remapped to the original vertex slots** (`Vec<(slot, value)>`,
//!   ascending by slot), never dense indices.
//!
//! **Weighted SSSP** ([`edge_weights`] + [`sssp`]): the levels store no weight matrix (D-06),
//! so the weights are *materialised* from a numeric property column over a view, then a
//! Bellman-Ford min-plus relaxation runs on that private `FP64` matrix. See [`edge_weights`]
//! for the weight definition (columns are keyed by vertex slot, so an edge's weight is the
//! column value at its target or source vertex).

use graphblas::descriptor::{Descriptor, Predefined};
use graphblas::ops::{self, BinaryOp, Monoid, Semiring, UnaryOp};
use graphblas::{Matrix, Scalar, Vector};
use nodus_core::columns::Value;
use nodus_core::snapshot::Snapshot;

use crate::error::{QueryError, Result};
use crate::live_view::LiveView;

/// Levels and parents of a breadth-first search from one source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BfsResult {
    /// `(vertex slot, hop count from the source)` for every reached vertex, ascending by slot.
    /// The source itself is at level 0.
    pub level: Vec<(u64, u64)>,
    /// `(vertex slot, parent vertex slot)` for every reached vertex, ascending by slot. The
    /// parent of a vertex at level `k ≥ 1` is the **smallest-slot** vertex at level `k − 1`
    /// with an edge to it (deterministic; `MIN_SECONDI`); the source's parent is itself.
    pub parent: Vec<(u64, u64)>,
}

fn require_square(view: &LiveView) -> Result<u64> {
    if !view.is_square() {
        return Err(QueryError::ViewNotSquare);
    }
    Ok(view.n_rows())
}

/// A descriptor with the given mask/output options set.
fn descriptor(view: &LiveView, structural: bool, complement: bool, replace: bool) -> Result<Descriptor> {
    let mut d = Descriptor::new(view.ctx())?;
    if structural {
        d.set_mask_structural()?;
    }
    if complement {
        d.set_mask_complement()?;
    }
    if replace {
        d.set_replace()?;
    }
    Ok(d)
}

/// Remap a dense-indexed `(index, value)` tuple list to `(slot, value)`, ascending by slot
/// (dense order *is* slot order, and `extract_tuples` returns ascending indices).
fn remap<T: Copy>(view: &LiveView, idx: Vec<u64>, vals: Vec<T>) -> Vec<(u64, T)> {
    idx.into_iter().map(|i| view.row_slot(i)).zip(vals).collect()
}

/// **BFS levels and parents** from `source_slot` over the view's directed edges (push
/// direction: a vertex is reached along an *outgoing* edge of the frontier).
///
/// Formulation (LAGraph `LG_BreadthFirstSearch_SSGrB`, push-only): with `q` the frontier and
/// `visited` the structural mask of everything reached so far,
///
/// ```text
/// p<¬visited, replace> = q'A          (MIN_SECONDI_INT64: value = smallest frontier row index)
/// parent<p> = p ; level<p> = k ; visited<p> = true ; q = pattern(p)
/// ```
///
/// until `p` is empty. One `with_guard` stretch per hop; O(Σ over hops of nnz touched).
pub fn bfs(view: &LiveView, source_slot: u64) -> Result<BfsResult> {
    let n = require_square(view)?;
    let src = view.dense_row(source_slot).ok_or(QueryError::SlotNotInView(source_slot))?;
    let ctx = view.ctx();
    let a = view.matrix();

    let (mut parent, mut level, mut visited, mut q) = view.with_guard(|| {
        let mut parent = Vector::<i64>::new(ctx, n)?;
        let mut level = Vector::<i64>::new(ctx, n)?;
        let mut visited = Vector::<bool>::new(ctx, n)?;
        let mut q = Vector::<bool>::new(ctx, n)?;
        parent.set_element(src, src as i64)?;
        level.set_element(src, 0)?;
        visited.set_element(src, true)?;
        q.set_element(src, true)?;
        parent.wait()?;
        level.wait()?;
        visited.wait()?;
        q.wait()?;
        Ok((parent, level, visited, q))
    })?;

    let frontier_desc = descriptor(view, true, true, true)?; // p<!visited, structural, replace>
    let struct_desc = descriptor(view, true, false, false)?; // x<mask, structural>
    let min_secondi = Semiring::min_secondi_int64(ctx);
    let identity_bool = UnaryOp::identity_bool(ctx);
    let mut hop: i64 = 0;

    loop {
        hop += 1;
        let done = view.with_guard(|| {
            let mut p = Vector::<i64>::new(ctx, n)?;
            ops::vxm_mixed(&mut p, Some(&visited), None, min_secondi, &q, a, Some(frontier_desc.as_raw()))?;
            if p.nvals()? == 0 {
                return Ok(true);
            }
            // The new frontier is the pattern of `p`.
            let mut q_next = Vector::<bool>::new(ctx, n)?;
            ops::vector_apply(&mut q_next, None, None, identity_bool, &p, None)?;
            ops::vector_assign(&mut parent, Some(&q_next), None, &p, Some(struct_desc.as_raw()))?;
            let mut k = Scalar::<i64>::new(ctx)?;
            k.set_element(hop)?;
            ops::vector_assign_scalar(&mut level, Some(&q_next), None, &k, Some(struct_desc.as_raw()))?;
            let mut t = Scalar::<bool>::new(ctx)?;
            t.set_element(true)?;
            ops::vector_assign_scalar(&mut visited, Some(&q_next), None, &t, Some(struct_desc.as_raw()))?;
            q = q_next;
            Ok(false)
        })?;
        if done {
            break;
        }
    }

    let (li, lv, pi, pv) = view.with_guard(|| {
        let (li, lv) = level.extract_tuples()?;
        let (pi, pv) = parent.extract_tuples()?;
        Ok((li, lv, pi, pv))
    })?;
    let level = remap(view, li, lv.into_iter().map(|v| v as u64).collect());
    let parent = remap(view, pi, pv.into_iter().map(|v| view.row_slot(v as u64)).collect());
    Ok(BfsResult { level, parent })
}

/// `S = A ∨ Aᵀ` -- the undirected pattern of the view (read-side, private copies; the
/// `eWiseAdd` here is a query operator on the view's own owned matrix, guardrail 3 concerns
/// the write path only).
fn symmetrize(view: &LiveView) -> Result<Matrix<bool>> {
    let n = view.n_rows();
    let ctx = view.ctx();
    view.with_guard(|| {
        let mut at = Matrix::<bool>::new(ctx, n, n)?;
        ops::transpose(&mut at, None, None, view.matrix(), None)?;
        let mut s = Matrix::<bool>::new(ctx, n, n)?;
        ops::ewise_add_binaryop(&mut s, None, None, BinaryOp::lor(ctx), view.matrix(), &at, None)?;
        s.wait()?;
        Ok(s)
    })
}

/// The connected-components kernel over an already-**symmetric** `n × n` pattern `s` (any
/// element type; only its structure is read): min-label propagation with pointer jumping.
///
/// ```text
/// f = [0, 1, …, n−1]
/// repeat
///     w = S f            (MIN_SECOND_INT64: smallest neighbour label)
///     f = min(f, w)      (eWiseAdd MIN)
///     f = f[f]           (one pointer-jumping step, GrB_Vector_extract)
/// until Σ f is unchanged
/// ```
///
/// `f` only ever decreases and every value is a vertex index that is its own fixed point
/// chain's minimum, so the loop terminates and the final label of every vertex is the
/// **minimum dense index of its component**. The pointer-jumping step is what FastSV
/// (Zhang, Azad, Buluç 2020; LAGraph `LG_CC_FastSV6`) adds over plain label propagation;
/// without it a path of length `L` takes `L` iterations, with it the count is
/// O(log n)-ish in practice. Not the full FastSV (no hooking onto grandparents, no
/// sampling). One `with_guard` stretch per iteration.
pub(crate) fn cc_on_symmetric<X: graphblas::GraphBlasType>(view: &LiveView, s: &Matrix<X>, n: u64) -> Result<Vec<i64>> {
    let ctx = view.ctx();
    if n == 0 {
        return Ok(Vec::new());
    }
    let min_second = Semiring::min_second_int64(ctx);
    let min = BinaryOp::min_int64(ctx);
    let plus = Monoid::plus_int64(ctx);
    let idx: Vec<u64> = (0..n).collect();
    let mut f = view.with_guard(|| {
        let mut f = Vector::<i64>::new(ctx, n)?;
        let vals: Vec<i64> = (0..n as i64).collect();
        f.build(&idx, &vals)?;
        f.wait()?;
        Ok(f)
    })?;
    let mut sum = view.with_guard(|| {
        let scalar = ops::vector_reduce_to_scalar(&f, None, plus, None, ctx)?;
        Ok(scalar.extract_element()?.unwrap_or(0))
    })?;
    loop {
        let (f_next, sum_next) = view.with_guard(|| {
            let mut w = Vector::<i64>::new(ctx, n)?;
            ops::mxv_mixed(&mut w, None, None, min_second, s, &f, None)?;
            let mut g = Vector::<i64>::new(ctx, n)?;
            ops::vector_ewise_add_binaryop(&mut g, None, None, min, &f, &w, None)?;
            let (_, labels) = g.extract_tuples()?;
            let jump: Vec<u64> = labels.into_iter().map(|l| l as u64).collect();
            let mut h = Vector::<i64>::new(ctx, n)?;
            ops::vector_extract_indices(&mut h, None, None, &g, &jump, None)?;
            let scalar = ops::vector_reduce_to_scalar(&h, None, plus, None, ctx)?;
            Ok((h, scalar.extract_element()?.unwrap_or(0)))
        })?;
        f = f_next;
        if sum_next == sum {
            break;
        }
        sum = sum_next;
    }
    view.with_guard(|| {
        let (_, labels) = f.extract_tuples()?;
        Ok(labels)
    })
}

/// **Connected components** of the view treated as undirected (`A ∨ Aᵀ`; direction and
/// self-loops are irrelevant to connectivity). Returns `(vertex slot, component label)` for
/// every live vertex, ascending by slot, where the label is the **smallest vertex slot in
/// the component** (isolated vertices are their own component). See [`cc_on_symmetric`].
pub fn connected_components(view: &LiveView) -> Result<Vec<(u64, u64)>> {
    let n = require_square(view)?;
    let s = symmetrize(view)?;
    let labels = cc_on_symmetric(view, &s, n)?;
    Ok(labels
        .into_iter()
        .enumerate()
        .map(|(i, l)| (view.row_slot(i as u64), view.row_slot(l as u64)))
        .collect())
}

/// PageRank parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageRankOptions {
    /// Damping factor `d` (default 0.85).
    pub damping: f64,
    /// Stop when the L1 change between iterations is below this (default 1e-9).
    pub tolerance: f64,
    /// Hard cap on iterations (default 100).
    pub max_iterations: u32,
}

impl Default for PageRankOptions {
    fn default() -> Self {
        PageRankOptions { damping: 0.85, tolerance: 1e-9, max_iterations: 100 }
    }
}

/// PageRank output.
#[derive(Debug, Clone, PartialEq)]
pub struct PageRankResult {
    /// `(vertex slot, rank)` for every live vertex, ascending by slot; ranks sum to 1.
    pub ranks: Vec<(u64, f64)>,
    /// Iterations run (the last one is the one that met the tolerance, or `max_iterations`).
    pub iterations: u32,
    /// L1 change of the last iteration.
    pub last_delta: f64,
}

/// **PageRank** with dangling-node handling (LAGraph `LAGr_PageRank`'s formulation, not the
/// GAP one that ignores sinks):
///
/// ```text
/// r₀ = 1/n
/// each iteration:
///     dangling = Σ_{j : outdeg(j) = 0} r(j)
///     teleport = (1 − d)/n + d · dangling / n
///     r' = teleport · 1  +  (r ⊙ (d / outdeg))' A       (vxm, PLUS_TIMES_FP64, A cast to 1.0)
///     δ  = ‖r' − r‖₁ ;  r = r'
/// until δ < tolerance or max_iterations
/// ```
///
/// Out-degree counts *distinct* out-neighbours (the view is a pattern; a self-loop counts as
/// an out-edge to itself, as in the naive definition). Ranks sum to 1 at every iteration.
/// Guarded per iteration. `n = 0` returns an empty result after 0 iterations.
pub fn pagerank(view: &LiveView, opts: PageRankOptions) -> Result<PageRankResult> {
    let n = require_square(view)?;
    if n == 0 {
        return Ok(PageRankResult { ranks: Vec::new(), iterations: 0, last_delta: 0.0 });
    }
    let ctx = view.ctx();
    let a = view.matrix();
    let d = opts.damping;
    let nf = n as f64;

    // Out-degrees (row reduce of the BOOL pattern, typecast to INT64), then the two constant
    // operand vectors: `d / outdeg` on non-dangling vertices and `1.0` on dangling ones.
    let (scaled_inv_deg, dangling, mut r) = view.with_guard(|| {
        let mut deg = Vector::<i64>::new(ctx, n)?;
        ops::matrix_reduce_to_vector(&mut deg, None, None, Monoid::plus_int64(ctx), a, None)?;
        let (di, dv) = deg.extract_tuples()?;
        let mut has_out = vec![false; n as usize];
        let mut inv_idx = Vec::with_capacity(di.len());
        let mut inv_val = Vec::with_capacity(di.len());
        for (i, v) in di.into_iter().zip(dv) {
            if v > 0 {
                has_out[i as usize] = true;
                inv_idx.push(i);
                inv_val.push(d / v as f64);
            }
        }
        let mut scaled_inv_deg = Vector::<f64>::new(ctx, n)?;
        if !inv_idx.is_empty() {
            scaled_inv_deg.build(&inv_idx, &inv_val)?;
        }
        scaled_inv_deg.wait()?;
        let dangling_idx: Vec<u64> = (0..n).filter(|&i| !has_out[i as usize]).collect();
        let mut dangling = Vector::<f64>::new(ctx, n)?;
        if !dangling_idx.is_empty() {
            let ones = vec![1.0; dangling_idx.len()];
            dangling.build(&dangling_idx, &ones)?;
        }
        dangling.wait()?;
        let mut r = Vector::<f64>::new(ctx, n)?;
        let mut init = Scalar::<f64>::new(ctx)?;
        init.set_element(1.0 / nf)?;
        ops::vector_assign_scalar(&mut r, None, None, &init, None)?;
        r.wait()?;
        Ok((scaled_inv_deg, dangling, r))
    })?;

    let times = BinaryOp::times_fp64(ctx);
    let plus_op = BinaryOp::plus_fp64(ctx);
    let minus = BinaryOp::minus_fp64(ctx);
    let abs = UnaryOp::abs_fp64(ctx);
    let plus_monoid = Monoid::plus_fp64(ctx);
    let plus_times = Semiring::plus_times_fp64(ctx);

    let mut iterations = 0;
    let mut last_delta = f64::INFINITY;
    while iterations < opts.max_iterations {
        iterations += 1;
        let (r_next, delta) = view.with_guard(|| {
            let mut rd = Vector::<f64>::new(ctx, n)?;
            ops::vector_ewise_mult_binaryop(&mut rd, None, None, times, &r, &dangling, None)?;
            let dangling_sum = ops::vector_reduce_to_scalar(&rd, None, plus_monoid, None, ctx)?
                .extract_element()?
                .unwrap_or(0.0);
            let teleport = (1.0 - d) / nf + d * dangling_sum / nf;

            let mut w = Vector::<f64>::new(ctx, n)?;
            ops::vector_ewise_mult_binaryop(&mut w, None, None, times, &r, &scaled_inv_deg, None)?;

            let mut r_next = Vector::<f64>::new(ctx, n)?;
            let mut t = Scalar::<f64>::new(ctx)?;
            t.set_element(teleport)?;
            ops::vector_assign_scalar(&mut r_next, None, None, &t, None)?;
            ops::vxm_mixed(&mut r_next, None, Some(plus_op), plus_times, &w, a, None)?;

            let mut diff = Vector::<f64>::new(ctx, n)?;
            ops::vector_ewise_add_binaryop(&mut diff, None, None, minus, &r_next, &r, None)?;
            let mut absdiff = Vector::<f64>::new(ctx, n)?;
            ops::vector_apply(&mut absdiff, None, None, abs, &diff, None)?;
            let delta = ops::vector_reduce_to_scalar(&absdiff, None, plus_monoid, None, ctx)?
                .extract_element()?
                .unwrap_or(0.0);
            Ok((r_next, delta))
        })?;
        r = r_next;
        last_delta = delta;
        if delta < opts.tolerance {
            break;
        }
    }

    let (ri, rv) = view.with_guard(|| Ok(r.extract_tuples()?))?;
    Ok(PageRankResult { ranks: remap(view, ri, rv), iterations, last_delta })
}

/// **Triangle count** of the view treated as a simple undirected graph (`A ∨ Aᵀ`, diagonal
/// dropped): the number of unordered vertex triples that are pairwise adjacent.
///
/// Method: **`L·L` masked by `L`** (Azad–Buluç–Gilbert 2015's "Sandia" variant, LAGraph
/// `LAGr_TriangleCount` method `LAGr_TriangleCount_Sandia_LL`): with `L` the strictly lower
/// triangle of the symmetric pattern, `C<L> = L·L` under `PLUS_PAIR_INT64` and
/// `#triangles = Σ C` -- each triangle `{a > b > c}` is counted exactly once, as
/// `(i, k, j) = (a, b, c)`. Chosen over `L·Uᵀ` because it needs no transpose and one
/// operand. One `with_guard` stretch.
pub fn triangle_count(view: &LiveView) -> Result<u64> {
    let n = require_square(view)?;
    let s = symmetrize(view)?;
    let ctx = view.ctx();
    view.with_guard(|| {
        let mut minus_one = Scalar::<i64>::new(ctx)?;
        minus_one.set_element(-1)?;
        let mut l = Matrix::<bool>::new(ctx, n, n)?;
        ops::select(&mut l, None, None, graphblas::ops::IndexUnaryOp::tril(ctx), &s, &minus_one, None)?;
        let mut c = Matrix::<i64>::new(ctx, n, n)?;
        let mut desc = Descriptor::new(ctx)?;
        desc.set_mask_structural()?;
        ops::mxm(&mut c, Some(&l), None, Semiring::plus_pair_int64(ctx), &l, &l, Some(desc.as_raw()))?;
        let total = ops::reduce_to_scalar(&c, None, Monoid::plus_int64(ctx), None, ctx)?;
        Ok(total.extract_element()?.unwrap_or(0) as u64)
    })
}

/// Summary statistics of one degree distribution.
#[derive(Debug, Clone, PartialEq)]
pub struct DegreeSummary {
    /// Smallest degree over live vertices (0 if the view is empty).
    pub min: u64,
    /// Largest degree (0 if empty).
    pub max: u64,
    /// Mean degree (0 if empty).
    pub mean: f64,
    /// Log₂ histogram: `histogram[0]` counts degree 0, `histogram[k]` for `k ≥ 1` counts
    /// degrees in `[2^(k−1), 2^k)`.
    pub histogram: Vec<u64>,
}

/// Per-vertex degrees (out and in) and their summaries.
#[derive(Debug, Clone, PartialEq)]
pub struct DegreeStats {
    /// `(vertex slot, out-degree)` for every live vertex, ascending by slot (0 included).
    pub out_degree: Vec<(u64, u64)>,
    /// `(vertex slot, in-degree)` likewise.
    pub in_degree: Vec<(u64, u64)>,
    /// Summary of the out-degrees.
    pub out: DegreeSummary,
    /// Summary of the in-degrees.
    pub in_: DegreeSummary,
}

pub(crate) fn summarize(degrees: &[u64]) -> DegreeSummary {
    if degrees.is_empty() {
        return DegreeSummary { min: 0, max: 0, mean: 0.0, histogram: Vec::new() };
    }
    let min = degrees.iter().copied().min().unwrap_or(0);
    let max = degrees.iter().copied().max().unwrap_or(0);
    let mean = degrees.iter().map(|&d| d as f64).sum::<f64>() / degrees.len() as f64;
    let buckets = if max == 0 { 1 } else { 64 - max.leading_zeros() as usize + 1 };
    let mut histogram = vec![0u64; buckets];
    for &d in degrees {
        let b = if d == 0 { 0 } else { 64 - d.leading_zeros() as usize };
        histogram[b] += 1;
    }
    DegreeSummary { min, max, mean, histogram }
}

/// Dense per-row (or per-column, `transpose = true`) entry counts of `m`, as `u64`s of
/// length `len` (zeros included). One `with_guard` stretch.
pub(crate) fn dense_degrees<X: graphblas::GraphBlasType>(view: &LiveView, m: &Matrix<X>, len: u64, transpose: bool) -> Result<Vec<u64>> {
    let ctx = view.ctx();
    view.with_guard(|| {
        let mut deg = Vector::<i64>::new(ctx, len)?;
        let desc = if transpose { Some(Predefined::TransposeFirst.as_raw(ctx)) } else { None };
        ops::matrix_reduce_to_vector(&mut deg, None, None, Monoid::plus_int64(ctx), m, desc)?;
        let (idx, vals) = deg.extract_tuples()?;
        let mut out = vec![0u64; len as usize];
        for (i, v) in idx.into_iter().zip(vals) {
            out[i as usize] = v as u64;
        }
        Ok(out)
    })
}

/// **Degree statistics**: out-degree = row entry count, in-degree = column entry count
/// (`GrB_Matrix_reduce_Monoid` with `PLUS_INT64`, the transposed descriptor for columns).
/// A self-loop counts once in each. Two `with_guard` stretches.
pub fn degree_stats(view: &LiveView) -> Result<DegreeStats> {
    let n = require_square(view)?;
    let out = dense_degrees(view, view.matrix(), n, false)?;
    let inn = dense_degrees(view, view.matrix(), n, true)?;
    let to_pairs = |d: &[u64]| -> Vec<(u64, u64)> { d.iter().enumerate().map(|(i, &v)| (view.row_slot(i as u64), v)).collect() };
    Ok(DegreeStats {
        out_degree: to_pairs(&out),
        in_degree: to_pairs(&inn),
        out: summarize(&out),
        in_: summarize(&inn),
    })
}

/// Which endpoint of an edge `(u -> v)` supplies its weight from a vertex property column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeightSide {
    /// `w(u, v) = column[v]`: the cost of *entering* `v`.
    Target,
    /// `w(u, v) = column[u]`: the cost of *leaving* `u`.
    Source,
}

/// A private `FP64` weight matrix with the same shape and pattern as the view it was built
/// from, minus edges whose weight endpoint has no value in the column.
pub struct EdgeWeights {
    matrix: Matrix<f64>,
    n: u64,
    dropped: u64,
}

impl std::fmt::Debug for EdgeWeights {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EdgeWeights").field("n", &self.n).field("dropped", &self.dropped).finish()
    }
}

impl EdgeWeights {
    /// Edges of the view that were left out because the weight endpoint had no (or a `Null`)
    /// value in the column. Such edges are **not traversable** by [`sssp`].
    pub fn dropped_edges(&self) -> u64 {
        self.dropped
    }
}

/// Materialise an edge-weight matrix for `view` from the numeric property column `column` of
/// `snapshot` (the snapshot the view was induced from, or any snapshot with the same slots).
///
/// Property columns are keyed by **vertex slot** (there are no edge columns), so
/// `w(u, v)` is the column value at `v` ([`WeightSide::Target`]) or at `u`
/// ([`WeightSide::Source`]); parallel edges were already collapsed by the view. `I64` values
/// convert to `f64` (exact below 2^53); `F64` is taken as is; negative weights are allowed.
/// An edge whose weight endpoint has no value is dropped (see
/// [`EdgeWeights::dropped_edges`]). Errors: [`QueryError::UnknownColumn`],
/// [`QueryError::NonNumericWeight`] (any other value type, NaN or infinity),
/// [`QueryError::ViewNotSquare`]. Copies values; pins nothing.
pub fn edge_weights(view: &LiveView, snapshot: &Snapshot, column: &str, side: WeightSide) -> Result<EdgeWeights> {
    let n = require_square(view)?;
    let col = snapshot.column(column).ok_or_else(|| QueryError::UnknownColumn(column.to_string()))?;
    let mut by_slot: std::collections::HashMap<u64, f64> = std::collections::HashMap::new();
    for (slot, v) in col.iter_present() {
        let w = match v {
            Value::Null => continue,
            Value::I64(i) => i as f64,
            Value::F64(f) => f,
            _ => return Err(QueryError::NonNumericWeight(column.to_string())),
        };
        if !w.is_finite() {
            return Err(QueryError::NonNumericWeight(column.to_string()));
        }
        by_slot.insert(slot, w);
    }
    let ctx = view.ctx();
    let (ri, ci, _) = view.with_guard(|| Ok(view.matrix().extract_tuples()?))?;
    let (mut rows, mut cols, mut vals) = (Vec::new(), Vec::new(), Vec::new());
    let mut dropped = 0u64;
    for (&r, &c) in ri.iter().zip(&ci) {
        let end = match side {
            WeightSide::Target => view.row_slot(c),
            WeightSide::Source => view.row_slot(r),
        };
        match by_slot.get(&end) {
            Some(&w) => {
                rows.push(r);
                cols.push(c);
                vals.push(w);
            }
            None => dropped += 1,
        }
    }
    let matrix = view.with_guard(|| {
        let mut m = Matrix::<f64>::new(ctx, n, n)?;
        if !rows.is_empty() {
            m.build(&rows, &cols, &vals)?;
        }
        m.wait()?;
        Ok(m)
    })?;
    Ok(EdgeWeights { matrix, n, dropped })
}

/// Single-source shortest-path distances.
#[derive(Debug, Clone, PartialEq)]
pub struct SsspResult {
    /// `(vertex slot, distance from the source)` for every **reachable** vertex, ascending by
    /// slot. Unreachable vertices are absent (distance +infinity), the source is at 0.0.
    pub distance: Vec<(u64, f64)>,
    /// Relaxation rounds run, including the final round that observed no change.
    pub rounds: u32,
}

/// **Weighted single-source shortest paths**: Bellman-Ford over the `MIN_PLUS_FP64` semiring.
///
/// ```text
/// d = {source: 0}
/// repeat at most n times
///     d' = d min (d min.+ W)          (vxm with accum MIN)
///     stop when d' == d
/// ```
///
/// Paths have at most `n - 1` edges, so without a negative cycle `d` is stable after `n - 1`
/// changing rounds and round `n` changes nothing; if round `n` still changes, a negative cycle
/// is reachable from `source` and [`QueryError::NegativeCycle`] is returned (a negative cycle
/// *not* reachable from the source is invisible, as it should be). Unreachable vertices stay
/// absent from the sparse distance vector. Float sums are accumulated in GraphBLAS's order;
/// distances are exact for integer-valued weights. One guarded stretch per round, O(rounds *
/// nnz). Errors: [`QueryError::SlotNotInView`] for a dead source.
pub fn sssp(view: &LiveView, weights: &EdgeWeights, source_slot: u64) -> Result<SsspResult> {
    let n = require_square(view)?;
    if weights.n != n {
        return Err(QueryError::ViewNotSquare);
    }
    let src = view.dense_row(source_slot).ok_or(QueryError::SlotNotInView(source_slot))?;
    let ctx = view.ctx();
    let min_plus = Semiring::min_plus_fp64(ctx);
    let min = BinaryOp::min_fp64(ctx);
    let mut d = view.with_guard(|| {
        let mut d = Vector::<f64>::new(ctx, n)?;
        d.set_element(src, 0.0)?;
        d.wait()?;
        Ok(d)
    })?;
    let mut rounds = 0u32;
    loop {
        rounds += 1;
        let (next, changed) = view.with_guard(|| {
            let mut next = d.dup(ctx)?;
            ops::vxm_mixed(&mut next, None, Some(min), min_plus, &d, &weights.matrix, None)?;
            let before = d.extract_tuples()?;
            let after = next.extract_tuples()?;
            Ok((next, before != after))
        })?;
        if !changed {
            break;
        }
        if u64::from(rounds) >= n {
            return Err(QueryError::NegativeCycle);
        }
        d = next;
    }
    let (idx, vals) = view.with_guard(|| Ok(d.extract_tuples()?))?;
    Ok(SsspResult { distance: remap(view, idx, vals), rounds })
}
