# Memory model (T-085)

**What this is.** Measured bytes per vertex and per edge for each relation kind, broken down
by component, with and without the D-08 cached transpose, and as a function of level count.
Every number here was produced by `crates/nodus-bench` (T-005) on the machine and build
stated below. Nothing is extrapolated. Where a figure is derived by subtracting two
measurements the subtraction is shown. Where something was not measured it says so.

**Machine and build.** Apple Silicon, 14 cores, 24 GiB RAM, macOS 26.5.2 (Darwin 25.5.0),
arm64. `rustc 1.98.1 (48a229cea 2026-09-01) (Homebrew)`, **`--release`** (`lto = "thin"`).
Vendored SuiteSparse:GraphBLAS 10.5.1, **OpenMP ON** (`libomp` at
`/opt/homebrew/opt/libomp`). Engine at `v0-engine` = `18dfe8d`. The machine was shared with
other build jobs during these runs; that affects the wall-clock columns, not the byte
columns — byte figures come from exact counters, not from sampling.

## 1. How to re-run this

```sh
git checkout --detach v0-engine                       # 18dfe8d
git submodule update --init --depth 1 vendor/GraphBLAS
cargo build --release -p nodus-bench

# one configuration -> one JSON record on stdout
cargo run --release -q -p nodus-bench -- memory --json \
    --kind structural --edges 1000000 --policy every --commits 1

# the CI sweep: every kind, small, ~10 s
cargo run --release -q -p nodus-bench -- quick
```

`cargo run` is the documented invocation because it sets the dylib search path for the
vendored `libgraphblas`; the bare binary needs `DYLD_FALLBACK_LIBRARY_PATH` pointed at
`target/release/build/graphblas-sys-*/out/build`. Each table below names the command that
produced it. Generators are pure functions of `(family, parameters, seed)`, so a
`(kind, edges, seed, policy, commits)` tuple names exactly one measurement.

**The raw records behind every table here are in
[`docs/measurements/t085/`](measurements/t085/README.md)** — the newline-delimited JSON
`nodus-bench` emitted, one object per run, each carrying its own machine and build
description. Nothing in this document was typed by hand from a terminal; every figure can be
checked against those files.

## 2. Method

The engine's memory lives in **two heaps**, and that is what makes a component breakdown
possible at all:

- **GraphBLAS matrix arrays** (`Ap/Ah/Ai/Ax`). Per D-33'' Rust owns these arrays, but
  allocates them through *GraphBLAS's own arena-0 `malloc`* (`graphblas::container`'s
  `graphblas_malloc_fn`), because GraphBLAS must be able to free them. A Rust global
  allocator therefore never sees them. They are read **exactly** through
  `nodus_core::level::Level::arena_bytes()` and `::transpose_bytes()` — the same accessors
  `V0-SCAFFOLD-STATUS.md` §28's table used — summed over every level and, for the
  hyper-backed kinds, every role.
- **Everything else** — identified side tables, property column chunks, slot→gen vectors,
  the `Vec<Arc<Level>>` spines, relation-name `String`s — is ordinary Rust heap. A counting
  global allocator (`nodus_bench::meter::Counting`) tracks live bytes exactly.

The two are disjoint by construction, so they add. **Peak RSS**
(`getrusage(RUSAGE_SELF).ru_maxrss`, bytes on macOS) is the independent upper bound: it also
carries allocator fragmentation, transient build copies, the binary, thread stacks and
GraphBLAS's own bookkeeping, so it is always larger than the component sum.

Each configuration runs in **its own process**, so its peak RSS is its own. Within a process:

1. Meter. Generate the graph deterministically. Meter again — the difference is the
   *harness's* input edge list (exactly 16 B/edge), excluded from every engine figure.
2. Build the database: declare the relation, allocate vertices in one commit, write topology
   over `--commits` further commits. Then **drop the harness's own `Vec<VertexId>`** (8 B per
   vertex), keeping one id as a probe, and meter: that delta is the engine's Rust heap.
3. Read `arena_bytes()` over the levels and roles.
4. With `--transpose`, do one reverse read so every level's D-08 cache is populated, then
   read `transpose_bytes()`.
5. With `--column`, write one property per vertex in a further commit and record the
   Rust-heap delta.

### Known perturbations, stated rather than hidden

- `WorkingSnapshot` cannot hand out `&VertexSlotAllocator` and `&mut Working…Relation` at
  once, so a mutation closure must clone the allocator — which is what every `nodus-core`
  timing test does too. That transient costs `4 × slot_count` (4 MB at 10⁶ vertices, 40 MB at
  10⁷), and the same again for the edge allocator on the `Identified`/hyper paths. It is
  freed before any reading is taken, so it affects **peak RSS only**, never the components.
- The property-column reading is only clean on `Structural`. The column arrives in its own
  commit, and for `Identified` that commit also republishes a 200 MB+ side-table structure
  whose `HashMap` rebuild noise swamps an 8 MB column — an early run measured a *negative*
  column delta of −18.6 MB this way. Columns are therefore measured on `Structural`; a column
  is orthogonal to topology, so the result carries over.
- `bytes_per_edge` divides by **stored entries** (`adds` nnz over all levels and roles), not
  by `add_edge` calls: one binary edge is two memberships in the 2-role incidence kind, and
  one hyperedge is `|e|` memberships. Per-binary-edge figures are given where they differ.

## 3. Headline table

`--policy every --commits 1` (one level), Erdős–Rényi, seed 1, no property column.

```sh
cargo run --release -q -p nodus-bench -- memory --json --kind <K> --edges <E> \
    --policy every --commits 1 [--transpose]
```

### 10⁶ stored entries, 10⁵ vertices

| kind | Tᵀ | entries | GraphBLAS levels (B) | transpose (B) | Rust heap (B) | of which slot→gen (B) | peak RSS (B) |
|---|---|---:|---:|---:|---:|---:|---:|
| `Structural` | off | 1 000 000 | 9 048 585 | 0 | 401 141 | 400 000 | 183 631 872 |
| `Structural` | on | 1 000 000 | 9 048 585 | 9 048 585 | 401 653 | 400 000 | 183 615 488 |
| `Identified` | off | 1 000 000 | 17 048 584 | 0 | **208 048 341** | 4 400 000 | 499 154 944 |
| `Identified` | on | 1 000 000 | 17 048 584 | 17 048 584 | 208 048 853 | 4 400 000 | 497 483 776 |
| 2-role incidence | off | 2 000 000 | 18 097 170 | 0 | 4 402 085 | 4 400 000 | 297 877 504 |
| 2-role incidence | on | 2 000 000 | 18 097 170 | **32 777 234** | 4 403 109 | 4 400 000 | 300 564 480 |
| `HyperRelation` | off | 1 000 186 | 9 050 073 | 0 | 1 201 605 | 1 200 000 | 113 180 672 |
| `HyperRelation` | on | 1 000 186 | 9 050 073 | 10 098 649 | 1 202 117 | 1 200 000 | 127 778 816 |

### 10⁷ stored entries, 10⁶ vertices

| kind | Tᵀ | entries | GraphBLAS levels (B) | transpose (B) | Rust heap (B) | of which slot→gen (B) | peak RSS (B) |
|---|---|---:|---:|---:|---:|---:|---:|
| `Structural` | off | 10 000 000 | 88 388 617 | 0 | 4 001 141 | 4 000 000 | 1 234 337 792 |
| `Structural` | on | 10 000 000 | 88 388 617 | 88 388 617 | 4 001 653 | 4 000 000 | 1 401 143 296 |
| `Identified` | off | 10 000 000 | 168 388 616 | 0 | **2 105 667 581** | 44 000 000 | 3 546 202 112 |
| `Identified` | on | 10 000 000 | 168 388 616 | 168 388 616 | 2 105 668 093 | 44 000 000 | 4 836 261 888 |
| 2-role incidence | off | 20 000 000 | 176 777 234 | 0 | 44 002 085 | 44 000 000 | 2 742 599 680 |
| 2-role incidence | on | 20 000 000 | 176 777 234 | **428 435 474** | 44 003 109 | 44 000 000 | 2 742 599 680 |
| `HyperRelation` | off | 9 994 673 | 88 346 001 | 0 | 12 001 605 | 12 000 000 | 1 064 927 232 |
| `HyperRelation` | on | 9 994 673 | 88 346 001 | 96 734 609 | 12 002 117 | 12 000 000 | 1 174 798 336 |

`HyperRelation` is one role `member` with sizes `uniform:2:8` (mean 5), so 10⁶ memberships is
≈ 200 000 hyperedges and 10⁷ is ≈ 2 000 000. The 2-role incidence relation stores one
hyperedge per binary edge, so 10⁶ *binary edges* is 2 × 10⁶ memberships.

### 10⁸ stored entries, 10⁷ vertices — `Structural` only

10⁷ left obvious headroom for `Structural`, so 10⁸ was attempted for that kind. **It fit, and
the machine swapped while it did.**

| kind | entries | GraphBLAS levels (B) | Rust heap (B) | slot→gen (B) | peak RSS (B) | peak live Rust heap (B) | build |
|---|---:|---:|---:|---:|---:|---:|---:|
| `Structural` | 100 000 000 | 934 217 737 | 40 001 141 | 40 000 000 | 5 774 114 816 | 10 754 391 344 | 156.4 s (+19.9 s to generate) |

The model of §4 holds to the byte at this scale too: `8·(2²⁴ + 1) + 8·10⁸ + 1 =
934 217 737`. Totals: **9.74 B per edge, 97.4 B per vertex** — within 5 % of the 10⁶ and 10⁷
figures, so the constants are flat over two decades.

**It swapped.** Peak *live Rust heap* was 10.75 GB while peak RSS was 5.77 GB: more than
4 GB of live allocation was paged out while resident. System swap use rose to 6.5 GB during
this run. Most of that live heap is the **harness's own input**, not the engine — the
`Vec<(u64,u64)>` edge list is 1.6 GB and the Erdős–Rényi rejection-sampling `HashSet` several
GB more — which is why the 156 s build time should be read as "this machine, while paging",
not as an engine figure. The engine's own resident footprint at 10⁸ edges is 974 MB.

### Largest scale that actually fit

- `Structural`: **10⁸ edges / 10⁷ vertices**, with swapping (above).
- `Identified`, 2-role incidence, `HyperRelation`: **10⁷**, comfortably — the worst peak RSS
  at 10⁷ was `Identified`'s 4.84 GB of 24 GB.
- 10⁸ was **not attempted for `Identified`** (note: the real-dataset sweep puts the constant at 210-400 B/edge, so ≈ 21-40 GB; Identified is infeasible beyond ~50 M edges on 24 GiB): the measured side tables are 206 B per edge, so
  10⁸ edges is ≈ 20.6 GB of `HashMap`/`BTreeMap`/`Vec` nodes on a 24 GB machine already
  several GB into swap from other jobs. That sentence is a **prediction from a measured
  constant, labelled as such**, not a measurement.

## 4. The derived constants

Every figure below is the *model* the measurements imply; each one was then checked against
the measured byte counts **exactly**, to the byte. `cap(n)` is the next power of two ≥ `n`
(D-10' candidate B).

### Topology (GraphBLAS arrays), per level

```
adds    = 8·(nrows + 1)      Ap, one u64 row pointer per row plus the terminator
        + 8·nnz              Ai, one u64 column index per stored entry
        + |Ax|               1 byte if iso (BOOL), else 8·nnz (Identified's UINT64 EdgeId)
```

`nrows = cap(|V|)` for every kind. The transpose is the same formula with
`nrows := ncols`, so for the square kinds it is byte-identical to the level and for the
rectangular (hyper-backed) kinds it is `8·(cap(#hyperedges) + 1) + 8·nnz`.

Worked checks (measured value on the right):

| | model | measured |
|---|---:|---:|
| `Structural`, 10⁶ entries, 10⁵ vertices | 8·131 073 + 8·10⁶ + 1 | **9 048 585** |
| `Structural`, 10⁷ entries, 10⁶ vertices | 8·1 048 577 + 8·10⁷ + 1 | **88 388 617** |
| `Identified`, 10⁷ entries | 8·1 048 577 + 8·10⁷ + 8·10⁷ | **168 388 616** |
| incidence, 10⁷ binary edges, 2 roles | 2·(8·1 048 577 + 8·10⁷ + 1) | **176 777 234** |
| incidence transpose, 10⁷, 2 roles | 2·(8·(2²⁴ + 1) + 8·10⁷ + 1) | **428 435 474** |
| hyper transpose, ≈2·10⁶ hyperedges | 8·(2²¹ + 1) + 8·9 994 673 + 1 | **96 734 609** |

So, per component:

| component | constant | note |
|---|---|---|
| topology, `Structural` / hyper role | **8 B per stored entry** | `Ai`, one `u64` |
| topology, `Identified` | **16 B per stored entry** | `Ai` + `Ax` (the representative `EdgeId`) |
| topology, any kind | **+ 8 B per `cap(|V|)` slot, per level** | `Ap` — paid whether or not the row is occupied |
| cached transpose, square kinds | **× 2** on both of the above | exactly, as §28 already reported |
| cached transpose, hyper-backed kinds | 8 B/entry + 8 B per `cap(#hyperedges)` slot | **can exceed the level**: 2.42× for incidence at 10⁷ |
| slot→gen (`Vec<u32>`, D-05) | **4 B per vertex slot**, + 4 B per edge slot | `Identified`/incidence/hyper mint `EdgeId`s, `Structural` does not |
| `Identified` side tables | **203.6 B/edge at 10⁶, 206.2 B/edge at 10⁷** (ER, V = E/10) -- **superseded-by 210-400 B/edge** (real-dataset sweep, `docs/lane-notes/real-datasets.md` §2; the constant varies 210-370 B with V/E on ER alone and real skewed graphs add +5 % to +21 %: ca-GrQc 281.5, Epinions 255.6, web-Google 261.8, roadNet-CA 385.8 B/edge) | derived; see below |
| property column, `I64` | **532 480 B per 2¹⁶-slot chunk** = 8.125 B/slot when full | 8 B data + 1 validity bit |
| property column, `Bool` (= a label) | **73 728 B per chunk** = 1.125 B/slot when full | 1 B data + 1 validity bit |

**The side-table constant is a difference of two measurements**, not a direct reading:
`Identified`'s Rust heap minus `Structural`'s at the same graph and scale, minus the edge
slot→gen vector, which is known exactly.

```
10⁶:  208 048 341 − 4 400 000 = 203 648 341  ->  203.6 B per edge
10⁷: 2 105 667 581 − 44 000 000 = 2 061 667 581  ->  206.2 B per edge
```

(`Structural`'s own non-allocator Rust heap is 1 141 B at 10⁶ and 1 141 B at 10⁷ — a
constant, so it does not enter the per-edge figure.) The two scales agree to 1.3 %, so the
side tables really are linear in edges, at roughly **200 bytes each** *at V = E/10 on ER* (**superseded-by 210-400 B/edge for capacity planning**: the per-vertex chunk terms make it depend on V/E, and real graphs are higher; the original measurement above is kept as measured), for what is
semantically one `u64`. That is the dominant term in the whole memory model: at 10⁷ edges the
side tables are **12× the entire GraphBLAS topology** of the same relation and **23× the
topology of the equivalent `Structural` relation**.

### Totals, as published constants

| kind | Tᵀ | B per stored entry (10⁶ / 10⁷) | B per vertex (10⁶ / 10⁷) |
|---|---|---|---|
| `Structural` | off | **9.45 / 9.24** | 94.5 / 92.4 |
| `Structural` | on | **18.50 / 18.08** | 185.0 / 180.8 |
| `Identified` | off | **225.1 / 227.4** | 2 251 / 2 274 |
| `Identified` | on | **242.1 / 244.2** | 2 421 / 2 442 |
| 2-role incidence | off | **11.25 / 11.04** (22.50 / 22.08 per *binary edge*) | 225.0 / 220.8 |
| 2-role incidence | on | **27.64 / 32.46** (55.28 / 64.92 per *binary edge*) | 552.8 / 649.2 |
| `HyperRelation` | off | **10.25 / 10.04** | 102.5 / 100.3 |
| `HyperRelation` | on | **20.35 / 19.72** | 203.5 / 197.1 |

"B per vertex" is the same total divided by `|V|`; at this edge/vertex ratio (10:1) it is not
an independent constant, it is 10× the per-edge column. The genuinely per-vertex terms are
the 4 B slot→gen entry and the `8 B × cap(|V|)` `Ap` per level.

## 5. Level-count sensitivity

```sh
cargo run --release -q -p nodus-bench -- memory --json --kind <K> --edges 1000000 \
    --policy tiered:1:8 --commits <N>
```

`SizeTiered { fanout: 1, min_levels: 8 }` is a band so tight and a run so long that no merge
ever fires, so **level count = commit count exactly** — the same device
`V0-SCAFFOLD-STATUS.md` §27/§28 use. `EveryCommit` always leaves 1.

10⁶ entries, 10⁵ vertices (`cap(|V|)` = 131 072):

| kind | policy | commits | levels | GraphBLAS levels (B) | transpose (B) | Rust heap (B) |
|---|---|---:|---:|---:|---:|---:|
| `Structural` | `EveryCommit` | 1 | 1 | 9 048 585 | 0 | 401 141 |
| `Structural` | tiered 1:8 | 4 | 4 | 12 194 340 | 0 | 402 509 |
| `Structural` | tiered 1:8 | 5 | 5 | 13 242 925 | 0 | 402 965 |
| `Structural` | tiered 1:8 | 6 | 6 | 14 291 510 | 0 | 403 421 |
| `Structural` | tiered 4:4 | 6 | **3** | 11 145 755 | 0 | 402 053 |
| `Structural` | tiered 1:8 | 1 | 1 | 9 048 585 | 9 048 585 | 401 653 |
| `Structural` | tiered 1:8 | 5 | 5 | 13 242 925 | 13 242 925 | 405 525 |
| `Identified` | `EveryCommit` | 1 | 1 | 17 048 584 | 0 | 208 048 341 |
| `Identified` | tiered 1:8 | 4 | 4 | 20 194 336 | 0 | 192 387 101 |
| `Identified` | tiered 1:8 | 5 | 5 | 21 242 920 | 0 | 191 803 269 |
| `Identified` | tiered 1:8 | 6 | 6 | 22 291 504 | 0 | 191 445 037 |
| `Identified` | tiered 4:4 | 6 | **3** | 19 145 752 | 0 | 191 443 669 |
| `Identified` | tiered 1:8 | 5 | 5 | 21 242 920 | 21 242 920 | 191 805 829 |

Three findings:

1. **Each extra level costs exactly `8·(cap(|V|) + 1) + 1` bytes and nothing else.** At 10⁵
   vertices that is 1 048 585 B, and the measured increments are 1 048 585 per level to the
   byte (9 048 585 → 12 194 340 is exactly 3 × 1 048 585). The entry data does not grow: the
   same 10⁶ entries are simply spread over more `Ai` arrays. So level-count memory cost is
   **O(#levels × cap(|V|))** and **independent of nnz** — the "O(changes + dim)" note §24
   already made, now priced.
2. At 10⁵ vertices, going from 1 to 6 levels costs **+58 %** of the `Structural` relation's
   topology and **+31 %** of `Identified`'s. With the transposes populated it is the same
   penalty twice. §24's remark that a hypersparse `Ah` output would fix this is the right
   lever: it is the only term here that pays for empty rows.
3. **The side tables are unaffected by level count** (192 MB at 4, 5 and 6 levels), which
   confirms §27's design: they hang off the published relation, not off the level list. The
   ~8 % *drop* from the 1-level 208.0 MB to the multi-level ~191.4 MB is `HashMap` capacity
   growth: one bulk insert of 10⁶ edges lands on a larger power-of-two table than four or six
   incremental ones. It is allocator behaviour, not a design property; do not read it as
   "more levels are cheaper".

## 6. Property columns and labels

```sh
cargo run --release -q -p nodus-bench -- memory --json --kind structural \
    --edges <E> --policy every --commits 1 --column --column-type i64|bool
```

| column type | slots written | chunks | Rust heap (B) | B/slot |
|---|---:|---:|---:|---:|
| `I64` | 10 000 | 1 | 533 229 | 53.32 |
| `I64` | 100 000 | 2 | 1 065 709 | 10.66 |
| `I64` | 1 000 000 | 16 | 8 521 101 | 8.52 |
| `Bool` | 100 000 | 2 | 148 205 | 1.48 |
| `Bool` | 1 000 000 | 16 | 1 181 069 | 1.18 |

A column allocates **per 2¹⁶-slot chunk, not per written slot**: an `I64` chunk is
`8 192 B` validity bitmap + `65 536 × 8 B` data = 532 480 B, a `Bool` chunk
`8 192 + 65 536` = 73 728 B, and the measured per-chunk figures match those to within the
`Vec<Option<Chunk>>` spine. So the real constants are **8.125 B/slot (`I64`)** and
**1.125 B/slot (`Bool`)** once a chunk is full, and up to 532 480 B for a single written slot
in an otherwise empty chunk (the 53 B/slot row above is exactly that effect at 10 000 slots).

**"Label vectors" do not exist in v0 as a distinct structure.** D-09 (`02-data-model.md` §5)
specifies one `GrB_Vector<BOOL>` per label plus an `alive` vector; `nodus-core` implements
neither. What the facade actually builds (`V0-SCAFFOLD-STATUS.md` §31) is a `Bool` property
column named `@label:<name>`. The `Bool` row above is therefore *the* label measurement:
**1.125 B per vertex slot per label**, allocated a 65 536-slot chunk at a time. A
`GrB_Vector<BOOL>` per label would cost differently (sparse: 8 B index per set bit, plus
`Ap`); that alternative was not measured because it is not built.

## 7. Where a query's time goes: matrix vs gather

```sh
cargo run --release -q -p nodus-bench -- split --json --edges 1000000 \
    --policy every --commits 1 --calls 200 --hops 3
```

10⁶ entries, 10⁵ vertices, mean over 200 probe vertices spread evenly across the slot space
(8 probes for BFS), **both halves warmed before either is timed**. "Topology" is producing
raw `u64` slot indices out of the level list (`levels_row` / `levels_col`, pure Rust over the
levels' own `Ap/Ai` per D-33''); "gather" is everything the public API does on top — `id()`
per slot, the returned `Vec<VertexId>`/`Vec<Value>`, frontier set bookkeeping, `Column::get`.

| query class | levels | total | topology | gather | gather share | gather-bound? |
|---|---:|---:|---:|---:|---:|---|
| 1-hop neighbours | 1 | 83 ns | 63 ns | 20 ns | 24 % | no |
| reverse neighbours (D-08) | 1 | 86 ns | 78 ns | 8 ns | 9 % | no |
| BFS-style 3-hop traversal | 1 | 103 960 ns | 9 868 ns | 94 092 ns | **90 %** | **yes** |
| property gather (1-hop + `I64`) | 1 | 147 ns | 57 ns | 90 ns | **61 %** | **yes** |
| co-membership (2-role incidence) | 1 | 1 033 ns | 824 ns | 209 ns | 20 % | no |
| 1-hop neighbours | 5 | 301 ns | 265 ns | 36 ns | 12 % | no |
| reverse neighbours (D-08) | 5 | 361 ns | 351 ns | 10 ns | 3 % | no |
| BFS-style 3-hop traversal | 5 | 131 503 ns | 33 973 ns | 97 530 ns | **74 %** | **yes** |
| property gather | 5 | 372 ns | 279 ns | 93 ns | 25 % | no |
| co-membership | 5 | 2 283 ns | 1 948 ns | 335 ns | 15 % | no |

**Which classes are gather-bound, on this evidence:**

- **BFS-style traversal is decisively gather-bound** — 90 % of its time at one level, still
  74 % at five. The gather half here is not property materialisation at all: it is
  `traversal::k_hop`'s `HashSet<VertexId>` frontier and visited-set bookkeeping, against the
  same expansion done over raw slots with a `Vec<bool>` mask. Ten times the topology cost, to
  hash ids the engine minted itself. This is the single clearest optimisation target the
  measurement found, and it needs no GraphBLAS work at all.
- **Property gather is gather-bound at one level** (61 %) and stops being so at five (25 %),
  purely because read amplification makes the topology half grow while the gather half
  does not. So the honest statement is: *property gather is gather-bound whenever the
  relation is compacted*, which under the default `EveryCommit` policy is always.
- **1-hop, reverse-neighbour (D-08) and co-membership reads are matrix/topology-bound**, at
  every level count measured. The D-08 cached transpose is so effective that reverse reads
  cost essentially the same as forward ones (86 ns vs 83 ns), and 91 % of that is the row
  merge.
- Read amplification shows up exactly where §26 said: the topology half grows ≈ 4× from 1 to
  5 levels for 1-hop (63 → 265 ns) and ≈ 4.5× for reverse (78 → 351 ns), while the gather
  half is flat.

**What this means for the recorded options.** `06-concurrency-v1.md` §6's first row —
adopt a hot row-interleaved property store "if T-026/T-085 show gather-bound workloads matter
to real users" — is **not** supported by this evidence for the property path: the gather cost
that dominates is *id and set materialisation in traversal*, not property column access. A
row-interleaved store would address the 90 ns half of a 147 ns query; replacing `k_hop`'s
`HashSet<VertexId>` with a slot-indexed bitmap would address the 94 µs half of a 104 µs one.

### 7a. The same split after the frontier fix — a *later* measurement (T-026/T-027/T-029/T-031)

**This subsection was added after §7's table was published, by the pass that acted on it. The
table above is left exactly as it was measured; nothing in it has been rewritten.** What
follows is a second measurement of the same query class on the same machine after
`nodus-algo` gained a slot-indexed frontier (`frontier.rs`) and an allocation-free CSR view
(`topology.rs`). §7's own code is still live and still measured here — it is the "before"
column — because `nodus_core::traversal` was not modified (another lane owns that crate).

```sh
cargo run --release -q -p nodus-bench -- readpath --edges 1000000 --calls 64 --hops 3
cargo run --release -q -p nodus-bench -- readpath --edges 1000000 --calls 64 --hops 3 \
    --policy tiered:1:8 --commits 5
```

| query class | levels | before (§7's path) | after | speed-up |
|---|---:|---:|---:|---:|
| BFS-style 3-hop traversal | 1 | 88 635 ns | **4 937 ns** | 18.0× |
| BFS-style 3-hop traversal | 5 | 113 395 ns | **20 145 ns** | 5.6× |
| 1-hop **via `k_hop`** (not §7's `neighbours_out` row -- a different call) | 1 | 953 ns | 531 ns | 1.8× |
| unbounded reach (`min = 1`) | 1 | 40 454 828 ns | **5 023 729 ns** | 8.1× |
| property gather, 10⁵ rows, 1 `I64` column | 1 | 3 417 264 ns | **433 111 ns** | 7.9× |

**Did the split move as predicted? Yes, and further than the subtraction can express.**
§7 defined the topology half as "the identical expansion over raw slots with a `Vec<bool>`
mask", coded as a loop of `level::levels_row` calls — which allocates a `Vec<u64>` *per row
read*. The new path does not, so it is now **faster than §7's own topology baseline**, and
`total − topology` goes negative:

| class | levels | total | §7's topology baseline | gather share by §7's definition |
|---|---:|---:|---:|---|
| BFS 3-hop, §7's path | 1 | 83 901 ns | 6 760 ns | 91.9 % (reproduces §7's 90 %) |
| BFS 3-hop, new path | 1 | 4 135 ns | 7 473 ns | **not computable — total < baseline** |
| BFS 3-hop, §7's path | 5 | 109 922 ns | 27 635 ns | 74.9 % (reproduces §7's 74 %) |
| BFS 3-hop, new path | 5 | 22 151 ns | 30 630 ns | **not computable — total < baseline** |

Against an honest floor for the new path — the same expansion through `CsrView::row_into`
into a reused buffer with a bitset mask and **no id materialisation** — the split is:

| class | levels | total | topology floor | gather | gather share | gather-bound? |
|---|---:|---:|---:|---:|---:|---|
| BFS-style 3-hop traversal (new) | 1 | 3 697 ns | 3 088 ns | 609 ns | **16.5 %** | **no** |
| BFS-style 3-hop traversal (new) | 5 | 21 630 ns | 20 833 ns | 797 ns | **3.7 %** | **no** |

So the prediction holds: **BFS-style traversal is no longer gather-bound.** 90 % → 16.5 % at
one level, 74 % → 3.7 % at five, and the residue is the `id_from_index` shift over the result
set, which is what §7 said the cost was.

**Which classes remain gather-bound after the fix:**

- **Property gather still is**, and for the reason §7 named only in passing. At 10⁵ rows and
  one `I64` column the query is 433 µs of gather against a 1.9 µs 1-hop matrix half — 99.6 %
  gather. Batching it column-major took it from 29.3 M to 230.9 M rows/s, but the floor is
  `Column::get`, `nodus-core`'s only column read, which builds an `Option<Value>` per entry
  and clones the string for an interned `String` column (3 columns including one `String`:
  11.6 M → 39.1 M rows/s, still 5.9× below the 1-column rate). This is the one place where
  `06-concurrency-v1.md` §6's "hot row-interleaved property store" option would now bite —
  §7's verdict that it addressed the wrong half was right *then*, and the halves have since
  swapped.
- **Predicate evaluation is gather-bound for the same reason**: compiling the predicate
  (T-031) bought 1.33–1.44× on `I64`/`Bool`/null-heavy columns and **nothing at all** on an
  interned `String` column (0.99×), because the per-row `String` clone inside `Column::get`
  is the cost and the interned id never escapes the column.
- **1-hop, reverse-neighbour and co-membership reads remain matrix/topology-bound**, as §7
  found; the frontier fix improves 1-hop by 1.8× (the `HashSet` insert per neighbour) without
  changing which half dominates.

Machine and configuration for every number above: 14-core arm64 (Darwin), `--release`,
vendored SuiteSparse:GraphBLAS with OpenMP ON, Erdős–Rényi, 10⁶ entries over 10⁵ vertices,
64 probes (8 for BFS), both halves warmed before either is timed. Full tables, including the
two GraphBLAS-arm crossover sweeps, are in `docs/V0-SCAFFOLD-STATUS.md` §37.

## 8. What contradicts or refines the design docs

1. **`02-data-model.md` §2: "Both keep 32-bit indices (dims and nvals < 2³¹)" is not what is
   built.** `graphblas::container::CsrArena::from_csr` — the only path by which a commit
   creates a level — loads both `Ap` and `Ai` as `IndexArray::U64` unconditionally. Every
   measured byte count confirms it (8 B per stored entry, 8 B per row pointer). The claim has
   been corrected in that document. The cost is exact and large: **32-bit indices would halve
   the topology of every relation kind** — 9.05 → ~4.5 B/edge for `Structural` — and halve
   every level's `Ap` and every cached transpose too. This is the largest single unrealised
   saving the measurement found.
2. **`06-concurrency-v1.md` §2: "Their rebuild is currently O(edges) per touching commit …
   the top Stage-2 cost item" was stale**, as `V0-SCAFFOLD-STATUS.md` §27 already noted in
   prose. §27 made the side tables persistent (copy-on-write, `Arc`-shared at two levels);
   a touching commit is O(#chunks + touched sources + changes). Verified here independently:
   the side-table *size* is flat in level count (192 MB at 4, 5 and 6 levels), i.e. they are
   not rebuilt per level, and `Identified` commit latency at 10⁶ edges is 1.5 s for the whole
   bulk load rather than the per-commit O(edges) the sentence implies. Sentence corrected.
3. **`06-concurrency-v1.md` §6, "hot row-interleaved store"**: the trigger condition is
   refined by §7 above — the gather-bound class is traversal id/set materialisation, not
   property access. Row updated.
4. **`V0-SCAFFOLD-STATUS.md` §28's memory figures are reproduced exactly.** §28 reports
   9 048 585 B of levels and the same again of transposes for 10⁶ edges / 10⁵ vertices at one
   level, and 13 242 957 B at five. This harness, independently written, measures
   9 048 585 and 13 242 925. The 32-byte difference at five levels is the four small levels'
   `Ax` bookkeeping under a slightly different commit split; the agreement is otherwise
   exact. Nothing in §28 needs changing.
5. **`02-data-model.md` §2's "label vectors" are a design item, not an implemented
   structure** (see §6). The document's sentence about slot-adjacent Rust structures has been
   qualified accordingly.
6. **`03-topology-storage.md` §1's array table** says `Ap/Ah/Ai : Vec<u32|u64>`. The `u32`
   arm is reachable only for arrays GraphBLAS itself produced (`IndexArray::U32` exists and
   `arena_bytes` handles it); nothing the engine builds takes it. Noted in that document.
7. **The 2-role incidence transpose is not "×2".** For the square kinds the D-08 cache
   doubles a level exactly, which §28 states. For a hyper-backed relation the transpose's
   `Ap` is sized to the *hyperedge* dimension, which is `cap(largest EdgeId slot)` and is
   drawn from the one shared `EdgeSlotAllocator` (D-12) — so at 10⁷ binary edges the
   incidence transpose is **2.42× the level it caches** (428 MB vs 177 MB), not 1×. §14's
   warning that "a hyper-relation's column dimension is not its hyperedge count" is exactly
   this, now priced.

## 9. What was not measured

- **10⁸ edges for any kind but `Structural`** — see §3 for why, and for the `Structural`
  result (which fit, while swapping). Also not measured at 10⁸: the cached transpose (it
  would add another 934 MB of GraphBLAS arrays on a machine already paging), level-count
  sensitivity, and the query-class split.
- **Real datasets.** `nodus-bench load` handles MatrixMarket and SNAP edge lists from a local
  path, and is unit-tested on both, but **no dataset was present on this machine and nothing
  was downloaded** (a hard constraint of this task). Every number above is from generated
  graphs. Degree distribution does not change any of the derived constants — they are
  functions of nnz and `cap(|V|)` — but it would change the query-class split of §7, which is
  sensitive to fan-out.
- **Generators other than Erdős–Rényi** for the memory tables. Power-law, grid and the
  hypergraph size distributions are implemented, tested and available via `--family` /
  `--hyper-sizes`; the memory constants were measured on Erdős–Rényi only, because the
  topology model is a function of nnz and capacity and not of the degree distribution. That
  reasoning is checked, not assumed, by the byte-exact model agreement in §4 across four
  different kinds and two different capacities.
- **Multi-snapshot memory.** §27 claims as an unmeasured side benefit that consecutive
  snapshots now share side-table structure, so holding many snapshots costs O(touched) per
  snapshot rather than O(edges). This harness holds one snapshot at a time and does **not**
  measure that claim; it remains unverified.
- **Checkpoint/save peak memory** (T-051) and **save/load timing at 10⁷–10⁸** (T-052) —
  `V0-SCAFFOLD-STATUS.md` §21 defers both, and this task did not pick them up.
- **Deletions and tombstones.** Every configuration measured is add-only, so no level carries
  a tombstone matrix. A tombstone matrix is a second `Ap`+`Ai` pair on the same level and
  would be an additive term in §4's formula; its size in a realistic delete-heavy workload
  was not measured.
- **Allocator fragmentation as a component.** Peak RSS exceeds the component sum by a factor
  of 1.3–19 depending on kind and scale; most of that is the transient allocator clone and
  the harness's own input list, but no attempt was made to decompose the remainder.
- **Anything about a `GrB_Vector<BOOL>` label implementation**, since none exists (§6).
