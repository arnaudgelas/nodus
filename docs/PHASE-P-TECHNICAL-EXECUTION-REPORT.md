# Phase P — technical execution report (partial)

**Date:** 2026-09-20. **Branch:** `phase-p-prototype` (uncommitted working tree).
**Scope:** the four *technically executable* Phase P work items from `docs/PLAN.md` Part 0
— P-002/P-003 (data model + operators), P-004's four experiments (S-02, S-03, S-05,
S-04-lite), T-015-P (TSan harness), and a P-001 literature scan. Run by four agents against
real, installed software; every number below came from an actual timed run, not an estimate.

**Not done, and not attempted:** P-005 (≥5 external users) and Q-01 (the licence decision) are
excluded by construction — no agent can be an external practitioner or make the owner's licence
call, and simulating either would produce a fraudulent validation record.

---

## 1. What was built and verified

| Deliverable | Location | Verified independently |
|---|---|---|
| Data model + operators (P-002/P-003) | `prototype/nodus_proto/` | Reran `pytest prototype/tests -q` myself: **32 passed**. |
| Golden queries incl. role intersection & co-membership guard | `prototype/tests/` | Included in the 32. |
| Benchmarks (S-02/S-03/S-05/S-04-lite) | `prototype/experiments/` | Confirmed 4 scripts + 4 result CSVs + `DECISION-RECORDS.md` exist with real timings. |
| T-015-P TSan harness | `harness/t015p/` | Confirmed logs contain no `WARNING: ThreadSanitizer` / data-race string; binary builds. |

All work is on an isolated branch (`phase-p-prototype`) and **nothing has been committed**.

---

## 2. Decision records

### D-06 / S-05 — binary edge representation: **no winner, do not delete `Identified`**

`Identified` (adjacency + tag-bit side tables) was 4–9× faster on traversal in 3 of 4
datasets; 2-role incidence was 1.3–2× faster on gather with flatter, more predictable memory
regardless of multi-edge density. **This contradicts the plan's framing** that S-05 "may
replace `Identified`" — the prototype data gives no clean reason to remove it. If forced to
pick a single representation today, incidence-only is the safer default (predictable memory),
but not with high confidence.

### D-08 / S-03 — transposes: **lazy confirmed, as designed**

`NONE` (descriptor-transposed queries, no cache) was 55–135× slower on reverse traversal than
a cached transpose. Lazy and eager had identical steady-state query cost; lazy simply defers
the rebuild to the first reverse query instead of paying it on every write batch, and rebuild
cost tracked total `nnz`, not batch size. **The plan's D-08 preference is supported without
qualification.**

### D-10 / S-02 — dimension policy: **inconclusive at this scale, and one result cuts against the plan's default**

Insert throughput was a statistical tie. Candidate B (doubling capacity) was **faster on
traversal (2–24× on `vxm`, ~2× on `mxm` chains) and used ~30% less memory** than candidate A
(fixed 2³¹−1 hypersparse) at 5k–100k vertices, because it stays in SuiteSparse's plain
`sparse` format instead of being forced into `hypersparse`. Doubling events cost
sub-millisecond at this scale — nowhere near the plan's cited 10–25 s/10⁸-edges stop-the-world
figure, so this run neither confirms nor refutes that claim. 32-bit index retention holds for
both. **This is a real, if scale-limited, disconfirming result for D-10's stated preference**
for candidate A; the crossover point where hypersparse's O(nvec) advantage should start
winning was evidently not reached. Needs a 10⁷–10⁸-vertex run (Rust-scale, per the plan's own
framing) before D-10 can be considered validated rather than assumed.

### D-16 / S-04-lite — v1 fold-policy viability: **O(nnz) supported for hypersparse — a problem for D-16 as stated**

Wait cost tracks total `nnz` after merge (log-log slope 0.77–0.91 vs `nnz`; roughly flat vs
`k` until `k` approaches baseline `nnz`, then rises) for **hypersparse** matrices — the
default format under D-10. For `sparse`, measurements (0.9–1.9 ms) were dominated by
fixed per-call overhead; the experiment cannot distinguish O(k) from O(nnz) there at this
scale. **This is the most consequential finding of the run**: D-16's `Base+Δ` fold policy
assumes folding a small delta into a large, mostly-static `Base` is cheap in `k`. The
measured O(nnz) behavior for hypersparse says a fold's cost scales with the *whole relation*,
not the delta — close to the worst case the plan's own risk note already flagged
("`GrB_wait`'s merge cost … is undocumented"). This doesn't kill D-16 (a 3–4× wait every N
writes can still be amortized), but it means the "fold in place when unreferenced" story in
`docs/design/06-concurrency-v1.md` §2 needs a real cost model, not an assumption, before v1 is
designed further. A 10⁶–10⁸-`nnz` sweep is needed to get a usable slope for `sparse`.

### D-32'' / D-33'' / T-015-P — read-only container mechanism: **confirmed sound; doc wording needs a correction**

Zero TSan warnings across sparse/hypersparse × 4/8/16 threads × hash-enabled/disabled ×
{`extractElement`, `mxv`, `vxm`, `mxm`, transpose, row iteration, `extractTuples`} on a
published read-only matrix, including 5 repeats of the highest-risk configuration.
`setElement` and `GxB_unpack_HyperHash` both correctly return `GxB_OUTPUT_IS_READONLY`
against a read-only object — the guard covers hash-detachment, not just obvious mutators.

Two corrections to `docs/design/03-topology-storage.md`, found by reading the actual 10.5.1
header rather than assuming the plan's prose is literally the API:
- `GxB_IS_READONLY` is **not** a `GxB_Container` struct field — it's the `handling`
  parameter of `GxB_Vector_load`/`GxB_Vector_unload`.
- `GxB_HYPER_HASH` is reachable only through the `GrB_Scalar` overload of `GrB_set`/`GrB_get`,
  not a plain `int32_t` field.

Substantive finding: the hyper-hash **is** built eagerly on the owned matrix right after
`wait(MATERIALIZE)`, but D-33'' only carries `Ap/Ah/Ai/Ax` across publication — so the
republished read-only matrix starts with **no hash**, mechanically confirming the lazy-rebuild
scenario D-32'' worried about. No race was observed stressing exactly that path, but the one
introspection call (`GxB_unpack_HyperHash`) is itself refused as a mutation on a read-only
object, so a clean TSan run here is "no race observed under stress," not proof of absence.
**Recommendation (matches the harness agent's): keep D-32''s conservative pre-build-or-disable
policy; do not rely on an unverified internal guarantee. No trigger for the v1 reader-mutex
fallback.**

### Facts §0 / Part 0 stack — **correction: `python-graphblas` cannot reach GraphBLAS 10.x**

Confirmed independently twice (by the model-building agent and while setting up the
environment): `python-graphblas` 2025.2.0 hard-pins `suitesparse-graphblas<10,>=7.4.0.0`. The
installed Python prototype runs on **SuiteSparse:GraphBLAS 9.4.5**, not 10.5.1 as `PLAN.md`
§0's Facts table states for "Phase P can run the load-bearing experiments without Rust." This
doesn't invalidate S-02/S-03/S-05/S-04-lite (ordinary matrix ops, version-independent), and
it's *why* T-015-P was already correctly scoped as a separate C harness rather than a Python
one — but the Facts table's wording should be corrected to say the Python prototype targets
9.4.5, with 10.5.1 reserved for the C harness and, eventually, the Rust engine.

## 3. What this means for `docs/PLAN.md` and `docs/design/`

Nothing here changes a decision on its own — that's not this report's job, and PLAN.md remains
authoritative. But three things are now evidenced findings, not just review commentary, and
should inform the next plan revision or the real (non-agent) continuation of Phase P:

1. **D-10's preference for fixed hypersparse over doubling is not yet supported by data** —
   the one prototype run available shows the opposite at small scale. This is squarely what
   S-02 exists to resolve, and it isn't resolved yet.
2. **D-16 (v1 fold policy) has a real, measured problem to design around** for hypersparse
   relations, not just an "undocumented cost" to flag.
3. **`docs/design/03-topology-storage.md`'s API description of `GxB_IS_READONLY`/
   `GxB_HYPER_HASH` should be corrected** to match the real 10.5.1 header (locations noted
   above); the mechanism itself needs no design change.

## 4. What Phase P still needs before v0 can be funded

- P-005: real external users — cannot be simulated, full stop.
- Q-01: the licence decision — owner's call.
- S-02 and S-04-lite re-run at 10⁶–10⁸ scale (Rust or a larger Python run) before their
  results can be trusted at the scale v0 actually targets.
