# 03 — Topology storage and the GraphBLAS boundary

This is the load-bearing design. It replaced two earlier attempts (v3's `GxB_NEVER_HYPER`
and v4's iterator-shim CSR view) and answers the review's two structural objections:
"you reach into undocumented struct layouts" and "immutability is a convention".

## 1. Rust-owned arrays, read-only GraphBLAS views (D-33'') — Decided

Every **published** matrix is built from arrays that Rust owns:

```
Ap : Vec<u32|u64>   row/column pointers          (nvec + 1)
Ah : Vec<u32|u64>   hypersparse: present vectors  (nvec)      — absent when sparse
Ai : Vec<u32|u64>   indices                       (nnz)
Ax : Vec<T>         values                        (nnz, or 1 when iso)
```

Assembly:

1. Load each array into a `GrB_Vector` container field with
   `GxB_Vector_load(..., GxB_IS_READONLY)`. The array stays user-owned.
2. `GxB_load_Matrix_from_Container` assembles the matrix. O(1): no copy.
3. Set `GxB_SPARSITY_CONTROL = GxB_HYPERSPARSE + GxB_SPARSE` on relation and incidence
   matrices, so the format can never flip to bitmap/full behind Rust's back.

Guarantees the library gives for such an object (User Guide, SuiteSparse 10.5.1):

- It "can be used as an input to any GraphBLAS method, but it cannot be modified"; a
  method that would modify it returns **`GxB_OUTPUT_IS_READONLY`**.
- The state is queryable: `GrB_get(A, &v, GxB_IS_READONLY)`.
- Read-only objects cannot be jumbled and cannot carry pending work.
- `unload` is O(1) and hands back the **same pointers**.

What this buys:

| Objection (v4 review) | Resolution |
|---|---|
| Zero-copy CSR view reaches into undocumented struct layouts. | There is nothing to reach into; Rust already holds the arrays. |
| Immutability is a convention; T-015 is an unverified assumption. | Immutability is enforced by the library and asserted (`GxB_IS_READONLY`). T-015 shrinks to the hyper-hash corner + a TSan test. |
| `GrB_extract A(I,:)` per morsel is 100× slower than slicing `Ap[u]..Ap[u+1]`. | Row access is a Rust slice of Rust memory; no FFI per row. `GrB_extract` only for large batched `I` above a measured crossover. |
| Format may switch under you. | Pinned per matrix by `GxB_SPARSITY_CONTROL`. |

## 2. Publication lifecycle

```
 writer side                                 reader side
 ───────────                                 ───────────
 owned GraphBLAS matrix  ── setElement/assign/build ──►  (mutating)
          │
          │ GrB_wait(MATERIALIZE)
          ▼
 no pending work, sorted
          │
          │ GxB_unload_Matrix_into_Container   O(1)
          ▼
 Rust takes Ap/Ah/Ai/Ax  ── hyper-hash policy (D-32'') ──►  arrays
          │
          │ load READONLY + load_Matrix_from_Container   O(1)
          ▼
 published matrix  ────────────────────────────────►  TopologyRead impl
                                                       · rows(slot)  = &Ai[Ap[i]..Ap[i+1]]
                                                       · matrix()    = &Matrix (vxm/mxm input)
                                                       · transpose() = cached, same treatment
```

**Folding into an unreferenced snapshot** (v1, D-16) is the reverse then forward:
unload → reload *owned* → mutate → republish. Every step is a pointer move; the O(nnz)
cost is only the mutation's own `wait`.

v0 has one mutating thread, so "published" simply means "the current state between
mutations"; Rust's borrow rules make the `TopologyRead` view invalid across a `&mut`
call. v1 ties the view to an `Arc<Snapshot>` ([06](06-concurrency-v1.md)).

## 3. `TopologyRead` (D-34) — Decided

All set operators, `ExpandRows`, gather and analytics read topology through one trait:

```rust
trait TopologyRead {
    fn rows(&self, slot: Slot) -> &[Idx];        // Idx = u32 (v0 default) or u64
    fn matrix(&self) -> &Matrix<T>;              // read-only GraphBLAS handle
    fn transpose(&self) -> &dyn TopologyRead;    // lazy, cached (D-08)
    fn nvec(&self) -> usize;  fn nnz(&self) -> usize;
}
```

- v0 implementation: the immutable snapshot above.
- v1 implementation: `Base + Δ⁺/Δ⁻`. The plan is honest that the Δ⁻ column recheck
  still changes set-operator inner loops (≈ 3–4 weeks, budgeted in Part II); the trait
  keeps the *callers* stable, not the kernels.

## 4. Hyper-hash (D-32'') — P-decides (T-015-P)

Hypersparse matrices may carry a hyper-hash (`A->Y`) built lazily "when needed" (nvec >
1024 by default). A lazy build on a *published* object would be a hidden mutation of a
shared input — the one corner the documented read-only guarantee does not obviously
cover, because the hash is a separate allocation.

Policy: **never built lazily on a published object.** Either

- **disable** via `GxB_HYPER_HASH` → row lookup is a binary search on `Ah`,
  ≈ log₂(nvec) ≤ 31 comparisons; or
- **pre-build** at publication → O(nvec) at fold time, which already costs O(nnz).

Both costs are bounded and small. T-015-P (C harness, Phase P) confirms whether a
read-only input ever triggers the build and picks the option by measurement; the Rust
side re-runs the TSan test (0.5 w) in v0. If T-015-P finds mutation despite everything,
the fallback is a **per-relation reader mutex** in v1 (readers of one relation
serialised); v0 is unaffected because it has one mutator.

## 5. Transposes (D-08) — P-decides (S-03)

`Aᵀ`/`Hᵀ` are needed for `mxv` in the reverse direction and for `members`. Designed as
lazy, cached per state, invalidated by writes, published through the same read-only
path. S-03 measures eager vs lazy vs none (descriptor-transposed inputs) for adjacency
and incidence separately.

## 6. Bulk paths

- **Import / load** (T-025): COO → `GrB_Matrix_build` or direct container assembly for
  presorted input; goes straight to the published form.
- **Live-induced view** (T-072): `GrB_extract` on live slots → structural `BOOL` copy,
  compacted to |V_live| so LAGraph never sees the 2³¹−1 dimension; cached until the next
  mutation; results remapped to ids. In v1 the job drops its snapshot as soon as the
  extract is done.
- **Zero-copy SciPy export** (T-094): the same `Ap/Ai/Ax` arrays exposed as
  `scipy.sparse.csr_matrix` without copying — a direct consequence of Rust ownership.

## 7. Threads and contexts (D-18)

Each thread calling GraphBLAS engages a `GxB_Context` with its own `NTHREADS`/`CHUNK`.
Published matrices are shared read-only inputs across threads — the case the User
Guide explicitly permits for materialised inputs, and now additionally enforced by the
read-only flag. Fork safety (`GxB_atfork_*`, Python `multiprocessing` `spawn`) is S-01.

## 8. Assertions at publication (T-019'')

- `GrB_get(A, GxB_IS_READONLY) == true` for each container vector and the matrix.
- `GxB_WILL_WAIT == false`.
- `GxB_SPARSITY_STATUS ∈ {HYPERSPARSE, SPARSE}`.
- Hyper-hash state matches the D-32'' policy.
- Publication cost benchmarked and expected O(1) (pointer moves only).
