//! D-28, genuinely new relative to D-27: a hash join between two row-valued
//! [`crate::query::Query<RowSet>`] results on a shared key column.
//!
//! ## Semantics -- stated exactly
//!
//! A left row and a right row join iff both have a non-null value in their respective key
//! columns and those values compare equal (after discriminant-preserving normalisation -- see
//! [`JoinKey`]). A `Null` key never matches anything, not even another null. [`hash_join`] is
//! the **inner** form (rows with no partner are dropped). [`hash_join_with`] adds the
//! [`JoinKind::Left`], [`JoinKind::Right`] and [`JoinKind::Full`] outer forms: a row with no
//! partner (including a row whose key is null) is still emitted, paired with a *padded* other
//! side -- an [`OuterRow`] whose absent side is `None`, which reads as an all-`None` row
//! ([`OuterRow::left_values`]/[`OuterRow::right_values`] return one `(column, None)` per
//! column of that side).
//!
//! ### Output order (independent of which side was hashed)
//!
//! - `Inner`/`Left`/`Full`: left rows in `left.rows()` order; each left row's matches in
//!   `right.rows()` order; an unmatched left row appears in place with a padded right.
//!   `Full` then appends the unmatched right rows in `right.rows()` order.
//! - `Right`: right rows in `right.rows()` order; each right row's matches in `left.rows()`
//!   order; an unmatched right row appears in place with a padded left.
//!
//! ## Build-side selection
//!
//! The hash table is built from the **smaller** input (ties build the right side, which is the
//! pre-existing behaviour) and the larger one is scanned once, so the table holds
//! `min(|left|, |right|)` entries. When the left side is the one built, matches are discovered
//! in right-row order and are re-sorted into the canonical order above, so the *result* never
//! depends on the choice -- only the memory/time does ([`JoinResult::build_side`] reports it,
//! [`BuildSide`] forces it, and the tests assert identical results either way). This is a
//! one-line size comparison, not a cost-based optimizer.
//!
//! `Value::F64`'s bit pattern is used for key equality (`f64` has no `Eq`/`Hash` of its own)
//! -- this makes `F64` join keys exact-bit-equality, not "close enough" floating comparison,
//! consistent with every other [`crate::ir::Predicate::Eq`] use of `Value` elsewhere in this
//! crate (also exact `PartialEq`).
//!
//! ## Why a real hash join, not a nested loop
//!
//! `O(|left| + |right|)` plus output size, not `O(|left| * |right|)`.

use std::collections::HashMap;

use nodus_core::columns::Value;

use crate::error::{QueryError, Result};
use crate::ir::PlanOp;
use crate::query::{Query, Row, RowSet};

/// A hashable, exact-equality normalisation of [`Value`] for join-key comparison. `Null`
/// deliberately has no variant here -- see [`join_key`], which maps it to `None` (excluded
/// from the join, matching [`crate::ir::Predicate`]'s existing "null matches nothing, not
/// even another null" convention).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum JoinKey {
    Bool(bool),
    I64(i64),
    /// `f64::to_bits()` -- exact bit-pattern equality, not tolerance-based comparison.
    F64Bits(u64),
    String(String),
    Bytes(Vec<u8>),
    Timestamp(i64),
}

fn join_key(value: &Value) -> Option<JoinKey> {
    match value {
        Value::Null => None,
        Value::Bool(b) => Some(JoinKey::Bool(*b)),
        Value::I64(i) => Some(JoinKey::I64(*i)),
        Value::F64(f) => Some(JoinKey::F64Bits(f.to_bits())),
        Value::String(s) => Some(JoinKey::String(s.clone())),
        Value::Bytes(b) => Some(JoinKey::Bytes(b.clone())),
        Value::Timestamp(t) => Some(JoinKey::Timestamp(*t)),
    }
}

/// One joined pair: a matching left row and right row, kept whole (not merged/deduplicated --
/// a caller who wants the key column only once can `.get()` it off either side, since by
/// construction both sides' key values compare equal).
#[derive(Debug, Clone, PartialEq)]
pub struct JoinedRow {
    /// The matching row from the left (`self`) side.
    pub left: Row,
    /// The matching row from the right side.
    pub right: Row,
}

/// Which join form [`hash_join_with`] computes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinKind {
    /// Only matched pairs.
    Inner,
    /// Matched pairs plus every unmatched left row (right side padded).
    Left,
    /// Matched pairs plus every unmatched right row (left side padded).
    Right,
    /// Matched pairs plus every unmatched row from either side.
    Full,
}

/// Which input [`hash_join_with`] builds its hash table from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildSide {
    /// The smaller input; ties build the right side.
    Auto,
    /// Always the left input.
    Left,
    /// Always the right input.
    Right,
}

/// One output row of an outer-capable join: at least one side is `Some`. A `None` side is the
/// padded, all-`None` row.
#[derive(Debug, Clone, PartialEq)]
pub struct OuterRow {
    /// The left row, or `None` if this is an unmatched right row (padded left).
    pub left: Option<Row>,
    /// The right row, or `None` if this is an unmatched left row (padded right).
    pub right: Option<Row>,
}

fn padded(row: &Option<Row>, columns: &[String]) -> Vec<(String, Option<Value>)> {
    match row {
        Some(r) => r.values.clone(),
        None => columns.iter().map(|c| (c.clone(), None)).collect(),
    }
}

impl OuterRow {
    /// The left side's `(column, value)` pairs; all-`None` over `columns` when padded.
    pub fn left_values(&self, columns: &[String]) -> Vec<(String, Option<Value>)> {
        padded(&self.left, columns)
    }

    /// The right side's `(column, value)` pairs; all-`None` over `columns` when padded.
    pub fn right_values(&self, columns: &[String]) -> Vec<(String, Option<Value>)> {
        padded(&self.right, columns)
    }
}

/// The result of [`hash_join`]: the joined rows plus a merged, inspectable plan (the left
/// side's plan, then a [`PlanOp::Join`] step carrying the right side's own plan as its nested
/// operand -- see [`crate::plan::Plan::build`]).
#[derive(Debug, Clone)]
pub struct JoinResult {
    rows: Vec<JoinedRow>,
    plan: Vec<PlanOp>,
    build_side: BuildSide,
}

impl JoinResult {
    /// The joined rows, in left-row-then-matching-right-row order (stable: left rows are
    /// visited in `left.rows()`'s order, and each left row's matches are visited in
    /// `right.rows()`'s order).
    pub fn rows(&self) -> &[JoinedRow] {
        &self.rows
    }

    /// The merged plan: `left`'s plan, then a [`PlanOp::Join`] step recording the
    /// join kind and the right operand's own plan.
    pub fn plan(&self) -> &[PlanOp] {
        &self.plan
    }

    /// The number of joined rows.
    pub fn count(&self) -> usize {
        self.rows.len()
    }

    /// The side the hash table was built from ([`BuildSide::Left`] or [`BuildSide::Right`],
    /// never `Auto`).
    pub fn build_side(&self) -> BuildSide {
        self.build_side
    }
}

/// The result of [`hash_join_with`]: rows of any [`JoinKind`], with padded sides as `None`.
#[derive(Debug, Clone)]
pub struct OuterJoinResult {
    rows: Vec<OuterRow>,
    plan: Vec<PlanOp>,
    left_columns: Vec<String>,
    right_columns: Vec<String>,
    build_side: BuildSide,
}

impl OuterJoinResult {
    /// The output rows, in the order documented at the module level.
    pub fn rows(&self) -> &[OuterRow] {
        &self.rows
    }

    /// The merged plan (same shape as [`JoinResult::plan`]).
    pub fn plan(&self) -> &[PlanOp] {
        &self.plan
    }

    /// The number of output rows.
    pub fn count(&self) -> usize {
        self.rows.len()
    }

    /// The columns of the left input (what a padded left row is all-`None` over).
    pub fn left_columns(&self) -> &[String] {
        &self.left_columns
    }

    /// The columns of the right input.
    pub fn right_columns(&self) -> &[String] {
        &self.right_columns
    }

    /// The side the hash table was built from (never `Auto`).
    pub fn build_side(&self) -> BuildSide {
        self.build_side
    }
}

/// `(pairs, build side used, merged plan)` -- see [`match_pairs`].
type MatchPairs = (Vec<(usize, usize)>, BuildSide, Vec<PlanOp>);

/// Matched `(left index, right index)` pairs in canonical left-driven order
/// (`left` ascending, then `right` ascending), the build side actually used, and the
/// validated plan.
fn match_pairs(
    left: &Query<'_, RowSet>,
    right: &Query<'_, RowSet>,
    left_key: &str,
    right_key: &str,
    kind: JoinKind,
    build: BuildSide,
) -> Result<MatchPairs> {
    if !left.columns().iter().any(|c| c == left_key) {
        return Err(QueryError::UngatheredColumn(left_key.to_string()));
    }
    if !right.columns().iter().any(|c| c == right_key) {
        return Err(QueryError::UngatheredColumn(right_key.to_string()));
    }
    let (lrows, rrows) = (left.rows(), right.rows());
    let build = match build {
        BuildSide::Auto if lrows.len() < rrows.len() => BuildSide::Left,
        BuildSide::Auto => BuildSide::Right,
        forced => forced,
    };

    let mut pairs: Vec<(usize, usize)> = Vec::new();
    match build {
        BuildSide::Right | BuildSide::Auto => {
            let mut buckets: HashMap<JoinKey, Vec<usize>> = HashMap::new();
            for (i, row) in rrows.iter().enumerate() {
                if let Some(key) = row.get(right_key).and_then(join_key) {
                    buckets.entry(key).or_default().push(i);
                }
            }
            for (li, lrow) in lrows.iter().enumerate() {
                let Some(key) = lrow.get(left_key).and_then(join_key) else { continue };
                if let Some(matches) = buckets.get(&key) {
                    pairs.extend(matches.iter().map(|&ri| (li, ri)));
                }
            }
        }
        BuildSide::Left => {
            let mut buckets: HashMap<JoinKey, Vec<usize>> = HashMap::new();
            for (i, row) in lrows.iter().enumerate() {
                if let Some(key) = row.get(left_key).and_then(join_key) {
                    buckets.entry(key).or_default().push(i);
                }
            }
            for (ri, rrow) in rrows.iter().enumerate() {
                let Some(key) = rrow.get(right_key).and_then(join_key) else { continue };
                if let Some(matches) = buckets.get(&key) {
                    pairs.extend(matches.iter().map(|&li| (li, ri)));
                }
            }
            // Discovered right-driven; restore the canonical left-driven order.
            pairs.sort_unstable();
        }
    }

    let mut plan = left.plan().to_vec();
    plan.push(PlanOp::Join {
        kind,
        left_key: left_key.to_string(),
        right_key: right_key.to_string(),
        right_plan: right.plan().to_vec(),
    });
    Ok((pairs, build, plan))
}

/// A real hash join between two already-gathered [`Query<RowSet>`] results, inner-join
/// semantics, on `left_key`/`right_key` (which need not share a name). Both columns must
/// actually have been gathered (or survive an intervening `.project`) on their respective
/// side -- [`QueryError::UngatheredColumn`] otherwise, the same check [`Query::project`]
/// already makes, not a panic or a silently-empty result. Builds from the smaller side; see
/// the module doc. For the outer forms use [`hash_join_with`].
///
/// [`Query::project`]: crate::query::Query::project
pub fn hash_join<'s>(
    left: &Query<'s, RowSet>,
    right: &Query<'s, RowSet>,
    left_key: &str,
    right_key: &str,
) -> Result<JoinResult> {
    hash_join_inner(left, right, left_key, right_key, BuildSide::Auto)
}

/// [`hash_join`] with an explicit [`BuildSide`] (results are identical for every choice; this
/// exists for tests and for callers who know their cardinalities better than a size compare).
pub fn hash_join_inner<'s>(
    left: &Query<'s, RowSet>,
    right: &Query<'s, RowSet>,
    left_key: &str,
    right_key: &str,
    build: BuildSide,
) -> Result<JoinResult> {
    let (pairs, build_side, plan) = match_pairs(left, right, left_key, right_key, JoinKind::Inner, build)?;
    let (l, r) = (left.rows(), right.rows());
    let rows = pairs.into_iter().map(|(li, ri)| JoinedRow { left: l[li].clone(), right: r[ri].clone() }).collect();
    Ok(JoinResult { rows, plan, build_side })
}

/// A hash join of any [`JoinKind`], with an explicit [`BuildSide`]. Unmatched rows of the
/// preserved side(s) are emitted against a padded (all-`None`) other side; see the module doc
/// for the exact output order.
pub fn hash_join_with<'s>(
    left: &Query<'s, RowSet>,
    right: &Query<'s, RowSet>,
    left_key: &str,
    right_key: &str,
    kind: JoinKind,
    build: BuildSide,
) -> Result<OuterJoinResult> {
    let (pairs, build_side, plan) = match_pairs(left, right, left_key, right_key, kind, build)?;
    let (l, r) = (left.rows(), right.rows());
    let mut left_hit = vec![false; l.len()];
    let mut right_hit = vec![false; r.len()];
    for &(li, ri) in &pairs {
        left_hit[li] = true;
        right_hit[ri] = true;
    }
    let mut rows: Vec<OuterRow> = Vec::new();
    let row = |li: Option<usize>, ri: Option<usize>| OuterRow { left: li.map(|i| l[i].clone()), right: ri.map(|i| r[i].clone()) };
    match kind {
        JoinKind::Inner | JoinKind::Left | JoinKind::Full => {
            let keep_left = kind != JoinKind::Inner;
            let mut it = pairs.iter().peekable();
            for (li, &hit) in left_hit.iter().enumerate() {
                if hit {
                    while let Some(&&(pl, pr)) = it.peek() {
                        if pl != li {
                            break;
                        }
                        rows.push(row(Some(pl), Some(pr)));
                        it.next();
                    }
                } else if keep_left {
                    rows.push(row(Some(li), None));
                }
            }
            if kind == JoinKind::Full {
                rows.extend((0..r.len()).filter(|&ri| !right_hit[ri]).map(|ri| row(None, Some(ri))));
            }
        }
        JoinKind::Right => {
            let mut by_right = pairs.clone();
            by_right.sort_unstable_by_key(|&(li, ri)| (ri, li));
            let mut it = by_right.iter().peekable();
            for (ri, &hit) in right_hit.iter().enumerate() {
                if hit {
                    while let Some(&&(pl, pr)) = it.peek() {
                        if pr != ri {
                            break;
                        }
                        rows.push(row(Some(pl), Some(pr)));
                        it.next();
                    }
                } else {
                    rows.push(row(None, Some(ri)));
                }
            }
        }
    }
    Ok(OuterJoinResult {
        rows,
        plan,
        left_columns: left.columns().to_vec(),
        right_columns: right.columns().to_vec(),
        build_side,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap as StdHashMap;

    use graphblas::Context;
    use nodus_core::columns::{Column, Value};
    use nodus_core::id::VertexId;
    use nodus_core::relation::StructuralRelation;
    use nodus_core::snapshot::{Database, SnapshotError, WorkingSnapshot};

    use super::*;
    use crate::error::QueryError;
    use crate::ir::Predicate;
    use crate::query::VertexSet;

    trait CommitAndReturn {
        fn commit_and_return<T>(&self, mutate: impl FnOnce(&mut WorkingSnapshot) -> Result_<T>) -> Result_<T>;
    }
    type Result_<T> = std::result::Result<T, SnapshotError>;
    impl CommitAndReturn for Database {
        fn commit_and_return<T>(&self, mutate: impl FnOnce(&mut WorkingSnapshot) -> Result_<T>) -> Result_<T> {
            let mut out = None;
            self.commit(|w| {
                out = Some(mutate(w)?);
                Ok(())
            })?;
            Ok(out.expect("mutate ran if commit succeeded"))
        }
    }

    /// Two independent vertex sets over one snapshot: `people` (an `id` int column, distinct
    /// per vertex) and `orders` (a `customer_id` int column referencing some `people` id,
    /// possibly with duplicates/misses on both sides -- exactly the shape a real join needs to
    /// prove it isn't accidentally doing a 1:1 zip).
    fn build_join_fixture() -> (Database, Vec<VertexId>, Vec<VertexId>) {
        let db = Database::new();
        let ctx = Context::new();
        // Unused relation just so the snapshot machinery has at least one, matching the style
        // of other tests' fixtures; not exercised by this test.
        db.commit(|w| w.insert_structural("knows", StructuralRelation::new(&ctx).unwrap())).unwrap();

        let (people, orders) = db
            .commit_and_return(|w| {
                let people: Vec<VertexId> = (0..4).map(|_| w.vertex_allocator_mut().allocate_id()).collect();
                let orders: Vec<VertexId> = (0..5).map(|_| w.vertex_allocator_mut().allocate_id()).collect();
                let verts = w.vertex_allocator().clone();

                let mut person_id = Column::new();
                // people[3] has no orders; person ids 10, 11, 12, 13.
                for (i, &v) in people.iter().enumerate() {
                    person_id.set(verts.resolve(v).unwrap(), Value::I64(10 + i as i64));
                }
                w.insert_column("person_id", person_id).unwrap();

                let mut customer_id = Column::new();
                // orders reference person ids 10, 10, 11, 99 (no match), and one Null (no key
                // at all) -- covers duplicate keys on the right, a miss, and a null key.
                let refs = [Some(10), Some(10), Some(11), Some(99), None];
                for (&v, r) in orders.iter().zip(refs.iter()) {
                    // `None` -> never written, so it reads back as `None`, same as explicit
                    // `Null` -- covers the "null key never matches" case.
                    if let Some(id) = r {
                        customer_id.set(verts.resolve(v).unwrap(), Value::I64(*id));
                    }
                }
                w.insert_column("customer_id", customer_id).unwrap();

                Ok((people, orders))
            })
            .unwrap();
        (db, people, orders)
    }

    #[test]
    fn hash_join_matches_a_plain_hashmap_oracle_join() {
        let (db, people, orders) = build_join_fixture();
        let snapshot = db.read();

        let left = Query::<VertexSet>::from_vertices(&snapshot, people.iter().copied())
            .unwrap()
            .gather(&["person_id"])
            .unwrap();
        let right = Query::<VertexSet>::from_vertices(&snapshot, orders.iter().copied())
            .unwrap()
            .gather(&["customer_id"])
            .unwrap();

        let joined = hash_join(&left, &right, "person_id", "customer_id").unwrap();

        // Oracle: a plain Rust HashMap-based join over the same underlying rows, built
        // independently of `hash_join`'s own implementation.
        let mut oracle_buckets: StdHashMap<i64, Vec<&crate::query::Row>> = StdHashMap::new();
        for row in right.rows() {
            if let Some(Value::I64(k)) = row.get("customer_id") {
                oracle_buckets.entry(*k).or_default().push(row);
            }
        }
        let mut expected: Vec<(VertexId, VertexId)> = Vec::new();
        for lrow in left.rows() {
            if let Some(Value::I64(k)) = lrow.get("person_id") {
                if let Some(matches) = oracle_buckets.get(k) {
                    for rrow in matches {
                        expected.push((lrow.vertex, rrow.vertex));
                    }
                }
            }
        }

        let actual: Vec<(VertexId, VertexId)> = joined.rows().iter().map(|jr| (jr.left.vertex, jr.right.vertex)).collect();
        assert_eq!(actual, expected);

        // Exact expected shape, spelled out by hand: person 10 (people[0]) joins both order
        // rows referencing 10 (orders[0], orders[1]); person 11 (people[1]) joins orders[2];
        // person 12/13 (people[2]/[3]) join nothing; order 99-ref and the null-key order join
        // nothing.
        assert_eq!(joined.count(), 3);
        let pairs: Vec<(usize, usize)> = joined
            .rows()
            .iter()
            .map(|jr| {
                let l = people.iter().position(|&v| v == jr.left.vertex).unwrap();
                let r = orders.iter().position(|&v| v == jr.right.vertex).unwrap();
                (l, r)
            })
            .collect();
        assert_eq!(pairs, vec![(0, 0), (0, 1), (1, 2)]);
    }

    #[test]
    fn hash_join_on_ungathered_column_is_a_query_error_not_a_panic() {
        let (db, people, orders) = build_join_fixture();
        let snapshot = db.read();
        let left = Query::<VertexSet>::from_vertices(&snapshot, people.iter().copied()).unwrap().gather(&[]).unwrap();
        let right = Query::<VertexSet>::from_vertices(&snapshot, orders.iter().copied())
            .unwrap()
            .gather(&["customer_id"])
            .unwrap();
        let err = hash_join(&left, &right, "person_id", "customer_id").unwrap_err();
        assert!(matches!(err, QueryError::UngatheredColumn(ref c) if c == "person_id"));
    }

    #[test]
    fn joined_plan_carries_the_join_op_and_the_right_operand_as_a_nested_plan() {
        let (db, people, orders) = build_join_fixture();
        let snapshot = db.read();
        let left = Query::<VertexSet>::from_vertices(&snapshot, people.iter().copied())
            .unwrap()
            .gather(&["person_id"])
            .unwrap();
        let right = Query::<VertexSet>::from_vertices(&snapshot, orders.iter().copied())
            .unwrap()
            .gather(&["customer_id"])
            .unwrap();
        let joined = hash_join(&left, &right, "person_id", "customer_id").unwrap();

        let last = joined.plan().last().unwrap();
        match last {
            PlanOp::Join { kind, left_key, right_key, right_plan } => {
                assert_eq!(*kind, JoinKind::Inner);
                assert_eq!(left_key, "person_id");
                assert_eq!(right_key, "customer_id");
                assert_eq!(right_plan, right.plan());
            }
            other => panic!("expected PlanOp::Join, got {other:?}"),
        }

        let plan = crate::plan::Plan::build(joined.plan());
        let join_step = plan.steps().last().unwrap();
        assert_eq!(join_step.kind, crate::plan::StepKind::Executor(crate::plan::Executor::Relational));
        assert!(join_step.nested.is_some());
    }

    /// Sanity check that the `Predicate`/null-handling convention this module documents
    /// (a null key never matches, not even another null) is actually what `join_key` does.
    #[test]
    fn null_keys_never_match_each_other() {
        assert_eq!(join_key(&Value::Null), None);
        let _ = Predicate::IsNull; // referenced only to anchor the doc comment's cross-link
    }

    /// Random two-sided fixture: `nl` left vertices with column `lk` and `nr` right vertices
    /// with column `rk` (values in 0..5, ~20 % unset), plus a payload column on each side so
    /// padding is observable.
    fn random_sides(seed: u64, nl: usize, nr: usize) -> (Database, Vec<VertexId>, Vec<VertexId>) {
        let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let mut next = move || {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            x >> 33
        };
        let db = Database::new();
        let (l, r) = db
            .commit_and_return(|w| {
                let l: Vec<VertexId> = (0..nl).map(|_| w.vertex_allocator_mut().allocate_id()).collect();
                let r: Vec<VertexId> = (0..nr).map(|_| w.vertex_allocator_mut().allocate_id()).collect();
                let verts = w.vertex_allocator().clone();
                for (ids, key, pay) in [(&l, "lk", "lp"), (&r, "rk", "rp")] {
                    let (mut kc, mut pc) = (Column::new(), Column::new());
                    for (i, &v) in ids.iter().enumerate() {
                        let slot = verts.resolve(v).unwrap();
                        if next() % 5 != 0 {
                            kc.set(slot, Value::I64((next() % 5) as i64));
                        }
                        pc.set(slot, Value::I64(i as i64));
                    }
                    w.insert_column(key, kc)?;
                    w.insert_column(pay, pc)?;
                }
                Ok((l, r))
            })
            .unwrap();
        (db, l, r)
    }

    type Pairs = Vec<(Option<usize>, Option<usize>)>;

    /// Independent nested-loop oracle producing `(left idx, right idx)` pairs in the
    /// documented order for `kind`.
    fn nested_loop(kind: JoinKind, lkeys: &[Option<i64>], rkeys: &[Option<i64>]) -> Pairs {
        let eq = |a: &Option<i64>, b: &Option<i64>| matches!((a, b), (Some(x), Some(y)) if x == y);
        let mut out = Vec::new();
        match kind {
            JoinKind::Right => {
                for (ri, rk) in rkeys.iter().enumerate() {
                    let ms: Vec<usize> = (0..lkeys.len()).filter(|&li| eq(&lkeys[li], rk)).collect();
                    if ms.is_empty() {
                        out.push((None, Some(ri)));
                    }
                    out.extend(ms.into_iter().map(|li| (Some(li), Some(ri))));
                }
            }
            _ => {
                for (li, lk) in lkeys.iter().enumerate() {
                    let ms: Vec<usize> = (0..rkeys.len()).filter(|&ri| eq(lk, &rkeys[ri])).collect();
                    if ms.is_empty() && kind != JoinKind::Inner {
                        out.push((Some(li), None));
                    }
                    out.extend(ms.into_iter().map(|ri| (Some(li), Some(ri))));
                }
                if kind == JoinKind::Full {
                    for (ri, rk) in rkeys.iter().enumerate() {
                        if !(0..lkeys.len()).any(|li| eq(&lkeys[li], rk)) {
                            out.push((None, Some(ri)));
                        }
                    }
                }
            }
        }
        out
    }

    #[test]
    fn all_join_kinds_match_a_nested_loop_oracle_for_every_build_side() {
        let mut cases = 0;
        for (seed, &(nl, nr)) in [(0usize, 0usize), (0, 4), (4, 0), (1, 1), (3, 9), (9, 3), (12, 12), (30, 7)].iter().enumerate() {
            for rep in 0..3u64 {
                let (db, l, r) = random_sides(seed as u64 * 7 + rep, nl, nr);
                let snap = db.read();
                let left = Query::<VertexSet>::from_vertices(&snap, l.iter().copied()).unwrap().gather(&["lk", "lp"]).unwrap();
                let right = Query::<VertexSet>::from_vertices(&snap, r.iter().copied()).unwrap().gather(&["rk", "rp"]).unwrap();
                let key = |row: &Row, c: &str| match row.get(c) {
                    Some(Value::I64(i)) => Some(*i),
                    _ => None,
                };
                let lkeys: Vec<Option<i64>> = left.rows().iter().map(|r| key(r, "lk")).collect();
                let rkeys: Vec<Option<i64>> = right.rows().iter().map(|r| key(r, "rk")).collect();
                for kind in [JoinKind::Inner, JoinKind::Left, JoinKind::Right, JoinKind::Full] {
                    let want = nested_loop(kind, &lkeys, &rkeys);
                    for build in [BuildSide::Auto, BuildSide::Left, BuildSide::Right] {
                        let got = hash_join_with(&left, &right, "lk", "rk", kind, build).unwrap();
                        let plan = crate::plan::Plan::build(got.plan());
                        let step = plan.steps().last().unwrap();
                        assert!(matches!(&step.op, PlanOp::Join { kind: actual, right_plan, .. }
                            if *actual == kind && right_plan == right.plan()));
                        let nested = step.nested.as_ref().expect("right operand plan");
                        assert_eq!(nested.steps().len(), right.plan().len());
                        assert!(plan.pretty_print().contains(&format!("kind: {kind:?}")));
                        let pos = |row: &Option<Row>, side: &[Row]| row.as_ref().map(|x| side.iter().position(|y| y == x).unwrap());
                        let got_idx: Pairs = got.rows().iter().map(|o| (pos(&o.left, left.rows()), pos(&o.right, right.rows()))).collect();
                        assert_eq!(got_idx, want, "nl={nl} nr={nr} rep={rep} {kind:?} {build:?}");
                        for o in got.rows() {
                            if o.left.is_none() {
                                let vals = o.left_values(got.left_columns());
                                assert_eq!(vals.len(), 2);
                                assert!(vals.iter().all(|(_, v)| v.is_none()));
                            }
                            if o.right.is_none() {
                                assert!(o.right_values(got.right_columns()).iter().all(|(_, v)| v.is_none()));
                            }
                        }
                        cases += 1;
                    }
                }
                // The legacy inner entry point builds the smaller side, and the result does not
                // depend on which side is built.
                let legacy = hash_join(&left, &right, "lk", "rk").unwrap();
                assert_eq!(legacy.count(), nested_loop(JoinKind::Inner, &lkeys, &rkeys).len());
                let expect_build = if nl < nr { BuildSide::Left } else { BuildSide::Right };
                assert_eq!(legacy.build_side(), expect_build, "nl={nl} nr={nr}");
                for forced in [BuildSide::Left, BuildSide::Right] {
                    let f = hash_join_inner(&left, &right, "lk", "rk", forced).unwrap();
                    assert_eq!(f.build_side(), forced);
                    assert_eq!(f.rows(), legacy.rows(), "inner result must not depend on build side");
                }
            }
        }
        assert!(cases >= 200);
    }

    #[test]
    fn outer_forms_on_the_hand_checked_fixture() {
        let (db, people, orders) = build_join_fixture();
        let snapshot = db.read();
        let left = Query::<VertexSet>::from_vertices(&snapshot, people.iter().copied()).unwrap().gather(&["person_id"]).unwrap();
        let right = Query::<VertexSet>::from_vertices(&snapshot, orders.iter().copied()).unwrap().gather(&["customer_id"]).unwrap();
        let pos = |ids: &[VertexId], r: &Option<Row>| r.as_ref().map(|r| ids.iter().position(|&v| v == r.vertex).unwrap());
        let shape = |kind| -> Pairs {
            hash_join_with(&left, &right, "person_id", "customer_id", kind, BuildSide::Auto)
                .unwrap()
                .rows()
                .iter()
                .map(|o| (pos(&people, &o.left), pos(&orders, &o.right)))
                .collect()
        };
        // Matches: (0,0) (0,1) (1,2). People 2,3 have no orders; orders 3 (ref 99) and 4 (null)
        // match nobody.
        let m = [(Some(0), Some(0)), (Some(0), Some(1)), (Some(1), Some(2))];
        let mut left_expect = m.to_vec();
        left_expect.extend([(Some(2), None), (Some(3), None)]);
        assert_eq!(shape(JoinKind::Left), left_expect);
        let mut right_expect = m.to_vec();
        right_expect.extend([(None, Some(3)), (None, Some(4))]);
        assert_eq!(shape(JoinKind::Right), right_expect);
        let mut full_expect = left_expect;
        full_expect.extend([(None, Some(3)), (None, Some(4))]);
        assert_eq!(shape(JoinKind::Full), full_expect);
        assert_eq!(shape(JoinKind::Inner), m.to_vec());
    }
}
