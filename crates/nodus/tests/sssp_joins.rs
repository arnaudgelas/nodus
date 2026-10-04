//! Facade contract for weighted SSSP and `RowQuery::join`. The kernels and join forms are
//! oracle-tested in `nodus-algo`; here: ids instead of slots, error variants, one view, and
//! the join forms through the public builder.

use nodus::{Database, Error, JoinKind, Result, Value, WeightSide};

#[test]
fn sssp_over_a_property_column_with_ids_and_errors() -> Result<()> {
    let db = Database::open_in_memory();
    let mut txn = db.write();
    txn.declare_relation("r")?;
    let vs: Vec<_> = (0..5).map(|_| txn.add_vertex().unwrap()).collect();
    // cost of entering each vertex
    for (v, w) in vs.iter().zip([0, 4, 1, 2, 9]) {
        txn.set_property(*v, "cost", Value::I64(w))?;
    }
    // 0->1 (4), 0->2 (1), 2->1 (4 via 2->1 enters 1: 4), 1->3 (2); 4 is isolated.
    for (a, b) in [(0, 1), (0, 2), (2, 1), (1, 3)] {
        txn.add_edge("r", vs[a], vs[b])?;
    }
    txn.commit()?;
    let snap = db.snapshot();

    let r = snap.sssp("r", "cost", WeightSide::Target, vs[0])?;
    assert_eq!(r.distance_to(vs[0]), Some(0.0));
    assert_eq!(r.distance_to(vs[2]), Some(1.0));
    assert_eq!(r.distance_to(vs[1]), Some(4.0));
    assert_eq!(r.distance_to(vs[3]), Some(6.0));
    assert_eq!(r.distance_to(vs[4]), None, "unreachable is absent");

    // One view, explicit weights, the source-side weighting.
    let view = snap.live_view("r")?;
    let w = snap.edge_weights(&view, "cost", WeightSide::Source)?;
    assert_eq!(w.dropped_edges(), 0);
    let r = view.sssp(&w, vs[0])?;
    assert_eq!(r.distance_to(vs[1]), Some(0.0)); // 0->1 costs cost[0] = 0

    assert!(matches!(snap.sssp("r", "nope", WeightSide::Target, vs[0]), Err(Error::UnknownName(_))));
    Ok(())
}

#[test]
fn negative_cycle_and_non_numeric_column_are_distinct_errors() -> Result<()> {
    let db = Database::open_in_memory();
    let mut txn = db.write();
    txn.declare_relation("r")?;
    let a = txn.add_vertex()?;
    let b = txn.add_vertex()?;
    txn.set_property(a, "w", Value::I64(-1))?;
    txn.set_property(b, "w", Value::I64(-1))?;
    txn.set_property(a, "s", Value::String("x".into()))?;
    txn.add_edge("r", a, b)?;
    txn.add_edge("r", b, a)?;
    txn.commit()?;
    let snap = db.snapshot();
    assert!(matches!(snap.sssp("r", "w", WeightSide::Target, a), Err(Error::NegativeCycle)));
    assert!(matches!(snap.sssp("r", "s", WeightSide::Target, a), Err(Error::InvalidWeight(_))));
    Ok(())
}

#[test]
fn row_query_join_forms_pad_the_unmatched_side() -> Result<()> {
    let db = Database::open_in_memory();
    let mut txn = db.write();
    let people: Vec<_> = (0..3).map(|_| txn.add_vertex().unwrap()).collect();
    let orders: Vec<_> = (0..3).map(|_| txn.add_vertex().unwrap()).collect();
    for (v, id) in people.iter().zip([1, 2, 3]) {
        txn.set_property(*v, "pid", Value::I64(id))?;
    }
    for (v, id) in orders.iter().zip([1, 1, 9]) {
        txn.set_property(*v, "cid", Value::I64(id))?;
    }
    txn.commit()?;
    let snap = db.snapshot();
    let l = snap.from_vertices(people.iter().copied())?.gather(&["pid"])?;
    let r = snap.from_vertices(orders.iter().copied())?.gather(&["cid"])?;

    let count = |k| l.join(&r, "pid", "cid", k).map(|j| j.count());
    assert_eq!(count(JoinKind::Inner)?, 2); // person 1 x two orders
    assert_eq!(count(JoinKind::Left)?, 4); // + people 2, 3
    assert_eq!(count(JoinKind::Right)?, 3); // + the order for 9
    assert_eq!(count(JoinKind::Full)?, 5);

    let left = l.join(&r, "pid", "cid", JoinKind::Left)?;
    let padded = &left.rows()[2];
    assert!(padded.right.is_none() && padded.left.is_some());
    assert_eq!(left.right_columns(), &["cid".to_string()]);
    assert!(matches!(l.join(&r, "nope", "cid", JoinKind::Inner), Err(Error::UngatheredColumn(_))));
    Ok(())
}
