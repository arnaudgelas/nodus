# Direct BOOL checkpoint reconstruction

Structural and hypergraph BOOL images now load validated dense CSR arrays directly into
one immutable iso BOOL `Level` per relation/role. They bypass pair expansion, mutable
GraphBLAS `set_element`, tuple extraction, transaction BTreeMap write-sets, and republishing.
Each hypergraph role is adopted as it is read. Identified relations retain the existing
triple/side-table reconstruction path. The checkpoint format stays at version 2.

The parser checks dimensions, row-pointer length/range/monotonicity, column bounds, and
strictly increasing, duplicate-free columns per row. `CsrArena::from_csr` also rejects
unsorted/duplicate rows in release builds, rather than relying on a debug assertion.
Publication preserves the checkpoint convention of epoch 1 and one tombstone-free level.
The final cross-file `Snapshot::check()` remains mandatory. For its one-level,
tombstone-free case, checking live slots no longer allocates a decided HashSet: there is
nothing to shadow. Multi-level and tombstone checks retain their existing newest-wins set.

## Measurement

2026-10-04, macOS aarch64, system GraphBLAS, release build, seed 1, 100,000 vertices,
1,000,000 requested entries, no property columns. Each load runs in a fresh process, against
identical checkpoint files. Three repetitions per implementation and relation kind. The
baseline binary uses the original checkpoint loader and invariant checker from this lane's
parent commit; the direct binary includes both changes above. Both use the same compiler,
system library and arena validation. Raw records: `checkpoint-direct-load-results.jsonl`.

| Kind | Actual entries | Original median load | Direct median load | Original transient Rust heap | Direct transient Rust heap | Original peak RSS | Direct peak RSS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| structural | 1,000,000 | 271.29 ms | 13.77 ms | 79,254,264 B | 18,497,655 B | 171,950,080–172,015,616 B | 39,665,664 B |
| hyper (one role, uniform sizes 2–8) | 1,000,186 | 290.93 ms | 15.26 ms | 80,079,624 B | 19,301,205 B | 173,948,928–173,981,696 B | 40,206,336–40,255,488 B |

Rust transient heap falls about 77% for structural and 76% for hyper; load time falls
about 95% in these synthetic runs. This is not a new large-real-dataset measurement.

(Superseded: see `streaming-load.md`.) This was **not fully streaming load**: each file is still buffered for CRC verification,
then decoded into Rust CSR vectors and copied into the arena. The invariant checker also
materializes a pair vector when visiting an arena. Dense `Ap` remains proportional to row
capacity. Identified reconstruction and removing these remaining buffers are deferred.

## Validation

- Existing checkpoint fuzz suite: 8 passed, 1 ignored (the optional 100k-case sweep).
- Ordinary and size-tiered sample roundtrips: 2 passed; restored level count, epoch, and
  tombstone absence explicitly asserted, alongside full topology/properties/generations.
- Malformed BOOL CSR regression: bad pointers/shape, out-of-range columns, unsorted rows,
  duplicate columns rejected after valid CRC resealing; valid sorted CSR accepted.
- Arena inconsistent-input test: unsorted/duplicate rows and overflowing row dimension
  rejected without panic.
- Core invariant checker suite: 13 passed, including dead slots, cascading deletion,
  multiple levels, and allocator/property consistency.
