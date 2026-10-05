# nodus — Plan v5: a hypergraph engine on SuiteSparse:GraphBLAS

> **Task status (audited 2026-10-05):** task lines carry an inline `[DONE|PARTIAL|NOT STARTED|SUPERSEDED|EXTERNAL]` tag. Each status was established from code, tests and commands and independently re-verified; evidence, unmet criteria and plan-text drift are in [`PLAN-STATUS.md`](PLAN-STATUS.md). The plan text itself is unchanged.

Status: **draft v5 (2026-09-20)**. Supersedes v1–v4 (`docs/PLAN.v{1..4}.md`). v5 responds
to review 4 (§R5) and to the two companion critiques already folded into v4, and makes
one structural change: **a funded 10–12-week prototype phase (P) now precedes v0**, and
v0 is conditional on P. Input: `guidelines.md` (advisory).

Principle: **Rust owns the topology arrays, identity, bindings, joins, properties,
mutation, durability. GraphBLAS computes set-valued sparse algebra and analytics over
those arrays, loaded read-only.** (v5 makes the first clause literally true — see D-33.)

---

## R5. Response to review 4 ("unanimous reject")

| # | Claim | Verdict | Effect |
|---|---|---|---|
| C-1/C-2, actions 3–4 | v0 (71–91 weeks) is a database calling itself an experiment; validate with a 3-month Python prototype over `python-suitesparse-graphblas` first. | **ACCEPT the conclusion, correct the premise.** The "v1 tax" inside v0 is ≈ 1 week (generation ids are a `Vec<u32>` — *cheaper* than `HashMap<Id,Node>`; epoch retirement is not in v0; dirty flags are trivial). The 71–91 weeks are the engine, and the engine should not be built before the hypothesis is tested. | **Phase P** (Part 0): 10–12 weeks, Python, `python-graphblas` (Apache-2.0) + HyperNetX/XGI/HIF, real datasets, ≥ 5 external users, and — because `python-graphblas` exposes the full API — the load-bearing experiments (S-02, S-03, S-05, T-015's C harness) run *there*, before any Rust kernel code. v0 is funded only by P's exit criteria. |
| C-3 | Critical path ≈ 36 weeks; "7–9 months for three engineers" is impossible. | **ACCEPT.** Arithmetic error. | v0 wall-clock ≥ critical path ≈ 8–9 months regardless of team size; three engineers shorten total effort, not the floor. Stated in §4. |
| C-4, action 1 | S-05 can invalidate T-021; scheduled after the work it may delete. | **ACCEPT.** | S-05, S-02, S-03 move into Phase P (cheap in Python). v0 starts with the representation decided. |
| C-5 | T-015 is an unverified assumption the architecture depends on. | **PARTIAL → now largely dissolved.** It was a *documented* guarantee being verified, not an assumption. And the User Guide documents a stronger mechanism: arrays loaded with `GxB_IS_READONLY` are owned by the caller, usable "as an input to any GraphBLAS method", and any call that would modify the object returns **`GxB_OUTPUT_IS_READONLY`**; the state is queryable (`GrB_get(A, &v, GxB_IS_READONLY)`); such matrices cannot be jumbled or carry pending work. | **D-33'': snapshot matrices are built from Rust-owned CSR arrays loaded read-only.** Immutability is enforced by the library, not by convention. T-015 shrinks to: (a) confirm the hyper-hash (a separate allocation) is not built lazily on read-only inputs or disable it; (b) a TSan test. Run in Phase P with a C harness. |
| C-6 | Zero-copy CSR view reaches into undocumented struct layouts; format may switch under you. | **ACCEPT the risk, fix removes it.** With D-33'' Rust *owns* `Ap/Ah/Ai/Ax`; there is nothing to reach into. Format is pinned per matrix with the documented `GxB_SPARSITY_CONTROL = GxB_HYPERSPARSE + GxB_SPARSE` (bitmap/full excluded for relations). | D-33'' replaces the iterator shim; no struct-layout dependency. |
| C-7 | Hyper-hash: pre-build adds latency to every commit; disable degrades to O(log nvec). "No good solution." | **REJECT.** Both costs are bounded and small: pre-build is O(nvec) at fold time, which already costs O(nnz); disable costs ≈ log₂(nvec) ≤ 31 comparisons per row lookup. Stated; T-015 picks by measurement. | None beyond stating the bounds. |
| C-8, action 6 | WALK reachability "undefined"; "bounded" is a hand-wave. | **ACCEPT the demand, REJECT the claim.** Definition (D-29''): `Reach(S,R,min,max) = { v : ∃ walk s⇝v of length ℓ ∈ [min,max], s∈S }`, computed by `max` masked-OR frontier iterations, each bounded by \|V\|; for unbounded `max` the visited-mask closure, ≤ \|V\| iterations. Cycles are legal in WALK mode and change nothing about termination. The endpoint set differs from TRAIL/SIMPLE for bounded lengths and equals them for unbounded — stated. | D-29'' written out. |
| C-9, action 5 | `H Hᵀ` materialises dense blocks for large hyperedges; OOM. | **ACCEPT.** | D-13'': the default co-membership operator is frontier-form `mxv(H, vxm(v, H))` (a vector, O(Σ\|e\| over touched hyperedges)); the matrix form requires a mask or passes a cardinality guard `Σ_e \|e\|² ≤ budget`, else it is refused with the estimate. |
| C-10 | v0→v1 is a rewrite of every operator (Base + Δ). | **PARTIAL.** Set operators read through a `TopologyRead` trait from day one (D-34); v1 adds a `Base+Δ` implementation. The Δ⁻ column-recheck *does* touch every set operator's inner loop — honest estimate: T-024/T-029-class work redone, ≈ 3–4 weeks, included in Part II now. | D-34; Part II effort +3–4. |
| C-11 | `NeedsReopen` is a livelock when readers pin memory. | **ACCEPT (minor).** | D-26: the writer retries the durable-but-unapplied commit when snapshots drain; `NeedsReopen` only if retry also fails. |
| M-1, core question | GraphBLAS is bypassed for rows, properties, joins; "why not 500 lines of custom BLAS?" | **PARTIAL.** With D-33'' the honest description is: GraphBLAS is a *compute library over Rust-owned arrays* — which is what a BLAS is. The 500-line claim is wrong: masked semiring `mxm`/`vxm` with saxpy/dot/hash method selection, hypersparse, masks, 40+ semirings, OpenMP, and LAGraph is the part that is expensive to write and where a hand-rolled kernel loses. **But** Phase P now measures what fraction of the value comes from `mxm`/analytics vs plain `vxm`; if it is mostly `vxm` on Boolean semirings, a pure-Rust kernel (WASM-able) is the better engine and the plan says so (P exit criterion 4). |
| M-2 | 20 types × 4 roles × transposes = 160 matrices, unbounded. | **REJECT as a scaling problem** (hypersparse memory is O(nnz) each; per-matrix overhead is KB); **ACCEPT a limit**: catalog caps types×roles (default 1 024) and reports counts. |
| M-3 | Widening rewrites a column; `Any` is an admission. | **REJECT.** Widening is O(n) once per column lifetime, staged import prevents mid-import surprises; `Any` is a deliberate choice for dirty data, as in every document store. |
| M-4 | v0 cannot answer "hyperedges with Alice as buyer AND Bob as seller" without joins. | **REJECT.** `eWiseMult(vxm(alice, H_buyer), vxm(bob, H_seller))` — intersection of two set frontiers, no join. Added to the golden queries. |
| M-5 | Dirty-flag checkpoints are full rewrites in disguise. | **PARTIAL.** True for uniform random writes; an optimisation for skewed workloads, not a guarantee. Stated as such. |
| M-6 | Orphaned checkpoint files after a crash. | **ACCEPT.** GC on open: any `snap/*` not referenced by `MANIFEST` is deleted. |
| M-8 | Rejecting the LPG/Cypher market. | Owner's decision (§C); unchanged. |
| M-9, action 7 | Licence deferred = no strategy. | **ACCEPT the timing.** Q-01 must be decided **before Phase P's prototype reaches external users** (they receive code). |
| m-1 | "Focused weeks" hide overhead. | Calendar multiplier stated as ×1.5–2. |
| m-2 | Log bound unenforced. | **ACCEPT.** Forced checkpoint + writer backpressure when the log exceeds the bound. |

---

## R. Prior review log (condensed; full tables in `PLAN.v2.md` §A, `PLAN.v3.md` §B, `PLAN.v4.md` §R)

Accepted across rounds: `GxB_Context` per thread · dimensions < 2³¹ · deletions do not
compose · epoch-based retirement (v1) · generation-tagged ids · gather as a first-class
operator · live-induced views for LAGraph · honest effort ranges · JSON CLI dropped ·
GQL subset for v2 · row-block algebra corrected · relational pipeline in Rust · single
append-only log, checkpoint-only columns/matrices, streaming checkpoints · Python
bindings early · hypersparse restored, fixed dimension 2³¹−1 (no resize) · zero-copy
row access · `F_FULLFSYNC`, segment rollover · validate-before-log.

---

## 0. Facts (additions in bold)

| Fact | Consequence |
|---|---|
| SuiteSparse:GraphBLAS 10.5.1, Apache-2.0; Rust bindings on crates.io are CC BY-NC. | Pin; own `-sys`. |
| **`GxB_Vector_load(..., GxB_IS_READONLY)`: array stays user-owned; the object "can be used as an input to any GraphBLAS method, but it cannot be modified"; modification attempts return `GxB_OUTPUT_IS_READONLY`; `GxB_IS_READONLY` is a `GrB_get` field; read-only objects cannot be jumbled. Matrices are assembled from such vectors via `GxB_load_Matrix_from_Container`; unload is O(1) and returns the same pointers.** | D-33'': library-enforced immutable snapshots over Rust-owned arrays. |
| **`GxB_SPARSITY_CONTROL` accepts any bitwise mix of HYPERSPARSE/SPARSE/BITMAP/FULL per matrix.** | Relations pinned to `HYPERSPARSE + SPARSE`. |
| User Guide: materialised inputs may be shared by user threads; iterators in parallel are fine. | Concurrency model rests on documentation; T-015 verifies the hyper-hash corner. |
| Hyper-hash built lazily "when needed" (nvec > 1024 by default); `GxB_HYPER_HASH` controls it. | D-32''. |
| `GxB_Context` per user thread; 32-bit indices when dims/nvals < 2³¹; `GrB_wait` merge cost undocumented; `F_FULLFSYNC` on macOS; Kùzu archived 2025-10-10 (MIT forks). | As in v4. |
| **`python-graphblas` (Apache-2.0) exposes the full SuiteSparse API incl. containers, sparsity control, contexts.** | Phase P can run the load-bearing experiments without Rust. |

---

## C. What is funded

| Phase | Status | Purpose |
|---|---|---|
| **v0 — engine** (Part I) | **Conditional on P's exit criteria.** ≈ 65–85 focused weeks; wall-clock ≥ 8–9 months. | In-memory Rust engine + Python package, save/load, analytics. A library. |
| **v1 — database** (Part II) | **Unfunded design.** | Durable, concurrent. Built on v0 evidence. |

Not this project: Cypher-first LPG engines (fork LadybugDB if that is the goal).

---

# Part 0 — Phase P: prototype (funded)

Language: Python. Stack: `python-graphblas` (Apache-2.0) over `suitesparse-graphblas`
wheels; HyperNetX / XGI for comparison; HIF loaders; SciPy. Throwaway code, but the
experiments' decision records are permanent inputs to v0.

- **P-002 `[DONE]` Data model prototype** · 2 w · role-typed hyperedge types as `H_{T,r}` incidence matrices, generation ids, labels as vectors; binary edges both ways (adjacency `UINT64` with tag-bit side table, and 2-role incidence) — the S-05 candidates, side by side.
- **P-003 `[PARTIAL]` Operators** · 2 w · `incident`, `members`, `hyper_expand`, frontier co-membership, guarded matrix co-membership, `Reach` (D-29'' semantics), predicate masks, gather to pandas. Golden queries incl. the "Alice as buyer ∧ Bob as seller" intersection.
- **P-004 `[PARTIAL]` Experiments (decision records)** · 3 w ·
  - S-02 `[DONE]`: fixed 2³¹−1 hypersparse vs doubling capacity (traversal, insert, memory, `GxB_SPARSITY_STATUS`).
  - S-03 `[DONE]`: transposes eager/lazy/none, adjacency and incidence.
  - S-05 `[DONE]`: identified adjacency + side table vs incidence-only for binary edges (memory, traversal, gather).
  - S-04-lite: `GrB_wait` cost vs `k` pending and `nnz` (sparse vs hypersparse) — decides whether v1's fold policy is even viable.
  - **T-015-P** `[PARTIAL]`: C harness — load read-only arrays, run every op we use from N threads under TSan, on sparse and hypersparse inputs, with `GxB_HYPER_HASH` disabled and enabled; confirm `GxB_OUTPUT_IS_READONLY` on mutation attempts.
  - **Value split**: for each golden query and analytic, time spent in `mxm`/masked ops/LAGraph vs plain `vxm` — feeds exit criterion 4.
- **P-005 `[EXTERNAL]` Users** · 2–3 w · ≥ 5 external users (hypergraph/network-science or knowledge-graph practitioners) run the prototype on their data; structured interviews: what they query, what they mutate, how often, single- or multi-user, durability needs (answers Q-02, Q-08).
- **P-006 `[PARTIAL]` Report** · 1 w · go/no-go for v0 with the decision records.

**Exit criteria for funding v0 (all required):**
1. ≥ 3 of 5 users say the hypergraph-role model expresses something they cannot do today, on their data.
2. S-05, S-02, S-03 decided with numbers; T-015-P clean (or the mutex fallback chosen knowingly).
4. **The value split shows ≥ 30 % of prototype query/analytics time in `mxm`/masked/LAGraph work** — otherwise the recommendation is a pure-Rust `vxm` kernel (WASM-able), not SuiteSparse, and this plan is rewritten.
5. Users' mutation patterns are known (batched vs OLTP), so v0's API is designed against evidence.

If P fails criterion 1, the project stops at a published prototype. Cost bounded to P.

---

# Part I — v0 (conditional)

## I.1 Decisions (deltas from v4; unchanged items by id)

Unchanged: D-01, D-03, D-04 (licensing/build); D-05 (generation ids;
immediate slot reuse in v0); D-06 (relation kinds — **as decided by S-05 in P**); D-08
(transposes — as decided by S-03); D-09; D-10 (dimension — as decided by S-02; default
fixed 2³¹−1 hypersparse); D-11, D-12; D-18; D-19–D-22; D-24 (checkpoint format, dirty
flags **as an optimisation only**, + orphan GC on open); D-27.

- **D-13''** Co-membership: default operator is frontier-form `co_members(v,T,r₁,r₂) = mxv(H_{T,r₂}, vxm(v, H_{T,r₁}))`. Matrix form `H Hᵀ` requires either a mask or a cardinality guard: refuse if `Σ_e |e|² > budget` (default 10⁸ entries), returning the estimate.
- **D-29''** `Reach(S, R, min, max)` = set of vertices `v` such that a walk of length `ℓ ∈ [min, max]` from some `s ∈ S` to `v` exists in relation set `R`. Computed as `max` iterations of masked-OR `vxm` over the structural union of `R` (each iteration bounded by |V| entries), accumulating endpoints for `ℓ ≥ min`; `max = ∞` uses the visited-mask closure (≤ |V| iterations). GQL WALK endpoint semantics; differs from TRAIL/SIMPLE endpoint sets for bounded `max`, coincides for unbounded. Rows are deduplicated per endpoint; paths are not enumerated (v2).
- **D-32''** Hyper-hash never built lazily on a published object: disabled via `GxB_HYPER_HASH` or pre-built at publication, per T-015-P.
- **D-33''** **Rust-owned topology arrays, read-only GraphBLAS views.** Each snapshot matrix is assembled by loading Rust-owned `Ap/Ah/Ai/Ax` (`Vec`s / arena slices) into container vectors with `GxB_IS_READONLY`, then `GxB_load_Matrix_from_Container`. Consequences: (a) any GraphBLAS call that would mutate the matrix fails with `GxB_OUTPUT_IS_READONLY` — immutability is enforced; (b) Rust slices rows directly from its own arrays — no FFI per row, no struct-layout dependency; (c) `GxB_SPARSITY_CONTROL = HYPERSPARSE + SPARSE` on relations; (d) the writer's working matrix is a normal (owned) GraphBLAS matrix; publication = `wait(MATERIALIZE)` → `unload` (O(1), arrays come back to Rust) → read-only reload. Folding into an unreferenced snapshot = unload → owned reload → mutate → republish, all O(1) moves.
- **D-34 (new)** All set operators read topology through a `TopologyRead` trait (`rows(slot) -> &[u32|u64]`, `matrix() -> &Matrix`, `transpose()`), implemented in v0 by the immutable snapshot; v1 adds a `Base + Δ` implementation. The Δ⁻ column recheck will still change set-operator inner loops — budgeted in Part II.

## I.2 Tasks (v0)

As in `PLAN.v4.md` §I.2 with these changes:
- Removed from v0 (done in P): S-02, S-03, S-05, T-006 (→ P-001), T-015 shrinks to the Rust-side TSan re-run (0.5 w).
- **T-019''** `[PARTIAL]` replaces the iterator shim: Rust CSR arena + read-only container loading/unloading, `GxB_IS_READONLY` and `GxB_SPARSITY_STATUS` assertions, benchmark of publication cost (O(1) expected) · 1.5 w · T-014.
- **T-024''** `[PARTIAL]` set operators over `TopologyRead` (D-34) with the D-29'' reachability and D-13'' co-membership guard · 2.5 w.
- **T-086''** `[PARTIAL]` golden queries include the role-intersection query and a co-membership guard test.
- Everything else unchanged (T-001–T-005, T-010–T-014, T-016–T-018, S-01, T-020–T-023, T-025–T-027, T-029, T-030–T-033, T-051–T-054, T-070–T-072, T-080, T-082, T-083, T-085, T-087, T-090–T-094).

**Effort v0: ≈ 65–85 focused weeks** (P absorbed ≈ 6–8 of v4's). **Wall-clock floor:
the critical path** T-010 → T-012 → T-013 → T-019'' → T-021 → T-026/T-029 → T-051/T-052
→ T-094 ≈ 30–34 weeks with ×1.3, i.e. **≥ 8–9 months regardless of team size**; a team
of three lands near that floor, a solo engineer at ≈ 1.3–1.7 years (×1.5–2 calendar
multiplier on focused weeks).

---

# Part II — v1 design (unfunded; deltas from v4)

- **D-14–D-17** unchanged, with D-33'' making snapshot immutability library-enforced; the fallback "per-relation reader mutex" remains only for the hyper-hash corner if T-015-P finds it.
- **D-23** unchanged (single log; `F_FULLFSYNC`; segments; validate-before-log). **Enforcement of the log bound:** when the log exceeds the bound, a checkpoint is forced and the writer blocks (backpressure) until it completes.
- **D-26** `NeedsReopen` is entered only after an apply retry fails once snapshots have drained; recovery memory check and read-only recovery mode as in v4. Orphan GC on open.
- **D-28, D-31** unchanged.
- **Effort v0→v1: ≈ 55–66 focused weeks** (v4's 51–61 + 3–4 for the Δ-aware set-operator rework acknowledged in C-10).

---

## Q. Open decisions (owner)
- **Q-01** Licence — **decided 2026-09-20: Apache-2.0 + CLA. See D-02'.**
- **Q-02** Workload — answered by P-005.
- **Q-04** Membership ordinals; **Q-05** schema; **Q-06** v2 language; **Q-07** platforms — unchanged assumptions.
- **Q-08** Audience — Python first (answer from the previous discussion: Node second via napi-rs if pull; WASM only as a different, pure-Rust project).

## Risks
1. **P fails criterion 4** (value is mostly `vxm`): the right engine is pure Rust; this plan is rewritten, cost bounded to P.
2. **Hyper-hash on read-only inputs** (T-015-P): disable or mutex; small either way.
3. **Memory model** (published by T-085); **packaging** (T-017, S-01); **gather-bound simple queries** (reported, not hidden).
4. **No users**: stop at P.
