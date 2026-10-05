//! `nodus-algo`: the D-27 query surface -- a typed Rust builder over a small logical IR,
//! compiled straight down to calls into `nodus-core`'s relation/hyper-relation/traversal/
//! column modules over an existing, **immutable/published** [`nodus_core::Snapshot`]. This is
//! the crate's first real content (T-090, scoped from a v1-swarm effort into v0 work per the
//! owner's direct choice -- see `docs/V0-SCAFFOLD-STATUS.md`'s new section for the full
//! story), matching the pattern `nodus-core`/`nodus-store` got their first real content in
//! prior tasks.
//!
//! - [`ir`]: the logical IR ([`ir::PlanOp`]/[`ir::RoleOp`]) -- a data record of what a plan
//!   asked for, not an executor.
//! - [`query`]: the main builder, [`query::Query`], covering label scan, set expand,
//!   reachability, hyper-expand, co-membership, mask filter, gather, project, limit, count.
//!   Type-state ([`query::VertexSet`]/[`query::RowSet`]) makes calling a row-set-only method
//!   before `.gather()` a compile error.
//! - [`hyperedge`]: [`hyperedge::HyperEdgeQuery`], D-27 §5's role-intersection pattern
//!   ("Alice as buyer AND Bob as seller") as its own small edge-valued builder.
//! - [`comembership`]: shared execution for hyper-expand and both co-membership forms.
//! - [`error`][]: [`error::QueryError`].
//! - [`plan`] (D-28): a real, inspectable [`plan::Plan`]/[`plan::PlanStep`] layer over
//!   [`ir::PlanOp`], classifying each step as [`plan::Executor::Algebraic`] (GraphBLAS-shaped,
//!   set-valued) or [`plan::Executor::Relational`] (Rust row-valued), plus explicit
//!   `Collect`/`Bind` bridge steps ([`plan::BridgeKind`]).
//! - [`join`] (D-28): [`join::hash_join`], a real hash join between two
//!   [`query::Query<query::RowSet>`] results on a shared key column -- inner form plus
//!   [`join::hash_join_with`] for left/right/full outer, building from the smaller side.
//! - [`live_view`] (T-072): [`live_view::LiveView`], an owned, dense-re-indexed BOOL copy of
//!   one relation's live structure that holds **no** `Arc<Snapshot>`/level after it is built
//!   (06 §5: analytics never pin an epoch).
//! - [`analytics`] (T-070): native GraphBLAS BFS, connected components, PageRank, triangle
//!   count, degree statistics and weighted SSSP (weights materialised from a property column)
//!   on a view.
//! - [`topology`] (T-027/T-029): [`topology::CsrView`], a borrowed, allocation-free,
//!   newest-wins CSR view over a published level list, with `row_slice` (zero-copy row read)
//!   and `expand_rows` (`(row, nbr)` morsel unroll).
//! - [`expand_rows`] (T-029/T-027): `(row, nbr)` morsel unrolling and the small-frontier set
//!   expand, each with its Rust and GraphBLAS arm and the measured threshold between them.
//! - [`frontier`] (T-085 §7): slot-indexed frontiers -- `k_hop`/`Reach`/expand over
//!   `Vec<u64>` slot lists and bitset masks instead of `HashSet<VertexId>`.
//! - [`gather`] (T-026/T-031): the batched, column-major gather pipeline and the compiled
//!   predicate mask.
//! - [`hyper_analytics`] (T-071): hyperdegree, s-connected components (guarded `H·Hᵀ` /
//!   `Hᵀ·H`) and a 2-section clustering coefficient on a hyper view.
//!
//! **Scope, explicitly (D-27)**: no aggregation beyond `.count()`, no path enumeration, no
//! text language -- same D-27 boundary as `docs/design/04-query-and-operators.md` §1.
//! Deferred within the operator table itself: index lookup (no index type exists yet in
//! `nodus-core`) and `ExpandRows` (needs infrastructure this pass doesn't add) -- see
//! `docs/V0-SCAFFOLD-STATUS.md`'s new section for exactly why. **D-28 (this pass) adds real
//! joins** ([`join::hash_join`]) on top of that D-27 baseline -- see `docs/V0-SCAFFOLD-STATUS.md`'s
//! D-28 section for what got full treatment vs. what's deferred (filter-before-expand
//! enforcement; the outer join forms landed later, see [`join::hash_join_with`]).
//!
//! Every operator here reads through one already-published, read-only [`nodus_core::Snapshot`] --
//! there is no pending/delta/threshold concept anywhere in this module tree, no mutation path,
//! and no fold. A query builder over an existing immutable snapshot has no overlap with a
//! mutation-side fold policy. The new [`join::hash_join`] is a plain, one-shot `HashMap`-based
//! equi-join over two already-computed row sets -- it holds no state across calls and has nothing
//! resembling a threshold or a delta.

pub mod analytics;
pub mod comembership;
pub mod error;
pub mod expand_rows;
pub mod frontier;
pub mod gather;
pub mod hyper_analytics;
pub mod hyperedge;
pub mod ir;
pub mod join;
pub mod live_view;
pub mod plan;
pub mod query;
pub mod topology;

pub use analytics::{
    bfs, connected_components, degree_stats, edge_weights, pagerank, sssp, triangle_count, BfsResult, DegreeStats,
    DegreeSummary, EdgeWeights, PageRankOptions, PageRankResult, SsspResult, WeightSide,
};
pub use error::{QueryError, Result};
pub use expand_rows::{expand_union, ROW_EXTRACT_CROSSOVER, VXM_FRONTIER_THRESHOLD};
pub use frontier::{expand_slots, ids_of, k_hop_slots, reach_slots, Expander, Scratch, SlotMask};
pub use gather::{gather_batch, label_scan_slots, predicate_mask, CompiledPredicate, RowBatch};
pub use topology::CsrView;
pub use hyper_analytics::{hyper_clustering, hyperdegree, s_components, HyperClustering, HyperDegrees, Side};
pub use live_view::{LiveView, SlotMap, ViewKind};
pub use hyperedge::HyperEdgeQuery;
pub use ir::{order_values, CmpOp, ComembershipForm, PlanOp, Predicate, RoleOp};
pub use join::{
    hash_join, hash_join_inner, hash_join_with, BuildSide, JoinKind, JoinResult, JoinedRow, OuterJoinResult, OuterRow,
};
pub use plan::{BridgeKind, Executor, Plan, PlanError, PlanStep, StepKind};
pub use query::{Query, Row, RowSet, VertexSet};
