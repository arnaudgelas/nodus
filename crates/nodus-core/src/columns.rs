//! Property column store (T-030, D-19 – D-22): slot-aligned, chunked typed columns with
//! type inference/widening and an `Any` fallback for genuinely mixed data.
//!
//! Per `docs/design/02-data-model.md` §6 / `docs/design/decision-log.md`'s D-19–D-22 rows:
//!
//! - A [`Column`] is one (label-or-relation, property-name) pair's worth of storage,
//!   conceptually — this module builds the column abstraction itself, generic over
//!   [`Slot`] (T-020), and does **not** wire it into a catalog/schema (out of scope here,
//!   see the module-level "scoped out" note below).
//! - Storage is chunked at `2^16` slots per chunk (D-19), each chunk carrying its own
//!   validity bitmap so "never written" and "explicitly `Null`" are both `None` on read,
//!   distinct from any real, possibly-zero/empty value.
//! - A column's type is inferred from its first non-null write; `Null` alone never pins a
//!   type. A later write of a wider numeric type than the column's current type triggers a
//!   one-time O(n) widening rewrite of the whole column (D-19) rather than an error. Two
//!   genuinely incompatible types (e.g. `Bool` then `I64`) fall back to `Any` (D-19) — see
//!   [`ColumnKind::Any`]'s doc comment for how that's represented internally.
//!
//! **Explicitly out of scope for this task** (left for a future catalog/schema layer,
//! T-032/whatever numbers that up): the catalog itself (labels/relation types/columns with
//! inferred types), staged/validate-then-apply bulk import (D-19's "no mid-import type
//! surprise can leave a half-written column" — that's a property of a *batch* API a catalog
//! would add on top of `Column::set`, not of `Column::set` itself), predicate-to-mask
//! compilation (D-21), and indexes (D-22, already deferred out of v0 per the decision log
//! unless Phase P users need them). What a catalog layer needs from *this* module is listed
//! at the bottom of `docs/V0-SCAFFOLD-STATUS.md`'s T-030 section.

use std::collections::HashMap;

use crate::id::Slot;

/// Number of bits of a slot index that select the offset within a chunk. `2^16` slots per
/// chunk, per D-19.
const CHUNK_BITS: u32 = 16;
/// Slots per chunk (`2^16`).
pub const CHUNK_SIZE: usize = 1 << CHUNK_BITS;
/// Mask selecting the intra-chunk offset bits of a slot index.
const CHUNK_MASK: u64 = (CHUNK_SIZE as u64) - 1;

/// A property value (D-20): `Null, Bool, I64, F64, String, Bytes, Timestamp`.
///
/// Concrete Rust representations chosen for v0:
/// - `String` is **not** stored inline in a column; see [`Column`]'s doc comment — a
///   `Value::String` is what callers pass in and get back out, but internally a `String`-typed
///   column stores an interned `u32` id (D-19's "String (interned)").
/// - `Timestamp` is a plain `i64` (milliseconds since the Unix epoch, UTC). The design doc
///   doesn't pin down a unit; milliseconds-since-epoch is the ordinary choice and is
///   documented here so nothing downstream has to guess.
/// - `Bytes` is `Vec<u8>`.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// Explicitly absent / unset. Writing `Null` clears a slot's validity bit; it never
    /// establishes or changes a column's inferred type.
    Null,
    /// Boolean.
    Bool(bool),
    /// Signed 64-bit integer.
    I64(i64),
    /// 64-bit float.
    F64(f64),
    /// A string. Stored, once a column commits to the `String` type, as an interned id
    /// (see [`Column`]).
    String(String),
    /// Arbitrary bytes.
    Bytes(Vec<u8>),
    /// Milliseconds since the Unix epoch (UTC).
    Timestamp(i64),
}

/// The primitive type a [`Column`] has committed to, once its first non-null value has been
/// written. Distinct from [`ColumnKind`] (the public, observable state, which also covers
/// "no value written yet" and "fell back to `Any`").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrimitiveType {
    Bool,
    I64,
    F64,
    String,
    Bytes,
    Timestamp,
}

impl PrimitiveType {
    /// The primitive type a non-null [`Value`] would commit a fresh column to. `None` only
    /// for `Value::Null`, which never establishes a type (callers must not call this with
    /// `Null` — see the `debug_assert` at the one call site).
    fn of(value: &Value) -> Option<Self> {
        match value {
            Value::Null => None,
            Value::Bool(_) => Some(PrimitiveType::Bool),
            Value::I64(_) => Some(PrimitiveType::I64),
            Value::F64(_) => Some(PrimitiveType::F64),
            Value::String(_) => Some(PrimitiveType::String),
            Value::Bytes(_) => Some(PrimitiveType::Bytes),
            Value::Timestamp(_) => Some(PrimitiveType::Timestamp),
        }
    }
}

/// The publicly observable state of a [`Column`]: whether it has committed to a type yet,
/// which one, or whether it has fallen back to storing [`Value`] itself per slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnKind {
    /// No non-null value has ever been written; the column has no type yet.
    Unset,
    /// Committed to `Bool`.
    Bool,
    /// Committed to `I64`.
    I64,
    /// Committed to `F64` (possibly having widened from `I64` — see D-19).
    F64,
    /// Committed to `String` (interned).
    String,
    /// Committed to `Bytes`.
    Bytes,
    /// Committed to `Timestamp`.
    Timestamp,
    /// Genuinely mixed, non-widenable data (D-19): every slot's value is stored as a full
    /// [`Value`] rather than a typed primitive array. Chosen representation over, say, a
    /// tagged union of typed arrays plus a type-tag array, because it is by far the simplest
    /// thing that is obviously correct, and `Any` is explicitly the "we gave up on being
    /// clever" escape hatch (D-19) rather than a path v0 expects to be performance-sensitive
    /// — a future optimization (columnar tagged storage) is possible but not built here.
    Any,
}

impl From<PrimitiveType> for ColumnKind {
    fn from(p: PrimitiveType) -> Self {
        match p {
            PrimitiveType::Bool => ColumnKind::Bool,
            PrimitiveType::I64 => ColumnKind::I64,
            PrimitiveType::F64 => ColumnKind::F64,
            PrimitiveType::String => ColumnKind::String,
            PrimitiveType::Bytes => ColumnKind::Bytes,
            PrimitiveType::Timestamp => ColumnKind::Timestamp,
        }
    }
}

/// If a column currently holding `cur`-typed values receives an incoming value of type
/// `incoming`, is there a numeric type that losslessly-enough covers both (D-19's
/// "widening"), and if so which one should the column widen to (or stay at)?
///
/// v0's numeric widening lattice is exactly `I64 -> F64`, per the design doc's own example.
/// Nothing else is treated as numeric for this purpose: `Bool` is not silently promoted to
/// `I64`/`F64` (a bool-typed property receiving an integer write is exactly the kind of
/// "genuinely mixed" data D-19 says should fall back to `Any`, not a widening), and
/// `Timestamp`, despite being represented as an `i64` internally, is treated as its own
/// semantic type rather than numeric-interchangeable with `I64`/`F64` — this is a judgment
/// call the design doc doesn't pin down, documented here rather than silently assumed.
fn numeric_widen_target(cur: PrimitiveType, incoming: PrimitiveType) -> Option<PrimitiveType> {
    use PrimitiveType::{F64, I64};
    match (cur, incoming) {
        (I64, I64) => Some(I64),
        (F64, F64) => Some(F64),
        (I64, F64) => Some(F64), // widen the column
        (F64, I64) => Some(F64), // column stays F64; incoming I64 is cast down on write
        _ => None,
    }
}

/// A simple string interner (D-19: "String (interned)"): a `Vec<String>` plus a
/// `HashMap<String, u32>` from string to index. Deliberately not an external interning crate
/// — `deny.toml`'s D-01 allow-list wasn't extended for one, and this is genuinely enough for
/// v0 (no reclamation/GC of interned strings; a column's interner only grows, matching the
/// same "simple, obviously correct" bias as the `Any` fallback above).
///
/// **Scoped decision**: each [`Column`] owns its own interner rather than sharing one across
/// columns/a catalog. A future catalog layer that wants cross-column string sharing (e.g. the
/// same label name appearing as a property value in many columns) would need to hoist this
/// out into a catalog-level interner and change `Column`'s `String`-typed storage to hold ids
/// into that shared table instead — not done here since there is no catalog yet to share it
/// with.
#[derive(Debug, Clone, Default)]
struct StringInterner {
    strings: Vec<String>,
    index: HashMap<String, u32>,
}

impl StringInterner {
    fn intern(&mut self, s: &str) -> u32 {
        if let Some(&id) = self.index.get(s) {
            return id;
        }
        let id = self.strings.len() as u32;
        self.strings.push(s.to_owned());
        self.index.insert(s.to_owned(), id);
        id
    }

    fn resolve(&self, id: u32) -> &str {
        &self.strings[id as usize]
    }
}

/// A validity bitmap: one bit per slot in a chunk, `Vec<u64>`-backed. Bit set = "this slot has
/// been written a non-null value and not since cleared"; bit clear = "never written, or
/// explicitly set to `Null`" — both read back as `None`, which is the property this whole
/// module exists to make hold (see the module doc's validity-bitmap-semantics test below).
#[derive(Debug, Clone)]
struct Bitset {
    words: Vec<u64>,
}

impl Bitset {
    fn new(len_bits: usize) -> Self {
        Bitset {
            words: vec![0u64; len_bits.div_ceil(64)],
        }
    }

    fn get(&self, i: usize) -> bool {
        (self.words[i / 64] >> (i % 64)) & 1 != 0
    }

    fn set(&mut self, i: usize, value: bool) {
        let word = &mut self.words[i / 64];
        let bit = 1u64 << (i % 64);
        if value {
            *word |= bit;
        } else {
            *word &= !bit;
        }
    }
}

/// Iterates the set bit positions (ascending) of one validity word.
struct PresentBits(u64);

impl Iterator for PresentBits {
    type Item = usize;
    fn next(&mut self) -> Option<usize> {
        if self.0 == 0 {
            return None;
        }
        let bit = self.0.trailing_zeros() as usize;
        self.0 &= self.0 - 1;
        Some(bit)
    }
}

/// One chunk's typed backing storage, `CHUNK_SIZE` elements long regardless of variant.
/// Which variant a chunk uses always matches its owning [`Column`]'s current [`ColumnKind`]
/// at the time the chunk was allocated or last rewritten (widening/`Any`-conversion rewrite
/// every existing chunk in lockstep — see [`Column::widen_to`]/[`Column::convert_to_any`]).
#[derive(Debug, Clone)]
enum ChunkStorage {
    Bool(Vec<bool>),
    I64(Vec<i64>),
    F64(Vec<f64>),
    /// Interned string ids (into the owning [`Column`]'s [`StringInterner`]).
    StringId(Vec<u32>),
    Bytes(Vec<Vec<u8>>),
    Timestamp(Vec<i64>),
    Any(Vec<Value>),
}

impl ChunkStorage {
    fn new(ty: PrimitiveType, size: usize) -> Self {
        match ty {
            PrimitiveType::Bool => ChunkStorage::Bool(vec![false; size]),
            PrimitiveType::I64 => ChunkStorage::I64(vec![0; size]),
            PrimitiveType::F64 => ChunkStorage::F64(vec![0.0; size]),
            PrimitiveType::String => ChunkStorage::StringId(vec![0; size]),
            PrimitiveType::Bytes => ChunkStorage::Bytes(vec![Vec::new(); size]),
            PrimitiveType::Timestamp => ChunkStorage::Timestamp(vec![0; size]),
        }
    }

    fn new_any(size: usize) -> Self {
        ChunkStorage::Any(vec![Value::Null; size])
    }
}

/// One `2^16`-slot chunk: a validity bitmap plus typed backing storage.
#[derive(Debug, Clone)]
struct Chunk {
    validity: Bitset,
    data: ChunkStorage,
}

impl Chunk {
    fn new(ty: PrimitiveType) -> Self {
        Chunk {
            validity: Bitset::new(CHUNK_SIZE),
            data: ChunkStorage::new(ty, CHUNK_SIZE),
        }
    }

    fn new_any() -> Self {
        Chunk {
            validity: Bitset::new(CHUNK_SIZE),
            data: ChunkStorage::new_any(CHUNK_SIZE),
        }
    }
}

/// A chunked, typed property column (D-19), indexed by [`Slot`] (T-020).
///
/// Not wired into any catalog/schema — see the module doc's "scoped out" list. A column is
/// created empty ([`Column::new`]) and only allocates chunk storage lazily, as slots within
/// that chunk are actually written (`chunks` is a `Vec<Option<Chunk>>`; an untouched chunk is
/// `None` and reads as all-`Null` without ever allocating `CHUNK_SIZE` elements for it) —
/// this matters because slot indices can be sparse (e.g. one write at slot `10_000_000`
/// should not eagerly allocate ~153 chunks' worth of default values).
#[derive(Debug, Clone)]
pub struct Column {
    kind: ColumnKind,
    /// Only meaningful once `kind` is a fixed primitive kind (not `Unset`/`Any`); kept
    /// separately from `kind` because `kind` is `pub`-observable `ColumnKind` while this is
    /// the internal type actually driving storage/widening decisions. Always in sync with
    /// `kind` (see `set_kind`).
    ty: Option<PrimitiveType>,
    chunks: Vec<Option<Chunk>>,
    interner: StringInterner,
}

impl Default for Column {
    fn default() -> Self {
        Self::new()
    }
}

impl Column {
    /// An empty column: no type committed yet, no chunks allocated.
    pub fn new() -> Self {
        Column {
            kind: ColumnKind::Unset,
            ty: None,
            chunks: Vec::new(),
            interner: StringInterner::default(),
        }
    }

    /// The column's current observable state.
    pub fn kind(&self) -> ColumnKind {
        self.kind
    }

    fn chunk_index(slot: Slot) -> (usize, usize) {
        let idx = slot.index();
        ((idx >> CHUNK_BITS) as usize, (idx & CHUNK_MASK) as usize)
    }

    fn ensure_chunk_slot(&mut self, chunk_idx: usize) {
        if self.chunks.len() <= chunk_idx {
            self.chunks.resize(chunk_idx + 1, None);
        }
    }

    /// Writes `value` at `slot`. See the module doc for the type-inference/widening/`Any`
    /// rules this implements.
    pub fn set(&mut self, slot: Slot, value: Value) {
        let (chunk_idx, offset) = Self::chunk_index(slot);

        if matches!(value, Value::Null) {
            // Null never establishes a type. If the chunk was never allocated, the slot was
            // already implicitly null -- nothing to do.
            if let Some(Some(chunk)) = self.chunks.get_mut(chunk_idx) {
                chunk.validity.set(offset, false);
            }
            return;
        }

        match self.kind {
            ColumnKind::Unset => {
                let incoming = PrimitiveType::of(&value)
                    .expect("Value::Null already handled above, so this is a non-null value");
                self.kind = incoming.into();
                self.ty = Some(incoming);
                self.ensure_chunk_slot(chunk_idx);
                if self.chunks[chunk_idx].is_none() {
                    self.chunks[chunk_idx] = Some(Chunk::new(incoming));
                }
                self.write_typed(chunk_idx, offset, value);
            }
            ColumnKind::Any => {
                self.ensure_chunk_slot(chunk_idx);
                if self.chunks[chunk_idx].is_none() {
                    self.chunks[chunk_idx] = Some(Chunk::new_any());
                }
                self.write_any(chunk_idx, offset, value);
            }
            _ => {
                let cur = self.ty.expect("fixed ColumnKind always has a ty");
                let incoming = PrimitiveType::of(&value).expect("non-null, handled above");
                if incoming == cur {
                    self.ensure_chunk_slot(chunk_idx);
                    if self.chunks[chunk_idx].is_none() {
                        self.chunks[chunk_idx] = Some(Chunk::new(cur));
                    }
                    self.write_typed(chunk_idx, offset, value);
                } else if let Some(target) = numeric_widen_target(cur, incoming) {
                    if target != cur {
                        self.widen_to(target);
                    }
                    self.ensure_chunk_slot(chunk_idx);
                    if self.chunks[chunk_idx].is_none() {
                        self.chunks[chunk_idx] = Some(Chunk::new(target));
                    }
                    self.write_typed(chunk_idx, offset, value);
                } else {
                    self.convert_to_any();
                    self.ensure_chunk_slot(chunk_idx);
                    if self.chunks[chunk_idx].is_none() {
                        self.chunks[chunk_idx] = Some(Chunk::new_any());
                    }
                    self.write_any(chunk_idx, offset, value);
                }
            }
        }
    }

    /// Writes a non-null `value` into a fixed-typed chunk at `offset`, casting numeric values
    /// down to the chunk's actual storage type where needed (e.g. an `I64` value landing on an
    /// already-`F64` column after a previous widening).
    fn write_typed(&mut self, chunk_idx: usize, offset: usize, value: Value) {
        let chunk = self.chunks[chunk_idx].as_mut().expect("ensured above");
        chunk.validity.set(offset, true);
        match (&mut chunk.data, value) {
            (ChunkStorage::Bool(arr), Value::Bool(b)) => arr[offset] = b,
            (ChunkStorage::I64(arr), Value::I64(i)) => arr[offset] = i,
            (ChunkStorage::F64(arr), Value::F64(f)) => arr[offset] = f,
            // Column widened to F64 but this particular write is (still) an I64 -- cast down.
            (ChunkStorage::F64(arr), Value::I64(i)) => arr[offset] = i as f64,
            (ChunkStorage::StringId(arr), Value::String(s)) => {
                arr[offset] = self.interner.intern(&s);
            }
            (ChunkStorage::Bytes(arr), Value::Bytes(b)) => arr[offset] = b,
            (ChunkStorage::Timestamp(arr), Value::Timestamp(t)) => arr[offset] = t,
            (storage, value) => unreachable!(
                "write_typed called with a value/storage combination the caller should have \
                 already resolved via numeric_widen_target or the Any fallback: {storage:?} vs {value:?}"
            ),
        }
    }

    fn write_any(&mut self, chunk_idx: usize, offset: usize, value: Value) {
        let chunk = self.chunks[chunk_idx].as_mut().expect("ensured above");
        chunk.validity.set(offset, true);
        match &mut chunk.data {
            ChunkStorage::Any(arr) => arr[offset] = value,
            _ => unreachable!("Any-kind column always has Any-storage chunks"),
        }
    }

    /// Rewrites every existing chunk from the current primitive type to `target` (D-19's
    /// one-time O(n) widening rewrite). Only ever called with `target = F64`, `cur = I64` in
    /// v0 (see [`numeric_widen_target`]), but written generically over the pair for clarity.
    fn widen_to(&mut self, target: PrimitiveType) {
        let cur = self.ty.expect("widen_to only called on a fixed-type column");
        for chunk in self.chunks.iter_mut().flatten() {
            chunk.data = match (&chunk.data, cur, target) {
                (ChunkStorage::I64(arr), PrimitiveType::I64, PrimitiveType::F64) => {
                    ChunkStorage::F64(arr.iter().map(|&i| i as f64).collect())
                }
                _ => unreachable!("only I64 -> F64 widening is implemented (see numeric_widen_target)"),
            };
        }
        self.ty = Some(target);
        self.kind = target.into();
    }

    /// Converts every existing chunk (and the column itself) to the `Any` fallback (D-19):
    /// every currently-stored value, respecting its chunk's validity bitmap (an invalid slot
    /// becomes `Value::Null` in the new storage, matching what it already read as), is
    /// materialized into a `Vec<Value>`.
    fn convert_to_any(&mut self) {
        for chunk in self.chunks.iter_mut().flatten() {
            let size = match &chunk.data {
                ChunkStorage::Bool(a) => a.len(),
                ChunkStorage::I64(a) => a.len(),
                ChunkStorage::F64(a) => a.len(),
                ChunkStorage::StringId(a) => a.len(),
                ChunkStorage::Bytes(a) => a.len(),
                ChunkStorage::Timestamp(a) => a.len(),
                ChunkStorage::Any(a) => a.len(),
            };
            let mut values = Vec::with_capacity(size);
            for i in 0..size {
                if !chunk.validity.get(i) {
                    values.push(Value::Null);
                    continue;
                }
                let v = match &chunk.data {
                    ChunkStorage::Bool(a) => Value::Bool(a[i]),
                    ChunkStorage::I64(a) => Value::I64(a[i]),
                    ChunkStorage::F64(a) => Value::F64(a[i]),
                    ChunkStorage::StringId(a) => Value::String(self.interner.resolve(a[i]).to_owned()),
                    ChunkStorage::Bytes(a) => Value::Bytes(a[i].clone()),
                    ChunkStorage::Timestamp(a) => Value::Timestamp(a[i]),
                    ChunkStorage::Any(a) => a[i].clone(),
                };
                values.push(v);
            }
            chunk.data = ChunkStorage::Any(values);
        }
        self.ty = None;
        self.kind = ColumnKind::Any;
    }

    /// Reads the value at `slot`. Returns `None` for a slot that was never written, or was
    /// explicitly written `Value::Null` -- the two are indistinguishable by design (an unset
    /// slot and one deliberately cleared are the same observable state), and both are
    /// distinct from `Some(Value::I64(0))`/`Some(Value::Bool(false))`/etc, which mean "this
    /// slot really was written that zero-ish value."
    pub fn get(&self, slot: Slot) -> Option<Value> {
        let (chunk_idx, offset) = Self::chunk_index(slot);
        let chunk = self.chunks.get(chunk_idx)?.as_ref()?;
        if !chunk.validity.get(offset) {
            return None;
        }
        Some(self.value_in(chunk, offset))
    }

    /// The value stored at `offset` of `chunk`; the caller has checked the validity bit.
    fn value_in(&self, chunk: &Chunk, offset: usize) -> Value {
        match &chunk.data {
            ChunkStorage::Bool(a) => Value::Bool(a[offset]),
            ChunkStorage::I64(a) => Value::I64(a[offset]),
            ChunkStorage::F64(a) => Value::F64(a[offset]),
            ChunkStorage::StringId(a) => Value::String(self.interner.resolve(a[offset]).to_owned()),
            ChunkStorage::Bytes(a) => Value::Bytes(a[offset].clone()),
            ChunkStorage::Timestamp(a) => Value::Timestamp(a[offset]),
            ChunkStorage::Any(a) => a[offset].clone(),
        }
    }

    /// Writes `value` at raw slot index `idx` -- equivalent to
    /// `self.set(Slot::from_index(idx), value)`, exposed publicly because
    /// `Slot::from_index` is crate-private and a checkpoint loader (D-24, `nodus-store`'s
    /// `checkpoint` module) restores column entries before any `SlotAllocator` in the
    /// checkpoint has necessarily minted a matching live `Id` -- it only has the raw index a
    /// checkpoint's column file recorded.
    pub fn set_at_index(&mut self, idx: u64, value: Value) {
        self.set(Slot::from_index(idx), value);
    }

    /// Iterates every currently-valid (not never-written, not explicitly `Null`) `(slot
    /// index, value)` pair, in ascending index order. Added for D-24 (checkpoint save):
    /// writing a column's checkpoint file needs to enumerate its entries without a live
    /// `SlotAllocator`/`Slot` on hand, just the raw indices [`Self::set_at_index`] restores
    /// from later. O(allocated capacity), not O(live entries) -- acceptable for a checkpoint
    /// write, which is already O(state size) end to end.
    pub fn iter_entries(&self) -> impl Iterator<Item = (u64, Value)> + '_ {
        let total = self.chunks.len() as u64 * CHUNK_SIZE as u64;
        (0..total).filter_map(move |idx| self.get(Slot::from_index(idx)).map(|v| (idx, v)))
    }

    /// Same `(slot index, value)` sequence as [`Self::iter_entries`] (ascending index, only
    /// valid entries), but sparse-aware: unallocated chunks are skipped without a look, and
    /// inside an allocated chunk the validity bitmap is scanned a 64-bit word at a time, so
    /// the cost is O(allocated chunks * words per chunk + present entries) rather than one
    /// `get` per allocated slot. A chunk is `2^16` slots = 1024 words; a column with one
    /// value per chunk pays 1024 word tests per chunk instead of 65536 slot lookups.
    pub fn iter_present(&self) -> impl Iterator<Item = (u64, Value)> + '_ {
        self.chunks.iter().enumerate().flat_map(move |(ci, chunk)| {
            let base = (ci as u64) << CHUNK_BITS;
            chunk.iter().flat_map(move |chunk| {
                chunk.validity.words.iter().enumerate().flat_map(move |(wi, &word)| {
                    PresentBits(word).map(move |bit| {
                        let offset = wi * 64 + bit;
                        (base + offset as u64, self.value_in(chunk, offset))
                    })
                })
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::{Slot, SlotAllocator, VertexKind};

    /// Mints `Slot`s the same way T-020/T-021's tests do (via a real allocator), so tests here
    /// exercise the same `Slot` values a real caller (going through a `SlotAllocator`) would
    /// see, rather than constructing indices out of thin air.
    fn slots(n: u64) -> Vec<Slot> {
        let mut alloc: SlotAllocator<VertexKind> = SlotAllocator::new();
        (0..n).map(|_| alloc.allocate()).collect()
    }

    fn slot_at(idx: u64) -> Slot {
        // Slot has no public constructor from an arbitrary index (by design -- see id.rs); a
        // real allocator is the only way to mint one from outside the crate, so drive one up
        // to the index we want.
        let mut alloc: SlotAllocator<VertexKind> = SlotAllocator::new();
        let mut last = alloc.allocate();
        for _ in 0..idx {
            last = alloc.allocate();
        }
        last
    }

    // ---- chunk-boundary routing ----

    #[test]
    fn write_read_round_trip_straddling_chunk_boundary() {
        let mut col = Column::new();
        let boundary = CHUNK_SIZE as u64;
        let s_before = slot_at(boundary - 1); // last slot of chunk 0
        let s_at = slot_at(boundary); // first slot of chunk 1
        let s_after = slot_at(boundary + 1); // second slot of chunk 1

        col.set(s_before, Value::I64(111));
        col.set(s_at, Value::I64(222));
        col.set(s_after, Value::I64(333));

        assert_eq!(col.get(s_before), Some(Value::I64(111)));
        assert_eq!(col.get(s_at), Some(Value::I64(222)));
        assert_eq!(col.get(s_after), Some(Value::I64(333)));

        // And a slot in between (still chunk 0, near the end) that was never written reads
        // back None, confirming chunk 0's allocation didn't spuriously default-populate it.
        let s_mid = slot_at(boundary - 2);
        assert_eq!(col.get(s_mid), None);
    }

    #[test]
    fn writes_in_far_apart_chunks_do_not_allocate_everything_in_between() {
        let mut col = Column::new();
        let far = slot_at(5 * CHUNK_SIZE as u64 + 3);
        col.set(far, Value::I64(42));
        // Only chunk index 5 should be materialized; chunks 0..=4 stay None.
        assert!(col.chunks[0..5].iter().all(|c| c.is_none()));
        assert!(col.chunks[5].is_some());
        assert_eq!(col.get(far), Some(Value::I64(42)));
    }

    // ---- type inference ----

    #[test]
    fn null_first_write_does_not_pin_a_type() {
        let mut col = Column::new();
        let s = slot_at(0);
        col.set(s, Value::Null);
        assert_eq!(col.kind(), ColumnKind::Unset);
        assert_eq!(col.get(s), None);

        col.set(s, Value::I64(7));
        assert_eq!(col.kind(), ColumnKind::I64);
        assert_eq!(col.get(s), Some(Value::I64(7)));
    }

    // ---- widening ----

    #[test]
    fn widening_i64_then_f64_reads_back_both_old_and_new_values_correctly() {
        let mut col = Column::new();
        let ss = slots(4);

        col.set(ss[0], Value::I64(10));
        col.set(ss[1], Value::I64(-20));
        assert_eq!(col.kind(), ColumnKind::I64);

        // This write triggers widening I64 -> F64.
        col.set(ss[2], Value::F64(3.5));
        assert_eq!(col.kind(), ColumnKind::F64);

        // A later I64 write to the now-F64 column is cast down, not rejected/Any'd.
        col.set(ss[3], Value::I64(99));
        assert_eq!(col.kind(), ColumnKind::F64);

        assert_eq!(col.get(ss[0]), Some(Value::F64(10.0)));
        assert_eq!(col.get(ss[1]), Some(Value::F64(-20.0)));
        assert_eq!(col.get(ss[2]), Some(Value::F64(3.5)));
        assert_eq!(col.get(ss[3]), Some(Value::F64(99.0)));
    }

    #[test]
    fn widening_across_a_chunk_boundary_rewrites_every_chunk() {
        let mut col = Column::new();
        let s0 = slot_at(0);
        let s1 = slot_at(CHUNK_SIZE as u64 + 10);

        col.set(s0, Value::I64(1));
        col.set(s1, Value::I64(2));
        col.set(s0, Value::F64(1.5)); // widen while chunk 0 and chunk 1 both exist

        assert_eq!(col.kind(), ColumnKind::F64);
        assert_eq!(col.get(s0), Some(Value::F64(1.5)));
        assert_eq!(col.get(s1), Some(Value::F64(2.0)));
    }

    // ---- Any fallback ----

    #[test]
    fn incompatible_types_fall_back_to_any_and_preserve_prior_values() {
        let mut col = Column::new();
        let ss = slots(3);

        col.set(ss[0], Value::Bool(true));
        col.set(ss[1], Value::Bool(false));
        assert_eq!(col.kind(), ColumnKind::Bool);

        // Bool + I64 is not numeric-widenable -> Any.
        col.set(ss[2], Value::I64(5));
        assert_eq!(col.kind(), ColumnKind::Any);

        assert_eq!(col.get(ss[0]), Some(Value::Bool(true)));
        assert_eq!(col.get(ss[1]), Some(Value::Bool(false)));
        assert_eq!(col.get(ss[2]), Some(Value::I64(5)));

        // Once Any, arbitrary further mixes are all just accepted.
        let s4 = slot_at(4);
        col.set(s4, Value::String("hi".into()));
        assert_eq!(col.get(s4), Some(Value::String("hi".into())));
        assert_eq!(col.kind(), ColumnKind::Any);
    }

    #[test]
    fn any_fallback_preserves_unset_slots_as_null_not_a_default() {
        let mut col = Column::new();
        let ss = slots(3);
        col.set(ss[0], Value::Bool(true));
        // ss[1] never written.
        col.set(ss[2], Value::I64(1)); // triggers Any conversion

        assert_eq!(col.get(ss[0]), Some(Value::Bool(true)));
        assert_eq!(col.get(ss[1]), None);
        assert_eq!(col.get(ss[2]), Some(Value::I64(1)));
    }

    // ---- validity bitmap: unset vs explicit zero ----

    #[test]
    fn unwritten_slot_is_none_not_a_zero_default() {
        let mut col = Column::new();
        let ss = slots(2);
        col.set(ss[0], Value::I64(0)); // explicit zero
        // ss[1] never touched.

        assert_eq!(col.get(ss[0]), Some(Value::I64(0)));
        assert_eq!(col.get(ss[1]), None);
    }

    #[test]
    fn explicit_null_clears_a_previously_written_slot() {
        let mut col = Column::new();
        let s = slot_at(0);
        col.set(s, Value::I64(123));
        assert_eq!(col.get(s), Some(Value::I64(123)));

        col.set(s, Value::Null);
        assert_eq!(col.get(s), None);

        // Re-writing after a Null-clear works normally.
        col.set(s, Value::I64(456));
        assert_eq!(col.get(s), Some(Value::I64(456)));
    }

    #[test]
    fn false_and_empty_values_are_distinguishable_from_unset() {
        let mut col = Column::new();
        let ss = slots(4);
        col.set(ss[0], Value::Bool(false));
        col.set(ss[1], Value::Bytes(Vec::new()));
        col.set(ss[2], Value::String(String::new()));
        // ss[3] left unset -- but note: Bool/Bytes/String are mutually incompatible, so by
        // the time ss[2] is written the column has already fallen back to Any. That's fine;
        // the property under test (unset vs zero-valued) holds either way.

        assert_eq!(col.get(ss[0]), Some(Value::Bool(false)));
        assert_eq!(col.get(ss[1]), Some(Value::Bytes(Vec::new())));
        assert_eq!(col.get(ss[2]), Some(Value::String(String::new())));
        assert_eq!(col.get(ss[3]), None);
    }

    // ---- string interning ----

    #[test]
    fn repeated_strings_intern_to_the_same_id_and_read_back_equal() {
        let mut col = Column::new();
        let ss = slots(3);
        col.set(ss[0], Value::String("alice".into()));
        col.set(ss[1], Value::String("bob".into()));
        col.set(ss[2], Value::String("alice".into()));

        assert_eq!(col.get(ss[0]), Some(Value::String("alice".into())));
        assert_eq!(col.get(ss[1]), Some(Value::String("bob".into())));
        assert_eq!(col.get(ss[2]), Some(Value::String("alice".into())));

        // Confirm they actually share one interned id (not just "happen to read back equal").
        match (&col.chunks[0].as_ref().unwrap().data, ) {
            (ChunkStorage::StringId(ids),) => {
                assert_eq!(ids[Column::chunk_index(ss[0]).1], ids[Column::chunk_index(ss[2]).1]);
                assert_ne!(ids[Column::chunk_index(ss[0]).1], ids[Column::chunk_index(ss[1]).1]);
            }
            _ => panic!("expected StringId storage"),
        }
    }

    // ---- property-style randomized test (fixed-seed LCG, matching id.rs/relation.rs style) ----

    /// Same tiny deterministic LCG as `id.rs`/`relation.rs`'s tests (Numerical Recipes-style
    /// constants) -- no external randomness crate, fully reproducible.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0
        }
        fn next_below(&mut self, bound: usize) -> usize {
            (self.next() % bound as u64) as usize
        }
    }

    #[test]
    fn property_random_writes_across_thousands_of_slots_read_back_correctly() {
        const N: u64 = 5_000;
        let mut col = Column::new();
        let ss = slots(N);
        let mut rng = Lcg(0x00C0_FFEE_1234_5678_u64);

        // Ground-truth model, independent of Column's own internals.
        let mut model: Vec<Option<Value>> = vec![None; N as usize];

        // Random order of (slot index, value) writes; every value is I64 or F64 so the
        // column stays numeric throughout (widening is exercised elsewhere) and every write
        // is checked against the model immediately plus a final full sweep.
        let mut order: Vec<usize> = (0..N as usize).collect();
        // Fisher-Yates shuffle using the LCG.
        for i in (1..order.len()).rev() {
            let j = rng.next_below(i + 1);
            order.swap(i, j);
        }

        // Deliberately I64-only (Null aside): widening/Any are exercised by their own,
        // targeted tests above -- mixing numeric types in here would mean the model has to
        // reproduce Column's own widening rewrite to stay correct, which would make this test
        // an indirect re-implementation of the code under test rather than an independent
        // check. This test's job is routing/validity correctness across many random slots,
        // not widening.
        for &i in &order {
            if rng.next().is_multiple_of(5) {
                col.set(ss[i], Value::Null);
                model[i] = None;
            } else {
                let v = (rng.next() as i64) % 1_000_000 - 500_000;
                col.set(ss[i], Value::I64(v));
                model[i] = Some(Value::I64(v));
            }
        }

        for i in 0..N as usize {
            assert_eq!(col.get(ss[i]), model[i], "mismatch at slot index {i}");
        }
    }

    // ---- iter_present vs iter_entries ----

    fn fill(col: &mut Column, rng: &mut Lcg, n_slots: u64, density_pct: usize, kind: u8) {
        let ss = slots(n_slots);
        for s in &ss {
            if rng.next_below(100) < density_pct {
                let v = match kind {
                    0 => Value::I64(rng.next() as i64 % 1000),
                    1 => Value::String(format!("s{}", rng.next_below(7))),
                    _ => Value::Bool(rng.next().is_multiple_of(2)),
                };
                col.set(*s, v);
            } else if rng.next_below(10) == 0 {
                col.set(*s, Value::Null);
            }
        }
    }

    #[test]
    fn iter_present_equals_iter_entries_on_random_sparse_and_dense_columns() {
        let mut rng = Lcg(0x5EED_0000_0000_0042);
        for (n_slots, density) in [(0u64, 50usize), (1, 100), (64, 50), (65, 3), (3_000, 100), (3_000, 30), (140_000, 1), (140_000, 0)] {
            for kind in 0..3u8 {
                let mut col = Column::new();
                fill(&mut col, &mut rng, n_slots, density, kind);
                let old: Vec<_> = col.iter_entries().collect();
                let new: Vec<_> = col.iter_present().collect();
                assert_eq!(old, new, "n={n_slots} density={density} kind={kind}");
            }
        }
        // a hole of several empty chunks between populated ones
        let mut col = Column::new();
        col.set_at_index(5, Value::I64(1));
        col.set_at_index(5 * CHUNK_SIZE as u64 + 63, Value::I64(2));
        col.set_at_index(5 * CHUNK_SIZE as u64 + 64, Value::I64(3));
        assert_eq!(col.iter_entries().collect::<Vec<_>>(), col.iter_present().collect::<Vec<_>>());
        assert_eq!(col.iter_present().count(), 3);
    }

    /// Speed check on a sparse column (one entry per 2^16 slots over 400 chunks, plus a
    /// cleared one); run with `cargo test -p nodus-core --release -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_iter_present_vs_iter_entries_sparse() {
        let mut col = Column::new();
        for c in 0..400u64 {
            col.set_at_index(c * CHUNK_SIZE as u64 + 17, Value::I64(c as i64));
        }
        let reps = 5;
        let t = std::time::Instant::now();
        let mut a = 0;
        for _ in 0..reps {
            a += col.iter_entries().count();
        }
        let old = t.elapsed() / reps;
        let t = std::time::Instant::now();
        let mut b = 0;
        for _ in 0..reps {
            b += col.iter_present().count();
        }
        let new = t.elapsed() / reps;
        assert_eq!(a, b);
        println!("sparse 400 chunks/400 entries: iter_entries {old:?}, iter_present {new:?}, speedup {:.0}x", old.as_secs_f64() / new.as_secs_f64());
    }
}
