//! T-090's no-leak check.
//!
//! Two halves:
//!
//! 1. **Dependency graph.** `crates/nodus/Cargo.toml` (parsed with `toml`) and the resolved
//!    `cargo metadata` graph must show no `graphblas`/`graphblas-sys` among `nodus`'s
//!    *direct* dependencies (of any kind: normal, dev, build). Transitively they are of course
//!    present -- the engine is GraphBLAS -- which is exactly why the check is on the direct
//!    edge: a type from a crate you do not depend on cannot be named in your public API.
//! 2. **Every public type is used** from this test, which compiles against `nodus` alone
//!    (this test crate's only dependencies are `nodus` and `toml`). If any public signature
//!    named a `graphblas` type, calling it here would require that crate to resolve the type,
//!    and the `Cargo.toml` check above forbids adding it.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Command;

use nodus::{
    explain, BridgeKind, ColumnKind, CommitStats, CompactionPolicy, ComembershipForm, CsrView, Database, Direction,
    EdgeId, Error, Executor, HifImport, HyperEdgeQuery, MaxHops, Plan, PlanOp, PlanStep, Predicate, QueryResult,
    QuerySource, QuerySpec, QueryStep, RelationKind, Result, RoleOp, Row, RowQuery, Snapshot, StaleId, StepKind,
    Value, VertexId, VertexQuery, WriteTxn,
};

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn cargo_toml_has_no_direct_graphblas_dependency() {
    let text = std::fs::read_to_string(manifest_dir().join("Cargo.toml")).unwrap();
    let doc: toml::Value = text.parse().unwrap();
    let mut direct = BTreeSet::new();
    for table in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(t) = doc.get(table).and_then(|t| t.as_table()) {
            for (name, spec) in t {
                // A renamed dependency (`foo = { package = "graphblas" }`) counts by its
                // package name.
                let pkg = spec
                    .as_table()
                    .and_then(|s| s.get("package"))
                    .and_then(|p| p.as_str())
                    .unwrap_or(name.as_str());
                direct.insert(pkg.to_string());
            }
        }
    }
    // Target-specific dependency tables, if any were ever added.
    if let Some(targets) = doc.get("target").and_then(|t| t.as_table()) {
        for (_, cfg) in targets {
            for table in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if let Some(t) = cfg.get(table).and_then(|t| t.as_table()) {
                    direct.extend(t.keys().cloned());
                }
            }
        }
    }
    assert!(!direct.is_empty(), "expected some direct dependencies");
    for d in &direct {
        assert!(!d.starts_with("graphblas"), "nodus/Cargo.toml directly depends on {d}: forbidden by T-090");
    }
    assert!(direct.contains("nodus-core") && direct.contains("nodus-algo") && direct.contains("nodus-store"));
}

#[test]
fn cargo_metadata_shows_no_direct_graphblas_dependency() {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--no-deps", "--offline"])
        .current_dir(manifest_dir())
        .output()
        .expect("run cargo metadata");
    assert!(out.status.success(), "cargo metadata failed: {}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8(out.stdout).unwrap();
    // A minimal, dependency-free scan of the JSON: find the `nodus` package's `dependencies`
    // array and collect the `"name"` fields inside it.
    let pkg_start = text.find("\"name\":\"nodus\",").expect("nodus package in metadata");
    let deps_start = text[pkg_start..].find("\"dependencies\":[").expect("dependencies array") + pkg_start;
    let deps_end = text[deps_start..].find("],\"targets\"").map(|i| i + deps_start).unwrap_or(text.len());
    let deps = &text[deps_start..deps_end];
    let names: Vec<&str> = deps.split("\"name\":\"").skip(1).map(|s| s.split('"').next().unwrap()).collect();
    assert!(names.contains(&"nodus-core"), "parsed deps: {names:?}");
    for n in &names {
        assert!(!n.starts_with("graphblas"), "cargo metadata: nodus directly depends on {n}");
    }
}

/// Exercises every public type and every public method at least once, from a crate that
/// cannot see GraphBLAS. Also the facade's functional smoke test.
#[test]
fn every_public_type_is_usable_without_graphblas() -> Result<()> {
    let db: Database = Database::with_policy(CompactionPolicy::EveryCommit);
    assert_eq!(db.policy(), CompactionPolicy::EveryCommit);
    db.set_policy(CompactionPolicy::size_tiered(4, 3));
    db.set_policy(CompactionPolicy::EveryCommit);

    let stats: CommitStats = db.commit(|txn: &mut WriteTxn| {
        txn.declare_relation("knows")?;
        txn.declare_identified_relation("sent")?;
        txn.declare_hyper_relation("meeting", &["organizer", "attendee"])?;
        txn.declare_column("age")?;
        Ok(())
    })?;
    assert_eq!(stats.relations_merged + stats.relations_reused, 3);

    let mut txn = db.write();
    assert!(matches!(db.try_write(), Err(Error::WriterBusy)));
    let a: VertexId = txn.add_vertex()?;
    let b = txn.add_vertex()?;
    let c = txn.add_vertex()?;
    let d = txn.add_vertex()?;
    txn.set_label(a, "Person")?;
    txn.set_label(b, "Person")?;
    txn.set_label(c, "Person")?;
    txn.set_label(d, "Bot")?;
    txn.remove_label(d, "Bot")?;
    txn.remove_label(d, "NeverSet")?;
    assert!(!txn.has_label(d, "Bot")?);
    txn.set_property(a, "age", Value::I64(30))?;
    txn.set_property(b, "age", Value::I64(41))?;
    txn.set_property(c, "name", Value::String("carol".into()))?;
    assert_eq!(txn.get_property(a, "age")?, Some(Value::I64(30)));
    assert!(txn.add_edge("knows", a, b)?);
    assert!(!txn.add_edge("knows", a, b)?);
    assert!(txn.add_edge("knows", b, c)?);
    assert!(txn.add_edge("knows", c, d)?);
    assert!(txn.has_edge("knows", a, b)?);
    assert!(txn.remove_edge("knows", c, d)?);
    let e1: EdgeId = txn.add_identified_edge("sent", a, b)?;
    let e2 = txn.add_identified_edge("sent", a, b)?;
    assert_ne!(e1, e2);
    assert!(txn.remove_identified_edge("sent", a, b, e2)?);
    assert!(txn.has_edge("sent", a, b)?);
    let m = txn.add_hyperedge("meeting", &[("organizer", &[a]), ("attendee", &[b, c])])?;
    assert!(txn.add_member("meeting", m, "attendee", d)?);
    assert!(txn.remove_member("meeting", m, "attendee", d)?);
    assert_eq!(txn.members("meeting", m, "attendee")?, vec![b, c]);
    let m2 = txn.add_hyperedge("meeting", &[("organizer", &[d])])?;
    txn.remove_hyperedge("meeting", m2)?;
    assert!(matches!(txn.members("meeting", m2, "organizer"), Err(Error::StaleId(StaleId { .. }))));
    assert_eq!(txn.relation_kind("meeting"), Some(RelationKind::Hyper));
    assert!(matches!(txn.add_edge("meeting", a, b), Err(Error::WrongRelationKind { .. })));
    assert!(matches!(txn.add_edge("nope", a, b), Err(Error::UnknownName(_))));
    assert!(matches!(
        txn.add_hyperedge("meeting", &[("chair", &[a])]),
        Err(Error::UnknownRole { ref hyper, ref role }) if hyper == "meeting" && role == "chair"
    ));
    assert!(matches!(txn.declare_relation("knows"), Err(Error::NameAlreadyExists(_))));
    assert!(matches!(txn.declare_hyper_relation("h", &[]), Err(Error::InvalidRoles(_))));
    assert!(txn.contains_vertex(d));
    txn.remove_vertex(d)?;
    assert!(!txn.contains_vertex(d));
    txn.commit()?;

    // Abort path.
    let mut t2 = db.write();
    let ghost = t2.add_vertex()?;
    t2.abort();
    assert!(!db.snapshot().contains_vertex(ghost));

    let snap: Snapshot = db.snapshot();
    assert_eq!(snap.epoch(), 2);
    assert_eq!(snap.vertex_count(), 3);
    assert_eq!(snap.vertices(), vec![a, b, c]);
    assert!(snap.contains_vertex(a) && !snap.contains_vertex(d));
    assert_eq!(snap.slot_of(a)?, 0);
    assert_eq!(snap.vertex_at_slot(0), Some(a));
    assert_eq!(snap.vertex_at_slot(3), None);
    assert_eq!(snap.hyperedge_slot_of(m)?, 2);
    assert_eq!(snap.relation_kind("sent"), Some(RelationKind::Identified));
    assert_eq!(
        snap.relations(),
        vec![("knows".to_string(), RelationKind::Structural), ("sent".to_string(), RelationKind::Identified)]
    );
    assert_eq!(snap.hyper_relations(), vec!["meeting".to_string()]);
    assert_eq!(snap.roles("meeting")?, vec!["organizer".to_string(), "attendee".to_string()]);
    assert_eq!(snap.columns(), vec!["age".to_string(), "name".to_string()]);
    assert_eq!(snap.labels(), vec!["Bot".to_string(), "Person".to_string()]);
    assert!(snap.has_label(a, "Person")?);
    assert_eq!(snap.labels_of(a)?, vec!["Person".to_string()]);
    assert_eq!(snap.get_property(b, "age")?, Some(Value::I64(41)));
    assert_eq!(snap.get_property(c, "age")?, None);
    let _kind: ColumnKind = ColumnKind::I64;
    assert_eq!(snap.neighbours_out("knows", a)?, vec![b]);
    assert_eq!(snap.neighbours_in("knows", b)?, vec![a]);
    assert_eq!(snap.degree_out("knows", b)?, 1);
    assert_eq!(snap.degree_in("knows", a)?, 0);
    assert!(snap.has_edge("knows", a, b)? && !snap.has_edge("knows", b, a)?);
    assert_eq!(snap.edges_between("sent", a, b)?, vec![e1]);
    assert_eq!(snap.neighbours_out("sent", a)?, vec![b]);
    assert_eq!(snap.incident("meeting", a, "organizer")?, vec![m]);
    assert_eq!(snap.members("meeting", m, "attendee")?, vec![b, c]);
    assert!(snap.is_member("meeting", m, "organizer", a)?);
    assert!(matches!(snap.neighbours_out("meeting", a), Err(Error::WrongRelationKind { .. })));
    assert!(matches!(snap.get_property(d, "age"), Err(Error::StaleId(_))));

    // Typed builder.
    let q: VertexQuery<'_> = snap.with_label("Person")?;
    let q = q.expand("knows", Direction::Forward)?;
    assert_eq!(q.vertices(), vec![b, c]);
    let plan: &[PlanOp] = q.plan();
    assert_eq!(plan.len(), 2);
    let other = snap.from_vertices([c])?;
    let q = q.intersect(&other).union(&other);
    assert_eq!(q.vertices(), vec![c]);
    let rows: RowQuery<'_> = snap
        .label_scan("age", Predicate::IsNotNull)?
        .filter_mask("age", Predicate::Ne(Value::I64(0)))?
        .reach(&["knows", "sent"], 0, MaxHops::Unbounded, Direction::Forward)?
        .hyper_expand("meeting", "organizer", "attendee")?
        .comembership("meeting", "attendee", "organizer", ComembershipForm::matrix_default())?
        .gather(&["age", "name"])?
        .project(&["age"])?
        .limit(10);
    assert_eq!(rows.columns(), &["age".to_string()]);
    let row: &Row = &rows.rows()[0];
    assert_eq!(row.vertex, a);
    assert_eq!(rows.rows().len(), 1);
    let back = rows.collect();
    assert_eq!(back.count(), 1);
    assert_eq!(snap.reach(&["knows"], [a], 1, MaxHops::Bounded(2), Direction::Forward)?, vec![b, c]);
    assert_eq!(snap.gather([c, a], &["name"])?.len(), 2);
    let h: HyperEdgeQuery<'_> = snap.hyperedges_where("meeting", "organizer", a)?;
    let h = h.and_role("attendee", b)?.or_role("attendee", c)?;
    assert_eq!(h.edges(), vec![m]);
    assert_eq!(h.members("attendee")?, vec![b, c]);
    let _ops: &[RoleOp] = h.plan();
    assert_eq!(h.count(), 1);

    // Owned form, plan equality with the typed builder, D-28 plan view.
    let spec: QuerySpec = QuerySpec::label_scan(&nodus::label_column("Person"), Predicate::Eq(Value::Bool(true)))
        .push(QueryStep::Expand { relation: "knows".into(), dir: Direction::Forward })
        .push(QueryStep::Intersect { other: Box::new(QuerySpec::from_vertices(vec![c])) })
        .push(QueryStep::Gather { columns: vec!["age".into()] })
        .push(QueryStep::Limit { n: 5 })
        .push(QueryStep::Collect);
    assert!(!spec.ends_in_rows());
    let _src: &QuerySource = &spec.source;
    let res: QueryResult = snap.execute(&spec)?;
    assert_eq!(res.vertices, vec![c]);
    assert_eq!(res.count(), 1);
    let typed = snap
        .with_label("Person")?
        .expand("knows", Direction::Forward)?
        .intersect(&snap.from_vertices([c])?)
        .gather(&["age"])?
        .limit(5)
        .collect();
    assert_eq!(res.plan, typed.plan());
    let built: Plan = Plan::build(&res.plan);
    let steps: &[PlanStep] = built.steps();
    assert!(steps.iter().any(|s| matches!(s.kind, StepKind::Bridge(BridgeKind::Bind))));
    assert!(steps.iter().any(|s| matches!(s.kind, StepKind::Executor(Executor::Relational))));
    assert!(explain(&res.plan).contains("Collect"));
    let bad = QuerySpec::from_vertices(vec![a]).push(QueryStep::Limit { n: 1 });
    assert!(snap.execute(&bad).is_err());
    let rows_spec = QuerySpec::from_vertices(vec![a, b]).push(QueryStep::Gather { columns: vec!["age".into()] });
    assert!(rows_spec.ends_in_rows());
    assert_eq!(snap.execute(&rows_spec)?.rows.unwrap().len(), 2);

    // CSR export.
    let csr: CsrView = snap.csr("knows")?;
    assert!(csr.is_zero_copy());
    assert_eq!(csr.level_count(), 1);
    assert_eq!(csr.shape(), (16, 16));
    assert_eq!(csr.nnz(), 2);
    assert_eq!(csr.indptr().len(), 17);
    assert_eq!(csr.indices(), &[1, 2]);
    assert!(csr.values().is_none());
    let (p, i) = csr.data_ptrs();
    assert_eq!(p, csr.indptr().as_ptr() as usize);
    assert_eq!(i, csr.indices().as_ptr() as usize);
    let ident = snap.csr("sent")?;
    assert_eq!(ident.values(), Some(&[e1.to_raw()][..]));
    let inc = snap.incidence_csr("meeting", "attendee")?;
    assert_eq!(inc.nnz(), 2);
    assert_eq!(inc.indices(), &[2, 2]);
    assert!(matches!(snap.incidence_csr("meeting", "chair"), Err(Error::UnknownRole { .. })));
    assert!(matches!(snap.csr("meeting"), Err(Error::WrongRelationKind { .. })));

    // Save / load.
    let dir = std::env::temp_dir().join(format!("nodus-facade-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(db.save(&dir)?, 0);
    assert_eq!(db.save(&dir)?, 1);
    let db2 = Database::load(&dir)?;
    let s2 = db2.snapshot();
    assert_eq!(s2.vertices(), vec![a, b, c]);
    assert_eq!(s2.neighbours_out("knows", a)?, vec![b]);
    assert_eq!(s2.edges_between("sent", a, b)?, vec![e1]);
    assert_eq!(s2.members("meeting", m, "attendee")?, vec![b, c]);
    assert_eq!(s2.get_property(c, "name")?, Some(Value::String("carol".into())));
    assert!(s2.has_label(a, "Person")?);
    let empty = Database::load(dir.join("does-not-exist-yet"))?;
    assert_eq!(empty.snapshot().vertex_count(), 0);
    std::fs::remove_dir_all(&dir)?;

    // HIF.
    let hif = r#"{"network-type":"undirected","nodes":[{"node":"x","attrs":{"w":1.5}}],
        "edges":[{"edge":"e"}],"incidences":[{"edge":"e","node":"x"},{"edge":"e","node":"y"}]}"#;
    let report: HifImport = nodus::import_hif_str(&db, hif, "hif")?;
    assert_eq!(report.incidences, 2);
    assert_eq!(report.vertices.len(), 2);
    let s3 = db.snapshot();
    assert_eq!(s3.members("hif", report.hyperedges["e"], "member")?.len(), 2);
    assert_eq!(s3.get_property(report.vertices["x"], "w")?, Some(Value::F64(1.5)));

    // Error display and source.
    let err: Error = Error::Internal("x".into());
    assert!(err.to_string().contains("internal"));
    assert!(std::error::Error::source(&Error::Io(std::io::Error::other("io"))).is_some());
    Ok(())
}

#[test]
fn size_tiered_policy_yields_merged_csr_view() -> Result<()> {
    let db = Database::with_policy(CompactionPolicy::size_tiered(1, 8));
    let mut txn = db.write();
    txn.declare_relation("r")?;
    let vs: Vec<VertexId> = (0..4).map(|_| txn.add_vertex().unwrap()).collect();
    txn.commit()?;
    for k in 0..3 {
        let mut txn = db.write();
        txn.add_edge("r", vs[k], vs[k + 1])?;
        txn.commit()?;
    }
    let snap = db.snapshot();
    let csr = snap.csr("r")?;
    assert!(csr.level_count() > 1, "size-tiered with min_levels=8 must leave several levels");
    assert!(!csr.is_zero_copy());
    assert_eq!(csr.nnz(), 3);
    assert_eq!(csr.indices(), &[1, 2, 3]);
    assert_eq!(csr.indptr()[..5], [0, 1, 2, 3, 3]);
    Ok(())
}
