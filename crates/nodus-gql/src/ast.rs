//! The syntax tree. Plain data; no engine types.

pub use crate::shape::Shaping;

/// `MATCH patterns [WHERE preds] {OPTIONAL MATCH ..} (RETURN items [LIMIT n] | CALL k(..))
/// {UNION MATCH ..}`.
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    /// The comma-separated patterns of the `MATCH` clause (empty for a bare `CALL`).
    pub patterns: Vec<Pattern>,
    /// The `AND`-conjoined predicates of the `WHERE` clause.
    pub predicates: Vec<Predicate>,
    /// `OPTIONAL MATCH` clauses, in order.
    pub optionals: Vec<OptionalClause>,
    /// The `RETURN` items (empty for a `CALL`).
    pub returns: Vec<ReturnItem>,
    /// Optional `LIMIT`.
    pub limit: Option<usize>,
    /// An analytics kernel call (`CALL name(args)`), instead of `RETURN`.
    pub call: Option<Call>,
    /// Further `UNION` branches (each a query with no `unions` of its own).
    pub unions: Vec<Query>,
    /// Result shaping (`DISTINCT`, aliases, expressions, `ORDER BY`, `SKIP`, expression
    /// `WHERE`); when set, `returns` and `limit` are unused and [`Shaping`] carries them.
    pub shape: Option<Shaping>,
    /// `[NOT] EXISTS { pattern }` conjuncts of the main `WHERE` (semi / anti-joins).
    pub exists: Vec<ExistsPred>,
}

/// `[NOT] EXISTS { [MATCH] patterns [WHERE preds] }`: a pattern predicate. Variables shared
/// with the enclosing `MATCH` correlate; the others are local to the predicate.
#[derive(Debug, Clone, PartialEq)]
pub struct ExistsPred {
    /// `NOT EXISTS` (anti-join) rather than `EXISTS` (semi-join).
    pub negated: bool,
    /// The patterns.
    pub patterns: Vec<Pattern>,
    /// The inner `WHERE` predicates.
    pub predicates: Vec<Predicate>,
    /// Nested pattern predicates (refused by the binder).
    pub nested: Vec<ExistsPred>,
    /// Byte offset, for diagnostics.
    pub pos: usize,
}

/// A label (or relation-name) expression: `A`, `!A`, `A&B`, `A|B`, `(A|B)&!C`.
#[derive(Debug, Clone, PartialEq)]
pub enum LabelExpr {
    /// One name.
    Name(String),
    /// `!e`
    Not(Box<LabelExpr>),
    /// `a & b & ..`
    And(Vec<LabelExpr>),
    /// `a | b | ..`
    Or(Vec<LabelExpr>),
}

/// Direction of an extended edge hop as written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtDir {
    /// `-[..]->`
    Out,
    /// `<-[..]-`
    In,
    /// `-[..]-` (either direction)
    Both,
}

/// An edge hop that needs the extended evaluator: undirected, or with a relation wildcard /
/// expression (`-[]->`, `-[:!r]->`, `-[:!(r|s)]-`).
#[derive(Debug, Clone, PartialEq)]
pub struct ExtEdge {
    /// Direction.
    pub dir: ExtDir,
    /// Optional edge variable.
    pub edge_var: Option<String>,
    /// Relation expression; `None` is the wildcard (every declared binary relation).
    pub rels: Option<LabelExpr>,
    /// Optional variable-length spec.
    pub var_len: Option<VarLen>,
}

/// `OPTIONAL MATCH patterns [WHERE preds]`.
#[derive(Debug, Clone, PartialEq)]
pub struct OptionalClause {
    /// The patterns.
    pub patterns: Vec<Pattern>,
    /// The clause's own `WHERE` predicates (part of the match, not a post-filter).
    pub predicates: Vec<Predicate>,
}

/// `CALL name(arg, ..)`: a GraphBLAS-backed analytics kernel by name.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    /// The kernel name, lower-cased.
    pub name: String,
    /// The arguments.
    pub args: Vec<CallArg>,
    /// Byte offset, for diagnostics.
    pub pos: usize,
}

/// An argument of a [`Call`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum CallArg {
    /// A bare name (a relation, or a pattern variable).
    Name(String),
    /// A literal.
    Lit(Literal),
}

/// A node pattern followed by hops.
#[derive(Debug, Clone, PartialEq)]
pub struct Pattern {
    /// The first node.
    pub start: NodePattern,
    /// The hops, in order.
    pub hops: Vec<Hop>,
    /// `p = [selector] [restrictor] (..)..`: the path variable and path mode, if declared.
    pub path: Option<PathBinding>,
}

/// Which paths of a partition (same start and end vertex) are returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathSelector {
    /// No selector: every path the restrictor admits.
    All,
    /// `ANY SHORTEST`: one shortest path per partition.
    AnyShortest,
    /// `ALL SHORTEST`: every shortest path per partition.
    AllShortest,
    /// `ANY k`: `k` paths per partition (the canonical-smallest `k`).
    Any(usize),
    /// `SHORTEST k`: the `k` shortest paths per partition.
    Shortest(usize),
}

/// Which paths are admitted at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathRestrictor {
    /// `WALK`: vertices and edges may repeat (the default).
    Walk,
    /// `TRAIL`: no edge repeats.
    Trail,
    /// `ACYCLIC`: no vertex repeats.
    Acyclic,
    /// `SIMPLE`: no vertex repeats, except that the first may equal the last.
    Simple,
}

/// `p = [selector] [restrictor]` in front of a pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathBinding {
    /// The path variable.
    pub var: String,
    /// The selector.
    pub selector: PathSelector,
    /// The restrictor.
    pub restrictor: PathRestrictor,
    /// Byte offset, for diagnostics.
    pub pos: usize,
}

/// A path function in `RETURN`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathFn {
    /// `length(p)`: the number of edges.
    Length,
    /// `nodes(p)`: the ordered vertices.
    Nodes,
    /// `edges(p)`: the ordered edges.
    Edges,
}

/// `(var:Label)`.
#[derive(Debug, Clone, PartialEq)]
pub struct NodePattern {
    /// Optional variable.
    pub var: Option<String>,
    /// Optional label (a single plain label name).
    pub label: Option<String>,
    /// A label expression that is not a single name (`:A|B`, `:A&B`, `:!A`); then `label` is
    /// `None`.
    pub label_expr: Option<LabelExpr>,
    /// Byte offset, for diagnostics.
    pub pos: usize,
}

/// Direction of a binary hop as written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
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
#[non_exhaustive]
pub enum Hop {
    /// `WITH v.c1, v.c2` between two `MATCH` stages: the D-28 `Gather` -> `Collect` bridge. The
    /// rows of `columns` over the current vertex set become a vertex set again, and the
    /// pattern continues from the same variable.
    Bridge {
        /// The gathered columns.
        columns: Vec<String>,
    },
    /// An undirected / wildcard / relation-expression edge hop to a node.
    Ext {
        /// The edge spec.
        edge: ExtEdge,
        /// The node reached.
        node: NodePattern,
    },
    /// A quantified parenthesised path pattern `((a)-[:r]->(b)){min,max}` followed by the node
    /// it reaches. The inner variables are group variables: local to the group.
    Group {
        /// The repeated path pattern.
        inner: Pattern,
        /// Lower bound of repetitions.
        min: usize,
        /// Upper bound (`None` is unbounded).
        max: Option<usize>,
        /// `WHERE` predicates written inside the group (applied on every repetition).
        predicates: Vec<Predicate>,
        /// The node reached after the last repetition.
        node: NodePattern,
        /// Byte offset, for diagnostics.
        pos: usize,
    },
    /// A binary hop to a node.
    Edge {
        /// Written direction.
        dir: HopDir,
        /// Optional edge variable (`-[e:rel]->`): binds the edge identity.
        edge_var: Option<String>,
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
        /// Role bindings of the first alternative, in source order.
        roles: Vec<RoleBinding>,
        /// Further `OR {..}` alternatives: a hyperedge qualifies if any alternative's role
        /// conjunction holds.
        alternatives: Vec<Vec<RoleBinding>>,
        /// `USING MATRIX [BUDGET n]`: `Some(None)` is the default budget.
        matrix: Option<Option<u64>>,
        /// Trailing node: present means a co-membership hop, absent a role constraint.
        node: Option<NodePattern>,
        /// Byte offset, for diagnostics.
        pos: usize,
    },
}

/// An ordered comparison operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum OrdOp {
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
}

/// Comparison operators of the `WHERE` clause: the engine's four predicate forms plus ordered
/// comparisons, which the binder evaluates itself (the engine has no ordered predicate).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Cmp {
    /// `= lit`
    Eq(Literal),
    /// `<> lit`
    Ne(Literal),
    /// `IS NULL`
    IsNull,
    /// `IS NOT NULL`
    IsNotNull,
    /// `< <= > >= lit`
    Ord(OrdOp, Literal),
}

/// A literal.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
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

/// An aggregate function over a property.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AggFn {
    /// `SUM`
    Sum,
    /// `AVG`
    Avg,
    /// `MIN`
    Min,
    /// `MAX`
    Max,
}

/// A `RETURN` item.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum ReturnItem {
    /// `var`
    Var(String),
    /// `var.column`
    Prop(String, String),
    /// `COUNT(var)`
    Count(String),
    /// `SUM(var.col)`, `AVG`, `MIN`, `MAX`.
    Agg(AggFn, String, String),
    /// `length(p)`, `nodes(p)`, `edges(p)` over a path variable.
    PathFn(PathFn, String),
}
