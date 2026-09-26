# Raw T-085 measurement records

The newline-delimited JSON `nodus-bench` emitted for every number in `docs/memory-model.md`.
One object per run; each carries its own `env` (os, arch, build profile, core count), so a
record is self-describing. Kept in the repository so the published tables can be checked
against their source without re-running anything.

Machine and build for every file here: Apple Silicon, 14 cores, 24 GiB, macOS 26.5.2 arm64,
`rustc 1.98.1`, `--release`, vendored SuiteSparse:GraphBLAS 10.5.1 with OpenMP ON, engine at
`v0-engine` = `18dfe8d`.

| file | what it is | command |
|---|---|---|
| `memory-1e6.jsonl` | four relation kinds × transpose on/off, 10⁶ stored entries | `memory --json --kind K --edges 1000000 --policy every --commits 1 [--transpose]` |
| `memory-1e7.jsonl` | the same at 10⁷ | as above with `--edges 10000000` |
| `memory-1e8-structural.jsonl` | `Structural` at 10⁸ — the largest that fit, while swapping | as above with `--kind structural --edges 100000000` |
| `levels-1e6.jsonl` | level-count sensitivity, `Structural` and `Identified` | `memory --json --kind K --edges 1000000 --policy tiered:1:8 --commits N` |
| `column-i64.jsonl` | `I64` property column at 10⁴/10⁵/10⁶ slots | `memory --json --kind structural --edges E --column` |
| `column-bool.jsonl` | `Bool` column (= what a label costs) at 10⁵/10⁶ slots | `… --column --column-type bool` |
| `split-1e6-1level.jsonl` | matrix/gather split per query class, one level | `split --json --edges 1000000 --policy every --commits 1 --calls 200 --hops 3` |
| `split-1e6-5levels.jsonl` | the same at five levels | `split --json --edges 1000000 --policy tiered:1:8 --commits 5 --calls 200 --hops 3` |

Every run used `--seed 1` and the Erdős–Rényi generator (`--family er`), except the
`HyperRelation` rows, which use the hypergraph generator with `uniform:2:8` sizes. Generators
are pure functions of `(family, parameters, seed)`, so re-running any command above on the
same commit reproduces the same graph exactly.
