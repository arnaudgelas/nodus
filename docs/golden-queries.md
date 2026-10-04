# Golden queries (T-086)

Twenty-four queries against the **facade** builder (`crates/nodus`), each with its expected
result on one fixed fixture graph, checked exactly.

They are the user-visible contract. Three copies exist and must agree:

| | |
|---|---|
| This document | the query, in prose, and why it is here |
| `crates/nodus/tests/golden_queries.rs` | 25 Rust tests (`gq_01` .. `gq_24`, plus the save/load check) |
| `crates/nodus-py/tests/test_golden_queries.py` | the Python mirror, same fixture, same answers |

A divergence between the two test files is a parity bug in one of the two surfaces, which is
the reason the mirror exists. The two known, deliberate divergences are recorded in §5.

---

## 0. Datasets: LDBC SNB and DBLP/HIF are not on this machine

Searched, and nothing was downloaded: `~/data`, `~/datasets`, `~/Downloads`, `~/dev/data`,
`/opt/data`, `/usr/local/share/data`, `~/Documents`, `/tmp/data`, plus a `find` over `$HOME`
(depth 4) for `*ldbc*`, `*snb*`, `*dblp*`, `*.hif`, `social_network*`. The only hit was an
unrelated `uv` cache directory whose hash contains the letters `snb`. `~/data` holds one
SQLite file.

So the fixture below is **generated deterministically in code**: fixed vertices in a fixed
creation order, a fixed edge list, one write transaction. Every slot number, every `EdgeId`
and every result ordering is therefore reproducible on any machine, which is what a golden
query needs and what a downloaded dataset would not have given without pinning a version and
a generator seed anyway.

`nodus-bench load --path <file>` reads MatrixMarket and SNAP edge lists from a local path if
one of these datasets is ever placed on the machine; it downloads nothing.

## 1. The fixture graph

14 vertices, created in this order (so slot `i` is row `i` of every matrix, and every result
list below is in this order):

```text
slot  name      label   name      age  city     active
  0   alice     Person  "alice"    30  Zurich   true
  1   bob       Person  "bob"      41  Zurich   true
  2   carol     Person  "carol"    29  (unset)  false
  3   dave      Person  "dave"     35  Bern     true
  4   erin      Person  "erin"     52  Bern     false
  5   frank     Person  "frank"    23  Geneva   true
  6   grace     Person  "grace"    44  Zurich   true
  7   heidi     Person  "heidi"    38  Geneva   true
  8   acme      Org     "acme"
  9   globex    Org     "globex"
 10   initech   Org     "initech"
 11   graphs    Topic   "graphs"
 12   algebra   Topic   "algebra"
 13   storage   Topic   "storage"
```

`carol` has **no** `city` at all — that is what makes `IsNull` / `Ne` testable rather than
decorative.

**`knows`** — a *structural* relation (directed, parallel edges collapse):

```text
alice -> bob        carol -> dave       frank -> grace
alice -> carol      dave  -> erin       grace -> heidi
bob   -> carol      erin  -> frank
```

A path with one shortcut. `alice -> bob -> carol` and `alice -> carol` close the only
triangle in the graph. There is no cycle, so unbounded reach terminates.

**`works_at`** — a second structural relation, bipartite Person → Org:

```text
alice, bob, frank -> acme      carol, dave, grace -> globex      erin, heidi -> initech
```

**`sent`** — an *identified* relation, carrying a genuine multi-edge:

```text
alice -> bob   (edge e0)
alice -> bob   (edge e1)      <- parallel: same pair, distinct EdgeId
bob   -> carol (edge e2)
carol -> alice (edge e3)
```

**`meeting`** — a *hyper-relation* with roles `organizer`, `attendee`:

```text
m0: organizer {alice}  attendee {bob, carol}
m1: organizer {bob}    attendee {carol, dave}
m2: organizer {alice}  attendee {dave, erin}
```

## 2. The queries

Results are vertex/edge lists in slot order unless stated otherwise.

### Label filters and property predicates

| id | Query | Expected |
|---|---|---|
| **GQ-01** | `with_label("Person")` | `alice, bob, carol, dave, erin, frank, grace, heidi` |
| **GQ-02** | `with_label("Org").count()`, `with_label("Topic").count()`, `with_label("Nonexistent")` | `3`; `3`; **`Error::UnknownName("@label:Nonexistent")`** — an unknown label is a typed error, not an empty set, because a label *is* the `Bool` column `@label:<name>` and there is no such column |
| **GQ-03** | `with_label("Person").filter_mask("city", Eq("Zurich"))` | `alice, bob, grace` |
| **GQ-04** | `.filter_mask("city", Ne("Zurich"))` over Persons | `dave, erin, frank, heidi` — **carol is excluded**: `Ne` does not match a null, exactly as `Eq` does not |
| **GQ-05** | `.filter_mask("city", IsNull)` over Persons | `carol` |
| **GQ-06** | `.filter_mask("age", IsNotNull)` over Persons, and over Orgs | 8 vertices; empty |

`Predicate` has exactly four forms — `Eq`, `Ne`, `IsNull`, `IsNotNull`. **There is no ordered
predicate** (`<`, `>`, `between`, prefix, regex), so no golden query can express "Persons over
40"; see §4.

### Traversal

| id | Query (from `alice` unless stated) | Expected |
|---|---|---|
| **GQ-07** | `expand("knows", Forward)` | `bob, carol`; `degree_out == 2` |
| **GQ-08** | `reach(["knows"], 1, Bounded(2), Forward)` | `bob, carol, dave` |
| **GQ-09** | `reach(["knows"], 2, Bounded(2), Forward)` | `carol, dave` — exactly two hops: `alice→bob→carol` and `alice→carol→dave` |
| **GQ-10** | `reach(["knows"], 1, Unbounded, Forward)` | `bob, carol, dave, erin, frank, grace, heidi` |
| **GQ-11** | from `carol`, `expand("knows", Reverse)` | `alice, bob`; `degree_in == 2` |
| **GQ-12** | from `grace`, `reach(["knows"], 1, Bounded(3), Reverse)` | `dave, erin, frank` — **not** `carol`, who is at reverse hop 4; the bound is on walk length, not on reachability. At `Bounded(4)`: `carol, dave, erin, frank` |
| **GQ-13** | `reach(["knows", "works_at"], 1, Bounded(1), Forward)` | `bob, carol, acme` — a multi-relation step is a union over the relations |

### Set algebra

| id | Query | Expected |
|---|---|---|
| **GQ-14** | `reach(alice, knows, 1..=2) ∩ (Persons in Zurich)` | `bob` — `{bob, carol, dave} ∩ {alice, bob, grace}` |
| **GQ-15** | `expand(alice, knows, 1) ∪ (Persons in Geneva)` | `bob, carol, frank, heidi` |

### Hyper-relations, roles, co-membership and its guard

| id | Query | Expected |
|---|---|---|
| **GQ-16** | `hyperedges_where("meeting", "organizer", alice)`, then `.and_role("attendee", bob)` | `[m0, m2]`, then `[m0]` — role intersection |
| **GQ-17** | `hyperedges_where(organizer=alice).or_role(attendee=dave)` | `[m0, m1, m2]`; `.members("attendee")` = `bob, carol, dave, erin`; `.members("organizer")` = `alice, bob` |
| **GQ-18** | from `alice`, `comembership("meeting", "organizer", "attendee", Frontier)` | `bob, carol, dave, erin` — the attendees of the meetings alice organises |
| **GQ-19** | the same with `Matrix { budget: DEFAULT (10⁸) }`, then with `Matrix { budget: 1 }` | the same four vertices; then **`Error::CardinalityGuardExceeded { estimate: 6, budget: 1 }`**. The estimate is `Σ_e |e|_organizer · |e|_attendee = 1·2 + 1·2 + 1·2 = 6`, over **every** hyperedge of the relation, not only those touching the frontier |

GQ-19 is the guard's refusal path checked exactly, estimate included: the point of the guard
is that it says *how far over* it would have gone, so a caller can decide whether to raise the
budget or fall back to `Frontier`.

### Gather, projection, multi-edge

| id | Query | Expected |
|---|---|---|
| **GQ-20** | `reach(alice, knows, 1..=2).gather(["name", "age"])`, then `.project(["name"]).limit(2)` | rows `(bob,41), (carol,29), (dave,35)`; then two rows, `age` gone |
| **GQ-21** | `edges_between("sent", alice, bob)`; `neighbours_out`; `degree_out`; `edges_between("sent", bob, alice)` | `[e0, e1]`, two **distinct** `EdgeId`s; `[bob]` — the adjacency view collapses them; `2`; `[]` — direction matters |

GQ-21 records a real asymmetry rather than smoothing it: on an `Identified` relation
`degree_out` counts **edges** (it answers from the side tables, so parallel edges each count)
while `neighbours_out` counts **distinct neighbours** (the collapsed matrix row). On a
`Structural` relation the two always agree, because there is nothing to disagree about.

**Edge properties do not exist in v0.** Property columns are indexed by *vertex* slot (D-09),
so "gather an edge property" has nothing to gather; the golden query records edge *identity*,
which is all the engine carries per edge. See §4.

### Aggregation

| id | Query | Expected |
|---|---|---|
| **GQ-22** | `degree_stats("knows")`; `triangle_count("knows")` / `("works_at")`; `with_label("Person").filter_mask("active", Eq(true)).count()` | `out.max == 2` (alice), `in.max == 2` (carol), `out.min == 0`, both degree sums `== 8`; `1` (alice–bob–carol) and `0` (bipartite); `6` |

### D-28's two bridges: a relational step next to a GraphBLAS step

| id | Query | Expected |
|---|---|---|
| **GQ-23** | `with_label("Person").filter_mask("city", Eq("Zurich")).gather(["name"]).collect().expand("knows", Forward)` | `bob, carol, heidi`. `Plan::build(q.plan())` tags the five steps exactly `Algebraic, Algebraic, Bridge(Bind), Bridge(Collect), Algebraic` |
| **GQ-24** | relational: the unique Person with `age == 30`; then GraphBLAS: `live_view("knows").bfs(that vertex)`, and `pagerank()` on the **same** view | `[alice]`; BFS levels `alice 0, bob 1, carol 1, dave 2, erin 3, frank 4, grace 5, heidi 6`, `acme` unreached; PageRank sums to 1 and ranks `heidi` (the sink) above `alice` (the source) |

GQ-23 is the `Bind`/`Collect` pair: a set-valued frontier becomes rows, the rows become a
frontier again, and the algebraic side picks up where it left off. The assertion is on the
*plan*, not only the result, because being able to see where the row-valued half begins and
ends is what D-28 is for.

GQ-24 is the other shape of the same idea: a relational predicate chooses the seed of a real
GraphBLAS kernel (`LiveView` is a `GrB_Matrix` built from the relation's level), and one view
serves two kernels.

### Durability

**`every_golden_answer_survives_save_and_load`** re-checks GQ-01, GQ-08, GQ-21, GQ-18 and
GQ-22 through `Database::save` → `Database::load`: the golden answers are a property of the
database, not of the process that built it — including the two parallel `EdgeId`s, which must
come back identical, not merely equinumerous.

## 3. Coverage against T-086's checklist

| Required | Where |
|---|---|
| label filters | GQ-01, GQ-02 |
| property predicates | GQ-03 – GQ-06 |
| 1-hop reach | GQ-07, GQ-13 |
| multi-hop reach with bounds | GQ-08, GQ-09, GQ-10, GQ-12 |
| reverse traversal | GQ-11, GQ-12 |
| role intersection on a hyper-relation | GQ-16 (and GQ-17 for the union) |
| the co-membership guard, including the refusal path with its estimate | GQ-18, GQ-19 |
| gather of vertex properties | GQ-20 |
| gather of **edge** properties | **not expressible** — see §4 |
| multi-edge expansion | GQ-21 |
| an aggregation | GQ-22 |
| ≥ 2 queries combining a relational step with a GraphBLAS step (D-28's bridge) | GQ-23, GQ-24 |

## 4. What today's builder cannot express

Recorded because a golden-query set is also a list of what is missing.

1. **Ordered and textual property predicates.** `Predicate` is `Eq | Ne | IsNull | IsNotNull`.
   "Persons over 40", a range scan, a prefix match or a regex cannot be written at all, so no
   golden query covers them. This is the single largest gap in the query surface.
2. **Edge properties.** There is no per-edge or per-hyperedge property store (D-09 indexes
   columns by vertex slot), so `gather` over an edge set has nothing to read. GQ-21 checks
   edge identity instead and says so.
3. **`hash_join`.** `nodus_algo::join::hash_join` exists (D-28, §23) but is not reachable
   through the facade (as originally written; now `RowQuery::join` exists in Rust only, see
   below) — it takes two `nodus_algo::Query<RowSet>` values. A golden query joining two independently-gathered row sets
   therefore cannot be written against the facade. Adding `RowQuery::join` is additive; it is
   closed by the integration lane (`RowQuery::join(&right, left_key, right_key, JoinKind)` in the Rust facade, `V0-SCAFFOLD-STATUS.md` §41); it is still not surfaced in Python, so a Python golden query cannot join yet.
4. **Sort / order-by, group-by, and aggregate expressions.** `count()` and the analytics
   kernels are the only aggregations; there is no `ORDER BY`, no `GROUP BY`, and no
   `sum(column)`. GQ-22 uses what exists.
5. **Filtering on a hyperedge's own properties**, for the same reason as (2).
6. **Anything multi-variable.** The builder is one linear chain over one accumulating vertex
   set; there are no named bound variables, so a pattern with two independently-constrained
   endpoints joined at the end is not expressible (this is also why filter-before-expand is
   not enforced — §23).

## 5. The two Rust/Python divergences the mirror found

Both are real and both are documented at the assertion that found them, rather than papered
over by weakening the test:

1. **Eager vs. lazy validation.** The Rust builder validates each step as it is built, so
   `with_label("Nonexistent")` is itself an `Err`. The Python `Query` only appends to a
   `QuerySpec`, so the same mistake raises `KeyError` at the terminal (`.count()`), not at the
   step. Same error, later.
2. **The `vertex` key in a gathered row.** A Python row is a `dict` that also carries
   `vertex` (the row's vertex id) alongside the gathered columns; the Rust `Row` keeps that in
   a field of its own, so `Row::get("vertex")` is `None` and `columns()` does not list it.

## 6. Running them

```sh
cargo test -p nodus --test golden_queries -- --test-threads=1     # 25 tests
cd crates/nodus-py && maturin develop --release && python -m pytest tests/test_golden_queries.py -q
```
