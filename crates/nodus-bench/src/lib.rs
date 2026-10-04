//! `nodus-bench`: the T-005 benchmark harness and the T-085 memory-model measurement.
//!
//! The crate is deliberately **read-only with respect to the engine**: it depends on
//! `nodus-core` and `nodus-algo` and calls nothing that is not already public. No engine
//! crate was modified to make these measurements possible — `Level::arena_bytes`,
//! `Level::transpose_bytes`, `SlotAllocator::gens`, `Column::set_at_index` and the level
//! free functions were all already `pub`.
//!
//! - [`rng`]: a dependency-free deterministic PRNG.
//! - [`gen`]: Erdős–Rényi, preferential-attachment, grid and hypergraph generators, each a
//!   pure function of `(parameters, seed)`.
//! - [`load`]: MatrixMarket and SNAP loaders, from a local path. **Nothing downloads.**
//! - [`meter`]: a counting global allocator plus peak RSS — and the explanation of why the
//!   two heaps (Rust's and GraphBLAS's) can be added rather than double-counted.
//! - [`checkpoint`]: T-051/T-052 — the D-24 checkpoint's save/load timing, on-disk size
//!   and per-phase peak memory, plus the structural comparison that verifies the round trip.
//! - [`build`]: assembling a `nodus_core::Database` of a given relation kind, policy and
//!   level count from a generated or loaded graph.
//! - [`memory`]: T-085 — the per-component memory measurement and its method.
//! - [`split`]: the matrix / gather split per query class.
//! - [`report`]: newline-delimited JSON and readable tables.
//!
//! The global allocator is installed here, so both the binary and this crate's own tests are
//! metered. That is also why every number this crate produces must be taken from a
//! **`--release`** build: a debug build's allocation pattern is not the shipped one.

#![allow(clippy::needless_range_loop)]

pub mod build;
pub mod checkpoint;
pub mod ckpt2;
pub mod followups;
pub mod gen;
pub mod hyperfmt;
pub mod hyperpath;
pub mod load;
pub mod maintenance;
pub mod memory;
pub mod meter;
pub mod readpath;
pub mod report;
pub mod rng;
pub mod split;

/// The counting allocator (see [`meter`]). Installing it here means the library's own tests
/// measure themselves the same way the binary does.
#[global_allocator]
static ALLOC: meter::Counting = meter::Counting;
