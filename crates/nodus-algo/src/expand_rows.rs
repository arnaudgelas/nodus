//! **`ExpandRows` (T-029) and the small-frontier fast path (T-027).**
//!
//! `04-query-and-operators.md` §6: for binding-preserving 1–2-hop patterns the set algebra
//! loses the pairing, so `ExpandRows` unrolls `(row, nbr)` pairs directly out of the CSR —
//! "a Rust slice per morsel, no FFI per row" — and **above a measured crossover in `|I|`**
//! switches to `GrB_extract A(I,:)` so OpenMP pays. Small frontiers skip vector construction
//! entirely and read the arrays (T-027).
//!
//! Both arms are implemented here, both are measured by `nodus-bench readpath`, and the
//! chosen thresholds are constants below with the measurement that set them recorded next to
//! them. Nothing is assumed: [`ROW_EXTRACT_CROSSOVER`] and [`VXM_FRONTIER_THRESHOLD`] are the
//! numbers this machine produced.
//!
//! ## The two comparisons, and why they are different questions
//!
//! - **T-029, `ExpandRows`**: the output is `(row, nbr)` *pairs*. The GraphBLAS arm is
//!   `GrB_Matrix_extract(C, A, I, GrB_ALL)` into a `|I| x n` matrix followed by
//!   `extractTuples`, which gives `(i, nbr)` with `i` an index into `I` — the pairing
//!   survives. The Rust arm is [`crate::topology::CsrView::expand_rows`].
//! - **T-027, small-frontier set expand**: the output is the *union* of the rows, no pairing.
//!   The GraphBLAS arm is one `vxm` of a multi-hot frontier vector against the published
//!   level (`ops::vxm_published`, the call `relation.rs`'s pre-D-33'' neighbour read used)
//!   followed by `extractTuples`; the Rust arm is a loop of CSR row reads into a bitset.
//!
//! Both GraphBLAS arms require a **single-level** relation: `GrB_extract`/`vxm` see one
//! matrix and know nothing about newest-wins tombstone shadowing across levels, so a
//! multi-level relation has no correct GraphBLAS arm short of compacting first. Both
//! functions below therefore refuse (returning `None`) unless the relation is one level, and
//! the dispatchers fall back to Rust — which is not a limitation of this module so much as a
//! restatement of why D-33''`s Rust merge exists at all.

use graphblas::container::PublishedMatrix;
use graphblas::{ops, Context, Matrix, Vector};
use nodus_core::level::Level;

use crate::error::Result;
use crate::topology::CsrView;

/// **T-029's measured crossover**: the frontier size `|I|` at or above which
/// `GrB_extract A(I,:)` beats Rust CSR slicing for `(row, nbr)` unrolling.
///
/// `u64::MAX` means **no crossover was found on this machine** (14-core arm64, `--release`,
/// vendored SuiteSparse:GraphBLAS with OpenMP ON). Swept `|I| ∈ {1 … 65 536}` at 10⁵ and 10⁶
/// edges: `GrB_extract` lost at **every** point, by 3–9× (e.g. at 10⁶ edges, `|I| = 65 536`:
/// 620 µs Rust vs 1.96 ms GraphBLAS; at `|I| = 1`: 33 ns vs 3.07 µs). The per-call cost of
/// creating the output `GrB_Matrix`, materialising it and `extractTuples`-ing it back out is
/// simply larger than the CSR slicing it replaces, and it grows with `|I|` too, so there is
/// no size at which it turns over. See `docs/design/04-query-and-operators.md` §6 and
/// `docs/V0-SCAFFOLD-STATUS.md` §37 for the full sweeps.
///
/// The constant and the arm are kept rather than deleted because both are real, tested
/// (`tests/read_path_oracle.rs`) and measured — a machine or a build where OpenMP pays would
/// need only this number changed.
pub const ROW_EXTRACT_CROSSOVER: u64 = u64::MAX;

/// **T-027's measured threshold**: the frontier size at or above which a set expand builds a
/// `GrB_Vector` and calls `vxm` instead of reading the Rust-owned arrays directly.
///
/// `u64::MAX` means **read the arrays always**, and that is a measured result, not a default.
/// The sweep found *no stable* crossover: at 10⁵ edges / 10⁴ vertices the `vxm` arm does
/// overtake, from `|I| ≈ 1 536` (99 µs vs 135 µs) — 15 % of the vertex space — but at 10⁶
/// edges / 10⁵ vertices it never overtakes at all, losing at `|I| = 65 536` (65 % of the
/// vertex space) by 4.73 ms to 2.40 ms. A threshold that reverses direction between two
/// scales of the same graph family is not a threshold; taking it would make the larger,
/// more important case slower. See `docs/V0-SCAFFOLD-STATUS.md` §37.
pub const VXM_FRONTIER_THRESHOLD: u64 = u64::MAX;

/// `(row, nbr)` pairs for `rows`, choosing the arm by `|rows|` against
/// [`ROW_EXTRACT_CROSSOVER`]. `level` is the relation's single level when it has exactly one
/// (enabling the GraphBLAS arm) and `None` otherwise.
pub fn expand_rows(
    view: &CsrView<'_>,
    level: Option<&Level<bool>>,
    rows: &[u64],
    out: &mut Vec<(u64, u64)>,
) -> Result<()> {
    if (rows.len() as u64) >= ROW_EXTRACT_CROSSOVER {
        if let Some(l) = level {
            return expand_rows_extract(l, rows, out);
        }
    }
    view.expand_rows(rows, out);
    Ok(())
}

/// **The GraphBLAS arm of T-029**: `C = A(I, :)` then `extractTuples`, remapping `C`'s row
/// index back through `I`. Correct only for a single level (see the module doc).
pub fn expand_rows_extract(level: &Level<bool>, rows: &[u64], out: &mut Vec<(u64, u64)>) -> Result<()> {
    let ncols = level.ncols();
    let nrows = level.nrows();
    // A row index at or past the level's own dimension is *empty*, not an error, on the Rust
    // arm (`RowSource::row_range` returns `(0, 0)`), but `GrB_extract` rejects it as
    // `GrB_INDEX_OUT_OF_BOUNDS`. Drop those here so the two arms agree, keeping the surviving
    // rows' original indices to remap the result with.
    let kept: Vec<u64> = rows.iter().copied().filter(|&r| r < nrows).collect();
    if kept.is_empty() || ncols == 0 {
        return Ok(());
    }
    let ctx = Context::new();
    let mut c = Matrix::<bool>::new(&ctx, kept.len() as u64, ncols)?;
    extract_rows_raw(&mut c, level.adds(), &kept, ncols)?;
    c.wait()?;
    let (i, j, _) = c.extract_tuples()?;
    out.reserve(i.len());
    for (a, b) in i.into_iter().zip(j) {
        out.push((kept[a as usize], b));
    }
    Ok(())
}

/// `C = A(I, :)` with `A` a **published** (read-only) matrix.
///
/// `graphblas::ops::extract` takes an owned `&Matrix<T>`; the levels a snapshot holds are
/// `PublishedMatrix<T>`, and the only other way to get one is `dup_to_owned`, which is an
/// O(nnz) copy *and* is documented as unsafe to race against other GraphBLAS work. So this
/// is the same `*_published` shape `graphblas::ops` already uses for `mxv`/`vxm`
/// (`mxv_published`/`vxm_published`), written here because `crates/graphblas` is another
/// lane's file.
///
/// SAFETY: `GrB_Matrix_extract` takes `A` as an **input** operand only — the same role
/// `mxv_published`/`vxm_published` pass a published matrix in, and the same role T-015-P's
/// TSan harness exercised (`mxm`/`mxv`/`vxm`/transpose-as-input/`extractTuples` against one
/// shared read-only matrix, zero races). `C` is a private, exclusively-owned `Matrix` created
/// by this call's caller; `rows` is a live slice for the duration of the call;
/// `ffi::GrB_ALL` is the library's own static "every index" marker, read-only. Nothing here
/// mutates the published matrix, and no container publish/unpublish/dup lifecycle call is
/// made, so the T-034 guard hazard does not apply.
fn extract_rows_raw(
    c: &mut Matrix<bool>,
    a: &PublishedMatrix<bool>,
    rows: &[u64],
    ncols: u64,
) -> Result<()> {
    // SAFETY: see this function's doc comment — `a` is an input-only operand (the same role
    // `mxv_published`/`vxm_published` pass a published matrix in, and the role T-015-P's TSan
    // harness exercised); `c` is a private, exclusively-owned output matrix; `rows` outlives
    // the call; `GrB_ALL` is the library's own read-only static; no container
    // publish/unpublish/dup lifecycle call is made, so the T-034 guard hazard does not apply.
    let info = unsafe {
        graphblas_sys::GrB_Matrix_extract(
            c.as_raw(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            a.as_raw(),
            rows.as_ptr(),
            rows.len() as u64,
            graphblas_sys::GrB_ALL,
            ncols,
            std::ptr::null_mut(),
        )
    };
    if info == graphblas_sys::GrB_Info::GrB_SUCCESS {
        Ok(())
    } else {
        Err(crate::error::QueryError::GraphBlas(graphblas::GraphBlasError(info)))
    }
}

/// **The GraphBLAS arm of T-027**: the union of `rows`' out-neighbours via one multi-hot
/// `vxm` against the published level, sorted ascending. Correct only for a single level.
pub fn expand_union_vxm(level: &Level<bool>, rows: &[u64]) -> Result<Vec<u64>> {
    let n = level.nrows();
    let m = level.ncols();
    // Same out-of-range rule as `expand_rows_extract`: a row past the level's dimension is
    // empty on the Rust arm and out of bounds for `GrB_Vector_build`. `build` also rejects
    // duplicate indices, so the list is deduplicated here (the Rust arm's bitset does that
    // implicitly).
    let mut kept: Vec<u64> = rows.iter().copied().filter(|&r| r < n).collect();
    kept.sort_unstable();
    kept.dedup();
    if kept.is_empty() || m == 0 {
        return Ok(Vec::new());
    }
    let rows = &kept[..];
    let ctx = Context::new();
    let mut u = Vector::<bool>::new(&ctx, n)?;
    let vals = vec![true; rows.len()];
    u.build(rows, &vals)?;
    u.wait()?;
    let mut w = Vector::<bool>::new(&ctx, m)?;
    let semiring = ops::Semiring::lor_land_bool(&ctx);
    ops::vxm_published(&mut w, None, None, semiring, &u, level.adds(), None)?;
    w.wait()?;
    let (idx, _) = w.extract_tuples()?;
    Ok(idx)
}

/// The Rust arm of T-027: the union of `rows`' out-neighbours, read straight off the arrays.
pub fn expand_union_rust(view: &CsrView<'_>, rows: &[u64], cap: u64) -> Vec<u64> {
    let mut mask = vec![0u64; (cap as usize).div_ceil(64)];
    let mut out = Vec::new();
    let mut buf = Vec::new();
    for &r in rows {
        buf.clear();
        view.row_into(r, &mut buf);
        for &w in &buf {
            let wi = (w >> 6) as usize;
            if wi >= mask.len() {
                mask.resize(wi + 1, 0);
            }
            let bit = 1u64 << (w & 63);
            if mask[wi] & bit == 0 {
                mask[wi] |= bit;
                out.push(w);
            }
        }
    }
    out.sort_unstable();
    out
}

/// The union of `rows`' out-neighbours, choosing the arm by `|rows|` against
/// [`VXM_FRONTIER_THRESHOLD`].
pub fn expand_union(view: &CsrView<'_>, level: Option<&Level<bool>>, rows: &[u64], cap: u64) -> Result<Vec<u64>> {
    if (rows.len() as u64) >= VXM_FRONTIER_THRESHOLD {
        if let Some(l) = level {
            return expand_union_vxm(l, rows);
        }
    }
    Ok(expand_union_rust(view, rows, cap))
}
