//! The pattern lane: label expressions, undirected edges, relation wildcards / negation,
//! quantified path patterns (their runtime), shared by the binding-table evaluator
//! ([`crate::join`]).
//!
//! * **Label expressions** (`:A|B`, `:A&B`, `:!A`, `:(A|B)&!C`) are set algebra over the
//!   facade's per-label columns: each name is the engine's label scan, `!` is the complement
//!   against the live vertices, `&` / `|` intersect / unite. The result is a candidate set, so
//!   it is applied when the variable is bound (filter-before-expand is unchanged).
//! * **Relation expressions** (`-[]->`, `-[:!r]->`, `-[:!(r|s)]-`) are evaluated over the
//!   *declared binary relations* of the snapshot (structural and identified; hyper-relations
//!   are not edges). A name that is not declared is an engine `UnknownName` error, also under
//!   `!`.
//! * **Undirected hops** step along either direction of every selected relation. A
//!   variable-length undirected hop is a walk whose every step may take either direction (it
//!   is evaluated here per frontier, since the engine's `Reach` has one direction).
//! * **Quantified groups** `((a)-[:r]->(b)){m,n}`: the inner chain is a relation on vertices
//!   (start node to end node, every inner node's label/predicate constraints holding); the
//!   hop is its `m..n`-fold composition, with walk semantics (as `*`), `{0,..}` including the
//!   identity. The inner variables are group-local: they cannot be returned or referenced.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use nodus::{Direction, EdgeId, MaxHops, QuerySpec, QueryStep, Snapshot, VertexId};

use crate::ast::*;
use crate::binder::{bind_err, node_chain, run_chain, unsupported, var_len_bounds};
use crate::error::Result;

/// One edge-like step: a relation expression, a direction and an optional repetition.
#[derive(Debug, Clone)]
pub(crate) struct ExtHop {
    pub(crate) dir: ExtDir,
    /// `None` is the wildcard.
    pub(crate) rels: Option<LabelExpr>,
    pub(crate) var_len: Option<(usize, MaxHops)>,
    pub(crate) has_edge_var: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct GroupNode {
    pub(crate) labels: Vec<String>,
    pub(crate) label_exprs: Vec<LabelExpr>,
    pub(crate) preds: Vec<Predicate>,
}

#[derive(Debug, Clone)]
pub(crate) struct GroupDef {
    pub(crate) nodes: Vec<GroupNode>,
    /// `hops[i]` connects `nodes[i]` to `nodes[i + 1]`.
    pub(crate) hops: Vec<ExtHop>,
    pub(crate) min: usize,
    pub(crate) max: Option<usize>,
}

/// An evaluator-side hop kind.
#[derive(Debug, Clone)]
pub(crate) enum ExtKind {
    Edge(ExtHop),
    Group(GroupDef),
}

/// Whether `q` uses any construct of this lane (so only the binding-table evaluator can run it).
pub(crate) fn uses_ext(q: &Query) -> bool {
    !q.exists.is_empty()
        || q.patterns.iter().chain(q.optionals.iter().flat_map(|o| &o.patterns)).any(pattern_uses_ext)
}

fn pattern_uses_ext(p: &Pattern) -> bool {
    p.start.label_expr.is_some()
        || p.hops.iter().any(|h| match h {
            Hop::Ext { .. } | Hop::Group { .. } => true,
            Hop::Edge { node, .. } => node.label_expr.is_some(),
            Hop::Hyper { node, .. } => node.as_ref().is_some_and(|n| n.label_expr.is_some()),
            Hop::Bridge { .. } => false,
        })
}

/// Lower an extended edge to its runtime form.
pub(crate) fn lower_ext_edge(e: &ExtEdge) -> Result<ExtHop> {
    let var_len = match &e.var_len {
        Some(v) => Some(var_len_bounds(v)?),
        None => None,
    };
    if e.edge_var.is_some() && (var_len.is_some() || !matches!(e.rels, Some(LabelExpr::Name(_)))) {
        return unsupported(
            "an edge variable needs a single named relation and a single hop (`-[e:rel]-`): edge identity is \
             per relation, so a wildcard, a relation expression or a variable-length hop cannot bind one",
        );
    }
    Ok(ExtHop { dir: e.dir, rels: e.rels.clone(), var_len, has_edge_var: e.edge_var.is_some() })
}

fn hop_of_edge(h: &Hop) -> Result<ExtHop> {
    match h {
        Hop::Edge { dir, edge_var, relations, var_len, .. } => {
            if edge_var.is_some() {
                return unsupported("an edge variable inside a quantified group (a group variable has no single edge)");
            }
            let names: Vec<LabelExpr> = relations.iter().map(|r| LabelExpr::Name(r.clone())).collect();
            let rels = Some(if names.len() == 1 { names[0].clone() } else { LabelExpr::Or(names) });
            let var_len = match var_len {
                Some(v) => Some(var_len_bounds(v)?),
                None => None,
            };
            Ok(ExtHop {
                dir: if *dir == HopDir::Out { ExtDir::Out } else { ExtDir::In },
                rels,
                var_len,
                has_edge_var: false,
            })
        }
        Hop::Ext { edge, .. } => {
            if edge.edge_var.is_some() {
                return unsupported("an edge variable inside a quantified group (a group variable has no single edge)");
            }
            lower_ext_edge(edge)
        }
        _ => unreachable!("checked by the caller"),
    }
}

/// Lower a quantified group.
pub(crate) fn lower_group(
    inner: &Pattern,
    preds: &[Predicate],
    min: usize,
    max: Option<usize>,
) -> Result<GroupDef> {
    if let Some(m) = max {
        if m < min {
            return bind_err(format!("quantifier {{{min},{m}}} is empty"));
        }
    }
    let mut nodes_p: Vec<&NodePattern> = vec![&inner.start];
    let mut hops = Vec::new();
    for h in &inner.hops {
        match h {
            Hop::Edge { node, .. } | Hop::Ext { node, .. } => {
                hops.push(hop_of_edge(h)?);
                nodes_p.push(node);
            }
            Hop::Group { .. } => return unsupported("a quantified group nested inside a quantified group"),
            Hop::Hyper { .. } => return unsupported("a hyperedge hop inside a quantified group"),
            Hop::Bridge { .. } => return unsupported("WITH inside a quantified group"),
        }
    }
    let mut names: HashMap<&str, usize> = HashMap::new();
    for (i, n) in nodes_p.iter().enumerate() {
        if let Some(v) = &n.var {
            if names.insert(v.as_str(), i).is_some() {
                return unsupported(format!("variable `{v}` is bound twice inside a quantified group"));
            }
        }
    }
    let mut nodes: Vec<GroupNode> = nodes_p
        .iter()
        .map(|n| GroupNode {
            labels: n.label.iter().cloned().collect(),
            label_exprs: n.label_expr.iter().cloned().collect(),
            preds: Vec::new(),
        })
        .collect();
    for p in preds {
        match names.get(p.var.as_str()) {
            Some(&i) => nodes[i].preds.push(p.clone()),
            None => {
                return bind_err(format!(
                    "predicate on `{}`, which is not a variable of the quantified group it is written in",
                    p.var
                ))
            }
        }
    }
    Ok(GroupDef { nodes, hops, min, max })
}

// --------------------------------------------------------------------------------------
// Evaluation
// --------------------------------------------------------------------------------------

fn eval<T: Ord + Clone>(
    e: &LabelExpr,
    universe: &BTreeSet<T>,
    leaf: &mut dyn FnMut(&str) -> Result<BTreeSet<T>>,
) -> Result<BTreeSet<T>> {
    Ok(match e {
        LabelExpr::Name(n) => leaf(n)?,
        LabelExpr::Not(x) => {
            let inner = eval(x, universe, leaf)?;
            universe.difference(&inner).cloned().collect()
        }
        LabelExpr::And(v) => {
            let mut it = v.iter();
            let mut acc = eval(it.next().expect("non-empty"), universe, leaf)?;
            for x in it {
                let s = eval(x, universe, leaf)?;
                acc = acc.intersection(&s).cloned().collect();
            }
            acc
        }
        LabelExpr::Or(v) => {
            let mut acc = BTreeSet::new();
            for x in v {
                acc.extend(eval(x, universe, leaf)?);
            }
            acc
        }
    })
}

/// The vertices of `all` whose labels satisfy `e`. A label no vertex ever carried is the
/// empty set (so `!Ghost` is every vertex).
pub(crate) fn eval_label_expr(snap: &Snapshot, e: &LabelExpr, all: &[VertexId]) -> Result<BTreeSet<VertexId>> {
    let known: BTreeSet<String> = snap.labels().into_iter().collect();
    let universe: BTreeSet<VertexId> = all.iter().copied().collect();
    eval(e, &universe, &mut |name| {
        if known.contains(name) {
            Ok(run_chain(snap, &node_chain("_label", &[name.to_string()], &[]))?.into_iter().collect())
        } else {
            Ok(BTreeSet::new())
        }
    })
}

/// Candidate sets of a group's inner nodes (`None` = unconstrained).
type GroupCands = Rc<Vec<Option<BTreeSet<VertexId>>>>;

/// Per-run caches of the extended hops.
#[derive(Default)]
pub(crate) struct Cache {
    rels: RefCell<HashMap<usize, Rc<Vec<String>>>>,
    groups: RefCell<HashMap<(usize, usize), GroupCands>>,
}

fn resolve(snap: &Snapshot, cache: &Cache, rels: &Option<LabelExpr>) -> Result<Rc<Vec<String>>> {
    let key = rels.as_ref().map_or(0, |e| e as *const LabelExpr as usize);
    if let Some(r) = cache.rels.borrow().get(&key) {
        return Ok(Rc::clone(r));
    }
    let universe: BTreeSet<String> = snap.relations().into_iter().map(|(n, _)| n).collect();
    let out: Vec<String> = match rels {
        None => universe.iter().cloned().collect(),
        Some(e) => eval(e, &universe, &mut |n| {
            if universe.contains(n) {
                Ok(std::iter::once(n.to_string()).collect())
            } else {
                Err(nodus::Error::UnknownName(n.to_string()).into())
            }
        })?
        .into_iter()
        .collect(),
    };
    let rc = Rc::new(out);
    cache.rels.borrow_mut().insert(key, Rc::clone(&rc));
    Ok(rc)
}

fn flip(d: ExtDir) -> ExtDir {
    match d {
        ExtDir::Out => ExtDir::In,
        ExtDir::In => ExtDir::Out,
        ExtDir::Both => ExtDir::Both,
    }
}

/// One-step neighbours of `v` over `rels` in `dir`.
fn step_set(snap: &Snapshot, rels: &[String], dir: ExtDir, v: VertexId) -> Result<BTreeSet<VertexId>> {
    let mut out = BTreeSet::new();
    for r in rels {
        if dir != ExtDir::In {
            out.extend(snap.neighbours_out(r, v)?);
        }
        if dir != ExtDir::Out {
            out.extend(snap.neighbours_in(r, v)?);
        }
    }
    Ok(out)
}

/// `min..max`-fold repetition of `step` from `v` (walk semantics, `min == 0` includes `v`).
/// `max == None` runs to a fixpoint (a repeated frontier past `min` ends the walk).
fn repeat(
    v: VertexId,
    min: usize,
    max: Option<usize>,
    step: &mut dyn FnMut(&BTreeSet<VertexId>) -> Result<BTreeSet<VertexId>>,
) -> Result<BTreeSet<VertexId>> {
    let mut out = BTreeSet::new();
    if min == 0 {
        out.insert(v);
    }
    let mut frontier: BTreeSet<VertexId> = std::iter::once(v).collect();
    let mut seen: BTreeSet<Vec<VertexId>> = BTreeSet::new();
    let mut len = 0usize;
    while max.is_none_or(|m| len < m) {
        len += 1;
        let next = step(&frontier)?;
        if next.is_empty() {
            break;
        }
        if len >= min {
            out.extend(next.iter().copied());
            if !seen.insert(next.iter().copied().collect()) {
                break;
            }
        }
        frontier = next;
    }
    Ok(out)
}

fn bound(m: MaxHops) -> Option<usize> {
    match m {
        MaxHops::Bounded(n) => Some(n),
        _ => None,
    }
}

/// Successors of `v` over one extended hop (`forward` = from the hop's source variable).
fn hop_succ(
    snap: &Snapshot,
    cache: &Cache,
    h: &ExtHop,
    forward: bool,
    v: VertexId,
) -> Result<Vec<(VertexId, Option<EdgeId>)>> {
    let rels = resolve(snap, cache, &h.rels)?;
    let dir = if forward { h.dir } else { flip(h.dir) };
    if rels.is_empty() {
        return Ok(Vec::new());
    }
    if let Some((min, max)) = h.var_len {
        let vs: BTreeSet<VertexId> = if dir == ExtDir::Both {
            repeat(v, min, bound(max), &mut |f| {
                let mut n = BTreeSet::new();
                for u in f {
                    n.extend(step_set(snap, &rels, ExtDir::Both, *u)?);
                }
                Ok(n)
            })?
        } else {
            let d = if dir == ExtDir::Out { Direction::Forward } else { Direction::Reverse };
            let step = QueryStep::Reach { relations: rels.to_vec(), min, max, dir: d };
            snap.execute(&QuerySpec::from_vertices(vec![v]).push(step))?.vertices.into_iter().collect()
        };
        return Ok(vs.into_iter().map(|n| (n, None)).collect());
    }
    if h.has_edge_var {
        let rel = &rels[0];
        let mut out: BTreeSet<(VertexId, EdgeId)> = BTreeSet::new();
        if dir != ExtDir::In {
            for n in snap.neighbours_out(rel, v)? {
                out.extend(snap.edges_between(rel, v, n)?.into_iter().map(|e| (n, e)));
            }
        }
        if dir != ExtDir::Out {
            for n in snap.neighbours_in(rel, v)? {
                out.extend(snap.edges_between(rel, n, v)?.into_iter().map(|e| (n, e)));
            }
        }
        return Ok(out.into_iter().map(|(n, e)| (n, Some(e))).collect());
    }
    Ok(step_set(snap, &rels, dir, v)?.into_iter().map(|n| (n, None)).collect())
}

fn group_cands(
    snap: &Snapshot,
    cache: &Cache,
    key: (usize, usize),
    g: &GroupDef,
    all: &[VertexId],
) -> Result<GroupCands> {
    if let Some(c) = cache.groups.borrow().get(&key) {
        return Ok(Rc::clone(c));
    }
    let mut per = Vec::new();
    for n in &g.nodes {
        let mut set: Option<BTreeSet<VertexId>> = None;
        if !n.labels.is_empty() || !n.preds.is_empty() {
            let preds: Vec<&Predicate> = n.preds.iter().collect();
            set = Some(run_chain(snap, &node_chain("_group", &n.labels, &preds))?.into_iter().collect());
        }
        for e in &n.label_exprs {
            let s = eval_label_expr(snap, e, all)?;
            set = Some(match set {
                Some(prev) => prev.intersection(&s).copied().collect(),
                None => s,
            });
        }
        per.push(set);
    }
    let rc = Rc::new(per);
    cache.groups.borrow_mut().insert(key, Rc::clone(&rc));
    Ok(rc)
}

/// One pass of the group's inner chain from `v` (`forward`: first node to last; else last to
/// first with every hop reversed).
fn group_pass(
    snap: &Snapshot,
    cache: &Cache,
    g: &GroupDef,
    cands: &[Option<BTreeSet<VertexId>>],
    forward: bool,
    frontier: &BTreeSet<VertexId>,
) -> Result<BTreeSet<VertexId>> {
    let k = g.hops.len();
    let order: Vec<usize> = if forward { (0..=k).collect() } else { (0..=k).rev().collect() };
    let ok = |i: usize, v: &VertexId| cands[i].as_ref().is_none_or(|s| s.contains(v));
    let mut cur: BTreeSet<VertexId> = frontier.iter().copied().filter(|v| ok(order[0], v)).collect();
    for j in 0..k {
        let hop = if forward { &g.hops[j] } else { &g.hops[k - 1 - j] };
        let target = order[j + 1];
        let mut next = BTreeSet::new();
        for u in &cur {
            for (n, _) in hop_succ(snap, cache, hop, forward, *u)? {
                if ok(target, &n) {
                    next.insert(n);
                }
            }
        }
        cur = next;
        if cur.is_empty() {
            break;
        }
    }
    Ok(cur)
}

/// Successors of `v` over an extended hop. `(ci, hop)` identifies the hop for caching.
pub(crate) fn succ(
    snap: &Snapshot,
    cache: &Cache,
    kind: &ExtKind,
    key: (usize, usize),
    forward: bool,
    v: VertexId,
    all: &[VertexId],
) -> Result<Vec<(VertexId, Option<EdgeId>)>> {
    match kind {
        ExtKind::Edge(h) => hop_succ(snap, cache, h, forward, v),
        ExtKind::Group(g) => {
            let cands = group_cands(snap, cache, key, g, all)?;
            let out = repeat(v, g.min, g.max, &mut |f| group_pass(snap, cache, g, &cands, forward, f))?;
            Ok(out.into_iter().map(|n| (n, None)).collect())
        }
    }
}

fn hop_fan(
    snap: &Snapshot,
    cache: &Cache,
    h: &ExtHop,
    forward: bool,
    n: f64,
    degree: &dyn Fn(&str, bool) -> Result<f64>,
) -> Result<f64> {
    let rels = resolve(snap, cache, &h.rels)?;
    let dir = if forward { h.dir } else { flip(h.dir) };
    let mut f = 0.0;
    for r in rels.iter() {
        if dir != ExtDir::In {
            f += degree(r, true)?;
        }
        if dir != ExtDir::Out {
            f += degree(r, false)?;
        }
    }
    Ok(match h.var_len {
        None => f,
        Some((min, max)) => repeated_fan(f, min, bound(max), n),
    })
}

fn repeated_fan(f: f64, min: usize, max: Option<usize>, n: f64) -> f64 {
    let top = max.unwrap_or(8).min(8);
    let (mut total, mut p) = (if min == 0 { 1.0 } else { 0.0 }, 1.0f64);
    for k in 1..=top {
        p = (p * f).min(n);
        if k >= min {
            total += p;
        }
    }
    total.min(n)
}

/// Estimated successors per source for the planner.
pub(crate) fn fan_out(
    snap: &Snapshot,
    cache: &Cache,
    kind: &ExtKind,
    forward: bool,
    n: f64,
    degree: &dyn Fn(&str, bool) -> Result<f64>,
) -> Result<f64> {
    match kind {
        ExtKind::Edge(h) => hop_fan(snap, cache, h, forward, n, degree),
        ExtKind::Group(g) => {
            let mut per = 1.0;
            for h in &g.hops {
                per *= hop_fan(snap, cache, h, forward, n, degree)?;
            }
            Ok(repeated_fan(per, g.min, g.max, n))
        }
    }
}

fn describe_expr(e: &LabelExpr) -> String {
    match e {
        LabelExpr::Name(n) => n.clone(),
        LabelExpr::Not(x) => format!("!{}", describe_expr(x)),
        LabelExpr::And(v) => format!("({})", v.iter().map(describe_expr).collect::<Vec<_>>().join("&")),
        LabelExpr::Or(v) => format!("({})", v.iter().map(describe_expr).collect::<Vec<_>>().join("|")),
    }
}

fn describe_hop(h: &ExtHop) -> String {
    let rels = h.rels.as_ref().map_or(String::new(), |e| format!(":{}", describe_expr(e)));
    let vl = match h.var_len {
        None => String::new(),
        Some((min, MaxHops::Bounded(m))) => format!("*{min}..{m}"),
        Some((min, _)) => format!("*{min}.."),
    };
    match h.dir {
        ExtDir::Out => format!("-[{rels}{vl}]->"),
        ExtDir::In => format!("<-[{rels}{vl}]-"),
        ExtDir::Both => format!("-[{rels}{vl}]-"),
    }
}

/// A one-line description for `explain`.
pub(crate) fn describe(k: &ExtKind) -> String {
    match k {
        ExtKind::Edge(h) => describe_hop(h),
        ExtKind::Group(g) => {
            let inner: Vec<String> = g.hops.iter().map(describe_hop).collect();
            let q = match g.max {
                Some(m) => format!("{{{},{m}}}", g.min),
                None => format!("{{{},}}", g.min),
            };
            format!("group({}){q}", inner.join(" "))
        }
    }
}
