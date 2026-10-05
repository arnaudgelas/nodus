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
  exist** (`<file>::<fn>` is a `#[test]`, not `#[ignore]`d, in
  `crates/nodus-gql/tests/<file>.rs`);
* a `supported`, `partial` or `extension` row must name at least one test that actually runs
  the construct (the refusal table alone is not a proof);
* every `unsupported` / `partial` row keeps at least one case in the refusal tables of that
  test (read queries through `execute`, write statements through `execute_write` on a fresh
  fixture that must stay unchanged). Each case must keep failing with a typed `GqlError`:
  a syntax error positioned at the construct, or an `Unsupported` / `Bind` error whose message
  names it. A lane that implements one is forced to update this file;
* every example of the "Known gaps" table is executed and must still be refused;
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

**When a lane implements a construct**, the refusal test fails on purpose: change the row's
status, add the proof tests to the `Tests` cell, delete the case from `REFUSED` /
`WRITE_REFUSED` in `conformance_matrix.rs` (ideally replacing it with a positive check) and
move the example out of the "Known gaps" table. `in progress: <lane>` is still accepted for a
row whose lane is under way; no row uses it now.

Updated against `main` at commit `cd1e134` (the result-shaping, `WITH` / `UNION`, write,
kernel / ordered-pushdown, path and pattern lanes are all merged). Every row's status was
re-derived by running the construct against the engine, not copied from the lanes' docs.

## Matrix

Statuses, strictly: `supported` = parses and runs, and the cited tests (which pass) exercise it;
`partial` = a usable subset runs, the cited tests exercise that subset, and the refusal table
in `conformance_matrix.rs` pins what is still missing (the Notes say what); `extension` = runs,
has no GQL counterpart or uses another language's spelling; `unsupported` = refused with a typed
error. `in progress` is no longer used by any row.

### Patterns

| Row | ISO ID | Feature | Status | Tests | Notes |
|---|---|---|---|---|---|
| N01 | core | Vertex pattern with optional variable and one label, `(p:Person)` | supported | `golden_gql::gq_01_to_06_labels_and_predicates` | Unknown label is a typed engine error (`UnknownName("@label:X")`), not an empty result. Labels are case sensitive. |
| N02 | unverified ID | Label expressions: disjunction (pipe), `&`, `!`, parentheses, in node patterns, e.g. `(p:Person pipe Org)`, `(p:(A pipe B)&!C)` | supported | `golden_gql_patterns::label_expressions_are_set_algebra_over_label_columns`, `patterns_compose::label_expression_with_shaping`, `patterns_compose::label_expression_in_a_union_branch` | Runs on the join evaluator; composes with shaping, `UNION` branches and `WITH` pipelines. Not allowed in the `MATCH` prefix of a write statement (row M08) or with a path variable (Q05). The `%` wildcard is row N04. |
| N03 | unverified ID | Inline property map in a `MATCH` pattern, `(p {name: 'x'})` | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | Use `WHERE p.name = 'x'`. (Property maps are accepted by `INSERT` and `MERGE`, rows M03 and M07.) |
| N04 | unverified ID | `%` wildcard label and openCypher `:A:B` label conjunction | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | Write `(p:A&B)` for the conjunction; there is no wildcard, drop the label instead. |
| E01 | unverified ID | Directed edge pattern `-[:r]->`, `<-[:r]-`, relation alternatives `[:a or b]` spelled `:a` pipe `b` | supported | `golden_gql::gq_07_to_13_traversal` | One bracketed relation list per hop. The pipe spelling is GQL's label disjunction applied to the relation name. Relations, not edge labels: one relation per edge. |
| E02 | G044 | Abbreviated edge patterns `->`, `<-` without brackets | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | Refused at the `->` with a syntax error. (`-->` and `--` are accepted, see E03 and E07.) |
| E03 | unverified ID | Any-direction edge `-[:r]-`, `--`, `<-[:r]->` (a union of both directions) | supported | `golden_gql_patterns::undirected_edges_match_the_oracle_and_the_golden_neighbourhoods`, `golden_gql_patterns::undirected_variable_length_hops_are_walks_with_either_direction_each_step`, `golden_gql_patterns::undirected_triangle_join` | Every relation in the engine is directed; "undirected" means either direction. GQL's tilde spelling `~[]~` is not recognised (lexer error). Works with `*` hops, edge variables on identified relations, shaping, `WITH`, `OPTIONAL MATCH`. Not with a path variable or in write prefixes. |
| E04 | unverified ID | Edge variable `-[e:sent]->`, `RETURN e`, `COUNT(e)` | partial | `golden_gql_v2::gq_21_edge_identity`, `golden_gql_patterns::undirected_edge_variables_bind_each_parallel_edge`, `golden_gql::what_is_still_refused_has_a_reason` | Needs an identified relation; one named relation and one hop only (no wildcard, no `*`); no edge properties (the engine has none). Parallel edges are distinct, as in GQL. |
| E05 | n/a (extension) | Role-typed hyperedge constraint `(x) =[h:T {role: v}]=`, `OR` alternatives, `?` unbound role | extension | `golden_gql::gq_16_role_intersection_hyperedge_pattern`, `golden_gql::doc_section_3_sale_example_alice_buyer_and_bob_seller`, `golden_gql_v2::gq_17_or_role` | GQL has no hyperedges. Cannot be shaped (R12) and refuses the pattern lane (`patterns_compose::hyperedge_constraints_still_refuse_the_pattern_lane`). |
| E06 | n/a (extension) | Co-membership hop `(a)=[:T {r1: a, r2: b} USING MATRIX BUDGET n]=(b)` | extension | `golden_gql::gq_18_19_comembership_and_guard` | The guarded form is a typed budget error. |
| E07 | n/a (extension) | Relation wildcards and expressions: `-[]->`, `-->`, `-[:!r]->`, `-[:!(r pipe s)]-`, `-[:r pipe !s]->` over the declared binary relations | extension | `golden_gql_patterns::relation_wildcards_and_negation_range_over_the_declared_binary_relations`, `golden_gql_patterns::relation_expression_directions_and_lengths` | Ranges over structural and identified binary relations, never hyperedges. No edge variable on a wildcard (E04). |
| Q01 | unverified ID | Variable-length hops spelled `*`, `*n`, `*n..m`, `*n..`, `*..m` | extension | `golden_gql::gq_07_to_13_traversal` | openCypher spelling, not GQL's. Default minimum is 1; `*0`, `*5..2` etc. are covered by the pathological-input fuzz test (no panic). |
| Q02 | G060, G061 | GQL quantifiers `{m,n}`, `{m,}`, `+`, `?` written directly on an edge, `-[:r]->{1,3}` | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | Use the `*` spelling (Q01) or a quantified group (Q07). Refused at the quantifier. |
| Q03 | core | Default reachability semantics are WALK | supported | `golden_gql::gq_07_to_13_traversal`, `fuzz_differential::differential_random_queries_match_the_naive_evaluator` | The oracle in `tests/common` uses explicit per-length frontier sets (walks); the fuzzer checks every `*` form against it. |
| Q04 | G010, G011, G012, G013 | Explicit path modes `WALK`, `TRAIL`, `SIMPLE`, `ACYCLIC` | partial | `golden_gql_paths::trail_acyclic_simple_unbounded`, `golden_gql_paths::trail_forbids_reusing_an_edge_in_either_direction`, `golden_gql_paths::walk_bounded_hops_repeat_vertices_and_edges` | Only with a path variable, `MATCH p = TRAIL (a)-[:r*]->(b)`; the GQL form without a variable is refused at the mode keyword. An unbounded `WALK` with no selector is refused (infinite on a cycle); results are bounded by `PathBudget` (typed error, `golden_gql_paths::budgets_are_typed_errors_not_truncation`). |
| Q05 | G004 | Path variables, `MATCH p = ..`, `RETURN p` | partial | `golden_gql_paths::golden_knows_chain_and_sent_cycle`, `golden_gql_paths::identified_relation_parallel_edges_are_distinct_paths`, `golden_gql_paths::queries_without_a_path_variable_are_unchanged` | A path query is exactly one `p = (..)..` pattern: no second pattern, no `OPTIONAL MATCH`, no `UNION`, no `WITH p`, no undirected/wildcard/label-expression/group hops, no hyperedge constraint. Path values are real values (`Cell::Path`), unlike the vertex sets elsewhere. |
| Q06 | G016, G017, G018, G019 | Path search prefixes `ANY SHORTEST`, `ALL SHORTEST`, `SHORTEST k`, `ANY k` | partial | `golden_gql_paths::shortest_selectors_on_walks`, `golden_gql_paths::selectors_compose_with_restrictors` | Need a path variable (refused at the keyword otherwise). `CALL bfs(..)` (K01) is the set-valued relative. |
| Q07 | unverified ID | Quantified parenthesised sub-paths `(a) ((x)-[:r]->(y)){1,3} (b)`; quantifiers `{n}`, `{n,}`, `{,m}`, `{n,m}`, `*`, `+`, `?`; inner `WHERE` | partial | `golden_gql_patterns::quantified_groups_reproduce_the_golden_variable_length_answers`, `golden_gql_patterns::quantified_groups_with_longer_bodies_constraints_and_neighbours`, `patterns_compose::quantified_group_with_shaping` | Group variables are local: they cannot be returned or referenced outside the group. No nested groups. Inner `WHERE` takes only `var.col <op> literal` / `IS [NOT] NULL` conjuncts. Not with a path variable. |
| Q08 | unverified ID | Path functions `length(p)`, `nodes(p)`, `edges(p)` in `RETURN`, `COUNT(p)`, grouping by `length(p)` | partial | `golden_gql_paths::path_functions_and_projections`, `golden_gql_paths::count_limit_and_grouping`, `golden_gql_paths::mixed_hops_labels_and_predicates` | No predicates on path functions (`WHERE length(p) > 1` is refused), no alias or `DISTINCT` next to them, no `ORDER BY` (R11). |
| P01 | core | Multi-hop chains `(a)-[:r]->(b)-[:s]->(c)` | supported | `golden_gql_v2::multi_variable_joins` | Runs on the binding-table evaluator unless it is a single set-valued chain. |
| P02 | core | Several comma-separated path patterns sharing variables | supported | `golden_gql::gq_14_intersection_of_two_patterns_and_scoped_filters`, `golden_gql_v2::multi_variable_joins` | Intermediate results are capped (`JOIN_ROW_BUDGET`, typed `GqlError::Eval`). |
| P03 | core | Cyclic patterns (a variable closing a cycle) | supported | `golden_gql_v2::multi_variable_joins` | The triangle query is in that test. |
| X02 | G002 | Default `DIFFERENT EDGES` match mode (an edge is used at most once per match) | unsupported | `conformance_matrix::edges_may_repeat_within_a_pattern_unlike_different_edges_match_mode` | Edges may repeat inside one match; there is no `REPEATABLE ELEMENTS` / `DIFFERENT EDGES` keyword either (G003). Only `TRAIL` (Q04) forbids repeats, and only along one path. |

### Filtering and values

| Row | ISO ID | Feature | Status | Tests | Notes |
|---|---|---|---|---|---|
| W01 | core | `WHERE` as a conjunction of `var.col <op> literal`, op in `=`, `<>`, `<`, `<=`, `>`, `>=` | supported | `golden_gql::gq_01_to_06_labels_and_predicates`, `golden_gql_v2::ordered_predicates`, `fuzz_differential::differential_random_queries_match_the_naive_evaluator` | A null or incomparable pair never matches (also for `<>`). Filters are emitted before the hop that leaves their variable (`golden_gql::filter_before_expand_is_mechanical`). Ordered forms lower to engine masks (Z02). |
| W02 | core | `IS NULL`, `IS NOT NULL` on properties | supported | `golden_gql::gq_01_to_06_labels_and_predicates` | A missing property is NULL. |
| W03 | core | `OR`, `NOT`, `XOR`, parentheses in `WHERE` (three-valued logic) | supported | `golden_gql_shape::null_propagation_and_three_valued_logic`, `golden_gql_shape::where_expressions_residual_and_engine_forms`, `golden_gql_shape::arithmetic_comparison_and_precedence` | Anything beyond the plain conjunction is evaluated as a residual expression filter over the rows (the result is then a table). Not allowed under `EXISTS { .. }` (W07), in a `WITH` stage's `WHERE`, in a write prefix, before `CALL` (K04), or with path patterns (R11). |
| W04 | core | Value expressions: arithmetic `+ - * / %`, unary minus, string concatenation (two vertical bars), property-vs-property comparison, scalar functions (`size`, `abs`, `lower`, `upper`, `trim`, `substring`, `coalesce`, `floor`, `ceil`, `round`, `tostring`, `tointeger`, `tofloat`) in `RETURN`, `WHERE`, `ORDER BY` | supported | `golden_gql_shape::arithmetic_comparison_and_precedence`, `golden_gql_shape::builtin_functions`, `golden_gql_shape::where_expressions_residual_and_engine_forms` | Division by zero is a typed `Eval` error. Plain `WHERE var.col <op> literal` conjuncts still go to the engine (W01). Same restrictions as W03. |
| W05 | unverified ID | `IN`, `BETWEEN`, `STARTS WITH`, `CONTAINS`, `LIKE` | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | Rewrite with `AND` of comparisons and, for `IN`, `OR`. |
| W06 | unverified ID | Query parameters `$x` | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | The lexer rejects `$`. |
| W07 | unverified ID | `[NOT] EXISTS { pattern [WHERE ..] }` pattern predicates (semi / anti-join), optional inner `MATCH`; correlated through every shared variable or uncorrelated | partial | `golden_gql_patterns::exists_is_a_semi_join_and_not_exists_an_anti_join`, `golden_gql_patterns::exists_correlates_through_every_shared_variable_and_may_be_uncorrelated`, `patterns_compose::exists_with_an_expression_conjunct_and_order_by` | Only as a top-level `AND` conjunct of the main `MATCH`'s `WHERE`: not under `OR`, `NOT (..)`, parentheses, in `RETURN`, in `OPTIONAL MATCH`'s `WHERE`, or in a `WITH` pipeline. Inner `WHERE` takes only `var.col <op> literal` / `IS [NOT] NULL` conjuncts. Not in write prefixes. `exists_is_a_top_level_conjunct_only` pins the restriction. |
| W08 | unverified ID | `COUNT { pattern }` subquery | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | Refused at the `{`. |
| V01 | core | `CASE` expressions | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | |
| V02 | unverified ID | List and record values `[1, 2]`, `{a: 1}`, list functions | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | The only list values are the engine's `nodes(p)` / `edges(p)` (Q08). |
| L01 | core | Literals: boolean, integer, float, string (single or double quoted) | partial | `golden_gql::gq_01_to_06_labels_and_predicates`, `golden_gql_v2::ordered_predicates` | No temporal, list, record, byte-string or hex literals. Overflowing literals are errors, not panics (`fuzz_parser::parser_pathological_inputs`). |
| T03 | n/a (extension) | `!=` as a second spelling of `<>` | extension | `conformance_matrix::both_not_equal_spellings_agree` | GQL has `<>` only. |

### Result shaping

| Row | ISO ID | Feature | Status | Tests | Notes |
|---|---|---|---|---|---|
| R01 | core | `RETURN var`, `RETURN var.col` (several items allowed) | supported | `golden_gql::gq_20_gather_project_limit`, `golden_gql_v2::multi_variable_joins` | |
| R02 | core | `AS` aliases on `RETURN` items, expressions as items | supported | `golden_gql_shape::aliases_and_default_column_names`, `golden_gql_shape::order_by_alias_expression_and_unreturned_variable` | Default column name is the item's text (`p.name`). Not with path functions (R11). |
| R09 | core | `RETURN *` | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | List the variables. |
| R03 | unverified ID | Aggregates `COUNT`, `SUM`, `AVG`, `MIN`, `MAX` with implicit grouping on the other items | supported | `golden_gql_v2::aggregates_and_grouping`, `golden_gql_shape::grouped_queries_with_aliases_and_ordering`, `fuzz_differential::differential_random_queries_match_the_naive_evaluator` | Empty-input aggregates yield NULL cells (documented design choice; the fuzzer skips them). Aggregates may be aliased and ordered by. |
| R04 | unverified ID | `COUNT(DISTINCT var)`, `COUNT(*)`, `COUNT(var.col)`, `COUNT(DISTINCT var.col)`, `COLLECT`, explicit `GROUP BY` | partial | `golden_gql_shape::count_distinct_equals_count_under_set_semantics` | Only `COUNT(DISTINCT var)` runs (it equals `COUNT(var)` under set semantics). The rest are refused: `COUNT(*)`, `COUNT(var.col)` and `COUNT(DISTINCT var.col)` with an `Unsupported` error, `COLLECT` as an unknown function, `GROUP BY` at its keyword. |
| R05 | core | `LIMIT n` | supported | `golden_gql::gq_20_gather_project_limit`, `golden_gql_shape::skip_offset_limit_interplay`, `fuzz_differential::differential_random_queries_match_the_naive_evaluator` | Without `ORDER BY` the order of rows is the engine's (sorted by vertex id), which no GQL program may rely on. |
| R06 | core | `ORDER BY expr [ASC or DESC] [NULLS FIRST or LAST]`, several keys, by alias, by an unreturned variable | supported | `golden_gql_shape::order_by_single_key_both_directions`, `golden_gql_shape::order_by_multi_key_with_ties`, `golden_gql_shape::nulls_ordering_rule`, `golden_gql_shape::order_by_over_a_join_and_optional_match` | Nulls are the greatest value. Not after a `WITH` stage, in `UNION` branches, with path patterns, hyperedge constraints or `CALL` (R11, R12, R13, S05, K04). |
| R07 | core | `SKIP n` and `OFFSET n` | partial | `golden_gql_shape::skip_offset_limit_interplay` | Written before `LIMIT`; `LIMIT n OFFSET m` and both keywords together are refused, as is a negative count. |
| R08 | core | `RETURN DISTINCT` | supported | `golden_gql_shape::distinct_is_explicit_and_results_are_sets` | Results are sets already, so it mainly matters for shaped (`ORDER BY`, expression) outputs. |
| R10 | unverified ID | Expressions over aggregates, `COUNT(p) + 1`, `SUM(x) / COUNT(x)` | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | Return the aggregate itself; compute the rest on the client. |
| R11 | core | Shaping (`ORDER BY`, `SKIP`, `DISTINCT`, aliases, expression `WHERE`) next to a path variable | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct`, `golden_gql_paths::refusals_say_what_and_why` | `COUNT(p)` and grouping by a start vertex do work (`golden_gql_paths::count_limit_and_grouping`). |
| R12 | core | Shaping next to a hyperedge role constraint | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | |
| R13 | core | `ORDER BY`, `DISTINCT` after a `WITH` stage | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | Put the ordering in a query without `WITH`. |
| S01 | core | `UNION` (distinct) of queries, branches may be joins, aggregates, `OPTIONAL MATCH`, hyperedge constraints | supported | `golden_gql_v2::gq_15_union`, `golden_gql_pipeline::union_of_joins`, `golden_gql_pipeline::union_over_aggregates_optionals_and_projections`, `golden_gql_pipeline::union_with_hyperedge_constraints` | Branches must agree in arity; only the last may carry `LIMIT` (S05). |
| S02 | core | `EXCEPT`, `INTERSECT`, `OTHERWISE` | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | |
| S04 | core | `UNION ALL` and `UNION DISTINCT` | partial | `golden_gql_pipeline::union_all_keeps_duplicates`, `golden_gql_pipeline::union_errors_say_why` | `UNION` and `UNION ALL` cannot be mixed in one query (refused). `UNION ALL` is the one place where a duplicate row survives. |
| S05 | core | Shaping (`ORDER BY`, `DISTINCT`, aliases, expressions) inside a `UNION` branch | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | A union result is a de-duplicated sorted set; only a trailing `LIMIT` on the last branch is allowed. |
| S03 | core | `OPTIONAL MATCH` | supported | `golden_gql_v2::optional_match`, `golden_gql_pipeline::optional_match_after_with`, `golden_gql_pipeline::optional_match_as_first_clause` | Not combinable with hyperedge constraints (`golden_gql::what_is_still_refused_has_a_reason`), path patterns (Q05) or `EXISTS` in its `WHERE` (W07). |

### Statement composition, data modification, session

| Row | ISO ID | Feature | Status | Tests | Notes |
|---|---|---|---|---|---|
| C01 | n/a (extension) | `.. WITH v.col MATCH (v)-..` as the `Gather -> Collect` bridge | extension | `golden_gql_v2::gq_23_collect_bridge`, `golden_gql::gq_20_gather_project_limit` | `WITH` is openCypher spelling; GQL composes with `NEXT`. |
| C02 | n/a (openCypher) | General `WITH` stages: several variables, `AS` renames, property projections, aggregation with grouping, `WHERE` on the result, `DISTINCT`, `LIMIT`, chained stages | extension | `golden_gql_pipeline::with_rename_and_filter`, `golden_gql_pipeline::chained_with_stages`, `golden_gql_pipeline::with_aggregation_then_match`, `golden_gql_pipeline::with_group_by_property_with_null_key` | Staged evaluator; the classic binder gets the first try. Limits are row C04. |
| C04 | n/a (openCypher) | `WITH *`, `WITH` with `ORDER BY` / `SKIP`, with arithmetic expressions, with `OR` or property-vs-property in its `WHERE` | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct`, `golden_gql_pipeline::what_the_pipeline_refuses_has_a_reason` | `WITH` items are `var`, `var.col`, aggregates, each optionally `AS`. |
| C05 | unverified ID | Several `MATCH` clauses in sequence, comma patterns across clauses | supported | `golden_gql_pipeline::multiple_match_clauses`, `golden_gql_pipeline::comma_patterns_compose_across_clauses` | Runs on the staged pipeline. |
| C03 | unverified ID | `NEXT`, `LET`, `FILTER`, `FOR` statements | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | |
| M01 | unverified ID | openCypher `CREATE` | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | Use `INSERT` (M03). |
| M02 | unverified ID | `USE <graph>`, catalog, schema, session and transaction statements | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | One graph per snapshot; no catalog. |
| M03 | unverified ID | `INSERT` of vertices (labels, property maps), structural and identified edges, hyperedges with roles; `INSERT .. RETURN var` | supported | `write_gql::insert_vertices_properties_labels_and_edges`, `write_gql::insert_identified_edges_parallel_and_bound`, `write_gql::insert_hyperedge_with_roles`, `write_gql::match_insert_runs_once_per_row_and_binds_references`, `conformance_matrix::formerly_refused_write_constructs_now_run_and_execute_stays_read_only` | Runs through `execute_write`, never `execute` (which refuses every write keyword). `RETURN` of variables only (M10). |
| M04 | unverified ID | `SET` of a property, a label, a property copy `a.x = b.y`, a merged map `+= {..}` | supported | `write_gql::set_properties_labels_copy_and_merge_map` | Values are literals, other properties or maps, not expressions (M10). |
| M05 | unverified ID | `REMOVE` of a property or a label | supported | `write_gql::remove_properties_and_labels` | |
| M06 | unverified ID | `DELETE` and `DETACH DELETE` of vertices, identified edges, structural edges by pattern, hyperedges | supported | `write_gql::delete_identified_edges_by_variable_and_by_pattern`, `write_gql::delete_structural_edges_by_pattern_forward_and_reverse`, `write_gql::detach_delete_cascades_over_every_relation`, `write_gql::plain_delete_refuses_a_vertex_with_edges_and_commits_nothing` | Plain `DELETE` of a vertex that still has edges is a typed error and commits nothing. A deleted unmatched `OPTIONAL` variable is skipped. |
| M07 | n/a (openCypher) | `MERGE` of a vertex or an edge between bound variables | partial | `write_gql::merge_node_matches_or_creates`, `write_gql::merge_edge_between_bound_variables_is_idempotent` | No `ON CREATE` / `ON MATCH`: a following `SET` runs for matched and created rows alike. |
| M08 | unverified ID | Write statements with a `MATCH` / `OPTIONAL MATCH` prefix (joins, edge variables, hyperedge patterns) | partial | `write_gql::match_insert_runs_once_per_row_and_binds_references`, `write_gql::delete_of_an_unmatched_optional_variable_is_skipped`, `patterns_compose::write_match_prefixes_refuse_the_pattern_lane` | The prefix cannot use the pattern lane (undirected or wildcard edges, label expressions, quantified groups, `EXISTS`), expression `WHERE`, `WITH` or `UNION`; `hyperedge_constraint_with_independent_sets_is_refused_as_rows` pins a hyperedge restriction. |
| M09 | n/a (extension) | Atomic statements and explicit transactions (Rust API `execute_write` / `execute_write_in`, not syntax); read-only databases refuse writes | extension | `write_gql::run_time_failure_mid_statement_rolls_everything_back`, `write_gql::explicit_transaction_shares_state_and_commits_once`, `write_gql::read_only_database_refuses_writes_with_an_error`, `write_gql::durable_database_commits_and_survives_reopen` | There is no `BEGIN` / `COMMIT` statement (M02). |
| M10 | unverified ID | Expression values in writes: `SET p.age = p.age + 1`, `INSERT .. RETURN expr` | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | Other write refusals (edge properties, `SET a = {..}`, multi-pattern `MERGE`) are pinned by `write_gql::unsupported_constructs_are_explicit`. |
| T01 | core | Keywords are case-insensitive | supported | `conformance_matrix::keywords_are_case_insensitive_names_are_not` | Names (labels, relations, columns) are case sensitive. |
| T02 | core | Statement terminator `;`, comments | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | `;`, `#` and `//` are refused at their position. Beware `-- comment`: `--` lexes as two minus signs, so `RETURN p -- c` parses as a subtraction and fails later as an unbound variable (a `Bind` error, no position). |

### Extensions with no GQL counterpart, and kernels

| Row | ISO ID | Feature | Status | Tests | Notes |
|---|---|---|---|---|---|
| K01 | n/a (extension) | `CALL triangle_count / degree_stats / degree_summary / connected_components / pagerank / bfs (rel, ..)` | extension | `golden_gql_v2::gq_22_analytics_kernels`, `golden_gql_v2::gq_24_relational_seed_for_a_graphblas_kernel`, `kernels_gql::pagerank_arguments_are_validated` | GQL's `CALL` invokes procedures; these are fixed named kernels. `bfs` seeds from a preceding `MATCH` that must yield exactly one vertex (else a typed `Eval` error). |
| K02 | n/a (extension) | `CALL sssp(rel, weight, seed [, target or source])` and the hypergraph kernels `hyperdegree`, `hyperedge_size`, `hyperdegree_summary`, `s_components`, `hyper_clustering`, `hyper_clustering_mean` | extension | `kernels_gql::sssp_matches_the_naive_evaluator_and_literal_answers`, `kernels_gql::hyperdegree_and_size_match_the_naive_evaluator_and_literal_answers`, `kernels_gql::s_components_match_the_naive_evaluator_on_both_sides`, `kernels_gql::hyper_clustering_matches_the_naive_evaluator`, `kernels_gql::sssp_refusals`, `kernels_gql::hyper_kernel_refusals` | Each is checked against a naive evaluator that reads only the fixture constants. Hypergraph kernels take no seed. |
| K03 | n/a (extension) | A kernel seeded by a `MATCH` that uses the pattern lane (`EXISTS`, undirected hops) | extension | `patterns_compose::exists_filtered_seed_of_a_kernel`, `patterns_compose::undirected_seed_of_a_kernel` | |
| K04 | n/a (extension) | Shaping or yielding kernel output: `CALL .. ORDER BY`, `YIELD`, `RETURN`; an expression `WHERE` before `CALL` | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct` | A kernel's table comes back as is (fixed column names). |
| K05 | n/a (extension) | Kernels the facade lacks (`louvain`, `betweenness`, ...) | unsupported | `conformance_matrix::refused_constructs_are_typed_errors_pointing_at_the_construct`, `kernels_gql::kernels_not_in_the_facade_are_explicitly_unsupported` | Typed `Unsupported` listing the known kernels. |
| Z01 | n/a (extension) | Statistics-based planner; filter-before-expand enforced by `verify_scopes` | extension | `golden_gql_v2::planner_reorders_by_statistics_and_keeps_filter_before_expand`, `golden_gql::filter_before_expand_is_mechanical` | Not a language feature; recorded because plans are observable (`Compiled::explain`). |
| Z02 | n/a (extension) | Ordered predicates (`<`, `<=`, `>`, `>=`) pushed down as engine masks instead of gather-and-intersect | extension | `kernels_gql::ordered_predicates_lower_to_engine_masks_not_gather_and_intersect`, `kernels_gql::ordered_predicates_agree_with_the_naive_evaluator_across_types` | An execution strategy, observable through `explain`. |

## Known gaps

Everything below is refused today, with a typed error. Each example is executed by
`conformance_matrix::known_gaps_are_still_refused`, which fails when one starts to work: then
move it to a matrix row. The list is the hand-verified result of running each construct against
the engine at the commit named above; it also repeats the refusals of the matrix rows. Cells
never contain a pipe character; examples prefixed `write: ` go through `execute_write`.

| Gap | Example | What is missing |
|---|---|---|
| GAP-01 | `MATCH (p:Person) RETURN p.name, CASE WHEN p.age > 30 THEN 1 ELSE 0 END` | `CASE` (V01) |
| GAP-02 | `MATCH (p:Person) WHERE p.age IN [1,2] RETURN p` | `IN` and list values (W05, V02) |
| GAP-03 | `MATCH (p:Person) RETURN [1,2]` | list and record values (V02) |
| GAP-04 | `MATCH (p:Person) WHERE p.name STARTS WITH 'a' RETURN p` | string predicates `STARTS WITH`, `ENDS WITH`, `CONTAINS`, `LIKE` (W05) |
| GAP-05 | `MATCH (p:Person) WHERE p.name CONTAINS 'a' RETURN p` | `CONTAINS` (W05) |
| GAP-06 | `MATCH (p:Person) WHERE p.age BETWEEN 1 AND 3 RETURN p` | `BETWEEN` (W05) |
| GAP-07 | `MATCH (p:Person) RETURN COUNT(*)` | `COUNT(*)`: write `COUNT(var)` (R04) |
| GAP-08 | `MATCH (p:Person) RETURN COUNT(p.city)` | `COUNT(var.col)` (R04) |
| GAP-09 | `MATCH (p:Person) RETURN COUNT(DISTINCT p.city)` | `COUNT(DISTINCT var.col)` (R04) |
| GAP-10 | `MATCH (p:Person) RETURN COLLECT(p.name)` | `COLLECT` and every other aggregate than the five (R04) |
| GAP-11 | `MATCH (p) RETURN p GROUP BY p.city` | explicit `GROUP BY` (R04) |
| GAP-12 | `MATCH (p:Person) RETURN COUNT(p) + 1` | expressions over aggregates (R10) |
| GAP-13 | `MATCH (p) RETURN *` | `RETURN *` (R09) |
| GAP-14 | `MATCH (p:Person) WITH * RETURN p` | `WITH *` (C04) |
| GAP-15 | `MATCH (p:Person) WITH p ORDER BY p.age LIMIT 3 RETURN p` | `ORDER BY` and `SKIP` in a `WITH` stage (C04) |
| GAP-16 | `MATCH (p:Person) WITH p.age + 1 AS x RETURN x` | expressions in `WITH` items (C04) |
| GAP-17 | `MATCH (p:Person) WITH p RETURN p.name AS n ORDER BY n` | shaping after a `WITH` stage (R13) |
| GAP-18 | `MATCH (p) WHERE EXISTS { (p)-[:knows]->() } OR p.age > 3 RETURN p` | `EXISTS` under `OR` (W07) |
| GAP-19 | `MATCH (p) WHERE NOT (EXISTS { (p)-[:knows]->() }) RETURN p` | `EXISTS` under `NOT (..)` or parentheses; write `NOT EXISTS { .. }` (W07) |
| GAP-20 | `MATCH (p:Person) WHERE EXISTS { (p)-[:knows]->() } WITH p RETURN p` | `EXISTS` in a `WITH` pipeline (W07) |
| GAP-21 | `MATCH (p:Person) WHERE EXISTS { (p)-[:knows]->(q) WHERE q.age > p.age } RETURN p` | non-literal conditions inside `EXISTS` (W07) |
| GAP-22 | `MATCH (p) WHERE COUNT { (p)-[:knows]->() } > 1 RETURN p` | `COUNT { .. }` subqueries (W08) |
| GAP-23 | `MATCH (p:Person) RETURN p.name AS n ORDER BY n UNION MATCH (q:Org) RETURN q.name AS n` | shaping in `UNION` branches (S05) |
| GAP-24 | `MATCH (p:Person) RETURN p LIMIT 2 UNION MATCH (q:Org) RETURN q` | `LIMIT` on a non-last `UNION` branch (S05) |
| GAP-25 | `MATCH (p:Person) RETURN p.name UNION MATCH (o:Org) RETURN o.name UNION ALL MATCH (t:Topic) RETURN t.name` | mixing `UNION` and `UNION ALL` (S04) |
| GAP-26 | `MATCH (p) RETURN p EXCEPT MATCH (q) RETURN q` | `EXCEPT`, `INTERSECT`, `OTHERWISE` (S02) |
| GAP-27 | `MATCH q = (a)-[:knows]->(b) RETURN q ORDER BY length(q)` | shaping with a path pattern (R11) |
| GAP-28 | `MATCH p = (a)-[:knows]->(b) WHERE length(p) > 1 RETURN p` | predicates on path functions (Q08) |
| GAP-29 | `MATCH p = (a)-[:knows]->(b), (b)-[:knows]->(c) RETURN p` | a path pattern joined with other patterns (Q05) |
| GAP-30 | `MATCH p = (a)-[:knows*1..2]->(b) WITH p RETURN p` | `WITH p` of a path variable (Q05) |
| GAP-31 | `MATCH p = (a)-[:knows*1..2]->(b) RETURN p UNION MATCH p = (a)-[:knows*1..2]->(b) RETURN p` | `UNION` with path patterns (Q05) |
| GAP-32 | `MATCH p = (a)-[:knows*1..3]-(b) RETURN p` | path variable with an undirected hop, wildcard, label expression or group (Q05) |
| GAP-33 | `MATCH TRAIL (a)-[:knows*]->(b) RETURN b` | path mode without a path variable (Q04) |
| GAP-34 | `MATCH (b)=[h:Sale {buyer: b, seller: ?}]= RETURN b ORDER BY b.name` | shaping over hyperedge constraints (R12) |
| GAP-35 | `MATCH (p:Person {name: 'alice'}) RETURN p` | inline property maps in `MATCH` (N03) |
| GAP-36 | `MATCH (p:%) RETURN p` | `%` wildcard label (N04) |
| GAP-37 | `MATCH (p:Person:Org) RETURN p` | openCypher `:A:B` (N04) |
| GAP-38 | `MATCH (a)-[:knows]->{1,3}(b) RETURN b` | GQL quantifier directly on an edge (Q02) |
| GAP-39 | `MATCH (a) (((x)-[:knows]->(y)){1,2}){1,2} (b) RETURN b` | nested quantified groups (Q07) |
| GAP-40 | `MATCH (a)->(b) RETURN b` | abbreviated edge `->` (E02) |
| GAP-41 | `MATCH (a)~[:knows]~(b) RETURN b` | GQL tilde undirected edge spelling |
| GAP-42 | `MATCH (a:Person)-[e]->(b) RETURN e` | edge variable on a wildcard or a variable-length hop (E04) |
| GAP-43 | `MATCH (p:Person) WHERE p.age > $x RETURN p` | parameters (W06) |
| GAP-44 | `MATCH (p:Person) WHERE p.age = 0x10 RETURN p` | hex, temporal and byte-string literals (L01) |
| GAP-45 | `MATCH (p) RETURN p;` | statement terminator (T02) |
| GAP-46 | `MATCH (p) RETURN p // c` | comments (T02) |
| GAP-47 | `MATCH (p:Person) LET y = p.age RETURN y` | `LET`, `FILTER`, `NEXT`, `FOR` (C03) |
| GAP-48 | `CALL pagerank(knows) ORDER BY rank` | shaping or `YIELD` on kernel output (K04) |
| GAP-49 | `CALL louvain(knows)` | more kernels (K05) |
| GAP-50 | `write: CREATE (p:Person {name: 'x'})` | openCypher `CREATE` (M01) |
| GAP-51 | `write: MERGE (p:Person {name: 'zed'}) ON CREATE SET p.age = 1` | `MERGE .. ON CREATE / ON MATCH` (M07) |
| GAP-52 | `write: MATCH (p:Person) SET p.age = p.age + 1` | expression values in `SET` (M10) |
| GAP-53 | `write: MATCH (a:Person) WHERE EXISTS { (a)-[:knows]->() } SET a.x = 1` | the pattern lane in a write prefix (M08) |
| GAP-54 | `write: MATCH (a:Person) WITH a SET a.x = 1` | `WITH` before a write clause (M08) |

Not refused but different from GQL, worth knowing: results are sets (next section), and
`COUNT(DISTINCT p)` is accepted and equals `COUNT(p)`.

## Set semantics: the largest semantic difference

GQL (like SQL and openCypher) works on bags of bindings: a node reached by two different
edges appears twice unless `DISTINCT` is written. Every query here returns a **set**:
duplicates are removed everywhere (vertex sets, binding tables, aggregates group over
de-duplicated matches). `conformance_matrix::results_are_sets_not_bags` pins this: carol is
reached by two `knows` edges and is returned once, and `COUNT(b)` is 1. A GQL program whose
answer depends on multiplicity (`COUNT` of paths, `SUM` over duplicates) will get different
numbers; this is a deliberate consequence of D-27's set-valued execution model, not a bug.
`RETURN DISTINCT` (row R08) is therefore only a no-op or a cosmetic keyword on unshaped results;
`UNION ALL` (row S04) is the one construct that keeps a duplicate row.

## openCypher versus GQL: the differences that matter here

`nodus-gql` borrows from both without being either. A user coming from one should know:

| Topic | openCypher | GQL | `nodus-gql` |
|---|---|---|---|
| Variable-length hops | `*1..3` | `{1,3}`, `+`, `?` | `*1..3` (openCypher spelling) on edges; `{m,n}`, `+`, `*`, `?` only on parenthesised groups (rows Q02, Q07) |
| Query composition | `WITH` | `NEXT`, `LET`, `FILTER` | general `WITH` (aliases, aggregation, `WHERE`, `DISTINCT`, `LIMIT`; no `ORDER BY`, no `*`), repeated `MATCH`; no `NEXT` / `LET` / `FILTER` (rows C02, C04, C03) |
| Any-direction edge | `-[]-` | `-[]-` any direction, `~[]~` undirected | `-[:r]-`, `--`, `<-[:r]->` all mean either direction; no tilde spelling (row E03) |
| Match mode | relationship uniqueness within a `MATCH` | default `DIFFERENT EDGES`, optional `REPEATABLE ELEMENTS` | edges may repeat (row X02); `TRAIL` forbids repeats along one path |
| Path modes | only the trail-like default | `WALK`, `TRAIL`, `SIMPLE`, `ACYCLIC`, shortest prefixes | all four modes and the `ANY` / `ALL SHORTEST` / `SHORTEST k` / `ANY k` selectors, but only with a path variable (rows Q04 to Q06) |
| Labels | one or more labels, `:A:B`; label OR only on relationship types (historically) | label expressions `A/B`, `A&B`, `!A`, `%` | expressions with pipe, `&`, `!`, parentheses on nodes; no `%`, no `:A:B` (rows N02, N04) |
| Grouping | implicit by the non-aggregate items | explicit `GROUP BY` is available | implicit, as openCypher |
| Result multiplicity | bag | bag | set (`UNION ALL` aside) |
| Not equal | `<>` | `<>` | `<>` and `!=` |
| Mutation | `CREATE`, `MERGE`, `SET`, `DELETE` | `INSERT`, `SET`, `REMOVE`, `DELETE` | `INSERT`, `SET`, `REMOVE`, `DELETE` / `DETACH DELETE`, `MERGE` (no `ON CREATE`), through `execute_write`; no `CREATE` (rows M01, M03 to M09) |
| Set operators | `UNION [ALL]` | `UNION`, `EXCEPT`, `INTERSECT`, `OTHERWISE` with `ALL`/`DISTINCT` | `UNION [ALL or DISTINCT]`, not mixed in one query (rows S01, S04, S02) |
| Hyperedges | none | none | role-typed hyperedge patterns and co-membership (extension) |
| Null in comparisons | three-valued | three-valued | three-valued in expression `WHERE` / `RETURN` (`NOT`, `OR`, `XOR`); in a plain `var.col <op> literal` conjunct a null never matches (rows W01, W03) |
| Pattern predicates | `EXISTS { .. }` | `EXISTS { .. }` | `[NOT] EXISTS { .. }` as a top-level `AND` conjunct only (row W07) |

The table is from the authors' knowledge of the two languages, not from the standards; where
it matters, the behaviour column for `nodus-gql` is what the cited tests assert.

## Verification infrastructure (what keeps this honest)

Besides the matrix test above (which also holds the positive `formerly_refused_*` checks, whose
expected answers are derived by hand from the fixture constants), the lanes brought their own
oracle-backed suites, all part of `cargo test -p nodus-gql`: `golden_gql_shape.rs` (shaping,
against `common/shape_oracle.rs`), `golden_gql_pipeline.rs` (`WITH` / `UNION`, against
`common/staged.rs`), `golden_gql_paths.rs` (modes and selectors, against
`common/paths_oracle.rs`), `golden_gql_patterns.rs` and `patterns_compose.rs` (pattern lane and
its composition), `write_gql.rs` (writes, against a plain-collections model), and
`kernels_gql.rs` (kernels and ordered pushdown, against naive evaluators). The fuzzers below
only generate the original read subset; the newer constructs have no random differential
coverage yet.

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
