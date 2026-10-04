# Streaming checkpoint load, direct sorted-COO import, slot-level hyper dedup

Checkpoint v2 bytes are unchanged; every malformed-metadata, lock, alias and symlink check is
untouched (`validate_catalog_files`, `validate_snap_root`, the shared lock). WAL/log and
compaction code were not modified.

## Load

- `StreamRd` reads each file through a fixed 64 KiB window. CRC32C accumulates as bytes enter
  the window; the trailer is verified before the parsed value is returned. A file that fails
  to parse is still checksummed, so corruption keeps reporting `ChecksumMismatch` rather than
  whatever structural error the flipped bit caused (the 100k-case mutation sweep expectation).
  Header (magic, then version) is checked first, as before. Every length prefix is bounded by
  the bytes remaining in the file before allocation.
- BOOL matrices: `graphblas::container::CsrArenaBuilder` allocates `Ap`, then `Ai`, in
  GraphBLAS memory and the file is decoded straight into them; `finish` re-validates the whole
  `CsrArena::from_csr` contract. No whole-file buffer, no Rust `Vec` staging copy. Existing
  CSR validation (`validate_csr`) still runs and still yields `Corrupt` messages.
- Identified: triples stream into `IdentifiedRestore` (side tables, single-edge lists start at
  capacity 1); the representative valued level is derived from the tables in row order. The
  old path built a mutable GraphBLAS matrix, a per-pair map, and the transaction write-sets
  (`adds`, `touched_by_t`, `WorkingLevels::writes`), holding several copies at once.
- Generations validate with a bitmap, not a hash set. Columns stream entry by entry.
- `LoadBudget` bounds the loader's running total against `MemoryLimit` (arena bytes and
  allocator vectors exact; identified side tables at 192 B/edge and columns at file size are
  estimates). The per-file limit is kept. Over budget is `TooLarge`.
- `Snapshot::check()` (mandatory after load) no longer materializes `Vec<(row, col)>` for every
  arena, nor two `BTreeMap`s of every identified edge; it iterates arenas and side tables in
  place. A decided-set is still allocated for multi-level/tombstone lists.

## Import and hyper dedup

- `WorkingLevels::import_sorted_adds`: a sorted, deduplicated, in-range batch with no pending
  writes (and either an empty base or at least 4,096 pairs) becomes one immutable iso-BOOL
  level on top of the base, holding only pairs the base lacks. The level is built before the
  commit epoch is known, so `publish` stamps it (and drops any transpose built early). Under
  `EveryCommit`, an empty relation's level is reused as is. Otherwise the per-entry path runs.
  `add_edges_sorted_slots` now returns `Result<usize>`.
- `WorkingHyperRelation::import_role_memberships`; `add_hyperedges_batch` gathers resolved
  `(vertex slot, hyperedge slot)` pairs per role and imports once per role.
- `PublishedHyperRelation::expand_frontier` / `members_union`: sort + dedup on raw slots, ids
  minted once for the distinct result. Used by `hyper_expand_set` (frontier co-membership and
  hyper-expand) and `HyperEdgeQuery::members`. Role AND/OR still use `HashSet<EdgeId>`.

## Measurements

macOS aarch64, system GraphBLAS 10.5.1, release, seed 1, 100,000 vertices, 1,000,000 requested
entries, fresh process per load, identical files. Raw: `measurements/streaming-load/`
(`before.jsonl` is the parent revision's binary, `after-load.jsonl` this tree).

| kind | transient Rust heap before -> after | peak RSS before -> after |
| --- | ---: | ---: |
| structural | 18,498,223 -> 566,287 B | 39.7 -> 13.2 MB |
| hyper (one role) | 19,301,749 -> 1,466,319 B | 40.3 -> 14.1 MB |
| structural + I64 column | 18,498,280 -> 1,532,729 B | 41.5 -> 14.1 MB |
| identified | 537,885,614 -> 178,551,221 B | 725 -> 246 MB |

Timings in the saved files were taken at load average about 20 (other lanes) and are not a
claim. An earlier quiet pair read structural load 17.7 -> 11.7 ms and identified 1,945 ->
959 ms (not retained). Import/frontier (`crates/nodus/examples/import_bench.rs`, medians of 5,
`import-before.jsonl` / `import-after.jsonl`, also on a loaded machine): 1M-edge structural
fill 231-356 -> 20 ms, 500k second batch 111-135 -> 15 ms, 200k-hyperedge batch 255-271 ->
23 ms, frontier per call k=1/16/256 3.1/46/803 -> 2.5/36/556 us; result checksums identical.

## Not done

Catalog still buffered whole (tiny). Identified side tables remain nested
`BTreeMap<u64, Vec<EdgeId>>` (about 179 B/edge); a flat CSR-style table would shrink them but
changes the copy-on-write scheme. Direct import is not used for identified relations or small
incremental batches. Linux, `nodus-py` tests and quiet-machine timing repeats were not run.
