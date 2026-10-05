# 09 — v2 query language (D-31)

**Status: v2 design sketch, not built, no compatibility claim.** This is the one item left
in Part II that is genuinely a documentation task rather than code: `docs/PLAN.md`'s D-31
says the v2 language is "a documented GQL-flavoured subset + hyperedge pattern extension,"
and nothing in the plan asks for it to be implemented before v2. Writing a parser or
executor for this now — under any "v1 swarm" framing — would be building ahead of what any
phase of the plan actually funds; this document exists so that decision doesn't get made by
default while the idea is fresh, not to justify starting the implementation.

**The one thing this document is *not* free to invent:** execution semantics. Every
construct below is defined by pointing at an operator the v0/v1 engine already implements
(`docs/design/04-query-and-operators.md`, and the real `nodus-algo` builder — `crates/
nodus-algo/src/{query,plan,join,comembership}.rs`, D-27/D-28). The language is surface syntax
over an execution model that already exists and is already tested; it does not get to redefine
reachability, co-membership, or the type rule.

## 1. Why GQL, and why "flavoured, not compliant"

ISO/IEC 39075 GQL is the natural starting point: it already has `MATCH` patterns, `WHERE`
filters, `RETURN` projections, and — most usefully for this project — a standardized set of
path modes (`WALK`, `TRAIL`, `SIMPLE`, `ACYCLIC`) that D-29'' already committed to (WALK is
nodus's default reachability semantics, matching GQL's own default). Borrowing GQL's surface
gets nodus a query syntax practitioners can guess at without documentation, for the 80% that
maps directly onto set-expansion/reachability.

**No compatibility claim, stated plainly:** nodus is not, and does not aim to become, a
conformant GQL implementation. Three things make full conformance the wrong goal:

- GQL has no concept of a **role-typed hyperedge** (§2 below is a real extension, not
  something squeezed into GQL's grammar).
- GQL's binding-table semantics assume unbounded joins across bound variables; D-27
  deliberately excludes joins from the everyday query surface (they exist only via `nodus-
  algo`'s explicit `hash_join`, D-28) — a conformant implementation would have to support
  join-heavy multi-pattern `MATCH` clauses nodus has no execution plan for.
- nodus's set-valued execution model (`docs/design/04-query-and-operators.md` §2: a
  variable is set-valued until gathered, filtered per-row, or joined) doesn't correspond
  1:1 to GQL's per-row binding-table model; a syntax that *looked* GQL-conformant would
  silently misrepresent what actually executes.

## 2. Surface grammar (illustrative, not a formal spec)

```
Query        ::= MatchClause WhereClause? ReturnClause
MatchClause  ::= "MATCH" Pattern ("," Pattern)*
Pattern      ::= NodePattern (Hop | HyperHop)*
NodePattern  ::= "(" Variable? LabelSpec? ")"
Hop          ::= "-" EdgeSpec "->" NodePattern         -- binary edge, Direction::Out
              |  "<-" EdgeSpec "-" NodePattern          -- binary edge, Direction::In
EdgeSpec     ::= "[" ":" RelationName VarLenSpec? "]"
VarLenSpec   ::= "*" IntLiteral? ".." IntLiteral?        -- Reach(min, max), D-29''
HyperHop     ::= "=[" ":" HyperTypeName "{" RoleBinding ("," RoleBinding)* "}" "]="
RoleBinding  ::= RoleName ":" Variable
WhereClause  ::= "WHERE" Predicate ("AND" Predicate)*
Predicate    ::= Variable "." ColumnName Op Literal
ReturnClause ::= "RETURN" ReturnItem ("," ReturnItem)*
ReturnItem   ::= Variable ("." ColumnName)? | "COUNT(" Variable ")"
```

This is deliberately small — it covers exactly the operator set D-27 already built (label
scan via `LabelSpec`, expand via `Hop`, `Reach` via `VarLenSpec`, hyper-expand and role
intersection via `HyperHop`, mask filter via `WHERE`, gather/project/count via `RETURN`) and
nothing else. No subqueries, no `OPTIONAL MATCH`, no aggregation beyond `COUNT`, no `CREATE`/
`DELETE` (queries are read-only; mutation stays on the Rust/Python builder API). Extending
this grammar should mean extending the builder first (D-27/D-28), not the other way around —
the language must never promise something the engine can't do.

## 3. The hyperedge pattern extension (`HyperHop`)

This is the one construct with no GQL precedent, because GQL has no hyperedge concept. The
design goal, matching D-11/D-27: a hyperedge type declares roles, and a query should be able
to state "these variables play these roles in the same hyperedge instance" directly, without
the user manually composing `vxm`/intersection calls.

```
MATCH (a), (b)
     =[:Sale {buyer: a, seller: b}]=
RETURN a, b
```

**Compiles to** (D-27's actual API, `crates/nodus-algo/src/query.rs`):

```rust
let buyers  = Query::from_vertices(&snapshot, [a]).unwrap();
let sellers = Query::from_vertices(&snapshot, [b]).unwrap();
let qualifying = HyperEdgeQuery::from_role(&snapshot, "Sale", "buyer", a)
    .unwrap()
    .and_role("seller", b)
    .unwrap();
```

i.e. the canonical "Alice as buyer AND Bob as seller" golden query
(`crates/nodus-algo/tests/golden_queries.rs`) *is* the hyperedge pattern extension's worked
example — the syntax above is not a new capability, it is a name for a capability the engine
has had since D-27.

**A hyperedge pattern with three or more roles** conjoins the same way `HyperEdgeQuery::
and_role` chains (`=[:Meeting {organizer: a, attendee: b, attendee: c}]=`) — each additional
role binding is another `and_role` call, per §5 of `docs/design/04-query-and-operators.md`'s
generalisation ("a conjunction of role constraints on one hyperedge type is a chain of
`eWiseMult`").

**A hyperedge pattern with an unbound role** (`=[:Sale {buyer: a, seller: ?}]=`, no variable
on `seller`) is `incident`/`members` (D-13'' `incident(v,T,r)`), not `HyperEdgeQuery` — the
grammar needs to disambiguate these two cases at parse time (fully-bound roles →
`HyperEdgeQuery`; one bound role → `incident`/`members`), which is a real grammar/compiler
design question this sketch flags rather than resolves.

## 4. What variable-length hops mean here (D-29'' inherited, not redefined)

`(a)-[:Knows*1..3]->(b)` compiles directly to
`Query::reach(&["Knows"], 1, MaxHops::Bounded(3), Direction::Out)`
(`crates/nodus-algo/src/query.rs`). This inherits D-29'' exactly: WALK semantics, cycles
legal, endpoints deduplicated per vertex, not per path — the language does not, and must
not, promise path enumeration (that stays v2-of-v2 / genuinely future work, per D-29'''s own
"paths are not enumerated" line). `*1..` (open-ended) compiles to
`MaxHops::Unbounded`, using the visited-mask closure.

## 5. What this deliberately excludes

- **Joins (superseded: see section 7).** Originally: joins are not exposed in `MATCH`. Two independent `MATCH` clauses joined on a shared
  variable would require exactly the query-planning D-28 already flagged as unenforceable
  without real multi-variable binding scope (`docs/V0-SCAFFOLD-STATUS.md`'s D-28 section).
  Until that exists, a query needing a join should say so structurally (two named
  sub-results, explicitly joined) rather than pretend `MATCH (a)... , (b)...` silently joins
  them the way GQL's binding table would.
- **No write operations.** `CREATE`/`SET`/`DELETE` are out of scope for a query language
  layered over a read-only builder; mutation is the Rust/Python `Database::commit` API,
  unchanged.
- **No cost-based query planning (superseded for joins: section 7).** The grammar compiles to a straight-line D-28 `Plan`
  (`crates/nodus-algo/src/plan.rs`) in source order — no reordering, no join-order
  selection. This matches D-28's own current scope exactly, not a new limitation invented
  here.

## 6. Status and next step, stated honestly

Nothing in this document has been built, and per D-31 nothing should be until v2 is
actually funded. The concrete, useful next step if v2 work is ever taken up: a parser from
this grammar sketch into `nodus-algo`'s existing `PlanOp`/`Query` builder calls — a
translation layer, not a new execution engine, since every construct above already has a
tested implementation to compile down to.

## 7. Implementation record (`crates/nodus-gql`)

A first implementation now exists as a separate crate (lexer, parser, AST, binder lowering
onto the facade's `QuerySpec`/`HyperEdgeQuery`; hand-written, no new dependencies, no GraphBLAS
types). Tests: `crates/nodus-gql/tests/golden_gql.rs` (golden queries GQ-01..24 plus
the section 3 `Sale` example, checked against the documented answers and an independent naive
evaluator).

Deviations from the sketch in section 2: `[:a|b]` multi-relation hops; `*`, `*n`, `*..m`
variable-length forms; `IS [NOT] NULL`, `<>` and ordered `< <= > >=` predicates; an optional hyperedge variable `h` (`RETURN h | COUNT(h) | h.role`); a trailing node
on a hyperedge hop is a co-membership step (`USING MATRIX [BUDGET n]` selects the guarded form);
`LIMIT`. A hyperedge constraint pattern is `(x) =[..]=`; role variables must each be the
terminal of a pattern, and at most one may denote several vertices.

Filter-before-expand is enforced by scope: each `WHERE` predicate is emitted right after the
node that binds its variable, every emitted step carries an `Origin`, and `verify_scopes`
rejects any filter ordered after a hop out of its variable.

Later additions (same crate, all checked against the documented golden answers and the
independent naive oracle in `crates/nodus-gql/tests/{common,golden_gql_v2}.rs`):

- **Union (GQ-15)**: `q1 UNION q2 ..`, lowered to the engine's `QueryStep::Union`. Every branch
  is a set-valued `MATCH .. RETURN <terminal>`; only the last may carry a projection, `COUNT` or
  `LIMIT`, which then shapes the whole union.
- **`or_role` (GQ-17)**: `=[m:T {r1: a} OR {r2: d}]=`; each alternative is a role conjunction run
  through the builder's `hyperedges_where`/`and_role`/`or_role`, and the edge sets are united.
- **`Collect` bridge (GQ-23)**: `.. WITH p.col MATCH (p)-..` lowers to `Gather` then `Collect`;
  the executor plan shows the `Bind`/`Collect` bridges exactly as in the builder.
- **Analytics (GQ-22/24)**: `CALL triangle_count | degree_stats | degree_summary |
  connected_components | pagerank | bfs (rel [, ..])` over the facade's `LiveView`; results are
  `Output::Table` of vertex ids and plain values, no GraphBLAS type. `bfs` takes its seed from a
  preceding `MATCH` (one relational predicate choosing the seed of a graph kernel).
- **Edge identity (GQ-21)**: `-[e:sent]->` binds the edge; `RETURN e` / `COUNT(e)` give `EdgeId`s
  (parallel edges are distinct). Needs an identified relation (the engine's typed error otherwise).
- **Ordered predicates**: `< <= > >=` on numbers, strings, timestamps and booleans; a null or an
  incomparable pair never matches (as `Eq`). Pushed into the engine: the facade's `Predicate`
  gained the additive variants `Lt/Le/Gt/Ge(Value)` (`nodus-algo/src/ir.rs`, compiled to typed
  comparisons in `gather.rs`), and the binder emits an ordinary `FilterMask` at the variable's
  scope position, replacing the earlier gather + `Intersect` workaround. Measured 2.4-3.7x faster
  at 200 000 vertices, equal to the equality path: `docs/measurements/gql/ordered-predicates.md`.
  Note for facade users: `Predicate` is not `#[non_exhaustive]`, so an exhaustive `match` over it
  needs four new arms.
- **Kernels (lane kernels)**: `CALL sssp(rel, weight_column, seed_var [, target|source])`
  (weights from a numeric vertex column, seed from the preceding `MATCH` like `bfs`; table
  `(vertex, distance)`; negative cycles, non-numeric columns and unknown names are typed engine
  errors); the hypergraph kernels `hyperdegree`, `hyperedge_size`, `hyperdegree_summary`,
  `s_components(h, s, vertices|hyperedges [, budget])` (the hyperedge side is the s-line graph's
  components), `hyper_clustering`, `hyper_clustering_mean`, each with an optional trailing role
  list (default all roles) and, where guarded, an integer budget (a refusal is the engine's
  guard error). `pagerank` arguments are now validated (damping in [0,1], tolerance > 0,
  iterations a positive integer). Every kernel is checked against the naive evaluator and hand
  computed literals (`tests/kernels_gql.rs`). `s_walk`, `line_graph`, betweenness, closeness and
  community detection do not exist in the facade and are refused as `Unsupported` (tested).
- **Joins, `OPTIONAL MATCH`, aggregates**: queries that are not one set-valued chain run on a
  binding-table evaluator (`crates/nodus-gql/src/join.rs`) that uses the engine for per-variable
  candidate sets and per-hop neighbour / reach / co-membership operators. Matches are projected
  onto the returned variables and de-duplicated; `SUM/AVG/MIN/MAX/COUNT` group by the other
  `RETURN` items; `OPTIONAL MATCH` binds nulls per outer row; intermediate results are capped
  (`JOIN_ROW_BUDGET`, a typed `GqlError::Eval`). This deliberately reverses §5's "joins are not
  exposed": the cap and the set semantics are the guard, and no execution model changed.
- **Planner statistics, cost-based order**: exact candidate-set sizes plus sampled average
  degrees per relation and direction; the planner starts at the cheapest variable and greedily
  takes the cheapest hop out of the bound set, walking hops backwards when that is cheaper.
  Every plan's `Origin` list goes through `verify_scopes`, so a variable's filter is always
  emitted before any hop leaving it, whatever order was chosen
  (`Compiled::plan_origins`, `Compiled::explain`). The set-valued chain stays source order.
- **Path modes and path values (`crates/nodus-gql/src/paths.rs`)**: `p = [ANY SHORTEST | ALL
  SHORTEST | ANY k | SHORTEST k] [WALK | TRAIL | ACYCLIC | SIMPLE] (a)-[:r*1..n]->(b)..` binds a
  path variable; `RETURN p` yields a `Cell::Path` (ordered vertex ids and `PathEdge`s, with the
  `EdgeId` for identified relations), `length(p)`, `nodes(p)`, `edges(p)` and `COUNT(p)` work, and
  `Cell::List` / `Cell::Step` carry the lists. This is the path enumeration section 4 said the
  language does not promise: it exists only behind a path variable, as a separate evaluator over the
  snapshot read API (no engine internals), and the set semantics of every other query are
  unchanged. Selectors compose with restrictors (`ANY SHORTEST TRAIL`); `WALK` plus a selector is a
  pruned level-order search (terminates on cycles), the other modes enumerate exhaustively and
  select per (start, end) partition. Ties are broken by the canonical path order (length, vertex
  ids, edge keys), so `ANY k` returns the same paths as `SHORTEST k`. Result and work are capped
  (`PathBudget`, defaults `PATH_RESULT_BUDGET` 100 000 / `PATH_WORK_BUDGET` 2 000 000, a typed
  `GqlError::Eval`, overridable with `Compiled::with_path_budget`). Verified against a naive
  exhaustive enumerator (`tests/common/paths_oracle.rs`) and the golden fixture literals
  (`tests/golden_gql_paths.rs`). Explicitly unsupported (each a typed error with a test): an
  unbounded `WALK` with no selector (infinite on cycles), edge variables inside a path pattern,
  repeated node variables, `WITH`/hyperedge hops, joining a path pattern with other patterns,
  `UNION`/`OPTIONAL MATCH` with one, `SUM/AVG/MIN/MAX` over it, `WHERE length(p) ..`, `SHORTEST k
  GROUP`, and a path mode without a path variable.

- **Result shaping** (`crates/nodus-gql/src/{expr,shape}.rs`, tests `tests/golden_gql_shape.rs`
  against the independent oracle `tests/common/shape_oracle.rs`): `RETURN [DISTINCT] expr [AS
  alias], ..  [ORDER BY expr [ASC|DESC] [NULLS FIRST|LAST], ..] [SKIP|OFFSET n] [LIMIT m]`, and
  scalar expressions in `RETURN`, `WHERE` and `ORDER BY`: `+ - * / %`, string `||` (and `+`),
  `= <> != < <= > >=`, `IS [NOT] NULL`, `AND OR XOR NOT`, parentheses, and the built-ins `size`,
  `length`, `char_length`, `abs`, `lower`, `upper`, `trim`, `substring`, `coalesce`, `floor`,
  `ceil`, `round`, `tostring`, `tointeger`, `tofloat`. Evaluation is three-valued (null
  propagates, Kleene `AND`/`OR` with short-circuit, `WHERE` keeps exact `true`); arithmetic is
  checked (overflow, division by zero and non-finite floats are `GqlError::Eval`). Unshaped
  returns keep their exact old lowering and `Output` shape; a shaped query always yields an
  `Output::Table`. It is implemented as a base query returning the mentioned variables (through
  the existing set-valued / join machinery) plus a post-processing pipeline, so planning, scope
  verification and the row budget are unchanged. Defined semantics:
  - *Dedup*: results stay **sets** (as everywhere). `DISTINCT` is accepted and explicit but a
    no-op; rows are de-duplicated after expression evaluation. When `ORDER BY` uses a variable the
    `RETURN` does not, the surviving row is the best-ordered match.
  - *Default order* (no `ORDER BY`): exactly the unshaped order (identity of the mentioned
    variables in first-mention order; grouped output by the historical key order), so
    `SKIP`/`LIMIT` slice a deterministic order.
  - *`ORDER BY`*: total order booleans < numbers (int/float as numbers, NaN last) < strings <
    timestamps < bytes < vertices < edges < **null (greatest)**; `DESC` reverses all of it, so
    nulls are last ascending and first descending unless `NULLS FIRST|LAST` says otherwise; ties
    fall through to the next key and then to the default order (stable). Keys may use `RETURN`
    aliases (the alias wins over a same-named variable). In a grouped query keys must be returned
    columns or expressions of them (`Bind` error otherwise).
  - *`WHERE`*: `var.col <op> literal` and `var.col IS [NOT] NULL` conjuncts remain engine
    predicates (pushed to their scope); any other conjunct is a residual evaluated after matching
    (it prunes no expansion; first `MATCH` variables only). `OPTIONAL MATCH ... WHERE` accepts
    only the engine forms.
  - *Public enums* `Output`, `Cell`, `GqlError`, `Token` and the AST enums are
    `#[non_exhaustive]`; `nodus-py` gained wildcard arms.
  - *Explicitly unsupported* (typed `GqlError::Unsupported`, tested): shaping with `UNION`, a
    `WITH` bridge or a hyperedge role-constraint pattern; expressions over aggregates
    (`COUNT(p) + 1`), `COUNT(*)`, `COUNT(DISTINCT ..)`, `COUNT(var.col)`; expression conditions
    in an `OPTIONAL MATCH`'s `WHERE`; a `RETURN` of constants with no named MATCH variable.
    Not implemented at all: `CASE`, `IN`/list and map values, `STARTS WITH`/`CONTAINS`, string
    functions beyond those listed, `ORDER BY` after `CALL`, `LIMIT` before `SKIP`.

- **Staged pipeline (`crates/nodus-gql/src/pipeline.rs`, tests `golden_gql_pipeline.rs`)**: general
  `WITH`, repeated `MATCH` / `OPTIONAL MATCH`, and `UNION [ALL | DISTINCT]` over arbitrary
  queries. The classic path gets the first try (so nothing that parsed before changes meaning,
  including the `WITH v.col MATCH (v)` set bridge); only a query it refuses with a syntax error or
  `Unsupported` is offered to the pipeline. A query is a list of stages over a row table whose
  slots hold a vertex, an edge, an interned scalar or null. `MATCH` / `OPTIONAL MATCH` stages are
  lowered by `join.rs` with the carried variables already bound (same cost-based planner, same
  scope check per clause); a `WHERE` on a variable the clause binds is a candidate filter, on a
  carried variable or scalar a row filter (in an `OPTIONAL MATCH` a failing row keeps its outer
  bindings and binds nulls). `WITH item {, item} [LIMIT n] [WHERE ..]`, items `v`, `v AS w`,
  `v.col AS c`, `COUNT(v) AS n`, `SUM|AVG|MIN|MAX(v.col | scalar) AS m`: later stages see only the
  output names, a result is a de-duplicated, value-sorted set, an aggregate-only `WITH` over no
  rows still yields one row. Set semantics: projection de-duplicates over the variables it
  mentions before aggregating, except that an aggregate over a *scalar* (no identity) takes the
  distinct rows of every variable in scope. `RETURN` accepts `AS` and keeps the classic join
  output shapes. `UNION` branches are bound and run independently (classic when they bind,
  pipeline otherwise), normalised to tables and combined: `UNION` / `UNION DISTINCT` de-duplicate
  and sort, `UNION ALL` concatenates (a bag); equal column counts required (names from the first
  branch); a `LIMIT` on the last branch shapes the union, on an earlier one is refused; hyperedge
  constraints, `OPTIONAL MATCH`, aggregates and `CALL` all work as branches. Typed `Unsupported`
  (each with a test): `WITH *`, `COUNT(*)`, a predicate whose right-hand side is a variable,
  a hyperedge constraint pattern inside a multi-stage pipeline, mixed `UNION` / `UNION ALL`,
  a `UNION` branch returning several hyperedge role variables, `LIMIT` on a non-last branch.

- **Pattern lane** (`src/ext.rs`, `src/parser_ext.rs`; tests `tests/golden_gql_patterns.rs`, checked
  against an independent naive evaluator and, for the shared relations, the GQ-07..13 golden
  literals). All of it runs on the join evaluator (a query using any of it is never a plain
  `QuerySpec`), with filter-before-expand kept by the same `verify_scopes` over every plan:
  - *Undirected edges*: `-[:r]-`, `<-[:r]->`, `--`, with `|` alternation, variable length (a walk
    whose every step may take either direction, evaluated per frontier because the engine's
    `Reach` has one direction) and an edge variable (`-[e:sent]-` binds each parallel edge once).
  - *Relation wildcards / expressions*: `-[]->`, `-->`, `<--`, `-[:!r]->`, `-[:!(r|s)]-`,
    `-[:r|!s]->`, `-[:!r&!s]->`, evaluated over the snapshot's declared *binary* relations
    (structural and identified; hyper-relations are not edges). A name that is not a declared
    binary relation is the engine's `UnknownName`, also under `!`. An edge variable needs a single
    named relation (a wildcard cannot bind identity): refused with that reason.
  - *Label expressions*: `(n:A|B)`, `:A&B`, `:!A`, `:(A|B)&!C` as set algebra over the facade's
    per-label columns (`!` = complement against live vertices); applied as a candidate set, so the
    filter precedes expansion. A label no vertex carries is the empty set.
  - *Quantified path patterns*: `(a) ((x)-[:r]->(y) [WHERE ..]){m,n} (b)` with `{n}`, `{n,}`,
    `{n,m}`, `{,m}`, `*`, `+`, `?`; the body is a relation on vertices (inner labels, label
    expressions and `WHERE` apply on every repetition), the hop its `m..n`-fold walk composition
    (`{0,..}` includes the start; unbounded runs to a repeated frontier). Inner variables are
    group-local (not returnable, not usable outside). Refused: nested groups, hyperedge hops, edge
    variables and a repeated variable inside a group, a group not followed by a node.
  - *Pattern predicates*: `WHERE [NOT] EXISTS { [MATCH] pattern [WHERE ..] }`, any number, as
    semi- / anti-joins: variables shared with the main `MATCH` correlate, the rest are local.
    Each is a step scoped to the variable bound last among its correlated ones and placed
    before the next hop out of it (`explain`: `semi-join EXISTS` / `anti-join NOT EXISTS`). The
    `WHERE` is parsed by the expression parser (`expr::parse_where`), which stops its top-level
    `AND` chain in front of a `[NOT] EXISTS {` conjunct, so engine predicates, residual
    expression conjuncts and pattern predicates may be mixed freely (none is dropped); the inner
    `WHERE` of an `EXISTS` or a group accepts the engine forms only. Parser nesting (groups, label
    expressions, pattern predicates) is bounded at 32 levels and a `WHERE` holds at most 64
    `EXISTS` conjuncts (positioned syntax errors, no recursion past that).
  - *Composition with the other lanes* (`tests/patterns_compose.rs`): everything above works with
    result shaping (`ORDER BY`, `SKIP`/`LIMIT`, aliases, `DISTINCT`, grouping: the base query runs
    on the join evaluator and carries the `EXISTS` conjuncts), as a `UNION [ALL]` branch (each
    branch is bound on its own, so a branch may use any of it), with `OPTIONAL MATCH`, as the seed
    `MATCH` of a `CALL` kernel, and undirected / wildcard hops, label expressions and groups
    inside the stages of a `WITH` pipeline (the stage `MATCH` is lowered by the same `join.rs`).
  - *Explicitly refused* (typed `GqlError::Unsupported` naming the construct, each with a test):
    nested `EXISTS` and nested groups; `EXISTS` under `OR` / `XOR` / `NOT`, inside parentheses or
    in any expression (only a top-level `AND` conjunct is a pattern predicate; `NOT EXISTS` is
    one); `EXISTS` in an `OPTIONAL MATCH`'s `WHERE`, in the `WHERE` of a `WITH` pipeline or next
    to a classic `WITH v.col MATCH (v)` bridge; any of this lane next to a hyperedge constraint
    pattern, on a path-variable pattern (`p = ..`), or in the `MATCH` prefix of a write statement;
    expression conditions inside an `EXISTS` or a group; edge variables with a wildcard,
    expression or variable-length hop. A group variable returned or ordered by outside its group
    is a `Bind` error (unbound).

Remaining gaps: `WITH *`, `COUNT(*)` and variable-vs-variable predicates; a hyperedge constraint
pattern cannot sit inside a multi-stage pipeline or a join (only as a standalone query or a
`UNION` branch); no `EXISTS` inside a `WITH` pipeline, no nested `EXISTS` or groups, and no
`EXISTS` under boolean `OR`/`NOT`; no edge or
hyperedge properties (none exist in the engine); the planner's statistics are per query (nothing is stored), and
fan-out for co-membership and long variable-length hops is a heuristic. Python surface not wired.

### Conformance and verification lane

`docs/design/gql-conformance.md` is the feature matrix (ISO/IEC 39075 feature ids where known,
status, and the exact tests that prove each `supported` row; still **no compatibility claim**),
including the openCypher-versus-GQL differences and the set-versus-bag semantic difference.
`crates/nodus-gql/tests/conformance_matrix.rs` parses it and fails if a row names a test that
does not exist, if an `in progress` row has no lane, or if a refused construct starts being
accepted without its row being updated. The differential fuzzer (`fuzz_differential.rs`, grammar
generator and naive evaluator in `fuzz_common/`), the parser robustness fuzzer (`fuzz_parser.rs`)
and the determinism test (`fuzz_determinism.rs`) run with fixed, documented seeds and a bounded
default budget; the long run is `#[ignore]`d (command in the matrix document). Status at merge:
about 92 000 decidable random queries and 200 000 parser mutants, no discrepancy and no panic.
### 7.1 Data modification (lane: writes)

Implemented in `crates/nodus-gql/src/write/` (own parser, static checker and executor; the only
shared-file touches are a `parse_match_prefix` entry point in `parser.rs`, a `+=` token in
`lexer.rs` and the module/re-export lines in `lib.rs`). Everything lowers onto the facade's
`WriteTxn`; there is no new storage path and no GraphBLAS type in the API.

- **API**: `execute_write(&Database, text) -> WriteOutput` runs one statement in its own
  transaction and commits atomically (any error drops the transaction: nothing is committed;
  durable databases get the WAL commit for free). `execute_write_in(&Database, &mut WriteTxn,
  text)` runs it inside a caller's transaction (several statements, or mixing with direct
  facade calls); on `Err` the transaction may hold part of the statement and must be aborted.
  `WriteOutput` carries `WriteCounts`, the ids created (vertices, identified edges, hyperedges)
  and optional `RETURN` rows (`Cell`s).
- **Statements**: `[MATCH .. WHERE .. {OPTIONAL MATCH ..}] clause {clause} [RETURN var | var.col, ..]`
  with `INSERT` (vertices with labels `:A:B` and properties, `-[:r]->` / `<-[:r]-` edges,
  `-[e:ident_rel]->` identified edges, the hyperedge extension `=[h:T {role: v, role: w}]=` over
  bound variables), `SET` (`v.c = lit | NULL | w.c`, `v += {..}`, `v:Label`), `REMOVE`
  (`v.c`, `v:Label`), `DELETE` / `DETACH DELETE` (vertex, identified-edge or hyperedge
  variables, and `(a)-[:r]->(b)` for any binary relation incl. structural), and a deliberately
  narrow `MERGE` (a lone `(v:L {k: lit})` node, or one hop between two bound variables).
- **Binding semantics**: the MATCH prefix runs once, up front, on the committed snapshot; rows
  are the read engine's set-semantics projections onto the variables the clauses use; each clause
  runs over all rows before the next starts; a deleted variable cannot be reused; null
  (unmatched optional) variables are skipped by SET/REMOVE/DELETE and an error for INSERT. A
  hyperedge constraint yielding independent vertex sets is a row only when each set has at most
  one vertex. Plain `DELETE` refuses a vertex with edges or memberships (`GqlError::Eval`) unless
  the same statement removed them.
- **Never implicit**: relations, hyper-relations and roles are not created by a write (a typo
  must not become schema); labels and property columns are created on first use, as in the
  facade. Static errors (unknown/wrong-kind relations, unknown roles, unbound or deleted
  variables) are all reported before the first mutation.
- **Explicitly Unsupported (each has a test)**: `SET v = {..}`, `MERGE .. ON CREATE/ON MATCH`,
  `MERGE` of a hyperedge / longer path / edge variable, properties or labels on an edge or
  hyperedge (none exist in the engine), undirected edges, `|`/`*` on inserted edges, aggregates and
  `h.role` in a write's `RETURN`.
- **Known limits**: inside `execute_write_in` the `MATCH`, the `MERGE` lookup and the
  plain-`DELETE` incident-edge scan read the committed snapshot (plus the current statement's own
  insertions), so they do not see *earlier uncommitted* writes of the same transaction. Counts of
  cascaded identified edges are per endpoint pair.
- **Tests**: `crates/nodus-gql/tests/write_gql.rs` checks every statement kind against an
  independent plain-collections model of the fixture graph (`Model`, mutated by hand-coded
  operations and compared with a full read-back of the engine), the golden answers after a
  write-and-undo, error paths, atomicity (a failing second clause rolls back the first),
  explicit transactions, and a durable `Database::open` write / reopen round trip.
