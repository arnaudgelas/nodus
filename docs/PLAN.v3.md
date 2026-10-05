# nodus — Plan: an embedded graph/hypergraph engine on SuiteSparse:GraphBLAS

> **Superseded plan version.** Task lines carry `[superseded definition; in force: <ID> <status>]`: the status shown is that of the definition currently in force (see `PLAN.md` and `PLAN.v4.md`), audited 2026-10-05. Evidence is in [`PLAN-STATUS.md`](PLAN-STATUS.md). The plan text itself is unchanged.

Status: **draft v3 (2026-09-19)**. History: `docs/PLAN.v1.md` (initial),
`docs/PLAN.v2.md` (after review 1). v3 responds to review 2 (§B) and reverses two v2
decisions (durability substrate, binding-preserving execution). Input: `guidelines.md`
(advisory; corrections in §1).

Principle kept, boundary sharpened: **GraphBLAS executes set-valued frontier algebra
and batched adjacency access over immutable, materialised matrices. Rust owns
identity, bindings, joins, properties, mutation, durability.** Review 2 is right that
binding-preserving pattern matching is relational work; it is wrong that this makes
GraphBLAS "a costly dot-product subroutine" — see B.2 and B.5.

---

## B. Response to review 2

| # | Claim | Verdict | Effect |
|---|---|---|---|
| B.1 | Row-chunked `vxm` is a reduction, not a concatenation. | **ACCEPT — v2 was wrong.** For `A = [A₁; A₂]` (row blocks), `xA = x₁A₁ ⊕ x₂A₂`: one `eWiseAdd` per block. Concatenation holds for **column** blocks `A = [A₁ | A₂]`: `xA = [xA₁ | xA₂]`. | D-16'' rewrites option (d): column-blocked by target range (concatenate on `vxm`, reduce on `mxv`), or row-blocked with an OR-reduce whose cost is Σ nnz of partial results — not "throughput destruction", but real overhead. More importantly (d) is now gated on **first measuring whether `GrB_wait` is O(nnz) or O(touched rows)** and on the new in-place fold rule (fold in place when no snapshot references the matrix — `Arc::get_mut`). Chunking is a last resort, not a plan. |
| B.2 | Binding matrix `F × A` "corrupts pattern semantics", cannot fan out, 10⁴–10⁵× slower than an index-nested-loop join. | **PARTIAL.** Semantics: a row of `F` with one nonzero at the bound vertex yields that vertex's neighbours — no corruption. Fan-out: correct — each output entry is a *new* binding, so every hop that must keep bindings needs an unroll (tuples → new index list), which is exactly what a relational pipeline materialises anyway. The 10⁴× figure is invented: `F × A` with one-nonzero rows *is* a batched row gather, better expressed as `GrB_extract C = A(I, :)` with a duplicate-bearing index list `I` (optimised in 10.3.0 for large `I`). | D-28'' (= reviewer's Option 1A, adapted): **binding-preserving pattern matching is a Rust relational pipeline** (morsel-driven, vectorised, hash joins, later WCOJ if needed). GraphBLAS is used inside it for (i) batched adjacency access `A(I,:)`, (ii) set-frontier sub-plans (reachability, variable-length, hyper co-membership, masks from predicates), (iii) analytics. Two conversion operators: `Collect` (rows → mask) and `Bind` (set → rows). Binding matrices are dropped. |
| B.3 | `GxB_Context` is a placebo; `const GrB_Matrix` has lazily-built state (`A->Y` hyper-hash), conformance, loggers; `dup` fallback costs 128 ms/commit and 50 GB. | **PARTIAL, with documented evidence now in hand.** The User Guide (GrB_init section) states: *"Multiple user threads can use the same matrices or vectors as inputs to GraphBLAS operations or methods, but only if they have no pending operations (use GrB_wait first)."* `GrB_MATERIALIZE`: *"afterwards different user threads may simultaneously call GraphBLAS operations that use the matrix C as an input parameter."* Iterators: *"Multiple iterators can be used on a single matrix or vector, even in parallel by multiple user threads."* Contexts control threads per user thread (their purpose), not safety — nobody claimed otherwise. The hyper-hash **is** a documented gap: it is built "when needed" and nothing says `GrB_wait` builds it. | D-17'': snapshot objects are materialised **and held non-hypersparse** (`GxB_HYPER_SWITCH = GxB_NEVER_HYPER` per snapshot matrix; dimensions are ≈ capacity so sparse CSR is the natural format and `A->Y` never exists). T-015 also reads `GB_wait.c`/`GB_hyper_hash_build.c` (Apache-2.0, readable) to confirm. Fallback if T-015 still fails: **per-relation `RwLock`** (readers shared, fold exclusive), not `dup`. `dup` remains only for pinning a matrix into a long-running analytics job. |
| B.4 | redb + C-memory topology is split-brain; 512 KB write amplification per property; serialize needs 2–3 GB contiguous; recovery takes minutes, not "sub-second". | **ACCEPT (write amplification, serialize buffer); REJECT (poisoning, sub-second strawman).** Commit order was log-first, so a fold failure never loses data — but v2 did not say what happens next. 2¹⁶-value chunks as KV values were a mistake. Nobody claimed sub-second open for 10⁸ edges. | D-23'' **reverts to a single append-only log** (reviewer's Option 2A): every mutation — topology *and* properties — is a log record; columns and matrices are **checkpoint-only** (never updated in place on disk), so write amplification per commit is the record size. Checkpoints stream from `GxB_Container` views through zstd — no `GxB_Matrix_serialize`, no large buffer, no dependence on the GraphBLAS blob format (D-25 wanted that anyway). Failure handling (D-26''): log fsync → in-memory apply; if apply fails (OOM), the database enters `NeedsReopen` (reads continue on the last snapshot, writes refused) and recovery replays the log. Open-time target: checkpoint load at disk bandwidth + replay of a log bounded by the checkpoint policy (log ≤ 10 % of checkpoint size). |
| B.5 | Gather is > 98 % of query time (200 µs traversal vs 18.5 ms gather for 50 000 slots × 4 properties); GraphBLAS gives "zero benefit". | **PARTIAL.** GraphBLAS results are index-sorted, so gathers are monotone sweeps, not random DRAM stalls; 50 000 × 4 sequential-ish loads is ≈ 1–3 ms, not 18.5. And a row store pays the same gather. Where the review is right: for 1-hop-plus-properties, gather dominates in *every* engine and GraphBLAS buys nothing there. It buys a lot for k-hop, variable-length, co-membership, and global analytics — which is the workload the engine is for (Q-02). | T-026 unchanged; T-062 gains "filter before expand" as a mandatory rule; the benchmark suite (T-085') reports traversal and gather separately so the claim is measured, not argued. |
| B.6 | 115–175 focused weeks = 3.5–5.2 calendar years solo; v0 has no market; Kùzu exists. | **PARTIAL.** The arithmetic is right for a solo engineer; the plan already says v1 is a multi-person-year commitment and only v0 is committed. Fact check: **Kùzu upstream was archived on 2025-10-10** (Apple acquired Kùzu Inc.); MIT forks exist (LadybugDB, Vela, Bighorn). So the incumbent is orphaned *and* forkable — competing with it on LPG/Cypher features is pointless, and that was never the plan. petgraph is not a database. | Strategy in §C: v0 is scoped as an **analytical hypergraph engine with save/load and Python bindings** (Python moves into v0), because that is the only differentiated, reachable increment. Durable transactions are decided after v0 on evidence. |

**Decisions the review demanded, answered:**
1. Binding matrices / row-chunking → **1A adapted**: relational join pipeline in Rust; GraphBLAS for batched adjacency and set algebra. Row-chunking demoted to a gated last resort with corrected algebra.
2. Durability → **2A**: one append-only log, checkpoint-only columns and matrices, streaming checkpoints. redb removed.

---

## A. Response to review 1 (condensed; full table in `docs/PLAN.v2.md` §A)

---

## C. Strategy and scope

**What nodus is:** an embeddable, permissively-licensable engine whose data model is a
property graph *and* a role-typed hypergraph, whose execution model is sparse linear
algebra (SuiteSparse:GraphBLAS) for set-valued traversal and analytics, and whose
persistence is memory-resident with durable checkpoints/log.

If the owner's actual goal is a Cypher LPG database, the honest advice is: fork LadybugDB, do not
build this.

**Increments:**
- **v0 — analytical hypergraph engine** (committed): in-memory; property graph + hypergraph with roles; single-threaded mutation API; save/load (checkpoint files); semiring-parametrised traversal; analytics (LAGraph-backed on live views + hypergraph-native); Rust API + **Python bindings** (PyO3, SciPy/NumPy interop, HyperNetX/HIF import). No transactions, no log, no query language. *It is a library, not a database — stated plainly.*
- **v1 — durable database**: snapshot-isolated readers / single writer; append-only log; crash safety; relational pipeline + algebraic sub-plans; Rust query builder; CLI. Built only if v0 usage shows the mutation/durability need (Q-02 answered by evidence).
- **v2 — language**: GQL-flavoured subset + hyperedge patterns; path enumeration.

---

## 0. Facts (updated)

| Fact | Consequence |
|---|---|
| SuiteSparse:GraphBLAS 10.5.1 (2026-09-12), Apache-2.0. | Pin ≥ 10.5.1. |
| Published Rust bindings are CC BY-NC 4.0. | Own `-sys` crate. |
| **User Guide:** shared read of inputs by multiple user threads is safe **only** after `GrB_wait(…, GrB_MATERIALIZE)`; iterators may run in parallel; user threads must never modify a shared object. `GxB_WILL_WAIT` is queryable. | D-14/D-17'' rest on a documented guarantee, not on hope; debug assertion uses `GxB_WILL_WAIT`. |
| Hyper-hash (`A->Y`) for hypersparse matrices is built lazily "when needed"; nothing documents that `wait` builds it. | Snapshot matrices are kept non-hypersparse (D-17''); source check in T-015. |
| `GxB_Context` (v8+): per-user-thread `NTHREADS`/`CHUNK`; engaged via thread-private state; does not control memory. | T-016 as planned. |
| 32-bit indices only when dimensions/nvals < 2³¹. | D-10'. |
| `GrB_extract C = A(I,J)` with large explicit `I` on large `A` optimised in 10.3.0. | Batched adjacency access for the relational pipeline (D-28''). |
| Kùzu upstream archived 2025-10-10 (Apple acquisition); MIT forks: LadybugDB, Vela, Bighorn. | §C positioning. |
| ISO GQL path modes: WALK (default), TRAIL, SIMPLE, ACYCLIC. | D-29'. |
| Pending tuples: unsorted list; `wait` sorts and merges; whether the merge is O(nnz) or O(touched vectors) is **not documented** → measure. | S-04'' first experiment. |

---

## 1. Corrections to `guidelines.md` (unchanged; see v1 §1)

---

## 2. Decisions of record

Unchanged from v2 unless marked (''). Full v2 text for unchanged items is in `docs/PLAN.v2.md`.

### 2.1 Licensing and build — unchanged (D-01, D-02, D-03', D-04').

### 2.2 Identity and topology — unchanged (D-05' generation ids + epoch retirement; D-06' `Structural`/`Identified` relations + S-05; D-08' lazy transposes; D-09 labels; D-10' capacity doubling).
- **D-32 (new)** Snapshot matrices are **sparse CSR, never hypersparse** (`GxB_HYPER_SWITCH = GxB_NEVER_HYPER`); writer-side deltas may be hypersparse. Rationale: eliminates lazily-built `A->Y` on shared inputs; dimension ≈ capacity makes sparse the natural format; incidence matrices `V × E_T` pay one `Ap` entry per vertex row (4–8 B), accepted.

### 2.3 Hypergraph model — unchanged (D-11, D-12, D-13).

### 2.4 Concurrency and transactions
- **D-14, D-15** unchanged.
- **D-16''** Fold policy, corrected and re-ordered:
  1. **Measure first** (S-04''): `GrB_wait` cost vs `k` pending and `nnz`, and `Δ⁺`-composed reads vs folded reads.
  2. **In-place fold when unreferenced**: the writer folds `Δ` into `Base` in place if no snapshot holds it (`Arc::get_mut`), else into a copy. With short-lived readers this makes most folds copy-free.
  3. Δ⁺ composes for idempotent ⊕; Δ⁻ handled by column-restricted recheck (v2 text) or eager fold; non-idempotent semirings run on folded `Base`.
  4. Fold trigger: `|Δ| > θ_R` or deletion-heavy read.
  5. **(d) blocked relations — last resort**, gated on (1) showing O(nnz) folds: **column blocks** by target range (`vxm` concatenates; `mxv` OR-reduces) or row blocks (the dual). Reduction cost is Σ nnz of partial results. Not scheduled unless S-04'' demands it.
- **D-17''** Every snapshot object: `GrB_wait(MATERIALIZE)`, non-hypersparse (D-32), `GxB_WILL_WAIT == false` asserted in debug builds. Fallback if T-015 finds shared-read races anyway: per-relation `RwLock` (readers shared; fold exclusive). `dup` only to pin a matrix for a long analytics job.
- **D-18'** unchanged (`GxB_Context` per thread, global budget).

### 2.5 Properties — unchanged (D-19' widening/`Any`/staged import; D-20; D-21' small-frontier fast path; D-22).

### 2.6 Durability (reversed from v2)
- **D-23''** **One append-only log** (own format: length-prefixed records, CRC32C, `Begin/Commit` framing, fsync or group commit). Every mutation — vertices, edges, hyperedges, memberships, properties, catalog — is a log record. **Columns and matrices are checkpoint-only**: never updated in place on disk.
- **D-24''** Checkpoints: `snap/NNNN/` containing per-relation matrix files streamed from `GxB_Container` views (index arrays + values, zstd-framed), column chunk files, generation vectors, catalog; `MANIFEST` atomic rename; taken from a read snapshot; peak memory = one container view (zero-copy) + stream buffer.
- **D-25''** The GraphBLAS serialized-blob format is not used; our checkpoint format is documented (`docs/format.md`) and versioned.
- **D-26''** Recovery: `MANIFEST` → load checkpoint (container load, memcpy-speed) → replay log (batched `setElement` + one `wait` per matrix, or append-to-container + rebuild — T-052 measures) → indexes → invariants. Commit failure semantics: log fsync succeeds → mutation is durable; in-memory apply fails → database enters `NeedsReopen` (reads on last snapshot continue; writes refused); reopen replays. Checkpoint policy keeps the log ≤ 10 % of checkpoint size (configurable) to bound open time.

### 2.7 Query execution (reversed from v2)
- **D-27** unchanged (v1 Rust builder over a logical IR).
- **D-28''** Two executors, one plan:
  - **Relational pipeline (Rust)**: morsel-driven, vectorised (batches of ≈ 1 024 rows, typed columns, selection vectors). Operators: `LabelScan`, `IndexLookup`, `Filter`, `ExpandRows` (batched adjacency via `GrB_extract A(I,:)` with duplicate indices, then unroll into (row, neighbour) pairs; falls back to direct row iteration for small `I`), `HashJoin`, `Project`, `Aggregate`, `Limit`, `Gather` (T-026).
  - **Algebraic sub-plans (GraphBLAS)**: `SetExpand` (`vxm`/`mxv`), `Reach` (variable-length, WALK semantics), `HyperExpand`, `CoMembership`, `MaskedMxM` for set-valued cyclic patterns, masks from predicates, analytics.
  - Bridges: `Collect(rows → mask)` and `Bind(set → rows)`. The planner keeps a variable *unbound* (set-valued) as long as it is not returned, filtered on a per-row basis, or joined; only then does it `Bind`.
  - Rule: a pattern whose every variable must be bound (`MATCH (a)-[]->(b)-[]->(c) RETURN a,b,c`) is executed entirely in the relational pipeline; GraphBLAS then contributes batched adjacency access only. That is acceptable and stated.
- **D-29'** unchanged (reachability semantics = GQL WALK; enumeration v2).
- **D-31** unchanged (GQL-flavoured subset in v2).

### Open decisions
- **Q-01** licence · **Q-02** workload (now answered *by v0 usage*, not by assumption) · **Q-04** membership ordinals · **Q-05** schema · **Q-06** language surface · **Q-07** platforms · **Q-08** audience — v3 assumes **analytics users first (Python in v0)**; overrule if the audience is Rust application developers.

---

## 3. Workstreams and tasks (deltas from v2; unchanged tasks listed by id only)

Effort in focused weeks (ranges). Unchanged tasks keep their v2 definitions.

### WS0 — Repository and policy (7–9 w): T-001, T-002, T-003, T-004, T-005, T-006 unchanged.

### WS1 — GraphBLAS FFI (15–19 w)
- T-010–T-014, T-016, T-017, T-018, S-01 unchanged.
- **T-015''** `[superseded definition; in force: T-015 DONE]` Shared-read gate, extended: (a) read `GB_wait.c` / `GB_hyper_hash_build.c` and every kernel entry we use to confirm no input mutation after MATERIALIZE on non-hypersparse inputs; (b) TSan/ASan test with N readers × (all ops, iterators, `extract`) on one materialised sparse matrix; (c) the same test on a hypersparse matrix to document the `A->Y` hazard explicitly · 1.5 · T-013 · gate for D-14; fallback = per-relation `RwLock`.

### WS2 — In-memory kernel (19–25 w)
- T-020', S-02', S-03', S-05, T-021'–T-027 unchanged.
- **T-028 `[superseded definition; in force: T-028 SUPERSEDED]` (new)** Sparsity control per object (`GxB_HYPER_SWITCH`, `GxB_SPARSITY_CONTROL`) in the safe wrapper; snapshot publication forces D-32 · 0.5 · T-013.
- **T-029 `[superseded definition; in force: T-029 DONE]` (new)** Batched adjacency access: `ExpandRows` primitive = `GrB_extract A(I,:)` with duplicate `I` + unroll to (row, nbr) pairs; direct-iteration fallback for small `I`; benchmark vs naive per-row iteration at |I| ∈ {1, 10², 10⁴, 10⁶} · 1.5 · T-021', T-014.

### WS3 — Properties (7–9 w): T-030–T-033' unchanged.

### WS4 — Transactions (13–17 w)
- **S-04''** `[superseded definition; in force: S-04 SUPERSEDED]` Fold policy, re-ordered: (1) `GrB_wait` cost curve vs `k` and `nnz` (sparse and hypersparse delta); (2) in-place vs copy fold rate under realistic reader lifetimes; (3) Δ⁺-composed reads; (4) Δ⁻ recheck; (5) only if (1) is O(nnz): column-blocked prototype with corrected concat/reduce algebra · 3 · T-021', T-024 · decision record with curves.
- T-040, T-041, T-043, T-044 unchanged.
- **T-042''** `[superseded definition; in force: T-042 DONE]` Commit pipeline: log append + fsync (group commit optional) → apply to writer copies → fold per policy → publish; `NeedsReopen` state on apply failure · 2 · T-041, T-050''.

### WS5 — Durability (9–11 w, own log again)
- **T-050''** `[superseded definition; in force: T-050 DONE]` Append-only log: record encoding, CRC32C, framing, torn-write detection, fsync/group commit; decoder fuzzed; property test: any prefix replays to a prefix of committed txns · 2.5 · T-030.
- **T-051''** `[superseded definition; in force: T-051 PARTIAL]` Streaming checkpoint writer from container views + column chunks + generations + catalog; `MANIFEST`; peak-memory test (≤ container view + 64 MB) · 2.5 · T-040, T-014.
- **T-052''** `[superseded definition; in force: T-052 PARTIAL]` Recovery + replay strategy measurement (batched `setElement`+`wait` vs container append+rebuild) at 10⁷ and 10⁸ edges; open-time model published · 2 · T-050'', T-051'', T-025.
- T-053, T-054 unchanged.

### WS6 — Query execution (20–27 w, up from v2)
- T-060 unchanged.
- **T-061''** `[superseded definition; in force: T-061 PARTIAL]` Relational pipeline: morsel-driven vectorised executor (batches, selection vectors), `LabelScan`, `IndexLookup`, `Filter`, `ExpandRows` (T-029), `HashJoin`, `Project`, `Aggregate`, `Limit`, `Gather` · 6–8 · T-029, T-031, T-040, T-026.
- **T-062''** `[superseded definition; in force: T-062 PARTIAL]` Planner: filter-before-expand (mandatory), start-side selection, **bound/unbound variable analysis** deciding `Collect`/`Bind` placement, transpose use, semiring choice · 4 · T-060, T-061'', T-068.
- T-063', T-064, T-067 unchanged.
- **T-066''** `[superseded definition; in force: T-066 PARTIAL]` Algebraic sub-plan operators: `SetExpand`, `Reach`, `HyperExpand`, `CoMembership`, `MaskedMxM` (set-valued cyclic patterns), `Collect`, `Bind` · 2 · T-024, T-061''.
- **T-068 `[superseded definition; in force: T-068 PARTIAL]` (new)** Golden semantics suite: 30 patterns with hand-derived answers covering bound/unbound mixes, multi-edges, hyperedges, WALK-mode reachability; both executors must agree where both apply · 1.5 · T-061'', T-066''.

### WS7 — Algorithms (6–8 w): T-070', T-071, T-072 unchanged.

### WS8 — Verification & validation (14–18 w)
- T-080, T-082, T-084, T-086, T-087 unchanged.
- **T-081''** `[superseded definition; in force: T-081 PARTIAL]` Crash injection at log append/fsync, checkpoint file writes, `MANIFEST` rename · 2–3 · T-042'', T-052''.
- **T-083''** `[superseded definition; in force: T-083 DONE]` Fuzzing: log decoder, checkpoint loader, container-view files · 1.5 · T-050'', T-051''.
- **T-085''** `[superseded definition; in force: T-085 PARTIAL]` Benchmarks + published memory model + **traversal/gather split** reported per query class (1-hop+props, 3-hop, variable-length, co-membership, PageRank) · 2.5 · T-070', T-042'', T-052''.

### WS9 — API, CLI, bindings, docs (10–13 w)
- T-090, T-091, T-092', T-093 unchanged.
- **T-094''** `[superseded definition; in force: T-094 PARTIAL]` Python bindings **in v0**: PyO3/maturin; open/save/load; CRUD; traversal and hypergraph operators; analytics; zero-copy export of relation/incidence matrices to SciPy CSR; HIF and HyperNetX import · 3–4 · T-090 (v0 subset).

### v2: T-100–T-105 unchanged.

---

## 4. Milestones and effort

| Milestone | Contents | Focused weeks | Exit criteria |
|---|---|---|---|
| **M0 Foundation** | WS0, WS1 | 22–28 | FFI on all targets; **T-015'' gate passed** (or `RwLock` fallback chosen); contexts budgeted; packaging verified; JIT-off audit clean; licence gate. |
| **M1 Kernel** | S-02', S-03', S-05, T-020'–T-029, T-030, T-080, T-082, T-005 | 26–33 | Oracle tests (50 seeds); BFS = LAGraph; gather and batched-adjacency benchmarks published; decision records. |
| **v0 — analytical hypergraph engine** | M0 + M1 + T-051'' (save) + T-052'' (load, no log) + T-070'/T-071/T-072 + T-094'' + T-093 (subset) | **≈ 62–80 total** (≈ 1.3–1.6 years solo; ≈ 6–8 months for three) | Load real graph + hypergraph datasets from Python or Rust; mutate; save/load; run traversal, co-membership, analytics; SciPy interop. Publish the memory model. **Decision point for v1.** |
| **M2 Transactions** | T-031–T-033', S-04'', T-040–T-044, T-084 | 20–26 | TSan-clean; fold policy chosen from measured curves; slot reclamation proven. |
| **M3 Durable** | T-050''–T-054, T-081'', T-083'' | 12–15 | Crash-injection matrix green; open-time model published. |
| **M4 Query + API** | WS6, T-085'', T-086, T-087, T-090–T-092' | 32–42 | Golden semantics suite; both executors agree; traversal/gather split published; no GraphBLAS leak. **= v1.** |
| **M5 Language** | T-100–T-105 | 12–18 | Guidelines' acceptance queries. |

**Totals:** v0 ≈ 62–80 focused weeks; v1 ≈ 130–190 focused weeks (≈ 3–4.5
person-years with 1.5× overhead). v0 is the only commitment. The review's arithmetic is
accepted; the conclusion ("death march") is not — a march is what you get when the whole
distance is committed up front, which this plan does not do.

Critical path to v0: T-010 → T-012 → T-013 → **T-015''** → T-021' → T-029/T-026 → S-05 → T-051''/T-052'' → T-094''.
Critical path v0→v1: **S-04''** → T-041 → T-042'' → T-050'' → T-081''; T-061'' in parallel.

Dependency graph: as in `docs/PLAN.v2.md` §4 with these edges changed: `T-050→T-042` (own log, not KV); `T-029→T-061`; `T-061→T-066`; `T-068→T-062`; `T-090→T-094` (v0 subset).

---

## 5. Risks (ranked)

1. **Shared-read safety** — now backed by the User Guide for materialised inputs, with the hyper-hash hazard removed by D-32; residual risk is undocumented kernel behaviour → T-015'' source audit; fallback `RwLock`.
2. **`GrB_wait` scaling** decides whether small-transaction workloads are viable at all (S-04''). If O(nnz) and blocking is required, v1's transaction layer grows by ≈ 6–8 weeks and planner complexity rises; the plan says "batched writes only" until then.
3. **v0 finds no users** — then v1 is not built; cost bounded to v0.
4. **Memory** (≈ 10 GB at 10M V / 100M E identified + transposes) — levers: structural relations, lazy transposes; measured in T-085''.
5. **Gather dominates simple queries** — expected; the engine's value is elsewhere; report it honestly.

---

## 6. What would change this plan

- **Q-08 = Rust application developers**: T-094'' leaves v0; a v0 Rust API + save/load ships instead; nothing else changes.
- **T-015 `[superseded definition; in force: T-015 DONE]`'' fails even on sparse inputs**: per-relation `RwLock`; fold latency becomes reader-visible; memory model unchanged.
- **S-04 `[superseded definition; in force: S-04 SUPERSEDED]`'' shows `GrB_wait` is O(touched rows)**: blocked relations are deleted from the plan entirely.
- **S-05 `[superseded definition; in force: S-05 DONE]` wins**: `Identified` relations become views over incidence; multi-edge tables deleted.
- **Owner wants Cypher/LPG first**: stop; fork LadybugDB.
