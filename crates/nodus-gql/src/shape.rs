//! Result shaping: `RETURN [DISTINCT] expr [AS alias], ..`, general `WHERE` expressions,
//! `ORDER BY`, `SKIP`/`OFFSET` and `LIMIT`.
//!
//! # How it runs
//!
//! A *plain* return (bare variables, `var.col`, `COUNT(var)`, `SUM|AVG|MIN|MAX(var.col)`, no
//! alias, no `DISTINCT`/`ORDER BY`/`SKIP`, no expression `WHERE`) keeps its existing lowering
//! and output untouched. Anything else is a *shaped* query: the parser records a [`Shaping`] on
//! the [`Query`], and the binder compiles a **base query** that returns
//! every variable the shaping mentions (through the same set-valued / join machinery as any
//! other query, so planning, scoping and the row budget are unchanged). This module then
//! post-processes the base rows: filter, evaluate, group, order, de-duplicate, slice. A shaped
//! query always yields [`Output::Table`], one column per `RETURN` item,
//! named by its alias or by the canonical text of the expression (see
//! [`Expr`'s `Display`](crate::expr::Expr)).
//!
//! # Semantics (deterministic by construction)
//!
//! * **Set semantics, as everywhere in this crate.** The matches are the *distinct* bindings of
//!   the variables the query mentions; the result rows are de-duplicated after the `RETURN`
//!   expressions are evaluated. `DISTINCT` is therefore accepted and explicit but changes
//!   nothing: there is no bag mode to opt out of. (`RETURN p.city` and
//!   `RETURN DISTINCT p.city` are the same query, as they were before this lane.)
//! * **Default order** (no `ORDER BY`): exactly the order the unshaped query would produce.
//!   Non-grouped rows ascend by the identities (vertex/edge ids) of the mentioned variables, in
//!   order of first mention (`RETURN` items first); a grouped query ascends by group key under
//!   the engine's historical key order (null first; booleans, integers, floats, timestamps,
//!   strings, each by its own kind; no int/float merging). `LIMIT n` and `SKIP k` without
//!   `ORDER BY` thus slice that order.
//! * **`ORDER BY`** keys are expressions, ascending unless `DESC`/`DESCENDING`; ties fall
//!   through to the next key, and finally to the default order above (the sort is stable).
//!   The comparison is a **total order over all values** ([`order_cmp`]): booleans
//!   (`false < true`), then numbers (integer and float compared as numbers; NaN after every
//!   number), then strings (bytewise), timestamps, bytes, vertices, edges (by id), and
//!   **null greatest of all**. `DESC` reverses the whole order, so by default nulls sort *last*
//!   ascending and *first* descending; `NULLS FIRST` / `NULLS LAST` after a key overrides that
//!   for the key. A key may use an alias of a `RETURN` item (the alias wins over a variable of
//!   the same name) or any expression over the pattern variables.
//! * **De-duplication keeps the best-ordered row.** When `ORDER BY` uses a variable the
//!   `RETURN` does not, several matches can project to the same row; the row appears once, at
//!   the position of its best-ordered match.
//! * **Grouping.** If any item is a top-level aggregate, the non-aggregate items form the
//!   group key (expressions allowed) and the aggregates range over the distinct bindings of
//!   the variables the items mention (the unshaped rule). In a grouped query `ORDER BY` may
//!   only use returned columns: an alias, or an expression built from returned items;
//!   anything else is a [`GqlError::Bind`]. Expressions *over* aggregates (`COUNT(p) + 1`) are
//!   [`GqlError::Unsupported`].
//! * **`SKIP`/`OFFSET` n then `LIMIT` m** (either spelling of the first): drop the first `n`
//!   rows of the final order, then keep at most `m`. `SKIP` past the end is empty, `LIMIT 0` is
//!   empty.
//! * **`WHERE` expressions.** A conjunct of the form `var.col <op> literal` or `var.col IS
//!   [NOT] NULL` is still the engine predicate, pushed to its scope (filter before expand).
//!   Every other conjunct (`OR`, `NOT`, arithmetic, functions, two variables, ..) is a
//!   *residual*: evaluated over the base rows after matching, so it prunes **no** expansion.
//!   It may only mention variables of the first `MATCH`; `OPTIONAL MATCH ... WHERE` accepts
//!   only the engine forms.
//! * **Not supported with shaping** (explicit [`GqlError::Unsupported`]): `UNION` branches,
//!   `WITH` bridges, hyperedge role-constraint patterns, `CALL`.

use std::collections::{BTreeMap, BTreeSet};

use nodus::{Snapshot, Value};

use crate::ast::{AggFn, Hop, Pattern, PathFn, Query, ReturnItem};
use crate::binder::{lower, Cell, Compiled, Output};
use crate::error::{syntax, GqlError, Result};
use crate::expr::{self, AggKind, Expr, Scope};
use crate::lexer::Token;

/// One `RETURN` item: an expression and its optional `AS` alias.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectItem {
    /// The expression.
    pub expr: Expr,
    /// The alias, if written.
    pub alias: Option<String>,
}

/// Explicit placement of nulls for one `ORDER BY` key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum NullsOrder {
    /// `NULLS FIRST`
    First,
    /// `NULLS LAST`
    Last,
}

/// One `ORDER BY` key.
#[derive(Debug, Clone, PartialEq)]
pub struct OrderKey {
    /// The key expression.
    pub expr: Expr,
    /// `DESC`.
    pub desc: bool,
    /// Explicit null placement (default: null is the greatest value).
    pub nulls: Option<NullsOrder>,
}

/// The shaping of a `RETURN`, see the [module docs](self).
#[derive(Debug, Clone, PartialEq)]
pub struct Shaping {
    /// `RETURN DISTINCT` (explicit; results are always sets).
    pub distinct: bool,
    /// The `RETURN` items.
    pub items: Vec<SelectItem>,
    /// Residual `WHERE` conjuncts (everything that is not an engine predicate).
    pub filters: Vec<Expr>,
    /// `ORDER BY` keys.
    pub order: Vec<OrderKey>,
    /// `SKIP` / `OFFSET`.
    pub skip: Option<usize>,
    /// `LIMIT`.
    pub limit: Option<usize>,
}

// --------------------------------------------------------------------------------------
// Parsing
// --------------------------------------------------------------------------------------

/// What a `RETURN` clause parsed to.
pub(crate) enum Return {
    /// The unshaped legacy form.
    Plain { returns: Vec<ReturnItem>, limit: Option<usize> },
    /// A shaped return.
    Shaped(Shaping),
}

fn kw(toks: &[(Token, usize)], i: usize, k: &str) -> bool {
    matches!(toks.get(i), Some((Token::Ident(s), _)) if s.eq_ignore_ascii_case(k))
}

fn at(toks: &[(Token, usize)], i: usize) -> (&Token, usize) {
    let (t, p) = &toks[i.min(toks.len() - 1)];
    (t, *p)
}

fn uint(toks: &[(Token, usize)], i: &mut usize, what: &str) -> Result<usize> {
    match at(toks, *i) {
        (Token::Int(n), _) if *n >= 0 => {
            *i += 1;
            Ok(*n as usize)
        }
        (t, p) => syntax(p, format!("expected {what}, found {t:?}")),
    }
}

/// Parse everything after the `RETURN` keyword: items, `ORDER BY`, `SKIP`/`OFFSET`, `LIMIT`.
/// `filters` are the residual `WHERE` conjuncts collected so far.
pub(crate) fn parse_return(toks: &[(Token, usize)], i: &mut usize, filters: Vec<Expr>) -> Result<Return> {
    if has_path_fn_item(toks, *i) {
        return parse_path_return(toks, i, filters);
    }
    let distinct = if kw(toks, *i, "DISTINCT") {
        *i += 1;
        true
    } else {
        false
    };
    let mut items = Vec::new();
    loop {
        let expr = expr::parse(toks, i)?;
        let alias = if kw(toks, *i, "AS") {
            *i += 1;
            match at(toks, *i) {
                (Token::Ident(a), _) => {
                    let a = a.clone();
                    *i += 1;
                    Some(a)
                }
                (t, p) => return syntax(p, format!("expected an alias after AS, found {t:?}")),
            }
        } else {
            None
        };
        items.push(SelectItem { expr, alias });
        if at(toks, *i).0 == &Token::Comma {
            *i += 1;
        } else {
            break;
        }
    }
    let mut order = Vec::new();
    if kw(toks, *i, "ORDER") {
        *i += 1;
        if !kw(toks, *i, "BY") {
            return syntax(at(toks, *i).1, "expected BY after ORDER");
        }
        *i += 1;
        loop {
            let expr = expr::parse(toks, i)?;
            let mut desc = false;
            if kw(toks, *i, "DESC") || kw(toks, *i, "DESCENDING") {
                desc = true;
                *i += 1;
            } else if kw(toks, *i, "ASC") || kw(toks, *i, "ASCENDING") {
                *i += 1;
            }
            let mut nulls = None;
            if kw(toks, *i, "NULLS") {
                *i += 1;
                if kw(toks, *i, "FIRST") {
                    nulls = Some(NullsOrder::First);
                } else if kw(toks, *i, "LAST") {
                    nulls = Some(NullsOrder::Last);
                } else {
                    return syntax(at(toks, *i).1, "expected FIRST or LAST after NULLS");
                }
                *i += 1;
            }
            order.push(OrderKey { expr, desc, nulls });
            if at(toks, *i).0 == &Token::Comma {
                *i += 1;
            } else {
                break;
            }
        }
    }
    let skip = if kw(toks, *i, "SKIP") || kw(toks, *i, "OFFSET") {
        *i += 1;
        Some(uint(toks, i, "a row count after SKIP/OFFSET")?)
    } else {
        None
    };
    let limit = if kw(toks, *i, "LIMIT") {
        *i += 1;
        Some(uint(toks, i, "a row count")?)
    } else {
        None
    };

    // A plain return keeps the legacy lowering bit for bit.
    let plain = !distinct
        && order.is_empty()
        && skip.is_none()
        && filters.is_empty()
        && items.iter().all(|it| it.alias.is_none() && legacy_item(&it.expr).is_some());
    if plain {
        let returns = items.iter().filter_map(|it| legacy_item(&it.expr)).collect();
        return Ok(Return::Plain { returns, limit });
    }
    Ok(Return::Shaped(Shaping { distinct, items, filters, order, skip, limit }))
}

fn legacy_item(e: &Expr) -> Option<ReturnItem> {
    Some(match e {
        Expr::Var(v) => ReturnItem::Var(v.clone()),
        Expr::Prop(v, c) => ReturnItem::Prop(v.clone(), c.clone()),
        Expr::Agg(AggKind::Count, v, None) => ReturnItem::Count(v.clone()),
        Expr::Agg(k, v, Some(c)) => ReturnItem::Agg(k.agg_fn()?, v.clone(), c.clone()),
        _ => return None,
    })
}

// --------------------------------------------------------------------------------------
// Lowering
// --------------------------------------------------------------------------------------

/// A bound shaped query: the compiled base query plus the post-processing pipeline.
#[derive(Debug, Clone)]
pub(crate) struct ShapedProgram {
    base: Box<Compiled>,
    /// The variables the base query returns, in column order.
    vars: Vec<String>,
    columns: Vec<String>,
    items: Vec<Expr>,
    filters: Vec<Expr>,
    /// `ORDER BY` with aliases resolved (and, when grouped, rewritten to output columns).
    order: Vec<expr::Expr>,
    order_dir: Vec<(bool, Option<NullsOrder>)>,
    grouped: bool,
    /// Variables the items mention (the projection aggregates range over), grouped mode.
    out_vars: Vec<String>,
    skip: usize,
    limit: Option<usize>,
}

struct Bound {
    nodes: BTreeSet<String>,
    edges: BTreeSet<String>,
}

fn bound_in(patterns: &[Pattern], b: &mut Bound) {
    for p in patterns {
        b.nodes.extend(p.start.var.clone());
        for h in &p.hops {
            match h {
                Hop::Edge { edge_var, node, .. } => {
                    b.edges.extend(edge_var.clone());
                    b.nodes.extend(node.var.clone());
                }
                Hop::Hyper { edge_var, node, .. } => {
                    b.edges.extend(edge_var.clone());
                    if let Some(n) = node {
                        b.nodes.extend(n.var.clone());
                    }
                }
                Hop::Ext { edge, node } => {
                    b.edges.extend(edge.edge_var.clone());
                    b.nodes.extend(node.var.clone());
                }
                // Variables inside a quantified group are local to the group.
                Hop::Group { node, .. } => b.nodes.extend(node.var.clone()),
                Hop::Bridge { .. } => {}
            }
        }
    }
}

fn is_constraint(p: &Pattern) -> bool {
    matches!(p.hops.last(), Some(Hop::Hyper { node: None, .. }))
}

fn unsupported<T>(m: &str) -> Result<T> {
    Err(GqlError::Unsupported(m.to_string()))
}

/// If `q` (or a `UNION` branch) is shaped, bind it; `None` for an unshaped query.
pub(crate) fn lower_if_shaped(q: &Query) -> Result<Option<Compiled>> {
    let any = q.shape.is_some() || q.unions.iter().any(|b| b.shape.is_some());
    if !any {
        return Ok(None);
    }
    if !q.unions.is_empty() {
        return unsupported(
            "ORDER BY, DISTINCT, SKIP, aliases, expressions and expression WHERE are not supported with UNION: \
             every branch must be a plain set-valued MATCH ... RETURN <variable>",
        );
    }
    let sh = q.shape.as_ref().expect("checked above");
    if q.patterns.iter().any(is_constraint) {
        return unsupported("result shaping over a hyperedge role-constraint pattern");
    }
    if q.patterns.iter().flat_map(|p| &p.hops).any(|h| matches!(h, Hop::Bridge { .. })) {
        return unsupported("result shaping over a WITH bridge");
    }

    let mut main = Bound { nodes: BTreeSet::new(), edges: BTreeSet::new() };
    bound_in(&q.patterns, &mut main);
    let mut all = Bound { nodes: main.nodes.clone(), edges: main.edges.clone() };
    for o in &q.optionals {
        bound_in(&o.patterns, &mut all);
    }
    let check = |e: &Expr, scope: &Bound, what: &str| -> Result<()> {
        let mut bad = Ok(());
        let _ = e.rewrite(&mut |n| {
            match n {
                Expr::Var(v) | Expr::Agg(_, v, None) if !scope.nodes.contains(v) && !scope.edges.contains(v) => {
                    bad = Err(GqlError::Bind(format!("{what} mentions unbound variable `{v}`")));
                }
                Expr::Prop(v, _) | Expr::Agg(_, v, Some(_)) if !scope.nodes.contains(v) => {
                    bad = Err(GqlError::Bind(if scope.edges.contains(v) {
                        format!("`{v}` is an edge variable: edges have no property store")
                    } else {
                        format!("{what} mentions unbound variable `{v}`")
                    }));
                }
                _ => {}
            }
            Ok(None)
        });
        bad
    };

    // Items.
    let mut columns = Vec::new();
    for it in &sh.items {
        check(&it.expr, &all, "RETURN")?;
        if it.expr.has_agg() && !matches!(it.expr, Expr::Agg(..)) {
            return unsupported("expressions over aggregates (e.g. COUNT(p) + 1): return the aggregate itself");
        }
        let name = it.alias.clone().unwrap_or_else(|| it.expr.to_string());
        if columns.contains(&name) {
            return Err(GqlError::Bind(format!("duplicate result column `{name}`: give one an alias with AS")));
        }
        columns.push(name);
    }
    for f in &sh.filters {
        if f.has_agg() {
            return Err(GqlError::Bind("an aggregate cannot appear in WHERE".into()));
        }
        check(f, &main, "WHERE")?;
    }
    let grouped = sh.items.iter().any(|it| it.expr.has_agg());
    let items: Vec<Expr> = sh.items.iter().map(|it| it.expr.clone()).collect();

    // ORDER BY: resolve aliases; in a grouped query, rewrite onto output columns.
    let mut order = Vec::new();
    for k in &sh.order {
        let resolved = k.expr.rewrite(&mut |e| {
            if let Expr::Var(name) = e {
                if let Some(i) = sh.items.iter().position(|it| it.alias.as_deref() == Some(name.as_str())) {
                    return Ok(Some(if grouped { Expr::Col(i) } else { items[i].clone() }));
                }
            }
            if grouped {
                if let Some(i) = items.iter().position(|it| it == e) {
                    return Ok(Some(Expr::Col(i)));
                }
                if matches!(e, Expr::Var(_) | Expr::Prop(..) | Expr::Agg(..)) {
                    return Err(GqlError::Bind(format!(
                        "ORDER BY `{e}` in a grouped query: use a returned column (an alias, or an expression of the \
                         returned items)"
                    )));
                }
            } else if matches!(e, Expr::Agg(..)) {
                return Err(GqlError::Bind(format!("ORDER BY `{e}`: an aggregate must be returned to order by it")));
            }
            Ok(None)
        })?;
        if !grouped {
            check(&resolved, &all, "ORDER BY")?;
        }
        order.push(resolved);
    }

    // The base query: every mentioned variable, `RETURN` items first (this fixes the default
    // order to the unshaped one).
    let mut vars: Vec<String> = Vec::new();
    let mut out_vars: Vec<String> = Vec::new();
    for e in &items {
        for v in e.vars() {
            if !vars.contains(&v) {
                vars.push(v.clone());
            }
            if !out_vars.contains(&v) {
                out_vars.push(v);
            }
        }
    }
    for e in sh.filters.iter().chain(order.iter()) {
        for v in e.vars() {
            if !vars.contains(&v) {
                vars.push(v);
            }
        }
    }
    if vars.is_empty() {
        // A RETURN of constants only (`RETURN 1 + 1 AS two`): range over the first named
        // variable of the MATCH, so there is one row per (distinct) result, none if no match.
        let first = q
            .patterns
            .iter()
            .flat_map(|p| {
                std::iter::once(&p.start).chain(p.hops.iter().filter_map(|h| match h {
                    Hop::Edge { node, .. } | Hop::Ext { node, .. } | Hop::Group { node, .. } => Some(node),
                    Hop::Hyper { node, .. } => node.as_ref(),
                    Hop::Bridge { .. } => None,
                }))
            })
            .find_map(|n| n.var.clone());
        match first {
            Some(v) => vars.push(v),
            None => return unsupported("a RETURN that mentions no variable needs a named variable in the MATCH"),
        }
    }
    let mut base = q.clone();
    base.shape = None;
    base.limit = None;
    base.returns = vars.iter().cloned().map(ReturnItem::Var).collect();
    let base = lower(&base)?;
    Ok(Some(Compiled::from_shaped(ShapedProgram {
        base: Box::new(base),
        vars,
        columns,
        items,
        filters: sh.filters.clone(),
        order,
        order_dir: sh.order.iter().map(|k| (k.desc, k.nulls)).collect(),
        grouped,
        out_vars,
        skip: sh.skip.unwrap_or(0),
        limit: sh.limit,
    })))
}

// --------------------------------------------------------------------------------------
// Ordering
// --------------------------------------------------------------------------------------

fn rank(c: &Cell) -> u8 {
    match c {
        Cell::Value(Value::Bool(_)) => 0,
        Cell::Value(Value::I64(_) | Value::F64(_)) => 1,
        Cell::Value(Value::String(_)) => 2,
        Cell::Value(Value::Timestamp(_)) => 3,
        Cell::Value(Value::Bytes(_)) => 4,
        Cell::Vertex(_) => 5,
        Cell::Edge(_) => 6,
        _ => 7,
    }
}

fn is_null(c: &Cell) -> bool {
    matches!(c, Cell::Null | Cell::Value(Value::Null))
}

/// The `ORDER BY` total order, ascending, with **null greatest** (see the module docs).
pub fn order_cmp(a: &Cell, b: &Cell) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    match (is_null(a), is_null(b)) {
        (true, true) => return Equal,
        (true, false) => return Greater,
        (false, true) => return Less,
        _ => {}
    }
    match (a, b) {
        (Cell::Value(Value::I64(x)), Cell::Value(Value::I64(y))) => x.cmp(y),
        (Cell::Value(Value::I64(_) | Value::F64(_)), Cell::Value(Value::I64(_) | Value::F64(_))) => {
            let f = |c: &Cell| match c {
                Cell::Value(Value::I64(n)) => *n as f64,
                Cell::Value(Value::F64(x)) => *x,
                _ => unreachable!(),
            };
            let (x, y) = (f(a), f(b));
            // NaN after every number; NaN == NaN.
            match (x.is_nan(), y.is_nan()) {
                (true, true) => Equal,
                (true, false) => Greater,
                (false, true) => Less,
                _ => x.partial_cmp(&y).unwrap_or(Equal),
            }
        }
        (Cell::Value(Value::Bool(x)), Cell::Value(Value::Bool(y))) => x.cmp(y),
        (Cell::Value(Value::String(x)), Cell::Value(Value::String(y))) => x.cmp(y),
        (Cell::Value(Value::Timestamp(x)), Cell::Value(Value::Timestamp(y))) => x.cmp(y),
        (Cell::Value(Value::Bytes(x)), Cell::Value(Value::Bytes(y))) => x.cmp(y),
        (Cell::Vertex(x), Cell::Vertex(y)) => x.cmp(y),
        (Cell::Edge(x), Cell::Edge(y)) => x.cmp(y),
        _ => rank(a).cmp(&rank(b)),
    }
}

fn key_cmp(a: &[Cell], b: &[Cell], dirs: &[(bool, Option<NullsOrder>)]) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    for ((x, y), (desc, nulls)) in a.iter().zip(b).zip(dirs) {
        let o = match (is_null(x), is_null(y)) {
            (true, true) => Equal,
            (nx, ny) if nx || ny => {
                // Null placement: explicit, else null is the greatest value (last ascending,
                // first descending).
                let first = match nulls {
                    Some(NullsOrder::First) => true,
                    Some(NullsOrder::Last) => false,
                    None => *desc,
                };
                if nx == first {
                    Less
                } else {
                    Greater
                }
            }
            _ => {
                let o = order_cmp(x, y);
                if *desc {
                    o.reverse()
                } else {
                    o
                }
            }
        };
        if o != Equal {
            return o;
        }
    }
    Equal
}

/// The engine's historical grouping/sorting key (kept for the default order of grouped
/// output: null first, each kind by itself, no int/float merging).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum DKey {
    Null,
    V(nodus::VertexId),
    E(nodus::EdgeId),
    Bool(bool),
    Int(i64),
    Float(i64),
    Time(i64),
    Str(String),
    Other(String),
}

fn dkey(c: &Cell) -> DKey {
    match c {
        Cell::Vertex(v) => DKey::V(*v),
        Cell::Edge(e) => DKey::E(*e),
        Cell::Value(Value::Bool(b)) => DKey::Bool(*b),
        Cell::Value(Value::I64(n)) => DKey::Int(*n),
        Cell::Value(Value::F64(x)) => {
            let b = x.to_bits() as i64;
            DKey::Float(b ^ ((((b >> 63) as u64) >> 1) as i64))
        }
        Cell::Value(Value::Timestamp(t)) => DKey::Time(*t),
        Cell::Value(Value::String(s)) => DKey::Str(s.clone()),
        Cell::Value(Value::Null) | Cell::Null => DKey::Null,
        Cell::Value(other) => DKey::Other(format!("{other:?}")),
        other @ (Cell::Path(_) | Cell::List(_) | Cell::Step(_)) => DKey::Other(format!("{other:?}")),
    }
}

fn dkeys(cells: &[Cell]) -> Vec<DKey> {
    cells.iter().map(dkey).collect()
}

// --------------------------------------------------------------------------------------
// Execution
// --------------------------------------------------------------------------------------

struct RowScope<'a> {
    snap: &'a Snapshot,
    names: &'a [String],
    row: &'a [Cell],
}

impl Scope for RowScope<'_> {
    fn var(&self, name: &str) -> Result<Cell> {
        match self.names.iter().position(|n| n == name) {
            Some(i) => Ok(self.row[i].clone()),
            None => Err(GqlError::Bind(format!("variable `{name}` is not available here"))),
        }
    }
    fn prop(&self, var: &str, col: &str) -> Result<Cell> {
        match self.var(var)? {
            Cell::Vertex(v) => Ok(match self.snap.get_property(v, col)? {
                Some(Value::Null) | None => Cell::Null,
                Some(x) => Cell::Value(x),
            }),
            Cell::Null => Ok(Cell::Null),
            _ => Err(GqlError::Bind(format!("`{var}` has no property store (not a vertex)"))),
        }
    }
    fn col(&self, _: usize) -> Result<Cell> {
        Err(GqlError::Eval("internal: output column outside a grouped ORDER BY".into()))
    }
}

struct OutScope<'a>(&'a [Cell]);

impl Scope for OutScope<'_> {
    fn var(&self, name: &str) -> Result<Cell> {
        Err(GqlError::Bind(format!("`{name}` is not a returned column")))
    }
    fn prop(&self, var: &str, col: &str) -> Result<Cell> {
        Err(GqlError::Bind(format!("`{var}.{col}` is not a returned column")))
    }
    fn col(&self, i: usize) -> Result<Cell> {
        Ok(self.0[i].clone())
    }
}

impl ShapedProgram {
    pub(crate) fn plan_origins(&self, snap: &Snapshot) -> Result<Vec<crate::binder::Origin>> {
        self.base.plan_origins(snap)
    }

    pub(crate) fn explain(&self, snap: &Snapshot) -> Result<String> {
        Ok(format!(
            "shaped result over base query [{}]: {}{}{}{}{}\n{}",
            self.vars.join(", "),
            if self.filters.is_empty() { String::new() } else { format!("residual WHERE x{}; ", self.filters.len()) },
            if self.grouped { "group; " } else { "" },
            if self.order.is_empty() { "default order; ".to_string() } else { format!("ORDER BY x{}; ", self.order.len()) },
            if self.skip > 0 { format!("skip {}; ", self.skip) } else { String::new() },
            self.limit.map_or(String::new(), |n| format!("limit {n}")),
            self.base.explain(snap)?
        ))
    }

    fn base_rows(&self, snap: &Snapshot) -> Result<Vec<Vec<Cell>>> {
        Ok(match self.base.run(snap)? {
            Output::Vertices(vs) => vs.into_iter().map(|v| vec![Cell::Vertex(v)]).collect(),
            Output::Edges(es) => es.into_iter().map(|e| vec![Cell::Edge(e)]).collect(),
            Output::Table { rows, .. } => rows,
            other => return Err(GqlError::Eval(format!("internal: unexpected base result {other:?}"))),
        })
    }

    pub(crate) fn run(&self, snap: &Snapshot) -> Result<Output> {
        let mut wide = Vec::new();
        for row in self.base_rows(snap)? {
            let sc = RowScope { snap, names: &self.vars, row: &row };
            let mut keep = true;
            for f in &self.filters {
                if !expr::is_true(&expr::eval(f, &sc)?)? {
                    keep = false;
                    break;
                }
            }
            if keep {
                wide.push(row);
            }
        }
        let rows = if self.grouped { self.grouped_rows(snap, wide)? } else { self.plain_rows(snap, wide)? };
        let rows: Vec<Vec<Cell>> =
            rows.into_iter().skip(self.skip).take(self.limit.unwrap_or(usize::MAX)).collect();
        Ok(Output::Table { columns: self.columns.clone(), rows })
    }

    fn plain_rows(&self, snap: &Snapshot, wide: Vec<Vec<Cell>>) -> Result<Vec<Vec<Cell>>> {
        let mut staged: Vec<(Vec<Cell>, Vec<Cell>)> = Vec::new();
        for row in &wide {
            let sc = RowScope { snap, names: &self.vars, row };
            let out = self.items.iter().map(|e| expr::eval(e, &sc)).collect::<Result<Vec<_>>>()?;
            let keys = self.order.iter().map(|e| expr::eval(e, &sc)).collect::<Result<Vec<_>>>()?;
            staged.push((out, keys));
        }
        if !self.order.is_empty() {
            staged.sort_by(|a, b| key_cmp(&a.1, &b.1, &self.order_dir));
        }
        let mut seen = BTreeSet::new();
        Ok(staged.into_iter().filter(|(out, _)| seen.insert(dkeys(out))).map(|(out, _)| out).collect())
    }

    fn grouped_rows(&self, snap: &Snapshot, wide: Vec<Vec<Cell>>) -> Result<Vec<Vec<Cell>>> {
        // Distinct bindings of the variables the items mention (the unshaped rule).
        let pos: Vec<usize> =
            self.out_vars.iter().map(|v| self.vars.iter().position(|x| x == v).expect("collected")).collect();
        let mut seen = BTreeSet::new();
        let mut tuples: Vec<Vec<Cell>> = Vec::new();
        for r in &wide {
            let t: Vec<Cell> = pos.iter().map(|&p| r[p].clone()).collect();
            if seen.insert(dkeys(&t)) {
                tuples.push(t);
            }
        }
        struct Group {
            key: Vec<Cell>,
            counts: Vec<usize>,
            vals: Vec<Vec<Value>>,
        }
        let n = self.items.len();
        let mut groups: BTreeMap<Vec<DKey>, Group> = BTreeMap::new();
        for t in &tuples {
            let sc = RowScope { snap, names: &self.out_vars, row: t };
            let mut key = Vec::new();
            for e in self.items.iter().filter(|e| !matches!(e, Expr::Agg(..))) {
                key.push(expr::eval(e, &sc)?);
            }
            let g = groups.entry(dkeys(&key)).or_insert_with(|| Group { key, counts: vec![0; n], vals: vec![Vec::new(); n] });
            for (i, e) in self.items.iter().enumerate() {
                match e {
                    Expr::Agg(AggKind::Count, v, _) => {
                        if matches!(sc.var(v)?, Cell::Vertex(_) | Cell::Edge(_)) {
                            g.counts[i] += 1;
                        }
                    }
                    Expr::Agg(_, v, Some(c)) => {
                        if let Cell::Value(x) = sc.prop(v, c)? {
                            if x != Value::Null {
                                g.vals[i].push(x);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if groups.is_empty() && self.items.iter().all(|e| matches!(e, Expr::Agg(..))) {
            groups.insert(Vec::new(), Group { key: Vec::new(), counts: vec![0; n], vals: vec![Vec::new(); n] });
        }
        let mut out: Vec<Vec<Cell>> = Vec::new();
        for g in groups.values() {
            let mut key = g.key.iter();
            let mut row = Vec::new();
            for (i, e) in self.items.iter().enumerate() {
                row.push(match e {
                    Expr::Agg(AggKind::Count, ..) => Cell::Value(Value::I64(g.counts[i] as i64)),
                    Expr::Agg(k, ..) => {
                        crate::join::aggregate(k.agg_fn().unwrap_or(AggFn::Sum), &g.vals[i])?
                    }
                    _ => key.next().expect("one key cell per non-aggregate item").clone(),
                });
            }
            out.push(row);
        }
        if !self.order.is_empty() {
            let mut staged = Vec::new();
            for row in out {
                let keys = {
                    let sc = OutScope(&row);
                    self.order.iter().map(|e| expr::eval(e, &sc)).collect::<Result<Vec<_>>>()?
                };
                staged.push((row, keys));
            }
            staged.sort_by(|a, b| key_cmp(&a.1, &b.1, &self.order_dir));
            out = staged.into_iter().map(|(r, _)| r).collect();
        }
        Ok(out)
    }
}

/// Whether the `RETURN` items starting at `i` mention a path function `length|nodes|edges(var)`.
/// Such a return is parsed in the legacy item style (path functions are not scalar expressions).
fn has_path_fn_item(toks: &[(Token, usize)], mut i: usize) -> bool {
    while i + 3 < toks.len() {
        match &toks[i].0 {
            Token::Eof => return false,
            Token::Ident(s) if ["UNION", "ORDER", "SKIP", "OFFSET", "LIMIT"].iter().any(|k| s.eq_ignore_ascii_case(k)) => {
                return false
            }
            Token::Ident(s)
                if ["LENGTH", "NODES", "EDGES"].iter().any(|k| s.eq_ignore_ascii_case(k))
                    && toks[i + 1].0 == Token::LParen
                    && matches!(toks[i + 2].0, Token::Ident(_))
                    && toks[i + 3].0 == Token::RParen =>
            {
                return true
            }
            _ => {}
        }
        i += 1;
    }
    false
}

/// A `RETURN` that contains path functions: `var`, `var.col`, `COUNT(var)`, `SUM|AVG|MIN|MAX(var.col)`
/// and `length|nodes|edges(var)` items, then an optional `LIMIT`. Shaping (`AS`, `ORDER BY`,
/// `SKIP`, `DISTINCT`, expressions) does not combine with path patterns and is refused here.
fn parse_path_return(toks: &[(Token, usize)], i: &mut usize, filters: Vec<Expr>) -> Result<Return> {
    let refuse = |what: &str| -> Result<Return> {
        Err(GqlError::Unsupported(format!("{what} together with path functions in RETURN is not supported")))
    };
    if !filters.is_empty() {
        return refuse("an expression WHERE condition");
    }
    if kw(toks, *i, "DISTINCT") {
        return refuse("DISTINCT");
    }
    let ident = |i: &mut usize, what: &str| -> Result<String> {
        match at(toks, *i) {
            (Token::Ident(v), _) => {
                let v = v.clone();
                *i += 1;
                Ok(v)
            }
            (t, p) => syntax(p, format!("expected {what}, found {t:?}")),
        }
    };
    let expect = |i: &mut usize, t: Token, what: &str| -> Result<()> {
        if at(toks, *i).0 == &t {
            *i += 1;
            Ok(())
        } else {
            syntax(at(toks, *i).1, format!("expected {what}, found {:?}", at(toks, *i).0))
        }
    };
    let mut returns = Vec::new();
    loop {
        let name = ident(i, "a RETURN item")?;
        let upper = name.to_ascii_uppercase();
        let paren = at(toks, *i).0 == &Token::LParen;
        let item = if paren {
            *i += 1;
            let r = match upper.as_str() {
                "LENGTH" | "NODES" | "EDGES" => {
                    let v = ident(i, "a path variable")?;
                    let f = match upper.as_str() {
                        "LENGTH" => PathFn::Length,
                        "NODES" => PathFn::Nodes,
                        _ => PathFn::Edges,
                    };
                    ReturnItem::PathFn(f, v)
                }
                "COUNT" => ReturnItem::Count(ident(i, "a variable")?),
                "SUM" | "AVG" | "MIN" | "MAX" => {
                    let v = ident(i, "a variable")?;
                    expect(i, Token::Dot, "'.' (aggregates take var.column)")?;
                    let c = ident(i, "a column name")?;
                    let f = match upper.as_str() {
                        "SUM" => AggFn::Sum,
                        "AVG" => AggFn::Avg,
                        "MIN" => AggFn::Min,
                        _ => AggFn::Max,
                    };
                    ReturnItem::Agg(f, v, c)
                }
                _ => return syntax(at(toks, *i).1, format!("`{name}(..)` is not supported next to path functions")),
            };
            expect(i, Token::RParen, "')'")?;
            r
        } else if at(toks, *i).0 == &Token::Dot {
            *i += 1;
            ReturnItem::Prop(name, ident(i, "a column name")?)
        } else {
            ReturnItem::Var(name)
        };
        if kw(toks, *i, "AS") {
            return refuse("an alias (AS)");
        }
        returns.push(item);
        if at(toks, *i).0 == &Token::Comma {
            *i += 1;
        } else {
            break;
        }
    }
    if kw(toks, *i, "ORDER") || kw(toks, *i, "SKIP") || kw(toks, *i, "OFFSET") {
        return refuse("ORDER BY / SKIP");
    }
    let limit = if kw(toks, *i, "LIMIT") {
        *i += 1;
        Some(uint(toks, i, "a row count")?)
    } else {
        None
    };
    Ok(Return::Plain { returns, limit })
}
