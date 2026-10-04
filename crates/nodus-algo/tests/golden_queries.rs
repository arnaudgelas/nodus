//! Golden-query style integration tests for the D-27 query builder (T-090): black-box, through
//! the public `nodus-algo` API only, oracle-differential against direct `nodus-core` primitive
//! calls wherever that's meaningful. Covers label scan + expand, bounded/unbounded
//! reachability, hyper-expand, both co-membership forms (plus the cardinality guard), the
//! role-intersection golden query (`docs/PLAN.md`'s "Alice as buyer AND Bob as seller",
//! T-086''), and the gather/project/limit/count terminals.

use std::collections::HashSet;

use graphblas::Context;
use nodus_core::columns::{Column, Value};
use nodus_core::hyper_relation::HyperRelation;
use nodus_core::id::VertexId;
use nodus_core::relation::StructuralRelation;
use nodus_core::snapshot::Database;
use nodus_core::traversal::{self, Direction, MaxHops, StructuralExpand};

use nodus_algo::ir::Predicate;
use nodus_algo::{ComembershipForm, HyperEdgeQuery, Query, QueryError};

/// Builds a small social-graph-shaped database: a `knows` structural relation over 6
/// vertices, an `active` bool column marking a subset, and returns the database plus the
/// vertex ids in allocation order for tests to reference directly.
fn build_social_graph() -> (Database, Vec<VertexId>) {
    let db = Database::new();
    let ctx = Context::new();
    db.commit(|w| w.insert_structural("knows", StructuralRelation::new(&ctx).unwrap())).unwrap();

    let ids: Vec<VertexId> = db
        .commit_and_return(|w| {
            let ids: Vec<VertexId> = (0..6).map(|_| w.vertex_allocator_mut().allocate_id()).collect();
            let verts = w.vertex_allocator().clone();
            let knows = w.structural_mut("knows").unwrap();
            // 0 -> 1 -> 2 -> 3, 0 -> 4, 4 -> 5, and a cycle 3 -> 0.
            knows.add_edge(&verts, ids[0], ids[1]).unwrap();
            knows.add_edge(&verts, ids[1], ids[2]).unwrap();
            knows.add_edge(&verts, ids[2], ids[3]).unwrap();
            knows.add_edge(&verts, ids[0], ids[4]).unwrap();
            knows.add_edge(&verts, ids[4], ids[5]).unwrap();
            knows.add_edge(&verts, ids[3], ids[0]).unwrap();

            let mut active = Column::new();
            for &v in &[ids[0], ids[2], ids[5]] {
                active.set(verts.resolve(v).unwrap(), Value::Bool(true));
            }
            for &v in &[ids[1], ids[3], ids[4]] {
                active.set(verts.resolve(v).unwrap(), Value::Bool(false));
            }
            w.insert_column("active", active).unwrap();
            Ok(ids)
        })
        .unwrap();
    (db, ids)
}

// `Database::commit` only returns `Result<()>`; tests need the ids allocated inside the
// closure back out too. Small helper, not part of `nodus-core`'s public API surface, kept
// local to this test module.
trait CommitAndReturn {
    fn commit_and_return<T>(
        &self,
        mutate: impl FnOnce(&mut nodus_core::snapshot::WorkingSnapshot) -> Result<T, nodus_core::snapshot::SnapshotError>,
    ) -> Result<T, nodus_core::snapshot::SnapshotError>;
}

impl CommitAndReturn for Database {
    fn commit_and_return<T>(
        &self,
        mutate: impl FnOnce(&mut nodus_core::snapshot::WorkingSnapshot) -> Result<T, nodus_core::snapshot::SnapshotError>,
    ) -> Result<T, nodus_core::snapshot::SnapshotError> {
        let mut out = None;
        self.commit(|w| {
            out = Some(mutate(w)?);
            Ok(())
        })?;
        Ok(out.expect("mutate ran if commit succeeded"))
    }
}

#[test]
fn label_scan_then_expand_matches_direct_primitive_calls() {
    let (db, ids) = build_social_graph();
    let snap = db.read();

    // label_scan("active", Eq(true)) should be {ids[0], ids[2], ids[5]}.
    let scanned = Query::label_scan(&snap, "active", Predicate::Eq(Value::Bool(true))).unwrap();
    let expected_active: HashSet<VertexId> = [ids[0], ids[2], ids[5]].into_iter().collect();
    assert_eq!(*scanned.vertices(), expected_active);

    // Then expand forward over "knows": oracle is a direct neighbours_out union.
    let expanded = scanned.expand("knows", Direction::Forward).unwrap();
    let knows = snap.structural("knows").unwrap();
    let verts = snap.vertex_allocator();
    let mut oracle = HashSet::new();
    for &v in &expected_active {
        oracle.extend(knows.neighbours_out(verts, v).unwrap());
    }
    assert_eq!(*expanded.vertices(), oracle);
    assert_eq!(expanded.plan().len(), 2);
}

#[test]
fn reach_bounded_and_unbounded_match_traversal_module_directly_over_published_relation() {
    let (db, ids) = build_social_graph();
    let snap = db.read();
    let knows = snap.structural("knows").unwrap();
    let verts = snap.vertex_allocator();

    // Bounded.
    let via_builder =
        Query::from_vertices(&snap, [ids[0]]).unwrap().reach(&["knows"], 1, MaxHops::Bounded(3), Direction::Forward).unwrap();
    let relations: [&dyn StructuralExpand; 1] = [knows];
    let oracle = traversal::reach(&relations, verts, &[ids[0]], 1, MaxHops::Bounded(3), Direction::Forward).unwrap();
    assert_eq!(*via_builder.vertices(), oracle);
    assert!(!oracle.is_empty());

    // Unbounded (visited-mask closure) -- must terminate and match the same oracle call.
    let via_builder_unbounded =
        Query::from_vertices(&snap, [ids[0]]).unwrap().reach(&["knows"], 0, MaxHops::Unbounded, Direction::Forward).unwrap();
    let oracle_unbounded = traversal::reach(&relations, verts, &[ids[0]], 0, MaxHops::Unbounded, Direction::Forward).unwrap();
    assert_eq!(*via_builder_unbounded.vertices(), oracle_unbounded);
    // The cycle (3 -> 0) means the whole component is reachable, including back to the
    // source at length 0.
    assert!(via_builder_unbounded.vertices().contains(&ids[0]));
    assert!(via_builder_unbounded.vertices().contains(&ids[3]));
}

/// Numerical-Recipes LCG, matching `nodus-core`'s own test style (fixed seed, no external
/// randomness crate) -- see `traversal.rs`'s tests.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0
    }
    fn next_below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }
}

/// Oracle-differential: 40 random small graphs, `Query::reach` (bounded and unbounded) vs.
/// `nodus_core::traversal::reach` called directly against the same published relation.
#[test]
fn oracle_reach_via_builder_matches_traversal_module_across_40_seeds() {
    const VERTICES: usize = 8;
    const EDGE_OPS: usize = 16;

    for seed in 0..40u64 {
        let db = Database::new();
        let ctx = Context::new();
        db.commit(|w| w.insert_structural("r", StructuralRelation::new(&ctx).unwrap())).unwrap();
        let ids: Vec<VertexId> = db
            .commit_and_return(|w| {
                let ids: Vec<VertexId> = (0..VERTICES).map(|_| w.vertex_allocator_mut().allocate_id()).collect();
                let verts = w.vertex_allocator().clone();
                let rel = w.structural_mut("r").unwrap();
                let mut rng = Lcg(0xA5A5_0000_0000_0001u64.wrapping_add(seed));
                for _ in 0..EDGE_OPS {
                    let s = ids[rng.next_below(VERTICES)];
                    let t = ids[rng.next_below(VERTICES)];
                    rel.add_edge(&verts, s, t).unwrap();
                }
                Ok(ids)
            })
            .unwrap();

        let snap = db.read();
        let rel = snap.structural("r").unwrap();
        let verts = snap.vertex_allocator();
        let mut rng = Lcg(0xB5B5_0000_0000_0001u64.wrapping_add(seed));
        let source = ids[rng.next_below(VERTICES)];
        let relations: [&dyn StructuralExpand; 1] = [rel];

        for (min, max) in [(0usize, MaxHops::Bounded(1)), (1, MaxHops::Bounded(3)), (0, MaxHops::Unbounded), (2, MaxHops::Unbounded)]
        {
            let via_builder = Query::from_vertices(&snap, [source]).unwrap().reach(&["r"], min, max, Direction::Forward).unwrap();
            let oracle = traversal::reach(&relations, verts, &[source], min, max, Direction::Forward).unwrap();
            assert_eq!(*via_builder.vertices(), oracle, "seed {seed}, min={min}, max={max:?}");
        }
    }
}

#[test]
fn unknown_relation_name_is_a_query_error_not_a_panic() {
    let (db, ids) = build_social_graph();
    let snap = db.read();
    let err = Query::from_vertices(&snap, [ids[0]]).unwrap().expand("does-not-exist", Direction::Forward).unwrap_err();
    assert!(matches!(err, QueryError::UnknownRelation(name) if name == "does-not-exist"));
}

/// Builds a `Sale` hyper-relation (roles: buyer, seller) with a small set of transactions,
/// mirroring `docs/PLAN.md`'s M-4/T-086'' golden query dataset.
fn build_sale_hypergraph() -> (Database, Vec<VertexId>) {
    let db = Database::new();
    let ctx = Context::new();
    db.commit(|w| w.insert_hyper("Sale", HyperRelation::new(&ctx, &["buyer", "seller"]).unwrap())).unwrap();

    let ids: Vec<VertexId> = db
        .commit_and_return(|w| {
            // 0=Alice, 1=Bob, 2=Carol, 3=Dave.
            let ids: Vec<VertexId> = (0..4).map(|_| w.vertex_allocator_mut().allocate_id()).collect();
            let verts = w.vertex_allocator().clone();
            let mut edges = w.edge_allocator().clone();
            let sale = w.hyper_mut("Sale").unwrap();

            // e1: Alice buys from Bob (Alice=buyer, Bob=seller) -- the qualifying edge.
            let e1 = sale.create_hyperedge(&mut edges).unwrap();
            sale.add_member(&verts, &edges, e1, "buyer", ids[0]).unwrap();
            sale.add_member(&verts, &edges, e1, "seller", ids[1]).unwrap();

            // e2: Alice buys from Carol (Alice=buyer, Carol=seller) -- Alice is buyer but
            // Bob isn't seller here.
            let e2 = sale.create_hyperedge(&mut edges).unwrap();
            sale.add_member(&verts, &edges, e2, "buyer", ids[0]).unwrap();
            sale.add_member(&verts, &edges, e2, "seller", ids[2]).unwrap();

            // e3: Dave buys from Bob -- Bob is seller but Alice isn't buyer here.
            let e3 = sale.create_hyperedge(&mut edges).unwrap();
            sale.add_member(&verts, &edges, e3, "buyer", ids[3]).unwrap();
            sale.add_member(&verts, &edges, e3, "seller", ids[1]).unwrap();

            *w.edge_allocator_mut() = edges;
            Ok(ids)
        })
        .unwrap();
    (db, ids)
}

#[test]
fn role_intersection_golden_query_alice_buyer_and_bob_seller() {
    let (db, ids) = build_sale_hypergraph();
    let snap = db.read();
    let (alice, bob) = (ids[0], ids[1]);

    let qualifying =
        HyperEdgeQuery::from_role(&snap, "Sale", "buyer", alice).unwrap().and_role("seller", bob).unwrap();

    // Oracle: direct `incident` calls + a plain HashSet intersection (eWiseMult over the
    // edge-vector space), exactly D-27 §5's definition.
    let sale = snap.hyper("Sale").unwrap();
    let verts = snap.vertex_allocator();
    let edges = snap.edge_allocator();
    let alice_buyer: HashSet<_> = sale.incident(verts, edges, alice, "buyer").unwrap().into_iter().collect();
    let bob_seller: HashSet<_> = sale.incident(verts, edges, bob, "seller").unwrap().into_iter().collect();
    let oracle: HashSet<_> = alice_buyer.intersection(&bob_seller).copied().collect();

    assert_eq!(*qualifying.edges(), oracle);
    assert_eq!(qualifying.count(), 1, "only e1 has Alice as buyer AND Bob as seller");
}

#[test]
fn role_intersection_or_role_is_union_of_incident_sets() {
    let (db, ids) = build_sale_hypergraph();
    let snap = db.read();
    let (alice, dave) = (ids[0], ids[3]);

    // Hyperedges where Alice is buyer OR Dave is buyer: e1, e2 (Alice) union e3 (Dave).
    let either = HyperEdgeQuery::from_role(&snap, "Sale", "buyer", alice).unwrap().or_role("buyer", dave).unwrap();
    assert_eq!(either.count(), 3);
}

#[test]
fn hyper_expand_connects_buyers_to_sellers_of_their_edges() {
    let (db, ids) = build_sale_hypergraph();
    let snap = db.read();
    let alice = ids[0];

    // Alice, as buyer, hyper-expands to every seller she has ever bought from: Bob and Carol.
    let sellers = Query::from_vertices(&snap, [alice]).unwrap().hyper_expand("Sale", "buyer", "seller").unwrap();
    let expected: HashSet<VertexId> = [ids[1], ids[2]].into_iter().collect();
    assert_eq!(*sellers.vertices(), expected);
}

#[test]
fn comembership_frontier_and_matrix_forms_agree() {
    let (db, ids) = build_sale_hypergraph();
    let snap = db.read();
    let alice = ids[0];

    let frontier =
        Query::from_vertices(&snap, [alice]).unwrap().comembership("Sale", "buyer", "seller", ComembershipForm::Frontier).unwrap();
    let matrix = Query::from_vertices(&snap, [alice])
        .unwrap()
        .comembership("Sale", "buyer", "seller", ComembershipForm::matrix_default())
        .unwrap();

    assert_eq!(*frontier.vertices(), *matrix.vertices());
    let expected: HashSet<VertexId> = [ids[1], ids[2]].into_iter().collect();
    assert_eq!(*frontier.vertices(), expected);
}

#[test]
fn comembership_matrix_form_cardinality_guard_refuses_with_an_estimate() {
    let (db, ids) = build_sale_hypergraph();
    let snap = db.read();
    let alice = ids[0];

    // Budget of 0 must refuse -- even this tiny dataset's estimate is > 0 (two qualifying
    // buyer/seller pairs on e1: 1*1, and e2: 1*1 => estimate 2).
    let err = Query::from_vertices(&snap, [alice])
        .unwrap()
        .comembership("Sale", "buyer", "seller", ComembershipForm::Matrix { budget: 0 })
        .unwrap_err();
    match err {
        QueryError::CardinalityGuardExceeded { estimate, budget } => {
            assert!(estimate > 0);
            assert_eq!(budget, 0);
        }
        other => panic!("expected CardinalityGuardExceeded, got {other:?}"),
    }
}

#[test]
fn gather_project_limit_count_terminals() {
    let (db, ids) = build_social_graph();
    let snap = db.read();

    let rows = Query::label_scan(&snap, "active", Predicate::Eq(Value::Bool(true)))
        .unwrap()
        .gather(&["active"])
        .unwrap();
    assert_eq!(rows.rows().len(), 3);
    for row in rows.rows() {
        assert_eq!(row.get("active"), Some(&Value::Bool(true)));
    }

    let projected = rows.project(&["active"]).unwrap();
    let limited = projected.limit(2);
    assert_eq!(limited.rows().len(), 2);
    assert_eq!(limited.count(), 2);

    // count() on a vertex-set query, independently.
    let n = Query::label_scan(&snap, "active", Predicate::Eq(Value::Bool(false))).unwrap().count();
    assert_eq!(n, 3);
    let _ = ids; // silence unused warning if the ids aren't all referenced above
}

#[test]
fn project_rejects_a_column_that_was_never_gathered() {
    let (db, _ids) = build_social_graph();
    let snap = db.read();
    let rows = Query::label_scan(&snap, "active", Predicate::Eq(Value::Bool(true))).unwrap().gather(&["active"]).unwrap();
    let err = rows.project(&["nonexistent"]).unwrap_err();
    assert!(matches!(err, QueryError::UngatheredColumn(name) if name == "nonexistent"));
}

#[test]
fn intersect_and_union_over_two_vertex_set_queries() {
    let (db, ids) = build_social_graph();
    let snap = db.read();

    let active = Query::label_scan(&snap, "active", Predicate::Eq(Value::Bool(true))).unwrap();
    let one_hop_from_zero =
        Query::from_vertices(&snap, [ids[0]]).unwrap().expand("knows", Direction::Forward).unwrap();

    let intersection = Query::label_scan(&snap, "active", Predicate::Eq(Value::Bool(true)))
        .unwrap()
        .intersect(&one_hop_from_zero);
    // active = {0,2,5}; one_hop_from_zero = neighbours_out(0) = {1,4}. Intersection is empty.
    assert_eq!(intersection.count(), 0);

    let union = active.union(&one_hop_from_zero);
    let expected: HashSet<VertexId> = [ids[0], ids[2], ids[5], ids[1], ids[4]].into_iter().collect();
    assert_eq!(*union.vertices(), expected);
}

/// D-28's `Collect` bridge, end to end: gather (the existing implicit `Bind` bridge) to a row
/// set, then `.collect()` back to a vertex set (the new bridge) and continue the algebraic
/// chain with a further `.expand()` -- checked against a direct oracle that never goes through
/// the row-valued side at all, and against the plan's own inspectable bridge labels.
#[test]
fn collect_bridges_a_row_set_back_to_a_vertex_set_for_further_algebraic_steps() {
    let (db, ids) = build_social_graph();
    let snap = db.read();

    let gathered =
        Query::label_scan(&snap, "active", Predicate::Eq(Value::Bool(true))).unwrap().gather(&["active"]).unwrap();
    let expanded = gathered.collect().expand("knows", Direction::Forward).unwrap();

    // Oracle: active = {0,2,5} (never touching the row-valued side at all), expanded directly
    // via `traversal::expand_frontier` over the same published relation.
    let active_oracle: HashSet<VertexId> = [ids[0], ids[2], ids[5]].into_iter().collect();
    let knows = snap.structural("knows").unwrap();
    let oracle = traversal::expand_frontier(knows, snap.vertex_allocator(), &active_oracle, Direction::Forward).unwrap();
    assert_eq!(*expanded.vertices(), oracle);
    // Spelled out by hand too: neighbours_out(0)={1,4}, neighbours_out(2)={3}, neighbours_out(5)={}.
    let expected: HashSet<VertexId> = [ids[1], ids[3], ids[4]].into_iter().collect();
    assert_eq!(*expanded.vertices(), expected);

    // The plan's last three steps are Bind (the gather), Collect (the new bridge), then an
    // algebraic Expand step -- exactly D-28's alternating-phase shape, inspectable without
    // running anything.
    use nodus_algo::plan::{BridgeKind, Executor, Plan, StepKind};
    let plan = Plan::build(expanded.plan());
    let kinds: Vec<StepKind> = plan.steps().iter().map(|s| s.kind).collect();
    assert_eq!(
        kinds[kinds.len() - 3..],
        [
            StepKind::Bridge(BridgeKind::Bind),
            StepKind::Bridge(BridgeKind::Collect),
            StepKind::Executor(Executor::Algebraic),
        ]
    );
}

/// Expected endpoint sets are literal WALK semantics, independent of the core traversal.
#[test]
fn unbounded_reach_preserves_walks_past_minimum() {
    let db = Database::new();
    let ctx = Context::new();
    db.commit(|w| w.insert_structural("walk", StructuralRelation::new(&ctx).unwrap())).unwrap();
    let ids = db.commit_and_return(|w| {
        let ids: Vec<_> = (0..9).map(|_| w.vertex_allocator_mut().allocate_id()).collect();
        let verts = w.vertex_allocator().clone();
        let rel = w.structural_mut("walk").unwrap();
        for (s, t) in [(0, 0), (1, 2), (2, 1), (3, 4), (3, 5), (5, 6), (6, 4), (4, 7)] {
            rel.add_edge(&verts, ids[s], ids[t]).unwrap();
        }
        Ok(ids)
    }).unwrap();
    let snap = db.read();
        let cases: &[(usize, usize, &[usize])] = &[
            (0, 0, &[0]), (0, 1, &[0]), (0, 257, &[0]),
            (1, 0, &[1, 2]), (1, 1, &[1, 2]), (1, 9, &[1, 2]),
            (3, 0, &[3, 4, 5, 6, 7]), (3, 2, &[4, 6, 7]),
            (3, 3, &[4, 7]), (3, 4, &[7]), (3, 5, &[]),
            (8, 0, &[8]), (8, 1, &[]),
        ];
    for &(source, min, expected) in cases {
        let actual: HashSet<_> = Query::from_vertices(&snap, [ids[source]]).unwrap()
            .reach(&["walk"], min, MaxHops::Unbounded, Direction::Forward).unwrap()
            .vertices().iter().copied().collect();
        let expected: HashSet<_> = expected.iter().map(|&i| ids[i]).collect();
        assert_eq!(actual, expected, "source={source}, min={min}");
    }
    let actual: HashSet<_> = Query::from_vertices(&snap, [ids[0], ids[3]]).unwrap()
        .reach(&["walk"], 4, MaxHops::Unbounded, Direction::Forward).unwrap()
        .vertices().iter().copied().collect();
    assert_eq!(actual, HashSet::from([ids[0], ids[7]]));
}
