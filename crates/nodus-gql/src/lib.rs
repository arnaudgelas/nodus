//! # nodus-gql: the v2 text language (D-31)
//!
//! A GQL-flavoured *subset* (no conformance claim) plus the hyperedge pattern extension of
//! `docs/design/09-v2-language.md`, lowered onto the facade's owned query builder
//! ([`nodus::QuerySpec`]) and [`nodus::HyperEdgeQuery`]. It is a translation layer: every
//! construct compiles to an operator the engine already implements and tests, and the
//! language promises nothing the builder cannot do. No GraphBLAS type appears in this API.
//!
//! ```text
//! MATCH (a:Person)-[:knows*1..2]->(x), (x:Person)
//! WHERE a.name = 'alice' AND x.city = 'Zurich'
//! RETURN x
//! ```
//!
//! ## Grammar as implemented (differences from the doc sketch are marked *ext*)
//!
//! * `MATCH pattern {, pattern} [WHERE pred {AND pred}] {OPTIONAL MATCH pattern {, pattern}
//!   [WHERE ..]} RETURN item {, item} [LIMIT n]`, optionally `UNION`ed with further such
//!   queries, or `CALL kernel(args)` in place of `RETURN`.
//! * node `(var:Label)`, both optional; hops `-[:r]->`, `<-[:r]-`, *ext* `[:r1|r2]`,
//!   `[:r*]`, `*n`, `*n..m`, `*n..`, `*..m` (default min 1).
//!   *ext* edge variable `-[e:sent]->` binds edge identity (one relation, one hop).
//! * *ext* pattern lane (design doc section 7): undirected hops
//!   `-[:r]-`, `<-[:r]->`, `--`; relation wildcards and expressions `-[]->`, `-->`, `-[:!r]->`,
//!   `-[:!(r|s)]-`, `-[:r|!s]->` over the declared binary relations; label expressions
//!   `(n:A|B)`, `:A&B`, `:!A`, `:(A|B)&!C`; quantified groups `(a) ((x)-[:r]->(y)){1,3} (b)`
//!   (`{n}`, `{n,}`, `{n,m}`, `{,m}`, `*`, `+`, `?`, optional inner `WHERE`); pattern
//!   predicates `WHERE [NOT] EXISTS { [MATCH] pattern [WHERE ..] }` as semi / anti-joins. All
//!   run on the [`join`] evaluator.
//! * *ext* predicates: `var.col = lit`, `<> lit` (or `!=`), `< <= > >= lit`, `IS NULL`,
//!   `IS NOT NULL`. All are the engine's `Predicate` (the ordered forms are its additive
//!   `Lt/Le/Gt/Ge`), emitted as a `FilterMask` at the variable's scope position.
//! * hyperedge constraint (doc section 3): `(b) =[h:Type {role: a, role: b, role: ?}]=`;
//!   *ext* optional edge variable `h`, returnable as `h`, `COUNT(h)`, `h.role`; *ext*
//!   `OR` alternatives, `=[m:T {r1: a} OR {r2: d}]=` (a disjunction of role conjunctions,
//!   the `or_role` of the builder).
//! * *ext* co-membership hop: `(a)=[:T {r1: a, r2: b} [USING MATRIX [BUDGET n]]]=(b)`.
//! * *ext* staged pipelines ([`pipeline`]): `MATCH .. WITH v, v.col AS c, COUNT(x) AS n WHERE n > 1
//!   MATCH (v)-.. OPTIONAL MATCH .. RETURN ..`, any number of `MATCH` / `OPTIONAL MATCH` / `WITH`
//!   stages, and `UNION [ALL | DISTINCT]` over arbitrary branches (joins, aggregates,
//!   `OPTIONAL MATCH`, hyperedge constraints).
//! * *ext* `WITH v.col, ..` between two `MATCH`es: the D-28 `Gather` -> `Collect` bridge,
//!   `MATCH (p:Person) WHERE .. WITH p.name MATCH (p)-[:knows]->(x) RETURN x`.
//! * `RETURN var | var.col | COUNT(var) | SUM|AVG|MIN|MAX(var.col)`, *ext* `LIMIT n`;
//!   non-aggregate items are the grouping key.
//! * *ext* result shaping (see [`shape`] and [`expr`]): `RETURN [DISTINCT] expr [AS alias], ..
//!   [ORDER BY expr [ASC|DESC] [NULLS FIRST|LAST], ..] [SKIP|OFFSET n] [LIMIT m]`, with scalar
//!   expressions (arithmetic, `||`, comparison, `AND/OR/NOT`, `size/abs/lower/upper/coalesce/..`)
//!   in `RETURN`, `WHERE` and `ORDER BY`. Shaped queries yield an `Output::Table`; results stay
//!   sets, nulls are the greatest value, the default order is the unshaped one.
//! * *ext* `CALL triangle_count(rel) | degree_stats(rel) | degree_summary(rel) |
//!   connected_components(rel) | pagerank(rel [, damping, tol, iters]) | bfs(rel, seed_var)`
//!   (`bfs` takes its seed from a preceding `MATCH`, which must yield exactly one vertex).
//!   *ext* `CALL sssp(rel, weight_column, seed_var [, target|source])` (same seed rule), and the
//!   hypergraph kernels `hyperdegree | hyperedge_size | hyperdegree_summary |
//!   s_components(h, s, vertices|hyperedges [, budget]) | hyper_clustering |
//!   hyper_clustering_mean (h [, budget] [, role ..])`, see `call_hyper.rs`.
//!
//! * *ext* data modification (see [`mod@write`]): `INSERT`, `MERGE`, `SET`, `REMOVE`, `DELETE` /
//!   `DETACH DELETE`, optionally after a `MATCH` prefix, via [`execute_write`] /
//!   [`execute_write_in`].
//!
//! * *ext* path variables and modes: `MATCH p = [ANY SHORTEST | ALL SHORTEST | ANY k | SHORTEST k]
//!   [WALK | TRAIL | ACYCLIC | SIMPLE] (a)-[:r*]->(b) RETURN p, length(p), nodes(p), edges(p)`; see
//!   [`paths`].
//!
//! ## Semantics worth knowing
//!
//! * Set semantics throughout. A query whose pattern ends at one named terminal variable and
//!   returns only it (or its properties, or `COUNT` of it) is lowered to the engine's own
//!   set-valued chain. Anything else (several returned variables, a returned non-terminal
//!   variable, a cycle or shared join variable, edge variables, `OPTIONAL MATCH`, grouping,
//!   `SUM`/`AVG`/`MIN`/`MAX`) runs on the binding-table evaluator in [`join`]: matches are
//!   projected onto the returned variables and de-duplicated, and a statistics-based planner
//!   orders the work. Both paths apply a variable's filters when it is bound.
//! * Filter-before-expand is mechanical: see [`binder`] and [`verify_scopes`].
//! * A role variable of a hyperedge constraint denotes a vertex set; at most one per
//!   alternative may hold more than one vertex (it becomes `from_role` + `or_role`, the rest
//!   `and_role`).

#![forbid(unsafe_code)]

pub mod ast;
pub mod binder;
pub mod call;
pub(crate) mod call_hyper;
pub mod join;
pub mod error;
pub mod expr;
mod ext;
pub mod lexer;
pub mod parser;
mod parser_ext;
pub mod shape;
pub mod pipeline;
pub mod paths;
pub mod value;
pub mod write;

pub use binder::{lower, verify_scopes, Cell, Compiled, Origin, Output};
pub use error::{GqlError, Result};
pub use parser::parse;
pub use write::{execute_write, execute_write_in, parse_write, WriteCounts, WriteOutput, WriteStatement};
pub use paths::{Path, PathBudget, PathEdge};

/// Parse and bind `text`.
///
/// The classic binder gets the first try; a query it refuses (a syntax error or an
/// [`GqlError::Unsupported`]) is offered to the staged pipeline ([`pipeline`]): general `WITH`,
/// repeated `MATCH`, `UNION [ALL]` over joins. Binding errors are never retried.
pub fn compile(text: &str) -> Result<Compiled> {
    let parsed = parse(text);
    // Path patterns are handled by the classic path lowering only; the staged pipeline cannot
    // run them, so its fallback would just replace a precise refusal with a misleading error.
    let has_paths = parsed.as_ref().is_ok_and(|q| {
        q.patterns.iter().chain(q.unions.iter().flat_map(|u| &u.patterns)).any(|p| p.path.is_some())
    });
    // Likewise for a single query with pattern predicates (`EXISTS { .. }`): the pipeline has
    // none, and its refusal would hide the classic binder's reason. (A `UNION` is bound branch
    // by branch by the pipeline, which accepts an `EXISTS` branch the classic binder parsed.)
    let has_exists = parsed.as_ref().is_ok_and(|q| q.unions.is_empty() && !q.exists.is_empty());
    match parsed.and_then(|q| lower(&q)) {
        Ok(c) => Ok(c),
        Err(e @ (GqlError::Syntax { .. } | GqlError::Unsupported(_))) if !has_paths && !has_exists => {
            pipeline::compile_staged(text).map_err(|pe| parser::furthest(e, pe))
        }
        Err(e) => Err(e),
    }
}

/// Parse, bind and run `text` against `snap`.
pub fn execute(snap: &nodus::Snapshot, text: &str) -> Result<Output> {
    compile(text)?.run(snap)
}
