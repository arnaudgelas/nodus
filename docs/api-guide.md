# nodus API guide

How to use the `nodus` Rust facade (`crates/nodus`) and the `nodus` Python package
(`crates/nodus-py`). It covers what exists today and says plainly what does not.

Every code sample below is a verbatim excerpt of a file that is compiled or run:

| Language | Source of the samples | How it is checked |
|---|---|---|
| Rust | [`crates/nodus/examples/api_guide.rs`](../crates/nodus/examples/api_guide.rs) | `cargo run -p nodus --example api_guide` (asserts every claim made in the sample) |
| Python | [`crates/nodus-py/examples/api_guide.py`](../crates/nodus-py/examples/api_guide.py) | `maturin develop && python crates/nodus-py/examples/api_guide.py` |
| both | `scripts/check-api-guide.py` | fails if a fenced block in this file is not a contiguous excerpt of the example file |

The worked query examples are the 24 golden queries of [`golden-queries.md`](golden-queries.md),
on that document's fixture graph, with the same expected answers as the test suites
(`crates/nodus/tests/golden_queries.rs`, `crates/nodus-py/tests/test_golden_queries.py`).

Contents: [1 Install](#1-install-and-status) - [2 Ids and values](#2-ids-and-values) -
[3 Open, save, load](#3-open-save-load) - [4 Writing](#4-writing-vertices-edges-hyperedges) -
[5 Reading](#5-reading-from-a-snapshot) - [6 Queries](#6-the-query-builder-and-the-24-golden-queries) -
[7 Analytics](#7-analytics) - [8 CSR export](#8-csr-export) - [9 Import and export](#9-import-and-export) -
[10 Snapshots and transactions](#10-snapshots-and-transactions) -
[11 Threads, processes, fork, OpenMP](#11-threads-processes-fork-and-openmp) -
[12 Errors](#12-error-handling) - [13 Memory model](#13-memory-model-summary) -
[14 Limitations](#14-limitations-stated-plainly)

## 1. Install and status

Nothing is published to crates.io or PyPI. `nodus` is `publish = false`; there is no wheel on an
index.

- **Rust:** depend on the workspace crate by path (`nodus = { path = "crates/nodus" }`). The facade
  depends on `nodus-core`, `nodus-algo` and `nodus-store` only; **no GraphBLAS type appears in its
  API** (`crates/nodus/tests/no_graphblas_in_api.rs` enforces it). Building compiles the vendored
  SuiteSparse:GraphBLAS, so first run
  `git submodule update --init --depth 1 vendor/GraphBLAS`; expect a multi-minute first build.
- **Python:** `cd crates/nodus-py && maturin develop` into a virtualenv with `numpy` (and `scipy`
  for `CsrMatrix.to_scipy`). The module is `nodus`; requires CPython >= 3.9 (abi3). For a
  distributable wheel use `scripts/build-wheel.sh`, not plain `maturin build` (see
  [section 11](#11-threads-processes-fork-and-openmp) and `docs/design/07-build-packaging.md` section 3).
  Only macOS arm64 has been built and exercised; Linux wheels are not built.
- **What it is:** an embedded, in-memory property graph plus role-typed hypergraph engine over
  sparse matrices. A library, not a server. Persistence is whole-database checkpoints
  ([section 3](#3-open-save-load)); a durable database opened with `Database::open` (Python `Database.open`) adds a write-ahead log.

Names are used identically in both languages unless a section says otherwise. Rust methods return
`nodus::Result<T>`; the Python binding raises exceptions ([section 12](#12-error-handling)).

## 2. Ids and values

- `VertexId` and `EdgeId` are opaque, generation-checked handles. In Rust they are `Copy` types
  (`to_raw()` / `from_raw(u64)` give the packed `u64`); in Python they are plain `int`s (that same
  packed `u64`). Removing a vertex or edge makes its id **stale**, even if its slot is reused:
  every use afterwards is `Error::StaleId` / `nodus.StaleIdError`.
- Binary edges of an *identified* relation and hyperedges share one `EdgeId` space.
- A vertex's **slot** is the row/column it occupies in every matrix. `Snapshot::slot_of` and
  `vertex_at_slot` convert. Vertex lists in results are in slot order, which for a fresh database
  is creation order (a freed slot is reused by a later vertex).
- Property values are `Value`: `Null`, `Bool`, `I64`, `F64`, `String`, `Bytes`, `Timestamp(i64)`
  (milliseconds since the Unix epoch). In Python: `None`, `bool`, `int`, `float`, `str`, `bytes`,
  and `nodus.Timestamp(millis)` (a plain `int` is always `I64`, so an instant needs the wrapper).
  Writing `Null`/`None` clears a value.
- A **label** is a `Bool` property column named `@label:<name>` (`nodus::label_column`). Labels
  are therefore ordinary columns; there is no separate label store.
- A **relation name**, **hyper-relation name** and **column name** share one flat namespace.

## 3. Open, save, load

```rust
let db = Database::open_in_memory();
db.commit(|txn| {
    txn.declare_relation("knows")?;
    let a = txn.add_vertex()?;
    let b = txn.add_vertex()?;
    txn.add_edge("knows", a, b)?;
    Ok(())
})?;

let dir = std::env::temp_dir().join(format!("nodus-api-guide-{}", std::process::id()));
let seq = db.save(&dir)?; // checkpoint sequence number
let db2 = Database::load(&dir)?; // same ids, same answers
assert_eq!(db2.snapshot().vertex_count(), 2);
assert!(db.save(&dir)? > seq); // each save is a new checkpoint with a higher sequence number

// Loading a directory with no checkpoint yields an empty database, so
// `load` then `save` is the ordinary open-or-create sequence.
let fresh = Database::load(dir.join("does-not-exist-yet"))?;
assert_eq!(fresh.snapshot().vertex_count(), 0);
```

```python
db = nodus.Database()  # in memory
with db.write() as txn:
    txn.declare_relation("knows")
    a, b = txn.add_vertex(), txn.add_vertex()
    txn.add_edge("knows", a, b)

with tempfile.TemporaryDirectory() as tmp:
    seq = db.save(os.path.join(tmp, "ckpt"))  # checkpoint sequence number
    db2 = nodus.Database.load(os.path.join(tmp, "ckpt"))
    assert db2.snapshot().vertex_count() == 2
    assert db.save(os.path.join(tmp, "ckpt")) > seq
    # A directory with no checkpoint loads as an empty database.
    assert nodus.Database.load(os.path.join(tmp, "new")).snapshot().vertex_count() == 0
```

- `Database::open_in_memory()` (Python `nodus.Database()`) starts empty. `Database::default()` is the
  same. `Database::with_policy(..)` picks a [compaction policy](#10-snapshots-and-transactions).
- `save(path)` writes a complete new checkpoint into the directory `path` (created if needed) and
  returns its sequence number. The new checkpoint becomes current by atomically renaming the
  `MANIFEST`; the previous checkpoint is garbage-collected. It snapshots whatever was current when
  `save` was called; readers and an open write transaction are not blocked.
- `load(path)` reads the checkpoint the `MANIFEST` names and rebuilds a database with the same
  ids. A missing directory or one with no checkpoint gives an empty database.
- **Anything not saved is lost** unless the database was opened with `open` (see below). `save` has no log; a crash between saves loses the commits since
  the last save.
- **Format facts that matter to you** (`docs/format.md`, section 15 and
  `docs/design/05-persistence.md` section 1a): the checkpoint is uncompressed (no zstd) and carries
  **no CRC**, so a flipped bit inside an array is read back as data; `load` runs the
  invariant checker and fails with `Error::Checkpoint` if the files are mutually inconsistent.
  Every `save` rewrites everything. Measured on one machine, a checkpoint costs 10.9-12.1
  bytes per stored entry (30.1 for identified relations) and **load is 13-40x slower than save**
  (for 10^7 structural entries: 0.2 s to save, 7.5 s to load; identified: 0.9 s and 37.7 s).
- Checkpoints do not carry the compaction policy; a loaded database starts with
  `CompactionPolicy::EveryCommit`.

### Durable databases, compaction, slot reuse and GQL (Python)

The facade's `Database::open`, `checkpoint`, `compact` and the `nodus-gql` crate are exposed in
Python. (The Rust side is documented on the facade; this subsection covers the binding.)

```python
with tempfile.TemporaryDirectory() as tmp:
    path = os.path.join(tmp, "db")
    db = nodus.Database.open(path)  # durable: every commit is logged before it is published
    assert db.is_durable and db.needs_reopen is None
    with db.write() as txn:
        txn.declare_relation("knows")
        a, b = txn.add_vertex(), txn.add_vertex()
        txn.add_edge("knows", a, b)
    assert db.wal_bytes > 0
    db.checkpoint()  # fold the log into a new checkpoint
    del db  # one opener per directory: drop it before reopening
    db = nodus.Database.open(path)
    assert db.snapshot().vertex_count() == 2
```

```python
db = nodus.Database()
db.set_policy("deferred", min_levels=8)  # cheap commits, compact later
db.set_slot_reuse("epoch_retired")  # a pinned reader's slots are never re-bound
assert db.slot_reuse == "epoch_retired"
report = db.compact()  # off the commit path; returns a dict of counters
assert report["levels_after"] <= report["levels_before"]
```

```python
db = nodus.Database()
with db.write() as txn:
    txn.declare_relation("knows")
    a, b = txn.add_vertex(), txn.add_vertex()
    for v, name in ((a, "alice"), (b, "bob")):
        txn.set_label(v, "Person")
        txn.set_property(v, "name", name)
    txn.add_edge("knows", a, b)
rows = db.query("MATCH (a:Person)-[:knows]->(x) WHERE a.name = 'alice' RETURN x.name")
assert rows == [{"vertex": b, "name": "bob"}]
assert db.snapshot().query("MATCH (x:Person) RETURN COUNT(x)") == [{"count": 2}]
try:
    db.query("MATCH (x RETURN x")
except nodus.GqlError:  # a NodusError subclass
    pass
```

- `Database.open(path, *, segment_size_bytes=None, log_bound_percent=None, min_log_bound_bytes=None,
  recovery_memory_limit=None, drain_wait_ms=None)` is `Database::open_with`: it loads the latest
  checkpoint, replays the write-ahead log, and logs every later commit before publishing it. A
  second opener of the same directory raises `OSError`. `is_durable`, `needs_reopen` and
  `wal_bytes` are read-only properties; `checkpoint()` returns the new sequence number and raises
  `NodusError` on an in-memory database.
- `needs_reopen` is `None` while healthy, otherwise the reason string. In that state reads keep
  working and writes raise `nodus.NeedsReopenError` (a `NodusError`); reopen the directory.
- `compact()` / `compact_with(name, fanout=None, min_levels=None)` run one compaction pass off the
  commit path (`name` as in `set_policy`) and return a dict: `merges_planned`, `merges_applied`,
  `merges_stale`, `levels_before`, `levels_after`, `plan_micros`, `apply_micros`.
- `slot_reuse` / `set_slot_reuse("immediate" | "epoch_retired")` and `live_snapshots` mirror the
  facade; `"epoch_retired"` keeps a freed slot out of reuse while a held snapshot can still see it.
- `Database.query(text)` and `Snapshot.query(text)` run a GQL-subset query (`nodus-gql`) and return a
  list of dicts: `RETURN x` gives `{"vertex": id}`, `RETURN x.col` gives `{"vertex": id, "col": value}`,
  `COUNT(x)` gives `[{"count": n}]`, a hyperedge variable gives `{"edge": id}`, and several vertex
  variables give one dict `{var: [ids]}`. Syntax, binding and unsupported-construct failures raise
  `nodus.GqlError`; engine failures use the usual exceptions (an unknown relation is `KeyError`).

## 4. Writing: vertices, edges, hyperedges

All writes go through a **write transaction** (`Database::write()`, Python `with db.write() as txn`).
It is a private working copy: nothing is visible to other readers until `commit`, and dropping or
`abort`ing it discards everything. Reads inside the transaction see its own uncommitted writes.
See [section 10](#10-snapshots-and-transactions) for the one-writer rule.

Declare relations first (`declare_relation` for a structural relation, `declare_identified_relation`,
`declare_hyper_relation(name, roles)`); columns are created on first `set_property`, or explicitly
with `declare_column`.

- **Structural** relation: directed, parallel edges collapse. `add_edge` returns `false` when the
  edge was already present.
- **Identified** relation: each `add_identified_edge` mints an `EdgeId`; two calls with the same
  endpoints give two distinct parallel edges.
- **Hyper-relation:** a hyperedge is a set of `(role, members)` groups over the roles declared
  with the relation (at least one role, no duplicates). A vertex may play several roles in one
  hyperedge, and a role may have any number of members.

### Vertices, labels, properties, binary edges

```rust
let db = Database::open_in_memory();
let mut txn = db.write();
txn.declare_relation("knows")?;
txn.declare_identified_relation("sent")?;

let a = txn.add_vertex()?;
let b = txn.add_vertex()?;
txn.set_label(a, "Person")?;
txn.set_property(a, "name", Value::String("alice".into()))?;
txn.set_property(a, "age", Value::I64(30))?;
assert!(txn.has_label(a, "Person")?);
assert_eq!(txn.get_property(a, "age")?, Some(Value::I64(30)));
txn.set_property(a, "age", Value::Null)?; // Null clears the value
assert_eq!(txn.get_property(a, "age")?, None);

assert!(txn.add_edge("knows", a, b)?); // true: newly added
assert!(!txn.add_edge("knows", a, b)?); // false: already there
let e1 = txn.add_identified_edge("sent", a, b)?;
let e2 = txn.add_identified_edge("sent", a, b)?; // a parallel edge, a distinct EdgeId
assert_ne!(e1, e2);
assert!(txn.remove_identified_edge("sent", a, b, e1)?);
assert!(txn.remove_edge("knows", a, b)?);

// Removing a vertex removes its edges and memberships and clears its properties;
// its id is stale from then on.
txn.remove_vertex(b)?;
assert!(!txn.contains_vertex(b));
assert!(matches!(txn.set_label(b, "Person"), Err(Error::StaleId(_))));
txn.commit()?;

let snap = db.snapshot();
assert_eq!(snap.vertices(), vec![a]);
assert_eq!(snap.labels_of(a)?, vec!["Person".to_string()]);
assert_eq!(snap.relation_kind("sent"), Some(RelationKind::Identified));
assert!(matches!(snap.get_property(b, "name"), Err(Error::StaleId(_))));
```

```python
db = nodus.Database()
with db.write() as txn:
    txn.declare_relation("knows")
    txn.declare_identified_relation("sent")
    a, b = txn.add_vertex(), txn.add_vertex()  # ids are plain ints
    txn.set_label(a, "Person")
    txn.set_property(a, "name", "alice")
    txn.set_property(a, "age", 30)
    txn.set_property(a, "seen", nodus.Timestamp(1_700_000_000_123))  # an instant, not an int
    txn.set_property(a, "age", None)  # None clears the value
    assert txn.get_property(a, "age") is None

    assert txn.add_edge("knows", a, b) is True
    assert txn.add_edge("knows", a, b) is False  # already there
    e1 = txn.add_identified_edge("sent", a, b)
    e2 = txn.add_identified_edge("sent", a, b)  # parallel edge, distinct id
    assert e1 != e2
    assert txn.remove_identified_edge("sent", a, b, e1)
    txn.remove_vertex(b)  # removes its edges and memberships too

s = db.snapshot()
assert s.vertices() == [a]
assert s.labels_of(a) == ["Person"]
assert isinstance(s.get_property(a, "seen"), nodus.Timestamp)
try:
    s.get_property(b, "name")
except nodus.StaleIdError:
    pass  # the id of a removed vertex is stale
else:
    raise AssertionError("expected StaleIdError")
```

`remove_vertex` removes every edge and hyperedge membership the vertex takes part in, in every
relation, and clears its properties. For bulk loading use `add_edges_batch(relation, &[(s, t)])`
(Python: a list of `(s, t)` tuples), which resolves, sorts and de-duplicates the batch once; it is
the same storage path as `add_edge`, with less per-edge overhead.

### Hyperedges and roles

```rust
let db = Database::open_in_memory();
let mut txn = db.write();
txn.declare_hyper_relation("meeting", &["organizer", "attendee"])?;
let (a, b, c, d) = (txn.add_vertex()?, txn.add_vertex()?, txn.add_vertex()?, txn.add_vertex()?);

// One call: a hyperedge is a set of (role, members) groups.
let m = txn.add_hyperedge("meeting", &[("organizer", &[a]), ("attendee", &[b, c])])?;
// Or grow it afterwards.
assert!(txn.add_member("meeting", m, "attendee", d)?);
assert!(!txn.add_member("meeting", m, "attendee", d)?); // already a member
assert!(txn.remove_member("meeting", m, "attendee", c)?);
assert_eq!(txn.members("meeting", m, "attendee")?, vec![b, d]);

// An undeclared role is an error that names the hyper-relation and the role.
match txn.add_member("meeting", m, "chair", a) {
    Err(Error::UnknownRole { hyper, role }) => assert_eq!((hyper.as_str(), role.as_str()), ("meeting", "chair")),
    other => panic!("{other:?}"),
}
txn.commit()?;

let snap = db.snapshot();
assert_eq!(snap.roles("meeting")?, vec!["organizer".to_string(), "attendee".to_string()]);
assert_eq!(snap.incident("meeting", a, "organizer")?, vec![m]);
assert!(snap.is_member("meeting", m, "attendee", b)?);

// Bulk form: one call, many hyperedges.
let mut txn = db.write();
let ids = txn.add_hyperedges_batch("meeting", &[&[("organizer", &[b]), ("attendee", &[a])], &[("organizer", &[d])]])?;
assert_eq!(ids.len(), 2);
txn.remove_hyperedge("meeting", ids[1])?; // frees the id
txn.commit()?;
```

```python
db = nodus.Database()
with db.write() as txn:
    txn.declare_hyper_relation("meeting", ["organizer", "attendee"])
    a, b, c, d = (txn.add_vertex() for _ in range(4))
    m = txn.add_hyperedge("meeting", {"organizer": [a], "attendee": [b, c]})
    assert txn.add_member("meeting", m, "attendee", d)
    assert txn.remove_member("meeting", m, "attendee", c)
    assert txn.members("meeting", m, "attendee") == [b, d]
    try:
        txn.add_member("meeting", m, "chair", a)  # undeclared role
    except KeyError:
        pass
    else:
        raise AssertionError("expected KeyError")

s = db.snapshot()
assert s.roles("meeting") == ["organizer", "attendee"]
assert s.incident("meeting", a, "organizer") == [m]

with db.write() as txn:  # bulk form
    ids = txn.add_hyperedges_batch("meeting", [{"organizer": [b], "attendee": [a]}, {"organizer": [d]}])
    txn.remove_hyperedge("meeting", ids[1])
```

Python takes the member groups as a dict `{role: [vertex, ...]}`; Rust as `&[(&str, &[VertexId])]`.

## 5. Reading from a snapshot

`Database::snapshot()` returns a `Snapshot`: an immutable, O(1)-to-take view. Direct reads, all of
which fail with a typed error on an unknown name or stale id rather than returning an empty result:

| | Rust / Python (same names) |
|---|---|
| schema | `relations()`, `relation_kind(name)`, `hyper_relations()`, `roles(hyper)`, `columns()`, `labels()` |
| vertices | `vertex_count()`, `vertices()`, `contains_vertex(v)`, `slot_of(v)`, `vertex_at_slot(i)` |
| labels, properties | `has_label(v, l)`, `labels_of(v)`, `get_property(v, column)` |
| binary relations | `neighbours_out/in(rel, v)`, `degree_out/in(rel, v)`, `has_edge(rel, s, t)`, `edges_between(rel, s, t)` |
| hyper-relations | `incident(hyper, v, role)`, `members(hyper, e, role)`, `is_member(hyper, e, role, v)` |
| one-shot traversal | `reach(relations, sources, min, max, dir)`, `gather(ids, columns)` |

`degree_out/in` on an identified relation counts **edges**; `neighbours_out/in` returns **distinct
neighbours** (the collapsed adjacency). On a structural relation they always agree.

## 6. The query builder and the 24 golden queries

A query starts from a snapshot (`from_vertices`, `with_label`, `label_scan`, `hyperedges_where`)
and chains steps. There are three builder types:

- `VertexQuery`: a set of vertices. Steps: `expand(relation, dir)`, `reach(relations, min, max, dir)`,
  `hyper_expand(hyper, from_role, to_role)`, `comembership(hyper, role_a, role_b, form)`,
  `filter_mask(column, predicate)`, `intersect(&other)`, `union(&other)`; terminals `vertices()`,
  `count()`, `plan()`; `gather(columns)` turns it into rows.
- `RowQuery`: rows of gathered columns (the "Bind" bridge). `project(columns)`, `limit(n)`,
  `rows()`, `columns()`, `count()`, `collect()` (back to a vertex set, the "Collect" bridge).
- `HyperEdgeQuery`: a set of hyperedges. `and_role(role, v)`, `or_role(role, v)`, `edges()`,
  `members(role)`, `count()`.

`Direction` is `Forward`/`Reverse` (Python `"out"`/`"in"`); `MaxHops` is `Bounded(n)`/`Unbounded`
(Python `max_hops=None`). `Predicate` is exactly `Eq(v)`, `Ne(v)`, `IsNull`, `IsNotNull`
(Python `nodus.eq(v)`, `ne`, `is_null()`, `is_not_null()`). A null never matches `Eq` or `Ne`.
Results are vertex/edge lists in slot order.

**Rust vs Python.** The Rust builder validates each step as it is built, so
`with_label("Nonexistent")` is itself an `Err`. The Python `Query` only records steps; the same
mistake raises `KeyError` at the terminal (`.vertices()`, `.count()`, `.rows()`). Python rows are dicts
that also carry a `"vertex"` key; the Rust `Row` keeps the vertex in a field (`row.vertex`) and
`Row::get("vertex")` is `None`. Python queries are immutable: every step returns a new `Query`.

The fixture graph (`docs/golden-queries.md` section 1) has 14 vertices (8 `Person`, 3 `Org`,
3 `Topic`), a structural `knows` chain with one shortcut, a structural `works_at`, an identified
`sent` with a parallel edge, and a 3-meeting hyper-relation `meeting(organizer, attendee)`:

```rust
fn build() -> nodus::Result<Fx> {
    let db = Database::open_in_memory();
    let mut txn = db.write();
    txn.declare_relation("knows")?; // structural: parallel edges collapse
    txn.declare_relation("works_at")?;
    txn.declare_identified_relation("sent")?; // identified: parallel edges are distinct
    txn.declare_hyper_relation("meeting", &["organizer", "attendee"])?;

    // (name, age, city, active); carol has no city at all.
    let people = [
        ("alice", 30, Some("Zurich"), true),
        ("bob", 41, Some("Zurich"), true),
        ("carol", 29, None, false),
        ("dave", 35, Some("Bern"), true),
        ("erin", 52, Some("Bern"), false),
        ("frank", 23, Some("Geneva"), true),
        ("grace", 44, Some("Zurich"), true),
        ("heidi", 38, Some("Geneva"), true),
    ];
    let mut p = Vec::new();
    for (name, age, city, active) in people {
        let v = txn.add_vertex()?;
        txn.set_label(v, "Person")?;
        txn.set_property(v, "name", Value::String(name.into()))?;
        txn.set_property(v, "age", Value::I64(age))?;
        if let Some(c) = city {
            txn.set_property(v, "city", Value::String(c.into()))?;
        }
        txn.set_property(v, "active", Value::Bool(active))?;
        p.push(v);
    }
    let mut org = Vec::new();
    for name in ["acme", "globex", "initech"] {
        let v = txn.add_vertex()?;
        txn.set_label(v, "Org")?;
        txn.set_property(v, "name", Value::String(name.into()))?;
        org.push(v);
    }
    for name in ["graphs", "algebra", "storage"] {
        let v = txn.add_vertex()?;
        txn.set_label(v, "Topic")?;
        txn.set_property(v, "name", Value::String(name.into()))?;
    }
    let [alice, bob, carol, dave, erin, frank, grace, heidi] = p[..] else { unreachable!() };
    let acme = org[0];

    for (s, t) in [(alice, bob), (alice, carol), (bob, carol), (carol, dave), (dave, erin), (erin, frank), (frank, grace), (grace, heidi)] {
        txn.add_edge("knows", s, t)?;
    }
    for (s, t) in [(alice, acme), (bob, acme), (carol, org[1]), (dave, org[1]), (erin, org[2]), (frank, acme), (grace, org[1]), (heidi, org[2])] {
        txn.add_edge("works_at", s, t)?;
    }
    // Two parallel `sent` edges alice -> bob, then two more.
    let sent_ab = vec![txn.add_identified_edge("sent", alice, bob)?, txn.add_identified_edge("sent", alice, bob)?];
    txn.add_identified_edge("sent", bob, carol)?;
    txn.add_identified_edge("sent", carol, alice)?;

    let m0 = txn.add_hyperedge("meeting", &[("organizer", &[alice]), ("attendee", &[bob, carol])])?;
    let m1 = txn.add_hyperedge("meeting", &[("organizer", &[bob]), ("attendee", &[carol, dave])])?;
    let m2 = txn.add_hyperedge("meeting", &[("organizer", &[alice]), ("attendee", &[dave, erin])])?;
    txn.commit()?;
    Ok(Fx { db, alice, bob, carol, dave, erin, frank, grace, heidi, acme, sent_ab, meetings: vec![m0, m1, m2] })
}
```

```python
def build():
    db = nodus.Database()
    ids = {}
    with db.write() as txn:  # commits on normal exit, aborts if the block raises
        txn.declare_relation("knows")
        txn.declare_relation("works_at")
        txn.declare_identified_relation("sent")
        txn.declare_hyper_relation("meeting", ["organizer", "attendee"])

        people = [
            ("alice", 30, "Zurich", True), ("bob", 41, "Zurich", True),
            ("carol", 29, None, False), ("dave", 35, "Bern", True),
            ("erin", 52, "Bern", False), ("frank", 23, "Geneva", True),
            ("grace", 44, "Zurich", True), ("heidi", 38, "Geneva", True),
        ]
        for name, age, city, active in people:
            v = txn.add_vertex()
            txn.set_label(v, "Person")
            txn.set_property(v, "name", name)
            txn.set_property(v, "age", age)
            if city is not None:  # carol has no city at all
                txn.set_property(v, "city", city)
            txn.set_property(v, "active", active)
            ids[name] = v
        for name in ["acme", "globex", "initech"]:
            v = txn.add_vertex()
            txn.set_label(v, "Org")
            txn.set_property(v, "name", name)
            ids[name] = v
        for name in ["graphs", "algebra", "storage"]:
            v = txn.add_vertex()
            txn.set_label(v, "Topic")
            txn.set_property(v, "name", name)
            ids[name] = v

        for s, t in [("alice", "bob"), ("alice", "carol"), ("bob", "carol"), ("carol", "dave"),
                     ("dave", "erin"), ("erin", "frank"), ("frank", "grace"), ("grace", "heidi")]:
            txn.add_edge("knows", ids[s], ids[t])
        for s, t in [("alice", "acme"), ("bob", "acme"), ("carol", "globex"), ("dave", "globex"),
                     ("erin", "initech"), ("frank", "acme"), ("grace", "globex"), ("heidi", "initech")]:
            txn.add_edge("works_at", ids[s], ids[t])

        sent_ab = [txn.add_identified_edge("sent", ids["alice"], ids["bob"]) for _ in range(2)]
        txn.add_identified_edge("sent", ids["bob"], ids["carol"])
        txn.add_identified_edge("sent", ids["carol"], ids["alice"])

        meetings = [
            txn.add_hyperedge("meeting", {"organizer": [ids[o]], "attendee": [ids[a] for a in att]})
            for o, att in [("alice", ["bob", "carol"]), ("bob", ["carol", "dave"]), ("alice", ["dave", "erin"])]
        ]
    return db, ids, sent_ab, meetings
```

### Label filters and property predicates (GQ-01 to GQ-06)

```rust
// GQ-01: label filter. Results are in slot (creation) order.
let people = s.with_label("Person")?.vertices();
assert_eq!(people, [alice, bob, carol, dave, erin, frank, grace, heidi]);

// GQ-02: counts; an unknown label is a typed error, not an empty set.
assert_eq!(s.with_label("Org")?.count(), 3);
assert!(matches!(s.with_label("Nonexistent"), Err(Error::UnknownName(n)) if n == "@label:Nonexistent"));

// GQ-03: equality predicate over a property column.
let zurich = s.with_label("Person")?.filter_mask("city", Predicate::Eq(Value::String("Zurich".into())))?;
assert_eq!(zurich.vertices(), [alice, bob, grace]);

// GQ-04: Ne does not match a null, so carol (no city) is excluded.
let not_zurich = s.with_label("Person")?.filter_mask("city", Predicate::Ne(Value::String("Zurich".into())))?;
assert_eq!(not_zurich.vertices(), [dave, erin, frank, heidi]);

// GQ-05, GQ-06: null tests.
assert_eq!(s.with_label("Person")?.filter_mask("city", Predicate::IsNull)?.vertices(), [carol]);
assert_eq!(s.with_label("Person")?.filter_mask("age", Predicate::IsNotNull)?.count(), 8);
assert_eq!(s.with_label("Org")?.filter_mask("age", Predicate::IsNotNull)?.count(), 0);
```

```python
# GQ-01: label filter. Results are in slot (creation) order.
people = s.with_label("Person").vertices()
assert people == [alice, bob, carol, dave, erin, frank, grace, heidi]

# GQ-02: counts. The Python builder is lazy: an unknown label raises at the terminal.
assert s.with_label("Org").count() == 3
try:
    s.with_label("Nonexistent").count()
except KeyError:
    pass

# GQ-03, GQ-04: Ne does not match a null, so carol (no city) is excluded.
assert s.with_label("Person").filter_mask("city", nodus.eq("Zurich")).vertices() == [alice, bob, grace]
assert s.with_label("Person").filter_mask("city", nodus.ne("Zurich")).vertices() == [dave, erin, frank, heidi]

# GQ-05, GQ-06: null tests.
assert s.with_label("Person").filter_mask("city", nodus.is_null()).vertices() == [carol]
assert s.with_label("Person").filter_mask("age", nodus.is_not_null()).count() == 8
assert s.with_label("Org").filter_mask("age", nodus.is_not_null()).vertices() == []
```

### Traversal (GQ-07 to GQ-13)

```rust
// GQ-07: one hop forward; the snapshot also answers directly.
let one_hop = s.from_vertices([alice])?.expand("knows", Direction::Forward)?;
assert_eq!(one_hop.vertices(), [bob, carol]);
assert_eq!(s.neighbours_out("knows", alice)?, [bob, carol]);
assert_eq!(s.degree_out("knows", alice)?, 2);

// GQ-08: walks of length 1..=2.  GQ-09: exactly 2.  GQ-10: unbounded (terminates).
let from_alice = || s.from_vertices([alice]);
assert_eq!(from_alice()?.reach(&["knows"], 1, MaxHops::Bounded(2), Direction::Forward)?.vertices(), [bob, carol, dave]);
assert_eq!(from_alice()?.reach(&["knows"], 2, MaxHops::Bounded(2), Direction::Forward)?.vertices(), [carol, dave]);
assert_eq!(
    from_alice()?.reach(&["knows"], 1, MaxHops::Unbounded, Direction::Forward)?.vertices(),
    [bob, carol, dave, erin, frank, grace, heidi]
);

// GQ-11: reverse direction.
assert_eq!(s.from_vertices([carol])?.expand("knows", Direction::Reverse)?.vertices(), [alice, bob]);
assert_eq!(s.degree_in("knows", carol)?, 2);

// GQ-12: the bound is on walk length: carol is 4 reverse hops from grace.
let back = |n| s.from_vertices([grace])?.reach(&["knows"], 1, MaxHops::Bounded(n), Direction::Reverse);
assert_eq!(back(3)?.vertices(), [dave, erin, frank]);
assert_eq!(back(4)?.vertices(), [carol, dave, erin, frank]);

// GQ-13: several relations in one step are a union.
let both = from_alice()?.reach(&["knows", "works_at"], 1, MaxHops::Bounded(1), Direction::Forward)?;
assert_eq!(both.vertices(), [bob, carol, acme]);
```

```python
# GQ-07: one hop forward ("out"); the snapshot also answers directly.
assert s.from_vertices([alice]).expand("knows", "out").vertices() == [bob, carol]
assert s.neighbours_out("knows", alice) == [bob, carol]
assert s.degree_out("knows", alice) == 2

# GQ-08: walks of length 1..=2.  GQ-09: exactly 2.  GQ-10: max_hops=None is unbounded.
from_alice = s.from_vertices([alice])
assert from_alice.reach(["knows"], 1, 2, "out").vertices() == [bob, carol, dave]
assert from_alice.reach(["knows"], 2, 2, "out").vertices() == [carol, dave]
assert from_alice.reach(["knows"], 1, None, "out").vertices() == [bob, carol, dave, erin, frank, grace, heidi]

# GQ-11: reverse direction is "in".
assert s.from_vertices([carol]).expand("knows", "in").vertices() == [alice, bob]
assert s.degree_in("knows", carol) == 2

# GQ-12: the bound is on walk length: carol is 4 reverse hops from grace.
assert s.from_vertices([grace]).reach(["knows"], 1, 3, "in").vertices() == [dave, erin, frank]
assert s.from_vertices([grace]).reach(["knows"], 1, 4, "in").vertices() == [carol, dave, erin, frank]

# GQ-13: several relations in one step are a union.
assert from_alice.reach(["knows", "works_at"], 1, 1, "out").vertices() == [bob, carol, acme]
```

### Set algebra (GQ-14, GQ-15)

```rust
// GQ-14: intersection.  GQ-15: union.
let near_alice = from_alice()?.reach(&["knows"], 1, MaxHops::Bounded(2), Direction::Forward)?;
let zurich = s.with_label("Person")?.filter_mask("city", Predicate::Eq(Value::String("Zurich".into())))?;
assert_eq!(near_alice.intersect(&zurich).vertices(), [bob]);

let geneva = s.with_label("Person")?.filter_mask("city", Predicate::Eq(Value::String("Geneva".into())))?;
let one_hop = from_alice()?.expand("knows", Direction::Forward)?;
assert_eq!(one_hop.union(&geneva).vertices(), [bob, carol, frank, heidi]);
```

```python
# GQ-14: intersection.  GQ-15: union.
near_alice = s.from_vertices([alice]).reach(["knows"], 1, 2, "out")
zurich = s.with_label("Person").filter_mask("city", nodus.eq("Zurich"))
assert near_alice.intersect(zurich).vertices() == [bob]

geneva = s.with_label("Person").filter_mask("city", nodus.eq("Geneva"))
one_hop = s.from_vertices([alice]).expand("knows", "out")
assert one_hop.union(geneva).vertices() == [bob, carol, frank, heidi]
```

### Hyper-relations, roles, co-membership and its guard (GQ-16 to GQ-19)

`comembership` has two forms. `Frontier` always runs. `Matrix { budget }` computes the product of
two incidence matrices and **refuses** if the estimated size, the sum over *every* hyperedge of
`|e|_a * |e|_b`, exceeds `budget`; the refusal reports the estimate so you can raise the budget or
fall back to `Frontier`. The default budget is 10^8 (`ComembershipForm::matrix_default()`).

```rust
// GQ-16: hyperedges where alice organises, then also hosts bob.
let organised = s.hyperedges_where("meeting", "organizer", alice)?;
assert_eq!(organised.edges(), [meetings[0], meetings[2]]);
let with_bob = s.hyperedges_where("meeting", "organizer", alice)?.and_role("attendee", bob)?;
assert_eq!(with_bob.edges(), [meetings[0]]);

// GQ-17: or_role is a union; members() collects a role across the result.
let q = s.hyperedges_where("meeting", "organizer", alice)?.or_role("attendee", dave)?;
assert_eq!(q.edges(), meetings);
assert_eq!(q.members("attendee")?, [bob, carol, dave, erin]);
assert_eq!(q.members("organizer")?, [alice, bob]);

// GQ-18: co-membership, frontier form: everyone who attended a meeting alice organised.
let co = from_alice()?.comembership("meeting", "organizer", "attendee", ComembershipForm::Frontier)?;
assert_eq!(co.vertices(), [bob, carol, dave, erin]);

// GQ-19: the guarded matrix form agrees, or refuses and says by how much.
let matrix = from_alice()?.comembership("meeting", "organizer", "attendee", ComembershipForm::matrix_default())?;
assert_eq!(matrix.vertices(), [bob, carol, dave, erin]);
match from_alice()?.comembership("meeting", "organizer", "attendee", ComembershipForm::Matrix { budget: 1 }) {
    Err(Error::CardinalityGuardExceeded { estimate, budget }) => assert_eq!((estimate, budget), (6, 1)),
    other => panic!("{other:?}"),
}
```

```python
# GQ-16: hyperedges where alice organises, then also hosts bob.
organised = s.hyperedges_where("meeting", "organizer", alice)
assert organised.edges() == [meetings[0], meetings[2]]
assert organised.and_role("attendee", bob).edges() == [meetings[0]]

# GQ-17: or_role is a union; members() collects a role across the result.
q = organised.or_role("attendee", dave)
assert q.edges() == meetings
assert q.members("attendee") == [bob, carol, dave, erin]

# GQ-18: co-membership, frontier form (the default).
co = s.from_vertices([alice]).comembership("meeting", "organizer", "attendee")
assert co.vertices() == [bob, carol, dave, erin]

# GQ-19: the guarded matrix form agrees, or refuses and says by how much.
matrix = s.from_vertices([alice]).comembership("meeting", "organizer", "attendee", "matrix")
assert matrix.vertices() == [bob, carol, dave, erin]
try:
    s.from_vertices([alice]).comembership("meeting", "organizer", "attendee", "matrix", budget=1).vertices()
except nodus.CardinalityGuardError as e:
    assert "estimate 6" in str(e) and "budget 1" in str(e)
else:
    raise AssertionError("expected CardinalityGuardError")
```

### Gather, projection, multi-edge (GQ-20, GQ-21)

```rust
// GQ-20: gather vertex properties into rows, then project and limit.
let rows = from_alice()?
    .reach(&["knows"], 1, MaxHops::Bounded(2), Direction::Forward)?
    .gather(&["name", "age"])?;
assert_eq!(rows.columns(), ["name", "age"]);
assert_eq!(rows.rows()[0].vertex, bob);
assert_eq!(rows.rows()[0].get("age"), Some(&Value::I64(41)));
let first_two_names = rows.project(&["name"])?.limit(2);
assert_eq!(first_two_names.rows().len(), 2);
assert_eq!(first_two_names.rows()[0].get("age"), None); // projected away

// GQ-21: an identified relation keeps parallel edges apart...
assert_eq!(s.edges_between("sent", alice, bob)?, sent_ab);
// ...while the adjacency view collapses them, and degree_out counts edges.
assert_eq!(s.neighbours_out("sent", alice)?, [bob]);
assert_eq!(s.degree_out("sent", alice)?, 2);
assert!(s.edges_between("sent", bob, alice)?.is_empty()); // direction matters
```

```python
# GQ-20: gather vertex properties into rows (dicts that also carry the row's "vertex").
rows = s.from_vertices([alice]).reach(["knows"], 1, 2, "out").gather(["name", "age"]).rows()
assert rows[0] == {"vertex": bob, "name": "bob", "age": 41}
names = s.from_vertices([alice]).reach(["knows"], 1, 2, "out").gather(["name", "age"]).project(["name"]).limit(2)
assert names.rows() == [{"vertex": bob, "name": "bob"}, {"vertex": carol, "name": "carol"}]

# GQ-21: an identified relation keeps parallel edges apart...
assert s.edges_between("sent", alice, bob) == sent_ab
# ...while the adjacency view collapses them, and degree_out counts edges.
assert s.neighbours_out("sent", alice) == [bob]
assert s.degree_out("sent", alice) == 2
assert s.edges_between("sent", bob, alice) == []  # direction matters
```

### Aggregation (GQ-22)

```rust
// GQ-22: aggregation.
let stats = s.degree_stats("knows")?;
assert_eq!((stats.out.max, stats.in_.max, stats.out.min), (2, 2, 0));
assert_eq!(stats.out_degree.iter().map(|&(_, d)| d).sum::<u64>(), 8);
assert_eq!(s.triangle_count("knows")?, 1);
assert_eq!(s.triangle_count("works_at")?, 0);
let active = s.with_label("Person")?.filter_mask("active", Predicate::Eq(Value::Bool(true)))?;
assert_eq!(active.count(), 6);
```

```python
# GQ-22: aggregation. Kernel results are dicts of NumPy arrays.
stats = s.degree_stats("knows")
assert (stats["out"]["max"], stats["in"]["max"], stats["out"]["min"]) == (2, 2, 0)
assert int(stats["out_degree"].sum()) == 8
assert s.triangle_count("knows") == 1
assert s.triangle_count("works_at") == 0
assert s.with_label("Person").filter_mask("active", nodus.eq(True)).count() == 6
```

### Relational steps next to GraphBLAS steps (GQ-23, GQ-24)

GQ-23 uses the two bridges: `gather` takes a set to rows, `collect` takes rows back to a set, and
the plan shows where the row-valued half begins and ends. GQ-24 uses a relational predicate to
choose the seed of a GraphBLAS kernel, run through a `LiveView` that serves several kernels.

```rust
// GQ-23: a relational step between two algebraic ones. `gather` is the Bind bridge
// (set -> rows), `collect` the Collect bridge (rows -> set).
let q = s
    .with_label("Person")?
    .filter_mask("city", Predicate::Eq(Value::String("Zurich".into())))?
    .gather(&["name"])?
    .collect()
    .expand("knows", Direction::Forward)?;
assert_eq!(q.vertices(), [bob, carol, heidi]);
let kinds: Vec<StepKind> = Plan::build(q.plan()).steps().iter().map(|st| st.kind).collect();
assert_eq!(
    kinds,
    [
        StepKind::Executor(Executor::Algebraic), // label scan
        StepKind::Executor(Executor::Algebraic), // filter
        StepKind::Bridge(BridgeKind::Bind),      // gather
        StepKind::Bridge(BridgeKind::Collect),   // collect
        StepKind::Executor(Executor::Algebraic), // expand
    ]
);
println!("{}", explain(q.plan())); // the same plan, rendered by executor phase
```

```python
# GQ-23: a relational step between two algebraic ones. gather() binds (set -> rows),
# collect() collects (rows -> set). plan() returns the engine's plan, one string per step.
q = (
    s.with_label("Person")
    .filter_mask("city", nodus.eq("Zurich"))
    .gather(["name"])
    .collect()
    .expand("knows", "out")
)
assert q.vertices() == [bob, carol, heidi]
assert [p.split(" ")[0] for p in q.plan()] == ["LabelScan", "FilterMask", "Gather", "Collect", "Expand"]
print(q.explain())  # the same plan, rendered by executor phase
```

```rust
// GQ-24: a relational predicate picks the seed of a real GraphBLAS kernel.
let seed = s.with_label("Person")?.filter_mask("age", Predicate::Eq(Value::I64(30)))?.vertices();
assert_eq!(seed, [alice]);
let view = s.live_view("knows")?; // built once...
let bfs = view.bfs(seed[0])?; // ...used for BFS...
assert_eq!((bfs.level(alice), bfs.level(carol), bfs.level(heidi)), (Some(0), Some(1), Some(6)));
assert_eq!(bfs.level(acme), None); // not reachable over `knows`
let pr = view.pagerank(PageRankOptions::default())?; // ...and for PageRank
let rank = |v| pr.ranks.iter().find(|(x, _)| *x == v).map(|&(_, r)| r).unwrap();
assert!(rank(heidi) > rank(alice));
```

```python
# GQ-24: a relational predicate picks the seed of a real GraphBLAS kernel.
seed = s.with_label("Person").filter_mask("age", nodus.eq(30)).vertices()
assert seed == [alice]
view = s.live_view("knows")  # built once...
bfs = view.bfs(seed[0])  # ...used for BFS...
levels = dict(zip(bfs["vertices"].tolist(), bfs["level"].tolist()))
assert (levels[alice], levels[carol], levels[heidi]) == (0, 1, 6)
assert acme not in levels  # not reachable over `knows`
pr = view.pagerank()  # ...and for PageRank
rank = dict(zip(pr["vertices"].tolist(), pr["rank"].tolist()))
assert rank[heidi] > rank[alice]
```

### Joins

`RowQuery::join(&right, left_key, right_key, JoinKind) -> JoinedRows` joins two **row-valued**
queries (each ended in `gather`) on a gathered column of each. `JoinKind` is `Inner`, `Left`, `Right`
or `Full`; the unmatched side of an outer row is `None` (`JoinedRow { left: Option<Row>, right:
Option<Row> }`), and a null key never matches. The hash table is built from the smaller input. The
owned form is `JoinSpec` + `Snapshot::execute_join`. In Python, `Query.join(right, left_key,
right_key, kind="inner")` returns a `Join` with `rows()` (`[{"left": row|None, "right": row|None}]`),
`count()`, `left_columns()` and `right_columns()`; an unknown `kind`, an operand that never
gathered, or a key that was not gathered raises `ValueError`. A join yields pairs, not a query, so
it is terminal: it cannot be followed by `project` or `limit`, and `PlanOp::Join` records the
join kind and the right operand's nested plan.

```rust
// Both operands must be row-valued (gathered); a join key must be a gathered column.
let everyone = s.with_label("Person")?.gather(&["name", "city"])?;
let zurich = s
    .with_label("Person")?
    .filter_mask("city", Predicate::Eq(Value::String("Zurich".into())))?
    .gather(&["name", "city"])?;
let inner = everyone.join(&zurich, "city", "city", JoinKind::Inner)?;
assert_eq!(inner.count(), 9); // 3 Zurich people x 3 Zurich people
// A left join keeps unmatched left rows, padded on the right with `None`; a null key never matches.
let left = everyone.join(&zurich, "city", "city", JoinKind::Left)?;
assert_eq!(left.count(), 9 + 5); // + dave, erin, frank, heidi, and carol (no city)
assert!(left.rows().iter().any(|r| r.left.is_some() && r.right.is_none()));
assert_eq!(left.right_columns(), &["name".to_string(), "city".to_string()]);
// A key that was not gathered is an error, not an empty result.
assert!(matches!(everyone.join(&zurich, "nope", "city", JoinKind::Inner), Err(Error::UngatheredColumn(_))));
```

```python
everyone = s.with_label("Person").gather(["name", "city"])
zurich = s.with_label("Person").filter_mask("city", nodus.eq("Zurich")).gather(["name", "city"])
inner = everyone.join(zurich, "city", "city")  # kind="inner" is the default
assert inner.count() == 9  # 3 Zurich people x 3 Zurich people
left = everyone.join(zurich, "city", "city", kind="left")  # inner / left / right / full
assert left.count() == 9 + 5  # + dave, erin, frank, heidi, and carol (null key)
padded = [r for r in left.rows() if r["right"] is None]  # None marks the padded side
assert len(padded) == 5 and all(r["left"] is not None for r in padded)
assert left.right_columns() == ["name", "city"]
try:
    everyone.join(zurich, "nope", "city").rows()  # a key that was not gathered
except ValueError:
    pass
else:
    raise AssertionError("expected ValueError")
```

### The owned form (for bindings and stored queries)

`QuerySpec` + `QueryStep` is the owned form of the same chain; `Snapshot::execute(&spec)` replays it
through the typed builder, so the plan it returns is the engine's own. This is what the Python
`Query` builds up.

```rust
// The owned form of the builder: a value you can build, store and send, run later.
let spec = QuerySpec::from_vertices(vec![alice]).push(QueryStep::Reach {
    relations: vec!["knows".into()],
    min: 1,
    max: MaxHops::Bounded(2),
    dir: Direction::Forward,
});
let result = db.snapshot().execute(&spec)?;
assert_eq!(result.vertices, [bob, carol, dave]);
assert_eq!(result.count(), 3);
assert_eq!(result.plan.len(), 2); // the engine's own plan IR
```

### Durability of the answers

The golden answers are a property of the database, not of the process that built it: GQ-01, 08, 18,
21 and 22 are re-checked after `save` then `load` in both test suites, including that the two
parallel `sent` edges come back with identical `EdgeId`s.

## 7. Analytics

`Snapshot::live_view(relation)` (hyper-relations: `hyper_live_view(hyper, &roles)`) induces a
matrix over the vertices live in that snapshot. Building it is the expensive part, so build once and
run several kernels; the one-shot forms on `Snapshot` (`snap.pagerank("knows", opts)`,
`snap.bfs(..)`, ...) build a view, run one kernel and drop it.

| Kernel | Needs | Rust result | Python result (dict of NumPy arrays) |
|---|---|---|---|
| `bfs(source)` | square view | `Bfs { level(v), reached(), parent }` | `vertices`, `level`, `parent_of`, `parent` |
| `connected_components()` | square | `Vec<(VertexId, VertexId)>` | `vertices`, `component` |
| `pagerank(opts)` | square | `PageRank { ranks, iterations, last_delta }` | `vertices`, `rank`, `iterations`, `last_delta` |
| `triangle_count()` | square | `u64` | `int` |
| `degree_stats()` | square | `DegreeStats { out_degree, in_degree, out, in_ }` | `vertices`, `out_degree`, `in_degree`, `out`, `in` |
| `hyperdegree()` | hyper view | `HyperDegrees` | `vertices`, `vertex_degree`, `hyperedges`, `edge_size`, `vertex`, `edge` |
| `s_components(s, side, budget)` | hyper | `SComponents` | `side`, `ids`, `component`, `component_count` |
| `hyper_clustering(budget)` | hyper | `HyperClustering` | `vertices`, `coefficient`, `mean_over_eligible` |

```rust
// One view, several kernels: building the view is the expensive part.
let view = s.live_view("knows")?;
assert!(view.is_square());
let components = view.connected_components()?; // (vertex, representative), slot order
assert_eq!(components.iter().filter(|(v, r)| v == r).count(), 7); // 7 components over 14 vertices:
// the 8-person chain is one, and each of the 6 vertices that appear in no `knows` edge is its own
let tri = view.triangle_count()?;
assert_eq!(tri, 1);
let pr = view.pagerank(PageRankOptions { damping: 0.85, tolerance: 1e-9, max_iterations: 100 })?;
assert!((pr.ranks.iter().map(|&(_, r)| r).sum::<f64>() - 1.0).abs() < 1e-6);
let _ = view.bfs(alice)?;

// Hypergraph kernels take a view over a hyper-relation and the roles to union.
let hv = s.hyper_live_view("meeting", &["organizer", "attendee"])?;
let hd = hv.hyperdegree()?;
assert_eq!(hd.edge_size.len(), 3); // three meetings
let sc = hv.s_components(1, Side::Hyperedges, nodus::analytics::DEFAULT_BUDGET)?;
assert_eq!(sc.component_count(), 1); // all three meetings share a member

// A vertex-graph kernel on a hyper view (or the reverse) is an error, not a wrong answer.
assert!(matches!(hv.triangle_count(), Err(Error::ViewNotSquare)));
```

```python
view = s.live_view("knows")  # one view, several kernels
assert view.is_square and view.nnz == 8
cc = view.connected_components()
assert len(set(cc["component"].tolist())) == 7  # the 8-person chain plus 6 isolated vertices
assert view.triangle_count() == 1
pr = view.pagerank(damping=0.85, tolerance=1e-9, max_iterations=100)
assert abs(float(pr["rank"].sum()) - 1.0) < 1e-6

hv = s.hyper_live_view("meeting", ["organizer", "attendee"])
assert len(hv.hyperdegree()["hyperedges"]) == 3
sc = hv.s_components(s=1, side="hyperedges")
assert sc["component_count"] == 1
try:
    hv.triangle_count()  # a vertex-graph kernel on a hyper view
except nodus.ViewError:
    pass
else:
    raise AssertionError("expected ViewError")
```

- Kernels run on a **live-induced copy**: results reflect the snapshot the view was built from.
  Vertices that appear in no edge are still rows of the view (isolated components, level-less in BFS).
- `connected_components` treats the view as undirected; the component label is the smallest-slot
  vertex in it. `bfs` follows edge direction.
- `PageRankOptions::default()` is damping 0.85, tolerance 1e-9, 100 iterations. **The Python default
  tolerance is 1e-6** (`pagerank(damping=0.85, tolerance=1e-6, max_iterations=100)`).
- Hypergraph kernels take a budget (default `nodus::analytics::DEFAULT_BUDGET`, Python
  `nodus.DEFAULT_BUDGET`) and refuse with the cardinality-guard error when the estimate is over it.
- Python arrays are **copies** of the kernel output, not engine memory. A Python `LiveView` is
  `unsendable`: use it on the thread that created it.
- SSSP is available (below). LAGraph is not vendored (`docs/design/04-query-and-operators.md`
  section 8): BFS, components, PageRank, triangles and degree statistics are native kernels.

### Weighted shortest paths (SSSP)

`Snapshot::sssp(relation, column, WeightSide, source) -> Result<SsspResult>` (Python
`snap.sssp(relation, column, source, side="target")`, returning `vertices`, `distance` and `rounds`
arrays) runs single-source shortest paths where **edge weights come from a numeric vertex
property**, because property columns are indexed by vertex slot and edges carry none:
`WeightSide::Target` weighs `u -> v` by the value at `v`, `Source` by the value at `u`. `I64` and
`F64` columns work and negative weights are allowed. An edge whose weight endpoint has no value is
dropped (`EdgeWeights::dropped_edges()`). Unreachable vertices are absent. Errors:
`Error::InvalidWeight` (non-numeric column, NaN, infinity; Python `ValueError`) and
`Error::NegativeCycle` (a negative cycle reachable from the source; Python `NegativeCycleError`).
The kernel is Bellman-Ford over the min-plus semiring; distances are exact for integer-valued
weights. For several runs on one relation build the weights once:
`snap.edge_weights(&view, column, side)?` then `view.sssp(&weights, source)`. SSSP performance was
not measured.

```rust
// Weighted single-source shortest paths over `knows`. Weights come from a numeric vertex
// property: with `WeightSide::Target`, the edge u -> v weighs the `age` stored at v.
let r = s.sssp("knows", "age", WeightSide::Target, alice)?;
assert_eq!(r.distance_to(alice), Some(0.0));
assert_eq!(r.distance_to(bob), Some(41.0)); // alice -> bob
assert_eq!(r.distance_to(carol), Some(29.0)); // alice -> carol beats alice -> bob -> carol (70)
assert_eq!(r.distance_to(dave), Some(64.0)); // 29 + 35
assert!(r.distance_to(heidi).is_some());
// Unreachable vertices are absent; a non-numeric column and a reachable negative cycle are errors.
assert_eq!(r.distance_to(acme), None); // an Org: not reachable over `knows`
assert!(matches!(s.sssp("knows", "city", WeightSide::Target, alice), Err(Error::InvalidWeight(_))));
```

```python
# Weighted shortest paths over "knows"; with side="target" the edge u -> v weighs the `age` at v.
r = s.sssp("knows", "age", alice, side="target")
dist = dict(zip(r["vertices"].tolist(), r["distance"].tolist()))
assert dist[alice] == 0.0 and dist[bob] == 41.0
assert dist[carol] == 29.0 and dist[dave] == 64.0  # alice -> carol beats alice -> bob -> carol
try:
    s.sssp("knows", "city", alice)  # a string column cannot be a weight
except ValueError:
    pass
else:
    raise AssertionError("expected ValueError")
```

### Sparse column scans (`Column::iter_present`)

Property columns are chunked by slot. `Column::iter_entries()` visits every slot of every chunk;
`Column::iter_present()` (in `nodus-core`; `nodus::Column` is not re-exported, use `nodus_core::Column`)
yields the same `(index, value)` sequence but skips unallocated chunks and scans each validity bitmap
one 64-bit word at a time. Measured (release): a column with 400 chunks holding one entry each, 17.4 ms
with `iter_entries` against 0.148 ms with `iter_present`, about 117x. On dense columns the cost is
dominated by building each value and no difference is expected (not benchmarked). SSSP's weight
extraction uses it; checkpoint, the invariant checker and the oracle still use `iter_entries`.

```rust
// `Column::iter_present` yields the same (index, value) pairs as `iter_entries`, but skips
// unallocated chunks and scans validity bitmaps a word at a time: use it for sparse columns.
let mut col = nodus_core::Column::new();
col.set_at_index(3, Value::I64(7));
col.set_at_index(1_000_000, Value::I64(9));
let present: Vec<_> = col.iter_present().collect();
assert_eq!(present, [(3, Value::I64(7)), (1_000_000, Value::I64(9))]);
assert_eq!(present, col.iter_entries().collect::<Vec<_>>());
```

## 8. CSR export

`Snapshot::csr(relation)` and `incidence_csr(hyper, role)` give the matrix as CSR (`indptr`,
`indices`, both `u64`; for identified relations also `values`, the representative `EdgeId`). Rows and
columns are **slots**, not ids. The view is **zero-copy** (it aliases the engine's own immutable
arrays, kept alive by the snapshot it holds) when the relation has one tombstone-free level, which
is always true under `CompactionPolicy::EveryCommit`; with several levels it merges once into a
copy. `is_zero_copy()` (Python `zero_copy`) says which.

```rust
let csr = s.csr("knows")?;
assert_eq!(csr.nnz(), 8);
assert_eq!(csr.indptr().len() as u64, csr.shape().0 + 1);
assert!(csr.is_zero_copy()); // always true under CompactionPolicy::EveryCommit
```

```python
m = s.csr("knows")
assert m.nnz == 8 and m.zero_copy
assert m.indptr.dtype.name == "uint64" and not m.indptr.flags.writeable
sp = m.to_scipy()  # needs SciPy; SciPy may recast the index arrays to int32
assert sp.shape == m.shape and sp.nnz == 8
```

In Python `indptr`/`indices` are read-only NumPy `uint64` arrays whose base object is the
`CsrMatrix`. `to_scipy()` builds a `scipy.sparse.csr_matrix`; SciPy decides whether it keeps the
buffers or casts the indices to `int32`.

## 9. Import and export

Three interchange formats, specified in [`format.md`](format.md). In Rust the readers take a
`&Database` and write through one transaction; the writers take a `&Snapshot`. Each has a `_str` /
`_string` variant that works on text instead of a path.

Every reader validates in three stages (`schema`, `ids`, `commit`) and runs each to completion
before the next, so **a rejected file leaves the database untouched**. Failures are
`Error::Format` (MatrixMarket, CSV; Python `FormatError`) or `Error::Hif` (Python `HifError`), carrying
the stage, the file when several are read, and the 1-based line number. Malformed input does not panic.

### MatrixMarket

Coordinate files, `pattern` or `integer` field, `general` or `symmetric`, square only. The relation
is declared **structural**; `nrows` vertices are minted and index `i` (1-based) is
`vertices[i - 1]`. `integer` values are validated but **not stored** (reported in
`values_ignored`). Export writes the live vertices in slot order, densely re-indexed.

```rust
let mm = "%%MatrixMarket matrix coordinate pattern general\n3 3 2\n1 2\n2 3\n";
let db = Database::open_in_memory();
let imp = nodus::import_matrix_market_str(&db, mm, "links")?;
assert_eq!((imp.vertices.len(), imp.edges), (3, 2)); // index i (1-based) is imp.vertices[i - 1]
let snap = db.snapshot();
assert_eq!(snap.neighbours_out("links", imp.vertices[0])?, [imp.vertices[1]]);
let out = nodus::export_matrix_market_string(&snap, "links", MatrixMarketOptions { field: Field::Pattern, symmetric: false })?;
assert!(out.starts_with("%%MatrixMarket matrix coordinate pattern general"));

// A rejected file leaves the database untouched and names the stage and the line.
let bad = "%%MatrixMarket matrix coordinate pattern general\n3 3 1\n9 1\n";
match nodus::import_matrix_market_str(&Database::open_in_memory(), bad, "links") {
    Err(Error::Format { format, stage, line, .. }) => {
        assert_eq!((format, stage), ("matrix-market", "ids"));
        assert!(line.is_some());
    }
    other => panic!("{other:?}"),
}
```

```python
with open(p("g.mtx"), "w") as f:
    f.write("%%MatrixMarket matrix coordinate pattern general\n3 3 2\n1 2\n2 3\n")
db = nodus.Database()
r = nodus.import_matrix_market(db, p("g.mtx"), "links")
assert r["edges"] == 2 and len(r["vertices"]) == 3  # index i (1-based) is r["vertices"][i - 1]
nodus.export_matrix_market(db.snapshot(), p("out.mtx"), "links")  # field="pattern", symmetric=False

with open(p("bad.mtx"), "w") as f:
    f.write("%%MatrixMarket matrix coordinate pattern general\n3 3 1\n9 1\n")
try:
    nodus.import_matrix_market(nodus.Database(), p("bad.mtx"), "links")
except nodus.FormatError as e:
    assert "ids" in str(e)  # the stage that rejected it
```

### CSV

A vertices file (id column, property columns, optional `:label` column of space-separated labels)
and an edges file (`src`, `dst`). Column types are declared (`CsvOptions::types`; Python
`types={"age": "int"}` with `int`/`float`/`bool`/`str`) or inferred in the order int, float, bool,
string; an empty field is an unset property. Edge properties are not imported (there is nowhere to
store them).

```rust
let vertices = "id,name,age,:label\nu1,alice,30,Person\nu2,bob,41,Person\n";
let edges = "src,dst\nu1,u2\n";
let mut opts = CsvOptions::default();
opts.types.insert("age".into(), CsvType::Int); // declared; undeclared columns are inferred
let db = Database::open_in_memory();
let imp = nodus::import_csv_str(&db, vertices, edges, "knows", &opts)?;
assert_eq!(imp.edges, 1);
let alice = imp.vertices["u1"]; // external id -> VertexId
let snap = db.snapshot();
assert_eq!(snap.get_property(alice, "age")?, Some(Value::I64(30)));
assert!(snap.has_label(alice, "Person")?);
let (v_csv, e_csv) = nodus::export_csv_strings(&snap, "knows", &opts)?;
assert!(v_csv.starts_with("id,") && e_csv.starts_with("src,dst"));
```

```python
with open(p("v.csv"), "w") as f:
    f.write("id,name,age,:label\nu1,alice,30,Person\nu2,bob,41,Person\n")
with open(p("e.csv"), "w") as f:
    f.write("src,dst\nu1,u2\n")
db = nodus.Database()
r = nodus.import_csv(db, p("v.csv"), p("e.csv"), "knows", types={"age": "int"})
alice = r["vertices"]["u1"]  # external id -> vertex id
s = db.snapshot()
assert s.get_property(alice, "age") == 30 and s.has_label(alice, "Person")
assert nodus.export_csv(s, p("v2.csv"), p("e2.csv"), "knows") == (2, 1)
```

### HIF (hypergraph interchange, JSON)

Nodes become vertices carrying their original id in the `hif:id` column; each incidence's
`direction` becomes the role (default `"member"`); edge `attrs` are counted and skipped (no
per-hyperedge property store). `import -> export -> import` is structurally a fixed point.

```rust
let hif = r#"{
  "network-type": "undirected",
  "nodes": [{"node": "a"}, {"node": "b"}, {"node": "c"}],
  "edges": [{"edge": "e1"}],
  "incidences": [{"edge": "e1", "node": "a"}, {"edge": "e1", "node": "b"}, {"edge": "e1", "node": "c"}]
}"#;
let db = Database::open_in_memory();
let imp = nodus::import_hif_str(&db, hif, "collab")?;
assert_eq!(imp.roles, ["member"]); // no `direction` in the file -> the default role
let e1 = imp.hyperedges["e1"];
let snap = db.snapshot();
assert_eq!(snap.members("collab", e1, "member")?.len(), 3);
let doc = nodus::export_hif_string(&snap, "collab")?;
assert!(doc.contains("incidences"));
```

```python
with open(p("g.hif.json"), "w") as f:
    f.write('{"network-type": "undirected", "nodes": [{"node": "a"}, {"node": "b"}],'
            ' "edges": [{"edge": "e1"}],'
            ' "incidences": [{"edge": "e1", "node": "a"}, {"edge": "e1", "node": "b"}]}')
db = nodus.Database()
r = nodus.import_hif(db, p("g.hif.json"), "collab")
assert r["roles"] == ["member"] and r["incidences"] == 2
assert nodus.export_hif(db.snapshot(), p("out.hif.json"), "collab") == 2
```

Parquet was evaluated and deferred (a transitive dependency is CC0-1.0, outside `deny.toml`'s
allow-list; `docs/V0-SCAFFOLD-STATUS.md` section 34).

## 10. Snapshots and transactions

A `Snapshot` is a handle on an immutable published state. Taking one is an `Arc` clone; it never
changes however many commits follow, so it is also your read-consistency tool: run several queries
on one snapshot and they see one state.

```rust
let db = Database::open_in_memory();
db.commit(|t| {
    t.declare_relation("r")?;
    t.add_vertex()?;
    Ok(())
})?;
let before = db.snapshot(); // O(1): an Arc clone
assert_eq!(before.vertex_count(), 1);

db.commit(|t| {
    t.add_vertex()?;
    Ok(())
})?;
assert_eq!(before.vertex_count(), 1); // a snapshot never changes
assert_eq!(db.snapshot().vertex_count(), 2);
assert!(db.snapshot().epoch() > before.epoch());
```

```python
db = nodus.Database()
with db.write() as txn:
    txn.declare_relation("r")
    txn.add_vertex()
before = db.snapshot()  # O(1), immutable
with db.write() as txn:
    txn.add_vertex()
assert before.vertex_count() == 1 and db.snapshot().vertex_count() == 2
assert db.snapshot().epoch > before.epoch
```

**One writer at a time (D-14).** Rust `write()` **blocks** until the open transaction commits or is
dropped, so opening a second transaction on the thread that holds the first **deadlocks**; use
`try_write()` (fails with `Error::WriterBusy`) when in doubt. The Python binding always uses the
non-blocking form and raises `nodus.WriterBusyError`. `db.commit(|txn| ..)` runs a closure in a
transaction, committing on `Ok` and aborting on `Err`. In Python `with db.write() as txn:` commits on
normal exit and aborts on exception.

```rust
// One writer at a time. write() blocks until the previous transaction is done;
// try_write() fails instead of waiting.
let mut t1 = db.write();
assert!(matches!(db.try_write(), Err(Error::WriterBusy)));
t1.add_vertex()?;
t1.abort(); // or drop it: nothing was published
assert_eq!(db.snapshot().vertex_count(), 2);

// A closure that returns Err aborts; Ok commits.
let failed = db.commit(|t| {
    let (a, b) = (t.add_vertex()?, t.add_vertex()?);
    t.add_edge("no-such-relation", a, b)?;
    Ok(())
});
assert!(matches!(failed, Err(Error::UnknownName(_))));
assert_eq!(db.snapshot().vertex_count(), 2);

// Reads inside a transaction see its own uncommitted writes.
let mut t = db.write();
let v = t.add_vertex()?;
assert!(t.contains_vertex(v));
assert!(!db.snapshot().contains_vertex(v));
let stats = t.commit()?; // CommitStats: where the commit's time went
assert!(db.snapshot().contains_vertex(v));
let _ = stats.compactions;
```

```python
# Python never blocks on a second writer: write() raises WriterBusyError instead.
txn = db.write()
try:
    db.write()
except nodus.WriterBusyError:
    pass
else:
    raise AssertionError("expected WriterBusyError")
txn.add_vertex()
txn.abort()  # or leave a `with` block by raising: nothing is published
assert db.snapshot().vertex_count() == 2

try:
    with db.write() as txn:
        txn.add_vertex()
        raise RuntimeError("changed my mind")
except RuntimeError:
    pass
assert db.snapshot().vertex_count() == 2

db.set_policy("size_tiered", fanout=4, min_levels=2)
assert db.policy == ("size_tiered", 4, 2)
db.set_policy("every_commit")
assert db.policy == "every_commit"
```

There are no isolation levels to choose and no multi-statement read-modify-write across
transactions: a transaction starts from the snapshot current when it began, and because only one is
open at a time it can never conflict.

`commit()` returns `CommitStats` (timings and merge counts; informational). **Compaction policy:**
each relation is a list of immutable levels; `EveryCommit` (default) merges to one level per commit,
which keeps reads and CSR export zero-copy and makes a commit cost O(size of the touched
relation); `SizeTiered { fanout, min_levels }` merges lazily (amortised O(changes) per commit) at the
price of more levels to read. Set it with `with_policy`/`set_policy`.

## 11. Threads, processes, fork, and OpenMP

**Threads (Rust).** `Database` and `Snapshot` are `Clone + Send + Sync`: clone them into threads.
The model is single writer, many readers. The database-wide read/write guard that earlier versions
kept around GraphBLAS operations has been **removed** (decision-log D-14/D-17, `V0-SCAFFOLD-STATUS.md`
section 44): readers do not exclude each other or the committer. This guide still makes **no scaling
claim**; no concurrent-read throughput was measured here.

```rust
// Database and Snapshot are cheap to clone and are Send + Sync. Many reader threads, one writer.
fn assert_send_sync<T: Send + Sync>() {}
assert_send_sync::<Database>();
assert_send_sync::<nodus::Snapshot>();
let snap = db.snapshot();
let readers: Vec<_> = (0..4)
    .map(|_| {
        let snap = snap.clone();
        std::thread::spawn(move || snap.neighbours_out("knows", alice).unwrap())
    })
    .collect();
let writer = {
    let db = db.clone();
    std::thread::spawn(move || {
        db.commit(|t| {
            t.add_vertex()?;
            Ok(())
        })
    })
};
for r in readers {
    assert_eq!(r.join().unwrap(), [bob, carol]); // the snapshot did not move
}
writer.join().unwrap()?;
```

**Threads (Python).** `Database` and `Snapshot` can be used from Python threads; a `LiveView` is
`unsendable`. The binding does not release the GIL around engine calls (the source contains no
`allow_threads`/`detach`), so Python threads do not run queries in parallel.

```python
snap = db.snapshot()
out = []
ts = [threading.Thread(target=lambda: out.append(snap.neighbours_out("knows", alice))) for _ in range(4)]
for t in ts:
    t.start()
for t in ts:
    t.join()
assert out == [[bob, carol]] * 4
```

**Processes and fork (S-01, decided 2026-09-23).** SuiteSparse:GraphBLAS does not support being
used after `fork()` (its own at-fork child handler makes every allocation fail). The Python binding
therefore **supports `spawn` and refuses `fork`**: once a `Database` has been opened in a process, any
engine call from a different pid raises `nodus.ForkUnsafeError`. Open the database in each worker,
as below. Importing `nodus` and then forking is fine as long as no `Database` was opened first
(the `preload_app` server shape). On macOS `spawn` is already the default start method; on Linux it
is not, so set it explicitly. `NODUS_ALLOW_FORK=1` disables the check and is unsupported. Honest
status: no fork failure was reproduced on macOS (8 of 8 hostile rounds survived without the guard);
the refusal rests on the library's documented contract, and Linux was not tested. **The Rust API has
the same guard, with the limits below.**

```python
ctx = multiprocessing.get_context("spawn")  # supported; "fork" with an open Database is refused
with ctx.Pool(2) as pool:
    assert pool.map(_worker, [ckpt, ckpt]) == [14, 14]
```

**Fork guard (Rust).** A `Database` refuses to be used in a process other than the one that opened
it (`std::process::id()` is recorded at open). `save`, `try_write`, `commit`, `try_snapshot` and
`check_fork` return `Error::ForkUnsafe { owner, current }`; `write` and `snapshot`, which have no
`Result`, panic with the same message. Opening a database in the child after `fork()` is fine.
`NODUS_ALLOW_FORK=1` (also `on`, `true`, `yes`) disables the check (unsupported). Prefer spawning
workers and opening the database in each. **Limits:** a `Snapshot` or `WriteTxn` obtained before the
fork is not itself guarded, so a pre-fork snapshot used in the child is not caught; unit tests inject
the pid source for the pure check, and `tests/fork_process.rs` runs real `fork(2)` children
(Database and inherited `WriteTxn` refusal, Unix only); the environment opt-out is covered at
`Database` level by an isolated test.

```rust
// A Database records the pid that opened it. In that process the check is a no-op:
db.check_fork()?;
let snap = db.try_snapshot()?; // the non-panicking form of `snapshot()`
let txn = db.try_write()?; // likewise for `write()`
txn.abort();
// In a forked child the same calls return this error (`write`/`snapshot` panic with its message):
match db.check_fork() {
    Err(Error::ForkUnsafe { owner, current }) => panic!("opened in pid {owner}, used in pid {current}"),
    other => other?,
}
```

**OpenMP and PyTorch (D-03, `V0-SCAFFOLD-STATUS.md` section 33).** A wheel built with
`GRAPHBLAS_OPENMP=on` bundles its own `libomp`; PyTorch bundles another. With both in one process
the OpenMP-on macOS wheel aborts (`OMP: Error #15`) as soon as a `Database` is opened, in either
import order, and `KMP_DUPLICATE_LIB_OK=TRUE` does not help. A `GRAPHBLAS_OPENMP=off` wheel is
clean. **If the process also loads PyTorch (or any other libomp consumer), use an OpenMP-off
build** (`GRAPHBLAS_OPENMP=off scripts/build-wheel.sh`). Linux, JAX and scikit-learn were not
tested; the owner's decision on which wheel to ship is still open.

## 12. Error handling

Rust has one error type, `nodus::Error`, which implements `std::error::Error` and `Display`. Engine
failures surface as the opaque `Error::Internal(String)`; usage mistakes have their own variants.
The Python binding maps each variant to an exception (all subclass `nodus.NodusError` unless noted).

| Rust `Error` | Python | Meaning |
|---|---|---|
| `StaleId(StaleId)` | `StaleIdError` | an id whose entity was removed (or never existed) |
| `UnknownName(String)` | `KeyError` | undeclared relation, hyper-relation, column or label |
| `UnknownRole { hyper, role }` | `KeyError` | role not declared on that hyper-relation |
| `NameAlreadyExists`, `InvalidRoles`, `UngatheredColumn`, `WrongRelationKind` | `ValueError` | declaration or step misuse |
| `CardinalityGuardExceeded { estimate, budget }` | `CardinalityGuardError` | matrix co-membership / hypergraph kernel refused |
| `WriterBusy` | `WriterBusyError` | another write transaction is open (`try_write`; Python `write()`) |
| `TransactionFinished` | `RuntimeError` | transaction already committed or aborted |
| `Io(io::Error)` | `OSError` | filesystem failure in save/load/import/export |
| `Checkpoint(String)` | `NodusError` | unreadable or inconsistent checkpoint |
| `Format { format, stage, file, line, message }` | `FormatError` | MatrixMarket/CSV rejected |
| `Hif { stage, message }` | `HifError` | HIF rejected |
| `NotInView { slot }`, `ViewNotSquare` | `ViewError` | kernel given the wrong kind of view, or an id not in it |
| `Internal(String)`, `Recovery(String)` | `NodusError` | engine fault, or a durable open/checkpoint that cannot proceed |
| `NeedsReopen(String)` | `NeedsReopenError` | durable database failed after a commit became durable; reads work, writes refused |
| (`nodus_gql::GqlError`, not a `nodus::Error`) | `GqlError` | GQL syntax, binding or unsupported construct; its `Engine` variant maps as the row above |
| `ForkUnsafe { owner, current }` | `ForkUnsafeError` | engine used in a forked child ([section 11](#11-threads-processes-fork-and-openmp)) |
| `InvalidWeight(String)` | `ValueError` | SSSP weight column is non-numeric, NaN or infinite |
| `NegativeCycle` | `NegativeCycleError` | SSSP reached a negative cycle |

Python exceptions carry the Rust `Display` text, not the structured fields (the guard's estimate is
in the message: `"estimate 6 exceeds budget 1"`).

```rust
let snap = db.snapshot();
match snap.neighbours_out("friends", alice) {
    Err(Error::UnknownName(name)) => assert_eq!(name, "friends"),
    other => panic!("{other:?}"),
}

// A removed vertex's id is stale, even after its slot is reused.
let mut txn = db.write();
let v = txn.add_vertex()?;
txn.remove_vertex(v)?;
let w = txn.add_vertex()?; // may reuse v's slot
assert_ne!(v, w);
assert!(matches!(txn.set_label(v, "x"), Err(Error::StaleId(_))));
txn.abort();

// Wrong relation kind.
let mut txn = db.write();
assert!(matches!(
    txn.add_identified_edge("knows", alice, alice),
    Err(Error::WrongRelationKind { expected: "identified", .. })
));
// Name collisions: one flat namespace for relations, hyper-relations and columns.
assert!(matches!(txn.declare_relation("knows"), Err(Error::NameAlreadyExists(_))));
// Display gives a one-line message; Error implements std::error::Error.
let msg = txn.declare_relation("knows").unwrap_err().to_string();
assert!(msg.contains("knows"));
```

```python
try:
    s.neighbours_out("friends", ids["alice"])
except KeyError:  # UnknownName / UnknownRole
    pass
try:
    s.degree_out("knows", 2**63)
except nodus.StaleIdError:  # a NodusError subclass
    pass
try:
    with db.write() as txn:
        txn.declare_relation("knows")  # name already taken
except ValueError:  # NameAlreadyExists, InvalidRoles, UngatheredColumn, WrongRelationKind
    pass
assert issubclass(nodus.StaleIdError, nodus.NodusError)
```

An unknown label is a typed error, never a silently empty set. A removed id is `StaleId`, never a
quiet miss.

## 13. Memory model summary

Condensed from [`memory-model.md`](memory-model.md) (T-085): measured on one machine (macOS arm64,
24 GiB) on generated Erdos-Renyi graphs, **no real dataset**, one level per relation. The
constants were reproduced byte-exactly by an independent model.

- **Topology** is GraphBLAS arrays: `8 * (cap(|V|) + 1) + 8 * nnz` bytes per level (64-bit `Ap` and
  `Ai`; 32-bit indices are not what is built), plus the value array: 1 byte in total for a `Bool`
  (iso) matrix, 8 B per entry for an identified relation's `EdgeId`s.
  `cap(|V|)` is the vertex capacity (a power of two).
- **Per stored entry, all in** (10^6 / 10^7 entries): structural 9.45 / 9.24 B; a 2-role incidence
  relation 11.25 / 11.04 B per membership; a hyper-relation 10.25 / 10.04 B; **identified 225 / 227 B**
  (about 208 MB of Rust side tables per 10^6 edges). The cached transpose roughly doubles a
  structural level when present (18.5 B/entry); for an incidence relation it can be larger than the
  level (2.4x at 10^7).
- **Identified relations are about 24x heavier than structural ones.** Use a structural relation
  unless you need to tell parallel edges apart.
- Largest scale that fit on the 24 GiB machine: structural 10^8 edges (while swapping),
  everything else 10^7. Peak RSS at 10^7: structural 1.2 GB, identified 3.5 GB.
- **Properties:** a column indexed by vertex slot; labels are `Bool` columns, so every distinct label
  costs a column.
- **Not measured:** many simultaneous snapshots (sharing is claimed, not verified), tombstone-heavy
  delete workloads, 10^8 for anything but structural, real datasets.
- Queries: 1-hop, reverse-neighbour and co-membership reads are topology-bound; BFS-style traversal
  and (on a single compacted level) property gather are gather-bound.

## 14. Limitations, stated plainly

- **No durability between saves for `save`/`load` databases** (use `Database::open` for a write-ahead log). There is a checkpoint and nothing else there: no write-ahead log, no
  crash recovery beyond "the last `MANIFEST`". A checkpoint is fsynced and ends in a CRC32C per file
  (`V0-SCAFFOLD-STATUS.md` sections 40, 45); it is uncompressed, a full rewrite, and `save` allocates O(entries) heap (it does not stream). Load is 13-40x slower than
  save.
- **Predicates are `Eq`, `Ne`, `IsNull`, `IsNotNull` only.** No ordering (`<`, `>`, between), prefix or
  regex, so "Persons over 40" cannot be written as a query step; filter in your own code after
  `gather`.
- **No edge or hyperedge properties.** Property columns are indexed by vertex slot. Edge identity
  (`EdgeId`) is all an edge carries; CSV and HIF import skip edge attributes.
- **No sort or group-by in the facade.** Joins exist (section 6, "Joins") but are terminal and pairwise;
  `count()` and the analytics kernels are the only aggregations. The builder is one
  linear chain over one accumulating vertex set: no named variables, no multi-endpoint patterns.
- **One writer.** No concurrent write transactions, no optimistic concurrency.
- **Analytics:** SSSP exists (weights from a vertex property only); no LAGraph. Python results are copies.
- **Python:** the builder is lazy (errors surface at the terminal); `LiveView` is not sendable between
  threads; engine calls hold the GIL; matrices are exposed as CSR only (no COO/CSC).
- **Platforms:** macOS arm64 only has been built and run. Linux (including the Linux wheel recipe and
  `fork` behaviour) is untested.
- **Not published:** no crate, no wheel, no stable API promise; the project is pre-funding
  scaffolding (`docs/V0-SCAFFOLD-STATUS.md` section 0).
- **Rust fork guard is per call site**, not per handle ([section 11](#11-threads-processes-fork-and-openmp)).

Where to go next: [`golden-queries.md`](golden-queries.md) (the contract), [`format.md`](format.md)
(file formats), [`memory-model.md`](memory-model.md), `docs/design/` (decisions), and
`cargo doc -p nodus --open` for the full Rust surface.
