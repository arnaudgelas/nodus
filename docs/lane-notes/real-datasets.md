# Lane note: T-005 harness on real datasets

Engine `f20a980`; branch `lane/real-datasets`. Changes are confined to `crates/nodus-bench`
(`--path` now honoured by `split`, `readpath`, `checkpoint`; a HIF JSON loader for
`--kind hyper --path`, no new crate), `scripts/`, `docs/`. Nothing here is LDBC SNB: **LDBC was
not run.** Data lives in git-ignored `data/real/`.

## Datasets and terms

| name | source | V | E (directed, after dedup/self-loop drop) | skew (out-degree) | terms |
|---|---|---:|---:|---|---|
| ca-GrQc | SNAP, collaboration, symmetric list | 5 242 | 28 968 | max 81 | SNAP: free for research, cite Leskovec et al. 2007; no licence file |
| soc-Epinions1 | SNAP, trust network | 75 879 | 508 837 | max 1 801, p99 119 | SNAP as above; Richardson et al. 2003 |
| web-Google | SNAP, web graph (Google contest data) | 875 713 | 5 105 039 | max 456, p99 25 | SNAP as above |
| roadNet-CA | SuiteSparse MatrixMarket (`SNAP/roadNet-CA`, symmetric) | 1 971 281 | 5 533 214 | max degree ~12, grid-like | SuiteSparse/SNAP; Leskovec et al. 2009 |
| soc-LiveJournal1 | SNAP, social | 4 847 571 | 68 475 391 | max 20 293, p99 152 | SNAP as above; Backstrom et al. KDD 2006 |
| contacts-high-school | HIF-org/HIF-standard `tutorials/data` | 327 | 172 035 hyperedges, 352 718 memberships | | repo MIT; underlying data is SocioPatterns-derived (via XGI): its own terms apply, **not verified here** |
| email-Enron | same | 148 | 10 885 / 26 914 | | repo MIT; Enron corpus provenance not verified |
| publications | same | 1 960 | 533 / 2 301 | | repo MIT; provenance not verified |

SNAP publishes no formal licence on these pages, only a request to cite. Nothing is
redistributed from this repo (data dir is ignored).

## Commands

```
scripts/fetch-real-datasets.sh                       # + gunzip; LJ is 1.1 GB unpacked
CARGO_TARGET_DIR=$PWD/target-bench cargo build --release -p nodus-bench
scripts/run-real-datasets.sh ; scripts/run-livejournal.sh
# per dataset, e.g.:
nodus-bench memory --json --kind {structural|identified|incidence} --path F --policy every --commits 1 [--transpose]
nodus-bench memory --json --kind hyper --path X.hif.json [--transpose]
nodus-bench split  --json --path F --calls 200 --hops 3 [--policy tiered:1:8 --commits 5]
nodus-bench readpath --path F --calls 64 --hops 3
nodus-bench checkpoint --json --kind structural --path F      # all datasets incl. LJ; HIF with --kind hyper
```
Each memory control is repeated with `--family er --vertices V --edges E` at the dataset's own
size. LJ skips `identified` (would need ~14 GB of side tables) and every ER control (generator
cost). The LJ run is the largest that fit comfortably (peak RSS 7.4-9.1 GB of 24 GiB).

## Results

### 1. Memory model (one level, `every`, B)

| dataset | kind | GraphBLAS level B | model `8(cap(V)+1)+8E(+8E)` | transpose B | Rust heap B | B/entry (no T / T) |
|---|---|---:|---|---:|---:|---|
| ca-GrQc | structural | 297 289 | exact | 297 289 | 22 125 | 11.0 / 21.3 |
| Epinions | structural | 5 119 281 | exact | 5 119 281 | 304 673 | 10.7 / 20.7 |
| web-Google | structural | 49 228 929 | exact | 49 228 929 | 3 504 009 | 10.3 / 20.0 |
| roadNet-CA | structural | 61 042 937 | exact | 61 042 937 | 7 886 281 | 12.5 / 23.5 |
| LiveJournal | structural | 614 912 001 | exact | 614 912 001 | 19 391 441 | 9.3 / 18.2 |
| Epinions | identified | 9 189 976 | exact | 9 189 976 | 130 070 993 | 273.7 / 291.8 |
| web-Google | identified | 90 069 240 | exact | 90 069 240 | 1 336 683 345 | 279.5 / 297.1 |
| roadNet-CA | identified | 105 308 648 | exact | 105 308 648 | 2 134 792 537 | 404.9 / 423.9 |
| web-Google | 2-role incid. | 98 457 858 | = 2(8(cap(V)+1)+8E+1), exact | 215 898 370 (2.19x) | 23 925 125 | 12.0 / 33.1 |
| LiveJournal | 2-role incid. | 1 229 824 002 | | not run | 293 293 965 | 11.1 |
| contacts-HS | hyper | 2 825 849 | exact | 4 918 905 (1.74x) | 691 069 | 10.0 / 23.9 |

Every GraphBLAS byte count equals the memory-model formula to the byte, and every real-graph
value equals the ER control at the same (V,E) to the byte (structural, identified,
incidence, transpose). Degree skew does not touch topology memory.

### 2. Identified side tables (the dominant term) - this one does move

Rust heap per edge, real vs ER at the same V and E:

| | real | ER same (V,E) | real/ER | ER at V=E/10 (memory-model.md) |
|---|---:|---:|---:|---:|
| ca-GrQc | 281.5 | 232.5 | 1.21 | |
| Epinions | 255.6 | 210.8 | 1.21 | |
| web-Google | 261.8 | 227.3 | 1.15 | ~206 |
| roadNet-CA | 385.8 | 369.2 | 1.05 | |

(heap/E; slot-to-gen is included, ~4-9 B). The "~200 B/edge" constant of memory-model.md
section 4 is an ER, V=E/10 figure: it already varies 210-370 B with V/E on ER alone (per-vertex
chunk terms), and real skewed graphs add a further 15-21 %. For capacity planning use
~210-400 B/edge, higher for low-degree graphs. Two more consequences: Identified on LJ would be
~18-25 GB (not run) and Identified is infeasible beyond ~50 M edges on 24 GiB.

### 3. Traversal/gather split (one level, mean ns; gather share by section 7's definition)

| query class | grqc | Epinions | Google | road | LJ | ER-control range |
|---|---|---|---|---|---|---|
| 1-hop | 53 / 0 % | 68 / 9 % | 52 / 4 % | 48 / 4 % | 87 / 7 % | 54-58 / 0-12 % |
| reverse (D-08) | 67 / 0 % | 178* / 0 % | 77 / 10 % | 70 / 4 % | 86 / 19 % | 69-83 / 3-8 % |
| BFS 3-hop (old path) | 15 351 / 79 % | 0.70 ms / 89 % (rerun) | 18 801 / 79 % | 4 379 / 74 % | 5.1 ms / 88 % | 21.8-39.5 us / 83 % |
| property gather | 122 / 58 % | 138 / 61 % | 109 / 52 % | 270 / 54 % | 190 / 73 % | 126-159 / 57-68 % |
| co-membership | 513 / 16 % | 777 / 22 % | 726 / 27 % | 428 / 41 % | 2 350 / 54 % | 549-1 547 / 15-59 % |

(*reverse on Epinions is slower than ER, 178 vs 82 ns, hub in-degree.) Epinions' first 1-level
sweep recorded an outlier BFS row (3.47 ms total / 7.17 ms "topology"); three reruns gave
0.70-0.71 ms / 88.7-89.1 % gather, kept as `split-epinions-1level-rerun.jsonl`. Five levels
(`tiered:1:8`, 5 commits): BFS gather share 59 % / 92 % / 60 % / 46 % for grqc / Epinions /
Google / road; 1-hop topology grows 3.5-4x as in section 7.

After the frontier fix (`readpath`, newfloor split; section 7a had ER 16.5 %):

| | grqc | Epinions | Google | road | LJ | ER control |
|---|---:|---:|---:|---:|---:|---|
| BFS 3-hop speed-up old->fast | 11.8x | 183x | 6.2x | 1.0x | 12.9x | 2.9x / 10x / 5.6x / n.a. |
| gather share, fast path | 0 % | 31 % | 21 % | 46 % | 21 % | 0 / 1 / 3.6 / ~28 % |
| nodes reached (mean) | 118 | 6 065 | 152 | 18 | 16 695 | 226 / 268 / 212 / 34 |

### 4. Read-path sweep, other findings

- **1-hop fast path is slower at large V, on ER too**: after/before 0.36x Google (651 -> 1 815 ns),
  0.17x road (460 -> 2 717 ns), 0.11x LJ (1.07 -> 9.8 us); ER at the same V gives 0.31x. It
  scales with V (per-call O(V) work), not with skew; section 37 only measured V = 10^5 where
  it was a 1.8x win. Worth a ticket on the fast-path owner.
- Unbounded reach 8.4-9x faster on Google/road/LJ (1.4-8x elsewhere); gather 1 col ~210-220 M rows/s
  everywhere (30 M -> 220 M, matches 230 M in 7a) but 3 col falls to ~22 M rows/s on Google (ER 23 M).
- Interned-`String` predicate: 0.44-1.0x on every graph, as in 7a (no win).
- `expand_rows` sweep and `small_frontier_vxm` sweep are in the `readpath-*` files (not analysed here).

### 5. Checkpoint save/load (T-051/T-052; build+save+load in one process, `verified=true` every row)

| dataset | entries | file B | B/entry | save | load | write MB/s | read MB/s | peak RSS build/save/load (MB) |
|---|---:|---:|---:|---:|---:|---:|---:|---|
| ca-GrQc | 28 968 | 318 409 | 11.0 | 6 ms | 8 ms | 50 | 38 | 7/7/11 |
| Epinions | 508 837 | 5 422 949 | 10.7 | 69 ms | 671 ms | 78 | 8 | 67/70/101 |
| web-Google | 5 105 039 | 52 731 933 | 10.3 | 168 ms | 2.9 s | 313 | 18 | 637/637/852 |
| roadNet-CA | 5 533 214 | 68 928 213 | 12.5 | 115 ms | 2.2 s | 601 | 31 | 668/687/904 |
| LiveJournal | 68 475 391 | 634 302 437 | 9.3 | 1.25 s | 34.3 s | 508 | 18 | 7 844/7 856/8 949 |
| contacts-HS (hyper) | 352 718 | 3 515 479 | 10.0 | 14 ms | 109 ms | 246 | 32 | 351/358/370 |
| ER controls (same V,E) | | identical file bytes | | 28-114 ms | 0.29-5.2 s | | 13-19 | |

Disk bytes equal in-memory topology bytes (disk/memory 1.000) on every dataset, byte-identical
to ER at the same (V,E). Save is I/O-rate (0.3-0.6 GB/s) and allocates ~nothing beyond the
build peak (RSS delta <= 19 MB); **load is 10-30x slower than save** (18 MB/s at LJ: 34 s for
0.63 GB) and raises peak RSS by ~1.1 GB (+14 %) at LJ. Skew changes nothing measurable (load on
ER at same size: 3.7 s vs 2.9 s Google, 5.2 s vs 2.2 s road - run-to-run spread, not direction).
Load-time scaling is ~linear (0.5 us/entry at LJ, 0.57 us Google), so a 10^9-edge checkpoint
would take ~9 min to load. Load RSS is not isolated in this single-process mode
(`load_rss_isolated=false`); the build-save/load two-process split was not run.

## Where real skew changes conclusions

1. Topology memory, transposes, checkpoint size: **no change** - formula-exact, byte-identical to ER.
2. Identified side tables: **+5 % to +21 %** over ER at equal (V,E); the "~200 B/edge" constant is
   specific to V=E/10 (210-405 B/edge in this sweep).
3. Split: the section-7 qualitative verdicts hold on every graph (1-hop/reverse/co-membership
   topology-bound; property gather and old BFS gather-bound). What shifts is magnitude:
   frontier size (6 065 nodes mean on Epinions, 16 695 on LJ vs ~230 on ER) makes BFS 3-hop
   cost 0.1-5 ms and per-probe variance very large (8 BFS probes; one hub changes the mean 5x),
   and the **post-fix gather share rises from 0-4 % (ER) to 21-31 %** where fan-out is high
   (Epinions, Google, LJ), though still below the gather-bound threshold. On road-like
   bounded-degree graphs the 3-hop frontier is ~18 nodes, the fast path buys nothing (1.0x) and
   gather share is 46 %: section 7a's "no longer gather-bound" is fragile there.
4. Section 9's statement that skew "would change the query-class split" is borne out only as
   above; the constants of section 4 are unaffected.

## Not run / caveats

- LDBC SNB: not run (generator/loader not available in this lane); no LDBC claim is made.
- Identified, any ER control, transposed incidence at LJ scale (10^8-class), and multi-level
  memory/splits on LJ: skipped for RAM/time. 5-level split on Epinions/Google/road/grqc only.
- Real hypergraphs available were tiny (<= 353 k memberships) and have |V| of 148-1 960 nodes,
  so they say little about hypergraph scaling; HIF split/readpath were not run (those harnesses
  are binary-graph only).
- BFS split uses 25 probes (8 in `readpath`) spread over slot space; on skewed graphs this is
  noisy (seen once on Epinions). Timings are single runs, no repeats except the Epinions rerun.
- Dataset dirs/archives are ~3 GB under `data/real/` (ignored); not committed.
- LJ load time includes only harness parsing separately (not in engine figures).
