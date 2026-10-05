//! Execution of a checked write statement onto a [`WriteTxn`].

use std::collections::BTreeSet;

use nodus::{EdgeId, Error, RelationKind, Snapshot, Value, VertexId, WriteTxn};

use super::ast::*;
use super::prefix::{Bound, Env};
use super::{WriteOutput, WriteRows};
use crate::ast::{Cmp, HopDir, Literal, NodePattern, Pattern, Predicate, Query, ReturnItem};
use crate::binder::{bind_err, Cell, Output};
use crate::error::{GqlError, Result};

pub(crate) struct Run<'a> {
    pub txn: &'a mut WriteTxn,
    pub snap: &'a Snapshot,
    pub out: WriteOutput,
    /// Binary edges created by this statement: `(relation, s, t, id if identified)`.
    created_edges: Vec<(String, VertexId, VertexId, Option<EdgeId>)>,
    /// Hyperedge memberships created by this statement: `(hyper, edge, role, vertex)`.
    created_members: Vec<(String, EdgeId, String, VertexId)>,
    deleted_v: BTreeSet<VertexId>,
    deleted_e: BTreeSet<EdgeId>,
}

fn null_var<T>(var: &str) -> Result<T> {
    Err(GqlError::Eval(format!("variable `{var}` is null (an unmatched OPTIONAL MATCH) where a vertex is required")))
}

fn to_literal(v: &Value) -> Literal {
    match v {
        Value::Bool(b) => Literal::Bool(*b),
        Value::I64(n) => Literal::Int(*n),
        Value::F64(x) => Literal::Float(*x),
        Value::String(s) => Literal::Str(s.clone()),
        other => unreachable!("MERGE keys come from literals, got {other:?}"),
    }
}

impl<'a> Run<'a> {
    pub fn new(txn: &'a mut WriteTxn, snap: &'a Snapshot) -> Self {
        Run {
            txn,
            snap,
            out: WriteOutput::default(),
            created_edges: Vec::new(),
            created_members: Vec::new(),
            deleted_v: BTreeSet::new(),
            deleted_e: BTreeSet::new(),
        }
    }

    // --- small helpers ------------------------------------------------------------------

    /// A property as of now; an unset value and an unknown column are both `Null`.
    fn read(&self, v: VertexId, col: &str) -> Result<Value> {
        match self.txn.get_property(v, col) {
            Ok(Some(x)) => Ok(x),
            Ok(None) | Err(Error::UnknownName(_)) => Ok(Value::Null),
            Err(e) => Err(e.into()),
        }
    }

    fn eval(&self, e: &ValueExpr, env: &Env) -> Result<Value> {
        match e {
            ValueExpr::Lit(v) => Ok(v.clone()),
            ValueExpr::Prop(var, col) => match env.get(var) {
                Some(Bound::Vertex(v)) => self.read(*v, col),
                Some(Bound::Null) => Ok(Value::Null),
                _ => bind_err(format!("`{var}` is not a vertex")),
            },
        }
    }

    fn vertex(env: &Env, var: &str) -> Result<Option<VertexId>> {
        match env.get(var) {
            Some(Bound::Vertex(v)) => Ok(Some(*v)),
            Some(Bound::Null) => Ok(None),
            _ => bind_err(format!("`{var}` is not a bound vertex")),
        }
    }

    fn set_prop(&mut self, v: VertexId, col: &str, val: Value) -> Result<()> {
        if val == Value::Null {
            if self.read(v, col)? != Value::Null {
                self.txn.set_property(v, col, Value::Null)?;
                self.out.counts.properties_removed += 1;
            }
        } else {
            self.txn.set_property(v, col, val)?;
            self.out.counts.properties_set += 1;
        }
        Ok(())
    }

    fn add_label(&mut self, v: VertexId, label: &str) -> Result<()> {
        if !self.has_label(v, label)? {
            self.txn.set_label(v, label)?;
            self.out.counts.labels_added += 1;
        }
        Ok(())
    }

    fn has_label(&self, v: VertexId, label: &str) -> Result<bool> {
        match self.txn.has_label(v, label) {
            Ok(b) => Ok(b),
            Err(Error::UnknownName(_)) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    fn create_vertex(&mut self, labels: &[String], props: &[(String, Value)]) -> Result<VertexId> {
        let id = self.txn.add_vertex()?;
        self.out.counts.vertices_created += 1;
        self.out.created_vertices.push(id);
        for l in labels {
            self.add_label(id, l)?;
        }
        for (k, v) in props {
            if *v != Value::Null {
                self.set_prop(id, k, v.clone())?;
            }
        }
        Ok(id)
    }

    fn eval_props(&self, props: &[(String, ValueExpr)], env: &Env) -> Result<Vec<(String, Value)>> {
        props.iter().map(|(k, e)| Ok((k.clone(), self.eval(e, env)?))).collect()
    }

    // --- INSERT / MERGE -----------------------------------------------------------------

    /// A node of an `INSERT` path: a bound variable is a reference, anything else is created.
    fn resolve(&mut self, n: &InsNode, env: &mut Env) -> Result<VertexId> {
        if let Some(var) = &n.var {
            if let Some(b) = env.get(var) {
                return match b {
                    Bound::Vertex(v) => Ok(*v),
                    Bound::Null => null_var(var),
                    _ => bind_err(format!("`{var}` is not a vertex")),
                };
            }
        }
        let props = self.eval_props(&n.props, env)?;
        let id = self.create_vertex(&n.labels, &props)?;
        if let Some(var) = &n.var {
            env.insert(var.clone(), Bound::Vertex(id));
        }
        Ok(id)
    }

    fn add_edge(&mut self, rel: &str, s: VertexId, t: VertexId, var: Option<&String>, env: &mut Env) -> Result<()> {
        match self.txn.relation_kind(rel) {
            Some(RelationKind::Identified) => {
                let id = self.txn.add_identified_edge(rel, s, t)?;
                self.out.counts.edges_created += 1;
                self.out.created_edges.push(id);
                self.created_edges.push((rel.to_string(), s, t, Some(id)));
                if let Some(v) = var {
                    env.insert(v.clone(), Bound::Edge { id, rel: rel.to_string(), s, t });
                }
            }
            Some(RelationKind::Structural) => {
                if self.txn.add_edge(rel, s, t)? {
                    self.out.counts.edges_created += 1;
                    self.created_edges.push((rel.to_string(), s, t, None));
                }
            }
            _ => return Err(GqlError::Engine(Error::UnknownName(rel.to_string()))),
        }
        Ok(())
    }

    fn insert_pattern(&mut self, p: &InsPattern, env: &mut Env) -> Result<()> {
        match p {
            InsPattern::Path { start, hops } => {
                let mut left = self.resolve(start, env)?;
                for h in hops {
                    let right = self.resolve(&h.node, env)?;
                    let (s, t) = if h.dir == HopDir::Out { (left, right) } else { (right, left) };
                    self.add_edge(&h.relation, s, t, h.var.as_ref(), env)?;
                    left = right;
                }
            }
            InsPattern::Hyper { var, hyper, roles } => {
                let mut groups: Vec<(String, Vec<VertexId>)> = Vec::new();
                for (role, v) in roles {
                    let Some(id) = Self::vertex(env, v)? else { return null_var(v) };
                    match groups.iter_mut().find(|(r, _)| r == role) {
                        Some((_, vs)) => vs.push(id),
                        None => groups.push((role.clone(), vec![id])),
                    }
                }
                let members: Vec<(&str, &[VertexId])> = groups.iter().map(|(r, vs)| (r.as_str(), vs.as_slice())).collect();
                let id = self.txn.add_hyperedge(hyper, &members)?;
                self.out.counts.hyperedges_created += 1;
                self.out.created_hyperedges.push(id);
                for (r, vs) in &groups {
                    for v in vs {
                        self.created_members.push((hyper.clone(), id, r.clone(), *v));
                    }
                }
                if let Some(v) = var {
                    env.insert(v.clone(), Bound::Hyper { id, hyper: hyper.clone() });
                }
            }
        }
        Ok(())
    }

    pub fn insert(&mut self, ps: &[InsPattern], rows: &mut [Env]) -> Result<()> {
        for env in rows.iter_mut() {
            for p in ps {
                self.insert_pattern(p, env)?;
            }
        }
        Ok(())
    }

    /// Vertices matching a `MERGE` node: the committed snapshot's matches plus vertices this
    /// statement created, each re-verified against the transaction's current state.
    fn find(&self, n: &InsNode, props: &[(String, Value)]) -> Result<Vec<VertexId>> {
        let q = Query {
            patterns: vec![Pattern {
                start: NodePattern { var: Some("m".into()), label: n.labels.first().cloned(), label_expr: None, pos: 0 },
                hops: vec![],
                path: None,
            }],
            predicates: props
                .iter()
                .map(|(k, v)| Predicate { var: "m".into(), column: k.clone(), cmp: Cmp::Eq(to_literal(v)), pos: 0 })
                .collect(),
            optionals: vec![],
            returns: vec![ReturnItem::Var("m".into())],
            limit: None,
            call: None,
            unions: vec![],
            shape: None,
            exists: vec![],
        };
        let mut cands: BTreeSet<VertexId> = BTreeSet::new();
        match crate::binder::lower(&q).and_then(|c| c.run(self.snap)) {
            Ok(Output::Vertices(v)) => cands.extend(v),
            // No such label / column yet: nothing committed can match.
            Err(GqlError::Engine(Error::UnknownName(_))) => {}
            Err(e) => return Err(e),
            Ok(other) => return Err(GqlError::Eval(format!("unexpected MERGE lookup shape: {other:?}"))),
        }
        cands.extend(self.out.created_vertices.iter().copied());
        let mut out = Vec::new();
        'cand: for v in cands {
            if self.deleted_v.contains(&v) || !self.txn.contains_vertex(v) {
                continue;
            }
            for l in &n.labels {
                if !self.has_label(v, l)? {
                    continue 'cand;
                }
            }
            for (k, want) in props {
                if self.read(v, k)? != *want {
                    continue 'cand;
                }
            }
            out.push(v);
        }
        Ok(out)
    }

    pub fn merge(&mut self, p: &InsPattern, rows: Vec<Env>) -> Result<Vec<Env>> {
        let InsPattern::Path { start, hops } = p else { unreachable!("checked") };
        if let Some(h) = hops.first() {
            // One hop between two bound variables (checked): create the edge if absent.
            for env in &rows {
                let (Some(a), Some(b)) = (
                    Self::vertex(env, start.var.as_deref().expect("checked"))?,
                    Self::vertex(env, h.node.var.as_deref().expect("checked"))?,
                ) else {
                    continue;
                };
                let (s, t) = if h.dir == HopDir::Out { (a, b) } else { (b, a) };
                if !self.txn.has_edge(&h.relation, s, t)? {
                    let mut scratch = Env::new();
                    self.add_edge(&h.relation, s, t, None, &mut scratch)?;
                }
            }
            return Ok(rows);
        }
        let mut out = Vec::new();
        for env in rows {
            let props = self.eval_props(&start.props, &env)?;
            if props.iter().any(|(_, v)| *v == Value::Null) {
                return bind_err("a MERGE key property evaluated to null");
            }
            let mut found = self.find(start, &props)?;
            if found.is_empty() {
                found.push(self.create_vertex(&start.labels, &props)?);
            }
            match &start.var {
                // An anonymous node binds nothing: the row survives once, however many match.
                None => out.push(env),
                Some(var) => {
                    for v in found {
                        let mut e = env.clone();
                        e.insert(var.clone(), Bound::Vertex(v));
                        out.push(e);
                    }
                }
            }
        }
        Ok(out)
    }

    // --- SET / REMOVE -------------------------------------------------------------------

    pub fn set(&mut self, items: &[SetItem], rows: &[Env]) -> Result<()> {
        for env in rows {
            for it in items {
                match it {
                    SetItem::Prop { var, column, value } => {
                        let Some(v) = Self::vertex(env, var)? else { continue };
                        let val = self.eval(value, env)?;
                        self.set_prop(v, column, val)?;
                    }
                    SetItem::Merge { var, props } => {
                        let Some(v) = Self::vertex(env, var)? else { continue };
                        for (k, e) in props {
                            let val = self.eval(e, env)?;
                            self.set_prop(v, k, val)?;
                        }
                    }
                    SetItem::Labels { var, labels } => {
                        let Some(v) = Self::vertex(env, var)? else { continue };
                        for l in labels {
                            self.add_label(v, l)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub fn remove(&mut self, items: &[RemoveItem], rows: &[Env]) -> Result<()> {
        for env in rows {
            for it in items {
                match it {
                    RemoveItem::Prop { var, column } => {
                        let Some(v) = Self::vertex(env, var)? else { continue };
                        self.set_prop(v, column, Value::Null)?;
                    }
                    RemoveItem::Labels { var, labels } => {
                        let Some(v) = Self::vertex(env, var)? else { continue };
                        for l in labels {
                            if self.has_label(v, l)? {
                                self.txn.remove_label(v, l)?;
                                self.out.counts.labels_removed += 1;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    // --- DELETE -------------------------------------------------------------------------

    /// Binary edges and hyperedge memberships that touch `v` right now.
    #[allow(clippy::type_complexity)]
    fn incident(
        &self,
        v: VertexId,
    ) -> Result<(BTreeSet<(String, VertexId, VertexId)>, BTreeSet<(String, EdgeId, String)>)> {
        let mut edges: BTreeSet<(String, VertexId, VertexId)> = BTreeSet::new();
        for (rel, _) in self.snap.relations() {
            // An error here only means `v` is not in the committed snapshot (created by this
            // transaction): the statement's own bookkeeping below covers it.
            for t in self.snap.neighbours_out(&rel, v).unwrap_or_default() {
                edges.insert((rel.clone(), v, t));
            }
            for s in self.snap.neighbours_in(&rel, v).unwrap_or_default() {
                edges.insert((rel.clone(), s, v));
            }
        }
        for (rel, s, t, _) in &self.created_edges {
            if *s == v || *t == v {
                edges.insert((rel.clone(), *s, *t));
            }
        }
        let mut live_edges = BTreeSet::new();
        for (rel, s, t) in edges {
            if self.txn.has_edge(&rel, s, t).unwrap_or(false) {
                live_edges.insert((rel, s, t));
            }
        }
        let mut members: BTreeSet<(String, EdgeId, String)> = BTreeSet::new();
        for h in self.snap.hyper_relations() {
            for role in self.snap.roles(&h).unwrap_or_default() {
                for e in self.snap.incident(&h, v, &role).unwrap_or_default() {
                    members.insert((h.clone(), e, role.clone()));
                }
            }
        }
        for (h, e, r, m) in &self.created_members {
            if *m == v {
                members.insert((h.clone(), *e, r.clone()));
            }
        }
        let live_members = members
            .into_iter()
            .filter(|(h, e, r)| self.txn.members(h, *e, r).map(|ms| ms.contains(&v)).unwrap_or(false))
            .collect();
        Ok((live_edges, live_members))
    }

    fn remove_pair(&mut self, rel: &str, s: VertexId, t: VertexId) -> Result<()> {
        match self.txn.relation_kind(rel) {
            Some(RelationKind::Structural) => {
                if self.txn.remove_edge(rel, s, t)? {
                    self.out.counts.edges_deleted += 1;
                }
            }
            Some(RelationKind::Identified) => {
                let mut ids: BTreeSet<EdgeId> = self.snap.edges_between(rel, s, t).unwrap_or_default().into_iter().collect();
                ids.extend(
                    self.created_edges
                        .iter()
                        .filter(|(r, a, b, _)| r == rel && *a == s && *b == t)
                        .filter_map(|(_, _, _, id)| *id),
                );
                for id in ids {
                    if self.deleted_e.contains(&id) {
                        continue;
                    }
                    if self.txn.remove_identified_edge(rel, s, t, id)? {
                        self.out.counts.edges_deleted += 1;
                        self.deleted_e.insert(id);
                    }
                }
            }
            _ => return Err(GqlError::Engine(Error::UnknownName(rel.to_string()))),
        }
        Ok(())
    }

    pub fn delete(&mut self, detach: bool, targets: &[DeleteTarget], rows: &[Env]) -> Result<()> {
        let mut pairs: BTreeSet<(String, VertexId, VertexId)> = BTreeSet::new();
        let mut id_edges: Vec<(EdgeId, String, VertexId, VertexId)> = Vec::new();
        let mut hyperedges: Vec<(EdgeId, String)> = Vec::new();
        let mut vertices: BTreeSet<VertexId> = BTreeSet::new();
        for env in rows {
            for t in targets {
                match t {
                    DeleteTarget::Var(var) => match env.get(var) {
                        Some(Bound::Vertex(v)) => {
                            vertices.insert(*v);
                        }
                        Some(Bound::Edge { id, rel, s, t }) => id_edges.push((*id, rel.clone(), *s, *t)),
                        Some(Bound::Hyper { id, hyper }) => hyperedges.push((*id, hyper.clone())),
                        Some(Bound::Null) | None => {}
                    },
                    DeleteTarget::Edge { left, dir, relation, right } => {
                        let (Some(a), Some(b)) = (Self::vertex(env, left)?, Self::vertex(env, right)?) else { continue };
                        let (s, t) = if *dir == HopDir::Out { (a, b) } else { (b, a) };
                        pairs.insert((relation.clone(), s, t));
                    }
                }
            }
        }
        // Edges and hyperedges first, so `DELETE e, a` leaves `a` without edges.
        for (rel, s, t) in pairs {
            self.remove_pair(&rel, s, t)?;
        }
        for (id, rel, s, t) in id_edges {
            if self.deleted_e.contains(&id) {
                continue;
            }
            if self.txn.remove_identified_edge(&rel, s, t, id)? {
                self.out.counts.edges_deleted += 1;
            }
            self.deleted_e.insert(id);
        }
        for (id, hyper) in hyperedges {
            if self.deleted_e.contains(&id) {
                continue;
            }
            self.txn.remove_hyperedge(&hyper, id)?;
            self.out.counts.hyperedges_deleted += 1;
            self.deleted_e.insert(id);
        }
        for v in vertices {
            if self.deleted_v.contains(&v) {
                continue;
            }
            let (edges, members) = self.incident(v)?;
            if !detach && !(edges.is_empty() && members.is_empty()) {
                return Err(GqlError::Eval(format!(
                    "cannot DELETE vertex {v:?}: it still has {} edge(s) and {} hyperedge membership(s); use DETACH DELETE",
                    edges.len(),
                    members.len()
                )));
            }
            self.out.counts.edges_deleted += edges.len();
            self.out.counts.memberships_removed += members.len();
            self.txn.remove_vertex(v)?;
            self.out.counts.vertices_deleted += 1;
            self.deleted_v.insert(v);
        }
        Ok(())
    }

    // --- RETURN -------------------------------------------------------------------------

    pub fn returns(&self, items: &[WriteReturn], rows: &[Env]) -> Result<WriteRows> {
        let columns = items
            .iter()
            .map(|r| match r {
                WriteReturn::Var(v) => v.clone(),
                WriteReturn::Prop(v, c) => format!("{v}.{c}"),
            })
            .collect();
        let mut out = Vec::with_capacity(rows.len());
        for env in rows {
            let mut row = Vec::with_capacity(items.len());
            for it in items {
                row.push(match it {
                    WriteReturn::Var(v) => match env.get(v) {
                        Some(Bound::Vertex(id)) => Cell::Vertex(*id),
                        Some(Bound::Edge { id, .. } | Bound::Hyper { id, .. }) => Cell::Edge(*id),
                        _ => Cell::Null,
                    },
                    WriteReturn::Prop(v, c) => match Self::vertex(env, v)? {
                        Some(id) => match self.read(id, c)? {
                            Value::Null => Cell::Null,
                            val => Cell::Value(val),
                        },
                        None => Cell::Null,
                    },
                });
            }
            out.push(row);
        }
        Ok(WriteRows { columns, rows: out })
    }
}
