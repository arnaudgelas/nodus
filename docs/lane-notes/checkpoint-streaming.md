# Checkpoint streaming-save follow-up (2026-10-04)

Production save writes BOOL CSR in two passes over immutable newest-first level rows:
cumulative Ap, then Ai. It retains only merged-row scratch and an 8 KiB output buffer,
not matrix-wide pairs, CSR arrays, or file bodies. Identified triples, sparse column
entries (`iter_present`), catalog, and allocator generation/free-list arrays stream
through the same incremental CRC32C writer. The existing v2 bytes and trailer remain
unchanged. A single exceptionally dense row can still require significant scratch.

The closure-based checkpoint I/O seam durably flushes the completed file before the
existing directory fsync and manifest rename protocol. Only explicitly installed `cfg(test)` fault/trace sessions buffer bytes
so the existing exact half/empty tear injection model remains usable. Crash-simulation memory
therefore cannot demonstrate production memory use; ordinary unit tests stream, and the unmutated-corpus integration
test exercises production streaming code. No save-memory benchmark was rerun; historical
measurements in design 05 are now identified as measurements of the previous writer.

Validation on macOS arm64 with installed GraphBLAS (`graphblas-sys/system`, OpenMP off):
all 47 non-benchmark library tests passed, including crash-at-every-step tears for
first/replacement save, incremental CRC chunk boundaries, short writes, and v2 byte
equivalence against the former encoder on multi-level tombstones, hyper roles,
identified edges, and columns. The production unmutated-corpus integration test,
strict all-target Clippy (`-D warnings`), and strict rustdoc also passed.

Still open: streaming load, zstd, save/load process-isolated memory measurements, and
Linux/runner validation. Dense Ap on disk is unchanged. No new dependency or format
version was introduced.
