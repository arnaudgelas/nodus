//! **Slot-indexed frontiers (T-085 §7's headline finding).**
//!
//! `nodus_core::traversal`'s `k_hop`/`reach` carry the frontier, the visited set and the
//! result as `HashSet<VertexId>`. T-085 §7 measured what that costs: a 3-hop BFS at 10⁶
//! edges spends **90 %** of its time outside the topology read at one level and **74 %** at
//! five, and the gather half is not property materialisation — it is hashing ids the engine
//! minted itself, ~10× the cost of the same expansion over raw slots with a `Vec<bool>` mask.
//!
//! This module is that expansion, as a real operator rather than a benchmark's inline loop:
//!
//! - the frontier is a **compact `Vec<u64>` of slot indices** (dense, cache-friendly, no
//!   hashing) plus a **slot-indexed bitset** for visited/dedup membership;
//! - topology comes from [`crate::topology::CsrView`], so a hop over the single-level
//!   `EveryCommit` steady state copies nothing and allocates nothing per row;
//! - `VertexId`s exist **only at the API boundary** — one `id_from_index` per *result*
//!   vertex, not one per frontier insertion, per visited probe and per set difference.
//!
//! ## Semantics: identical to `nodus_core::traversal`, deliberately
//!
//! Everything below is a re-expression of `traversal::k_hop`/`traversal::reach`, not a new
//! operator. In particular:
//!
//! - **`k_hop`**: masked BFS. `visited` starts as the seed set; each iteration expands the
//!   whole frontier, drops already-visited vertices, and stops early when the frontier
//!   empties. The result is everything reached at hops `1..=k`, seeds excluded.
//! - **`reach` bounded**: D-29'' **WALK** semantics. Frontiers are *not* masked against
//!   earlier iterations (a cycle legitimately re-enters), endpoints accumulate for every
//!   `ℓ >= min`, and the result is deduplicated per endpoint. Per-step dedup uses a `Visited`
//!   set (sparse table, dense bitmap when large) rather than a `HashSet`.
//! - **`reach` unbounded**: the visited-mask closure, including `traversal::reach`'s
//!   documented `min > 0` under-count edge case — reproduced, not silently fixed, because
//!   these two paths are each other's oracle.
//! - **`min == 0`** contributes the sources themselves to the result.
//!
//! ## Two behavioural differences, stated rather than hidden
//!
//! 1. **Stale vertices in mid-traversal.** `traversal`'s path turns every expanded slot into
//!    a `VertexId` at the *current* generation and re-resolves it on the next hop, so a
//!    frontier vertex whose slot has since been freed makes the whole traversal fail with a
//!    stale-id error. This path reproduces that (a frontier slot is liveness-checked before
//!    it is expanded, exactly where the old path would have re-resolved it) but reports it as
//!    [`crate::QueryError::StaleId`] rather than
//!    `QueryError::Traversal(TraversalError::Relation(RelationError::StaleId(..)))`. Both are
//!    errors carrying the same `StaleId`; only the wrapper differs.
//! 2. **Stale vertices in the *result*.** A vertex reached on the final hop is never
//!    re-expanded, so both paths return it as a `VertexId` at the slot's current (possibly
//!    odd/freed) generation. That is pre-existing behaviour, preserved.
//!
//! `tests/frontier_oracle.rs` is the differential check: ≥ 25 seeds × several shapes
//! (including empty frontiers, self-loops, deleted vertices, multi-level tombstones under
//! `SizeTiered { fanout: 3, min_levels: 3 }`, and hyper-relations) comparing this module
//! against `nodus_core::traversal` call for call.

use nodus_core::id::{Slot, VertexId, VertexSlotAllocator};
use nodus_core::relation::{PublishedIdentifiedRelation, PublishedStructuralRelation};
use nodus_core::snapshot::Snapshot;
use nodus_core::traversal::{Direction, MaxHops};

use crate::error::{QueryError, Result};
use crate::topology::CsrView;

/// A slot-indexed bit set over `[0, cap)`. One `u64` word per 64 slots — 10⁶ vertices is
/// 125 kB, which a `HashSet<VertexId>` of a few thousand entries already exceeds while also
/// hashing every probe.
#[derive(Debug, Clone)]
pub struct SlotMask {
    words: Vec<u64>,
}

impl SlotMask {
    /// An all-zero mask covering `[0, cap)`.
    pub fn new(cap: u64) -> Self {
        SlotMask { words: vec![0u64; (cap as usize).div_ceil(64)] }
    }

    /// Whether slot `i` is set (`false` for anything past the mask's capacity).
    #[inline]
    pub fn get(&self, i: u64) -> bool {
        let w = (i >> 6) as usize;
        match self.words.get(w) {
            Some(word) => (word >> (i & 63)) & 1 != 0,
            None => false,
        }
    }

    /// Sets slot `i`, returning `true` if it was not already set. Grows the mask if `i` is
    /// past the end (a relation's capacity can exceed the mask it was sized from).
    #[inline]
    pub fn insert(&mut self, i: u64) -> bool {
        let w = (i >> 6) as usize;
        if w >= self.words.len() {
            self.words.resize(w + 1, 0);
        }
        let bit = 1u64 << (i & 63);
        let word = &mut self.words[w];
        let was = *word & bit != 0;
        *word |= bit;
        !was
    }

    /// Clears every bit without releasing the allocation.
    pub fn clear(&mut self) {
        self.words.iter_mut().for_each(|w| *w = 0);
    }

    /// Number of slots set.
    pub fn len(&self) -> usize {
        self.words.iter().map(|w| w.count_ones() as usize).sum()
    }

    /// Whether no slot is set.
    pub fn is_empty(&self) -> bool {
        self.words.iter().all(|&w| w == 0)
    }

    /// The set slots, ascending.
    pub fn slots(&self) -> Vec<u64> {
        let mut out = Vec::new();
        for (wi, &w) in self.words.iter().enumerate() {
            let mut w = w;
            while w != 0 {
                let b = w.trailing_zeros() as u64;
                out.push((wi as u64) * 64 + b);
                w &= w - 1;
            }
        }
        out
    }
}

/// One relation a frontier can expand over, resolved against a snapshot and a direction.
///
/// Two arms, because the two D-06 relation kinds genuinely differ in where their adjacency
/// lives: a `Structural` relation's is the level list itself (a CSR view, the fast path), an
/// `Identified` relation's is its **side tables** (`neighbours_out`/`neighbours_in` are
/// table reads, not matrix reads — see `relation.rs`), which this crate cannot see into. The
/// `Identified` arm therefore keeps `nodus-core`'s own call and only converts ids to slots;
/// it gains the frontier/visited-set improvement but not the row-read one.
pub enum Expander<'a> {
    /// A `Structural` relation, read through its CSR view.
    Csr {
        /// Forward or reverse view of the level list.
        view: CsrView<'a>,
        /// The relation's capacity (rows at or beyond it read empty, as `neighbours` does).
        cap: u64,
    },
    /// An `Identified` relation: `nodus-core`'s side-table neighbour read.
    Tables {
        /// The relation.
        rel: &'a PublishedIdentifiedRelation,
        /// Which direction to read.
        dir: Direction,
    },
}

impl<'a> Expander<'a> {
    /// A CSR expander over `rel` in `dir`. `guard` must be the snapshot's database-wide
    /// guard and must **not** be held by the caller (reverse views may build a D-08
    /// transpose, which takes it exclusively — see `Level::transposed`).
    pub fn structural(
        rel: &'a PublishedStructuralRelation,
        dir: Direction,
        guard: &std::sync::RwLock<()>,
    ) -> Result<Self> {
        let cap = rel.capacity();
        let view = match dir {
            Direction::Forward => CsrView::rows(rel.levels(), cap),
            Direction::Reverse => CsrView::columns(rel.levels(), cap, guard)?,
        };
        Ok(Expander::Csr { view, cap })
    }

    /// An expander for a named relation in `snapshot` (structural or identified).
    pub fn lookup(snapshot: &'a Snapshot, name: &str, dir: Direction) -> Result<Self> {
        if let Some(r) = snapshot.structural(name) {
            return Expander::structural(r, dir, snapshot.guard());
        }
        if let Some(r) = snapshot.identified(name) {
            return Ok(Expander::Tables { rel: r, dir });
        }
        Err(QueryError::UnknownRelation(name.to_string()))
    }

    /// Append the neighbours of slot `s` (as slot indices) to `out`.
    #[inline]
    fn expand_slot(&self, verts: &VertexSlotAllocator, s: u64, out: &mut Vec<u64>) -> Result<()> {
        match self {
            Expander::Csr { view, cap } => {
                if s >= *cap {
                    return Ok(());
                }
                view.row_into(s, out);
                Ok(())
            }
            Expander::Tables { rel, dir } => {
                let id = verts.id_from_index(s);
                let ns = match dir {
                    Direction::Forward => rel.neighbours_out(verts, id)?,
                    Direction::Reverse => rel.neighbours_in(verts, id)?,
                };
                out.extend(ns.into_iter().map(|v| v.slot()));
                Ok(())
            }
        }
    }

    /// The CSR view, when this expander has one (`None` for the `Identified` arm) — so
    /// `ExpandRows` and the small-frontier fast path can reach it.
    pub fn view(&self) -> Option<&CsrView<'a>> {
        match self {
            Expander::Csr { view, .. } => Some(view),
            Expander::Tables { .. } => None,
        }
    }
}

/// A slot set whose cost is proportional to what was inserted, not to the slot space.
///
/// **Why it exists (see `docs/lane-notes/one-hop-regression.md`).** The first slot-indexed
/// frontier zeroed a `cap/64`-word bitmap (twice) at the start of every call. That is free at
/// 10^5 vertices and is the whole cost at 5x10^6: a 1-hop probe returns ~6 vertices in
/// ~0.65 us on the `HashSet` path, while a 5 MB memset takes ~6 us. So membership starts as a
/// small open-addressing table of the slots actually seen and is promoted to a dense bitmap
/// only once the table would out-weigh one (`len > cap / PROMOTE_DIV`). A dense bitmap is then
/// cleared wholesale, which is amortised against the >= `cap/PROMOTE_DIV` inserts that
/// forced the promotion. No call ever pays O(cap) for a small frontier.
#[derive(Debug, Default)]
struct Visited {
    /// Open-addressing table (linear probing); `EMPTY` marks a free cell. Len is a power of two.
    table: Vec<u64>,
    /// Cells filled this round, so `clear` is O(len), not O(table).
    used: Vec<u32>,
    /// Dense bitmap; only non-empty once promoted.
    words: Vec<u64>,
    dense: bool,
    /// Slot-space size this round (promotion threshold input).
    cap: u64,
}

const EMPTY: u64 = u64::MAX;
/// Promote the table to a bitmap once it holds more than `cap / PROMOTE_DIV` slots. Not the
/// byte break-even (128): measured on 3-hop over LiveJournal (28.8k results, cap 4.85M) the
/// per-call time was 829 us at 128, 582 us at 512, 480 us at 2048 -- hashing loses to a
/// bitmap long before the bitmap's footprint does. The bitmap's wholesale clear is amortised
/// against >= `cap / PROMOTE_DIV` inserts. 1-hop (a handful of slots) is unaffected.
const PROMOTE_DIV: u64 = 2048;
/// Below this many slots the table is never worth promoting regardless of `cap`.
const MIN_PROMOTE: usize = 64;

impl Visited {
    /// Forget everything and size for a slot space of `cap`.
    fn begin(&mut self, cap: u64) {
        self.clear();
        self.cap = cap;
    }

    /// Heap bytes held (capacities).
    fn bytes(&self) -> usize {
        8 * (self.table.capacity() + self.words.capacity()) + 4 * self.used.capacity()
    }

    fn clear(&mut self) {
        if self.dense {
            self.words.iter_mut().for_each(|w| *w = 0);
            self.dense = false;
        }
        for &i in &self.used {
            self.table[i as usize] = EMPTY;
        }
        self.used.clear();
    }

    #[inline]
    fn hash(&self, i: u64) -> usize {
        (i.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as usize & (self.table.len() - 1)
    }

    #[cfg(test)]
    #[inline]
    fn contains(&self, i: u64) -> bool {
        if self.dense {
            let w = (i >> 6) as usize;
            return w < self.words.len() && (self.words[w] >> (i & 63)) & 1 != 0;
        }
        if self.table.is_empty() {
            return false;
        }
        let mut h = self.hash(i);
        loop {
            let k = self.table[h];
            if k == i {
                return true;
            }
            if k == EMPTY {
                return false;
            }
            h = (h + 1) & (self.table.len() - 1);
        }
    }

    /// Insert `i`; `true` if it was not already present.
    #[inline]
    fn insert(&mut self, i: u64) -> bool {
        if self.dense {
            return bit_insert(&mut self.words, i);
        }
        if self.table.is_empty() {
            self.table = vec![EMPTY; 64];
        }
        if (self.used.len() + 1) * 2 > self.table.len() {
            if self.used.len() >= MIN_PROMOTE && self.used.len() as u64 > self.cap / PROMOTE_DIV {
                self.promote();
                return bit_insert(&mut self.words, i);
            }
            self.grow();
        }
        let mask = self.table.len() - 1;
        let mut h = self.hash(i);
        loop {
            let k = self.table[h];
            if k == i {
                return false;
            }
            if k == EMPTY {
                self.table[h] = i;
                self.used.push(h as u32);
                return true;
            }
            h = (h + 1) & mask;
        }
    }

    fn grow(&mut self) {
        let keys: Vec<u64> = self.used.iter().map(|&h| self.table[h as usize]).collect();
        for &h in &self.used {
            self.table[h as usize] = EMPTY;
        }
        self.used.clear();
        let want = self.table.len() * 2;
        if self.table.len() < want {
            self.table.resize(want, EMPTY);
        }
        for k in keys {
            let mask = self.table.len() - 1;
            let mut h = self.hash(k);
            while self.table[h] != EMPTY {
                h = (h + 1) & mask;
            }
            self.table[h] = k;
            self.used.push(h as u32);
        }
    }

    fn promote(&mut self) {
        let need = (self.cap as usize).div_ceil(64);
        if self.words.len() < need {
            self.words.resize(need, 0);
        }
        for &h in &self.used {
            let k = self.table[h as usize];
            self.table[h as usize] = EMPTY;
            bit_insert(&mut self.words, k);
        }
        self.used.clear();
        self.dense = true;
    }
}

/// Reusable scratch buffers for a traversal: the visited/dedup sets, the two frontier
/// buffers, and the per-row append buffer. Hoisted out of the traversal functions so a
/// caller running many traversals (an analytics kernel, a benchmark, a batch of probes)
/// allocates once, not once per call. Cost per call is proportional to the work done, never
/// to the relation's capacity (see [`Visited`]).
#[derive(Debug, Default)]
pub struct Scratch {
    mask: Visited,
    /// Per-step dedup for walk-semantics `reach` (was an epoch-stamp array of `cap` u32s).
    step: Visited,
    frontier: Vec<u64>,
    next: Vec<u64>,
    row: Vec<u64>,
    result: Vec<u64>,
    result_mask: Visited,
}

impl Scratch {
    /// Empty scratch; buffers grow to fit on first use.
    pub fn new() -> Self {
        Scratch::default()
    }

    /// Heap bytes this scratch currently retains (capacities, not lengths).
    pub fn retained_bytes(&self) -> usize {
        self.mask.bytes()
            + self.step.bytes()
            + self.result_mask.bytes()
            + 8 * (self.frontier.capacity() + self.next.capacity() + self.row.capacity() + self.result.capacity())
    }

    fn reset_mask(&mut self, cap: u64) {
        self.mask.begin(cap);
        self.result_mask.begin(cap);
        self.step.begin(cap);
    }
}

/// The most heap a thread keeps in its pooled [`Scratch`] between calls. A scratch that grew
/// past this (a dense bitmap over > ~33M slots, or a huge frontier buffer) is dropped after
/// the call, which is exactly the pre-pool behaviour (a fresh `Scratch` per call), so the
/// pool can never pin more than this per thread.
pub const POOLED_SCRATCH_MAX_BYTES: usize = 4 << 20;

thread_local! {
    /// At most one idle scratch per thread. It is *taken* for the duration of a call, so a
    /// re-entrant call on the same thread simply builds a fresh one: no aliasing, no
    /// `RefCell` borrow that could panic. Nothing in it refers to a snapshot or relation
    /// (only slot numbers and capacities, reset by `begin` at the start of each call).
    static POOL: std::cell::Cell<Option<Box<Scratch>>> = const { std::cell::Cell::new(None) };
}

/// Run `f` with a pooled per-thread [`Scratch`]. Retained size is capped at
/// [`POOLED_SCRATCH_MAX_BYTES`]; an oversized scratch is dropped, an errored/panicking call
/// simply never returns its scratch (the next call builds a new one).
pub fn with_scratch<R>(f: impl FnOnce(&mut Scratch) -> R) -> R {
    let mut sc = POOL.try_with(std::cell::Cell::take).ok().flatten().unwrap_or_default();
    let r = f(&mut sc);
    if sc.retained_bytes() <= POOLED_SCRATCH_MAX_BYTES {
        let _ = POOL.try_with(|p| p.set(Some(sc)));
    }
    r
}

#[inline]
fn bit_insert(words: &mut Vec<u64>, i: u64) -> bool {
    let w = (i >> 6) as usize;
    if w >= words.len() {
        words.resize(w + 1, 0);
    }
    let bit = 1u64 << (i & 63);
    let was = words[w] & bit != 0;
    words[w] |= bit;
    !was
}

/// The capacity the masks must cover: the widest relation plus the allocator's high-water
/// mark, so neither a matrix row index nor a slot index can fall outside.
fn mask_cap(exps: &[Expander<'_>], verts: &VertexSlotAllocator) -> u64 {
    let mut cap = verts.gens().len() as u64;
    for e in exps {
        if let Expander::Csr { cap: c, .. } = e {
            cap = cap.max(*c);
        }
    }
    cap.max(1)
}

/// Liveness check at exactly the point `nodus_core::traversal` would have re-resolved this
/// slot's id: expanding a frontier vertex whose slot has been freed is a stale-id error.
#[inline]
fn check_live(verts: &VertexSlotAllocator, s: u64) -> Result<()> {
    if verts.is_live_slot(s) {
        return Ok(());
    }
    let found = verts.gens().get(s as usize).copied();
    Err(QueryError::StaleId(nodus_core::id::StaleId {
        slot: s,
        expected_gen: found.unwrap_or(0),
        found_gen: found,
    }))
}

/// **Slot-space `k_hop`**: the vertices reachable from `start` within `1..=k` hops over
/// `exps`' structural union, as slot indices. Seeds are excluded, exactly as
/// `nodus_core::traversal::k_hop`.
pub fn k_hop_slots(
    exps: &[Expander<'_>],
    verts: &VertexSlotAllocator,
    start: &[u64],
    k: usize,
    scratch: &mut Scratch,
) -> Result<Vec<u64>> {
    let cap = mask_cap(exps, verts);
    scratch.reset_mask(cap);
    scratch.frontier.clear();
    scratch.result.clear();
    for &s in start {
        if scratch.mask.insert(s) {
            scratch.frontier.push(s);
        }
    }
    for _ in 0..k {
        scratch.next.clear();
        // `frontier` and `next` are swapped below, so take them out to satisfy the borrow
        // checker while `scratch.row`/`scratch.mask` are also in use.
        let mut frontier = std::mem::take(&mut scratch.frontier);
        let mut next = std::mem::take(&mut scratch.next);
        let mut row = std::mem::take(&mut scratch.row);
        let r = (|| -> Result<()> {
            for &v in &frontier {
                check_live(verts, v)?;
                row.clear();
                for e in exps {
                    e.expand_slot(verts, v, &mut row)?;
                }
                for &w in &row {
                    if scratch.mask.insert(w) {
                        next.push(w);
                    }
                }
            }
            Ok(())
        })();
        scratch.row = row;
        r?;
        if next.is_empty() {
            scratch.frontier = frontier;
            scratch.next = next;
            break;
        }
        scratch.result.extend_from_slice(&next);
        std::mem::swap(&mut frontier, &mut next);
        scratch.frontier = frontier;
        scratch.next = next;
    }
    Ok(std::mem::take(&mut scratch.result))
}

/// **Slot-space `Reach(S, R, min, max)`** (D-29''), as slot indices.
pub fn reach_slots(
    exps: &[Expander<'_>],
    verts: &VertexSlotAllocator,
    sources: &[u64],
    min: usize,
    max: MaxHops,
    scratch: &mut Scratch,
) -> Result<Vec<u64>> {
    let cap = mask_cap(exps, verts);
    scratch.reset_mask(cap);
    scratch.result.clear();
    scratch.frontier.clear();

    // Dedup the sources (the old path's `HashSet<VertexId>` did this implicitly).
    {
        let mut seen = std::mem::take(&mut scratch.next);
        seen.clear();
        for &s in sources {
            if scratch.step.insert(s) {
                seen.push(s);
            }
        }
        scratch.frontier = seen;
        scratch.next = Vec::new();
    }

    if min == 0 {
        for &s in &scratch.frontier.clone() {
            if scratch.result_mask.insert(s) {
                scratch.result.push(s);
            }
        }
    }

    match max {
        MaxHops::Bounded(max_len) => {
            for step in 1..=max_len {
                scratch.step.begin(cap);
                let mut frontier = std::mem::take(&mut scratch.frontier);
                let mut next = std::mem::take(&mut scratch.next);
                next.clear();
                let mut row = std::mem::take(&mut scratch.row);
                let r = (|| -> Result<()> {
                    for &v in &frontier {
                        check_live(verts, v)?;
                        row.clear();
                        for e in exps {
                            e.expand_slot(verts, v, &mut row)?;
                        }
                        for &w in &row {
                            if scratch.step.insert(w) {
                                next.push(w);
                            }
                        }
                    }
                    Ok(())
                })();
                scratch.row = row;
                r?;
                if step >= min {
                    for &w in &next {
                        if scratch.result_mask.insert(w) {
                            scratch.result.push(w);
                        }
                    }
                }
                let done = next.is_empty();
                std::mem::swap(&mut frontier, &mut next);
                scratch.frontier = frontier;
                scratch.next = next;
                if done {
                    break;
                }
            }
        }
        MaxHops::Unbounded => {
            // The closure keeps ONE visited set across every hop (promoted to a dense bitmap
            // once, when the frontier gets large, and never cleared mid-call). A new vertex is
            // admitted by `mask.insert` alone: that already dedups within a step and against
            // earlier steps, so the per-step dedup set (and its O(cap/64) clear every hop
            // once dense) and the result mask are not needed -- a vertex enters `next` at most
            // once over the whole call, hence `result` at most once. Sources are in `mask`
            // up front, so they never re-enter (the documented `min > 0` under-count).
            for &s in &scratch.frontier.clone() {
                scratch.mask.insert(s);
            }
            let mut step = 0usize;
            loop {
                step += 1;
                let mut frontier = std::mem::take(&mut scratch.frontier);
                let mut next = std::mem::take(&mut scratch.next);
                next.clear();
                let mut row = std::mem::take(&mut scratch.row);
                let r = (|| -> Result<()> {
                    for &v in &frontier {
                        check_live(verts, v)?;
                        row.clear();
                        for e in exps {
                            e.expand_slot(verts, v, &mut row)?;
                        }
                        for &w in &row {
                            if scratch.mask.insert(w) {
                                next.push(w);
                            }
                        }
                    }
                    Ok(())
                })();
                scratch.row = row;
                r?;
                if next.is_empty() {
                    scratch.frontier = frontier;
                    scratch.next = next;
                    break;
                }
                if step >= min {
                    scratch.result.extend_from_slice(&next);
                }
                std::mem::swap(&mut frontier, &mut next);
                scratch.frontier = frontier;
                scratch.next = next;
            }
        }
    }
    Ok(std::mem::take(&mut scratch.result))
}

/// **One hop, slot space** — the frontier-expansion operator `Query::expand` compiles to.
/// Result is deduplicated (the old path's `HashSet` did that) but not otherwise masked.
pub fn expand_slots(
    exps: &[Expander<'_>],
    verts: &VertexSlotAllocator,
    frontier: &[u64],
    scratch: &mut Scratch,
) -> Result<Vec<u64>> {
    let cap = mask_cap(exps, verts);
    scratch.reset_mask(cap);
    let mut out = Vec::new();
    let mut row = std::mem::take(&mut scratch.row);
    let r = (|| -> Result<()> {
        for &v in frontier {
            check_live(verts, v)?;
            row.clear();
            for e in exps {
                e.expand_slot(verts, v, &mut row)?;
            }
            for &w in &row {
                if scratch.mask.insert(w) {
                    out.push(w);
                }
            }
        }
        Ok(())
    })();
    scratch.row = row;
    r?;
    Ok(out)
}

/// Slot indices for `ids`, resolving each against `verts` (a stale id is an error, matching
/// every `nodus-core` read path's first act).
pub fn slots_of(verts: &VertexSlotAllocator, ids: impl IntoIterator<Item = VertexId>) -> Result<Vec<u64>> {
    ids.into_iter().map(|id| verts.resolve(id).map(Slot::index).map_err(QueryError::from)).collect()
}

/// `VertexId`s for `slots`, at each slot's current generation — the one place this module
/// touches ids, and the exact conversion `relation.rs`'s own `neighbours` performs.
pub fn ids_of(verts: &VertexSlotAllocator, slots: &[u64]) -> Vec<VertexId> {
    slots.iter().map(|&s| verts.id_from_index(s)).collect()
}

#[cfg(test)]
mod visited_tests {
    use super::Visited;
    use std::collections::HashSet;

    /// Regression guard for the 1-hop slowdown at large vertex counts: a small frontier over
    /// a huge slot space must never allocate or touch an O(cap) structure.
    #[test]
    fn small_set_over_huge_cap_allocates_no_bitmap() {
        let mut v = Visited::default();
        for round in 0..3 {
            v.begin(1 << 40);
            for i in 0..20u64 {
                assert!(v.insert(i * 7919 + round));
                assert!(!v.insert(i * 7919 + round));
            }
            assert!(!v.dense && v.words.is_empty(), "bitmap allocated for 20 slots");
            assert!(v.table.len() <= 64);
        }
    }

    /// Sparse -> dense promotion preserves membership, and `begin` fully resets both modes.
    #[test]
    fn promotion_and_reuse_match_a_hashset() {
        let mut v = Visited::default();
        let mut x = 0x1234_5678_9abc_def0u64;
        for cap in [100u64, 1000, 5000, 1 << 20] {
            for _round in 0..3 {
                v.begin(cap);
                let mut model = HashSet::new();
                for _ in 0..3000 {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    let s = x % cap;
                    assert_eq!(v.contains(s), model.contains(&s));
                    assert_eq!(v.insert(s), model.insert(s));
                }
                for s in 0..cap.min(5000) {
                    assert_eq!(v.contains(s), model.contains(&s));
                }
                if cap <= 5000 {
                    assert!(v.dense, "cap {cap} with 3000 inserts should have promoted");
                }
            }
        }
    }
}

#[cfg(test)]
mod pool_tests {
    use super::*;

    /// The pool keeps a small scratch (so reuse is real) and drops one past the cap.
    #[test]
    fn pool_retains_small_and_drops_oversized() {
        with_scratch(|s| s.frontier.reserve(1024));
        assert!(with_scratch(|s| s.frontier.capacity() >= 1024), "small scratch should be reused");
        with_scratch(|s| s.frontier.reserve(POOLED_SCRATCH_MAX_BYTES / 8 + 1));
        with_scratch(|s| {
            assert!(s.retained_bytes() <= POOLED_SCRATCH_MAX_BYTES, "oversized scratch was pooled");
        });
    }

    /// Re-entrancy: a nested call gets its own scratch rather than aliasing the outer one.
    #[test]
    fn nested_calls_do_not_alias() {
        with_scratch(|outer| {
            outer.frontier.push(7);
            with_scratch(|inner| {
                assert!(inner.frontier.is_empty());
                inner.frontier.push(9);
            });
            assert_eq!(outer.frontier, vec![7]);
        });
    }
}
