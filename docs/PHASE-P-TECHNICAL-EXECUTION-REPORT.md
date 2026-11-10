# Phase P — technical execution report (partial)

> **Current refresh:** EP-04 replayed the historical value-split experiment on
> 2026-11-10 and corrected the WALK comparison. The fresh result and its limits
> are in [`evidence/EP04-PHASE-P-REFRESH.md`](evidence/EP04-PHASE-P-REFRESH.md).
> This report remains the historical Phase P record.

**Date:** 2026-09-20, updated same day with a larger-scale follow-up for S-02/S-04-lite,
then again with the P-004 value-split experiment (exit criterion 4) and the Q-01 licence
decision.
**Where the evidence lives:** this report and the full decision-record write-ups are on
`main` (`docs/phase-p-decision-records/`) as permanent artifacts; the throwaway code, raw
CSVs, and TSan logs that produced them are on `phase-p-prototype` only, per the plan's own
"throwaway code, decision records are permanent" framing (`docs/PLAN.md` Part 0 preamble).
**Scope:** the *technically executable* Phase P work items from `docs/PLAN.md` Part 0 —
P-002/P-003 (data model + operators), all five of P-004's experiments (S-02, S-03, S-05,
S-04-lite, and the value split), T-015-P (TSan harness), P-001's literature scan, and Q-01
(the licence decision — the one item below that genuinely was the owner's call, not an
agent's). Every number below came from an actual timed run, not an estimate.

**Not done, and not attempted:** P-005 (≥5 external users) is excluded by construction — no agent
can be an external practitioner, and simulating one would produce a fraudulent validation record.
**Exit criteria 1 and 5 (`docs/PLAN.md` Part 0) cannot be declared met from this report, full
stop** — both require P-005. Criteria 2 and 4 are addressed below; criterion 4 in particular was a
genuine gap for a while (see §2) and is now closed.

---

## 1. What was built and verified

| Deliverable | Decision record (on `main`) | Code / raw data (on `phase-p-prototype` only) | Verified independently |
|---|---|---|---|
| Data model + operators (P-002/P-003) | `docs/phase-p-decision-records/P002-P003-REPORT.md` | `prototype/nodus_proto/`, `prototype/tests/` | Reran `pytest prototype/tests -q` myself: **32 passed**, both before and after the S-0x follow-up changes. |
| Benchmarks (S-02/S-03/S-05/S-04-lite + larger-scale follow-up + value split) | `docs/phase-p-decision-records/S-experiments-DECISION-RECORDS.md` | `prototype/experiments/` (incl. `value_split.py`, `results/value_split.csv`) | Confirmed scripts + result CSVs exist with real timings; independently reran `pytest prototype/tests -q` in the agent's own isolated worktree after its changes: **32 passed**; independently read the CSV and decision-record text before summarizing below. |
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

### Exit criterion 4 / value split — **a real gap, closed: 43.6% clears the 30% threshold, with real caveats**

This experiment was **listed in the plan (P-004's "value split") but not actually run**
during the first pass through Phase P's technical work — a genuine gap I found by checking
the plan's own task list against what had actually been executed, not something flagged by
an agent. It matters more than most items here: exit criterion 4 is the one that decides
whether GraphBLAS is the right engine choice *at all* — below 30%, the plan's own text says
the recommendation becomes a pure-Rust `vxm` kernel instead.

Method: instrumented python-graphblas's shared lazy-evaluation hook
(`BaseExpression.new`, the single point every `mxm`/`vxm`/`mxv` call passes through before
materializing) to attribute wall-clock time by call type, with measured instrumentation
overhead of -4.5% (noise-level). Ran every one of the 18 golden queries in
`prototype/tests/` once each, on a scaled-up dataset (20,400 vertices, 156,616 edges).

**Result: mxm-family fraction of (mxm + vxm/mxv) attributed time = 43.6%** (6.54 ms mxm vs
8.47 ms vxm/mxv) — **clears** the plan's ≥30% threshold. All measured `mxm` time came from
just 2 of 18 queries — both guarded co-membership (`H Hᵀ`) forms, the only `Matrix.mxm` call
site anywhere in this codebase; every other operator, including multi-hop `hyper_expand` and
k-hop `Reach`, is built entirely from chained `vxm`/`mxv`.

**Caveats that keep this from being a closed question, stated as plainly as the headline
number:**
- This is a Python prototype's operator mix under Python/CFFI call overhead, not proof of
  what a native Rust/C workload's relative timing would show — removing that overhead could
  shrink the `vxm` bucket as much as the `mxm` bucket, not just one side.
- Queries were run **equal-weighted** (once each), not weighted by real usage frequency.
  The plan's own sequencing (P-004 before P-005) means real query-mix weights don't exist
  yet; once P-005 happens, this number should be re-checked against actual usage, not
  assumed to hold.
- Real LAGraph time is not measurable from Python at all; the guarded-`mxm` proxy used here
  is the closest reachable analogue, not LAGraph itself.
- A more conservative denominator (mxm time / *total* wall time across all queries,
  including non-GraphBLAS Python overhead) gives 7.9%, dominated by one outlier query whose
  cost is a pure-Python per-element loop with zero GraphBLAS calls — reported for
  transparency but correctly not treated as the headline number, since that loop isn't
  "vxm work" either.

**Recommendation: exit criterion 4 is met on this measurement**, supporting continued use of
SuiteSparse/GraphBLAS over a pure-Rust kernel — but treat it as one supporting data point for
the eventual go/no-go, not a closed question, given the equal-weighting and Python-timing
caveats above.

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
   `GxB_HYPER_HASH` has been corrected** to match the real 10.5.1 header — done, see the
   decision log (`docs/design/decision-log.md`, D-32''/D-33'').
4. **Exit criterion 4 (value split) is met (43.6% ≥ 30%)**, closing a gap that existed simply
   because the experiment had been listed in the plan but never run — not because it was hard.
   Worth remembering alongside point 2: two of Phase P's numbers needed a second, more careful
   pass before they could be trusted (one retracted an over-confident finding, one filled a
   silent gap) — exactly the failure modes Phase P exists to catch before they reach v0.

## 4. What Phase P still needs before v0 can be funded

- **P-005: real external users — cannot be simulated, full stop.** This is the one item nothing
  in this report substitutes for, regardless of how thorough the technical work is.
- ~~Q-01: the licence decision~~ — **decided** (Apache-2.0 + CLA; see `docs/PLAN.md` D-02',
  `docs/design/decision-log.md`).
- D-16's remaining open question (the exact shape of the k≈nnz cost jump) is narrow enough to
  leave for v1 design rather than blocking anything now.
- D-10 remains an open, evidence-contradicted assumption; resolving the "wins on traversal"
  half needs either true Rust/production scale or reconsidering the claim itself — not another
  same-shape Python run.

**Note on `v0-engine`:** initial v0 scaffolding — T-001 (7-crate workspace), T-002
(`cargo-deny`/`cargo-about` licence gate, its CC-BY-NC acceptance test independently
re-verified), T-010/T-011 (real vendored-submodule GraphBLAS 10.5.1 FFI via bindgen, not
the system-library fallback — the clone/build turned out fast enough that vendoring was
practical), and T-012 (safe `Context`/`Matrix<T>`/`Vector<T>`/`Scalar<T>` wrappers, with a
real integration test cross-checking `nvals()` against a raw FFI call on the same handle)
— is real, builds (`cargo build --workspace`), and passes its tests
(`cargo test --workspace`), independently confirmed in this session, not merely reported.
It started on the `v0-engine` branch (off `main`) **before** the gaps above closed — an
**explicit owner override** of the plan's own funding gate, recorded plainly in that
branch's own first commit and in `docs/V0-SCAFFOLD-STATUS.md` rather than implied to be
compliant with it. One real limitation surfaced building it: this environment has no
OpenMP toolchain, so the vendored build used `GRAPHBLAS_USE_OPENMP=OFF` — per GraphBLAS's
own documentation this shifts `GrB_wait`'s thread-safety assumptions onto the caller,
which matters for any real concurrency work (T-015's Rust-side re-run, v1) and needs
resolving on real target platforms, not silently carried forward.

**Update:** T-013 (ops surface — semirings/monoids, `mxm`/`mxv`/`vxm`, ewise, apply/select/
reduce, transpose, build), T-014 (bulk I/O containers), and T-019'' (the actual D-33''
read-only publication mechanism — a Rust-owned `CsrArena`, a real test confirming
`setElement` against a published matrix returns `GxB_OUTPUT_IS_READONLY` via raw FFI, and a
real publish→unpublish→publish round trip proving the array pointers are reused, not
copied) are now built and independently verified (`cargo build --workspace`,
`cargo test --workspace -- --test-threads=1`, `cargo deny check`, all rerun in this
session). A real double-free (arena dropped after its buffers' ownership had already
transferred during `unpublish()`) was found and fixed — caught by running with the default
*parallel* test runner, which independently confirmed a second, real finding: **this
environment's OpenMP-less GraphBLAS build is not safe to call concurrently from independent
Rust threads without external synchronization** (`cargo test -p graphblas` without
`--test-threads=1` fails with `GrB_INVALID_VALUE`/SIGTRAP-class errors) — a materially
different and stronger claim than T-015-P's finding (which only covered concurrent *reads*
of an already-published matrix, not general concurrent calls into the library). This is now
a documented precondition for any real concurrency work, not a nice-to-have.

T-020/T-021 (relation storage) remain blocked on the owner's D-10 (dimension policy)
answer, unaffected by any of the above.
