//! The syntax tree. Plain data; no engine types.

/// `MATCH patterns [WHERE preds] RETURN items [LIMIT n]`.
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    /// The comma-separated patterns of the `MATCH` clause.
    pub patterns: Vec<Pattern>,
    /// The `AND`-conjoined predicates of the `WHERE` clause.
    pub predicates: Vec<Predicate>,
    /// The `RETURN` items.
    pub returns: Vec<ReturnItem>,
    /// Optional `LIMIT`.
    pub limit: Option<usize>,
}

/// A node pattern followed by hops.
#[derive(Debug, Clone, PartialEq)]
pub struct Pattern {
    /// The first node.
    pub start: NodePattern,
    /// The hops, in order.
    pub hops: Vec<Hop>,
}

/// `(var:Label)`.
#[derive(Debug, Clone, PartialEq)]
pub struct NodePattern {
    /// Optional variable.
    pub var: Option<String>,
    /// Optional label.
    pub label: Option<String>,
    /// Byte offset, for diagnostics.
    pub pos: usize,
}

/// Direction of a binary hop as written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HopDir {
    /// `-[..]->`
    Out,
    /// `<-[..]-`
    In,
}

/// `*min..max` (each end optional).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VarLen {
    /// Lower bound as written.
    pub min: Option<usize>,
    /// Upper bound as written.
    pub max: Option<usize>,
    /// `*n` (no `..`): exactly `n` hops.
    pub exact: bool,
}

/// One role binding inside `{ .. }`. `var == None` is the explicit unbound role `?`.
#[derive(Debug, Clone, PartialEq)]
pub struct RoleBinding {
    /// The role name.
    pub role: String,
    /// The variable playing it, or `None` for `?`.
    pub var: Option<String>,
}

/// A hop of a pattern.
#[derive(Debug, Clone, PartialEq)]
pub enum Hop {
    /// A binary hop to a node.
    Edge {
        /// Written direction.
        dir: HopDir,
        /// Relation names (`:a|b`).
        relations: Vec<String>,
        /// Optional variable-length spec.
        var_len: Option<VarLen>,
        /// The node reached.
        node: NodePattern,
    },
    /// The hyperedge extension `=[h:Type {role: var, ..}]=`, with an optional trailing node.
    Hyper {
        /// Optional hyperedge variable (`h`), returnable as edge ids.
        edge_var: Option<String>,
        /// The hyper-relation name.
        hyper: String,
        /// Role bindings, in source order.
        roles: Vec<RoleBinding>,
        /// `USING MATRIX [BUDGET n]`: `Some(None)` is the default budget.
        matrix: Option<Option<u64>>,
        /// Trailing node: present means a co-membership hop, absent a role constraint.
        node: Option<NodePattern>,
        /// Byte offset, for diagnostics.
        pos: usize,
    },
}

/// Comparison operators of the `WHERE` clause: exactly the engine's four predicate forms.
#[derive(Debug, Clone, PartialEq)]
pub enum Cmp {
    /// `= lit`
    Eq(Literal),
    /// `<> lit`
    Ne(Literal),
    /// `IS NULL`
    IsNull,
    /// `IS NOT NULL`
    IsNotNull,
}

/// A literal.
#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    /// Boolean.
    Bool(bool),
    /// Integer.
    Int(i64),
    /// Float.
    Float(f64),
    /// String.
    Str(String),
}

/// `var.column <op>`.
#[derive(Debug, Clone, PartialEq)]
pub struct Predicate {
    /// The variable.
    pub var: String,
    /// The column.
    pub column: String,
    /// The comparison.
    pub cmp: Cmp,
    /// Byte offset, for diagnostics.
    pub pos: usize,
}

/// A `RETURN` item.
#[derive(Debug, Clone, PartialEq)]
pub enum ReturnItem {
    /// `var`
    Var(String),
    /// `var.column`
    Prop(String, String),
    /// `COUNT(var)`
    Count(String),
}
