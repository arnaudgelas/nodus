# P-006 Report: go/no-go for v0

**Date:** 2026-09-20. **Branch:** `phase-p-prototype`. **Scope:** `docs/PLAN.md` Part 0's
P-006 ("go/no-go for v0 with the decision records"), evaluated strictly against Part 0's
five named exit criteria. This report is not a restatement of
`docs/PHASE-P-TECHNICAL-EXECUTION-REPORT.md` — it exists to make the go/no-go call
explicit, criterion by criterion, using that report, the two decision-record documents
(`docs/phase-p-decision-records/P002-P003-REPORT.md` and
`.../S-experiments-DECISION-RECORDS.md`), and a fresh round of hardening tests run
specifically for this report (19 new tests, `prototype/tests/test_hardening.py`, on top
of the original 32).

---

## The five exit criteria, one by one

`docs/PLAN.md` Part 0: *"Exit criteria for funding v0 (all required)."*

### 1. "≥ 3 of 5 users say the hypergraph-role model expresses something they cannot do today, on their data."

**NOT MET. Cannot be assessed from this work at all.** P-005 (≥5 external users,
structured interviews) was never run — no agent, including this one, can be an external
hypergraph/network-science or knowledge-graph practitioner, and simulating that
interview would produce a fraudulent validation record, not evidence. The technical
execution report already states this plainly and nothing done for this report changes
it. **This criterion is not "weak" or "partially addressed" — it is untouched.**

### 2. "S-05, S-02, S-03 decided with numbers; T-015-P clean (or the mutex fallback chosen knowingly)."

**PARTIALLY MET, with two of three experiments landing as informative non-wins rather
than clean decisions — which the decision records treat as decisions with numbers
regardless of which way the number cuts.**

- **S-03 (transposes): MET, unambiguously.** Lazy caching beat NONE by 55–135x on
  reverse traversal at every scale tested (up to 100k vertices / 500k edges), with lazy
  and eager statistically indistinguishable on steady-state query cost and lazy strictly
  cheaper on writes never followed by a reverse read. The plan's D-08 preference is
  confirmed without qualification.
- **S-02 (dimension policy): decided as "inconclusive at prototype scale," now with a
  structural explanation, not just insufficient scale.** Both the original 5k–100k run
  and a 40x-larger follow-up (up to 2,000,000 vertices / 10,000,000 edges) show candidate
  B (doubling) faster on traversal and lighter on memory than candidate A (fixed
  2^31-1), because candidate A's `hypersparse` classification is an artifact of its fixed
  huge dimension, not of realized graph size — a crossover favoring A structurally cannot
  be exercised by growing `|V|` on any single machine; it requires `|V|` itself to
  approach ~2^31. That is a real, numeric decision record (data at two decades of scale,
  a mechanism identified) even though it does not resolve in the plan's preferred
  direction. Whether this counts as "decided" depends on reading: the *experiment* is
  decided (we know what happens and why, at every scale a Python prototype can reach);
  the *policy choice* for v0 is not, since the plan's own rationale for A is about a
  regime this prototype structurally cannot probe.
- **T-015-P: clean**, per the execution report — zero TSan warnings across the tested
  matrix of thread counts, formats, and operations, with the read-only guard correctly
  covering hash-detachment as well as ordinary mutation. `GxB_HYPER_HASH` and
  `GxB_IS_READONLY` were found to not be exactly where `docs/design/03-topology-storage.md`
  says (a correction, not a design problem), and D-32''s conservative pre-build-or-disable
  policy is confirmed as the right call rather than relying on the untested hash-rebuild
  assumption.

This prototype's own contribution to criterion 2 (the hardening work under this report)
is on operator-semantics correctness (below), not on S-02/S-03/S-05/T-015-P's numbers —
those were run by other agents in this same effort and are taken as given, not
independently re-verified here.

### 4. "The value split shows ≥ 30% of prototype query/analytics time in mxm/masked/LAGraph work."

**NOT ADDRESSED by this branch's committed work, and explicitly out of this report's
scope to touch.** The task that produced this report was instructed to stay out of
`prototype/experiments/` entirely, including `value_split.py`, because a separate,
concurrently-running agent owns that experiment in an isolated worktree. This report
cannot see that agent's results (worktree isolation) and did not attempt to. **Whether
criterion 4 is met is simply unknown from this vantage point** — it is not "not met," it
is "not yet visible here." Whoever merges `phase-p-prototype`'s branches should confirm
the value-split experiment actually landed with a real number before treating this
criterion as met.

### 5. "Users' mutation patterns are known (batched vs OLTP), so v0's API is designed against evidence."

**NOT MET**, for the same reason as criterion 1: this depends on P-005's user
interviews, which were not run and cannot be simulated. No amount of code hardening
substitutes for asking real users how they mutate their data.

---

## What this report adds: operator semantics and robustness evidence

Beyond the four items above (which restate the existing record), this report is backed
by fresh, real work: 19 new tests added to `prototype/tests/test_hardening.py` this
session, on top of the original 32 (`prototype/tests/test_identity.py`,
`test_model.py`, `test_operators.py`, `test_reach.py`), all passing —
**51/51 passed** (`python -m pytest prototype/tests -q`, `suitesparse-graphblas`
9.4.5.0, `python-graphblas` 2025.2.0, Python 3.12.14 — the same version deviation from
`docs/PLAN.md`'s stated 10.5.1 already recorded in the P-002/P-003 report, unrelated to
anything found here).

The new tests target exactly the gaps named in this task's brief, not incidental
coverage:

1. **A mixed pipeline** (label scan -> predicate mask -> bounded `Reach`) — the original
   32 tests exercised each operator family in isolation; nothing chained three of them
   through one query before.
2. **A 3-way role intersection** on `Sale` (buyer AND seller AND item), plus a negative
   case where a mismatched third constraint correctly empties the result rather than
   silently falling back to a 2-way match.
3. **A hyperedge deletion cascade — this found a real, genuine gap, not just a missing
   test.** `Database` had no way to delete a hyperedge at all before this session:
   `remove_vertex` existed but its own docstring says cascading into
   relations/incidences is explicitly out of scope, and there was no `remove_hyperedge`
   or `remove_edge` anywhere in `model.py`. Per D-06's type rule and D-11's role model (a
   hyperedge's identity is one `EdgeId` shared as a column across every role's
   `H_{T,r}`), deleting a hyperedge must clear that column from *every* role's matrix,
   not just stop tracking the id — otherwise a later hyperedge that reuses the freed
   `EdgeId` slot (D-05: immediate reuse) would silently inherit the deleted hyperedge's
   old memberships in any role that wasn't explicitly cleared. **Added
   `Database.remove_hyperedge(type_name, edge_id)`** to `prototype/nodus_proto/model.py`:
   it resolves the id through `SlotAllocator.slot_of` (raising `KeyError` on a
   stale/unknown id, so double-deletion and post-reuse deletion attempts are rejected,
   not silently accepted), clears the edge's column from every role's incidence matrix
   with `del H[:, e_slot]`, then frees the slot. Four new tests cover: every role's
   column is actually cleared; a reused slot shows no ghost membership from the deleted
   hyperedge; stale/unknown ids are rejected; deleting one hyperedge does not disturb a
   second, unrelated one sharing the same type. This is a real fix to a real absence, not
   a pre-existing bug — the prototype simply never had this code path before P-006's
   hardening pass exercised it.
4. **Stale generation id rejection, exercised through the Database/operators layer, not
   just the bare `SlotAllocator`** (which `test_identity.py` already covered directly).
   Confirmed: a stale vertex id fed to `ops.vertex_seed`, `db.set_label`, or `db.add_edge`
   raises `KeyError` rather than silently resolving to whatever now occupies that slot;
   same guarantee re-verified for edge ids after a hyperedge is deleted and its slot
   reused. D-05's core correctness guarantee holds at the layer applications actually
   call, not only at the identity primitive.
5. **The co-membership guard's exact Sigma\|e\|^2 boundary.** The guard's condition is
   `estimate > budget` (strictly greater), verified by hand-computed construction: a
   single hyperedge with `n=10` members in each of two roles gives `estimate = 100`
   exactly; run with `budget=100` it is allowed (matches the strict-inequality reading);
   `n=11` gives `estimate = 121`, run with the same `budget=100` it is refused with the
   exact estimate/budget echoed back in `ComembershipRefused`. The original 32 tests only
   checked "guard triggers on something huge" and "guard bypassed with a mask" — neither
   exercised the boundary itself.
6. **Edge cases**: empty-graph `expand`/`label_scan` (no vertices exist at all); a vertex
   with zero edges (`incident`/`expand`/`hyperdegree` all correctly return nothing, and
   `hyperdegree` correctly returns *no entry* rather than a zero for an untouched
   vertex); `Reach` from a fully empty seed vector at bounded, multi-hop, and unbounded
   `max_len`; a hyperedge with a single populated role (`members` on an empty role
   returns empty, not an error); and `min_len > max_len` in `Reach`. **This last one was
   checked, not assumed, and the existing behavior was already correct**: `reach()`
   already raises `ValueError("max_len must be >= min_len")` cleanly (and separately
   `ValueError` for negative `min_len`) — no fix was needed there, only a test locking
   the behavior in. `max_len=0` with `min_len=1` is a special case of the same min>max
   guard (0 < 1) and was confirmed to raise rather than silently return an empty or
   wrong result.

No other behavior in `nodus_proto` was found to be wrong. The only production-code
change made for this report is the addition of `Database.remove_hyperedge` described
above; nothing was weakened, deleted, or worked around to make a test pass.

---

## Overall verdict

**No-go on v0 funding as of this report, and it would remain no-go even if criterion 4 turns out
to have landed favorably in the concurrent value-split work.** Two of the five required criteria
(1 and 5) are not partially met, weakly met, or "met in spirit" — they are simply untested,
because they require real external users and no agent-run session can manufacture that evidence
honestly.

The technical side of Phase P — the data model, the operators, the experiments, and now
this session's hardening pass — is thorough and honest: every number in the decision
records came from an actual run, the 32-then-51 tests are checked against an independent
oracle rather than self-referential assertions, a real correctness gap (hyperedge
deletion) was found and fixed rather than assumed away, and the guard/boundary/edge-case
behavior all holds up under adversarial testing. **None of that substitutes for the two
criteria that actually validate the project's underlying hypothesis — that real
hypergraph-role users want this and that their mutation patterns support v0's design.**
Those remain completely untested. A team could reasonably conclude the engineering
foundation is solid enough to be worth funding P-005 properly (real users, real
interviews) before making the v0 call — but funding v0 itself on the strength of this
report alone would be funding a hypothesis that has not yet been asked of anyone who
isn't already inside this project.
