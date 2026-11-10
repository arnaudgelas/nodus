# 05 — Persistence

The engine supports checkpoint save/load and an opt-in durable facade with an
append-only log, replay, group commit, and concurrent checkpoints. The
checkpoint format is shared by in-memory and durable modes. Remaining
support-contract gaps
are tracked in EP-12–EP-20.

## 1. Checkpoint format (D-24) — Decided; [`docs/format.md`](../format.md) §6–§15 is the normative spec (T-054, written)

**Read §1a below before §1's layout**: the shipped format differs from the sketch here in four
named ways. The v2 writer now streams dense CSR rather than the per-array/zstd layout sketched here.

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
  intermediate copy. Peak memory during save is tested (T-051). **Current v2 implementation:**
  two passes over newest-wins immutable rows stream dense Ap/Ai and incremental CRC32C
  with per-row scratch and a fixed output buffer. It does not implement zstd or the
  per-array split; see section 1a and `lane-notes/checkpoint-streaming.md`.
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
  index rebuild → `Database::check()`. Timed at 10⁷ and 10⁸ edges. **Measured at 10⁶ and 10⁷
  (§1a); 10⁸ not attempted.** **`Database::check()` at the end of load is built and is
  mandatory** (T-082/T-083, 2026-09-27): `CheckpointStore::load` runs it on the reconstructed
  snapshot and returns `CheckpointError::Corrupt` if it is not clean. It is not an optional
  debug step — it is the only thing that catches a checkpoint whose files are each well-formed
  but mutually inconsistent (§1c). (§1a's throughput figures were measured before `check()`
  existed and used a full structural comparison instead, so they do not include its cost.)
- The loader is **fuzzed** (T-083): a mutated file must error, never crash or load
  silently wrong data. **Built and run** -- see §1c.

## 1c. Loader fuzzing and the recovery guarantees actually demonstrated (T-083) -- built

`crates/nodus-store/tests/checkpoint_fuzz.rs`. **Tool: a deterministic seeded mutation
harness, not `cargo-fuzz`.** `cargo-fuzz` 0.13.2 installs cleanly on this machine and was
considered; it was not used because (a) a `cargo-fuzz` target needs `libfuzzer-sys`, which
vendors LLVM libFuzzer under NCSA / Apache-2.0-with-LLVM-exception, and **NCSA is not on
`deny.toml`'s D-01 allow-list** -- that is a licence decision, not a test decision; (b) the
loader's input is a *directory tree*, and the mutations that matter (a `MANIFEST` naming a
missing `snap/<N>`, a `catalog` that disagrees with a matrix image) cannot be expressed as bit
flips in one `&[u8]`; (c) every case here is a printable `(corpus, seed, mutation)` triple, so
a failure reproduces; (d) it runs as an ordinary `cargo test`, no nightly, no `-Zbuild-std`.

**Run: 100 000 cases** (4 corpora x 25 000 mutations; `--ignored`, release, ~285 s), plus a
3 000-case version resident in the default suite. Corpora: an empty database; a rich one
(structural + identified with real parallel edges + a two-role hyper-relation + two typed
columns + tombstones + a freed slot) under `EveryCommit` and under `SizeTiered`; and a
twice-saved store. Mutation classes: bit flip, byte splat, truncation, length-field corruption
(`u64::MAX`, 2^60, 2^48, 2^34), duplicated record range, wrong magic, wrong `FORMAT_VERSION`,
deleted file, extra file, `MANIFEST` naming a missing segment, `MANIFEST` with an extra
segment present, whole `snap/` removed.

**Result: 0 panics, 0 hangs, 0 unbounded allocations, 0 silently-invalid loads.** Slowest case
318 ms (against a 5 s per-case bound). Outcome distribution over the 100 000:

| outcome | count |
|---|---:|
| loaded, and the snapshot passes `Database::check()` | 18 676 |
| no checkpoint present (the `MANIFEST` or `snap/` was the thing mutated away) | 453 |
| `CheckpointError::Corrupt` | 41 366 |
| `CheckpointError::Io` | 15 748 |
| `CheckpointError::BadMagic` | 12 370 |
| `CheckpointError::UnsupportedVersion` | 11 387 |

**Six hazards the harness found, all fixed in `nodus-store`** (details in
`V0-SCAFFOLD-STATUS.md` §38). Two were reachable from a *single flipped byte* and were real
process aborts, not errors:

1. A generation of 2^32-1 in `generations` made `Id::new_unchecked`'s range assert fire inside
   a GraphBLAS `Drop` -- a non-unwinding double panic, i.e. `SIGABRT`, not even catchable.
2. A one-byte splat in `generations` killed the edge slot an identified relation's side tables
   still named: every file individually well-formed, the whole mutually inconsistent, and the
   loader returned it silently. This is what made the `Database::check()` step in §1 above
   mandatory rather than advisory.

The other four were unbounded allocation from an attacker-controlled length prefix
(`read_bytes`, `read_u64_vec`/`read_u32_vec`), a slice-index panic in `decode_csr` from
unvalidated `Ap` values, a `Column::set_at_index` at an arbitrary index, and a
`debug_assert!` where a typed error belonged.

### Recovery guarantees actually demonstrated, and the one that is not

Demonstrated, with tests:

- **A mutated checkpoint always yields a typed error or a structurally valid snapshot** --
  the 100 000-case run above.
- **A memory bound is enforced before allocation, not after.** `CheckpointStore::load_with_limit`
  refuses any checkpoint file over the limit with `CheckpointError::TooLarge`, and every length
  prefix inside a file is bounded by that file's remaining bytes. A corrupted 2^60 length field
  errors in under 500 µs instead of allocating.
- **`RecoveryMode::ReadOnly` on top of a checkpoint's watermark never invokes the apply
  callback**, and `RecoveryPlan::from_checkpoint` replays only post-watermark transactions
  (`the_read_only_recovery_path_behaves_on_top_of_a_checkpoint`).
- **`MANIFEST` by atomic rename plus orphan GC** survives a `MANIFEST` pointing at a missing
  segment (typed `Io` error, previous state untouched) and an unreferenced extra `snap/<N>`
  (GC'd; the real checkpoint still loads).

**Not demonstrated, stated plainly:**

- **The format has no checksums.** `record.rs` puts CRC32C on every log record; checkpoint
  files carry only a 4-byte magic and a `u32` version. A bit flip inside a *value* payload
  (a column's `i64`, a matrix's `Ai` entry that stays in range) is undetectable by
  construction -- the 18 676 "loaded and check()-clean" cases above include such cases, and
  the loader is correct to accept them because it has no way to know. Adding per-file CRC32C
  (the code already exists in this crate) is a `FORMAT_VERSION` bump and is **open work**.
- **Crash injection at the real `fsync`/`rename` syscalls**: superseded by the durability lane
  (`lane/durability`): save now fsyncs files and directories and the I/O points are injectable
  (`ckpt_io.rs`); tests crash a save at every step, torn write and power-loss model included
  (`docs/format.md` §12). Still a model of a crash, not a kill -9 of a real process.
- **Load timing at 10⁷/10⁸ edges** (T-052) is still not measured.

## 1a. What was actually built, and what T-051/T-052 measured

Implementation: `crates/nodus-store/src/checkpoint.rs`. Specification:
[`docs/format.md`](../format.md) §6–§15, with a byte-by-byte hexdump of a whole tiny
checkpoint. Measurements: `nodus-bench checkpoint` (T-051/T-052), tabulated in
`docs/V0-SCAFFOLD-STATUS.md` §39.

**Four deviations from §1's layout**, each stated in `checkpoint.rs`'s module docs too:

1. **One self-describing file per object**, not the literal `rel/<R>.{ap,ah,ai,ax}` split.
2. **No `labels/`.** `nodus-core` has no label concept; the facade stores label *L* as the
   `Bool` column `@label:L`, so labels are checkpointed as ordinary columns.
3. **No zstd framing, no compression at all.** `deny.toml`'s D-01 allow-list contains no
   compression crate; adding one is a licence decision.
4. **No CRC.** `nodus-store`'s CRC32C belongs to the D-23 log's record framing, not to the
   checkpoint. A flipped bit inside an `Ai` array is read back as data.

Two rules of §1 are **not implemented**: "incremental by construction" (every `save` is a full
rewrite — §1 itself says that is the acceptable case under uniform random writes) and loader
fuzzing (T-083, still open). The load path also ends at `WorkingSnapshot::publish`, not at a
`Database::check()`; **no `check()` exists anywhere in this tree**, so T-052's correctness
criterion is met instead by a full structural comparison (allocator generation vectors and
free lists, every relation's complete entry set, every identified relation's full
`(s, t, EdgeId)` triple list, every role's incidence set, every column's entry list) —
`nodus_bench::checkpoint::structural_eq`, run at 10⁶ entries for all four relation kinds.

### Measured: save/load at 10⁶ and 10⁷ entries

Release, macOS arm64 (Apple Silicon, 14 cores, 24 GiB), vendored GraphBLAS 10.5.1 with
OpenMP ON, `CompactionPolicy::EveryCommit` (one level), Erdős–Rényi topology, one `I64`
property column per vertex, `vertices = entries / 10`. Each half of the round trip runs in
its **own process** so peak RSS attributes to one phase.

| kind | entries | file | save | write MB/s | write ent/s | load | read MB/s | read ent/s |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `Structural` | 10⁶ | 11.1 MB | 30.5 ms | 365 | 3.3·10⁷ | 409 ms | 27.3 | 2.4·10⁶ |
| `Structural` | 10⁷ | 109.4 MB | 206.5 ms | 530 | 4.8·10⁷ | 7.49 s | 14.6 | 1.3·10⁶ |
| `Identified` | 10⁶ | 30.1 MB | 56.6 ms | 532 | 1.8·10⁷ | 2.40 s | 12.6 | 4.2·10⁵ |
| `Identified` | 10⁷ | 301.0 MB | 933 ms | 323 | 1.1·10⁷ | 37.7 s | 8.0 | 2.7·10⁵ |
| 2-role incidence | 2·10⁶ | 24.2 MB | 40.5 ms | 598 | 4.9·10⁷ | 516 ms | 46.9 | 3.9·10⁶ |
| 2-role incidence | 2·10⁷ | 237.8 MB | 251.6 ms | 945 | 7.9·10⁷ | 8.93 s | 26.6 | 2.2·10⁶ |
| `Hyper` | 10⁶ | 12.0 MB | 21.6 ms | 553 | 4.6·10⁷ | 304 ms | 39.3 | 3.3·10⁶ |
| `Hyper` | 10⁷ | 117.3 MB | 168.7 ms | 696 | 5.9·10⁷ | 7.38 s | 15.9 | 1.4·10⁶ |

**Load is 13–40× slower than save, and that is the headline.** Save writes arrays; load
re-derives a database — `GrB_Matrix_build` per relation, and for `Identified` a full side-table
rebuild, which is why `Identified` at 10⁷ takes 37.7 s against its own 0.93 s save.

### Measured: peak memory, and what "streamed from the container arrays" actually does

**Historical measurements of the former buffered writer.** The streaming-save follow-up
below changes allocation behaviour; these figures have not been rerun against it.

| kind | entries | peak RSS after build | after save | Δ | Rust-heap peak *inside* save |
|---|---:|---:|---:|---:|---:|
| `Structural` | 10⁶ / 10⁷ | 0.19 / 1.63 GB | 0.19 / 1.63 GB | **0 / 0 MB** | 30.4 / 201.3 MB |
| `Identified` | 10⁶ / 10⁷ | 0.50 / 4.24 GB | 0.54 / 4.24 GB | 38.4 / 0.3 MB | 25.2 / 402.7 MB |
| 2-role incidence | 2·10⁶ / 2·10⁷ | 0.30 / 2.74 GB | 0.30 / 2.74 GB | **0 / 0 MB** | 30.4 / 201.3 MB |
| `Hyper` | 10⁶ / 10⁷ | 0.11 / 1.07 GB | 0.13 / 1.14 GB | 14.7 / 72.0 MB | 28.3 / 310.4 MB |

**Peak RSS stays flat across `save`** — the Δ column is 0 for two kinds at both scales and
under 72 MB for the others. But that is *not* evidence of streaming, and §1's rule as written
is wrong: the counting-allocator column shows `save` allocating **O(entries)** Rust heap
(20 B/entry at 10⁷ `Structural`, 40 B/entry for `Identified`). The writer calls
`PublishedStructuralRelation::entries()`, which materialises the whole entry set as a
`Vec<(u64, u64)>`, and `build_csr` then allocates a fresh dense `Ap` plus an `Ai` from it —
three O(n) allocations per relation, not a stream. RSS does not move because the *build* has
already peaked higher (it clones the slot allocator per commit), so `save`'s allocation fits
inside ground the process has already claimed. **The honest statement is: peak RSS is flat
because the build's peak dominates, not because the writer streams.** A genuinely streaming
writer would allocate O(1) per relation and is a real, unclaimed improvement.

### Measured: file size against the in-memory model, and the zstd option

`docs/memory-model.md` §4's in-memory totals (GraphBLAS arrays + engine Rust heap) versus the
checkpoint on disk:

| kind | on disk | ÷ in memory |
|---|---:|---:|
| `Structural` | 10.94–11.15 B/entry | **1.06–1.08×** |
| 2-role incidence | 11.89–12.10 B/entry | **1.03×** |
| `Hyper` | 11.74–11.95 B/entry | **1.06–1.08×** |
| `Identified` | 30.10 B/entry | **0.13×** |

The three BOOL-backed kinds cost about what they cost in memory — same two `u64` arrays, plus
the dense `Ap`. `Identified` is the exception: 24 B of triple on disk against 200+ B/edge of
Rust side tables in memory, which are *rebuilt* on load rather than stored. That trade is
exactly the 37.7 s load above.

**zstd is not in the format** (rule 3 above), so its compression ratio is 1.00 as shipped.
Piping a complete 10⁶-entry checkpoint through the `zstd` CLI, to price the option: 3.55×
(level 3) / 4.29× (level 19) for `Structural`, 5.41× / 6.36× for `Identified`, 5.09× / 6.00×
for the incidence, 3.75× / 4.38× for `Hyper`.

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

## 2. Checkpoint-only save/load semantics

- `save()` writes a complete checkpoint of the current state (single mutating thread, so
  the state is quiescent by definition).
- `load()` opens the most recent checkpoint named by `MANIFEST`.
- A database opened in checkpoint-only/in-memory mode has no log; anything not
  saved is
  lost. `Database::open` selects the durable WAL-backed facade described below.

## 3. Append-only log (D-23) — implemented durable mode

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

### 3a. What the log tests demonstrate (lane `log-crash`) -- built

The log's I/O points (directory creation, segment create, append, fsync, truncate, directory
fsync) go through `log_io.rs`, a seam with the same fault model as the checkpoint writer's
(`ckpt_io.rs`): in a normal build each is a direct call; in a test build a thread-local plan
crashes the Nth step, tears the write there, and applies a power-loss model afterwards.

- **Crash at every step** of a multi-record commit, a fresh log, a segment rollover, a group
  commit (`Log::append_group`: one write, one fsync) and the truncation of a torn tail
  (also inside a rolled segment), each under process crash, power loss with unfsynced bytes cut
  to half, and power loss with unfsynced bytes lost / unsynced file creations vanished /
  unsynced truncations undone, and with the write torn (half, empty) at every write step.
  After each: only whole `Begin..Commit` transactions are visible, as a prefix of what was
  attempted; every transaction whose append returned `Ok` (or that was in the baseline)
  survives; an uncommitted transaction never appears; `Log::open` leaves no torn tail and the
  last segment ends at a `Commit`; and a retry is visible.
- **Crash during replay**: `Recovery::run` is failed at each applied record (original and
  retry both failing): outcome `NeedsReopen { applied: k, failed_at: k }`, exactly one retry,
  later records not applied; a single transient failure completes; re-running on the partially
  applied state with an idempotent apply, or from empty state, converges to the same state;
  re-planning after reopen gives the same plan; recovery never writes the log; read-only mode
  never invokes the callback, also over a torn tail and behind a checkpoint watermark.
- **Fuzzing** (`tests/log_fuzz.rs`): bit flips, splats, zeroing, truncation, duplicated
  ranges/segments/whole files, deleted and swapped segments, corrupted length prefixes, garbage
  tails. Properties: no panic; no returned record whose bytes are not verbatim on disk with a
  valid CRC; whole transactions only; truncating the last segment at *every* offset exposes
  exactly the committed prefix; every single-byte-position bit flip exposes exactly the
  transactions before the damage; `open` errors or leaves the committed set unchanged and
  later appends visible.

Behaviour these tests forced (all were bugs): `Log::open` now truncates the last segment to its
last `Commit` and fsyncs (before, records appended after a crash sat behind the torn bytes and
replay never reached them); a new segment's directory entry is fsynced (before, power loss
could drop a segment whose records were fsynced); an I/O error poisons the handle (before, it
kept appending behind a partial record); a failed rollover no longer skips a segment index;
`open` refuses to append behind a corrupt earlier segment.

**Limits, stated plainly.** Crashes are simulated (an injected error plus a post-hoc mutation
of the files), not `kill -9` of a real process and not a real power cut; a disk that lies about
fsync is out of scope. Replay and open reject missing leading/interior segment filenames,
invalid transaction framing, and repeated/decreasing Begin or Commit transaction IDs with
`InvalidData`; open validates before truncating. IDs may have gaps (including a first ID of
zero), and transactions may interleave provided Begin and Commit IDs each increase. The
latest still-uncommitted Begin may repeat to restart after a crash across a segment boundary;
its old uncommitted buffer is discarded. Append
also validates this contract before writing; group append validates the entire group first.
**Tail manifest (deleted final segments).** Segment files are unchanged (no header). A side
file `TAIL` (`tail.rs`; `"NDLT"`, version u32, `tail_index` u64, optional `sealed_commit` u64,
CRC32C) is a durable lower bound on the last segment: `Log::roll` creates the new segment and
fsyncs the directory, then publishes `TAIL` (write `TAIL.tmp`, fsync, rename, fsync directory),
and only then appends to the new segment. `open` and `replay` fail with `InvalidData` ("log tail
truncated ...") if the last present segment is below `tail_index`, or if the log's last commit is
below `sealed_commit`; a corrupt or newer-version manifest is also rejected. A manifest that lags
(crash between segment create and publish, or a legacy log) is accepted and caught up by `open`.
`reset` removes `TAIL` durably first, so any crash leaves a valid prefix. A torn last record is
still repaired exactly as before (the manifest says nothing about bytes inside a segment).
Not detectable: deletion of `TAIL` itself, or truncation of a log that never rolled (one
segment). Duplicating a data-only uncommitted tail cannot be distinguished from an ordinary
uncommitted tail. A torn tail in an earlier segment
makes `open` fail rather than repair. `RecoveryPlan::torn_segment` is only populated when damage appears
after `open`, because `open` already truncated the tail.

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
  apply-time OOM cannot loop forever on replay. Both are built and tested (§1c).
- **Orphan GC** as in v0.
- Crash injection at every `fsync` and rename, plus loader fuzzing, are the WS5
  verification items. **Loader fuzzing is done (§1c); checkpoint-save crash injection is done (format.md §12); log-side crash injection, crash-during-replay and log fuzzing are done (§3a).**

### 4a. What the facade wiring does (built; see `docs/REPOSITORY-STATUS.md`)

`nodus::Database::open` implements the §3-§4 lifecycle with these concrete choices: one
`Data` record per committed transaction carrying facade-level ops (`crates/nodus/src/wal.rs`);
append + flush before publish; one retry of the apply after current readers drain, then
`NeedsReopen`; checkpoint watermark = last committed transaction ID; log bound enforced by a
synchronous checkpoint on the writer slot followed by `Log::reset`. Deviations from §3: the
checkpoint is **not** run on a background thread (the writer waits, readers do not), and there
is no group commit on this path. Evidence is simulated crashes only.

## 5. Options recorded, not adopted

- **mmap / arena-backed matrices.** Would require owning every GraphBLAS allocation via
  10.4 memory arenas; conceivable, not planned. Rust ownership of published arrays
  (D-33'') makes an mmap'd *checkpoint* of `Ap/Ai/Ax` more plausible than before, but it
  is still not in scope.
- **Hot row-interleaved store** for the 2–4 most-projected properties per label — only
  if T-026/T-085 show gather dominates real workloads.

## Streaming-save follow-up (2026-10-04)

Production v2 save now visits immutable structural and hyper-role levels twice per row:
first writing cumulative dense `Ap` counts, then sorted newest-wins `Ai` values. It does
not call `entries()` or allocate matrix-wide pairs, CSR arrays, or a serialized body.
Working memory is the fixed output buffer plus the largest merged row and level cursors;
a single dense row may still be large. Two passes trade repeated row merging for bounded
scratch. Identified edge iterators and `Column::iter_present` similarly supply count and
content passes. Catalog and generation arrays serialize directly through the same writer.
An incremental CRC32C beneath the buffer preserves every v2 byte and trailer.

The I/O seam still durably flushes each completed file before directory sync and manifest
publication. Explicitly installed test fault/trace sessions alone collect file bytes to preserve the existing half/empty tear
injection model; those unit tests do not measure production save memory. Historical save
memory benchmarks above therefore require a fresh run. Load still buffers files and builds
relation-wide intermediate arrays; streaming load, zstd, and dense-on-disk `Ap` remain open.

**Superseded for load (2026-10-04, `lane-notes/streaming-load.md`):** load now streams through a
fixed window with incremental CRC32C, decodes BOOL images in place into GraphBLAS arrays, streams
identified relations into their side tables, and accounts a total budget. zstd and dense-on-disk
`Ap` remain open.
