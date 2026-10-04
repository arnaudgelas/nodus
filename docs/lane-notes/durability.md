# Lane: checkpoint durability (D-24 write protocol)

Branch `lane/durability` (from `lane/checkpoint-crc`). Scope: `crates/nodus-store`,
`docs/format.md` s12, `docs/design/05-persistence.md` (two sentences).

## CRC32C
Slice-by-8, portable safe Rust, no new unsafe, no new dependency. `crc32c` and `crc32c_two`
share one `update` fold. Tested bit-identical against a bitwise reference over lengths
0..300 + larger, offsets 0..8, plus the `123456789` vector; `crc32c_throughput` (ignored test)
measures: release, best of 5, 64 MB: bytewise 533 MB/s -> slice-by-8 2389 MB/s (4.5x; box at load ~80). Miri on the pure nodus-store tests: 22 passed. No hardware CRC (std::arch) added: it needs `unsafe` plus runtime detection and the
audit tally; left as an open item. unsafe-audit.md unchanged (still no new unsafe).

## Durability
- New `src/ckpt_io.rs`: the only four mutating I/O calls of `save` (`create_dir_all`,
  `write_synced`, `sync_dir`, `rename`). `cfg(test)` thread-local fault layer: crash at step N
  (every later step fails), torn/empty write, and power-loss state tracking (unsynced files,
  unsynced directories, renames whose directory is unsynced).
- `save`: fsync every file; fsync rel/inc/col, snap/N, snap, root; MANIFEST via tmp + fsync +
  rename + fsync root. A leftover `snap/N` is removed before writing. `gc_orphans` also removes
  stale `.MANIFEST.tmp-*`.
- Crash tests (`checkpoint::tests::crash_at_every_step_*`, with and without a prior
  checkpoint): every step x {no tear, half, empty at writes} x {process crash, power loss with
  unsynced files truncated, power loss with unsynced files vanished + unsynced renames undone}.
  Assert: save fails; reopen+load gives old or the whole new checkpoint; new only if crash was
  after the rename; `check()` clean; only the live snap dir survives GC; no tmp leftovers;
  a retry save then loads. Also the trace shape (every write followed by its fsync; 6 dir
  fsyncs before MANIFEST staging; tail write/fsync/rename/sync_dir).

## Open
- No hardware CRC32C. Zstd and streaming save untouched.
- F_FULLFSYNC fallback to fsync is silent; Windows has no dir fsync.
- Crash model is simulated (fault layer + post-hoc file mutation), not kill -9 of a process.
- Log-side (D-23) crash injection not done.
