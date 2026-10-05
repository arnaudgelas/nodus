# GQL conformance matrix for `nodus-gql`

**No compatibility claim.** `nodus-gql` is a GQL-flavoured language, not an implementation of
ISO/IEC 39075 (GQL), and not an openCypher implementation either (see `09-v2-language.md` §1
for why full conformance is the wrong goal). This matrix exists so that nobody has to guess
which parts of GQL's surface behave as a GQL user expects, which are extensions, and which are
refused. A row saying `supported` means "the construct parses, and its behaviour on the golden
fixture equals what the cited tests assert", not "conforms to the standard's semantics".

This file is machine-checked by `crates/nodus-gql/tests/conformance_matrix.rs`:

* every row's status is one of `supported`, `partial`, `unsupported`, `extension`,
  `in progress: <lane>`;
* every row that is not `in progress` names at least one test, and **every test named must
  exist** (`<file>::<fn>` is a `#[test]` in `crates/nodus-gql/tests/<file>.rs`);
* every `unsupported` / `in progress` construct listed in that test's refusal table must keep
  failing with a typed `GqlError` positioned at the construct, so a lane that implements one
  is forced to update this file;
* the document must keep the non-claim above.

## How to read the table and how to update it

Columns: `Row` (stable local id, never reused), `ISO ID` (feature id), `Feature`, `Status`,
`Tests` (backticked `file::fn`, the proof), `Notes`. Cells never contain a pipe character.

**About the ISO IDs.** They are written from memory of the ISO/IEC 39075:2024 feature list; the
standard text was not available while writing this. A feature id is only written bare where the
author is confident (the `G0xx` path-pattern features); everything else says `unverified ID`
(optionally with the best-guess id), `core` (mandatory-core construct, which has no
optional-feature id as far as the author remembers) or `n/a` (an extension that GQL has no
counterpart for). Treat the ID column as a lead for whoever has the standard to hand, not as
a reference.

**Lane names** in `in progress: <lane>` rows are placeholders for the swarm run that wrote this
matrix; the coordinator replaces them with the real lane/branch and flips the row when it
merges: change the status, add the proof tests to the `Tests` cell, and delete the
corresponding cases from `REFUSED` in `conformance_matrix.rs` (the test tells you which).

Written against `main` at commit `bf72493` (everything in `crates/nodus-gql` as of then).

## Matrix

### Patterns

| Row | ISO ID | Feature | Status | Tests | Notes |
|---|---|---|---|---|---|
| N01 | core | Vertex pattern with optional variable and one label, `(p:Person)` | supported | `golden_gql::gq_01_to_06_labels_and_predicates` | Unknown label is a typed engine error (`UnknownName("@label:X")`), not an empty result. Labels are case sensitive. |
| N02 | unverified ID (G074? for wildcard) | Label expressions: `A/B`, `A&B`, `!A`, `%` | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | A vertex carries labels in the engine, but the pattern language takes exactly one. Refused at the `/`, `&`, `!`. (The relation list `[:a/b]` is a separate row, E01.) |
| N03 | unverified ID | Inline property map in a pattern, `(p {name: 'x'})` | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | Use `WHERE p.name = 'x'`. |
| E01 | unverified ID | Directed edge pattern `-[:r]->`, `<-[:r]-`, relation alternatives `[:a or b]` spelled `:a` pipe `b` | supported | `golden_gql::gq_07_to_13_traversal` | One bracketed relation list per hop. The pipe spelling is GQL's label disjunction applied to the relation name. Relations, not edge labels: one relation per edge. |
| E02 | G044 | Abbreviated edge patterns `->`, `<-` without brackets | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | Refused at the `->` with a syntax error. |
| E03 | unverified ID | Any-direction edge `-[:r]-` and undirected edge | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct`, `golden_gql::what_is_still_refused_has_a_reason` | `GqlError::Unsupported`: every relation in the engine is directed; "either direction" would need a union of both directions. |
| E04 | unverified ID | Edge variable `-[e:sent]->`, `RETURN e`, `COUNT(e)` | partial | `golden_gql_v2::gq_21_edge_identity`, `golden_gql::what_is_still_refused_has_a_reason` | Needs an identified relation; one relation and one hop only (not with `*`); no edge properties (the engine has none). Parallel edges are distinct, as in GQL. |
| E05 | n/a (extension) | Role-typed hyperedge constraint `(x) =[h:T {role: v}]=`, `OR` alternatives, `?` unbound role | extension | `golden_gql::gq_16_role_intersection_hyperedge_pattern`, `golden_gql::doc_section_3_sale_example_alice_buyer_and_bob_seller`, `golden_gql_v2::gq_17_or_role` | GQL has no hyperedges. |
| E06 | n/a (extension) | Co-membership hop `(a)=[:T {r1: a, r2: b} USING MATRIX BUDGET n]=(b)` | extension | `golden_gql::gq_18_19_comembership_and_guard` | The guarded form is a typed budget error. |
| Q01 | unverified ID | Variable-length hops spelled `*`, `*n`, `*n..m`, `*n..`, `*..m` | extension | `golden_gql::gq_07_to_13_traversal` | openCypher spelling, not GQL's. Default minimum is 1; `*0`, `*5..2` etc. are covered by the pathological-input fuzz test (no panic). |
| Q02 | G060, G061 | GQL quantifiers `{m,n}`, `{m,}`, `+`, `?` on edges and paths (also G035, G036) | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | Use the `*` spelling (Q01). Quantified parenthesised sub-paths are not expressible at all. |
| Q03 | core | Default reachability semantics are WALK | supported | `golden_gql::gq_07_to_13_traversal`, `fuzz_differential::differential_random_queries_match_the_naive_evaluator` | The oracle in `tests/common` uses explicit per-length frontier sets (walks); the fuzzer checks every `*` form against it. |
| Q04 | G010, G011, G012, G013 | Explicit path modes `WALK`, `TRAIL`, `SIMPLE`, `ACYCLIC` | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | Only the implicit WALK exists (D-29''). |
| Q05 | G004 | Path variables, `MATCH p = ..` | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | Results are vertex sets and binding tables; no path values. |
| Q06 | G016, G017, G018, G019 | Path search prefixes `ANY`, `ALL`, `SHORTEST k` | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | Nearest thing: `CALL bfs(..)` (K01). |
| P01 | core | Multi-hop chains `(a)-[:r]->(b)-[:s]->(c)` | supported | `golden_gql_v2::multi_variable_joins` | Runs on the binding-table evaluator unless it is a single set-valued chain. |
| P02 | core | Several comma-separated path patterns sharing variables | supported | `golden_gql::gq_14_intersection_of_two_patterns_and_scoped_filters`, `golden_gql_v2::multi_variable_joins` | Intermediate results are capped (`JOIN_ROW_BUDGET`, typed `GqlError::Eval`). |
| P03 | core | Cyclic patterns (a variable closing a cycle) | supported | `golden_gql_v2::multi_variable_joins` | The triangle query is in that test. |
| X02 | G002 | Default `DIFFERENT EDGES` match mode (an edge is used at most once per match) | unsupported | `conformance_matrix::edges_may_repeat_within_a_pattern_unlike_different_edges_match_mode` | Edges may repeat inside one match; there is no `REPEATABLE ELEMENTS` / `DIFFERENT EDGES` keyword either (G003). |

### Filtering and values

| Row | ISO ID | Feature | Status | Tests | Notes |
|---|---|---|---|---|---|
| W01 | core | `WHERE` as a conjunction of `var.col <op> literal`, op in `=`, `<>`, `<`, `<=`, `>`, `>=` | supported | `golden_gql::gq_01_to_06_labels_and_predicates`, `golden_gql_v2::ordered_predicates`, `fuzz_differential::differential_random_queries_match_the_naive_evaluator` | A null or incomparable pair never matches (also for `<>`). Filters are emitted before the hop that leaves their variable (`golden_gql::filter_before_expand_is_mechanical`). |
| W02 | core | `IS NULL`, `IS NOT NULL` on properties | supported | `golden_gql::gq_01_to_06_labels_and_predicates` | A missing property is NULL. |
| W03 | core | `OR`, `NOT`, `XOR`, parentheses in `WHERE` | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | Rewrite as `UNION` of branches for `OR`. The parse error for `NOT` is mis-worded (it reads `NOT` as a variable); position is right. |
| W04 | core | Value expressions: arithmetic, property-vs-property comparison, functions | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | Right-hand sides are literals only. |
| W05 | unverified ID | `IN`, `BETWEEN`, `STARTS WITH`, string predicates | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | |
| W06 | unverified ID | Query parameters `$x` | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | The lexer rejects `$`. |
| W07 | unverified ID | `EXISTS { .. }` / `COUNT { .. }` subqueries | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | |
| L01 | core | Literals: boolean, integer, float, string (single or double quoted) | partial | `golden_gql::gq_01_to_06_labels_and_predicates`, `golden_gql_v2::ordered_predicates` | No temporal, list, record, byte-string or hex literals; no negative-number syntax beyond a leading `-`. Overflowing literals are errors, not panics (`fuzz_parser::parser_pathological_inputs`). |
| T03 | n/a (extension) | `!=` as a second spelling of `<>` | extension | `conformance_matrix::both_not_equal_spellings_agree` | GQL has `<>` only. |

### Result shaping

| Row | ISO ID | Feature | Status | Tests | Notes |
|---|---|---|---|---|---|
| R01 | core | `RETURN var`, `RETURN var.col` (several items allowed) | supported | `golden_gql::gq_20_gather_project_limit`, `golden_gql_v2::multi_variable_joins` | |
| R02 | core | `RETURN *`, `AS` aliases | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | Result columns are named after the property. |
| R03 | unverified ID | Aggregates `COUNT`, `SUM`, `AVG`, `MIN`, `MAX` with implicit grouping on the other items | supported | `golden_gql_v2::aggregates_and_grouping`, `fuzz_differential::differential_random_queries_match_the_naive_evaluator` | Empty-input aggregates yield NULL cells (documented design choice; the fuzzer skips them). |
| R04 | unverified ID | `COUNT(*)`, `COUNT(DISTINCT ..)`, other aggregates, explicit `GROUP BY` | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | |
| R05 | core | `LIMIT n` | supported | `golden_gql::gq_20_gather_project_limit`, `fuzz_differential::differential_random_queries_match_the_naive_evaluator` | Without `ORDER BY` the order of rows is the engine's (sorted by vertex id), which no GQL program may rely on. |
| R06 | core | `ORDER BY` | in progress: modifiers | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | Refused at `ORDER` today. |
| R07 | core | `OFFSET` / `SKIP` | in progress: modifiers | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | |
| R08 | core | `RETURN DISTINCT` | in progress: modifiers | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | Results are already sets, so `DISTINCT` would be a no-op in most shapes (see section "Set semantics"). |
| S01 | core | `UNION` (distinct) of queries | supported | `golden_gql_v2::gq_15_union` | Every branch is a set-valued `MATCH .. RETURN x`; only the last may shape the result. No `UNION` of joins. |
| S02 | core | `UNION ALL`, `EXCEPT`, `INTERSECT`, `OTHERWISE` | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | |
| S03 | core | `OPTIONAL MATCH` | supported | `golden_gql_v2::optional_match` | Not combinable with hyperedge constraints (`golden_gql::what_is_still_refused_has_a_reason`). |

### Statement composition, data modification, session

| Row | ISO ID | Feature | Status | Tests | Notes |
|---|---|---|---|---|---|
| C01 | n/a (extension) | `.. WITH v.col MATCH (v)-..` as the `Gather -> Collect` bridge | extension | `golden_gql_v2::gq_23_collect_bridge`, `golden_gql::gq_20_gather_project_limit` | `WITH` is openCypher spelling; GQL composes with `NEXT`. Single-variable only. |
| C02 | n/a (openCypher) | General `WITH` projection (several variables, expressions, aliases) | in progress: projection | `golden_gql_v2::gq_23_collect_bridge` | The test proves only the existing bridge. |
| C03 | unverified ID | `NEXT`, `LET`, `FILTER`, `FOR` statements | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | |
| M01 | unverified ID | Data modification: `INSERT`, `SET`, `REMOVE`, `DELETE` (and openCypher `CREATE`) | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | By design: this is a read-only layer over a snapshot; mutation is `Database::write` / `commit`. |
| M02 | unverified ID | `USE <graph>`, catalog, schema, session and transaction statements | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | One graph per snapshot; no catalog. |
| T01 | core | Keywords are case-insensitive | supported | `conformance_matrix::keywords_are_case_insensitive_names_are_not` | Names (labels, relations, columns) are case sensitive. |
| T02 | core | Statement terminator `;`, comments | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | `;` and `-- comment` are both refused at their position. |

### Extensions with no GQL counterpart, and kernels

| Row | ISO ID | Feature | Status | Tests | Notes |
|---|---|---|---|---|---|
| K01 | n/a (extension) | `CALL triangle_count / degree_stats / degree_summary / connected_components / pagerank / bfs (rel, ..)` | extension | `golden_gql_v2::gq_22_analytics_kernels`, `golden_gql_v2::gq_24_relational_seed_for_a_graphblas_kernel` | GQL's `CALL` invokes procedures; these are fixed named kernels. `bfs` seeds from a preceding `MATCH`. |
| K02 | n/a (extension) | `CALL` for sssp and the hypergraph kernels (`hyperdegree`, `s_components`, clustering) | in progress: kernels | `golden_gql_v2::gq_22_analytics_kernels` | The test proves the kernels that exist. |
| Z01 | n/a (extension) | Statistics-based planner; filter-before-expand enforced by `verify_scopes` | extension | `golden_gql_v2::planner_reorders_by_statistics_and_keeps_filter_before_expand`, `golden_gql::filter_before_expand_is_mechanical` | Not a language feature; recorded because plans are observable (`Compiled::explain`). |

## Set semantics: the largest semantic difference

GQL (like SQL and openCypher) works on bags of bindings: a node reached by two different
edges appears twice unless `DISTINCT` is written. Every query here returns a **set**:
duplicates are removed everywhere (vertex sets, binding tables, aggregates group over
de-duplicated matches). `conformance_matrix::results_are_sets_not_bags` pins this: carol is
reached by two `knows` edges and is returned once, and `COUNT(b)` is 1. A GQL program whose
answer depends on multiplicity (`COUNT` of paths, `SUM` over duplicates) will get different
numbers; this is a deliberate consequence of D-27's set-valued execution model, not a bug.
The same model is why there is no `DISTINCT` yet (row R08).

## openCypher versus GQL: the differences that matter here

`nodus-gql` borrows from both without being either. A user coming from one should know:

| Topic | openCypher | GQL | `nodus-gql` |
|---|---|---|---|
| Variable-length hops | `*1..3` | `{1,3}`, `+`, `?` | `*1..3` (openCypher spelling), no `{..}` |
| Query composition | `WITH` | `NEXT`, `LET`, `FILTER` | single-variable `WITH` bridge only |
| Any-direction edge | `-[]-` | `-[]-` any direction, `~[]~` undirected | refused (every relation is directed) |
| Match mode | relationship uniqueness within a `MATCH` | default `DIFFERENT EDGES`, optional `REPEATABLE ELEMENTS` | edges may repeat (row X02) |
| Path modes | only the trail-like default | `WALK`, `TRAIL`, `SIMPLE`, `ACYCLIC`, shortest prefixes | WALK only, implicit |
| Labels | one or more labels, `:A:B`; label OR only on relationship types (historically) | label expressions `A/B`, `A&B`, `!A`, `%` | exactly one label per node pattern, a relation list per hop |
| Grouping | implicit by the non-aggregate items | explicit `GROUP BY` is available | implicit, as openCypher |
| Result multiplicity | bag | bag | set |
| Not equal | `<>` | `<>` | `<>` and `!=` |
| Mutation | `CREATE`, `MERGE`, `SET`, `DELETE` | `INSERT`, `SET`, `REMOVE`, `DELETE` | none (read-only) |
| Set operators | `UNION [ALL]` | `UNION`, `EXCEPT`, `INTERSECT`, `OTHERWISE` with `ALL`/`DISTINCT` | `UNION` (distinct) only |
| Hyperedges | none | none | role-typed hyperedge patterns and co-membership (extension) |
| Null in comparisons | three-valued | three-valued | a null or incomparable pair never matches; there is no `NOT`, so no way to observe the third value |

The table is from the authors' knowledge of the two languages, not from the standards; where
it matters, the behaviour column for `nodus-gql` is what the cited tests assert.

## Verification infrastructure (what keeps this honest)

Besides the matrix test above:

* **Differential fuzzer**, `tests/fuzz_differential.rs` (+ `tests/fuzz_common/mod.rs`): a
  grammar-based generator draws queries over the golden fixture (single patterns, hops with
  every `*` form, both directions and relation alternatives, second patterns on the terminal
  variable, 1 to 3 branch `UNION`s with `COUNT`/`LIMIT` shapes, two-variable binding tables,
  `SUM`/`MIN`/`MAX`/`AVG`) and compares `compile` + `execute` with a naive evaluator that reads
  only the fixture constants. Queries the oracle cannot decide (`=` between an integer column
  and a float literal, `<>` across types, aggregates over an empty set) are skipped and counted.
* **Parser robustness**, `tests/fuzz_parser.rs`: every prefix and suffix of a corpus of about 35
  queries, random mutants of them, token soup, random Unicode noise, and hand-made pathological
  inputs (overflowing literals, degenerate bounds, 200 000 parentheses, 20 000 hops). Nothing
  may panic, `parse` may only fail with `Syntax` or `Unsupported`, every `Syntax` position is
  inside the text and on a char boundary, and whatever compiles is also executed.
* **Determinism**, `tests/fuzz_determinism.rs`: the same text twice on one snapshot, once on an
  independently built identical database, and a compiled query run twice, give identical
  outputs or errors.
* **Seeds and bounds.** The master seed is `0x6e6f6475735f6771`; case `n` derives from it and
  `n`, so every failure message (`case n, master seed ..`) reproduces on its own. Default runs
  are 300 differential/determinism cases and about 3 000 parser mutants (a few seconds).
  `NODUS_FUZZ_CASES=<n>` and `NODUS_FUZZ_SEED=<decimal or 0x hex>` override them.
* **Long run** (`#[ignore]`d):

  ```text
  NODUS_FUZZ_CASES=200000 cargo test -p nodus-gql -p graphblas-sys --features graphblas-sys/system \
      --test fuzz_differential --test fuzz_parser --test fuzz_determinism -- --ignored
  ```

  (with the vendored GraphBLAS submodule present, the `-p graphblas-sys --features ..` part is
  not needed).

Extend the generator in `fuzz_common` whenever a lane adds a construct the oracle can decide;
that is the cheapest way to get a differential test for it.
