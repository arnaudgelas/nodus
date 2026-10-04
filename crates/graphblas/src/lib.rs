//! Safe core over `graphblas-sys` (T-012).
//!
//! This is a v0 skeleton, not the full safe core described in
//! `docs/design/01-architecture-overview.md` §3: it covers process init,
//! a `Context` (D-18), and `Matrix<T>`/`Vector<T>`/`Scalar<T>` with `new`,
//! `set_element`, `nvals`/`size`, `wait`, and `Drop`. Everything else
//! (containers/read-only publication per D-33'', ops, descriptors,
//! iterators, sparsity control) is T-013 and out of scope here -- see
//! `docs/V0-SCAFFOLD-STATUS.md`.

use std::marker::PhantomData;
use std::sync::Once;

use graphblas_sys as ffi;

pub mod container;
pub mod context_thread;
pub mod descriptor;
pub mod ops;

/// Errors surfaced from GraphBLAS calls, wrapping the raw `GrB_Info` code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphBlasError(pub ffi::GrB_Info);

impl std::fmt::Display for GraphBlasError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "GraphBLAS error: {:?}", self.0)
    }
}
impl std::error::Error for GraphBlasError {}

/// Convenience alias for a `Result` with [`GraphBlasError`] as the error type.
pub type Result<T> = std::result::Result<T, GraphBlasError>;

pub(crate) fn check(info: ffi::GrB_Info) -> Result<()> {
    if info == ffi::GrB_Info::GrB_SUCCESS {
        Ok(())
    } else {
        Err(GraphBlasError(info))
    }
}

static INIT: Once = Once::new();

/// Ensure `GrB_init` has been called exactly once for this process.
///
/// GraphBLAS's own contract (`GrB_init`/`GrB_finalize` docs in the 10.5.1
/// header) is that init must happen before any other call and must be
/// paired with exactly one `GrB_finalize`. v0 has no concept of shutting
/// GraphBLAS down mid-process (there is exactly one engine per process), so
/// this deliberately never calls `GrB_finalize` -- see
/// `docs/V0-SCAFFOLD-STATUS.md` for why that's the right call at this stage.
pub(crate) fn ensure_init() {
    INIT.call_once(|| {
        // SAFETY: guarded by `Once`, so this runs exactly once, before any
        // other GraphBLAS call in this process (all of which go through
        // this module).
        let info = unsafe { ffi::GrB_init(ffi::GrB_Mode::GrB_NONBLOCKING as i32) };
        assert_eq!(
            info,
            ffi::GrB_Info::GrB_SUCCESS,
            "GrB_init failed: {info:?}"
        );

        // D-04 ships the vendored GraphBLAS with `GRAPHBLAS_USE_JIT=OFF`, which defines
        // `NJIT` and clamps `GxB_JIT_C_CONTROL` to `GxB_JIT_RUN`. That is a *build-time*
        // property of the library this crate builds -- not of the library a given process
        // ends up bound to. §36.4: `nodus_py`'s extension module carries no rpath to the
        // vendored dylib (only the emitting crate's own targets get one, and `cargo test`
        // works solely because cargo sets `DYLD_FALLBACK_LIBRARY_PATH` itself), so inside
        // a Python process dyld can satisfy `@rpath/libgraphblas.10.dylib` from some other
        // GraphBLAS 10.x with the same install name -- e.g. Homebrew's `suite-sparse`,
        // which reports `GxB_JIT_C_CONTROL = GxB_JIT_ON`. That library's *first* JIT-needing
        // kernel tries to invoke a C compiler, fails, returns `GxB_JIT_ERROR` once, lowers
        // its own control to `GxB_JIT_LOAD` and punts to the generic kernel from then on --
        // exactly the "first call fails, every later one succeeds" anomaly §34.1 recorded.
        //
        // So turn the JIT off at runtime, in whatever library we are actually talking to.
        // On the vendored build this is a no-op (the control is already below `ON`); on a
        // JIT-enabled one it removes the whole compile-at-runtime path, which D-04 does not
        // want anyway (no runtime compiler, no cache directory, no `$HOME/.SuiteSparse`
        // writes). A failure here is deliberately *not* fatal: it means the library does not
        // know the option, which is itself a library with no JIT to disable.
        //
        // SAFETY: `GrB_GLOBAL` is a process-lifetime built-in handle and `GrB_init` has just
        // succeeded, so a global-option set is valid here.
        let _ = unsafe {
            ffi::GrB_Global_set_INT32(
                ffi::GrB_GLOBAL,
                ffi::GxB_JIT_Control::GxB_JIT_OFF as i32,
                ffi::GxB_Option_Field::GxB_JIT_C_CONTROL as std::os::raw::c_int,
            )
        };

        // D-32'': disable the global hyper-hash here, at init, rather than only on the first
        // publication.
        //
        // `container::publish`/`from_arena` already call this before publishing anything, so
        // no *published* object could ever trigger a lazy hash rebuild. But that left the
        // global at GraphBLAS's default (`1024`) in a process that had initialised the engine
        // and not yet published: T-082's `Database::check()` reads the global and reported
        // `HyperHashPolicy` on `Database::new().check()`, deterministically, while the same
        // rule passed in a full serial test run because some earlier test had already
        // published. The rule is right and the invariant was order-dependent, so the
        // invariant moved here: after this line, `GxB_HYPER_HASH == 0` for the life of the
        // process, from the first GraphBLAS call onwards. The publication-path calls stay
        // (they are `Once`-guarded and idempotent) so publication keeps asserting its own
        // precondition rather than trusting this one.
        //
        // A failure is not fatal for the same reason the JIT set above is not: it means the
        // library does not know the option.
        let _ = container::disable_hyper_hash_globally();
    });
}

/// A GraphBLAS execution context (D-18: one `GxB_Context` per thread).
///
/// v0 uses this only to guarantee `GrB_init` has run; per-thread
/// `NTHREADS`/`CHUNK` tuning via `GxB_Context_new`/`engage` is deferred to
/// T-013.
pub struct Context {
    _private: (),
}

impl Context {
    /// Create (or attach to) the process-wide GraphBLAS context.
    pub fn new() -> Self {
        ensure_init();
        Context { _private: () }
    }
}

impl Default for Context {
    fn default() -> Self {
        Self::new()
    }
}

/// Maps a Rust type to the corresponding built-in `GrB_Type` and the
/// specific `setElement`/`extractElement` FFI functions for it.
///
/// Implemented for the handful of scalar types T-012 needs. Widening this
/// (all GraphBLAS built-in types, user-defined types) is T-013.
pub trait GraphBlasType: Copy + Default + 'static {
    /// The built-in `GrB_Type` handle for this Rust type.
    ///
    /// # Safety
    /// Must be called after GraphBLAS has been initialized.
    unsafe fn grb_type() -> ffi::GrB_Type;

    /// A `GrB_BinaryOp` usable as the `dup` operator for `build`: "keep the
    /// later of two duplicate entries", matching `setElement`'s own
    /// overwrite semantics (T-013).
    ///
    /// # Safety
    /// Must be called after GraphBLAS has been initialized.
    unsafe fn dup_op() -> ffi::GrB_BinaryOp;

    /// # Safety
    /// `matrix` must be a valid, non-null `GrB_Matrix` handle whose type
    /// matches `Self::grb_type()`.
    unsafe fn matrix_set_element(
        matrix: ffi::GrB_Matrix,
        value: Self,
        row: u64,
        col: u64,
    ) -> ffi::GrB_Info;

    /// # Safety
    /// `matrix` must be a valid, non-null `GrB_Matrix` handle whose type
    /// matches `Self::grb_type()`.
    unsafe fn matrix_extract_element(
        matrix: ffi::GrB_Matrix,
        row: u64,
        col: u64,
    ) -> (ffi::GrB_Info, Self);

    /// # Safety
    /// `matrix` must be a valid, non-null, newly-sized `GrB_Matrix` handle
    /// whose type matches `Self::grb_type()`; `rows`/`cols`/`vals` must each
    /// have at least `nvals` elements.
    unsafe fn matrix_build(
        matrix: ffi::GrB_Matrix,
        rows: &[u64],
        cols: &[u64],
        vals: &[Self],
    ) -> ffi::GrB_Info;

    /// # Safety
    /// `matrix` must be a valid, non-null `GrB_Matrix` handle whose type
    /// matches `Self::grb_type()`; `nvals` must be `matrix`'s real `nvals()`.
    unsafe fn matrix_extract_tuples(
        matrix: ffi::GrB_Matrix,
        nvals: usize,
    ) -> (ffi::GrB_Info, Vec<u64>, Vec<u64>, Vec<Self>);

    /// # Safety
    /// `vector` must be a valid, non-null `GrB_Vector` handle whose type
    /// matches `Self::grb_type()`.
    unsafe fn vector_set_element(vector: ffi::GrB_Vector, value: Self, idx: u64) -> ffi::GrB_Info;

    /// # Safety
    /// `vector` must be a valid, non-null `GrB_Vector` handle whose type
    /// matches `Self::grb_type()`.
    unsafe fn vector_extract_element(
        vector: ffi::GrB_Vector,
        idx: u64,
    ) -> (ffi::GrB_Info, Self);

    /// # Safety
    /// `vector` must be a valid, non-null, newly-sized `GrB_Vector` handle
    /// whose type matches `Self::grb_type()`.
    unsafe fn vector_build(vector: ffi::GrB_Vector, idx: &[u64], vals: &[Self]) -> ffi::GrB_Info;

    /// # Safety
    /// `vector` must be a valid, non-null `GrB_Vector` handle whose type
    /// matches `Self::grb_type()`; `nvals` must be `vector`'s real `nvals()`.
    unsafe fn vector_extract_tuples(
        vector: ffi::GrB_Vector,
        nvals: usize,
    ) -> (ffi::GrB_Info, Vec<u64>, Vec<Self>);

    /// # Safety
    /// `scalar` must be a valid, non-null `GrB_Scalar` handle whose type
    /// matches `Self::grb_type()`. (T-070: the analytics kernels read their
    /// reductions back through a `GrB_Scalar`.)
    unsafe fn scalar_set_element(scalar: ffi::GrB_Scalar, value: Self) -> ffi::GrB_Info;

    /// # Safety
    /// `scalar` must be a valid, non-null `GrB_Scalar` handle whose type
    /// matches `Self::grb_type()`.
    unsafe fn scalar_extract_element(scalar: ffi::GrB_Scalar) -> (ffi::GrB_Info, Self);
}

/// Implements [`GraphBlasType`] for one built-in scalar type, dispatching to
/// the type-suffixed FFI functions bindgen generated for it. See
/// `docs/V0-SCAFFOLD-STATUS.md` for why these suffixes (`_BOOL`, `_FP64`,
/// `_INT64`) can't be derived generically: GraphBLAS's C API is
/// monomorphized per type at the ABI level, so Rust generics have to be
/// bridged by hand once per type -- this macro does that bridging.
macro_rules! impl_graphblas_type {
    ($rust_ty:ty, $suffix:ident, $grb_type_const:ident, $dup_op_const:ident) => {
        impl GraphBlasType for $rust_ty {
            unsafe fn grb_type() -> ffi::GrB_Type {
                // SAFETY: built-in, always-valid `GrB_Type` constant; no
                // initialization needed to read it (see module doc).
                unsafe { ffi::$grb_type_const }
            }

            unsafe fn dup_op() -> ffi::GrB_BinaryOp {
                // SAFETY: built-in, always-valid `GrB_BinaryOp` constant.
                unsafe { ffi::$dup_op_const }
            }

            unsafe fn matrix_set_element(
                matrix: ffi::GrB_Matrix,
                value: Self,
                row: u64,
                col: u64,
            ) -> ffi::GrB_Info {
                // SAFETY: forwarded to the caller's contract on `matrix`.
                unsafe {
                    paste_setelement!($suffix)(matrix, value, row, col)
                }
            }

            unsafe fn matrix_extract_element(
                matrix: ffi::GrB_Matrix,
                row: u64,
                col: u64,
            ) -> (ffi::GrB_Info, Self) {
                let mut out: Self = Default::default();
                // SAFETY: forwarded to the caller's contract on `matrix`;
                // `out` is a valid out-pointer.
                let info = unsafe {
                    paste_extractelement!($suffix)(&mut out, matrix, row, col)
                };
                (info, out)
            }

            unsafe fn matrix_build(
                matrix: ffi::GrB_Matrix,
                rows: &[u64],
                cols: &[u64],
                vals: &[Self],
            ) -> ffi::GrB_Info {
                debug_assert_eq!(rows.len(), cols.len());
                debug_assert_eq!(rows.len(), vals.len());
                // SAFETY: forwarded to the caller's contract on `matrix`;
                // `rows`/`cols`/`vals` are valid slices of matching length,
                // passed as `const` pointers the C API only reads from.
                unsafe {
                    paste_build!($suffix)(
                        matrix,
                        rows.as_ptr(),
                        cols.as_ptr(),
                        vals.as_ptr(),
                        rows.len() as u64,
                        Self::dup_op(),
                    )
                }
            }

            unsafe fn matrix_extract_tuples(
                matrix: ffi::GrB_Matrix,
                nvals: usize,
            ) -> (ffi::GrB_Info, Vec<u64>, Vec<u64>, Vec<Self>) {
                let mut rows = vec![0u64; nvals];
                let mut cols = vec![0u64; nvals];
                let mut vals = vec![Self::default(); nvals];
                let mut n = nvals as u64;
                // SAFETY: `matrix` is valid per the caller's contract;
                // `rows`/`cols`/`vals` are freshly-allocated buffers of
                // length `nvals`, matching `matrix`'s real entry count
                // (also the caller's contract) -- `GrB_..._extractTuples_*`
                // never writes more than `*nvals` entries and reports the
                // actual count back through `n`.
                let info = unsafe {
                    paste_extracttuples!($suffix)(
                        rows.as_mut_ptr(),
                        cols.as_mut_ptr(),
                        vals.as_mut_ptr(),
                        &mut n,
                        matrix,
                    )
                };
                rows.truncate(n as usize);
                cols.truncate(n as usize);
                vals.truncate(n as usize);
                (info, rows, cols, vals)
            }

            unsafe fn vector_set_element(
                vector: ffi::GrB_Vector,
                value: Self,
                idx: u64,
            ) -> ffi::GrB_Info {
                // SAFETY: forwarded to the caller's contract on `vector`.
                unsafe { paste_vec_setelement!($suffix)(vector, value, idx) }
            }

            unsafe fn vector_extract_element(
                vector: ffi::GrB_Vector,
                idx: u64,
            ) -> (ffi::GrB_Info, Self) {
                let mut out: Self = Default::default();
                let info =
                    // SAFETY: forwarded to the caller's contract on `vector`;
                    // `out` is a valid out-pointer.
                    unsafe { paste_vec_extractelement!($suffix)(&mut out, vector, idx) };
                (info, out)
            }

            unsafe fn vector_build(
                vector: ffi::GrB_Vector,
                idx: &[u64],
                vals: &[Self],
            ) -> ffi::GrB_Info {
                debug_assert_eq!(idx.len(), vals.len());
                // SAFETY: forwarded to the caller's contract on `vector`;
                // `idx`/`vals` are valid slices of matching length.
                unsafe {
                    paste_vec_build!($suffix)(
                        vector,
                        idx.as_ptr(),
                        vals.as_ptr(),
                        idx.len() as u64,
                        Self::dup_op(),
                    )
                }
            }

            unsafe fn vector_extract_tuples(
                vector: ffi::GrB_Vector,
                nvals: usize,
            ) -> (ffi::GrB_Info, Vec<u64>, Vec<Self>) {
                let mut idx = vec![0u64; nvals];
                let mut vals = vec![Self::default(); nvals];
                let mut n = nvals as u64;
                // SAFETY: see `matrix_extract_tuples`.
                let info = unsafe {
                    paste_vec_extracttuples!($suffix)(idx.as_mut_ptr(), vals.as_mut_ptr(), &mut n, vector)
                };
                idx.truncate(n as usize);
                vals.truncate(n as usize);
                (info, idx, vals)
            }

            unsafe fn scalar_set_element(scalar: ffi::GrB_Scalar, value: Self) -> ffi::GrB_Info {
                // SAFETY: forwarded to the caller's contract on `scalar`.
                unsafe { paste_scalar_setelement!($suffix)(scalar, value) }
            }

            unsafe fn scalar_extract_element(scalar: ffi::GrB_Scalar) -> (ffi::GrB_Info, Self) {
                let mut out: Self = Default::default();
                // SAFETY: forwarded to the caller's contract on `scalar`;
                // `out` is a valid out-pointer.
                let info = unsafe { paste_scalar_extractelement!($suffix)(&mut out, scalar) };
                (info, out)
            }
        }
    };
}
macro_rules! paste_scalar_setelement {
    (BOOL) => {
        ffi::GrB_Scalar_setElement_BOOL
    };
    (FP64) => {
        ffi::GrB_Scalar_setElement_FP64
    };
    (INT64) => {
        ffi::GrB_Scalar_setElement_INT64
    };
    (INT32) => {
        ffi::GrB_Scalar_setElement_INT32
    };
}
macro_rules! paste_scalar_extractelement {
    (BOOL) => {
        ffi::GrB_Scalar_extractElement_BOOL
    };
    (FP64) => {
        ffi::GrB_Scalar_extractElement_FP64
    };
    (INT64) => {
        ffi::GrB_Scalar_extractElement_INT64
    };
    (INT32) => {
        ffi::GrB_Scalar_extractElement_INT32
    };
}

// Tiny local helpers so the macro above can build a `ffi::GrB_..._SUFFIX`
// path from a `$suffix` token without needing the `paste` crate (kept off
// this workspace's dependency list deliberately -- one macro, three call
// sites each, doesn't earn a new dependency).
macro_rules! paste_setelement {
    (BOOL) => {
        ffi::GrB_Matrix_setElement_BOOL
    };
    (FP64) => {
        ffi::GrB_Matrix_setElement_FP64
    };
    (INT64) => {
        ffi::GrB_Matrix_setElement_INT64
    };
    (INT32) => {
        ffi::GrB_Matrix_setElement_INT32
    };
}
macro_rules! paste_extractelement {
    (BOOL) => {
        ffi::GrB_Matrix_extractElement_BOOL
    };
    (FP64) => {
        ffi::GrB_Matrix_extractElement_FP64
    };
    (INT64) => {
        ffi::GrB_Matrix_extractElement_INT64
    };
    (INT32) => {
        ffi::GrB_Matrix_extractElement_INT32
    };
}
macro_rules! paste_build {
    (BOOL) => {
        ffi::GrB_Matrix_build_BOOL
    };
    (FP64) => {
        ffi::GrB_Matrix_build_FP64
    };
    (INT64) => {
        ffi::GrB_Matrix_build_INT64
    };
    (INT32) => {
        ffi::GrB_Matrix_build_INT32
    };
}
macro_rules! paste_extracttuples {
    (BOOL) => {
        ffi::GrB_Matrix_extractTuples_BOOL
    };
    (FP64) => {
        ffi::GrB_Matrix_extractTuples_FP64
    };
    (INT64) => {
        ffi::GrB_Matrix_extractTuples_INT64
    };
    (INT32) => {
        ffi::GrB_Matrix_extractTuples_INT32
    };
}
macro_rules! paste_vec_setelement {
    (BOOL) => {
        ffi::GrB_Vector_setElement_BOOL
    };
    (FP64) => {
        ffi::GrB_Vector_setElement_FP64
    };
    (INT64) => {
        ffi::GrB_Vector_setElement_INT64
    };
    (INT32) => {
        ffi::GrB_Vector_setElement_INT32
    };
}
macro_rules! paste_vec_extractelement {
    (BOOL) => {
        ffi::GrB_Vector_extractElement_BOOL
    };
    (FP64) => {
        ffi::GrB_Vector_extractElement_FP64
    };
    (INT64) => {
        ffi::GrB_Vector_extractElement_INT64
    };
    (INT32) => {
        ffi::GrB_Vector_extractElement_INT32
    };
}
macro_rules! paste_vec_build {
    (BOOL) => {
        ffi::GrB_Vector_build_BOOL
    };
    (FP64) => {
        ffi::GrB_Vector_build_FP64
    };
    (INT64) => {
        ffi::GrB_Vector_build_INT64
    };
    (INT32) => {
        ffi::GrB_Vector_build_INT32
    };
}
macro_rules! paste_vec_extracttuples {
    (BOOL) => {
        ffi::GrB_Vector_extractTuples_BOOL
    };
    (FP64) => {
        ffi::GrB_Vector_extractTuples_FP64
    };
    (INT64) => {
        ffi::GrB_Vector_extractTuples_INT64
    };
    (INT32) => {
        ffi::GrB_Vector_extractTuples_INT32
    };
}

impl_graphblas_type!(bool, BOOL, GrB_BOOL, GrB_SECOND_BOOL);
impl_graphblas_type!(f64, FP64, GrB_FP64, GrB_SECOND_FP64);
impl_graphblas_type!(i64, INT64, GrB_INT64, GrB_SECOND_INT64);
impl_graphblas_type!(i32, INT32, GrB_INT32, GrB_SECOND_INT32);

/// An owned, mutable GraphBLAS matrix of element type `T`.
///
/// Frees the underlying `GrB_Matrix` on `Drop`. Not `Sync` (concurrent
/// access without external synchronization is not something this v0
/// skeleton verifies -- see T-015-P for what's actually been proven about
/// *read-only, published* matrices, which is a different object lifecycle
/// than this owned/mutable one). `Send` is sound: a `GrB_Matrix` handle is
/// just an opaque owned resource: transferring ownership to another thread,
/// with no concurrent access from the original thread, upholds GraphBLAS's
/// own contract.
pub struct Matrix<T: GraphBlasType> {
    handle: ffi::GrB_Matrix,
    _marker: PhantomData<T>,
}

// SAFETY: see the struct doc comment.
unsafe impl<T: GraphBlasType> Send for Matrix<T> {}

impl<T: GraphBlasType> Matrix<T> {
    /// Create a new, empty `nrows` x `ncols` matrix.
    pub fn new(_ctx: &Context, nrows: u64, ncols: u64) -> Result<Self> {
        let mut handle: ffi::GrB_Matrix = std::ptr::null_mut();
        // SAFETY: `handle` is a valid out-pointer; `T::grb_type()` requires
        // GraphBLAS to be initialized, which holding a `&Context` attests
        // to (the only way to construct one calls `ensure_init`).
        let info = unsafe { ffi::GrB_Matrix_new(&mut handle, T::grb_type(), nrows, ncols) };
        check(info)?;
        Ok(Matrix {
            handle,
            _marker: PhantomData,
        })
    }

    /// Set `matrix[row, col] = value`.
    pub fn set_element(&mut self, row: u64, col: u64, value: T) -> Result<()> {
        // SAFETY: `self.handle` is valid and non-null for the lifetime of
        // `self` (established by `new`, never freed before `Drop`), and its
        // type matches `T` (it was created from `T::grb_type()`).
        let info = unsafe { T::matrix_set_element(self.handle, value, row, col) };
        check(info)
    }

    /// Finish all pending work on this matrix (`GrB_MATERIALIZE`).
    pub fn wait(&mut self) -> Result<()> {
        // SAFETY: `self.handle` is valid; `GrB_MATERIALIZE` is a valid
        // `GrB_WaitMode` cast to the `int` the raw binding expects.
        let info =
            unsafe { ffi::GrB_Matrix_wait(self.handle, ffi::GrB_WaitMode::GrB_MATERIALIZE as i32) };
        check(info)
    }

    /// Number of stored entries.
    pub fn nvals(&self) -> Result<u64> {
        let mut nvals: u64 = 0;
        // SAFETY: `self.handle` is valid; `nvals` is a valid out-pointer.
        let info = unsafe { ffi::GrB_Matrix_nvals(&mut nvals, self.handle) };
        check(info)?;
        Ok(nvals)
    }

    /// Row count.
    pub fn nrows(&self) -> Result<u64> {
        let mut n: u64 = 0;
        // SAFETY: `self.handle` is valid; `n` is a valid out-pointer.
        let info = unsafe { ffi::GrB_Matrix_nrows(&mut n, self.handle) };
        check(info)?;
        Ok(n)
    }

    /// Column count.
    pub fn ncols(&self) -> Result<u64> {
        let mut n: u64 = 0;
        // SAFETY: `self.handle` is valid; `n` is a valid out-pointer.
        let info = unsafe { ffi::GrB_Matrix_ncols(&mut n, self.handle) };
        check(info)?;
        Ok(n)
    }

    /// `matrix[row, col]`, or `Ok(None)` if no entry is stored there
    /// (`GrB_NO_VALUE`).
    pub fn extract_element(&self, row: u64, col: u64) -> Result<Option<T>> {
        // SAFETY: `self.handle` is valid and its type matches `T`.
        let (info, value) = unsafe { T::matrix_extract_element(self.handle, row, col) };
        if info == ffi::GrB_Info::GrB_NO_VALUE {
            return Ok(None);
        }
        check(info)?;
        Ok(Some(value))
    }

    /// Build a matrix from COO tuples (T-013): `(rows[k], cols[k]) =
    /// vals[k]`. Duplicate `(row, col)` pairs are resolved by keeping the
    /// later entry (`T::dup_op()`), matching `set_element`'s overwrite
    /// semantics. The matrix must be empty (freshly `new`'d or `clear`ed).
    pub fn build(&mut self, rows: &[u64], cols: &[u64], vals: &[T]) -> Result<()> {
        assert_eq!(rows.len(), cols.len(), "rows/cols length mismatch");
        assert_eq!(rows.len(), vals.len(), "rows/vals length mismatch");
        // SAFETY: `self.handle` is valid, freshly-sized, and its type
        // matches `T`; `rows`/`cols`/`vals` have equal length (asserted
        // above).
        let info = unsafe { T::matrix_build(self.handle, rows, cols, vals) };
        check(info)
    }

    /// Extract all stored entries as parallel `(rows, cols, vals)` COO
    /// arrays (T-013/T-014 building block for round-tripping and for
    /// `PublishedMatrix`'s row-lookup arena).
    pub fn extract_tuples(&self) -> Result<(Vec<u64>, Vec<u64>, Vec<T>)> {
        let nvals = self.nvals()? as usize;
        // SAFETY: `self.handle` is valid, its type matches `T`, and `nvals`
        // is this matrix's real entry count (just queried above).
        let (info, rows, cols, vals) = unsafe { T::matrix_extract_tuples(self.handle, nvals) };
        check(info)?;
        Ok((rows, cols, vals))
    }

    /// Change this matrix's dimensions in place (entries outside the new
    /// bounds are discarded).
    pub fn resize(&mut self, nrows_new: u64, ncols_new: u64) -> Result<()> {
        // SAFETY: `self.handle` is valid.
        let info = unsafe { ffi::GrB_Matrix_resize(self.handle, nrows_new, ncols_new) };
        check(info)
    }

    /// Clear all entries, keeping the current dimensions.
    pub fn clear(&mut self) -> Result<()> {
        // SAFETY: `self.handle` is valid.
        let info = unsafe { ffi::GrB_Matrix_clear(self.handle) };
        check(info)
    }

    /// Make an exact, independent copy of this matrix.
    pub fn dup(&self, _ctx: &Context) -> Result<Self> {
        let mut handle: ffi::GrB_Matrix = std::ptr::null_mut();
        // SAFETY: `handle` is a valid out-pointer; `self.handle` is valid.
        let info = unsafe { ffi::GrB_Matrix_dup(&mut handle, self.handle) };
        check(info)?;
        Ok(Matrix {
            handle,
            _marker: PhantomData,
        })
    }

    /// Sets `GxB_SPARSITY_CONTROL` to a bitwise-OR of sparsity format
    /// flags (`GxB_HYPERSPARSE`, `GxB_SPARSE`, `GxB_BITMAP`, `GxB_FULL`).
    /// D-33''/D-32'' pin published relation/incidence matrices to
    /// `GxB_HYPERSPARSE + GxB_SPARSE` so the format can never silently flip
    /// to bitmap/full.
    pub fn set_sparsity_control(&mut self, control: i32) -> Result<()> {
        // SAFETY: `self.handle` is valid; `GxB_SPARSITY_CONTROL` is a valid
        // `GxB_Option_Field` constant cast to the `int` the raw binding
        // expects.
        let info = unsafe {
            ffi::GrB_Matrix_set_INT32(
                self.handle,
                control,
                ffi::GxB_Option_Field::GxB_SPARSITY_CONTROL as std::os::raw::c_int,
            )
        };
        check(info)
    }

    /// Queries `GxB_SPARSITY_STATUS`: which of `GxB_HYPERSPARSE` (1),
    /// `GxB_SPARSE` (2), `GxB_BITMAP` (4), `GxB_FULL` (8) the matrix is
    /// currently stored as.
    pub fn sparsity_status(&self) -> Result<i32> {
        let mut status: i32 = 0;
        // SAFETY: `self.handle` is valid; `status` is a valid out-pointer.
        let info = unsafe {
            ffi::GrB_Matrix_get_INT32(
                self.handle,
                &mut status,
                ffi::GxB_Option_Field::GxB_SPARSITY_STATUS as std::os::raw::c_int,
            )
        };
        check(info)?;
        Ok(status)
    }

    /// Queries `GxB_IS_READONLY`: nonzero if this matrix (or any of its
    /// components) is backed by read-only, user-owned memory (D-33'').
    pub fn is_readonly(&self) -> Result<i32> {
        let mut flag: i32 = 0;
        // SAFETY: `self.handle` is valid; `flag` is a valid out-pointer.
        let info = unsafe {
            ffi::GrB_Matrix_get_INT32(
                self.handle,
                &mut flag,
                ffi::GxB_Option_Field::GxB_IS_READONLY as std::os::raw::c_int,
            )
        };
        check(info)?;
        Ok(flag)
    }

    /// Raw handle, for the `graphblas` crate's own future op wrappers
    /// (T-013). Not part of the public API surface `nodus` re-exports.
    #[doc(hidden)]
    pub fn as_raw(&self) -> ffi::GrB_Matrix {
        self.handle
    }

    /// Construct a `Matrix<T>` from a raw, already-valid `GrB_Matrix`
    /// handle (used by [`container`] to hand back owned matrices unloaded
    /// from a container, and by op wrappers that produce a fresh output).
    ///
    /// # Safety
    /// `handle` must be a valid, non-null `GrB_Matrix` whose type matches
    /// `T::grb_type()`, and the caller must give up ownership of it (no
    /// other code may free it).
    #[doc(hidden)]
    pub unsafe fn from_raw(handle: ffi::GrB_Matrix) -> Self {
        Matrix {
            handle,
            _marker: PhantomData,
        }
    }

    /// Hand back the raw handle without running `Drop` (the caller takes
    /// over ownership). Used by [`container::publish`] to move the owned
    /// matrix's handle into the unload step without a double-free.
    #[doc(hidden)]
    pub fn into_raw(self) -> ffi::GrB_Matrix {
        let handle = self.handle;
        std::mem::forget(self);
        handle
    }
}

impl<T: GraphBlasType> Drop for Matrix<T> {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` was created by `GrB_Matrix_new` and has
            // not been freed yet (this is the only place that frees it, and
            // `drop` runs at most once).
            unsafe {
                ffi::GrB_Matrix_free(&mut self.handle);
            }
        }
    }
}

/// An owned, mutable GraphBLAS vector of element type `T`. Same lifecycle
/// notes as `Matrix<T>`.
pub struct Vector<T: GraphBlasType> {
    handle: ffi::GrB_Vector,
    _marker: PhantomData<T>,
}

// SAFETY: see `Matrix<T>`'s `Send` impl -- same reasoning.
unsafe impl<T: GraphBlasType> Send for Vector<T> {}

impl<T: GraphBlasType> Vector<T> {
    /// Create a new, empty vector of the given size.
    pub fn new(_ctx: &Context, size: u64) -> Result<Self> {
        let mut handle: ffi::GrB_Vector = std::ptr::null_mut();
        // SAFETY: see `Matrix::new`.
        let info = unsafe { ffi::GrB_Vector_new(&mut handle, T::grb_type(), size) };
        check(info)?;
        Ok(Vector {
            handle,
            _marker: PhantomData,
        })
    }

    /// Number of stored entries.
    pub fn nvals(&self) -> Result<u64> {
        let mut nvals: u64 = 0;
        // SAFETY: `self.handle` is valid; `nvals` is a valid out-pointer.
        let info = unsafe { ffi::GrB_Vector_nvals(&mut nvals, self.handle) };
        check(info)?;
        Ok(nvals)
    }

    /// Vector size.
    pub fn size(&self) -> Result<u64> {
        let mut n: u64 = 0;
        // SAFETY: `self.handle` is valid; `n` is a valid out-pointer.
        let info = unsafe { ffi::GrB_Vector_size(&mut n, self.handle) };
        check(info)?;
        Ok(n)
    }

    /// Finish all pending work on this vector.
    pub fn wait(&mut self) -> Result<()> {
        // SAFETY: `self.handle` is valid.
        let info =
            unsafe { ffi::GrB_Vector_wait(self.handle, ffi::GrB_WaitMode::GrB_MATERIALIZE as i32) };
        check(info)
    }

    /// Set `vector[idx] = value`.
    pub fn set_element(&mut self, idx: u64, value: T) -> Result<()> {
        // SAFETY: `self.handle` is valid and its type matches `T`.
        let info = unsafe { T::vector_set_element(self.handle, value, idx) };
        check(info)
    }

    /// `vector[idx]`, or `Ok(None)` if no entry is stored there.
    pub fn extract_element(&self, idx: u64) -> Result<Option<T>> {
        // SAFETY: `self.handle` is valid and its type matches `T`.
        let (info, value) = unsafe { T::vector_extract_element(self.handle, idx) };
        if info == ffi::GrB_Info::GrB_NO_VALUE {
            return Ok(None);
        }
        check(info)?;
        Ok(Some(value))
    }

    /// Build a vector from COO tuples: `vector[idx[k]] = vals[k]`.
    pub fn build(&mut self, idx: &[u64], vals: &[T]) -> Result<()> {
        assert_eq!(idx.len(), vals.len(), "idx/vals length mismatch");
        // SAFETY: `self.handle` is valid, freshly-sized, and its type
        // matches `T`.
        let info = unsafe { T::vector_build(self.handle, idx, vals) };
        check(info)
    }

    /// Extract all stored entries as parallel `(idx, vals)` arrays.
    pub fn extract_tuples(&self) -> Result<(Vec<u64>, Vec<T>)> {
        let nvals = self.nvals()? as usize;
        // SAFETY: `self.handle` is valid, its type matches `T`, and `nvals`
        // is this vector's real entry count.
        let (info, idx, vals) = unsafe { T::vector_extract_tuples(self.handle, nvals) };
        check(info)?;
        Ok((idx, vals))
    }

    /// Change this vector's size in place.
    pub fn resize(&mut self, size_new: u64) -> Result<()> {
        // SAFETY: `self.handle` is valid.
        let info = unsafe { ffi::GrB_Vector_resize(self.handle, size_new) };
        check(info)
    }

    /// Clear all entries, keeping the current size.
    pub fn clear(&mut self) -> Result<()> {
        // SAFETY: `self.handle` is valid.
        let info = unsafe { ffi::GrB_Vector_clear(self.handle) };
        check(info)
    }

    /// Make an exact, independent copy of this vector.
    pub fn dup(&self, _ctx: &Context) -> Result<Self> {
        let mut handle: ffi::GrB_Vector = std::ptr::null_mut();
        // SAFETY: `handle` is a valid out-pointer; `self.handle` is valid.
        let info = unsafe { ffi::GrB_Vector_dup(&mut handle, self.handle) };
        check(info)?;
        Ok(Vector {
            handle,
            _marker: PhantomData,
        })
    }

    /// Raw handle, for the `graphblas` crate's own op wrappers.
    #[doc(hidden)]
    pub fn as_raw(&self) -> ffi::GrB_Vector {
        self.handle
    }

    /// See `Matrix::from_raw`'s safety contract.
    ///
    /// # Safety
    /// `handle` must be a valid, non-null `GrB_Vector` whose type matches
    /// `T::grb_type()`, and the caller must give up ownership of it.
    #[doc(hidden)]
    pub unsafe fn from_raw(handle: ffi::GrB_Vector) -> Self {
        Vector {
            handle,
            _marker: PhantomData,
        }
    }

    /// See `Matrix::into_raw`.
    #[doc(hidden)]
    pub fn into_raw(self) -> ffi::GrB_Vector {
        let handle = self.handle;
        std::mem::forget(self);
        handle
    }
}

impl<T: GraphBlasType> Drop for Vector<T> {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: see `Matrix<T>`'s `Drop` impl.
            unsafe {
                ffi::GrB_Vector_free(&mut self.handle);
            }
        }
    }
}

/// An owned GraphBLAS scalar of element type `T`.
pub struct Scalar<T: GraphBlasType> {
    handle: ffi::GrB_Scalar,
    _marker: PhantomData<T>,
}

// SAFETY: see `Matrix<T>`'s `Send` impl -- same reasoning.
unsafe impl<T: GraphBlasType> Send for Scalar<T> {}

impl<T: GraphBlasType> Scalar<T> {
    /// Create a new, empty scalar.
    pub fn new(_ctx: &Context) -> Result<Self> {
        let mut handle: ffi::GrB_Scalar = std::ptr::null_mut();
        // SAFETY: see `Matrix::new`.
        let info = unsafe { ffi::GrB_Scalar_new(&mut handle, T::grb_type()) };
        check(info)?;
        Ok(Scalar {
            handle,
            _marker: PhantomData,
        })
    }

    /// Raw handle, for the `graphblas` crate's own future op wrappers.
    #[doc(hidden)]
    pub fn as_raw(&self) -> ffi::GrB_Scalar {
        self.handle
    }

    /// Store `value` in this scalar (T-070: the operand of
    /// [`ops::vector_assign_scalar`]).
    pub fn set_element(&mut self, value: T) -> Result<()> {
        // SAFETY: `self.handle` is valid and its type matches `T`.
        let info = unsafe { T::scalar_set_element(self.handle, value) };
        check(info)
    }

    /// Read this scalar's value; `None` if it holds no entry (e.g. the
    /// reduction of an empty matrix/vector, `GrB_NO_VALUE`).
    pub fn extract_element(&self) -> Result<Option<T>> {
        // SAFETY: `self.handle` is valid and its type matches `T`.
        let (info, value) = unsafe { T::scalar_extract_element(self.handle) };
        if info == ffi::GrB_Info::GrB_NO_VALUE {
            return Ok(None);
        }
        check(info)?;
        Ok(Some(value))
    }
}

impl<T: GraphBlasType> Drop for Scalar<T> {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: see `Matrix<T>`'s `Drop` impl.
            unsafe {
                ffi::GrB_Scalar_free(&mut self.handle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matrix_new_set_wait_nvals_roundtrip() {
        let ctx = Context::new();
        let mut m = Matrix::<bool>::new(&ctx, 10, 10).expect("Matrix::new failed");

        assert_eq!(m.nrows().unwrap(), 10);
        assert_eq!(m.ncols().unwrap(), 10);
        assert_eq!(m.nvals().unwrap(), 0);

        m.set_element(0, 0, true).expect("setElement failed");
        m.set_element(3, 7, true).expect("setElement failed");
        m.set_element(9, 9, true).expect("setElement failed");

        m.wait().expect("wait failed");

        assert_eq!(
            m.nvals().expect("nvals failed"),
            3,
            "expected 3 entries after setting 3 distinct (row, col) pairs and waiting"
        );
    }

    #[test]
    fn matrix_overwrite_same_element_keeps_one_entry() {
        let ctx = Context::new();
        let mut m = Matrix::<f64>::new(&ctx, 4, 4).unwrap();
        m.set_element(1, 1, 1.0).unwrap();
        m.set_element(1, 1, 2.0).unwrap();
        m.wait().unwrap();
        assert_eq!(m.nvals().unwrap(), 1);
    }

    #[test]
    fn vector_new_size_and_wait() {
        let ctx = Context::new();
        let mut v = Vector::<i64>::new(&ctx, 5).unwrap();
        assert_eq!(v.size().unwrap(), 5);
        assert_eq!(v.nvals().unwrap(), 0);
        v.wait().unwrap();
    }

    #[test]
    fn scalar_new_and_drop() {
        let ctx = Context::new();
        let s = Scalar::<i64>::new(&ctx).unwrap();
        drop(s);
    }

    /// T-013 `build`/`extractTuples`: build a matrix from COO tuples and
    /// check `extractTuples` reports exactly those tuples back (sorted by
    /// GraphBLAS's own row-major order, hence the sort-and-compare here).
    #[test]
    fn matrix_build_then_extract_tuples_roundtrip() {
        let ctx = Context::new();
        let mut m = Matrix::<f64>::new(&ctx, 5, 5).unwrap();
        let rows = [0u64, 2, 4, 1];
        let cols = [1u64, 2, 0, 4];
        let vals = [10.0, 20.0, 30.0, 40.0];
        m.build(&rows, &cols, &vals).unwrap();
        m.wait().unwrap();

        assert_eq!(m.nvals().unwrap(), 4);
        let (out_rows, out_cols, out_vals) = m.extract_tuples().unwrap();
        let mut got: Vec<(u64, u64, i64)> = out_rows
            .iter()
            .zip(out_cols.iter())
            .zip(out_vals.iter())
            .map(|((r, c), v)| (*r, *c, *v as i64))
            .collect();
        got.sort();
        let mut want: Vec<(u64, u64, i64)> = rows
            .iter()
            .zip(cols.iter())
            .zip(vals.iter())
            .map(|((r, c), v)| (*r, *c, *v as i64))
            .collect();
        want.sort();
        assert_eq!(got, want);
    }

    #[test]
    fn matrix_extract_element_missing_entry_is_none() {
        let ctx = Context::new();
        let m = Matrix::<bool>::new(&ctx, 3, 3).unwrap();
        assert_eq!(m.extract_element(1, 1).unwrap(), None);
    }

    #[test]
    fn matrix_resize_clear_dup() {
        let ctx = Context::new();
        let mut m = Matrix::<i64>::new(&ctx, 2, 2).unwrap();
        m.set_element(0, 0, 42).unwrap();
        m.wait().unwrap();

        let copy = m.dup(&ctx).unwrap();
        assert_eq!(copy.nvals().unwrap(), 1);
        assert_eq!(copy.extract_element(0, 0).unwrap(), Some(42));

        m.resize(5, 5).unwrap();
        assert_eq!(m.nrows().unwrap(), 5);
        assert_eq!(m.ncols().unwrap(), 5);
        assert_eq!(m.nvals().unwrap(), 1, "resize must preserve in-bounds entries");

        m.clear().unwrap();
        assert_eq!(m.nvals().unwrap(), 0);
        // The independent copy is unaffected by clearing the original.
        assert_eq!(copy.nvals().unwrap(), 1);
    }

    #[test]
    fn vector_build_extract_tuples_and_element_roundtrip() {
        let ctx = Context::new();
        let mut v = Vector::<i64>::new(&ctx, 10).unwrap();
        v.build(&[1, 5, 9], &[100, 500, 900]).unwrap();
        v.wait().unwrap();

        assert_eq!(v.nvals().unwrap(), 3);
        assert_eq!(v.extract_element(5).unwrap(), Some(500));
        assert_eq!(v.extract_element(0).unwrap(), None);

        let (idx, vals) = v.extract_tuples().unwrap();
        let mut got: Vec<(u64, i64)> = idx.into_iter().zip(vals).collect();
        got.sort();
        assert_eq!(got, vec![(1, 100), (5, 500), (9, 900)]);

        let copy = v.dup(&ctx).unwrap();
        v.clear().unwrap();
        assert_eq!(v.nvals().unwrap(), 0);
        assert_eq!(copy.nvals().unwrap(), 3);
    }

    #[test]
    fn matrix_sparsity_control_and_status() {
        let ctx = Context::new();
        let mut m = Matrix::<bool>::new(&ctx, 2000, 2000).unwrap();
        m.set_sparsity_control(
            (ffi::GxB_HYPERSPARSE | ffi::GxB_SPARSE) as i32,
        )
        .unwrap();
        m.set_element(0, 0, true).unwrap();
        m.wait().unwrap();
        let status = m.sparsity_status().unwrap();
        assert!(
            status == ffi::GxB_HYPERSPARSE as i32 || status == ffi::GxB_SPARSE as i32,
            "expected HYPERSPARSE(1) or SPARSE(2), got {status}"
        );
    }
}
