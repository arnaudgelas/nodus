//! `nodus-core`: engine-agnostic building blocks shared by everything downstream (storage,
//! algorithms, the embedded/server front ends). Its first real content is identity (T-020,
//! D-05) — see [`id`] — and relation storage built on top of it (T-021, D-06/D-10') — see
//! [`relation`].

pub mod id;
pub mod relation;

pub use id::{
    EdgeId, EdgeKind, EdgeSlotAllocator, Id, IdError, Slot, SlotAllocator, StaleId, VertexId,
    VertexKind, VertexSlotAllocator, MAX_GEN, MAX_SLOT,
};
pub use relation::{IdentifiedRelation, RelationError, StructuralRelation};
