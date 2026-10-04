//! The logical IR (D-27): a small, inspectable record of the operators a [`crate::query::Query`]
//! or [`crate::hyperedge::HyperEdgeQuery`] chain has applied, in order. Every [`PlanOp`] is
//! produced by exactly one builder method and describes *what* was asked for; the actual
//! execution (calling into `nodus-core`'s relation/hyper-relation/traversal/columns modules)
//! happens in [`crate::query`]/[`crate::hyperedge`]/[`crate::comembership`], not here. This
//! module owns no GraphBLAS handle and performs no query itself -- it exists purely so a plan
//! can be inspected, logged, or compared, independent of having actually run it.
//!
//! Per `docs/design/04-query-and-operators.md` §1's table, this covers: label scan, set
//! expand, reachability, hyper-expand, co-membership (both forms), mask filter, gather,
//! project, limit, count. Deferred (see `docs/V0-SCAFFOLD-STATUS.md`'s new section for why):
//! index lookup, `ExpandRows`. Out of v0's scope entirely (D-27, decision log): joins,
//! aggregation beyond count, text language.

use nodus_core::id::{EdgeId, VertexId};
use nodus_core::traversal::{Direction, MaxHops};

/// A value a [`Predicate`] compares a column entry against, or that a label scan matches on.
/// Re-exported from `nodus-core` unchanged -- the IR does not invent its own value type.
pub use nodus_core::columns::Value;

/// A minimal predicate language for the "mask filter" operator (D-21's equality-mask case).
/// Deliberately not a full expression language -- ordering/range comparisons, boolean
/// combinators beyond what `.filter_mask` chaining already gives you, and anything
/// resembling a text/query language are explicitly out of v0's scope (D-27, D-31 is v2).
#[derive(Debug, Clone, PartialEq)]
pub enum Predicate {
    /// The column's value at this slot equals the given value.
    Eq(Value),
    /// The column's value at this slot does not equal the given value (absent/null values do
    /// not match `Ne` either, matching `Eq`'s treatment of null as "no value to compare").
    Ne(Value),
    /// The column has no value at this slot (never written, or explicitly cleared).
    IsNull,
    /// The column has some value at this slot.
    IsNotNull,
}

impl Predicate {
    /// Whether `value` (the result of `Column::get`, `None` meaning null/unset) matches this
    /// predicate.
    pub fn matches(&self, value: Option<&Value>) -> bool {
        match self {
            Predicate::Eq(want) => value == Some(want),
            Predicate::Ne(want) => value.is_some() && value != Some(want),
            Predicate::IsNull => value.is_none(),
            Predicate::IsNotNull => value.is_some(),
        }
    }
}

/// Which of D-13''s two co-membership forms to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComembershipForm {
    /// `mxv(H_{T,r2}, vxm(v, H_{T,r1}))`, computed as a per-vertex frontier union over
    /// `incident`/`members` (§4's default, always allowed).
    Frontier,
    /// `H_{T,r1} . H_{T,r2}ᵀ` (masked `mxm`), refused unless the estimated
    /// `Σ_e |e|_r1 * |e|_r2` is within `budget` (§4's cardinality guard).
    Matrix {
        /// The entry-count budget the estimate is checked against.
        budget: u64,
    },
}

impl ComembershipForm {
    /// The design doc's default budget (10^8 entries, §4).
    pub const DEFAULT_BUDGET: u64 = 100_000_000;

    /// [`ComembershipForm::Matrix`] with the design doc's default budget.
    pub fn matrix_default() -> Self {
        ComembershipForm::Matrix { budget: Self::DEFAULT_BUDGET }
    }
}

/// One step of a [`crate::query::Query`]'s plan, in the order it was applied. See the module
/// doc comment for scope.
#[derive(Debug, Clone, PartialEq)]
pub enum PlanOp {
    /// Source: every vertex whose `column` entry matches `predicate` (D-09's "label vector",
    /// generalised to any property column since `nodus-core` has no separate label concept
    /// yet -- see `docs/V0-SCAFFOLD-STATUS.md`'s new section).
    LabelScan {
        /// The property column scanned.
        column: String,
        /// The predicate every kept vertex's entry must match.
        predicate: Predicate,
    },
    /// Source: an explicit, caller-supplied vertex set (not one of D-27's named operators,
    /// but necessary plumbing for golden queries that start from known ids, e.g. "Alice").
    FromVertices {
        /// How many ids were supplied.
        count: usize,
    },
    /// Set expand: one hop over `relation` in `dir` (`vxm`/`mxv`, structural semiring).
    Expand {
        /// The structural or identified relation expanded over.
        relation: String,
        /// Which direction the hop follows.
        dir: Direction,
    },
    /// `Reach(S, relations, min, max)`, D-29''.
    Reach {
        /// The relations whose structural union the frontier moves over.
        relations: Vec<String>,
        /// The minimum walk length whose endpoints are accumulated.
        min: usize,
        /// The maximum walk length (or unbounded, visited-mask closure).
        max: MaxHops,
        /// Which direction each hop follows.
        dir: Direction,
    },
    /// Hyper-expand: `mxv(H_{T,to}, vxm(v, H_{T,from}))`.
    HyperExpand {
        /// The hyper-relation type expanded through.
        hyper: String,
        /// The role the current frontier's vertices play in the touched hyperedges.
        from_role: String,
        /// The role the result's vertices play in those same hyperedges.
        to_role: String,
    },
    /// Co-membership, D-13''.
    Comembership {
        /// The hyper-relation type.
        hyper: String,
        /// The role the current frontier's vertices play.
        role_a: String,
        /// The role a co-member vertex plays.
        role_b: String,
        /// Frontier or guarded-matrix form.
        form: ComembershipForm,
    },
    /// Mask filter: keep only vertices whose `column` entry matches `predicate`.
    FilterMask {
        /// The property column filtered on.
        column: String,
        /// The predicate every kept vertex's entry must match.
        predicate: Predicate,
    },
    /// Set intersection of two vertex-set plans (the algebraic form of D-27 §5's role
    /// conjunction, when both sides are already vertex sets rather than hyperedge sets --
    /// see [`crate::hyperedge`] for the hyperedge-valued form the golden query actually uses).
    Intersect {
        /// The other operand's plan.
        other: Vec<PlanOp>,
    },
    /// Set union of two vertex-set plans.
    Union {
        /// The other operand's plan.
        other: Vec<PlanOp>,
    },
    /// Terminal/pivot: ids -> column gathers -> typed rows (T-026).
    Gather {
        /// The columns gathered, in row order.
        columns: Vec<String>,
    },
    /// Terminal: keep only the named columns of an already-gathered row set.
    Project {
        /// The columns kept, in row order.
        columns: Vec<String>,
    },
    /// Terminal: keep only the first `n` rows.
    Limit {
        /// The row cap.
        n: usize,
    },
    /// Terminal: the cardinality of the current vertex set or row set.
    Count,
    /// D-28 bridge: a bound (row-valued) result's `vertex` column becomes a set-valued
    /// frontier again -- the reverse of the implicit `Gather` bridge. Produced by
    /// [`crate::query::Query::collect`]. See `docs/design/04-query-and-operators.md` §10.
    Collect,
    /// D-28, genuinely new relative to D-27: a hash join between two row-valued query
    /// results (each a [`crate::query::Query<RowSet>`]) on a shared key column. The IR
    /// step records no join kind: the plan form is the inner join. Left/right/full outer
    /// joins exist ([`crate::join::JoinKind`], [`crate::join::hash_join_with`]) but are
    /// called directly, not through this op; see [`crate::join`]'s module doc comment.
    Join {
        /// The key column read from the left (`self`) row set.
        left_key: String,
        /// The key column read from the right row set.
        right_key: String,
        /// The right-hand operand's own plan, so a joined plan is still fully inspectable
        /// (mirrors how [`PlanOp::Intersect`]/[`PlanOp::Union`] carry `other`).
        right_plan: Vec<PlanOp>,
    },
}

/// One step of a [`crate::hyperedge::HyperEdgeQuery`]'s plan (D-27 §5's role-intersection
/// pattern): a chain of role constraints on hyperedges of one type, combined by `eWiseMult`
/// (AND) or `eWiseAdd` (OR) over the edge-vector space `incident` returns.
#[derive(Debug, Clone, PartialEq)]
pub enum RoleOp {
    /// The initial constraint: hyperedges where `vertex` plays `role`.
    From {
        /// The role.
        role: String,
        /// The vertex constrained to play it.
        vertex: VertexId,
    },
    /// AND (`eWiseMult`): keep only hyperedges where, additionally, `vertex` plays `role`.
    And {
        /// The role.
        role: String,
        /// The vertex constrained to play it.
        vertex: VertexId,
    },
    /// OR (`eWiseAdd`): also include hyperedges where `vertex` plays `role`.
    Or {
        /// The role.
        role: String,
        /// The vertex constrained to play it.
        vertex: VertexId,
    },
}

/// A hyperedge id produced by a [`crate::hyperedge::HyperEdgeQuery`] -- re-exported so callers
/// don't need a direct `nodus-core` dependency just to name the result type.
pub type HyperEdge = EdgeId;
/// A vertex id, re-exported for the same reason.
pub type Vertex = VertexId;
