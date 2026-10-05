//! # Data-modification statements
//!
//! The write half of the language: `INSERT`, `MERGE`, `SET`, `REMOVE`, `DELETE` /
//! `DETACH DELETE`, optionally preceded by a read prefix (`MATCH .. WHERE ..`) and followed by
//! a `RETURN`. Everything lowers onto the facade's [`nodus::WriteTxn`]; this module adds no
//! storage path and no engine type to the API.
//!
//! ```text
//! INSERT (a:Person {name: 'ivan', age: 31}), (b:Person {name: 'judy'}), (a)-[:knows]->(b)
//! INSERT =[m:meeting {organizer: a, attendee: b, attendee: c}]=      -- a, b, c bound by MATCH
//! MATCH (p:Person) WHERE p.age > 40 SET p.senior = true, p:Veteran
//! MATCH (a:Person)-[e:sent]->(b:Person) WHERE a.name = 'alice' DELETE e
//! MATCH (a)-[:knows]->(b) WHERE a.name = 'alice' DELETE (a)-[:knows]->(b)
//! MATCH (p:Person) WHERE p.name = 'bob' DETACH DELETE p
//! MATCH (p:Person) REMOVE p.city, p:Active
//! MERGE (t:Topic {name: 'graphs'}) RETURN t
//! ```
//!
//! ## Entry points
//!
//! * [`execute_write`]: takes the database's single writer, runs the statement and commits
//!   **atomically**; on any error the transaction is dropped and nothing is committed. Works
//!   unchanged on durable databases (the commit is the facade's WAL commit).
//! * [`execute_write_in`]: the explicit-transaction variant. Several statements, or
//!   statements mixed with direct `WriteTxn` calls, share one transaction; the caller commits.
//!   **If it returns an error the transaction may hold part of that statement's effects:
//!   abort (drop) it.** Static errors (unknown names, wrong kinds, unbound or deleted
//!   variables, unknown roles) are all found *before* the first mutation; data-dependent
//!   errors (a plain `DELETE` of a vertex that still has edges, an engine type conflict) are
//!   not.
//!
//! ## Binding semantics
//!
//! * The read prefix is evaluated **once, up front, on the committed snapshot** (which, since
//!   the writer is exclusive, is the transaction's starting state): a statement never sees
//!   its own writes through its `MATCH`, so `MATCH (p) INSERT (q)-[:knows]->(p)` cannot loop.
//!   In [`execute_write_in`] the `MATCH` also does not see *earlier uncommitted* writes of
//!   the same transaction.
//! * The rows are the read engine's rows: **set semantics**, the distinct projections of the
//!   match onto the variables the write clauses and `RETURN` use (all named variables when
//!   they use none). This is the language's set semantics, not Cypher's row multiplicity: two
//!   matches that agree on every used variable are one row.
//! * Clauses run in order, **each over every row** (a clause finishes before the next
//!   starts). Variables created by `INSERT` / `MERGE` extend the rows for later clauses.
//! * A variable bound to null (an unmatched `OPTIONAL MATCH`) is skipped by `SET`, `REMOVE`
//!   and `DELETE`, and is an error for `INSERT`.
//! * `INSERT` pattern nodes: a variable already bound is a *reference* (no labels or
//!   properties allowed; use `SET`), anything else creates a vertex per row. Edges of a
//!   structural relation are idempotent (a repeated edge is not counted); edges of an
//!   identified relation always mint a new `EdgeId`, `-[e:rel]->` binds it. A hyperedge is
//!   `=[h:Type {role: var, ..}]=` over bound vertex variables (a role may repeat).
//! * `MERGE` is deliberately narrow: **a lone node** `MERGE (v:Label {k: lit, ..})` (match every
//!   vertex with the labels and equal properties, else create one; several matches multiply the
//!   rows) or **one hop between two bound variables** `MERGE (a)-[:rel]->(b)`. Matching sees the
//!   committed snapshot plus vertices created earlier in the same statement, each re-verified
//!   against the transaction's current state; it does not see vertices created by earlier
//!   statements of an explicit transaction. No `ON CREATE` / `ON MATCH` (follow with `SET`).
//! * `DELETE v` refuses a vertex that still has an edge or hyperedge membership
//!   ([`GqlError::Eval`]) unless the same statement removed them; `DETACH DELETE v` removes
//!   them. Within a `DELETE` clause edges and hyperedges go before vertices. The incident-edge
//!   scan uses the committed snapshot plus this statement's own insertions, and confirms each
//!   candidate against the transaction.
//! * A deleted variable cannot be used by a later clause or the `RETURN` (a binding error).
//!
//! ## Explicitly unsupported (each is a [`GqlError::Unsupported`] with a test)
//!
//! `SET v = {..}` (replace all), `MERGE .. ON CREATE/ON MATCH`, `MERGE` of a hyperedge, of a path
//! longer than one hop, or with an edge variable, `SET`/`REMOVE` on an edge or hyperedge
//! variable (the engine has no edge properties), undirected edges, `|` or `*` on an inserted
//! edge, aggregates in the `RETURN` of a write, `h.role` in the `RETURN`, a `MATCH` whose
//! hyperedge constraint yields several independent vertex sets.
//!
//! Relations, hyper-relations and roles are **never created implicitly** (a typo must not
//! become schema): declare them on the [`nodus::WriteTxn`] first. Labels and property columns
//! are created on first use, as in the facade.

use nodus::{Database, EdgeId, Error, VertexId, WriteTxn};

use crate::binder::Cell;
use crate::error::{GqlError, Result};

pub mod ast;
mod check;
mod parse;
mod prefix;
mod run;

pub use ast::WriteStatement;
pub use parse::parse_write;

/// What a write statement changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WriteCounts {
    /// Vertices created.
    pub vertices_created: usize,
    /// Binary edges created (an edge already present in a structural relation is not counted).
    pub edges_created: usize,
    /// Hyperedges created.
    pub hyperedges_created: usize,
    /// Vertices deleted.
    pub vertices_deleted: usize,
    /// Binary edges deleted, including those removed by `DETACH DELETE` (for an identified
    /// relation, per `EdgeId` when explicitly deleted, and per distinct endpoint pair when
    /// cascaded).
    pub edges_deleted: usize,
    /// Hyperedges deleted.
    pub hyperedges_deleted: usize,
    /// Hyperedge memberships removed by `DETACH DELETE` of a member (the hyperedge stays).
    pub memberships_removed: usize,
    /// Labels added (a label already present is not counted).
    pub labels_added: usize,
    /// Labels removed.
    pub labels_removed: usize,
    /// Property values written (non-null).
    pub properties_set: usize,
    /// Property values cleared (a value that existed).
    pub properties_removed: usize,
}

/// Rows of a write statement's `RETURN`.
#[derive(Debug, Clone, PartialEq)]
pub struct WriteRows {
    /// Column names (`a`, `a.col`).
    pub columns: Vec<String>,
    /// One row per binding row, after every clause ran.
    pub rows: Vec<Vec<Cell>>,
}

/// The result of a write statement.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WriteOutput {
    /// What changed.
    pub counts: WriteCounts,
    /// Ids of the vertices created, in creation order.
    pub created_vertices: Vec<VertexId>,
    /// Ids of the identified edges created.
    pub created_edges: Vec<EdgeId>,
    /// Ids of the hyperedges created.
    pub created_hyperedges: Vec<EdgeId>,
    /// The `RETURN` rows, if the statement had a `RETURN`.
    pub rows: Option<WriteRows>,
}

/// Run `stmt` on `txn`, reading the `MATCH` prefix from `snap`.
fn run_statement(txn: &mut WriteTxn, snap: &nodus::Snapshot, stmt: &WriteStatement) -> Result<WriteOutput> {
    let prepared = stmt.prefix.as_ref().map(prefix::prepare).transpose()?;
    let kinds = prepared.as_ref().map(|p| p.kinds.clone()).unwrap_or_default();
    check::Checker::new(kinds, txn, snap).statement(stmt)?;
    let mut rows = match &prepared {
        Some(p) => prefix::read_rows(p, stmt, snap)?,
        None => vec![prefix::Env::new()],
    };
    let mut r = run::Run::new(txn, snap);
    for clause in &stmt.clauses {
        match clause {
            ast::WriteClause::Insert(ps) => r.insert(ps, &mut rows)?,
            ast::WriteClause::Merge(p) => rows = r.merge(p, rows)?,
            ast::WriteClause::Set(items) => r.set(items, &rows)?,
            ast::WriteClause::Remove(items) => r.remove(items, &rows)?,
            ast::WriteClause::Delete { detach, targets } => r.delete(*detach, targets, &rows)?,
        }
    }
    if !stmt.returns.is_empty() {
        let out = r.returns(&stmt.returns, &rows)?;
        r.out.rows = Some(out);
    }
    Ok(r.out)
}

/// Parse and run a data-modification statement in its own transaction and commit it
/// atomically. On any error nothing is committed. Blocks while another writer is open (like
/// [`Database::write`]); a read-only database or a forked child is an
/// [`GqlError::Engine`] error, not a panic.
pub fn execute_write(db: &Database, text: &str) -> Result<WriteOutput> {
    let stmt = parse_write(text)?;
    db.check_fork()?;
    if db.is_read_only() {
        return Err(GqlError::Engine(Error::ReadOnly));
    }
    let mut txn = db.write();
    let snap = db.try_snapshot()?;
    let out = run_statement(&mut txn, &snap, &stmt)?;
    txn.commit()?;
    Ok(out)
}

/// Parse and run a data-modification statement inside an existing transaction; the caller
/// commits or aborts. `db` supplies the committed snapshot the `MATCH` prefix reads (it must
/// be the database `txn` came from). If this returns an error, `txn` may contain part of the
/// statement: abort it. See the [module docs](self) for the binding semantics.
pub fn execute_write_in(db: &Database, txn: &mut WriteTxn, text: &str) -> Result<WriteOutput> {
    let stmt = parse_write(text)?;
    let snap = db.try_snapshot()?;
    run_statement(txn, &snap, &stmt)
}
