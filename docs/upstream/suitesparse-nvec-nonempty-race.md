# Data race on `A->nvec_nonempty` when a serial-built GraphBLAS is used from several threads

**Status: DRAFT — not submitted anywhere.** This is an internal write-up for the owner to
review and, if they agree, file upstream. It has not been sent to the SuiteSparse:GraphBLAS
maintainers, posted to an issue tracker, or shared outside this repository.

---

## Summary

`GrB_Matrix` caches `A->nvec_nonempty` lazily, and the code that fills the cache runs on the
**read** path. Two threads performing concurrent, otherwise read-only operations on one shared
matrix (`GrB_mxv`, `GrB_mxm`, `GrB_Matrix_dup`) can therefore both compute the field and both
store it. Those accesses are wrapped in `GB_ATOMIC_READ` / `GB_ATOMIC_WRITE`, which expand to
`#pragma omp atomic read` / `write` — and to **nothing at all** when GraphBLAS is built without
OpenMP. In a serial build the accesses are plain 8-byte loads and stores, and the race is real.

ThreadSanitizer reports it against a library built from the released source with the vendored
CMake, with no user code writing to the matrix at all.

The values the two threads write are always equal, so on the hardware we tested this is benign
in practice. It is still a data race by the C11/C++11 memory model (undefined behaviour), and
it makes a serial-built GraphBLAS unusable under TSan for any application that shares a matrix
across threads — which the library's own documentation otherwise permits.

## Version and build

- SuiteSparse:GraphBLAS **10.5.1** (git tag `v10.5.1`), unmodified.
- macOS 26.5 (Darwin 25.5.0), arm64 (Apple silicon), Apple clang 21.
- CMake 4.4.3. Configure flags:

  ```
  -DGRAPHBLAS_USE_OPENMP=OFF     # this is the flag that matters
  -DGRAPHBLAS_USE_JIT=OFF
  -DGRAPHBLAS_COMPACT=OFF
  -DBUILD_SHARED_LIBS=ON
  -DSUITESPARSE_USE_CUDA=OFF
  -DSUITESPARSE_USE_FORTRAN=OFF
  -DCMAKE_C_FLAGS="-fsanitize=thread -fno-omit-frame-pointer -g"
  ```

  The same source built with `-DGRAPHBLAS_USE_OPENMP=ON` is **clean** under the identical test
  — that ON/OFF asymmetry is the whole of the report.

## The code

`Source/hyper/GB_hyper.h`:

```c
static inline int64_t GB_nvec_nonempty_get (GrB_Matrix A)
{
    int64_t nvec_nonempty = 0 ;
    if (A != NULL)
    {
        GB_ATOMIC_READ
        nvec_nonempty = A->nvec_nonempty ;      // line 54
    }
    return (nvec_nonempty) ;
}

static inline void GB_nvec_nonempty_set (GrB_Matrix A, int64_t nvec_nonempty)
{
    if (A != NULL)
    {
        GB_ATOMIC_WRITE
        A->nvec_nonempty = nvec_nonempty ;      // line 41
    }
}

static inline int64_t GB_nvec_nonempty_update (GrB_Matrix A)
{
    int64_t nvec_nonempty = 0 ;
    if (A != NULL)
    {
        nvec_nonempty = GB_nvec_nonempty_get (A) ;
        if (nvec_nonempty < 0)
        {
            nvec_nonempty = GB_nvec_nonempty (A) ;
            GB_nvec_nonempty_set (A, nvec_nonempty) ;   // the racing store
        }
    }
    return (nvec_nonempty) ;
}
```

`GB_ATOMIC_READ` / `GB_ATOMIC_WRITE` are defined in `Source/omp/include/GB_omp_kernels.h`-style
headers as `#pragma omp atomic read` / `write` under `_OPENMP`, and as nothing otherwise.

`GB_nvec_nonempty_update` is called from **read-only entry points**, among them:

| caller | reached from |
|---|---|
| `Source/mxm/GB_AxB_dot2_control.c:44,45` | `GrB_mxv`, `GrB_vxm`, `GrB_mxm` |
| `Source/mxm/GB_AxB_dot2.c:328,336` | the same |
| `Source/mxm/GB_AxB_saxpy_sparsity.c:39` | the same |
| `Source/dup/GB_dup_worker.c:84` | `GrB_Matrix_dup` |
| `Source/convert/GB_conform.c:139`, `GB_conform_hyper.c:44` | conform paths |

None of these is documented as a mutating operation on its input.

## The two racing stacks (verbatim TSan output, frames abridged where marked)

Both threads are readers. Neither holds a write lock; neither calls a mutating GraphBLAS
method. In our harness they are two of eight reader threads sharing one `GrB_Matrix` through
a reference-counted handle.

```
WARNING: ThreadSanitizer: data race (pid=64827)
  Read of size 8 at 0x00010f003208 by thread T5:
    #0 GB_nvec_nonempty_update GB_hyper.h:54      (libgraphblas.10.5.1.dylib)
    #1 GB_AxB_dot2_control    GB_AxB_dot2_control.c:44
    #2 GB_AxB_meta_adotb_control GB_AxB_meta_adotb_control.c:83
    #3 GB_AxB_meta            GB_AxB_meta.c:389
    #4 GB_mxm                 GB_mxm.c:147
    #5 GrB_mxv                GrB_mxv.c:58
    ...                                        [application reader frames]

  Previous write of size 8 at 0x00010f003208 by thread T6:
    #0 GB_nvec_nonempty_set    GB_hyper.h:41     (libgraphblas.10.5.1.dylib)
    #1 GB_nvec_nonempty_update GB_hyper.h:59
    #2 GB_AxB_dot2_control     GB_AxB_dot2_control.c:44
    ...                                        [the same stack, the other reader thread]

SUMMARY: ThreadSanitizer: data race GB_hyper.h:54 in GB_nvec_nonempty_update
```

A second shape of the same race pairs a `GrB_Matrix_dup` of the shared matrix against another
thread's `GrB_mxv`:

```
  Previous write of size 8 by thread T2:
    #0 GB_nvec_nonempty_set    GB_hyper.h:41
    #1 GB_nvec_nonempty_update GB_hyper.h:59
    #2 GB_dup_worker           GB_dup_worker.c:84
    #3 GB_dup                  GB_dup.c:57
    #4 GrB_Matrix_dup          GrB_Matrix_dup.c:...
```

## Minimal reproducer (C)

```c
// cc -g -fsanitize=thread -I<GraphBLAS>/Include repro.c -L<libdir> -lgraphblas -o repro
// Build libgraphblas with -DGRAPHBLAS_USE_OPENMP=OFF and -fsanitize=thread.
#include <pthread.h>
#include <stdio.h>
#include "GraphBLAS.h"

#define N 2000
#define NTHREADS 8
static GrB_Matrix A ;

static void *reader (void *arg)
{
    (void) arg ;
    GrB_Vector u, w ;
    GrB_Vector_new (&u, GrB_BOOL, N) ;
    GrB_Vector_new (&w, GrB_BOOL, N) ;
    GrB_Vector_setElement_BOOL (u, true, 0) ;
    GrB_Vector_wait (u, GrB_MATERIALIZE) ;
    // A read-only operation on a shared matrix -- and the one that fills the cache.
    GrB_mxv (w, NULL, NULL, GxB_LOR_LAND_BOOL, A, u, NULL) ;
    GrB_Vector_free (&u) ;
    GrB_Vector_free (&w) ;
    return NULL ;
}

int main (void)
{
    GrB_init (GrB_NONBLOCKING) ;

    GrB_Matrix_new (&A, GrB_BOOL, N, N) ;
    for (int64_t i = 0 ; i < N ; i += 3)        // leave 2/3 of the rows empty
    {
        GrB_Matrix_setElement_BOOL (A, true, i, (i * 13) % N) ;
    }
    GrB_Matrix_wait (A, GrB_MATERIALIZE) ;
    // NOTE: wait() does NOT materialise nvec_nonempty here -- GB_will_wait() does not
    // consider an uncomputed nvec_nonempty to be pending work, so GrB_Matrix_wait
    // returns before GB_wait's GB_nvec_nonempty_update is ever reached. A is handed to
    // the threads with A->nvec_nonempty still == -1.

    pthread_t t [NTHREADS] ;
    for (int k = 0 ; k < NTHREADS ; k++) pthread_create (&t [k], NULL, reader, NULL) ;
    for (int k = 0 ; k < NTHREADS ; k++) pthread_join (t [k], NULL) ;

    GrB_Matrix_free (&A) ;
    GrB_finalize ( ) ;
    printf ("done\n") ;
    return 0 ;
}
```

Expected: TSan reports a data race at `GB_hyper.h:54` / `GB_hyper.h:41` on the OpenMP-OFF
build, and reports nothing on an otherwise identical OpenMP-ON build. Raising `NTHREADS` and
looping the reader makes it near-deterministic; our own harness (8 reader threads, 5000
rounds, ~200 nnz) reproduced it on every run.

## Impact

- Any application that builds GraphBLAS without OpenMP — for embedding, for reproducibility,
  or because the platform has no OpenMP runtime — and then shares one matrix across its own
  threads has a data race it cannot see, avoid, or fix from the outside.
- A reader/writer lock does not help: **both** racing threads are readers, so a shared lock
  admits them together. Only an exclusive lock around every read would, which defeats the
  purpose of a thread-safe read path.
- It is silent in production (the two stores write the same value) but it is UB, and it makes
  the library unusable under TSan, which is how downstream projects find their *own* races.
- The library's user guide states that concurrent reads of a completed matrix are safe. On a
  serial build, for `mxv`/`mxm`/`dup`, that does not hold as written.

## Suggested fixes (in the order we would prefer them)

1. **Make `GB_ATOMIC_READ` / `GB_ATOMIC_WRITE` real in a serial build.** They exist precisely
   to mark accesses that can be concurrent; expanding them to nothing when `_OPENMP` is absent
   assumes the *application* is also single-threaded, which does not follow from the library
   being built serial. C11 `_Atomic` / `atomic_load_explicit(..., memory_order_relaxed)` on
   `int64_t`, or a compiler builtin (`__atomic_load_n` / `__atomic_store_n` with
   `__ATOMIC_RELAXED`), costs nothing measurable on a plain aligned 8-byte word and makes the
   access well-defined. This fixes every `GB_ATOMIC_*` site at once, not only this field.
2. **Make `GrB_Matrix_wait (A, GrB_MATERIALIZE)` materialise the field.** `GB_wait` already
   calls `GB_nvec_nonempty_update` on the "nothing else to do" path, but `GB_will_wait()` —
   which `GrB_Matrix_wait` consults first — tests only `GB_ANY_PENDING_WORK`,
   `GB_hyper_hash_need` and `GB_arenas_will_wait`, so a matrix whose only outstanding work is
   an uncomputed `nvec_nonempty` is considered complete and `GB_wait` is never entered. Adding
   `GB_nvec_nonempty_get (A) < 0` to `GB_will_wait` would give applications a documented,
   portable way to hand a fully materialised matrix to other threads. (It would also make the
   `ASSERT (nvec_nonempty >= 0)` at the top of `GB_wait`'s bitmap/full quick-return, and the
   one in `GB_serialize`, self-evidently true.)
3. **Document it**, at minimum: state that on a non-OpenMP build, concurrent `mxv`/`mxm`/`dup`
   on one shared matrix is a data race until `nvec_nonempty` has been computed, and say how an
   application is supposed to compute it.

## What we did downstream, for reference

We publish matrices through `GxB_load_Matrix_from_Container` and can set
`Container->nrows_nonempty` / `ncols_nonempty` ourselves, which `GB_load_from_container` passes
straight to `GB_nvec_nonempty_set`. Counting the non-empty vectors of our own `Ap` array before
the load (O(nvec), no library call) means the matrix is already materialised when it becomes
shared, `GB_nvec_nonempty_update` never takes its store branch, and TSan is clean. That works
only because we control the arrays and use the container API; an application that builds
matrices through the ordinary `GrB_Matrix_build` / `setElement` path has no equivalent.
