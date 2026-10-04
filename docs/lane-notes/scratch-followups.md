# Lane note: read-path follow-ups (branch `lane/scratch-followups`, base `lane/one-hop-regression`)

Read side only. Raw records: `docs/measurements/scratch-followups/`. The machine was heavily
loaded by other lanes (load average 15-45) so absolute microseconds are noisy; ratios and
same-run columns are what to read. To run the bench binary outside cargo set
`DYLD_LIBRARY_PATH` to the `graphblas-sys/out/build` dir plus libomp (the rpath is only added to
the graphblas-sys crate's own targets).

## 1. Scratch reuse in `Query::expand` / `Query::reach`

`frontier::with_scratch(|s| ..)`: a `thread_local` `Cell<Option<Box<Scratch>>>`. The scratch is
*taken* for the call (re-entrant call = fresh scratch, no aliasing, no `RefCell` panic) and put
back afterwards only if `Scratch::retained_bytes() <= POOLED_SCRATCH_MAX_BYTES` (4 MiB per
thread); otherwise dropped, i.e. exactly the old behaviour. A panic or early return just loses
the scratch. Nothing in a scratch refers to a snapshot (slot numbers and a capacity reset by
`begin` each call), so reuse across snapshots/relations is sound; tests interleave a 30k-vertex
relation, a 20-vertex one, unbounded and 1-hop calls and an erroring call against the slow path.
`nodus-bench onehop` now prints `new_pooled_us` (the `with_scratch` path) next to `new_fresh_us`.

| graph (structural) | V | old us | fresh Scratch us | pooled us | reused (bench) us |
|---|---:|---:|---:|---:|---:|
| ER 6/vertex | 1e5 | 0.65 | 0.31 | 0.11 | 0.11 |
| ER 6/vertex | 1e6 | 0.61 | 0.32 | 0.12 | 0.11 |
| ER 6/vertex | 5e6 | 0.81 | 0.34 | 0.15 | 0.12 |
| web-Google | 875713 | 0.62 | 0.27 | 0.11 | 0.12 |
| soc-LiveJournal1 | 4847571 | 1.27 | 0.45 | 0.18 | 0.21 |

Pooled is within noise of the hand-reused scratch and 2.5-3x under the fresh one; never above old.

## 2. `Identified` (`Expander::Tables`) arm

`nodus-bench onehop --kind identified` now runs the same probe (1-hop, 3-hop, unbounded) over
the side-table relation (`readpath::{one_hop_probe_kind, traversal_kind}`). Result: **no
O(|V|)-per-call cost**. The arm already goes through `Visited` and `expand_slot` only does
`id_from_index` + `neighbours_out` (hash chunk lookup + BTreeMap keys), all O(degree).

| V (ER 6/vertex, identified) | old us | new us (reused) | pooled us | old/new 1-hop | 3-hop old/new | unbounded old/new |
|---:|---:|---:|---:|---:|---:|---:|
| 1e5 | 0.86 | 0.22 | 0.21 | 3.9x | 4.3x | 1.65x |
| 3e5 | 0.73 | 0.22 | 0.21 | 3.3x | 3.7x | 1.85x |
| 1e6 | 0.92 | 0.24 | 0.26 | 3.9x | 1.7x | 1.71x |
| 3e6 | 1.50 | 0.28 | 0.30 | 5.3x | 3.0x | 2.09x |
| 5e6 | 2.49 | 1.57 (outlier) | 0.29 | 1.6x | 1.1x | 1.61x |

The 5e6 `new` column is a load spike (pooled, the same code, is 0.29 in the same run); the
3-hop dip at 5e6/1e6 is the side tables' cache behaviour (hash chunk + BTreeMap per vertex,
unavoidable without a CSR for the tables), not a per-call fixed cost: 1-hop time is flat
0.2-0.3 us from 1e5 to 5e6. Nothing below 1.0x. The remaining cost is the side-table read
itself (a `Vec<VertexId>` per expanded vertex); a slot-native side-table accessor in
`nodus-core` would remove it but is outside this lane's files.

Oracle: `crates/nodus-algo/tests/identified_oracle.rs` (new file; the existing oracle tests are
untouched): `Expander::Tables` vs `nodus_core::traversal` for k_hop/expand/reach (min 0..2,
bounded and unbounded, both directions), 25 seeds x 4 shapes (parallel edges, self-loops,
multi-commit) plus a 1e5-vertex / 6e5-edge case; and the pooled-scratch transparency test.

## 3. Large-frontier unbounded closure

Change: the unbounded `reach_slots` closure admits a vertex with a single `mask.insert`
(dedups within a step *and* across steps), dropping the per-step dedup `Visited` (whose dense
clear was O(cap/64) every hop) and the result mask (a vertex enters `next` at most once over the
whole call, sources are pre-inserted). Semantics unchanged including the `min > 0` under-count;
oracle green. The dense visited bitmap is thus promoted once and lives across all hops.

A/B, interleaved 3 rounds, `--calls 64` (8 unbounded probes), binaries before/after
(`t3-ab.txt`; machine load makes absolute times vary 2x between rounds, so compare the
old/new ratio and the best new time):

| graph | before: new us per probe (rounds) | after: new us per probe (rounds) | old/new before -> after (median) |
|---|---|---|---|
| web-Google (525k results) | 111k, 102k, 57k | 107k, 62k, 50k | 8.3x -> 8.1x (neutral) |
| LiveJournal (3.3M results) | 462k, 532k, 747k | 1159k (load spike), 472k, 440k | 6.7x -> 11.4x (noisy; best/median new ~5-11% lower) |

Verdict: **small win on the 3M-result case, neutral on web-Google; never worse beyond noise.**
Kept because it removes redundant work at zero semantic cost, not because it is a large gain: the
closure is bound by the random reads of the CSR rows and the bitmap probes, not by the per-hop
clear. Do not expect the ~8x to move materially from this.

## 4. Remaining `Column::iter_entries` callers (`lane/api-followups` adds `iter_present`; not merged here)

`iter_entries` is O(allocated capacity) (one `get` per slot); `iter_present` yields the same
sequence skipping empty chunks/words, so every caller that is sparse-sensitive should switch.

| caller | purpose | switch? |
|---|---|---|
| `crates/nodus-store/src/checkpoint.rs:618` (`column.iter_entries().collect()`; doc refs at 566/576) | checkpoint writer | **yes** -- identical sequence, O(live) not O(capacity) on sparse columns; update the doc comments naming `iter_entries` |
| `crates/nodus-core/src/check.rs:906` (`check_column`) | invariant checker | yes (same sequence; checker cost on sparse columns); behaviour identical |
| `crates/nodus-oracle/src/lib.rs:709` | oracle's property-column read | optional; oracle should stay on the independent simple path, but equality of both is a free extra check |
| `crates/nodus-algo/src/query.rs:165` (`label_scan`, slow path) | label scan when fast path off | yes (it is the slow oracle path; the sparse skip is harmless) |
| `crates/nodus-algo/src/gather.rs:279` (`label_scan_slots`) | label scan, **hot read path** | **yes, highest value** -- a sparse label column scan is currently O(capacity) |
| `crates/nodus-bench/src/checkpoint.rs:353,354` | load round-trip comparison | optional (sorts after collecting; benchmark-only) |

(The task named the first three; the algo and bench callers are in addition. Not touched here.)

## Gates

`cargo test --workspace -- --test-threads=1` green (0 failures); `read_path_oracle.rs` and all
other pre-existing oracle tests unchanged and green; clippy: no new warnings (the one new
`Visited::contains` dead-code warning was fixed with `#[cfg(test)]`); `cargo deny check`:
advisories, bans, licenses, sources ok.
