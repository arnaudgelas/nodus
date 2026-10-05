//! Generation-tagged ids and the slot allocator that mints/resolves them.
//!
//! Implements D-05 (`docs/design/02-data-model.md` §1): every [`VertexId`]/[`EdgeId`] packs
//! a 24-bit generation and a 40-bit slot into one `u64`:
//!
//! ```text
//! bit 63                    40 39                     0
//! |-------- gen:u24 --------|-------- slot:u40 --------|
//! ```
//!
//! `slot -> gen` is a plain `Vec<u32>` (never a hash map) so that resolving an id is a shift
//! plus a bounds/equality check, not a hash lookup. A stale id — one whose packed generation
//! no longer matches the slot's *current* generation — is rejected by [`SlotAllocator::resolve`],
//! never silently remapped to whatever now lives in that slot. D-12 says `VertexId` and
//! `EdgeId` share one *scheme*, not one Rust type: they are kept distinct here via the
//! [`VertexKind`]/[`EdgeKind`] marker types so a `VertexId` cannot be passed where an `EdgeId`
//! is expected, even though both are `Id<K>` under the hood.
//!
//! The generation is bumped on `free` *and* again when `allocate` reuses the slot, so live
//! slots always carry an even generation and free/retired ones an odd one; `resolve` checks
//! the parity as well as the match. See [`SlotAllocator`]'s docs for why (an id minted by an
//! aborted transaction that reused a freed slot used to resolve).
//!
//! v0 policy (also D-05): a freed slot is reused immediately, on the next `allocate()`. v1's
//! epoch-retirement (a slot is only reused once no live snapshot could still resolve its old
//! generation) is explicitly out of scope here — see the `retire` note on [`SlotAllocator`]
//! for the extension point a future epoch-aware allocator would hook into.

use std::fmt;
use std::marker::PhantomData;

/// Number of bits given to the slot field of a packed id.
const SLOT_BITS: u32 = 40;
/// Number of bits given to the generation field of a packed id.
const GEN_BITS: u32 = 24;

/// Largest representable slot index: `2^40 - 1`.
pub const MAX_SLOT: u64 = (1u64 << SLOT_BITS) - 1;
/// Largest representable generation: `2^24 - 1`.
pub const MAX_GEN: u32 = (1u32 << GEN_BITS) - 1;

/// Marker type distinguishing vertex ids at the type level. Never constructed; it only ever
/// appears as `Id<VertexKind>`'s phantom parameter.
#[derive(Debug)]
pub enum VertexKind {}

/// Marker type distinguishing edge ids at the type level (D-12: binary edges and hyperedges
/// share this one id space). Never constructed; it only ever appears as `Id<EdgeKind>`'s
/// phantom parameter.
#[derive(Debug)]
pub enum EdgeKind {}

/// A packed, generation-tagged id: `gen:u24 << 40 | slot:u40`.
///
/// Generic over a zero-sized marker `K` (`VertexKind`/`EdgeKind`) purely so the type system
/// keeps `VertexId` and `EdgeId` distinct — no method here reads or requires anything about
/// `K` itself, so `Id<K>` derives its trait impls manually (below) rather than via
/// `#[derive(..)]`, which would otherwise (incorrectly) require `K: Copy`/`K: Eq`/etc.
#[repr(transparent)]
pub struct Id<K> {
    packed: u64,
    _kind: PhantomData<fn() -> K>,
}

/// A `VertexId` is `Id<VertexKind>`.
pub type VertexId = Id<VertexKind>;
/// An `EdgeId` is `Id<EdgeKind>` (D-12: one id space for binary edges and hyperedges).
pub type EdgeId = Id<EdgeKind>;

/// Why constructing an [`Id`] from a `(gen, slot)` pair failed.
///
/// Design choice: packing returns a `Result` rather than a `debug_assert!` (which would be
/// compiled out in release builds and silently truncate/corrupt the id) or a newtype that
/// makes out-of-range values unrepresentable (which would need `u24`/`u40` types Rust doesn't
/// have, and would just move the fallible conversion to the caller anyway). A `Result` keeps
/// the fallibility explicit and *checked in release builds too* — this is exactly the kind of
/// path (id construction, on every allocation) where a corrupted id could otherwise silently
/// alias a different slot/generation than intended, which is the one thing D-05 exists to
/// prevent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdError {
    /// The generation did not fit in 24 bits.
    GenOutOfRange(u32),
    /// The slot did not fit in 40 bits.
    SlotOutOfRange(u64),
}

impl fmt::Display for IdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IdError::GenOutOfRange(g) => {
                write!(f, "generation {g} exceeds the 24-bit maximum ({MAX_GEN})")
            }
            IdError::SlotOutOfRange(s) => {
                write!(f, "slot {s} exceeds the 40-bit maximum ({MAX_SLOT})")
            }
        }
    }
}

impl std::error::Error for IdError {}

impl<K> Id<K> {
    /// Packs a `(gen, slot)` pair into an id. Fails if either field overflows its bit width
    /// (see [`IdError`] for why this is a `Result` rather than a debug-only assertion).
    pub fn new(gen: u32, slot: u64) -> Result<Self, IdError> {
        if gen > MAX_GEN {
            return Err(IdError::GenOutOfRange(gen));
        }
        if slot > MAX_SLOT {
            return Err(IdError::SlotOutOfRange(slot));
        }
        Ok(Self::new_unchecked(gen, slot))
    }

    /// Packs a `(gen, slot)` pair without range checks.
    ///
    /// Only for call sites that already know the invariant holds (e.g. [`SlotAllocator`],
    /// which only ever hands out slots/generations it minted itself in-range). Not `pub` for
    /// exactly that reason — this is an internal fast path, not part of the crate's checked
    /// public construction API.
    pub(crate) fn new_unchecked(gen: u32, slot: u64) -> Self {
        debug_assert!(gen <= MAX_GEN, "gen {gen} out of range");
        debug_assert!(slot <= MAX_SLOT, "slot {slot} out of range");
        let packed = ((gen as u64) << SLOT_BITS) | (slot & MAX_SLOT);
        Self {
            packed,
            _kind: PhantomData,
        }
    }

    /// The generation field.
    pub fn gen(self) -> u32 {
        (self.packed >> SLOT_BITS) as u32
    }

    /// The slot field.
    pub fn slot(self) -> u64 {
        self.packed & MAX_SLOT
    }

    /// The raw packed `u64` representation (id space shared per D-12).
    pub fn to_raw(self) -> u64 {
        self.packed
    }

    /// Reconstructs an id from a previously-obtained [`Id::to_raw`] value.
    ///
    /// This does not re-validate against a live [`SlotAllocator`] — a round-tripped raw value
    /// is exactly as stale-or-fresh as it was before round-tripping. Use
    /// [`SlotAllocator::resolve`] to check liveness.
    pub fn from_raw(packed: u64) -> Self {
        Self {
            packed,
            _kind: PhantomData,
        }
    }
}

// Manual trait impls: `derive` would bound these on `K`, but `K` is a phantom marker that
// never appears in a value position, so every one of these should hold regardless of `K`.
impl<K> Clone for Id<K> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<K> Copy for Id<K> {}
impl<K> PartialEq for Id<K> {
    fn eq(&self, other: &Self) -> bool {
        self.packed == other.packed
    }
}
impl<K> Eq for Id<K> {}
impl<K> PartialOrd for Id<K> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl<K> Ord for Id<K> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.packed.cmp(&other.packed)
    }
}
impl<K> std::hash::Hash for Id<K> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.packed.hash(state);
    }
}
impl<K> fmt::Debug for Id<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Id")
            .field("gen", &self.gen())
            .field("slot", &self.slot())
            .finish()
    }
}

/// A raw slot index (no generation attached), as handed out by [`SlotAllocator::allocate`].
///
/// Kept distinct from [`Id`] because a `Slot` alone isn't a stable, externally-meaningful
/// identity — it becomes one only once paired with the slot's generation at the moment of
/// allocation (see [`SlotAllocator::id`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Slot(u64);

impl Slot {
    /// The raw slot index, in `0..=MAX_SLOT`.
    pub fn index(self) -> u64 {
        self.0
    }

    /// Reconstructs a `Slot` from a raw index already known to have come from this
    /// allocator (e.g. a `GrB_Matrix` row/column index read back by a storage layer built
    /// on top of a [`SlotAllocator`], such as `nodus-core`'s `relation` module, T-021+).
    ///
    /// Crate-private and deliberately does not check the index against any particular
    /// allocator's `slot_count()` -- combine the result with [`SlotAllocator::id`] (which
    /// *does* validate, by panicking on an index that allocator never produced) or
    /// [`SlotAllocator::resolve`] before treating it as a live identity.
    pub(crate) fn from_index(idx: u64) -> Self {
        Slot(idx)
    }
}

/// Returned by [`SlotAllocator::resolve`] when an id's generation does not match its slot's
/// current generation — i.e. the id refers to a slot that has since been freed (and possibly
/// reallocated to something else entirely).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaleId {
    /// The slot the id pointed at.
    pub slot: u64,
    /// The generation encoded in the id.
    pub expected_gen: u32,
    /// The slot's actual current generation, if the slot has ever been allocated at all.
    /// `None` means the slot index is out of range for this allocator (never allocated).
    pub found_gen: Option<u32>,
}

impl fmt::Display for StaleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.found_gen {
            Some(found) => write!(
                f,
                "stale id: slot {} has generation {found}, id encoded generation {}",
                self.slot, self.expected_gen
            ),
            None => write!(f, "stale id: slot {} was never allocated", self.slot),
        }
    }
}

impl std::error::Error for StaleId {}

/// `slot -> gen` allocator (D-05): a plain `Vec<u32>`, no hash maps on this path.
///
/// Generic over the same marker `K` as [`Id`] so a `SlotAllocator<VertexKind>` can only ever
/// mint/resolve `VertexId`s, and likewise for edges — this is enforced at compile time, not by
/// convention.
///
/// # Generation parity: live slots are even, free slots are odd
///
/// A slot's generation is bumped **twice per free/reuse cycle** — once by [`Self::free`]
/// (live `g` → free `g+1`) and once by [`Self::allocate`] when it pops that slot off the
/// free list (free `g+1` → live `g+2`). Every id this allocator ever mints therefore carries
/// an *even* generation, and an odd generation means "this slot is currently free or
/// retired". [`Self::resolve`] checks both the match and the parity.
///
/// This is what closes the abort-then-reuse hole §31 recorded: a transaction that allocates
/// a slot the committed snapshot had already freed, mints an id for it, and then **aborts**,
/// leaves the committed allocator at the free generation `g+1` while the orphaned id carries
/// `g+2` — so `resolve` rejects it. With a single bump the two coincided and the id resolved
/// against a slot nothing lives in. The cost is half the generation space per slot (2^23
/// free/reuse cycles rather than 2^24 before a slot is retired), which is not a constraint
/// worth trading a silent-aliasing bug for.
///
/// v0 policy: [`Self::allocate`] reuses a freed slot immediately. v1 is expected to add
/// epoch-aware retirement (a freed slot is only added back to the free list once no live
/// snapshot could still resolve its pre-free generation) — that would slot in as a
/// `retire(&mut self, slot: Slot, epoch: Epoch)` step between `free` and the slot becoming
/// reusable again; deliberately not built here (out of scope for T-020).
pub struct SlotAllocator<K> {
    /// Current generation of every slot ever allocated, indexed by slot.
    gens: Vec<u32>,
    /// Freed slots available for immediate reuse (v0 policy), most-recently-freed last.
    free: Vec<u64>,
    /// Slots freed under [`SlotReusePolicy::EpochRetired`] that are not yet reusable, as
    /// `(slot, retirement epoch)` in retirement order. Their generation is odd (free) exactly
    /// like a free-listed slot's; they simply are not on `free` until
    /// [`Self::release_retired`] moves them there. Always empty under the default policy.
    retired: Vec<(u64, u64)>,
    /// `Some(e)`: [`Self::free`] retires a slot at epoch `e` instead of making it reusable.
    /// Set per commit by `WorkingSnapshot::begin_slot_retirement`; never set on a published
    /// snapshot's allocator.
    retire_at: Option<u64>,
    _kind: PhantomData<fn() -> K>,
}

/// **When a freed slot may be handed out again** (D-05 v1, `docs/design/06-concurrency-v1.md`
/// section 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SlotReusePolicy {
    /// The default and the v0 behaviour: a freed slot is reusable by the very next
    /// `allocate`. Stale ids are still rejected (generation check); a reader's snapshot keeps
    /// its own allocator copy, so nothing a reader sees changes.
    #[default]
    Immediate,
    /// Opt-in: a slot freed by the commit that produces epoch `E` is reusable only once the
    /// oldest live snapshot (the current one or any a reader still holds, tracked through
    /// `Arc` reference counts) has epoch `>= E`. A slot a pinned reader can still see live is
    /// therefore never re-bound under it -- slot-keyed caches and derived views built from
    /// that snapshot stay unambiguous. Costs slot-space growth while a reader is pinned
    /// (bounded by the churn during the pin).
    EpochRetired,
}

/// `SlotAllocator<VertexKind>`.
pub type VertexSlotAllocator = SlotAllocator<VertexKind>;
/// `SlotAllocator<EdgeKind>`.
pub type EdgeSlotAllocator = SlotAllocator<EdgeKind>;

impl<K> Default for SlotAllocator<K> {
    fn default() -> Self {
        Self::new()
    }
}

// Manual `Clone`, for the same reason as `Id<K>`'s manual impls above: `K` is a phantom
// marker that is never actually stored or required to be `Clone` itself, but
// `#[derive(Clone)]` would (incorrectly) add a `K: Clone` bound. Added for D-14's
// `snapshot.rs`, which needs to duplicate an allocator's bookkeeping (`gens`/`free`, both
// plain `Vec`s) as part of building a new, complete snapshot.
impl<K> Clone for SlotAllocator<K> {
    fn clone(&self) -> Self {
        Self {
            gens: self.gens.clone(),
            free: self.free.clone(),
            retired: self.retired.clone(),
            retire_at: self.retire_at,
            _kind: PhantomData,
        }
    }
}

impl<K> SlotAllocator<K> {
    /// An allocator with no slots allocated yet.
    pub fn new() -> Self {
        Self {
            gens: Vec::new(),
            free: Vec::new(),
            retired: Vec::new(),
            retire_at: None,
            _kind: PhantomData,
        }
    }

    /// Rebuilds an allocator directly from a previously-saved `(generation-per-slot,
    /// free-list)` pair, bypassing `new`/`allocate`/`free`.
    ///
    /// Added for D-24 (checkpoint save/load, `nodus-store`'s `checkpoint` module): a
    /// checkpoint's `generations` file records exactly this pair (the design doc's own
    /// `snap/<N>/generations` file), and restoring from it must reproduce the *exact* same
    /// allocator state (same stale/live-id verdicts for every id) as the allocator that was
    /// checkpointed -- not merely an allocator that happens to allocate the same *next* id.
    /// No validation is performed here (e.g. that `free` only contains in-range, not-already-
    /// free indices): the caller (the checkpoint loader) is trusted to have read back exactly
    /// what a previous [`Self::gens`]/[`Self::free_list`] wrote, and a real checksum/format
    /// version guard lives at the file level, not here.
    pub fn from_parts(gens: Vec<u32>, free: Vec<u64>) -> Self {
        Self {
            gens,
            free,
            retired: Vec::new(),
            retire_at: None,
            _kind: PhantomData,
        }
    }

    /// The current generation of every slot ever allocated, indexed by slot -- the exact
    /// state [`Self::from_parts`] needs to reconstruct this allocator later. Added for D-24
    /// (checkpoint save).
    pub fn gens(&self) -> &[u32] {
        &self.gens
    }

    /// The free list (most-recently-freed last) -- the exact state [`Self::from_parts`]
    /// needs to reconstruct this allocator later. Added for D-24 (checkpoint save).
    pub fn free_list(&self) -> &[u64] {
        &self.free
    }

    /// The free list a checkpoint must record: [`Self::free_list`] followed by every slot
    /// pending epoch retirement (in retirement order, so the most recently retired is reused
    /// first, as [`Self::release_retired`] would have ordered it). A checkpoint file has no
    /// readers, so nothing can still resolve a pending slot's old generation after reload;
    /// recording them as free keeps the on-disk format unchanged and avoids stranding them
    /// as dead-forever. Slots retired at `MAX_GEN` are in neither list and stay dead.
    pub fn free_list_for_checkpoint(&self) -> Vec<u64> {
        let mut out = Vec::with_capacity(self.free.len() + self.retired.len());
        out.extend_from_slice(&self.free);
        out.extend(self.retired.iter().map(|&(slot, _)| slot));
        out
    }

    /// Number of slots ever handed out by this allocator (including freed ones — this is the
    /// high-water mark, not the live count).
    pub fn slot_count(&self) -> usize {
        self.gens.len()
    }

    /// Allocates a slot: reuses the most recently freed slot if one is available (v0's
    /// immediate-reuse policy), otherwise grows by one.
    ///
    /// Reuse **bumps the slot's generation a second time** (see the
    /// [live-even/free-odd invariant](Self#generation-parity-live-slots-are-even-free-slots-are-odd)
    /// on the type docs). Without that second bump, an id minted by a transaction that
    /// reused a freed slot and then **aborted** still matched the committed allocator's
    /// generation for that slot and [`Self::resolve`] accepted it (§31 found this; the
    /// facade worked around it by also scanning the free list). With it, the aborted
    /// transaction's id carries `g + 2` while the committed allocator is still at `g + 1`,
    /// so `resolve` rejects it as stale with no free-list scan at all.
    pub fn allocate(&mut self) -> Slot {
        if let Some(idx) = self.free.pop() {
            // `free` only requeues a slot when a second bump still fits (see `free`).
            let gen = &mut self.gens[idx as usize];
            debug_assert!(*gen % 2 == 1, "a slot on the free list must hold a free (odd) generation");
            *gen += 1;
            return Slot(idx);
        }
        let idx = self.gens.len() as u64;
        assert!(
            idx <= MAX_SLOT,
            "slot allocator exhausted the 40-bit slot space"
        );
        self.gens.push(0);
        Slot(idx)
    }

    /// Allocates a slot and immediately packs it (with its current generation) into an `Id<K>`
    /// — the usual way callers actually want to allocate, since a bare [`Slot`] on its own
    /// isn't yet a stable id (see [`Slot`]'s doc comment).
    pub fn allocate_id(&mut self) -> Id<K> {
        let slot = self.allocate();
        self.id(slot)
    }

    /// Frees a slot, bumping its generation so any outstanding id referencing the old
    /// generation is rejected by future [`Self::resolve`] calls, then returns it to the free
    /// list for immediate reuse (v0 policy).
    ///
    /// The bump here moves the slot to a **free (odd) generation** that no id ever carries;
    /// [`Self::allocate`] bumps again on reuse. That is what makes an id minted by an
    /// aborted transaction resolvable-as-stale — see [`Self::allocate`].
    ///
    /// Generation-wrap policy at `gen == MAX_GEN` (2^24 - 1): rather than wrapping back to 0 —
    /// which would let a sufficiently old, still-outstanding id collide with a freshly
    /// reallocated one at the same generation, exactly the ABA bug D-05 exists to prevent —
    /// this allocator **retires** the slot instead: its generation is left at `MAX_GEN` and it
    /// is *not* returned to the free list, so it can never be reallocated again. This leaks
    /// the slot (40 bits of slot space is enormous relative to 24 bits of generations per
    /// slot, so leaking one slot every ~16M free cycles on that one slot is a deliberately
    /// acceptable v0 trade-off) rather than risk silently aliasing two different generations
    /// of "the same" id. v1's epoch retirement scheme would need to make its own call here;
    /// not addressed by this task.
    pub fn free(&mut self, slot: Slot) {
        let gen = self
            .gens
            .get_mut(slot.0 as usize)
            .expect("free() called on a slot index this allocator never allocated");
        if *gen < MAX_GEN {
            *gen += 1;
            // Requeue only if `allocate`'s second bump would still fit. `MAX_GEN` is odd,
            // so `*gen == MAX_GEN` here means the slot has just landed on its last free
            // generation: mark it dead (nothing can resolve it) but never reuse it.
            if *gen < MAX_GEN {
                match self.retire_at {
                    Some(epoch) => self.retired.push((slot.0, epoch)),
                    None => self.free.push(slot.0),
                }
            }
        }
        // else: retired, per the doc comment above — do not touch `gen`, do not requeue.
    }

    /// Slots freed under [`SlotReusePolicy::EpochRetired`] and not yet reusable, as
    /// `(slot, retirement epoch)`. Not part of [`Self::free_list`]: a checkpoint written while
    /// slots are pending records them as dead-forever (they are never reused after a reload).
    pub fn retired_slots(&self) -> &[(u64, u64)] {
        &self.retired
    }

    /// Make every pending slot whose retirement epoch is `<= oldest_live_epoch` reusable (in
    /// retirement order, so the most recently retired is reused first, as with the immediate
    /// policy). Returns how many were released. `oldest_live_epoch` must be the minimum epoch
    /// over every snapshot a reader could still hold, including the current one.
    pub fn release_retired(&mut self, oldest_live_epoch: u64) -> usize {
        if self.retired.is_empty() {
            return 0;
        }
        let before = self.retired.len();
        let free = &mut self.free;
        self.retired.retain(|&(slot, epoch)| {
            if epoch <= oldest_live_epoch {
                free.push(slot);
                false
            } else {
                true
            }
        });
        before - self.retired.len()
    }

    /// While `Some(e)`, [`Self::free`] retires slots at epoch `e` instead of making them
    /// immediately reusable. `None` restores the immediate policy for subsequent frees.
    pub fn set_retire_epoch(&mut self, epoch: Option<u64>) {
        self.retire_at = epoch;
    }

    /// Whether slot `idx` is currently **live** — allocated, not freed, not retired.
    ///
    /// O(1): it reads the slot's generation parity (live slots are even, free ones odd; see
    /// the type docs). Added for §32 so callers that want "is this slot occupied?" no longer
    /// scan the free list.
    pub fn is_live_slot(&self, idx: u64) -> bool {
        matches!(self.gens.get(idx as usize), Some(g) if g % 2 == 0)
    }

    /// Packs `slot` together with its *current* generation into an `Id<K>`.
    ///
    /// Panics if `slot` was never allocated by this allocator — same contract as `free`, since
    /// both require an index this allocator actually produced.
    pub fn id(&self, slot: Slot) -> Id<K> {
        let gen = self.gens[slot.0 as usize];
        Id::new_unchecked(gen, slot.0)
    }

    /// Packs a raw slot index together with its *current* generation into an `Id<K>` --
    /// equivalent to `self.id(Slot::from_index(idx))`, exposed publicly (unlike
    /// `Slot::from_index`, which is crate-private) because a downstream crate that reads raw
    /// row/column indices back from a `GrB_Matrix`/`GrB_Vector` extract or a [`crate::columns`]
    /// scan (e.g. `nodus-algo`'s query builder, D-27/T-090) has no other way to turn such an
    /// index back into a stable `Id`. Same panic contract as [`Self::id`]: the index must have
    /// actually been produced by this allocator.
    pub fn id_from_index(&self, idx: u64) -> Id<K> {
        self.id(Slot::from_index(idx))
    }

    /// Resolves an id to its slot, rejecting it as [`StaleId`] if the id's encoded generation
    /// does not match the slot's current generation (or the slot index is out of range, i.e.
    /// was never allocated at all), **or if the slot is currently free/retired** (an odd
    /// generation — see the parity invariant on the type docs). This is the core correctness
    /// guarantee D-05 exists for: a stale id is never silently resolved to whatever now
    /// occupies that slot, and a *freed* slot resolves for nobody.
    pub fn resolve(&self, id: Id<K>) -> Result<Slot, StaleId> {
        let slot_idx = id.slot();
        let found_gen = self.gens.get(slot_idx as usize).copied();
        match found_gen {
            Some(g) if g == id.gen() && g % 2 == 0 => Ok(Slot(slot_idx)),
            _ => Err(StaleId {
                slot: slot_idx,
                expected_gen: id.gen(),
                found_gen,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- Id pack/unpack ----

    #[test]
    fn pack_unpack_round_trip() {
        let id = VertexId::new(42, 12345).unwrap();
        assert_eq!(id.gen(), 42);
        assert_eq!(id.slot(), 12345);
    }

    #[test]
    fn boundary_values_round_trip() {
        for &(gen, slot) in &[
            (0u32, 0u64),
            (0, MAX_SLOT),
            (MAX_GEN, 0),
            (MAX_GEN, MAX_SLOT),
            (1, 1),
        ] {
            let id = VertexId::new(gen, slot).unwrap();
            assert_eq!(id.gen(), gen, "gen mismatch for ({gen}, {slot})");
            assert_eq!(id.slot(), slot, "slot mismatch for ({gen}, {slot})");
        }
    }

    #[test]
    fn gen_out_of_range_is_rejected() {
        let err = VertexId::new(MAX_GEN + 1, 0).unwrap_err();
        assert_eq!(err, IdError::GenOutOfRange(MAX_GEN + 1));
    }

    #[test]
    fn slot_out_of_range_is_rejected() {
        let err = VertexId::new(0, MAX_SLOT + 1).unwrap_err();
        assert_eq!(err, IdError::SlotOutOfRange(MAX_SLOT + 1));
    }

    #[test]
    fn raw_round_trip() {
        let id = EdgeId::new(7, 99).unwrap();
        let raw = id.to_raw();
        let back = EdgeId::from_raw(raw);
        assert_eq!(id, back);
    }

    #[test]
    fn vertex_and_edge_id_are_distinct_types() {
        // This is a compile-time property, not a runtime assertion: the point is that the
        // following would NOT compile if uncommented, because VertexId != EdgeId:
        //
        // fn takes_edge(_: EdgeId) {}
        // takes_edge(VertexId::new(0, 0).unwrap());
        //
        // We still assert something at runtime so this test isn't a no-op: same bit pattern,
        // different (phantom) type.
        let v = VertexId::new(3, 4).unwrap();
        let e = EdgeId::new(3, 4).unwrap();
        assert_eq!(v.to_raw(), e.to_raw());
    }

    // ---- SlotAllocator basics ----

    #[test]
    fn allocate_then_resolve() {
        let mut alloc: VertexSlotAllocator = SlotAllocator::new();
        let id = alloc.allocate_id();
        assert_eq!(id.gen(), 0);
        let slot = alloc.resolve(id).unwrap();
        assert_eq!(slot.index(), id.slot());
    }

    #[test]
    fn free_then_reallocate_same_slot_bumps_generation() {
        let mut alloc: VertexSlotAllocator = SlotAllocator::new();
        let slot0 = alloc.allocate();
        let old_id = alloc.id(slot0);
        assert_eq!(old_id.gen(), 0);

        alloc.free(slot0);

        // The old id must now be rejected...
        let err = alloc.resolve(old_id).unwrap_err();
        assert_eq!(err.slot, slot0.index());
        assert_eq!(err.expected_gen, 0);
        assert_eq!(err.found_gen, Some(1));

        // ...while reallocating (v0: immediate reuse) gives back the same slot index with a
        // bumped generation, and *that* new id resolves correctly.
        let slot1 = alloc.allocate();
        assert_eq!(slot1.index(), slot0.index(), "v0 policy: immediate reuse");
        let new_id = alloc.id(slot1);
        // Two bumps per cycle (§32): `free` moved 0 -> 1 (free/odd), `allocate` 1 -> 2.
        assert_eq!(new_id.gen(), 2);
        assert_ne!(new_id, old_id);
        assert_eq!(alloc.resolve(new_id).unwrap().index(), slot1.index());

        // And the pre-free id is still rejected after reallocation, not aliased onto it.
        assert!(alloc.resolve(old_id).is_err());
    }

    #[test]
    fn a_freed_slot_resolves_for_nobody() {
        let mut alloc: VertexSlotAllocator = SlotAllocator::new();
        let slot = alloc.allocate();
        assert!(alloc.is_live_slot(slot.index()));
        alloc.free(slot);
        assert!(!alloc.is_live_slot(slot.index()));
        // Not just the pre-free id: the id the *free generation* would pack is rejected too,
        // so there is no bit pattern that resolves to an unoccupied slot.
        let free_gen_id = VertexId::new(1, slot.index()).unwrap();
        assert!(alloc.resolve(free_gen_id).is_err());
    }

    #[test]
    fn an_id_minted_by_an_aborted_reuse_does_not_resolve_against_the_pre_abort_allocator() {
        // §31's bug, at the allocator level: the committed state has a freed slot; a
        // transaction reuses it, mints an id, then aborts (its allocator clone is dropped).
        let mut committed: VertexSlotAllocator = SlotAllocator::new();
        let slot = committed.allocate();
        committed.free(slot);

        let mut aborted = committed.clone();
        let reused = aborted.allocate();
        assert_eq!(reused.index(), slot.index(), "v0 policy: immediate reuse");
        let orphan = aborted.id(reused);
        assert!(aborted.resolve(orphan).is_ok(), "live inside the transaction");

        // ...and dead everywhere else. Before §32 this resolved, because both allocators
        // read generation `1` for the slot.
        let err = committed.resolve(orphan).unwrap_err();
        assert_eq!(err.slot, slot.index());
        assert_eq!(err.expected_gen, 2);
        assert_eq!(err.found_gen, Some(1));
    }

    #[test]
    fn the_same_holds_for_edge_ids() {
        let mut committed: EdgeSlotAllocator = SlotAllocator::new();
        let slot = committed.allocate();
        committed.free(slot);
        let mut aborted = committed.clone();
        let orphan = aborted.allocate_id();
        assert!(committed.resolve(orphan).is_err());
    }

    #[test]
    fn resolve_unknown_slot_is_stale_not_a_panic() {
        let alloc: VertexSlotAllocator = SlotAllocator::new();
        let ghost = VertexId::new(0, 0).unwrap();
        let err = alloc.resolve(ghost).unwrap_err();
        assert_eq!(err.found_gen, None);
    }

    #[test]
    fn free_list_reuses_most_recently_freed_slot() {
        let mut alloc: VertexSlotAllocator = SlotAllocator::new();
        let a = alloc.allocate();
        let b = alloc.allocate();
        alloc.free(a);
        alloc.free(b);
        // most-recently-freed (b) comes back first
        let reused = alloc.allocate();
        assert_eq!(reused.index(), b.index());
    }

    // ---- generation-wrap / retirement at MAX_GEN ----

    #[test]
    fn generation_retires_slot_at_max_gen_instead_of_wrapping() {
        let mut alloc: VertexSlotAllocator = SlotAllocator::new();
        let slot = alloc.allocate();
        // Drive this one slot's generation to MAX_GEN directly (looping MAX_GEN times through
        // the public API would be correct but needlessly slow for a unit test — this reaches
        // into the same-module private field, which is fine since this test lives in a child
        // module of `id`).
        alloc.gens[slot.index() as usize] = MAX_GEN;

        let last_id = alloc.id(slot);
        assert_eq!(last_id.gen(), MAX_GEN);

        alloc.free(slot);

        // Retired: generation did not wrap to 0, and the slot was not returned to the free
        // list, so a fresh allocate() does NOT hand this slot back out.
        assert_eq!(alloc.gens[slot.index() as usize], MAX_GEN);
        assert!(!alloc.free.contains(&slot.index()));

        // MAX_GEN is odd, so under §32's parity rule a retired slot is also a *dead* slot:
        // `last_id` no longer resolves either. And no new id can ever be minted for the slot,
        // since it never comes back from allocate().
        assert!(alloc.resolve(last_id).is_err());
        let other = alloc.allocate();
        assert_ne!(other.index(), slot.index());
    }

    #[test]
    fn generation_one_below_max_is_retired_on_free_not_reused() {
        // Two bumps per cycle (§32) means the last *live* generation is MAX_GEN - 1: freeing
        // from there lands on MAX_GEN, which leaves no room for allocate's second bump, so
        // `free` must retire the slot rather than requeue it.
        let mut alloc: VertexSlotAllocator = SlotAllocator::new();
        let slot = alloc.allocate();
        alloc.gens[slot.index() as usize] = MAX_GEN - 1;
        let last_id = alloc.id(slot);
        assert!(alloc.resolve(last_id).is_ok());
        alloc.free(slot);
        assert_eq!(alloc.gens[slot.index() as usize], MAX_GEN);
        assert!(!alloc.free.contains(&slot.index()), "retired, not requeued");
        assert!(alloc.resolve(last_id).is_err());
        assert_ne!(alloc.allocate().index(), slot.index());
    }

    // ---- property-style adversarial test: many allocate/free cycles, fixed seed ----

    /// A tiny deterministic LCG (Numerical Recipes constants) so this test needs no external
    /// randomness crate and is fully reproducible.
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
    fn property_random_allocate_free_sequence_preserves_resolve_invariant() {
        let mut alloc: VertexSlotAllocator = SlotAllocator::new();
        let mut rng = Lcg(0xDEADBEEFCAFEu64);

        // Ground-truth model: currently-live ids, and every id ever handed out (including
        // freed ones) so we can positively confirm stale ids get rejected, not just that live
        // ones resolve.
        let mut live: Vec<VertexId> = Vec::new();
        let mut ever: Vec<VertexId> = Vec::new();

        for _ in 0..20_000 {
            let do_allocate = live.is_empty() || rng.next_below(3) != 0;
            if do_allocate {
                let id = alloc.allocate_id();
                live.push(id);
                ever.push(id);
            } else {
                let i = rng.next_below(live.len());
                let id = live.swap_remove(i);
                let slot = alloc.resolve(id).expect("live id must resolve");
                alloc.free(slot);
            }

            // Invariant: every currently-live id resolves, and resolves to a slot whose
            // current generation matches the id's own generation exactly.
            for &id in &live {
                let slot = alloc
                    .resolve(id)
                    .expect("every live id must still resolve");
                assert_eq!(alloc.id(slot).gen(), id.gen());
            }
        }

        // And: every id ever handed out that is *not* currently live must be rejected as
        // stale (never silently resolved to whatever now occupies its old slot).
        let live_set: std::collections::HashSet<u64> =
            live.iter().map(|id| id.to_raw()).collect();
        for id in ever {
            if !live_set.contains(&id.to_raw()) {
                assert!(
                    alloc.resolve(id).is_err(),
                    "freed id {id:?} must not resolve"
                );
            }
        }
    }
}
