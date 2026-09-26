# 05 — Persistence

v0 ships **save/load only**. v1 adds a single append-only log and recovery. The
checkpoint format is shared by both, which is why it is designed fully now.

## 1. Checkpoint format (D-24) — Decided; `docs/format.md` is the normative spec (T-054)

```
<db>/
  MANIFEST              ← written last, by atomic rename; names the current checkpoint
  snap/
    <N>/
      catalog           ← labels, types, roles, columns and their inferred types
      generations       ← slot → gen vectors (vertices, edges)
      labels/<name>     ← BOOL vector index arrays
      rel/<R>.{ap,ah,ai,ax}         ← streamed from the read-only container arrays
      inc/<T>/<r>.{ap,ah,ai,ax}
      col/<column>/<chunk>.{values,validity}
```

Rules:

- **Streamed from container views.** Because published matrices are Rust-owned arrays
  (D-33''), the writer streams `Ap/Ah/Ai/Ax` straight to zstd-framed files with no
  intermediate copy. Peak memory during save is tested (T-051).
- **No GraphBLAS serialized blobs.** The on-disk format is index and value arrays with a
  documented layout; it does not depend on `GxB_Matrix_serialize`'s internal format and
  survives GraphBLAS upgrades.
- **Versioned.** Every file carries a format version; the loader refuses unknown
  versions rather than guessing.
- **Incremental by construction (optimisation, not guarantee).** Each matrix and column
  chunk carries a "dirty since checkpoint N" flag; an unchanged object is *referenced*
  from the previous checkpoint rather than rewritten. Under uniform random writes every
  object is dirty and a checkpoint is a full rewrite — the plan says so (review 4, M-5).
  Under skewed workloads it is a large saving.
- **Orphan GC on open.** Any `snap/*` not referenced from `MANIFEST` (a crash between
  writing a checkpoint and renaming `MANIFEST`) is deleted on the next open.
- Load (T-052) = container load of the arrays → read-only matrices → column chunks →
  index rebuild → `Database::check()`. Timed at 10⁷ and 10⁸ edges.
- The loader is **fuzzed** (T-083): a mutated file must error, never crash or load
  silently wrong data.

## 1b. Interchange formats (T-091) -- built

Reading and writing *other people's* files, as opposed to the engine's own checkpoint:
**MatrixMarket** (coordinate, `pattern`/`integer`, `general`/`symmetric`), **CSV** (a vertices
file plus an edges file, declared or inferred column types) and **HIF** (JSON hypergraph
interchange, import and now export). [`docs/format.md`](../format.md) section 1-4 is the
normative spec; `crates/nodus/src/io/` and `crates/nodus/src/hif.rs` are the implementation,
mirrored in Python.

Three things carry over from the checkpoint design and are worth stating here: every reader
validates in stages (`schema` -> `ids` -> `commit`) so **a rejected file leaves the database
untouched**; every failure is an `Error::Format`/`Error::Hif` carrying the stage, the file and
the 1-based line number, never a panic; and `import -> export -> import` is a fixed point for
all three formats (25 seeds each). **Parquet was evaluated and deferred** -- 89 packages
against the workspace's 64, one of them CC0-1.0 and so outside `deny.toml`'s allow list; see
`docs/format.md` section 5 and `docs/V0-SCAFFOLD-STATUS.md` section 34.

## 2. v0 save/load semantics

- `save()` writes a complete checkpoint of the current state (single mutating thread, so
  the state is quiescent by definition).
- `load()` opens the most recent checkpoint named by `MANIFEST`.
- There is no log; anything not saved is lost. This is a library, and the plan says so.

## 3. v1: append-only log (D-23) — v1 design

One log, columns and matrices remain **checkpoint-only** (the log carries operations,
never column or matrix images).

| Property | Design |
|---|---|
| Record | length-prefixed, CRC32C, typed payload |
| Transaction framing | `Begin … Commit`; a torn tail is truncated to the last valid `Commit` |
| Files | segment files with rollover |
| Durability | `fsync` per commit or group commit; **`F_FULLFSYNC` on macOS** (plain `fsync` does not flush the drive cache) |
| Torn sector writes | handled by per-record CRC + commit framing on any sector size |
| Validity | constraints are validated **before** logging — no logically invalid record is ever durable, so replay cannot fail on a logical error |
| Bound | log ≤ 10 % of checkpoint size; **enforced**: exceeding it forces a checkpoint and the writer blocks (backpressure) until it completes |
| Checkpoint I/O | runs off a read snapshot in a background thread, never on the commit path |

## 4. v1: recovery (D-26) — v1 design

```
MANIFEST → load checkpoint → replay log (batched setElement + one wait per matrix,
or container append + rebuild — measured) → rebuild indexes → Database::check()
```

Failure handling:

- **Apply-time failure after a durable commit** (e.g. OOM while applying to the writer's
  own copies): the published snapshot is never partially mutated, because the writer
  applies to its own copies and publishes by pointer swap. The writer first **retries**
  the apply once the current snapshots drain; only if the retry also fails does the
  database enter `NeedsReopen` (reads continue on the last snapshot; writes refused).
  This is the fix for the livelock objection (review 4, C-11).
- **Reopen** replays with a memory check and offers a **read-only recovery mode**, so an
  apply-time OOM cannot loop forever on replay.
- **Orphan GC** as in v0.
- Crash injection at every `fsync` and rename, plus loader fuzzing, are the WS5
  verification items.

## 5. Options recorded, not adopted

- **mmap / arena-backed matrices.** Would require owning every GraphBLAS allocation via
  10.4 memory arenas; conceivable, not planned. Rust ownership of published arrays
  (D-33'') makes an mmap'd *checkpoint* of `Ap/Ai/Ax` more plausible than before, but it
  is still not in scope.
- **Hot row-interleaved store** for the 2–4 most-projected properties per label — only
  if T-026/T-085 show gather dominates real workloads.
