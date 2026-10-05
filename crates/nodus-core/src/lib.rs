//! `nodus-core`: engine-agnostic building blocks shared by everything downstream (storage,
//! algorithms, the embedded/server front ends). Its first real content is identity (T-020,
//! D-05) — see [`id`] — binary-edge relation storage built on top of it (T-021, D-06/D-10') —
//! see [`relation`] — role-typed hypergraph storage (T-023, D-11/D-12) — see
//! [`hyper_relation`] — traversal primitives built on top of relation storage (T-024,
//! D-29''/D-13'') — see [`traversal`] — the property column store, orthogonal to
//! topology (T-030, D-19–D-22) — see [`columns`] — and single-writer/many-reader MVCC
//! snapshots via `Arc`-swap (D-14) — see [`snapshot`] — whose relations (all three kinds)
//! are stored as immutable levels compacted by a Rust merge-join (D-15'/D-16' Stage 1) — see
//! [`level`].

pub mod check;
pub mod columns;
pub mod hyper_relation;
pub mod id;
pub mod level;
pub mod maintenance;
pub mod relation;
pub mod snapshot;
pub mod traversal;

pub use check::{CheckReport, Violation, ViolationKind};
pub use columns::{Column, ColumnKind, Value};
pub use hyper_relation::{HyperRelation, HyperRelationError, PublishedHyperRelation, WorkingHyperRelation};
pub use id::{
    EdgeId, EdgeKind, EdgeSlotAllocator, Id, IdError, Slot, SlotAllocator, SlotReusePolicy, StaleId, VertexId,
    VertexKind, VertexSlotAllocator, MAX_GEN, MAX_SLOT,
};
pub use maintenance::{CompactionPlan, CompactionReport, Compactor, CompactorStats, CompactorWaker, SnapshotRegistry};
pub use level::{CompactionPolicy, Level, LevelCsr, LevelValue, WorkingLevels};
pub use relation::{
    CommitStats, EdgeIdRaw, IdentifiedRelation, IdentifiedRestore, PublishedIdentifiedRelation, PublishedStructuralRelation,
    RelationError, StructuralRelation, WorkingIdentifiedRelation, WorkingStructuralRelation,
};
pub use snapshot::{Database, Snapshot, SnapshotError, WorkingSnapshot};
pub use traversal::{
    k_hop, reach, two_hop_via_mxm, Direction, MaxHops, StructuralExpand, TraversalError,
};

/// The engine execution context, re-exported for the `nodus` facade (T-090).
///
/// The facade constructs relations (`StructuralRelation::new(&Context)`, ...) and loads
/// checkpoints (`nodus_store::CheckpointStore::load(&Context)`) but must not depend on the
/// `graphblas` crate directly (its compile-time no-leak rule, `crates/nodus/tests/`). This is
/// the one path by which it obtains a `Context`; the type never appears in a facade public
/// signature.
pub use graphblas::Context;
