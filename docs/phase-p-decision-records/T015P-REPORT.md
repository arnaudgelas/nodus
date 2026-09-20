# T-015-P Report — read-only GraphBLAS container + hyper-hash hazard

Harness: `harness/t015p/t015p.c`. Built and run against the real installed
SuiteSparse:GraphBLAS 10.5.1 (Homebrew, confirmed via
`GxB_IMPLEMENTATION_MAJOR/MINOR/SUB` = 10/5/1 in
`/opt/homebrew/Cellar/suite-sparse/7.14.1/include/suitesparse/GraphBLAS.h`),
compiled with `-fsanitize=thread` per `build.sh`.

## 1. Build/run status

**Built and ran successfully**, all 8 configurations (sparse/hypersparse x
4/8 threads x `GxB_HYPER_HASH` default/disabled), plus spot checks at 16
threads and 5 repeats of the highest-risk configuration
(hypersparse, 8 threads, hash left at default). Every run exits 0 and every
run is clean under ThreadSanitizer — no `WARNING: ThreadSanitizer`, no data
race, no crash, no assertion. Full logs for the 8 base configurations are in
`harness/t015p/logs/*.log`; excerpt below.

## 2. Real API used, and corrections vs. the plan text

The plan's description in `docs/design/03-topology-storage.md` is *directionally*
correct but glosses over a few mechanics. Verified against the real 10.5.1
header:

| Plan text | Reality (10.5.1 header) |
|---|---|
| "Load each array into a `GrB_Vector` container field with `GxB_Vector_load(..., GxB_IS_READONLY)`" | **Correct as stated.** `GxB_Vector_load(GrB_Vector V, void **X, GrB_Type type, uint64_t n, uint64_t X_memsize, int handling, const GrB_Descriptor desc)` — `handling = GxB_IS_READONLY` (value 7078... no, see below) is the real mechanism. `GxB_IS_READONLY` is **not** a `GxB_Container` struct field and **not** a `GrB_Descriptor` field; it is (a) one of the two legal values of the `handling` *function parameter* to `GxB_Vector_load`/`GxB_Vector_unload` (the other being `GrB_DEFAULT`, meaning "transfer ownership to GraphBLAS"), and separately (b) a `GrB_Matrix`/`GrB_Vector` **get-only enum field** (`GxB_IS_READONLY = 7078`) for querying the resulting object's state after the fact via `GrB_get`. Two different roles, same symbol name — this is exactly the kind of nuance that trips up an "assumed API" implementation. |
| "reload arrays as a NEW matrix via a `GxB_Container` with `GxB_IS_READONLY` set on each component" | The container struct (`GxB_Container_struct`) has no per-component readonly boolean field at all. Readonliness is a property carried by each *component `GrB_Vector`* (set when that vector was loaded via `GxB_Vector_load(..., GxB_IS_READONLY, ...)`), not something toggled on the container afterward. The harness therefore: creates fresh `GrB_Vector`s for `Container->p/h/i/x`, loads each with `GxB_Vector_load(v, &raw_ptr, type, n, memsize, GxB_IS_READONLY, NULL)`, then calls `GxB_load_Matrix_from_Container`. |
| Assumed: `GxB_HYPER_HASH` disable knob is a `GrB_Descriptor` field or global int flag settable directly as `int32_t` | It is a `GrB_GLOBAL`/`GrB_Matrix`/`GrB_Vector`/`GrB_Scalar` **get/set option** (enum `GxB_HYPER_HASH = 7048`), documented in the header as "hyper_hash control (global **int64** value, or **bool** per matrix)". The plain `GrB_get`/`GrB_set` `_Generic` macros only wire up `int32_t*`/`char*`/`size_t*`/`void*`/`GrB_Scalar` cases for scalar-valued options — there is no direct `int64_t` case. To actually set an int64 value you must go through the `GrB_Scalar` path: create a `GrB_Scalar` of type `GrB_INT64`, `GrB_Scalar_setElement_INT64(s, 0)`, then `GrB_Global_set_Scalar(GrB_GLOBAL, s, GxB_HYPER_HASH)`. The harness does exactly this for `--disable-hash`. |
| Plan doesn't mention a distinct hyper-hash extraction API | `GxB_unpack_HyperHash(GrB_Matrix, GrB_Matrix *, const GrB_Descriptor)` / `GxB_pack_HyperHash` exist and let you detach/reattach `A->Y` explicitly. Both are documented as legacy siblings of the Container API ("pack/unpack: use the GxB_Container methods instead"), but `GxB_unpack_HyperHash` was useful here as a diagnostic: calling it on a readonly matrix is itself a mutation attempt (it detaches `Y`), and confirms the readonly guard also covers this specific path (observed: refused with `GxB_OUTPUT_IS_READONLY`, see below). |
| `GxB_unload_Matrix_into_Container` / `GxB_load_Matrix_from_Container` names | **Correct, used as-is.** These are the real, current, non-deprecated API (10.5.1 header explicitly steers away from the older `GxB_Matrix_pack_Hyper*`/`unpack_Hyper*` family: "pack/unpack: use the GxB_Container methods instead"). |
| Mutation error code `GxB_OUTPUT_IS_READONLY` | **Correct.** `GxB_OUTPUT_IS_READONLY = -7003` in the `GrB_Info` enum. Confirmed as the actual return code from `GrB_Matrix_setElement_FP64` on the published readonly matrix, and also from `GxB_unpack_HyperHash` on it. |
| Queryable readonly state via `GrB_get(A, &v, GxB_IS_READONLY)` | **Correct**, via `GrB_Matrix_get_INT32(B, &flag, GxB_IS_READONLY)` (the `_Generic` macro dispatches an `int32_t*` result to `..._get_INT32`). Observed `flag = 1` on the published matrix. |

No plan-assumed API name turned out to not exist at all; the corrections are
all about *which knob* (struct field vs. function parameter vs. typed
option) actually carries the semantics the plan describes in prose.

## 3. Mutation-attempt result

```
[mutation] GrB_Matrix_setElement_FP64 on readonly B -> info=-7003 (GxB_OUTPUT_IS_READONLY)
```

Confirmed on every run (sparse and hypersparse). `GrB_Matrix_wait(B,
GrB_MATERIALIZE)` on the readonly matrix is a harmless no-op (`GrB_SUCCESS`),
consistent with "read-only objects cannot carry pending work."
`GxB_unpack_HyperHash(B, &Y, NULL)` — itself a mutating call since it detaches
`Y` from `A` — is likewise refused with `GxB_OUTPUT_IS_READONLY`, confirming
the guard is not limited to the obvious `setElement`/`assign`/`build` family.

## 4. Hyper-hash finding

Key structural point, confirmed empirically: **when the owned matrix is
unloaded into a container right after `GrB_wait(MATERIALIZE)`, the hyper-hash
`Y` is already built and non-null** (`Container->Y = 0x10f003840` etc. in
every hypersparse run) — i.e., materializing the owned matrix eagerly builds
the hash at that point, it is not deferred past `wait`.

However, per `docs/design/03-topology-storage.md` section 1, Rust owns only
`Ap/Ah/Ai/Ax` — `Y` is **not** one of the arrays carried across publication.
The harness deliberately does **not** transfer `Container->Y` into the
reloaded container, so the published read-only matrix `B` starts with
**no hyper-hash at all**, exactly the corner D-32'' worries about: some
GraphBLAS internal codepath (`mxm`, `mxv`, `extractElement`'s O(1) row
lookup, etc.) might try to lazily (re)build `Y` on first use of `B`, and if
that build isn't itself readonly-aware, it would be a hidden write into
memory the read-only contract claims can't be modified — and, worse, a data
race if two threads trigger it concurrently.

The harness stresses exactly this path: 4, 8, and 16 threads concurrently
calling `GrB_Matrix_extractElement_FP64` (32 random-access probes/iteration
— the textbook operation that benefits from `A->Y` for O(1) hypersparse row
lookup), plus `mxv`/`vxm`/`mxm`/transpose-as-input/row-iteration/
`extractTuples`, all against the same shared read-only `B`, for 20 iterations
each, repeated 5x for the highest-risk configuration (hypersparse, hash left
at its default enabled state, 8 threads).

**Result: zero TSan warnings across every run.** No data race was detected in
any configuration, with the hyper-hash left enabled or explicitly disabled.
This is consistent with (though does not, by itself, formally prove for
every code path in the library) two possible explanations that the readonly
contract's own documentation supports: either (a) the readonly guard is
checked before any internal structural build and the library silently falls
back to binary search on `Ah` instead of building `Y`, or (b) some other
internal synchronization prevents a torn/racy write. The harness cannot
distinguish (a) from a "build guarded by a lock" variant of (b) without
access to library internals/symbols not exposed by the public header — but
either way, **no race was observed**, and `GxB_unpack_HyperHash` on `B`
returning `GxB_OUTPUT_IS_READONLY` is at least consistent with (a): the
library treats hash-related mutation on a readonly object the same as any
other mutation.

## 5. TSan output (representative — full logs in `harness/t015p/logs/`)

Hypersparse, 8 threads, hash left at default (the highest-risk configuration:
`Y` absent at publication, hash enabled, most concurrent readers):

```
=== t015p: hyper=1 disable_hash=0 nthreads=8 ===
[build] hyper=1 nrows=1099511627776 ncols=1099511627776 nvals=12000
[container] nrows=1099511627776 ncols=1099511627776 nvals=12000 format=1 iso=0 jumbled=0 Y=0x112003840
[unload] Ap  n=3001     handling=0 (0=DEFAULT/owned-by-us)
[unload] Ah  n=3000     handling=0 (0=DEFAULT/owned-by-us)
[unload] Ai  n=12000    handling=0 (0=DEFAULT/owned-by-us)
[unload] Ax  n=12000    handling=0 (0=DEFAULT/owned-by-us)
[readonly] GxB_IS_READONLY on published matrix B = 1 (expect nonzero)
[readonly] GxB_SPARSITY_STATUS = 1 (2=SPARSE,8=HYPERSPARSE per header)
[mutation] GrB_Matrix_setElement_FP64 on readonly B -> info=-7003 (GxB_OUTPUT_IS_READONLY)
[mutation] wait(MATERIALIZE) on readonly B returned GrB_SUCCESS (no-op, as expected)
[concurrent] starting 8 threads x iterations on hypersparse matrix
[concurrent] done, no crash
[hyperhash] GxB_unpack_HyperHash(B,...) on readonly B -> info=-7003 (GxB_OUTPUT_IS_READONLY) Y=0x0
=== t015p: PASS (no crash, no assertion failure) ===
```

(No `ThreadSanitizer` banner appears anywhere in this or any other log —
that absence, not an explicit "clean" message, is TSan's normal way of
reporting no findings.)

Sparse, 4 threads, hash default (for contrast — `Y` is null from the start
here since a non-hypersparse matrix never has one):

```
=== t015p: hyper=0 disable_hash=0 nthreads=4 ===
[build] hyper=0 nrows=2000 ncols=2000 nvals=8000
[container] nrows=2000 ncols=2000 nvals=8000 format=2 iso=0 jumbled=0 Y=0x0
[unload] Ap  n=2001     handling=0 (0=DEFAULT/owned-by-us)
[unload] Ah  n=0        handling=0 (0=DEFAULT/owned-by-us)
[unload] Ai  n=8000     handling=0 (0=DEFAULT/owned-by-us)
[unload] Ax  n=8000     handling=0 (0=DEFAULT/owned-by-us)
[readonly] GxB_IS_READONLY on published matrix B = 1 (expect nonzero)
[readonly] GxB_SPARSITY_STATUS = 2 (2=SPARSE,8=HYPERSPARSE per header)
[mutation] GrB_Matrix_setElement_FP64 on readonly B -> info=-7003 (GxB_OUTPUT_IS_READONLY)
[mutation] wait(MATERIALIZE) on readonly B returned GrB_SUCCESS (no-op, as expected)
[concurrent] starting 4 threads x iterations on sparse matrix
[concurrent] done, no crash
[hyperhash] GxB_unpack_HyperHash(B,...) on readonly B -> info=-7003 (GxB_OUTPUT_IS_READONLY) Y=0x0
=== t015p: PASS (no crash, no assertion failure) ===
```

All 8 base-configuration logs (sparse/hyper x 4/8 threads x hash
default/disabled) are archived verbatim in `harness/t015p/logs/`.

## 6. Limitations of this harness (be honest about coverage)

- TSan detects races it can actually schedule; it is not a formal proof of
  absence. The clean result across 8 configurations + 16-thread and 5x
  repeat spot checks is strong evidence, not a guarantee, especially for a
  timing-sensitive lazy-build race that might need a specific interleaving
  this run never hit. The recommendation below reflects this (treat as
  "no evidence of a race found under real stress," not "proven race-free").
- The harness cannot directly introspect whether `B->Y` was silently
  (re)built inside the concurrent phase without mutating `B` further (the
  only introspection tool, `GxB_unpack_HyperHash`, is itself a mutating call
  and correctly refused on a readonly object — which is itself informative,
  but doesn't tell us what's behind the curtain). This is a real, structural
  limitation of testing purely through the public API, as the task's
  framing anticipated ("undocumented struct layouts" is exactly what the
  read-only design was meant to avoid reaching into).
- Only `GrB_FP64`, one semiring (`GrB_PLUS_TIMES_SEMIRING_FP64`), and modest
  matrix sizes (nvals ~ 8-12K) were exercised. Larger nvec / different types
  were not swept.

## Decision record

**Status:** proposed, based on T-015-P's empirical results above; does not
edit `docs/design/03-topology-storage.md` or `docs/PLAN.md` per the task's
constraints — recorded here for whoever updates the decision log.

**D-33'' (Rust-owned arrays, read-only GraphBLAS views): does not need to
change.** The container mechanism works exactly as designed: publication is
O(1) (pointer moves via `GxB_Vector_load`/`unload`), the resulting matrix
correctly reports `GxB_IS_READONLY = true`, and every mutating call attempted
against it (`setElement`, and even the more obscure `GxB_unpack_HyperHash`)
is refused with `GxB_OUTPUT_IS_READONLY`. The one correction needed is
editorial, not architectural: `GxB_IS_READONLY` is the `handling` parameter
of `GxB_Vector_load`/`unload`, not a `GxB_Container` struct field or
descriptor setting — implementers should not go looking for a boolean flag
on the container itself.

**D-32'' (hyper-hash pre-build vs. disable): does not need to change on the
evidence gathered, but the policy's justification should be sharpened rather
than loosened.** T-015-P found zero TSan-detected races across sparse and
hypersparse matrices, 4/8/16 threads, and both `GxB_HYPER_HASH` states,
including the specific scenario D-32'' worried about (a published read-only
hypersparse matrix with `Y` absent at publication time, hit concurrently by
`extractElement`/`mxv`/`vxm`/`mxm`/row-iteration/`extractTuples`/
transpose-as-input). This is good news, but it is evidence of *no observed
race*, not a proof that the library's internal lazy-build path is provably
race-free for all inputs/versions — and the harness could not directly
observe whether `Y` was quietly rebuilt behind the readonly guard (the only
introspection call is itself a guarded mutation). Given that, the
conservative choice from the plan — **pre-build the hash at publication time
when the read-only path will see hypersparse inputs, and/or disable
`GxB_HYPER_HASH` for read-only-published relation/incidence matrices** —
remains the right default for v0, precisely because it removes the question
entirely rather than relying on an unverifiable (through the public API)
internal guarantee. If a future SuiteSparse release exposes a way to
introspect whether `Y` exists on a readonly matrix without mutating it, this
should be revisited with a positive test (confirm hash reuse, not just
absence of a crash). The T-015-P outcome does **not** trigger the v1
per-relation reader-mutex fallback described in the plan — no mutation
hazard was found — but neither does it license removing the pre-build/
disable policy as unnecessary caution.
