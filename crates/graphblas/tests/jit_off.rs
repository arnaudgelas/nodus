//! §36.4 / D-04: the runtime JIT must be **off** in whatever `libgraphblas` this process
//! actually resolved, not merely compiled out of the one this repo vendors.
//!
//! The vendored build passes `GRAPHBLAS_USE_JIT=OFF`, which defines `NJIT` and clamps
//! `GxB_JIT_C_CONTROL` to `GxB_JIT_RUN` (2) -- in that library every `return (GxB_JIT_ERROR)`
//! site is inside an `#ifndef NJIT`, so a JIT error is unreachable. But a dependent's
//! extension module can bind `@rpath/libgraphblas.10.dylib` to a *different* GraphBLAS 10.x
//! with the same install name (Homebrew's `suite-sparse` reports `GxB_JIT_C_CONTROL = 4`,
//! `GxB_JIT_ON`), and that library's first JIT-needing kernel raises `GxB_JIT_ERROR` once
//! before self-disabling -- `docs/V0-SCAFFOLD-STATUS.md` §34.1's anomaly. `ensure_init` now
//! sets the control to `GxB_JIT_OFF` explicitly; this test is the regression guard.

use graphblas::Context;
use graphblas_sys as ffi;

#[test]
fn context_init_turns_the_runtime_jit_off() {
    let _ctx = Context::new();
    let mut control: i32 = -1;
    // SAFETY: `GrB_GLOBAL` is a process-lifetime built-in handle; `Context::new` has run
    // `GrB_init`; `control` is a valid out-pointer.
    let info = unsafe {
        ffi::GrB_Global_get_INT32(
            ffi::GrB_GLOBAL,
            &mut control,
            ffi::GxB_Option_Field::GxB_JIT_C_CONTROL as std::os::raw::c_int,
        )
    };
    assert_eq!(info, ffi::GrB_Info::GrB_SUCCESS, "GxB_JIT_C_CONTROL get failed");
    assert_eq!(
        control,
        ffi::GxB_JIT_Control::GxB_JIT_OFF as i32,
        "the runtime JIT must be GxB_JIT_OFF after Context::new(), got {control}"
    );
}
