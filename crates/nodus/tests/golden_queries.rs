//! T-086: the 24 golden queries, against the **facade** builder.
//!
//! These are the user-visible contract. Every one of them is documented in
//! `docs/golden-queries.md` with the same identifier (`GQ-01` ..) and the same expected
//! result, and mirrored in `crates/nodus-py/tests/test_golden_queries.py` so the Python
//! surface is held to the same answers.
//!
//! # The fixture graph
//!
//! **LDBC SNB and DBLP/HIF are not present on this machine** (searched: `~/data`,
//! `~/datasets`, `~/Downloads`, `~/dev/data`, `/opt/data`, `/usr/local/share/data`,
//! `~/Documents`, plus a name sweep for `*ldbc*`/`*snb*`/`*dblp*`/`*.hif*`/`social_network*`
//! under `$HOME`), and this pass downloads nothing. So the fixture is built here, in code,
//! deterministically: 14 vertices and a fixed edge set, written in a fixed order, so every
//! slot number and every `EdgeId` is reproducible on any machine. See
//! `docs/golden-queries.md` §1 for the drawing.
//!
//! Vertices, in creation order (the slot order every result below is sorted in):
//!
//! ```text
//! 0 alice   Person  age 30  city Zurich  active true
//! 1 bob     Person  age 41  city Zurich  active true
//! 2 carol   Person  age 29  city <unset> active false
//! 3 dave    Person  age 35  city Bern    active true
//! 4 erin    Person  age 52  city Bern    active false
//! 5 frank   Person  age 23  city Geneva  active true
//! 6 grace   Person  age 44  city Zurich  active true
//! 7 heidi   Person  age 38  city Geneva  active true
//! 8 acme    Org     9 globex Org   10 initech Org
//! 11 graphs Topic  12 algebra Topic  13 storage Topic
//! ```

use nodus::{
    BridgeKind, ComembershipForm, Database, Direction, Error, Executor, MaxHops, Plan, Predicate, StepKind, Value,
    VertexId, WriteTxn,
};

// -----------------------------------------------------------------------------------------
// The fixture
// -----------------------------------------------------------------------------------------

/// Every vertex of the fixture, by name, in creation (= slot) order.
struct Fixture {
    db: Database,
    v: Vec<VertexId>,
    names: Vec<&'static str>,
    /// The three `meeting` hyperedges, in creation order.
    meetings: Vec<nodus::EdgeId>,
    /// The two parallel `sent` edges alice -> bob, in creation order.
    sent_alice_bob: Vec<nodus::EdgeId>,
}

impl Fixture {
    fn id(&self, name: &str) -> VertexId {
        let i = self.names.iter().position(|n| *n == name).expect("unknown fixture vertex");
        self.v[i]
    }

    fn name_of(&self, v: VertexId) -> &'static str {
        let i = self.v.iter().position(|x| *x == v).expect("id is not in the fixture");
        self.names[i]
    }

    /// Names of a vertex list, in the order the engine returned them.
    fn names_of(&self, vs: &[VertexId]) -> Vec<&'static str> {
        vs.iter().map(|v| self.name_of(*v)).collect()
    }
}

const PEOPLE: [(&str, i64, Option<&str>, bool); 8] = [
    ("alice", 30, Some("Zurich"), true),
    ("bob", 41, Some("Zurich"), true),
    ("carol", 29, None, false),
    ("dave", 35, Some("Bern"), true),
    ("erin", 52, Some("Bern"), false),
    ("frank", 23, Some("Geneva"), true),
    ("grace", 44, Some("Zurich"), true),
    ("heidi", 38, Some("Geneva"), true),
];
const ORGS: [&str; 3] = ["acme", "globex", "initech"];
const TOPICS: [&str; 3] = ["graphs", "algebra", "storage"];

/// `knows`, a structural (directed, multi-edge-collapsing) relation.
const KNOWS: [(&str, &str); 8] = [
    ("alice", "bob"),
    ("alice", "carol"),
    ("bob", "carol"),
    ("carol", "dave"),
    ("dave", "erin"),
    ("erin", "frank"),
    ("frank", "grace"),
    ("grace", "heidi"),
];

/// `works_at`, a second structural relation, so a multi-relation `reach` has something to do.
const WORKS_AT: [(&str, &str); 8] = [
    ("alice", "acme"),
    ("bob", "acme"),
    ("carol", "globex"),
    ("dave", "globex"),
    ("erin", "initech"),
    ("frank", "acme"),
    ("grace", "globex"),
    ("heidi", "initech"),
];

fn build() -> Fixture {
    let db = Database::open_in_memory();
    let mut names: Vec<&'static str> = Vec::new();
    let mut v: Vec<VertexId> = Vec::new();
    let mut meetings = Vec::new();
    let mut sent_alice_bob = Vec::new();

    {
        let mut txn: WriteTxn = db.write();
        txn.declare_relation("knows").unwrap();
        txn.declare_relation("works_at").unwrap();
        txn.declare_identified_relation("sent").unwrap();
        txn.declare_hyper_relation("meeting", &["organizer", "attendee"]).unwrap();

        for (name, age, city, active) in PEOPLE {
            let id = txn.add_vertex().unwrap();
            txn.set_label(id, "Person").unwrap();
            txn.set_property(id, "name", Value::String(name.into())).unwrap();
            txn.set_property(id, "age", Value::I64(age)).unwrap();
            if let Some(c) = city {
                txn.set_property(id, "city", Value::String(c.into())).unwrap();
            }
            txn.set_property(id, "active", Value::Bool(active)).unwrap();
            names.push(name);
            v.push(id);
        }
        for name in ORGS {
            let id = txn.add_vertex().unwrap();
            txn.set_label(id, "Org").unwrap();
            txn.set_property(id, "name", Value::String(name.into())).unwrap();
            names.push(name);
            v.push(id);
        }
        for name in TOPICS {
            let id = txn.add_vertex().unwrap();
            txn.set_label(id, "Topic").unwrap();
            txn.set_property(id, "name", Value::String(name.into())).unwrap();
            names.push(name);
            v.push(id);
        }

        let idx = |n: &str| names.iter().position(|x| *x == n).unwrap();
        for (s, t) in KNOWS {
            txn.add_edge("knows", v[idx(s)], v[idx(t)]).unwrap();
        }
        for (s, t) in WORKS_AT {
            txn.add_edge("works_at", v[idx(s)], v[idx(t)]).unwrap();
        }

        // Two *parallel* `sent` edges alice -> bob: the multi-edge case (GQ-21).
        sent_alice_bob.push(txn.add_identified_edge("sent", v[idx("alice")], v[idx("bob")]).unwrap());
        sent_alice_bob.push(txn.add_identified_edge("sent", v[idx("alice")], v[idx("bob")]).unwrap());
        txn.add_identified_edge("sent", v[idx("bob")], v[idx("carol")]).unwrap();
        txn.add_identified_edge("sent", v[idx("carol")], v[idx("alice")]).unwrap();

        for (org, atts) in [
            ("alice", ["bob", "carol"]),
            ("bob", ["carol", "dave"]),
            ("alice", ["dave", "erin"]),
        ] {
            let members = [v[idx(atts[0])], v[idx(atts[1])]];
            meetings.push(
                txn.add_hyperedge("meeting", &[("organizer", &[v[idx(org)]][..]), ("attendee", &members[..])])
                    .unwrap(),
            );
        }
        txn.commit().unwrap();
    }

    Fixture { db, v, names, meetings, sent_alice_bob }
}

// -----------------------------------------------------------------------------------------
// GQ-01 .. GQ-06: label filters and property predicates
// -----------------------------------------------------------------------------------------

#[test]
fn gq_01_label_filter_selects_exactly_the_labelled_vertices() {
    let f = build();
    let s = f.db.snapshot();
    let got = s.with_label("Person").unwrap().vertices();
    assert_eq!(
        f.names_of(&got),
        ["alice", "bob", "carol", "dave", "erin", "frank", "grace", "heidi"]
    );
}

#[test]
fn gq_02_label_filter_on_a_second_label_counted() {
    let f = build();
    let s = f.db.snapshot();
    assert_eq!(s.with_label("Org").unwrap().count(), 3);
    assert_eq!(s.with_label("Topic").unwrap().count(), 3);
    // An unknown label is a *typed error*, not a silently empty result: the facade stores a
    // label as the `Bool` column `@label:<name>`, and there is no such column.
    match s.with_label("Nonexistent") {
        Err(nodus::Error::UnknownName(name)) => assert_eq!(name, "@label:Nonexistent"),
        other => panic!("expected UnknownName, got {other:?}"),
    }
}

#[test]
fn gq_03_property_equality_predicate() {
    let f = build();
    let s = f.db.snapshot();
    let got = s
        .with_label("Person")
        .unwrap()
        .filter_mask("city", Predicate::Eq(Value::String("Zurich".into())))
        .unwrap()
        .vertices();
    assert_eq!(f.names_of(&got), ["alice", "bob", "grace"]);
}

#[test]
fn gq_04_property_inequality_predicate_excludes_null() {
    let f = build();
    let s = f.db.snapshot();
    let got = s
        .with_label("Person")
        .unwrap()
        .filter_mask("city", Predicate::Ne(Value::String("Zurich".into())))
        .unwrap()
        .vertices();
    // carol has no `city` at all; `Ne` does not match a null, exactly as `Eq` does not.
    assert_eq!(f.names_of(&got), ["dave", "erin", "frank", "heidi"]);
}

#[test]
fn gq_05_is_null_predicate() {
    let f = build();
    let s = f.db.snapshot();
    let got = s
        .with_label("Person")
        .unwrap()
        .filter_mask("city", Predicate::IsNull)
        .unwrap()
        .vertices();
    assert_eq!(f.names_of(&got), ["carol"]);
}

#[test]
fn gq_06_is_not_null_predicate() {
    let f = build();
    let s = f.db.snapshot();
    let got = s
        .with_label("Person")
        .unwrap()
        .filter_mask("age", Predicate::IsNotNull)
        .unwrap()
        .vertices();
    assert_eq!(got.len(), 8);
    let none = s
        .with_label("Org")
        .unwrap()
        .filter_mask("age", Predicate::IsNotNull)
        .unwrap()
        .vertices();
    assert!(none.is_empty(), "no Org carries an `age`");
}

// -----------------------------------------------------------------------------------------
// GQ-07 .. GQ-13: traversal
// -----------------------------------------------------------------------------------------

#[test]
fn gq_07_one_hop_forward_expansion() {
    let f = build();
    let s = f.db.snapshot();
    let got = s
        .from_vertices([f.id("alice")])
        .unwrap()
        .expand("knows", Direction::Forward)
        .unwrap()
        .vertices();
    assert_eq!(f.names_of(&got), ["bob", "carol"]);
    assert_eq!(f.names_of(&s.neighbours_out("knows", f.id("alice")).unwrap()), ["bob", "carol"]);
    assert_eq!(s.degree_out("knows", f.id("alice")).unwrap(), 2);
}

#[test]
fn gq_08_bounded_multi_hop_reach() {
    let f = build();
    let s = f.db.snapshot();
    let got = s
        .from_vertices([f.id("alice")])
        .unwrap()
        .reach(&["knows"], 1, MaxHops::Bounded(2), Direction::Forward)
        .unwrap()
        .vertices();
    assert_eq!(f.names_of(&got), ["bob", "carol", "dave"]);
}

#[test]
fn gq_09_exact_hop_count_via_min_equals_max() {
    let f = build();
    let s = f.db.snapshot();
    let got = s
        .from_vertices([f.id("alice")])
        .unwrap()
        .reach(&["knows"], 2, MaxHops::Bounded(2), Direction::Forward)
        .unwrap()
        .vertices();
    // Exactly two hops: alice->bob->carol and alice->carol->dave.
    assert_eq!(f.names_of(&got), ["carol", "dave"]);
}

#[test]
fn gq_10_unbounded_reach_terminates_and_is_the_full_descendant_set() {
    let f = build();
    let s = f.db.snapshot();
    let got = s
        .from_vertices([f.id("alice")])
        .unwrap()
        .reach(&["knows"], 1, MaxHops::Unbounded, Direction::Forward)
        .unwrap()
        .vertices();
    assert_eq!(
        f.names_of(&got),
        ["bob", "carol", "dave", "erin", "frank", "grace", "heidi"]
    );
}

#[test]
fn gq_11_reverse_one_hop() {
    let f = build();
    let s = f.db.snapshot();
    let got = s
        .from_vertices([f.id("carol")])
        .unwrap()
        .expand("knows", Direction::Reverse)
        .unwrap()
        .vertices();
    assert_eq!(f.names_of(&got), ["alice", "bob"]);
    assert_eq!(f.names_of(&s.neighbours_in("knows", f.id("carol")).unwrap()), ["alice", "bob"]);
    assert_eq!(s.degree_in("knows", f.id("carol")).unwrap(), 2);
}

#[test]
fn gq_12_reverse_bounded_multi_hop() {
    let f = build();
    let s = f.db.snapshot();
    let got = s
        .from_vertices([f.id("grace")])
        .unwrap()
        .reach(&["knows"], 1, MaxHops::Bounded(3), Direction::Reverse)
        .unwrap()
        .vertices();
    // Reverse hop 1 is frank, hop 2 erin, hop 3 dave. carol is at reverse hop 4 and is
    // therefore *out*: the bound is on walk length, not on reachability.
    assert_eq!(f.names_of(&got), ["dave", "erin", "frank"]);
    let four = s
        .from_vertices([f.id("grace")])
        .unwrap()
        .reach(&["knows"], 1, MaxHops::Bounded(4), Direction::Reverse)
        .unwrap()
        .vertices();
    assert_eq!(f.names_of(&four), ["carol", "dave", "erin", "frank"]);
}

#[test]
fn gq_13_multi_relation_reach_unions_the_relations() {
    let f = build();
    let s = f.db.snapshot();
    let got = s
        .from_vertices([f.id("alice")])
        .unwrap()
        .reach(&["knows", "works_at"], 1, MaxHops::Bounded(1), Direction::Forward)
        .unwrap()
        .vertices();
    assert_eq!(f.names_of(&got), ["bob", "carol", "acme"]);
}

// -----------------------------------------------------------------------------------------
// GQ-14, GQ-15: set algebra
// -----------------------------------------------------------------------------------------

#[test]
fn gq_14_intersect_two_vertex_sets() {
    let f = build();
    let s = f.db.snapshot();
    let zurich = s
        .with_label("Person")
        .unwrap()
        .filter_mask("city", Predicate::Eq(Value::String("Zurich".into())))
        .unwrap();
    let near_alice = s
        .from_vertices([f.id("alice")])
        .unwrap()
        .reach(&["knows"], 1, MaxHops::Bounded(2), Direction::Forward)
        .unwrap();
    // {alice, bob, grace} ∩ {bob, carol, dave}
    assert_eq!(f.names_of(&near_alice.intersect(&zurich).vertices()), ["bob"]);
}

#[test]
fn gq_15_union_two_vertex_sets() {
    let f = build();
    let s = f.db.snapshot();
    let geneva = s
        .with_label("Person")
        .unwrap()
        .filter_mask("city", Predicate::Eq(Value::String("Geneva".into())))
        .unwrap();
    let one_hop = s
        .from_vertices([f.id("alice")])
        .unwrap()
        .expand("knows", Direction::Forward)
        .unwrap();
    // {frank, heidi} ∪ {bob, carol}
    assert_eq!(f.names_of(&one_hop.union(&geneva).vertices()), ["bob", "carol", "frank", "heidi"]);
}

// -----------------------------------------------------------------------------------------
// GQ-16 .. GQ-19: hyper-relations, roles, co-membership and its guard
// -----------------------------------------------------------------------------------------

#[test]
fn gq_16_role_intersection_on_a_hyper_relation() {
    let f = build();
    let s = f.db.snapshot();
    let organised_by_alice = s.hyperedges_where("meeting", "organizer", f.id("alice")).unwrap();
    assert_eq!(organised_by_alice.edges(), vec![f.meetings[0], f.meetings[2]]);
    // ... and of those, the one bob attends.
    let both = s
        .hyperedges_where("meeting", "organizer", f.id("alice"))
        .unwrap()
        .and_role("attendee", f.id("bob"))
        .unwrap();
    assert_eq!(both.edges(), vec![f.meetings[0]]);
    assert_eq!(both.count(), 1);
}

#[test]
fn gq_17_role_union_and_members_of_the_resulting_edge_set() {
    let f = build();
    let s = f.db.snapshot();
    let q = s
        .hyperedges_where("meeting", "organizer", f.id("alice"))
        .unwrap()
        .or_role("attendee", f.id("dave"))
        .unwrap();
    // {m0, m2} ∪ {m1, m2}
    assert_eq!(q.edges(), vec![f.meetings[0], f.meetings[1], f.meetings[2]]);
    assert_eq!(
        f.names_of(&q.members("attendee").unwrap()),
        ["bob", "carol", "dave", "erin"]
    );
    assert_eq!(f.names_of(&q.members("organizer").unwrap()), ["alice", "bob"]);
}

#[test]
fn gq_18_comembership_frontier_form() {
    let f = build();
    let s = f.db.snapshot();
    let got = s
        .from_vertices([f.id("alice")])
        .unwrap()
        .comembership("meeting", "organizer", "attendee", ComembershipForm::Frontier)
        .unwrap()
        .vertices();
    // Meetings alice organises are m0 and m2; their attendees are bob, carol, dave, erin.
    assert_eq!(f.names_of(&got), ["bob", "carol", "dave", "erin"]);
}

#[test]
fn gq_19_comembership_matrix_form_refuses_over_budget_and_reports_its_estimate() {
    let f = build();
    let s = f.db.snapshot();
    // The design's own default budget (10^8) passes and agrees with the frontier form.
    let ok = s
        .from_vertices([f.id("alice")])
        .unwrap()
        .comembership("meeting", "organizer", "attendee", ComembershipForm::matrix_default())
        .unwrap()
        .vertices();
    assert_eq!(f.names_of(&ok), ["bob", "carol", "dave", "erin"]);

    // A budget of 1 must refuse, and say by how much. The estimate is
    // Σ_e |e|_organizer · |e|_attendee = 1·2 + 1·2 + 1·2 = 6.
    let refused = s
        .from_vertices([f.id("alice")])
        .unwrap()
        .comembership("meeting", "organizer", "attendee", ComembershipForm::Matrix { budget: 1 });
    match refused {
        Err(Error::CardinalityGuardExceeded { estimate, budget }) => {
            assert_eq!(estimate, 6, "the guard's estimate is Σ_e |e|_r1·|e|_r2 over every hyperedge");
            assert_eq!(budget, 1);
        }
        other => panic!("expected a cardinality-guard refusal, got {other:?}"),
    }
}

// -----------------------------------------------------------------------------------------
// GQ-20, GQ-21: gather, projection, and multi-edge expansion
// -----------------------------------------------------------------------------------------

#[test]
fn gq_20_gather_vertex_properties_then_project_and_limit() {
    let f = build();
    let s = f.db.snapshot();
    let rows = s
        .from_vertices([f.id("alice")])
        .unwrap()
        .reach(&["knows"], 1, MaxHops::Bounded(2), Direction::Forward)
        .unwrap()
        .gather(&["name", "age"])
        .unwrap();
    assert_eq!(rows.columns(), ["name", "age"]);
    let got: Vec<(Option<&Value>, Option<&Value>)> =
        rows.rows().iter().map(|r| (r.get("name"), r.get("age"))).collect();
    assert_eq!(
        got,
        vec![
            (Some(&Value::String("bob".into())), Some(&Value::I64(41))),
            (Some(&Value::String("carol".into())), Some(&Value::I64(29))),
            (Some(&Value::String("dave".into())), Some(&Value::I64(35))),
        ]
    );

    // Projection drops a column; limit caps the rows. Both are row-valued-only operators.
    let projected = s
        .from_vertices([f.id("alice")])
        .unwrap()
        .reach(&["knows"], 1, MaxHops::Bounded(2), Direction::Forward)
        .unwrap()
        .gather(&["name", "age"])
        .unwrap()
        .project(&["name"])
        .unwrap()
        .limit(2);
    assert_eq!(projected.columns(), ["name"]);
    assert_eq!(projected.rows().len(), 2);
    assert_eq!(projected.rows()[0].get("name"), Some(&Value::String("bob".into())));
    assert_eq!(projected.rows()[0].get("age"), None, "projected away");
}

#[test]
fn gq_21_multi_edge_expansion_on_an_identified_relation() {
    let f = build();
    let s = f.db.snapshot();
    let alice = f.id("alice");
    let bob = f.id("bob");

    // Two genuinely distinct parallel edges between the same pair...
    let between = s.edges_between("sent", alice, bob).unwrap();
    assert_eq!(between.len(), 2);
    assert_eq!(between, f.sent_alice_bob);
    assert_ne!(between[0], between[1]);

    // ... which the adjacency view collapses to one neighbour, by design (D-06).
    assert_eq!(f.names_of(&s.neighbours_out("sent", alice).unwrap()), ["bob"]);
    // Recorded because it is a real, and easy to misread, asymmetry: on an `Identified`
    // relation `degree_out` counts **edges** (from the side tables, so parallel edges each
    // count) while `neighbours_out` counts **distinct neighbours** (the collapsed matrix
    // row). On a `Structural` relation the two always agree, because there are no parallel
    // edges to disagree about.
    assert_eq!(s.degree_out("sent", alice).unwrap(), 2);
    assert_eq!(s.degree_out("knows", alice).unwrap(), s.neighbours_out("knows", alice).unwrap().len() as u64);
    assert!(s.has_edge("sent", alice, bob).unwrap());

    // There is **no edge-property store** in v0 (D-09 indexes property columns by *vertex*
    // slot), so "gather an edge property" is not expressible: the golden query records the
    // identity of the edges, which is all the engine carries per edge.
    assert_eq!(s.edges_between("sent", bob, f.id("carol")).unwrap().len(), 1);
    assert!(s.edges_between("sent", bob, alice).unwrap().is_empty(), "direction matters");
}

// -----------------------------------------------------------------------------------------
// GQ-22: aggregation
// -----------------------------------------------------------------------------------------

#[test]
fn gq_22_degree_aggregation_over_the_relation() {
    let f = build();
    let s = f.db.snapshot();
    let stats = s.degree_stats("knows").unwrap();
    // 8 `knows` edges over 14 live vertices.
    assert_eq!(stats.out.max, 2, "alice is the only out-degree-2 vertex");
    assert_eq!(stats.in_.max, 2, "carol is the only in-degree-2 vertex");
    assert_eq!(stats.out.min, 0);
    let total_out: u64 = stats.out_degree.iter().map(|(_, d)| *d).sum();
    let total_in: u64 = stats.in_degree.iter().map(|(_, d)| *d).sum();
    assert_eq!(total_out, 8);
    assert_eq!(total_in, 8);
    // alice->bob, alice->carol, bob->carol is one undirected triangle, and the only one.
    assert_eq!(s.triangle_count("knows").unwrap(), 1);
    assert_eq!(s.triangle_count("works_at").unwrap(), 0, "a bipartite relation has none");

    // The row-valued count is the other aggregation the builder offers.
    assert_eq!(
        s.with_label("Person")
            .unwrap()
            .filter_mask("active", Predicate::Eq(Value::Bool(true)))
            .unwrap()
            .count(),
        6
    );
}

// -----------------------------------------------------------------------------------------
// GQ-23, GQ-24: D-28's two bridges -- a relational step next to a GraphBLAS step
// -----------------------------------------------------------------------------------------

#[test]
fn gq_23_bind_then_collect_bridges_rows_back_into_an_algebraic_step() {
    let f = build();
    let s = f.db.snapshot();
    let q = s
        .with_label("Person")
        .unwrap()
        .filter_mask("city", Predicate::Eq(Value::String("Zurich".into())))
        .unwrap() // algebraic:  {alice, bob, grace}
        .gather(&["name"])
        .unwrap() // Bind bridge: set -> rows
        .collect() // Collect bridge: rows -> set
        .expand("knows", Direction::Forward)
        .unwrap(); // algebraic again
    assert_eq!(f.names_of(&q.vertices()), ["bob", "carol", "heidi"]);

    // The plan makes the two bridges and the executor split visible, which is the whole point
    // of D-28: the caller can see where the row-valued half begins and ends.
    let plan = Plan::build(q.plan());
    let kinds: Vec<StepKind> = plan.steps().iter().map(|s| s.kind).collect();
    assert_eq!(
        kinds,
        vec![
            StepKind::Executor(Executor::Algebraic), // LabelScan
            StepKind::Executor(Executor::Algebraic), // FilterMask
            StepKind::Bridge(BridgeKind::Bind),      // Gather: set -> rows
            StepKind::Bridge(BridgeKind::Collect),   // Collect: rows -> set
            StepKind::Executor(Executor::Algebraic), // Expand
        ],
        "label scan, filter, Bind, Collect, expand"
    );
}

#[test]
fn gq_24_a_property_predicate_chooses_the_source_of_a_graphblas_bfs() {
    let f = build();
    let s = f.db.snapshot();

    // Relational step: the unique Person aged 30.
    let sources = s
        .with_label("Person")
        .unwrap()
        .filter_mask("age", Predicate::Eq(Value::I64(30)))
        .unwrap()
        .vertices();
    assert_eq!(f.names_of(&sources), ["alice"]);

    // GraphBLAS step: one `LiveView` (a real `GrB_Matrix` built from the level) and a BFS on
    // it, seeded by that vertex.
    let view = s.live_view("knows").unwrap();
    assert_eq!(view.nnz(), 8);
    assert!(view.is_square());
    let bfs = view.bfs(sources[0]).unwrap();
    for (name, level) in [
        ("alice", 0u64),
        ("bob", 1),
        ("carol", 1),
        ("dave", 2),
        ("erin", 3),
        ("frank", 4),
        ("grace", 5),
        ("heidi", 6),
    ] {
        assert_eq!(bfs.level(f.id(name)), Some(level), "BFS level of {name}");
    }
    assert_eq!(bfs.level(f.id("acme")), None, "unreachable over `knows`");
    assert_eq!(bfs.reached().len(), 8);

    // The same view answers a second GraphBLAS kernel without being rebuilt: PageRank over
    // the identical topology, with alice (the BFS root, in-degree 0) ranked last.
    let pr = view.pagerank(Default::default()).unwrap();
    let rank = |n: &str| pr.ranks.iter().find(|(v, _)| *v == f.id(n)).map(|(_, r)| *r).unwrap();
    assert!(rank("heidi") > rank("alice"), "the sink outranks the source");
    let total: f64 = pr.ranks.iter().map(|(_, r)| *r).sum();
    assert!((total - 1.0).abs() < 1e-6, "PageRank sums to 1, got {total}");
}

// -----------------------------------------------------------------------------------------
// The whole set survives a checkpoint round trip -- the golden answers are a property of the
// database, not of the process that built it.
// -----------------------------------------------------------------------------------------

#[test]
fn every_golden_answer_survives_save_and_load() {
    let f = build();
    let dir = std::env::temp_dir().join(format!("nodus-golden-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    f.db.save(&dir).unwrap();
    let db2 = Database::load(&dir).unwrap();
    let s = db2.snapshot();

    assert_eq!(s.with_label("Person").unwrap().count(), 8);
    assert_eq!(
        f.names_of(
            &s.from_vertices([f.id("alice")])
                .unwrap()
                .reach(&["knows"], 1, MaxHops::Bounded(2), Direction::Forward)
                .unwrap()
                .vertices()
        ),
        ["bob", "carol", "dave"]
    );
    assert_eq!(s.edges_between("sent", f.id("alice"), f.id("bob")).unwrap(), f.sent_alice_bob);
    assert_eq!(
        f.names_of(
            &s.from_vertices([f.id("alice")])
                .unwrap()
                .comembership("meeting", "organizer", "attendee", ComembershipForm::Frontier)
                .unwrap()
                .vertices()
        ),
        ["bob", "carol", "dave", "erin"]
    );
    assert_eq!(s.degree_stats("knows").unwrap().out.max, 2);
    let _ = std::fs::remove_dir_all(&dir);
}
