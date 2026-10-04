# P-004 decision records

Format follows `docs/design/decision-log.md`. Every number below came from an actual
timed run in this session (venv `/Users/arnaud/dev/nodus/.venv`, Python 3.12.14,
`python-graphblas` 2025.2.0, `suitesparse-graphblas` 9.4.5.0 — **not** 10.5.1, the same
deviation already recorded in `prototype/README.md`/`P002-P003-REPORT.md`), on
2026-09-20. Raw CSVs are in `results/`. Scale used: thousands to low hundreds of
thousands of vertices/edges (noted per experiment); two scales were run for S-02,
S-03 and S-05 to see whether the trend holds; S-04-lite varies `k`/`nnz` directly
instead of `|V|`.

**Headline caveat, honestly stated up front:** at this prototype's scale (10^3–10^5
elements, single machine, Python-level `setElement`/`wait` overhead dominating over
true GraphBLAS kernel cost in several places), none of these numbers should be read
as final production numbers — they answer the *shape* of each trade-off (which
candidate wins, and by how much, right now), not the exact constants at 10^8+ scale
that the plan's own D-10 table cites (e.g. "10–25s doubling at 10^8 edges"). Where the
data doesn't support a confident call, that is reported as such rather than forced.

---

## S-02 — dimension policy (D-10)

**Question:** fixed `2^31-1` hypersparse (candidate A, the plan's preferred default)
vs "capacity = next power of two ≥ \|V\|, doubled on growth" (candidate B) — which
wins on traversal, insert throughput, and memory, and does 32-bit index retention
hold for both?

**Method:** `s02_dimension.py`. Same randomly generated directed graph inserted into
both representations, one edge at a time via `setElement`. Candidate B starts
undersized (`|V|/8`) so it must double at least twice during the insert loop; those
doubling events are timed in isolation. Two scales: `|V|`=5,000 (25,000 edges) and
`|V|`=50,000 (250,000 edges). Traversal = one `vxm` on a 1%-of-`|V|` sparse frontier,
plus a 2-hop and 3-hop `mxm` chain on the resulting adjacency matrix.

| Metric | A (fixed 2^31-1) @5k/25k | B (doubling) @5k/25k | A @50k/250k | B @50k/250k |
|---|---|---|---|---|
| Insert throughput | 181,632 edges/s | 179,293 edges/s | 186,997 edges/s | 184,722 edges/s |
| `sparsity_status` | hypersparse | sparse | hypersparse | sparse |
| `Matrix.ss.nbytes` | 375,648 | 265,616 | 3,720,344 | 2,524,456 |
| RSS delta during build | 0.77 MB | 0.28 MB | 3.05 MB | 5.86 MB |
| `vxm` (1% frontier) | 1.027 ms | 0.043 ms | 0.095 ms | 0.067 ms |
| `mxm` 2-hop | 1.011 ms | 0.499 ms | 4.295 ms | 2.135 ms |
| `mxm` 3-hop | 2.504 ms | 1.242 ms | 11.948 ms | 7.560 ms |
| Doubling events / total cost | n/a | 2 events, 0.212 ms total (5k) / 0.008 ms total (50k) | n/a | (same row) |

32-bit index retention check (same 200,000-nnz random matrix built at dimension
`2^20` vs at `FIXED_DIM = 2^31-1`): **`nbytes` identical — 4,501,448 bytes at both
dimensions** (ratio 1.0000). SuiteSparse is not silently widening index storage at
the large dimension; both candidates keep the cheap index width.

**Reading the numbers:**
- Insert throughput is a statistical tie (within ~3%) at this scale — dimension
  policy does not show up in raw `setElement` cost.
- Candidate B is consistently *faster* on traversal at this scale (`vxm` 2–24x
  faster, `mxm` chains ~2x faster) and uses less memory (`nbytes` ~30% lower) once it
  lands on the plain `sparse` format instead of `hypersparse` — SuiteSparse's
  bitmap/full-adjacent fast paths for `sparse` beat the hypersparse hash/binary-search
  lookup path at these small nnz/dimension ratios, exactly the trade the plan's own
  D-10 table names ("Row lookup is an Ah binary search... some kernels lose
  bitmap/full fast paths").
- The doubling events themselves cost **sub-millisecond** at this scale (0.1–0.2 ms
  total for 2 events) — nowhere near the plan's cited "10–25s stop-the-world at 10^8
  edges." That citation is about a resize at 10^8-edge scale; this run is 3–4 orders
  of magnitude smaller, so it neither confirms nor refutes the 10^8-scale number —
  it only shows doubling is cheap *at this scale*.

**Recommendation:** **Inconclusive in A's favor at this scale — the plan's stated
preference for candidate A rests on avoiding a large-scale stop-the-world resize,
which this run's scale is far too small to exercise.** At 5k–50k vertices, candidate
B is measurably faster on traversal and uses less memory, precisely because it never
grows large enough to need the hypersparse format A is forced into. This experiment
does not contradict the plan's rationale (A avoids O(dimension) cost as `|V|` grows
without bound, and never risks a 10–25s stop-the-world at 10^8 edges) — it just
confirms that rationale is about scale this prototype cannot reach. **Needs a
Rust-scale (10^7–10^8 edge) measurement of an actual doubling event before A vs B is
truly decided**; at prototype scale, keep A as the default per the plan (its
downside is a scale question, not a correctness or small-scale-performance one), but
do not treat this run as proof A wins on raw numbers — it did not, here.

### Follow-up at larger scale (2026-09-20, same session)

**Method:** same `s02_dimension.py`, now parametrized with `--scales`/`--append` so the
original 5k/50k rows are untouched. Two new scales: `|V|`=1,000,000 (5,000,000 edges) and
`|V|`=2,000,000 (10,000,000 edges) — 20x and 40x the prior largest run. Machine-memory
watch: `/usr/bin/time -l` on every run. 1,000,000 completed in 58.7s real, peak footprint
3.5 GB, **zero swapouts** (`vm_stat` swapout counter unchanged before/after) — clean. At
2,000,000 (115.8s real, peak footprint 6.9 GB) the swapout counter **increased by ~77,664
pages (~1.2 GB actually swapped to disk)** during the run — the first sign of real memory
pressure. Per this task's own stop condition, 2,000,000 vertices / 10,000,000 edges is
kept as a data point but scaling stopped there; **1,000,000 vertices / 5,000,000 edges is
the largest scale reached with no observed swapping** on this 24 GB machine (with a
normal desktop session, browsers etc. also resident).

| Metric | A (fixed 2^31-1) @1M/5M | B (doubling) @1M/5M | A @2M/10M | B @2M/10M |
|---|---|---|---|---|
| Insert throughput | 179,786 edges/s | 177,971 edges/s | 182,321 edges/s | 182,320 edges/s |
| `sparsity_status` | hypersparse | sparse | hypersparse | sparse |
| `Matrix.ss.nbytes` | 73,881,384 | 48,388,760 | 147,764,032 | 96,777,360 |
| `vxm` (1% frontier) | 2.186 ms | 1.304 ms | 4.997 ms | 4.085 ms |
| `mxm` 2-hop | 128.564 ms | 58.399 ms | 327.692 ms | 189.932 ms |
| `mxm` 3-hop | 602.586 ms | 300.627 ms | 1521.972 ms | 719.066 ms |

**Reading the numbers — the disconfirming result strengthens, it does not reverse.** At
20x–40x the prior largest scale, candidate B (doubling) still wins decisively: `vxm`
1.2–1.7x faster, `mxm` chains 1.7–2.1x faster, and `nbytes` ~35% lower than candidate A,
essentially unchanged ratios from the 5k–50k run. The hypothesized crossover — hypersparse's
O(nvec) advantage overtaking `sparse`'s bitmap/full fast paths as scale grows — **still did
not appear** at 2,000,000 vertices.

Digging into *why* clarifies the result rather than just repeating it: candidate A's
`sparsity_status` is `hypersparse` at every scale tested (5k through 2M) because it is
**forced into hypersparse by its fixed `2^31-1` dimension**, not by its actual `|V|` —
SuiteSparse picks hypersparse when `nvals` is small relative to `nrows`, and `nrows` is
pinned at ~2.1 billion regardless of how many vertices actually exist. Candidate B, by
contrast, only becomes hypersparse-eligible once *its own* doubled capacity is similarly
huge relative to its `nnz` — at 2,000,000 vertices its capacity is only 2^21 (2,097,152),
nowhere near forcing that transition. **This means the crossover the plan's D-10 rationale
predicts cannot be exercised by growing `|V|` alone at any scale a single machine can hold**
— it requires `|V|` (and therefore B's own doubled capacity) to approach the same
order of magnitude as `2^31-1` itself, i.e. approaching a billion-plus vertices, which is
Rust/production-cluster scale, not single-machine-Python-prototype scale, however many
more orders of magnitude are added here. Doubling-event cost itself is also still
essentially free at this scale: 1 event, 0.025 ms (1M) and 0.042 ms (2M) — still nowhere
near the plan's cited 10–25s/10^8-edge stop-the-world figure, for the same reason (the
plan's concern is about resizing a matrix that is *itself* already enormous, which B's
matrix, correctly sized to actual `|V|`, never is at these scales).

**Updated recommendation: still inconclusive in A's favor, and now for a better-understood
structural reason, not just "not enough scale."** Going 40x larger did not move the needle
on A vs B, and per the analysis above, no scale reachable outside true production hardware
ever will, because A's hypersparse-ness is an artifact of always allocating the maximal
`FIXED_DIM`, not a function of realized graph size. If D-10's rationale for candidate A is
specifically "avoid ever having to resize/relocate a hypersparse structure as `|V|` grows
unboundedly," that rationale is not contradicted by any of this data (candidate A never has
to resize, by construction) — but if D-10's rationale also expects candidate A to win on
*current* traversal/memory once graphs get "large" (as its own table implies), this
prototype now has two data points 40x apart both showing the opposite, and a structural
explanation for why more scale alone won't resolve it. Recommend the plan's D-10 write-up
be revisited to separate these two claims (never-resize vs currently-faster) rather than
running S-02 yet again at a bigger `|V|`.

---

## S-03 — transposes eager / lazy / none (D-08)

**Question:** for both adjacency (square) and incidence (rectangular `V x E`)
matrices, which of eager / lazy / none transpose-caching policy wins on
reverse-direction traversal, and what does invalidating/rebuilding the cached
transpose after a write batch cost?

**Method:** `s03_transpose.py`. Reverse traversal = `frontier.vxm(M.T, any_pair)`.
NONE always uses the lazy `M.T` transpose-descriptor view (recomputed by GraphBLAS on
every call, never materialized); LAZY caches the materialized transpose and
invalidates it on a write batch (next query pays the rebuild); EAGER
re-materializes the transpose immediately after every write batch. Two scales
(`|V|`=20,000/100,000 for adjacency; `V x E` = 20,000x8,000 and 100,000x40,000 for
incidence) and two write-batch sizes (100, 5,000).

| Kind (scale) | Policy | Steady-state reverse query (mean, ms) | Rebuild cost after a write batch (ms) |
|---|---|---|---|
| adjacency (20k v, 100k e) | none | 1.97 | 0 (never rebuilds) |
| adjacency (20k v, 100k e) | lazy | 0.014 | 2.21–2.46 (paid at next query) |
| adjacency (20k v, 100k e) | eager | 0.013 | 0.21–0.34 (paid at write time) |
| adjacency (100k v, 500k e) | none | 1.82 | 0 |
| adjacency (100k v, 500k e) | lazy | 0.014–0.016 | 1.90–1.92 |
| adjacency (100k v, 500k e) | eager | 0.013–0.015 | 6.91–7.55 |
| incidence (20k v, 8k e-cols, 32k nnz) | none | 0.75–0.76 | 0 |
| incidence (20k v, 8k e-cols, 32k nnz) | lazy | 0.012–0.014 | 0.66–0.77 |
| incidence (20k v, 8k e-cols, 32k nnz) | eager | 0.012 | 0.08–0.13 |
| incidence (100k v, 40k e-cols, 160k nnz) | none | 1.67–1.68 | 0 |
| incidence (100k v, 40k e-cols, 160k nnz) | lazy | 0.013 | 1.64–1.96 |
| incidence (100k v, 40k e-cols, 160k nnz) | eager | 0.012–0.013 | 0.51–0.52 |

Write-batch size (100 vs 5,000) made **no measurable difference** to rebuild cost in
any row — rebuild cost tracks total matrix `nnz`, not batch size, consistent with
"rebuild = re-transpose the whole matrix" rather than an incremental update.

**Reading the numbers:** cached (lazy or eager) steady-state traversal is **~130x
faster** than NONE for adjacency and **~55–135x faster** for incidence — the
transpose-descriptor path genuinely re-derives the transpose on every call, it is not
free. Lazy and eager have statistically indistinguishable steady-state query cost
(both use a materialized cache); they differ only in *when* the rebuild cost is
paid: eager pays it unconditionally on every write batch, lazy defers it to the
first reverse query after a batch (and pays nothing if no reverse query ever comes).
At the larger adjacency scale, eager's rebuild (6.9–7.5 ms, driven by transposing the
whole 500k-edge matrix) is priced into *every* write batch regardless of read
pattern, while lazy's 1.9 ms rebuild is only paid when a reverse query actually
follows a write.

**Recommendation:** **Lazy wins**, matching the plan's own stated design ("lazy,
cached per state, invalidated by writes") — NONE is decisively too slow for any
workload with real reverse-direction traversal (two orders of magnitude), and eager
pays rebuild cost on writes that may never be followed by a reverse read, which is
wasted work under any write-heavy/read-light pattern. Lazy defers that cost to
first-actual-use, at no steady-state penalty relative to eager. This holds
identically for adjacency and incidence, and at both scales tested.

---

## S-05 — `Identified` adjacency + side tables vs 2-role incidence-only (D-06)

**Question:** for binary edges, does `Identified` (UINT64 adjacency + `(s,t)`/`(t,s)`
side tables for multi-edges) or 2-role incidence (`H_{R,src}`, `H_{R,dst}`) win on
memory, traversal, and gather — and does incidence make `Identified` (and its side
tables) removable per D-06?

**Method:** `s05_representation.py`, using `nodus_proto.model.Database` (which
already builds both representations in lockstep for every `add_edge`). Two datasets
at two scales: "mostly simple" (edges drawn from a pool of distinct pairs almost as
large as the edge count, so few multi-edges) and "multi-edge-heavy" (edges drawn from
a small pool of distinct pairs, so most cells accumulate many parallel edges).
Traversal = neighbor lookup, forward and reverse. Gather = per-vertex edge ids/count
for a sample of vertices.

| Dataset (\|V\|, \|E\|) | Representation | Memory (`nbytes`) | Traversal fwd (ms) | Traversal rev (ms) | Gather, 160–800 vertices (ms) |
|---|---|---|---|---|---|
| mostly_simple (8k, 20k) | Identified (+ side tables) | 304,696 (matrix) + 5,400 side keys / 13,050 side entries | 0.192 | 0.552 | 3.89 |
| mostly_simple (8k, 20k) | Incidence (src+dst) | 1,049,312 | 0.867 | 0.935 | 1.95 |
| multi_edge_heavy (8k, 20k, pool=2k) | Identified | 60,288 (matrix) + 2,000 side keys / 20,000 side entries | 0.053 | 0.081 | 2.62 |
| multi_edge_heavy (8k, 20k, pool=2k) | Incidence | 1,049,312 | 0.821 | 0.883 | 2.07 |
| mostly_simple_large (40k, 150k) | Identified | 3,573,208 + 40,157 keys / 96,763 entries | 0.553 | 5.156 | 14.33 |
| mostly_simple_large (40k, 150k) | Incidence | 8,389,344 | 4.989 | 4.847 | 10.82 |
| multi_edge_heavy_large (40k, 150k, pool=10k) | Identified | 301,072 + 10,000 keys / 150,000 entries | 0.234 | 0.598 | 13.28 |
| multi_edge_heavy_large (40k, 150k, pool=10k) | Incidence | 8,389,344 | 4.552 | 4.588 | 10.45 |

**Reading the numbers:**
- **Memory**: Incidence memory is *fixed* at ~1 matrix-entry-pair per edge
  regardless of multi-edge structure (`nbytes` identical across mostly-simple and
  multi-edge-heavy at the same scale, since it stores one column per edge either
  way). Identified's *matrix* shrinks dramatically under multi-edge load (down to
  60–300 KB from ~305 KB–3.6 MB) because repeated `(s,t)` pairs collapse to one
  matrix cell plus a side-table entry — but the side-table entry count then equals
  the full edge count (e.g. 150,000 entries at the large multi-edge-heavy scale),
  so Identified's *total* bookkeeping (matrix + side tables) is not obviously
  smaller than incidence's flat cost once side-table overhead is counted, only its
  matrix `nnz` is. This is a nnz/element-count estimate, not measured process RSS
  (Python dict/list overhead per entry was not weighed in bytes).
- **Traversal**: Identified is consistently **4–9x faster** than incidence for
  forward lookups (single `vxm` after a one-time BOOL-pattern cast, vs incidence's
  two chained structural hops through the edge-id column space) at 3 of 4 datasets;
  the exception is `mostly_simple_large` reverse (5.16 ms Identified vs 4.85 ms
  incidence — statistically close, the transpose-pattern cast cost catches up to
  the two-hop cost at this larger scale). Incidence's two-hop composition pays a
  second `vxm`/`mxv` every single query with no caching in this benchmark.
- **Gather**: incidence is consistently **~1.3–2x faster** (1.95–10.82 ms vs
  2.62–14.33 ms) because reading edge ids/counts is a direct column-index read with
  no tag-bit branch or side-table dict lookup, exactly the mechanism difference
  D-06 describes.

**Recommendation:** **No clean win for either candidate at this scale — the two
representations trade off traversal speed (Identified faster) against gather
simplicity and memory predictability (incidence faster/flatter), and neither
dominates.** The plan's D-06 note that S-05 "may delete the side tables and T-021's
`Identified` path" is **not supported by this data**: Identified traversal is
meaningfully faster in 3 of 4 measured cases, which is a real cost to removing it.
Given P-004's actual measured trade-off, keeping both representations (as P-002
already does, side by side) looks more defensible than picking one — if forced to
choose one path only, incidence is the safer default (flat memory profile, no
side-table code path to maintain, only ~1.3–2x slower gather, and traversal
parity within 2x at worst), but this experiment does not produce numbers strong
enough to force that call with confidence; a larger-scale run (10^6+ edges,
Rust-level implementation without Python `setElement`/dict overhead) is needed
before deleting the `Identified` path outright.

---

## S-04-lite — `GrB_wait` cost vs `k` and `nnz` (feeds D-16)

**Question:** does `GrB_wait`'s merge cost scale with `k` (pending updates) or with
`nnz` (total matrix size), for sparse and hypersparse matrices? This decides whether
v1's Δ-fold policy (D-16, "fold in place... O(1) moves plus the mutation's own
wait") is viable at all, per `docs/design/06-concurrency-v1.md` §2.

**Method:** `s04_wait_cost.py`. Build a `500,000 x 500,000` matrix with a baseline
`nnz` already committed via `.wait()`, then issue `k` more `setElement` calls
(disjoint coordinates, so they are genuinely new pending updates) without waiting,
then time `.wait()` alone. `k` ∈ {10, 100, 1,000, 10,000}; baseline `nnz` ∈
{5,000, 100,000}; both `sparse` and `hypersparse` `sparsity_control`; 5 repetitions
per cell, median reported.

| sparsity | baseline nnz | k=10 | k=100 | k=1,000 | k=10,000 |
|---|---|---|---|---|---|
| sparse | 5,000 | 1.12 ms | 1.20 ms | 0.94 ms | 1.26 ms |
| sparse | 100,000 | 0.91 ms | 1.62 ms | 1.73 ms | 1.88 ms |
| hypersparse | 5,000 | 0.22 ms | 0.24 ms | 0.34 ms | 1.08 ms |
| hypersparse | 100,000 | 3.37 ms | 3.32 ms | 3.43 ms | 4.03 ms |

Rough log-log slope estimates (least-squares over the 4 `k` points, at fixed nnz;
and over the 2 `nnz` points, at fixed `k`):

| | vs `k` (fixed nnz) | vs `nnz` (fixed `k`) |
|---|---|---|
| sparse, nnz=5,000 | k^0.00 | — |
| sparse, nnz=100,000 | k^0.10 | — |
| hypersparse, nnz=5,000 | k^0.22 | — |
| hypersparse, nnz=100,000 | k^0.02 | — |
| sparse, k=10 | — | nnz^-0.07 |
| sparse, k=1,000 | — | nnz^0.20 |
| hypersparse, k=10 | — | nnz^0.91 |
| hypersparse, k=1,000 | — | nnz^0.77 |

**Reading the numbers:**
- **Hypersparse**: at a fixed baseline `nnz`, wait cost is nearly flat vs `k` for
  `k` up to ~2x the baseline nnz (slope ~0.0–0.2), then rises once `k` becomes
  comparable to or exceeds baseline `nnz` (the 5,000-baseline, `k`=10,000 cell jumps
  to 1.08 ms, ~5x the `k`=10 cost). At fixed `k`, wait cost scales strongly with
  `nnz` (slope 0.77–0.91, close to linear/O(nnz)). Together this is consistent with
  wait cost being driven by **total post-merge nnz, not by `k` in isolation** — i.e.
  an O(nnz)-shaped cost, not O(k).
- **Sparse**: the signal is much weaker and noisier — wait times cluster in a narrow
  0.9–1.9 ms band across the entire `k`/`nnz` grid tested, with slopes near zero or
  even slightly negative in one cell (measurement noise, not a real decrease). At
  this scale, fixed per-call overhead (Python/CFFI call cost, GraphBLAS's own
  bookkeeping minimum) appears to dominate over any true asymptotic `wait` cost —
  the experiment cannot distinguish O(k) from O(nnz) for the `sparse` format at
  these `nnz`/`k` values.

**Recommendation:** **The O(nnz) hypothesis is supported for `hypersparse`
(slope ~0.8–0.9 vs nnz, cost catches up to nnz-driven levels once `k` grows past
baseline `nnz`); the `sparse` format is genuinely inconclusive at this scale** — no
usable slope estimate, the measurements are dominated by fixed overhead rather than
by `k` or `nnz`. This matters directly for D-16: if v1's `Base+Δ` fold policy relies
on `wait` being cheap in `k` for large, mostly-static `Base` matrices, this data says
that assumption is **not safe for hypersparse matrices** (the common case per D-10's
own default) — a fold's cost looks like it scales with the size of the whole
relation, not the size of the pending delta, which is close to the worst case the
plan's own risk note anticipated ("`GrB_wait`'s merge cost (O(nnz) vs O(touched
vectors)) is undocumented"). This experiment resolves that documentation gap in the
O(nnz) direction for hypersparse. It does **not** resolve it for sparse; a
larger-`nnz` sweep (10^6–10^8, matching v1's real relation sizes) is needed to get a
clean slope for `sparse` before the fold policy can be signed off with confidence.

### Follow-up at larger scale (2026-09-20, same session)

**Method:** `s04_wait_cost.py`, now parametrized with `--sparsities`/`--nnz-settings`/
`--k-values`/`--dimension`/`--append`, plus a baseline-caching refactor (the baseline
matrix is now built once per `(sparsity, nnz)` and `.dup()`-ed for every `k`/rep instead
of being rebuilt from scratch each time — necessary to make a 10^6–10^7-nnz sweep run in
seconds instead of minutes). New baseline `nnz` ∈ {1,000,000, 10,000,000} (100x prior
largest), same `DIMENSION`=500,000, `k` ∈ {10, 100, 1,000, 10,000, 100,000} (`k`=100,000
added at this scale), 5 reps/cell, both `sparse` and `hypersparse`, run separately per
format to control memory. Peak footprint 2.3–2.4 GB, **zero swaps/swapouts** for both
runs — clean completion at 10^7 nnz, the top of this task's requested 10^6–10^7 range.

| sparsity | baseline nnz | k=10 | k=100 | k=1,000 | k=10,000 | k=100,000 |
|---|---|---|---|---|---|---|
| sparse | 1,000,000 | 1.44 ms | 1.60 ms | 1.43 ms | 2.13 ms | 6.57 ms |
| sparse | 10,000,000 | 2.00 ms | 6.70 ms | 6.79 ms | 7.05 ms | 10.51 ms |
| hypersparse | 1,000,000 | 3.42 ms | 3.89 ms | 3.23 ms | 4.24 ms | 9.52 ms |
| hypersparse | 10,000,000 | 4.09 ms | 8.94 ms | 8.98 ms | 8.82 ms | 12.98 ms |

Log-log slope vs `k` at fixed `nnz` (now resolvable for `sparse` for the first time):

| | vs `k` (fixed nnz) |
|---|---|
| sparse, nnz=1,000,000 | k^0.14 |
| sparse, nnz=10,000,000 | k^0.15 |
| hypersparse, nnz=1,000,000 | k^0.09 |
| hypersparse, nnz=10,000,000 | k^0.10 |

Log-log slope vs `nnz`, computed two ways: (a) using only the two new large points
(1M, 10M) at fixed `k`, and (b) the **full 4-decade sweep** combining the original
5k/100k rows with the new 1M/10M rows (same `k` ∈ {10,100,1000,10000} present at all
four `nnz` settings) — (b) is the more trustworthy estimate since it spans 2000x in
`nnz` instead of 10x:

| | (a) 1M→10M only | (b) full 5k→10M sweep (4 points) |
|---|---|---|
| sparse, k=10 | nnz^0.14 | nnz^0.09 |
| sparse, k=100 | nnz^0.62 | nnz^0.22 |
| sparse, k=1,000 | nnz^0.68 | nnz^0.23 |
| sparse, k=10,000 | nnz^0.52 | nnz^0.18 |
| hypersparse, k=10 | nnz^0.08 | nnz^0.36 |
| hypersparse, k=100 | nnz^0.36 | nnz^0.44 |
| hypersparse, k=1,000 | nnz^0.32 | nnz^0.39 |
| hypersparse, k=10,000 | nnz^0.13 | nnz^0.25 |

**Reading the numbers — `sparse` now has a real slope estimate, and it disconfirms the
`hypersparse` O(nnz) finding rather than just supplementing it.**

- **`sparse` is now resolvable** (the original run's headline caveat): wait cost clearly
  grows with `nnz` at this scale (no longer flat/noisy), but the growth is **weak — slope
  0.09–0.23 over the full 4-decade sweep**, far below O(nnz) (slope 1.0) and even below
  the earlier-suspected "fixed overhead only" (slope ≈0) reading. `k` dependence stays
  weak too (slope 0.14–0.15) except for the same late jump pattern seen before: cost
  rises noticeably once `k` approaches ~10% of baseline `nnz` (e.g. sparse/10M: 7.05ms at
  k=10,000 → 10.51ms at k=100,000).
- **`hypersparse`'s O(nnz) finding does NOT hold up at this larger scale — this is a
  genuine reversal, not a confirmation.** The original run's slope of 0.77–0.91 was
  computed from only two points 20x apart (5,000 and 100,000 nnz). Recomputing over the
  full four-point, 2000x-wide sweep (5k → 10M) gives a slope of **0.25–0.44** — clearly
  sub-linear, much closer to `sparse`'s behavior than to O(nnz). The two new 1M/10M
  points alone (a 10x span) give an even lower slope (0.08–0.36). In other words: the
  steep-looking 0.77–0.91 slope from the small-scale run was itself an artifact of too
  narrow and too small an `nnz` range, exactly the failure mode this follow-up was
  commissioned to check for. At true scale, wait cost for `hypersparse` grows much more
  slowly with `nnz` than the original run suggested — still not flat/O(k) (there is a
  real, mild upward trend, and the same late-`k` jump near `k`≈baseline-`nnz` recurs at
  every scale tested for both formats), but nowhere near the "cost scales with the whole
  relation" story the original run's slope implied.

`k` << `nnz`) looks **cheaper than the original run's headline implied** — single- digit
milliseconds even at `nnz`=10^7 — but the policy still needs to avoid letting unfolded deltas grow
to be a large fraction of the base relation's size, since that is where wait cost reliably jumps
(3–5x) at every scale tested. `sparse` is no longer an open question (slope is now measured,
weakly sub-linear like hypersparse), so the original "needs a larger-nnz sweep for sparse" ask is
resolved; what remains open is only the exact shape of the near-`k`≈`nnz` jump (this sweep did not
step `k` finely enough around that boundary to characterize it beyond "it exists and is 3–5x").

## Value split (exit criterion 4)

**Question:** docs/PLAN.md Part 0 §P-004 "Value split" / exit criterion 4: does
"the value split shows ≥ 30% of prototype query/analytics time in `mxm`/masked/
LAGraph work"? If not, the plan's own recommendation is a pure-Rust `vxm` kernel
(WASM-able), not SuiteSparse, and the plan is rewritten (see also R5 row "M-1,
core question").

**SCOPING LIMITATION — read before the numbers below.** Real LAGraph (the C
algorithm library) is **not exposed via python-graphblas** in this prototype —
there is no way to separately attribute time to "LAGraph work" from Python. This
experiment measures only what is actually measurable: wall-clock time spent
inside literal GraphBLAS calls nodus_proto's operators issue, split by which
primitive was called — `graphblas.Matrix.mxm` (matrix-matrix products) vs
`graphblas.Vector.vxm`/`graphblas.Matrix.mxv` (vector-matrix products). **This is
not a measurement of "LAGraph time"; do not read it as one.**

A second, related scoping note found while building this: in this codebase's
operators (`prototype/nodus_proto/operators.py`, `reach.py`), the **only** call
site that ever issues a literal `Matrix.mxm` is `co_members_matrix` (the guarded
co-membership / "guarded `H Hᵀ`" form). Every other operator — `expand`,
`incident`, `members`, `hyper_expand`, `role_intersection`/`role_union`, and
`Reach`'s per-hop frontier moves (bounded and unbounded) — is built exclusively
from chained `vxm`/`mxv` calls, including genuinely multi-hop compositions
(`hyper_expand` chains `incident`-then-`members`; k-hop `Reach` chains `vxm`
across k iterations). We bucket by the literal primitive invoked, not by
"conceptual hop count" — so multi-hop `vxm` chains land in the vxm/mxv bucket,
mechanically and unambiguously, even though they are doing "multi-hop work" in
the sense the plan's diagram (04-query-and-operators.md §"ExpandRows · hash joins
· gather   co-membership · masked mxm · analytics") gestures at. This choice
matters for reading the result honestly: the prototype's decision to implement
`hyper_expand`/`Reach` as vector-frontier chains rather than as matrix-matrix
products is itself evidence for the "mostly vxm" side of the argument at the
implementation level, independent of what the timing split below shows.

Full s-components (connected components over the guarded `H Hᵀ` matrix) is
**not implemented** in nodus_proto — only the guarded matrix construction
(`co_members_matrix` with `r1 == r2`) is, which the experiment includes as
`guarded_HHt_selfpair_buyer_buyer`.

**Method.** `prototype/experiments/value_split.py`. python-graphblas defers
computation: `v.vxm(A, semiring)` returns a lazy `VectorExpression`/
`MatrixExpression`; the actual `GrB_vxm`/`GrB_mxv`/`GrB_mxm` call happens inside
`.new(...)`. Every expression object carries a `method_name` attribute
("vxm", "mxv", "mxm", "ewise_mult", "reduce", ...) set by python-graphblas
itself, so the harness monkeypatches the single, shared hook point
`graphblas.core.base.BaseExpression.new` for the duration of the run only,
timing each call and bucketing by `self.method_name`: `mxm` → **mxm bucket**;
`vxm`/`mxv` → **vxm/mxv bucket**; anything else (`ewise_mult`, `ewise_add`,
`reduce`, `apply`, ...) → **other bucket** (tracked for completeness, not part
of either side of the plan's binary "mxm vs vxm" question). No changes were made
to `nodus_proto/` — the 32-test suite (`python -m pytest prototype/tests -q`)
still passes unchanged after the one file touched for this experiment,
`prototype/data/synth.py` (added keyword-only size overrides to
`build_dataset`, defaults unchanged, existing tests unaffected).

**Instrumentation overhead:** measured by timing the cheapest single-hop query
(`expand_knows_1hop`, 200 reps, 20 warm-up reps discarded first) with the
monkeypatch installed vs not: **-4.5%** (i.e. within noise / not measurably
slower) — the timing hook itself does not distort the measurement at a level
that matters here.

**Dataset:** `data/synth.py`'s existing generator (same generation logic/oracle
used by `prototype/tests/`), scaled up via new keyword args — 20,000 `Person`
vertices, 400 `Company` vertices, 100,000 `Knows` edges, 20,000 `WorksAt` edges,
30,000 `Sale` hyperedges (|V|=20,400, |E|=156,616 after build) — large enough
that per-call GraphBLAS time (microseconds-to-milliseconds) clearly dominates
Python/CFFI call overhead, vs. the tests/ fixture (220 people / 700 edges /
90 sales) which is sized for correctness checks, not timing.

**Queries run:** every golden query already implemented and tested in
`prototype/tests/test_operators.py` and `test_reach.py` — no new query semantics
invented. 5 timed reps per query (plus 1 discarded warm-up rep) on the scaled
dataset.

| query | total (ms) | mxm (ms) | vxm/mxv (ms) | other (ms) | mxm calls | vxm/mxv calls |
|---|---:|---:|---:|---:|---:|---:|
| expand_knows_1hop | 0.017 | 0.000 | 0.006 | 0.000 | 0 | 1 |
| expand_worksat_1hop | 0.018 | 0.000 | 0.006 | 0.000 | 0 | 1 |
| label_scan_then_reverse_expand_worksat | 1.665 | 0.000 | 1.652 | 0.000 | 0 | 1 |
| role_intersection_buyer_and_seller | 0.052 | 0.000 | 0.014 | 0.008 | 0 | 2 |
| role_union_buyer_or_seller | 0.066 | 0.000 | 0.017 | 0.009 | 0 | 2 |
| incident_then_members_roundtrip | 1.718 | 0.000 | 1.692 | 0.000 | 0 | 2 |
| hyper_expand_buyer_to_item | 1.501 | 0.000 | 1.481 | 0.000 | 0 | 2 |
| comembership_frontier_buyer_seller | 1.836 | 0.000 | 1.792 | 0.000 | 0 | 2 |
| comembership_matrix_buyer_seller | 6.277 | 3.336 | 0.000 | 2.888 | 1 | 0 |
| guarded_HHt_selfpair_buyer_buyer | 5.940 | 3.207 | 0.000 | 2.694 | 1 | 0 |
| hyperdegree_buyer | 0.123 | 0.000 | 0.000 | 0.118 | 0 | 0 |
| predicate_mask_hyperdegree_ge1 | 60.361 | 0.000 | 0.000 | 0.173 | 0 | 0 |
| reach_bounded_1hop_knows | 0.055 | 0.000 | 0.009 | 0.000 | 0 | 1 |
| reach_bounded_2hop_knows | 0.063 | 0.000 | 0.015 | 0.000 | 0 | 2 |
| reach_bounded_3hop_knows | 0.080 | 0.000 | 0.019 | 0.000 | 0 | 3 |
| reach_min_len2_knows | 0.119 | 0.000 | 0.012 | 0.000 | 0 | 2 |
| reach_bounded_1hop_union_knows_worksat | 0.597 | 0.000 | 0.221 | 0.321 | 0 | 1 |
| reach_unbounded_knows_closure | 2.722 | 0.000 | 1.536 | 0.000 | 0 | 11 |
| **AGGREGATE** | **83.209** | **6.543** | **8.471** | **6.212** | **2** | **33** |

(full per-rep detail in `results/value_split.csv`.)

**Aggregate.** `mxm` fraction of `(mxm + vxm/mxv)` — the plan's own binary
framing (mxm/masked/LAGraph-shaped work vs plain vxm work) — summed across all
18 queries:

- total `mxm` time: 6.543 ms (2 calls, both from the two guarded co-membership
  queries — the only call site of `Matrix.mxm` in this codebase)
- total `vxm`/`mxv` time: 8.471 ms (33 calls, spread across every other query)
- **mxm fraction of (mxm + vxm/mxv): 43.6%**
- vxm/mxv fraction of (mxm + vxm/mxv): 56.4%

A secondary, more conservative denominator — `mxm` time as a fraction of *total
measured wall time* across all queries (i.e. including the "other" bucket and
all unattributed Python/CFFI overhead) — gives **7.9%**. This conservative
number is dominated by one outlier, `predicate_mask_hyperdegree_ge1`
(60.4 ms of the 83.2 ms total wall time), whose cost is a pure-Python per-element
loop (`operators.predicate_mask` does `to_coo()` then a Python `for`/`if` over
every nonzero) with **zero** GraphBLAS matmul calls at all — it inflates the
total-wall-time denominator without being genuine "vxm work" either, so we do
not treat 7.9% as the headline number; it is reported in the CSV
(`mxm_fraction_of_total_wall`) for transparency only.

**Result vs the 30% threshold: the primary metric (43.6%) CLEARS exit criterion
4's ≥ 30% bar.** Two of eighteen queries — both guarded co-membership /
"guarded `H Hᵀ`" forms — account for all measured `mxm` time, but they are
individually expensive enough (≈3.2–3.3 ms of real `GrB_mxm` time each, on
20,400×20,400-ish sparse operands) relative to the many cheap single-hop
`vxm`/`mxv` calls that the aggregate still clears 30% comfortably.

**Honesty caveats on this number (per the task's request, stated plainly):**

1. **This is a Python prototype's operator mix, not proof of a real Rust/C
   workload's mix.** A pure-Rust engine would not pay python-graphblas's
   per-call Python/CFFI dispatch cost at all, and — more importantly — the
   *relative* balance between cheap, numerous single-hop `vxm` calls and
   expensive, rare `mxm` calls could shift substantially once both sides run at
   native speed: if `vxm` calls are individually cheap in Python largely
   *because* Python overhead is a small fraction of each call already (they are
   real GraphBLAS calls, not synthetic no-ops), removing that overhead in Rust
   would shrink `vxm` time too, not just `mxm` time — so this ratio does not
   simply extrapolate.
2. **The result is sensitive to how heavily the golden-query mix leans on
   co-membership/guarded-matrix operations relative to plain traversal.**
   This experiment ran every golden query in `prototype/tests/` once each (equal
   weight per query, not weighted by any real user's actual query frequency —
   P-005's user interviews, not yet run at time of writing, are the intended
   source of real query-mix weights per docs/PLAN.md). A workload with
   relatively more plain k-hop/reachability traversal and relatively less
   co-membership/analytics would show a lower `mxm` fraction; P-005 evidence
   should be used to re-weight this table once available, per the plan's own
   sequencing (P-004 before P-005, but P-006's go/no-go should sanity-check
   this weighting assumption against real usage).
3. Per the scoping limitation above, **no LAGraph time is measured at all** —
   the "masked/LAGraph work" half of exit criterion 4's wording is answered here
   only by proxy (guarded `mxm`, which is the LAGraph-adjacent primitive
   actually reachable from Python-graphblas), not by measuring LAGraph itself.

**Recommendation:** on this measurement, exit criterion 4 is **met** (43.6% ≥
30%), supporting continuing to recommend SuiteSparse/GraphBLAS over a pure-Rust
`vxm`-only kernel for v0 — but given caveats 1–2 above, this should be treated as
one supporting data point for the go/no-go in P-006, not a closed question; it
would be strengthened by (a) re-running with query weights from P-005's actual
user interviews once available, and (b) if the actual Rust/C relative-overhead
argument in caveat 1 matters to the decision, a comparison against a native
(non-Python) `vxm`-only microbenchmark rather than an in-Python one.
