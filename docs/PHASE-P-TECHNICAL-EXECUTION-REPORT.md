# Phase P — technical execution report (partial)

**Date:** 2026-09-20, updated same day with a larger-scale follow-up for S-02/S-04-lite.
**Where the evidence lives:** this report and the full decision-record write-ups are on
`main` (`docs/phase-p-decision-records/`) as permanent artifacts; the throwaway code, raw
CSVs, and TSan logs that produced them are on `phase-p-prototype` only, per the plan's own
"throwaway code, decision records are permanent" framing (`docs/PLAN.md` Part 0 preamble).
**Scope:** the four *technically executable* Phase P work items from `docs/PLAN.md` Part 0
— P-002/P-003 (data model + operators), P-004's four experiments (S-02, S-03, S-05,
S-04-lite), T-015-P (TSan harness), and a P-001 literature scan. Run by five agent tasks
against real, installed software; every number below came from an actual timed run, not an
estimate.

**Not done, and not attempted:** P-005 (≥5 external users) and Q-01 (the licence decision) are
excluded by construction — no agent can be an external practitioner or make the owner's licence
call, and simulating either would produce a fraudulent validation record.

---

## 1. What was built and verified

| Deliverable | Decision record (on `main`) | Code / raw data (on `phase-p-prototype` only) | Verified independently |
|---|---|---|---|
| Data model + operators (P-002/P-003) | `docs/phase-p-decision-records/P002-P003-REPORT.md` | `prototype/nodus_proto/`, `prototype/tests/` | Reran `pytest prototype/tests -q` myself: **32 passed**, both before and after the S-0x follow-up changes. |
| Benchmarks (S-02/S-03/S-05/S-04-lite + larger-scale follow-up) | `docs/phase-p-decision-records/S-experiments-DECISION-RECORDS.md` | `prototype/experiments/` | Confirmed scripts + result CSVs (original and follow-up rows, both preserved) exist with real timings; read the full follow-up write-ups before summarizing below. |
| T-015-P TSan harness | `docs/phase-p-decision-records/T015P-REPORT.md` | `harness/t015p/` (binary/`.dSYM` gitignored, rebuild via `build.sh`) | Confirmed logs contain no `WARNING: ThreadSanitizer` / data-race string; binary builds. |

Both branches are committed. `main` holds the plan, design docs, and every decision record;
`phase-p-prototype` (branched from `main`) additionally holds the throwaway code and raw
data that produced them — nothing has been merged back, by design, so `main` stays free of
experimental Python/C.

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

### D-10 / S-02 — dimension policy: **disconfirmed at every scale reached, with a structural reason more scale won't fix it**

Small-scale run (5k–100k vertices): insert throughput a statistical tie; candidate B
(doubling capacity) faster on traversal (2–24× `vxm`, ~2× `mxm` chains) and ~30% less memory
than candidate A (fixed 2³¹−1 hypersparse).

**Follow-up at 1M–2M vertices (20–40× larger, largest clean run before real swapping began):**
B still wins decisively — `vxm` 1.2–1.7×, `mxm` chains 1.7–2.1×, ~35% less memory — essentially
the same ratios as the small run. The hypothesized crossover (hypersparse's O(nvec) advantage
overtaking `sparse`'s fast paths as scale grows) **did not appear**, and the reason is
structural, not a matter of trying yet another scale: candidate A's `sparsity_status` is
`hypersparse` at *every* scale tested, 5k through 2M, because SuiteSparse picks hypersparse
based on `nnz` relative to `nrows` — and A's `nrows` is pinned at ~2.1 billion by the fixed
dimension, regardless of how many vertices actually exist. Candidate B only becomes
hypersparse-eligible once its own (much smaller) doubled capacity is similarly huge relative to
its `nnz`, which never happens at reachable scale. **The crossover D-10's rationale expects
cannot be exercised by growing `|V|` on a single machine at all — it requires `|V|` itself to
approach the billions.** Doubling-event cost stays sub-millisecond throughout, nowhere near the
plan's cited 10–25 s/10⁸-edges figure, for the same structural reason (B's matrix, correctly
sized to actual `|V|`, is never the enormous thing that figure describes.) 32-bit index
retention holds for both, at every scale.

**Recommendation:** if D-10's case for candidate A is specifically "never resize as `|V|` grows
unboundedly," nothing here contradicts that (A never resizes, by construction). If it is also
"candidate A wins on current traversal/memory once graphs get large" — as the decision's own
framing implies — two runs 40× apart now say the opposite, with a mechanism for why. The plan's
D-10 write-up should separate these two claims rather than being validated by yet another
same-shape Python run; only a true Rust-scale (10⁸+) or genuinely different dimension-sizing
strategy could still vindicate the "wins on traversal" half.

### D-16 / S-04-lite — v1 fold-policy viability: **original finding retracted after a wider sweep; the real constraint is a k≈nnz threshold effect**

Small-scale run (5k/100k baseline `nnz`, `k` up to 10,000): apparent O(nnz) behavior for
hypersparse (log-log slope 0.77–0.91), `sparse` inconclusive (measurements dominated by fixed
per-call overhead).

**Follow-up at 1M–10M baseline `nnz` (100× larger) resolved `sparse` and reversed the
hypersparse reading.** Recomputed over the full four-point, 2000×-wide sweep (5k → 10M, not
just the original two points 20× apart): hypersparse's slope is **0.25–0.44**, clearly
sub-linear and far below O(nnz)=1.0 — the earlier 0.77–0.91 estimate was an artifact of too
narrow a range. `sparse` is now measurable too, and weakly sub-linear in the same range
(0.09–0.23). **This is a genuine retraction, not a refinement**: the original "O(nnz), a real
problem for D-16" headline does not hold up. What *does* reproduce at every scale tested, for
both formats: wait cost jumps 3–5× once pending `k` approaches roughly 10% or more of the
baseline `nnz` — this sweep wasn't fine-grained enough near that boundary to characterize its
exact shape, only that it exists and is real.

**Recommendation for D-16:** folding a small delta (`k` in the tens-to-thousands) into a much
larger base relation (`nnz` in the millions, i.e. `k` ≪ `nnz`) is cheaper than the original run
implied — single-digit milliseconds even at `nnz`=10⁷. The fold policy in
`docs/design/06-concurrency-v1.md` §2 does not need a fundamentally different cost model, but it
does need to keep unfolded deltas from growing to a large fraction of the base relation's size,
since that is reliably where cost jumps. The open item is narrower than before: characterize the
k≈nnz jump's exact shape, not "is `GrB_wait` O(k) or O(nnz)."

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

1. **D-10's preference for fixed hypersparse over doubling is disconfirmed at every scale
   reached (up to 2M vertices, 40× the initial run), with a structural explanation for why
   more same-shape testing won't resolve it** (candidate A's fixed dimension forces
   hypersparse regardless of realized `|V|`). The plan's D-10 write-up should separate "never
   resizes" from "wins on current traversal/memory" — only the first claim survives untouched.
2. **D-16 (v1 fold policy) does *not* have the O(nnz) problem the first-pass benchmark
   suggested** — a wider sweep retracted that reading. The real, reproduced constraint is
   narrower: a 3–5× cost jump once pending updates approach the base relation's size, not a
   fundamental cost-model problem.
3. **`docs/design/03-topology-storage.md`'s API description of `GxB_IS_READONLY`/
   `GxB_HYPER_HASH` should be corrected** to match the real 10.5.1 header (locations noted
   above); the mechanism itself needs no design change.

This list itself is a reminder of why Phase P exists before v0: the first S-04-lite pass would
have sent a mistaken "real problem" finding into v0's design if it had been trusted after one
run at one scale.

## 4. What Phase P still needs before v0 can be funded

- P-005: real external users — cannot be simulated, full stop.
- Q-01: the licence decision — owner's call.
- D-16's remaining open question (the exact shape of the k≈nnz cost jump) is narrow enough to
  leave for v1 design rather than blocking anything now.
- D-10 remains an open, evidence-contradicted assumption; resolving the "wins on traversal"
  half needs either true Rust/production scale or reconsidering the claim itself — not another
  same-shape Python run.
