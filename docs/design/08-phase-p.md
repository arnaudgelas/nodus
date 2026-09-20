# 08 — Phase P: prototype and decision records

Phase P is the answer to review 4's central charge: "v0 is a database calling itself an
experiment". The hypothesis — *role-typed hypergraphs plus semiring algebra have users*
— is tested for 10–12 weeks in Python before any Rust kernel code, and every experiment
that could change the v0 architecture runs there, because `python-graphblas`
(Apache-2.0) exposes the full SuiteSparse API including containers, sparsity control,
and contexts.

Prototype code is throwaway. **Decision records are permanent inputs to v0.**

## 1. Stack

`python-graphblas` over `suitesparse-graphblas` wheels · HyperNetX / XGI for
comparison · HIF loaders · SciPy · pandas for gather output · a small C harness (TSan)
for T-015-P.

## 2. Work items

| Id | Weeks | What | Decides |
|---|---|---|---|
| **P-002** | 2 | Data model prototype: `H_{T,r}` incidence per (type, role), generation ids, labels as vectors; binary edges **both ways** (adjacency `UINT64` + tag-bit side table, and 2-role incidence) side by side | S-05 candidates |
| **P-003** | 2 | Operators: `incident`, `members`, `hyper_expand`, frontier co-membership, guarded matrix co-membership, `Reach` with D-29'' semantics, predicate masks, gather to pandas; golden queries incl. role intersection | operator semantics |
| **P-004** | 3 | Experiments (below) | S-02, S-03, S-05, S-04-lite, T-015-P, value split |
| **P-005** | 2–3 | ≥ 5 external users (hypergraph/network-science or knowledge-graph practitioners) run it on their data; structured interviews | exit 1, 5; Q-02, Q-08 |
| **P-006** | 1 | Report: go/no-go with decision records | funding v0 |

## 3. Experiments (P-004) and what each one fixes in the design

| Experiment | Question | Measured | Fixes |
|---|---|---|---|
| **S-02** | Fixed 2³¹−1 hypersparse vs doubling capacity | traversal (`vxm` on sparse frontiers, `mxm` chains), insert throughput, memory, `GxB_SPARSITY_STATUS` observed | D-10 ([02](02-data-model.md) §2) |
| **S-03** | Transposes eager / lazy / none, adjacency and incidence | traversal both directions, memory, invalidation cost | D-08 ([03](03-topology-storage.md) §5) |
| **S-05** | Binary edges as `Identified` adjacency + side tables vs incidence-only | memory, traversal, gather | D-06 ([02](02-data-model.md) §3); may delete the side tables and T-021's `Identified` path |
| **S-04-lite** | `GrB_wait` cost vs `k` pending and `nnz`, sparse vs hypersparse | wait curves | whether v1's fold policy (D-16) is viable at all |
| **T-015-P** | C harness: load read-only arrays; run every op we use from N threads under TSan, sparse and hypersparse, `GxB_HYPER_HASH` disabled and enabled; confirm `GxB_OUTPUT_IS_READONLY` on mutation attempts | data races, hyper-hash build on read-only input | D-32'', D-33'' ([03](03-topology-storage.md) §1, §4); v1 D-17 fallback |
| **Value split** | For each golden query and analytic, time in `mxm` / masked ops / LAGraph vs plain `vxm` | fraction per query class | **exit criterion 4** — whether SuiteSparse is the right engine |

## 4. Exit criteria for funding v0 (all required)

1. **Users**: ≥ 3 of 5 say the hypergraph-role model expresses something they cannot do
   today, *on their data*.
2. **Representation decided**: S-05, S-02, S-03 have numbers; T-015-P is clean (or the
   per-relation mutex fallback is chosen knowingly).
4. **Engine choice justified**: ≥ 30 % of prototype query/analytics time is in
   `mxm`/masked/LAGraph work. Below that, the recommendation is a **pure-Rust `vxm`
   kernel (WASM-able)**, not SuiteSparse, and the plan is rewritten.
5. **Workload known**: users' mutation patterns (batched vs OLTP; single- vs multi-user;
   durability needs) are recorded, so v0's API is designed against evidence.

Failure on criterion 1 stops the project at a published prototype; the cost is bounded
to P. Failure on criterion 4 keeps the *data model* and *operator semantics* (they are
engine-independent) and replaces the compute layer.

## 5. What v0 inherits from P

- Decision records for D-06, D-08, D-10, D-32'' (each with the measured numbers).
- The golden query set with reference answers and time splits.
- Operator semantics (`Reach`, co-membership guard, role intersection) validated against
  HyperNetX/XGI on the same datasets.
- Interview findings that set v0's mutation API shape and decide whether indexes
  (T-032) enter v0.
- Removed from the v0 task list because P did them: S-02, S-03, S-05, T-006 (→ P-001);
  T-015 shrinks to a 0.5-week Rust-side TSan re-run.
