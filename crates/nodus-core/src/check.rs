//! T-082: [`Database::check()`] / [`Snapshot::check()`] — a full structural invariant sweep
//! over a published snapshot.
//!
//! This module is **purely additive and read-only**. It calls nothing that mutates, and it
//! never panics on a violation: it returns a [`CheckReport`] listing *every* violation it
//! found, not a `bool` and not the first failure, so a caller (a test, a recovery pass, a
//! `--check` CLI flag) can print the whole picture at once.
//!
//! # What it checks
//!
//! 1. **Identity / generation parity (§11, §32.6).** For both slot allocators: the new
//!    even = live / odd = free-or-retired rule, agreement between that parity and the free
//!    list, no duplicate free-list entries, no free-list entry past the end of `gens`, and
//!    agreement with [`SlotAllocator::is_live_slot`] and [`SlotAllocator::resolve`].
//! 2. **Every level's CSR is well formed** — `Ap` monotone and correctly terminated, `Ah`
//!    (hypersparse) strictly increasing and in range, each row's `Ai` slice strictly
//!    increasing (hence sorted *and* duplicate-free) and in range, `nvals` agreeing with
//!    `Ap`'s tail.
//! 3. **Adds and tombstones are disjoint within one level**, and **a tombstone shadows only
//!    entries that can exist in an older level**: the *oldest* level of a list must carry no
//!    tombstones at all. See [`ViolationKind::TombstoneInOldestLevel`] for why the stronger
//!    "every tombstone has a matching older add" is *not* an invariant here.
//! 4. **No entry references a dead slot** — every row/column index of every level, and every
//!    index a property column holds, is a live slot (even generation) of the relevant
//!    allocator, or is reported.
//! 5. **Capacity ≥ every index**, every level's own dimensions are ≤ the relation's
//!    capacity, and every level's epoch is ≤ the snapshot's. (Level *order* is by recency,
//!    not by epoch -- see [`ViolationKind::LevelEpochOrder`].)
//! 6. **Identified relations: matrix contents ↔ side tables ↔ id maps.** Every
//!    `(s, t)` cell of the merged valued levels carries exactly the *representative*
//!    (last) `EdgeId` of `by_st[s][t]`; every side-table pair has a matrix cell; `by_st`
//!    and `by_ts` hold the same `(s, t, EdgeId)` multiset; every `EdgeId` in the tables
//!    resolves live against the snapshot's edge allocator.
//! 7. **Hyper roles are mutually consistent** — every declared role has a level list, every
//!    role's levels share the relation's vertex/edge dimensions, row indices are live vertex
//!    slots and column indices live hyperedge slots.
//! 8. **Property columns** — every entry's slot is live, and every stored [`Value`] matches
//!    the column's committed [`ColumnKind`].
//! 9. **Publication invariants (§8, D-32'').** For every published matrix reachable from the
//!    snapshot: `GxB_IS_READONLY == 1`, **`GxB_WILL_WAIT == 0`** (no pending work), and
//!    `GxB_SPARSITY_STATUS ∈ {HYPERSPARSE, SPARSE}`; plus the D-32'' hyper-hash policy —
//!    the global `GxB_HYPER_HASH` must read back as disabled (`0`).
//!
//! # What it cannot check
//!
//! - **Nothing about the writer's uncommitted state.** A [`crate::snapshot::WorkingSnapshot`]
//!   is not a published object; `check()` only ever looks at a published [`Snapshot`].
//! - **Whether a level's transpose cache is *correct*.** It checks the transpose's CSR shape
//!   if one has already been built ([`Level::transpose_if_built`]) but does not force a build
//!   (that would do real work, which a checker must not do),
//!   so a level whose column direction has never been read is checked in the row direction
//!   only.
//! - **Anything about a hyper-hash `Y` attached to an individual published matrix.**
//!   `GxB_unpack_HyperHash` is refused on a read-only object (`03-topology-storage.md` §4),
//!   so the only observable half of D-32'' is the global setting, which is what is checked.
//! - **Cross-relation semantics the engine does not define** — e.g. that a vertex deleted
//!   from one relation was cascaded out of *every* relation. `on_vertex_deleted` is a caller
//!   obligation, not an engine invariant; what `check()` *does* catch is the observable
//!   consequence (an entry pointing at a dead slot, rule 4).
//! - **Log/checkpoint state.** `nodus-store` owns those; `check()` is snapshot-local.

use std::collections::BTreeMap;
use std::fmt;

use graphblas::container::{CsrArena, IndexArray, PublishedMatrix};
use graphblas::GraphBlasType;
use graphblas_sys as ffi;

use crate::columns::{Column, ColumnKind, Value};
use crate::id::{EdgeId, Id, SlotAllocator, MAX_GEN};
use crate::level::{Level, LevelValue};
use crate::relation::EdgeIdRaw;
use crate::snapshot::{Database, Snapshot};

/// One invariant violation, with enough context to find it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// Which invariant was broken.
    pub kind: ViolationKind,
    /// Where: a dotted path such as `identified["knows"].level[0].adds` or
    /// `vertex_allocator.slot[7]`.
    pub object: String,
    /// The specific numbers involved, rendered for a human.
    pub detail: String,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{:?}] {}: {}", self.kind, self.object, self.detail)
    }
}

/// The class of an invariant violation. Kept coarse enough to be matchable in a test and
/// fine enough to say what actually went wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ViolationKind {
    /// A slot's generation parity disagrees with the free list (§32.6: even = live,
    /// odd = free or retired).
    GenerationParity,
    /// The free list holds the same slot index twice.
    FreeListDuplicate,
    /// A free-list entry names a slot index the allocator never allocated.
    FreeListOutOfRange,
    /// `is_live_slot` / `resolve` disagree with the raw generation parity.
    AllocatorAccessorDisagrees,
    /// A CSR array is malformed (`Ap` not monotone, wrong length, `Ah` unsorted, ...).
    CsrMalformed,
    /// A row's column indices are not strictly increasing (unsorted, or a duplicate).
    CsrRowNotSortedOrDuplicated,
    /// A stored index is ≥ the matrix dimension it indexes.
    IndexOutOfRange,
    /// A level's dimension exceeds the relation's capacity, or an index exceeds the capacity.
    CapacityTooSmall,
    /// The same cell is both an add and a tombstone in one level.
    AddAndTombstoneInSameLevel,
    /// The **oldest** level in a list carries a tombstone. Nothing exists below it for the
    /// tombstone to shadow, and `merge_levels(.., older_levels_remain = false)` drops every
    /// tombstone, so this can only mean a level was built or compacted wrongly.
    ///
    /// Note what is deliberately *not* a violation: a tombstone in a **non-oldest** level
    /// that no older level mentions. A partial compaction
    /// (`older_levels_remain = true`) carries a winning tombstone into the merged output
    /// while dropping the add it shadowed from the merged inputs, so the merged level
    /// legitimately holds a tombstone whose add is gone -- the standard LSM rule. An earlier
    /// draft of this checker reported that as a violation and the T-080 sweep found the
    /// false positive on its first run (seed 7, `SizeTiered { fanout: 1, min_levels: 2 }`).
    TombstoneInOldestLevel,
    /// A level's epoch exceeds the snapshot's own.
    ///
    /// Note what is deliberately *not* checked: that a level list is ordered newest-first by
    /// *epoch*. It is ordered newest-first by *recency*, which epochs do not track under
    /// tiering: `CompactionPolicy::next_merge` may select a run that does not start at the
    /// newest level (§26), and the merged output is stamped with the *current* commit's
    /// epoch, so a lower-positioned (older) level can legitimately carry a higher epoch than
    /// the level above it. An earlier draft asserted monotonicity and the T-080 sweep found
    /// the false positive (seed 42, `SizeTiered { fanout: 1, min_levels: 2 }`, an identified
    /// relation whose level\[1\] was epoch 8 and level\[2\] epoch 11).
    LevelEpochOrder,
    /// A stored row/column index or column slot names a dead (freed or retired) slot.
    DeadSlotReferenced,
    /// The identified relation's matrix cell and its side tables disagree.
    MatrixSideTableMismatch,
    /// `by_st` and `by_ts` hold different `(s, t, EdgeId)` multisets.
    SideTableDirectionsDisagree,
    /// An `EdgeId` held in a side table does not resolve live against the edge allocator.
    StaleEdgeIdInSideTable,
    /// A hyper relation's roles disagree with each other or with the relation's dimensions.
    HyperRoleInconsistent,
    /// A column entry's `Value` does not match the column's committed `ColumnKind`.
    ColumnValueKindMismatch,
    /// A published matrix failed one of `03-topology-storage.md` §8's publication assertions.
    PublicationInvariant,
    /// The D-32'' hyper-hash policy does not hold.
    HyperHashPolicy,
    /// A GraphBLAS call the checker itself needed returned an error.
    CheckerFfiError,
}

/// The result of [`Snapshot::check`] — every violation found, in discovery order.
#[derive(Debug, Clone, Default)]
pub struct CheckReport {
    violations: Vec<Violation>,
}

impl CheckReport {
    /// Every violation found, in discovery order.
    pub fn violations(&self) -> &[Violation] {
        &self.violations
    }

    /// `true` if no invariant was broken.
    pub fn is_clean(&self) -> bool {
        self.violations.is_empty()
    }

    /// How many violations were found.
    pub fn len(&self) -> usize {
        self.violations.len()
    }

    /// `true` if no violation was found (alias of [`Self::is_clean`], for `clippy::len_zero`).
    pub fn is_empty(&self) -> bool {
        self.violations.is_empty()
    }

    /// Every violation of one kind.
    pub fn of_kind(&self, kind: ViolationKind) -> impl Iterator<Item = &Violation> {
        self.violations.iter().filter(move |v| v.kind == kind)
    }

    /// Panic with the full report if anything was found. The `--check` hook test helpers
    /// call at the end of an op sequence.
    #[track_caller]
    pub fn assert_clean(&self) {
        assert!(self.is_clean(), "Database::check() found violations:\n{self}");
    }

    fn push(&mut self, kind: ViolationKind, object: impl Into<String>, detail: impl Into<String>) {
        self.violations.push(Violation {
            kind,
            object: object.into(),
            detail: detail.into(),
        });
    }
}

impl fmt::Display for CheckReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.violations.is_empty() {
            return write!(f, "check: clean");
        }
        writeln!(f, "check: {} violation(s)", self.violations.len())?;
        for v in &self.violations {
            writeln!(f, "  {v}")?;
        }
        Ok(())
    }
}

impl Database {
    /// T-082: run the full invariant sweep over this database's current snapshot.
    ///
    /// Read-only and non-panicking; see the [module docs](self) for exactly what is and is
    /// not covered.
    pub fn check(&self) -> CheckReport {
        self.read().check()
    }
}

impl Snapshot {
    /// T-082: run the full invariant sweep over this snapshot. See the [module docs](self).
    pub fn check(&self) -> CheckReport {
        let mut r = CheckReport::default();
        check_hyper_hash_policy(&mut r);
        check_allocator(&mut r, "vertex_allocator", self.vertex_allocator());
        check_allocator(&mut r, "edge_allocator", self.edge_allocator());

        for (name, rel) in self.structural_iter() {
            let obj = format!("structural[{name:?}]");
            check_level_list(
                &mut r,
                &obj,
                rel.levels(),
                self.epoch(),
                rel.capacity(),
                rel.capacity(),
            );
            check_slots_live(
                &mut r,
                &obj,
                rel.levels(),
                SlotSpace::Vertex,
                SlotSpace::Vertex,
                self,
            );
        }

        for (name, rel) in self.identified_iter() {
            let obj = format!("identified[{name:?}]");
            check_level_list(
                &mut r,
                &obj,
                rel.levels(),
                self.epoch(),
                rel.capacity(),
                rel.capacity(),
            );
            check_slots_live(
                &mut r,
                &obj,
                rel.levels(),
                SlotSpace::Vertex,
                SlotSpace::Vertex,
                self,
            );
            check_identified_side_tables(&mut r, &obj, rel, self);
        }

        for (name, rel) in self.hyper_iter() {
            let obj = format!("hyper[{name:?}]");
            let roles: Vec<String> = rel.roles().map(str::to_string).collect();
            if roles.is_empty() {
                r.push(
                    ViolationKind::HyperRoleInconsistent,
                    &obj,
                    "hyper relation declares no roles",
                );
            }
            for role in &roles {
                let robj = format!("{obj}.role[{role:?}]");
                let Some(levels) = rel.role_levels(role) else {
                    r.push(
                        ViolationKind::HyperRoleInconsistent,
                        &robj,
                        "declared role has no level list",
                    );
                    continue;
                };
                check_level_list(
                    &mut r,
                    &robj,
                    levels,
                    self.epoch(),
                    rel.vertex_capacity(),
                    rel.edge_capacity(),
                );
                check_slots_live(&mut r, &robj, levels, SlotSpace::Vertex, SlotSpace::Edge, self);
            }
        }

        for (name, col) in self.column_iter() {
            check_column(&mut r, &format!("column[{name:?}]"), col, self);
        }

        r
    }
}

// ---------------------------------------------------------------------------
// identity / generation parity (§11, §32.6)
// ---------------------------------------------------------------------------

fn check_allocator<K>(r: &mut CheckReport, obj: &str, alloc: &SlotAllocator<K>) {
    let gens = alloc.gens();
    let free = alloc.free_list();

    let mut seen = std::collections::HashSet::with_capacity(free.len());
    for &idx in free {
        if !seen.insert(idx) {
            r.push(
                ViolationKind::FreeListDuplicate,
                format!("{obj}.free_list"),
                format!("slot {idx} appears more than once"),
            );
        }
        if idx as usize >= gens.len() {
            r.push(
                ViolationKind::FreeListOutOfRange,
                format!("{obj}.free_list"),
                format!("slot {idx} >= slot_count {}", gens.len()),
            );
        }
    }

    // Slots retired under `SlotReusePolicy::EpochRetired` are odd-generation and awaiting
    // reuse exactly like free-listed ones; they must not also be on the free list.
    for &(idx, _) in alloc.retired_slots() {
        if !seen.insert(idx) {
            r.push(
                ViolationKind::FreeListDuplicate,
                format!("{obj}.retired"),
                format!("slot {idx} is retired and also free-listed or retired twice"),
            );
        }
    }

    for (idx, &g) in gens.iter().enumerate() {
        let idx = idx as u64;
        let on_free_list = seen.contains(&idx);
        let live = g % 2 == 0;
        let retired = g == MAX_GEN;

        // §32.6: even = live, odd = free or retired. A live slot is never on the free list;
        // an odd slot is on it unless it was retired at MAX_GEN (odd, never requeued).
        if live && on_free_list {
            r.push(
                ViolationKind::GenerationParity,
                format!("{obj}.slot[{idx}]"),
                format!("generation {g} is even (live) but the slot is on the free list"),
            );
        }
        if !live && !on_free_list && !retired {
            r.push(
                ViolationKind::GenerationParity,
                format!("{obj}.slot[{idx}]"),
                format!(
                    "generation {g} is odd (free) but the slot is not on the free list and \
                     is not retired (MAX_GEN = {MAX_GEN})"
                ),
            );
        }
        if retired && on_free_list {
            r.push(
                ViolationKind::GenerationParity,
                format!("{obj}.slot[{idx}]"),
                "slot is retired at MAX_GEN but is still on the free list".to_string(),
            );
        }

        if alloc.is_live_slot(idx) != live {
            r.push(
                ViolationKind::AllocatorAccessorDisagrees,
                format!("{obj}.slot[{idx}]"),
                format!(
                    "is_live_slot()={} but generation {g} parity says live={live}",
                    alloc.is_live_slot(idx)
                ),
            );
        }

        // `resolve` must accept exactly the live slots' current-generation ids.
        let id: Id<K> = Id::new_unchecked(g, idx);
        if alloc.resolve(id).is_ok() != live {
            r.push(
                ViolationKind::AllocatorAccessorDisagrees,
                format!("{obj}.slot[{idx}]"),
                format!(
                    "resolve(gen={g}, slot={idx}) {} but parity says live={live}",
                    if live { "failed" } else { "succeeded" }
                ),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// level lists
// ---------------------------------------------------------------------------

fn check_level_list<V: LevelValue + GraphBlasType>(
    r: &mut CheckReport,
    obj: &str,
    levels: &[std::sync::Arc<Level<V>>],
    snapshot_epoch: u64,
    row_capacity: u64,
    col_capacity: u64,
) {
    for (i, level) in levels.iter().enumerate() {
        let lobj = format!("{obj}.level[{i}]");

        if level.epoch() > snapshot_epoch {
            r.push(
                ViolationKind::LevelEpochOrder,
                &lobj,
                format!("level epoch {} > snapshot epoch {snapshot_epoch}", level.epoch()),
            );
        }

        if level.nrows() > row_capacity {
            r.push(
                ViolationKind::CapacityTooSmall,
                &lobj,
                format!("level nrows {} > relation capacity {row_capacity}", level.nrows()),
            );
        }
        if level.ncols() > col_capacity {
            r.push(
                ViolationKind::CapacityTooSmall,
                &lobj,
                format!("level ncols {} > relation capacity {col_capacity}", level.ncols()),
            );
        }

        check_published(r, &format!("{lobj}.adds"), level.adds());
        check_csr(
            r,
            &format!("{lobj}.adds"),
            level.adds().arena(),
            level.nrows(),
            level.ncols(),
        );
        if let Some(t) = level.tombstones() {
            check_published(r, &format!("{lobj}.tombstones"), t);
            check_csr(
                r,
                &format!("{lobj}.tombstones"),
                t.arena(),
                level.nrows(),
                level.ncols(),
            );
        }

        // A transpose that has already been built is a published level too; check its
        // shape (never force a build -- see the module docs).
        if let Some(tr) = level.transpose_if_built() {
            let tobj = format!("{lobj}.transpose");
            if tr.nrows() != level.ncols() || tr.ncols() != level.nrows() {
                r.push(
                    ViolationKind::CsrMalformed,
                    &tobj,
                    format!(
                        "transpose is {}x{} but the level is {}x{}",
                        tr.nrows(),
                        tr.ncols(),
                        level.nrows(),
                        level.ncols()
                    ),
                );
            }
            check_published(r, &format!("{tobj}.adds"), tr.adds());
            check_csr(
                r,
                &format!("{tobj}.adds"),
                tr.adds().arena(),
                tr.nrows(),
                tr.ncols(),
            );
            if let Some(t) = tr.tombstones() {
                check_published(r, &format!("{tobj}.tombstones"), t);
                check_csr(
                    r,
                    &format!("{tobj}.tombstones"),
                    t.arena(),
                    tr.nrows(),
                    tr.ncols(),
                );
            }
        }

        // Adds and tombstones must be disjoint within one level, and a tombstone must
        // shadow an add that exists in an older level.
        for (row, col) in tombstone_pairs(level) {
            if level.adds_contains(row, col) {
                r.push(
                    ViolationKind::AddAndTombstoneInSameLevel,
                    &lobj,
                    format!("({row}, {col}) is both an add and a tombstone"),
                );
            }
            if i + 1 == levels.len() {
                r.push(
                    ViolationKind::TombstoneInOldestLevel,
                    &lobj,
                    format!(
                        "tombstone ({row}, {col}) is in the oldest level, so it shadows \
                         nothing and should have been dropped by compaction"
                    ),
                );
            }
        }
    }
}

fn tombstone_pairs<V: LevelValue>(level: &Level<V>) -> Vec<(u64, u64)> {
    let Some(t) = level.tombstones() else {
        return Vec::new();
    };
    arena_pairs(t.arena(), level.nrows())
}

/// Every `(row, col)` of a published arena, read as Rust slices (D-33'': no FFI).
fn arena_pairs<T: GraphBlasType>(arena: &CsrArena<T>, nrows: u64) -> Vec<(u64, u64)> {
    let ap = arena.ap();
    let ai = arena.ai();
    let mut out = Vec::with_capacity(ai.len());
    match arena.ah() {
        Some(ah) => {
            for k in 0..ah.len() {
                let row = ah.get_u64(k);
                let (lo, hi) = (ap.get_u64(k) as usize, ap.get_u64(k + 1) as usize);
                for j in lo..hi.min(ai.len()) {
                    out.push((row, ai.get_u64(j)));
                }
            }
        }
        None => {
            let nvec = (ap.len().saturating_sub(1) as u64).min(nrows);
            for row in 0..nvec {
                let k = row as usize;
                let (lo, hi) = (ap.get_u64(k) as usize, ap.get_u64(k + 1) as usize);
                for j in lo..hi.min(ai.len()) {
                    out.push((row, ai.get_u64(j)));
                }
            }
        }
    }
    out
}

/// `Ap`/`Ah`/`Ai` well-formedness: monotone pointers, sorted-and-unique indices, in range.
fn check_csr<T: GraphBlasType>(
    r: &mut CheckReport,
    obj: &str,
    arena: &CsrArena<T>,
    nrows: u64,
    ncols: u64,
) {
    let ap = arena.ap();
    let ai = arena.ai();
    let hyper = arena.ah();

    let nvec = match hyper {
        Some(ah) => {
            if ah.len() + 1 != ap.len() {
                r.push(
                    ViolationKind::CsrMalformed,
                    obj,
                    format!("hypersparse: Ah.len()={} but Ap.len()={}", ah.len(), ap.len()),
                );
            }
            let mut prev: Option<u64> = None;
            for k in 0..ah.len() {
                let v = ah.get_u64(k);
                if v >= nrows {
                    r.push(
                        ViolationKind::IndexOutOfRange,
                        obj,
                        format!("Ah[{k}] = {v} >= nrows {nrows}"),
                    );
                }
                if let Some(p) = prev {
                    if v <= p {
                        r.push(
                            ViolationKind::CsrMalformed,
                            obj,
                            format!("Ah is not strictly increasing at {k}: {p} then {v}"),
                        );
                    }
                }
                prev = Some(v);
            }
            ah.len()
        }
        None => {
            if ap.len() as u64 != nrows + 1 {
                r.push(
                    ViolationKind::CsrMalformed,
                    obj,
                    format!("sparse: Ap.len()={} but nrows+1={}", ap.len(), nrows + 1),
                );
            }
            ap.len().saturating_sub(1)
        }
    };

    if ap.is_empty() {
        r.push(ViolationKind::CsrMalformed, obj, "Ap is empty");
        return;
    }
    if ap.get_u64(0) != 0 {
        r.push(
            ViolationKind::CsrMalformed,
            obj,
            format!("Ap[0] = {} (must be 0)", ap.get_u64(0)),
        );
    }
    let tail = ap.get_u64(ap.len() - 1);
    if tail as usize != ai.len() {
        r.push(
            ViolationKind::CsrMalformed,
            obj,
            format!("Ap[last] = {tail} but Ai.len() = {}", ai.len()),
        );
    }
    if tail != arena.nvals() {
        r.push(
            ViolationKind::CsrMalformed,
            obj,
            format!("Ap[last] = {tail} but nvals() = {}", arena.nvals()),
        );
    }
    if !arena.is_iso() && arena.ax().len() != ai.len() {
        r.push(
            ViolationKind::CsrMalformed,
            obj,
            format!(
                "non-iso arena: Ax.len() = {} but Ai.len() = {}",
                arena.ax().len(),
                ai.len()
            ),
        );
    }

    for k in 0..nvec {
        let lo = ap.get_u64(k);
        let hi = ap.get_u64(k + 1);
        if hi < lo {
            r.push(
                ViolationKind::CsrMalformed,
                obj,
                format!("Ap not monotone at {k}: {lo} then {hi}"),
            );
            continue;
        }
        if hi as usize > ai.len() {
            r.push(
                ViolationKind::CsrMalformed,
                obj,
                format!("Ap[{}] = {hi} overruns Ai.len() = {}", k + 1, ai.len()),
            );
            continue;
        }
        let mut prev: Option<u64> = None;
        for j in lo as usize..hi as usize {
            let c = ai.get_u64(j);
            if c >= ncols {
                r.push(
                    ViolationKind::IndexOutOfRange,
                    obj,
                    format!("Ai[{j}] = {c} >= ncols {ncols}"),
                );
            }
            if let Some(p) = prev {
                if c <= p {
                    r.push(
                        ViolationKind::CsrRowNotSortedOrDuplicated,
                        obj,
                        format!(
                            "vector {k}: column indices must be strictly increasing, got \
                             {p} then {c} at Ai[{j}]"
                        ),
                    );
                }
            }
            prev = Some(c);
        }
    }
}

fn index_len(a: &IndexArray) -> usize {
    a.len()
}

// ---------------------------------------------------------------------------
// live-slot checks
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum SlotSpace {
    Vertex,
    Edge,
}

impl SlotSpace {
    fn name(self) -> &'static str {
        match self {
            SlotSpace::Vertex => "vertex",
            SlotSpace::Edge => "hyperedge",
        }
    }

    fn is_live(self, snap: &Snapshot, idx: u64) -> bool {
        match self {
            SlotSpace::Vertex => snap.vertex_allocator().is_live_slot(idx),
            SlotSpace::Edge => snap.edge_allocator().is_live_slot(idx),
        }
    }

    fn slot_count(self, snap: &Snapshot) -> u64 {
        match self {
            SlotSpace::Vertex => snap.vertex_allocator().slot_count() as u64,
            SlotSpace::Edge => snap.edge_allocator().slot_count() as u64,
        }
    }
}

/// Rule 4: every *live* (newest-wins) entry of a level list must reference live slots in
/// both directions. Shadowed entries in older levels are not reported: a tombstone in a
/// newer level is exactly how a vertex deletion is recorded, so the older add legitimately
/// still names a dead slot until compaction drops it.
fn check_slots_live<V: LevelValue + GraphBlasType>(
    r: &mut CheckReport,
    obj: &str,
    levels: &[std::sync::Arc<Level<V>>],
    rows: SlotSpace,
    cols: SlotSpace,
    snap: &Snapshot,
) {
    // A compacted checkpoint has one tombstone-free level: no entry can shadow
    // another, so allocating a decided set proportional to all entries is unnecessary.
    let mut decided = (levels.len() > 1 || levels.iter().any(|level| level.tombstones().is_some()))
        .then(std::collections::HashSet::<(u64, u64)>::new);
    for level in levels {
        if let Some(t) = level.tombstones() {
            for p in arena_pairs(t.arena(), level.nrows()) {
                decided.as_mut().expect("tombstones require a decided set").insert(p);
            }
        }
        for (row, col) in arena_pairs(level.adds().arena(), level.nrows()) {
            if decided.as_mut().is_some_and(|set| !set.insert((row, col))) {
                continue; // shadowed by a newer level
            }
            for (space, idx, which) in [(rows, row, "row"), (cols, col, "col")] {
                if idx >= space.slot_count(snap) {
                    r.push(
                        ViolationKind::DeadSlotReferenced,
                        obj,
                        format!(
                            "live entry ({row}, {col}): {which} index {idx} is past the end \
                             of the {} allocator ({} slots)",
                            space.name(),
                            space.slot_count(snap)
                        ),
                    );
                } else if !space.is_live(snap, idx) {
                    r.push(
                        ViolationKind::DeadSlotReferenced,
                        obj,
                        format!(
                            "live entry ({row}, {col}): {which} index {idx} is a dead {} slot",
                            space.name()
                        ),
                    );
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// identified relations: matrix <-> side tables <-> id maps
// ---------------------------------------------------------------------------

fn check_identified_side_tables(
    r: &mut CheckReport,
    obj: &str,
    rel: &crate::relation::PublishedIdentifiedRelation,
    snap: &Snapshot,
) {
    let edges = snap.edge_allocator();
    let levels = rel.levels();

    // by_st, grouped by pair, in insertion order.
    let mut by_st: BTreeMap<(u64, u64), Vec<EdgeId>> = BTreeMap::new();
    for (s, t, e) in rel.edges() {
        by_st.entry((s, t)).or_default().push(e);
    }
    // by_ts, flipped back into (s, t) order for comparison.
    let mut by_ts: BTreeMap<(u64, u64), Vec<EdgeId>> = BTreeMap::new();
    for (t, s, e) in rel.edges_by_target() {
        by_ts.entry((s, t)).or_default().push(e);
    }

    for (&(s, t), list) in &by_st {
        let mut mine = list.clone();
        let mut theirs = by_ts.get(&(s, t)).cloned().unwrap_or_default();
        mine.sort_unstable();
        theirs.sort_unstable();
        if mine != theirs {
            r.push(
                ViolationKind::SideTableDirectionsDisagree,
                obj,
                format!("({s}, {t}): by_st has {mine:?} but by_ts has {theirs:?}"),
            );
        }

        if list.is_empty() {
            r.push(
                ViolationKind::MatrixSideTableMismatch,
                obj,
                format!("({s}, {t}) has an empty edge list (it should have been removed)"),
            );
            continue;
        }

        for &e in list {
            if edges.resolve(e).is_err() {
                r.push(
                    ViolationKind::StaleEdgeIdInSideTable,
                    obj,
                    format!("({s}, {t}) holds {e:?}, which does not resolve live"),
                );
            }
        }

        // The matrix cell is the *representative*: the last entry of the pair's list.
        let representative = *list.last().expect("non-empty, checked above");
        match crate::level::levels_value(levels, s, t) {
            Some(EdgeIdRaw(raw)) => {
                let got = EdgeId::from_raw(raw);
                if got != representative {
                    r.push(
                        ViolationKind::MatrixSideTableMismatch,
                        obj,
                        format!(
                            "({s}, {t}): matrix cell holds {got:?} but the side table's \
                             representative is {representative:?}"
                        ),
                    );
                }
            }
            None => r.push(
                ViolationKind::MatrixSideTableMismatch,
                obj,
                format!("({s}, {t}) is in the side tables but has no matrix cell"),
            ),
        }
    }

    for &(s, t) in by_ts.keys() {
        if !by_st.contains_key(&(s, t)) {
            r.push(
                ViolationKind::SideTableDirectionsDisagree,
                obj,
                format!("({s}, {t}) is in by_ts but not in by_st"),
            );
        }
    }

    // ... and every live matrix cell must have a side-table entry.
    let mut decided: std::collections::HashSet<(u64, u64)> = std::collections::HashSet::new();
    for level in levels {
        if let Some(t) = level.tombstones() {
            for p in arena_pairs(t.arena(), level.nrows()) {
                decided.insert(p);
            }
        }
        for (s, t) in arena_pairs(level.adds().arena(), level.nrows()) {
            if !decided.insert((s, t)) {
                continue;
            }
            if !by_st.contains_key(&(s, t)) {
                r.push(
                    ViolationKind::MatrixSideTableMismatch,
                    obj,
                    format!("({s}, {t}) has a live matrix cell but no side-table entry"),
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// property columns
// ---------------------------------------------------------------------------

fn check_column(r: &mut CheckReport, obj: &str, col: &Column, snap: &Snapshot) {
    let verts = snap.vertex_allocator();
    let kind = col.kind();
    for (idx, value) in col.iter_present() {
        if idx >= verts.slot_count() as u64 {
            r.push(
                ViolationKind::DeadSlotReferenced,
                obj,
                format!("entry at slot {idx} is past the end of the vertex allocator"),
            );
        } else if !verts.is_live_slot(idx) {
            r.push(
                ViolationKind::DeadSlotReferenced,
                obj,
                format!("entry at slot {idx} names a dead vertex slot"),
            );
        }
        if !value_matches_kind(&value, kind) {
            r.push(
                ViolationKind::ColumnValueKindMismatch,
                obj,
                format!("slot {idx} holds {value:?} but the column's kind is {kind:?}"),
            );
        }
    }
}

fn value_matches_kind(value: &Value, kind: ColumnKind) -> bool {
    match kind {
        // `Any` stores whole `Value`s; `Unset` should have no entries at all, which is
        // itself reported by the mismatch below for any non-null value.
        ColumnKind::Any => true,
        ColumnKind::Unset => matches!(value, Value::Null),
        ColumnKind::Bool => matches!(value, Value::Bool(_) | Value::Null),
        // D-19 widening: an `I64` written into a column that later widened to `F64` reads
        // back as `F64`, but a column that is still `I64` must not hold an `F64`.
        ColumnKind::I64 => matches!(value, Value::I64(_) | Value::Null),
        ColumnKind::F64 => matches!(value, Value::F64(_) | Value::Null),
        ColumnKind::String => matches!(value, Value::String(_) | Value::Null),
        ColumnKind::Bytes => matches!(value, Value::Bytes(_) | Value::Null),
        ColumnKind::Timestamp => matches!(value, Value::Timestamp(_) | Value::Null),
    }
}

// ---------------------------------------------------------------------------
// publication invariants (03-topology-storage.md §8) and D-32''
// ---------------------------------------------------------------------------

/// `03-topology-storage.md` §8, checked without panicking (unlike
/// `PublishedMatrix::assert_invariants`, which asserts): `GxB_IS_READONLY == 1`,
/// `GxB_WILL_WAIT == 0`, `GxB_SPARSITY_STATUS ∈ {HYPERSPARSE, SPARSE}`.
fn check_published<T: GraphBlasType>(r: &mut CheckReport, obj: &str, m: &PublishedMatrix<T>) {
    let raw = m.as_raw();
    for (field, want, label) in [
        (ffi::GxB_Option_Field::GxB_IS_READONLY, Want::Eq(1), "GxB_IS_READONLY"),
        (ffi::GxB_Option_Field::GxB_WILL_WAIT, Want::Eq(0), "GxB_WILL_WAIT"),
        (
            ffi::GxB_Option_Field::GxB_SPARSITY_STATUS,
            Want::OneOf(ffi::GxB_HYPERSPARSE as i32, ffi::GxB_SPARSE as i32),
            "GxB_SPARSITY_STATUS",
        ),
    ] {
        let mut out: i32 = 0;
        // SAFETY: `raw` is the live, non-null `GrB_Matrix` handle owned by `m` (borrowed for
        // the duration of this call, so it cannot be freed underneath us); `&mut out` is a
        // valid, correctly typed `int32_t` out-pointer; `field` is a real `GxB_Option_Field`
        // discriminant, and all three are get-only scalar attribute queries that perform no
        // mutation — the published matrix stays read-only and shareable.
        let info = unsafe {
            ffi::GrB_Matrix_get_INT32(raw, &mut out, field as std::os::raw::c_int)
        };
        if info != ffi::GrB_Info::GrB_SUCCESS {
            r.push(
                ViolationKind::CheckerFfiError,
                obj,
                format!("GrB_Matrix_get_INT32({label}) returned {info:?}"),
            );
            continue;
        }
        let ok = match want {
            Want::Eq(v) => out == v,
            Want::OneOf(a, b) => out == a || out == b,
        };
        if !ok {
            r.push(
                ViolationKind::PublicationInvariant,
                obj,
                match want {
                    Want::Eq(v) => format!("{label} = {out}, expected {v}"),
                    Want::OneOf(a, b) => format!("{label} = {out}, expected {a} or {b}"),
                },
            );
        }
    }

    // Consistency between the C-side sparsity status and the Rust-side arena view.
    let arena_len = index_len(m.arena().ai());
    if arena_len != m.arena().nvals() as usize {
        r.push(
            ViolationKind::CsrMalformed,
            obj,
            format!("arena Ai.len()={arena_len} but nvals()={}", m.arena().nvals()),
        );
    }
}

enum Want {
    Eq(i32),
    OneOf(i32, i32),
}

/// D-32'': the process-global `GxB_HYPER_HASH` must be disabled (`0`), so a published
/// hypersparse matrix never triggers a lazy hash build on a shared read-only object.
/// Checked once per report.
fn check_hyper_hash_policy(r: &mut CheckReport) {
    let mut scalar: ffi::GrB_Scalar = std::ptr::null_mut();
    // SAFETY: `&mut scalar` is a valid out-pointer; `GrB_INT64` is a built-in,
    // process-lifetime `GrB_Type` handle.
    let info = unsafe { ffi::GrB_Scalar_new(&mut scalar, ffi::GrB_INT64) };
    if info != ffi::GrB_Info::GrB_SUCCESS {
        r.push(
            ViolationKind::CheckerFfiError,
            "global",
            format!("GrB_Scalar_new returned {info:?}"),
        );
        return;
    }
    // SAFETY: `GrB_GLOBAL` is a built-in, process-lifetime handle; `scalar` was just created
    // with type `GrB_INT64`, which is the type this option's value carries
    // (`03-topology-storage.md` §4); the call only reads the global option.
    let info = unsafe {
        ffi::GrB_Global_get_Scalar(
            ffi::GrB_GLOBAL,
            scalar,
            ffi::GxB_Option_Field::GxB_HYPER_HASH as std::os::raw::c_int,
        )
    };
    if info == ffi::GrB_Info::GrB_SUCCESS {
        let mut v: i64 = -1;
        // SAFETY: `scalar` is a valid `GrB_INT64` scalar just filled by the get above;
        // `&mut v` is a valid `int64_t` out-pointer.
        let e = unsafe { ffi::GrB_Scalar_extractElement_INT64(&mut v, scalar) };
        if e == ffi::GrB_Info::GrB_SUCCESS && v != 0 {
            r.push(
                ViolationKind::HyperHashPolicy,
                "global",
                format!("GxB_HYPER_HASH = {v}, expected 0 (disabled) per D-32''"),
            );
        } else if e != ffi::GrB_Info::GrB_SUCCESS && e != ffi::GrB_Info::GrB_NO_VALUE {
            r.push(
                ViolationKind::CheckerFfiError,
                "global",
                format!("GrB_Scalar_extractElement_INT64 returned {e:?}"),
            );
        }
    } else {
        r.push(
            ViolationKind::CheckerFfiError,
            "global",
            format!("GrB_Global_get_Scalar(GxB_HYPER_HASH) returned {info:?}"),
        );
    }
    // SAFETY: `scalar` is a valid handle this function owns and no longer needs.
    unsafe {
        ffi::GrB_Scalar_free(&mut scalar);
    }
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::columns::Column;
    use crate::hyper_relation::HyperRelation;
    use crate::id::{Slot, VertexKind, VertexId};
    use crate::level::CompactionPolicy;
    use crate::relation::{IdentifiedRelation, StructuralRelation};

    /// A database with all three relation kinds, two columns, parallel edges and a
    /// two-role hyper-relation.
    fn sample(policy: CompactionPolicy) -> (Database, Vec<VertexId>) {
        let db = Database::with_policy(policy);
        let ctx = graphblas::Context::new();
        let mut ids: Vec<VertexId> = Vec::new();
        db.commit(|ws| {
            ws.insert_structural("knows", StructuralRelation::new(&ctx)?)?;
            ws.insert_identified("bought", IdentifiedRelation::new(&ctx)?)?;
            ws.insert_hyper("sale", HyperRelation::new(&ctx, &["buyer", "seller"])?)?;
            ws.insert_column("age", Column::new())?;
            ws.insert_column("name", Column::new())?;
            Ok(())
        })
        .expect("schema commit");

        db.commit(|ws| {
            for _ in 0..6 {
                ids.push(ws.vertex_allocator_mut().allocate_id());
            }
            Ok(())
        })
        .expect("vertex commit");

        let ids2 = ids.clone();
        db.commit(|ws| {
            let verts = ws.vertex_allocator().clone();
            for i in 0..5 {
                ws.structural_mut("knows")
                    .expect("knows")
                    .add_edge(&verts, ids2[i], ids2[i + 1])?;
            }
            // two parallel identified edges on the same pair
            let mut edges = ws.edge_allocator().clone();
            for _ in 0..2 {
                ws.identified_mut("bought")
                    .expect("bought")
                    .add_edge(&verts, &mut edges, ids2[0], ids2[3])?;
            }
            let he = ws.hyper_mut("sale").expect("sale").create_hyperedge(&mut edges)?;
            ws.hyper_mut("sale")
                .expect("sale")
                .add_member(&verts, &edges, he, "buyer", ids2[1])?;
            ws.hyper_mut("sale")
                .expect("sale")
                .add_member(&verts, &edges, he, "seller", ids2[2])?;
            *ws.edge_allocator_mut() = edges;

            ws.column_mut("age")
                .expect("age")
                .set_at_index(ids2[0].slot(), Value::I64(41));
            ws.column_mut("name")
                .expect("name")
                .set_at_index(ids2[1].slot(), Value::String("ada".into()));
            Ok(())
        })
        .expect("data commit");

        (db, ids)
    }

    #[test]
    fn a_fully_populated_database_checks_clean() {
        let (db, _ids) = sample(CompactionPolicy::EveryCommit);
        db.check().assert_clean();
    }

    #[test]
    fn a_fully_populated_database_checks_clean_under_size_tiering() {
        let (db, ids) = sample(CompactionPolicy::size_tiered(1, 4));
        for i in 0..5usize {
            let (a, b) = (ids[i % 5], ids[5]);
            db.commit(|ws| {
                let verts = ws.vertex_allocator().clone();
                ws.structural_mut("knows").expect("knows").add_edge(&verts, a, b)?;
                Ok(())
            })
            .expect("commit");
            db.check().assert_clean();
        }
        db.check().assert_clean();
    }

    #[test]
    fn an_empty_database_checks_clean() {
        Database::new().check().assert_clean();
    }

    #[test]
    fn deleting_a_vertex_and_cascading_every_relation_leaves_the_snapshot_clean() {
        let (db, ids) = sample(CompactionPolicy::EveryCommit);
        let victim = ids[1];
        db.commit(|ws| {
            let slot = ws.vertex_allocator().resolve(victim).expect("live");
            ws.structural_mut("knows").expect("knows").on_vertex_deleted(slot)?;
            ws.identified_mut("bought").expect("bought").on_vertex_deleted(slot)?;
            ws.hyper_mut("sale").expect("sale").on_vertex_deleted(slot)?;
            ws.column_mut("name")
                .expect("name")
                .set_at_index(slot.index(), Value::Null);
            ws.vertex_allocator_mut().free(slot);
            Ok(())
        })
        .expect("delete commit");
        db.check().assert_clean();
    }

    #[test]
    fn freeing_a_vertex_slot_without_cascading_a_relation_is_reported() {
        let (db, ids) = sample(CompactionPolicy::EveryCommit);
        let victim = ids[1];
        db.commit(|ws| {
            let slot = ws.vertex_allocator().resolve(victim).expect("live");
            // deliberately no on_vertex_deleted anywhere
            ws.vertex_allocator_mut().free(slot);
            Ok(())
        })
        .expect("delete commit");
        let report = db.check();
        assert!(!report.is_clean(), "expected violations, got a clean report");
        let dead: Vec<_> = report.of_kind(ViolationKind::DeadSlotReferenced).collect();
        assert!(
            dead.iter().any(|v| v.object.contains("structural")),
            "structural relation should still reference the dead slot: {report}"
        );
        assert!(
            dead.iter().any(|v| v.object.contains("hyper")),
            "hyper relation should still reference the dead slot: {report}"
        );
    }

    #[test]
    fn a_property_column_entry_on_a_freed_slot_is_reported() {
        let (db, ids) = sample(CompactionPolicy::EveryCommit);
        let victim = ids[0]; // has an `age`
        db.commit(|ws| {
            let slot = ws.vertex_allocator().resolve(victim).expect("live");
            ws.structural_mut("knows").expect("knows").on_vertex_deleted(slot)?;
            ws.identified_mut("bought").expect("bought").on_vertex_deleted(slot)?;
            ws.hyper_mut("sale").expect("sale").on_vertex_deleted(slot)?;
            ws.vertex_allocator_mut().free(slot);
            Ok(())
        })
        .expect("delete commit");
        let report = db.check();
        assert!(
            report
                .of_kind(ViolationKind::DeadSlotReferenced)
                .any(|v| v.object.contains("column[\"age\"]")),
            "the stale `age` entry should be reported: {report}"
        );
    }

    // ---- allocator parity, driven directly (a Snapshot cannot hold a forged allocator) ----

    #[test]
    fn a_live_even_slot_on_the_free_list_is_a_parity_violation() {
        let alloc: SlotAllocator<VertexKind> = SlotAllocator::from_parts(vec![0, 2, 4], vec![1]);
        let mut r = CheckReport::default();
        check_allocator(&mut r, "a", &alloc);
        assert_eq!(r.of_kind(ViolationKind::GenerationParity).count(), 1, "{r}");
    }

    #[test]
    fn an_odd_slot_that_is_not_on_the_free_list_and_not_retired_is_a_parity_violation() {
        let alloc: SlotAllocator<VertexKind> = SlotAllocator::from_parts(vec![0, 1, 2], vec![]);
        let mut r = CheckReport::default();
        check_allocator(&mut r, "a", &alloc);
        assert_eq!(r.of_kind(ViolationKind::GenerationParity).count(), 1, "{r}");
    }

    #[test]
    fn a_slot_retired_at_max_gen_and_off_the_free_list_is_clean() {
        let alloc: SlotAllocator<VertexKind> = SlotAllocator::from_parts(vec![0, MAX_GEN], vec![]);
        let mut r = CheckReport::default();
        check_allocator(&mut r, "a", &alloc);
        assert!(r.is_clean(), "{r}");
    }

    #[test]
    fn a_retired_slot_left_on_the_free_list_is_reported() {
        let alloc: SlotAllocator<VertexKind> = SlotAllocator::from_parts(vec![0, MAX_GEN], vec![1]);
        let mut r = CheckReport::default();
        check_allocator(&mut r, "a", &alloc);
        assert_eq!(r.of_kind(ViolationKind::GenerationParity).count(), 1, "{r}");
    }

    #[test]
    fn a_duplicated_free_list_entry_and_an_out_of_range_one_are_both_reported() {
        let alloc: SlotAllocator<VertexKind> = SlotAllocator::from_parts(vec![0, 1], vec![1, 1, 9]);
        let mut r = CheckReport::default();
        check_allocator(&mut r, "a", &alloc);
        assert_eq!(r.of_kind(ViolationKind::FreeListDuplicate).count(), 1, "{r}");
        assert_eq!(r.of_kind(ViolationKind::FreeListOutOfRange).count(), 1, "{r}");
    }

    #[test]
    fn a_real_allocator_after_many_allocate_free_cycles_checks_clean() {
        let mut alloc: SlotAllocator<VertexKind> = SlotAllocator::new();
        let mut live: Vec<Slot> = Vec::new();
        let mut x: u64 = 0x2545_F491_4F6C_DD1D;
        for i in 0..5_000u64 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            if live.is_empty() || (!x.is_multiple_of(3) && i < 4_000) {
                live.push(alloc.allocate());
            } else {
                let k = (x as usize) % live.len();
                let s = live.swap_remove(k);
                alloc.free(s);
            }
        }
        let mut r = CheckReport::default();
        check_allocator(&mut r, "a", &alloc);
        assert!(r.is_clean(), "{r}");
    }

    // ---- the checker's own reporting shape ----

    #[test]
    fn the_report_lists_every_violation_not_just_the_first() {
        let alloc: SlotAllocator<VertexKind> =
            SlotAllocator::from_parts(vec![0, 1, 3, 5], vec![9, 9]);
        let mut r = CheckReport::default();
        check_allocator(&mut r, "a", &alloc);
        assert!(
            r.len() >= 4,
            "expected several independent violations, got {}:\n{r}",
            r.len()
        );
        assert!(format!("{r}").lines().count() >= 5);
    }
}
