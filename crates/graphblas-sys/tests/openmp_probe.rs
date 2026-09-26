//! D-03/D-04: does the linked GraphBLAS actually report OpenMP?
//!
//! `build.rs` sets `cfg(graphblas_openmp)` when the vendored build was
//! configured with OpenMP (see its module docs for the `GRAPHBLAS_OPENMP`
//! knob). This test asks the library itself, via
//! `GrB_Global_get_INT32(GrB_GLOBAL, &v, GxB_LIBRARY_OPENMP)`, and asserts
//! the two agree in both directions -- so a build that *claims* OpenMP but
//! linked a serial library (or the reverse) fails here, not in a flaky
//! concurrency test three crates up.

use graphblas_sys as ffi;

fn library_openmp() -> (i32, i32) {
    // SAFETY: plain FFI; `GrB_init` may be called once per process and this
    // test binary calls it exactly once, here.
    unsafe {
        let info = ffi::GrB_init(ffi::GrB_Mode::GrB_NONBLOCKING as i32);
        assert_eq!(info, ffi::GrB_Info::GrB_SUCCESS, "GrB_init failed");
        let mut openmp: i32 = -1;
        let info = ffi::GrB_Global_get_INT32(
            ffi::GrB_GLOBAL,
            &mut openmp,
            ffi::GxB_Option_Field::GxB_LIBRARY_OPENMP as i32,
        );
        assert_eq!(info, ffi::GrB_Info::GrB_SUCCESS, "GrB_Global_get_INT32 failed");
        let mut nthreads: i32 = -1;
        let info = ffi::GrB_Global_get_INT32(ffi::GrB_GLOBAL, &mut nthreads, ffi::GxB_NTHREADS as i32);
        assert_eq!(info, ffi::GrB_Info::GrB_SUCCESS, "GrB_Global_get_INT32(GxB_NTHREADS) failed");
        (openmp, nthreads)
    }
}

#[cfg(graphblas_openmp)]
#[test]
fn library_reports_openmp_present_when_built_with_it() {
    let (openmp, nthreads) = library_openmp();
    eprintln!("GxB_LIBRARY_OPENMP = {openmp}, GxB_NTHREADS = {nthreads}");
    assert_eq!(openmp, 1, "cfg(graphblas_openmp) is set but the library says no OpenMP");
    assert!(nthreads >= 1, "GxB_NTHREADS must be >= 1, got {nthreads}");
}

#[cfg(not(graphblas_openmp))]
#[test]
fn library_reports_openmp_absent_when_built_without_it() {
    let (openmp, nthreads) = library_openmp();
    eprintln!("GxB_LIBRARY_OPENMP = {openmp}, GxB_NTHREADS = {nthreads}");
    // With the `system` feature the linked library's OpenMP status is not
    // known at build time, so only the vendored OFF build is pinned here.
    if cfg!(not(feature = "system")) {
        assert_eq!(openmp, 0, "cfg(graphblas_openmp) is unset but the library says OpenMP");
        assert_eq!(nthreads, 1, "serial build should report a single thread, got {nthreads}");
    }
}
