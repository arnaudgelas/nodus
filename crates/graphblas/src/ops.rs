//! T-013: safe wrappers over GraphBLAS's operations surface -- built-in
//! semirings/monoids/binary/unary/index-unary ops, and the ops that
//! actually use them (`mxm`/`mxv`/`vxm`, element-wise, `apply`, `select`,
//! `reduce`, `assign`/`extract`, `transpose`).
//!
//! Not the full built-in catalogue (hundreds of type/operator
//! combinations) -- only what the design docs' D-33''/positional-semiring
//! discussion and this crate's own tests actually exercise. Widen the
//! constant lists below (and `graphblas-sys`'s bindgen allow-list) as real
//! callers need more.
//!
//! Masks are always passed as `Option<&Matrix<bool>>`/`Option<&Vector<bool>>`
//! (GraphBLAS masks are usually structural or boolean-valued in this
//! codebase's usage); `accum` is always `Option<BinaryOp>`; `desc` is
//! always `Option<ffi::GrB_Descriptor>` (pass one of
//! [`crate::descriptor::Predefined`]'s raw handles, or an owned
//! [`crate::descriptor::Descriptor`]'s).

use graphblas_sys as ffi;

use crate::container::PublishedMatrix;
use crate::{check, Context, GraphBlasType, Matrix, Result, Scalar, Vector};

/// A raw, always-valid built-in `GrB_Semiring` handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Semiring(pub(crate) ffi::GrB_Semiring);

/// A raw, always-valid built-in `GrB_Monoid` handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Monoid(pub(crate) ffi::GrB_Monoid);

/// A raw, always-valid built-in `GrB_BinaryOp` handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BinaryOp(pub(crate) ffi::GrB_BinaryOp);

/// A raw, always-valid built-in `GrB_UnaryOp` handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnaryOp(pub(crate) ffi::GrB_UnaryOp);

/// A raw, always-valid built-in `GrB_IndexUnaryOp` handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexUnaryOp(pub(crate) ffi::GrB_IndexUnaryOp);

macro_rules! builtin_const {
    ($ty:ident, $method:ident, $konst:ident) => {
        impl $ty {
            #[doc = concat!("The built-in `", stringify!($konst), "`.")]
            pub fn $method(_ctx: &Context) -> Self {
                // SAFETY: `$konst` is a process-lifetime built-in constant;
                // valid to read once GraphBLAS is initialized, which
                // holding a `&Context` attests to.
                unsafe { $ty(ffi::$konst) }
            }
        }
    };
}

// Semirings actually used below/in tests. The design's "at minimum"
// requirements (`GrB_LOR_LAND_SEMIRING_BOOL`, `GxB_ANY_PAIR_BOOL`, a
// `MIN_FIRSTI`-family positional semiring) plus the arithmetic ones needed
// for a real numeric `mxm` test.
builtin_const!(Semiring, lor_land_bool, GrB_LOR_LAND_SEMIRING_BOOL);
builtin_const!(Semiring, land_lor_bool, GrB_LAND_LOR_SEMIRING_BOOL);
builtin_const!(Semiring, plus_times_fp64, GrB_PLUS_TIMES_SEMIRING_FP64);
builtin_const!(Semiring, plus_times_int64, GrB_PLUS_TIMES_SEMIRING_INT64);
builtin_const!(Semiring, min_plus_int64, GrB_MIN_PLUS_SEMIRING_INT64);
builtin_const!(Semiring, min_plus_fp64, GrB_MIN_PLUS_SEMIRING_FP64);
builtin_const!(Semiring, any_pair_bool, GxB_ANY_PAIR_BOOL);
builtin_const!(Semiring, min_firsti_int32, GxB_MIN_FIRSTI_INT32);
builtin_const!(Semiring, min_firsti_int64, GxB_MIN_FIRSTI_INT64);
builtin_const!(Semiring, min_firsti1_int32, GxB_MIN_FIRSTI1_INT32);
builtin_const!(Semiring, min_firsti1_int64, GxB_MIN_FIRSTI1_INT64);
// T-070/T-071 analytics kernels (`nodus-algo`): `MIN_SECOND` is the
// label-propagation semiring for connected components, `MIN_SECONDI` the
// positional "smallest-indexed parent" semiring for BFS parents in `vxm`
// form (for `w' = u' * A`, SuiteSparse defines `SECONDI` as the row index
// `k` of `A(k, j)`, i.e. the frontier vertex; `FIRSTI` is the always-0 row
// of `u'`), `PLUS_PAIR` counts structural wedge closures for triangles.
builtin_const!(Semiring, min_second_int64, GrB_MIN_SECOND_SEMIRING_INT64);
builtin_const!(Semiring, min_secondi_int64, GxB_MIN_SECONDI_INT64);
builtin_const!(Semiring, plus_pair_int64, GxB_PLUS_PAIR_INT64);

builtin_const!(Monoid, lor_bool, GrB_LOR_MONOID_BOOL);
builtin_const!(Monoid, land_bool, GrB_LAND_MONOID_BOOL);
builtin_const!(Monoid, plus_fp64, GrB_PLUS_MONOID_FP64);
builtin_const!(Monoid, plus_int64, GrB_PLUS_MONOID_INT64);
builtin_const!(Monoid, min_int64, GrB_MIN_MONOID_INT64);
builtin_const!(Monoid, max_int64, GrB_MAX_MONOID_INT64);

builtin_const!(BinaryOp, first_bool, GrB_FIRST_BOOL);
builtin_const!(BinaryOp, second_bool, GrB_SECOND_BOOL);
builtin_const!(BinaryOp, oneb_bool, GrB_ONEB_BOOL);
builtin_const!(BinaryOp, lor, GrB_LOR);
builtin_const!(BinaryOp, land, GrB_LAND);
builtin_const!(BinaryOp, lxor, GrB_LXOR);
builtin_const!(BinaryOp, eq_bool, GrB_EQ_BOOL);
builtin_const!(BinaryOp, plus_fp64, GrB_PLUS_FP64);
builtin_const!(BinaryOp, times_fp64, GrB_TIMES_FP64);
builtin_const!(BinaryOp, min_fp64, GrB_MIN_FP64);
builtin_const!(BinaryOp, max_fp64, GrB_MAX_FP64);
builtin_const!(BinaryOp, plus_int64, GrB_PLUS_INT64);
builtin_const!(BinaryOp, times_int64, GrB_TIMES_INT64);
builtin_const!(BinaryOp, min_int64, GrB_MIN_INT64);
builtin_const!(BinaryOp, max_int64, GrB_MAX_INT64);
builtin_const!(BinaryOp, second_int64, GrB_SECOND_INT64);
builtin_const!(BinaryOp, minus_fp64, GrB_MINUS_FP64);

builtin_const!(UnaryOp, identity_bool, GrB_IDENTITY_BOOL);
builtin_const!(UnaryOp, identity_fp64, GrB_IDENTITY_FP64);
builtin_const!(UnaryOp, identity_int64, GrB_IDENTITY_INT64);
builtin_const!(UnaryOp, ainv_fp64, GrB_AINV_FP64);
builtin_const!(UnaryOp, ainv_int64, GrB_AINV_INT64);
builtin_const!(UnaryOp, lnot, GrB_LNOT);
builtin_const!(UnaryOp, abs_fp64, GrB_ABS_FP64);

builtin_const!(IndexUnaryOp, valuene_bool, GrB_VALUENE_BOOL);
builtin_const!(IndexUnaryOp, valuene_fp64, GrB_VALUENE_FP64);
builtin_const!(IndexUnaryOp, valuene_int64, GrB_VALUENE_INT64);
builtin_const!(IndexUnaryOp, valuegt_fp64, GrB_VALUEGT_FP64);
builtin_const!(IndexUnaryOp, valuegt_int64, GrB_VALUEGT_INT64);
builtin_const!(IndexUnaryOp, offdiag, GrB_OFFDIAG);
builtin_const!(IndexUnaryOp, rowle, GrB_ROWLE);
builtin_const!(IndexUnaryOp, rowindex_int64, GrB_ROWINDEX_INT64);
builtin_const!(IndexUnaryOp, tril, GrB_TRIL);
builtin_const!(IndexUnaryOp, valuege_int64, GrB_VALUEGE_INT64);

fn opt_raw<H: Copy + OptNull, W>(w: Option<&W>, raw: impl Fn(&W) -> H) -> H {
    match w {
        Some(w) => raw(w),
        None => H::null(),
    }
}

/// Small helper trait so `opt_raw` can produce a null pointer generically
/// for whichever raw GraphBLAS handle type is in play.
trait OptNull: Copy {
    fn null() -> Self;
}
impl OptNull for ffi::GrB_Matrix {
    fn null() -> Self {
        std::ptr::null_mut()
    }
}
impl OptNull for ffi::GrB_Vector {
    fn null() -> Self {
        std::ptr::null_mut()
    }
}
impl OptNull for ffi::GrB_BinaryOp {
    fn null() -> Self {
        std::ptr::null_mut()
    }
}

fn desc_raw(desc: Option<ffi::GrB_Descriptor>) -> ffi::GrB_Descriptor {
    desc.unwrap_or(std::ptr::null_mut())
}

fn accum_raw(accum: Option<BinaryOp>) -> ffi::GrB_BinaryOp {
    accum.map(|op| op.0).unwrap_or(std::ptr::null_mut())
}

/// `C<Mask> = accum(C, A*B)` over `semiring` (T-013's whole reason to
/// exist). `TAB` is `A`/`B`'s element type; `TC` is `C`'s (usually the
/// same, but a positional semiring like `GxB_MIN_FIRSTI_INT64` maps
/// e.g. bool inputs to an int64 output).
pub fn mxm<TC: GraphBlasType, TAB: GraphBlasType>(
    c: &mut Matrix<TC>,
    mask: Option<&Matrix<bool>>,
    accum: Option<BinaryOp>,
    semiring: Semiring,
    a: &Matrix<TAB>,
    b: &Matrix<TAB>,
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: all handles come from live `Matrix`/`Descriptor` wrappers
    // (or are null, which `GrB_mxm` treats as "no mask"/"no accum"/
    // "default descriptor").
    let info = unsafe {
        ffi::GrB_mxm(
            c.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            semiring.0,
            a.as_raw(),
            b.as_raw(),
            desc_raw(desc),
        )
    };
    check(info)
}

/// `w<mask> = accum(w, A*u)`.
pub fn mxv<TW: GraphBlasType, TAU: GraphBlasType>(
    w: &mut Vector<TW>,
    mask: Option<&Vector<bool>>,
    accum: Option<BinaryOp>,
    semiring: Semiring,
    a: &Matrix<TAU>,
    u: &Vector<TAU>,
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: see `mxm`.
    let info = unsafe {
        ffi::GrB_mxv(
            w.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            semiring.0,
            a.as_raw(),
            u.as_raw(),
            desc_raw(desc),
        )
    };
    check(info)
}

/// `w'<mask> = accum(w, u'*A)`.
pub fn vxm<TW: GraphBlasType, TAU: GraphBlasType>(
    w: &mut Vector<TW>,
    mask: Option<&Vector<bool>>,
    accum: Option<BinaryOp>,
    semiring: Semiring,
    u: &Vector<TAU>,
    a: &Matrix<TAU>,
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: see `mxm`.
    let info = unsafe {
        ffi::GrB_vxm(
            w.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            semiring.0,
            u.as_raw(),
            a.as_raw(),
            desc_raw(desc),
        )
    };
    check(info)
}

/// `w<mask> = accum(w, A*u)`, with `A` a **published** (read-only) matrix
/// (T-034) instead of an owned [`Matrix`]. Otherwise identical to [`mxv`];
/// see that function's doc comment. Covered by `PublishedMatrix`'s `Sync`
/// audit (`container.rs`): this is exactly T-015-P's tested `mxv` op, just
/// with `A` sourced from a published matrix, which is a normal, permitted
/// GraphBLAS input regardless of how the caller obtained the handle.
pub fn mxv_published<TW: GraphBlasType, TAU: GraphBlasType>(
    w: &mut Vector<TW>,
    mask: Option<&Vector<bool>>,
    accum: Option<BinaryOp>,
    semiring: Semiring,
    a: &PublishedMatrix<TAU>,
    u: &Vector<TAU>,
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: see `mxv` -- `a.as_raw()` is a valid, materialized `GrB_Matrix`
    // (read-only, but that is irrelevant to `A`'s role as an input operand).
    let info = unsafe {
        ffi::GrB_mxv(
            w.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            semiring.0,
            a.as_raw(),
            u.as_raw(),
            desc_raw(desc),
        )
    };
    check(info)
}

/// `w'<mask> = accum(w, u'*A)`, with `A` a **published** (read-only) matrix
/// (T-034) instead of an owned [`Matrix`]. Otherwise identical to [`vxm`];
/// see [`mxv_published`]'s doc comment for the `Sync` coverage note.
pub fn vxm_published<TW: GraphBlasType, TAU: GraphBlasType>(
    w: &mut Vector<TW>,
    mask: Option<&Vector<bool>>,
    accum: Option<BinaryOp>,
    semiring: Semiring,
    u: &Vector<TAU>,
    a: &PublishedMatrix<TAU>,
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: see `vxm`.
    let info = unsafe {
        ffi::GrB_vxm(
            w.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            semiring.0,
            u.as_raw(),
            a.as_raw(),
            desc_raw(desc),
        )
    };
    check(info)
}

/// `C<Mask> = accum(C, A.*B)` (set intersection), using a semiring's
/// multiplicative operator.
pub fn ewise_mult_semiring<T: GraphBlasType>(
    c: &mut Matrix<T>,
    mask: Option<&Matrix<bool>>,
    accum: Option<BinaryOp>,
    semiring: Semiring,
    a: &Matrix<T>,
    b: &Matrix<T>,
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: see `mxm`.
    let info = unsafe {
        ffi::GrB_Matrix_eWiseMult_Semiring(
            c.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            semiring.0,
            a.as_raw(),
            b.as_raw(),
            desc_raw(desc),
        )
    };
    check(info)
}

/// `C<Mask> = accum(C, A.*B)` using a plain binary operator.
pub fn ewise_mult_binaryop<T: GraphBlasType>(
    c: &mut Matrix<T>,
    mask: Option<&Matrix<bool>>,
    accum: Option<BinaryOp>,
    op: BinaryOp,
    a: &Matrix<T>,
    b: &Matrix<T>,
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: see `mxm`.
    let info = unsafe {
        ffi::GrB_Matrix_eWiseMult_BinaryOp(
            c.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            op.0,
            a.as_raw(),
            b.as_raw(),
            desc_raw(desc),
        )
    };
    check(info)
}

/// `C<Mask> = accum(C, A+B)` (set union) using a semiring's additive
/// (monoid) operator as the combining function.
pub fn ewise_add_semiring<T: GraphBlasType>(
    c: &mut Matrix<T>,
    mask: Option<&Matrix<bool>>,
    accum: Option<BinaryOp>,
    semiring: Semiring,
    a: &Matrix<T>,
    b: &Matrix<T>,
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: see `mxm`.
    let info = unsafe {
        ffi::GrB_Matrix_eWiseAdd_Semiring(
            c.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            semiring.0,
            a.as_raw(),
            b.as_raw(),
            desc_raw(desc),
        )
    };
    check(info)
}

/// `C<Mask> = accum(C, A+B)` using a plain binary operator.
pub fn ewise_add_binaryop<T: GraphBlasType>(
    c: &mut Matrix<T>,
    mask: Option<&Matrix<bool>>,
    accum: Option<BinaryOp>,
    op: BinaryOp,
    a: &Matrix<T>,
    b: &Matrix<T>,
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: see `mxm`.
    let info = unsafe {
        ffi::GrB_Matrix_eWiseAdd_BinaryOp(
            c.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            op.0,
            a.as_raw(),
            b.as_raw(),
            desc_raw(desc),
        )
    };
    check(info)
}

/// `C<Mask> = accum(C, op(A))` (or `op(A')` with a transpose descriptor).
pub fn apply<TC: GraphBlasType, TA: GraphBlasType>(
    c: &mut Matrix<TC>,
    mask: Option<&Matrix<bool>>,
    accum: Option<BinaryOp>,
    op: UnaryOp,
    a: &Matrix<TA>,
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: see `mxm`.
    let info = unsafe {
        ffi::GrB_Matrix_apply(
            c.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            op.0,
            a.as_raw(),
            desc_raw(desc),
        )
    };
    check(info)
}

/// `C<Mask> = accum(C, op(A, y))` -- select entries satisfying an
/// index-unary predicate against scalar `y` (e.g. `VALUENE` to drop zeros,
/// `OFFDIAG` to drop the diagonal).
pub fn select<T: GraphBlasType, TY: GraphBlasType>(
    c: &mut Matrix<T>,
    mask: Option<&Matrix<bool>>,
    accum: Option<BinaryOp>,
    op: IndexUnaryOp,
    a: &Matrix<T>,
    y: &Scalar<TY>,
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: see `mxm`.
    let info = unsafe {
        ffi::GrB_Matrix_select_Scalar(
            c.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            op.0,
            a.as_raw(),
            y.as_raw(),
            desc_raw(desc),
        )
    };
    check(info)
}

/// `c = accum(c, reduce_to_scalar(A))` over a monoid.
pub fn reduce_to_scalar<T: GraphBlasType>(
    a: &Matrix<T>,
    accum: Option<BinaryOp>,
    monoid: Monoid,
    desc: Option<ffi::GrB_Descriptor>,
    ctx: &Context,
) -> Result<Scalar<T>> {
    let out = Scalar::<T>::new(ctx)?;
    // SAFETY: see `mxm`; `out.as_raw()` is a freshly created, valid
    // `GrB_Scalar`.
    let info = unsafe {
        ffi::GrB_Matrix_reduce_Monoid_Scalar(
            out.as_raw(),
            accum_raw(accum),
            monoid.0,
            a.as_raw(),
            desc_raw(desc),
        )
    };
    check(info)?;
    Ok(out)
}

/// `C<Mask> = accum(C, A')`.
pub fn transpose<T: GraphBlasType>(
    c: &mut Matrix<T>,
    mask: Option<&Matrix<bool>>,
    accum: Option<BinaryOp>,
    a: &Matrix<T>,
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: see `mxm`.
    let info = unsafe {
        ffi::GrB_transpose(
            c.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            a.as_raw(),
            desc_raw(desc),
        )
    };
    check(info)
}

/// `C<Mask>(I,J) = accum(C(I,J), A)`. `rows`/`cols` are explicit index
/// lists (this v0 wrapper does not expose the `GrB_ALL` "everything"
/// sentinel -- pass the full `0..n` range explicitly if that's needed).
#[allow(clippy::too_many_arguments)]
pub fn assign<T: GraphBlasType>(
    c: &mut Matrix<T>,
    mask: Option<&Matrix<bool>>,
    accum: Option<BinaryOp>,
    a: &Matrix<T>,
    rows: &[u64],
    cols: &[u64],
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: see `mxm`; `rows`/`cols` are valid slices the C API only
    // reads from.
    let info = unsafe {
        ffi::GrB_Matrix_assign(
            c.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            a.as_raw(),
            rows.as_ptr(),
            rows.len() as u64,
            cols.as_ptr(),
            cols.len() as u64,
            desc_raw(desc),
        )
    };
    check(info)
}

/// `C<M> = accum(C, A(I,J))`. Same `rows`/`cols` limitation as `assign`.
#[allow(clippy::too_many_arguments)]
pub fn extract<T: GraphBlasType>(
    c: &mut Matrix<T>,
    mask: Option<&Matrix<bool>>,
    accum: Option<BinaryOp>,
    a: &Matrix<T>,
    rows: &[u64],
    cols: &[u64],
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: see `assign`.
    let info = unsafe {
        ffi::GrB_Matrix_extract(
            c.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            a.as_raw(),
            rows.as_ptr(),
            rows.len() as u64,
            cols.as_ptr(),
            cols.len() as u64,
            desc_raw(desc),
        )
    };
    check(info)
}

// ---------------------------------------------------------------------------
// T-070/T-071 (analytics on live-induced views, `nodus-algo`): the vector-
// side and reduction wrappers the native BFS / CC / PageRank / triangle-count
// kernels need. Same conventions as everything above (optional mask, accum,
// raw descriptor). Type parameters are kept independent where GraphBLAS
// typecasts (a BOOL adjacency matrix against an INT64/FP64 vector), which
// the `mxv`/`vxm` wrappers above deliberately do not allow.
// ---------------------------------------------------------------------------

/// `w<mask> = accum(w, A*u)`, with `A` and `u` of independent element types
/// (GraphBLAS typecasts, e.g. a BOOL pattern matrix times an FP64 vector
/// under `PLUS_TIMES_FP64` treats `true` as `1.0`).
pub fn mxv_mixed<TW: GraphBlasType, TA: GraphBlasType, TU: GraphBlasType>(
    w: &mut Vector<TW>,
    mask: Option<&Vector<bool>>,
    accum: Option<BinaryOp>,
    semiring: Semiring,
    a: &Matrix<TA>,
    u: &Vector<TU>,
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: every handle is valid (owned wrappers); `semiring` is a
    // built-in constant; GraphBLAS validates type compatibility itself.
    let info = unsafe {
        ffi::GrB_mxv(
            w.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            semiring.0,
            a.as_raw(),
            u.as_raw(),
            desc_raw(desc),
        )
    };
    check(info)
}

/// `w'<mask> = accum(w', u'*A)`, with `u` and `A` of independent element
/// types (see [`mxv_mixed`]).
pub fn vxm_mixed<TW: GraphBlasType, TU: GraphBlasType, TA: GraphBlasType>(
    w: &mut Vector<TW>,
    mask: Option<&Vector<bool>>,
    accum: Option<BinaryOp>,
    semiring: Semiring,
    u: &Vector<TU>,
    a: &Matrix<TA>,
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: see `mxv_mixed`.
    let info = unsafe {
        ffi::GrB_vxm(
            w.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            semiring.0,
            u.as_raw(),
            a.as_raw(),
            desc_raw(desc),
        )
    };
    check(info)
}

/// `w<mask> = accum(w, u (+) v)` -- vector element-wise union under `op`.
pub fn vector_ewise_add_binaryop<T: GraphBlasType>(
    w: &mut Vector<T>,
    mask: Option<&Vector<bool>>,
    accum: Option<BinaryOp>,
    op: BinaryOp,
    u: &Vector<T>,
    v: &Vector<T>,
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: valid owned handles; `op` is a built-in constant.
    let info = unsafe {
        ffi::GrB_Vector_eWiseAdd_BinaryOp(
            w.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            op.0,
            u.as_raw(),
            v.as_raw(),
            desc_raw(desc),
        )
    };
    check(info)
}

/// `w<mask> = accum(w, u (.*) v)` -- vector element-wise intersection under `op`.
pub fn vector_ewise_mult_binaryop<T: GraphBlasType>(
    w: &mut Vector<T>,
    mask: Option<&Vector<bool>>,
    accum: Option<BinaryOp>,
    op: BinaryOp,
    u: &Vector<T>,
    v: &Vector<T>,
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: valid owned handles; `op` is a built-in constant.
    let info = unsafe {
        ffi::GrB_Vector_eWiseMult_BinaryOp(
            w.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            op.0,
            u.as_raw(),
            v.as_raw(),
            desc_raw(desc),
        )
    };
    check(info)
}

/// `w<mask> = accum(w, op(u))` -- vector unary apply.
pub fn vector_apply<TW: GraphBlasType, TU: GraphBlasType>(
    w: &mut Vector<TW>,
    mask: Option<&Vector<bool>>,
    accum: Option<BinaryOp>,
    op: UnaryOp,
    u: &Vector<TU>,
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: valid owned handles; `op` is a built-in constant.
    let info = unsafe {
        ffi::GrB_Vector_apply(
            w.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            op.0,
            u.as_raw(),
            desc_raw(desc),
        )
    };
    check(info)
}

/// `w<mask>(:) = accum(w, s)` -- assign one scalar to every index of `w`
/// (`GrB_ALL`), so with a mask this is "set the masked entries to `s`" and
/// without one it makes `w` dense.
pub fn vector_assign_scalar<T: GraphBlasType>(
    w: &mut Vector<T>,
    mask: Option<&Vector<bool>>,
    accum: Option<BinaryOp>,
    s: &Scalar<T>,
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    let n = w.size()?;
    // SAFETY: valid owned handles; `GrB_ALL` is the library's static
    // "all indices" marker, valid to read once GraphBLAS is initialised
    // (which owning a `Vector` attests to); `n` is `w`'s real size.
    let info = unsafe {
        ffi::GrB_Vector_assign_Scalar(
            w.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            s.as_raw(),
            ffi::GrB_ALL,
            n,
            desc_raw(desc),
        )
    };
    check(info)
}

/// `w<mask>(:) = accum(w, u)` -- assign a whole same-size vector into `w`
/// (`GrB_ALL`), typically under a structural mask to merge `u`'s entries
/// into `w` without touching the rest.
pub fn vector_assign<T: GraphBlasType>(
    w: &mut Vector<T>,
    mask: Option<&Vector<bool>>,
    accum: Option<BinaryOp>,
    u: &Vector<T>,
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    let n = w.size()?;
    // SAFETY: see `vector_assign_scalar`.
    let info = unsafe {
        ffi::GrB_Vector_assign(
            w.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            u.as_raw(),
            ffi::GrB_ALL,
            n,
            desc_raw(desc),
        )
    };
    check(info)
}

/// `w<mask> = accum(w, u(indices))` -- gather `u` at an explicit index list
/// (`w.size() == indices.len()`). Used for pointer-jumping (`f = f[f]`) in
/// the connected-components kernel.
pub fn vector_extract_indices<T: GraphBlasType>(
    w: &mut Vector<T>,
    mask: Option<&Vector<bool>>,
    accum: Option<BinaryOp>,
    u: &Vector<T>,
    indices: &[u64],
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: valid owned handles; `indices` is a valid slice the C API
    // only reads, with its length passed alongside.
    let info = unsafe {
        ffi::GrB_Vector_extract(
            w.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            u.as_raw(),
            indices.as_ptr(),
            indices.len() as u64,
            desc_raw(desc),
        )
    };
    check(info)
}

/// `w<mask> = accum(w, select(op, u, y))` -- vector select.
pub fn vector_select<T: GraphBlasType, TY: GraphBlasType>(
    w: &mut Vector<T>,
    mask: Option<&Vector<bool>>,
    accum: Option<BinaryOp>,
    op: IndexUnaryOp,
    u: &Vector<T>,
    y: &Scalar<TY>,
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: valid owned handles; `op` is a built-in constant.
    let info = unsafe {
        ffi::GrB_Vector_select_Scalar(
            w.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            op.0,
            u.as_raw(),
            y.as_raw(),
            desc_raw(desc),
        )
    };
    check(info)
}

/// Reduce every entry of `u` to one scalar under `monoid`. The result holds
/// no entry (`None` from `Scalar::extract_element`) when `u` is empty.
pub fn vector_reduce_to_scalar<T: GraphBlasType>(
    u: &Vector<T>,
    accum: Option<BinaryOp>,
    monoid: Monoid,
    desc: Option<ffi::GrB_Descriptor>,
    ctx: &Context,
) -> Result<Scalar<T>> {
    let out = Scalar::<T>::new(ctx)?;
    // SAFETY: `out` is a freshly-created valid `GrB_Scalar`; `u` is a valid
    // owned handle; `monoid` is a built-in constant.
    let info = unsafe {
        ffi::GrB_Vector_reduce_Monoid_Scalar(
            out.as_raw(),
            accum_raw(accum),
            monoid.0,
            u.as_raw(),
            desc_raw(desc),
        )
    };
    check(info)?;
    Ok(out)
}

/// `w<mask> = accum(w, reduce_rows(A))` -- reduce each row of `A` to one
/// entry of `w` under `monoid` (row degrees with `PLUS_INT64` on a BOOL
/// pattern, typecast). Pass `GrB_DESC_T0` to reduce columns instead.
pub fn matrix_reduce_to_vector<TW: GraphBlasType, TA: GraphBlasType>(
    w: &mut Vector<TW>,
    mask: Option<&Vector<bool>>,
    accum: Option<BinaryOp>,
    monoid: Monoid,
    a: &Matrix<TA>,
    desc: Option<ffi::GrB_Descriptor>,
) -> Result<()> {
    // SAFETY: valid owned handles; `monoid` is a built-in constant.
    let info = unsafe {
        ffi::GrB_Matrix_reduce_Monoid(
            w.as_raw(),
            opt_raw(mask, |m| m.as_raw()),
            accum_raw(accum),
            monoid.0,
            a.as_raw(),
            desc_raw(desc),
        )
    };
    check(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The actual point of this crate: `mxm` with a real numeric semiring,
    /// checked against a hand-computed expected value.
    ///
    /// A = [[1,2],[3,4]], B = [[5,6],[7,8]] (both FP64, dense via
    /// `set_element` on every cell). A*B (standard matmul) =
    /// [[1*5+2*7, 1*6+2*8],[3*5+4*7, 3*6+4*8]] = [[19,22],[43,50]].
    #[test]
    fn mxm_plus_times_fp64_matches_hand_computed_matmul() {
        let ctx = Context::new();
        let mut a = Matrix::<f64>::new(&ctx, 2, 2).unwrap();
        let mut b = Matrix::<f64>::new(&ctx, 2, 2).unwrap();
        a.set_element(0, 0, 1.0).unwrap();
        a.set_element(0, 1, 2.0).unwrap();
        a.set_element(1, 0, 3.0).unwrap();
        a.set_element(1, 1, 4.0).unwrap();
        b.set_element(0, 0, 5.0).unwrap();
        b.set_element(0, 1, 6.0).unwrap();
        b.set_element(1, 0, 7.0).unwrap();
        b.set_element(1, 1, 8.0).unwrap();
        a.wait().unwrap();
        b.wait().unwrap();

        let mut c = Matrix::<f64>::new(&ctx, 2, 2).unwrap();
        mxm(
            &mut c,
            None,
            None,
            Semiring::plus_times_fp64(&ctx),
            &a,
            &b,
            None,
        )
        .unwrap();
        c.wait().unwrap();

        let expected = [[19.0, 22.0], [43.0, 50.0]];
        for i in 0..2u64 {
            for j in 0..2u64 {
                assert_eq!(
                    c.extract_element(i, j).unwrap(),
                    Some(expected[i as usize][j as usize]),
                    "C[{i},{j}]"
                );
            }
        }
    }

    /// `GrB_LOR_LAND_SEMIRING_BOOL`: boolean adjacency composition. A is a
    /// 3-cycle (0->1, 1->2, 2->0); A*A should be the 2-step reachability
    /// (0->2, 1->0, 2->1).
    #[test]
    fn mxm_lor_land_bool_two_step_reachability() {
        let ctx = Context::new();
        let mut a = Matrix::<bool>::new(&ctx, 3, 3).unwrap();
        a.set_element(0, 1, true).unwrap();
        a.set_element(1, 2, true).unwrap();
        a.set_element(2, 0, true).unwrap();
        a.wait().unwrap();

        let mut c = Matrix::<bool>::new(&ctx, 3, 3).unwrap();
        mxm(
            &mut c,
            None,
            None,
            Semiring::lor_land_bool(&ctx),
            &a,
            &a,
            None,
        )
        .unwrap();
        c.wait().unwrap();

        assert_eq!(c.nvals().unwrap(), 3);
        assert_eq!(c.extract_element(0, 2).unwrap(), Some(true));
        assert_eq!(c.extract_element(1, 0).unwrap(), Some(true));
        assert_eq!(c.extract_element(2, 1).unwrap(), Some(true));
        assert_eq!(c.extract_element(0, 1).unwrap(), None);
    }

    /// `GxB_MIN_FIRSTI_INT32`: a positional semiring. For boolean A, B with
    /// a single overlapping k per (i,j), `C(i,j) = min over k of
    /// (FIRSTI applied to A(i,k),B(k,j)) = k` (0-based row index of A). Used
    /// by the design's D-33'' row-lookup-adjacent machinery.
    #[test]
    fn mxm_min_firsti_positional_semiring() {
        let ctx = Context::new();
        // A: 1x2 all-true row vector-as-matrix (1 row, 2 cols): A(0,0)=A(0,1)=true.
        let mut a = Matrix::<bool>::new(&ctx, 1, 2).unwrap();
        a.set_element(0, 0, true).unwrap();
        a.set_element(0, 1, true).unwrap();
        a.wait().unwrap();
        // B: 2x1 all-true column: B(0,0)=B(1,0)=true.
        let mut b = Matrix::<bool>::new(&ctx, 2, 1).unwrap();
        b.set_element(0, 0, true).unwrap();
        b.set_element(1, 0, true).unwrap();
        b.wait().unwrap();

        let mut c = Matrix::<i32>::new(&ctx, 1, 1).unwrap();
        mxm(
            &mut c,
            None,
            None,
            Semiring::min_firsti_int32(&ctx),
            &a,
            &b,
            None,
        )
        .unwrap();
        c.wait().unwrap();
        // Two candidate k in {0,1} both contribute (as GxB_FIRSTI returns
        // the 0-based row index of A, i.e. k itself here since A has 1
        // row... wait: FIRSTI returns the row index of the *first* input
        // (A), which is always 0 for this 1-row A. MIN over k of 0 = 0.
        assert_eq!(c.extract_element(0, 0).unwrap(), Some(0));
    }

    #[test]
    fn vxm_and_mxv_agree_via_transpose() {
        let ctx = Context::new();
        // A: 2x2 = [[1,2],[3,4]] (FP64). u = [1, 1].
        let mut a = Matrix::<f64>::new(&ctx, 2, 2).unwrap();
        a.set_element(0, 0, 1.0).unwrap();
        a.set_element(0, 1, 2.0).unwrap();
        a.set_element(1, 0, 3.0).unwrap();
        a.set_element(1, 1, 4.0).unwrap();
        a.wait().unwrap();
        let mut u = Vector::<f64>::new(&ctx, 2).unwrap();
        u.set_element(0, 1.0).unwrap();
        u.set_element(1, 1.0).unwrap();
        u.wait().unwrap();

        // mxv: w = A*u = [1+2, 3+4] = [3, 7].
        let mut w = Vector::<f64>::new(&ctx, 2).unwrap();
        mxv(
            &mut w,
            None,
            None,
            Semiring::plus_times_fp64(&ctx),
            &a,
            &u,
            None,
        )
        .unwrap();
        w.wait().unwrap();
        assert_eq!(w.extract_element(0).unwrap(), Some(3.0));
        assert_eq!(w.extract_element(1).unwrap(), Some(7.0));

        // vxm: w' = u'*A = [1*1+1*3, 1*2+1*4] = [4, 6].
        let mut w2 = Vector::<f64>::new(&ctx, 2).unwrap();
        vxm(
            &mut w2,
            None,
            None,
            Semiring::plus_times_fp64(&ctx),
            &u,
            &a,
            None,
        )
        .unwrap();
        w2.wait().unwrap();
        assert_eq!(w2.extract_element(0).unwrap(), Some(4.0));
        assert_eq!(w2.extract_element(1).unwrap(), Some(6.0));
    }

    #[test]
    fn ewise_mult_and_add_semiring() {
        let ctx = Context::new();
        let mut a = Matrix::<f64>::new(&ctx, 2, 2).unwrap();
        a.set_element(0, 0, 2.0).unwrap();
        a.set_element(0, 1, 3.0).unwrap();
        a.wait().unwrap();
        let mut b = Matrix::<f64>::new(&ctx, 2, 2).unwrap();
        b.set_element(0, 0, 5.0).unwrap();
        b.set_element(1, 1, 9.0).unwrap();
        b.wait().unwrap();

        // A .* B (intersection): only (0,0) overlaps -> 2*5=10.
        let mut mult = Matrix::<f64>::new(&ctx, 2, 2).unwrap();
        ewise_mult_semiring(
            &mut mult,
            None,
            None,
            Semiring::plus_times_fp64(&ctx),
            &a,
            &b,
            None,
        )
        .unwrap();
        mult.wait().unwrap();
        assert_eq!(mult.nvals().unwrap(), 1);
        assert_eq!(mult.extract_element(0, 0).unwrap(), Some(10.0));

        // A + B (union, plus-times semiring's additive op = plus):
        // (0,0)=2+5=7, (0,1)=3, (1,1)=9.
        let mut add = Matrix::<f64>::new(&ctx, 2, 2).unwrap();
        ewise_add_semiring(
            &mut add,
            None,
            None,
            Semiring::plus_times_fp64(&ctx),
            &a,
            &b,
            None,
        )
        .unwrap();
        add.wait().unwrap();
        assert_eq!(add.nvals().unwrap(), 3);
        assert_eq!(add.extract_element(0, 0).unwrap(), Some(7.0));
        assert_eq!(add.extract_element(0, 1).unwrap(), Some(3.0));
        assert_eq!(add.extract_element(1, 1).unwrap(), Some(9.0));
    }

    #[test]
    fn apply_ainv_negates_every_entry() {
        let ctx = Context::new();
        let mut a = Matrix::<f64>::new(&ctx, 2, 2).unwrap();
        a.set_element(0, 0, 5.0).unwrap();
        a.set_element(1, 1, -3.0).unwrap();
        a.wait().unwrap();

        let mut c = Matrix::<f64>::new(&ctx, 2, 2).unwrap();
        apply(&mut c, None, None, UnaryOp::ainv_fp64(&ctx), &a, None).unwrap();
        c.wait().unwrap();
        assert_eq!(c.extract_element(0, 0).unwrap(), Some(-5.0));
        assert_eq!(c.extract_element(1, 1).unwrap(), Some(3.0));
    }

    #[test]
    fn select_offdiag_drops_the_diagonal() {
        let ctx = Context::new();
        let mut a = Matrix::<f64>::new(&ctx, 3, 3).unwrap();
        a.set_element(0, 0, 1.0).unwrap();
        a.set_element(1, 1, 1.0).unwrap();
        a.set_element(0, 1, 9.0).unwrap();
        a.wait().unwrap();

        // `GxB_OFFDIAG` is purely index-based, but `GrB_Matrix_select_Scalar`
        // still requires a non-empty `y` scalar to dispatch through.
        let y = Scalar::<i64>::new(&ctx).unwrap();
        // SAFETY: `y.as_raw()` is a freshly created, valid `GrB_Scalar`.
        let info = unsafe { ffi::GrB_Scalar_setElement_INT64(y.as_raw(), 0) };
        assert_eq!(info, ffi::GrB_Info::GrB_SUCCESS);
        let mut c = Matrix::<f64>::new(&ctx, 3, 3).unwrap();
        select(&mut c, None, None, IndexUnaryOp::offdiag(&ctx), &a, &y, None).unwrap();
        c.wait().unwrap();
        assert_eq!(c.nvals().unwrap(), 1);
        assert_eq!(c.extract_element(0, 1).unwrap(), Some(9.0));
    }

    #[test]
    fn reduce_to_scalar_sums_all_entries() {
        let ctx = Context::new();
        let mut a = Matrix::<f64>::new(&ctx, 2, 2).unwrap();
        a.set_element(0, 0, 1.5).unwrap();
        a.set_element(0, 1, 2.5).unwrap();
        a.set_element(1, 0, 3.0).unwrap();
        a.wait().unwrap();

        let sum = reduce_to_scalar(&a, None, Monoid::plus_fp64(&ctx), None, &ctx).unwrap();
        let mut out: f64 = 0.0;
        // SAFETY: `sum.as_raw()` is a valid, freshly-populated GrB_Scalar
        // of type FP64.
        let info = unsafe { ffi::GrB_Scalar_extractElement_FP64(&mut out, sum.as_raw()) };
        assert_eq!(info, ffi::GrB_Info::GrB_SUCCESS);
        assert_eq!(out, 7.0);
    }

    #[test]
    fn transpose_swaps_rows_and_cols() {
        let ctx = Context::new();
        let mut a = Matrix::<f64>::new(&ctx, 2, 3).unwrap();
        a.set_element(0, 2, 9.0).unwrap();
        a.wait().unwrap();

        let mut c = Matrix::<f64>::new(&ctx, 3, 2).unwrap();
        transpose(&mut c, None, None, &a, None).unwrap();
        c.wait().unwrap();
        assert_eq!(c.extract_element(2, 0).unwrap(), Some(9.0));
    }

    #[test]
    fn extract_and_assign_a_submatrix() {
        let ctx = Context::new();
        let mut a = Matrix::<f64>::new(&ctx, 4, 4).unwrap();
        a.set_element(1, 1, 11.0).unwrap();
        a.set_element(1, 2, 12.0).unwrap();
        a.set_element(2, 1, 21.0).unwrap();
        a.set_element(2, 2, 22.0).unwrap();
        a.wait().unwrap();

        // Extract the 2x2 submatrix at rows/cols {1,2}.
        let mut c = Matrix::<f64>::new(&ctx, 2, 2).unwrap();
        extract(&mut c, None, None, &a, &[1, 2], &[1, 2], None).unwrap();
        c.wait().unwrap();
        assert_eq!(c.extract_element(0, 0).unwrap(), Some(11.0));
        assert_eq!(c.extract_element(1, 1).unwrap(), Some(22.0));

        // Assign it into the top-left 2x2 corner of a fresh matrix.
        let mut dst = Matrix::<f64>::new(&ctx, 4, 4).unwrap();
        assign(&mut dst, None, None, &c, &[0, 1], &[0, 1], None).unwrap();
        dst.wait().unwrap();
        assert_eq!(dst.extract_element(0, 0).unwrap(), Some(11.0));
        assert_eq!(dst.extract_element(1, 1).unwrap(), Some(22.0));
        assert_eq!(dst.extract_element(3, 3).unwrap(), None);
    }
}
