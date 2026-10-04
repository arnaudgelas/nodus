# `unsafe` audit (T-087)

Original audit: branch `v0-engine` at `2499ffe`. Refreshed for the consolidated tree on 2026-10-04. Covers every workspace crate;
`vendor/GraphBLAS` (the vendored C) is out of scope — it is audited, if at all, by the
sanitizer gates in `V0-SCAFFOLD-STATUS.md` §32, not by this document.

The purpose of the document is **not** to list `unsafe` blocks. It is to say, for each one,
*what invariant makes it sound* and *what would break it* — so that a future change that
breaks one is recognisable as such.

---

## 1. Tally

Counts are over real code only (lines beginning with `//`, `///`, `//!` or ` * ` are
excluded), and exclude `crates/graphblas-sys/src/bindings_generated.rs`, which is bindgen
output and is counted separately.

| crate | `unsafe { }` blocks | `unsafe fn` | `unsafe impl` |
|---|---:|---:|---:|
| `graphblas-sys` (hand-written) | 1 | 0 | 0 |
| `graphblas` | 147 | 28 | 7 |
| `nodus-core` | 14 | 12 | 0 |
| `nodus-store` | 1 | 0 | 0 |
| `nodus-algo` | **1** | 0 | 0 |
| `nodus` (facade) | **0** — `#![forbid(unsafe_code)]` | 0 | 0 |
| `nodus-py` | 1 | 0 | 0 |
| `nodus-bench` | 5 | 4 | 1 |
| `nodus-oracle` (new, T-080) | **0** | 0 | 0 |
| **total, hand-written** | **170** | **44** | **8** |

Plus `crates/graphblas-sys/src/bindings_generated.rs`: **299** `unsafe extern "C"`
declarations and one `unsafe` block, all bindgen output. That file is a *committed mirror* of
what the build script generates into `OUT_DIR`; `crates/graphblas-sys/tests/bindings_up_to_date.rs`
asserts the two agree. The code actually compiled is the `OUT_DIR` copy.

Of the 168 blocks, **14 are outside `graphblas`/`graphblas-sys`**: 12 in `nodus-core`
(`relation.rs`'s `impl GraphBlasType for EdgeIdRaw`) + 5 in `nodus-core/src/check.rs` (T-082,
added by this lane) — the `nodus-core` row above is 14 because `relation.rs` contributes 9
blocks, not 12 — 1 in `nodus-store` (`fsync.rs`), 1 in `nodus-py`, 5 in `nodus-bench`.

### 1.1 A correction to `07-build-packaging.md` §4

That section says **"FFI and the read-only container boundary are the only `unsafe`
regions."** That is now incomplete in two ways, neither serious:

- `nodus-bench/src/meter.rs` has a third region: a `#[global_allocator]`
  (`unsafe impl GlobalAlloc for Counting`) and a `libc::getrusage` call. Neither is FFI into
  GraphBLAS nor the container boundary.
- `nodus-store/src/fsync.rs` is FFI, but into **libc**, not GraphBLAS — worth naming
  separately because its soundness argument is completely different (a file descriptor's
  validity, not a `GrB_*` handle's).

`docs/design/07-build-packaging.md` §4 is updated by this lane to say so.

---

## 2. The soundness classes

Auditing 168 blocks one at a time produces a document nobody reads. Almost all of them are
instances of a small number of *classes*, each with one invariant. What follows is the class,
the invariant, the falsifier, and then — in §3 — every site that is **not** a member of a
class, audited individually.

### C1 — "Forward to a `GrB_*`/`GxB_*` call with handles this wrapper owns" (≈ 130 sites)

`graphblas/src/lib.rs` (`Matrix`/`Vector`/`Scalar` methods), all of `graphblas/src/ops.rs`
(29 blocks), `graphblas/src/descriptor.rs`, `graphblas/src/context_thread.rs`,
`nodus-core/src/relation.rs`'s `EdgeIdRaw` impl.

- **Invariant.** The handle passed in is non-null and points at a live GraphBLAS object of
  the matching type, because the wrapper struct created it in its own constructor, never
  hands out an owning copy, and frees it exactly once in `Drop`. Every out-pointer is a
  `&mut` to a live stack local of the right C type. `GrB_init` has run, because the only way
  to obtain a `Context` runs it.
- **What would break it.** (a) Adding a method that returns the raw handle by value and lets
  a caller free it — the wrapper's `Drop` would then double-free; (b) `Clone` deriving on a
  wrapper (would duplicate the handle and double-free); (c) an out-pointer typed differently
  from the FFI signature's expectation (e.g. `i32` where the C writes `int64_t`) — a stack
  buffer overflow that no test would notice; (d) calling any of these without a `Context` in
  scope, which today is impossible by construction but is only enforced by a `_ctx: &Context`
  parameter that is otherwise unused.
- **Status.** Sound as written. `Matrix`/`Vector`/`Scalar` do not derive `Clone`, `as_raw`
  returns a borrowed handle, `from_raw` is `pub unsafe fn` with a documented `# Safety`
  section transferring ownership.

### C2 — "Read a built-in `GrB_*` constant" (≈ 20 sites)

`ops.rs`'s `op_const!` macro, `impl_graphblas_type!`'s `grb_type`/`dup_op`,
`descriptor.rs::as_raw`, `container.rs`'s `GrB_UINT64`/`T::grb_type()` reads.

- **Invariant.** These are `extern` statics with process lifetime, initialised by `GrB_init`.
  Reading one is a plain load of a pointer-sized global.
- **What would break it.** Reading one *before* `GrB_init`. Today every path goes through
  `Context`, which calls `ensure_init()`. A future free function that takes no `Context`
  would break this silently: the value read would be whatever the dylib's BSS held.

### C3 — "Rust owns this array; hand it to GraphBLAS read-only, or take it back" (D-33'')

`graphblas/src/container.rs`: `RawArray::load_readonly`, `reload_owned`, `reclaim`,
`IndexArray::unload`, `unload_typed_vector`, `PublishedMatrix::from_arena`, `unpublish`,
`publish`.

- **Invariant.** This is the load-bearing one, and it is a *pairing* invariant. Memory handed
  to `GxB_Vector_load` with `handling = GxB_IS_READONLY` stays owned by Rust and must be
  freed by Rust; memory handed over with `GrB_DEFAULT` becomes GraphBLAS's and must not be.
  Every array in a `CsrArena` was allocated by **GraphBLAS's own arena-0 `malloc`** and is
  therefore freed by handing it back through `GxB_Vector_load(GrB_DEFAULT)` +
  `GrB_Vector_free` (`RawArray::reclaim`), never by `Vec::from_raw_parts` — mixing allocators
  would be UB even where it happens to work.
- **What would break it.** (a) A `RawArray` freed twice — once by `reclaim` and once because
  a `GrB_Vector` was left holding it with `GrB_DEFAULT`; (b) `unpublish` returning while the
  arena is still reachable (it uses `ManuallyDrop` + `ptr::read` precisely to prevent that,
  see §3.3); (c) a component vector freed after `GxB_load_Matrix_from_Container` has adopted
  it; (d) any code path that mutates a published matrix — the read-only flag is what makes
  concurrent readers sound, and it is asserted, not assumed.
- **Status.** Sound, and this is the region with the most first-hand evidence behind it:
  T-015-P's C harness, the Rust `Sync` concurrency tests (§8's addendum), and
  `published_setelement_via_raw_ffi_is_refused_readonly`, which confirms the library returns
  `GxB_OUTPUT_IS_READONLY` rather than silently mutating.

### C4 — `unsafe impl Send` (6 sites)

`Matrix<T>`, `Vector<T>`, `Scalar<T>`, `Descriptor`, `GxbContext`, `PublishedMatrix<T>`.

- **Invariant.** Each wraps exactly one owning raw handle and has no `&self` method that
  mutates through it without `&mut self`. Moving the handle to another thread is fine as long
  as only one thread at a time owns it, which `Send` (without `Sync`) is exactly.
- **What would break it.** Adding interior mutability (a `Cell`, an atomic, a `Mutex` whose
  content is the handle) to any of these types, or a `&self` method that performs a mutating
  GraphBLAS call.
- **Note (updated, guard removal).** `Snapshot` used to carry a database-wide `RwLock`
  guard on the belief that GraphBLAS built **without OpenMP** is unsafe to call concurrently
  from two threads. That was never a GraphBLAS limitation: the T-034 crash was a double free
  in `container::publish` (fixed in `e70d5a2`) and the reader-vs-reader race was closed by §36.
  With both §29.5 gates green the guard was removed (branch `lane/guard-removal`); `Send`
  remains about *moving* handles, and `Sync` for `PublishedMatrix` rests on C5 / F1 below.

### C5 — `unsafe impl Sync for PublishedMatrix<T>` (1 site, the only `Sync`)

`container.rs:780`, with an 88-line safety comment (692–779).

- **Invariant.** A published matrix is read-only (asserted at publication), carries no pending
  work (`GxB_WILL_WAIT == 0`, asserted), has a pinned sparsity (asserted), and its arena
  accessors make no FFI call at all — they index Rust slices with no interior mutability.
- **What would break it.** (a) A method on `PublishedMatrix` that calls a *mutating* GraphBLAS
  function; (b) a GraphBLAS read path that writes into the matrix header. **(b) is not
  hypothetical**: §32.2 found exactly that. `GB_nvec_nonempty_update` (reached from `GrB_mxv`
  and `GrB_Matrix_dup`) lazily computes and **writes back** `A->nvec_nonempty` into the shared
  header. Those accesses are `#pragma omp atomic` — which expands to *nothing* when GraphBLAS
  is built without OpenMP. TSan reports a reader-vs-reader race on the OpenMP-OFF build.
- **Status — historical; resolved by §36 (see F1), kept for the reasoning.** Original text:
  **Status — the one genuinely open soundness question in the workspace.** The `Sync` impl's
  own justification (T-015-P: "no race observed") is weaker than the §32 evidence against it
  on the OpenMP-OFF configuration. On an OpenMP-**ON** build (which is what
  `GRAPHBLAS_OPENMP=on` now produces, and what this machine's default build used for every
  run in this document) the access is atomic and TSan is clean. **This audit's position: the
  `Sync` impl is sound on an OpenMP-ON build and is *not* sound on an OpenMP-OFF build**, and
  the safety comment at `container.rs:692` should say so. It currently does not — see §5,
  finding F1. Fixing it means editing `crates/graphblas`, which belongs to another lane.

### C6 — `unsafe impl GlobalAlloc` (1 site)

`nodus-bench/src/meter.rs:37`.

- **Invariant.** Every method forwards to `System` with the same `Layout` it received, and the
  counters are relaxed atomics that allocate nothing themselves.
- **What would break it.** Any allocation inside `alloc`/`dealloc` (re-entrancy → stack
  overflow), or a `Layout` altered between receiving it and forwarding it.

### C7 — libc FFI outside GraphBLAS (2 sites)

- `nodus-store/src/fsync.rs:39` — `libc::fcntl(file.as_raw_fd(), libc::F_FULLFSYNC)`.
  **Invariant:** the fd is borrowed from a `&File` that outlives the call, and `F_FULLFSYNC`
  takes no variadic pointer argument, so there is no memory hazard beyond the call itself.
  **What would break it:** passing an fd obtained from `into_raw_fd()` (the `File` would have
  been closed), or adding a third `fcntl` argument of the wrong type — `fcntl` is variadic, so
  the compiler would not catch it. **Status:** sound; the non-zero return falls back to
  `sync_all`, which is the right conservative behaviour and is documented.
- `nodus-bench/src/meter.rs:110` — `mem::zeroed::<libc::rusage>()` + `getrusage`.
  **Invariant:** `rusage` is a POD C struct for which all-zero is a valid bit pattern, and
  `getrusage` fills it. **What would break it:** nothing plausible; `MaybeUninit` would be
  marginally more correct style but `mem::zeroed` on a POD struct with no niche is not UB.

### C8 — `nodus-py`'s zero-copy NumPy view (1 site)

`nodus-py/src/lib.rs:1202` — `PyArray1::borrow_from_array(&view, owner.clone().into_any())`.

- **Invariant.** The NumPy array borrows the `CsrView`'s buffer, and the `owner` object keeps
  the Rust side alive for at least as long as the NumPy array.
- **What would break it.** Passing an `owner` that is not actually the object holding the
  buffer, or a `CsrView` derived from a temporary. This is the one place where a Python-level
  mistake becomes a dangling pointer rather than an exception; it is out of this lane's edit
  scope and is flagged rather than changed.

---

## 3. Sites that are **not** class members — audited individually

### 3.1 `container.rs:524` — `transmute::<usize, MallocFn>`

```rust
std::mem::transmute::<usize, unsafe extern "C" fn(usize) -> *mut c_void>(*addr)
```

- **What it does.** `GrB_Global_get_VOID(GrB_GLOBAL, .., GxB_ARENA_MALLOC)` writes a function
  pointer into a `usize`-shaped out-parameter; this converts it back to a callable.
- **Invariant.** The value came from GraphBLAS's own `GxB_ARENA_MALLOC` getter, so it is the
  library's `malloc`, with exactly that signature; it is process-lifetime; and it is cached in
  a `OnceLock` so the getter runs once.
- **What would break it.** GraphBLAS changing the option's payload type (it would still
  compile — `transmute` between `usize` and a fn-pointer is size-compatible — and would then
  call an arbitrary address). The getter now rejects a null out-parameter before the
  transmute, covering the "option unsupported, out-param untouched" case. **Finding F2 resolved.**

### 3.2 Former `transmute::<i32, GrB_Info>` — removed

The global hyper-hash option setter previously round-tripped its status through an
`AtomicI32`, then transmuted the integer back into `GrB_Info`. A typed
`OnceLock<GrB_Info>` now stores the original FFI status directly. It preserves the
once-per-process initialization and cached success/error result without unsafe conversion.
**Finding F3 resolved.**

### 3.3 `container.rs:1024` — `ptr::read(&this.arena)` out of a `ManuallyDrop`

- **Invariant.** `unpublish(self)` takes `self` by value and immediately wraps it in
  `ManuallyDrop`, so `PublishedMatrix::drop` (which would free the matrix *and* reclaim the
  arena) never runs; the `ptr::read` then moves the arena out exactly once, and the function
  owns it from then on.
- **What would break it.** An early `return`/`?` between the `ManuallyDrop` and the
  `ptr::read` — the matrix handle would leak. An early `?` *after* the read is fine (the arena
  is a live local). Worth a comment at the point of the `ManuallyDrop` saying "no `?` until
  after the read"; that comment is now present. **Finding F4 resolved.**

### 3.4 `container.rs:69` — `slice::from_raw_parts(self.ptr as *const E, self.n)`

- **Invariant.** `ptr`/`n` were set together at load time from one GraphBLAS allocation of
  `n` elements of `E`, are never mutated afterwards, and the returned slice borrows `&self`.
- **What would break it.** A `RawArray` whose `n` is updated without its `ptr` (or vice
  versa), or an `E` whose size does not match the `memsize` the array was loaded with. The
  latter is the real hazard: `IndexArray` exists precisely because GraphBLAS may hand back a
  32-bit *or* a 64-bit index array, and reading a `u32` array as `&[u64]` would read off the
  end. `IndexArray::unload` checks the vector's actual `GrB_Type` before choosing the arm,
  which is what makes this sound.

### 3.5 `container.rs:543/551` — GraphBLAS-`malloc` + `copy_nonoverlapping`

- **Invariant.** `ptr` is a fresh allocation of exactly `n * size_of::<E>()` bytes from the
  same allocator that will later free it; source and destination do not overlap (the source
  is a Rust slice, the destination a fresh allocation).
- **What would break it.** A null return from the malloc not being checked before the copy.
  It *is* checked. Good.

### 3.6 `nodus-core/src/relation.rs:701` — `EdgeIdRaw::dup_op` returns `null_mut()`

This is the one site in the workspace whose soundness rests on **"this is never called"**
rather than on a property of the data.

```rust
unsafe fn dup_op() -> ffi::GrB_BinaryOp { std::ptr::null_mut() }
```

- **Why it is there.** `GrB_SECOND_UINT64` is not in `graphblas-sys`'s bindgen allow-list, and
  widening that list was out of T-021's scope, so there was no valid `GrB_BinaryOp` to return.
- **Invariant.** `Matrix::<EdgeIdRaw>::build` (the only caller of `dup_op`) is never invoked:
  `IdentifiedRelation` rebuilds by `set_element` in a loop, and the sibling `matrix_build` /
  `vector_build` are `unreachable!()`.
- **What would break it.** *Any* future call to `Matrix::<EdgeIdRaw>::build` — including one
  added in a different crate, since `EdgeIdRaw` and the `GraphBlasType` trait are both public.
  It would pass a null `GrB_BinaryOp` into `GrB_Matrix_build_UINT64`; GraphBLAS would most
  likely return `GrB_NULL_POINTER`, but that is a guess about library behaviour, not a
  guarantee.
- **Recommendation.** Make `dup_op` `unreachable!()` like its two siblings. That converts a
  silent null-pointer hand-off into a loud panic and costs nothing, since the function is by
  construction never called. This change is now implemented: `dup_op` uses
  `unreachable!()` and cannot pass a null operator to FFI. **Finding F5 resolved.**

### 3.7 `nodus-core/src/check.rs` — 5 blocks, added by this lane (T-082)

All five are get-only scalar attribute queries and one scalar allocation:
`GrB_Matrix_get_INT32(raw, &mut out, field)` ×1 (in a loop over three fields),
`GrB_Scalar_new`, `GrB_Global_get_Scalar`, `GrB_Scalar_extractElement_INT64`,
`GrB_Scalar_free`.

- **Invariant.** `raw` is borrowed from a `&PublishedMatrix` that outlives the call, so it
  cannot be freed underneath; every out-pointer is a live stack local of the exact C type
  (`int32_t`, `int64_t`); the fields queried are get-only, so the call performs no mutation
  and the matrix stays read-only and shareable; `GrB_GLOBAL` and `GrB_INT64` are
  process-lifetime built-ins; the `GrB_Scalar` is created, used and freed inside one function
  with no early `?` between creation and free.
- **What would break it.** Querying a *settable* field through the same call shape (the
  checker must never mutate what it inspects), or an out-pointer of the wrong width. Both are
  local and reviewable.
- **Why the checker re-implements what `PublishedMatrix::assert_invariants` already does.**
  `assert_invariants` uses `assert_eq!`; a checker must report, not abort. That is the whole
  reason these five blocks exist rather than a call into `graphblas`.

### 3.8 `graphblas-sys/src/bindings_generated.rs:1975` — bindgen's `Default` impl

`MaybeUninit::<Self>::uninit()` + `ptr::write_bytes(.., 0, 1)` + `assume_init()` for
`GxB_Container_struct`. Sound (an all-zero `GxB_Container` is a valid C struct with no niche);
it is generated code and carries no `// SAFETY:` comment, which is where 2 of the 5 clippy
warnings come from.

---

## 4. Missing or inadequate `// SAFETY:` comments

`cargo clippy --workspace --all-targets` reports exactly **6 instances of
`undocumented_unsafe_blocks`, across 3 distinct source sites** (the `graphblas/src/lib.rs`
site warns four times — once per target that instantiates the macro). **All three sites are
in `crates/graphblas` / `crates/graphblas-sys`, which belong to another lane**, so they are
listed here for that owner rather than edited:

| # | site | why it warns | what to do |
|---|---|---|---|
| 1 | `graphblas-sys` generated bindings, `bindings_generated.rs:1975` (compiled copy: `$OUT_DIR/bindings.rs:1975`) — `impl Default for GxB_Container_struct` | bindgen emits no comment | add `--raw-line` to the bindgen invocation, or `#[allow(clippy::undocumented_unsafe_blocks)]` on the generated module |
| 2–5 | `graphblas/src/lib.rs:301` — `unsafe { paste_vec_extractelement!($suffix)(&mut out, vector, idx) }` inside `macro_rules! impl_graphblas_type` | a `// SAFETY:` comment **does** exist at lines 298–299, but it sits above the `let info =` line and clippy's span lookup inside a macro body does not attribute it | move the comment to sit immediately above the `unsafe` token, matching the other arms of the same macro |
| 6 | `graphblas/tests/matrix_ffi_roundtrip.rs:27` — `unsafe { ffi::GrB_Matrix_nvals(&mut raw_nvals, m.as_raw()) }` | genuinely has no `// SAFETY:` comment (only an explanatory one at 23–25) | add one |

**Note for whoever fixes these: doing so changes the documented 10-warning clippy baseline.**
The baseline is exactly **10**: 4× `&PathBuf`-instead-of-`&Path` (`graphblas-sys/build.rs`) +
6× `undocumented_unsafe_blocks`, all in `graphblas`/`graphblas-sys`. Fixing the
`graphblas/src/lib.rs:301` comment placement takes it to 6; also fixing the
`matrix_ffi_roundtrip` test takes it to 5; also silencing bindgen's takes it to 4. Every
"clippy identical to baseline" claim in `V0-SCAFFOLD-STATUS.md` would need re-stating.
(Verified by this lane: the workspace is back at exactly 10 after all of this lane's code.)

Beyond clippy, this audit found **no `unsafe` block without a `// SAFETY:` comment** anywhere
in `nodus-core`, `nodus-store`, `nodus-py` or `nodus-bench`, and no `unsafe fn` without either
a `/// # Safety` section or a trait-level contract (`GraphBlasType`, `GlobalAlloc`). One
comment is **wrong rather than missing** — `container.rs:692`'s `Sync` justification, see
finding F1.

---

## 5. Findings

| id | site | severity | finding |
|---|---|---|---|
| **F1** | `graphblas/src/container.rs:692–780` | **was the one real soundness issue — RESOLVED at integration (2026-09-27)** | The `unsafe impl Sync for PublishedMatrix<T>` safety comment argued from T-015-P's "no race observed", while §32.2 had found a real TSan-reported reader-vs-reader race (`GB_nvec_nonempty_update` writing the shared matrix header, non-atomic on an OpenMP-OFF build) reachable from `GrB_mxv` and `GrB_Matrix_dup` on a published matrix. This audit offered two remedies: document the impl as conditional on an OpenMP-enabled build, or materialise the field at publication. **§36 (the `graphblas` lane, landed immediately before this one) took the second**: `from_arena` now supplies `nvec_nonempty` through the container's `nrows_nonempty`, so the lazy update finds a non-negative value and never stores, and TSan is clean on both builds with a matched pre-fix control still reporting the race. The `Sync` impl is therefore sound on OpenMP-OFF as well — the conditional wording is *not* needed — and its safety comment should cite §36 rather than "no race observed". |
| **F2 (resolved)** | `container.rs` | low | The getter rejects null before transmuting the `GxB_ARENA_MALLOC` out-parameter. |
| **F3 (resolved)** | `container.rs` | cosmetic | Typed `OnceLock<GrB_Info>` caches the FFI status without transmute. |
| **F4 (resolved)** | `container.rs` | low | `unpublish` explicitly documents that its `ManuallyDrop` → `ptr::read` window must contain no early return. |
| **F5 (resolved)** | `nodus-core/src/relation.rs` | low | `EdgeIdRaw::dup_op` now fails with `unreachable!()` before an invalid operator can reach FFI. |
| **F6** | `07-build-packaging.md` §4 | doc | "FFI and the read-only container boundary are the only `unsafe` regions" omits `nodus-bench`'s global allocator and `nodus-store`'s libc `fcntl`. Corrected by this lane. |

`nodus-algo::expand_rows::extract_rows_raw` contains one unsafe block (9 expressions in the
geiger baseline). It passes a shared, published matrix only as an input to `GrB_Matrix_extract`,
with an exclusively owned output and a row slice that outlives the call. This is the same
input-only FFI contract as `mxv_published`/`vxm_published`; publication materialises the
shared header fields before any readers receive it. Changing output ownership or allowing
pending work on the published input would invalidate this argument. `nodus` and `nodus-oracle`
remain free of unsafe code; the facade enforces that with `#![forbid(unsafe_code)]`.

---

## 6. Miri

**What Miri can and cannot cover here, and why.** Miri interprets Rust MIR. It cannot execute
a foreign function: there is no libGraphBLAS to call, and `-Zmiri-disable-isolation` does not
change that. So **every one of the 168 `unsafe` blocks in `graphblas`/`graphblas-sys`, the 9
in `nodus-core/src/relation.rs`, the 5 in `nodus-core/src/check.rs`, and the 1 in
`nodus-py` is outside Miri's reach by construction** —
they *are* the FFI. Miri is therefore not a tool that can validate this workspace's `unsafe`;
it is a tool that can validate the pure-Rust code those blocks hand data to and from.

That is still worth doing, because the pure-Rust half is where the index arithmetic lives: the
CSR merge-join (`level.rs`), the bit-packed identity (`id.rs`), the chunked column store
(`columns.rs`), the CRC32C and record framing (`nodus-store`). A provenance or
out-of-bounds bug there would be a real bug, and none of those modules calls GraphBLAS.

**Runs.** See §8 for the exact commands and results.

**What is *not* covered by these runs, stated plainly:**

- every FFI call and therefore every soundness class in §2 except the pure-Rust parts of C3;
- `PublishedMatrix`'s `Sync` (needs a real library and real threads — that is TSan's job,
  §32, not Miri's);
- `nodus-store/src/fsync.rs`'s *real* `F_FULLFSYNC` syscall — though the block itself does run
  under Miri's `fcntl` shim, see §8.2;
- `nodus-py` (needs a Python interpreter);
- `nodus-algo`, `nodus`, `nodus-oracle`, and every `nodus-core` test that touches a relation —
  all of them reach GraphBLAS transitively.

---

## 7. `cargo geiger`

See §8 for the result. `cargo geiger` counts `unsafe` *expressions/items* per crate in the
dependency graph, including transitive dependencies — a different and coarser measurement
than §1's, and it makes no soundness claim. Its value here is the **dependency** half: it
shows how much `unsafe` this workspace inherits from crates nobody in this project wrote.

---

## 8. Commands actually run, and their output

Filled in from this lane's runs; see `docs/V0-SCAFFOLD-STATUS.md` §38 for the same numbers in
context.

### 8.1 The §1 tally

```sh
# real code only: drop lines that begin with a doc/line comment, and the bindgen mirror
for c in graphblas-sys graphblas nodus-core nodus-store nodus-algo nodus \
         nodus-py nodus-bench nodus-oracle; do
  files=$(find "crates/$c" -name '*.rs' ! -name 'bindings_generated.rs')
  b=$(echo "$files" | xargs grep -h "unsafe {"            | grep -vE '^[[:space:]]*(///|//!|//|\*)' | wc -l)
  f=$(echo "$files" | xargs grep -hE "unsafe fn "         | grep -vE '^[[:space:]]*(///|//!|//|\*)' | wc -l)
  i=$(echo "$files" | xargs grep -hE "^[[:space:]]*unsafe impl" | wc -l)
  printf '%-16s %4s %4s %4s\n' "$c" "$b" "$f" "$i"
done
grep -c 'unsafe extern' crates/graphblas-sys/src/bindings_generated.rs   # 299
```

### 8.2 Miri

This machine's default `cargo` is Homebrew's (1.98.1), so `cargo +nightly` does not work; the
nightly toolchain's own `cargo-miri` is invoked directly with the nightly `bin` on `PATH`.

```
$ PATH=~/.rustup/toolchains/nightly-aarch64-apple-darwin/bin:$PATH \
  MIRIFLAGS=-Zmiri-disable-isolation \
  cargo-miri miri test -p nodus-core --lib -- \
    --skip property_random_allocate_free_sequence_preserves_resolve_invariant \
    'id::' 'columns::' \
    'level::tests::from_sorted' 'level::tests::merge_' \
    'level::tests::every_commit' 'level::tests::size_tiered' 'level::tests::exact_band' \
    'check::tests::a_live' 'check::tests::an_odd' 'check::tests::a_slot' \
    'check::tests::a_retired' 'check::tests::a_duplicated' \
    'check::tests::a_real_allocator' 'check::tests::the_report'

test result: ok. 47 passed; 0 failed; 0 ignored; 0 measured; 81 filtered out; finished in 136.00s

$ ... cargo-miri miri test -p nodus-store --lib -- 'crc32c::' 'record::' 'segment::' 'log::' 'fsync::'

test result: ok. 21 passed; 0 failed; 0 ignored; 0 measured; 20 filtered out; finished in 16.19s
```

**68 tests under Miri, 0 failures, 0 Undefined Behaviour reports, 0 memory leaks reported.**
*Update (lane `final`, `ci/miri.sh`, same filters): 70 tests (`nodus-core` 48, `nodus-store` 22), 0 failures, 0 UB. The new
`Column::iter_present` equivalence test and the slice-by-8 CRC tests are covered; `nodus-core` now takes ~900 s, almost all of it
that one test. No unsafe site was added or removed by the guard removal, durability, API or one-hop lanes.*
What that covers: the bit-packed identity and slot allocator (`id.rs`), the chunked/interned
property column store including the widening and far-apart-chunk paths (`columns.rs`), the
pure-Rust CSR merge-join and `CompactionPolicy::next_merge` (`level.rs`), this lane's
allocator-parity checks (`check.rs`), and all of `nodus-store`'s CRC32C, record framing,
segment scanning and log replay including real file I/O.

Two things worth recording about the run:

- **Miri stops at the first foreign call, as expected.** Including
  `level::tests::valued_merge_carries_the_newest_value_for_each_winning_pair` in the filter
  produced `error: unsupported operation: can't call foreign function 'GrB_init' on OS
  'macos'`, because that test goes through `Level::from_csr` → the container load. That is the
  concrete demonstration of §6's claim rather than an assertion of it, and it is why the filter
  list is explicit rather than "the whole crate".
- **`fsync.rs` *did* run under Miri**, correcting §6's first draft: Miri shims `fcntl` on
  macOS, so `durable_flush`'s raw-fd handling and its fallback path are exercised. The real
  `F_FULLFSYNC` syscall is not — Miri's shim is not the kernel — so this validates the Rust
  side of the call (fd validity, return handling) and says nothing about durability.
- `id::tests::property_random_allocate_free_sequence_preserves_resolve_invariant` is
  **excluded and was not run to completion**: 20 000 operations each followed by a full
  ground-truth model scan is O(n²) work, and under Miri it had not finished after ~35 minutes.
  Every other test in that module ran. Stated rather than quietly dropped.

### 8.3 `cargo geiger`

**Current baseline (2026-10-04):** `ci/geiger-baseline.json` records 9 unsafe expressions in
`nodus-algo` and 0 in `nodus` (which forbids unsafe). `ci/geiger.sh` enforces that baseline.
The terminal transcript below is the original run, not a current count; no fresh geiger run
was performed for this refresh. Source-block counts in §1 were recounted with the documented
comment-filtered method.

`cargo geiger` 0.13.0 installs cleanly (`cargo install cargo-geiger`) and runs. Two
operational notes: it **requires a real package**, not the virtual workspace manifest
(`cargo geiger --all-features` at the root fails with "is a virtual manifest"), so it is run
from `crates/nodus`; and it **runs `cargo clean` on the workspace's own packages first**
(`Removed 38392 files, 2.8GiB total` on this run), so expect a full rebuild afterwards.

```
$ cd crates/nodus && cargo geiger

Functions  Expressions  Impls  Traits  Methods  Dependency

0/0        0/0          0/0    0/0     0/0      :) nodus 0.0.0
0/0        0/0          0/0    0/0     0/0      ?  ├── nodus-algo 0.0.0
1/1        713/713      7/7    0/0     3/3      !  │   ├── graphblas 0.0.0
0/0        0/14         0/0    0/0     0/0      ?  │   │   └── graphblas-sys 0.0.0
0/0        66/66        0/0    0/0     12/12    !  │   └── nodus-core 0.0.0
1/1        713/713      7/7    0/0     3/3      !  │       ├── graphblas 0.0.0
0/0        0/14         0/0    0/0     0/0      ?  │       └── graphblas-sys 0.0.0
0/0        66/66        0/0    0/0     12/12    !  ├── nodus-core 0.0.0
0/0        2/2          0/0    0/0     0/0      !  ├── nodus-store 0.0.0
1/1        713/713      7/7    0/0     3/3      !  │   ├── graphblas 0.0.0
0/0        66/66        0/0    0/0     12/12    !  │   ├── nodus-core 0.0.0
1/93       11/738       2/10   0/0     5/101    !  │   └── libc 0.2.189
0/0        75/80        0/0    0/0     0/1      !  └── serde_json 1.0.151
0/0        0/85         0/0    0/0     0/0      ?      ├── indexmap 2.14.2
0/0        0/0          0/0    0/0     0/0      ?      │   ├── equivalent 1.0.2
0/1        0/1612       0/23   0/1     0/99     ?      │   ├── hashbrown 0.17.1
0/0        0/0          0/0    0/0     0/0      ?      │   │   ├── equivalent 1.0.2
0/0        5/5          0/0    0/0     0/0      !      │   │   └── serde_core 1.0.229
0/0        5/5          0/0    0/0     0/0      !      │   └── serde_core 1.0.229
1/1        145/145      0/0    0/0     0/0      !      ├── itoa 1.0.18
34/48      1712/2440    2/2    0/0     83/148   !      ├── memchr 2.8.3
2/2        18/18        1/1    0/0     0/0      !      │   └── log 0.4.34
0/0        5/5          0/0    0/0     0/0      !      │       └── serde_core 1.0.229
0/0        5/5          0/0    0/0     0/0      !      ├── serde_core 1.0.229
3/3        612/620      0/0    0/0     6/6      !      └── zmij 1.0.23

42/149     3359/6538    12/43  0/1     109/370
```

Reading it: the **facade itself is `:)`** — zero `unsafe`, with `#![forbid(unsafe_code)]`
declared, which is the number that matters for an embedder. `nodus-algo` is `0/0`. Everything
`nodus` reaches that does use `unsafe` is either this workspace's own FFI layer
(`graphblas` 713 expressions, `nodus-core` 66, `nodus-store` 2) or a well-known dependency,
and the largest *external* contributors are `memchr` (1712 of 2440 expressions reachable),
`libc` (11 of 738) and `zmij` (612 of 620) — all three pulled in only by `serde_json`, which
is there for HIF import/export (T-091).

Note the two metrics disagree and both are right about different things: geiger counts
`unsafe` **expressions** reachable through the build (3359 used of 6538 found across the whole
graph, dependencies included), §1 counts hand-written `unsafe` **blocks/items** in this
workspace's own crates (168/44/8). Neither is a soundness claim.
