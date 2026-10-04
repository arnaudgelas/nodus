//! Binder / lowering: AST -> [`Compiled`], a program over the facade's owned
//! [`nodus::QuerySpec`] / [`nodus::HyperEdgeQuery`].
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
//! There is no cost-based reordering and no statistics (D-31 section 5): the plan is source
//! order with predicates pushed to their scope.

use std::collections::{BTreeMap, BTreeSet};

use nodus::{
    label_column, ComembershipForm, Direction, EdgeId, MaxHops, Predicate as EnginePredicate, QuerySource, QuerySpec,
    QueryStep, Row, Snapshot, Value, VertexId,
};

use crate::ast::*;
use crate::error::{GqlError, Result};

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
    /// `RETURN` shaping (gather / limit).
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

#[derive(Debug, Clone)]
struct ChainPlan {
    all_vertices: bool,
    spec: QuerySpec,
    origins: Vec<Origin>,
}

impl ChainPlan {
    fn materialise(&self, snap: &Snapshot) -> QuerySpec {
        let mut spec = self.spec.clone();
        if self.all_vertices {
            spec.source = QuerySource::Vertices(snap.vertices());
        }
        spec
    }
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

#[derive(Debug, Clone)]
struct HyperProgram {
    hyper: String,
    bindings: Vec<(String, Option<String>)>,
    var_chains: BTreeMap<String, (ChainPlan, Vec<ChainPlan>)>,
    ret: HyperReturn,
    limit: Option<usize>,
}

#[derive(Debug, Clone)]
enum Program {
    Vertex { primary: ChainPlan, others: Vec<ChainPlan>, shape: Shape },
    Hyper(HyperProgram),
}

/// A bound, lowered query. Run it with [`Compiled::run`].
#[derive(Debug, Clone)]
pub struct Compiled {
    program: Program,
}

/// The result of running a [`Compiled`] query.
#[derive(Debug, Clone, PartialEq)]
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
    /// Hyperedge ids, sorted.
    Edges(Vec<EdgeId>),
    /// Several named vertex sets (`RETURN a, b` over a hyperedge pattern).
    VertexSets(Vec<(String, Vec<VertexId>)>),
}

fn unsupported<T>(m: impl Into<String>) -> Result<T> {
    Err(GqlError::Unsupported(m.into()))
}
fn bind_err<T>(m: impl Into<String>) -> Result<T> {
    Err(GqlError::Bind(m.into()))
}

fn literal_value(l: &Literal) -> Value {
    match l {
        Literal::Bool(b) => Value::Bool(*b),
        Literal::Int(n) => Value::I64(*n),
        Literal::Float(x) => Value::F64(*x),
        Literal::Str(s) => Value::String(s.clone()),
    }
}

fn engine_predicate(c: &Cmp) -> EnginePredicate {
    match c {
        Cmp::Eq(l) => EnginePredicate::Eq(literal_value(l)),
        Cmp::Ne(l) => EnginePredicate::Ne(literal_value(l)),
        Cmp::IsNull => EnginePredicate::IsNull,
        Cmp::IsNotNull => EnginePredicate::IsNotNull,
    }
}

/// Emit the scope of node `n`: its label filter then its predicates.
fn push_scope(spec: &mut QuerySpec, origins: &mut Vec<Origin>, n: &NodePattern, preds: &[Predicate], is_start: bool) {
    let var = n.var.clone();
    if let Some(l) = &n.label {
        if !is_start {
            spec.steps.push(QueryStep::FilterMask {
                column: label_column(l),
                predicate: EnginePredicate::Eq(Value::Bool(true)),
            });
            origins.push(Origin::Filter { var: var.clone() });
        }
    }
    if let Some(v) = &n.var {
        for p in preds.iter().filter(|p| &p.var == v) {
            spec.steps.push(QueryStep::FilterMask { column: p.column.clone(), predicate: engine_predicate(&p.cmp) });
            origins.push(Origin::Filter { var: var.clone() });
        }
    }
}

fn lower_chain(p: &Pattern, preds: &[Predicate]) -> Result<ChainPlan> {
    let (mut spec, all_vertices) = match &p.start.label {
        Some(l) => (QuerySpec::label_scan(&label_column(l), EnginePredicate::Eq(Value::Bool(true))), false),
        None => (QuerySpec::from_vertices(Vec::new()), true),
    };
    let mut origins = Vec::new();
    push_scope(&mut spec, &mut origins, &p.start, preds, true);
    let mut prev = &p.start;
    for hop in &p.hops {
        match hop {
            Hop::Edge { dir, relations, var_len, node } => {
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
                        QueryStep::Reach { relations: relations.clone(), min, max, dir: d }
                    }
                };
                spec.steps.push(step);
                origins.push(Origin::Hop { from: prev.var.clone(), to: node.var.clone() });
                push_scope(&mut spec, &mut origins, node, preds, false);
                prev = node;
            }
            Hop::Hyper { hyper, roles, matrix, node: Some(node), .. } => {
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
                let (Some(role_a), Some(role_b)) = (find(pv), find(nv)) else {
                    return bind_err("the role bindings of a co-membership hop must name the nodes on either side");
                };
                let form = match matrix {
                    None => ComembershipForm::Frontier,
                    Some(None) => ComembershipForm::matrix_default(),
                    Some(Some(b)) => ComembershipForm::Matrix { budget: *b },
                };
                spec.steps.push(QueryStep::Comembership { hyper: hyper.clone(), role_a, role_b, form });
                origins.push(Origin::Hop { from: prev.var.clone(), to: node.var.clone() });
                push_scope(&mut spec, &mut origins, node, preds, false);
                prev = node;
            }
            Hop::Hyper { node: None, .. } => {
                return unsupported(
                    "a hyperedge constraint `=[..]=` (no trailing node) must be the only hop of its pattern",
                )
            }
        }
    }
    verify_scopes(&origins).map_err(|m| GqlError::Bind(format!("internal scope violation: {m}")))?;
    Ok(ChainPlan { all_vertices, spec, origins })
}

fn terminal(p: &Pattern) -> &NodePattern {
    match p.hops.last() {
        Some(Hop::Edge { node, .. }) => node,
        Some(Hop::Hyper { node: Some(n), .. }) => n,
        _ => &p.start,
    }
}

fn nodes_of(p: &Pattern) -> Vec<&NodePattern> {
    let mut v = vec![&p.start];
    for h in &p.hops {
        match h {
            Hop::Edge { node, .. } => v.push(node),
            Hop::Hyper { node: Some(n), .. } => v.push(n),
            Hop::Hyper { .. } => {}
        }
    }
    v
}

/// Combine chains that share a terminal variable: the first, intersected with the rest.
fn combine(mut chains: Vec<ChainPlan>) -> (ChainPlan, Vec<ChainPlan>) {
    let first = chains.remove(0);
    (first, chains)
}

fn with_combined(primary: &ChainPlan, others: &[ChainPlan], snap: &Snapshot) -> QuerySpec {
    let mut spec = primary.materialise(snap);
    for o in others {
        spec.steps.push(QueryStep::Intersect { other: Box::new(o.materialise(snap)) });
    }
    spec
}

/// Bind a parsed query.
pub fn lower(q: &Query) -> Result<Compiled> {
    // Constraint-form hyperedge patterns.
    let constraint: Vec<usize> = q
        .patterns
        .iter()
        .enumerate()
        .filter(|(_, p)| matches!(p.hops.last(), Some(Hop::Hyper { node: None, .. })))
        .map(|(i, _)| i)
        .collect();
    if constraint.len() > 1 {
        return unsupported("at most one hyperedge constraint pattern per query");
    }

    // Variable occurrence discipline: a variable may be bound once, or be the terminal of
    // several patterns (set intersection); anything else is a join.
    let mut seen: BTreeMap<&str, (usize, bool)> = BTreeMap::new(); // (occurrences, all terminal)
    for (pi, p) in q.patterns.iter().enumerate() {
        let is_constraint = constraint.contains(&pi);
        let nodes = if is_constraint { vec![&p.start] } else { nodes_of(p) };
        let term = if is_constraint { &p.start } else { terminal(p) };
        let mut in_chain = BTreeSet::new();
        for n in &nodes {
            if let Some(v) = &n.var {
                if !in_chain.insert(v.as_str()) {
                    return unsupported(format!(
                        "variable `{v}` appears twice in one pattern: a cycle/equality constraint is a join"
                    ));
                }
                let e = seen.entry(v.as_str()).or_insert((0, true));
                e.0 += 1;
                e.1 &= std::ptr::eq(*n, term);
            }
        }
    }
    for (v, (n, all_term)) in &seen {
        if *n > 1 && !all_term {
            return unsupported(format!(
                "variable `{v}` is shared by several patterns but is not the terminal node of each: that is a join, \
                 which MATCH does not expose (D-27/D-28; docs/design/09-v2-language.md section 5)"
            ));
        }
    }
    for p in &q.predicates {
        if !seen.contains_key(p.var.as_str()) {
            return bind_err(format!("predicate on unbound variable `{}`", p.var));
        }
    }

    if let Some(&ci) = constraint.first() {
        lower_hyper(q, ci)
    } else {
        lower_vertex(q)
    }
}

fn lower_vertex(q: &Query) -> Result<Compiled> {
    let tvar = terminal(&q.patterns[0]).var.clone();
    for p in &q.patterns {
        if terminal(p).var != tvar || (q.patterns.len() > 1 && tvar.is_none()) {
            return unsupported(
                "several MATCH patterns must end at the same named variable (their results are intersected); \
                 independent patterns would need a join",
            );
        }
    }
    let chains = q.patterns.iter().map(|p| lower_chain(p, &q.predicates)).collect::<Result<Vec<_>>>()?;
    let (primary, others) = combine(chains);

    let mut cols: Vec<String> = Vec::new();
    let (mut want_var, mut want_count) = (false, false);
    for r in &q.returns {
        let v = match r {
            ReturnItem::Var(v) => {
                want_var = true;
                v
            }
            ReturnItem::Prop(v, c) => {
                if !cols.contains(c) {
                    cols.push(c.clone());
                }
                v
            }
            ReturnItem::Count(v) => {
                want_count = true;
                v
            }
        };
        if Some(v) != tvar.as_ref() {
            return unsupported(format!(
                "RETURN of `{v}`: only the pattern's terminal variable can be projected; projecting an earlier \
                 variable is a binding-table (join) semantics the set-valued engine does not have"
            ));
        }
    }
    let shape = if want_count {
        if want_var || !cols.is_empty() || q.returns.len() != 1 {
            return unsupported("COUNT(v) cannot be combined with other RETURN items");
        }
        if q.limit.is_some() {
            return unsupported("LIMIT with COUNT");
        }
        Shape::Count
    } else if cols.is_empty() {
        Shape::Vertices { limit: q.limit }
    } else {
        Shape::Rows(cols, q.limit)
    };
    Ok(Compiled { program: Program::Vertex { primary, others, shape } })
}

fn lower_hyper(q: &Query, ci: usize) -> Result<Compiled> {
    let cp = &q.patterns[ci];
    let Some(Hop::Hyper { edge_var, hyper, roles, matrix, .. }) = cp.hops.last() else { unreachable!() };
    if cp.hops.len() != 1 {
        return unsupported("a hyperedge constraint pattern must be `(x) =[..]=` with no other hops");
    }
    if matrix.is_some() {
        return unsupported("USING MATRIX applies to co-membership hops `=[..]=(node)`, not to role constraints");
    }
    if !roles.iter().any(|r| r.var.is_some()) {
        return unsupported("a hyperedge constraint needs at least one bound role");
    }
    // Defining chains per variable (terminal nodes only; the constraint pattern defines its start).
    let mut by_var: BTreeMap<String, Vec<ChainPlan>> = BTreeMap::new();
    for (pi, p) in q.patterns.iter().enumerate() {
        let single;
        let pat = if pi == ci {
            single = Pattern { start: p.start.clone(), hops: Vec::new() };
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
    let role_vars: BTreeSet<&str> = roles.iter().filter_map(|r| r.var.as_deref()).collect();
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
        bindings: roles.iter().map(|r| (r.role.clone(), r.var.clone())).collect(),
        var_chains,
        ret: ret.expect("RETURN has at least one item"),
        limit: q.limit,
    };
    Ok(Compiled { program: Program::Hyper(program) })
}

impl Compiled {
    /// For a vertex-pattern query: the owned [`QuerySpec`] this lowers to against `snap`.
    /// `None` for hyperedge-constraint queries (they run several specs).
    pub fn spec(&self, snap: &Snapshot) -> Option<QuerySpec> {
        match &self.program {
            Program::Vertex { primary, others, shape } => {
                let mut spec = with_combined(primary, others, snap);
                if let Shape::Rows(cols, limit) = shape {
                    spec.steps.push(QueryStep::Gather { columns: cols.clone() });
                    if let Some(n) = limit {
                        spec.steps.push(QueryStep::Limit { n: *n });
                    }
                }
                Some(spec)
            }
            Program::Hyper(_) => None,
        }
    }

    /// The scope origins of the primary chain (for [`verify_scopes`] and plan inspection).
    pub fn origins(&self) -> Vec<Origin> {
        match &self.program {
            Program::Vertex { primary, others, .. } => {
                let mut o = primary.origins.clone();
                o.extend(others.iter().map(|_| Origin::Combine));
                o
            }
            Program::Hyper(_) => Vec::new(),
        }
    }

    /// Execute against `snap`.
    pub fn run(&self, snap: &Snapshot) -> Result<Output> {
        match &self.program {
            Program::Vertex { primary, others, shape } => {
                let mut spec = with_combined(primary, others, snap);
                match shape {
                    Shape::Count => Ok(Output::Count(snap.execute(&spec)?.count())),
                    Shape::Vertices { limit } => {
                        let mut v = snap.execute(&spec)?.vertices;
                        if let Some(n) = limit {
                            v.truncate(*n);
                        }
                        Ok(Output::Vertices(v))
                    }
                    Shape::Rows(cols, limit) => {
                        spec.steps.push(QueryStep::Gather { columns: cols.clone() });
                        if let Some(n) = limit {
                            spec.steps.push(QueryStep::Limit { n: *n });
                        }
                        let rows = snap.execute(&spec)?.rows.unwrap_or_default();
                        Ok(Output::Rows { columns: cols.clone(), rows })
                    }
                }
            }
            Program::Hyper(h) => run_hyper(h, snap),
        }
    }
}

fn run_hyper(h: &HyperProgram, snap: &Snapshot) -> Result<Output> {
    let declared = snap.roles(&h.hyper)?;
    for (role, _) in &h.bindings {
        if !declared.contains(role) {
            return Err(nodus::Error::UnknownRole { hyper: h.hyper.clone(), role: role.clone() }.into());
        }
    }
    let mut sets: BTreeMap<&str, Vec<VertexId>> = BTreeMap::new();
    for (v, (primary, others)) in &h.var_chains {
        sets.insert(v, snap.execute(&with_combined(primary, others, snap))?.vertices);
    }
    // Bound roles, multi-valued variable first (at most one: from_role/or_role then and_role).
    let mut bound: Vec<(&str, &Vec<VertexId>)> = Vec::new();
    for (role, var) in &h.bindings {
        if let Some(v) = var {
            bound.push((role, &sets[v.as_str()]));
        }
    }
    let multi = bound.iter().filter(|(_, s)| s.len() > 1).count();
    if multi > 1 {
        return unsupported(
            "at most one role variable may denote more than one vertex (role conjunction over two vertex sets is a \
             join)",
        );
    }
    let qualifying: Option<nodus::HyperEdgeQuery<'_>> = if bound.iter().any(|(_, s)| s.is_empty()) {
        None
    } else {
        bound.sort_by_key(|(_, s)| std::cmp::Reverse(s.len()));
        let (r0, s0) = bound[0];
        let mut q = snap.hyperedges_where(&h.hyper, r0, s0[0])?;
        for v in &s0[1..] {
            q = q.or_role(r0, *v)?;
        }
        for (r, s) in &bound[1..] {
            q = q.and_role(r, s[0])?;
        }
        Some(q)
    };
    let out = match (&h.ret, qualifying) {
        (HyperReturn::Edges, q) => {
            let mut e = q.map(|q| q.edges()).unwrap_or_default();
            if let Some(n) = h.limit {
                e.truncate(n);
            }
            Output::Edges(e)
        }
        (HyperReturn::Count, q) => Output::Count(q.map_or(0, |q| q.count())),
        (HyperReturn::Members(role), q) => {
            if !declared.contains(role) {
                return Err(nodus::Error::UnknownRole { hyper: h.hyper.clone(), role: role.clone() }.into());
            }
            Output::Vertices(match q {
                Some(q) => q.members(role)?,
                None => Vec::new(),
            })
        }
        (HyperReturn::Vars(vars), q) => {
            let mut out = Vec::new();
            for v in vars {
                let role = h.bindings.iter().find(|(_, bv)| bv.as_ref() == Some(v)).map(|(r, _)| r.clone());
                let members: BTreeSet<VertexId> = match (&q, role) {
                    (Some(q), Some(r)) => q.members(&r)?.into_iter().collect(),
                    _ => BTreeSet::new(),
                };
                out.push((v.clone(), sets[v.as_str()].iter().copied().filter(|x| members.contains(x)).collect()));
            }
            Output::VertexSets(out)
        }
    };
    Ok(out)
}
