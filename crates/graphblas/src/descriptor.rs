//! Safe wrapper over `GrB_Descriptor` (T-013).
//!
//! Most callers need only the built-in predefined descriptors (transpose
//! one or both inputs, `GrB_REPLACE`, mask complement/structural) --
//! GraphBLAS ships those as ready-made global `GrB_Descriptor` handles, so
//! [`Descriptor::predefined`] exposes them directly rather than
//! constructing an equivalent descriptor by hand every time. [`Descriptor`]
//! itself wraps an *owned*, freshly created `GrB_Descriptor` for callers
//! that need a combination the predefined set doesn't cover.

use graphblas_sys as ffi;

use crate::{check, Context, Result};

/// One of GraphBLAS's built-in, static `GrB_Descriptor` handles.
///
/// These are process-lifetime singletons owned by the library itself (never
/// freed by us) -- see the 10.5.1 header's "Predefined descriptors and
/// their values" table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Predefined {
    /// Transpose the second input (`B` in `mxm`, `A` in `vxm`).
    TransposeSecond,
    /// Transpose the first input (`A` in `mxm`/`mxv`).
    TransposeFirst,
    /// Transpose both inputs.
    TransposeBoth,
    /// `GrB_REPLACE`: clear the output before assigning into it.
    Replace,
    /// `GrB_REPLACE` + transpose the first input.
    ReplaceTransposeFirst,
}

impl Predefined {
    /// The raw `GrB_Descriptor` handle for this predefined descriptor.
    pub fn as_raw(self, _ctx: &Context) -> ffi::GrB_Descriptor {
        // SAFETY: these are process-lifetime global constants; reading them
        // is safe once GraphBLAS is initialized, which holding a `&Context`
        // attests to.
        unsafe {
            match self {
                Predefined::TransposeSecond => ffi::GrB_DESC_T1,
                Predefined::TransposeFirst => ffi::GrB_DESC_T0,
                Predefined::TransposeBoth => ffi::GrB_DESC_T0T1,
                Predefined::Replace => ffi::GrB_DESC_R,
                Predefined::ReplaceTransposeFirst => ffi::GrB_DESC_RT0,
            }
        }
    }
}

/// An owned, mutable `GrB_Descriptor`, for combinations [`Predefined`]
/// doesn't cover.
pub struct Descriptor {
    handle: ffi::GrB_Descriptor,
}

// SAFETY: an opaque owned GraphBLAS handle; same reasoning as `Matrix<T>`.
unsafe impl Send for Descriptor {}

impl Descriptor {
    /// Create a new descriptor with every field at its default.
    pub fn new(_ctx: &Context) -> Result<Self> {
        let mut handle: ffi::GrB_Descriptor = std::ptr::null_mut();
        // SAFETY: `handle` is a valid out-pointer.
        let info = unsafe { ffi::GrB_Descriptor_new(&mut handle) };
        check(info)?;
        Ok(Descriptor { handle })
    }

    /// Set the mask to be used structurally (ignore its values, only its
    /// pattern) rather than by value.
    pub fn set_mask_structural(&mut self) -> Result<()> {
        // SAFETY: `self.handle` is valid; `GrB_MASK`/`GrB_STRUCTURE` are
        // valid `GrB_Desc_Field`/`GrB_Desc_Value` constants cast to the
        // `int`s the raw binding expects.
        let info = unsafe {
            ffi::GrB_Descriptor_set_INT32(
                self.handle,
                ffi::GrB_Desc_Value::GrB_STRUCTURE as i32,
                ffi::GrB_Desc_Field::GrB_MASK as std::os::raw::c_int,
            )
        };
        check(info)
    }

    /// Set the mask to be complemented (use the structural complement of
    /// the mask input).
    pub fn set_mask_complement(&mut self) -> Result<()> {
        // SAFETY: see `set_mask_structural`.
        let info = unsafe {
            ffi::GrB_Descriptor_set_INT32(
                self.handle,
                ffi::GrB_Desc_Value::GrB_COMP as i32,
                ffi::GrB_Desc_Field::GrB_MASK as std::os::raw::c_int,
            )
        };
        check(info)
    }

    /// Set `GrB_OUTP = GrB_REPLACE`: clear the output before the masked
    /// assignment, so entries outside the mask are dropped (T-070: the
    /// `q<!visited, replace> = q'A` frontier step of BFS).
    pub fn set_replace(&mut self) -> Result<()> {
        // SAFETY: see `set_mask_structural`.
        let info = unsafe {
            ffi::GrB_Descriptor_set_INT32(
                self.handle,
                ffi::GrB_Desc_Value::GrB_REPLACE as i32,
                ffi::GrB_Desc_Field::GrB_OUTP as std::os::raw::c_int,
            )
        };
        check(info)
    }

    /// Raw handle, for `graphblas`'s own op wrappers.
    #[doc(hidden)]
    pub fn as_raw(&self) -> ffi::GrB_Descriptor {
        self.handle
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` was created by `GrB_Descriptor_new` and
            // has not been freed yet.
            unsafe {
                ffi::GrB_Descriptor_free(&mut self.handle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn predefined_transpose_descriptors_are_distinct_nonnull_handles() {
        let ctx = Context::new();
        let t0 = Predefined::TransposeFirst.as_raw(&ctx);
        let t1 = Predefined::TransposeSecond.as_raw(&ctx);
        assert!(!t0.is_null());
        assert!(!t1.is_null());
        assert_ne!(t0, t1);
    }

    #[test]
    fn owned_descriptor_new_and_set_mask_structural() {
        let ctx = Context::new();
        let mut d = Descriptor::new(&ctx).expect("Descriptor::new");
        d.set_mask_structural().expect("set_mask_structural");
    }
}
