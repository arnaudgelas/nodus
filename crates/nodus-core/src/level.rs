//! D-15'/D-16' (Stage 1): **immutable levels per relation**, and the Rust merge-join that
//! compacts them. `docs/design/06-concurrency-v1.md` §2 is the governing design; this module
//! is the *structure* half of it (the level type, the Rust-side CSR a commit builds, and the
//! k-way merge). Policy -- when to merge -- lives in `relation.rs`
//! (`WorkingStructuralRelation::publish`) and is, at Stage 1, "compact after every commit".
//!
//! 1. A [`Level`] is complete, first-class data for the commits it covers. It is not a
//!    "pending changes to a base" structure; there is no privileged base. A level list is a
//!    list of peers, newest first, and the merged level replaces its inputs as a peer.
//! 2. Nothing in this module (or its callers) triggers on a count of pending changes. The
//!    only policy knob is *how many levels* a relation carries after a commit (Stage 1: one).
//! 3. [`merge_levels`] is a **Rust merge-join over sorted CSR rows**. It never calls
//!    GraphBLAS; there is no `eWiseAdd`/`eWiseMult`/`mxm`/accumulate anywhere on this path.
//!    The output is a *new* CSR ([`LevelCsr`]), which becomes a *new* [`Level`] via
//!    [`Level::from_csr`] -- a container load (`PublishedMatrix::from_arena`, O(1) FFI).
//! 4. Nothing is cleared or reused. Input levels are immutable `Arc<Level>`s; they are
//!    freed when their last `Arc` (typically an old reader's `Arc<Snapshot>`) drops.
//! 5. No existing matrix is ever resized. A level is emitted at the relation's capacity at
//!    the moment it is created (`dim`); older, smaller levels remain valid because their
//!    indices are in range of any later, larger dimension.
//!
//! If a change here would need to break one of these, stop and raise it -- do not work
//! around it.

use std::sync::Arc;

use graphblas::container::{CsrArena, PublishedMatrix};

use crate::relation::Result;

/// One immutable level of a relation (D-15'): the edges some set of commits **added** and
/// the edges they **deleted** (tombstones), each a read-only, published, genuinely-`Sync`
/// `PublishedMatrix<bool>` (D-33''/T-019''), plus the commit epoch and the dimension the
/// level was sized to when it was created (D-10' capacity at that moment).
///
/// `tombstones` is an `Option` purely to avoid paying a container load for the overwhelmingly
/// common "no tombstones" case (at Stage 1 every stored level has none, because compaction
/// resolves every deletion at merge and there is never an older level left to shadow);
/// `None` means exactly "an empty tombstone matrix". Semantically this is the design doc's
/// `Level { adds, tombstones (may be empty), epoch, dim }`.
pub struct Level {
    adds: PublishedMatrix<bool>,
    tombstones: Option<PublishedMatrix<bool>>,
    epoch: u64,
    dim: u64,
}

impl std::fmt::Debug for Level {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Level")
            .field("epoch", &self.epoch)
            .field("dim", &self.dim)
            .field("adds_nnz", &self.adds.arena().nvals())
            .field("tombstones_nnz", &self.tombstones.as_ref().map(|t| t.arena().nvals()))
            .finish()
    }
}

impl Level {
    /// The added-edges matrix (`dim x dim`, BOOL, iso).
    pub fn adds(&self) -> &PublishedMatrix<bool> {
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

    /// The dimension this level was sized to at creation.
    pub fn dim(&self) -> u64 {
        self.dim
    }

    /// Number of added edges stored in this level.
    pub fn adds_nnz(&self) -> u64 {
        self.adds.arena().nvals()
    }

    /// Adopt an already-published matrix as a tombstone-free level -- used when a relation
    /// created inside a commit was built through the ordinary owned-`Matrix` path
    /// (`StructuralRelation::publish`), and by tests.
    pub fn from_published(adds: PublishedMatrix<bool>, epoch: u64, dim: u64) -> Self {
        Level {
            adds,
            tombstones: None,
            epoch,
            dim,
        }
    }

    /// Stage 1 of turning a Rust-built [`LevelCsr`] into a [`Level`]: allocate the arena(s)
    /// and `memcpy` the arrays into GraphBLAS-owned memory (`CsrArena::from_csr`). **No
    /// GraphBLAS call**; O(nnz + dim). Deliberately separate from [`Self::from_arenas`] so a
    /// caller can run this *outside* the database-wide guard and only the O(1) load inside it.
    pub fn arenas_from_csr(csr: &LevelCsr) -> Result<LevelArenas> {
        let dim = csr.dim;
        let adds = CsrArena::<bool>::from_csr(dim, dim, &csr.adds_ap, &csr.adds_ai, &[true], true)?;
        let tombstones = if csr.tomb_ai.is_empty() {
            None
        } else {
            Some(CsrArena::<bool>::from_csr(dim, dim, &csr.tomb_ap, &csr.tomb_ai, &[true], true)?)
        };
        Ok(LevelArenas {
            adds,
            tombstones,
            epoch: csr.epoch,
            dim,
        })
    }

    /// Stage 2 of turning a [`LevelCsr`] into a [`Level`]: the **O(1) container load(s)**
    /// (`PublishedMatrix::from_arena`) -- the only GraphBLAS calls on the whole write path.
    /// This is the step a caller wraps in the T-034 database-wide exclusive guard.
    pub fn from_arenas(arenas: LevelArenas) -> Result<Self> {
        let adds = PublishedMatrix::from_arena(arenas.adds)?;
        let tombstones = match arenas.tombstones {
            Some(t) => Some(PublishedMatrix::from_arena(t)?),
            None => None,
        };
        Ok(Level {
            adds,
            tombstones,
            epoch: arenas.epoch,
            dim: arenas.dim,
        })
    }

    /// Both stages at once, for callers that need no exclusion (tests, single-threaded
    /// tooling).
    pub fn from_csr(csr: &LevelCsr) -> Result<Self> {
        Self::from_arenas(Self::arenas_from_csr(csr)?)
    }

    /// Pure-Rust row read of the adds matrix (no FFI): the sorted column indices of row `r`.
    pub fn adds_row(&self, r: u64) -> Vec<u64> {
        RowSource::Arena(self.adds.arena()).row(r)
    }

    /// Pure-Rust membership test on the adds matrix (binary search in row `r`, no FFI).
    pub fn adds_contains(&self, r: u64, c: u64) -> bool {
        RowSource::Arena(self.adds.arena()).row_contains(r, c)
    }

    /// Pure-Rust membership test on the tombstone matrix (no FFI); `false` if none.
    pub fn tombstones_contain(&self, r: u64, c: u64) -> bool {
        match &self.tombstones {
            Some(t) => RowSource::Arena(t.arena()).row_contains(r, c),
            None => false,
        }
    }
}

/// The arenas of a level after [`Level::arenas_from_csr`] and before [`Level::from_arenas`]:
/// Rust-owned, GraphBLAS-allocated CSR arrays with no `GrB_Matrix` over them yet.
pub struct LevelArenas {
    adds: CsrArena<bool>,
    tombstones: Option<CsrArena<bool>>,
    epoch: u64,
    dim: u64,
}

/// A level **before publication**: plain Rust CSR arrays, `dim x dim`, rows sorted, columns
/// strictly increasing within a row. Produced either from one commit's write-set
/// ([`LevelCsr::from_sorted_writes`]) or by [`merge_levels`]. `adds` and `tombs` are
/// disjoint by construction (a pair is added *or* deleted by a level, never both).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LevelCsr {
    /// Square dimension (rows == cols).
    pub dim: u64,
    /// Commit epoch this level belongs to.
    pub epoch: u64,
    /// Row pointers of the adds matrix, `dim + 1` entries.
    pub adds_ap: Vec<u64>,
    /// Column indices of the adds matrix, sorted within each row.
    pub adds_ai: Vec<u64>,
    /// Row pointers of the tombstone matrix, `dim + 1` entries.
    pub tomb_ap: Vec<u64>,
    /// Column indices of the tombstone matrix, sorted within each row.
    pub tomb_ai: Vec<u64>,
}

impl LevelCsr {
    /// Build a level's CSR from one commit's **net** write-set: `writes` must be sorted by
    /// `(row, col)` and hold each pair at most once, with `true` = add, `false` = delete.
    /// O(|writes| + dim) -- the `dim` term is the `Ap` arrays (one `u64` per row), a memset-
    /// speed pass, stated plainly rather than hidden: a sparse CSR's row pointer array is
    /// sized to the dimension, not to the change count. (A hypersparse `Ah` form would make
    /// this O(|writes|); not needed while Stage 1 merges every commit anyway.)
    pub fn from_sorted_writes<'a>(
        dim: u64,
        epoch: u64,
        writes: impl IntoIterator<Item = (&'a (u64, u64), &'a bool)>,
    ) -> Self {
        let mut adds_ap = vec![0u64; dim as usize + 1];
        let mut tomb_ap = vec![0u64; dim as usize + 1];
        let mut adds_ai = Vec::new();
        let mut tomb_ai = Vec::new();
        let mut last: Option<(u64, u64)> = None;
        for (&(r, c), &is_add) in writes {
            debug_assert!(last.is_none_or(|l| l < (r, c)), "writes must be sorted and unique");
            debug_assert!(r < dim && c < dim, "write ({r},{c}) out of range for dim {dim}");
            last = Some((r, c));
            if is_add {
                adds_ap[r as usize + 1] += 1;
                adds_ai.push(c);
            } else {
                tomb_ap[r as usize + 1] += 1;
                tomb_ai.push(c);
            }
        }
        prefix_sum(&mut adds_ap);
        prefix_sum(&mut tomb_ap);
        LevelCsr {
            dim,
            epoch,
            adds_ap,
            adds_ai,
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

    /// Every `(row, col)` add, in order. Test/inspection helper.
    pub fn adds_pairs(&self) -> Vec<(u64, u64)> {
        RowSource::Rust {
            ap: &self.adds_ap,
            ai: &self.adds_ai,
        }
        .pairs(self.dim)
    }

    /// Every `(row, col)` tombstone, in order. Test/inspection helper.
    pub fn tomb_pairs(&self) -> Vec<(u64, u64)> {
        RowSource::Rust {
            ap: &self.tomb_ap,
            ai: &self.tomb_ai,
        }
        .pairs(self.dim)
    }
}

fn prefix_sum(ap: &mut [u64]) {
    for i in 1..ap.len() {
        ap[i] += ap[i - 1];
    }
}

/// Borrowed, read-only, sorted-CSR row access over either a published arena (`Ap`/`Ah`/`Ai`
/// read directly as Rust slices -- D-33'', no FFI) or a Rust-side [`LevelCsr`] array pair.
/// This is the one abstraction [`merge_levels`] reads through, so an input level can be
/// either already published or still Rust-side without the merge caring.
#[derive(Clone, Copy)]
pub enum RowSource<'a> {
    /// A published matrix's arena. Handles both `GxB_SPARSE` (row `r` is vector slot `r`)
    /// and `GxB_HYPERSPARSE` (row `r`'s slot is found by binary search in `Ah`).
    Arena(&'a CsrArena<bool>),
    /// Plain Rust CSR: `ap.len() == dim + 1`.
    Rust {
        /// Row pointers.
        ap: &'a [u64],
        /// Column indices.
        ai: &'a [u64],
    },
}

impl<'a> RowSource<'a> {
    /// An always-empty source, for a level with no tombstones.
    pub const EMPTY: RowSource<'static> = RowSource::Rust { ap: &[], ai: &[] };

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

    /// The sorted column indices of row `r`.
    pub fn row(&self, r: u64) -> Vec<u64> {
        let (s, e) = self.row_range(r);
        (s..e).map(|k| self.col(k)).collect()
    }

    /// Binary search for `c` in row `r`.
    pub fn row_contains(&self, r: u64, c: u64) -> bool {
        let (mut lo, mut hi) = self.row_range(r);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let v = self.col(mid);
            if v == c {
                return true;
            } else if v < c {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        false
    }

    fn pairs(&self, dim: u64) -> Vec<(u64, u64)> {
        let mut out = Vec::new();
        for r in 0..dim {
            let (s, e) = self.row_range(r);
            out.extend((s..e).map(|k| (r, self.col(k))));
        }
        out
    }
}

/// One input to [`merge_levels`]: a level's adds and tombstones as row sources.
#[derive(Clone, Copy)]
pub struct LevelInput<'a> {
    /// The level's added edges.
    pub adds: RowSource<'a>,
    /// The level's deleted edges (may be [`RowSource::EMPTY`]).
    pub tombstones: RowSource<'a>,
}

impl<'a> LevelInput<'a> {
    /// View a published [`Level`] as a merge input.
    pub fn from_level(level: &'a Level) -> Self {
        LevelInput {
            adds: RowSource::Arena(level.adds.arena()),
            tombstones: match &level.tombstones {
                Some(t) => RowSource::Arena(t.arena()),
                None => RowSource::EMPTY,
            },
        }
    }

    /// View a Rust-side [`LevelCsr`] as a merge input.
    pub fn from_csr(csr: &'a LevelCsr) -> Self {
        LevelInput {
            adds: RowSource::Rust {
                ap: &csr.adds_ap,
                ai: &csr.adds_ai,
            },
            tombstones: RowSource::Rust {
                ap: &csr.tomb_ap,
                ai: &csr.tomb_ai,
            },
        }
    }
}

/// **The compaction (D-16'): a k-way Rust merge-join over sorted CSR rows, newest first.**
///
/// `inputs[0]` is the newest level, `inputs[k-1]` the oldest. For every row `r` in
/// `0..dim` and every column `c` mentioned by any input in that row, the **newest level
/// mentioning `(r, c)` decides**: if it mentions it as an add, `(r, c)` is emitted into the
/// output's adds; if as a tombstone, it is dropped from the output's adds -- and, only if
/// `older_levels_remain` (some level older than every input was *not* merged and might
/// still hold the edge), the tombstone itself is carried into the output so it keeps
/// shadowing that older level. With `older_levels_remain == false` (a full compaction, the
/// only case at Stage 1) the output has no tombstones at all.
///
/// Cost: O(Σ nnz(inputs) + k · dim) -- one pass over every input array plus the per-row
/// cursor setup; no hashing, no sorting (inputs are already sorted), no GraphBLAS.
/// The output is a *new* [`LevelCsr`] at `dim` (guardrail 5: inputs are read at whatever
/// dimension they were created with; every index is in range because dimensions only grow).
///
/// `epoch` is stamped on the output (the epoch of the commit performing the merge).
pub fn merge_levels(inputs: &[LevelInput<'_>], dim: u64, epoch: u64, older_levels_remain: bool) -> LevelCsr {
    let k = inputs.len();
    let mut adds_ap = Vec::with_capacity(dim as usize + 1);
    let mut tomb_ap = Vec::with_capacity(dim as usize + 1);
    let mut adds_ai: Vec<u64> = Vec::new();
    let mut tomb_ai: Vec<u64> = Vec::new();
    adds_ap.push(0);
    tomb_ap.push(0);

    // Per-input cursors: (position, end) into adds and tombstones for the current row.
    let mut add_cur: Vec<(usize, usize)> = vec![(0, 0); k];
    let mut tomb_cur: Vec<(usize, usize)> = vec![(0, 0); k];

    for r in 0..dim {
        for (i, input) in inputs.iter().enumerate() {
            add_cur[i] = input.adds.row_range(r);
            tomb_cur[i] = input.tombstones.row_range(r);
        }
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
            let mut decided: Option<bool> = None; // Some(true) = add wins, Some(false) = tombstone wins
            for i in 0..k {
                let (p, e) = add_cur[i];
                if p < e && inputs[i].adds.col(p) == min_c {
                    if decided.is_none() {
                        decided = Some(true);
                    }
                    add_cur[i].0 += 1;
                }
                let (p, e) = tomb_cur[i];
                if p < e && inputs[i].tombstones.col(p) == min_c {
                    if decided.is_none() {
                        decided = Some(false);
                    }
                    tomb_cur[i].0 += 1;
                }
            }
            match decided {
                Some(true) => adds_ai.push(min_c),
                Some(false) => {
                    if older_levels_remain {
                        tomb_ai.push(min_c);
                    }
                }
                None => unreachable!("a pending cursor was found but no level mentioned min_c"),
            }
        }
        adds_ap.push(adds_ai.len() as u64);
        tomb_ap.push(tomb_ai.len() as u64);
    }

    LevelCsr {
        dim,
        epoch,
        adds_ap,
        adds_ai,
        tomb_ap,
        tomb_ai,
    }
}

/// Newest-wins point lookup over a level list (pure Rust, no FFI). Used by the writer's
/// working copy to decide whether a pair is present in the levels it started from; at Stage
/// 1 the list has exactly one level and no tombstones, but the loop is the general rule.
pub fn levels_contain(levels: &[Arc<Level>], r: u64, c: u64) -> bool {
    for level in levels {
        if level.tombstones_contain(r, c) {
            return false;
        }
        if level.adds_contains(r, c) {
            return true;
        }
    }
    false
}

/// Newest-wins row read over a level list (pure Rust, no FFI): the sorted set of columns
/// present in row `r`. Implemented as a one-row [`merge_levels`].
pub fn levels_row(levels: &[Arc<Level>], r: u64) -> Vec<u64> {
    if levels.len() == 1 && levels[0].tombstones.is_none() {
        return levels[0].adds_row(r);
    }
    let inputs: Vec<LevelInput<'_>> = levels.iter().map(|l| LevelInput::from_level(l)).collect();
    // Merge only row `r`: build single-row views by offsetting -- simplest is a tiny
    // dedicated loop reusing the same decision rule.
    let mut cols: Vec<u64> = Vec::new();
    let mut add_cur: Vec<(usize, usize)> = inputs.iter().map(|i| i.adds.row_range(r)).collect();
    let mut tomb_cur: Vec<(usize, usize)> = inputs.iter().map(|i| i.tombstones.row_range(r)).collect();
    loop {
        let mut min_c = u64::MAX;
        let mut any = false;
        for (i, input) in inputs.iter().enumerate() {
            let (p, e) = add_cur[i];
            if p < e {
                any = true;
                min_c = min_c.min(input.adds.col(p));
            }
            let (p, e) = tomb_cur[i];
            if p < e {
                any = true;
                min_c = min_c.min(input.tombstones.col(p));
            }
        }
        if !any {
            break;
        }
        let mut decided: Option<bool> = None;
        for (i, input) in inputs.iter().enumerate() {
            let (p, e) = add_cur[i];
            if p < e && input.adds.col(p) == min_c {
                decided.get_or_insert(true);
                add_cur[i].0 += 1;
            }
            let (p, e) = tomb_cur[i];
            if p < e && input.tombstones.col(p) == min_c {
                decided.get_or_insert(false);
                tomb_cur[i].0 += 1;
            }
        }
        if decided == Some(true) {
            cols.push(min_c);
        }
    }
    cols
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn csr(dim: u64, epoch: u64, adds: &[(u64, u64)], dels: &[(u64, u64)]) -> LevelCsr {
        let mut writes: BTreeMap<(u64, u64), bool> = BTreeMap::new();
        for &p in adds {
            writes.insert(p, true);
        }
        for &p in dels {
            assert!(writes.insert(p, false).is_none(), "test fixture: pair both added and deleted");
        }
        LevelCsr::from_sorted_writes(dim, epoch, writes.iter())
    }

    #[test]
    fn from_sorted_writes_builds_valid_csr() {
        let l = csr(4, 1, &[(0, 1), (0, 3), (2, 0)], &[(1, 1), (3, 2)]);
        assert_eq!(l.adds_ap, vec![0, 2, 2, 3, 3]);
        assert_eq!(l.adds_ai, vec![1, 3, 0]);
        assert_eq!(l.tomb_ap, vec![0, 0, 1, 1, 2]);
        assert_eq!(l.tomb_ai, vec![1, 2]);
        assert_eq!(l.adds_pairs(), vec![(0, 1), (0, 3), (2, 0)]);
        assert_eq!(l.tomb_pairs(), vec![(1, 1), (3, 2)]);
    }

    #[test]
    fn merge_newest_tombstone_shadows_older_add_and_is_dropped_on_full_compaction() {
        let old = csr(4, 1, &[(0, 1), (0, 3), (2, 0), (3, 3)], &[]);
        let new = csr(4, 2, &[(0, 2), (1, 1)], &[(0, 3), (3, 3)]);
        let merged = merge_levels(&[LevelInput::from_csr(&new), LevelInput::from_csr(&old)], 4, 2, false);
        assert_eq!(merged.adds_pairs(), vec![(0, 1), (0, 2), (1, 1), (2, 0)]);
        assert_eq!(merged.tomb_nnz(), 0, "full compaction drops every tombstone");
        assert_eq!(merged.epoch, 2);
    }

    #[test]
    fn merge_keeps_tombstones_while_older_levels_remain() {
        let old = csr(4, 1, &[(0, 1)], &[]);
        let new = csr(4, 2, &[], &[(0, 1), (2, 2)]);
        let merged = merge_levels(&[LevelInput::from_csr(&new), LevelInput::from_csr(&old)], 4, 2, true);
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
            3,
            false,
        );
        assert_eq!(merged.adds_pairs(), vec![(1, 2)]);
    }

    #[test]
    fn merge_grows_dimension_without_touching_inputs() {
        let old = csr(4, 1, &[(3, 3)], &[]);
        let new = csr(8, 2, &[(7, 0)], &[]);
        let merged = merge_levels(&[LevelInput::from_csr(&new), LevelInput::from_csr(&old)], 8, 2, false);
        assert_eq!(merged.dim, 8);
        assert_eq!(merged.adds_ap.len(), 9);
        assert_eq!(merged.adds_pairs(), vec![(3, 3), (7, 0)]);
        // The 4x4 input is untouched (still 4x4).
        assert_eq!(old.adds_ap.len(), 5);
    }

    /// Randomized differential test of the merge alone against a `BTreeMap` "newest wins"
    /// oracle, many levels deep, with heavy deletion -- fixed-seed LCG.
    #[test]
    fn merge_matches_newest_wins_oracle_across_seeds() {
        struct Lcg(u64);
        impl Lcg {
            fn next(&mut self) -> u64 {
                self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                self.0 >> 33
            }
        }
        for seed in 0..60u64 {
            let mut rng = Lcg(0xC0FFEE ^ seed);
            let dim = 8 + (rng.next() % 8);
            let nlevels = 1 + (rng.next() % 5) as usize;
            // Oldest first while generating; the oracle applies them in that order.
            let mut levels: Vec<LevelCsr> = Vec::new();
            let mut oracle: BTreeMap<(u64, u64), bool> = BTreeMap::new();
            for epoch in 0..nlevels as u64 {
                let mut writes: BTreeMap<(u64, u64), bool> = BTreeMap::new();
                let n = rng.next() % 20;
                for _ in 0..n {
                    let p = (rng.next() % dim, rng.next() % dim);
                    let is_add = rng.next().is_multiple_of(2);
                    writes.insert(p, is_add);
                }
                for (&p, &a) in &writes {
                    oracle.insert(p, a);
                }
                levels.push(LevelCsr::from_sorted_writes(dim, epoch, writes.iter()));
            }
            let newest_first: Vec<LevelInput<'_>> = levels.iter().rev().map(LevelInput::from_csr).collect();
            let merged = merge_levels(&newest_first, dim, nlevels as u64, false);
            let expected: Vec<(u64, u64)> = oracle.iter().filter(|(_, &a)| a).map(|(&p, _)| p).collect();
            assert_eq!(merged.adds_pairs(), expected, "seed {seed}");
            assert_eq!(merged.tomb_nnz(), 0, "seed {seed}");

            // With older levels remaining, every winning tombstone must be carried.
            let merged_partial = merge_levels(&newest_first, dim, nlevels as u64, true);
            let expected_tombs: Vec<(u64, u64)> = oracle.iter().filter(|(_, &a)| !a).map(|(&p, _)| p).collect();
            assert_eq!(merged_partial.tomb_pairs(), expected_tombs, "seed {seed}");
            assert_eq!(merged_partial.adds_pairs(), expected, "seed {seed}");
        }
    }
}
