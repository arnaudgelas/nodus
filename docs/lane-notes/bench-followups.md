# Lane note: benchmark follow-ups (hypergraph read path, larger hypergraphs, isolated checkpoint RSS, identified at scale, repeats)

Branch `lane/bench-followups` on `lane/real-datasets` (engine `f20a980`). Changes: `crates/nodus-bench`
(new modules `hyperpath`, `hyperfmt`, `ckpt2`, `followups`; `main.rs` gets a 4-line dispatch; `load.rs`
gains `#sample=N` and the Benson loader hook), `scripts/`, `docs/`. Raw results:
`docs/measurements/real-datasets/{hyperpath,ckpt-ab,ckpt2,rep-,agg-,memory-}*`. Machine: 24 GiB M-series,
shared with other lanes and **loaded and noisy during these runs** (see spreads); release build.

## Commands

```
nodus-bench hyperpath --path F [--calls N] [--reps R] [--frontier K] [--json]   # F = HIF JSON or Benson -nverts.txt
nodus-bench ckpt2 --kind structural|hyper --path F --dir D [--mode a|b|both] [--a-reps N] [--reps R]
scripts/run-bench-followups.sh hyper|repeats|ckpt|identified     # SIP: DYLD is set per invocation
scripts/ckpt-ab.sh NAME KIND FILE REPS                            # interleaved v1 vs v2(CRC) binaries
scripts/aggregate-repeats.py run1.jsonl run2.jsonl ...            # median/min/max/spread
nodus-bench memory --kind identified --path 'soc-LiveJournal1.txt#sample=20000000'
```
`cargo test -p nodus-bench` 45+1 pass, `cargo clippy -p nodus-bench --all-targets` only the pre-existing
`items_after_test_module` in `report.rs`, `cargo deny check` ok.

## 1. Datasets and terms

| name | source | V | hyperedges | memberships | terms |
|---|---|---:|---:|---:|---|
| tags-stack-overflow | Cornell ARB (Benson) `tags-stack-overflow.tar.gz`, via Google Drive link on the dataset page | 49 998 | 14 458 875 (timestamped simplices, duplicates kept) | 42 920 549 | ARB page: only "please cite Benson et al., PNAS 2018"; **no licence stated**. README: derived from the Stack Exchange dump on archive.org (its licence not checked here). XGI-data's Zenodo record 21938788 (HIF JSON, 4.2 GB, **not fetched**) declares CC-BY-4.0 |
| threads-stack-overflow | same, `threads-stack-overflow.tar.gz` | 3 455 073 id slots (2.68 M used, ids sparse) | 11 305 343 | 25 577 823 | same; Zenodo 21938825 declares CC-BY-4.0 (not fetched) |
| contacts-HS, email-Enron, publications | HIF-org tutorial data (earlier lane) | 327 / 148 / 1 960 | 172 035 / 10 885 / 533 | 352 718 / 26 914 / 2 301 | repo MIT; provenance not verified |

Selection: XGI-data's `index.json` (51 datasets) ranks tags-SO (42.9 M memberships) and threads-SO (25.6 M)
first; the next is 12.7 M. Both were run. Also looked at: Cornell ARB index (all Google-Drive hosted).
Not checked: HIF-org beyond the three tutorial files, Zenodo search, other repositories. Only the
simplex files were extracted (times/labels not needed). 14.5 M-hyperedge tags-SO fits in 24 GiB (build peak
5.5 GB). Data is in the worktree's ignored `data/real/`.

## 2. Hypergraph split + read path (`hyperpath`), oracle-checked

The oracle is the input list plus an inverted index built in the harness (no GraphBLAS). Checked before any
timing; a mismatch exits non-zero. **All checks pass on all five datasets** (0 mismatches): `members` for
every hyperedge (strided 200 000 sample where larger, marked `*` in the JSON), `incident` for every vertex
(sampled on threads), comembership frontier and hyper-expand for the timed 1- and 16-vertex frontiers,
matrix form equal to the oracle when under budget (small HIF) or exactly the cardinality guard when over
(tags and threads: sum|e|^2 = 148.5 M > 50 M budget, refusal estimate matched), role AND/OR and
members-of-AND on co-member pairs. HIF files have one role (`member`), so "role intersection" is the
same-role conjunction "v1 and v2 both in the hyperedge"; two-role HIF semantics were not measured.

Per call, median over reps [min-max]; reps = 5 (HIF, 1000 calls), 3 (SO sets, 200 calls). topology =
raw `levels_row`/`levels_col`; gather share = 1 - topology/total; **slot = a benchmark-local slot-level
dedup path, not an engine path** (the engine has none for hyper relations).

| op | publications | email-Enron | contacts-HS | tags-SO | threads-SO |
|---|---|---|---|---|---|
| members | 73 ns / 17 % | 67 ns / 14 % | 524 ns [232-756] / 39 % | 2.7 us [0.5-7.5] / 0 % | 341 ns / 0 % |
| incident | 45 ns / 23 % | 311 ns / 19 % | 1.66 us / 43 % | 20.6 us / 55 % | 303 ns / 12 % |
| comembership frontier k=1: total | 477 ns | 39 us [21-262] | 388 us [317-712] | 16.0 ms [8.8-20.4] | 2.45 us |
| ... gather share / slot-path time | 64 % / 179 ns | 52 % / 21 us | 58 % / 241 us | 83 % / 3.4 ms | 0 % / 0.9 us |
| comembership frontier k=16: total | 5.7 us | 1.09 ms | 9.8 ms | 16.2 ms | 63 us |
| ... gather share / slot-path time | 57 % / 2.9 us | 56 % / 0.66 ms | 71 % / 3.6 ms | 42 % / 8.1 ms | 30 % / 31 us |
| hyper-expand k=1 / k=16 (same code path) | 473 ns / 5.7 us | 95 us / 1.09 ms | 390 us / 10.1 ms | 15.9 / 15.3 ms | 1.8 / 68.8 us |
| role AND (v1,v2 co-members): total | 374 ns | 61 us | 223 us | 40.9 ms | 24.5 us |
| ... gather share / raw topology | 70 % / 108 ns | 95 % / 2.1 us | 94 % / 8.5 us | 92 % / 3.3 ms | 88 % / 3.0 us |
| comembership matrix (mxm) form | 153 us | 2.0 ms | 95 ms | refused | refused |
| result size mean (k=1 comem / AND) | 5.8 / 1.2 | 37 / 285 | 37 / 509 | 353 / 22 910 | 17 / 1.3 |

What it says: (1) `members`/`incident` are ns-to-us and not gather-bound except on hub tags; (2) the
frontier operators are 40-80 % gather on small data and hub-dominated on tags-SO (cost follows the
incident-hyperedge count of a hub, not the result size: 16 ms for a 353-vertex result); a slot-level
dedup path would be 1.6-4.7x faster than the `HashSet<VertexId>` path (a bound, not an engine feature;
binary relations got 5-13x from their slot path); (3) **role AND is 88-95 % gather** (HashSet of `EdgeId`)
and 3.5-30x slower than the raw intersection (12.6x on tags-SO); (4) the guarded matrix form is 50-320x slower than the
frontier form wherever it is allowed, and the guard refuses it at SO scale as designed. Frontier vs
hyper-expand differences within a column are the same code path, i.e. noise: expect +-10-30 % (more at
Enron/contacts-HS where the spread is 10x). Memory model, hyper 1-role incidence, exact to the byte
at both new sizes: `8(cap(V)+1)+8M+1` = 343 888 689 B (tags, cap 65 536) and 238 177 025 B (threads,
cap 2^22); transpose adds `8(cap(E)+1)+8M+1`-class bytes: +477.6 MB (+139 %) and +338.8 MB (+142 %).
Rust heap 1.4 B and 2.3 B per membership. Build peak RSS 5.5 GB (tags), 3.6 GB (threads).

## 3. Checkpoint, process A builds+saves, process B only loads (`ckpt2`)

B reports its own peak RSS, wall time, and verifies the loaded relation entry-for-entry against the **input
file** (not process A). All rows `verified=true`. v1 = base format (no checkpoint CRC); v2 = CRC32C trailer.
The base does **not** contain the CRC format (`FORMAT_VERSION = 1`); it lives on `lane/checkpoint-crc`
(`0701d17`). For the v2 column only, that branch's `crates/nodus-store/src/checkpoint.rs` was overlaid,
built into a separate binary, and the overlay reverted (nothing committed). v1/v2 runs were **interleaved**
(`ckpt-ab.sh`) so both saw the same load. Load reads a file written seconds before, so it is page-cache
warm (`purge` needs root).

| dataset (entries) | file B v1 / v2 | load v1 | load v2 | load transient heap peak | peak RSS in B | save v1 -> v2 | save peak heap v1 -> v2 |
|---|---|---|---|---|---|---|---|
| web-Google (5.1 M) | 52 731 933 / +16 | 1.28 s [1.26-1.41] | 1.37 s [1.34-1.40] | 403 MiB (83 B/entry) | 755-757 MiB (both) | 112 -> 155 ms | 152 -> 216 MiB |
| LiveJournal (68.5 M) | 634 302 437 / +16 | 44.2 s [39.8-48.5] | 58.9 s [44.2-76.2] | 5 523 MiB (85 B/entry) | 3.8-6.9 GiB (unstable) | 2.2 -> 2.5 s | 2 104 -> 3 128 MiB |
| tags-SO hyper (42.9 M) | 401 924 363 / +16 | 22.6 s [21.1-34.2] | 24.2 s [22.2-27.1] | 3 282 MiB | 4.3-6.0 GiB (unstable) | 1.11 -> 1.42 s | 1 103 -> 1 615 MiB |
| threads-SO hyper (25.6 M), v1 only | 297 218 871 | 16.6 s [16.5-16.7] | - | 1 983 MiB | 3 449-3 451 MiB | 1.26 s | 445 MiB |

- **Load allocates ~9x the file in transient Rust heap** (83-85 B/entry, deterministic) while the final
  level is ~9 B/entry: load is not streaming. Isolated, load alone peaks above the build's own RSS on
  web-Google (757 vs 607 MiB, +25 %).
- **RSS is unreliable here under memory pressure** (macOS counts compressed pages out): identical LJ loads
  read 3.8, 4.4, 5.1, 6.5, 6.9 GiB. Use the heap peak, which is deterministic, for LJ/tags; only web-Google
  and threads (no pressure) have stable RSS.
- CRC cost: file +4 B per file; web-Google load **+5 %** (the A/B ranges do not overlap), save **+38 %**, save
  peak heap **+64 MiB / +1.0 GiB (LJ) / +0.5 GiB (tags)** (it buffers each file to checksum it), load heap peak
  unchanged. At LJ/tags scale the load timing noise (40-76 s) exceeds the CRC cost: not resolvable.
- Orchestrated `ckpt2-v1-base-*` runs (a-reps 3, reps 5 on Google) were taken under heavier load (Google
  load 2.6-5.6 s); kept as raw, superseded by the `ckpt-ab-*` rows above.

## 4. Identified relations at larger scale

RAM: 24 GiB total, 55-63 % free (~13-15 GB) at run time; the 40 GB gate cannot be met on this machine, so
full LiveJournal identified was **not run**. Run instead at the largest sizes that fit, 3 runs each (bytes are
deterministic, identical across runs; build time median [min-max]):

| input | V | E | GraphBLAS level B | Rust heap B | heap B/edge | total B/edge | build |
|---|---:|---:|---:|---:|---:|---:|---|
| web-Google | 875 713 | 5 105 039 | 90 069 240 | 1 336 683 345 | 261.8 | 279.5 | 6.0 s [3.8-9.1] |
| LiveJournal, 20 M-edge Bernoulli edge sample (`#sample=`) | 4 847 571 | 19 998 160 | 387 079 432 | 5 445 523 725 | 272.3 | 291.7 | 27.6 s [26.5-45.2] |

Both inside the 210-405 B/edge band; the sample keeps V = 4.8 M (V/E = 0.24 vs LJ's 0.07), so per-vertex
terms are larger than in full LJ. A straight extrapolation to full LJ (68.5 M edges) gives ~20 GB total, i.e.
infeasible on 24 GiB, consistent with the earlier 18-25 GB estimate. That is an extrapolation, not a measurement.

## 5. Repeats (3 runs; median [min-max]; `agg-*.tsv`)

Divergences from `real-datasets.md` (single runs):

| earlier single run | now (median of 3) |
|---|---|
| Epinions BFS 3-hop old->fast **183x** | **13.1x** (old 1.01 ms, fast 77 us). The 183x came from the outlier old-path row; the fast path was never 183x |
| Epinions fast-path gather share 31 % | 35 % [34-37] |
| grqc BFS speed-up 11.8x / Google 6.2x | 13.0x [12.3-13.7] / 5.6x [4.5-6.3] |
| 1-hop fast path slower at large V: Google 0.36x, road 0.17x | 0.37x [0.35-0.40], 0.15x [0.15-0.20]: **confirmed** |
| road BFS 3-hop 1.0x, gather 46 % | 0.95x [0.93-0.98], gather 45 % [43-47] |
| road old BFS 4 379 ns, 74 % gather | 2 458 ns [2 395-2 515], 53 % [52-55] |
| grqc 1-hop gather share 0 % | 15 % (range 0-31 %): ns-scale shares are noise, +-20 points |
| property gather share 52-73 % | 42-46 % (Epinions 46 %, Google 43 %, road 43 %, grqc 42 %) |
| web-Google load 2.9 s (18 MB/s) | 1.3 s (41 MB/s) interleaved; the 2.9 s was machine load |
| load RSS +1.1 GB over build at LJ, "+14 %" | not reproducible as RSS; isolated heap peak 5.5 GiB, see section 3 |

Unchanged: interned-String predicate 1.0x everywhere; unbounded reach 7.8-10.5x; predicate i64/bool 1.3-1.45x
(road is too noisy: spreads up to 1.3 of the median). LiveJournal was not repeated for split/readpath (cost);
road's unbounded runs vary 3x run to run (0.83-3.05 s) under load.

## Not run / caveats

- LDBC SNB: not run. HIF-org/Zenodo not searched beyond the XGI index above; Zenodo HIF copies not fetched.
- Full-LJ identified; transposed 2-role incidence at LJ scale; multi-level hyper runs; `hyperpath` on
  multi-role hypergraphs (no such real file was fetched).
- LJ and tags checkpoint RSS: unreliable under pressure (stated above); CRC load overhead at those scales
  is below the noise floor.
- Hyperedges in the Benson files are timestamped simplices: duplicate sets are kept as separate
  hyperedges (tags-SO has 5.7 M unique of 14.5 M).
- Timings were on a shared, loaded machine; threads-SO ran when it was quiet (tight spreads), the HIF and
  tags runs were not. Compare only within a table row family.
