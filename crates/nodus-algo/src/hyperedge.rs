//! D-27 §5's role-intersection pattern, as its own small builder: "hyperedges of type `T`
//! with `v1` playing `r1` AND `v2` playing `r2` [AND ...]" -- the canonical example that
//! motivates roles (the golden query, T-086'', `docs/PLAN.md`'s "Alice as buyer AND Bob as
//! seller").
//!
//! This is deliberately **not** a case of [`crate::query::Query`]: that builder's operators
//! all produce a *vertex* set, but §5's construction is over the *edge* (hyperedge) vector
//! space -- `vxm(alice, H_buyer)` is a vector of hyperedges, not vertices, and `eWiseMult`
//! intersects two such vectors. The D-27 operator table doesn't name this as a distinct
//! top-level operator (it calls it a generalisation of the role-constraint idea built from
//! existing primitives: "any number of role constraints compose this way... a conjunction...
//! is a chain of `eWiseMult`; a disjunction is `eWiseAdd`"), so this module is scoped
//! narrowly to exactly that: a chain of `incident` calls combined by intersection (`AND`) or
//! union (`OR`), never touching a matrix directly -- `incident` is already the `vxm` call
//! (`hyper_relation.rs`'s own doc comment says so).

use std::collections::HashSet;

use nodus_core::id::{EdgeId, VertexId};
use nodus_core::snapshot::Snapshot;

use crate::error::{QueryError, Result};
use crate::ir::RoleOp;

/// A chain of role constraints on hyperedges of one type, D-27 §5.
pub struct HyperEdgeQuery<'s> {
    snapshot: &'s Snapshot,
    hyper: String,
    edges: HashSet<EdgeId>,
    plan: Vec<RoleOp>,
}

impl<'s> HyperEdgeQuery<'s> {
    /// The initial constraint: hyperedges of type `hyper` where `vertex` plays `role`, i.e.
    /// `incident(vertex, hyper, role) = vxm(vertex, H_{hyper,role})`.
    pub fn from_role(snapshot: &'s Snapshot, hyper: &str, role: &str, vertex: VertexId) -> Result<Self> {
        let rel = snapshot.hyper(hyper).ok_or_else(|| QueryError::UnknownHyperRelation(hyper.to_string()))?;
        if !rel.roles().any(|r| r == role) {
            return Err(QueryError::UnknownRole { hyper: hyper.to_string(), role: role.to_string() });
        }
        let edges: HashSet<EdgeId> =
            rel.incident(snapshot.vertex_allocator(), snapshot.edge_allocator(), vertex, role)?.into_iter().collect();
        Ok(HyperEdgeQuery {
            snapshot,
            hyper: hyper.to_string(),
            edges,
            plan: vec![RoleOp::From { role: role.to_string(), vertex }],
        })
    }

    fn incident_for(&self, role: &str, vertex: VertexId) -> Result<HashSet<EdgeId>> {
        let rel = self
            .snapshot
            .hyper(&self.hyper)
            .ok_or_else(|| QueryError::UnknownHyperRelation(self.hyper.clone()))?;
        if !rel.roles().any(|r| r == role) {
            return Err(QueryError::UnknownRole { hyper: self.hyper.clone(), role: role.to_string() });
        }
        Ok(rel
            .incident(self.snapshot.vertex_allocator(), self.snapshot.edge_allocator(), vertex, role)?
            .into_iter()
            .collect())
    }

    /// AND (`eWiseMult`): keep only hyperedges where, additionally, `vertex` plays `role`.
    pub fn and_role(mut self, role: &str, vertex: VertexId) -> Result<Self> {
        let other = self.incident_for(role, vertex)?;
        self.edges = self.edges.intersection(&other).copied().collect();
        self.plan.push(RoleOp::And { role: role.to_string(), vertex });
        Ok(self)
    }

    /// OR (`eWiseAdd`): also include hyperedges where `vertex` plays `role`.
    pub fn or_role(mut self, role: &str, vertex: VertexId) -> Result<Self> {
        let other = self.incident_for(role, vertex)?;
        self.edges = self.edges.union(&other).copied().collect();
        self.plan.push(RoleOp::Or { role: role.to_string(), vertex });
        Ok(self)
    }

    /// The hyperedges satisfying every constraint applied so far.
    pub fn edges(&self) -> &HashSet<EdgeId> {
        &self.edges
    }

    /// The plan so far.
    pub fn plan(&self) -> &[RoleOp] {
        &self.plan
    }

    /// Terminal: the number of qualifying hyperedges.
    pub fn count(self) -> usize {
        self.edges.len()
    }

    /// The vertices playing `role` across every qualifying hyperedge, unioned -- e.g. "who
    /// else is involved (in role X) in the sales where Alice was buyer and Bob was seller."
    /// Not part of §5's own example, but the natural next step (edge set -> vertex set) and
    /// exercises `members` the same way [`crate::comembership`] does.
    pub fn members(&self, role: &str) -> Result<HashSet<VertexId>> {
        let rel = self.snapshot.hyper(&self.hyper).ok_or_else(|| QueryError::UnknownHyperRelation(self.hyper.clone()))?;
        if !rel.roles().any(|r| r == role) {
            return Err(QueryError::UnknownRole { hyper: self.hyper.clone(), role: role.to_string() });
        }
        let verts = self.snapshot.vertex_allocator();
        let edges = self.snapshot.edge_allocator();
        // Slot-level union: dedup on raw slots, mint ids only for the distinct vertices.
        Ok(rel.members_union(verts, edges, self.edges.iter().copied(), role)?.into_iter().collect())
    }
}
