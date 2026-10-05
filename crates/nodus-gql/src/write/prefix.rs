//! The read prefix of a write statement: variable kinds, endpoint synthesis for edge
//! variables, and the binding rows the MATCH produces.

use std::collections::{BTreeMap, BTreeSet};

use nodus::{EdgeId, Snapshot, VertexId};

use super::ast::*;
use super::check::Kind;
use crate::ast::{Hop, HopDir, NodePattern, Pattern, Query, ReturnItem};
use crate::binder::{bind_err, unsupported, Cell, Output};
use crate::error::{GqlError, Result};

/// A variable's value in one binding row.
#[derive(Debug, Clone)]
pub(crate) enum Bound {
    Null,
    Vertex(VertexId),
    Edge { id: EdgeId, rel: String, s: VertexId, t: VertexId },
    Hyper { id: EdgeId, hyper: String },
}

pub(crate) type Env = BTreeMap<String, Bound>;

/// A read prefix with the bookkeeping the write needs.
pub(crate) struct Prepared {
    pub query: Query,
    pub kinds: BTreeMap<String, Kind>,
    /// Identified-edge variable -> (relation, edge `s` variable, edge `t` variable).
    pub edges: BTreeMap<String, (String, String, String)>,
    /// Hyper-relation of each hyperedge variable.
    pub hypers: BTreeMap<String, String>,
    pub synthetic: BTreeSet<String>,
}

fn prefix_ext() -> GqlError {
    GqlError::Unsupported(
        "undirected / wildcard edges and quantified groups are not supported in the MATCH prefix of a write statement"
            .into(),
    )
}

pub(crate) fn prepare(q: &Query) -> Result<Prepared> {
    let mut query = q.clone();
    let mut kinds: BTreeMap<String, Kind> = BTreeMap::new();
    let mut edges = BTreeMap::new();
    let mut hypers = BTreeMap::new();
    let mut synthetic = BTreeSet::new();

    // Names already in use, so synthetic endpoint names cannot collide.
    let mut taken: BTreeSet<String> = BTreeSet::new();
    let all: Vec<&Pattern> = q.patterns.iter().chain(q.optionals.iter().flat_map(|o| &o.patterns)).collect();
    for p in &all {
        if let Some(v) = &p.start.var {
            taken.insert(v.clone());
        }
        for h in &p.hops {
            match h {
                Hop::Edge { edge_var, node, .. } => {
                    taken.extend(edge_var.iter().cloned());
                    taken.extend(node.var.iter().cloned());
                }
                Hop::Hyper { edge_var, roles, alternatives, node, .. } => {
                    taken.extend(edge_var.iter().cloned());
                    taken.extend(roles.iter().chain(alternatives.iter().flatten()).filter_map(|r| r.var.clone()));
                    taken.extend(node.iter().filter_map(|n| n.var.clone()));
                }
                Hop::Bridge { .. } => {}
                Hop::Ext { .. } | Hop::Group { .. } => return Err(prefix_ext()),
            }
        }
    }
    let mut counter = 0usize;
    let mut ensure = |n: &mut NodePattern| -> String {
        if n.var.is_none() {
            loop {
                let name = format!("_w{counter}");
                counter += 1;
                if !taken.contains(&name) {
                    synthetic.insert(name.clone());
                    taken.insert(name.clone());
                    n.var = Some(name);
                    break;
                }
            }
        }
        n.var.clone().expect("just set")
    };

    let clauses = query.patterns.iter_mut().chain(query.optionals.iter_mut().flat_map(|o| o.patterns.iter_mut()));
    for pat in clauses {
        for i in 0..pat.hops.len() {
            let Hop::Edge { edge_var: Some(ev), relations, var_len, dir, .. } = &pat.hops[i] else { continue };
            if relations.len() != 1 || var_len.is_some() {
                return unsupported("an edge variable binds one relation and one hop");
            }
            let (ev, rel, dir) = (ev.clone(), relations[0].clone(), *dir);
            let left = if i == 0 {
                ensure(&mut pat.start)
            } else {
                match &mut pat.hops[i - 1] {
                    Hop::Edge { node, .. } => ensure(node),
                    Hop::Hyper { node: Some(n), .. } => ensure(n),
                    _ => return unsupported("an edge variable must follow a node"),
                }
            };
            let Hop::Edge { node, .. } = &mut pat.hops[i] else { unreachable!() };
            let right = ensure(node);
            let (s, t) = if dir == HopDir::Out { (left, right) } else { (right, left) };
            edges.insert(ev, (rel, s, t));
        }
    }

    let all: Vec<&Pattern> = query.patterns.iter().chain(query.optionals.iter().flat_map(|o| &o.patterns)).collect();
    for p in all {
        if let Some(v) = &p.start.var {
            kinds.insert(v.clone(), Kind::Vertex);
        }
        for h in &p.hops {
            match h {
                Hop::Edge { edge_var, node, .. } => {
                    if let Some(e) = edge_var {
                        kinds.insert(e.clone(), Kind::IdEdge);
                    }
                    if let Some(v) = &node.var {
                        kinds.insert(v.clone(), Kind::Vertex);
                    }
                }
                Hop::Hyper { edge_var, hyper, roles, alternatives, node, .. } => {
                    if let Some(e) = edge_var {
                        kinds.insert(e.clone(), Kind::Hyper);
                        hypers.insert(e.clone(), hyper.clone());
                    }
                    for r in roles.iter().chain(alternatives.iter().flatten()) {
                        if let Some(v) = &r.var {
                            kinds.insert(v.clone(), Kind::Vertex);
                        }
                    }
                    if let Some(v) = node.as_ref().and_then(|n| n.var.clone()) {
                        kinds.insert(v, Kind::Vertex);
                    }
                }
                Hop::Bridge { .. } => {}
                Hop::Ext { .. } | Hop::Group { .. } => return Err(prefix_ext()),
            }
        }
    }
    Ok(Prepared { query, kinds, edges, hypers, synthetic })
}

fn expr_vars<'a>(e: &'a ValueExpr, out: &mut BTreeSet<&'a str>) {
    if let ValueExpr::Prop(v, _) = e {
        out.insert(v);
    }
}

fn node_vars<'a>(n: &'a InsNode, out: &mut BTreeSet<&'a str>) {
    out.extend(n.var.as_deref());
    for (_, e) in &n.props {
        expr_vars(e, out);
    }
}

fn pattern_vars<'a>(p: &'a InsPattern, out: &mut BTreeSet<&'a str>) {
    match p {
        InsPattern::Path { start, hops } => {
            node_vars(start, out);
            for h in hops {
                out.extend(h.var.as_deref());
                node_vars(&h.node, out);
            }
        }
        InsPattern::Hyper { var, roles, .. } => {
            out.extend(var.as_deref());
            out.extend(roles.iter().map(|(_, v)| v.as_str()));
        }
    }
}

/// Every variable name the write clauses and the `RETURN` mention.
fn mentioned(stmt: &WriteStatement) -> BTreeSet<&str> {
    let mut out = BTreeSet::new();
    for c in &stmt.clauses {
        match c {
            WriteClause::Insert(ps) => ps.iter().for_each(|p| pattern_vars(p, &mut out)),
            WriteClause::Merge(p) => pattern_vars(p, &mut out),
            WriteClause::Set(items) => {
                for it in items {
                    match it {
                        SetItem::Prop { var, value, .. } => {
                            out.insert(var);
                            expr_vars(value, &mut out);
                        }
                        SetItem::Merge { var, props } => {
                            out.insert(var);
                            props.iter().for_each(|(_, e)| expr_vars(e, &mut out));
                        }
                        SetItem::Labels { var, .. } => {
                            out.insert(var);
                        }
                    }
                }
            }
            WriteClause::Remove(items) => {
                for it in items {
                    match it {
                        RemoveItem::Prop { var, .. } | RemoveItem::Labels { var, .. } => {
                            out.insert(var);
                        }
                    }
                }
            }
            WriteClause::Delete { targets, .. } => {
                for t in targets {
                    match t {
                        DeleteTarget::Var(v) => {
                            out.insert(v);
                        }
                        DeleteTarget::Edge { left, right, .. } => {
                            out.insert(left);
                            out.insert(right);
                        }
                    }
                }
            }
        }
    }
    for r in &stmt.returns {
        match r {
            WriteReturn::Var(v) | WriteReturn::Prop(v, _) => {
                out.insert(v);
            }
        }
    }
    out
}

/// Run the read prefix and turn its output into binding rows.
pub(crate) fn read_rows(p: &Prepared, stmt: &WriteStatement, snap: &Snapshot) -> Result<Vec<Env>> {
    let mut used: BTreeSet<String> =
        mentioned(stmt).into_iter().filter(|v| p.kinds.contains_key(*v)).map(str::to_string).collect();
    if used.is_empty() {
        // The write clauses use no MATCH variable (`MATCH (p:Person) INSERT (:Log)`): one row
        // per distinct binding of the named variables, or of the hyperedge variables.
        if p.hypers.is_empty() {
            used = p.kinds.keys().filter(|k| !p.synthetic.contains(*k)).cloned().collect();
        } else {
            used = p.hypers.keys().cloned().collect();
        }
        if used.is_empty() {
            return bind_err("the MATCH binds no variable, so the write has no rows to run over (name a node)");
        }
    }
    // An identified edge is removed by (relation, s, t, id): carry its endpoints.
    let extra: Vec<String> =
        used.iter().filter_map(|v| p.edges.get(v)).flat_map(|(_, s, t)| [s.clone(), t.clone()]).collect();
    used.extend(extra);
    let cols: Vec<String> = used.into_iter().collect();

    let mut q = p.query.clone();
    q.returns = cols.iter().map(|c| ReturnItem::Var(c.clone())).collect();
    let out = crate::binder::lower(&q)?.run(snap)?;
    let tables: Vec<Vec<Cell>> = match out {
        Output::Vertices(v) if cols.len() == 1 => v.into_iter().map(|x| vec![Cell::Vertex(x)]).collect(),
        Output::Edges(e) if cols.len() == 1 => e.into_iter().map(|x| vec![Cell::Edge(x)]).collect(),
        Output::VertexSets(mut sets) if sets.len() == 1 => {
            sets.remove(0).1.into_iter().map(|x| vec![Cell::Vertex(x)]).collect()
        }
        Output::Table { columns, rows } if columns == cols => rows,
        // Independent vertex sets are rows only when none has more than one vertex (then the
        // single combination is exactly what matched); otherwise a row would invent pairings.
        Output::VertexSets(sets) if sets.iter().all(|(_, vs)| vs.len() <= 1) => {
            if sets.iter().any(|(_, vs)| vs.is_empty()) {
                Vec::new()
            } else {
                let by_name: BTreeMap<&str, VertexId> = sets.iter().map(|(n, vs)| (n.as_str(), vs[0])).collect();
                match cols.iter().map(|c| by_name.get(c.as_str()).map(|v| Cell::Vertex(*v))).collect::<Option<Vec<_>>>() {
                    Some(row) => vec![row],
                    None => return Err(GqlError::Eval("a hyperedge constraint result lacks a requested variable".into())),
                }
            }
        }
        Output::VertexSets(_) => {
            return unsupported(
                "several variables of a hyperedge constraint denote independent vertex sets, not rows: bind the \
                 hyperedge (`=[h:T {..}]=`) and write through `h`, or restrict the variables to one vertex each",
            )
        }
        other => return Err(GqlError::Eval(format!("unexpected shape of the MATCH result: {other:?}"))),
    };
    let mut rows = Vec::with_capacity(tables.len());
    for t in tables {
        let cells: BTreeMap<&str, &Cell> = cols.iter().map(String::as_str).zip(t.iter()).collect();
        let vertex_of = |name: &str| match cells.get(name) {
            Some(Cell::Vertex(v)) => Some(*v),
            _ => None,
        };
        let mut env = Env::new();
        for c in &cols {
            let b = match cells[c.as_str()] {
                Cell::Vertex(v) => Bound::Vertex(*v),
                Cell::Null => Bound::Null,
                Cell::Edge(id) => {
                    if let Some(h) = p.hypers.get(c) {
                        Bound::Hyper { id: *id, hyper: h.clone() }
                    } else if let Some((rel, sv, tv)) = p.edges.get(c) {
                        match (vertex_of(sv), vertex_of(tv)) {
                            (Some(s), Some(t)) => Bound::Edge { id: *id, rel: rel.clone(), s, t },
                            _ => Bound::Null,
                        }
                    } else {
                        Bound::Null
                    }
                }
                Cell::Value(_) => return Err(GqlError::Eval("a variable produced a property value".into())),
                Cell::Path(_) | Cell::List(_) | Cell::Step(_) => {
                    return Err(GqlError::Eval("a variable produced a path value".into()))
                }
            };
            env.insert(c.clone(), b);
        }
        rows.push(env);
    }
    Ok(rows)
}

