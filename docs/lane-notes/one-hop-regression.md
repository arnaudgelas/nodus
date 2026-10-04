# Lane note: 1-hop fast-path regression at large vertex counts

Branch `lane/one-hop-regression` (from `lane/real-datasets`). Read side only; changes are in
`crates/nodus-algo/src/frontier.rs` and a `nodus-bench onehop` probe. Raw records:
`docs/measurements/one-hop/{before,after}.txt`.

## Root cause (measured, not inferred)

`Scratch::reset_mask(cap)` ran at the start of **every** `k_hop_slots`/`reach_slots`/
`expand_slots` call and zero-filled two `cap/64`-word bitmaps (`mask`, `result_mask`); the
walk/closure `reach` also kept a `cap`-sized `u32` epoch-stamp array and `reach_slots` allocated
a third `cap/64` bitmap per call. That is O(|V|) work for a 1-hop probe that returns ~6 slots.
The old path is a `HashSet<VertexId>` whose cost is independent of |V| (0.6 us flat).

Evidence (`nodus-bench onehop`, ER 6 edges/vertex, before the fix):
the slot path's time grows with V and tracks a bare zero-fill of the same two bitmaps:
V=1e6: new 2.69 us, bare reset 2.10 us; V=5e6: new 10.00 us, bare reset 5.93 us; V=1e5: 0.42 vs
0.21. The old path stays at 0.60-0.64 us at every V. The remainder over the bare reset
(~2-4 us at 5e6) is the cache/TLB cost of touching 1.2 MB of freshly zeroed bitmaps plus
the single random bit probes into them. A fresh `Scratch` per call (what `Query::expand` does)
was no better (`new_fresh_us` == `new_us`), so reuse of the scratch did not help: the clear was
inside the call. Skew is irrelevant (ER control reproduces web-Google: 0.23x vs 0.28x).
Mechanism check: the crossover where reset ~= old-path time (~0.6 us) is V~2-3e5, matching the
observed flip between 1e5 (1.4x) and 3e5 (0.5x).

## Fix

New `Visited` set (frontier.rs) used for all four membership structures (visited mask, result
mask, per-step dedup; the epoch-stamp array is gone): an open-addressing table of the slots
actually seen, **promoted to a dense bitmap only when it holds > cap/2048 slots** (min 64).
Cost per call is O(slots touched); a dense bitmap is cleared wholesale only after it was
needed, so the clear is amortised against >= cap/2048 inserts. The promotion divisor was
derived from measurement, 3-hop over LiveJournal (28.8k results, cap 4.85M): 829 us at cap/128
(the byte break-even), 582 us at /512, 480 us at /2048. 1-hop, ER 5e6 and 1e6 are identical at
all three. No change to semantics, the public API, or nodus-core.

Guards: `frontier::visited_tests` (a 20-slot set over cap 2^40 must not allocate a bitmap;
promotion/reuse vs a `HashSet` model), `tests/read_path_oracle.rs` unchanged and green, and
`nodus-bench onehop` as the documented benchmark guard (old vs new at the given scale; the
ratio must be >= 1 at every V, run `--family er --vertices V --edges 6V` for V in
1e5..5e6 plus any real graph).

## Before/after (before = HEAD frontier.rs, same harness, same machine, 400 probes)

old = `nodus_core::k_hop` (HashSet), new = slot path incl. id materialisation. Ratio = old/new,
>1 means the fast path wins. 3-hop and unbounded columns use 50 and 8 probes.

| graph | V | 1-hop old us | before: slot path us (old/new) | bare mask-reset us | after: slot path us (old/new) | 3-hop old/new before -> after | unbounded old/new before -> after |
|---|---:|---:|---|---:|---|---|---|
| ER (6 edges/vertex) | 100000 | 0.60 | 0.42 (1.43x) | 0.21 | 0.10 (5.50x) | 12.9x -> 8.5x | 7.9x -> 6.6x |
| ER (6 edges/vertex) | 300000 | 0.63 | 1.23 (0.51x) | 1.03 | 0.11 (5.64x) | 8.9x -> 9.1x | 7.7x -> 6.2x |
| ER (6 edges/vertex) | 1000000 | 0.64 | 2.69 (0.24x) | 2.10 | 0.09 (5.89x) | 7.0x -> 8.8x | 5.7x -> 4.4x |
| ER (6 edges/vertex) | 3000000 | 0.63 | 5.69 (0.11x) | 3.93 | 0.10 (5.70x) | 3.2x -> 9.1x | 5.6x -> 4.3x |
| ER (6 edges/vertex) | 5000000 | 0.64 | 10.00 (0.06x) | 5.93 | 0.09 (5.89x) | 2.3x -> 8.9x | 6.1x -> 4.7x |
| ER (6 edges/vertex) | 875713 | 0.60 | 2.58 (0.23x) | 2.10 | 0.10 (5.40x) | 6.0x -> 9.4x | 5.3x -> 4.3x |
| ca-GrQc.txt | 5242 | 0.58 | 0.12 (4.83x) | 0.01 | 0.11 (5.18x) | 11.1x -> 9.1x | 9.0x -> 6.9x |
| soc-Epinions1.txt | 75879 | 0.70 | 0.39 (1.79x) | 0.17 | 0.11 (5.91x) | 12.6x -> 10.1x | 8.8x -> 7.0x |
| web-Google.txt | 875713 | 0.60 | 2.11 (0.28x) | 1.74 | 0.10 (6.60x) | 5.6x -> 8.6x | 7.8x -> 6.2x |
| roadNet-CA.mtx | 1971281 | 0.41 | 3.30 (0.12x) | 3.19 | 0.09 (4.00x) | 0.9x -> 3.7x | 8.7x -> 6.9x |
| soc-LiveJournal1.txt | 4847571 | 1.22 | 10.27 (0.12x) | 6.13 | 0.16 (6.75x) | 9.5x -> 7.9x | 8.4x -> 7.1x |

Honest notes: unbounded `Reach` (frontiers of 10^5-10^6 slots) is a little less favourable
after the fix (e.g. 7.9x -> 6.2x on web-Google) because it now pays the sparse-table phase
before promotion and a per-step clear; it is still 4.3-7.1x faster than the old path everywhere.
3-hop on small-V graphs also drifts down (12.9x -> 8.5x at 1e5). roadNet-CA 3-hop was 0.86x
before (slower than old) and is 3.7x after. Nothing measured is below 1.0x after the fix.
Timings are single runs on a shared machine (other lanes active): treat +-10% as noise.

## What remains

- `Query::expand`/`reach` construct `Scratch::new()` per call (0.25-0.45 us vs 0.1 us reused,
  still faster than old at every scale); a per-thread scratch would recover that.
- The `Identified` (side-table) expander arm is unchanged and not covered by this probe.
- Large-frontier unbounded closure could keep one bitmap across hops instead of a sparse phase
  per call; not done (no measured loss versus old path).
