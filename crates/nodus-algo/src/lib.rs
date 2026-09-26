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
//!
//! **Scope, explicitly**: no joins, no aggregation beyond `.count()`, no text language --
//! same D-27 boundary as `docs/design/04-query-and-operators.md` §1. Deferred within the
//! operator table itself: index lookup (no index type exists yet in `nodus-core`) and
//! `ExpandRows` (needs infrastructure this pass doesn't add) -- see
//! `docs/V0-SCAFFOLD-STATUS.md`'s new section for exactly why.
//!
//! Every operator here reads through one already-published, read-only [`nodus_core::Snapshot`] --
//! there is no pending/delta/threshold concept anywhere in this module tree, no mutation path,
//! and no fold. A query builder over an existing immutable snapshot has no overlap with a
//! mutation-side fold policy.

pub mod comembership;
pub mod error;
pub mod hyperedge;
pub mod ir;
pub mod query;

pub use error::{QueryError, Result};
pub use hyperedge::HyperEdgeQuery;
pub use ir::{ComembershipForm, PlanOp, Predicate, RoleOp};
pub use query::{Query, Row, RowSet, VertexSet};
