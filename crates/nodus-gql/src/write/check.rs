//! Static validation of a write statement, run before anything is mutated: scoping of
//! variables (including variables deleted by an earlier clause), kinds of variables
//! (vertex / identified edge / hyperedge), relation kinds and hyperedge roles against the
//! live schema. Data-dependent failures (a plain `DELETE` of a vertex that still has edges,
//! a null endpoint, an engine type conflict) can only be found while running.

use std::collections::{BTreeMap, BTreeSet};

use nodus::{Error, RelationKind, Snapshot, Value, WriteTxn};

use super::ast::*;
use crate::binder::{bind_err, unsupported};
use crate::error::{GqlError, Result};

/// What a variable denotes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Kind {
    Vertex,
    /// An identified edge (binary relation `rel`).
    IdEdge,
    /// A hyperedge of this hyper-relation.
    Hyper,
}

pub(crate) struct Checker<'a> {
    pub kinds: BTreeMap<String, Kind>,
    deleted: BTreeSet<String>,
    txn: &'a WriteTxn,
    snap: &'a Snapshot,
}

impl<'a> Checker<'a> {
    pub fn new(kinds: BTreeMap<String, Kind>, txn: &'a WriteTxn, snap: &'a Snapshot) -> Self {
        Checker { kinds, deleted: BTreeSet::new(), txn, snap }
    }

    pub fn statement(mut self, stmt: &WriteStatement) -> Result<()> {
        for c in &stmt.clauses {
            self.clause(c)?;
        }
        for r in &stmt.returns {
            match r {
                WriteReturn::Var(v) => {
                    self.live(v)?;
                }
                WriteReturn::Prop(v, _) => match self.live(v)? {
                    Kind::Vertex => {}
                    _ => return unsupported(format!("`{v}.col`: only vertices have properties (RETURN the variable instead)")),
                },
            }
        }
        Ok(())
    }

    fn live(&self, var: &str) -> Result<Kind> {
        match self.kinds.get(var) {
            None => bind_err(format!("unbound variable `{var}`")),
            Some(_) if self.deleted.contains(var) => {
                bind_err(format!("variable `{var}` was deleted by an earlier clause and cannot be used again"))
            }
            Some(k) => Ok(k.clone()),
        }
    }

    fn vertex(&self, var: &str, what: &str) -> Result<()> {
        match self.live(var)? {
            Kind::Vertex => Ok(()),
            _ => bind_err(format!("`{var}` is an edge, not a vertex ({what})")),
        }
    }

    fn binary(&self, rel: &str) -> Result<RelationKind> {
        match self.txn.relation_kind(rel) {
            None => Err(GqlError::Engine(Error::UnknownName(rel.to_string()))),
            Some(RelationKind::Hyper) => {
                Err(GqlError::Engine(Error::WrongRelationKind { name: rel.to_string(), expected: "binary" }))
            }
            Some(k) => Ok(k),
        }
    }

    fn expr(&self, e: &ValueExpr) -> Result<()> {
        match e {
            ValueExpr::Lit(_) => Ok(()),
            ValueExpr::Prop(v, _) => self.vertex(v, "a property can only be read from a vertex"),
        }
    }

    fn fresh(&mut self, var: &str, kind: Kind) -> Result<()> {
        if self.kinds.contains_key(var) {
            return bind_err(format!("variable `{var}` is already bound"));
        }
        self.kinds.insert(var.to_string(), kind);
        Ok(())
    }

    fn node(&mut self, n: &InsNode, merge: bool) -> Result<()> {
        for (_, e) in &n.props {
            self.expr(e)?;
        }
        match &n.var {
            Some(v) if self.kinds.contains_key(v) => {
                self.vertex(v, "a node variable")?;
                if !n.labels.is_empty() || !n.props.is_empty() {
                    return bind_err(format!(
                        "variable `{v}` is already bound: a reference takes no labels or properties here (use SET)"
                    ));
                }
                let _ = merge;
                Ok(())
            }
            Some(v) => self.fresh(v, Kind::Vertex),
            None => Ok(()),
        }
    }

    fn clause(&mut self, c: &WriteClause) -> Result<()> {
        match c {
            WriteClause::Insert(ps) => {
                for p in ps {
                    self.insert_pattern(p)?;
                }
            }
            WriteClause::Merge(p) => self.merge_pattern(p)?,
            WriteClause::Set(items) => {
                for it in items {
                    match it {
                        SetItem::Prop { var, value, .. } => {
                            self.settable(var)?;
                            self.expr(value)?;
                        }
                        SetItem::Merge { var, props } => {
                            self.settable(var)?;
                            for (_, e) in props {
                                self.expr(e)?;
                            }
                        }
                        SetItem::Labels { var, .. } => self.settable(var)?,
                    }
                }
            }
            WriteClause::Remove(items) => {
                for it in items {
                    match it {
                        RemoveItem::Prop { var, .. } | RemoveItem::Labels { var, .. } => self.settable(var)?,
                    }
                }
            }
            WriteClause::Delete { targets, .. } => {
                let mut now = Vec::new();
                for t in targets {
                    match t {
                        DeleteTarget::Var(v) => {
                            self.live(v)?;
                            now.push(v.clone());
                        }
                        DeleteTarget::Edge { left, relation, right, .. } => {
                            self.vertex(left, "DELETE pattern endpoint")?;
                            self.vertex(right, "DELETE pattern endpoint")?;
                            self.binary(relation)?;
                        }
                    }
                }
                self.deleted.extend(now);
            }
        }
        Ok(())
    }

    fn settable(&self, var: &str) -> Result<()> {
        match self.live(var)? {
            Kind::Vertex => Ok(()),
            _ => unsupported(format!(
                "`{var}` is an edge or hyperedge: the engine stores properties and labels on vertices only"
            )),
        }
    }

    fn insert_pattern(&mut self, p: &InsPattern) -> Result<()> {
        match p {
            InsPattern::Path { start, hops } => {
                self.node(start, false)?;
                for h in hops {
                    let kind = self.binary(&h.relation)?;
                    if let Some(ev) = &h.var {
                        if kind != RelationKind::Identified {
                            return Err(GqlError::Engine(Error::WrongRelationKind {
                                name: h.relation.clone(),
                                expected: "identified",
                            }));
                        }
                        self.fresh(ev, Kind::IdEdge)?;
                    }
                    self.node(&h.node, false)?;
                }
            }
            InsPattern::Hyper { var, hyper, roles } => {
                match self.txn.relation_kind(hyper) {
                    Some(RelationKind::Hyper) => {}
                    Some(_) => {
                        return Err(GqlError::Engine(Error::WrongRelationKind { name: hyper.clone(), expected: "hyper" }))
                    }
                    None => return Err(GqlError::Engine(Error::UnknownName(hyper.clone()))),
                }
                // Roles are checked against the committed schema when the type is in it (a
                // type declared earlier in this very transaction is checked by the engine).
                if let Ok(known) = self.snap.roles(hyper) {
                    for (r, _) in roles {
                        if !known.contains(r) {
                            return bind_err(format!(
                                "hyper-relation `{hyper}` has no role `{r}` (roles: {})",
                                known.join(", ")
                            ));
                        }
                    }
                }
                for (_, v) in roles {
                    self.vertex(v, "a role member")?;
                }
                if let Some(v) = var {
                    self.fresh(v, Kind::Hyper)?;
                }
            }
        }
        Ok(())
    }

    fn merge_pattern(&mut self, p: &InsPattern) -> Result<()> {
        let InsPattern::Path { start, hops } = p else {
            return unsupported("MERGE of a hyperedge is not supported (INSERT it)");
        };
        match hops.len() {
            0 => {
                if start.labels.is_empty() && start.props.is_empty() {
                    return unsupported("MERGE (v) with neither a label nor a property would match every vertex");
                }
                if let Some(v) = &start.var {
                    if self.kinds.contains_key(v) {
                        return bind_err(format!("MERGE (`{v}`): the variable is already bound"));
                    }
                }
                for (k, e) in &start.props {
                    if matches!(e, ValueExpr::Lit(Value::Null)) {
                        return bind_err(format!("MERGE key property `{k}` cannot be null"));
                    }
                }
                self.node(start, true)
            }
            1 => {
                let h = &hops[0];
                if h.var.is_some() {
                    return unsupported(
                        "MERGE with an edge variable is not supported: an identified edge has no natural key (INSERT it)",
                    );
                }
                self.binary(&h.relation)?;
                for n in [start, &h.node] {
                    let Some(v) = &n.var else {
                        return unsupported("MERGE of an edge needs both endpoints as bound variables");
                    };
                    if !self.kinds.contains_key(v) {
                        return unsupported(format!(
                            "MERGE of an edge needs both endpoints bound: `{v}` is not (MERGE the vertices first)"
                        ));
                    }
                    self.node(n, true)?;
                }
                Ok(())
            }
            _ => unsupported("MERGE of a path longer than one hop is not supported (MERGE each element)"),
        }
    }
}
