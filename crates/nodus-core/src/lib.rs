//! `nodus-core`: engine-agnostic building blocks shared by everything downstream (storage,
//! algorithms, the embedded/server front ends). Its first real content is identity (T-020,
//! D-05) — see [`id`] — binary-edge relation storage built on top of it (T-021, D-06/D-10') —
//! see [`relation`] — role-typed hypergraph storage (T-023, D-11/D-12) — see
//! [`hyper_relation`] — and the property column store (T-030, D-19–D-22) — see [`columns`].

pub mod columns;
pub mod hyper_relation;
pub mod id;
pub mod relation;

pub use columns::{Column, ColumnKind, Value};
pub use hyper_relation::{HyperRelation, HyperRelationError};
pub use id::{
    EdgeId, EdgeKind, EdgeSlotAllocator, Id, IdError, Slot, SlotAllocator, StaleId, VertexId,
    VertexKind, VertexSlotAllocator, MAX_GEN, MAX_SLOT,
};
pub use relation::{IdentifiedRelation, RelationError, StructuralRelation};
