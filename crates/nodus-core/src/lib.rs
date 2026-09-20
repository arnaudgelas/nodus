//! `nodus-core`: engine-agnostic building blocks shared by everything downstream (storage,
//! algorithms, the embedded/server front ends). Its first real content is identity (T-020,
//! D-05) — see [`id`].

pub mod id;

pub use id::{
    EdgeId, EdgeKind, EdgeSlotAllocator, Id, IdError, Slot, SlotAllocator, StaleId, VertexId,
    VertexKind, VertexSlotAllocator, MAX_GEN, MAX_SLOT,
};
