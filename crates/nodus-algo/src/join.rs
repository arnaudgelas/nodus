//! D-28, genuinely new relative to D-27: a hash join between two row-valued
//! [`crate::query::Query<RowSet>`] results on a shared key column.
//!
//! ## Semantics -- stated exactly, including what's skipped
//!
//! [`hash_join`] is an **inner join only**. A left row and a right row join iff both have a
//! non-null value in their respective key columns and those values compare equal (after
//! discriminant-preserving normalisation -- see [`JoinKey`]). A row on either side whose key
//! is `Null`, or has no matching partner on the other side, is dropped entirely -- there is
//! no left-outer/right-outer/full-outer form here. This mirrors the design doc's D-13''/D-29''
//! pattern of shipping the useful default form first and stating plainly what's deferred,
//! rather than silently only-partially implementing outer semantics. A left/right-outer
//! extension is a small, additive follow-up (pad the unmatched side with a row of all-`None`
//! values) -- not attempted here because the task's oracle-differential test (below) is
//! easiest to state precisely for inner join, and inner join is what the design's own example
//! shapes (role-intersection style "both sides must have a match") actually need.
//!
//! `Value::F64`'s bit pattern is used for key equality (`f64` has no `Eq`/`Hash` of its own)
//! -- this makes `F64` join keys exact-bit-equality, not "close enough" floating comparison,
//! consistent with every other [`crate::ir::Predicate::Eq`] use of `Value` elsewhere in this
//! crate (also exact `PartialEq`).
//!
//! ## Why a real hash join, not a nested loop
//!
//! The smaller (in this pass, simply the *right*) side is built into a `HashMap<key, Vec<&Row>>`
//! once; the larger side is then scanned once, each row doing an O(1) amortised hash lookup --
//! genuine hash-join algorithmic shape (`O(|left| + |right|)`, not `O(|left| * |right|)`), the
//! same asymptotic contract a real relational executor's hash join provides. No attempt is made
//! here to dynamically pick the smaller side to build from (a real cost-based optimizer's job,
//! out of scope per this pass's "straight-line plan, no reordering" scope statement in
//! [`crate::plan`]).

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

/// The result of [`hash_join`]: the joined rows plus a merged, inspectable plan (the left
/// side's plan, then a [`PlanOp::Join`] step carrying the right side's own plan as its nested
/// operand -- see [`crate::plan::Plan::build`]).
#[derive(Debug, Clone)]
pub struct JoinResult {
    rows: Vec<JoinedRow>,
    plan: Vec<PlanOp>,
}

impl JoinResult {
    /// The joined rows, in left-row-then-matching-right-row order (stable: left rows are
    /// visited in `left.rows()`'s order, and each left row's matches are visited in
    /// `right.rows()`'s order).
    pub fn rows(&self) -> &[JoinedRow] {
        &self.rows
    }

    /// The merged plan: `left`'s plan, then a [`PlanOp::Join`] step.
    pub fn plan(&self) -> &[PlanOp] {
        &self.plan
    }

    /// The number of joined rows.
    pub fn count(&self) -> usize {
        self.rows.len()
    }
}

/// A real hash join between two already-gathered [`Query<RowSet>`] results, inner-join
/// semantics, on `left_key`/`right_key` (which need not share a name). Both columns must
/// actually have been gathered (or survive an intervening `.project`) on their respective
/// side -- [`QueryError::UngatheredColumn`] otherwise, the same check [`Query::project`]
/// already makes, not a panic or a silently-empty result.
///
/// [`Query::project`]: crate::query::Query::project
pub fn hash_join<'s>(
    left: &Query<'s, RowSet>,
    right: &Query<'s, RowSet>,
    left_key: &str,
    right_key: &str,
) -> Result<JoinResult> {
    if !left.columns().iter().any(|c| c == left_key) {
        return Err(QueryError::UngatheredColumn(left_key.to_string()));
    }
    if !right.columns().iter().any(|c| c == right_key) {
        return Err(QueryError::UngatheredColumn(right_key.to_string()));
    }

    // Build phase: hash the right side once.
    let mut buckets: HashMap<JoinKey, Vec<&Row>> = HashMap::new();
    for row in right.rows() {
        if let Some(key) = row.get(right_key).and_then(join_key) {
            buckets.entry(key).or_default().push(row);
        }
    }

    // Probe phase: scan the left side once, O(1) amortised lookup per row.
    let mut rows = Vec::new();
    for lrow in left.rows() {
        let Some(key) = lrow.get(left_key).and_then(join_key) else { continue };
        if let Some(matches) = buckets.get(&key) {
            for rrow in matches {
                rows.push(JoinedRow { left: lrow.clone(), right: (*rrow).clone() });
            }
        }
    }

    let mut plan = left.plan().to_vec();
    plan.push(PlanOp::Join {
        left_key: left_key.to_string(),
        right_key: right_key.to_string(),
        right_plan: right.plan().to_vec(),
    });

    Ok(JoinResult { rows, plan })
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
            PlanOp::Join { left_key, right_key, right_plan } => {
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
}
