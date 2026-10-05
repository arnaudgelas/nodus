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
//! * `MATCH pattern {, pattern} [WHERE pred {AND pred}] RETURN item {, item} [LIMIT n]`
//! * node `(var:Label)`, both optional; hops `-[:r]->`, `<-[:r]-`, *ext* `[:r1|r2]`,
//!   `[:r*]`, `*n`, `*n..m`, `*n..`, `*..m` (default min 1). No `-[..]-` (undirected).
//! * *ext* predicates: `var.col = lit`, `<> lit` (or `!=`), `IS NULL`, `IS NOT NULL` --
//!   exactly the engine's four `Predicate` forms. `<`, `>`, ... are refused with a reason.
//! * hyperedge constraint (doc section 3): `(b) =[h:Type {role: a, role: b, role: ?}]=`;
//!   *ext* optional edge variable `h`, returnable as `h`, `COUNT(h)`, `h.role`.
//! * *ext* co-membership hop: `(a)=[:T {r1: a, r2: b} [USING MATRIX [BUDGET n]]]=(b)`.
//! * `RETURN var | var.col | COUNT(var)`, *ext* `LIMIT n`.
//!
//! ## Semantics worth knowing
//!
//! * Sets, not binding tables: only the pattern's **terminal** variable can be returned;
//!   several patterns must share that terminal variable (their sets are intersected).
//!   Anything needing a join is refused with [`GqlError::Unsupported`].
//! * Filter-before-expand is mechanical: see [`binder`] and [`verify_scopes`].
//! * A role variable of a hyperedge constraint denotes a vertex set; at most one may hold
//!   more than one vertex (it becomes `from_role` + `or_role`, the rest `and_role`).

#![forbid(unsafe_code)]

pub mod ast;
pub mod binder;
pub mod call;
pub mod join;
pub mod error;
pub mod lexer;
pub mod parser;
pub mod value;

pub use binder::{lower, verify_scopes, Compiled, Origin, Output};
pub use error::{GqlError, Result};
pub use parser::parse;

/// Parse and bind `text`.
pub fn compile(text: &str) -> Result<Compiled> {
    lower(&parse(text)?)
}

/// Parse, bind and run `text` against `snap`.
pub fn execute(snap: &nodus::Snapshot, text: &str) -> Result<Output> {
    compile(text)?.run(snap)
}
