//! T-014/T-019'': bulk I/O via `GxB_Container`, and the D-33'' publication
//! mechanism -- a Rust-owned CSR arena backing a read-only `GrB_Matrix`, so
//! row lookups are a Rust slice index, not an FFI call.
//!
//! See `docs/design/03-topology-storage.md` §1-2 and §8, and
//! `docs/phase-p-decision-records/T015P-REPORT.md` for the corrected real
//! API this implements against (in particular: `GxB_IS_READONLY` is the
//! `handling` *parameter* of `GxB_Vector_load`/`unload`, not a container
//! struct field).
//!
//! **Index width (T-014's "both 32-bit and 64-bit" requirement):** GraphBLAS
//! itself decides whether `Ap`/`Ah`/`Ai` are stored as 32- or 64-bit
//! integers, based on the matrix's actual dimensions/nnz -- not something a
//! caller can force upward for a small matrix. Empirically (found while
//! building this: see `docs/V0-SCAFFOLD-STATUS.md` §7),
//! `GxB_ROWINDEX_INTEGER_HINT`/`GxB_COLINDEX_INTEGER_HINT` do not override
//! this for matrices whose dimensions fit in 32 bits; only genuinely large
//! dimensions (T015-P's own harness used ~2^40) produce real 64-bit
//! indexing. So instead of a caller-chosen `Idx` type parameter, this
//! module **detects** each array's actual width from what
//! `GxB_Vector_unload` reports and represents it as [`IndexArray`], an enum
//! over `&[u32]`/`&[u64]` -- still a real Rust slice underneath, just one of
//! two possible element widths.

use std::marker::PhantomData;
use std::os::raw::c_void;

use graphblas_sys as ffi;

use crate::{check, Context, GraphBlasType, Matrix, Result};

/// One array unloaded from a `GxB_Container` component `GrB_Vector`: a raw
/// pointer Rust now owns (per T-015-P, `GxB_Vector_unload`'s `handling`
/// out-param reports `GrB_DEFAULT`/0 -- ownership transferred to the
/// caller), plus enough bookkeeping to hand it back to GraphBLAS later
/// (`memsize`) and to view it safely as a Rust slice (`n`, the element
/// count). Not constructible or inspectable from outside this crate (all
/// fields and constructors are private) -- `pub` only so it can appear
/// inside the public [`IndexArray`] enum without a visibility warning; use
/// [`IndexArray`]'s own accessor methods instead.
pub struct RawArray<E> {
    ptr: *mut c_void,
    n: u64,
    memsize: u64,
    /// The exact `GrB_Type` GraphBLAS reported at unload time. Kept (rather
    /// than assuming `GrB_UINT32`/`GrB_UINT64`) because `Ai`/`Ah` turn out
    /// to be reported as the *signed* `GrB_INT32`/`GrB_INT64` in the real
    /// 10.5.1 API, not `GrB_UINT32`/`GrB_UINT64` (found empirically while
    /// building T-019''; see `docs/V0-SCAFFOLD-STATUS.md` §7) -- reloading
    /// with the exact original type avoids relying on an assumption that
    /// the two same-width types are interchangeable to `GxB_Vector_load`.
    elem_type: ffi::GrB_Type,
    _marker: PhantomData<E>,
}

impl<E> RawArray<E> {
    fn as_slice(&self) -> &[E] {
        if self.ptr.is_null() || self.n == 0 {
            return &[];
        }
        // SAFETY: `self.ptr` was returned by `GxB_Vector_unload` for a
        // vector of `self.n` elements of the C type matching `E` (checked
        // by `unload_index_vector`/`unload_typed_vector` against the
        // `ty` GraphBLAS reports), with ownership transferred to us
        // (`handling == GrB_DEFAULT`, asserted at unload time). The
        // pointer stays valid and this array is never mutated for as long
        // as `self` (and thus the borrow below) lives -- published data is
        // read-only by construction (D-33'').
        unsafe { std::slice::from_raw_parts(self.ptr as *const E, self.n as usize) }
    }

    fn addr(&self) -> usize {
        self.ptr as usize
    }

    /// Load this array back as a **read-only** `GrB_Vector`, using the
    /// exact `elem_type` it was originally unloaded as.
    fn load_readonly(&self) -> Result<ffi::GrB_Vector> {
        let mut v: ffi::GrB_Vector = std::ptr::null_mut();
        // SAFETY: `v` is a valid out-pointer.
        let info = unsafe { ffi::GrB_Vector_new(&mut v, self.elem_type, self.n) };
        check(info)?;
        let mut ptr = self.ptr;
        // SAFETY: `v` was just created with `self.elem_type`, the exact
        // type this array was allocated as; `ptr` is valid for `self.n`
        // elements of that type; `GxB_IS_READONLY` tells GraphBLAS to
        // borrow rather than take ownership, matching the fact that
        // `self`/`ptr` continues to be owned by our `CsrArena`.
        let info = unsafe {
            ffi::GxB_Vector_load(
                v,
                &mut ptr,
                self.elem_type,
                self.n,
                self.memsize,
                ffi::GxB_Option_Field::GxB_IS_READONLY as std::os::raw::c_int,
                std::ptr::null_mut(),
            )
        };
        check(info)?;
        Ok(v)
    }

    /// Same as `load_readonly`, except ownership transfers to GraphBLAS
    /// (`GrB_DEFAULT`) -- `self` must not be used again afterward (its
    /// `ptr` is now owned by the returned vector).
    fn reload_owned(&self) -> Result<ffi::GrB_Vector> {
        let mut v: ffi::GrB_Vector = std::ptr::null_mut();
        // SAFETY: `v` is a valid out-pointer.
        let info = unsafe { ffi::GrB_Vector_new(&mut v, self.elem_type, self.n) };
        check(info)?;
        let mut ptr = self.ptr;
        // SAFETY: `ptr` is valid for `self.n` elements of `self.elem_type`
        // (the exact type this array was allocated as); `GrB_DEFAULT`
        // transfers ownership to GraphBLAS.
        let info = unsafe {
            ffi::GxB_Vector_load(
                v,
                &mut ptr,
                self.elem_type,
                self.n,
                self.memsize,
                ffi::GrB_Desc_Value::GrB_DEFAULT as std::os::raw::c_int,
                std::ptr::null_mut(),
            )
        };
        check(info)?;
        Ok(v)
    }

    /// Free this array through GraphBLAS's own allocator, symmetric with
    /// how it was allocated -- see [`IndexArray::reclaim`] for why this
    /// can't just be `Vec::from_raw_parts`+drop.
    fn reclaim(&mut self) {
        if self.ptr.is_null() {
            return;
        }
        let mut v: ffi::GrB_Vector = std::ptr::null_mut();
        // SAFETY: `v` is a valid out-pointer; `GrB_UINT8` is a dummy
        // element type used purely to size the call in bytes (`self
        // .memsize`); this vector is freed immediately below without ever
        // being read, so its declared type never matters.
        let info = unsafe { ffi::GrB_Vector_new(&mut v, ffi::GrB_UINT8, self.memsize) };
        if info != ffi::GrB_Info::GrB_SUCCESS {
            // Nothing sound to do in a `Drop` path if even this tiny
            // allocation fails; leak rather than double-free/UB.
            return;
        }
        let mut ptr = self.ptr;
        // SAFETY: `ptr` is valid for `self.memsize` bytes (its original
        // unload reported exactly that); `GrB_DEFAULT` transfers ownership
        // back to GraphBLAS, which frees it via `GrB_Vector_free` below.
        let info = unsafe {
            ffi::GxB_Vector_load(
                v,
                &mut ptr,
                ffi::GrB_UINT8,
                self.memsize,
                self.memsize,
                ffi::GrB_Desc_Value::GrB_DEFAULT as std::os::raw::c_int,
                std::ptr::null_mut(),
            )
        };
        if info == ffi::GrB_Info::GrB_SUCCESS {
            self.ptr = std::ptr::null_mut();
        }
        // SAFETY: `v` is a valid, non-null `GrB_Vector` just created above;
        // freeing it also frees the array now loaded into it.
        unsafe {
            ffi::GrB_Vector_free(&mut v);
        }
    }
}

/// Unload one `GrB_Vector` component of a `GxB_Container` into an owned
/// [`RawArray<E>`], asserting both that ownership handed back is really
/// ours (`GrB_DEFAULT`, not `GxB_IS_READONLY`) and that its reported type
/// matches `E`.
///
/// # Safety
/// `vector` must be a valid, non-null `GrB_Vector` (typically a
/// `GxB_Container` component just populated by
/// `GxB_unload_Matrix_into_Container`), and `expected_type` must be the
/// correct `GrB_Type` for `E`.
unsafe fn unload_typed_vector<E>(
    vector: ffi::GrB_Vector,
    expected_type: ffi::GrB_Type,
) -> Result<RawArray<E>> {
    let mut ptr: *mut c_void = std::ptr::null_mut();
    let mut ty: ffi::GrB_Type = std::ptr::null_mut();
    let mut n: u64 = 0;
    let mut memsize: u64 = 0;
    let mut handling: std::os::raw::c_int = 0;
    // SAFETY: forwarded from the caller's contract on `vector`; all
    // out-params are valid pointers to local variables.
    let info = unsafe {
        ffi::GxB_Vector_unload(
            vector,
            &mut ptr,
            &mut ty,
            &mut n,
            &mut memsize,
            &mut handling,
            std::ptr::null_mut(),
        )
    };
    check(info)?;
    assert_eq!(
        handling,
        ffi::GrB_Desc_Value::GrB_DEFAULT as std::os::raw::c_int,
        "GxB_Vector_unload returned handling={handling}, expected GrB_DEFAULT (0): \
         Rust does not actually own this array, so treating it as such would be unsound"
    );
    assert_eq!(
        ty, expected_type,
        "GxB_Vector_unload reported a type that doesn't match the Rust type \
         being unloaded into -- this would silently misinterpret raw bytes"
    );
    Ok(RawArray {
        ptr,
        n,
        memsize,
        elem_type: ty,
        _marker: PhantomData,
    })
}

/// One of `Ap`/`Ah`/`Ai`, at whatever integer width GraphBLAS actually
/// chose for it (see this module's doc comment). Still a real Rust slice
/// underneath either way -- `IndexArray` is just a two-case enum over
/// which width that slice has, not an abstraction that hides FFI calls
/// behind indexing.
pub enum IndexArray {
    /// 32-bit-indexed (GraphBLAS chose `GrB_UINT32` for this array).
    U32(RawArray<u32>),
    /// 64-bit-indexed (GraphBLAS chose `GrB_UINT64` for this array).
    U64(RawArray<u64>),
}

impl IndexArray {
    /// Unload a container's index component (`p`, `h`, or `i`), detecting
    /// its actual bit width.
    ///
    /// **Correction found while building this (see
    /// `docs/V0-SCAFFOLD-STATUS.md` §7):** `Ap`/`Ah` come back typed
    /// `GrB_UINT32`/`GrB_UINT64` (as expected, since they're pointer/id
    /// arrays), but `Ai` comes back typed **`GrB_INT32`/`GrB_INT64`**
    /// (signed!) in the real 10.5.1 API -- not `GrB_UINT32`/`GrB_UINT64`.
    /// Since column/row indices are always non-negative, the signed and
    /// unsigned types share an identical bit layout for every value that
    /// actually occurs, so this reads the raw bytes as `u32`/`u64`
    /// regardless of which signedness was reported, while preserving the
    /// *exact* reported `GrB_Type` in `elem_type` for reloading later
    /// (rather than assuming the two same-width types are interchangeable
    /// to `GxB_Vector_load`).
    ///
    /// # Safety
    /// `vector` must be a valid, non-null `GrB_Vector` populated by
    /// `GxB_unload_Matrix_into_Container`, with a 32- or 64-bit signed or
    /// unsigned integer element type (true of every real `Ap`/`Ah`/`Ai`).
    unsafe fn unload(vector: ffi::GrB_Vector) -> Result<Self> {
        let mut ptr: *mut c_void = std::ptr::null_mut();
        let mut ty: ffi::GrB_Type = std::ptr::null_mut();
        let mut n: u64 = 0;
        let mut memsize: u64 = 0;
        let mut handling: std::os::raw::c_int = 0;
        // SAFETY: forwarded from the caller's contract; out-params are
        // valid pointers to local variables.
        let info = unsafe {
            ffi::GxB_Vector_unload(
                vector,
                &mut ptr,
                &mut ty,
                &mut n,
                &mut memsize,
                &mut handling,
                std::ptr::null_mut(),
            )
        };
        check(info)?;
        assert_eq!(
            handling,
            ffi::GrB_Desc_Value::GrB_DEFAULT as std::os::raw::c_int,
            "GxB_Vector_unload returned handling={handling}, expected GrB_DEFAULT (0)"
        );
        // SAFETY: reading built-in, always-valid `GrB_Type` constants.
        let (u32_ty, u64_ty, i32_ty, i64_ty) =
            unsafe { (ffi::GrB_UINT32, ffi::GrB_UINT64, ffi::GrB_INT32, ffi::GrB_INT64) };
        if ty == u32_ty || ty == i32_ty {
            Ok(IndexArray::U32(RawArray {
                ptr,
                n,
                memsize,
                elem_type: ty,
                _marker: PhantomData,
            }))
        } else if ty == u64_ty || ty == i64_ty {
            Ok(IndexArray::U64(RawArray {
                ptr,
                n,
                memsize,
                elem_type: ty,
                _marker: PhantomData,
            }))
        } else {
            panic!(
                "GxB_Vector_unload reported an index component type that is \
                 none of GrB_UINT32/GrB_INT32/GrB_UINT64/GrB_INT64 (ty={ty:?}) \
                 -- unexpected for Ap/Ah/Ai in the real 10.5.1 API"
            )
        }
    }

    fn n(&self) -> u64 {
        match self {
            IndexArray::U32(a) => a.n,
            IndexArray::U64(a) => a.n,
        }
    }

    fn addr(&self) -> usize {
        match self {
            IndexArray::U32(a) => a.addr(),
            IndexArray::U64(a) => a.addr(),
        }
    }

    /// Widened read of element `i`, for callers that don't care which
    /// native width backs it (e.g. comparing tuples in a test).
    pub fn get_u64(&self, i: usize) -> u64 {
        match self {
            IndexArray::U32(a) => a.as_slice()[i] as u64,
            IndexArray::U64(a) => a.as_slice()[i],
        }
    }

    /// Number of elements in this array, regardless of which width backs it. Added for D-24
    /// (checkpoint save, `nodus-store`'s `checkpoint` module): decoding `Ap`/`Ai` back into
    /// `(row, col)` pairs needs `Ap`'s length (to know `nvec = len - 1`) without caring which
    /// native integer width GraphBLAS chose for it.
    pub fn len(&self) -> usize {
        self.n() as usize
    }

    /// Whether this array has no elements.
    pub fn is_empty(&self) -> bool {
        self.n() == 0
    }

    /// `&[u32]`, if this array happens to be 32-bit-indexed.
    pub fn as_u32_slice(&self) -> Option<&[u32]> {
        match self {
            IndexArray::U32(a) => Some(a.as_slice()),
            IndexArray::U64(_) => None,
        }
    }

    /// `&[u64]`, if this array happens to be 64-bit-indexed.
    pub fn as_u64_slice(&self) -> Option<&[u64]> {
        match self {
            IndexArray::U64(a) => Some(a.as_slice()),
            IndexArray::U32(_) => None,
        }
    }

    /// # Safety
    /// See `RawArray::load_readonly` -- the type is derived internally
    /// from which variant `self` is, so it always matches.
    fn load_readonly(&self) -> Result<ffi::GrB_Vector> {
        match self {
            IndexArray::U32(a) => a.load_readonly(),
            IndexArray::U64(a) => a.load_readonly(),
        }
    }

    /// # Safety
    /// See `RawArray::reload_owned`.
    fn reload_owned(&self) -> Result<ffi::GrB_Vector> {
        match self {
            IndexArray::U32(a) => a.reload_owned(),
            IndexArray::U64(a) => a.reload_owned(),
        }
    }

    fn reclaim(&mut self) {
        match self {
            IndexArray::U32(a) => a.reclaim(),
            IndexArray::U64(a) => a.reclaim(),
        }
    }
}

/// A Rust-owned CSR/CSC arena: the `Ap`/`Ah`/`Ai`/`Ax` arrays D-33'' hands
/// to Rust at publication time, kept alive for as long as a
/// [`PublishedMatrix`] needs them.
pub struct CsrArena<T: GraphBlasType> {
    ap: IndexArray,
    ah: Option<IndexArray>,
    ai: IndexArray,
    ax: RawArray<T>,
    nrows: u64,
    ncols: u64,
    /// `GxB_HYPERSPARSE` (1) or `GxB_SPARSE` (2), as unloaded from the
    /// container's `format` field.
    format: i32,
    /// Whether the matrix is "iso" (every stored entry has the same
    /// value): if so, GraphBLAS compresses `Ax` down to a single element
    /// regardless of `nnz`, and this must be preserved on reload/unload or
    /// the container's `nvals`/`Ax` length become inconsistent
    /// (`GrB_INVALID_VALUE`) -- found empirically while building this
    /// (e.g. every `bool` "adjacency" matrix built purely from
    /// `set_element(_, _, true)` is iso). See `docs/V0-SCAFFOLD-STATUS.md`
    /// §7.
    iso: bool,
    /// Whether the container reported `jumbled` (indices within a vector
    /// not sorted) at unload time -- preserved on reload for the same
    /// reason as `iso`: hardcoding it to `false` when the source data was
    /// actually jumbled left the reloaded matrix with pending work
    /// (`GxB_WILL_WAIT == true`), failing the read-only "no pending work"
    /// invariant. Found empirically while building this; see
    /// `docs/V0-SCAFFOLD-STATUS.md` §7.
    jumbled: bool,
}

impl<T: GraphBlasType> CsrArena<T> {
    /// Row (or column, if `GrB_COLMAJOR`) pointers: `nvec + 1` entries.
    pub fn ap(&self) -> &IndexArray {
        &self.ap
    }

    /// Present-vector list (hypersparse only): `nvec` entries.
    pub fn ah(&self) -> Option<&IndexArray> {
        self.ah.as_ref()
    }

    /// Column (or row) indices: `nnz` entries.
    pub fn ai(&self) -> &IndexArray {
        &self.ai
    }

    /// Values: `nnz` entries.
    pub fn ax(&self) -> &[T] {
        self.ax.as_slice()
    }

    /// `GxB_HYPERSPARSE` (1) or `GxB_SPARSE` (2).
    pub fn format(&self) -> i32 {
        self.format
    }

    /// The `slot`-th vector's column (row) indices: `&Ai[Ap[slot]..
    /// Ap[slot+1]]`, widened to `u64`. **This is the whole point of
    /// D-33'':** a direct Rust slice read, no FFI call, no GraphBLAS
    /// involvement at all -- `get_u64` on an `IndexArray` is a plain
    /// indexing operation into a real `&[u32]`/`&[u64]`, just picking
    /// which width to index based on what GraphBLAS actually produced.
    ///
    /// `slot` is a position in `0..nvec` (for a hypersparse matrix, the
    /// *compressed* vector slot -- look it up via [`Self::ah`] first if you
    /// need the corresponding row/col id; for sparse, `slot` is the row/col
    /// id itself since every vector 0..nrows is present).
    pub fn rows(&self, slot: usize) -> Vec<u64> {
        let start = self.ap.get_u64(slot) as usize;
        let end = self.ap.get_u64(slot + 1) as usize;
        (start..end).map(|k| self.ai.get_u64(k)).collect()
    }

    /// Raw heap addresses of `Ap`/`Ai`/`Ax` (and `Ah`, if present), purely
    /// for the T-014 round-trip test's "same underlying data" check --
    /// comparing addresses is how that test observes the O(1)
    /// pointer-move promise without needing a benchmark harness.
    #[doc(hidden)]
    pub fn raw_addrs(&self) -> (usize, Option<usize>, usize, usize) {
        (
            self.ap.addr(),
            self.ah.as_ref().map(IndexArray::addr),
            self.ai.addr(),
            self.ax.addr(),
        )
    }
}

/// The `malloc` function of GraphBLAS's default arena (arena 0), fetched once per
/// process via `GrB_Global_get_VOID(GrB_GLOBAL, ..., GxB_ARENA_MALLOC + 0)` and cached.
///
/// D-15'/D-16' (Stage 1): a level merged in Rust must end up in a [`CsrArena`], and every
/// array a `CsrArena` holds is freed through GraphBLAS (`RawArray::reclaim` hands the
/// pointer back via `GxB_Vector_load(GrB_DEFAULT)` + `GrB_Vector_free`). That is only sound
/// if the memory came from the *same allocator GraphBLAS frees with* -- so rather than
/// allocating with Rust's global allocator and hoping it coincides with libc `malloc`, the
/// merged arrays are allocated with the very function GraphBLAS reports as its own. Cached
/// in a `OnceLock` so the allocate+memcpy phase of building an arena makes **no GraphBLAS
/// call at all** after the first use in a process (the function pointer itself is plain
/// libc `malloc` under `GrB_init`, see `lib.rs`).
fn graphblas_malloc_fn() -> Result<unsafe extern "C" fn(usize) -> *mut c_void> {
    type MallocFn = unsafe extern "C" fn(usize) -> *mut c_void;
    static MALLOC: std::sync::OnceLock<std::result::Result<usize, ffi::GrB_Info>> =
        std::sync::OnceLock::new();
    let stored = MALLOC.get_or_init(|| {
        crate::ensure_init();
        let mut f: *mut c_void = std::ptr::null_mut();
        // SAFETY: `GrB_GLOBAL` is a process-lifetime built-in handle; `f` is a valid
        // out-pointer for a `void *` (the documented shape of this getter for the
        // `GxB_ARENA_*` options: `void **` cast to `void *`).
        let info = unsafe {
            ffi::GrB_Global_get_VOID(
                ffi::GrB_GLOBAL,
                (&mut f) as *mut *mut c_void as *mut c_void,
                ffi::GxB_Option_Field::GxB_ARENA_MALLOC as std::os::raw::c_int,
            )
        };
        if info != ffi::GrB_Info::GrB_SUCCESS {
            return Err(info);
        }
        if f.is_null() {
            return Err(ffi::GrB_Info::GrB_NULL_POINTER);
        }
        Ok(f as usize)
    });
    match stored {
        // SAFETY: `addr` was read from GraphBLAS as the address of its arena-0 malloc,
        // a `void *(*)(size_t)`; transmuting it back to that exact signature is the
        // documented way to use it.
        Ok(addr) => Ok(unsafe { std::mem::transmute::<usize, MallocFn>(*addr) }),
        Err(info) => Err(crate::GraphBlasError(*info)),
    }
}

impl<E: Copy> RawArray<E> {
    /// Copy `data` into a fresh array allocated by GraphBLAS's own arena-0 `malloc`
    /// ([`graphblas_malloc_fn`]) and tag it as holding `elem_type` elements, so the result
    /// is indistinguishable -- for `load_readonly`, `reload_owned`, and `reclaim` alike --
    /// from an array `GxB_Vector_unload` handed us. One `memcpy`, no GraphBLAS call
    /// (the malloc function pointer is cached). An empty `data` still allocates one
    /// element's worth so the pointer is never null (`GxB_Vector_load` is handed a real,
    /// if unused, buffer).
    fn from_slice_in_graphblas_memory(elem_type: ffi::GrB_Type, data: &[E]) -> Result<Self> {
        let malloc = graphblas_malloc_fn()?;
        let n = data.len();
        let memsize = (n.max(1) * std::mem::size_of::<E>()) as u64;
        // SAFETY: `malloc` is GraphBLAS's arena-0 allocator (a plain `malloc`-shaped
        // function); asking it for `memsize` bytes is its contract.
        let ptr = unsafe { malloc(memsize as usize) };
        if ptr.is_null() {
            return Err(crate::GraphBlasError(ffi::GrB_Info::GrB_OUT_OF_MEMORY));
        }
        if n > 0 {
            // SAFETY: `ptr` is valid for `memsize >= n * size_of::<E>()` bytes, freshly
            // allocated and not aliased; `data` is a valid slice of `n` `E`s; `E: Copy`
            // so a bytewise copy is a correct copy.
            unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), ptr as *mut E, n) };
        }
        Ok(RawArray {
            ptr,
            n: n as u64,
            memsize,
            elem_type,
            _marker: PhantomData,
        })
    }
}

impl<T: GraphBlasType> CsrArena<T> {
    /// Build a **sparse, row-major, non-jumbled** CSR arena directly from Rust arrays --
    /// the D-15'/D-16' (Stage 1) path by which a level merged in Rust becomes a
    /// [`PublishedMatrix`] via [`PublishedMatrix::from_arena`], with no owned
    /// `GrB_Matrix` ever existing in between.
    ///
    /// Contract (checked, `GrB_INVALID_VALUE` on violation): `ap.len() == nrows + 1`,
    /// `ap` non-decreasing with `ap[nrows] == ai.len()`, every `ai[k] < ncols`, and the
    /// column indices within each row **strictly increasing** (this arena is loaded as
    /// `jumbled = false`, and GraphBLAS trusts that flag -- a caller producing rows by
    /// merge-join already has them sorted; the debug build re-checks anyway). `ax` is
    /// either exactly one element (`iso = true`: every stored entry has that value, which
    /// is how GraphBLAS itself stores a `bool` adjacency matrix) or one element per entry
    /// (`iso = false`).
    ///
    /// Cost: one `memcpy` per array into memory allocated by GraphBLAS's own arena-0
    /// `malloc` (see `graphblas_malloc_fn`) -- O(`ap.len() + ai.len() + ax.len()`) and
    /// **no GraphBLAS call**, so a caller can do this outside any exclusion it holds for
    /// the actual container load. Index arrays are stored 64-bit; the container load
    /// (`GB_load_from_container`) accepts either width per array and records what it was
    /// given, so this is valid at any dimension.
    pub fn from_csr(
        nrows: u64,
        ncols: u64,
        ap: &[u64],
        ai: &[u64],
        ax: &[T],
        iso: bool,
    ) -> Result<Self> {
        validate_csr_shape(nrows, ncols, ap, ai)?;
        let invalid = || crate::GraphBlasError(ffi::GrB_Info::GrB_INVALID_VALUE);
        if iso {
            if ax.len() != 1 {
                return Err(invalid());
            }
        } else if ax.len() != ai.len() {
            return Err(invalid());
        }
        let _ = graphblas_malloc_fn()?;
        // SAFETY: built-in `GrB_Type` handles, valid after init -- which the
        // `graphblas_malloc_fn` -> `ensure_init` call just above guarantees.
        let (u64_ty, t_ty) = unsafe { (ffi::GrB_UINT64, T::grb_type()) };
        let ap = IndexArray::U64(RawArray::from_slice_in_graphblas_memory(u64_ty, ap)?);
        let ai = IndexArray::U64(RawArray::from_slice_in_graphblas_memory(u64_ty, ai)?);
        let ax = RawArray::from_slice_in_graphblas_memory(t_ty, ax)?;
        Ok(CsrArena {
            ap,
            ah: None,
            ai,
            ax,
            nrows,
            ncols,
            format: ffi::GxB_SPARSE as i32,
            iso,
            jumbled: false,
        })
    }

    /// Whether every stored entry shares one value (`Ax` then has length 1). Added for
    /// D-15'/D-16': a merge over arenas needs to know whether to read `Ax[k]` or `Ax[0]`.
    pub fn is_iso(&self) -> bool {
        self.iso
    }

    /// Number of stored entries (`Ai`'s length).
    pub fn nvals(&self) -> u64 {
        self.ai.n()
    }
}

/// The structural contract shared by [`CsrArena::from_csr`] and [`CsrArenaBuilder::finish`]:
/// `ap.len() == nrows + 1`, `ap` non-decreasing from 0 to `ai.len()`, every column below
/// `ncols`, and strictly increasing columns within each row.
fn validate_csr_shape(nrows: u64, ncols: u64, ap: &[u64], ai: &[u64]) -> Result<()> {
    let invalid = || crate::GraphBlasError(ffi::GrB_Info::GrB_INVALID_VALUE);
    if nrows.checked_add(1) != Some(ap.len() as u64) {
        return Err(invalid());
    }
    if ap[0] != 0 || ap[nrows as usize] != ai.len() as u64 {
        return Err(invalid());
    }
    if ap.windows(2).any(|w| w[0] > w[1]) {
        return Err(invalid());
    }
    if ai.iter().any(|&c| c >= ncols) {
        return Err(invalid());
    }
    if !ap.windows(2).all(|w| ai[w[0] as usize..w[1] as usize].windows(2).all(|c| c[0] < c[1])) {
        return Err(invalid());
    }
    Ok(())
}

/// Builds a sparse iso CSR arena **in place** in GraphBLAS-allocated memory, so a loader can
/// decode an on-disk image straight into the final arrays instead of staging it in Rust
/// `Vec`s and copying (`CsrArena::from_csr`). Two phases because `nnz` is only known once
/// `Ap` has been read: [`Self::new`] allocates (zeroed) `Ap`, [`Self::alloc_ai`] allocates
/// (zeroed) `Ai`, and [`Self::finish`] re-validates the whole contract of `from_csr` before
/// handing back a [`CsrArena`]. A builder dropped part-way frees its arrays.
pub struct CsrArenaBuilder {
    nrows: u64,
    ncols: u64,
    ap: RawArray<u64>,
    ai: Option<RawArray<u64>>,
}

impl RawArray<u64> {
    /// A zero-filled `n`-element array from GraphBLAS's arena-0 `malloc`.
    fn zeroed_u64_in_graphblas_memory(n: usize) -> Result<Self> {
        let malloc = graphblas_malloc_fn()?;
        let memsize = (n.max(1) * std::mem::size_of::<u64>()) as u64;
        // SAFETY: as in `from_slice_in_graphblas_memory`.
        let ptr = unsafe { malloc(memsize as usize) };
        if ptr.is_null() {
            return Err(crate::GraphBlasError(ffi::GrB_Info::GrB_OUT_OF_MEMORY));
        }
        // SAFETY: `ptr` is valid for `memsize` writable bytes; all-zero is a valid `u64`.
        unsafe { std::ptr::write_bytes(ptr as *mut u8, 0, memsize as usize) };
        // SAFETY: built-in handle, valid after the `graphblas_malloc_fn` init above.
        let elem_type = unsafe { ffi::GrB_UINT64 };
        Ok(RawArray { ptr, n: n as u64, memsize, elem_type, _marker: PhantomData })
    }

    fn as_mut_slice(&mut self) -> &mut [u64] {
        if self.ptr.is_null() || self.n == 0 {
            return &mut [];
        }
        // SAFETY: the array exclusively owns `n` initialized `u64`s (`zeroed_u64_...`) and
        // `&mut self` guarantees no other borrow exists.
        unsafe { std::slice::from_raw_parts_mut(self.ptr as *mut u64, self.n as usize) }
    }
}

impl CsrArenaBuilder {
    /// Allocate a zeroed `Ap` for `nrows` rows (`nrows + 1` entries).
    pub fn new(nrows: u64, ncols: u64) -> Result<Self> {
        let n = nrows
            .checked_add(1)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or(crate::GraphBlasError(ffi::GrB_Info::GrB_INVALID_VALUE))?;
        Ok(Self { nrows, ncols, ap: RawArray::zeroed_u64_in_graphblas_memory(n)?, ai: None })
    }

    /// The row-pointer array, `nrows + 1` entries.
    pub fn ap(&self) -> &[u64] {
        self.ap.as_slice()
    }

    /// Mutable row-pointer array.
    pub fn ap_mut(&mut self) -> &mut [u64] {
        self.ap.as_mut_slice()
    }

    /// Allocate a zeroed `Ai` for `nnz` entries (replacing any previous one).
    pub fn alloc_ai(&mut self, nnz: u64) -> Result<()> {
        let n = usize::try_from(nnz).map_err(|_| crate::GraphBlasError(ffi::GrB_Info::GrB_INVALID_VALUE))?;
        self.ai = Some(RawArray::zeroed_u64_in_graphblas_memory(n)?);
        Ok(())
    }

    /// The column-index array (empty before [`Self::alloc_ai`]).
    pub fn ai(&self) -> &[u64] {
        self.ai.as_ref().map_or(&[], RawArray::as_slice)
    }

    /// Mutable column-index array (empty before [`Self::alloc_ai`]).
    pub fn ai_mut(&mut self) -> &mut [u64] {
        match self.ai.as_mut() {
            Some(a) => a.as_mut_slice(),
            None => &mut [],
        }
    }

    /// Validate and seal as an **iso** arena whose every entry holds `value`.
    pub fn finish<T: GraphBlasType>(mut self, value: T) -> Result<CsrArena<T>> {
        let mut ai = match self.ai.take() {
            Some(a) => a,
            None => RawArray::zeroed_u64_in_graphblas_memory(0)?,
        };
        if let Err(e) = validate_csr_shape(self.nrows, self.ncols, self.ap.as_slice(), ai.as_slice()) {
            ai.reclaim();
            return Err(e);
        }
        // SAFETY: built-in handle, valid after init (the allocations above ran it).
        let t_ty = unsafe { T::grb_type() };
        let ax = match RawArray::from_slice_in_graphblas_memory(t_ty, &[value]) {
            Ok(ax) => ax,
            Err(e) => {
                ai.reclaim();
                return Err(e);
            }
        };
        // Move the arrays out of `self` without running a double reclaim.
        let me = std::mem::ManuallyDrop::new(self);
        // SAFETY: `me` is never used or dropped again, so each field is moved exactly once.
        let ap = unsafe { std::ptr::read(&me.ap) };
        Ok(CsrArena {
            ap: IndexArray::U64(ap),
            ah: None,
            ai: IndexArray::U64(ai),
            ax,
            nrows: me.nrows,
            ncols: me.ncols,
            format: ffi::GxB_SPARSE as i32,
            iso: true,
            jumbled: false,
        })
    }
}

impl Drop for CsrArenaBuilder {
    fn drop(&mut self) {
        self.ap.reclaim();
        if let Some(ai) = &mut self.ai {
            ai.reclaim();
        }
    }
}

impl<T: GraphBlasType> Drop for CsrArena<T> {
    fn drop(&mut self) {
        // An arena is only ever dropped after its `PublishedMatrix`'s
        // `GrB_Matrix` (which borrows these arrays read-only) has already
        // been freed -- see `PublishedMatrix`'s field order (Rust drops
        // struct fields in declaration order, and `matrix` is declared
        // before `arena` there). If that invariant were ever violated,
        // freeing here first would be a use-after-free from GraphBLAS's
        // side; there is no cheap way to assert it from here, so it is
        // enforced structurally instead.
        //
        // Freeing itself goes through GraphBLAS, not Rust's allocator: see
        // `RawArray::reclaim`'s doc comment for why.
        self.ap.reclaim();
        if let Some(ah) = &mut self.ah {
            ah.reclaim();
        }
        self.ai.reclaim();
        self.ax.reclaim();
    }
}

/// Count the non-empty vectors of a row-major CSR arena: `#{ k in 0..nvec :
/// Ap[k] < Ap[k+1] }`, which is exactly what `GB_nvec_nonempty`
/// (`vendor/GraphBLAS/Source/hyper/GB_nvec_nonempty.c`) computes for a sparse or
/// hypersparse matrix. `nvec` is `Ap.len() - 1` in both formats (for hypersparse the
/// vectors are the ones listed in `Ah`). An empty arena counts 0.
///
/// §36: this is what lets publication hand GraphBLAS a materialised
/// `A->nvec_nonempty` instead of leaving it `-1` for a *reader* to compute and write
/// back on a shared object. See [`PublishedMatrix::nvec_nonempty`].
fn count_nonempty_vectors(ap: &IndexArray) -> i64 {
    let nvec = ap.len().saturating_sub(1);
    let mut n: i64 = 0;
    for k in 0..nvec {
        if ap.get_u64(k) < ap.get_u64(k + 1) {
            n += 1;
        }
    }
    n
}

/// A published, **read-only** GraphBLAS matrix (D-33''/T-019''): backed by
/// a Rust-owned [`CsrArena`], with the read-only guarantee enforced by the
/// library itself (`GxB_IS_READONLY`) and asserted at publication time
/// (§8 of `docs/design/03-topology-storage.md`).
pub struct PublishedMatrix<T: GraphBlasType> {
    /// Declared *before* `arena` so `matrix`'s `Drop` (which frees the
    /// `GrB_Matrix`, releasing its borrow on `arena`'s buffers) runs first
    /// -- see `CsrArena::drop`'s comment.
    matrix: ffi::GrB_Matrix,
    arena: CsrArena<T>,
    /// The `A->nvec_nonempty` value handed to `GxB_load_Matrix_from_Container`
    /// at publication (§36). Always `>= 0`: publishing **materialises** that
    /// field so GraphBLAS's lazy `GB_nvec_nonempty_update` can never fire --
    /// and therefore never *write* -- on a matrix that is already shared.
    /// See [`count_nonempty_vectors`] and [`Self::nvec_nonempty`].
    nvec_nonempty: i64,
}

// SAFETY: an opaque, read-only, uniquely-owned handle plus arrays this
// struct alone owns; moving it to another thread with no concurrent access
// from the original thread is sound, same reasoning as `Matrix<T>::Send`.
// T-015-P additionally stress-tested *concurrent shared* access to exactly
// this kind of object (see its report) -- see the `Sync` impl below, added
// once that sharing story (v1, D-16-adjacent `Arc<PublishedMatrix<T>>` use)
// actually needed it.
unsafe impl<T: GraphBlasType> Send for PublishedMatrix<T> {}

// SAFETY: D-33''/T-019'' follow-up -- see `docs/V0-SCAFFOLD-STATUS.md` §8.
//
// `PublishedMatrix<T>`'s entire public API is either (a) a plain Rust read
// with no FFI call at all -- `arena()`, `CsrArena::ap`/`ah`/`ai`/`ax`/
// `format`/`rows`/`raw_addrs`, `nrows`/`ncols` -- over `IndexArray`/
// `RawArray` buffers that have no `Cell`/`RefCell`/atomic/raw-pointer-based
// interior mutability and no `&mut self` method anywhere in this module
// that could mutate them through a shared reference; or (b) a read-only
// GraphBLAS call against a matrix the library itself refuses to mutate
// (`GxB_IS_READONLY`, asserted at publication by `assert_invariants` and
// confirmed unbreakable for real against the linked library by this file's
// own `published_setelement_via_raw_ffi_is_refused_readonly` test).
//
// T-015-P (`docs/phase-p-decision-records/T015P-REPORT.md`) is the actual
// evidence this leans on: its C/TSan harness shared ONE published read-only
// matrix across 4/8/16 real threads and had them concurrently call
// `extractElement`, `mxv`, `vxm`, `mxm`, transpose-as-input, row iteration,
// and `extractTuples` against it -- sparse and hypersparse, with
// `GxB_HYPER_HASH` left enabled and explicitly disabled, including 5
// repeats of the highest-risk configuration (hypersparse, hash enabled, 8
// threads, so the hyper-hash `Y` is absent at publication and must not be
// lazily (re)built in a racy way on first concurrent use) -- and found
// **zero TSan-detected races** in every run. `container::tests::
// published_matrix_is_sync_concurrent_reads_are_correct_{sparse,
// hypersparse}` below re-runs that same scenario at the Rust level, through
// this crate's real linked library, sharing one `Arc<PublishedMatrix<bool>>`
// across real `std::thread`s and checking every value read against
// hand-computed expected results (not just "doesn't crash").
//
// **What this justification does and does not cover (the audit, stated
// honestly, not just "should be fine"):**
// - Covered, matching T-015-P's tested op list exactly: `extractElement`
//   (via `GraphBlasType::matrix_extract_element`), `extractTuples` (via
//   `matrix_extract_tuples`), `mxv`/`vxm`/`mxm` (via `GrB_mxv`/`GrB_vxm`/
//   `GrB_mxm` with the published matrix as an input operand, output written
//   to a private, per-call, exclusively-owned `Matrix`/`Vector`), and
//   transpose-as-input (`GrB_transpose`, published matrix as `A`, output to
//   a private matrix). None of these write through the published matrix's
//   handle -- GraphBLAS's own read-only guard is what makes that true, not
//   an assumption.
// - `CsrArena`'s accessors (`rows`, `ap`/`ah`/`ai`/`ax`) make no GraphBLAS
//   call whatsoever -- they are narrower than anything T-015-P needed to
//   test, being plain immutable-slice indexing over memory this struct
//   alone owns and never mutates.
// - **Explicit gap found by this audit, not silently assumed covered:**
//   `assert_invariants` calls `GrB_Matrix_get_INT32` three times
//   (`GxB_IS_READONLY`/`GxB_WILL_WAIT`/`GxB_SPARSITY_STATUS`). These are not
//   literally in T-015-P's tested op list. They are, however, simple
//   get-only attribute queries on the matrix header -- structurally
//   unrelated to the hyper-hash lazy-rebuild hazard T-015-P was probing
//   (they read flags already fixed at publication time, not row/column
//   structure) -- so this impl relies on that structural argument for
//   `assert_invariants` specifically, rather than claiming T-015-P measured
//   it directly. If a future caller adds a method that calls a GraphBLAS
//   function outside T-015-P's tested list (or outside this "plain
//   attribute getter" carve-out), that new method needs its own
//   justification before this `Sync` impl still covers it.
// - `as_raw()` returns the same read-only handle T-015-P called all of the
//   above on; it performs no GraphBLAS call itself, so it adds no risk
//   beyond what a caller does with the handle -- already true (and already
//   the caller's own `unsafe` obligation) before this impl existed.
// - `unpublish(self)` takes `self` by value, not `&self`, so it is
//   unreachable through a shared `&PublishedMatrix<T>` (or
//   `Arc<PublishedMatrix<T>>`) regardless of `Sync` -- irrelevant to this
//   contract, not a hole in it.
//
// **Honest limitation carried over from T-015-P itself:** "no TSan-detected
// race across every configuration tried" is strong empirical evidence, not
// a formal proof of absence -- the one introspection call that could fully
// confirm `Y`'s internal state (`GxB_unpack_HyperHash`) is itself refused
// as a mutation on read-only objects, so neither T-015-P's harness nor this
// crate's tests can observe what's behind that curtain. This `Sync` impl is
// made on that basis, matching the rigor T-015-P's own decision record
// applied to the D-32'' policy it evaluated.
//
// **Update (T-034) -- a real gap found in this list, after the fact, not just
// theorized:** `PublishedMatrix::dup_to_owned` (`GrB_Matrix_dup`, added by
// T-034) is *not* covered by this impl's justification. It was originally
// reasoned to be "the same shape as `extractTuples`/transpose" and therefore
// implicitly safe -- that reasoning was wrong: `nodus-core`'s own concurrency
// test found real, reliably-reproducible crashes when a thread's
// `dup_to_owned` call raced another thread's `mxv`/`vxm`/`extractElement`
// call against the *same* `PublishedMatrix`. See `dup_to_owned`'s own doc
// comment for the retraction and the corrected, honest safe-usage
// requirement (external coordination -- `nodus-core` used a per-relation
// `RwLock`). **Superseded (§36): that crash was the double free in
// `container::publish`, fixed in `e70d5a2`; `nodus-core` no longer takes any
// lock and the gates in `ci/` pass without one. The paragraph above is kept as
// history, not as a current requirement.** This `unsafe impl Sync` itself is not withdrawn (the ops it
// *was* tested for, per the audit above, remain genuinely safe to call
// concurrently), but it must not be read as covering `dup_to_owned` too.
unsafe impl<T: GraphBlasType> Sync for PublishedMatrix<T> {}

impl<T: GraphBlasType> PublishedMatrix<T> {
    /// Direct Rust-side arena access (no FFI): `Ap`/`Ah`/`Ai`/`Ax` and
    /// `rows(slot)`.
    pub fn arena(&self) -> &CsrArena<T> {
        &self.arena
    }

    /// Row count.
    pub fn nrows(&self) -> u64 {
        self.arena.nrows
    }

    /// Column count.
    pub fn ncols(&self) -> u64 {
        self.arena.ncols
    }

    /// Raw, read-only `GrB_Matrix` handle -- valid as an input to any
    /// GraphBLAS method (`mxm`/`mxv`/etc.), never as an output.
    pub fn as_raw(&self) -> ffi::GrB_Matrix {
        self.matrix
    }

    /// The number of non-empty vectors (rows, for this row-major arena) that was
    /// **materialised into `A->nvec_nonempty` at publication** (§36). Never negative.
    ///
    /// GraphBLAS caches this field lazily *during reads*: `GB_AxB_dot2_control`
    /// (`mxm`/`mxv`) and `GB_dup_worker` (`GrB_Matrix_dup`) call
    /// `GB_nvec_nonempty_update`, which computes the value and writes it back into the
    /// matrix header when it reads as `-1`. Those accesses are wrapped in
    /// `GB_ATOMIC_READ`/`GB_ATOMIC_WRITE`, which expand to `#pragma omp atomic` -- and to
    /// **nothing at all** when GraphBLAS is built without OpenMP. On a serial build, two
    /// reader threads sharing one published matrix therefore raced on a plain 8-byte
    /// store (`docs/V0-SCAFFOLD-STATUS.md` §32.2). Supplying the value through the
    /// container at load time removes the write entirely: `GB_nvec_nonempty_update` finds
    /// a non-negative value and returns without storing.
    pub fn nvec_nonempty(&self) -> i64 {
        self.nvec_nonempty
    }

    /// Assert the read-only/no-pending-work/pinned-sparsity guarantees
    /// `docs/design/03-topology-storage.md` §8 requires at publication.
    /// [`publish`] already calls this before returning; exposed separately
    /// so tests (and callers who want to re-check after passing the handle
    /// through other code) can assert it independently.
    pub fn assert_invariants(&self) -> Result<()> {
        let mut readonly: i32 = 0;
        // SAFETY: `self.matrix` is valid; `readonly` is a valid out-pointer.
        let info = unsafe {
            ffi::GrB_Matrix_get_INT32(
                self.matrix,
                &mut readonly,
                ffi::GxB_Option_Field::GxB_IS_READONLY as std::os::raw::c_int,
            )
        };
        check(info)?;
        assert_eq!(readonly, 1, "published matrix must report GxB_IS_READONLY");

        let mut will_wait: i32 = 0;
        // SAFETY: see above.
        let info = unsafe {
            ffi::GrB_Matrix_get_INT32(
                self.matrix,
                &mut will_wait,
                ffi::GxB_Option_Field::GxB_WILL_WAIT as std::os::raw::c_int,
            )
        };
        check(info)?;
        assert_eq!(will_wait, 0, "published matrix must have no pending work");

        let mut status: i32 = 0;
        // SAFETY: see above.
        let info = unsafe {
            ffi::GrB_Matrix_get_INT32(
                self.matrix,
                &mut status,
                ffi::GxB_Option_Field::GxB_SPARSITY_STATUS as std::os::raw::c_int,
            )
        };
        check(info)?;
        assert!(
            status == ffi::GxB_HYPERSPARSE as i32 || status == ffi::GxB_SPARSE as i32,
            "published matrix must be HYPERSPARSE or SPARSE, got status={status}"
        );

        // §36: `A->nvec_nonempty` must have been materialised *at publication*, before
        // this object could be shared -- otherwise the first concurrent `mxv`/`mxm`/`dup`
        // reader computes it and writes it back into the shared matrix header, and on an
        // OpenMP-less build that write is not atomic (§32.2's TSan report). GraphBLAS
        // exposes no getter for the field, so what is asserted here is the value
        // publication supplied through the container, re-derived from the arena: if a
        // future edit drops the `nrows_nonempty` assignment in `from_arena`, this fires.
        let recount = count_nonempty_vectors(&self.arena.ap);
        assert!(
            self.nvec_nonempty >= 0,
            "published matrix must carry a materialised nvec_nonempty, got {}",
            self.nvec_nonempty
        );
        assert_eq!(
            self.nvec_nonempty, recount,
            "published matrix's materialised nvec_nonempty disagrees with its own Ap"
        );
        Ok(())
    }

    /// `matrix[row, col]`, or `Ok(None)` if no entry is stored there
    /// (`GrB_NO_VALUE`) -- the read-only-matrix equivalent of
    /// `Matrix::extract_element`, added for T-034 (`nodus-core`'s
    /// `relation.rs`/`hyper_relation.rs` reading directly off a published
    /// matrix instead of an owned one). Covered by the `Sync` impl's audit
    /// above: this is exactly T-015-P's tested `extractElement` op.
    pub fn extract_element(&self, row: u64, col: u64) -> Result<Option<T>> {
        // SAFETY: `self.matrix` is a valid, non-null `GrB_Matrix` whose type
        // matches `T::grb_type()` (established at publication).
        let (info, value) = unsafe { T::matrix_extract_element(self.matrix, row, col) };
        if info == ffi::GrB_Info::GrB_NO_VALUE {
            return Ok(None);
        }
        check(info)?;
        Ok(Some(value))
    }

    /// Duplicate this published (read-only) matrix into a fresh,
    /// independently-owned, **mutable** `Matrix<T>` -- real `GrB_Matrix_dup`,
    /// O(nnz), not a pointer move. This is *not* [`Self::unpublish`]: it
    /// leaves `self` (and thus every other owner of the same
    /// `Arc<PublishedMatrix<T>>`/`Arc<Snapshot>`) completely untouched,
    /// producing a brand-new, exclusively-owned copy instead of consuming
    /// the published matrix in place. This is the "clone of the current
    /// published state" step of the D-33'' write lifecycle
    /// (`docs/design/03-topology-storage.md` §2: unload -> owned reload ->
    /// mutate -> republish) -- added for T-034 so a writer can build a
    /// private working copy to mutate while readers keep sharing the
    /// still-published original via `Arc`.
    ///
    /// **`Sync` audit note (T-034) -- corrected after this method's own hazard was found the
    /// hard way, not just reasoned about.** The original version of this doc comment argued
    /// that `GrB_Matrix_dup`, while not literally in T-015-P's tested op list
    /// (`extractElement`/`mxv`/`vxm`/`mxm`/transpose/row-iteration/`extractTuples`), was "the
    /// same shape of operation as the already-tested `extractTuples`/transpose" and therefore
    /// covered by the same `Sync` reasoning. **That argument turned out to be wrong in
    /// practice, not just unproven.** `nodus-core`'s own concurrency test (a writer thread
    /// calling this method on a `PublishedMatrix` while reader threads concurrently called
    /// `mxv`/`vxm`/`extractElement` on that *same* matrix through a shared `Arc<Snapshot>`)
    /// reproduced real, reliable `SIGTRAP`/`SIGSEGV` crashes -- confirmed by a minimal,
    /// isolated repro that reads-only-plus-unrelated-writer was solid but reads-plus-
    /// concurrent-dup-of-the-*same*-matrix crashed consistently. **This method's `Sync`
    /// coverage claim is retracted:** calling `dup_to_owned` concurrently with any other
    /// GraphBLAS call on the *same* `PublishedMatrix<T>` is **not** established safe by
    /// anything in this crate, T-015-P included, and is known (not just suspected) to crash
    /// this vendored, OpenMP-less GraphBLAS build. Safe usage requires the caller to ensure
    /// no other thread is concurrently calling a GraphBLAS-backed method on the *same*
    /// `PublishedMatrix<T>` while `dup_to_owned` runs on it -- `nodus-core`'s
    /// `PublishedStructuralRelation`/`PublishedHyperRelation` do this via a per-relation
    /// `RwLock` (see their doc comments); a caller of this crate directly must provide its
    /// own equivalent coordination. This is documented here, not silently left as a dangling
    /// unverified claim, precisely because "reasoned to be probably fine" already misled this
    /// task once.
    ///
    /// **Superseded (§36 / `docs/unsafe-audit.md` F1).** The crashes described above were
    /// the double free in `container::publish` (fixed in `e70d5a2`), not an inherent limit of
    /// this GraphBLAS build; the remaining reader-vs-reader race (`nvec_nonempty`) is closed
    /// by materialising it at publication. `nodus-core` no longer wraps this call in any
    /// lock (the database-wide `RwLock` was removed), and the sanitizer and hazard-probe
    /// gates pass without one. The retraction text is kept as history.
    pub fn dup_to_owned(&self, _ctx: &Context) -> Result<Matrix<T>> {
        let mut handle: ffi::GrB_Matrix = std::ptr::null_mut();
        // SAFETY: `handle` is a valid out-pointer; `self.matrix` is a
        // valid, non-null `GrB_Matrix` -- `GrB_Matrix_dup` accepts any
        // valid matrix as input (read-only or not) and always allocates a
        // fresh, ordinarily-owned (mutable) matrix as output.
        let info = unsafe { ffi::GrB_Matrix_dup(&mut handle, self.matrix) };
        check(info)?;
        // SAFETY: `handle` is a valid, non-null `GrB_Matrix` of type
        // `T::grb_type()` (`GrB_Matrix_dup` preserves the source's type),
        // uniquely owned by this call.
        Ok(unsafe { Matrix::from_raw(handle) })
    }


    /// Assemble a **read-only** `GrB_Matrix` over an already-Rust-owned [`CsrArena`] --
    /// the O(1) "container load" half of D-33''/T-019'' publication, split out of
    /// [`publish`] so a caller that already holds a finished arena (one produced by
    /// [`CsrArena::from_csr`] from a CSR merged in Rust, D-15'/D-16' Stage 1) can run
    /// *only* this step under whatever exclusion it needs. This method performs exactly:
    /// four `GxB_Vector_load(GxB_IS_READONLY)` calls (borrowing, not copying, the arena's
    /// arrays), one `GxB_load_Matrix_from_Container`, one `GrB_Matrix_wait`, and the three
    /// `GrB_Matrix_get_INT32` invariant checks -- none of which reads or writes the array
    /// *contents*, so its cost does not depend on `nnz`. No arithmetic, no copy, no resize.
    pub fn from_arena(arena: CsrArena<T>) -> Result<Self> {
        disable_hyper_hash_globally()?;
        // §36: materialise `nvec_nonempty` here, single-threaded, *before* the matrix can
        // be shared -- see `Self::nvec_nonempty`. This is a plain Rust pass over `Ap`
        // (O(nvec), no FFI), handed to the load through the container's public
        // `nrows_nonempty` field.
        let nvec_nonempty = count_nonempty_vectors(&arena.ap);
        // Rebuild a fresh read-only matrix from the arena, exactly as `docs/
        // design/03-topology-storage.md` §1 step 1-2 describes.
        // SAFETY: `arena`'s arrays are valid for their declared lengths and
        // remain valid (and unmutated) for as long as the resulting vectors
        // and matrix are used -- guaranteed by `arena` outliving `matrix` in
        // `PublishedMatrix`'s field order.
        let vp = arena.ap.load_readonly()?;
        let vh = match &arena.ah {
            Some(ah) => Some(ah.load_readonly()?),
            None => None,
        };
        let vi = arena.ai.load_readonly()?;
        let vx = arena.ax.load_readonly()?;

        let mut container: ffi::GxB_Container = std::ptr::null_mut();
        // SAFETY: `container` is a valid out-pointer.
        let info = unsafe { ffi::GxB_Container_new(&mut container) };
        check(info)?;
        // SAFETY: `container` was just created; `vp`/`vh`/`vi`/`vx` are valid.
        unsafe {
            (*container).nrows = arena.nrows;
            (*container).ncols = arena.ncols;
            (*container).nvals = arena.ai.n();
            (*container).format = arena.format;
            // `GxB_Container_new` pre-allocates empty `p`/`h`/`b`/`i`/`x`
            // component vectors; free the four we replace, or every call
            // leaks them (§29 finding; `b` is left in place and freed by
            // `GxB_Container_free`).
            ffi::GrB_Vector_free(&mut (*container).p);
            ffi::GrB_Vector_free(&mut (*container).h);
            ffi::GrB_Vector_free(&mut (*container).i);
            ffi::GrB_Vector_free(&mut (*container).x);
            (*container).p = vp;
            (*container).h = vh.unwrap_or(std::ptr::null_mut());
            (*container).i = vi;
            (*container).x = vx;
            (*container).iso = arena.iso;
            (*container).jumbled = arena.jumbled;
            // §36. `GxB_Container_new_arena` defaults `orientation` to `GrB_ROWMAJOR`
            // and both `*_nonempty` fields to `-1` ("not computed"); this arena is
            // row-major, so `GB_load_from_container` takes `nrows_nonempty` as
            // `A->nvec_nonempty`. Set the orientation explicitly too, so the pairing of
            // the two fields cannot silently invert if the default ever changes.
            (*container).orientation = ffi::GrB_Orientation::GrB_ROWMAJOR as i32;
            (*container).nrows_nonempty = nvec_nonempty;
            (*container).ncols_nonempty = -1;
        }

        let mut matrix: ffi::GrB_Matrix = std::ptr::null_mut();
        // SAFETY: `matrix` is a valid out-pointer; `T::grb_type()` is valid.
        let info = unsafe { ffi::GrB_Matrix_new(&mut matrix, T::grb_type(), 0, 0) };
        check(info)?;
        // SAFETY: `matrix` is freshly created; `container` is fully populated
        // with read-only components above.
        let info =
            unsafe { ffi::GxB_load_Matrix_from_Container(matrix, container, std::ptr::null_mut()) };
        check(info)?;
        // SAFETY: `container` is valid and no longer needed.
        unsafe {
            ffi::GxB_Container_free(&mut container);
        }

        // `GxB_load_Matrix_from_Container` can leave a freshly assembled
        // hypersparse matrix with pending work (`GxB_WILL_WAIT == true`) --
        // found empirically while building this: the read-only guarantee
        // itself is already established (T015-P confirmed `wait` on a
        // read-only object is a harmless no-op), but the "no pending work"
        // half of §8's invariant needs this explicit `wait` first, since load
        // doesn't materialize on its own. See `docs/V0-SCAFFOLD-STATUS.md` §7.
        // SAFETY: `matrix` is a valid, freshly loaded `GrB_Matrix`.
        let info =
            unsafe { ffi::GrB_Matrix_wait(matrix, ffi::GrB_WaitMode::GrB_MATERIALIZE as i32) };
        check(info)?;

        let published = PublishedMatrix {
            matrix,
            arena,
            nvec_nonempty,
        };
        published.assert_invariants()?;
        Ok(published)
    }

    /// Reverse D-33''/T-019'': hand the arena's arrays back to a fresh,
    /// **owned, mutable** `GrB_Matrix` -- O(1), the same pointer move as
    /// publication, just in the other direction. Consumes `self`; the
    /// caller now owns the data again via the returned [`Matrix<T>`].
    pub fn unpublish(self) -> Result<Matrix<T>> {
        // `self` is wrapped in `ManuallyDrop` so neither field runs through
        // `PublishedMatrix::drop` (which would double-free `matrix`, freed
        // manually below) or `CsrArena::drop` (which would free the very
        // arrays this function is about to hand off to a new owner).
        let mut this = std::mem::ManuallyDrop::new(self);
        // Do not introduce `?` or other early returns before the arena's `ptr::read`
        // below: until that read, no owner will drop the arrays on an error path.

        // SAFETY: `this.matrix` is a valid, non-null `GrB_Matrix` created
        // by `publish`/a prior `unpublish`+`publish` cycle, not yet freed.
        // Freed *first*, same ordering requirement as `CsrArena::drop`,
        // before the arrays are reloaded as owned below.
        unsafe {
            ffi::GrB_Matrix_free(&mut this.matrix);
        }

        // SAFETY: `this` is `ManuallyDrop`, so `this.arena` will never be
        // dropped through `this` again; reading it out by value here is
        // the one and only place it moves.
        let arena = unsafe { std::ptr::read(&this.arena) };

        // SAFETY: `arena.ap`/`ah`/`ai` are valid `IndexArray`s whose
        // internal type tag matches their real element type (established
        // at unload time); ownership transfers to the freshly created
        // vectors below (`GrB_DEFAULT`), so `arena`'s copies are never
        // used again after this point.
        let vp = arena.ap.reload_owned()?;
        let vh = match &arena.ah {
            Some(ah) => Some(ah.reload_owned()?),
            None => None,
        };
        let vi = arena.ai.reload_owned()?;
        let vx = arena.ax.reload_owned()?;

        let mut container: ffi::GxB_Container = std::ptr::null_mut();
        // SAFETY: `container` is a valid out-pointer.
        let info = unsafe { ffi::GxB_Container_new(&mut container) };
        check(info)?;

        // SAFETY: `container` was just created by `GxB_Container_new`, so
        // dereferencing it to set fields is valid; `vp`/`vh`/`vi`/`vx` are
        // valid `GrB_Vector` handles just created above.
        unsafe {
            (*container).nrows = arena.nrows;
            (*container).ncols = arena.ncols;
            (*container).nvals = arena.ai.n();
            (*container).format = arena.format;
            // `GxB_Container_new` pre-allocates empty `p`/`h`/`b`/`i`/`x`
            // component vectors; free the four we replace, or every call
            // leaks them (§29 finding; `b` is left in place and freed by
            // `GxB_Container_free`).
            ffi::GrB_Vector_free(&mut (*container).p);
            ffi::GrB_Vector_free(&mut (*container).h);
            ffi::GrB_Vector_free(&mut (*container).i);
            ffi::GrB_Vector_free(&mut (*container).x);
            (*container).p = vp;
            (*container).h = vh.unwrap_or(std::ptr::null_mut());
            (*container).i = vi;
            (*container).x = vx;
            (*container).iso = arena.iso;
            (*container).jumbled = arena.jumbled;
        }

        // `arena`'s `Ap`/`Ah`/`Ai`/`Ax` pointers have all had their
        // ownership transferred to `vp`/`vh`/`vi`/`vx` above (`GrB_DEFAULT`
        // in `reload_owned`); letting `arena` drop normally here would run
        // `CsrArena::drop`'s `reclaim`, freeing that same memory a second
        // time (a real use-after-free/double-free found while building
        // this -- it reliably crashed with SIGTRAP from the allocator's
        // own corruption check). `arena` must never be dropped past this
        // point.
        std::mem::forget(arena);

        let mut new_handle: ffi::GrB_Matrix = std::ptr::null_mut();
        // SAFETY: `new_handle` is a valid out-pointer; `T::grb_type()`
        // requires initialization, which having reached this point (via a
        // `PublishedMatrix<T>` that could only be built after `T::grb_type`
        // was already used) attests to.
        let info = unsafe { ffi::GrB_Matrix_new(&mut new_handle, T::grb_type(), 0, 0) };
        check(info)?;
        // SAFETY: `new_handle` is a freshly created matrix; `container` is
        // fully populated above.
        let info = unsafe {
            ffi::GxB_load_Matrix_from_Container(new_handle, container, std::ptr::null_mut())
        };
        check(info)?;

        // SAFETY: `container` is valid and no longer needed after loading.
        unsafe {
            ffi::GxB_Container_free(&mut container);
        }

        // SAFETY: `new_handle` is a valid, non-null `GrB_Matrix` of type
        // `T::grb_type()`, uniquely owned by this call.
        Ok(unsafe { Matrix::from_raw(new_handle) })
    }
}

impl<T: GraphBlasType> Drop for PublishedMatrix<T> {
    fn drop(&mut self) {
        if !self.matrix.is_null() {
            // SAFETY: `self.matrix` is valid and not yet freed; freeing it
            // drops GraphBLAS's borrow on `self.arena`'s buffers, which is
            // why this field is declared (and thus dropped) before `arena`.
            unsafe {
                ffi::GrB_Matrix_free(&mut self.matrix);
            }
        }
    }
}

/// D-32'': disable `GxB_HYPER_HASH` globally, once per process, so a
/// published hypersparse matrix (whose hyper-hash `Y` is deliberately not
/// carried across publication -- see `docs/design/03-topology-storage.md`
/// §4) never triggers a lazy hash rebuild on a read-only object. Per
/// T015P-REPORT.md, the real mechanism is `GrB_Global_set_Scalar` with an
/// `INT64` scalar (the plain `GrB_get`/`GrB_set` macros have no direct
/// `int64` case for this global option).
pub(crate) fn disable_hyper_hash_globally() -> Result<()> {
    static RESULT: std::sync::OnceLock<ffi::GrB_Info> = std::sync::OnceLock::new();
    let stored = *RESULT.get_or_init(|| {
        let mut scalar: ffi::GrB_Scalar = std::ptr::null_mut();
        // SAFETY: `scalar` is a valid out-pointer.
        let info = unsafe { ffi::GrB_Scalar_new(&mut scalar, ffi::GrB_INT64) };
        if info != ffi::GrB_Info::GrB_SUCCESS {
            return info;
        }
        // SAFETY: `scalar` was just created with type `GrB_INT64`.
        let mut info = unsafe { ffi::GrB_Scalar_setElement_INT64(scalar, 0) };
        if info == ffi::GrB_Info::GrB_SUCCESS {
            // SAFETY: `GrB_GLOBAL` is a process-lifetime built-in handle;
            // `scalar` is valid and holds an `INT64` value.
            info = unsafe {
                ffi::GrB_Global_set_Scalar(
                    ffi::GrB_GLOBAL,
                    scalar,
                    ffi::GxB_Option_Field::GxB_HYPER_HASH as std::os::raw::c_int,
                )
            };
        }
        // SAFETY: `scalar` is valid and no longer needed.
        unsafe {
            ffi::GrB_Scalar_free(&mut scalar);
        }
        info
    });
    check(stored)
}

/// Publish an owned, mutable [`Matrix<T>`] as a read-only
/// [`PublishedMatrix`] (D-33''/T-019''): `wait(MATERIALIZE)` →
/// `GxB_unload_Matrix_into_Container` → Rust takes ownership of
/// `Ap`/`Ah`/`Ai`/`Ax` → load each array back as a **read-only**
/// `GrB_Vector` → assemble a new read-only `GrB_Matrix` via
/// `GxB_load_Matrix_from_Container`.
///
/// Also implements D-32'' (disable `GxB_HYPER_HASH` globally, once) and
/// asserts the §8 publication invariants before returning.
pub fn publish<T: GraphBlasType>(_ctx: &Context, mut m: Matrix<T>) -> Result<PublishedMatrix<T>> {
    disable_hyper_hash_globally()?;

    // Pin the format so it can never silently flip to bitmap/full (D-33''
    // §1 step 3) -- must happen before `wait` so the materialized form is
    // already in the pinned format.
    m.set_sparsity_control((ffi::GxB_HYPERSPARSE | ffi::GxB_SPARSE) as i32)?;
    m.wait()?;

    let mut container: ffi::GxB_Container = std::ptr::null_mut();
    // SAFETY: `container` is a valid out-pointer.
    let info = unsafe { ffi::GxB_Container_new(&mut container) };
    check(info)?;

    // SAFETY: `m.as_raw()` is valid, materialized, non-jumbled (per
    // `wait` above); `container` is freshly created.
    let info = unsafe {
        ffi::GxB_unload_Matrix_into_Container(m.as_raw(), container, std::ptr::null_mut())
    };
    check(info)?;

    // SAFETY: `container` was just populated by the unload above, so
    // dereferencing it to read fields is valid.
    let (nrows, ncols, format, iso, jumbled, p_handle, h_handle, i_handle, x_handle) = unsafe {
        (
            (*container).nrows,
            (*container).ncols,
            (*container).format,
            (*container).iso,
            (*container).jumbled,
            (*container).p,
            (*container).h,
            (*container).i,
            (*container).x,
        )
    };
    let is_hyper = format == ffi::GxB_HYPERSPARSE as i32;

    // SAFETY: `p_handle` is a valid, non-null `GrB_Vector` populated by
    // the unload above (`GxB_unload_Matrix_into_Container` always
    // produces `p`).
    let ap = unsafe { IndexArray::unload(p_handle)? };
    let ah = if is_hyper {
        // SAFETY: `h_handle` is valid and non-null since `is_hyper` is
        // true (only then does `GxB_unload_Matrix_into_Container`
        // populate `h`).
        Some(unsafe { IndexArray::unload(h_handle)? })
    } else {
        None
    };
    // SAFETY: `i_handle` is a valid, non-null `GrB_Vector` populated by
    // the unload above.
    let ai = unsafe { IndexArray::unload(i_handle)? };
    // SAFETY: `x_handle` is a valid `GrB_Vector` populated by the unload
    // above, of type `T::grb_type()` (it was the value array of a
    // `Matrix<T>`).
    let ax = unsafe { unload_typed_vector::<T>(x_handle, T::grb_type())? };

    // The component vectors are now empty shells (their arrays were moved
    // out above). `GxB_Container_free` frees every component vector the
    // container still points at (`p`, `h`, `b`, `i`, `x`, `Y`) and then the
    // header -- so the shells must be freed by it and **only** by it.
    //
    // §29 (2026-09-22): this code used to `GrB_Vector_free` the four shells
    // itself *and then* call `GxB_Container_free`, whose `GB_Matrix_free`
    // re-read each already-freed header through the container's stale
    // `p`/`h`/`i`/`x` pointers. Single-threaded that read saw `GB_FREED` and
    // was skipped (benign); with another thread allocating concurrently the
    // freed block could already hold that thread's live `GrB_Vector`
    // header (`magic == GB_MAGIC`), which this thread then freed out from
    // under it -- the heap corruption T-034 (§20) attributed to the
    // GraphBLAS engine and worked around with the database-wide guard.
    // Guard Malloc (`DYLD_INSERT_LIBRARIES=/usr/lib/libgmalloc.dylib`)
    // caught it deterministically in `GxB_Container_free -> GB_Matrix_free`.
    //
    // SAFETY: `container` is valid; its component vectors are valid, empty
    // shells that nothing else references (`p_handle` etc. above are copies
    // of the container's own pointers and are not used again).
    unsafe {
        ffi::GxB_Container_free(&mut container);
    }

    // `m` (the now-emptied original matrix) is dropped normally here,
    // freeing its (empty) handle.
    drop(m);

    let arena = CsrArena::<T> {
        ap,
        ah,
        ai,
        ax,
        nrows,
        ncols,
        format,
        iso,
        jumbled,
    };

    PublishedMatrix::from_arena(arena)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ops, Context, Vector};
    use std::sync::Arc;

    fn small_bool_matrix(ctx: &Context) -> Matrix<bool> {
        let mut m = Matrix::<bool>::new(ctx, 5, 5).unwrap();
        m.set_element(0, 1, true).unwrap();
        m.set_element(0, 4, true).unwrap();
        m.set_element(2, 0, true).unwrap();
        m.set_element(2, 3, true).unwrap();
        m.set_element(4, 4, true).unwrap();
        m
    }

    #[test]
    fn publish_reports_readonly_and_pinned_sparsity() {
        let ctx = Context::new();
        let m = small_bool_matrix(&ctx);
        let published = publish(&ctx, m).unwrap();
        published.assert_invariants().unwrap();
        assert_eq!(published.nrows(), 5);
        assert_eq!(published.ncols(), 5);
        // A 5x5 matrix's indices comfortably fit in 32 bits -- confirms
        // this module's width-detection path picks that up correctly
        // rather than assuming 64-bit.
        assert!(published.arena().ai().as_u32_slice().is_some());
    }

    #[test]
    fn publication_materialises_nvec_nonempty() {
        // §36. `small_bool_matrix` fills rows 0, 2 and 4 of a 5x5 matrix and leaves
        // rows 1 and 3 empty, so the row-major arena has exactly 3 non-empty vectors.
        // Publishing must hand that number to `GxB_load_Matrix_from_Container` (via the
        // container's `nrows_nonempty`), so no reader ever has to compute and write it
        // back into a shared matrix header -- §32.2's race.
        let ctx = Context::new();
        let published = publish(&ctx, small_bool_matrix(&ctx)).unwrap();
        assert_eq!(published.nvec_nonempty(), 3);
        published.assert_invariants().unwrap();

        // Round-tripping through `unpublish` + `publish` must keep it materialised.
        let again = publish(&ctx, published.unpublish().unwrap()).unwrap();
        assert_eq!(again.nvec_nonempty(), 3);
        again.assert_invariants().unwrap();
    }

    #[test]
    fn nvec_nonempty_counts_arena_rows_directly_from_csr() {
        // `from_arena` needs `GrB_init` to have run; `Context::new` is the token that
        // guarantees it (it carries no state, so it is only held, never used).
        let _ctx = Context::new();
        // Rows 0 and 2 non-empty, rows 1 and 3 empty.
        let arena = CsrArena::<bool>::from_csr(4, 4, &[0, 2, 2, 3, 3], &[0, 3, 1], &[true], true)
            .unwrap();
        let published = PublishedMatrix::from_arena(arena).unwrap();
        assert_eq!(published.nvec_nonempty(), 2);

        // An entirely empty arena materialises to 0, not -1.
        let empty = CsrArena::<bool>::from_csr(3, 3, &[0, 0, 0, 0], &[], &[true], true).unwrap();
        let published = PublishedMatrix::from_arena(empty).unwrap();
        assert_eq!(published.nvec_nonempty(), 0);
        published.assert_invariants().unwrap();

    }

    #[test]
    fn published_setelement_via_raw_ffi_is_refused_readonly() {
        let ctx = Context::new();
        let m = small_bool_matrix(&ctx);
        let published = publish(&ctx, m).unwrap();

        // The actual point of D-33'': attempt a mutation directly on the
        // raw handle and confirm the library itself refuses it.
        // SAFETY: `published.as_raw()` is a valid `GrB_Matrix` handle;
        // `GrB_Matrix_setElement_BOOL` is a normal, safe-to-call FFI
        // function that either succeeds or returns an error code -- it
        // does not corrupt memory on a read-only target, it just refuses.
        let info = unsafe { ffi::GrB_Matrix_setElement_BOOL(published.as_raw(), true, 1, 1) };
        assert_eq!(
            info,
            ffi::GrB_Info::GxB_OUTPUT_IS_READONLY,
            "expected GxB_OUTPUT_IS_READONLY (-7003), got {info:?}"
        );
    }

    #[test]
    fn rows_accessor_matches_hand_built_matrix() {
        let ctx = Context::new();
        // A small, deliberately hand-traceable matrix: row 0 -> {1, 4},
        // row 2 -> {0, 3}, row 4 -> {4}. Rows 1 and 3 are empty.
        let m = small_bool_matrix(&ctx);
        let published = publish(&ctx, m).unwrap();
        let arena = published.arena();

        // Sparse (non-hypersparse) format for a 5x5 matrix at this nnz is
        // the expected default; every row 0..5 is present as its own slot.
        assert_eq!(arena.format(), ffi::GxB_SPARSE as i32);
        assert!(arena.ah().is_none());

        let mut row0 = arena.rows(0);
        row0.sort();
        assert_eq!(row0, vec![1u64, 4]);

        assert!(arena.rows(1).is_empty());

        let mut row2 = arena.rows(2);
        row2.sort();
        assert_eq!(row2, vec![0u64, 3]);

        assert!(arena.rows(3).is_empty());
        assert_eq!(arena.rows(4), vec![4u64]);
    }

    #[test]
    fn unpublish_round_trips_to_the_same_entries() {
        let ctx = Context::new();
        let m = small_bool_matrix(&ctx);
        let mut before: Vec<(u64, u64, bool)> = {
            let (r, c, v) = m.extract_tuples().unwrap();
            r.into_iter()
                .zip(c)
                .zip(v)
                .map(|((r, c), v)| (r, c, v))
                .collect()
        };
        before.sort();

        let published = publish(&ctx, m).unwrap();
        let mut owned_again = published.unpublish().unwrap();
        owned_again.wait().unwrap();

        let mut after: Vec<(u64, u64, bool)> = {
            let (r, c, v) = owned_again.extract_tuples().unwrap();
            r.into_iter()
                .zip(c)
                .zip(v)
                .map(|((r, c), v)| (r, c, v))
                .collect()
        };
        after.sort();

        assert_eq!(
            before, after,
            "unpublish must round-trip to identical entries"
        );
    }

    #[test]
    fn publish_unpublish_publish_reuses_the_same_arrays() {
        // O(1) publication is a pointer move, not a copy -- confirm the
        // arena's underlying addresses survive a full publish -> unpublish
        // -> publish cycle unchanged, and note the timing (not a strict
        // benchmark, per the task, but easy to observe here).
        let ctx = Context::new();
        let m = small_bool_matrix(&ctx);

        let published1 = publish(&ctx, m).unwrap();
        let addrs1 = published1.arena().raw_addrs();

        let t0 = std::time::Instant::now();
        let owned = published1.unpublish().unwrap();
        let unpublish_elapsed = t0.elapsed();

        let t1 = std::time::Instant::now();
        let published2 = publish(&ctx, owned).unwrap();
        let publish_elapsed = t1.elapsed();
        let addrs2 = published2.arena().raw_addrs();

        assert_eq!(
            addrs1, addrs2,
            "expected the same Ap/Ah/Ai/Ax heap addresses after a full \
             publish -> unpublish -> publish cycle (O(1) pointer moves, no copy)"
        );
        eprintln!(
            "publish/unpublish round-trip timing (informational, not a strict benchmark): \
             unpublish={unpublish_elapsed:?}, republish={publish_elapsed:?}"
        );
    }

    /// D-33''/T-014 ask for support across both 32- and 64-bit index
    /// widths. GraphBLAS itself picks the width from actual dimensions
    /// (see this module's doc comment) -- a huge-dimension, sparsely
    /// populated matrix (matching T015-P's own harness, which used
    /// ~2^40-scale dimensions to force real 64-bit indexing) exercises the
    /// `IndexArray::U64` path; the small matrices above exercise `U32`.
    #[test]
    fn huge_dimensions_produce_real_64_bit_indices() {
        let ctx = Context::new();
        let huge = 1u64 << 40;
        let mut m = Matrix::<bool>::new(&ctx, huge, huge).unwrap();
        m.set_element(5, 7, true).unwrap();
        m.set_element(huge - 1, huge - 1, true).unwrap();
        m.wait().unwrap();

        let published = publish(&ctx, m).unwrap();
        assert_eq!(published.nrows(), huge);
        let arena = published.arena();
        assert!(
            arena.ai().as_u64_slice().is_some(),
            "expected 64-bit-indexed Ai for a matrix with 2^40-scale dimensions"
        );

        // The row-lookup accessor still works correctly regardless of the
        // underlying width.
        let mut row5 = arena.rows_by_id(&published, 5);
        row5.sort();
        assert_eq!(row5, vec![7u64]);
    }

    #[test]
    fn round_trip_property_build_unload_reload_extract_tuples() {
        // T-014's requested round-trip property test: build a matrix via
        // setElement calls, publish (which unloads into a container and
        // reloads read-only), unpublish (reload owned), and confirm
        // extractTuples output is identical to the original.
        let ctx = Context::new();
        let mut m = Matrix::<f64>::new(&ctx, 20, 20).unwrap();
        let pairs = [(0u64, 0u64, 1.0), (3, 4, 2.5), (19, 0, 9.9), (10, 10, -1.0)];
        for (r, c, v) in pairs {
            m.set_element(r, c, v).unwrap();
        }
        m.wait().unwrap();
        let mut expected: Vec<(u64, u64, i64)> = {
            let (r, c, v) = m.extract_tuples().unwrap();
            r.into_iter()
                .zip(c)
                .zip(v)
                .map(|((r, c), v)| (r, c, (v * 10.0) as i64))
                .collect()
        };
        expected.sort();

        let published = publish(&ctx, m).unwrap();
        let mut roundtripped = published.unpublish().unwrap();
        roundtripped.wait().unwrap();
        let mut got: Vec<(u64, u64, i64)> = {
            let (r, c, v) = roundtripped.extract_tuples().unwrap();
            r.into_iter()
                .zip(c)
                .zip(v)
                .map(|((r, c), v)| (r, c, (v * 10.0) as i64))
                .collect()
        };
        got.sort();
        assert_eq!(expected, got);
    }

    // Test-only helper: `rows(slot)` assumes `slot` is already a vector
    // slot (== row id for sparse format); for a hypersparse matrix, the
    // corresponding slot for a given row id has to be found via `ah`
    // first. Exercised here to prove `rows`/`ah` compose correctly even
    // though v0's small matrices above stay in sparse (non-hypersparse)
    // format.
    impl<T: GraphBlasType> CsrArena<T> {
        fn slot_for_row(&self, row: u64) -> Option<usize> {
            match self.ah() {
                None => Some(row as usize),
                Some(ah) => (0..ah.n() as usize).find(|&i| ah.get_u64(i) == row),
            }
        }
    }
    trait RowsById<T: GraphBlasType> {
        fn rows_by_id(&self, published: &PublishedMatrix<T>, row: u64) -> Vec<u64>;
    }
    impl<T: GraphBlasType> RowsById<T> for CsrArena<T> {
        fn rows_by_id(&self, published: &PublishedMatrix<T>, row: u64) -> Vec<u64> {
            let _ = published;
            match self.slot_for_row(row) {
                Some(slot) => self.rows(slot),
                None => Vec::new(),
            }
        }
    }

    // --- `unsafe impl Sync for PublishedMatrix<T>`: real concurrent reads
    // from real threads, mirroring T-015-P's own scenario -------------------
    //
    // T-015-P's C/TSan harness is not re-run here (it lives in `harness/
    // t015p/`, outside this crate) -- what's exercised here is the same
    // *scenario* at the Rust level, through this crate's real linked
    // GraphBLAS, sharing one `Arc<PublishedMatrix<bool>>` across genuinely
    // separate `std::thread`s and checking every value read against
    // hand-computed expected results, not just "doesn't crash."
    //
    // Shared driver: given a published matrix and hand-computed expected
    // results for every op T-015-P's harness tested, spawn `nthreads` real
    // threads, each running `iters` rounds of every op against the ONE
    // shared `Arc`, and join them all. A single mismatched value anywhere,
    // in any thread, in any round, fails the test.
    #[allow(clippy::too_many_arguments)]
    fn stress_shared_published_matrix(
        published: Arc<PublishedMatrix<bool>>,
        nthreads: usize,
        iters: usize,
        extract_checks: Vec<(u64, u64, bool)>,
        row_checks: Vec<(u64, Vec<u64>)>,
        expected_nvals: usize,
        mxv_u_idx: Vec<u64>,
        // (index, expected `true`/absent-treated-as-false) -- spot checks,
        // not an exhaustive `0..dims` scan: `dims` is ~2^40 in the
        // hypersparse case, so scanning every index would never finish.
        mxv_checks: Vec<(u64, bool)>,
        vxm_checks: Vec<(u64, bool)>,
        transpose_checks: Vec<(u64, u64, bool)>,
        mxm_checks: Vec<(u64, u64, bool)>,
    ) {
        let dims = published.nrows();
        assert_eq!(dims, published.ncols(), "test matrices here are square");

        let mut handles = Vec::with_capacity(nthreads);
        for _ in 0..nthreads {
            let published = Arc::clone(&published);
            let extract_checks = extract_checks.clone();
            let row_checks = row_checks.clone();
            let mxv_u_idx = mxv_u_idx.clone();
            let mxv_checks = mxv_checks.clone();
            let vxm_checks = vxm_checks.clone();
            let transpose_checks = transpose_checks.clone();
            let mxm_checks = mxm_checks.clone();

            handles.push(std::thread::spawn(move || {
                // Each thread gets its own `Context` (cheap: `Context::new`
                // just attests `GrB_init` already ran, guarded by a
                // process-wide `Once`) and its own private output
                // matrices/vectors -- only `published` is actually shared.
                let ctx = Context::new();
                let lor_land = ops::Semiring::lor_land_bool(&ctx);

                for _ in 0..iters {
                    // 1. extractElement -- T-015-P's textbook stress op.
                    for &(r, c, expected_present) in &extract_checks {
                        // SAFETY: `published.as_raw()` stays a valid,
                        // live, read-only `GrB_Matrix` for as long as this
                        // thread's `Arc<PublishedMatrix<bool>>` clone is
                        // alive; `bool::matrix_extract_element` only reads.
                        let (info, val) =
                            unsafe { bool::matrix_extract_element(published.as_raw(), r, c) };
                        if expected_present {
                            assert_eq!(info, ffi::GrB_Info::GrB_SUCCESS);
                            assert!(val, "expected ({r},{c}) present and true");
                        } else {
                            assert_eq!(
                                info,
                                ffi::GrB_Info::GrB_NO_VALUE,
                                "expected ({r},{c}) absent"
                            );
                        }
                    }

                    // 2. Row iteration -- pure Rust slice reads, no FFI at
                    // all; the narrowest possible read, strictly inside
                    // what T-015-P's FFI-level stress already covers.
                    let arena = published.arena();
                    for (row, expected_neighbours) in &row_checks {
                        let mut got = arena.rows_by_id(&published, *row);
                        got.sort_unstable();
                        assert_eq!(&got, expected_neighbours, "row {row} mismatch");
                    }

                    // 3. extractTuples.
                    // SAFETY: see extractElement above; `expected_nvals`
                    // matches the real, fixed `nvals` of the published
                    // matrix (it never changes after publication).
                    let (info, rows, cols, vals) = unsafe {
                        bool::matrix_extract_tuples(published.as_raw(), expected_nvals)
                    };
                    assert_eq!(info, ffi::GrB_Info::GrB_SUCCESS);
                    assert_eq!(rows.len(), expected_nvals);
                    assert_eq!(cols.len(), expected_nvals);
                    assert!(vals.iter().all(|&v| v), "every stored entry is `true`");

                    // 4. Transpose, published matrix as the *input* operand
                    // (`A`), output to a private, per-call matrix.
                    let t = Matrix::<bool>::new(&ctx, dims, dims).unwrap();
                    // SAFETY: `published.as_raw()` is used only as
                    // `GrB_transpose`'s read-only input; `t.as_raw()` is a
                    // freshly created matrix exclusively owned by this
                    // stack frame.
                    let info = unsafe {
                        ffi::GrB_transpose(
                            t.as_raw(),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            published.as_raw(),
                            std::ptr::null_mut(),
                        )
                    };
                    check(info).unwrap();
                    for &(r, c, expected) in &transpose_checks {
                        let got = t.extract_element(r, c).unwrap().unwrap_or(false);
                        assert_eq!(got, expected, "transpose({r},{c}) mismatch");
                    }

                    // 5. mxv: `w = A * u` over `LOR_LAND_SEMIRING_BOOL`,
                    // published matrix as `A`, everything else private.
                    let mut u = Vector::<bool>::new(&ctx, dims).unwrap();
                    for &idx in &mxv_u_idx {
                        u.set_element(idx, true).unwrap();
                    }
                    let w = Vector::<bool>::new(&ctx, dims).unwrap();
                    // SAFETY: `published.as_raw()` is read-only input `A`;
                    // `w`/`u` are private, exclusively owned by this call.
                    let info = unsafe {
                        ffi::GrB_mxv(
                            w.as_raw(),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            lor_land.0,
                            published.as_raw(),
                            u.as_raw(),
                            std::ptr::null_mut(),
                        )
                    };
                    check(info).unwrap();
                    for &(row, expected) in &mxv_checks {
                        let got = w.extract_element(row).unwrap().unwrap_or(false);
                        assert_eq!(got, expected, "mxv row {row}");
                    }

                    // 6. vxm: `w' = u' * A`, published matrix as `A`.
                    let w2 = Vector::<bool>::new(&ctx, dims).unwrap();
                    // SAFETY: see mxv above.
                    let info = unsafe {
                        ffi::GrB_vxm(
                            w2.as_raw(),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            lor_land.0,
                            u.as_raw(),
                            published.as_raw(),
                            std::ptr::null_mut(),
                        )
                    };
                    check(info).unwrap();
                    for &(col, expected) in &vxm_checks {
                        let got = w2.extract_element(col).unwrap().unwrap_or(false);
                        assert_eq!(got, expected, "vxm col {col}");
                    }

                    // 7. mxm: two-step reachability `C = A . A`, published
                    // matrix as *both* `A` and `B` -- the heaviest
                    // concurrent-read case, two operand reads of the same
                    // shared object in one call, from every thread at once.
                    let c_mat = Matrix::<bool>::new(&ctx, dims, dims).unwrap();
                    // SAFETY: `published.as_raw()` is read-only, used
                    // twice as input; `c_mat` is private output.
                    let info = unsafe {
                        ffi::GrB_mxm(
                            c_mat.as_raw(),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            lor_land.0,
                            published.as_raw(),
                            published.as_raw(),
                            std::ptr::null_mut(),
                        )
                    };
                    check(info).unwrap();
                    for &(row, col, expected) in &mxm_checks {
                        let got = c_mat.extract_element(row, col).unwrap().unwrap_or(false);
                        assert_eq!(got, expected, "mxm({row},{col}) mismatch");
                    }
                }
            }));
        }

        for h in handles {
            h.join().unwrap();
        }
    }

    /// `unsafe impl Sync for PublishedMatrix<T>`, sparse case: `A` is
    /// `small_bool_matrix`'s fixed 5x5 adjacency (`0->{1,4}`, `2->{0,3}`,
    /// `4->{4}`, rows 1/3 empty), published in `GxB_SPARSE` format (see
    /// `rows_accessor_matches_hand_built_matrix` above, which confirms this
    /// exact matrix stays non-hypersparse). Every expected value below is
    /// hand-computed from that fixed adjacency:
    /// - two-step reachability (`mxm`, boolean OR-AND): row0->{4} (via
    ///   1->nothing, 4->4), row2->{1,4} (via 0->{1,4}), row4->{4} (via
    ///   4->4); rows 1/3 stay empty.
    /// - `mxv`/`vxm` with `u` = indicator on `{1,4}`: `mxv` (`A*u`) is true
    ///   for rows 0 and 4 (both have an edge into `{1,4}`); `vxm` (`u'*A`)
    ///   is true for column 4 only (only row 4 is in `{1,4}` and has an
    ///   outgoing edge, to 4).
    /// - transpose: `(1,0)`, `(4,0)`, `(0,2)`, `(3,2)`, `(4,4)` present;
    ///   `(0,0)` absent.
    #[test]
    fn published_matrix_is_sync_concurrent_reads_are_correct_sparse() {
        let ctx = Context::new();
        let m = small_bool_matrix(&ctx);
        let published = publish(&ctx, m).unwrap();
        assert_eq!(published.arena().format(), ffi::GxB_SPARSE as i32);
        let published = Arc::new(published);

        stress_shared_published_matrix(
            published,
            8,
            50,
            vec![
                (0, 1, true),
                (0, 4, true),
                (2, 0, true),
                (2, 3, true),
                (4, 4, true),
                (0, 0, false),
                (1, 0, false),
                (3, 3, false),
            ],
            vec![
                (0, vec![1, 4]),
                (1, vec![]),
                (2, vec![0, 3]),
                (3, vec![]),
                (4, vec![4]),
            ],
            5,
            vec![1, 4],
            vec![(0, true), (4, true), (1, false), (2, false), (3, false)],
            vec![(4, true), (0, false), (1, false), (2, false), (3, false)],
            vec![(1, 0, true), (4, 0, true), (0, 2, true), (3, 2, true), (4, 4, true), (0, 0, false)],
            vec![
                (0, 0, false), (0, 1, false), (0, 2, false), (0, 3, false), (0, 4, true),
                (1, 0, false), (1, 1, false), (1, 2, false), (1, 3, false), (1, 4, false),
                (2, 0, false), (2, 1, true), (2, 2, false), (2, 3, false), (2, 4, true),
                (3, 0, false), (3, 1, false), (3, 2, false), (3, 3, false), (3, 4, false),
                (4, 0, false), (4, 1, false), (4, 2, false), (4, 3, false), (4, 4, true),
            ],
        );
    }

    /// `unsafe impl Sync for PublishedMatrix<T>`, hypersparse case: same
    /// ~2^40-scale dimensions as `huge_dimensions_produce_real_64_bit_indices`
    /// above (the threshold T-015-P's own harness used to force real
    /// hypersparse storage and 64-bit indexing), with two entries:
    /// `(5,7)` and `(huge-1,huge-1)` (a self-loop). Hand-computed expected
    /// values:
    /// - two-step reachability: row `5` reaches nothing in two steps (its
    ///   only neighbour, `7`, has no outgoing edges); `huge-1` reaches
    ///   itself again via its self-loop.
    /// - `mxv`/`vxm` share the same `u` = indicator on `{7}` (mirroring the
    ///   sparse test's shared-`u` pattern): `mxv` (`A*u`) is true only for
    ///   row `5` (the only row with an edge into column `7`); `vxm` (`u'*A`)
    ///   is false everywhere, since row `7` itself has no outgoing edges at
    ///   all -- a genuinely different result from `mxv`, not a copy-paste,
    ///   because `mxv`/`vxm` read the shared `u` in opposite roles
    ///   (columns-into vs. rows-out-of).
    /// - transpose: `(7,5)` and `(huge-1,huge-1)` present.
    #[test]
    fn published_matrix_is_sync_concurrent_reads_are_correct_hypersparse() {
        let ctx = Context::new();
        let huge = 1u64 << 40;
        let mut m = Matrix::<bool>::new(&ctx, huge, huge).unwrap();
        m.set_element(5, 7, true).unwrap();
        m.set_element(huge - 1, huge - 1, true).unwrap();
        m.wait().unwrap();

        let published = publish(&ctx, m).unwrap();
        assert_eq!(published.arena().format(), ffi::GxB_HYPERSPARSE as i32);
        let published = Arc::new(published);

        stress_shared_published_matrix(
            published,
            8,
            25,
            vec![
                (5, 7, true),
                (huge - 1, huge - 1, true),
                (0, 0, false),
                (5, 5, false),
                (7, 7, false),
            ],
            vec![(5, vec![7]), (huge - 1, vec![huge - 1])],
            2,
            vec![7],
            vec![(5, true), (0, false), (7, false), (huge - 1, false)],
            // Same shared `u` (index 7) as mxv above; `vxm` activates rows
            // in `u`, and row 7 has no outgoing edges at all, so every
            // column is false here (a legitimately different result from
            // `mxv` above, since `mxv`/`vxm` read `u` in opposite roles).
            vec![(7, false), (0, false), (5, false), (huge - 1, false)],
            vec![(7, 5, true), (huge - 1, huge - 1, true), (0, 0, false)],
            vec![
                (5, 7, false),
                (5, 5, false),
                (huge - 1, huge - 1, true),
                (huge - 1, 5, false),
            ],
        );
    }

    // ---- D-15'/D-16' Stage 1: Rust-built CSR -> arena -> read-only matrix ----

    /// The same 5x5 pattern as `small_bool_matrix`, but assembled *from Rust arrays* via
    /// `CsrArena::from_csr` + `PublishedMatrix::from_arena` -- no owned `GrB_Matrix`, no
    /// `setElement`, no `wait`/unload ever involved -- and read back through the real
    /// GraphBLAS `extractElement`/`vxm` paths plus the pure-Rust arena view.
    #[test]
    fn from_csr_then_from_arena_matches_set_element_built_matrix() {
        let ctx = Context::new();
        // rows: 0 -> {1,4}; 1 -> {}; 2 -> {0,3}; 3 -> {}; 4 -> {4}
        let ap = [0u64, 2, 2, 4, 4, 5];
        let ai = [1u64, 4, 0, 3, 4];
        let arena = CsrArena::<bool>::from_csr(5, 5, &ap, &ai, &[true], true).unwrap();
        assert!(arena.is_iso());
        assert_eq!(arena.nvals(), 5);
        let published = PublishedMatrix::from_arena(arena).unwrap();
        published.assert_invariants().unwrap();
        assert_eq!(published.arena().format(), ffi::GxB_SPARSE as i32);

        // Reference: the setElement-built matrix, published the classic way.
        let reference = publish(&ctx, small_bool_matrix(&ctx)).unwrap();
        for r in 0..5 {
            for c in 0..5 {
                assert_eq!(
                    published.extract_element(r, c).unwrap(),
                    reference.extract_element(r, c).unwrap(),
                    "({r},{c})"
                );
            }
            assert_eq!(published.arena().rows(r as usize), reference.arena().rows(r as usize));
        }

        // vxm over the Rust-built matrix behaves like over the reference one.
        let mut u = Vector::<bool>::new(&ctx, 5).unwrap();
        u.set_element(2, true).unwrap();
        u.wait().unwrap();
        let mut w = Vector::<bool>::new(&ctx, 5).unwrap();
        ops::vxm_published(&mut w, None, None, ops::Semiring::lor_land_bool(&ctx), &u, &published, None).unwrap();
        w.wait().unwrap();
        let (idx, _) = w.extract_tuples().unwrap();
        assert_eq!(idx, vec![0, 3]);
    }

    /// A completely empty level (nnz = 0) is a legal arena and a legal published matrix.
    #[test]
    fn from_csr_empty_matrix_is_valid() {
        let _ctx = Context::new();
        let ap = [0u64; 17];
        let arena = CsrArena::<bool>::from_csr(16, 16, &ap, &[], &[true], true).unwrap();
        let published = PublishedMatrix::from_arena(arena).unwrap();
        published.assert_invariants().unwrap();
        assert_eq!(published.extract_element(3, 3).unwrap(), None);
        assert_eq!(published.arena().rows(7), Vec::<u64>::new());
    }

    /// The arrays `from_csr` allocates come from GraphBLAS's own arena-0 malloc, so the
    /// ownership-transferring `unpublish` path (which hands them to GraphBLAS to free) must
    /// work on them exactly as on unloaded arrays. Run under a leak/UB-sensitive allocator
    /// this is the test that would catch a mismatched allocator.
    #[test]
    fn from_csr_arrays_survive_unpublish_ownership_transfer() {
        let _ctx = Context::new();
        let ap = [0u64, 2, 2, 4, 4, 5];
        let ai = [1u64, 4, 0, 3, 4];
        let arena = CsrArena::<bool>::from_csr(5, 5, &ap, &ai, &[true], true).unwrap();
        let published = PublishedMatrix::from_arena(arena).unwrap();
        let mut owned = published.unpublish().unwrap();
        owned.wait().unwrap();
        let (r, c, _) = owned.extract_tuples().unwrap();
        let mut got: Vec<(u64, u64)> = r.into_iter().zip(c).collect();
        got.sort();
        assert_eq!(got, vec![(0, 1), (0, 4), (2, 0), (2, 3), (4, 4)]);
        // `owned` is dropped here: GraphBLAS frees the arrays `from_csr` allocated.
    }

    #[test]
    fn from_csr_rejects_inconsistent_input() {
        let _ctx = Context::new();
        // ap length wrong
        assert!(CsrArena::<bool>::from_csr(4, 4, &[0, 1], &[0], &[true], true).is_err());
        // ap[n] != ai.len()
        assert!(CsrArena::<bool>::from_csr(2, 2, &[0, 1, 1], &[0, 1], &[true], true).is_err());
        // column out of range
        assert!(CsrArena::<bool>::from_csr(2, 2, &[0, 1, 1], &[5], &[true], true).is_err());
        // iso with wrong ax length
        assert!(CsrArena::<bool>::from_csr(2, 2, &[0, 1, 1], &[0], &[true, true], true).is_err());
        // non-iso with wrong ax length
        assert!(CsrArena::<bool>::from_csr(2, 2, &[0, 1, 1], &[0], &[], false).is_err());
        assert!(CsrArena::<bool>::from_csr(1, 3, &[0, 2], &[2, 1], &[true], true).is_err());
        assert!(CsrArena::<bool>::from_csr(1, 3, &[0, 2], &[1, 1], &[true], true).is_err());
        assert!(CsrArena::<bool>::from_csr(u64::MAX, 3, &[], &[], &[true], true).is_err());
    }
}
