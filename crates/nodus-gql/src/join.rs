//! The binding-table evaluator: multi-variable joins, edge identity, `OPTIONAL MATCH`,
//! grouping and aggregates, with a small statistics-driven planner.
//!
//! The engine's builder is one linear chain over one vertex set, so a query that needs
//! several bound variables at once cannot be a `QuerySpec`. It is evaluated here instead,
//! with the engine doing the per-variable and per-hop work:
//!
//! 1. **Candidate sets.** Every variable's labels and `WHERE` predicates are compiled to the
//!    same filter chain the set-valued path uses and run through the engine
//!    (`crate::binder::node_chain`). That is the *filter* side of filter-before-expand: a
//!    variable's constraints are applied when it is bound, never later.
//! 2. **Statistics.** The exact candidate sizes plus a sampled average degree per relation and
//!    direction give each step an estimated row count.
//! 3. **Cost-based order.** Starting from the variable with the fewest candidates, the planner
//!    greedily picks the cheapest hop out of the bound set (estimated rows x fan-out x the
//!    target's selectivity). A hop whose two ends are bound is a membership test and is taken
//!    at once. The chosen order may walk a hop backwards (from its target to its source); the
//!    emitted [`Origin`] list is checked with [`verify_scopes`], so a variable's filter is
//!    always bound before any hop leaves it, whatever order was chosen.
//! 4. **Execution.** Rows are extended step by step with the engine's own neighbour, reach and
//!    co-membership operators on one vertex at a time. `OPTIONAL MATCH` clauses run per
//!    outer row and bind nulls when they find nothing.
//!
//! # Semantics
//!
//! Matches are projected onto the variables the `RETURN` mentions and de-duplicated before
//! anything else (set semantics, like the set-valued path); aggregates and `COUNT` then run
//! over those distinct rows, grouped by the non-aggregate items. Rows come out sorted by the
//! projected bindings (vertex id order, nulls first). A join result over
//! [`JOIN_ROW_BUDGET`] intermediate rows is refused with [`GqlError::Eval`].

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use nodus::{
    ComembershipForm, Direction, EdgeId, MaxHops, QuerySpec, QueryStep, Snapshot, Value, VertexId,
};

use crate::ast::*;
use crate::binder::{
    bind_err, comembership_roles, node_chain, nodes_of, run_chain, unsupported, var_len_bounds, verify_scopes, Cell,
    Origin, Output,
};
use crate::error::{GqlError, Result};
use crate::ext;
use crate::value;

/// Upper bound on the rows any intermediate step may hold.
pub const JOIN_ROW_BUDGET: usize = 2_000_000;

#[derive(Debug, Clone)]
enum HopKind {
    Rel { relations: Vec<String>, dir: Direction, var_len: Option<(usize, MaxHops)> },
    Comembership { hyper: String, role_a: String, role_b: String, form: ComembershipForm },
    /// Undirected / wildcard / expression edges and quantified groups (see [`crate::ext`]).
    Ext(ext::ExtKind),
}

/// A pattern predicate of the main clause: a semi-join (`EXISTS`) or anti-join (`NOT EXISTS`)
/// against the inner clause `clause`, correlated through the variables `corr`.
#[derive(Debug, Clone)]
struct ExistsDef {
    clause: usize,
    negated: bool,
    corr: Vec<usize>,
}

#[derive(Debug, Clone)]
struct HopDef {
    from: usize,
    to: usize,
    kind: HopKind,
    edge_var: Option<usize>,
}

#[derive(Debug, Clone)]
struct ClauseDef {
    optional: bool,
    hops: Vec<HopDef>,
    /// Node variables of the clause, ascending.
    nodes: Vec<usize>,
    /// Edge variables bound by the clause.
    edges: Vec<usize>,
    labels: BTreeMap<usize, Vec<String>>,
    /// Label expressions (`:A|B`, `:!A`) per node variable.
    label_exprs: BTreeMap<usize, Vec<LabelExpr>>,
    preds: Vec<(usize, Predicate)>,
    /// Pattern predicates scoped to this clause (main clause only).
    exists: Vec<ExistsDef>,
    /// This clause is the inner pattern of a pattern predicate, not a pipeline stage.
    is_exists: bool,
    /// For an inner pattern: the outer variables it is correlated through.
    outer: BTreeSet<usize>,
}

#[derive(Debug, Clone)]
enum RetItem {
    Var(usize),
    Prop(usize, String),
    Count(usize),
    Agg(AggFn, usize, String),
}

/// A bound join-style query.
#[derive(Debug, Clone)]
pub struct JoinProgram {
    names: Vec<String>,
    is_edge: Vec<bool>,
    clauses: Vec<ClauseDef>,
    ret: Vec<RetItem>,
    columns: Vec<String>,
    limit: Option<usize>,
}

struct Registry {
    names: Vec<String>,
    is_edge: Vec<bool>,
    index: HashMap<String, usize>,
    anon: usize,
}

impl Registry {
    fn node(&mut self, n: &NodePattern) -> Result<usize> {
        match &n.var {
            Some(v) => {
                if let Some(&i) = self.index.get(v) {
                    if self.is_edge[i] {
                        return bind_err(format!("`{v}` is an edge variable and cannot also be a node"));
                    }
                    return Ok(i);
                }
                Ok(self.add(v.clone(), false))
            }
            None => {
                self.anon += 1;
                Ok(self.add(format!("_anon{}", self.anon), false))
            }
        }
    }
    fn edge(&mut self, v: &str) -> Result<usize> {
        if self.index.contains_key(v) {
            return bind_err(format!("edge variable `{v}` is already bound"));
        }
        Ok(self.add(v.to_string(), true))
    }
    fn add(&mut self, name: String, edge: bool) -> usize {
        let i = self.names.len();
        self.index.insert(name.clone(), i);
        self.names.push(name);
        self.is_edge.push(edge);
        i
    }
}

fn lower_clause(
    reg: &mut Registry,
    patterns: &[Pattern],
    preds: &[Predicate],
    optional: bool,
    earlier: &BTreeSet<usize>,
) -> Result<ClauseDef> {
    let mut c = ClauseDef {
        optional,
        hops: Vec::new(),
        nodes: Vec::new(),
        edges: Vec::new(),
        labels: BTreeMap::new(),
        label_exprs: BTreeMap::new(),
        preds: Vec::new(),
        exists: Vec::new(),
        is_exists: false,
        outer: BTreeSet::new(),
    };
    let mut nodes = BTreeSet::new();
    for p in patterns {
        if matches!(p.hops.last(), Some(Hop::Hyper { node: None, .. })) {
            return unsupported("a hyperedge constraint pattern cannot be combined with joins or OPTIONAL MATCH");
        }
        // Register node variables first so a later pattern may refer to an earlier one.
        let ids: Vec<usize> = nodes_of(p).into_iter().map(|n| reg.node(n)).collect::<Result<_>>()?;
        for (n, &id) in nodes_of(p).into_iter().zip(&ids) {
            nodes.insert(id);
            if let Some(l) = &n.label {
                let e = c.labels.entry(id).or_default();
                if !e.contains(l) {
                    e.push(l.clone());
                }
            }
            if let Some(x) = &n.label_expr {
                c.label_exprs.entry(id).or_default().push(x.clone());
            }
        }
        let mut prev = (0usize, &p.start);
        let mut k = 0;
        for h in &p.hops {
            match h {
                Hop::Bridge { .. } => return unsupported("WITH is only supported in set-valued queries"),
                Hop::Edge { dir, edge_var, relations, var_len, node } => {
                    k += 1;
                    let to = ids[k];
                    let d = match dir {
                        HopDir::Out => Direction::Forward,
                        HopDir::In => Direction::Reverse,
                    };
                    let vl = match var_len {
                        Some(v) => Some(var_len_bounds(v)?),
                        None => None,
                    };
                    let ev = match edge_var {
                        Some(v) => {
                            if relations.len() != 1 || var_len.is_some() {
                                return unsupported(
                                    "an edge variable needs a single relation and a single hop (`-[e:rel]->`)",
                                );
                            }
                            let i = reg.edge(v)?;
                            c.edges.push(i);
                            Some(i)
                        }
                        None => None,
                    };
                    c.hops.push(HopDef {
                        from: ids[prev.0],
                        to,
                        kind: HopKind::Rel { relations: relations.clone(), dir: d, var_len: vl },
                        edge_var: ev,
                    });
                    prev = (k, node);
                }
                Hop::Hyper { edge_var, hyper, roles, alternatives, matrix, node: Some(node), .. } => {
                    k += 1;
                    if !alternatives.is_empty() || edge_var.is_some() {
                        return unsupported("OR alternatives and hyperedge variables apply to `(x) =[..]=` constraints only");
                    }
                    let (role_a, role_b) = comembership_roles(roles, prev.1, node)?;
                    let form = match matrix {
                        None => ComembershipForm::Frontier,
                        Some(None) => ComembershipForm::matrix_default(),
                        Some(Some(b)) => ComembershipForm::Matrix { budget: *b },
                    };
                    c.hops.push(HopDef {
                        from: ids[prev.0],
                        to: ids[k],
                        kind: HopKind::Comembership { hyper: hyper.clone(), role_a, role_b, form },
                        edge_var: None,
                    });
                    prev = (k, node);
                }
                Hop::Hyper { node: None, .. } => return unsupported("a hyperedge constraint inside a join"),
                Hop::Ext { edge, node } => {
                    k += 1;
                    let kind = ext::lower_ext_edge(edge)?;
                    let ev = match &edge.edge_var {
                        Some(v) => {
                            let i = reg.edge(v)?;
                            c.edges.push(i);
                            Some(i)
                        }
                        None => None,
                    };
                    c.hops.push(HopDef {
                        from: ids[prev.0],
                        to: ids[k],
                        kind: HopKind::Ext(ext::ExtKind::Edge(kind)),
                        edge_var: ev,
                    });
                    prev = (k, node);
                }
                Hop::Group { inner, min, max, predicates, node, .. } => {
                    k += 1;
                    let g = ext::lower_group(inner, predicates, *min, *max)?;
                    c.hops.push(HopDef {
                        from: ids[prev.0],
                        to: ids[k],
                        kind: HopKind::Ext(ext::ExtKind::Group(g)),
                        edge_var: None,
                    });
                    prev = (k, node);
                }
            }
        }
    }
    for p in preds {
        let Some(&i) = reg.index.get(&p.var) else {
            return bind_err(format!("predicate on unbound variable `{}`", p.var));
        };
        if reg.is_edge[i] {
            return bind_err(format!("`{}` is an edge variable: edges have no property store", p.var));
        }
        if !nodes.contains(&i) && !earlier.contains(&i) {
            return bind_err(format!(
                "predicate on `{}`, which this clause does not bind (put it in the WHERE of the clause that does)",
                p.var
            ));
        }
        c.preds.push((i, p.clone()));
    }
    c.nodes = nodes.into_iter().collect();
    Ok(c)
}

pub(crate) fn lower_join(q: &Query) -> Result<JoinProgram> {
    let mut reg = Registry { names: Vec::new(), is_edge: Vec::new(), index: HashMap::new(), anon: 0 };
    let mut clauses = Vec::new();
    let mut earlier: BTreeSet<usize> = BTreeSet::new();
    let first = lower_clause(&mut reg, &q.patterns, &q.predicates, false, &earlier)?;
    earlier.extend(first.nodes.iter().chain(&first.edges));
    clauses.push(first);
    let mut exists_defs = Vec::new();
    for e in &q.exists {
        if !e.nested.is_empty() {
            return unsupported("a pattern predicate nested inside another pattern predicate");
        }
        let known: HashSet<String> = reg.index.keys().cloned().collect();
        let first_vars: BTreeSet<usize> = clauses[0].nodes.iter().chain(&clauses[0].edges).copied().collect();
        let mut c = lower_clause(&mut reg, &e.patterns, &e.predicates, false, &first_vars)?;
        let corr: BTreeSet<usize> = c.nodes.iter().copied().filter(|v| known.contains(&reg.names[*v])).collect();
        if let Some((v, _)) = c.preds.iter().find(|(v, _)| !c.nodes.contains(v)) {
            return bind_err(format!("predicate on `{}`, which the EXISTS pattern does not mention", reg.names[*v]));
        }
        for v in c.nodes.iter().chain(&c.edges).filter(|v| !corr.contains(v)) {
            reg.index.remove(&reg.names[*v]);
        }
        c.is_exists = true;
        c.outer = corr.clone();
        exists_defs.push(ExistsDef { clause: clauses.len(), negated: e.negated, corr: corr.into_iter().collect() });
        clauses.push(c);
    }
    clauses[0].exists = exists_defs;
    for o in &q.optionals {
        let c = lower_clause(&mut reg, &o.patterns, &o.predicates, true, &earlier)?;
        earlier.extend(c.nodes.iter().chain(&c.edges));
        clauses.push(c);
    }
    // Predicates of the main WHERE must be on variables of the first clause.
    for p in &q.predicates {
        let i = reg.index[&p.var];
        if !clauses[0].nodes.contains(&i) {
            return bind_err(format!(
                "predicate on `{}`, which is bound by an OPTIONAL MATCH: put it in that clause's WHERE",
                p.var
            ));
        }
    }
    let mut ret = Vec::new();
    let mut columns = Vec::new();
    let lookup = |v: &String| -> Result<usize> {
        match reg.index.get(v) {
            Some(&i) if !v.starts_with("_anon") => Ok(i),
            _ => bind_err(format!("RETURN of unbound variable `{v}`")),
        }
    };
    for r in &q.returns {
        match r {
            ReturnItem::Var(v) => {
                ret.push(RetItem::Var(lookup(v)?));
                columns.push(v.clone());
            }
            ReturnItem::Prop(v, c) => {
                let i = lookup(v)?;
                if reg.is_edge[i] {
                    return bind_err(format!("`{v}` is an edge variable: edges have no property store"));
                }
                ret.push(RetItem::Prop(i, c.clone()));
                columns.push(format!("{v}.{c}"));
            }
            ReturnItem::PathFn(f, v) => {
                return bind_err(format!(
                    "{f:?}({v}): path functions need a path variable declared as `{v} = (a)-[:r*]->(b)`"
                ));
            }
            ReturnItem::Count(v) => {
                ret.push(RetItem::Count(lookup(v)?));
                columns.push(format!("COUNT({v})"));
            }
            ReturnItem::Agg(f, v, c) => {
                let i = lookup(v)?;
                if reg.is_edge[i] {
                    return bind_err(format!("`{v}` is an edge variable: edges have no property store"));
                }
                ret.push(RetItem::Agg(*f, i, c.clone()));
                columns.push(format!("{}({v}.{c})", format!("{f:?}").to_ascii_uppercase()));
            }
        }
    }
    Ok(JoinProgram { names: reg.names, is_edge: reg.is_edge, clauses, ret, columns, limit: q.limit })
}

// --------------------------------------------------------------------------------------
// Planning
// --------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum StepKind {
    Scan { var: usize },
    Extend { hop: usize, forward: bool, target: usize },
    Verify { hop: usize },
    /// A pattern predicate (`clauses[0].exists[idx]`), placed as soon as its correlated
    /// variables are bound.
    Exists { idx: usize },
}

#[derive(Debug, Clone)]
struct ClausePlan {
    steps: Vec<(StepKind, f64)>,
    origins: Vec<Origin>,
}

type Cands = Vec<Option<BTreeSet<VertexId>>>;
type Succ = Rc<Vec<(VertexId, Option<EdgeId>)>>;

struct Ctx<'s> {
    snap: &'s Snapshot,
    prog: &'s JoinProgram,
    n: usize,
    all: Vec<VertexId>,
    /// Per clause, per variable: the candidate set (`None` = unconstrained).
    cands: Vec<Cands>,
    fan: RefCell<HashMap<(String, bool), f64>>,
    succ_cache: RefCell<HashMap<(usize, usize, bool, VertexId), Succ>>,
    ext: ext::Cache,
    /// Plans of the inner patterns of pattern predicates, by clause index.
    exists_plans: RefCell<HashMap<usize, Rc<ClausePlan>>>,
}

impl<'s> Ctx<'s> {
    fn new(snap: &'s Snapshot, prog: &'s JoinProgram) -> Result<Self> {
        let all = snap.vertices();
        let mut cands = Vec::new();
        for c in &prog.clauses {
            let mut per: Cands = vec![None; prog.names.len()];
            for &v in &c.nodes {
                let labels: &[String] = c.labels.get(&v).map_or(&[], Vec::as_slice);
                let preds: Vec<&Predicate> = c.preds.iter().filter(|(i, _)| *i == v).map(|(_, p)| p).collect();
                let exprs: &[LabelExpr] = c.label_exprs.get(&v).map_or(&[], Vec::as_slice);
                if labels.is_empty() && preds.is_empty() && exprs.is_empty() {
                    continue;
                }
                if !labels.is_empty() || !preds.is_empty() {
                    let chain = node_chain(&prog.names[v], labels, &preds);
                    per[v] = Some(run_chain(snap, &chain)?.into_iter().collect());
                }
                for x in exprs {
                    let set = ext::eval_label_expr(snap, x, &all)?;
                    per[v] = Some(match per[v].take() {
                        Some(prev) => prev.intersection(&set).copied().collect(),
                        None => set,
                    });
                }
            }
            cands.push(per);
        }
        Ok(Ctx {
            snap,
            prog,
            n: all.len().max(1),
            all,
            cands,
            fan: RefCell::new(HashMap::new()),
            succ_cache: RefCell::new(HashMap::new()),
            ext: ext::Cache::default(),
            exists_plans: RefCell::new(HashMap::new()),
        })
    }

    fn size(&self, ci: usize, var: usize) -> usize {
        self.cands[ci][var].as_ref().map_or(self.n, BTreeSet::len)
    }

    fn in_cand(&self, ci: usize, var: usize, v: VertexId) -> bool {
        self.cands[ci][var].as_ref().is_none_or(|s| s.contains(&v))
    }

    /// Sampled average degree of `rel` (out when `outgoing`).
    fn degree(&self, rel: &str, outgoing: bool) -> Result<f64> {
        let key = (rel.to_string(), outgoing);
        if let Some(f) = self.fan.borrow().get(&key) {
            return Ok(*f);
        }
        let stride = (self.all.len() / 64).max(1);
        let (mut sum, mut cnt) = (0u64, 0u64);
        for v in self.all.iter().step_by(stride) {
            sum += if outgoing { self.snap.degree_out(rel, *v)? } else { self.snap.degree_in(rel, *v)? };
            cnt += 1;
        }
        let f = if cnt == 0 { 0.0 } else { sum as f64 / cnt as f64 };
        self.fan.borrow_mut().insert(key, f);
        Ok(f)
    }

    /// Estimated successors per source vertex when traversing `hop` (`forward` = from its
    /// source variable to its target variable).
    fn fan_out(&self, hop: &HopDef, forward: bool) -> Result<f64> {
        let n = self.n as f64;
        Ok(match &hop.kind {
            HopKind::Rel { relations, dir, var_len } => {
                let d = if forward { *dir } else { flip(*dir) };
                let mut f = 0.0;
                for r in relations {
                    f += self.degree(r, d == Direction::Forward)?;
                }
                match var_len {
                    None => f,
                    Some((min, max)) => {
                        let top = match max {
                            MaxHops::Bounded(m) => (*m).min(8),
                            _ => 8,
                        };
                        let mut total = 0.0;
                        let mut p = 1.0f64;
                        for k in 1..=top {
                            p = (p * f).min(n);
                            if k >= *min {
                                total += p;
                            }
                        }
                        total.min(n)
                    }
                }
            }
            HopKind::Comembership { .. } => n.sqrt().max(1.0),
            HopKind::Ext(k) => ext::fan_out(self.snap, &self.ext, k, forward, n, &|r, o| self.degree(r, o))?,
        })
    }
}

fn flip(d: Direction) -> Direction {
    match d {
        Direction::Forward => Direction::Reverse,
        Direction::Reverse => Direction::Forward,
    }
}

fn plan_clause(ctx: &Ctx<'_>, ci: usize, bound_in: &BTreeSet<usize>) -> Result<ClausePlan> {
    let c = &ctx.prog.clauses[ci];
    let names = &ctx.prog.names;
    let n = ctx.n as f64;
    let mut bound = bound_in.clone();
    let mut remaining: Vec<usize> = (0..c.hops.len()).collect();
    let mut steps = Vec::new();
    let mut origins = Vec::new();
    let mut rows = 1.0f64;
    let mut pending: Vec<usize> = (0..c.exists.len()).collect();
    let mut last: Option<usize> = None;
    loop {
        // Pattern predicates whose correlated variables are all bound: a filter scoped to the
        // variable bound last, so it precedes every later hop out of it (filter-before-expand).
        let ready: Vec<usize> =
            pending.iter().copied().filter(|&i| c.exists[i].corr.iter().all(|v| bound.contains(v))).collect();
        for i in ready {
            steps.push((StepKind::Exists { idx: i }, rows));
            origins.push(match last {
                Some(l) => Origin::Filter { var: Some(names[l].clone()) },
                None => Origin::Shape,
            });
            pending.retain(|x| *x != i);
        }
        // Membership tests first: both ends bound.
        let mut progressed = true;
        while progressed {
            progressed = false;
            for h in remaining.clone() {
                let hd = &c.hops[h];
                if bound.contains(&hd.from) && bound.contains(&hd.to) {
                    steps.push((StepKind::Verify { hop: h }, rows));
                    origins.push(Origin::Hop { from: Some(names[hd.from].clone()), to: Some(names[hd.to].clone()) });
                    if let Some(e) = hd.edge_var {
                        bound.insert(e);
                    }
                    remaining.retain(|x| *x != h);
                    progressed = true;
                }
            }
        }
        // Cheapest extension out of the bound set.
        let mut best: Option<(f64, usize, bool, usize)> = None;
        for &h in &remaining {
            let hd = &c.hops[h];
            let (forward, target) = if bound.contains(&hd.from) {
                (true, hd.to)
            } else if bound.contains(&hd.to) {
                (false, hd.from)
            } else {
                continue;
            };
            let sel = ctx.size(ci, target) as f64 / n;
            let cost = rows * ctx.fan_out(hd, forward)? * sel;
            if best.is_none_or(|b| cost < b.0) {
                best = Some((cost, h, forward, target));
            }
        }
        if let Some((cost, h, forward, target)) = best {
            let hd = &c.hops[h];
            let src = if forward { hd.from } else { hd.to };
            steps.push((StepKind::Extend { hop: h, forward, target }, cost));
            origins.push(Origin::Hop { from: Some(names[src].clone()), to: Some(names[target].clone()) });
            origins.push(Origin::Filter { var: Some(names[target].clone()) });
            bound.insert(target);
            last = Some(target);
            if let Some(e) = hd.edge_var {
                bound.insert(e);
            }
            remaining.retain(|x| *x != h);
            rows = cost;
            continue;
        }
        // Nothing connected: scan the smallest unbound variable (first start, or a cross product).
        let next = c.nodes.iter().copied().filter(|v| !bound.contains(v)).min_by_key(|v| (ctx.size(ci, *v), *v));
        match next {
            Some(v) => {
                rows *= ctx.size(ci, v) as f64;
                steps.push((StepKind::Scan { var: v }, rows));
                origins.push(Origin::Filter { var: Some(names[v].clone()) });
                bound.insert(v);
                last = Some(v);
            }
            None => break,
        }
    }
    verify_scopes(&origins).map_err(|m| GqlError::Bind(format!("internal scope violation: {m}")))?;
    Ok(ClausePlan { steps, origins })
}

/// Variables bound once clauses `0..ci` have run.
fn bound_before(prog: &JoinProgram, ci: usize) -> BTreeSet<usize> {
    if prog.clauses[ci].is_exists {
        return prog.clauses[ci].outer.clone();
    }
    prog.clauses[..ci].iter().filter(|c| !c.is_exists).flat_map(|c| c.nodes.iter().chain(&c.edges)).copied().collect()
}

fn plan_all(ctx: &Ctx<'_>) -> Result<Vec<ClausePlan>> {
    (0..ctx.prog.clauses.len()).map(|ci| plan_clause(ctx, ci, &bound_before(ctx.prog, ci))).collect()
}

pub(crate) fn plan_origins(prog: &JoinProgram, snap: &Snapshot) -> Result<Vec<Origin>> {
    let ctx = Ctx::new(snap, prog)?;
    let plans = plan_all(&ctx)?;
    let all: Vec<Origin> = plans.into_iter().flat_map(|p| p.origins).collect();
    verify_scopes(&all).map_err(|m| GqlError::Bind(format!("internal scope violation: {m}")))?;
    Ok(all)
}

pub(crate) fn explain(prog: &JoinProgram, snap: &Snapshot) -> Result<String> {
    let ctx = Ctx::new(snap, prog)?;
    let plans = plan_all(&ctx)?;
    let mut out = String::new();
    for (ci, p) in plans.iter().enumerate() {
        out.push_str(&explain_clause_plan(&ctx, ci, p));
    }
    Ok(out)
}

fn explain_clause_plan(ctx: &Ctx<'_>, ci: usize, p: &ClausePlan) -> String {
    let prog = ctx.prog;
    let c = &prog.clauses[ci];
    let mut out = String::new();
    let kind = if c.is_exists {
        "exists"
    } else if c.optional {
        "optional"
    } else {
        "match"
    };
    out.push_str(&format!("{kind} clause {ci}\n"));
    for (s, est) in &p.steps {
        let line = match s {
            StepKind::Scan { var } => format!("scan {} (candidates {})", prog.names[*var], ctx.size(ci, *var)),
            StepKind::Extend { hop, forward, target } => {
                let h = &c.hops[*hop];
                let src = if *forward { h.from } else { h.to };
                format!(
                    "extend {} -> {} via {}{}",
                    prog.names[src],
                    prog.names[*target],
                    describe(&h.kind),
                    if *forward { "" } else { " (reversed)" }
                )
            }
            StepKind::Verify { hop } => {
                let h = &c.hops[*hop];
                format!("verify {} - {} via {}", prog.names[h.from], prog.names[h.to], describe(&h.kind))
            }
            StepKind::Exists { idx } => {
                let e = &c.exists[*idx];
                let corr: Vec<&str> = e.corr.iter().map(|v| prog.names[*v].as_str()).collect();
                format!(
                    "{} (clause {}) correlated on [{}]",
                    if e.negated { "anti-join NOT EXISTS" } else { "semi-join EXISTS" },
                    e.clause,
                    corr.join(", ")
                )
            }
        };
        out.push_str(&format!("  {line}  est rows {est:.1}\n"));
    }
    out
}

fn describe(k: &HopKind) -> String {
    match k {
        HopKind::Rel { relations, dir, var_len } => {
            let arrow = if *dir == Direction::Forward { "->" } else { "<-" };
            let vl = match var_len {
                None => String::new(),
                Some((min, MaxHops::Bounded(m))) => format!("*{min}..{m}"),
                Some((min, _)) => format!("*{min}.."),
            };
            format!("[{}{vl}]{arrow}", relations.join("|"))
        }
        HopKind::Comembership { hyper, .. } => format!("co-membership({hyper})"),
        HopKind::Ext(k) => ext::describe(k),
    }
}

// --------------------------------------------------------------------------------------
// Execution
// --------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Bind {
    Unbound,
    Null,
    V(VertexId),
    E(EdgeId),
    /// An interned scalar (a `WITH` alias); only the staged pipeline binds it.
    S(usize),
}

pub(crate) type Row = Vec<Bind>;

pub(crate) fn budget(len: usize) -> Result<()> {
    if len > JOIN_ROW_BUDGET {
        Err(GqlError::Eval(format!(
            "join intermediate result exceeds {JOIN_ROW_BUDGET} rows: constrain a variable with a label or WHERE"
        )))
    } else {
        Ok(())
    }
}

impl Ctx<'_> {
    fn succ(&self, ci: usize, hop: usize, forward: bool, v: VertexId) -> Result<Succ> {
        let key = (ci, hop, forward, v);
        if let Some(r) = self.succ_cache.borrow().get(&key) {
            return Ok(Rc::clone(r));
        }
        let hd = &self.prog.clauses[ci].hops[hop];
        let out: Vec<(VertexId, Option<EdgeId>)> = match &hd.kind {
            HopKind::Rel { relations, dir, var_len } => {
                let d = if forward { *dir } else { flip(*dir) };
                if relations.len() == 1 && var_len.is_none() {
                    let rel = &relations[0];
                    let ns = match d {
                        Direction::Forward => self.snap.neighbours_out(rel, v)?,
                        Direction::Reverse => self.snap.neighbours_in(rel, v)?,
                    };
                    if hd.edge_var.is_some() {
                        let mut out = Vec::new();
                        for n in ns {
                            let (s, t) = if d == Direction::Forward { (v, n) } else { (n, v) };
                            for e in self.snap.edges_between(rel, s, t)? {
                                out.push((n, Some(e)));
                            }
                        }
                        out
                    } else {
                        ns.into_iter().map(|n| (n, None)).collect()
                    }
                } else {
                    let step = match var_len {
                        Some((min, max)) => QueryStep::Reach { relations: relations.clone(), min: *min, max: *max, dir: d },
                        None => QueryStep::Reach {
                            relations: relations.clone(),
                            min: 1,
                            max: MaxHops::Bounded(1),
                            dir: d,
                        },
                    };
                    let r = self.snap.execute(&QuerySpec::from_vertices(vec![v]).push(step))?;
                    r.vertices.into_iter().map(|n| (n, None)).collect()
                }
            }
            HopKind::Ext(k) => ext::succ(self.snap, &self.ext, k, (ci, hop), forward, v, &self.all)?,
            HopKind::Comembership { hyper, role_a, role_b, form } => {
                let (ra, rb) = if forward { (role_a, role_b) } else { (role_b, role_a) };
                let step = QueryStep::Comembership {
                    hyper: hyper.clone(),
                    role_a: ra.clone(),
                    role_b: rb.clone(),
                    form: *form,
                };
                let r = self.snap.execute(&QuerySpec::from_vertices(vec![v]).push(step))?;
                r.vertices.into_iter().map(|n| (n, None)).collect()
            }
        };
        let rc = Rc::new(out);
        self.succ_cache.borrow_mut().insert(key, Rc::clone(&rc));
        Ok(rc)
    }

    fn apply(&self, ci: usize, step: &StepKind, rows: Vec<Row>) -> Result<Vec<Row>> {
        let c = &self.prog.clauses[ci];
        let mut out = Vec::new();
        match step {
            StepKind::Scan { var } => {
                let list: Vec<VertexId> = match &self.cands[ci][*var] {
                    Some(s) => s.iter().copied().collect(),
                    None => self.all.clone(),
                };
                for r in &rows {
                    for v in &list {
                        let mut nr = r.clone();
                        nr[*var] = Bind::V(*v);
                        out.push(nr);
                        budget(out.len())?;
                    }
                }
            }
            StepKind::Extend { hop, forward, target } => {
                let hd = &c.hops[*hop];
                let src = if *forward { hd.from } else { hd.to };
                for r in &rows {
                    let Bind::V(sv) = r[src] else { continue };
                    for (t, e) in self.succ(ci, *hop, *forward, sv)?.iter() {
                        if !self.in_cand(ci, *target, *t) {
                            continue;
                        }
                        let mut nr = r.clone();
                        nr[*target] = Bind::V(*t);
                        if let (Some(ev), Some(e)) = (hd.edge_var, e) {
                            nr[ev] = Bind::E(*e);
                        }
                        out.push(nr);
                        budget(out.len())?;
                    }
                }
            }
            StepKind::Exists { idx } => {
                let e = &c.exists[*idx];
                let plan = Rc::clone(self.exists_plans.borrow().get(&e.clause).expect("inner pattern is planned"));
                for r in rows {
                    let found = !self.run_clause(e.clause, &plan, vec![r.clone()])?.is_empty();
                    if found != e.negated {
                        out.push(r);
                    }
                }
            }
            StepKind::Verify { hop } => {
                let hd = &c.hops[*hop];
                for r in &rows {
                    let (Bind::V(a), Bind::V(b)) = (r[hd.from], r[hd.to]) else { continue };
                    if hd.edge_var.is_none() {
                        if self.linked(ci, *hop, a, b)? {
                            out.push(r.clone());
                        }
                    } else {
                        for (t, e) in self.succ(ci, *hop, true, a)?.iter() {
                            if *t == b {
                                let mut nr = r.clone();
                                if let (Some(ev), Some(e)) = (hd.edge_var, e) {
                                    nr[ev] = Bind::E(*e);
                                }
                                out.push(nr);
                                budget(out.len())?;
                            }
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    fn linked(&self, ci: usize, hop: usize, a: VertexId, b: VertexId) -> Result<bool> {
        let hd = &self.prog.clauses[ci].hops[hop];
        if let HopKind::Rel { relations, dir, var_len: None } = &hd.kind {
            if relations.len() == 1 {
                let (s, t) = if *dir == Direction::Forward { (a, b) } else { (b, a) };
                return Ok(self.snap.has_edge(&relations[0], s, t)?);
            }
        }
        Ok(self.succ(ci, hop, true, a)?.iter().any(|(t, _)| *t == b))
    }

    fn run_clause(&self, ci: usize, plan: &ClausePlan, input: Vec<Row>) -> Result<Vec<Row>> {
        self.run_clause_in(ci, plan, input, &bound_before(self.prog, ci))
    }

    /// [`Ctx::run_clause`] with an explicit set of already-bound variables (the staged
    /// pipeline drops variables at a `WITH`, so "bound" is not "bound by an earlier clause").
    fn run_clause_in(
        &self,
        ci: usize,
        plan: &ClausePlan,
        input: Vec<Row>,
        bound: &BTreeSet<usize>,
    ) -> Result<Vec<Row>> {
        let c = &self.prog.clauses[ci];
        let steps: Vec<&StepKind> = plan.steps.iter().map(|(s, _)| s).collect();
        // A bound variable must satisfy this clause's own constraints on it.
        let outer_ok = |r: &Row| {
            c.nodes.iter().filter(|v| bound.contains(v)).all(|v| match (&self.cands[ci][*v], r[*v]) {
                (None, _) => true,
                (Some(s), Bind::V(x)) => s.contains(&x),
                (Some(_), _) => false,
            })
        };
        if !c.optional {
            let mut rows: Vec<Row> = input.into_iter().filter(outer_ok).collect();
            for s in steps {
                rows = self.apply(ci, s, rows)?;
                if rows.is_empty() {
                    break;
                }
            }
            return Ok(rows);
        }
        let mut out = Vec::new();
        for r in input {
            let mut ext = if outer_ok(&r) { vec![r.clone()] } else { Vec::new() };
            for s in &steps {
                if ext.is_empty() {
                    break;
                }
                ext = self.apply(ci, s, ext)?;
            }
            if ext.is_empty() {
                let mut nr = r;
                for v in c.nodes.iter().chain(&c.edges) {
                    if !bound.contains(v) {
                        nr[*v] = Bind::Null;
                    }
                }
                out.push(nr);
            } else {
                out.extend(ext);
            }
            budget(out.len())?;
        }
        Ok(out)
    }
}

// --------------------------------------------------------------------------------------
// RETURN: projection, grouping, aggregates
// --------------------------------------------------------------------------------------

/// A total order over cells, for sorting and grouping.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Key {
    Null,
    V(VertexId),
    E(EdgeId),
    Bool(bool),
    Int(i64),
    Float(i64),
    Time(i64),
    Str(String),
    Other(String),
}

fn float_key(x: f64) -> i64 {
    let b = x.to_bits() as i64;
    b ^ ((((b >> 63) as u64) >> 1) as i64)
}

pub(crate) fn key(c: &Cell) -> Key {
    match c {
        Cell::Null => Key::Null,
        Cell::Path(_) | Cell::List(_) | Cell::Step(_) => Key::Other(format!("{c:?}")),
        Cell::Vertex(v) => Key::V(*v),
        Cell::Edge(e) => Key::E(*e),
        Cell::Value(Value::Null) => Key::Null,
        Cell::Value(Value::Bool(b)) => Key::Bool(*b),
        Cell::Value(Value::I64(n)) => Key::Int(*n),
        Cell::Value(Value::F64(x)) => Key::Float(float_key(*x)),
        Cell::Value(Value::Timestamp(t)) => Key::Time(*t),
        Cell::Value(Value::String(s)) => Key::Str(s.clone()),
        Cell::Value(other) => Key::Other(format!("{other:?}")),
    }
}

pub(crate) fn aggregate(f: AggFn, vals: &[Value]) -> Result<Cell> {
    let nums = |vals: &[Value]| -> Result<Vec<f64>> {
        vals.iter()
            .map(|v| match v {
                Value::I64(n) => Ok(*n as f64),
                Value::F64(x) => Ok(*x),
                other => Err(GqlError::Eval(format!("{f:?} over a non-numeric value {other:?}"))),
            })
            .collect()
    };
    if vals.is_empty() {
        return Ok(Cell::Null);
    }
    Ok(match f {
        AggFn::Sum => {
            if vals.iter().all(|v| matches!(v, Value::I64(_))) {
                let mut s: i64 = 0;
                for v in vals {
                    if let Value::I64(n) = v {
                        s = s.checked_add(*n).ok_or_else(|| GqlError::Eval("SUM overflows i64".into()))?;
                    }
                }
                Cell::Value(Value::I64(s))
            } else {
                Cell::Value(Value::F64(nums(vals)?.iter().sum()))
            }
        }
        AggFn::Avg => {
            let n = nums(vals)?;
            Cell::Value(Value::F64(n.iter().sum::<f64>() / n.len() as f64))
        }
        AggFn::Min | AggFn::Max => {
            let mut best = &vals[0];
            for v in &vals[1..] {
                match value::compare(v, best) {
                    Some(o) => {
                        if (f == AggFn::Min && o.is_lt()) || (f == AggFn::Max && o.is_gt()) {
                            best = v;
                        }
                    }
                    None => return Err(GqlError::Eval(format!("{f:?} over incomparable values {v:?} / {best:?}"))),
                }
            }
            Cell::Value(best.clone())
        }
    })
}

pub(crate) fn run(prog: &JoinProgram, snap: &Snapshot) -> Result<Output> {
    let ctx = Ctx::new(snap, prog)?;
    let plans = plan_all(&ctx)?;
    for (ci, plan) in plans.iter().enumerate() {
        if prog.clauses[ci].is_exists {
            ctx.exists_plans.borrow_mut().insert(ci, Rc::new(plan.clone()));
        }
    }
    let mut rows: Vec<Row> = vec![vec![Bind::Unbound; prog.names.len()]];
    for (ci, plan) in plans.iter().enumerate() {
        if prog.clauses[ci].is_exists {
            continue;
        }
        rows = ctx.run_clause(ci, plan, rows)?;
        if rows.is_empty() && !prog.clauses[ci].optional {
            break;
        }
    }
    finish(prog, snap, rows)
}

fn var_of(it: &RetItem) -> usize {
    match it {
        RetItem::Var(v) | RetItem::Prop(v, _) | RetItem::Count(v) | RetItem::Agg(_, v, _) => *v,
    }
}

fn cell_of(snap: &Snapshot, b: Bind, col: Option<&str>) -> Result<Cell> {
    Ok(match (b, col) {
        (Bind::V(v), None) => Cell::Vertex(v),
        (Bind::E(e), None) => Cell::Edge(e),
        (Bind::V(v), Some(c)) => match snap.get_property(v, c)? {
            Some(Value::Null) | None => Cell::Null,
            Some(x) => Cell::Value(x),
        },
        _ => Cell::Null,
    })
}

fn finish(prog: &JoinProgram, snap: &Snapshot, rows: Vec<Row>) -> Result<Output> {
    let has_optional = prog.clauses.iter().any(|c| c.optional);
    // Distinct projection onto the returned variables.
    let mut refs: Vec<usize> = Vec::new();
    for it in &prog.ret {
        let v = var_of(it);
        if !refs.contains(&v) {
            refs.push(v);
        }
    }
    let pos = |v: usize| refs.iter().position(|x| *x == v).expect("referenced");
    let projected: BTreeSet<Vec<Bind>> = rows.iter().map(|r| refs.iter().map(|v| r[*v]).collect()).collect();

    let has_agg = prog.ret.iter().any(|i| matches!(i, RetItem::Count(_) | RetItem::Agg(..)));
    if !has_agg {
        if let [RetItem::Var(v)] = prog.ret.as_slice() {
            if !has_optional {
                let p = pos(*v);
                let mut vs: Vec<VertexId> = Vec::new();
                let mut es: Vec<EdgeId> = Vec::new();
                for r in &projected {
                    match r[p] {
                        Bind::V(x) => vs.push(x),
                        Bind::E(x) => es.push(x),
                        _ => {}
                    }
                }
                if prog.is_edge[*v] {
                    es.sort();
                    es.dedup();
                    if let Some(n) = prog.limit {
                        es.truncate(n);
                    }
                    return Ok(Output::Edges(es));
                }
                vs.sort();
                vs.dedup();
                if let Some(n) = prog.limit {
                    vs.truncate(n);
                }
                return Ok(Output::Vertices(vs));
            }
        }
        let mut out = Vec::new();
        for r in &projected {
            let mut cells = Vec::new();
            for it in &prog.ret {
                cells.push(match it {
                    RetItem::Var(v) => cell_of(snap, r[pos(*v)], None)?,
                    RetItem::Prop(v, c) => cell_of(snap, r[pos(*v)], Some(c))?,
                    _ => unreachable!("no aggregates"),
                });
            }
            out.push(cells);
        }
        if let Some(n) = prog.limit {
            out.truncate(n);
        }
        return Ok(Output::Table { columns: prog.columns.clone(), rows: out });
    }

    // Grouping: non-aggregate items are the key.
    struct Group {
        key_cells: Vec<Cell>,
        counts: Vec<usize>,
        vals: Vec<Vec<Value>>,
    }
    let mut groups: BTreeMap<Vec<Key>, Group> = BTreeMap::new();
    for r in &projected {
        let mut key_cells = Vec::new();
        for it in &prog.ret {
            match it {
                RetItem::Var(v) => key_cells.push(cell_of(snap, r[pos(*v)], None)?),
                RetItem::Prop(v, c) => key_cells.push(cell_of(snap, r[pos(*v)], Some(c))?),
                _ => {}
            }
        }
        let k: Vec<Key> = key_cells.iter().map(key).collect();
        let g = groups.entry(k).or_insert_with(|| Group {
            key_cells,
            counts: vec![0; prog.ret.len()],
            vals: vec![Vec::new(); prog.ret.len()],
        });
        for (i, it) in prog.ret.iter().enumerate() {
            match it {
                RetItem::Count(v) => {
                    if matches!(r[pos(*v)], Bind::V(_) | Bind::E(_)) {
                        g.counts[i] += 1;
                    }
                }
                RetItem::Agg(_, v, c) => {
                    if let Cell::Value(x) = cell_of(snap, r[pos(*v)], Some(c))? {
                        g.vals[i].push(x);
                    }
                }
                _ => {}
            }
        }
    }
    let sole_count = matches!(prog.ret.as_slice(), [RetItem::Count(_)]);
    if groups.is_empty() && prog.ret.iter().all(|i| matches!(i, RetItem::Count(_) | RetItem::Agg(..))) {
        // An aggregate-only query over no rows still has one (empty) group.
        groups.insert(
            Vec::new(),
            Group { key_cells: Vec::new(), counts: vec![0; prog.ret.len()], vals: vec![Vec::new(); prog.ret.len()] },
        );
    }
    let mut out = Vec::new();
    for g in groups.values() {
        let mut cells = Vec::new();
        let mut kc = g.key_cells.iter();
        for (i, it) in prog.ret.iter().enumerate() {
            cells.push(match it {
                RetItem::Var(_) | RetItem::Prop(..) => kc.next().expect("key cell").clone(),
                RetItem::Count(_) => Cell::Value(Value::I64(g.counts[i] as i64)),
                RetItem::Agg(f, _, _) => aggregate(*f, &g.vals[i])?,
            });
        }
        out.push(cells);
    }
    if sole_count && out.len() == 1 {
        if let Cell::Value(Value::I64(n)) = &out[0][0] {
            return Ok(Output::Count(*n as usize));
        }
    }
    if let Some(n) = prog.limit {
        out.truncate(n);
    }
    Ok(Output::Table { columns: prog.columns.clone(), rows: out })
}

// --------------------------------------------------------------------------------------
// Hooks for the staged pipeline (`crate::pipeline`): lower clauses against an explicit scope
// and run them with an explicit bound set. Appended here so the evaluator above stays as is.
// --------------------------------------------------------------------------------------

/// What lowering one clause bound.
pub(crate) struct ClauseInfo {
    /// The clause's index in the finished [`JoinProgram`].
    pub(crate) index: usize,
    /// Variables the clause introduced: `(name, id, is_edge)`; anonymous ones are omitted.
    pub(crate) new_vars: Vec<(String, usize, bool)>,
}

/// Incrementally builds the clause list of a staged query.
pub(crate) struct StageBuilder {
    reg: Registry,
    clauses: Vec<ClauseDef>,
}

impl StageBuilder {
    pub(crate) fn new() -> Self {
        StageBuilder {
            reg: Registry { names: Vec::new(), is_edge: Vec::new(), index: HashMap::new(), anon: 0 },
            clauses: Vec::new(),
        }
    }

    /// A fresh variable slot (a `WITH` output, or a carried copy).
    pub(crate) fn add_var(&mut self, name: &str, is_edge: bool) -> usize {
        self.reg.add(name.to_string(), is_edge)
    }

    pub(crate) fn var_count(&self) -> usize {
        self.reg.names.len()
    }

    /// Lower one `MATCH` / `OPTIONAL MATCH` clause. `visible` maps the names of node and edge
    /// variables in scope to their slots; `preds` must be on variables of `patterns`.
    pub(crate) fn clause(
        &mut self,
        visible: &BTreeMap<String, usize>,
        patterns: &[Pattern],
        preds: &[Predicate],
        optional: bool,
    ) -> Result<ClauseInfo> {
        self.reg.index = visible.iter().map(|(k, v)| (k.clone(), *v)).collect();
        let earlier: BTreeSet<usize> = visible.values().copied().collect();
        let c = lower_clause(&mut self.reg, patterns, preds, optional, &earlier)?;
        let new_vars = self
            .reg
            .index
            .iter()
            .filter(|(k, _)| !visible.contains_key(*k) && !k.starts_with("_anon"))
            .map(|(k, v)| (k.clone(), *v, self.reg.is_edge[*v]))
            .collect();
        self.clauses.push(c);
        Ok(ClauseInfo { index: self.clauses.len() - 1, new_vars })
    }

    pub(crate) fn finish(self) -> JoinProgram {
        JoinProgram {
            names: self.reg.names,
            is_edge: self.reg.is_edge,
            clauses: self.clauses,
            ret: Vec::new(),
            columns: Vec::new(),
            limit: None,
        }
    }
}

/// A prepared evaluation context over a staged program.
pub(crate) struct Staged<'s> {
    ctx: Ctx<'s>,
}

impl<'s> Staged<'s> {
    pub(crate) fn new(snap: &'s Snapshot, prog: &'s JoinProgram) -> Result<Self> {
        Ok(Staged { ctx: Ctx::new(snap, prog)? })
    }

    /// Plan (cost-based, scope-verified) and run clause `ci` over `rows` with `bound` already
    /// bound.
    pub(crate) fn run_clause(&self, ci: usize, bound: &BTreeSet<usize>, rows: Vec<Row>) -> Result<Vec<Row>> {
        let plan = plan_clause(&self.ctx, ci, bound)?;
        self.ctx.run_clause_in(ci, &plan, rows, bound)
    }

    pub(crate) fn plan_origins(&self, ci: usize, bound: &BTreeSet<usize>) -> Result<Vec<Origin>> {
        Ok(plan_clause(&self.ctx, ci, bound)?.origins)
    }

    pub(crate) fn explain_clause(&self, ci: usize, bound: &BTreeSet<usize>) -> Result<String> {
        Ok(explain_clause_plan(&self.ctx, ci, &plan_clause(&self.ctx, ci, bound)?))
    }
}
