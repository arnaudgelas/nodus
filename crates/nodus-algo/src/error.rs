//! Errors the query builder ([`crate::query`]/[`crate::hyperedge`]) can raise. Every variant
//! is either "the plan named something that doesn't exist in this snapshot" (a builder-level
//! mistake, caught before any GraphBLAS call happens) or a passthrough of an error already
//! defined by the layer underneath (`nodus-core`/`graphblas`) -- this module adds no new
//! failure *mode*, only a place to collect them uniformly for the IR/builder layer.

use std::fmt;

use graphblas::GraphBlasError;
use nodus_core::hyper_relation::HyperRelationError;
use nodus_core::id::StaleId;
use nodus_core::relation::RelationError;
use nodus_core::traversal::TraversalError;

/// Errors from building or executing a [`crate::query::Query`]/[`crate::hyperedge::HyperEdgeQuery`].
#[derive(Debug)]
pub enum QueryError {
    /// `.expand`/`.reach` named a structural or identified relation not present in the
    /// snapshot.
    UnknownRelation(String),
    /// `.hyper_expand`/`.comembership`/[`crate::hyperedge::HyperEdgeQuery`] named a
    /// hyper-relation type not present in the snapshot.
    UnknownHyperRelation(String),
    /// A named hyper-relation exists but does not declare the requested role.
    UnknownRole {
        /// The hyper-relation type name.
        hyper: String,
        /// The role name that wasn't declared.
        role: String,
    },
    /// `.label_scan`/`.filter_mask`/`.gather`/`.project` named a column not present in the
    /// snapshot.
    UnknownColumn(String),
    /// `.project` asked for a column that was never gathered onto the row set it is
    /// projecting from.
    UngatheredColumn(String),
    /// A `VertexId`/`EdgeId` argument (e.g. to [`crate::query::Query::from_vertices`] or
    /// [`crate::hyperedge::HyperEdgeQuery::from_role`]) did not resolve against the
    /// snapshot's allocator.
    StaleId(StaleId),
    /// A relation-level query failed underneath (see [`RelationError`]).
    Relation(RelationError),
    /// A hyper-relation-level query failed underneath (see [`HyperRelationError`]).
    HyperRelation(HyperRelationError),
    /// A traversal (`Reach`/`k_hop`/frontier expansion) failed underneath (see
    /// [`TraversalError`]).
    Traversal(TraversalError),
    /// The one real GraphBLAS call this crate makes on its own account (the guarded matrix
    /// co-membership form's `mxm`/`transpose`, `comembership.rs`) failed.
    GraphBlas(GraphBlasError),
    /// The guarded matrix co-membership form (D-13'') refused to run: the estimated
    /// `Σ_e |e_a| * |e_b|` work exceeds `budget`. Matches the design doc's contract exactly
    /// ("return the estimate so the caller can add a mask or switch to frontier form") --
    /// this is a refusal, not a silent fallback.
    CardinalityGuardExceeded {
        /// The estimated number of entries the dense-block computation would touch.
        estimate: u128,
        /// The budget it was checked against.
        budget: u64,
    },
    /// An analytics kernel ([`crate::analytics`]) was given a slot (e.g. a BFS source) that
    /// is not in the [`crate::live_view::LiveView`] it runs on -- not live at the snapshot
    /// the view was induced from.
    SlotNotInView(u64),
    /// A vertex-graph kernel ([`crate::analytics`]) was run on a non-square (hyper-relation
    /// incidence) view; use [`crate::hyper_analytics`] for those.
    ViewNotSquare,
    /// [`crate::analytics::edge_weights`] was pointed at a column holding something other
    /// than a finite number (a `Bool`/`String`/`Bytes`/`Timestamp` value, or a NaN/infinite
    /// float). Carries the column name.
    NonNumericWeight(String),
    /// [`crate::analytics::sssp`] found a negative-weight cycle reachable from the source, so
    /// shortest distances are undefined.
    NegativeCycle,
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QueryError::UnknownRelation(name) => write!(f, "unknown relation: {name:?}"),
            QueryError::UnknownHyperRelation(name) => write!(f, "unknown hyper-relation: {name:?}"),
            QueryError::UnknownRole { hyper, role } => write!(f, "hyper-relation {hyper:?} has no role {role:?}"),
            QueryError::UnknownColumn(name) => write!(f, "unknown column: {name:?}"),
            QueryError::UngatheredColumn(name) => write!(f, "column {name:?} was not gathered before project"),
            QueryError::StaleId(e) => write!(f, "stale id: {e}"),
            QueryError::Relation(e) => write!(f, "relation error: {e}"),
            QueryError::HyperRelation(e) => write!(f, "hyper-relation error: {e}"),
            QueryError::Traversal(e) => write!(f, "traversal error: {e}"),
            QueryError::GraphBlas(e) => write!(f, "GraphBLAS error: {e}"),
            QueryError::CardinalityGuardExceeded { estimate, budget } => {
                write!(f, "co-membership matrix form refused: estimate {estimate} exceeds budget {budget}")
            }
            QueryError::SlotNotInView(slot) => write!(f, "slot {slot} is not in the live view"),
            QueryError::ViewNotSquare => write!(f, "kernel needs a square (vertex x vertex) view"),
            QueryError::NonNumericWeight(c) => write!(f, "weight column {c:?} holds a non-numeric or non-finite value"),
            QueryError::NegativeCycle => write!(f, "a negative-weight cycle is reachable from the source"),
        }
    }
}

impl std::error::Error for QueryError {}

impl From<StaleId> for QueryError {
    fn from(e: StaleId) -> Self {
        QueryError::StaleId(e)
    }
}

impl From<RelationError> for QueryError {
    fn from(e: RelationError) -> Self {
        QueryError::Relation(e)
    }
}

impl From<HyperRelationError> for QueryError {
    fn from(e: HyperRelationError) -> Self {
        QueryError::HyperRelation(e)
    }
}

impl From<TraversalError> for QueryError {
    fn from(e: TraversalError) -> Self {
        QueryError::Traversal(e)
    }
}

impl From<GraphBlasError> for QueryError {
    fn from(e: GraphBlasError) -> Self {
        QueryError::GraphBlas(e)
    }
}

/// Convenience alias for a `Result` with [`QueryError`] as the error type.
pub type Result<T> = std::result::Result<T, QueryError>;
