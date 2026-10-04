//! T-012 integration test: create a matrix, set a few elements, wait, and
//! check nnz -- going through both the safe `graphblas` API and, as a cross
//! check, `graphblas-sys`'s raw FFI directly on the same handle, so this
//! actually exercises the real GraphBLAS library (vendored, built by
//! `graphblas-sys`'s build.rs), not just the safe wrapper's own bookkeeping.

use graphblas::{Context, Matrix};
use graphblas_sys as ffi;

#[test]
fn create_matrix_set_elements_wait_and_check_nnz_via_raw_ffi() {
    let ctx = Context::new();
    let mut m = Matrix::<bool>::new(&ctx, 100, 100).expect("Matrix::new");

    for (r, c) in [(0u64, 1u64), (5, 5), (42, 7), (99, 99)] {
        m.set_element(r, c, true).expect("set_element");
    }
    m.wait().expect("wait");

    // Safe-API view.
    assert_eq!(m.nvals().expect("nvals"), 4);

    // Cross-check the same handle directly via the raw FFI binding, to
    // prove this is really the GraphBLAS library talking, not just the
    // safe wrapper's own accounting.
    let mut raw_nvals: u64 = 0;
    // SAFETY: `m.as_raw()` is a live matrix handle and `raw_nvals` a valid out-pointer.
    let info = unsafe { ffi::GrB_Matrix_nvals(&mut raw_nvals, m.as_raw()) };
    assert_eq!(info, ffi::GrB_Info::GrB_SUCCESS);
    assert_eq!(raw_nvals, 4);
}
