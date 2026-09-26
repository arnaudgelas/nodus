# 06 — Concurrency and versioning (v1 design, unfunded)

v0 has one mutating thread and no concurrent readers. This document exists so that v0's
data structures do not have to be rewritten when v1 is funded. Nothing here is built
before v0 ships and Phase P's workload answer (Q-02) is known.

## 1. Snapshot model (D-14) — v1 design

- **Single writer, many readers.** Readers hold an `Arc<Snapshot>`; a commit is a
  pointer swap to a new snapshot.
- Every object in a snapshot is **immutable and materialised** — and with D-33'' that
  immutability is enforced by GraphBLAS (`GxB_IS_READONLY`), not by convention.
- Snapshot objects assert `GxB_WILL_WAIT == false` and the hyper-hash policy of D-32''
  at publication (D-17).
- Fallback (only if T-015-P finds the hyper-hash corner is real and the pre-build/
  disable knobs do not close it): a **per-relation mutex** — operations on one
  relation serialised, per relation, not per database. Long analytics are unaffected
  because they run on a live-induced copy and release the snapshot after the extract.
  It must be **exclusive**, not a reader mutex: `V0-SCAFFOLD-STATUS.md` §32 found the one
  demonstrated same-object hazard to be *reader against reader*
  (`GB_nvec_nonempty_update` writing a lazily-cached field into a shared `GrB_Matrix`
  header on an OpenMP-**off** build, where GraphBLAS's `GB_ATOMIC_READ/WRITE` compile to
  nothing), which a shared read lock does not exclude at all.
- **The database-wide guard T-034 added is still in place.** §29 withdrew its original
  justification (the crash was a double free in `container::publish`, since fixed) and
  §29.5 planned removal behind two gates; §32 ran them and gate (a) failed on the TSan
  OpenMP-off run above, so the guard was kept as-is. Note the guard does not address that
  failure either — the plan is *not* "keep the guard because it protects us". The real
  candidates are: build with OpenMP on (where the access is atomic), materialise
  `nvec_nonempty` before a matrix is shared, or the exclusive per-relation mutex above.

## 2. Immutable levels per relation (D-15', D-16') — v1 design, ****

The v5 design tracked that shape closely. The replacement below is the log-structured-merge (LSM)
pattern — O'Neil et al. 1996, Bigtable 2006, LevelDB/RocksDB — applied to published matrices.

### The structure

```
Relation state in a snapshot:   [ L_0 (newest) , L_1 , … , L_k (oldest) ]

Level<V> = { adds: PublishedMatrix<V>, tombstones: PublishedMatrix<bool>, epoch, nrows, ncols }
   V = bool      for Structural relations and each HyperRelation role (iso pattern)
   V = EdgeIdRaw for Identified relations (the representative EdgeId per (s,t), a UINT64 value)
```

Every level is a first-class, immutable, read-only `PublishedMatrix` (D-33''/T-019''). A
level is *the data* for the commits it covers — it is not a pending accumulator waiting to be
applied to a privileged base, because there is no privileged base: levels are peers.

- **Valued levels.** Identified relations carry a value (the representative `EdgeId`) per
  entry, so `Level` is generic over its add-value type. Newest-wins applies to the value too:
  the newest level mentioning `(r, c)` supplies it. Tombstones are always a plain BOOL
  pattern. `HyperRelation` uses one BOOL level list *per role*; a hyperedge deletion is one
  tombstone per role that had a member.
- **Identified side tables are Rust maps, not matrices.** Multi-edge multiplicity
  (`by_st`/`by_ts`: `(s,t) → Vec<EdgeId>`, per the D-06 correction) lives in ordinary Rust
  maps `Arc`-shared by the published relation, updated in Rust when a commit touches that
  relation. They are not a matrix, not same-dimension with anything, and never synchronized
  into one. **Their rebuild is no longer O(edges)**: `V0-SCAFFOLD-STATUS.md` §27 made them
  persistent (copy-on-write, `Arc`-shared at both the chunk and the per-source list level),
  so a touching commit is **O(#chunks + touched sources + changes)** and a single-edge add at
  10⁶ edges went from ~108 ms to ~14 ms under `EveryCommit` and ~166 ms to ~1.3 ms under
  size-tiering. (This bullet previously said the rebuild was O(edges) and "the top Stage-2
  cost item"; that was stale from Stage 1 and is corrected here. T-085 re-confirmed it
  independently: the side tables' *size* is flat in level count — 192 MB at 4, 5 and 6 levels
  — so they are demonstrably not rebuilt per level.)
- **What the side tables cost in memory** (T-085, `docs/memory-model.md` §4): **204 B per
  edge at 10⁶ and 206 B at 10⁷**, measured as `Identified`'s Rust heap minus `Structural`'s
  on the same graph minus the edge slot→gen vector. That is 12× the entire GraphBLAS topology
  of the same relation, and it is the dominant term in the whole engine's memory model. The
  commit-cost problem is solved; the footprint one is not, and nothing currently tracks it.

### Write path

1. Append the transaction to the log (D-23) — the durability boundary.
2. Build **one new small level** from just this commit's adds and deletes: a CSR assembled
   in Rust from the batch (O(changes)), loaded read-only via the container path (O(1),
   under the T-034 database-wide guard). That guard's original justification was withdrawn
   in §29 (the crash was a double free in `publish`, since fixed) and §29.5 planned its
   removal behind two gates; §32 ran them, **gate (a) failed**, and the guard was kept —
   see §1 above for what the failure actually was and why the guard is not the answer to it.
3. Publish a new `Snapshot` whose level list is `[new] ++ old` — old levels are `Arc`-shared,
   so this is O(#levels) pointer copies, never O(state).
4. Pointer swap. Readers holding the previous `Arc<Snapshot>` keep exactly their levels.

Commit cost: O(changes + #levels). **No published matrix is ever modified.**

### Read path — newest wins

For a pair `(i, j)`, the newest level mentioning it decides: a tombstone in `L_0` shadows
an add in `L_3`.

- `has_edge`: probe levels newest→oldest; first hit decides. O(#levels).
- `neighbours(v)`: iterate newest→oldest maintaining a *decided* set; adds not shadowed by a
  newer tombstone survive. This is T-024's existing per-vertex path, looped over levels.
- Batched frontier `vxm`: process levels newest→oldest, using the accumulated decided
  pattern as a complement mask on older levels — masked `vxm` is GraphBLAS's home turf.
- `mxm`-heavy analytics run on the latest fully-compacted level or a live-induced view
  (T-072); they never see the level machinery.

Read amplification is bounded by the level count, which compaction keeps at ≈ 4–6.

**Measured (T-085, `docs/memory-model.md` §5, §7; 10⁶ edges / 10⁵ vertices, release).** Read
amplification at 5 levels versus 1: 1-hop neighbours 63 → 265 ns of topology work (×4.2),
reverse neighbours 78 → 351 ns (×4.5), co-membership 824 → 1 948 ns (×2.4). **Memory
amplification is separate and additive**: each extra level costs exactly `8 × (cap(|V|) + 1)`
bytes of its own `Ap` regardless of how few entries it holds — 1.05 MB per level at 10⁵
vertices — so holding 6 levels instead of 1 costs +58 % of a `Structural` relation's topology
and, with the D-08 caches populated, that penalty twice. Keeping the level count at 4–6 is
therefore a memory decision as well as a latency one.

### Compaction

Fires on a **size-tiering policy** (e.g. ≥ 4 levels within a 2× size band of each other),
or when a level's readers have drained (the `Arc` refcount — this *is* the "fold when
unreferenced" idea of D-16, obtained for free). The compactor:

1. Reads the input levels' Rust-owned `Ap/Ai/Ax` arrays directly (D-33'' — no FFI).
2. Runs a **k-way merge-join over sorted CSR rows in Rust**, newest→oldest: an add survives
   unless a newer tombstone covers it; a tombstone is kept only while an older,
   not-yet-compacted level might still hold the edge it shadows (the standard LSM rule),
   otherwise dropped. Deletions are therefore resolved *here*, at merge — this is where the
   v5 design's Δ⁻ "column recheck" went.
3. Produces a **new** `PublishedMatrix` level (container load, O(1) under the guard).
4. Publishes a snapshot with the merged level replacing its inputs. Inputs stay alive
   exactly as long as some reader's `Arc<Snapshot>` references them, then are freed.

Compaction is O(size of inputs), amortized O(changes) per commit under tiering. **No
GraphBLAS arithmetic runs on the write path** — the only GraphBLAS calls are O(1) container
loads.

### Hard guardrails (requirements, not preferences)

An implementation that needs to break one must stop and raise it, not work around it.

1. **No structure whose sole content is "pending changes to a base."** Levels are peers and
   complete data; nothing is a delta *to* something.
2. **No trigger expressed as a configurable count of pending changes.** Compaction policy is
   over level sizes/count (tiering) or reader drain (refcount) — never a "changes" knob.
3. **No matrix-matrix addition or subtraction applied to an existing matrix on the write
   path.** Compaction is a Rust merge-join producing a new object. `eWiseAdd`/`eWiseMult`
   are read-side query operators only.
4. **Nothing is "cleared after sync."** Inputs to a compaction are immutable and are dropped
   when unreferenced; no object is emptied and reused.
5. **No "resize an existing matrix to add a node."** A level is sized to its own contents at
   creation (D-10' capacity at that moment); older, smaller levels stay valid because their
   indices remain in range; the merged level is emitted at current capacity.

### Staging (policy is a knob, not a redesign)

- **Stage 1 (v1 now):** level-list snapshot with policy = *compact after every commit*. This
  degenerates to a single-level relation — semantically today's D-14 — but with the O(nnz)
  copy done as a Rust merge *outside* the guard, so readers' GraphBLAS calls are blocked only
  for the O(1) container load. Measure commit latency at 10⁷–10⁸ edges.
- **Stage 2 (if P-005 shows OLTP-like writes):** enable size-tiered compaction and the
  tombstone read path. No redesign; a policy change plus the newest-wins read loop.

### Costs this design does not hide

Bounded but real read amplification for point lookups; tombstone semantics subtle enough
that oracle-differential testing of the merge (T-080 style, 50+ seeds) is mandatory;
transient memory duplication during a compaction; and every container load still takes the
T-034 database-wide guard (single-digit µs per commit). The §29.5 removal gates have now
run (`V0-SCAFFOLD-STATUS.md` §32): the process-per-test CI job exists and passes, ASan is
clean, TSan is clean on OpenMP-on — and TSan on the OpenMP-**off** build reports a
reader-vs-reader race inside GraphBLAS on a shared published matrix, so the guard stays.

## 3. Slot retirement (D-05 v1) — v1 design

Slots are **retired with the commit epoch** and reused only when the oldest live
snapshot is newer than the retirement epoch. The same `Arc` refcounts that keep old levels
alive (§2) tell the allocator when that is. Newest-wins level ordering means a reused slot's
new edges in `L_0` can never be confused with the dead vertex's edges tombstoned in an older
level. Long analytics release their snapshot after building the live view (T-072), so they
never hold an epoch for their runtime. (D-10' — doubling capacity — replaced the fixed
2³¹−1 dimension this section originally assumed; a reader holding an old snapshot delays
slot reuse and, under doubling, delays reclaiming the pre-growth levels' memory until it
drains — a bounded cost, not a ratchet.)

## 4. Commit pipeline

```
WriteTxn (writer thread)
  validate constraints                 ← logical failures stop here, never reach the log
  append Begin…Commit to the log, fsync / group commit (F_FULLFSYNC on macOS)
  build this commit's level in Rust (adds + tombstones, O(changes)) · COW column chunks · generation bumps
  publish: container-load the new level read-only (O(1), under the guard) → new Arc<Snapshot> = [new] ++ old levels
  pointer swap
  retire slots with this epoch; compaction (§2) runs when the tiering policy fires, never on the commit path
```

- **COW column chunks**: a mutated 2¹⁶-slot chunk is copied once per transaction that
  touches it; unchanged chunks are shared by reference between snapshots.
- Apply failure after a durable commit → retry when snapshots drain → `NeedsReopen`
  only if the retry fails (D-26; [05](05-persistence.md) §4).
- Verified with TSan and `loom` (WS4).

## 5. Reader lifecycle

```
open snapshot (Arc clone) → operators over TopologyRead(levels, newest-wins) → gather → drop Arc
```

Global analytics: open snapshot → `GrB_extract` live view → **drop the snapshot** → run
LAGraph on the private copy → remap results. This is what makes epoch retirement safe
against long-running readers.

## 6. Recorded options

| Option | Adopt only if |
|---|---|
| Hot row-interleaved store (2–4 hottest properties per label) | T-026/T-085 show gather-bound workloads matter to real users. **T-085 (2026-09-23) does not support this row as written** (`docs/memory-model.md` §7): at 10⁶ edges the classes that are gather-bound are BFS-style traversal (90 % of its time at one level, 74 % at five) and, only while the relation is compacted to one level, property gather (61 %). 1-hop, reverse-neighbour and co-membership reads are topology-bound at every level count measured. And the dominant gather cost is **not** property access: it is `traversal::k_hop`'s `HashSet<VertexId>` frontier and visited-set bookkeeping, ~10× the cost of the same expansion over raw slots with a `Vec<bool>` mask. Adopt a slot-indexed frontier before a row-interleaved store. |
| mmap/arena-backed matrices | someone is willing to own every GraphBLAS allocation via 10.4 arenas |
| Per-relation **exclusive** mutex | **Promoted from fallback to a live candidate (2026-09-23).** History: T-034 (2026-09-20) replaced it with a database-wide guard on the claim that the container lifecycle races *any* concurrent GraphBLAS work; §29 (2026-09-22) found that claim's evidence was a double free in `container::publish`, now fixed, and planned removal behind two gates. §32 (2026-09-23) ran them: gate (b) (process-per-test CI) passes, ASan is clean on both builds, TSan is clean on OpenMP-**on**, and TSan on OpenMP-**off** reports a genuine same-object race — two *reader* threads racing on `A->nvec_nonempty`, a field GraphBLAS lazily caches inside the matrix header from `mxv`/`dup` and only makes atomic when built with OpenMP. So the guard was not removed, and the option is no longer a *reader* mutex: a shared read lock does not exclude reader-vs-reader. Cheaper alternatives first: build with OpenMP on, or materialise `nvec_nonempty` before publication (`docs/V0-SCAFFOLD-STATUS.md` §20, §29, §32) |
