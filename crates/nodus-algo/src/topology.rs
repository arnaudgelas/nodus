//! **The CSR view (T-027/T-029): borrowed, allocation-free, newest-wins row access over a
//! published level list.**
//!
//! `nodus_core::level::levels_row`/`levels_col` already read the levels' `Ap`/`Ai` arrays as
//! plain Rust slices (D-33'', no FFI) -- but they return an owned `Vec<u64>` *per row read*.
//! A BFS frontier of 10⁴ vertices therefore performs 10⁴ heap allocations per hop for
//! topology the caller immediately folds into one buffer. T-085 §7 measured the consequence:
//! BFS-style traversal spends 90 % of its time outside the topology read at one level, and
//! the allocation-plus-`HashSet` half is ~10× the merge itself.
//!
//! This module is the fix, and it is deliberately *outside* `nodus-core`: it does not change
//! a single `nodus-core` read path (another lane owns that crate). It re-derives the same
//! newest-wins merge rule (`level.rs`'s `merge_row`) over the same borrowed arrays, with
//! three differences that are the whole point:
//!
//! 1. **Nothing is allocated per row.** [`CsrView::row_into`] appends into a caller-owned
//!    buffer; [`CsrView::row_slice`] returns a *borrow* of the level's own `Ai` when the
//!    relation is a single tombstone-free level (the `EveryCommit` steady state), so a hop
//!    over such a relation copies no topology at all (T-027's "read the arrays directly").
//! 2. **The level list is decoded once**, not once per row: `Ap`/`Ah`/`Ai` are resolved to
//!    `&[u64]` slices at view-construction time (`IndexArray::as_u64_slice`), so the per-row
//!    cost is slice indexing, not an enum dispatch through `IndexArray::get_u64`.
//! 3. **[`CsrView::expand_rows`] unrolls `(row, nbr)` pairs** for a whole morsel of rows in
//!    one call (T-029), which is the binding-preserving shape `04-query-and-operators.md` §6
//!    asks for and which the set-valued path structurally cannot express.
//!
//! ## Equivalence to `levels_row` / `levels_col`
//!
//! The merge rule below is a transcription of `merge_row` with `older_levels_remain = false`
//! (a read never emits tombstones, only obeys them), specialised to "columns only, no
//! values" -- which is exactly what `levels_row_refs` asks `merge_row` for. `row_into` is
//! therefore expected to agree with `levels_row` **entry for entry, order included**, for
//! every row and every level list; `tests/csr_view_oracle.rs` asserts exactly that over
//! random multi-level, tombstoned, hyper and deleted-vertex shapes. Column reads
//! ([`CsrView::columns`]) run the same merge over each level's D-08 cached transpose, which
//! is what `levels_col` does -- including its "skip a level whose `ncols` cannot contain this
//! column" rule, which falls out here as the transposed level's row range being empty.
//!
//! **Guard discipline (unchanged, and deliberately not reasoned about afresh).**
//! [`CsrView::columns`] calls `Level::transposed(guard)` exactly where `levels_col` calls it,
//! with the same guard object obtained the same way (`Snapshot::guard()`), and holds no lock
//! itself. This module adds no new assumption about that guard's existence or semantics.

use std::sync::Arc;

use graphblas::container::IndexArray;
use nodus_core::level::{Level, LevelValue};

use crate::error::Result;

/// One CSR index array, resolved to a `&[u64]` slice where the arena stores 64-bit indices
/// (which is every array the engine itself builds -- `CsrArena::from_csr` loads `U64`
/// unconditionally, see `docs/memory-model.md` §8.1) and falling back to `IndexArray`'s own
/// width-dispatching accessor otherwise, so a `U32` arena GraphBLAS produced still reads
/// correctly, just without the fast path.
#[derive(Clone, Copy)]
enum Idx<'a> {
    /// The common case: the array is `U64` and can be indexed as a plain slice.
    Wide(&'a [u64]),
    /// A `U32` (or otherwise non-`u64`) array: dispatch per access.
    Narrow(&'a IndexArray),
}

impl<'a> Idx<'a> {
    #[inline]
    fn of(a: &'a IndexArray) -> Self {
        match a.as_u64_slice() {
            Some(s) => Idx::Wide(s),
            None => Idx::Narrow(a),
        }
    }

    #[inline]
    fn get(&self, i: usize) -> u64 {
        match self {
            Idx::Wide(s) => s[i],
            Idx::Narrow(a) => a.get_u64(i),
        }
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            Idx::Wide(s) => s.len(),
            Idx::Narrow(a) => a.len(),
        }
    }

    /// `&self[s..e]` when this array is `U64`; `None` for the narrow fallback.
    #[inline]
    fn slice(&self, s: usize, e: usize) -> Option<&'a [u64]> {
        match self {
            Idx::Wide(w) => Some(&w[s..e]),
            Idx::Narrow(_) => None,
        }
    }
}

/// One matrix's borrowed CSR arrays (a level's adds, or its tombstones).
#[derive(Clone, Copy)]
struct Arrays<'a> {
    ap: Idx<'a>,
    /// `Some` for a `GxB_HYPERSPARSE` arena: the sorted list of present rows.
    ah: Option<Idx<'a>>,
    ai: Idx<'a>,
}

impl<'a> Arrays<'a> {
    fn of<V: LevelValue>(m: &'a graphblas::container::PublishedMatrix<V>) -> Self {
        let arena = m.arena();
        Arrays {
            ap: Idx::of(arena.ap()),
            ah: arena.ah().map(Idx::of),
            ai: Idx::of(arena.ai()),
        }
    }

    /// The `Ai` range `[start, end)` holding row `r`, or `(0, 0)` if the row is absent.
    /// Transcribes `RowSource::row_range` (which is private to `nodus-core`).
    #[inline]
    fn row_range(&self, r: u64) -> (usize, usize) {
        let slot = match &self.ah {
            None => {
                let r = r as usize;
                if r + 1 >= self.ap.len() {
                    return (0, 0);
                }
                r
            }
            Some(ah) => {
                let (mut lo, mut hi) = (0usize, ah.len());
                loop {
                    if lo >= hi {
                        return (0, 0);
                    }
                    let mid = lo + (hi - lo) / 2;
                    let v = ah.get(mid);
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
        (self.ap.get(slot) as usize, self.ap.get(slot + 1) as usize)
    }

    #[inline]
    fn col(&self, k: usize) -> u64 {
        self.ai.get(k)
    }
}

/// One level of the view: its adds, and its tombstones if it has any.
#[derive(Clone, Copy)]
struct LevelView<'a> {
    adds: Arrays<'a>,
    tombstones: Option<Arrays<'a>>,
}

/// A borrowed, read-only, newest-wins CSR view of one relation's level list.
///
/// Construct with [`CsrView::rows`] (forward reads, the levels themselves) or
/// [`CsrView::columns`] (reverse reads, the D-08 cached transposes). The view borrows the
/// levels; it owns only the small `Vec<LevelView>` describing them.
pub struct CsrView<'a> {
    levels: Vec<LevelView<'a>>,
    /// `true` when the view is one tombstone-free level whose `Ai` is a `u64` slice: every
    /// row read is then a sub-slice borrow with no merge and no copy (T-027).
    zero_copy: bool,
    /// The row dimension reads are valid against (the relation's capacity).
    dim: u64,
}

impl<'a> CsrView<'a> {
    fn build(levels: Vec<LevelView<'a>>, dim: u64) -> Self {
        let zero_copy = levels.len() == 1
            && levels[0].tombstones.is_none()
            && matches!(levels[0].adds.ai, Idx::Wide(_))
            && matches!(levels[0].adds.ap, Idx::Wide(_));
        CsrView { levels, zero_copy, dim }
    }

    /// Forward (row) view over `levels`, newest first -- the `levels_row` path.
    pub fn rows<V: LevelValue>(levels: &'a [Arc<Level<V>>], dim: u64) -> Self {
        let views = levels
            .iter()
            .map(|l| LevelView {
                adds: Arrays::of(l.adds()),
                tombstones: l.tombstones().map(Arrays::of),
            })
            .collect();
        Self::build(views, dim)
    }

    /// Reverse (column) view over `levels`, newest first -- the `levels_col`/D-08 path: the
    /// same merge over each level's lazily built, cached transpose.
    ///
    /// **The caller must not hold `guard`** (`Level::transposed`'s own requirement: it takes
    /// `guard.write()` for the O(1) container load of a first build). This is called exactly
    /// where `levels_col` calls it and makes no further assumption about the guard.
    pub fn columns<V: LevelValue>(
        levels: &'a [Arc<Level<V>>],
        dim: u64,
        guard: &std::sync::RwLock<()>,
    ) -> Result<Self> {
        let mut views = Vec::with_capacity(levels.len());
        for l in levels {
            let t = l.transposed(guard).map_err(crate::error::QueryError::from)?;
            views.push(LevelView {
                adds: Arrays::of(t.adds()),
                tombstones: t.tombstones().map(Arrays::of),
            });
        }
        Ok(Self::build(views, dim))
    }

    /// The dimension rows are valid against.
    pub fn dim(&self) -> u64 {
        self.dim
    }

    /// Whether every row read is a borrow of the level's own `Ai` (one tombstone-free,
    /// 64-bit level -- the `CompactionPolicy::EveryCommit` steady state).
    pub fn is_zero_copy(&self) -> bool {
        self.zero_copy
    }

    /// How many levels this view merges.
    pub fn level_count(&self) -> usize {
        self.levels.len()
    }

    /// **T-027, the small-frontier fast path taken to its limit**: row `r` as a borrowed,
    /// already-sorted slice of the level's own `Ai`, with no copy, no merge and no
    /// allocation -- `Some` only for a [`zero_copy`](Self::is_zero_copy) view. Callers that
    /// must handle every shape use [`row_into`](Self::row_into), which takes this path
    /// internally when it applies.
    #[inline]
    pub fn row_slice(&self, r: u64) -> Option<&'a [u64]> {
        if !self.zero_copy {
            return None;
        }
        let (s, e) = self.levels[0].adds.row_range(r);
        self.levels[0].adds.ai.slice(s, e)
    }

    /// The number of entries in row `r` (newest-wins). O(1) for a zero-copy view; otherwise
    /// the merge runs and its output length is counted.
    pub fn degree(&self, r: u64) -> usize {
        if let Some(s) = self.row_slice(r) {
            return s.len();
        }
        let mut buf = Vec::new();
        self.row_into(r, &mut buf);
        buf.len()
    }

    /// **Append row `r`'s newest-wins column indices to `out`, in ascending order, without
    /// allocating.** This is `levels_row(levels, r)` with the `Vec` hoisted out of the call.
    #[inline]
    pub fn row_into(&self, r: u64, out: &mut Vec<u64>) {
        if self.zero_copy {
            let (s, e) = self.levels[0].adds.row_range(r);
            match self.levels[0].adds.ai.slice(s, e) {
                Some(sl) => out.extend_from_slice(sl),
                None => out.extend((s..e).map(|k| self.levels[0].adds.col(k))),
            }
            return;
        }
        if self.levels.len() == 1 && self.levels[0].tombstones.is_none() {
            let (s, e) = self.levels[0].adds.row_range(r);
            out.extend((s..e).map(|k| self.levels[0].adds.col(k)));
            return;
        }
        self.merge_row_into(r, out);
    }

    /// The k-way newest-wins merge of row `r`, a transcription of `nodus_core::level`'s
    /// private `merge_row` with `older_levels_remain = false` and values dropped. Levels are
    /// newest first; for each column the newest level mentioning it decides (tombstone →
    /// absent, add → present).
    fn merge_row_into(&self, r: u64, out: &mut Vec<u64>) {
        let k = self.levels.len();
        // Small k (a level list is 1-6 deep in practice); a stack array avoids an allocation
        // for the cursors, falling back to a Vec only for a pathologically deep list.
        let mut add_cur: SmallCursors = SmallCursors::new(k);
        let mut tomb_cur: SmallCursors = SmallCursors::new(k);
        for (i, lv) in self.levels.iter().enumerate() {
            add_cur.set(i, lv.adds.row_range(r));
            tomb_cur.set(i, lv.tombstones.map_or((0, 0), |t| t.row_range(r)));
        }
        loop {
            let mut min_c = u64::MAX;
            let mut any = false;
            for i in 0..k {
                let (p, e) = add_cur.get(i);
                if p < e {
                    any = true;
                    min_c = min_c.min(self.levels[i].adds.col(p));
                }
                let (p, e) = tomb_cur.get(i);
                if p < e {
                    any = true;
                    // `tomb_cur[i]` is non-empty only when `tombstones` is `Some`.
                    min_c = min_c.min(self.levels[i].tombstones.expect("cursor implies tombstones").col(p));
                }
            }
            if !any {
                break;
            }
            let mut decided: Option<bool> = None; // Some(true) = add wins, Some(false) = tombstone wins
            for i in 0..k {
                let (p, e) = add_cur.get(i);
                if p < e && self.levels[i].adds.col(p) == min_c {
                    if decided.is_none() {
                        decided = Some(true);
                    }
                    add_cur.bump(i);
                }
                let (p, e) = tomb_cur.get(i);
                if p < e {
                    let t = self.levels[i].tombstones.expect("cursor implies tombstones");
                    if t.col(p) == min_c {
                        if decided.is_none() {
                            decided = Some(false);
                        }
                        tomb_cur.bump(i);
                    }
                }
            }
            if decided == Some(true) {
                out.push(min_c);
            }
        }
    }

    /// **T-029 `ExpandRows`, the Rust arm**: unroll `(row, nbr)` pairs for a whole morsel of
    /// rows into `out`, preserving the binding the set algebra loses. `rows` need not be
    /// sorted or distinct; output is grouped by `rows`'s own order, ascending `nbr` within a
    /// row.
    pub fn expand_rows(&self, rows: &[u64], out: &mut Vec<(u64, u64)>) {
        if self.zero_copy {
            for &r in rows {
                let (s, e) = self.levels[0].adds.row_range(r);
                match self.levels[0].adds.ai.slice(s, e) {
                    Some(sl) => out.extend(sl.iter().map(|&c| (r, c))),
                    None => out.extend((s..e).map(|k| (r, self.levels[0].adds.col(k)))),
                }
            }
            return;
        }
        let mut buf: Vec<u64> = Vec::new();
        for &r in rows {
            buf.clear();
            self.row_into(r, &mut buf);
            out.extend(buf.iter().map(|&c| (r, c)));
        }
    }

    /// Total out-degree of `rows` (the exact size [`expand_rows`](Self::expand_rows) will
    /// produce), so a caller can reserve once. O(|rows|) on a zero-copy view.
    pub fn expand_rows_len(&self, rows: &[u64]) -> usize {
        rows.iter().map(|&r| self.degree(r)).sum()
    }
}

/// Per-level `(position, end)` cursors for the merge, inline for the level counts that
/// actually occur (`SizeTiered { fanout: 3, min_levels: 3 }` tops out around six) and
/// spilling to the heap beyond that.
enum SmallCursors {
    Inline([(usize, usize); 8]),
    Spilled(Vec<(usize, usize)>),
}

impl SmallCursors {
    fn new(k: usize) -> Self {
        if k <= 8 {
            SmallCursors::Inline([(0, 0); 8])
        } else {
            SmallCursors::Spilled(vec![(0, 0); k])
        }
    }
    #[inline]
    fn get(&self, i: usize) -> (usize, usize) {
        match self {
            SmallCursors::Inline(a) => a[i],
            SmallCursors::Spilled(v) => v[i],
        }
    }
    #[inline]
    fn set(&mut self, i: usize, v: (usize, usize)) {
        match self {
            SmallCursors::Inline(a) => a[i] = v,
            SmallCursors::Spilled(s) => s[i] = v,
        }
    }
    #[inline]
    fn bump(&mut self, i: usize) {
        match self {
            SmallCursors::Inline(a) => a[i].0 += 1,
            SmallCursors::Spilled(v) => v[i].0 += 1,
        }
    }
}
