//! D-15'/D-16' (Stage 1): **immutable levels per relation**, and the Rust merge-join that
//! compacts them. `docs/design/06-concurrency-v1.md` §2 is the governing design; this module
//! is the *structure* half of it (the level type, the Rust-side CSR a commit builds, the
//! k-way merge, and the transaction-scoped write-set every relation kind's working form
//! wraps). Policy -- when to merge -- is a value, [`CompactionPolicy`], owned by
//! `Database` and applied in [`WorkingLevels::publish`]. The default is
//! [`CompactionPolicy::EveryCommit`] (Stage 1: one level after every commit);
//! [`CompactionPolicy::SizeTiered`] (Stage 2) lets several levels coexist and merges runs of
//! levels of comparable *size* (entries held), with the newest-wins read path
//! ([`levels_contain`]/[`levels_row`]/[`levels_col`]) answering reads across them.
//!
//! 1. A [`Level`] is complete, first-class data for the commits it covers. It is not a
//!    "pending changes to a base" structure; there is no privileged base. A level list is a
//!    list of peers, newest first, and the merged level replaces its inputs as a peer. The
//!    one per-pair map in this module -- `WorkingLevels::writes` -- is a **single
//!    transaction's uncommitted write-set** (see that type's doc comment), consumed once by
//!    [`WorkingLevels::publish`] to build a peer level and then dropped.
//! 2. Nothing in this module (or its callers) triggers on a count of pending changes.
//!    [`CompactionPolicy`] is expressed over the *sizes of the levels a relation holds* (the
//!    entries each peer level stores, compared with each other) and *how many* such levels
//!    are of comparable size -- the LSM size-tiering rule. There is no knob whose meaning is
//!    "how many changes before we fold": a single level, whatever its size, never triggers a
//!    merge by itself (`min_levels >= 2` is enforced).
//! 3. [`merge_levels`] is a **Rust merge-join over sorted CSR rows**. It never calls
//!    GraphBLAS; there is no `eWiseAdd`/`eWiseMult`/`mxm`/accumulate anywhere on this path.
//!    The output is a *new* CSR ([`LevelCsr`]), which becomes a *new* [`Level`] via
//!    [`Level::from_csr`] -- a container load (`PublishedMatrix::from_arena`, O(1) FFI).
//! 4. Nothing is cleared or reused. Input levels are immutable `Arc<Level>`s; they are
//!    freed when their last `Arc` (typically an old reader's `Arc<Snapshot>`) drops.
//! 5. No existing matrix is ever resized. A level is emitted at the relation's capacity at
//!    the moment it is created (`nrows`/`ncols`); older, smaller levels remain valid because
//!    their indices are in range of any later, larger dimension.
//!
//! If a change here would need to break one of these, stop and raise it -- do not work
//! around it.
//!
//! ## Valued levels (the `IdentifiedRelation` extension)
//!
//! A level's `adds` matrix is generic over its **value type** `V: `[`LevelValue`]. For
//! structural relations and hyper-relation roles `V = bool` and the matrix is *iso* (one
//! stored `true`; `Ax` has one element). For an identified relation `V = EdgeIdRaw`
//! (`relation.rs`): each `(s, t)` cell carries the raw `EdgeId` of that pair's
//! **representative** edge, so `Ax` has one element per entry. Tombstones are always BOOL
//! (a deletion has no value). The merge rule is the same for both -- the newest level
//! mentioning `(r, c)` decides -- and, when an add wins, the output carries **that newest
//! level's value**; so a commit that changes a pair's representative (removing the current
//! representative while parallel edges remain, or adding a parallel edge) writes the pair
//! into its level's adds with the new value, and the merge overrides the older value. One
//! merge function (`merge_row`) serves both; there is no forked copy per value type.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};

use graphblas::container::{CsrArena, PublishedMatrix};
use graphblas::{ops, Context, GraphBlasType, Vector};

use crate::relation::Result;

/// The value type a level's `adds` matrix stores. See the module doc comment's "Valued
/// levels" section.
pub trait LevelValue: GraphBlasType + PartialEq + std::fmt::Debug {
    /// Whether every stored entry has the same value, so the matrix is stored *iso* (`Ax`
    /// holds exactly one element). `true` for `bool` (an adjacency/incidence matrix's entries
    /// are all `true`); `false` for a per-entry value such as a representative edge id.
    const ISO: bool;
    /// The one value stored when [`Self::ISO`]. Never called for a non-iso value type.
    fn iso_value() -> Self;
}

impl LevelValue for bool {
    const ISO: bool = true;
    fn iso_value() -> Self {
        true
    }
}

/// One immutable level of a relation (D-15'): the entries some set of commits **added**
/// (with their values) and the entries they **deleted** (tombstones), each a read-only,
/// published, genuinely-`Sync` `PublishedMatrix` (D-33''/T-019''), plus the commit epoch and
/// the dimensions the level was sized to when it was created (D-10' capacity at that
/// moment). Square (`nrows == ncols`, the vertex dimension) for binary relations;
/// `vertices x hyperedges` for a hyper-relation role.
///
/// `tombstones` is an `Option` purely to avoid paying a container load for the common "no
/// tombstones" case (under [`CompactionPolicy::EveryCommit`] every stored level has none,
/// because compaction resolves every deletion at merge and there is never an older level left
/// to shadow; under `SizeTiered` a level carries tombstones exactly while an older level it
/// shadows is still un-merged); `None` means exactly "an empty tombstone matrix". Semantically this is the design doc's
/// `Level { adds, tombstones (may be empty), epoch, dim }`.
pub struct Level<V: LevelValue = bool> {
    adds: PublishedMatrix<V>,
    tombstones: Option<PublishedMatrix<bool>>,
    epoch: u64,
    nrows: u64,
    ncols: u64,
}

impl<V: LevelValue> std::fmt::Debug for Level<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Level")
            .field("epoch", &self.epoch)
            .field("nrows", &self.nrows)
            .field("ncols", &self.ncols)
            .field("adds_nnz", &self.adds.arena().nvals())
            .field("tombstones_nnz", &self.tombstones.as_ref().map(|t| t.arena().nvals()))
            .finish()
    }
}

impl<V: LevelValue> Level<V> {
    /// The added-entries matrix (`nrows x ncols`; iso for `bool`).
    pub fn adds(&self) -> &PublishedMatrix<V> {
        &self.adds
    }

    /// The tombstone matrix, if this level carries any deletions.
    pub fn tombstones(&self) -> Option<&PublishedMatrix<bool>> {
        self.tombstones.as_ref()
    }

    /// The commit epoch this level was produced at.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Row dimension this level was sized to at creation.
    pub fn nrows(&self) -> u64 {
        self.nrows
    }

    /// Column dimension this level was sized to at creation.
    pub fn ncols(&self) -> u64 {
        self.ncols
    }

    /// The square dimension of a binary-relation level (`nrows == ncols`, debug-asserted).
    pub fn dim(&self) -> u64 {
        debug_assert_eq!(self.nrows, self.ncols, "dim() on a non-square level");
        self.nrows
    }

    /// Number of added entries stored in this level.
    pub fn adds_nnz(&self) -> u64 {
        self.adds.arena().nvals()
    }

    /// Number of tombstones stored in this level (0 if none).
    pub fn tomb_nnz(&self) -> u64 {
        self.tombstones.as_ref().map_or(0, |t| t.arena().nvals())
    }

    /// The level's **size**: entries it holds, adds + tombstones. This is what
    /// [`CompactionPolicy::SizeTiered`] compares between levels -- a property of a peer data
    /// structure, not a count of anything pending.
    pub fn size(&self) -> u64 {
        self.adds_nnz() + self.tomb_nnz()
    }

    /// Adopt an already-published matrix as a tombstone-free level (tests and tooling; no
    /// commit path uses this -- every level a commit produces comes from [`Self::from_arenas`]).
    pub fn from_published(adds: PublishedMatrix<V>, epoch: u64, nrows: u64, ncols: u64) -> Self {
        Level {
            adds,
            tombstones: None,
            epoch,
            nrows,
            ncols,
        }
    }

    /// Stage 1 of turning a Rust-built [`LevelCsr`] into a [`Level`]: allocate the arena(s)
    /// and `memcpy` the arrays into GraphBLAS-owned memory (`CsrArena::from_csr`). **No
    /// GraphBLAS call**; O(nnz + nrows). Deliberately separate from [`Self::from_arenas`] so a
    /// caller can run this *outside* the database-wide guard and only the O(1) load inside it.
    pub fn arenas_from_csr(csr: &LevelCsr<V>) -> Result<LevelArenas<V>> {
        let (nrows, ncols) = (csr.nrows, csr.ncols);
        let iso_ax = [V::iso_value()];
        let ax: &[V] = if V::ISO { &iso_ax } else { &csr.adds_ax };
        let adds = CsrArena::<V>::from_csr(nrows, ncols, &csr.adds_ap, &csr.adds_ai, ax, V::ISO)?;
        let tombstones = if csr.tomb_ai.is_empty() {
            None
        } else {
            Some(CsrArena::<bool>::from_csr(nrows, ncols, &csr.tomb_ap, &csr.tomb_ai, &[true], true)?)
        };
        Ok(LevelArenas {
            adds,
            tombstones,
            epoch: csr.epoch,
            nrows,
            ncols,
        })
    }

    /// Stage 2 of turning a [`LevelCsr`] into a [`Level`]: the **O(1) container load(s)**
    /// (`PublishedMatrix::from_arena`) -- the only GraphBLAS calls on the whole write path.
    /// This is the step a caller wraps in the T-034 database-wide exclusive guard.
    pub fn from_arenas(arenas: LevelArenas<V>) -> Result<Self> {
        let adds = PublishedMatrix::from_arena(arenas.adds)?;
        let tombstones = match arenas.tombstones {
            Some(t) => Some(PublishedMatrix::from_arena(t)?),
            None => None,
        };
        Ok(Level {
            adds,
            tombstones,
            epoch: arenas.epoch,
            nrows: arenas.nrows,
            ncols: arenas.ncols,
        })
    }

    /// Both stages at once, for callers that need no exclusion (tests, single-threaded
    /// tooling).
    pub fn from_csr(csr: &LevelCsr<V>) -> Result<Self> {
        Self::from_arenas(Self::arenas_from_csr(csr)?)
    }

    /// Pure-Rust row read of the adds matrix (no FFI): the sorted column indices of row `r`.
    pub fn adds_row(&self, r: u64) -> Vec<u64> {
        RowSource::Arena(self.adds.arena()).row(r)
    }

    /// Pure-Rust membership test on the adds matrix (binary search in row `r`, no FFI).
    pub fn adds_contains(&self, r: u64, c: u64) -> bool {
        RowSource::Arena(self.adds.arena()).row_find(r, c).is_some()
    }

    /// Pure-Rust value read of the adds matrix (no FFI): the stored value at `(r, c)`.
    pub fn adds_value(&self, r: u64, c: u64) -> Option<V> {
        let src = RowSource::Arena(self.adds.arena());
        src.row_find(r, c).map(|k| src.val(k))
    }

    /// Pure-Rust membership test on the tombstone matrix (no FFI); `false` if none.
    pub fn tombstones_contain(&self, r: u64, c: u64) -> bool {
        match &self.tombstones {
            Some(t) => RowSource::Arena(t.arena()).row_find(r, c).is_some(),
            None => false,
        }
    }
}

/// The arenas of a level after [`Level::arenas_from_csr`] and before [`Level::from_arenas`]:
/// Rust-owned, GraphBLAS-allocated CSR arrays with no `GrB_Matrix` over them yet.
pub struct LevelArenas<V: LevelValue> {
    adds: CsrArena<V>,
    tombstones: Option<CsrArena<bool>>,
    epoch: u64,
    nrows: u64,
    ncols: u64,
}

/// A level **before publication**: plain Rust CSR arrays, `nrows x ncols`, rows sorted,
/// columns strictly increasing within a row. Produced either from one commit's write-set
/// ([`LevelCsr::from_sorted_writes`]) or by [`merge_levels`]. `adds` and `tombs` are
/// disjoint by construction (a pair is added *or* deleted by a level, never both).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LevelCsr<V: LevelValue = bool> {
    /// Row dimension.
    pub nrows: u64,
    /// Column dimension.
    pub ncols: u64,
    /// Commit epoch this level belongs to.
    pub epoch: u64,
    /// Row pointers of the adds matrix, `nrows + 1` entries.
    pub adds_ap: Vec<u64>,
    /// Column indices of the adds matrix, sorted within each row.
    pub adds_ai: Vec<u64>,
    /// Values of the adds matrix, one per entry -- **empty when `V::ISO`** (the single iso
    /// value is implied).
    pub adds_ax: Vec<V>,
    /// Row pointers of the tombstone matrix, `nrows + 1` entries.
    pub tomb_ap: Vec<u64>,
    /// Column indices of the tombstone matrix, sorted within each row.
    pub tomb_ai: Vec<u64>,
}

impl<V: LevelValue> LevelCsr<V> {
    /// Build a level's CSR from one commit's **net** write-set: `writes` must be sorted by
    /// `(row, col)` and hold each pair at most once, with `Some(v)` = add with value `v`,
    /// `None` = delete. O(|writes| + nrows) -- the `nrows` term is the `Ap` arrays (one `u64`
    /// per row), a memset-speed pass, stated plainly rather than hidden: a sparse CSR's row
    /// pointer array is sized to the dimension, not to the change count. (A hypersparse `Ah`
    /// form would make this O(|writes|); not needed while Stage 1 merges every commit anyway.)
    pub fn from_sorted_writes(
        nrows: u64,
        ncols: u64,
        epoch: u64,
        writes: impl IntoIterator<Item = ((u64, u64), Option<V>)>,
    ) -> Self {
        let mut adds_ap = vec![0u64; nrows as usize + 1];
        let mut tomb_ap = vec![0u64; nrows as usize + 1];
        let mut adds_ai = Vec::new();
        let mut adds_ax = Vec::new();
        let mut tomb_ai = Vec::new();
        let mut last: Option<(u64, u64)> = None;
        for ((r, c), write) in writes {
            debug_assert!(last.is_none_or(|l| l < (r, c)), "writes must be sorted and unique");
            debug_assert!(r < nrows && c < ncols, "write ({r},{c}) out of range for {nrows}x{ncols}");
            last = Some((r, c));
            match write {
                Some(v) => {
                    adds_ap[r as usize + 1] += 1;
                    adds_ai.push(c);
                    if !V::ISO {
                        adds_ax.push(v);
                    }
                }
                None => {
                    tomb_ap[r as usize + 1] += 1;
                    tomb_ai.push(c);
                }
            }
        }
        prefix_sum(&mut adds_ap);
        prefix_sum(&mut tomb_ap);
        LevelCsr {
            nrows,
            ncols,
            epoch,
            adds_ap,
            adds_ai,
            adds_ax,
            tomb_ap,
            tomb_ai,
        }
    }

    /// Number of added entries.
    pub fn adds_nnz(&self) -> usize {
        self.adds_ai.len()
    }

    /// Number of tombstones.
    pub fn tomb_nnz(&self) -> usize {
        self.tomb_ai.len()
    }

    /// Entries held (adds + tombstones), the same measure as [`Level::size`].
    pub fn size(&self) -> u64 {
        (self.adds_ai.len() + self.tomb_ai.len()) as u64
    }

    fn adds_source(&self) -> RowSource<'_, V> {
        RowSource::Rust {
            ap: &self.adds_ap,
            ai: &self.adds_ai,
            ax: &self.adds_ax,
        }
    }

    fn tomb_source(&self) -> RowSource<'_, bool> {
        RowSource::Rust {
            ap: &self.tomb_ap,
            ai: &self.tomb_ai,
            ax: &[],
        }
    }

    /// Every `(row, col)` add, in order. Test/inspection helper.
    pub fn adds_pairs(&self) -> Vec<(u64, u64)> {
        self.adds_source().pairs(self.nrows)
    }

    /// Every `(row, col, value)` add, in order. Test/inspection helper.
    pub fn adds_entries(&self) -> Vec<(u64, u64, V)> {
        let src = self.adds_source();
        let mut out = Vec::with_capacity(self.adds_ai.len());
        for r in 0..self.nrows {
            let (s, e) = src.row_range(r);
            out.extend((s..e).map(|k| (r, src.col(k), src.val(k))));
        }
        out
    }

    /// Every `(row, col)` tombstone, in order. Test/inspection helper.
    pub fn tomb_pairs(&self) -> Vec<(u64, u64)> {
        self.tomb_source().pairs(self.nrows)
    }
}

fn prefix_sum(ap: &mut [u64]) {
    for i in 1..ap.len() {
        ap[i] += ap[i - 1];
    }
}

/// Borrowed, read-only, sorted-CSR row access over either a published arena (`Ap`/`Ah`/`Ai`/
/// `Ax` read directly as Rust slices -- D-33'', no FFI) or a Rust-side [`LevelCsr`] array
/// triple. This is the one abstraction [`merge_levels`] reads through, so an input level can
/// be either already published or still Rust-side without the merge caring.
#[derive(Clone, Copy)]
pub enum RowSource<'a, V: LevelValue = bool> {
    /// A published matrix's arena. Handles both `GxB_SPARSE` (row `r` is vector slot `r`)
    /// and `GxB_HYPERSPARSE` (row `r`'s slot is found by binary search in `Ah`), and both
    /// iso and per-entry `Ax`.
    Arena(&'a CsrArena<V>),
    /// Plain Rust CSR: `ap.len() == nrows + 1`; `ax` empty when `V::ISO`.
    Rust {
        /// Row pointers.
        ap: &'a [u64],
        /// Column indices.
        ai: &'a [u64],
        /// Values (empty if iso).
        ax: &'a [V],
    },
}

impl<'a, V: LevelValue> RowSource<'a, V> {
    /// An always-empty source, for a level with no tombstones.
    pub const EMPTY: RowSource<'static, V> = RowSource::Rust {
        ap: &[],
        ai: &[],
        ax: &[],
    };

    /// `Ai` range `[start, end)` holding row `r`'s columns; `(0, 0)` if the row is absent.
    fn row_range(&self, r: u64) -> (usize, usize) {
        match self {
            RowSource::Rust { ap, .. } => {
                let r = r as usize;
                if r + 1 >= ap.len() {
                    return (0, 0);
                }
                (ap[r] as usize, ap[r + 1] as usize)
            }
            RowSource::Arena(arena) => {
                let ap = arena.ap();
                let slot = match arena.ah() {
                    None => {
                        let r = r as usize;
                        if r + 1 >= ap.len() {
                            return (0, 0);
                        }
                        r
                    }
                    Some(ah) => {
                        // Binary search `r` in the sorted present-vector list.
                        let (mut lo, mut hi) = (0usize, ah.len());
                        loop {
                            if lo >= hi {
                                return (0, 0);
                            }
                            let mid = lo + (hi - lo) / 2;
                            let v = ah.get_u64(mid);
                            if v == r {
                                break mid;
                            } else if v < r {
                                lo = mid + 1;
                            } else {
                                hi = mid;
                            }
                        }
                    }
                };
                (ap.get_u64(slot) as usize, ap.get_u64(slot + 1) as usize)
            }
        }
    }

    #[inline]
    fn col(&self, k: usize) -> u64 {
        match self {
            RowSource::Rust { ai, .. } => ai[k],
            RowSource::Arena(arena) => arena.ai().get_u64(k),
        }
    }

    /// The value stored at `Ai` position `k`.
    #[inline]
    fn val(&self, k: usize) -> V {
        match self {
            RowSource::Rust { ax, .. } => {
                if V::ISO {
                    V::iso_value()
                } else {
                    ax[k]
                }
            }
            RowSource::Arena(arena) => {
                let ax = arena.ax();
                if arena.is_iso() {
                    ax[0]
                } else {
                    ax[k]
                }
            }
        }
    }

    /// The sorted column indices of row `r`.
    pub fn row(&self, r: u64) -> Vec<u64> {
        let (s, e) = self.row_range(r);
        (s..e).map(|k| self.col(k)).collect()
    }

    /// Binary search for `c` in row `r`: its `Ai` position if present.
    fn row_find(&self, r: u64, c: u64) -> Option<usize> {
        let (mut lo, mut hi) = self.row_range(r);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let v = self.col(mid);
            if v == c {
                return Some(mid);
            } else if v < c {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        None
    }

    /// Binary search for `c` in row `r`.
    pub fn row_contains(&self, r: u64, c: u64) -> bool {
        self.row_find(r, c).is_some()
    }

    fn pairs(&self, nrows: u64) -> Vec<(u64, u64)> {
        let mut out = Vec::new();
        for r in 0..nrows {
            let (s, e) = self.row_range(r);
            out.extend((s..e).map(|k| (r, self.col(k))));
        }
        out
    }
}

/// One input to [`merge_levels`]: a level's adds and tombstones as row sources.
#[derive(Clone, Copy)]
pub struct LevelInput<'a, V: LevelValue = bool> {
    /// The level's added entries.
    pub adds: RowSource<'a, V>,
    /// The level's deleted entries (may be [`RowSource::EMPTY`]).
    pub tombstones: RowSource<'a, bool>,
}

impl<'a, V: LevelValue> LevelInput<'a, V> {
    /// View a published [`Level`] as a merge input.
    pub fn from_level(level: &'a Level<V>) -> Self {
        LevelInput {
            adds: RowSource::Arena(level.adds.arena()),
            tombstones: match &level.tombstones {
                Some(t) => RowSource::Arena(t.arena()),
                None => RowSource::EMPTY,
            },
        }
    }

    /// View a Rust-side [`LevelCsr`] as a merge input.
    pub fn from_csr(csr: &'a LevelCsr<V>) -> Self {
        LevelInput {
            adds: csr.adds_source(),
            tombstones: csr.tomb_source(),
        }
    }
}

/// **The compaction rule for one row, shared by every merge in this module** (D-16'):
/// a k-way merge-join over the sorted columns of row `r` in every input, newest first.
///
/// For every column `c` mentioned by any input in row `r`, the **newest level mentioning
/// `(r, c)` decides**: if it mentions it as an add, `c` is emitted into `adds_ai` (and, for a
/// non-iso value type, *that level's* value into `adds_ax`); if as a tombstone, it is dropped
/// from the adds -- and, only if `older_levels_remain` (some level older than every input was
/// *not* merged and might still hold the entry), the tombstone itself is emitted into
/// `tomb_ai` so it keeps shadowing that older level. `add_cur`/`tomb_cur` are per-input
/// `(position, end)` cursors, positioned by the caller at row `r`. No hashing, no sorting
/// (inputs are already sorted), no GraphBLAS.
fn merge_row<V: LevelValue>(
    inputs: &[LevelInput<'_, V>],
    add_cur: &mut [(usize, usize)],
    tomb_cur: &mut [(usize, usize)],
    older_levels_remain: bool,
    adds_ai: &mut Vec<u64>,
    adds_ax: &mut Vec<V>,
    tomb_ai: &mut Vec<u64>,
) {
    let k = inputs.len();
    loop {
        // Smallest column still pending in any cursor of this row.
        let mut min_c = u64::MAX;
        let mut any = false;
        for i in 0..k {
            let (p, e) = add_cur[i];
            if p < e {
                any = true;
                min_c = min_c.min(inputs[i].adds.col(p));
            }
            let (p, e) = tomb_cur[i];
            if p < e {
                any = true;
                min_c = min_c.min(inputs[i].tombstones.col(p));
            }
        }
        if !any {
            break;
        }
        // Newest level mentioning (r, min_c) decides; advance every cursor sitting on it.
        // `Some(Some(k))` = an add at `Ai` position `k` of input `i` wins; `Some(None)` = a
        // tombstone wins.
        let mut decided: Option<Option<(usize, usize)>> = None;
        for i in 0..k {
            let (p, e) = add_cur[i];
            if p < e && inputs[i].adds.col(p) == min_c {
                if decided.is_none() {
                    decided = Some(Some((i, p)));
                }
                add_cur[i].0 += 1;
            }
            let (p, e) = tomb_cur[i];
            if p < e && inputs[i].tombstones.col(p) == min_c {
                if decided.is_none() {
                    decided = Some(None);
                }
                tomb_cur[i].0 += 1;
            }
        }
        match decided {
            Some(Some((i, p))) => {
                adds_ai.push(min_c);
                if !V::ISO {
                    adds_ax.push(inputs[i].adds.val(p));
                }
            }
            Some(None) => {
                if older_levels_remain {
                    tomb_ai.push(min_c);
                }
            }
            None => unreachable!("a pending cursor was found but no level mentioned min_c"),
        }
    }
}

/// **The compaction (D-16'): a k-way Rust merge-join over sorted CSR rows, newest first.**
///
/// `inputs[0]` is the newest level, `inputs[k-1]` the oldest. Every row `0..nrows` is merged
/// by `merge_row` (the one copy of the decision rule). With `older_levels_remain == false`
/// (a full compaction, the only case at Stage 1) the output has no tombstones at all.
///
/// Cost: O(Σ nnz(inputs) + k · nrows) -- one pass over every input array plus the per-row
/// cursor setup. The output is a *new* [`LevelCsr`] at `nrows x ncols` (guardrail 5: inputs
/// are read at whatever dimensions they were created with; every index is in range because
/// dimensions only grow). `epoch` is stamped on the output (the epoch of the commit
/// performing the merge).
pub fn merge_levels<V: LevelValue>(
    inputs: &[LevelInput<'_, V>],
    nrows: u64,
    ncols: u64,
    epoch: u64,
    older_levels_remain: bool,
) -> LevelCsr<V> {
    let k = inputs.len();
    let mut adds_ap = Vec::with_capacity(nrows as usize + 1);
    let mut tomb_ap = Vec::with_capacity(nrows as usize + 1);
    let mut adds_ai: Vec<u64> = Vec::new();
    let mut adds_ax: Vec<V> = Vec::new();
    let mut tomb_ai: Vec<u64> = Vec::new();
    adds_ap.push(0);
    tomb_ap.push(0);

    let mut add_cur: Vec<(usize, usize)> = vec![(0, 0); k];
    let mut tomb_cur: Vec<(usize, usize)> = vec![(0, 0); k];

    for r in 0..nrows {
        for (i, input) in inputs.iter().enumerate() {
            add_cur[i] = input.adds.row_range(r);
            tomb_cur[i] = input.tombstones.row_range(r);
        }
        merge_row(
            inputs,
            &mut add_cur,
            &mut tomb_cur,
            older_levels_remain,
            &mut adds_ai,
            &mut adds_ax,
            &mut tomb_ai,
        );
        adds_ap.push(adds_ai.len() as u64);
        tomb_ap.push(tomb_ai.len() as u64);
    }

    LevelCsr {
        nrows,
        ncols,
        epoch,
        adds_ap,
        adds_ai,
        adds_ax,
        tomb_ap,
        tomb_ai,
    }
}

/// Newest-wins point lookup over a level list (pure Rust, no FFI): probe newest -> oldest,
/// the first level mentioning `(r, c)` decides (tombstone -> absent, add -> present).
pub fn levels_contain<V: LevelValue>(levels: &[Arc<Level<V>>], r: u64, c: u64) -> bool {
    levels_value(levels, r, c).is_some()
}

/// Newest-wins value lookup over a level list (pure Rust, no FFI): the value stored at
/// `(r, c)` by the newest level that adds it, unless a newer level tombstones it.
pub fn levels_value<V: LevelValue>(levels: &[Arc<Level<V>>], r: u64, c: u64) -> Option<V> {
    for level in levels {
        if level.tombstones_contain(r, c) {
            return None;
        }
        if let Some(v) = level.adds_value(r, c) {
            return Some(v);
        }
    }
    None
}

/// Newest-wins row read over a level list (pure Rust, no FFI): the sorted set of columns
/// present in row `r`. A one-row `merge_row`.
pub fn levels_row<V: LevelValue>(levels: &[Arc<Level<V>>], r: u64) -> Vec<u64> {
    if levels.len() == 1 && levels[0].tombstones.is_none() {
        return levels[0].adds_row(r);
    }
    let inputs: Vec<LevelInput<'_, V>> = levels.iter().map(|l| LevelInput::from_level(l)).collect();
    let mut add_cur: Vec<(usize, usize)> = inputs.iter().map(|i| i.adds.row_range(r)).collect();
    let mut tomb_cur: Vec<(usize, usize)> = inputs.iter().map(|i| i.tombstones.row_range(r)).collect();
    let mut cols = Vec::new();
    let mut vals = Vec::new();
    let mut tombs = Vec::new();
    merge_row(&inputs, &mut add_cur, &mut tomb_cur, false, &mut cols, &mut vals, &mut tombs);
    cols
}

/// Newest-wins **column** read over a `bool` level list: the sorted set of rows present in
/// column `c`. Levels are read newest -> oldest, each by one-hot `mxv` on its adds and (if
/// any) its tombstones under the shared `guard` (the caller must *not* already hold it);
/// a row decided by a newer level -- as an add or as a tombstone -- is not revisited by an
/// older one (the *decided* set), so an older add shadowed by a newer tombstone is excluded.
/// This is the column-direction counterpart of [`levels_row`]; GraphBLAS has no cheap
/// column read off a row-major arena, so the per-level read is the `mxv` every published
/// column read already used.
pub fn levels_col(levels: &[Arc<Level<bool>>], c: u64, guard: &RwLock<()>) -> Result<Vec<u64>> {
    let mut rows: BTreeSet<u64> = BTreeSet::new();
    if levels.is_empty() {
        return Ok(Vec::new());
    }
    let _read_guard = guard.read().expect("relation guard poisoned");
    if levels.len() == 1 && levels[0].tombstones.is_none() {
        let level = &levels[0];
        if c >= level.ncols() {
            return Ok(Vec::new());
        }
        return published_column(level.adds(), level.nrows(), level.ncols(), c);
    }
    let mut decided: BTreeSet<u64> = BTreeSet::new();
    for level in levels {
        if c >= level.ncols() {
            continue;
        }
        let adds = published_column(level.adds(), level.nrows(), level.ncols(), c)?;
        let tombs = match level.tombstones() {
            Some(t) => published_column(t, level.nrows(), level.ncols(), c)?,
            None => Vec::new(),
        };
        for r in tombs {
            decided.insert(r);
        }
        for r in adds {
            if decided.insert(r) {
                rows.insert(r);
            }
        }
    }
    Ok(rows.into_iter().collect())
}

/// Newest-wins merged view of a whole level list as sorted `(row, col)` pairs (pure Rust):
/// a full compaction (`older_levels_remain = false`) run into a Rust CSR and read back. For
/// one tombstone-free level this is a plain walk of its arena. Used where a *complete* image
/// of the relation is needed -- the checkpoint writer (a checkpoint is a full compaction)
/// and read-side operators that need one matrix (`nodus-algo`'s matrix-form co-membership).
pub fn levels_entries<V: LevelValue>(levels: &[Arc<Level<V>>], nrows: u64, ncols: u64) -> Vec<(u64, u64)> {
    if levels.len() == 1 && levels[0].tombstones.is_none() {
        return RowSource::Arena(levels[0].adds.arena()).pairs(levels[0].nrows);
    }
    let inputs: Vec<LevelInput<'_, V>> = levels.iter().map(|l| LevelInput::from_level(l)).collect();
    merge_levels(&inputs, nrows, ncols, 0, false).adds_pairs()
}

/// **When to compact (D-16')** -- the one policy value in the engine, owned by
/// [`crate::snapshot::Database`] and applied to every level list a commit publishes
/// ([`WorkingLevels::publish`]). Compaction itself is always the same operation,
/// [`merge_levels`]: a Rust merge-join producing a *new* peer level that replaces its inputs
/// (which drop when unreferenced). The policy only decides **which run of adjacent levels**,
/// if any, to merge after a commit has built its new level.
///
/// **Guardrail 2 ():** the policy is expressed over *the sizes of the
/// levels a relation holds* -- [`Level::size`], the entries a peer level stores -- compared
/// with each other, and over *how many* levels are of comparable size. It is the LSM
/// size-tiering rule (O'Neil et al. 1996; Bigtable; RocksDB "universal" compaction). There is
/// no parameter whose meaning is "how many changes before we fold": a level never triggers a
/// merge on its own size (`min_levels >= 2` is enforced), and no field here is compared
/// against a change count. The design doc also names a reader-drain trigger (`Arc` refcount);
/// it is not implemented here and would be a third variant, not a change to these two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompactionPolicy {
    /// Merge every level into one after every commit -- Stage 1 behaviour, the default. A
    /// relation always holds exactly one tombstone-free level; commit cost is O(nnz) of the
    /// touched relations (the merge), readers are blocked only for the O(1) container load.
    #[default]
    EveryCommit,
    /// LSM size-tiering: after a commit has added its level, any **run of `>= min_levels`
    /// adjacent levels whose sizes lie within a `fanout`x band of each other** (largest `<=
    /// fanout x smallest`, the smallest clamped to 1) is merged into one level; the check
    /// repeats on the result until no run qualifies (a merged run may itself now band with
    /// its older neighbour -- the cascade that keeps the level count logarithmic in the
    /// relation size). A run that does not reach the oldest level is a *partial* compaction:
    /// its tombstones are kept (`older_levels_remain = true`), because the levels below it
    /// may still hold the entries they shadow. Commit cost is O(changes) most of the time and
    /// O(size of the merged run) when a merge fires -- amortised O(changes) per commit.
    ///
    /// `fanout >= 1` and `min_levels >= 2` (see [`Self::size_tiered`]). Small `fanout` and
    /// large `min_levels` mean more levels coexist (narrow bands, long runs required);
    /// `SizeTiered { fanout: 1, min_levels: 2 }` merges only exactly-equal-sized neighbours.
    SizeTiered {
        /// The size band: levels whose sizes differ by at most this factor are "comparable".
        fanout: u64,
        /// How many comparable adjacent levels must coexist before they are merged. At least 2.
        min_levels: usize,
    },
}

impl CompactionPolicy {
    /// A validated [`CompactionPolicy::SizeTiered`]. Panics if `fanout < 1` or
    /// `min_levels < 2` -- a `min_levels` of 1 would let a level's own size decide a merge,
    /// which is exactly the shape guardrail 2 forbids.
    pub fn size_tiered(fanout: u64, min_levels: usize) -> Self {
        assert!(fanout >= 1, "SizeTiered: fanout must be >= 1");
        assert!(min_levels >= 2, "SizeTiered: min_levels must be >= 2 (a level never triggers a merge by itself)");
        CompactionPolicy::SizeTiered { fanout, min_levels }
    }

    /// Given the sizes of a relation's levels, **newest first**, the index range of the run
    /// to merge next, or `None` if the list is stable under this policy. Pure function of the
    /// sizes; the caller loops until `None` (see [`WorkingLevels::publish`]).
    pub fn next_merge(&self, sizes: &[u64]) -> Option<std::ops::Range<usize>> {
        match *self {
            CompactionPolicy::EveryCommit => (sizes.len() >= 2).then_some(0..sizes.len()),
            CompactionPolicy::SizeTiered { fanout, min_levels } => {
                let min_levels = min_levels.max(2);
                for i in 0..sizes.len() {
                    let (mut lo, mut hi) = (sizes[i], sizes[i]);
                    let mut j = i + 1;
                    while j < sizes.len() {
                        let (nlo, nhi) = (lo.min(sizes[j]), hi.max(sizes[j]));
                        if nhi > fanout.saturating_mul(nlo.max(1)) {
                            break;
                        }
                        lo = nlo;
                        hi = nhi;
                        j += 1;
                    }
                    if j - i >= min_levels {
                        return Some(i..j);
                    }
                }
                None
            }
        }
    }
}

/// A level on its way through [`WorkingLevels::publish`]: either still a Rust CSR (this
/// commit's incoming level, or a merge output not yet container-loaded) or an already
/// published, `Arc`-shared base level.
enum Pending<V: LevelValue> {
    Csr(LevelCsr<V>),
    Published(Arc<Level<V>>),
}

impl<V: LevelValue> Pending<V> {
    fn size(&self) -> u64 {
        match self {
            Pending::Csr(c) => c.size(),
            Pending::Published(l) => l.size(),
        }
    }

    fn input(&self) -> LevelInput<'_, V> {
        match self {
            Pending::Csr(c) => LevelInput::from_csr(c),
            Pending::Published(l) => LevelInput::from_level(l),
        }
    }
}

/// Where a commit's time went, per `Database::commit` (informational; the timing tests
/// report these). `guarded` is time spent holding the database-wide exclusive guard --
/// i.e. time during which every reader's GraphBLAS-backed accessor is blocked -- and at
/// Stage 1 covers only O(1) container loads. `unguarded` is the Rust-side CSR build +
/// merge + copy. Neither includes the caller's mutation closure.
#[derive(Debug, Default, Clone, Copy)]
pub struct CommitStats {
    /// Wall time holding the exclusive guard, summed over every level list published.
    pub guarded: std::time::Duration,
    /// Wall time in the Rust-side build/merge/copy, outside the guard.
    pub unguarded: std::time::Duration,
    /// Relations (of any kind) republished by merge this commit. A hyper-relation counts
    /// once if any of its roles merged.
    pub relations_merged: u32,
    /// Relations (of any kind) whose base level(s) were reused untouched (no changes). A
    /// hyper-relation counts once if every role was reused.
    pub relations_reused: u32,
    /// Total entries in the merged level(s) produced this commit.
    pub merged_nnz: u64,
    /// Total net adds + deletes this commit recorded across every level list.
    /// Informational only -- **read by no policy** (guardrail 2).
    pub changes: u64,
    /// Merges ([`merge_levels`] runs) performed this commit, across every level list.
    pub compactions: u32,
    /// New levels container-loaded this commit (normally one per touched level list).
    pub levels_loaded: u32,
}

/// **A transaction's write-set over one level list, and the Stage 1 commit path for it.**
/// Every relation kind's working form wraps one of these (one per hyper-relation role):
///
/// - `base`: the published, immutable levels the commit started from (`Arc`-shared with
///   every reader of the snapshot it was built from; read in place, never copied, never
///   modified).
/// - `writes`: **this transaction's net write-set**, a `BTreeMap<(row, col), Option<V>>` --
///   `Some(v)` = "after this commit the entry is present with value `v` (and the base either
///   lacks it or holds a different value)", `None` = "the base holds it and this commit
///   deletes it". Kept *net*: an add of a pair the base already holds with the same value is
///   a no-op (and cancels a pending delete), a delete of a pair the base lacks just cancels a
///   pending add. So the level this produces has disjoint adds and tombstones, every
///   tombstone shadows a real entry, and every add is a real change.
///
/// **Why record ops instead of diffing.** The two candidates were (a) let the closure mutate
/// a dup'd matrix and diff it against the base afterwards, or (b) record what the closure
/// does. (a) costs O(nnz) *twice* (the dup and the diff) and is exactly the O(state) commit
/// Stage 1 exists to remove; (b) is O(changes) by construction: every mutation is one
/// `BTreeMap` insert/remove, and [`Self::publish`] walks the map once, already sorted by
/// `(row, col)`, straight into a CSR. The reads a closure may perform are answered from
/// `writes` first, then from `base` -- row reads by pure-Rust arena lookups (D-33''),
/// column reads (`bool` only) by `mxv` on the base level under the shared guard.
///
/// **What this is not (guardrail 1).** `writes` is a transaction's
/// uncommitted write-set -- the batch every write-ahead-logged database has between "the
/// closure ran" and "the commit published" -- not a matrix, not same-dimension with anything,
/// not accumulated across commits, and never synchronized into a base: it is consumed
/// *once*, by [`Self::publish`], to build a new peer level, and dropped with the working copy.
pub struct WorkingLevels<V: LevelValue = bool> {
    base: Vec<Arc<Level<V>>>,
    writes: BTreeMap<(u64, u64), Option<V>>,
    /// `(col, row)` of every key in `writes`, so column reads are O(log n + answer).
    writes_by_col: BTreeSet<(u64, u64)>,
    nrows: u64,
    ncols: u64,
}

/// What [`WorkingLevels::publish`] produced: the new level list and whether it was merged
/// (a new level) or reused (the base `Arc`s, untouched).
pub struct PublishedLevels<V: LevelValue = bool> {
    /// The level list, newest first (exactly one level under `EveryCommit`).
    pub levels: Vec<Arc<Level<V>>>,
    /// `true` if a merge ran and a new level was loaded; `false` if the base was reused.
    pub merged: bool,
}

impl<V: LevelValue> WorkingLevels<V> {
    /// A working level list with no base at all, at `nrows x ncols` -- the state of a
    /// relation declared inside the current commit.
    pub fn new_empty(nrows: u64, ncols: u64) -> Self {
        WorkingLevels {
            base: Vec::new(),
            writes: BTreeMap::new(),
            writes_by_col: BTreeSet::new(),
            nrows,
            ncols,
        }
    }

    /// A working level list over published `base` levels (O(#levels) `Arc` clones, no
    /// GraphBLAS call, no copy).
    pub fn from_base(base: Vec<Arc<Level<V>>>, nrows: u64, ncols: u64) -> Self {
        WorkingLevels {
            base,
            writes: BTreeMap::new(),
            writes_by_col: BTreeSet::new(),
            nrows,
            ncols,
        }
    }

    /// Row dimension the level this commit produces will have.
    pub fn nrows(&self) -> u64 {
        self.nrows
    }

    /// Column dimension the level this commit produces will have.
    pub fn ncols(&self) -> u64 {
        self.ncols
    }

    /// The base levels (read-only view).
    pub fn base(&self) -> &[Arc<Level<V>>] {
        &self.base
    }

    /// Number of net changes recorded so far (adds + deletes). Informational.
    pub fn pending_writes(&self) -> usize {
        self.writes.len()
    }

    /// Set the dimensions the emitted level will have. **Only numbers**: no matrix is
    /// resized (guardrail 5) -- base levels stay at theirs and remain valid because every
    /// index they hold is below the new dimensions. Dimensions never shrink.
    pub fn set_dims(&mut self, nrows: u64, ncols: u64) {
        debug_assert!(nrows >= self.nrows && ncols >= self.ncols, "dimensions only grow");
        self.nrows = nrows;
        self.ncols = ncols;
    }

    /// The base's value at `(r, c)`, newest-wins (pure Rust).
    pub fn base_value(&self, r: u64, c: u64) -> Option<V> {
        levels_value(&self.base, r, c)
    }

    /// The value at `(r, c)` as of this point in the commit (write-set, then base).
    pub fn current_value(&self, r: u64, c: u64) -> Option<V> {
        match self.writes.get(&(r, c)) {
            Some(w) => *w,
            None => self.base_value(r, c),
        }
    }

    /// Whether `(r, c)` is present as of this point in the commit.
    pub fn contains(&self, r: u64, c: u64) -> bool {
        self.current_value(r, c).is_some()
    }

    /// Record "after this commit, `(r, c)` holds `v`" (net against the base).
    pub fn record_add(&mut self, r: u64, c: u64, v: V) {
        if self.base_value(r, c) == Some(v) {
            // Base already holds exactly this; cancels any pending delete/override.
            if self.writes.remove(&(r, c)).is_some() {
                self.writes_by_col.remove(&(c, r));
            }
        } else {
            self.writes.insert((r, c), Some(v));
            self.writes_by_col.insert((c, r));
        }
    }

    /// Record "after this commit, `(r, c)` is absent" (net against the base).
    pub fn record_delete(&mut self, r: u64, c: u64) {
        if self.base_value(r, c).is_some() {
            self.writes.insert((r, c), None);
            self.writes_by_col.insert((c, r));
        } else if self.writes.remove(&(r, c)).is_some() {
            // Cancels a pending add; base never had it.
            self.writes_by_col.remove(&(c, r));
        }
    }

    /// Row `r` as it stands now: base row (pure-Rust arena read, newest-wins over levels)
    /// with this commit's write-set applied. Sorted.
    pub fn row(&self, r: u64) -> Vec<u64> {
        let mut cols: BTreeSet<u64> = levels_row(&self.base, r).into_iter().collect();
        for (&(_, c), w) in self.writes.range((r, 0)..=(r, u64::MAX)) {
            if w.is_some() {
                cols.insert(c);
            } else {
                cols.remove(&c);
            }
        }
        cols.into_iter().collect()
    }

    /// Apply this commit's write-set for column `c` to a set of base rows.
    fn apply_col_writes(&self, c: u64, rows: &mut BTreeSet<u64>) {
        for &(_, r) in self.writes_by_col.range((c, 0)..=(c, u64::MAX)) {
            match self.writes.get(&(r, c)) {
                Some(Some(_)) => {
                    rows.insert(r);
                }
                Some(None) => {
                    rows.remove(&r);
                }
                None => unreachable!("writes_by_col out of sync with writes"),
            }
        }
    }

    /// **The commit path for one level list**, under `policy`.
    ///
    /// 1. If nothing changed, return the base **as is**: O(1), every base `Arc<Level>` is
    ///    shared with the new snapshot (the design's "old levels are `Arc`-shared; O(#levels)
    ///    pointer copies"). A commit that touches one relation costs the others nothing.
    ///    (Under `EveryCommit` this additionally requires the base to be one level at the
    ///    current dimensions, so an untouched relation whose capacity grew is re-emitted at
    ///    the new dimensions -- Stage 1 behaviour, unchanged.)
    /// 2. Otherwise build this commit's level as a Rust CSR from the write-set
    ///    ([`LevelCsr::from_sorted_writes`], O(changes + nrows)) and put it at the head of the
    ///    list `[incoming] ++ base`.
    /// 3. **Compaction, by policy:** while [`CompactionPolicy::next_merge`] names a run of
    ///    adjacent levels (by their *sizes*), replace that run by [`merge_levels`] of it -- a
    ///    k-way Rust merge-join over the inputs' owned `Ap/Ai/Ax` arrays (`PublishedMatrix::
    ///    arena()`, D-33'', read directly, no FFI) and/or Rust CSRs, newest first, tombstones
    ///    deleting matching entries and newer values overriding older ones -- into a *new*
    ///    CSR at the current dimensions. `older_levels_remain` is `true` iff the run does not
    ///    reach the oldest level (then the run's winning tombstones are carried, because
    ///    they still shadow the un-merged levels below); `false` for a full compaction (no
    ///    tombstones out). Under `EveryCommit` the run is always the whole list, so this is
    ///    exactly Stage 1's "merge with every base level".
    /// 4. Copy every still-Rust CSR in the list (normally exactly one: the incoming level or
    ///    the merge that absorbed it) into GraphBLAS-allocated arenas
    ///    ([`Level::arenas_from_csr`], O(nnz), a `memcpy`). **All of 2-4 runs outside the
    ///    guard.**
    /// 5. Take the database-wide **exclusive** `guard` for **only** [`Level::from_arenas`] --
    ///    the O(1) container load(s) (`PublishedMatrix::from_arena`), the sole GraphBLAS work
    ///    on this path. `stats.guarded` accumulates exactly the time spent holding it.
    /// 6. Return the list, newest first. Base levels that were merged are not freed or
    ///    cleared here: they drop when the last `Arc` referencing them (a reader's old
    ///    `Arc<Snapshot>`, or the previous current snapshot) goes away; base levels not
    ///    merged are returned as the same `Arc`s.
    ///
    /// Not in this method, by design: `eWiseAdd`/`eWiseMult`/`mxm`/any accumulate on an
    /// existing matrix; any resize; any clear; any count-of-changes threshold (the only
    /// numbers the policy sees are the level sizes -- see [`CompactionPolicy`]). Compaction
    /// runs here, on the committing thread; a background compactor is out of scope.
    pub fn publish(
        self,
        epoch: u64,
        guard: &RwLock<()>,
        stats: &mut CommitStats,
        policy: CompactionPolicy,
    ) -> Result<PublishedLevels<V>> {
        if self.writes.is_empty() {
            // Under `SizeTiered` an unchanged list is always reused as is -- including the
            // empty list of a relation declared without entries (it gets its first level
            // from its first real change; a size-0 peer would only distort the size bands).
            // Under `EveryCommit` the Stage 1 rule stands: reuse only a single level at the
            // current dimensions, otherwise re-emit (a relation declared without entries gets
            // one empty level, as it always has).
            let reusable = match policy {
                CompactionPolicy::EveryCommit => {
                    self.base.len() == 1 && self.base[0].nrows == self.nrows && self.base[0].ncols == self.ncols
                }
                CompactionPolicy::SizeTiered { .. } => true,
            };
            if reusable {
                return Ok(PublishedLevels {
                    levels: self.base,
                    merged: false,
                });
            }
        }

        // --- outside the guard: O(changes) CSR build, merges by policy, O(nnz) memcpy ---
        let t0 = std::time::Instant::now();
        let incoming = LevelCsr::from_sorted_writes(
            self.nrows,
            self.ncols,
            epoch,
            self.writes.iter().map(|(&k, &w)| (k, w)),
        );
        stats.changes += incoming.size();
        let mut list: Vec<Pending<V>> = Vec::with_capacity(self.base.len() + 1);
        list.push(Pending::Csr(incoming));
        list.extend(self.base.into_iter().map(Pending::Published));

        loop {
            let sizes: Vec<u64> = list.iter().map(Pending::size).collect();
            let Some(run) = policy.next_merge(&sizes) else {
                break;
            };
            let older_levels_remain = run.end < list.len();
            let merged = {
                let inputs: Vec<LevelInput<'_, V>> = list[run.clone()].iter().map(Pending::input).collect();
                merge_levels(&inputs, self.nrows, self.ncols, epoch, older_levels_remain)
            };
            debug_assert!(older_levels_remain || merged.tomb_nnz() == 0, "full compaction leaves no tombstones");
            stats.compactions += 1;
            stats.merged_nnz += merged.adds_nnz() as u64;
            // The run's inputs are dropped here (Rust CSRs freed; published levels only lose
            // this list's `Arc` -- they live on for any reader still holding them).
            list.splice(run, std::iter::once(Pending::Csr(merged)));
        }

        enum Staged<V: LevelValue> {
            Arenas(Box<LevelArenas<V>>),
            Published(Arc<Level<V>>),
        }
        let mut staged: Vec<Staged<V>> = Vec::with_capacity(list.len());
        for pending in list {
            staged.push(match pending {
                Pending::Csr(csr) => Staged::Arenas(Box::new(Level::arenas_from_csr(&csr)?)),
                Pending::Published(level) => Staged::Published(level),
            });
        }
        stats.unguarded += t0.elapsed();

        // --- inside the guard: the O(1) container load(s), nothing else ---
        let levels = {
            let t1 = std::time::Instant::now();
            let _write_guard = guard.write().expect("relation guard poisoned");
            let mut levels = Vec::with_capacity(staged.len());
            for st in staged {
                levels.push(match st {
                    Staged::Arenas(arenas) => {
                        stats.levels_loaded += 1;
                        Arc::new(Level::from_arenas(*arenas)?)
                    }
                    Staged::Published(level) => level,
                });
            }
            stats.guarded += t1.elapsed();
            levels
        };

        Ok(PublishedLevels { levels, merged: true })
    }
}

impl WorkingLevels<bool> {
    /// Column `c` as it stands now: base column via [`levels_col`] (`mxv` on each base
    /// level's matrices, newest wins, under the shared `guard`), with this commit's write-set
    /// applied. Sorted. `bool` only: the one-hot `mxv` reads a BOOL matrix over
    /// `LOR_LAND_BOOL`.
    pub fn col(&self, c: u64, guard: &RwLock<()>) -> Result<Vec<u64>> {
        let mut rows: BTreeSet<u64> = levels_col(&self.base, c, guard)?.into_iter().collect();
        self.apply_col_writes(c, &mut rows);
        Ok(rows.into_iter().collect())
    }
}

/// Row `r` of a published BOOL matrix, as column indices, via `vxm` with a one-hot vector
/// over the `LOR_LAND_BOOL` semiring. The caller holds the database-wide guard.
pub fn published_row(matrix: &PublishedMatrix<bool>, nrows: u64, ncols: u64, r: u64) -> Result<Vec<u64>> {
    let ctx = Context::new();
    let mut u = Vector::<bool>::new(&ctx, nrows)?;
    u.set_element(r, true)?;
    u.wait()?;
    let mut w = Vector::<bool>::new(&ctx, ncols)?;
    let semiring = ops::Semiring::lor_land_bool(&ctx);
    // w' = u' * A: row r of A.
    ops::vxm_published(&mut w, None, None, semiring, &u, matrix, None)?;
    w.wait()?;
    let (idx, _) = w.extract_tuples()?;
    Ok(idx)
}

/// Column `c` of a published BOOL matrix, as row indices, via `mxv` with a one-hot vector
/// over the `LOR_LAND_BOOL` semiring. The caller holds the database-wide guard.
pub fn published_column(matrix: &PublishedMatrix<bool>, nrows: u64, ncols: u64, c: u64) -> Result<Vec<u64>> {
    let ctx = Context::new();
    let mut u = Vector::<bool>::new(&ctx, ncols)?;
    u.set_element(c, true)?;
    u.wait()?;
    let mut w = Vector::<bool>::new(&ctx, nrows)?;
    let semiring = ops::Semiring::lor_land_bool(&ctx);
    // w = A * u: column c of A.
    ops::mxv_published(&mut w, None, None, semiring, matrix, &u, None)?;
    w.wait()?;
    let (idx, _) = w.extract_tuples()?;
    Ok(idx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn csr(dim: u64, epoch: u64, adds: &[(u64, u64)], dels: &[(u64, u64)]) -> LevelCsr<bool> {
        let mut writes: BTreeMap<(u64, u64), Option<bool>> = BTreeMap::new();
        for &p in adds {
            writes.insert(p, Some(true));
        }
        for &p in dels {
            assert!(writes.insert(p, None).is_none(), "test fixture: pair both added and deleted");
        }
        LevelCsr::from_sorted_writes(dim, dim, epoch, writes)
    }

    #[test]
    fn from_sorted_writes_builds_valid_csr() {
        let l = csr(4, 1, &[(0, 1), (0, 3), (2, 0)], &[(1, 1), (3, 2)]);
        assert_eq!(l.adds_ap, vec![0, 2, 2, 3, 3]);
        assert_eq!(l.adds_ai, vec![1, 3, 0]);
        assert!(l.adds_ax.is_empty(), "bool levels are iso: no per-entry values");
        assert_eq!(l.tomb_ap, vec![0, 0, 1, 1, 2]);
        assert_eq!(l.tomb_ai, vec![1, 2]);
        assert_eq!(l.adds_pairs(), vec![(0, 1), (0, 3), (2, 0)]);
        assert_eq!(l.tomb_pairs(), vec![(1, 1), (3, 2)]);
    }

    #[test]
    fn merge_newest_tombstone_shadows_older_add_and_is_dropped_on_full_compaction() {
        let old = csr(4, 1, &[(0, 1), (0, 3), (2, 0), (3, 3)], &[]);
        let new = csr(4, 2, &[(0, 2), (1, 1)], &[(0, 3), (3, 3)]);
        let merged = merge_levels(&[LevelInput::from_csr(&new), LevelInput::from_csr(&old)], 4, 4, 2, false);
        assert_eq!(merged.adds_pairs(), vec![(0, 1), (0, 2), (1, 1), (2, 0)]);
        assert_eq!(merged.tomb_nnz(), 0, "full compaction drops every tombstone");
        assert_eq!(merged.epoch, 2);
    }

    #[test]
    fn merge_keeps_tombstones_while_older_levels_remain() {
        let old = csr(4, 1, &[(0, 1)], &[]);
        let new = csr(4, 2, &[], &[(0, 1), (2, 2)]);
        let merged = merge_levels(&[LevelInput::from_csr(&new), LevelInput::from_csr(&old)], 4, 4, 2, true);
        assert_eq!(merged.adds_nnz(), 0);
        // Both tombstones survive: (0,1) because an even-older level might hold it, (2,2)
        // likewise -- the merge cannot know, so the standard LSM rule keeps them.
        assert_eq!(merged.tomb_pairs(), vec![(0, 1), (2, 2)]);
    }

    #[test]
    fn merge_newer_add_resurrects_after_older_tombstone() {
        let oldest = csr(4, 1, &[(1, 2)], &[]);
        let mid = csr(4, 2, &[], &[(1, 2)]);
        let newest = csr(4, 3, &[(1, 2)], &[]);
        let merged = merge_levels(
            &[LevelInput::from_csr(&newest), LevelInput::from_csr(&mid), LevelInput::from_csr(&oldest)],
            4,
            4,
            3,
            false,
        );
        assert_eq!(merged.adds_pairs(), vec![(1, 2)]);
    }

    #[test]
    fn merge_grows_dimension_without_touching_inputs() {
        let old = csr(4, 1, &[(3, 3)], &[]);
        let new = csr(8, 2, &[(7, 0)], &[]);
        let merged = merge_levels(&[LevelInput::from_csr(&new), LevelInput::from_csr(&old)], 8, 8, 2, false);
        assert_eq!(merged.nrows, 8);
        assert_eq!(merged.adds_ap.len(), 9);
        assert_eq!(merged.adds_pairs(), vec![(3, 3), (7, 0)]);
        // The 4x4 input is untouched (still 4x4).
        assert_eq!(old.adds_ap.len(), 5);
    }

    #[test]
    fn merge_rectangular_levels_keeps_both_dimensions() {
        // A hyper-relation role: 4 vertices x 6 hyperedges, grown to 8 x 6.
        let mut w: BTreeMap<(u64, u64), Option<bool>> = BTreeMap::new();
        w.insert((1, 5), Some(true));
        w.insert((3, 0), Some(true));
        let old = LevelCsr::from_sorted_writes(4, 6, 1, w);
        let mut w: BTreeMap<(u64, u64), Option<bool>> = BTreeMap::new();
        w.insert((7, 5), Some(true));
        w.insert((3, 0), None);
        let new = LevelCsr::from_sorted_writes(8, 6, 2, w);
        let merged = merge_levels(&[LevelInput::from_csr(&new), LevelInput::from_csr(&old)], 8, 6, 2, false);
        assert_eq!((merged.nrows, merged.ncols), (8, 6));
        assert_eq!(merged.adds_pairs(), vec![(1, 5), (7, 5)]);
    }

    /// A valued level: the newest level's value wins for the winning `(r, c)`, an older
    /// value is overridden, and the output carries one value per entry.
    #[test]
    fn valued_merge_carries_the_newest_value_for_each_winning_pair() {
        use crate::relation::EdgeIdRaw;
        let mut w: BTreeMap<(u64, u64), Option<EdgeIdRaw>> = BTreeMap::new();
        w.insert((0, 1), Some(EdgeIdRaw(10)));
        w.insert((0, 2), Some(EdgeIdRaw(20)));
        w.insert((2, 2), Some(EdgeIdRaw(30)));
        let old = LevelCsr::from_sorted_writes(4, 4, 1, w);
        assert_eq!(old.adds_ax, vec![EdgeIdRaw(10), EdgeIdRaw(20), EdgeIdRaw(30)]);
        let mut w: BTreeMap<(u64, u64), Option<EdgeIdRaw>> = BTreeMap::new();
        w.insert((0, 1), Some(EdgeIdRaw(11))); // representative changed
        w.insert((0, 2), None); // pair deleted
        w.insert((3, 3), Some(EdgeIdRaw(40))); // new pair
        let new = LevelCsr::from_sorted_writes(4, 4, 2, w);
        let merged = merge_levels(&[LevelInput::from_csr(&new), LevelInput::from_csr(&old)], 4, 4, 2, false);
        assert_eq!(
            merged.adds_entries(),
            vec![(0, 1, EdgeIdRaw(11)), (2, 2, EdgeIdRaw(30)), (3, 3, EdgeIdRaw(40))]
        );
        assert_eq!(merged.adds_ax.len(), merged.adds_ai.len());
        // And the same through a real published level (arena `Ax`, non-iso).
        let level = Level::from_csr(&merged).unwrap();
        assert_eq!(level.adds_value(0, 1), Some(EdgeIdRaw(11)));
        assert_eq!(level.adds_value(2, 2), Some(EdgeIdRaw(30)));
        assert_eq!(level.adds_value(0, 2), None);
        assert!(!level.adds().arena().is_iso());
        let again = merge_levels(&[LevelInput::from_level(&level)], 4, 4, 3, false);
        assert_eq!(again.adds_entries(), merged.adds_entries());
    }

    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0 >> 33
        }
    }

    /// Randomized differential test of the merge alone against a `BTreeMap` "newest wins"
    /// oracle, many levels deep, with heavy deletion -- fixed-seed LCG.
    #[test]
    fn merge_matches_newest_wins_oracle_across_seeds() {
        for seed in 0..60u64 {
            let mut rng = Lcg(0xC0FFEE ^ seed);
            let dim = 8 + (rng.next() % 8);
            let nlevels = 1 + (rng.next() % 5) as usize;
            // Oldest first while generating; the oracle applies them in that order.
            let mut levels: Vec<LevelCsr<bool>> = Vec::new();
            let mut oracle: BTreeMap<(u64, u64), bool> = BTreeMap::new();
            for epoch in 0..nlevels as u64 {
                let mut writes: BTreeMap<(u64, u64), Option<bool>> = BTreeMap::new();
                let n = rng.next() % 20;
                for _ in 0..n {
                    let p = (rng.next() % dim, rng.next() % dim);
                    let is_add = rng.next().is_multiple_of(2);
                    writes.insert(p, is_add.then_some(true));
                }
                for (&p, &a) in &writes {
                    oracle.insert(p, a.is_some());
                }
                levels.push(LevelCsr::from_sorted_writes(dim, dim, epoch, writes));
            }
            let newest_first: Vec<LevelInput<'_, bool>> = levels.iter().rev().map(LevelInput::from_csr).collect();
            let merged = merge_levels(&newest_first, dim, dim, nlevels as u64, false);
            let expected: Vec<(u64, u64)> = oracle.iter().filter(|(_, &a)| a).map(|(&p, _)| p).collect();
            assert_eq!(merged.adds_pairs(), expected, "seed {seed}");
            assert_eq!(merged.tomb_nnz(), 0, "seed {seed}");

            // With older levels remaining, every winning tombstone must be carried.
            let merged_partial = merge_levels(&newest_first, dim, dim, nlevels as u64, true);
            let expected_tombs: Vec<(u64, u64)> = oracle.iter().filter(|(_, &a)| !a).map(|(&p, _)| p).collect();
            assert_eq!(merged_partial.tomb_pairs(), expected_tombs, "seed {seed}");
            assert_eq!(merged_partial.adds_pairs(), expected, "seed {seed}");
        }
    }

    /// The valued merge against a `BTreeMap<(r,c), Option<value>>` oracle: the newest
    /// level's value must win, many levels deep, heavy deletion.
    #[test]
    fn valued_merge_matches_newest_wins_oracle_across_seeds() {
        use crate::relation::EdgeIdRaw;
        for seed in 0..60u64 {
            let mut rng = Lcg(0xDEC0DE ^ seed);
            let dim = 6 + (rng.next() % 6);
            let nlevels = 1 + (rng.next() % 5) as usize;
            let mut levels: Vec<LevelCsr<EdgeIdRaw>> = Vec::new();
            let mut oracle: BTreeMap<(u64, u64), Option<EdgeIdRaw>> = BTreeMap::new();
            for epoch in 0..nlevels as u64 {
                let mut writes: BTreeMap<(u64, u64), Option<EdgeIdRaw>> = BTreeMap::new();
                for _ in 0..(rng.next() % 16) {
                    let p = (rng.next() % dim, rng.next() % dim);
                    let w = if rng.next().is_multiple_of(2) { Some(EdgeIdRaw(1 + rng.next() % 1000)) } else { None };
                    writes.insert(p, w);
                }
                for (&p, &w) in &writes {
                    oracle.insert(p, w);
                }
                levels.push(LevelCsr::from_sorted_writes(dim, dim, epoch, writes));
            }
            let newest_first: Vec<LevelInput<'_, EdgeIdRaw>> = levels.iter().rev().map(LevelInput::from_csr).collect();
            let merged = merge_levels(&newest_first, dim, dim, nlevels as u64, false);
            let expected: Vec<(u64, u64, EdgeIdRaw)> =
                oracle.iter().filter_map(|(&(r, c), w)| w.map(|v| (r, c, v))).collect();
            assert_eq!(merged.adds_entries(), expected, "seed {seed}");
            assert_eq!(merged.tomb_nnz(), 0, "seed {seed}");
        }
    }

    // ---- CompactionPolicy (Stage 2): a pure function of level sizes, newest first ----

    #[test]
    fn every_commit_merges_the_whole_list_and_never_a_single_level() {
        let p = CompactionPolicy::EveryCommit;
        assert_eq!(p.next_merge(&[]), None);
        assert_eq!(p.next_merge(&[7]), None, "one level: nothing to merge, whatever its size");
        assert_eq!(p.next_merge(&[1, 100_000]), Some(0..2));
        assert_eq!(p.next_merge(&[3, 3, 3, 3]), Some(0..4));
        assert_eq!(CompactionPolicy::default(), CompactionPolicy::EveryCommit);
    }

    #[test]
    fn size_tiered_merges_only_runs_of_comparable_sizes_of_the_required_length() {
        let p = CompactionPolicy::size_tiered(2, 3);
        assert_eq!(p.next_merge(&[]), None);
        assert_eq!(p.next_merge(&[1]), None, "a level never triggers a merge by itself");
        assert_eq!(p.next_merge(&[1_000_000]), None, "however large");
        assert_eq!(p.next_merge(&[1, 1]), None, "two comparable levels < min_levels");
        assert_eq!(p.next_merge(&[1, 1, 1]), Some(0..3));
        assert_eq!(p.next_merge(&[1, 1, 1, 100]), Some(0..3), "the big old level is out of band and stays");
        assert_eq!(p.next_merge(&[1, 2, 4, 100]), None, "4 > 2 x 1: the run [1, 2] is too short");
        assert_eq!(p.next_merge(&[2, 4, 4, 100]), Some(0..3), "max 4 <= 2 x min 2");
        assert_eq!(p.next_merge(&[0, 0, 1]), Some(0..3), "size 0 is clamped to 1 for the band");
    }

    #[test]
    fn size_tiered_finds_a_qualifying_run_that_does_not_start_at_the_newest_level() {
        let p = CompactionPolicy::size_tiered(2, 3);
        // [8, 4] is a run of two; [4, 2, 2] is a run of three starting at index 1.
        assert_eq!(p.next_merge(&[8, 4, 2, 2]), Some(1..4));
        // A qualifying run hidden behind a large newest level.
        assert_eq!(p.next_merge(&[100, 1, 1, 1]), Some(1..4));
        // Nothing qualifies: alternating sizes never band.
        assert_eq!(p.next_merge(&[1, 10, 1, 10, 1]), None);
    }

    #[test]
    fn size_tiered_cascades_until_stable_when_applied_repeatedly() {
        // Simulate `WorkingLevels::publish`'s loop with sizes only (merged size = sum).
        let p = CompactionPolicy::size_tiered(4, 4);
        let mut sizes = vec![1u64, 1, 1, 1, 4, 4, 4, 16, 64];
        let mut merges = 0;
        while let Some(run) = p.next_merge(&sizes) {
            let merged: u64 = sizes[run.clone()].iter().sum();
            sizes.splice(run, std::iter::once(merged));
            merges += 1;
        }
        // The 1s and 4s are one band (4 <= 4 x 1): the run of seven merges to 16 in one step;
        // [16, 16] is then a run of two (< min_levels): stable. 64 is out of band throughout.
        assert_eq!(sizes, vec![16, 16, 64]);
        assert_eq!(merges, 1);
        // A narrower band does it in two steps.
        let p = CompactionPolicy::size_tiered(2, 4);
        let mut sizes = vec![1u64, 1, 1, 1, 4, 4, 4, 16, 64];
        let mut merges = 0;
        while let Some(run) = p.next_merge(&sizes) {
            let merged: u64 = sizes[run.clone()].iter().sum();
            sizes.splice(run, std::iter::once(merged));
            merges += 1;
        }
        // [1,1,1,1] -> 4 (4 out of band with 1 under x2); then [4,4,4,4] -> 16; [16,16]: stops.
        assert_eq!(sizes, vec![16, 16, 64]);
        assert_eq!(merges, 2);
        assert_eq!(p.next_merge(&sizes), None);
    }

    #[test]
    fn exact_band_merges_only_equal_sizes() {
        let p = CompactionPolicy::size_tiered(1, 2);
        assert_eq!(p.next_merge(&[1, 3]), None);
        assert_eq!(p.next_merge(&[1, 1, 3]), Some(0..2));
        assert_eq!(p.next_merge(&[3, 3]), Some(0..2));
    }

    #[test]
    #[should_panic(expected = "min_levels must be >= 2")]
    fn size_tiered_rejects_min_levels_below_two() {
        let _ = CompactionPolicy::size_tiered(2, 1);
    }

    #[test]
    fn levels_col_and_levels_row_agree_with_the_merge_across_real_published_levels() {
        // Two real published levels: the older adds (0,1),(0,2),(1,2),(2,0); the newer
        // tombstones (0,1),(2,0) and adds (1,0). Newest-wins: {(0,2),(1,0),(1,2)}.
        let older = Arc::new(Level::from_csr(&csr(4, 1, &[(0, 1), (0, 2), (1, 2), (2, 0)], &[])).unwrap());
        let newer = Arc::new(Level::from_csr(&csr(4, 2, &[(1, 0)], &[(0, 1), (2, 0)])).unwrap());
        let levels = vec![newer, older];
        let guard = RwLock::new(());
        assert_eq!(levels_row(&levels, 0), vec![2]);
        assert_eq!(levels_row(&levels, 1), vec![0, 2]);
        assert_eq!(levels_row(&levels, 2), Vec::<u64>::new());
        assert_eq!(levels_col(&levels, 0, &guard).unwrap(), vec![1], "(2,0) shadowed, (1,0) present");
        assert_eq!(levels_col(&levels, 1, &guard).unwrap(), Vec::<u64>::new(), "(0,1) shadowed");
        assert_eq!(levels_col(&levels, 2, &guard).unwrap(), vec![0, 1]);
        assert!(!levels_contain(&levels, 0, 1));
        assert!(levels_contain(&levels, 1, 0));
        assert_eq!(levels_entries(&levels, 4, 4), vec![(0, 2), (1, 0), (1, 2)]);
        // Same answers off a full compaction of the two.
        let inputs: Vec<LevelInput<'_, bool>> = levels.iter().map(|l| LevelInput::from_level(l)).collect();
        let merged = merge_levels(&inputs, 4, 4, 3, false);
        assert_eq!(merged.adds_pairs(), levels_entries(&levels, 4, 4));
        assert_eq!(merged.tomb_nnz(), 0);
    }
}
