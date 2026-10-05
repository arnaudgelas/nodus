# Ordered predicates: gather + Intersect (before) vs engine `FilterMask` (after)

Lane: GQL kernels. Harness: `crates/nodus-gql/tests/measure_ordered.rs` (ignored test).

```
GQL_MEASURE_N=200000 cargo test -p nodus-gql -p graphblas-sys --features graphblas-sys/system \
    --release --test measure_ordered -- --ignored --nocapture
```

Graph: 200 000 `Person` vertices, `age = i % 100`, one `knows` edge per vertex
(`i -> (7i+1) mod n`). Median of 7 runs of an already compiled query, release build,
Apple silicon laptop, in-memory database, one snapshot. Numbers are wall time of
`Compiled::run`, including the `COUNT` shaping.

| query | before (gather + Intersect) | after (`Predicate::Ge/Lt`) |
|---|---|---|
| `MATCH (a:Person) WHERE a.age >= 98 RETURN COUNT(a)` | 26.46 ms | 7.21 ms |
| `MATCH (a:Person)-[:knows]->(x) WHERE x.age < 2 RETURN COUNT(x)` | 32.57 ms | 13.29 ms |
| `MATCH (a:Person) WHERE a.age = 98 RETURN COUNT(a)` (equality, control) | 6.87 ms | 7.58 ms |

Second run after the change: 7.48 / 14.14 / 7.31 ms. The ordered form now costs what the
equality form costs (about 7 ms for the label scan plus mask over 200 000 rows); the old
path paid an extra `gather` of the whole vertex set (materialising `Row`s with a cloned
`Value` per vertex) plus building and intersecting an explicit id set. Speed-up 3.7x on the
selective single-variable query, 2.4x with a hop (where the hop itself is shared cost).

What changed: `nodus_algo::Predicate` gained `Lt/Le/Gt/Ge(Value)` (additive), compiled in
`CompiledPredicate` to typed `OrdI64/OrdF64/OrdStr` comparisons (one dispatch per mask,
not per row; other kinds fall back to `Predicate::matches`). The binder emits a normal
`FilterMask` at the variable's scope position. Semantics are unchanged: null and
incomparable pairs never match; `tests/ordered_predicate.rs` (nodus-algo) and
`tests/kernels_gql.rs` (nodus-gql) check the compiled and interpreted forms against an
independent reading of the rule and the naive evaluator.
