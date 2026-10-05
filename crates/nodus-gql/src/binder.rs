//! Binder / lowering: AST -> [`Compiled`], a program over the facade's owned
//! [`nodus::QuerySpec`] / [`nodus::HyperEdgeQuery`], or over the binding-table evaluator of
//! [`crate::join`] when a query needs one.
//!
//! # Variable scopes and filter-before-expand
//!
//! The engine's builder is one linear chain over one accumulating vertex set (no bound-variable
//! table), so the binder gives every pattern variable a *scope*: the position in the chain at
//! which it is bound. Every `WHERE` predicate on a variable is attached to that scope and
//! emitted immediately after the node that binds it, i.e. **before** any hop leaving it,
//! regardless of where the predicate appears in the text. Each emitted step carries an
//! [`Origin`], and [`verify_scopes`] re-checks the finished chain mechanically: a
//! `Filter` on variable `v` after a `Hop` out of `v` is an internal error. A predicate can
//! therefore never be evaluated after the expansion it could have pruned.
//!
//! The set-valued chain is source order with predicates pushed to their scope. Queries that
//! need a binding table (several returned variables, joins, `OPTIONAL MATCH`, edge variables,
//! grouping) go to [`crate::join`], whose planner reorders by statistics but keeps the same
//! invariant, checked by the same [`verify_scopes`].
//!
//! # Ordered predicates
//!
//! `< <= > >=` lower to the engine's own `Predicate::{Lt, Le, Gt, Ge}` (an additive facade
//! extension) as a `FilterMask` step, exactly like equality: the engine compares the column
//! while building the mask, at the scope position of the variable. Null and incomparable
//! (mixed-kind) entries never match, the same rule [`crate::value::ord_holds`] states for the
//! binding-table evaluator.

use std::collections::{BTreeMap, BTreeSet};

use nodus::{
    label_column, ComembershipForm, Direction, EdgeId, MaxHops, Predicate as EnginePredicate, QuerySource, QuerySpec,
    QueryStep, Row, Snapshot, Value, VertexId,
};

use crate::ast::*;
use crate::error::{GqlError, Result};
use crate::{call, join, paths, pipeline};

/// Why a step is in a lowered chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// A hop leaving `from` and binding `to`.
    Hop {
        /// Variable the hop leaves.
        from: Option<String>,
        /// Variable the hop binds.
        to: Option<String>,
    },
    /// A filter (label or `WHERE` predicate) scoped to `var`.
    Filter {
        /// The scoped variable.
        var: Option<String>,
    },
    /// Set combination of several patterns sharing a terminal variable.
    Combine,
    /// `RETURN` shaping (gather / limit) or a `WITH` bridge.
    Shape,
}

/// Check the filter-before-expand invariant over a step-origin list.
pub fn verify_scopes(origins: &[Origin]) -> std::result::Result<(), String> {
    let mut left: BTreeSet<&str> = BTreeSet::new();
    for (i, o) in origins.iter().enumerate() {
        match o {
            Origin::Hop { from: Some(f), .. } => {
                left.insert(f);
            }
            Origin::Filter { var: Some(v) } if left.contains(v.as_str()) => {
                return Err(format!("step {i}: filter on `{v}` is ordered after a hop out of `{v}`"));
            }
            _ => {}
        }
    }
    Ok(())
}

/// One element of a lowered chain: an engine step (every filter, ordered ones included, is an
/// engine `FilterMask`).
#[derive(Debug, Clone)]
pub(crate) enum Item {
    Step(QueryStep),
}

#[derive(Debug, Clone)]
pub(crate) struct ChainPlan {
    all_vertices: bool,
    source: QuerySource,
    items: Vec<Item>,
    origins: Vec<Origin>,
}

impl ChainPlan {
    pub(crate) fn materialise(&self, snap: &Snapshot) -> Result<QuerySpec> {
        let source = if self.all_vertices { QuerySource::Vertices(snap.vertices()) } else { self.source.clone() };
        let mut spec = QuerySpec { source, steps: Vec::new() };
        for it in &self.items {
            match it {
                Item::Step(s) => spec.steps.push(s.clone()),
            }
        }
        Ok(spec)
    }
}

#[derive(Debug, Clone)]
struct Branch {
    primary: ChainPlan,
    others: Vec<ChainPlan>,
}

#[derive(Debug, Clone)]
enum Shape {
    Vertices { limit: Option<usize> },
    Rows(Vec<String>, Option<usize>),
    Count,
}

#[derive(Debug, Clone)]
enum HyperReturn {
    Edges,
    Count,
    Members(String),
    Vars(Vec<String>),
}

type Bindings = Vec<(String, Option<String>)>;

#[derive(Debug, Clone)]
struct HyperProgram {
    hyper: String,
    /// Role-binding conjunctions; a hyperedge qualifies if any holds.
    alternatives: Vec<Bindings>,
    var_chains: BTreeMap<String, (ChainPlan, Vec<ChainPlan>)>,
    ret: HyperReturn,
    limit: Option<usize>,
}

#[derive(Debug, Clone)]
enum Program {
    /// One or more `UNION`ed set-valued branches.
    Set { branches: Vec<Branch>, shape: Shape },
    Hyper(HyperProgram),
    Join(join::JoinProgram),
    Call(call::CallProgram),
    Shaped(crate::shape::ShapedProgram),
    Pipeline(pipeline::PipelineProgram),
    Path(paths::PathProgram),
}

/// A bound, lowered query. Run it with [`Compiled::run`].
#[derive(Debug, Clone)]
pub struct Compiled {
    program: Program,
}

/// One cell of a [`Output::Table`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Cell {
    /// A vertex.
    Vertex(VertexId),
    /// An edge (identified-relation edge or hyperedge).
    Edge(EdgeId),
    /// A property value or an aggregate.
    Value(Value),
    /// A path value (`p = (a)-[:r*]->(b)`): ordered vertex and edge ids.
    Path(crate::paths::Path),
    /// An ordered list (`nodes(p)`, `edges(p)`).
    List(Vec<Cell>),
    /// One edge of a path (an element of `edges(p)`).
    Step(crate::paths::PathEdge),
    /// No value (an `OPTIONAL MATCH` that did not match, a missing property, an empty
    /// aggregate).
    Null,
}

/// The result of running a [`Compiled`] query.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Output {
    /// A vertex set, sorted.
    Vertices(Vec<VertexId>),
    /// Gathered rows.
    Rows {
        /// The gathered columns, in `RETURN` order.
        columns: Vec<String>,
        /// The rows.
        rows: Vec<Row>,
    },
    /// A count.
    Count(usize),
    /// Edge ids, sorted.
    Edges(Vec<EdgeId>),
    /// Several named vertex sets (`RETURN a, b` over a hyperedge pattern).
    VertexSets(Vec<(String, Vec<VertexId>)>),
    /// A binding table: distinct rows (set semantics), sorted; produced by joins, grouping,
    /// aggregates, `OPTIONAL MATCH` and `CALL`.
    Table {
        /// Column names, in `RETURN` order.
        columns: Vec<String>,
        /// The rows.
        rows: Vec<Vec<Cell>>,
    },
}

pub(crate) fn unsupported<T>(m: impl Into<String>) -> Result<T> {
    Err(GqlError::Unsupported(m.into()))
}
pub(crate) fn bind_err<T>(m: impl Into<String>) -> Result<T> {
    Err(GqlError::Bind(m.into()))
}

pub(crate) fn literal_value(l: &Literal) -> Value {
    match l {
        Literal::Bool(b) => Value::Bool(*b),
        Literal::Int(n) => Value::I64(*n),
        Literal::Float(x) => Value::F64(*x),
        Literal::Str(s) => Value::String(s.clone()),
    }
}

/// Emit one filter on `var`.
pub(crate) fn push_filter(items: &mut Vec<Item>, origins: &mut Vec<Origin>, var: &Option<String>, p: &Predicate) {
    let item = match &p.cmp {
        Cmp::Eq(l) => Item::Step(QueryStep::FilterMask {
            column: p.column.clone(),
            predicate: EnginePredicate::Eq(literal_value(l)),
        }),
        Cmp::Ne(l) => Item::Step(QueryStep::FilterMask {
            column: p.column.clone(),
            predicate: EnginePredicate::Ne(literal_value(l)),
        }),
        Cmp::IsNull => {
            Item::Step(QueryStep::FilterMask { column: p.column.clone(), predicate: EnginePredicate::IsNull })
        }
        Cmp::IsNotNull => {
            Item::Step(QueryStep::FilterMask { column: p.column.clone(), predicate: EnginePredicate::IsNotNull })
        }
        Cmp::Ord(op, l) => {
            let v = literal_value(l);
            let predicate = match op {
                OrdOp::Lt => EnginePredicate::Lt(v),
                OrdOp::Le => EnginePredicate::Le(v),
                OrdOp::Gt => EnginePredicate::Gt(v),
                OrdOp::Ge => EnginePredicate::Ge(v),
            };
            Item::Step(QueryStep::FilterMask { column: p.column.clone(), predicate })
        }
    };
    items.push(item);
    origins.push(Origin::Filter { var: var.clone() });
}

fn label_filter(l: &str) -> Item {
    Item::Step(QueryStep::FilterMask {
        column: label_column(l),
        predicate: EnginePredicate::Eq(Value::Bool(true)),
    })
}

/// Emit the scope of node `n`: its label filter then its predicates.
fn push_scope(c: &mut ChainPlan, n: &NodePattern, preds: &[Predicate], is_start: bool) {
    let var = n.var.clone();
    if let Some(l) = &n.label {
        if !is_start {
            c.items.push(label_filter(l));
            c.origins.push(Origin::Filter { var: var.clone() });
        }
    }
    if let Some(v) = &n.var {
        for p in preds.iter().filter(|p| &p.var == v) {
            push_filter(&mut c.items, &mut c.origins, &var, p);
        }
    }
}

fn start_chain(label: Option<&String>) -> ChainPlan {
    match label {
        Some(l) => ChainPlan {
            all_vertices: false,
            source: QuerySource::LabelScan { column: label_column(l), predicate: EnginePredicate::Eq(Value::Bool(true)) },
            items: Vec::new(),
            origins: Vec::new(),
        },
        None => ChainPlan {
            all_vertices: true,
            source: QuerySource::Vertices(Vec::new()),
            items: Vec::new(),
            origins: Vec::new(),
        },
    }
}

/// The candidate chain of one variable: its labels, then its predicates, scoped to `var`. Used
/// by the join planner to compute a variable's base set with the engine.
pub(crate) fn node_chain(var: &str, labels: &[String], preds: &[&Predicate]) -> ChainPlan {
    let mut c = start_chain(labels.first());
    let v = Some(var.to_string());
    for l in labels.iter().skip(1) {
        c.items.push(label_filter(l));
        c.origins.push(Origin::Filter { var: v.clone() });
    }
    for p in preds {
        push_filter(&mut c.items, &mut c.origins, &v, p);
    }
    c
}

pub(crate) fn run_chain(snap: &Snapshot, c: &ChainPlan) -> Result<Vec<VertexId>> {
    Ok(snap.execute(&c.materialise(snap)?)?.vertices)
}

fn lower_chain(p: &Pattern, preds: &[Predicate]) -> Result<ChainPlan> {
    let mut c = start_chain(p.start.label.as_ref());
    push_scope(&mut c, &p.start, preds, true);
    let mut prev = &p.start;
    for hop in &p.hops {
        match hop {
            Hop::Bridge { columns } => {
                c.items.push(Item::Step(QueryStep::Gather { columns: columns.clone() }));
                c.origins.push(Origin::Shape);
                c.items.push(Item::Step(QueryStep::Collect));
                c.origins.push(Origin::Shape);
            }
            Hop::Edge { dir, relations, var_len, node, .. } => {
                let d = match dir {
                    HopDir::Out => Direction::Forward,
                    HopDir::In => Direction::Reverse,
                };
                let step = match (relations.len(), var_len) {
                    (1, None) => QueryStep::Expand { relation: relations[0].clone(), dir: d },
                    (_, None) => QueryStep::Reach {
                        relations: relations.clone(),
                        min: 1,
                        max: MaxHops::Bounded(1),
                        dir: d,
                    },
                    (_, Some(v)) => {
                        let (min, max) = var_len_bounds(v)?;
                        QueryStep::Reach { relations: relations.clone(), min, max, dir: d }
                    }
                };
                c.items.push(Item::Step(step));
                c.origins.push(Origin::Hop { from: prev.var.clone(), to: node.var.clone() });
                push_scope(&mut c, node, preds, false);
                prev = node;
            }
            Hop::Hyper { hyper, roles, alternatives, matrix, node: Some(node), .. } => {
                if !alternatives.is_empty() {
                    return unsupported("OR role alternatives apply to hyperedge constraints `=[..]=`, not co-membership");
                }
                let (role_a, role_b) = comembership_roles(roles, prev, node)?;
                let form = match matrix {
                    None => ComembershipForm::Frontier,
                    Some(None) => ComembershipForm::matrix_default(),
                    Some(Some(b)) => ComembershipForm::Matrix { budget: *b },
                };
                c.items.push(Item::Step(QueryStep::Comembership { hyper: hyper.clone(), role_a, role_b, form }));
                c.origins.push(Origin::Hop { from: prev.var.clone(), to: node.var.clone() });
                push_scope(&mut c, node, preds, false);
                prev = node;
            }
            Hop::Hyper { node: None, .. } => {
                return unsupported(
                    "a hyperedge constraint `=[..]=` (no trailing node) must be the only hop of its pattern",
                )
            }
            Hop::Ext { .. } | Hop::Group { .. } => {
                return unsupported("undirected / wildcard edges and quantified groups run on the join evaluator only")
            }
        }
    }
    verify_scopes(&c.origins).map_err(|m| GqlError::Bind(format!("internal scope violation: {m}")))?;
    Ok(c)
}

pub(crate) fn var_len_bounds(v: &VarLen) -> Result<(usize, MaxHops)> {
    let min = v.min.unwrap_or(1);
    let max = match v.max {
        Some(m) => MaxHops::Bounded(m),
        None => MaxHops::Unbounded,
    };
    if let Some(m) = v.max {
        if m < min {
            return bind_err(format!("variable-length bound {min}..{m} is empty"));
        }
    }
    Ok((min, max))
}

/// The `(role of the previous node, role of the next node)` of a co-membership hop.
pub(crate) fn comembership_roles(
    roles: &[RoleBinding],
    prev: &NodePattern,
    node: &NodePattern,
) -> Result<(String, String)> {
    if roles.len() != 2 || roles.iter().any(|r| r.var.is_none()) {
        return unsupported(
            "a hyperedge hop with a trailing node is a co-membership step and needs exactly two bound \
             roles: {from_role: <previous node>, to_role: <next node>}",
        );
    }
    let (pv, nv) = match (&prev.var, &node.var) {
        (Some(a), Some(b)) => (a, b),
        _ => return bind_err("a co-membership hop needs named nodes on both sides"),
    };
    let find = |v: &String| roles.iter().find(|r| r.var.as_ref() == Some(v)).map(|r| r.role.clone());
    match (find(pv), find(nv)) {
        (Some(a), Some(b)) => Ok((a, b)),
        _ => bind_err("the role bindings of a co-membership hop must name the nodes on either side"),
    }
}

pub(crate) fn terminal(p: &Pattern) -> &NodePattern {
    for h in p.hops.iter().rev() {
        match h {
            Hop::Edge { node, .. } | Hop::Ext { node, .. } | Hop::Group { node, .. } => return node,
            Hop::Hyper { node: Some(n), .. } => return n,
            _ => {}
        }
    }
    &p.start
}

pub(crate) fn nodes_of(p: &Pattern) -> Vec<&NodePattern> {
    let mut v = vec![&p.start];
    for h in &p.hops {
        match h {
            Hop::Edge { node, .. } | Hop::Ext { node, .. } | Hop::Group { node, .. } => v.push(node),
            Hop::Hyper { node: Some(n), .. } => v.push(n),
            _ => {}
        }
    }
    v
}

fn is_constraint(p: &Pattern) -> bool {
    matches!(p.hops.last(), Some(Hop::Hyper { node: None, .. }))
}

/// Combine chains that share a terminal variable: the first, intersected with the rest.
fn combine(mut chains: Vec<ChainPlan>) -> (ChainPlan, Vec<ChainPlan>) {
    let first = chains.remove(0);
    (first, chains)
}

fn branch_spec(b: &Branch, snap: &Snapshot) -> Result<QuerySpec> {
    let mut spec = b.primary.materialise(snap)?;
    for o in &b.others {
        spec.steps.push(QueryStep::Intersect { other: Box::new(o.materialise(snap)?) });
    }
    Ok(spec)
}

fn with_combined(primary: &ChainPlan, others: &[ChainPlan], snap: &Snapshot) -> Result<QuerySpec> {
    branch_spec(&Branch { primary: primary.clone(), others: others.to_vec() }, snap)
}

/// Whether `q` is expressible as the engine's set-valued chain: one terminal variable, only
/// the terminal returned, no edge variables, no `OPTIONAL MATCH`, no aggregates other than a
/// lone `COUNT`. Everything else needs the binding-table evaluator.
fn is_set_query(q: &Query) -> bool {
    if crate::ext::uses_ext(q) || !q.optionals.is_empty() || q.patterns.iter().any(is_constraint) {
        return false;
    }
    let edge_vars = q.patterns.iter().flat_map(|p| &p.hops).any(|h| matches!(h, Hop::Edge { edge_var: Some(_), .. }));
    if edge_vars {
        return false;
    }
    // A variable may be bound once, or be the terminal of several patterns.
    let mut seen: BTreeMap<&str, (usize, bool)> = BTreeMap::new();
    for p in &q.patterns {
        let term = terminal(p);
        let mut in_chain = BTreeSet::new();
        for n in nodes_of(p) {
            if let Some(v) = &n.var {
                if !in_chain.insert(v.as_str()) {
                    return false;
                }
                let e = seen.entry(v.as_str()).or_insert((0, true));
                e.0 += 1;
                e.1 &= std::ptr::eq(n, term);
            }
        }
    }
    if seen.values().any(|(n, all_term)| *n > 1 && !all_term) {
        return false;
    }
    let tvar = &terminal(&q.patterns[0]).var;
    if q.patterns.iter().any(|p| &terminal(p).var != tvar || (q.patterns.len() > 1 && tvar.is_none())) {
        return false;
    }
    let mut count = false;
    for r in &q.returns {
        let v = match r {
            ReturnItem::Var(v) | ReturnItem::Prop(v, _) => v,
            ReturnItem::Count(v) => {
                count = true;
                v
            }
            ReturnItem::Agg(..) | ReturnItem::PathFn(..) => return false,
        };
        if Some(v) != tvar.as_ref() {
            return false;
        }
    }
    !(count && (q.returns.len() != 1 || q.limit.is_some()))
}

/// Every variable a `WHERE` mentions must be bound by some pattern.
fn check_predicate_vars(q: &Query) -> Result<()> {
    let mut bound: BTreeSet<&str> = BTreeSet::new();
    let all = q.patterns.iter().chain(q.optionals.iter().flat_map(|o| &o.patterns));
    for p in all {
        let nodes = if is_constraint(p) { vec![&p.start] } else { nodes_of(p) };
        bound.extend(nodes.iter().filter_map(|n| n.var.as_deref()));
    }
    let preds = q.predicates.iter().chain(q.optionals.iter().flat_map(|o| &o.predicates));
    for p in preds {
        if !bound.contains(p.var.as_str()) {
            return bind_err(format!("predicate on unbound variable `{}`", p.var));
        }
    }
    Ok(())
}

/// Bind a parsed query.
pub fn lower(q: &Query) -> Result<Compiled> {
    if let Some(c) = &q.call {
        return call::lower_call(q, c);
    }
    if q.patterns.iter().chain(q.unions.iter().flat_map(|u| &u.patterns)).any(|p| p.path.is_some()) {
        if q.shape.is_some() {
            return unsupported(
                "result shaping (ORDER BY, SKIP, DISTINCT, aliases, expressions, expression WHERE) together with path \
                 patterns is not supported; predicates on path functions (WHERE length(p) ..) in particular are not \
                 supported: bound the hop range (`*n..m`) or filter the returned rows",
            );
        }
        return paths::lower_paths(q).map(|p| Compiled { program: Program::Path(p) });
    }
    if let Some(c) = crate::shape::lower_if_shaped(q)? {
        return Ok(c);
    }
    check_predicate_vars(q)?;
    if !q.unions.is_empty() {
        return lower_union(q);
    }
    let constraint: Vec<usize> =
        q.patterns.iter().enumerate().filter(|(_, p)| is_constraint(p)).map(|(i, _)| i).collect();
    if constraint.len() > 1 {
        return unsupported("at most one hyperedge constraint pattern per query");
    }
    if let Some(&ci) = constraint.first() {
        if crate::ext::uses_ext(q) {
            return unsupported(
                "undirected / wildcard edges, label expressions, quantified groups and EXISTS cannot be combined with \
                 a hyperedge constraint pattern",
            );
        }
        if !q.optionals.is_empty() {
            return unsupported("OPTIONAL MATCH next to a hyperedge constraint pattern");
        }
        return lower_hyper(q, ci);
    }
    if is_set_query(q) {
        let (branch, shape) = lower_set(q)?;
        Ok(Compiled { program: Program::Set { branches: vec![branch], shape } })
    } else {
        Ok(Compiled { program: Program::Join(join::lower_join(q)?) })
    }
}

fn lower_union(q: &Query) -> Result<Compiled> {
    let mut branches = Vec::new();
    let mut shape = None;
    let all: Vec<&Query> = std::iter::once(q).chain(q.unions.iter()).collect();
    for (i, b) in all.iter().enumerate() {
        let last = i + 1 == all.len();
        if b.call.is_some() || !b.optionals.is_empty() || b.patterns.iter().any(is_constraint) || !is_set_query(b) {
            return unsupported(
                "every UNION branch must be a set-valued MATCH ... RETURN <terminal variable> (no OPTIONAL MATCH, \
                 hyperedge constraint, join, edge variable or grouping)",
            );
        }
        check_predicate_vars(b)?;
        let (branch, s) = lower_set(b)?;
        if !last && !matches!(s, Shape::Vertices { limit: None }) {
            return unsupported(
                "only the last UNION branch may carry a projection, COUNT or LIMIT: it shapes the whole union",
            );
        }
        branches.push(branch);
        shape = Some(s);
    }
    Ok(Compiled { program: Program::Set { branches, shape: shape.expect("at least one branch") } })
}

/// Lower a set-valued query (checked by [`is_set_query`]) to one branch and its shape.
fn lower_set(q: &Query) -> Result<(Branch, Shape)> {
    let chains = q.patterns.iter().map(|p| lower_chain(p, &q.predicates)).collect::<Result<Vec<_>>>()?;
    let (primary, others) = combine(chains);
    let mut cols: Vec<String> = Vec::new();
    let (mut want_var, mut want_count) = (false, false);
    for r in &q.returns {
        match r {
            ReturnItem::Var(_) => want_var = true,
            ReturnItem::Prop(_, c) => {
                if !cols.contains(c) {
                    cols.push(c.clone());
                }
            }
            ReturnItem::Count(_) => want_count = true,
            ReturnItem::Agg(..) | ReturnItem::PathFn(..) => unreachable!("is_set_query excludes aggregates"),
        }
    }
    let _ = want_var;
    let shape = if want_count {
        Shape::Count
    } else if cols.is_empty() {
        Shape::Vertices { limit: q.limit }
    } else {
        Shape::Rows(cols, q.limit)
    };
    Ok((Branch { primary, others }, shape))
}

fn lower_hyper(q: &Query, ci: usize) -> Result<Compiled> {
    let cp = &q.patterns[ci];
    let Some(Hop::Hyper { edge_var, hyper, roles, alternatives, matrix, .. }) = cp.hops.last() else { unreachable!() };
    if cp.hops.len() != 1 {
        return unsupported("a hyperedge constraint pattern must be `(x) =[..]=` with no other hops");
    }
    if matrix.is_some() {
        return unsupported("USING MATRIX applies to co-membership hops `=[..]=(node)`, not to role constraints");
    }
    let mut groups: Vec<&Vec<RoleBinding>> = vec![roles];
    groups.extend(alternatives.iter());
    if groups.iter().any(|g| !g.iter().any(|r| r.var.is_some())) {
        return unsupported("a hyperedge constraint needs at least one bound role in every alternative");
    }
    // Defining chains per variable (terminal nodes only; the constraint pattern defines its start).
    let mut by_var: BTreeMap<String, Vec<ChainPlan>> = BTreeMap::new();
    for (pi, p) in q.patterns.iter().enumerate() {
        let single;
        let pat = if pi == ci {
            single = Pattern { start: p.start.clone(), hops: Vec::new(), path: None };
            &single
        } else {
            p
        };
        let t = terminal(pat);
        let Some(v) = &t.var else {
            return bind_err("every pattern next to a hyperedge constraint must end at a named variable");
        };
        by_var.entry(v.clone()).or_default().push(lower_chain(pat, &q.predicates)?);
    }
    let role_vars: BTreeSet<&str> = groups.iter().flat_map(|g| g.iter()).filter_map(|r| r.var.as_deref()).collect();
    for v in by_var.keys() {
        if !role_vars.contains(v.as_str()) {
            return bind_err(format!("variable `{v}` is not bound to any role of the hyperedge pattern"));
        }
    }
    for v in &role_vars {
        if !by_var.contains_key(*v) {
            return bind_err(format!("role variable `{v}` is not defined by any node pattern"));
        }
    }
    let var_chains = by_var.into_iter().map(|(k, v)| (k, combine(v))).collect();

    let mut vars = Vec::new();
    let mut ret = None;
    let mut set = |r: HyperReturn| -> Result<()> {
        if ret.is_some() && !matches!((&ret, &r), (Some(HyperReturn::Vars(_)), HyperReturn::Vars(_))) {
            return unsupported("a hyperedge query returns one kind of item: edges, COUNT, members, or role variables");
        }
        ret = Some(r);
        Ok(())
    };
    for r in &q.returns {
        match r {
            ReturnItem::Var(v) if Some(v) == edge_var.as_ref() => set(HyperReturn::Edges)?,
            ReturnItem::Count(v) if Some(v) == edge_var.as_ref() => set(HyperReturn::Count)?,
            ReturnItem::Prop(v, role) if Some(v) == edge_var.as_ref() => set(HyperReturn::Members(role.clone()))?,
            ReturnItem::Var(v) if role_vars.contains(v.as_str()) => {
                vars.push(v.clone());
                set(HyperReturn::Vars(vars.clone()))?;
            }
            other => {
                return bind_err(format!(
                    "{other:?}: RETURN over a hyperedge pattern takes the edge variable (`h`, COUNT(h), `h.role`) or \
                     role variables; hyperedges have no property store"
                ))
            }
        }
    }
    let program = HyperProgram {
        hyper: hyper.clone(),
        alternatives: groups
            .iter()
            .map(|g| g.iter().map(|r| (r.role.clone(), r.var.clone())).collect())
            .collect(),
        var_chains,
        ret: ret.expect("RETURN has at least one item"),
        limit: q.limit,
    };
    Ok(Compiled { program: Program::Hyper(program) })
}

fn set_spec(branches: &[Branch], shape: &Shape, snap: &Snapshot) -> Result<QuerySpec> {
    let mut spec = branch_spec(&branches[0], snap)?;
    for b in &branches[1..] {
        spec.steps.push(QueryStep::Union { other: Box::new(branch_spec(b, snap)?) });
    }
    if let Shape::Rows(cols, limit) = shape {
        spec.steps.push(QueryStep::Gather { columns: cols.clone() });
        if let Some(n) = limit {
            spec.steps.push(QueryStep::Limit { n: *n });
        }
    }
    Ok(spec)
}

impl Compiled {
    pub(crate) fn from_call(c: call::CallProgram) -> Self {
        Compiled { program: Program::Call(c) }
    }

    pub(crate) fn from_shaped(s: crate::shape::ShapedProgram) -> Self {
        Compiled { program: Program::Shaped(s) }
    }

    pub(crate) fn from_pipeline(p: pipeline::PipelineProgram) -> Self {
        Compiled { program: Program::Pipeline(p) }
    }

    /// For a set-valued query: the owned [`QuerySpec`] this lowers to against `snap` (ordered
    /// predicates are resolved against `snap` here). `None` for queries that are not one chain
    /// (hyperedge constraints, joins, kernel calls).
    pub fn spec(&self, snap: &Snapshot) -> Result<Option<QuerySpec>> {
        match &self.program {
            Program::Set { branches, shape } => Ok(Some(set_spec(branches, shape, snap)?)),
            _ => Ok(None),
        }
    }

    /// The scope origins of the first chain of a set-valued query (for [`verify_scopes`] and
    /// plan inspection); empty otherwise. See [`Compiled::plan_origins`] for joins.
    pub fn origins(&self) -> Vec<Origin> {
        match &self.program {
            Program::Set { branches, .. } => {
                let b = &branches[0];
                let mut o = b.primary.origins.clone();
                o.extend(b.others.iter().map(|_| Origin::Combine));
                o
            }
            _ => Vec::new(),
        }
    }

    /// The origins of the plan chosen for `snap`: for a join, the statistics-ordered step
    /// list (scope-verified); for a set-valued query, [`Compiled::origins`].
    pub fn plan_origins(&self, snap: &Snapshot) -> Result<Vec<Origin>> {
        match &self.program {
            Program::Join(j) => join::plan_origins(j, snap),
            Program::Shaped(s) => s.plan_origins(snap),
            Program::Pipeline(p) => p.plan_origins(snap),
            _ => Ok(self.origins()),
        }
    }

    /// A human-readable account of the plan chosen for `snap` (join order and estimates for a
    /// join; the engine's executor view for a set-valued query).
    pub fn explain(&self, snap: &Snapshot) -> Result<String> {
        match &self.program {
            Program::Join(j) => join::explain(j, snap),
            Program::Pipeline(p) => p.explain(snap),
            Program::Set { .. } => {
                let spec = self.spec(snap)?.expect("set program");
                Ok(nodus::explain(&snap.execute(&spec)?.plan))
            }
            Program::Hyper(_) => Ok("hyperedge role constraint (incident / role intersection)".into()),
            Program::Call(_) => Ok("analytics kernel call".into()),
            Program::Shaped(s) => s.explain(snap),
            Program::Path(p) => Ok(p.explain()),
        }
    }

    /// Execute against `snap`.
    pub fn run(&self, snap: &Snapshot) -> Result<Output> {
        match &self.program {
            Program::Set { branches, shape } => {
                let spec = set_spec(branches, shape, snap)?;
                match shape {
                    Shape::Count => Ok(Output::Count(snap.execute(&spec)?.count())),
                    Shape::Vertices { limit } => {
                        let mut v = snap.execute(&spec)?.vertices;
                        if let Some(n) = limit {
                            v.truncate(*n);
                        }
                        Ok(Output::Vertices(v))
                    }
                    Shape::Rows(cols, _) => {
                        let rows = snap.execute(&spec)?.rows.unwrap_or_default();
                        Ok(Output::Rows { columns: cols.clone(), rows })
                    }
                }
            }
            Program::Hyper(h) => run_hyper(h, snap),
            Program::Join(j) => join::run(j, snap),
            Program::Pipeline(p) => p.run(snap),
            Program::Call(c) => call::run(c, snap),
            Program::Shaped(s) => s.run(snap),
            Program::Path(p) => paths::run(p, snap),
        }
    }

    /// Override the result and work budgets of a path query (no effect on other queries).
    pub fn with_path_budget(mut self, budget: paths::PathBudget) -> Self {
        if let Program::Path(p) = &mut self.program {
            p.set_budget(budget);
        }
        self
    }
}

/// Hyperedges satisfying one role conjunction, sorted.
fn alt_edges(
    h: &HyperProgram,
    alt: &Bindings,
    sets: &BTreeMap<&str, Vec<VertexId>>,
    snap: &Snapshot,
) -> Result<Vec<EdgeId>> {
    // Bound roles, multi-valued variable first (at most one: from_role/or_role then and_role).
    let mut bound: Vec<(&str, &Vec<VertexId>)> = Vec::new();
    for (role, var) in alt {
        if let Some(v) = var {
            bound.push((role, &sets[v.as_str()]));
        }
    }
    if bound.iter().filter(|(_, s)| s.len() > 1).count() > 1 {
        return unsupported(
            "at most one role variable per alternative may denote more than one vertex (role conjunction over two \
             vertex sets is a join)",
        );
    }
    if bound.iter().any(|(_, s)| s.is_empty()) {
        return Ok(Vec::new());
    }
    bound.sort_by_key(|(_, s)| std::cmp::Reverse(s.len()));
    let (r0, s0) = bound[0];
    let mut q = snap.hyperedges_where(&h.hyper, r0, s0[0])?;
    for v in &s0[1..] {
        q = q.or_role(r0, *v)?;
    }
    for (r, s) in &bound[1..] {
        q = q.and_role(r, s[0])?;
    }
    Ok(q.edges())
}

fn run_hyper(h: &HyperProgram, snap: &Snapshot) -> Result<Output> {
    let declared = snap.roles(&h.hyper)?;
    for alt in &h.alternatives {
        for (role, _) in alt {
            if !declared.contains(role) {
                return Err(nodus::Error::UnknownRole { hyper: h.hyper.clone(), role: role.clone() }.into());
            }
        }
    }
    let mut sets: BTreeMap<&str, Vec<VertexId>> = BTreeMap::new();
    for (v, (primary, others)) in &h.var_chains {
        sets.insert(v, snap.execute(&with_combined(primary, others, snap)?)?.vertices);
    }
    let mut per_alt: Vec<Vec<EdgeId>> = Vec::new();
    for alt in &h.alternatives {
        per_alt.push(alt_edges(h, alt, &sets, snap)?);
    }
    let mut edges: Vec<EdgeId> = per_alt.iter().flatten().copied().collect();
    edges.sort();
    edges.dedup();
    let members = |es: &[EdgeId], role: &str| -> Result<BTreeSet<VertexId>> {
        let mut out = BTreeSet::new();
        for e in es {
            out.extend(snap.members(&h.hyper, *e, role)?);
        }
        Ok(out)
    };
    let out = match &h.ret {
        HyperReturn::Edges => {
            if let Some(n) = h.limit {
                edges.truncate(n);
            }
            Output::Edges(edges)
        }
        HyperReturn::Count => Output::Count(edges.len()),
        HyperReturn::Members(role) => {
            if !declared.contains(role) {
                return Err(nodus::Error::UnknownRole { hyper: h.hyper.clone(), role: role.clone() }.into());
            }
            Output::Vertices(members(&edges, role)?.into_iter().collect())
        }
        HyperReturn::Vars(vars) => {
            let mut out = Vec::new();
            for v in vars {
                let mut keep: BTreeSet<VertexId> = BTreeSet::new();
                for (alt, es) in h.alternatives.iter().zip(&per_alt) {
                    for (role, bv) in alt {
                        if bv.as_ref() == Some(v) {
                            keep.extend(members(es, role)?);
                        }
                    }
                }
                out.push((v.clone(), sets[v.as_str()].iter().copied().filter(|x| keep.contains(x)).collect()));
            }
            Output::VertexSets(out)
        }
    };
    Ok(out)
}
