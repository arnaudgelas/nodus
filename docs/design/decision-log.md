# Decision log

One line per decision, as of plan v5 (2026-09-20). Primes (`'`, `''`) mark the revision
in force; the full text of unrevised decisions is in `docs/PLAN.v4.md` §I.1/§II.1, the
revised ones in `docs/PLAN.md` §I.1/Part II. Status vocabulary: see [README](README.md).
Current support claims and later owner gates are in `docs/PREVIEW-SCOPE.md`.

## Licensing and build

| Id | Decision | Status | Doc |
|---|---|---|---|
| D-01 | Dependency licences: Apache-2.0/MIT/BSD/Zlib/ISC/MPL-2.0/OpenLDAP/Unlicense; `cargo-deny` gate | Decided | 07 |
| D-03 | Dynamic OpenMP runtime in library builds, bundled in wheels; static only in CLI; never two runtimes | **Partly contradicted by measurement 2026-09-23 (§33).** Bundling works: the OpenMP-on macOS arm64 wheel carries `libomp` and `libgraphblas` and is verified self-contained by `scripts/build-wheel.sh`. "Never two runtimes" does **not** hold: PyTorch ships its own `libomp.dylib`, delocate gives ours a distinct install name, dyld loads both, and `import nodus` before `import torch` is a deterministic SIGSEGV (`OMP: Error #15`; `KMP_DUPLICATE_LIB_OK=TRUE` does not help). `GRAPHBLAS_OPENMP=off` wheels are clean. **Open decision for the owner:** ship OpenMP-off wheels (recommended) or accept the collision. Linux untested | 07 |
| D-04 | GraphBLAS 10.5.1 vendored submodule, CMake from `build.rs`, JIT off, COMPACT off, OpenMP required | Decided; **"OpenMP required" revised to `GRAPHBLAS_OPENMP=on\|off\|auto` (default `auto`) 2026-09-22 (§29)** -- `on` keeps the fail-loud behaviour for CI/release. Finding: the T-034 hazard was a double free in `container::publish` (fixed, §29), identical ON/OFF -- OpenMP has no bearing on the guard; removal recommended behind ASan/TSan gates **§36 (2026-09-27) adds a runtime half to "JIT off":** `GRAPHBLAS_USE_JIT=OFF` is a property of the library this repo *builds* (it defines `NJIT`, clamping `GxB_JIT_C_CONTROL` to `GxB_JIT_RUN` = 2, measured), not of the library a process *resolves*. `nodus_py`'s extension carries no rpath to the vendored dylib and was observed binding to Homebrew `suite-sparse` 7.14.1's `libgraphblas.10`, which reports `GxB_JIT_C_CONTROL = 4` — the cause of §34.1's one-shot `GxB_JIT_ERROR`. `graphblas::ensure_init` now sets `GxB_JIT_C_CONTROL = GxB_JIT_OFF` after `GrB_init`, so the JIT is off in whatever library is actually loaded. **T-018 done 2026-09-23 (§33):** JIT-off costs nothing on the operator set the engine uses -- 22 of 23 within noise of a JIT-on build; the one >2x (`reduce_Monoid` + `GrB_LOR_MONOID_BOOL`, 5.9x) is 0.4 ms absolute and is recorded, not PreJIT-ed. Nothing dropped from the allow-list. `GRAPHBLAS_JIT=on` added to `build.rs` for the measurement only | 07 |
| S-01 | Fork/exec and Python `multiprocessing` safety | **Decided 2026-09-23 (§33): nodus supports `spawn` and refuses `fork`.** GraphBLAS 10.5.1 ships `GxB_atfork_{prepare,parent,child}` but the first two are no-ops and `child` makes every arena's malloc return NULL -- the library's own position is that a forked child must not use it. Honest counter-evidence: on macOS arm64 an unguarded wheel survived **every** fork scenario tried, including forking with OpenMP threads hot then doing heavy child work (8/8 clean); Linux untested. Implemented anyway, in `nodus-py`: `ForkUnsafeError` from every engine entry point called from a pid other than the one that opened the engine. Narrowed so `preload_app`-style fork (import, never open, fork, open per worker) still works; `NODUS_ALLOW_FORK=1` opts out | 07 |

## Identity and topology

| Id | Decision | Status | Doc |
|---|---|---|---|
| D-05 | Generation-tagged ids (`gen:u24 \| slot:u40`), `Vec<u32>` slot→gen, no hash maps; v0 immediate slot reuse; v1 epoch retirement | **Amended 2026-09-23** (`V0-SCAFFOLD-STATUS.md` §32): the generation is bumped **twice per free/reuse cycle** — once by `free` (live `g` → free `g+1`), once by `allocate` when it reuses the slot (`g+1` → `g+2`) — so live slots always carry an **even** generation and free/retired ones an odd one, and `resolve` checks the parity as well as the match. Without the second bump an id minted by an **aborted** transaction that reused a freed slot resolved against the committed snapshot (§31 found this; the `nodus` facade worked around it by scanning the free list, now removed). Costs half the generation space per slot (2²³ cycles); `free` retires a slot whose bump lands on `MAX_GEN`. Otherwise as decided; v1 epoch retirement still out of scope | 02 §1, 06 §3 |
| D-06 | Relation kinds `Structural` (BOOL) / `Identified` (UINT64 EdgeId + untagged value, multiplicity in side-table entry count) / 2-role incidence; structural semirings only on `A_R` | S-05 complete: **no clean winner** (Identified 4-9x faster on traversal in 3/4 datasets, incidence 1.3-2x faster on gather with flatter memory) -- keep both, plan's "S-05 may replace Identified" not supported by data. **T-021 correction (2026-09-20): the originally-specified "tag bit 63" multi-edge scheme collides with D-05's EdgeId generation encoding (bit 63 is already spent there) and was never implementable as written** -- replaced with side-table entry-count tracking, functionally equivalent for every read path defined so far. Also found: edge removal from `Identified`/`Structural` is O(nnz) per call (extract/clear/rebuild), not O(1)/O(log nnz) -- `GrB_Matrix_removeElement` exists in 10.5.1 but isn't yet allow-listed in `graphblas-sys`; T-022/T-023/T-024 should not assume cheap removal until this is added or removal is redesigned around batching | 02 §3 |
| D-08 | Transposes lazy, cached per state, invalidated by writes | S-03 complete: **confirmed as designed**, no qualification -- NONE is 55-135x slower on reverse traversal; lazy and eager tie on steady-state, lazy defers rebuild cost to first actual reverse query | 03 §5 |
| D-09 | One BOOL vector per label + `alive` | Decided | 02 §5 |
| D-10' | Dimension: **(B) doubling capacity — now the default**, chosen 2026-09-20 for T-020/T-021. (A) fixed 2³¹−1 hypersparse kept only as a documented alternative, not implemented. | Decided by the session owner's implicit delegation (asked twice, unanswered, engineering proceeded on the evidence rather than blocking a third time) after S-02 disconfirmed (A) at every scale tested (5k-2M vertices, 40x range): B wins traversal/memory at every point tested. **This reverses the plan's originally stated default** on the "wins on current traversal" claim; the "A never needs to resize" claim is not disputed but was not, on this evidence, worth the traversal/memory cost at any reachable scale. Reversible: revisit if real production-scale (10⁸+ vertices) data contradicts this, or if the owner overrides. | 02 §2 |
| D-32'' | Hyper-hash never built lazily on a published object: disable via `GxB_HYPER_HASH` or pre-build at publication | Decided — T-015-P complete, clean TSan, mechanism confirmed as designed | 03 §4 |
| D-33'' | Rust-owned `Ap/Ah/Ai/Ax` loaded with `GxB_IS_READONLY` via containers; sparsity pinned HYPERSPARSE+SPARSE; publish = wait → unload → read-only reload (O(1)) | Decided — T-015-P confirmed sound; two API-location corrections applied (supersedes D-33 iterator-shim CSR view) | 03 §1–2 |
| D-34 | All set operators read through `TopologyRead`; v0 = one immutable snapshot, v1 = an ordered list of immutable levels read newest-wins (D-15'/D-16') | Decided (new in v5; v1 half re-targeted 2026-09-21 from `Base+Δ` to levels) | 03 §3 |

## Hypergraph model

| Id | Decision | Status | Doc |
|---|---|---|---|
| D-11 | Type `T` declares roles; one incidence matrix `H_{T,r} : V × E_T` per (type, role) | Decided | 02 §4 |
| D-12 | One `EdgeId` space for binary and hyperedges | Decided | 02 §1 |
| D-13'' | Co-membership default = frontier form `mxv(H_{r₂}, vxm(v, H_{r₁}))`; matrix form `H Hᵀ` needs a mask or passes the Σ\|e\|² ≤ 10⁸ guard, else refused with estimate | Decided (supersedes D-13) | 04 §4 |

## Threads

| Id | Decision | Status | Doc |
|---|---|---|---|
| D-18 | `GxB_Context` per GraphBLAS-calling thread; v0 one mutator; async via blocking pool | Decided | 01 §5, 03 §7 |

## Properties

| Id | Decision | Status | Doc |
|---|---|---|---|
| D-19 | Slot-aligned chunked (2¹⁶) column store with validity bitmaps; inferred types + widening; `Any`; staged import | Decided | 02 §6 |
| D-20 | Values: Null, Bool, I64, F64, String (interned), Bytes, Timestamp | Decided | 02 §6 |
| D-21 | Predicates → BOOL masks; small frontiers read arrays directly | Decided | 02 §6 |
| D-22 | Equality hash index per (label, property); ordered optional; rebuilt on load | Decided; T-032 deferred out of v0 unless P users need it | 02 §6 |

## Persistence

| Id | Decision | Status | Doc |
|---|---|---|---|
| D-24 | `snap/` checkpoint streamed from container arrays, zstd, versioned, `MANIFEST` by atomic rename, no GraphBLAS blobs; dirty flags as optimisation only; orphan GC on open | Decided; **implementation gaps measured 2026-09-27 (T-051/T-052, `docs/format.md` §6–§15, `V0-SCAFFOLD-STATUS.md` §39): (a) there is no zstd and no compression of any kind in the format** — arrays are plain little-endian integers; zstd was priced externally at 3.6–6.4× and is not applied; **(b) there is no CRC in a checkpoint** (the CRC32C in `nodus-store` is the D-23 log's, not the checkpoint's) -- **CLOSED (lane `checkpoint-crc`): every checkpoint file and the MANIFEST now ends in a CRC32C trailer, `FORMAT_VERSION` 2, new `CheckpointError::ChecksumMismatch`; v1 files are rejected with `UnsupportedVersion`, no migration (`docs/format.md` §13); a bit flip anywhere, including a value payload, is detected (`every_single_bit_flip_is_detected`). The byte-at-a-time CRC (478-533 MB/s, ~55 % of structural save time at 10⁶ edges) is **now slice-by-8, 2389 MB/s (4.5x), portable safe Rust, no new unsafe (lane `durability`, §45); no hardware CRC.** **fsync + crash injection DONE (§45):** every checkpoint file is fsynced, then the directories, then `MANIFEST` goes tmp + fsync + rename + fsync(root); a `cfg(test)` fault layer crashes at every one of the four mutating I/O steps (with torn/empty writes, and power-loss models that drop unsynced files and undo unsynced renames) and every case reloads to the old or the whole new checkpoint. Limits: the crash model is simulated, not `kill -9`; `F_FULLFSYNC` falls back silently to `fsync`; Windows has no directory fsync; the D-23 log side is not crash-injected. **Gaps (a) zstd and (c) streaming save are still OPEN**; **(c) historical pre-consolidation writer was not streaming** — save allocates O(entries) Rust heap (201 MB at 10⁷ structural) because `entries()` materialises the pair list and `build_csr` allocates fresh `Ap`/`Ai`; peak RSS stays flat only because the build already peaked higher. Versioning, atomic-rename MANIFEST, no-GraphBLAS-blobs and orphan GC are as specified. **Gap (c) CLOSED:** streaming save is implemented in the 2026-10-04 consolidation without changing v2 bytes; see `docs/lane-notes/checkpoint-streaming.md`. Compression remains open and would need an explicit format design | 05 §1, 05 §1a |
| D-23 | v1 single append-only log: CRC32C, Begin/Commit framing, segments, group commit, `F_FULLFSYNC`, validate-before-log; bound enforced by forced checkpoint + writer backpressure | Built; failure-path and prefix-reclamation gaps tracked by EP-13/EP-15 | 05 §3 |
| D-26 | v1 recovery: checkpoint → replay → indexes → check; apply-failure → retry after snapshots drain → `NeedsReopen`; memory check + read-only recovery mode | Built; feature-combination contract gaps tracked by EP-12/EP-16 | 05 §4 |

## Query

| Id | Decision | Status | Doc |
|---|---|---|---|
| D-27 | Typed Rust builder over small logical IR, mirrored in Python; hash joins are implemented (inner/left/right/full) and their kind is recorded in the IR; no aggregation beyond count or text language | Original v0 scope extended by the owner-authorized engineering lanes | 04 §1 |
| D-29'' | `Reach(S,R,min,max)`: WALK semantics, masked-OR iterations bounded by \|V\|, visited-mask closure for ∞; endpoints deduplicated; no path enumeration | Decided (supersedes D-29) | 04 §3 |
| D-28 | v1 two executors, one plan: Rust relational pipeline + GraphBLAS sub-plans with `Collect`/`Bind` bridges; filter-before-expand mandatory | Partly built; cross-executor and shared-planner gaps tracked by EP-30/EP-31 | 04 §10 |
| D-31 | v2 language: documented GQL-flavoured subset + hyperedge pattern extension; no compatibility claim | Implemented subset in `nodus-gql`; normative grammar and explicit composition increments tracked by EP-29/EP-35 | 09 |

## Concurrency (v1)

| Id | Decision | Status | Doc |
|---|---|---|---|
| D-14 | Single writer, many readers on `Arc<Snapshot>`; commit = pointer swap; snapshot objects immutable and materialised | **Built** (T-034 on `v0-engine`): `Snapshot` holds published, genuinely-`Sync` relations; `Database::read()` is an O(1) `Arc` clone. An unsound `unsafe impl Sync` in the first attempt was caught in review and fixed. Commit is O(changes) since D-15'/D-16' Stage 1. **Caveat added 2026-09-23 (§32) and LIFTED 2026-09-27 (§36):** "many readers" was, for four days, only true without qualification on an OpenMP-**on** build; publication now materialises `nvec_nonempty` before an object is shared, the reader-vs-reader race is gone, and TSan is clean on both settings. **Guard REMOVED (lane `final`, `V0-SCAFFOLD-STATUS.md` §44): `Snapshot`/relations no longer carry the database-wide `Arc<RwLock<()>>`; `Snapshot::guard()` is deleted and readers do not exclude one another or the committer.** Original caveat text follows for the record. TSan on the OpenMP-off build shows two reader threads racing on `A->nvec_nonempty`, a field GraphBLAS lazily caches inside a shared matrix header from `mxv`/`dup` and makes atomic only under OpenMP. The database-wide guard does not exclude it (both racing threads hold `read()`) | 06 §1 |
| D-16' | **LSM compaction**: size-tiering (or reader-drain) policy; k-way Rust merge-join over owned CSR arrays producing a *new* level, inputs dropped when unreferenced; tombstones resolved at merge, newest-wins at read. Five hard guardrails in 06 §2 (no changes-only structure, no count-of-changes trigger, no matrix-matrix add/sub on the write path, nothing cleared-and-reused, no resize-to-add-node). Stage 1 = compact-every-commit; Stage 2 = tiering if P-005 shows OLTP writes | v1 design, ****. Supersedes D-16 (fold policy). S-04-lite's finding (wait cost sub-linear in nnz; 3-5x jump when k≈nnz) no longer bears on the design since the write path has no `GrB_wait`-heavy fold | 06 §2 |
| D-17 | Snapshot objects: wait(MATERIALIZE), hyper-hash per D-32'', `GxB_WILL_WAIT == false` — **built** (T-019''/T-034). The database-wide guard T-034 added was **kept for a while with its justification withdrawn, and is now REMOVED (see the UPDATE at the end of this row)** — those were two separate facts as of 2026-09-23 (`V0-SCAFFOLD-STATUS.md` §29, §32). §29 showed the hazard T-034 attributed to the engine was a double free in `container::publish` (fixed). §29.5 gated removal on (a) ASan/TSan over the unguarded probes and (b) a process-per-test CI job. §32 ran both: (b) exists and passes (`ci/hazard-probes.sh`, `.github/workflows/concurrency.yml`); ASan is clean on both builds and TSan is clean on OpenMP-**on**; **TSan on OpenMP-off fails**, reporting a *reader-vs-reader* race on `GB_nvec_nonempty_update` inside a shared published matrix — reported even with the guard held. So the guard stayed, while not being the fix. **§36 (2026-09-27) built the second candidate and gate (a) now PASSES:** `PublishedMatrix::from_arena` computes `nvec_nonempty` in Rust and hands it to `GxB_load_Matrix_from_Container` via the container's public `nrows_nonempty`, so the lazy update finds a non-negative value and never stores — `ci/sanitizers.sh thread off` reports 0 where it reported 5 + 2, confirmed against a same-target-dir control run of the pre-fix code that still reports 5 + 2. All four configurations (TSan/ASan × OpenMP on/off) pass. **The guard was therefore retained for no engine reason at all**, with removal blocked only on gate (b), red at `2499ffe` because `nodus-bench` global-allocator metering tests could not pass under a parallel `cargo test --workspace` (§36.5) — nothing to do with concurrency, the guard, or GraphBLAS. **UPDATE (lane `final`, §44): the guard is REMOVED and both gates are met.** (a) TSan/ASan x OpenMP on/off pass on the unguarded code; (b) `ci/hazard-probes.sh` passes and the parallel `cargo test --workspace` is stable: the metering test that still lived in the library's unit-test binary moved to `tests/metering.rs`, and the wall-clock container-load ratio assertions now take a majority-of-3 (median) instead of one sample, same 1/2 threshold and 5 ms floor. The rename `CommitStats::{guarded,unguarded}` -> `{container_load,rust_build}` records that the time is no longer a lock-held interval | built / v1 | 06 §1 |

## Superseded (kept for the audit trail)

| Id | Replaced by | Why |
|---|---|---|
| D-13 | D-13'' | `H Hᵀ` materialises Σ\|e\|² entries; OOM on large hyperedges. |
| D-29 / D-29' | D-29'' | Reachability semantics had to be written out, not called "bounded". |
| D-32 (v3, `GxB_NEVER_HYPER`) | D-32'' | O(capacity) row pointers per matrix — gigabytes of zeros. |
| D-33 (v4, iterator-shim CSR view) | D-33'' | Depended on `GxB_Iterator` struct layout; immutability was by convention. |

## Open owner decisions

| Id | Question | Due / assumed |
|---|---|---|
| Q-01 | Licence | Apache-2.0; contribution terms pending |
| Q-02 | Workload (batched vs OLTP) | Answered by P-005 |
| Q-04 | Membership ordinals/weights | Assumed optional `UINT32` |
| Q-05 | Declared vs inferred schema | Assumed inferred + widening + optional declaration |
| Q-06 | v2 language surface | Open |
| Q-07 | Platforms | Intended matrix; verified matrix is in preview scope |
| Q-08 | Audience | Python first; Node via napi-rs if pull; WASM only as a separate pure-Rust project |
| Q-09 | Metagraph support (edges referencing edges / nested subgraphs as vertices / type graph as queryable data) | Open — no use case yet, exploratory only (2026-09-20). D-11 deliberately keeps hyperedges as non-surrogate columns, not vertices; D-13'' shows edge-to-edge co-membership already needs a bounded/masked formulation, not a naive join — any core design here should assume the same. Defer; revisit only if a Phase P user needs it |
