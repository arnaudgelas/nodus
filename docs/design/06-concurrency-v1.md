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
  disable knobs do not close it): a **per-relation reader mutex** — readers of one
  relation serialised, per relation, not per database. Long analytics are unaffected
  because they run on a live-induced copy and release the snapshot after the extract.

## 2. `Base + Δ` per relation (D-15, D-16) — v1 design

```
Relation state in a snapshot:   Base (published, read-only)  +  Δ⁺  +  Δ⁻   (writer side)
```

- `Δ⁺` composes for idempotent ⊕ (structural/positional semirings): a reader computes
  over `Base` and `Δ⁺` and ORs the results.
- `Δ⁻` needs a **column-restricted recheck** or an eager fold — deletions do not
  compose. This is the part that touches every set operator's inner loop through
  `TopologyRead` (D-34); ≈ 3–4 weeks budgeted honestly.
- Non-idempotent semirings run only on a folded `Base`.
- **Fold policy — measure first (S-04).** `GrB_wait`'s merge cost (O(nnz) vs O(touched
  vectors)) is undocumented; S-04-lite in Phase P measures `wait` cost vs pending count
  `k` and `nnz` for sparse and hypersparse to decide whether the fold policy is viable
  at all.
- **Fold in place when unreferenced, else into a copy.** With D-33'' this is unload →
  owned reload → mutate → republish, all O(1) moves plus the mutation's own `wait`. The
  published `Base` is never mutated while any snapshot references it.
- **Blocked relations** (column blocks; `vxm` concatenates, `mxv` reduces) only if folds
  prove O(nnz) and become the bottleneck.

## 3. Slot retirement (D-05 v1) — v1 design

Slots are **retired with the commit epoch** and reused only when the oldest live
snapshot is newer than the retirement epoch. Because the dimension is fixed at 2³¹−1
hypersparse (D-10 A), a reader holding an old snapshot delays slot reuse but costs no
memory — the "ratchet into permanent capacity doubling" objection has no mechanism to
act on. Long analytics release their snapshot after building the live view (T-072), so
they never hold an epoch for their runtime.

## 4. Commit pipeline

```
WriteTxn (writer thread)
  validate constraints                 ← logical failures stop here, never reach the log
  append Begin…Commit to the log, fsync / group commit (F_FULLFSYNC on macOS)
  apply to writer-side copies:  Δ⁺/Δ⁻ · COW column chunks · generation bumps
  publish: wait(MATERIALIZE) → unload → read-only reload → new Arc<Snapshot>
  pointer swap
  retire slots and old objects with this epoch
```

- **COW column chunks**: a mutated 2¹⁶-slot chunk is copied once per transaction that
  touches it; unchanged chunks are shared by reference between snapshots.
- Apply failure after a durable commit → retry when snapshots drain → `NeedsReopen`
  only if the retry fails (D-26; [05](05-persistence.md) §4).
- Verified with TSan and `loom` (WS4).

## 5. Reader lifecycle

```
open snapshot (Arc clone) → operators over TopologyRead(Base+Δ) → gather → drop Arc
```

Global analytics: open snapshot → `GrB_extract` live view → **drop the snapshot** → run
LAGraph on the private copy → remap results. This is what makes epoch retirement safe
against long-running readers.

## 6. Recorded options

| Option | Adopt only if |
|---|---|
| Hot row-interleaved store (2–4 hottest properties per label) | T-026/T-085 show gather-bound workloads matter to real users |
| mmap/arena-backed matrices | someone is willing to own every GraphBLAS allocation via 10.4 arenas |
| Blocked relations | `GrB_wait` proves O(nnz) (S-04) |
| Per-relation reader mutex | T-015-P finds the hyper-hash corner and neither knob closes it |
