# 03 — Topology storage and the GraphBLAS boundary

This is the load-bearing implemented design. It replaced two earlier attempts
(v3's
`GxB_NEVER_HYPER` and v4's iterator-shim CSR view) and answers the review's two
structural objections:
"you reach into undocumented struct layouts" and "immutability is a convention".

## 1. Rust-owned arrays, read-only GraphBLAS views (D-33'') — Decided

Every **published** matrix is built from arrays that Rust owns:

```
Ap : Vec<u32|u64>   row/column pointers          (nvec + 1)
Ah : Vec<u32|u64>   hypersparse: present vectors  (nvec)      — absent when sparse
Ai : Vec<u32|u64>   indices                       (nnz)
Ax : Vec<T>         values                        (nnz, or 1 when iso)
```

**As built, the `u32` arm is never taken on the write path** (found by T-085, 2026-09-23).
`CsrArena::from_csr` — the only route by which a commit publishes a level — loads `Ap` and
`Ai` as `GrB_UINT64` unconditionally; `IndexArray::U32` exists and `Level::arena_bytes`
handles it, but nothing the engine creates produces one. Measured consequence: **8 bytes per
stored entry and 8 bytes per row pointer**, i.e. 9.05 B/edge for a `Structural` relation,
constant from 10⁶ to 10⁸ edges. Also measured: every level pays its **own** `Ap` of
`8 × (cap(|V|) + 1)` bytes whether or not its rows are occupied, so holding 6 levels instead
of 1 costs +58 % of the relation's topology at 10⁵ vertices — the `Ah` (hypersparse) output
`from_csr` does not yet accept is the fix for both halves of that. Full tables and method:
`docs/memory-model.md` §4–§5.

Assembly (corrected against the real 10.5.1 header by T-015-P; see
`docs/phase-p-decision-records/T015P-REPORT.md` — no assumed API name turned out not to
exist, but two are more specific than the plan first assumed):

1. For each array, create a fresh `GrB_Vector` and load it with
   `GxB_Vector_load(v, &raw_ptr, type, n, memsize, handling, desc)`, passing
   `handling = GxB_IS_READONLY`. **`GxB_IS_READONLY` is the `handling` *function
   parameter* of `GxB_Vector_load`/`GxB_Vector_unload`** — not a `GxB_Container` struct
   field and not a `GrB_Descriptor` setting. (The same symbol is separately a get-only
   `GrB_Matrix`/`GrB_Vector` enum field for *querying* readonly state after the fact —
   two roles, one name; see step 3 below.) The array stays user-owned.
2. `GxB_load_Matrix_from_Container` assembles the matrix from those vectors. O(1): no
   copy. The container struct itself carries no per-component readonly boolean — the
   property is intrinsic to each component vector, set in step 1.
3. Set `GxB_SPARSITY_CONTROL = GxB_HYPERSPARSE + GxB_SPARSE` on relation and incidence
   matrices, so the format can never flip to bitmap/full behind Rust's back.

Guarantees the library gives for such an object (User Guide, SuiteSparse 10.5.1;
confirmed empirically by T-015-P):

- It "can be used as an input to any GraphBLAS method, but it cannot be modified"; a
  method that would modify it returns **`GxB_OUTPUT_IS_READONLY`** (`GrB_Info = -7003`).
  T-015-P confirmed this for both an obvious mutator (`setElement`) and a less obvious
  one (`GxB_unpack_HyperHash`, which detaches the hyper-hash — also refused).
- The state is queryable via `GrB_Matrix_get_INT32(A, &flag, GxB_IS_READONLY)` (dispatched
  by the `GrB_get` `_Generic` macro for an `int32_t` result).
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

- The published read view is the immutable snapshot above.
- The implemented mutable view uses newest-wins immutable levels plus Rust write
  sets. The earlier `Base + Δ⁺/Δ⁻` proposal was withdrawn; see
  [06](06-concurrency-v1.md) §2.

## 4. Hyper-hash (D-32'') — Decided (T-015-P complete)

Hypersparse matrices may carry a hyper-hash (`A->Y`) built lazily "when needed" (nvec >
1024 by default). A lazy build on a *published* object would be a hidden mutation of a
shared input — the one corner the documented read-only guarantee does not obviously
cover, because the hash is a separate allocation.

Policy: **never built lazily on a published object.** Either

- **disable** via `GxB_HYPER_HASH` → row lookup is a binary search on `Ah`,
  ≈ log₂(nvec) ≤ 31 comparisons; or
- **pre-build** at publication → O(nvec) at fold time, which already costs O(nnz).

`GxB_HYPER_HASH` is **not** a plain `int32_t`/global flag: it is a `GrB_Global` /
`GrB_Matrix` get/set option carrying a global **`int64`** value or a per-matrix **`bool`**.
Because `GrB_get`/`GrB_set`'s generic macros don't wire up a direct `int64` case, setting
it actually requires the `GrB_Scalar` path: build a `GrB_INT64` scalar, then
`GrB_Global_set_Scalar(GrB_GLOBAL, scalar, GxB_HYPER_HASH)`.

Both costs are bounded and small. **T-015-P (C harness, Phase P) is complete**: zero TSan
races across sparse/hypersparse × 4/8/16 threads × hash-enabled/disabled, including the
specific scenario this section worries about (a published read-only matrix stressed
concurrently on the hash-lookup path). It also found the mechanical reason the worry is
legitimate in principle: the hyper-hash **is** built eagerly on the owned matrix right
after `wait(MATERIALIZE)`, but publication (§1–2) only carries `Ap/Ah/Ai/Ax` across, so
the republished read-only matrix starts with no hash at all — exactly the lazy-rebuild
shape this policy exists to prevent. No race was observed stressing that path, but the
one introspection call that could confirm what happens internally
(`GxB_unpack_HyperHash`) is itself refused as a mutation on a read-only object — so this
is "no race observed under stress," not proof of absence. **Decision: keep the
conservative pre-build-or-disable policy rather than relying on an unverifiable internal
guarantee.** No trigger for the v1 reader-mutex fallback (readers of one relation
serialised) described below; v0 is unaffected regardless, since it has one mutator.

## 5. Transposes (D-08) — P-decides (S-03)

`Aᵀ`/`Hᵀ` are needed for `mxv` in the reverse direction and for `members`. Designed as
lazy, cached per state, invalidated by writes, published through the same read-only
path. S-03 measures eager vs lazy vs none (descriptor-transposed inputs) for adjacency
and incidence separately.

**Measured memory cost (T-085, `docs/memory-model.md` §3–§4).** For a square relation
(`Structural`, `Identified`) a populated transpose costs exactly what the level costs —
+100 %, as `V0-SCAFFOLD-STATUS.md` §28 reported and this harness reproduced to the byte
(9 048 585 B each at 10⁶ edges / 10⁵ vertices). **For incidence it is not +100 %**: the
transpose's `Ap` is sized to the hyperedge dimension, which is `cap(largest EdgeId slot)`
drawn from the one shared `EdgeSlotAllocator` (D-12), not to the vertex dimension. At 10⁷
binary edges a 2-role incidence relation's transposes are **428 MB against 177 MB of
levels — 2.42×**. Anything budgeting "transpose ≈ level" for incidence is wrong by that
factor, and the factor grows with the edge/vertex ratio.

**Measured read benefit (`docs/memory-model.md` §7).** With the cache populated, a reverse
neighbour read costs essentially the same as a forward one — 86 ns vs 83 ns at 10⁶ edges,
one level — and 91 % of that is the row merge, not materialisation.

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

- `GrB_Matrix_get_INT32(A, &flag, GxB_IS_READONLY) == 1` for each container vector and
  the matrix (see §1 — this is a query of the get-only enum field, distinct from the
  `handling` parameter used to set it at load time).
- `GxB_WILL_WAIT == false`.
- `GxB_SPARSITY_STATUS ∈ {HYPERSPARSE, SPARSE}`.
- Hyper-hash state matches the D-32'' policy.
- Publication cost is independent of `nnz` but linear in the number of stored
  row/vector descriptors loaded by GraphBLAS. The historical measurement was
  about 2.3 ms at
  10^7 rows; EP-10 owns a committed benchmark across row and entry counts.

**All four assertions are now also re-checkable after the fact, non-fatally** (T-082,
2026-09-27). `PublishedMatrix::assert_invariants` uses `assert_eq!`, which is right at
publication and wrong for an auditor, so `nodus_core::check` re-queries the same three
`GrB_Matrix_get_INT32` fields for every published matrix reachable from a `Snapshot` and
*reports* rather than aborts, plus the global `GxB_HYPER_HASH` for the D-32'' policy. See
`V0-SCAFFOLD-STATUS.md` §38 for what `Database::check()` covers and what it cannot.

**One limit of the D-32'' half, from that work:** only the **global** `GxB_HYPER_HASH`
setting is observable. Whether an individual published matrix has picked up a hyper-hash `Y`
cannot be queried, because `GxB_unpack_HyperHash` — the one call that would say — is itself
refused as a mutation on a read-only object (§4). So "the hyper-hash state matches the policy"
is verified as "the process-wide setting that would cause a lazy build is off", not as "no
published object holds a hash". §4 already says the policy exists precisely because that
internal state is unverifiable; §8's bullet should be read in that light.

## 9. `unsafe` at this boundary (T-087)

The container boundary is where the interesting `unsafe` lives, and the pairing invariant it
rests on — memory loaded with `GxB_IS_READONLY` stays Rust-owned and is freed through
`GxB_Vector_load(GrB_DEFAULT)` + `GrB_Vector_free`, never through a mismatched allocator — is
audited site by site in [`docs/unsafe-audit.md`](../unsafe-audit.md) §C3. That document also
records the one open soundness question at this boundary: `unsafe impl Sync for
PublishedMatrix<T>` is justified by T-015-P's "no race observed", but §32 of
`V0-SCAFFOLD-STATUS.md` later found a real TSan-reported reader-vs-reader race
(`GB_nvec_nonempty_update` writing the shared matrix header) that is non-atomic on an
**OpenMP-OFF** build. The `Sync` impl should be documented as conditional on an OpenMP-enabled
build, or the field materialised at publication.
