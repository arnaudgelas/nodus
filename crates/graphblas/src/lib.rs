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

fn check(info: ffi::GrB_Info) -> Result<()> {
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
fn ensure_init() {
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

    /// # Safety
    /// `matrix` must be a valid, non-null `GrB_Matrix` handle whose type
    /// matches `Self::grb_type()`.
    unsafe fn matrix_set_element(
        matrix: ffi::GrB_Matrix,
        value: Self,
        row: u64,
        col: u64,
    ) -> ffi::GrB_Info;
}

impl GraphBlasType for bool {
    unsafe fn grb_type() -> ffi::GrB_Type {
        // SAFETY: `GrB_BOOL` is a built-in, always-valid GrB_Type constant;
        // no initialization is required to read it, but callers are
        // expected to have called `ensure_init` before using it in any
        // actual GraphBLAS call.
        unsafe { ffi::GrB_BOOL }
    }

    unsafe fn matrix_set_element(
        matrix: ffi::GrB_Matrix,
        value: Self,
        row: u64,
        col: u64,
    ) -> ffi::GrB_Info {
        // SAFETY: forwarded to the caller's contract on `matrix`.
        unsafe { ffi::GrB_Matrix_setElement_BOOL(matrix, value, row, col) }
    }
}

impl GraphBlasType for f64 {
    unsafe fn grb_type() -> ffi::GrB_Type {
        // SAFETY: see `bool`'s impl.
        unsafe { ffi::GrB_FP64 }
    }

    unsafe fn matrix_set_element(
        matrix: ffi::GrB_Matrix,
        value: Self,
        row: u64,
        col: u64,
    ) -> ffi::GrB_Info {
        // SAFETY: forwarded to the caller's contract on `matrix`.
        unsafe { ffi::GrB_Matrix_setElement_FP64(matrix, value, row, col) }
    }
}

impl GraphBlasType for i64 {
    unsafe fn grb_type() -> ffi::GrB_Type {
        // SAFETY: see `bool`'s impl.
        unsafe { ffi::GrB_INT64 }
    }

    unsafe fn matrix_set_element(
        matrix: ffi::GrB_Matrix,
        value: Self,
        row: u64,
        col: u64,
    ) -> ffi::GrB_Info {
        // SAFETY: forwarded to the caller's contract on `matrix`.
        unsafe { ffi::GrB_Matrix_setElement_INT64(matrix, value, row, col) }
    }
}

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

    /// Raw handle, for the `graphblas` crate's own future op wrappers
    /// (T-013). Not part of the public API surface `nodus` re-exports.
    #[doc(hidden)]
    pub fn as_raw(&self) -> ffi::GrB_Matrix {
        self.handle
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
}
