# 01 — Architecture overview

## 1. What nodus is

An embedded **hypergraph engine**: a property graph plus a **role-typed hypergraph**,
stored as sparse matrices and queried with **semiring algebra**. Rust core, Python
package first (Q-08). It is delivered in three phases with hard gates between them:

| Phase | Deliverable | Status |
|---|---|---|
| **P** | Python prototype over `python-graphblas`; real datasets; ≥ 5 external users; all architecture-deciding experiments. | Funded, 10–12 weeks. |
| **v0** | In-memory engine: single mutating thread, save/load, traversal, reachability, co-membership, analytics, Rust crate + Python wheels. **A library**, not a database. | Conditional on P's exit criteria (see [08](08-phase-p.md)). |
| **v1** | Durable, concurrent database: snapshots, single writer / many readers, append-only log, relational pipeline. | Design only, unfunded. Built on v0 evidence. |

**Not this project:** a Cypher-first LPG engine. Anyone wanting that should fork
LadybugDB (a Kùzu fork; Kùzu was archived 2025-10-10).

## 2. The governing principle

> **Rust owns the topology arrays, identity, bindings, joins, properties, mutation,
> durability. GraphBLAS computes set-valued sparse algebra and analytics over those
> arrays, loaded read-only.**

Two consequences shape everything else:

1. **GraphBLAS is a compute library, not the store.** Every published matrix is
   assembled from Rust-owned `Ap/Ah/Ai/Ax` arrays loaded with `GxB_IS_READONLY`
   (D-33''). Rust slices rows out of its own arrays with no FFI per row; GraphBLAS
   sees the same memory as an immutable input to `vxm`/`mxm`/LAGraph. The library
   itself enforces immutability: any call that would modify a read-only object returns
   `GxB_OUTPUT_IS_READONLY`.
2. **Everything that is not sparse algebra stays in Rust**: ids, labels, property
   columns, predicates, joins, gather, the mutation API, checkpoints, and (v1) the log
   and the relational pipeline.

Why not "500 lines of custom BLAS"? Because the expensive part is masked semiring
`mxm`/`vxm` with saxpy/dot/hash method selection, hypersparse formats, 40+ built-in
semirings, OpenMP parallelism and LAGraph — that is what is being bought. Whether it is
*worth* buying is exactly what Phase P measures (exit criterion 4: ≥ 30 % of query and
analytics time must land in `mxm`/masked/LAGraph work, otherwise the right engine is a
pure-Rust `vxm` kernel and this design is rewritten).

## 3. Layering

```
                    Python package (PyO3/maturin)         nodus-py
                    Rust facade — no GraphBLAS types      nodus
   ─────────────────────────────────────────────────────────────────
   Query builder → logical IR → operators                 nodus-core (v0)
     set operators (vxm/mxv, Reach, hyper_expand,         nodus-algo
     co-membership) ─ read via TopologyRead
     gather, ExpandRows, predicate masks, project/limit
     (v1) relational pipeline + planner + bridges
   ─────────────────────────────────────────────────────────────────
   Identity · labels · property columns · catalog         nodus-core
   Relations · HyperRelations · CSR arena · snapshots     nodus-core
   Checkpoint writer/loader (v0) · log + recovery (v1)    nodus-store
   ─────────────────────────────────────────────────────────────────
   Safe GraphBLAS wrapper (Matrix<T>, Vector<T>,          graphblas
     Context, ops, containers, iterators)
   Raw bindings, vendored SuiteSparse:GraphBLAS 10.5.1    graphblas-sys
```

Data flows *down* for mutation (API → Rust structures → working GraphBLAS matrix →
publish as read-only view) and *up* for reads (Rust arrays and read-only matrices →
operators → gather → typed rows → Python/Arrow-shaped results).

### Crate workspace (T-001)

| Crate | Responsibility |
|---|---|
| `graphblas-sys` | bindgen over the vendored submodule; CMake from `build.rs`; `system` feature for distro builds. Owned because the crates.io bindings are CC BY-NC. |
| `graphblas` | Safe core: `Context`, typed `Matrix<T>`/`Vector<T>`/`Scalar<T>`, `Drop`, `Send`, descriptors, built-in ops/monoids/semirings (incl. positional), `mxm/mxv/vxm`, eWise, apply, select, reduce, assign/extract, transpose, build, `GxB_Container` load/unload, iterators, sparsity control. |
| `nodus-core` | Ids, slots, generations, relations, hyper-relations, CSR arena, `TopologyRead`, labels, columns, catalog, mutation API, `Database::check()`. |
| `nodus-store` | Checkpoint format (`snap/`, `MANIFEST`), loader, orphan GC; v1: log segments, recovery. |
| `nodus-algo` | Set operators, reachability, co-membership, LAGraph-backed and hypergraph-native analytics, live-induced views. |
| `nodus` | Public facade (T-090, built). `Database`/`WriteTxn`/`Snapshot`, the D-27 builder re-exported through facade types plus an owned `QuerySpec` form, `CsrView`, HIF import, one `Error` enum. Depends on `nodus-core`/`nodus-algo`/`nodus-store` only; `tests/no_graphblas_in_api.rs` checks the manifest and `cargo metadata` and exercises every public type. |
| `nodus-py` | PyO3 bindings (T-094, built): module `nodus`, `abi3-py39`, maturin. Zero-copy NumPy CSR export (SciPy re-casts indices itself), HIF import, pytest suite. Wheel is self-contained for `libgraphblas` only with `maturin build --auditwheel=repair`; the default build links by build-tree rpath -- see [07](07-build-packaging.md) §5. |

### The facade layer (T-090)

The facade is the only crate a user of the engine is meant to depend on, and it is where
the "no GraphBLAS types" rule of §2 is made checkable rather than aspirational:

- **Ownership of the current snapshot.** `nodus::Database` holds `Mutex<Arc<Snapshot>>`
  and runs the same commit lifecycle as `nodus_core::Database` (`to_working` -> mutate ->
  `publish_with_policy` -> swap). It does not wrap the core type because the core type has
  no constructor from an existing `Snapshot`, and `Database::load` must install the one a
  checkpoint produced. On top it adds the single-writer exclusion the core leaves to the
  caller: `write()` blocks, `try_write()` fails with `Error::WriterBusy`, and a `WriteTxn`
  releases the writer on commit or drop.
- **Labels are `Bool` columns.** `nodus-core` has no label vector distinct from a property
  column; the facade reserves the column prefix `@label:` (`set_label(v, "Person")` writes
  `true` into `@label:Person`; `with_label("Person")` is `label_scan` on it). Plans show the
  column name.
- **Two forms of the D-27 builder.** `VertexQuery`/`RowQuery`/`HyperEdgeQuery` borrow the
  snapshot and wrap `nodus_algo`'s type-state builder one-to-one. `QuerySpec` is the owned
  form (source + steps) a binding that cannot hold a borrow builds up; `Snapshot::execute`
  replays it through the typed builder, so the plan it reports is the engine's `PlanOp` IR,
  not a re-implementation.
- **Errors.** One `nodus::Error`; engine (GraphBLAS) failures become `Error::Internal(String)`
  because exposing `GrB_Info` would make an FFI type part of the ABI and is not actionable
  at this layer.
- **`Context` re-export.** The one visibility change in a lower crate: `nodus-core`
  re-exports `graphblas::Context`, which the facade needs to construct relations and load
  checkpoints. It appears in no facade signature.

## 4. The two kinds of object GraphBLAS sees

| | Working matrix (writer side) | Published matrix (reader side) |
|---|---|---|
| Owner of arrays | GraphBLAS (normal owned object) | **Rust** (`Vec`s / arena slices) |
| Mutability | mutable via `setElement`, `assign`, … | **read-only**, enforced: mutation → `GxB_OUTPUT_IS_READONLY` |
| Pending work / jumbled | possible | impossible by construction |
| Row access from Rust | not used | direct slice of `Ap/Ai` |
| Sparsity | automatic | pinned `HYPERSPARSE + SPARSE` for relations |
| Lifetime | until publish | v0: the `&`/`&mut` borrow; v1: the `Arc<Snapshot>` |

Publication is an O(1) sequence of pointer moves: `wait(MATERIALIZE)` → `unload`
(arrays come back to Rust) → read-only reload. See [03](03-topology-storage.md).

## 5. Threading model

- Every thread that calls GraphBLAS engages a `GxB_Context` (D-18); the thread budget is
  set per context, not globally.
- v0: one mutating thread; analytics may use the full OpenMP budget.
- v1: one writer, many readers on immutable snapshots; global analytics run on a
  **live-induced copy** and release their snapshot after the extract, so long-running
  jobs never pin memory or epochs (T-072).
- Async runtimes call nodus from their blocking pool; this is documented, not hidden.

## 6. What v0 deliberately excludes

No transactions, no log, no concurrent readers, no query language, no joins, no
aggregation beyond count, no indexes unless P's users need them (T-032 deferred), no
path enumeration (v2). Each exclusion is a v1/v2 item whose v0 data structures are
already shaped for it (generation ids, epoch-retirable slots, immutable snapshot
objects, versioned checkpoint format) — that is the entire purpose of Part II.

## 7. Wall-clock reality

v0 ≈ 65–85 focused weeks, calendar ×1.5–2. The critical path
T-010 → T-012 → T-013 → T-019'' → T-021 → T-026/T-029 → T-051/T-052 → T-094 is ≈ 30–34
weeks with ×1.3, so **≥ 8–9 months regardless of team size**. Three engineers land near
the floor; one engineer at ≈ 1.3–1.7 years.
