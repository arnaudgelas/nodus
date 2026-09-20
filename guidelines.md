I’m assuming by “SuiteSparse graph Las” you mean **SuiteSparse:GraphBLAS**. That is a very good fit for a local analytical graph engine: GraphBLAS is explicitly designed around sparse adjacency/incidence matrices, semirings, masks, `mxv`/`mxm`, reductions, etc. The current stable SuiteSparse:GraphBLAS release is 10.5.0, dated August 12, 2026. :chatgpt-content-reference{index="0"}

I would design this as a **Rust database that owns storage, transactions, schema, IDs, querying, and planning, while SuiteSparse:GraphBLAS is an execution kernel**. I would not let GraphBLAS itself become the database.

## Target architecture

```text
               Rust public API / CLI
                       │
                 Query language
                       │
               Parser + logical IR
                       │
                  Query planner
                 /             \
        scalar/property      graph algebra
           operators           operators
              │                   │
       Rust column/index     GraphBLAS engine
              │                   │
              └───────┬───────────┘
                      │
                Transaction layer
                      │
          ┌───────────┴────────────┐
          │                        │
    Property storage         Matrix storage
    metadata / indexes       adjacency/incidence
          │                        │
          └───────────┬────────────┘
                      │
             local database files
```

### 1. Establish the data model first

I would make the internal model more general than a property graph from day one.

Use three core ID types:

```rust
pub struct VertexId(u64);
pub struct EdgeId(u64);
pub struct HyperEdgeId(u64);
```

Then model conventional graph edges as a specialization of incidence relationships.

For a normal directed graph, maintain one sparse adjacency matrix per relationship type:

```text
A_FOLLOWS[source, target] = true
A_LIKES[source, target]   = true
A_WORKS_AT[source, target] = true
```

This gives extremely natural GraphBLAS execution. BFS, reachability, typed traversal and many pattern operations become sparse matrix/vector operations. GraphBLAS itself is based precisely on this representation. :chatgpt-content-reference{index="1"}

For a hypergraph, instead use incidence matrices:

```text
H[vertex, hyperedge]
```

For directed hypergraphs, I would use two:

```text
H_in [vertex, hyperedge]
H_out[vertex, hyperedge]
```

A hyperedge like

```text
{Alice, Bob} --purchased--> {ProductA, ProductB}
```

becomes entries in `H_in` and `H_out`.

That is preferable to encoding hyperedges as fake vertices because it preserves the actual algebraic structure.

### 2. Keep topology and properties separate

Do **not** put arbitrary graph properties into GraphBLAS matrices.

GraphBLAS should own topology and values that participate directly in algebra:

```text
A_CONNECTED : bool
A_WEIGHT    : f64
A_DISTANCE  : f32
A_TIMESTAMP : u64
```

Everything else belongs in Rust-managed property storage:

```text
vertex table
------------
vertex_id
label
name
age
country
...

edge table
----------
edge_id
type
src
dst
created_at
metadata
...
```

Internally I would make properties column-oriented rather than storing a `HashMap<String, Value>` on every object.

Something roughly like:

```rust
enum Column {
    Bool(...),
    I64(...),
    U64(...),
    F64(...),
    String(...),
    Bytes(...),
}
```

This will make predicates such as

```text
Person.age > 30
```

dramatically cheaper to evaluate.

The result of a scalar predicate should ideally become a GraphBLAS mask/vector so that property filtering and graph traversal compose efficiently.

For example:

```text
persons_over_30
      ↓
sparse boolean vector M

Mᵀ A_FOLLOWS
```

That boundary between Rust column processing and GraphBLAS is one of the most important architectural decisions.

## 3. Build your own thin GraphBLAS Rust layer

SuiteSparse:GraphBLAS itself is Apache-2.0. :chatgpt-content-reference{index="2"}

There is an existing Rust wrapper, `graphblas_sparse_linear_algebra`, and its latest version listing currently reaches 0.63.1. However, the published wrapper states that it is licensed under **Creative Commons Attribution Non Commercial 4.0**. :chatgpt-content-reference{index="3"}

For that reason, I would build:

```text
crates/
  graphblas-sys/
  graphblas/
```

`graphblas-sys` contains almost nothing beyond bindgen/manual C declarations.

```text
unsafe extern "C" {
    ...
}
```

`graphblas` contains your safe Rust API.

For example:

```rust
pub struct Matrix<T> {
    raw: NonNull<GrB_Matrix_opaque>,
    _type: PhantomData<T>,
}

impl<T> Drop for Matrix<T> {
    fn drop(&mut self) {
        unsafe {
            GrB_Matrix_free(...);
        }
    }
}
```

Expose only the subset the database actually needs initially:

```text
matrix create/free
vector create/free

set/extract element
build from tuples

mxv
vxm
mxm

ewise_add
ewise_mult

select
apply
reduce

assign/subassign

transpose

serialize
deserialize
```

Do not try to reproduce the entire GraphBLAS API immediately.

## 4. Make persistence database-owned

SuiteSparse already supports matrix serialization/deserialization, including compressed serialized blobs. Current documentation describes Zstd as the default compression, with LZ4/LZ4HC alternatives. :chatgpt-content-reference{index="4"}

That makes it useful for **checkpoints**, but I would not treat the serialized blob as your database format.

Instead:

```text
database/
  MANIFEST
  catalog/
  wal/
  properties/
  matrices/
      relation_001.snapshot
      relation_002.snapshot
  indexes/
```

Think of persisted matrices as checkpoints:

```text
WAL
 ↓
mutable in-memory matrices
 ↓ checkpoint
GraphBLAS serialized snapshot
```

On startup:

```text
load latest matrix snapshots
→ replay WAL
→ database ready
```

This lets you change your storage strategy later without tying your database file format directly to GraphBLAS internals.

## 5. Transactions: start deliberately simple

I would not attempt MVCC over mutable GraphBLAS matrices in version 1.

Start with:

```text
multiple readers
single writer
```

A write transaction accumulates changes as a Rust-side delta:

```rust
enum Mutation {
    AddVertex(...),
    DeleteVertex(...),
    AddEdge(...),
    DeleteEdge(...),
    SetProperty(...),
}
```

Commit:

```text
1. append transaction to WAL
2. fsync WAL
3. apply topology delta to matrices
4. apply property delta
5. advance committed transaction ID
```

GraphBLAS matrices then represent the current committed state.

Later, if snapshot isolation becomes necessary, introduce:

```text
base matrix
+
immutable transaction deltas
```

rather than attempting to clone whole sparse matrices per transaction.

## 6. Be very careful about vertex IDs

A major design trap would be making externally visible IDs equal to GraphBLAS row numbers.

Instead maintain:

```text
External Vertex ID
       ↓
Stable DB VertexId
       ↓
MatrixSlot
```

For example:

```rust
struct VertexRecord {
    id: VertexId,
    slot: MatrixIndex,
}
```

Matrix slots can therefore eventually be compacted or remapped.

Never expose `slot = 471921` to users as the permanent vertex identity.

That separation will save you considerable pain around deletion, compaction and imports.

## 7. Start with typed matrices

Suppose the graph contains:

```text
(:Person)-[:FOLLOWS]->(:Person)
(:Person)-[:WORKS_AT]->(:Company)
(:Company)-[:LOCATED_IN]->(:Country)
```

I would store:

```text
A_FOLLOWS
A_WORKS_AT
A_LOCATED_IN
```

rather than one enormous matrix containing relationship IDs.

That makes a query such as:

```text
Person -FOLLOWS-> Person -WORKS_AT-> Company
```

roughly:

```text
A_FOLLOWS × A_WORKS_AT
```

under an appropriate Boolean semiring.

For queries starting from one vertex, prefer vector/matrix operations:

```text
frontier × A_FOLLOWS
```

instead of materializing an entire matrix product.

That distinction needs to be part of the planner.

## 8. Query IR should be algebra-aware

I would not start by implementing Cypher directly.

First design a compact internal algebra:

```rust
enum LogicalOp {
    ScanVertices { label: LabelId },
    Filter { predicate: Expr },

    Expand {
        relation: RelationId,
        direction: Direction,
    },

    ExpandHyper {
        relation: RelationId,
        direction: Direction,
    },

    Join(...),
    Project(...),
    Aggregate(...),
    Limit(...),
}
```

Then lower this into an execution IR:

```rust
enum PhysicalOp {
    PropertyScan(...),
    SparseVectorFilter(...),

    MxV(...),
    VxM(...),
    MxM(...),

    EWiseIntersect(...),
    Mask(...),
    Reduce(...),

    HashJoin(...),
}
```

This lets the optimizer decide that:

```text
MATCH (a:Person {name:"Alice"})-[:FOLLOWS]->(b)
```

should become:

```text
Alice → sparse singleton vector
      → vxm(A_FOLLOWS)
      → result vertices
```

rather than a generic graph iterator.

## 9. Treat semirings as part of the execution system

One major reason to choose GraphBLAS is that the same topology supports very different algorithms simply by changing operators/semirings.

You should make that capability visible inside the engine.

For instance:

```rust
enum Semiring {
    Boolean,
    MinPlusF64,
    PlusTimesF64,
    AnyPair,
}
```

Then:

```text
Boolean       → reachability
Min-plus      → shortest path
Plus-times    → weighted propagation
Any-pair      → structural traversal
```

Eventually you can expose custom analytics without building a separate algorithm subsystem.

## 10. Hypergraphs fit surprisingly cleanly

The most interesting architecture would actually make hypergraph traversal a first-class physical operator.

Given incidence matrix:

```text
H : vertices × hyperedges
```

vertex → hyperedge expansion:

```text
vᵀ H
```

hyperedge → vertex expansion:

```text
eᵀ Hᵀ
```

So a two-stage traversal is effectively:

```text
vertex
  ↓
incident hyperedges
  ↓
participating vertices
```

For directed hypergraphs:

```text
vᵀ H_out → e
eᵀ H_inᵀ → destination vertices
```

That gives the database a capability most ordinary property-graph engines do not naturally possess.

I would therefore implement the internal storage model so that:

```text
ordinary edge = optimized binary relationship
hyperedge     = general incidence relationship
```

rather than trying to retrofit hyperedges later.

## 11. Proposed Rust workspace

```text
graphdb/
├── Cargo.toml
├── crates/
│
├── graphblas-sys/
│   ├── build.rs
│   └── src/lib.rs
│
├── graphblas/
│   ├── matrix.rs
│   ├── vector.rs
│   ├── operators.rs
│   ├── semiring.rs
│   ├── serialize.rs
│   └── context.rs
│
├── graph-core/
│   ├── ids.rs
│   ├── value.rs
│   ├── schema.rs
│   ├── graph.rs
│   └── hypergraph.rs
│
├── storage/
│   ├── catalog.rs
│   ├── property_store.rs
│   ├── matrix_store.rs
│   ├── wal.rs
│   ├── snapshot.rs
│   └── recovery.rs
│
├── transaction/
│   ├── txn.rs
│   ├── mutation.rs
│   └── commit.rs
│
├── query-ir/
│   ├── logical.rs
│   ├── physical.rs
│   └── expression.rs
│
├── planner/
│   ├── rules.rs
│   ├── statistics.rs
│   └── cost.rs
│
├── executor/
│   ├── scalar.rs
│   ├── graphblas.rs
│   └── pipeline.rs
│
├── query/
│   ├── lexer.rs
│   ├── parser.rs
│   └── ast.rs
│
├── algorithms/
│   ├── bfs.rs
│   ├── shortest_path.rs
│   ├── pagerank.rs
│   ├── components.rs
│   └── triangles.rs
│
├── db/
│   └── lib.rs
│
└── cli/
    └── main.rs
```

The public API should live in `db`, not leak GraphBLAS types:

```rust
let db = Database::open("./social.graphdb")?;

let alice = db.create_vertex("Person")?
    .set("name", "Alice")?
    .finish()?;

let bob = db.create_vertex("Person")?
    .set("name", "Bob")?
    .finish()?;

db.create_edge(alice, "FOLLOWS", bob)?;
```

GraphBLAS remains an implementation detail.

## 12. Development phases

I would sequence the work this way:

1. **GraphBLAS spike.** Build your own Rust FFI against SuiteSparse 10.5.x and demonstrate Boolean `vxm`, `mxm`, tuple import/export, masking and matrix serialization. GraphBLAS is heavily parallel and relies on OpenMP, so packaging/build behavior needs to be understood early. :chatgpt-content-reference{index="5"}

2. **In-memory graph kernel.** Implement stable vertex IDs, typed adjacency matrices, create/delete vertex, create/delete edge, neighbors, BFS, two-hop traversal and shortest path.

3. **Hypergraph kernel.** Add incidence matrices and prove ordinary and directed hypergraph traversal.

4. **Property engine.** Add typed column storage, labels, property predicates and indexes. Make property filters produce GraphBLAS masks.

5. **Persistence.** Implement manifest, catalog, WAL, matrix snapshots, recovery and atomic commits. Use GraphBLAS serialization for matrix checkpoint blobs rather than as the whole DB format. :chatgpt-content-reference{index="6"}

6. **Query IR and executor.** Build the logical/physical IR before settling on syntax.

7. **Query language.** Initially use a deliberately small language, perhaps inspired by Cypher but without trying to claim compatibility.

8. **Optimizer.** Add cardinality statistics, direction choice, starting-node selection, filter pushdown, vector-vs-matrix traversal selection and selective matrix materialization.

9. **Analytical operators.** BFS, connected components, PageRank, triangle counting, shortest paths and regular-path-query operations. LAGraph exists specifically as a library of GraphBLAS graph algorithms and is useful as a correctness/performance reference. :chatgpt-content-reference{index="7"}

10. **Hardening.** Crash-injection testing, property tests, fuzzing of parser/storage recovery, matrix/database consistency checking and benchmark suites.

## What I would deliberately exclude from the first version

Do not initially build replication, clustering, distributed matrices, arbitrary Cypher compatibility, multi-writer transactions, elaborate MVCC, full-text search, vector search, server networking, ACLs, or GPU execution.

The initial product should be much closer to:

```text
SQLite
+
property graph
+
hypergraph
+
GraphBLAS analytics
```

than to Neo4j Server.

That is a much stronger scope.

## The MVP acceptance test I would use

The first genuinely convincing release should be able to open a local file and run something like:

```text
CREATE (:Person {name: "Alice"})
CREATE (:Person {name: "Bob"})
CREATE Alice-[:KNOWS]->Bob
```

then execute:

```text
MATCH (:Person {name:"Alice"})
      -[:KNOWS|FOLLOWS*1..5]->
      (p:Person)
WHERE p.age > 30
RETURN p.name
```

with the traversal lowered to GraphBLAS vector/matrix operations rather than pointer chasing.

It should also support something conventional databases generally cannot express naturally:

```text
MATCH (researcher)
      -[:MEMBER_OF_HYPEREDGE]->
      (publication)
      -[:CONTAINS]->
      (coauthor)
```

through incidence-matrix operations.

The architectural principle I’d keep fixed throughout is:

> **Rust is the database. GraphBLAS is the graph-compute ISA.**

That separation gives you durable storage semantics and Rust ergonomics without fighting SuiteSparse, while still exploiting the thing SuiteSparse is exceptionally good at: high-performance sparse graph algebra.

Three decisions would materially alter the next-level design: whether this is intended to be **Apache/MIT-compatible and potentially commercial**, whether your dominant workload is **OLTP-like mutations or analytical traversal**, and whether **hypergraphs are a primary feature or merely something the storage model should permit**. Those answers determine the transaction model, matrix partitioning, and how ambitious the query language should be.
