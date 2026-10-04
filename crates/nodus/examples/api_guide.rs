//! Every Rust code sample in `docs/api-guide.md` is a contiguous excerpt of this file, and
//! `scripts/check-api-guide.py` fails if one is not. Run it with
//!
//! ```sh
//! cargo run -p nodus --example api_guide
//! ```
//!
//! Each section asserts what the guide says; a section that stops being true stops compiling
//! or panics here, which is the point.

use nodus::{
    explain, BridgeKind, CompactionPolicy, ComembershipForm, CsvOptions, CsvType, Database, Direction, EdgeId, Error,
    Executor, Field, JoinKind, MatrixMarketOptions, MaxHops, PageRankOptions, Plan, Predicate, QuerySpec, QueryStep, RelationKind,
    Side, StepKind, Value, VertexId, WeightSide,
};

/// The fixture of `docs/golden-queries.md` section 1, named so the samples read like the prose.
struct Fx {
    db: Database,
    alice: VertexId,
    bob: VertexId,
    carol: VertexId,
    dave: VertexId,
    erin: VertexId,
    frank: VertexId,
    grace: VertexId,
    heidi: VertexId,
    acme: VertexId,
    sent_ab: Vec<EdgeId>,
    meetings: Vec<EdgeId>,
}

// [fixture]
fn build() -> nodus::Result<Fx> {
    let db = Database::open_in_memory();
    let mut txn = db.write();
    txn.declare_relation("knows")?; // structural: parallel edges collapse
    txn.declare_relation("works_at")?;
    txn.declare_identified_relation("sent")?; // identified: parallel edges are distinct
    txn.declare_hyper_relation("meeting", &["organizer", "attendee"])?;

    // (name, age, city, active); carol has no city at all.
    let people = [
        ("alice", 30, Some("Zurich"), true),
        ("bob", 41, Some("Zurich"), true),
        ("carol", 29, None, false),
        ("dave", 35, Some("Bern"), true),
        ("erin", 52, Some("Bern"), false),
        ("frank", 23, Some("Geneva"), true),
        ("grace", 44, Some("Zurich"), true),
        ("heidi", 38, Some("Geneva"), true),
    ];
    let mut p = Vec::new();
    for (name, age, city, active) in people {
        let v = txn.add_vertex()?;
        txn.set_label(v, "Person")?;
        txn.set_property(v, "name", Value::String(name.into()))?;
        txn.set_property(v, "age", Value::I64(age))?;
        if let Some(c) = city {
            txn.set_property(v, "city", Value::String(c.into()))?;
        }
        txn.set_property(v, "active", Value::Bool(active))?;
        p.push(v);
    }
    let mut org = Vec::new();
    for name in ["acme", "globex", "initech"] {
        let v = txn.add_vertex()?;
        txn.set_label(v, "Org")?;
        txn.set_property(v, "name", Value::String(name.into()))?;
        org.push(v);
    }
    for name in ["graphs", "algebra", "storage"] {
        let v = txn.add_vertex()?;
        txn.set_label(v, "Topic")?;
        txn.set_property(v, "name", Value::String(name.into()))?;
    }
    let [alice, bob, carol, dave, erin, frank, grace, heidi] = p[..] else { unreachable!() };
    let acme = org[0];

    for (s, t) in [(alice, bob), (alice, carol), (bob, carol), (carol, dave), (dave, erin), (erin, frank), (frank, grace), (grace, heidi)] {
        txn.add_edge("knows", s, t)?;
    }
    for (s, t) in [(alice, acme), (bob, acme), (carol, org[1]), (dave, org[1]), (erin, org[2]), (frank, acme), (grace, org[1]), (heidi, org[2])] {
        txn.add_edge("works_at", s, t)?;
    }
    // Two parallel `sent` edges alice -> bob, then two more.
    let sent_ab = vec![txn.add_identified_edge("sent", alice, bob)?, txn.add_identified_edge("sent", alice, bob)?];
    txn.add_identified_edge("sent", bob, carol)?;
    txn.add_identified_edge("sent", carol, alice)?;

    let m0 = txn.add_hyperedge("meeting", &[("organizer", &[alice]), ("attendee", &[bob, carol])])?;
    let m1 = txn.add_hyperedge("meeting", &[("organizer", &[bob]), ("attendee", &[carol, dave])])?;
    let m2 = txn.add_hyperedge("meeting", &[("organizer", &[alice]), ("attendee", &[dave, erin])])?;
    txn.commit()?;
    Ok(Fx { db, alice, bob, carol, dave, erin, frank, grace, heidi, acme, sent_ab, meetings: vec![m0, m1, m2] })
}
// [/fixture]

fn open_save_load() -> nodus::Result<()> {
    // [open-save-load]
    let db = Database::open_in_memory();
    db.commit(|txn| {
        txn.declare_relation("knows")?;
        let a = txn.add_vertex()?;
        let b = txn.add_vertex()?;
        txn.add_edge("knows", a, b)?;
        Ok(())
    })?;

    let dir = std::env::temp_dir().join(format!("nodus-api-guide-{}", std::process::id()));
    let seq = db.save(&dir)?; // checkpoint sequence number
    let db2 = Database::load(&dir)?; // same ids, same answers
    assert_eq!(db2.snapshot().vertex_count(), 2);
    assert!(db.save(&dir)? > seq); // each save is a new checkpoint with a higher sequence number

    // Loading a directory with no checkpoint yields an empty database, so
    // `load` then `save` is the ordinary open-or-create sequence.
    let fresh = Database::load(dir.join("does-not-exist-yet"))?;
    assert_eq!(fresh.snapshot().vertex_count(), 0);
    // [/open-save-load]
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

fn crud() -> nodus::Result<()> {
    // [crud]
    let db = Database::open_in_memory();
    let mut txn = db.write();
    txn.declare_relation("knows")?;
    txn.declare_identified_relation("sent")?;

    let a = txn.add_vertex()?;
    let b = txn.add_vertex()?;
    txn.set_label(a, "Person")?;
    txn.set_property(a, "name", Value::String("alice".into()))?;
    txn.set_property(a, "age", Value::I64(30))?;
    assert!(txn.has_label(a, "Person")?);
    assert_eq!(txn.get_property(a, "age")?, Some(Value::I64(30)));
    txn.set_property(a, "age", Value::Null)?; // Null clears the value
    assert_eq!(txn.get_property(a, "age")?, None);

    assert!(txn.add_edge("knows", a, b)?); // true: newly added
    assert!(!txn.add_edge("knows", a, b)?); // false: already there
    let e1 = txn.add_identified_edge("sent", a, b)?;
    let e2 = txn.add_identified_edge("sent", a, b)?; // a parallel edge, a distinct EdgeId
    assert_ne!(e1, e2);
    assert!(txn.remove_identified_edge("sent", a, b, e1)?);
    assert!(txn.remove_edge("knows", a, b)?);

    // Removing a vertex removes its edges and memberships and clears its properties;
    // its id is stale from then on.
    txn.remove_vertex(b)?;
    assert!(!txn.contains_vertex(b));
    assert!(matches!(txn.set_label(b, "Person"), Err(Error::StaleId(_))));
    txn.commit()?;

    let snap = db.snapshot();
    assert_eq!(snap.vertices(), vec![a]);
    assert_eq!(snap.labels_of(a)?, vec!["Person".to_string()]);
    assert_eq!(snap.relation_kind("sent"), Some(RelationKind::Identified));
    assert!(matches!(snap.get_property(b, "name"), Err(Error::StaleId(_))));
    // [/crud]
    Ok(())
}

fn hyperedges() -> nodus::Result<()> {
    // [hyperedges]
    let db = Database::open_in_memory();
    let mut txn = db.write();
    txn.declare_hyper_relation("meeting", &["organizer", "attendee"])?;
    let (a, b, c, d) = (txn.add_vertex()?, txn.add_vertex()?, txn.add_vertex()?, txn.add_vertex()?);

    // One call: a hyperedge is a set of (role, members) groups.
    let m = txn.add_hyperedge("meeting", &[("organizer", &[a]), ("attendee", &[b, c])])?;
    // Or grow it afterwards.
    assert!(txn.add_member("meeting", m, "attendee", d)?);
    assert!(!txn.add_member("meeting", m, "attendee", d)?); // already a member
    assert!(txn.remove_member("meeting", m, "attendee", c)?);
    assert_eq!(txn.members("meeting", m, "attendee")?, vec![b, d]);

    // An undeclared role is an error that names the hyper-relation and the role.
    match txn.add_member("meeting", m, "chair", a) {
        Err(Error::UnknownRole { hyper, role }) => assert_eq!((hyper.as_str(), role.as_str()), ("meeting", "chair")),
        other => panic!("{other:?}"),
    }
    txn.commit()?;

    let snap = db.snapshot();
    assert_eq!(snap.roles("meeting")?, vec!["organizer".to_string(), "attendee".to_string()]);
    assert_eq!(snap.incident("meeting", a, "organizer")?, vec![m]);
    assert!(snap.is_member("meeting", m, "attendee", b)?);

    // Bulk form: one call, many hyperedges.
    let mut txn = db.write();
    let ids = txn.add_hyperedges_batch("meeting", &[&[("organizer", &[b]), ("attendee", &[a])], &[("organizer", &[d])]])?;
    assert_eq!(ids.len(), 2);
    txn.remove_hyperedge("meeting", ids[1])?; // frees the id
    txn.commit()?;
    // [/hyperedges]
    Ok(())
}

fn golden_queries() -> nodus::Result<()> {
    let Fx { db, alice, bob, carol, dave, erin, frank, grace, heidi, acme, sent_ab, meetings, .. } = build()?;
    let s = db.snapshot();

    // [gq-01-06]
    // GQ-01: label filter. Results are in slot (creation) order.
    let people = s.with_label("Person")?.vertices();
    assert_eq!(people, [alice, bob, carol, dave, erin, frank, grace, heidi]);

    // GQ-02: counts; an unknown label is a typed error, not an empty set.
    assert_eq!(s.with_label("Org")?.count(), 3);
    assert!(matches!(s.with_label("Nonexistent"), Err(Error::UnknownName(n)) if n == "@label:Nonexistent"));

    // GQ-03: equality predicate over a property column.
    let zurich = s.with_label("Person")?.filter_mask("city", Predicate::Eq(Value::String("Zurich".into())))?;
    assert_eq!(zurich.vertices(), [alice, bob, grace]);

    // GQ-04: Ne does not match a null, so carol (no city) is excluded.
    let not_zurich = s.with_label("Person")?.filter_mask("city", Predicate::Ne(Value::String("Zurich".into())))?;
    assert_eq!(not_zurich.vertices(), [dave, erin, frank, heidi]);

    // GQ-05, GQ-06: null tests.
    assert_eq!(s.with_label("Person")?.filter_mask("city", Predicate::IsNull)?.vertices(), [carol]);
    assert_eq!(s.with_label("Person")?.filter_mask("age", Predicate::IsNotNull)?.count(), 8);
    assert_eq!(s.with_label("Org")?.filter_mask("age", Predicate::IsNotNull)?.count(), 0);
    // [/gq-01-06]

    // [gq-07-13]
    // GQ-07: one hop forward; the snapshot also answers directly.
    let one_hop = s.from_vertices([alice])?.expand("knows", Direction::Forward)?;
    assert_eq!(one_hop.vertices(), [bob, carol]);
    assert_eq!(s.neighbours_out("knows", alice)?, [bob, carol]);
    assert_eq!(s.degree_out("knows", alice)?, 2);

    // GQ-08: walks of length 1..=2.  GQ-09: exactly 2.  GQ-10: unbounded (terminates).
    let from_alice = || s.from_vertices([alice]);
    assert_eq!(from_alice()?.reach(&["knows"], 1, MaxHops::Bounded(2), Direction::Forward)?.vertices(), [bob, carol, dave]);
    assert_eq!(from_alice()?.reach(&["knows"], 2, MaxHops::Bounded(2), Direction::Forward)?.vertices(), [carol, dave]);
    assert_eq!(
        from_alice()?.reach(&["knows"], 1, MaxHops::Unbounded, Direction::Forward)?.vertices(),
        [bob, carol, dave, erin, frank, grace, heidi]
    );

    // GQ-11: reverse direction.
    assert_eq!(s.from_vertices([carol])?.expand("knows", Direction::Reverse)?.vertices(), [alice, bob]);
    assert_eq!(s.degree_in("knows", carol)?, 2);

    // GQ-12: the bound is on walk length: carol is 4 reverse hops from grace.
    let back = |n| s.from_vertices([grace])?.reach(&["knows"], 1, MaxHops::Bounded(n), Direction::Reverse);
    assert_eq!(back(3)?.vertices(), [dave, erin, frank]);
    assert_eq!(back(4)?.vertices(), [carol, dave, erin, frank]);

    // GQ-13: several relations in one step are a union.
    let both = from_alice()?.reach(&["knows", "works_at"], 1, MaxHops::Bounded(1), Direction::Forward)?;
    assert_eq!(both.vertices(), [bob, carol, acme]);
    // [/gq-07-13]

    // [gq-14-15]
    // GQ-14: intersection.  GQ-15: union.
    let near_alice = from_alice()?.reach(&["knows"], 1, MaxHops::Bounded(2), Direction::Forward)?;
    let zurich = s.with_label("Person")?.filter_mask("city", Predicate::Eq(Value::String("Zurich".into())))?;
    assert_eq!(near_alice.intersect(&zurich).vertices(), [bob]);

    let geneva = s.with_label("Person")?.filter_mask("city", Predicate::Eq(Value::String("Geneva".into())))?;
    let one_hop = from_alice()?.expand("knows", Direction::Forward)?;
    assert_eq!(one_hop.union(&geneva).vertices(), [bob, carol, frank, heidi]);
    // [/gq-14-15]

    // [gq-16-19]
    // GQ-16: hyperedges where alice organises, then also hosts bob.
    let organised = s.hyperedges_where("meeting", "organizer", alice)?;
    assert_eq!(organised.edges(), [meetings[0], meetings[2]]);
    let with_bob = s.hyperedges_where("meeting", "organizer", alice)?.and_role("attendee", bob)?;
    assert_eq!(with_bob.edges(), [meetings[0]]);

    // GQ-17: or_role is a union; members() collects a role across the result.
    let q = s.hyperedges_where("meeting", "organizer", alice)?.or_role("attendee", dave)?;
    assert_eq!(q.edges(), meetings);
    assert_eq!(q.members("attendee")?, [bob, carol, dave, erin]);
    assert_eq!(q.members("organizer")?, [alice, bob]);

    // GQ-18: co-membership, frontier form: everyone who attended a meeting alice organised.
    let co = from_alice()?.comembership("meeting", "organizer", "attendee", ComembershipForm::Frontier)?;
    assert_eq!(co.vertices(), [bob, carol, dave, erin]);

    // GQ-19: the guarded matrix form agrees, or refuses and says by how much.
    let matrix = from_alice()?.comembership("meeting", "organizer", "attendee", ComembershipForm::matrix_default())?;
    assert_eq!(matrix.vertices(), [bob, carol, dave, erin]);
    match from_alice()?.comembership("meeting", "organizer", "attendee", ComembershipForm::Matrix { budget: 1 }) {
        Err(Error::CardinalityGuardExceeded { estimate, budget }) => assert_eq!((estimate, budget), (6, 1)),
        other => panic!("{other:?}"),
    }
    // [/gq-16-19]

    // [gq-20-21]
    // GQ-20: gather vertex properties into rows, then project and limit.
    let rows = from_alice()?
        .reach(&["knows"], 1, MaxHops::Bounded(2), Direction::Forward)?
        .gather(&["name", "age"])?;
    assert_eq!(rows.columns(), ["name", "age"]);
    assert_eq!(rows.rows()[0].vertex, bob);
    assert_eq!(rows.rows()[0].get("age"), Some(&Value::I64(41)));
    let first_two_names = rows.project(&["name"])?.limit(2);
    assert_eq!(first_two_names.rows().len(), 2);
    assert_eq!(first_two_names.rows()[0].get("age"), None); // projected away

    // GQ-21: an identified relation keeps parallel edges apart...
    assert_eq!(s.edges_between("sent", alice, bob)?, sent_ab);
    // ...while the adjacency view collapses them, and degree_out counts edges.
    assert_eq!(s.neighbours_out("sent", alice)?, [bob]);
    assert_eq!(s.degree_out("sent", alice)?, 2);
    assert!(s.edges_between("sent", bob, alice)?.is_empty()); // direction matters
    // [/gq-20-21]

    // [gq-22]
    // GQ-22: aggregation.
    let stats = s.degree_stats("knows")?;
    assert_eq!((stats.out.max, stats.in_.max, stats.out.min), (2, 2, 0));
    assert_eq!(stats.out_degree.iter().map(|&(_, d)| d).sum::<u64>(), 8);
    assert_eq!(s.triangle_count("knows")?, 1);
    assert_eq!(s.triangle_count("works_at")?, 0);
    let active = s.with_label("Person")?.filter_mask("active", Predicate::Eq(Value::Bool(true)))?;
    assert_eq!(active.count(), 6);
    // [/gq-22]

    // [gq-23]
    // GQ-23: a relational step between two algebraic ones. `gather` is the Bind bridge
    // (set -> rows), `collect` the Collect bridge (rows -> set).
    let q = s
        .with_label("Person")?
        .filter_mask("city", Predicate::Eq(Value::String("Zurich".into())))?
        .gather(&["name"])?
        .collect()
        .expand("knows", Direction::Forward)?;
    assert_eq!(q.vertices(), [bob, carol, heidi]);
    let kinds: Vec<StepKind> = Plan::build(q.plan()).steps().iter().map(|st| st.kind).collect();
    assert_eq!(
        kinds,
        [
            StepKind::Executor(Executor::Algebraic), // label scan
            StepKind::Executor(Executor::Algebraic), // filter
            StepKind::Bridge(BridgeKind::Bind),      // gather
            StepKind::Bridge(BridgeKind::Collect),   // collect
            StepKind::Executor(Executor::Algebraic), // expand
        ]
    );
    println!("{}", explain(q.plan())); // the same plan, rendered by executor phase
    // [/gq-23]

    // [gq-24]
    // GQ-24: a relational predicate picks the seed of a real GraphBLAS kernel.
    let seed = s.with_label("Person")?.filter_mask("age", Predicate::Eq(Value::I64(30)))?.vertices();
    assert_eq!(seed, [alice]);
    let view = s.live_view("knows")?; // built once...
    let bfs = view.bfs(seed[0])?; // ...used for BFS...
    assert_eq!((bfs.level(alice), bfs.level(carol), bfs.level(heidi)), (Some(0), Some(1), Some(6)));
    assert_eq!(bfs.level(acme), None); // not reachable over `knows`
    let pr = view.pagerank(PageRankOptions::default())?; // ...and for PageRank
    let rank = |v| pr.ranks.iter().find(|(x, _)| *x == v).map(|&(_, r)| r).unwrap();
    assert!(rank(heidi) > rank(alice));
    // [/gq-24]
    Ok(())
}

fn owned_query() -> nodus::Result<()> {
    let Fx { db, alice, bob, carol, dave, .. } = build()?;
    // [owned-query]
    // The owned form of the builder: a value you can build, store and send, run later.
    let spec = QuerySpec::from_vertices(vec![alice]).push(QueryStep::Reach {
        relations: vec!["knows".into()],
        min: 1,
        max: MaxHops::Bounded(2),
        dir: Direction::Forward,
    });
    let result = db.snapshot().execute(&spec)?;
    assert_eq!(result.vertices, [bob, carol, dave]);
    assert_eq!(result.count(), 3);
    assert_eq!(result.plan.len(), 2); // the engine's own plan IR
    // [/owned-query]
    Ok(())
}

fn analytics() -> nodus::Result<()> {
    let Fx { db, alice, .. } = build()?;
    let s = db.snapshot();
    // [analytics]
    // One view, several kernels: building the view is the expensive part.
    let view = s.live_view("knows")?;
    assert!(view.is_square());
    let components = view.connected_components()?; // (vertex, representative), slot order
    assert_eq!(components.iter().filter(|(v, r)| v == r).count(), 7); // 7 components over 14 vertices:
    // the 8-person chain is one, and each of the 6 vertices that appear in no `knows` edge is its own
    let tri = view.triangle_count()?;
    assert_eq!(tri, 1);
    let pr = view.pagerank(PageRankOptions { damping: 0.85, tolerance: 1e-9, max_iterations: 100 })?;
    assert!((pr.ranks.iter().map(|&(_, r)| r).sum::<f64>() - 1.0).abs() < 1e-6);
    let _ = view.bfs(alice)?;

    // Hypergraph kernels take a view over a hyper-relation and the roles to union.
    let hv = s.hyper_live_view("meeting", &["organizer", "attendee"])?;
    let hd = hv.hyperdegree()?;
    assert_eq!(hd.edge_size.len(), 3); // three meetings
    let sc = hv.s_components(1, Side::Hyperedges, nodus::analytics::DEFAULT_BUDGET)?;
    assert_eq!(sc.component_count(), 1); // all three meetings share a member

    // A vertex-graph kernel on a hyper view (or the reverse) is an error, not a wrong answer.
    assert!(matches!(hv.triangle_count(), Err(Error::ViewNotSquare)));
    // [/analytics]
    Ok(())
}

fn csr_export() -> nodus::Result<()> {
    let Fx { db, .. } = build()?;
    let s = db.snapshot();
    // [csr]
    let csr = s.csr("knows")?;
    assert_eq!(csr.nnz(), 8);
    assert_eq!(csr.indptr().len() as u64, csr.shape().0 + 1);
    assert!(csr.is_zero_copy()); // always true under CompactionPolicy::EveryCommit
    // [/csr]
    Ok(())
}

fn interchange() -> nodus::Result<()> {
    // [matrix-market]
    let mm = "%%MatrixMarket matrix coordinate pattern general\n3 3 2\n1 2\n2 3\n";
    let db = Database::open_in_memory();
    let imp = nodus::import_matrix_market_str(&db, mm, "links")?;
    assert_eq!((imp.vertices.len(), imp.edges), (3, 2)); // index i (1-based) is imp.vertices[i - 1]
    let snap = db.snapshot();
    assert_eq!(snap.neighbours_out("links", imp.vertices[0])?, [imp.vertices[1]]);
    let out = nodus::export_matrix_market_string(&snap, "links", MatrixMarketOptions { field: Field::Pattern, symmetric: false })?;
    assert!(out.starts_with("%%MatrixMarket matrix coordinate pattern general"));

    // A rejected file leaves the database untouched and names the stage and the line.
    let bad = "%%MatrixMarket matrix coordinate pattern general\n3 3 1\n9 1\n";
    match nodus::import_matrix_market_str(&Database::open_in_memory(), bad, "links") {
        Err(Error::Format { format, stage, line, .. }) => {
            assert_eq!((format, stage), ("matrix-market", "ids"));
            assert!(line.is_some());
        }
        other => panic!("{other:?}"),
    }
    // [/matrix-market]

    // [csv]
    let vertices = "id,name,age,:label\nu1,alice,30,Person\nu2,bob,41,Person\n";
    let edges = "src,dst\nu1,u2\n";
    let mut opts = CsvOptions::default();
    opts.types.insert("age".into(), CsvType::Int); // declared; undeclared columns are inferred
    let db = Database::open_in_memory();
    let imp = nodus::import_csv_str(&db, vertices, edges, "knows", &opts)?;
    assert_eq!(imp.edges, 1);
    let alice = imp.vertices["u1"]; // external id -> VertexId
    let snap = db.snapshot();
    assert_eq!(snap.get_property(alice, "age")?, Some(Value::I64(30)));
    assert!(snap.has_label(alice, "Person")?);
    let (v_csv, e_csv) = nodus::export_csv_strings(&snap, "knows", &opts)?;
    assert!(v_csv.starts_with("id,") && e_csv.starts_with("src,dst"));
    // [/csv]

    // [hif]
    let hif = r#"{
      "network-type": "undirected",
      "nodes": [{"node": "a"}, {"node": "b"}, {"node": "c"}],
      "edges": [{"edge": "e1"}],
      "incidences": [{"edge": "e1", "node": "a"}, {"edge": "e1", "node": "b"}, {"edge": "e1", "node": "c"}]
    }"#;
    let db = Database::open_in_memory();
    let imp = nodus::import_hif_str(&db, hif, "collab")?;
    assert_eq!(imp.roles, ["member"]); // no `direction` in the file -> the default role
    let e1 = imp.hyperedges["e1"];
    let snap = db.snapshot();
    assert_eq!(snap.members("collab", e1, "member")?.len(), 3);
    let doc = nodus::export_hif_string(&snap, "collab")?;
    assert!(doc.contains("incidences"));
    // [/hif]
    Ok(())
}

fn snapshots_and_transactions() -> nodus::Result<()> {
    // [snapshots]
    let db = Database::open_in_memory();
    db.commit(|t| {
        t.declare_relation("r")?;
        t.add_vertex()?;
        Ok(())
    })?;
    let before = db.snapshot(); // O(1): an Arc clone
    assert_eq!(before.vertex_count(), 1);

    db.commit(|t| {
        t.add_vertex()?;
        Ok(())
    })?;
    assert_eq!(before.vertex_count(), 1); // a snapshot never changes
    assert_eq!(db.snapshot().vertex_count(), 2);
    assert!(db.snapshot().epoch() > before.epoch());
    // [/snapshots]

    // [transactions]
    // One writer at a time. write() blocks until the previous transaction is done;
    // try_write() fails instead of waiting.
    let mut t1 = db.write();
    assert!(matches!(db.try_write(), Err(Error::WriterBusy)));
    t1.add_vertex()?;
    t1.abort(); // or drop it: nothing was published
    assert_eq!(db.snapshot().vertex_count(), 2);

    // A closure that returns Err aborts; Ok commits.
    let failed = db.commit(|t| {
        let (a, b) = (t.add_vertex()?, t.add_vertex()?);
        t.add_edge("no-such-relation", a, b)?;
        Ok(())
    });
    assert!(matches!(failed, Err(Error::UnknownName(_))));
    assert_eq!(db.snapshot().vertex_count(), 2);

    // Reads inside a transaction see its own uncommitted writes.
    let mut t = db.write();
    let v = t.add_vertex()?;
    assert!(t.contains_vertex(v));
    assert!(!db.snapshot().contains_vertex(v));
    let stats = t.commit()?; // CommitStats: where the commit's time went
    assert!(db.snapshot().contains_vertex(v));
    let _ = stats.compactions;
    // [/transactions]

    // [policy]
    // Default: merge every relation to one level after every commit.
    assert_eq!(db.policy(), CompactionPolicy::EveryCommit);
    // LSM-style size tiering: cheaper commits, more levels to read.
    db.set_policy(CompactionPolicy::size_tiered(4, 2));
    // [/policy]
    Ok(())
}

fn threads() -> nodus::Result<()> {
    let Fx { db, alice, bob, carol, .. } = build()?;
    // [threads]
    // Database and Snapshot are cheap to clone and are Send + Sync. Many reader threads, one writer.
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Database>();
    assert_send_sync::<nodus::Snapshot>();
    let snap = db.snapshot();
    let readers: Vec<_> = (0..4)
        .map(|_| {
            let snap = snap.clone();
            std::thread::spawn(move || snap.neighbours_out("knows", alice).unwrap())
        })
        .collect();
    let writer = {
        let db = db.clone();
        std::thread::spawn(move || {
            db.commit(|t| {
                t.add_vertex()?;
                Ok(())
            })
        })
    };
    for r in readers {
        assert_eq!(r.join().unwrap(), [bob, carol]); // the snapshot did not move
    }
    writer.join().unwrap()?;
    // [/threads]
    Ok(())
}

fn sssp() -> nodus::Result<()> {
    let Fx { db, alice, bob, carol, dave, heidi, acme, .. } = build()?;
    let s = db.snapshot();
    // [sssp]
    // Weighted single-source shortest paths over `knows`. Weights come from a numeric vertex
    // property: with `WeightSide::Target`, the edge u -> v weighs the `age` stored at v.
    let r = s.sssp("knows", "age", WeightSide::Target, alice)?;
    assert_eq!(r.distance_to(alice), Some(0.0));
    assert_eq!(r.distance_to(bob), Some(41.0)); // alice -> bob
    assert_eq!(r.distance_to(carol), Some(29.0)); // alice -> carol beats alice -> bob -> carol (70)
    assert_eq!(r.distance_to(dave), Some(64.0)); // 29 + 35
    assert!(r.distance_to(heidi).is_some());
    // Unreachable vertices are absent; a non-numeric column and a reachable negative cycle are errors.
    assert_eq!(r.distance_to(acme), None); // an Org: not reachable over `knows`
    assert!(matches!(s.sssp("knows", "city", WeightSide::Target, alice), Err(Error::InvalidWeight(_))));
    // [/sssp]
    Ok(())
}

fn joins() -> nodus::Result<()> {
    let Fx { db, .. } = build()?;
    let s = db.snapshot();
    // [join]
    // Both operands must be row-valued (gathered); a join key must be a gathered column.
    let everyone = s.with_label("Person")?.gather(&["name", "city"])?;
    let zurich = s
        .with_label("Person")?
        .filter_mask("city", Predicate::Eq(Value::String("Zurich".into())))?
        .gather(&["name", "city"])?;
    let inner = everyone.join(&zurich, "city", "city", JoinKind::Inner)?;
    assert_eq!(inner.count(), 9); // 3 Zurich people x 3 Zurich people
    // A left join keeps unmatched left rows, padded on the right with `None`; a null key never matches.
    let left = everyone.join(&zurich, "city", "city", JoinKind::Left)?;
    assert_eq!(left.count(), 9 + 5); // + dave, erin, frank, heidi, and carol (no city)
    assert!(left.rows().iter().any(|r| r.left.is_some() && r.right.is_none()));
    assert_eq!(left.right_columns(), &["name".to_string(), "city".to_string()]);
    // A key that was not gathered is an error, not an empty result.
    assert!(matches!(everyone.join(&zurich, "nope", "city", JoinKind::Inner), Err(Error::UngatheredColumn(_))));
    // [/join]
    Ok(())
}

fn fork_guard() -> nodus::Result<()> {
    let Fx { db, .. } = build()?;
    // [fork-guard]
    // A Database records the pid that opened it. In that process the check is a no-op:
    db.check_fork()?;
    let snap = db.try_snapshot()?; // the non-panicking form of `snapshot()`
    let txn = db.try_write()?; // likewise for `write()`
    txn.abort();
    // In a forked child the same calls return this error (`write`/`snapshot` panic with its message):
    match db.check_fork() {
        Err(Error::ForkUnsafe { owner, current }) => panic!("opened in pid {owner}, used in pid {current}"),
        other => other?,
    }
    // [/fork-guard]
    drop(snap);
    Ok(())
}

fn sparse_column() -> nodus::Result<()> {
    // [iter-present]
    // `Column::iter_present` yields the same (index, value) pairs as `iter_entries`, but skips
    // unallocated chunks and scans validity bitmaps a word at a time: use it for sparse columns.
    let mut col = nodus_core::Column::new();
    col.set_at_index(3, Value::I64(7));
    col.set_at_index(1_000_000, Value::I64(9));
    let present: Vec<_> = col.iter_present().collect();
    assert_eq!(present, [(3, Value::I64(7)), (1_000_000, Value::I64(9))]);
    assert_eq!(present, col.iter_entries().collect::<Vec<_>>());
    // [/iter-present]
    Ok(())
}

fn errors() -> nodus::Result<()> {
    let Fx { db, alice, .. } = build()?;
    // [errors]
    let snap = db.snapshot();
    match snap.neighbours_out("friends", alice) {
        Err(Error::UnknownName(name)) => assert_eq!(name, "friends"),
        other => panic!("{other:?}"),
    }

    // A removed vertex's id is stale, even after its slot is reused.
    let mut txn = db.write();
    let v = txn.add_vertex()?;
    txn.remove_vertex(v)?;
    let w = txn.add_vertex()?; // may reuse v's slot
    assert_ne!(v, w);
    assert!(matches!(txn.set_label(v, "x"), Err(Error::StaleId(_))));
    txn.abort();

    // Wrong relation kind.
    let mut txn = db.write();
    assert!(matches!(
        txn.add_identified_edge("knows", alice, alice),
        Err(Error::WrongRelationKind { expected: "identified", .. })
    ));
    // Name collisions: one flat namespace for relations, hyper-relations and columns.
    assert!(matches!(txn.declare_relation("knows"), Err(Error::NameAlreadyExists(_))));
    // Display gives a one-line message; Error implements std::error::Error.
    let msg = txn.declare_relation("knows").unwrap_err().to_string();
    assert!(msg.contains("knows"));
    // [/errors]
    Ok(())
}

fn main() -> nodus::Result<()> {
    open_save_load()?;
    crud()?;
    hyperedges()?;
    golden_queries()?;
    owned_query()?;
    analytics()?;
    csr_export()?;
    interchange()?;
    snapshots_and_transactions()?;
    threads()?;
    sssp()?;
    joins()?;
    fork_guard()?;
    sparse_column()?;
    errors()?;
    println!("api_guide: all sections passed");
    Ok(())
}
