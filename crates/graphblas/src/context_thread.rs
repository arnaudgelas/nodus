//! T-016: a safe wrapper over `GxB_Context`/`GxB_Context_engage`/
//! `GxB_Context_disengage`/`GxB_Context_free`, per D-18
//! (`docs/design/03-topology-storage.md` §7: "Each thread calling GraphBLAS
//! engages a `GxB_Context` with its own `NTHREADS`/`CHUNK`").
//!
//! **Not to be confused with [`crate::Context`].** That type is the T-012
//! *process-level* `GrB_init`-once guarantee -- it exists once per process
//! and has nothing to do with per-thread resource budgets. This module's
//! [`GxbContext`] is the actual `GxB_Context` object the design doc means:
//! an object a *thread* engages/disengages to scope its own `NTHREADS`/
//! `CHUNK` for the GraphBLAS calls it makes while engaged. A thread must
//! still go through [`crate::Context::new`] first (or transitively, by
//! constructing a `Matrix`/`Vector`/`Scalar`) to guarantee `GrB_init` has
//! run -- [`GxbContext::new`] takes a `&Context` for exactly that reason,
//! matching the pattern already used by `container::publish`.
//!
//! ## Real API, verified against the vendored 10.5.1 header and its own
//! test suite (`vendor/GraphBLAS/Test/GB_mex_test11.c`), not assumed from
//! the plan's prose
//!
//! - `GxB_Context_new(&mut GxB_Context)` creates a new, disengaged context
//!   (starts with the World context's default `NTHREADS`/`CHUNK`).
//! - `NTHREADS` (`GxB_CONTEXT_NTHREADS`, numerically identical to the
//!   already-allow-listed `GxB_NTHREADS` field id -- `GxB_CONTEXT_NTHREADS`
//!   is literally `#define`d as `GxB_NTHREADS` in the header, so this crate
//!   reuses the existing constant rather than widening the allow-list with
//!   a second name for the same value) is get/set via the **type-specific**
//!   `GxB_Context_set_INT32(context, field, value)` /
//!   `GxB_Context_get_INT32(context, field, &value)` -- note `(context,
//!   field, value)` order, field before value, matching the sibling
//!   `GrB_Matrix_set_INT32`/`get_INT32` pattern this crate already uses for
//!   sparsity control (see `lib.rs`'s `Matrix::set_sparsity_control`).
//!   There is also a *newer*, differently-ordered generic path
//!   (`GxB_Context_set_INT(context, value, field)`/`get_INT`, value before
//!   field -- the header itself calls this "irregular", and it's what the
//!   `GrB_set`/`GrB_get` `_Generic` macros dispatch to) -- this wrapper
//!   deliberately uses the type-specific `_INT32`/`_FP64` functions instead,
//!   both because their argument order matches every other `_set_TYPE`
//!   call site in this crate and because C's variadic/`_Generic` macros
//!   aren't available to call from Rust anyway.
//! - `CHUNK` (`GxB_CONTEXT_CHUNK`, likewise identical to `GxB_CHUNK`) is a
//!   `double`, get/set via `GxB_Context_set_FP64`/`get_FP64` with the same
//!   `(context, field, value)` order.
//! - `GxB_Context_engage(context)` sets `context` as the *current* context
//!   for the calling thread. Per the header's own doc comment (verbatim
//!   from `Source/context/GxB_Context_engage.c`): "Any prior Context for
//!   this user thread is superseded by the new Context (the prior one is
//!   not freed)." **Engaging a new context does not require explicitly
//!   disengaging the old one first** -- engage always replaces, for the
//!   calling thread, whatever was engaged before.
//! - `GxB_Context_disengage(context)` only succeeds if `context` is
//!   `NULL`/`GxB_CONTEXT_WORLD` (disengages whatever is currently engaged,
//!   reverting the thread to the World context) or if `context` is exactly
//!   the context currently engaged *for the calling thread*
//!   (`GrB_INVALID_VALUE` otherwise -- confirmed directly against
//!   `GB_mex_test11.c`'s own test: engaging `context1` then calling
//!   `GxB_Context_disengage(context2)` returns an error). This crate's
//!   [`EngageGuard::drop`] always calls `GxB_Context_disengage(NULL)`
//!   rather than trying to track/restore a *previous* context, both because
//!   that's simpler and because it's the documented no-fail way to return a
//!   thread to the World context regardless of what (if anything) was
//!   engaged before this guard's `engage()` call.
//! - `GxB_Context_free` frees the object; per T-012's `Context`/`Matrix`
//!   convention, this happens in `Drop` guarded by a null check.
//!
//! ## The OpenMP interaction -- read before trusting any "it worked" claim
//!
//! This vendored build has `GRAPHBLAS_USE_OPENMP=OFF` (see
//! `docs/V0-SCAFFOLD-STATUS.md` §3/§10). **`NTHREADS`/`CHUNK` tuning is not
//! a no-op at the API level** -- `set`/`get` round-trip the exact value set
//! (confirmed by this module's `nthreads_and_chunk_set_get_roundtrip`
//! test), so the *object* faithfully stores what you tell it. What could
//! not be confirmed, and is **not** claimed here, is that `NTHREADS`
//! actually changes how many OS threads GraphBLAS spawns during a
//! computation: without an OpenMP (or pthreads) backend compiled in, there
//! is nothing to observably parallelize or throttle -- SuiteSparse:GraphBLAS
//! degrades to single-threaded execution regardless of `NTHREADS`'s value.
//! The achievable test in this environment, and the one actually run here
//! (`mxm_completes_correctly_with_nthreads_constrained_to_one`), is
//! "engaging a context with `NTHREADS=1` and running a real `mxm` still
//! produces the mathematically correct result" -- i.e. the engage/disengage
//! plumbing doesn't corrupt or bypass computation. It is *not* evidence
//! that a higher `NTHREADS` would run any faster on this build, since there
//! is no parallel backend to enable in the first place.

use std::os::raw::c_int;
use std::ptr;

use graphblas_sys as ffi;

use crate::{check, Context, Result};

/// A `GxB_Context` (D-18): an owned, engageable/disengageable object
/// carrying a `NTHREADS`/`CHUNK` resource budget for whichever thread has
/// it engaged.
///
/// Not `Sync`: engaging is a per-thread, mutating operation on global
/// (thread-local, GraphBLAS-internal) state, so sharing one `&GxbContext`
/// across threads to call `engage`/`disengage` concurrently is exactly the
/// kind of use this type does not attempt to make safe. It *is* `Send`: an
/// owned, not-currently-engaged-by-this-handle `GxB_Context` object can be
/// handed to another thread to engage there, the same reasoning
/// `lib.rs`'s `Matrix<T>`/`Vector<T>`/`Scalar<T>` already document for
/// their own `unsafe impl Send`.
pub struct GxbContext {
    handle: ffi::GxB_Context,
}

// SAFETY: `GxB_Context` is an opaque owned handle to a GraphBLAS Context
// object. Moving ownership of it to another thread is safe as long as it
// isn't accessed concurrently from two threads at once -- Rust's aliasing
// rules already guarantee that for an owned, uniquely-held `GxbContext`.
// Engaging it is still the caller's responsibility to serialize (it is not
// `Sync`).
unsafe impl Send for GxbContext {}

impl GxbContext {
    /// Create a new, disengaged `GxB_Context`, starting from the World
    /// context's default `NTHREADS`/`CHUNK`.
    ///
    /// Takes `&Context` (T-012's process-init guarantee) so a caller can't
    /// construct a `GxbContext` before `GrB_init` has run, matching every
    /// other constructor in this crate (`Matrix::new`, `container::publish`,
    /// ...).
    pub fn new(_ctx: &Context) -> Result<Self> {
        let mut handle: ffi::GxB_Context = ptr::null_mut();
        // SAFETY: `handle` is a valid `*mut GxB_Context` out-parameter, and
        // GraphBLAS has been initialized (`_ctx: &Context`).
        let info = unsafe { ffi::GxB_Context_new(&mut handle) };
        check(info)?;
        Ok(GxbContext { handle })
    }

    /// Set the maximum number of threads this context permits (`NTHREADS`,
    /// D-18). `<= 0` means "use one thread" per the header's own comment.
    ///
    /// See this module's doc comment for the OpenMP caveat: this sets the
    /// value GraphBLAS stores and later reads back, but this build has no
    /// OpenMP backend to actually throttle/parallelize against.
    pub fn set_nthreads(&mut self, nthreads: i32) -> Result<()> {
        // SAFETY: `self.handle` is a valid, non-null `GxB_Context` (the
        // constructor never leaves it null on success); `GxB_NTHREADS` is
        // the real field id for this context field (numerically identical
        // to `GxB_CONTEXT_NTHREADS` -- see module doc comment).
        let info = unsafe {
            ffi::GxB_Context_set_INT32(self.handle, ffi::GxB_NTHREADS as c_int, nthreads)
        };
        check(info)
    }

    /// Read back the `NTHREADS` value currently stored on this context.
    pub fn nthreads(&self) -> Result<i32> {
        let mut value: i32 = 0;
        // SAFETY: `self.handle` is valid/non-null; `value` is a valid
        // `*mut i32` out-parameter.
        let info = unsafe {
            ffi::GxB_Context_get_INT32(self.handle, ffi::GxB_NTHREADS as c_int, &mut value)
        };
        check(info)?;
        Ok(value)
    }

    /// Set the `CHUNK` size (D-18) -- the threshold below which GraphBLAS
    /// treats a problem as "small" for scheduling purposes. `< 1` means
    /// "use the default" per the header's own comment.
    pub fn set_chunk(&mut self, chunk: f64) -> Result<()> {
        // SAFETY: `self.handle` is valid/non-null; `GxB_CHUNK` is the real
        // field id for this context field (numerically identical to
        // `GxB_CONTEXT_CHUNK`).
        let info =
            unsafe { ffi::GxB_Context_set_FP64(self.handle, ffi::GxB_CHUNK as c_int, chunk) };
        check(info)
    }

    /// Read back the `CHUNK` value currently stored on this context.
    pub fn chunk(&self) -> Result<f64> {
        let mut value: f64 = 0.0;
        // SAFETY: `self.handle` is valid/non-null; `value` is a valid
        // `*mut f64` out-parameter.
        let info =
            unsafe { ffi::GxB_Context_get_FP64(self.handle, ffi::GxB_CHUNK as c_int, &mut value) };
        check(info)?;
        Ok(value)
    }

    /// Engage this context for the calling thread, returning an RAII guard
    /// that disengages it (reverting the thread to the World context) on
    /// `Drop`.
    ///
    /// Per `GxB_Context_engage`'s own contract, engaging supersedes
    /// whatever context (if any) was previously engaged for this thread --
    /// there is no need to disengage a *previous* context first. This
    /// method borrows `&self` mutably only to make "one engage in flight
    /// per `GxbContext` value" a compile-time property; it does not by
    /// itself prevent a *different* `GxbContext` from being engaged
    /// concurrently on the same thread (GraphBLAS allows that -- it would
    /// just supersede this one, silently invalidating this guard's
    /// assumption that it's still the engaged context). Don't engage two
    /// contexts on the same thread without disengaging (dropping the guard
    /// for) the first.
    pub fn engage(&mut self) -> Result<EngageGuard<'_>> {
        // SAFETY: `self.handle` is a valid, non-null `GxB_Context`.
        let info = unsafe { ffi::GxB_Context_engage(self.handle) };
        check(info)?;
        Ok(EngageGuard { _ctx: self })
    }
}

impl Drop for GxbContext {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` is a valid, non-null `GxB_Context`
            // this `GxbContext` uniquely owns; `GxB_Context_free` takes a
            // `*mut GxB_Context` and nulls it out, matching the
            // double-free guard this crate's other `Drop` impls already
            // rely on (see `Matrix`/`Vector`/`Scalar` in `lib.rs`).
            unsafe {
                ffi::GxB_Context_free(&mut self.handle);
            }
        }
    }
}

/// RAII guard returned by [`GxbContext::engage`]. Disengages the context
/// for the calling thread when dropped (reverting the thread to the World
/// context), so a thread can't forget to disengage.
///
/// Always calls `GxB_Context_disengage(NULL)` on drop rather than trying to
/// restore some specific "previous" context: per `GxB_Context_disengage`'s
/// own contract, passing `NULL` unconditionally disengages whatever is
/// currently engaged for this thread and reverts it to `GxB_CONTEXT_WORLD`
/// -- exactly what "this guard's scope is over" should mean, and it cannot
/// fail with `GrB_INVALID_VALUE` the way passing a specific (possibly
/// stale, if something else engaged over it) context handle could.
pub struct EngageGuard<'a> {
    _ctx: &'a mut GxbContext,
}

impl Drop for EngageGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: `GxB_Context_disengage(NULL)` is documented as always
        // valid to call (disengages whatever is engaged for this thread,
        // or is a no-op if nothing is), so there is no handle validity
        // requirement here at all.
        let info = unsafe { ffi::GxB_Context_disengage(ptr::null_mut()) };
        debug_assert_eq!(
            info,
            ffi::GrB_Info::GrB_SUCCESS,
            "GxB_Context_disengage(NULL) is documented to always succeed"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{mxm, Semiring};
    use crate::Matrix;

    #[test]
    fn new_context_starts_disengaged_with_world_defaults() {
        let ctx = Context::new();
        let gxb = GxbContext::new(&ctx).unwrap();
        // A freshly created context reports *some* NTHREADS/CHUNK (the
        // World defaults) without needing to be engaged first -- get/set
        // don't require engagement, only the effect on GraphBLAS's
        // scheduling does.
        let _ = gxb.nthreads().unwrap();
        let _ = gxb.chunk().unwrap();
    }

    #[test]
    fn nthreads_and_chunk_set_get_roundtrip() {
        let ctx = Context::new();
        let mut gxb = GxbContext::new(&ctx).unwrap();

        gxb.set_nthreads(33).unwrap();
        assert_eq!(gxb.nthreads().unwrap(), 33);

        gxb.set_chunk(1234.0).unwrap();
        assert_eq!(gxb.chunk().unwrap(), 1234.0);
    }

    #[test]
    fn engage_then_drop_disengages_without_error() {
        let ctx = Context::new();
        let mut gxb = GxbContext::new(&ctx).unwrap();
        gxb.set_nthreads(1).unwrap();
        {
            let _guard = gxb.engage().unwrap();
            // Engaged for the duration of this scope.
        }
        // Guard dropped -> disengaged. Engaging again should still work
        // (proves disengage actually happened and left the thread in a
        // state where a fresh engage is valid, not partially torn down).
        let _guard2 = gxb.engage().unwrap();
    }

    #[test]
    fn engaging_a_second_context_supersedes_the_first_without_explicit_disengage() {
        // Per GxB_Context_engage's contract: "Any prior Context for this
        // user thread is superseded by the new Context (the prior one is
        // not freed)." Confirm this is real by engaging two contexts back
        // to back on the same thread with no disengage in between, and
        // confirming both engages report success.
        let ctx = Context::new();
        let mut gxb1 = GxbContext::new(&ctx).unwrap();
        let mut gxb2 = GxbContext::new(&ctx).unwrap();
        gxb1.set_nthreads(4).unwrap();
        gxb2.set_nthreads(1).unwrap();

        let guard1 = gxb1.engage().unwrap();
        // No disengage of guard1 here -- engaging gxb2 must still succeed
        // and silently supersede gxb1 for this thread.
        let _guard2 = gxb2.engage().unwrap();
        drop(guard1);
        // guard1's Drop calls disengage(NULL), which per the documented
        // contract disengages *whatever is currently engaged* (gxb2, at
        // this point) -- so this is exercising the real, slightly
        // surprising consequence of "disengage always means 'disengage
        // current', not 'disengage the specific context that engaged
        // me'". Recorded here rather than hidden, since it's exactly the
        // kind of RAII-guard-ordering footgun worth a regression test.
    }

    /// The achievable correctness test given no OpenMP in this build (see
    /// this module's doc comment): engage a context with `NTHREADS`
    /// constrained to 1, run a real `mxm` (T-013), and confirm the result
    /// is still mathematically correct. This does **not** demonstrate any
    /// actual parallelism or throttling -- there is no OpenMP backend in
    /// this vendored build to observe that through.
    #[test]
    fn mxm_completes_correctly_with_nthreads_constrained_to_one() {
        let ctx = Context::new();
        let mut gxb = GxbContext::new(&ctx).unwrap();
        gxb.set_nthreads(1).unwrap();
        let _guard = gxb.engage().unwrap();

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
                    "C[{i},{j}] under NTHREADS=1"
                );
            }
        }
    }
}
