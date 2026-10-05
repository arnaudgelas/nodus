//! The staged row-pipeline evaluator: general `WITH`, repeated `MATCH` / `OPTIONAL MATCH`,
//! and `UNION [ALL | DISTINCT]` over arbitrary queries.
//!
//! The classic path ([`crate::binder`]) handles one `MATCH .. [OPTIONAL MATCH ..] RETURN ..`
//! (and the `WITH v.col MATCH (v)` set bridge). Everything else lands here. The classic path
//! always gets the first try, so no query that parsed and bound before changes meaning; only
//! queries the classic path refuses ([`GqlError::Syntax`] or [`GqlError::Unsupported`]) are
//! offered to the pipeline.
//!
//! # Model
//!
//! A query is a list of stages over a *row table*: every row binds each variable in scope to a
//! vertex, an edge, a scalar (an interned [`nodus::Value`] produced by a `WITH` alias, property
//! projection or aggregate) or null.
//!
//! * `MATCH` / `OPTIONAL MATCH` stages are lowered by [`crate::join`] with the variables that are
//!   already in scope bound (so the cost-based planner, filter-before-expand and the engine's
//!   neighbour / reach / co-membership operators are reused unchanged). A `WHERE` predicate on a
//!   variable the clause's patterns bind is a candidate filter of that variable; a predicate on
//!   a variable carried in from an earlier stage (or on a scalar) is a row filter. In an
//!   `OPTIONAL MATCH`, a row failing that filter keeps its outer bindings and binds the clause's
//!   new variables to null.
//! * `WITH` projects the rows onto its items (`v`, `v AS w`, `v.col AS c`, `COUNT(v) AS n`,
//!   `SUM|AVG|MIN|MAX(v.col) AS m`). Variables not listed are dropped; later stages see only the
//!   output names. Non-aggregate items are the grouping key. `WHERE` filters the output rows
//!   (it sees the output names), after `LIMIT`, as in Cypher.
//! * `RETURN` is the final projection, with the same item forms and the output shapes of the
//!   classic join evaluator (a lone vertex variable is [`Output::Vertices`], a lone `COUNT` is
//!   [`Output::Count`], anything else a [`Output::Table`]).
//!
//! # Set semantics
//!
//! As everywhere in this crate, matches are sets. Projection first de-duplicates the rows over
//! the *variables it mentions* and only then computes values and aggregates, so
//! `WITH o, COUNT(p) AS n` counts distinct `(o, p)` pairs. A `WITH` result is itself a set of
//! rows (de-duplicated, sorted by value) so `WITH p.city AS c` is the set of cities; carry the
//! vertex (`WITH p, p.city AS c`) to count per vertex. `RETURN` follows the classic join
//! evaluator exactly: one row per distinct bound tuple of the mentioned variables.
//!
//! # `UNION`
//!
//! Every branch is bound and run independently (classic path when it binds, otherwise the
//! pipeline), its [`Output`] is normalised to a table, and the tables are combined:
//! `UNION` / `UNION DISTINCT` de-duplicate and sort rows, `UNION ALL` concatenates (a bag).
//! Branches must have the same number of columns; column names come from the first branch.
//! A `LIMIT` on the last branch shapes the whole union (as in the classic union); `LIMIT` on
//! an earlier branch, mixing `UNION` with `UNION ALL`, and a branch returning several hyperedge
//! role variables are refused with a typed error.
//!
//! # Not supported (typed [`GqlError::Unsupported`])
//!
//! `WITH *`, `COUNT(*)`, a predicate whose right-hand side is a variable, a hyperedge
//! constraint pattern `(x) =[..]=` inside a multi-stage pipeline (it is a standalone query or
//! a `UNION` branch), mixed `UNION` / `UNION ALL`.

use std::collections::{BTreeMap, BTreeSet};

use nodus::{Predicate as EnginePredicate, Snapshot, Value, VertexId};

use crate::ast::*;
use crate::binder::{bind_err, literal_value, nodes_of, unsupported, Cell, Compiled, Origin, Output};
use crate::error::{GqlError, Result};
use crate::join::{self, aggregate, budget, key, Bind, Key, Row, StageBuilder, Staged};
use crate::parser::furthest;
use crate::value;

// --------------------------------------------------------------------------------------
// Syntax tree
// --------------------------------------------------------------------------------------

/// `UNION` flavour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnionKind {
    /// `UNION` / `UNION DISTINCT`: set union.
    Distinct,
    /// `UNION ALL`: concatenation.
    All,
}

/// A parsed query in the staged grammar.
#[derive(Debug)]
pub struct StagedQuery {
    /// The branches, in order (one for a query without `UNION`).
    pub branches: Vec<Branch>,
    /// How the branches combine.
    pub kind: UnionKind,
}

/// One branch: how the classic parser read it (if it could) and how the staged parser did.
#[derive(Debug)]
pub struct Branch {
    /// The classic reading, when the classic grammar accepts the branch.
    pub classic: Option<Query>,
    /// The staged reading.
    pub staged: Result<Part>,
}

/// `clause { clause } RETURN items [LIMIT n]`.
#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    /// The `MATCH` / `OPTIONAL MATCH` / `WITH` clauses, in order (the first is a `MATCH`).
    pub clauses: Vec<Clause>,
    /// The `RETURN` items.
    pub returns: Vec<Item>,
    /// Optional `LIMIT`.
    pub limit: Option<usize>,
}

/// A pipeline clause.
#[derive(Debug, Clone, PartialEq)]
pub enum Clause {
    /// `[OPTIONAL] MATCH patterns [WHERE ..]`.
    Match {
        /// Whether `OPTIONAL`.
        optional: bool,
        /// The comma-separated patterns.
        patterns: Vec<Pattern>,
        /// The `WHERE` conjunction.
        predicates: Vec<StagedPred>,
        /// Byte offset, for diagnostics.
        pos: usize,
    },
    /// `WITH ..`.
    With(With),
}

/// `WITH [DISTINCT] items [LIMIT n] [WHERE ..]`.
#[derive(Debug, Clone, PartialEq)]
pub struct With {
    /// The projection items.
    pub items: Vec<Item>,
    /// `DISTINCT` was written (a `WITH` result is a set anyway).
    pub distinct: bool,
    /// Optional `LIMIT`.
    pub limit: Option<usize>,
    /// The `WHERE` over the output names.
    pub predicates: Vec<StagedPred>,
    /// Byte offset, for diagnostics.
    pub pos: usize,
}

/// A projection expression.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// `var`
    Var(String),
    /// `var.column`
    Prop(String, String),
    /// `COUNT(var)`
    Count(String),
    /// `SUM|AVG|MIN|MAX(var.column)`, or over a scalar `SUM(alias)`.
    Agg(AggFn, String, Option<String>),
}

/// A projection item with its optional alias.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// The expression.
    pub expr: Expr,
    /// `AS alias`.
    pub alias: Option<String>,
    /// Byte offset, for diagnostics.
    pub pos: usize,
}

/// `var.column <cmp>` or, over a scalar, `alias <cmp>`.
#[derive(Debug, Clone, PartialEq)]
pub struct StagedPred {
    /// The variable or alias.
    pub var: String,
    /// The column, absent for a scalar.
    pub column: Option<String>,
    /// The comparison.
    pub cmp: Cmp,
    /// Byte offset, for diagnostics.
    pub pos: usize,
}

// --------------------------------------------------------------------------------------
// Lowering
// --------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Node,
    Edge,
    Scalar,
}

type Scope = BTreeMap<String, (usize, Kind)>;

#[derive(Debug, Clone)]
enum ItemKind {
    Var(usize),
    Prop(usize, String),
    Count(usize),
    Agg(AggFn, usize, Option<String>),
}

impl ItemKind {
    fn src(&self) -> usize {
        match self {
            ItemKind::Var(v) | ItemKind::Prop(v, _) | ItemKind::Count(v) | ItemKind::Agg(_, v, _) => *v,
        }
    }
    fn is_agg(&self) -> bool {
        matches!(self, ItemKind::Count(_) | ItemKind::Agg(..))
    }
}

#[derive(Debug, Clone)]
struct ItemPlan {
    kind: ItemKind,
    /// Output column / alias name.
    name: String,
    /// Kind of the output variable.
    out: Kind,
    /// The slot a `WITH` writes (unused by `RETURN`).
    dst: usize,
    /// Whether the item aggregates a scalar (a scalar has no identity, see [`project`]).
    scalar_agg: bool,
}

#[derive(Debug, Clone)]
struct RowPred {
    slot: usize,
    column: Option<String>,
    cmp: Cmp,
}

#[derive(Debug, Clone)]
enum Stage {
    Match { ci: usize, optional: bool, row_preds: Vec<RowPred>, bound_in: BTreeSet<usize>, new_vars: Vec<usize> },
    With { items: Vec<ItemPlan>, limit: Option<usize>, preds: Vec<RowPred>, scope: Vec<usize> },
}

/// A bound pipeline query (one branch).
#[derive(Debug, Clone)]
pub(crate) struct StagedPlan {
    prog: join::JoinProgram,
    nvars: usize,
    stages: Vec<Stage>,
    ret: Vec<ItemPlan>,
    ret_scope: Vec<usize>,
    limit: Option<usize>,
    has_optional: bool,
}

fn item_default_name(e: &Expr) -> String {
    match e {
        Expr::Var(v) => v.clone(),
        Expr::Prop(v, c) => format!("{v}.{c}"),
        Expr::Count(v) => format!("COUNT({v})"),
        Expr::Agg(f, v, Some(c)) => format!("{}({v}.{c})", format!("{f:?}").to_ascii_uppercase()),
        Expr::Agg(f, v, None) => format!("{}({v})", format!("{f:?}").to_ascii_uppercase()),
    }
}

fn lookup<'a>(scope: &'a Scope, v: &str) -> Result<&'a (usize, Kind)> {
    match scope.get(v) {
        Some(e) => Ok(e),
        None => bind_err(format!("unbound variable `{v}` (not in scope at this point of the pipeline)")),
    }
}

/// Resolve one projection item against `scope`. `with` items other than a bare variable need
/// an alias; `RETURN` items default to their text.
fn resolve_item(scope: &Scope, it: &Item, with: bool) -> Result<(ItemKind, String, Kind)> {
    let (kind, out) = match &it.expr {
        Expr::Var(v) => {
            let &(slot, k) = lookup(scope, v)?;
            (ItemKind::Var(slot), k)
        }
        Expr::Prop(v, c) => {
            let &(slot, k) = lookup(scope, v)?;
            match k {
                Kind::Node => {}
                Kind::Edge => return bind_err(format!("`{v}` is an edge variable: edges have no property store")),
                Kind::Scalar => return bind_err(format!("`{v}` is a scalar: it has no property `{c}`")),
            }
            (ItemKind::Prop(slot, c.clone()), Kind::Scalar)
        }
        Expr::Count(v) => (ItemKind::Count(lookup(scope, v)?.0), Kind::Scalar),
        Expr::Agg(f, v, col) => {
            let &(slot, k) = lookup(scope, v)?;
            match (k, col) {
                (Kind::Node, Some(_)) | (Kind::Scalar, None) => {}
                (Kind::Node, None) => {
                    return Err(GqlError::Syntax {
                        pos: it.pos,
                        message: format!("{f:?}({v}): `{v}` is a vertex; aggregates take var.column"),
                    })
                }
                (Kind::Edge, _) => return bind_err(format!("`{v}` is an edge variable: edges have no property store")),
                (Kind::Scalar, Some(c)) => return bind_err(format!("`{v}` is a scalar: it has no property `{c}`")),
            }
            (ItemKind::Agg(*f, slot, col.clone()), Kind::Scalar)
        }
    };
    let name = match (&it.alias, &it.expr) {
        (Some(a), _) => a.clone(),
        (None, Expr::Var(v)) => v.clone(),
        (None, e) if with => {
            return bind_err(format!("`{}` in WITH must be aliased (`AS name`)", item_default_name(e)));
        }
        (None, e) => item_default_name(e),
    };
    Ok((kind, name, out))
}

/// Whether `it` aggregates a scalar variable.
fn aggregates_scalar(scope: &Scope, it: &Item) -> bool {
    match &it.expr {
        Expr::Count(v) | Expr::Agg(_, v, _) => scope.get(v).is_some_and(|(_, k)| *k == Kind::Scalar),
        _ => false,
    }
}

fn resolve_pred(scope: &Scope, p: &StagedPred) -> Result<RowPred> {
    let &(slot, k) = lookup(scope, &p.var)?;
    match (k, &p.column) {
        (Kind::Node, Some(_)) | (Kind::Scalar, None) => {}
        (Kind::Node, None) => {
            return bind_err(format!("`{}` is a vertex: compare one of its properties (`{}.col`)", p.var, p.var))
        }
        (Kind::Edge, _) => return bind_err(format!("`{}` is an edge variable: edges have no property store", p.var)),
        (Kind::Scalar, Some(c)) => return bind_err(format!("`{}` is a scalar: it has no property `{c}`", p.var)),
    }
    Ok(RowPred { slot, column: p.column.clone(), cmp: p.cmp.clone() })
}

fn lower_part(part: &Part) -> Result<StagedPlan> {
    let mut b = StageBuilder::new();
    let mut scope: Scope = BTreeMap::new();
    let mut stages = Vec::new();
    let mut has_optional = false;
    let mut with_count = 0usize;
    for clause in &part.clauses {
        match clause {
            Clause::Match { optional, patterns, predicates, .. } => {
                has_optional |= *optional;
                // Names the patterns bind or mention.
                let mut pat_vars: BTreeSet<&str> = BTreeSet::new();
                for p in patterns {
                    for n in nodes_of(p) {
                        if let Some(v) = &n.var {
                            pat_vars.insert(v);
                        }
                    }
                    for h in &p.hops {
                        match h {
                            Hop::Edge { edge_var: Some(e), .. } => {
                                pat_vars.insert(e);
                            }
                            Hop::Hyper { edge_var: Some(e), .. } => {
                                pat_vars.insert(e);
                            }
                            Hop::Ext { edge: ExtEdge { edge_var: Some(e), .. }, .. } => {
                                pat_vars.insert(e);
                            }
                            _ => {}
                        }
                    }
                }
                for v in &pat_vars {
                    if scope.get(*v).is_some_and(|(_, k)| *k == Kind::Scalar) {
                        return bind_err(format!(
                            "`{v}` is a scalar (a WITH alias or aggregate) and cannot be a pattern variable"
                        ));
                    }
                }
                let mut clause_preds = Vec::new();
                let mut row_preds = Vec::new();
                for p in predicates {
                    if pat_vars.contains(p.var.as_str()) {
                        let Some(column) = &p.column else {
                            return bind_err(format!(
                                "`{}` is a vertex: compare one of its properties (`{}.col`)",
                                p.var, p.var
                            ));
                        };
                        clause_preds.push(Predicate {
                            var: p.var.clone(),
                            column: column.clone(),
                            cmp: p.cmp.clone(),
                            pos: p.pos,
                        });
                    } else {
                        row_preds.push(resolve_pred(&scope, p)?);
                    }
                }
                let visible: BTreeMap<String, usize> =
                    scope.iter().filter(|(_, (_, k))| *k != Kind::Scalar).map(|(n, (s, _))| (n.clone(), *s)).collect();
                let bound_in: BTreeSet<usize> = scope.values().map(|(s, _)| *s).collect();
                let info = b.clause(&visible, patterns, &clause_preds, *optional)?;
                let mut new_vars = Vec::new();
                for (name, id, is_edge) in info.new_vars {
                    new_vars.push(id);
                    scope.insert(name, (id, if is_edge { Kind::Edge } else { Kind::Node }));
                }
                stages.push(Stage::Match { ci: info.index, optional: *optional, row_preds, bound_in, new_vars });
            }
            Clause::With(w) => {
                with_count += 1;
                let mut items = Vec::new();
                let mut next: Scope = BTreeMap::new();
                for it in &w.items {
                    let (kind, name, out) = resolve_item(&scope, it, true)?;
                    if next.contains_key(&name) {
                        return bind_err(format!("WITH defines `{name}` twice"));
                    }
                    let dst = b.add_var(&format!("{name}#w{with_count}"), out == Kind::Edge);
                    next.insert(name.clone(), (dst, out));
                    items.push(ItemPlan { kind, name, out, dst, scalar_agg: aggregates_scalar(&scope, it) });
                }
                let preds = w.predicates.iter().map(|p| resolve_pred(&next, p)).collect::<Result<Vec<_>>>()?;
                let before: Vec<usize> = scope.values().map(|(s, _)| *s).collect();
                scope = next;
                stages.push(Stage::With { items, limit: w.limit, preds, scope: before });
            }
        }
    }
    let mut ret = Vec::new();
    for it in &part.returns {
        let (kind, name, out) = resolve_item(&scope, it, false)?;
        ret.push(ItemPlan { kind, name, out, dst: 0, scalar_agg: aggregates_scalar(&scope, it) });
    }
    let ret_scope: Vec<usize> = scope.values().map(|(s, _)| *s).collect();
    let nvars = b.var_count();
    Ok(StagedPlan { prog: b.finish(), nvars, stages, ret, ret_scope, limit: part.limit, has_optional })
}

// --------------------------------------------------------------------------------------
// Execution
// --------------------------------------------------------------------------------------

/// Interned scalar values, so a scalar fits in a `Copy` [`Bind`].
#[derive(Default)]
struct Interner {
    vals: Vec<Value>,
    idx: BTreeMap<Key, usize>,
}

impl Interner {
    fn bind(&mut self, v: Value) -> Bind {
        if v == Value::Null {
            return Bind::Null;
        }
        let k = key(&Cell::Value(v.clone()));
        if let Some(&i) = self.idx.get(&k) {
            return Bind::S(i);
        }
        self.vals.push(v);
        self.idx.insert(k, self.vals.len() - 1);
        Bind::S(self.vals.len() - 1)
    }

    fn bind_cell(&mut self, c: &Cell) -> Result<Bind> {
        Ok(match c {
            Cell::Vertex(v) => Bind::V(*v),
            Cell::Edge(e) => Bind::E(*e),
            Cell::Null => Bind::Null,
            Cell::Value(v) => self.bind(v.clone()),
            // Path values have no identity to carry through a row pipeline.
            Cell::Path(_) | Cell::List(_) | Cell::Step(_) => {
                return unsupported("path values cannot be carried through WITH / a staged pipeline")
            }
        })
    }
}

fn cell_of(snap: &Snapshot, ints: &Interner, b: Bind, col: Option<&str>) -> Result<Cell> {
    Ok(match (b, col) {
        (Bind::V(v), None) => Cell::Vertex(v),
        (Bind::E(e), None) => Cell::Edge(e),
        (Bind::S(i), None) => Cell::Value(ints.vals[i].clone()),
        (Bind::V(v), Some(c)) => match snap.get_property(v, c)? {
            Some(Value::Null) | None => Cell::Null,
            Some(x) => Cell::Value(x),
        },
        _ => Cell::Null,
    })
}

fn holds(snap: &Snapshot, ints: &Interner, row: &Row, p: &RowPred) -> Result<bool> {
    let val: Option<Value> = match (row[p.slot], &p.column) {
        (Bind::V(v), Some(c)) => snap.get_property(v, c)?.filter(|x| *x != Value::Null),
        (Bind::S(i), None) => Some(ints.vals[i].clone()),
        _ => None,
    };
    Ok(match &p.cmp {
        Cmp::Eq(l) => EnginePredicate::Eq(literal_value(l)).matches(val.as_ref()),
        Cmp::Ne(l) => EnginePredicate::Ne(literal_value(l)).matches(val.as_ref()),
        Cmp::IsNull => val.is_none(),
        Cmp::IsNotNull => val.is_some(),
        Cmp::Ord(op, l) => value::ord_holds(*op, val.as_ref(), &literal_value(l)),
    })
}

fn all_hold(snap: &Snapshot, ints: &Interner, row: &Row, preds: &[RowPred]) -> Result<bool> {
    for p in preds {
        if !holds(snap, ints, row, p)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn keys(cells: &[Cell]) -> Vec<Key> {
    cells.iter().map(key).collect()
}

/// Project `rows` onto `items`: distinct over the mentioned variables first, then values;
/// non-aggregate items group the aggregates. Output is sorted by value. With `dedupe`, equal
/// output rows collapse (a `WITH` result is a set).
///
/// A scalar has no identity (two vertices can carry the same `n`), so an aggregate over a
/// scalar (`SUM(n)`, `COUNT(n)`) is taken over the distinct rows of *every* variable in
/// `scope`, not just of the mentioned ones; otherwise equal scalars of different vertices
/// would collapse before they are summed.
fn project(
    snap: &Snapshot,
    ints: &Interner,
    rows: &[Row],
    items: &[ItemPlan],
    scope: &[usize],
    dedupe: bool,
) -> Result<Vec<Vec<Cell>>> {
    let mut refs: Vec<usize> = Vec::new();
    if items.iter().any(|i| i.scalar_agg) {
        refs.extend_from_slice(scope);
    }
    for it in items {
        let v = it.kind.src();
        if !refs.contains(&v) {
            refs.push(v);
        }
    }
    let pos = |v: usize| refs.iter().position(|x| *x == v).expect("referenced");
    let projected: BTreeSet<Vec<Bind>> = rows.iter().map(|r| refs.iter().map(|v| r[*v]).collect()).collect();
    let col_of = |k: &ItemKind| -> Option<String> {
        match k {
            ItemKind::Prop(_, c) => Some(c.clone()),
            _ => None,
        }
    };

    if !items.iter().any(|i| i.kind.is_agg()) {
        let mut out = Vec::new();
        for r in &projected {
            let mut cells = Vec::new();
            for it in items {
                cells.push(cell_of(snap, ints, r[pos(it.kind.src())], col_of(&it.kind).as_deref())?);
            }
            out.push(cells);
        }
        out.sort_by_cached_key(|c| keys(c));
        if dedupe {
            out.dedup_by(|a, b| keys(a) == keys(b));
        }
        return Ok(out);
    }

    struct Group {
        key_cells: Vec<Cell>,
        counts: Vec<usize>,
        vals: Vec<Vec<Value>>,
    }
    let mut groups: BTreeMap<Vec<Key>, Group> = BTreeMap::new();
    for r in &projected {
        let mut key_cells = Vec::new();
        for it in items {
            if !it.kind.is_agg() {
                key_cells.push(cell_of(snap, ints, r[pos(it.kind.src())], col_of(&it.kind).as_deref())?);
            }
        }
        let g = groups.entry(keys(&key_cells)).or_insert_with(|| Group {
            key_cells,
            counts: vec![0; items.len()],
            vals: vec![Vec::new(); items.len()],
        });
        for (i, it) in items.iter().enumerate() {
            match &it.kind {
                ItemKind::Count(v) => {
                    if matches!(r[pos(*v)], Bind::V(_) | Bind::E(_) | Bind::S(_)) {
                        g.counts[i] += 1;
                    }
                }
                ItemKind::Agg(_, v, col) => {
                    if let Cell::Value(x) = cell_of(snap, ints, r[pos(*v)], col.as_deref())? {
                        g.vals[i].push(x);
                    }
                }
                _ => {}
            }
        }
    }
    if groups.is_empty() && items.iter().all(|i| i.kind.is_agg()) {
        // An aggregate-only projection over no rows still has one (empty) group.
        groups.insert(
            Vec::new(),
            Group { key_cells: Vec::new(), counts: vec![0; items.len()], vals: vec![Vec::new(); items.len()] },
        );
    }
    let mut out = Vec::new();
    for g in groups.values() {
        let mut kc = g.key_cells.iter();
        let mut cells = Vec::new();
        for (i, it) in items.iter().enumerate() {
            cells.push(match &it.kind {
                ItemKind::Var(_) | ItemKind::Prop(..) => kc.next().expect("key cell").clone(),
                ItemKind::Count(_) => Cell::Value(Value::I64(g.counts[i] as i64)),
                ItemKind::Agg(f, _, _) => aggregate(*f, &g.vals[i])?,
            });
        }
        out.push(cells);
    }
    Ok(out)
}

impl StagedPlan {
    fn staged<'s>(&'s self, snap: &'s Snapshot) -> Result<Staged<'s>> {
        Staged::new(snap, &self.prog)
    }

    /// Run every stage; the rows after the last `WITH` / `MATCH`, and the scalar table.
    fn run_stages(&self, snap: &Snapshot) -> Result<(Vec<Row>, Interner)> {
        let st = self.staged(snap)?;
        let mut ints = Interner::default();
        let mut rows: Vec<Row> = vec![vec![Bind::Unbound; self.nvars]];
        for stage in &self.stages {
            match stage {
                Stage::Match { ci, optional, row_preds, bound_in, new_vars } => {
                    let mut pass = Vec::new();
                    let mut fail = Vec::new();
                    for r in rows {
                        if all_hold(snap, &ints, &r, row_preds)? {
                            pass.push(r);
                        } else {
                            fail.push(r);
                        }
                    }
                    let mut out = if pass.is_empty() { Vec::new() } else { st.run_clause(*ci, bound_in, pass)? };
                    if *optional {
                        for mut r in fail {
                            for v in new_vars {
                                r[*v] = Bind::Null;
                            }
                            out.push(r);
                        }
                    }
                    budget(out.len())?;
                    rows = out;
                }
                Stage::With { items, limit, preds, scope } => {
                    let cells = project(snap, &ints, &rows, items, scope, true)?;
                    let mut out: Vec<Row> = Vec::new();
                    for cs in cells.iter().take(limit.unwrap_or(usize::MAX)) {
                        let mut row = vec![Bind::Unbound; self.nvars];
                        for (it, c) in items.iter().zip(cs) {
                            row[it.dst] = ints.bind_cell(c)?;
                        }
                        out.push(row);
                    }
                    let mut kept = Vec::new();
                    for r in out {
                        if all_hold(snap, &ints, &r, preds)? {
                            kept.push(r);
                        }
                    }
                    budget(kept.len())?;
                    rows = kept;
                }
            }
        }
        Ok((rows, ints))
    }

    /// The final table (columns, rows) with `limit` applied when `apply_limit`.
    fn run_table(&self, snap: &Snapshot, apply_limit: bool) -> Result<(Vec<String>, Vec<Vec<Cell>>)> {
        let (rows, ints) = self.run_stages(snap)?;
        let mut out = project(snap, &ints, &rows, &self.ret, &self.ret_scope, false)?;
        if apply_limit {
            if let Some(n) = self.limit {
                out.truncate(n);
            }
        }
        Ok((self.ret.iter().map(|i| i.name.clone()).collect(), out))
    }

    fn run(&self, snap: &Snapshot) -> Result<Output> {
        let (rows, ints) = self.run_stages(snap)?;
        let cells = project(snap, &ints, &rows, &self.ret, &self.ret_scope, false)?;
        let columns: Vec<String> = self.ret.iter().map(|i| i.name.clone()).collect();
        let has_agg = self.ret.iter().any(|i| i.kind.is_agg());
        if !has_agg && !self.has_optional {
            if let [ItemPlan { kind: ItemKind::Var(_), out, .. }] = self.ret.as_slice() {
                if *out != Kind::Scalar {
                    let mut vs: Vec<VertexId> = Vec::new();
                    let mut es = Vec::new();
                    for r in &cells {
                        match r[0] {
                            Cell::Vertex(v) => vs.push(v),
                            Cell::Edge(e) => es.push(e),
                            _ => {}
                        }
                    }
                    if *out == Kind::Edge {
                        es.sort();
                        es.dedup();
                        es.truncate(self.limit.unwrap_or(usize::MAX));
                        return Ok(Output::Edges(es));
                    }
                    vs.sort();
                    vs.dedup();
                    vs.truncate(self.limit.unwrap_or(usize::MAX));
                    return Ok(Output::Vertices(vs));
                }
            }
        }
        if matches!(self.ret.as_slice(), [ItemPlan { kind: ItemKind::Count(_), .. }]) && cells.len() == 1 {
            if let Cell::Value(Value::I64(n)) = &cells[0][0] {
                return Ok(Output::Count(*n as usize));
            }
        }
        let mut rows = cells;
        rows.truncate(self.limit.unwrap_or(usize::MAX));
        Ok(Output::Table { columns, rows })
    }

    fn bound_after_stage(&self, stage: &Stage) -> Option<(usize, BTreeSet<usize>)> {
        match stage {
            Stage::Match { ci, bound_in, .. } => Some((*ci, bound_in.clone())),
            Stage::With { .. } => None,
        }
    }

    fn explain(&self, snap: &Snapshot) -> Result<String> {
        let st = self.staged(snap)?;
        let mut out = String::new();
        for stage in &self.stages {
            match stage {
                Stage::Match { ci, bound_in, row_preds, .. } => {
                    out.push_str(&st.explain_clause(*ci, bound_in)?);
                    if !row_preds.is_empty() {
                        out.push_str(&format!("  row filter x{}\n", row_preds.len()));
                    }
                }
                Stage::With { items, limit, preds, .. } => {
                    let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
                    out.push_str(&format!(
                        "with {}{}{}\n",
                        names.join(", "),
                        limit.map(|n| format!(" limit {n}")).unwrap_or_default(),
                        if preds.is_empty() { String::new() } else { format!(" where x{}", preds.len()) }
                    ));
                }
            }
        }
        let names: Vec<&str> = self.ret.iter().map(|i| i.name.as_str()).collect();
        out.push_str(&format!("return {}\n", names.join(", ")));
        Ok(out)
    }

    fn plan_origins(&self, snap: &Snapshot) -> Result<Vec<Origin>> {
        let st = self.staged(snap)?;
        let mut out = Vec::new();
        for stage in &self.stages {
            match self.bound_after_stage(stage) {
                Some((ci, bound)) => out.extend(st.plan_origins(ci, &bound)?),
                None => out.push(Origin::Shape),
            }
        }
        Ok(out)
    }
}

// --------------------------------------------------------------------------------------
// Union
// --------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum BranchRun {
    /// A branch the classic binder accepted; `names` are its `RETURN` item names.
    Classic { compiled: Compiled, query: Box<Query> },
    Staged(StagedPlan),
}

#[derive(Debug, Clone)]
pub(crate) struct UnionProgram {
    branches: Vec<BranchRun>,
    kind: UnionKind,
    limit: Option<usize>,
}

fn classic_name(r: &ReturnItem) -> String {
    match r {
        ReturnItem::Var(v) => v.clone(),
        ReturnItem::Prop(v, c) => format!("{v}.{c}"),
        ReturnItem::Count(v) => format!("COUNT({v})"),
        ReturnItem::Agg(f, v, c) => format!("{}({v}.{c})", format!("{f:?}").to_ascii_uppercase()),
        ReturnItem::PathFn(f, v) => format!("{}({v})", format!("{f:?}").to_ascii_lowercase()),
    }
}

/// A classic branch's [`Output`] as a table.
fn normalise(out: Output, q: &Query) -> Result<(Vec<String>, Vec<Vec<Cell>>)> {
    let names: Vec<String> = q.returns.iter().map(classic_name).collect();
    let first = || names.first().cloned().unwrap_or_default();
    Ok(match out {
        Output::Vertices(vs) => (vec![first()], vs.into_iter().map(|v| vec![Cell::Vertex(v)]).collect()),
        Output::Edges(es) => (vec![first()], es.into_iter().map(|e| vec![Cell::Edge(e)]).collect()),
        Output::Count(n) => (vec![first()], vec![vec![Cell::Value(Value::I64(n as i64))]]),
        Output::Table { columns, rows } => (columns, rows),
        Output::Rows { rows, .. } => {
            let mut out = Vec::new();
            for r in rows {
                let mut cells = Vec::new();
                for it in &q.returns {
                    cells.push(match it {
                        ReturnItem::Var(_) => Cell::Vertex(r.vertex),
                        ReturnItem::Prop(_, c) => match r.get(c) {
                            Some(Value::Null) | None => Cell::Null,
                            Some(x) => Cell::Value(x.clone()),
                        },
                        _ => Cell::Null,
                    });
                }
                out.push(cells);
            }
            (names, out)
        }
        Output::VertexSets(mut sets) => {
            if sets.len() != 1 {
                return unsupported(
                    "a UNION branch returning several role variables: a tuple of role variables is not a table \
                     (return one role variable, the hyperedge, or its members per branch)",
                );
            }
            let (_, vs) = sets.remove(0);
            (vec![first()], vs.into_iter().map(|v| vec![Cell::Vertex(v)]).collect())
        }
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    /// The only branch: keeps its own `LIMIT`.
    Only,
    /// Not the last of a union: may not carry `LIMIT`.
    Inner,
    /// The last of a union: its `LIMIT` shapes the whole union.
    Last,
}

const UNION_LIMIT: &str = "only the last UNION branch may carry LIMIT: it shapes the whole union";

/// Bind one branch: the classic binder first, the pipeline when the classic one refuses
/// ([`GqlError::Syntax`] / [`GqlError::Unsupported`]). Returns the branch and the `LIMIT` it
/// hands to the union.
fn lower_branch(b: Branch, role: Role) -> Result<(BranchRun, Option<usize>)> {
    let Branch { classic, staged } = b;
    let has_limit = match (&classic, &staged) {
        (Some(q), _) => q.limit.is_some(),
        (None, Ok(p)) => p.limit.is_some(),
        _ => false,
    };
    if role == Role::Inner && has_limit {
        return unsupported(UNION_LIMIT);
    }
    let take = role == Role::Last;
    let (part, perr) = match staged {
        Ok(p) => (Some(p), None),
        Err(e) => (None, Some(e)),
    };
    if let Some(mut q) = classic {
        let limit = if take { q.limit.take() } else { None };
        match crate::lower(&q) {
            Ok(c) => return Ok((BranchRun::Classic { compiled: c, query: Box::new(q) }, limit)),
            Err(e @ (GqlError::Syntax { .. } | GqlError::Unsupported(_))) => {
                if part.is_none() {
                    return Err(furthest(e, perr.expect("staged parse failed")));
                }
            }
            Err(e) => return Err(e),
        }
    }
    let Some(mut part) = part else { return Err(perr.expect("staged parse failed")) };
    let limit = if take { part.limit.take() } else { None };
    Ok((BranchRun::Staged(lower_part(&part)?), limit))
}

/// Bind a parsed staged query into a [`Compiled`] program.
pub(crate) fn lower_staged(mut q: StagedQuery) -> Result<Compiled> {
    if q.branches.len() == 1 {
        let (run, _) = lower_branch(q.branches.remove(0), Role::Only)?;
        return Ok(match run {
            BranchRun::Classic { compiled, .. } => compiled,
            BranchRun::Staged(plan) => Compiled::from_pipeline(PipelineProgram::Single(plan)),
        });
    }
    let n = q.branches.len();
    let mut branches = Vec::new();
    let mut limit = None;
    for (i, b) in q.branches.into_iter().enumerate() {
        let (run, l) = lower_branch(b, if i + 1 == n { Role::Last } else { Role::Inner })?;
        branches.push(run);
        if l.is_some() {
            limit = l;
        }
    }
    Ok(Compiled::from_pipeline(PipelineProgram::Union(UnionProgram { branches, kind: q.kind, limit })))
}

/// A lowered pipeline query.
#[derive(Debug, Clone)]
pub(crate) enum PipelineProgram {
    Single(StagedPlan),
    Union(UnionProgram),
}

impl BranchRun {
    fn table(&self, snap: &Snapshot) -> Result<(Vec<String>, Vec<Vec<Cell>>)> {
        match self {
            BranchRun::Classic { compiled, query } => normalise(compiled.run(snap)?, query),
            BranchRun::Staged(p) => p.run_table(snap, false),
        }
    }
}

impl PipelineProgram {
    pub(crate) fn run(&self, snap: &Snapshot) -> Result<Output> {
        match self {
            PipelineProgram::Single(p) => p.run(snap),
            PipelineProgram::Union(u) => {
                let mut columns: Option<Vec<String>> = None;
                let mut all: Vec<Vec<Cell>> = Vec::new();
                for (i, b) in u.branches.iter().enumerate() {
                    let (cols, rows) = b.table(snap)?;
                    match &columns {
                        None => columns = Some(cols),
                        Some(c) if c.len() == cols.len() => {}
                        Some(c) => {
                            return bind_err(format!(
                                "UNION branches must return the same number of columns: branch 0 returns {}, branch {i} returns {}",
                                c.len(),
                                cols.len()
                            ))
                        }
                    }
                    all.extend(rows);
                    budget(all.len())?;
                }
                if u.kind == UnionKind::Distinct {
                    let mut seen: BTreeMap<Vec<Key>, Vec<Cell>> = BTreeMap::new();
                    for r in all {
                        seen.entry(keys(&r)).or_insert(r);
                    }
                    all = seen.into_values().collect();
                }
                if let Some(n) = u.limit {
                    all.truncate(n);
                }
                Ok(Output::Table { columns: columns.unwrap_or_default(), rows: all })
            }
        }
    }

    pub(crate) fn explain(&self, snap: &Snapshot) -> Result<String> {
        match self {
            PipelineProgram::Single(p) => p.explain(snap),
            PipelineProgram::Union(u) => {
                let mut out = format!("union {:?} of {} branches\n", u.kind, u.branches.len());
                for (i, b) in u.branches.iter().enumerate() {
                    out.push_str(&format!("branch {i}:\n"));
                    match b {
                        BranchRun::Classic { compiled, .. } => out.push_str(&compiled.explain(snap)?),
                        BranchRun::Staged(p) => out.push_str(&p.explain(snap)?),
                    }
                }
                Ok(out)
            }
        }
    }

    pub(crate) fn plan_origins(&self, snap: &Snapshot) -> Result<Vec<Origin>> {
        match self {
            PipelineProgram::Single(p) => p.plan_origins(snap),
            PipelineProgram::Union(u) => {
                let mut out = Vec::new();
                for b in &u.branches {
                    match b {
                        BranchRun::Classic { compiled, .. } => out.extend(compiled.plan_origins(snap)?),
                        BranchRun::Staged(p) => out.extend(p.plan_origins(snap)?),
                    }
                    out.push(Origin::Combine);
                }
                Ok(out)
            }
        }
    }
}

/// Parse and bind `text` with the staged grammar.
pub(crate) fn compile_staged(text: &str) -> Result<Compiled> {
    lower_staged(crate::parser::parse_staged(text)?)
}
