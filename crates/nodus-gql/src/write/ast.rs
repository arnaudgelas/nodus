//! Syntax tree of a data-modification statement. Plain data; no engine types except
//! [`nodus::Value`].

use nodus::Value;

use crate::ast::{HopDir, Query};

/// `[MATCH ..] write-clause {write-clause} [RETURN items]`.
#[derive(Debug, Clone, PartialEq)]
pub struct WriteStatement {
    /// The read prefix (`MATCH .. [WHERE ..] {OPTIONAL MATCH ..}`), if any. Without one the
    /// statement runs once, over a single empty binding row.
    pub prefix: Option<Query>,
    /// The write clauses, executed in order, each over every binding row.
    pub clauses: Vec<WriteClause>,
    /// The trailing `RETURN` items (empty: no result rows).
    pub returns: Vec<WriteReturn>,
}

/// A value in a property position.
#[derive(Debug, Clone, PartialEq)]
pub enum ValueExpr {
    /// A literal. `null` is `Value::Null` (clears the property).
    Lit(Value),
    /// `var.column`: copy another vertex's property as of the moment the clause runs.
    Prop(String, String),
}

/// A node of an `INSERT` / `MERGE` pattern: `(var:Label:Label2 {k: v, ..})`.
#[derive(Debug, Clone, PartialEq)]
pub struct InsNode {
    /// Variable. A variable bound earlier is a *reference* (no labels / properties allowed);
    /// otherwise the node is new.
    pub var: Option<String>,
    /// Labels.
    pub labels: Vec<String>,
    /// Properties.
    pub props: Vec<(String, ValueExpr)>,
}

/// One binary hop of an `INSERT` / `MERGE` path.
#[derive(Debug, Clone, PartialEq)]
pub struct InsHop {
    /// As written: `-[..]->` creates `left -> right`, `<-[..]-` creates `right -> left`.
    pub dir: HopDir,
    /// Edge variable (identified relations only).
    pub var: Option<String>,
    /// The relation.
    pub relation: String,
    /// The node reached.
    pub node: InsNode,
}

/// A pattern of an `INSERT` / `MERGE` clause.
#[derive(Debug, Clone, PartialEq)]
pub enum InsPattern {
    /// `(a)-[:r]->(b)` or a lone node.
    Path {
        /// First node.
        start: InsNode,
        /// Hops.
        hops: Vec<InsHop>,
    },
    /// The hyperedge extension `=[h:Type {role: a, role: b, ..}]=` (a role may repeat).
    Hyper {
        /// Optional hyperedge variable.
        var: Option<String>,
        /// The hyper-relation.
        hyper: String,
        /// `(role, variable)` in source order; every variable must already be bound.
        roles: Vec<(String, String)>,
    },
}

/// One `SET` item.
#[derive(Debug, Clone, PartialEq)]
pub enum SetItem {
    /// `v.col = value`
    Prop {
        /// Variable.
        var: String,
        /// Column.
        column: String,
        /// Value.
        value: ValueExpr,
    },
    /// `v += {k: value, ..}`
    Merge {
        /// Variable.
        var: String,
        /// The properties to set.
        props: Vec<(String, ValueExpr)>,
    },
    /// `v:Label[:Label2]`
    Labels {
        /// Variable.
        var: String,
        /// Labels.
        labels: Vec<String>,
    },
}

/// One `REMOVE` item.
#[derive(Debug, Clone, PartialEq)]
pub enum RemoveItem {
    /// `v.col`
    Prop {
        /// Variable.
        var: String,
        /// Column.
        column: String,
    },
    /// `v:Label[:Label2]`
    Labels {
        /// Variable.
        var: String,
        /// Labels.
        labels: Vec<String>,
    },
}

/// One `DELETE` target.
#[derive(Debug, Clone, PartialEq)]
pub enum DeleteTarget {
    /// A vertex, identified-edge or hyperedge variable.
    Var(String),
    /// `(a)-[:r]->(b)` / `(a)<-[:r]-(b)` over two bound vertex variables: removes the edge
    /// `a -> b` (every parallel edge, for an identified relation). The only way to delete an
    /// edge of a structural relation, which has no edge variable.
    Edge {
        /// Left variable.
        left: String,
        /// Direction as written.
        dir: HopDir,
        /// The relation.
        relation: String,
        /// Right variable.
        right: String,
    },
}

/// A write clause.
#[derive(Debug, Clone, PartialEq)]
pub enum WriteClause {
    /// `INSERT pattern {, pattern}`
    Insert(Vec<InsPattern>),
    /// `MERGE pattern` (a lone node, or one hop between two bound variables).
    Merge(InsPattern),
    /// `SET item {, item}`
    Set(Vec<SetItem>),
    /// `REMOVE item {, item}`
    Remove(Vec<RemoveItem>),
    /// `[DETACH] DELETE target {, target}`
    Delete {
        /// `DETACH`: also remove the vertex's edges and hyperedge memberships.
        detach: bool,
        /// Targets.
        targets: Vec<DeleteTarget>,
    },
}

/// A trailing `RETURN` item.
#[derive(Debug, Clone, PartialEq)]
pub enum WriteReturn {
    /// `var`
    Var(String),
    /// `var.column`
    Prop(String, String),
}
