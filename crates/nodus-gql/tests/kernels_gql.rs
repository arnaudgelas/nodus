//! `CALL` kernels beyond the first batch: weighted `sssp` and the hypergraph kernels, each
//! checked against the independent naive evaluator in `tests/common` and, where a closed form
//! is easy to state by hand, against literal answers; plus the refusals and why. Also the
//! pushdown of ordered predicates into the engine.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::*;
use nodus::{QueryStep, Value};
use nodus_gql::{compile, execute, Cell, GqlError, Output};

fn table(fx: &Fx, text: &str) -> (Vec<String>, Vec<Vec<Cell>>) {
    let snap = fx.db.snapshot();
    match execute(&snap, text).unwrap_or_else(|e| panic!("{text}: {e}")) {
        Output::Table { columns, rows } => (columns, rows),
        other => panic!("{text}: expected a table, got {other:?}"),
    }
}

fn err(fx: &Fx, text: &str) -> GqlError {
    let snap = fx.db.snapshot();
    execute(&snap, text).expect_err(text)
}

fn name(fx: &Fx, c: &Cell) -> &'static str {
    match c {
        Cell::Vertex(v) => fx.names_of(&[*v])[0],
        other => panic!("expected a vertex cell, got {other:?}"),
    }
}

fn edge_index(fx: &Fx, c: &Cell) -> usize {
    match c {
        Cell::Edge(e) => fx.meetings.iter().position(|m| m == e).expect("a meeting hyperedge"),
        other => panic!("expected an edge cell, got {other:?}"),
    }
}

fn int(c: &Cell) -> i64 {
    match c {
        Cell::Value(Value::I64(n)) => *n,
        other => panic!("expected an integer, got {other:?}"),
    }
}

fn float(c: &Cell) -> f64 {
    match c {
        Cell::Value(Value::F64(x)) => *x,
        other => panic!("expected a float, got {other:?}"),
    }
}

// ------------------------------------------------------------------------------- sssp

fn sssp(fx: &Fx, seed: &str, args: &str) -> BTreeMap<&'static str, f64> {
    let q = format!("MATCH (a:Person) WHERE a.name = '{seed}' CALL sssp(knows, {args})");
    let (cols, rows) = table(fx, &q);
    assert_eq!(cols, ["vertex", "distance"]);
    rows.iter().map(|r| (name(fx, &r[0]), float(&r[1]))).collect()
}

#[test]
fn sssp_matches_the_naive_evaluator_and_literal_answers() {
    let fx = build();
    // Literal, by hand: cost of entering a vertex is its age; alice -> carol (29) beats
    // alice -> bob -> carol (41 + 29).
    let target = sssp(&fx, "alice", "age, a");
    let want: BTreeMap<&str, f64> = [
        ("alice", 0.0),
        ("bob", 41.0),
        ("carol", 29.0),
        ("dave", 64.0),
        ("erin", 116.0),
        ("frank", 139.0),
        ("grace", 183.0),
        ("heidi", 221.0),
    ]
    .into();
    assert_eq!(target, want);
    assert_eq!(target, sssp(&fx, "alice", "age, a, 'target'"), "target is the default side");
    assert_eq!(target, naive_sssp("alice", true));

    // Leaving cost: the weight of u -> v is age(u).
    let source = sssp(&fx, "alice", "'age', a, source");
    let want: BTreeMap<&str, f64> = [
        ("alice", 0.0),
        ("bob", 30.0),
        ("carol", 30.0),
        ("dave", 59.0),
        ("erin", 94.0),
        ("frank", 146.0),
        ("grace", 169.0),
        ("heidi", 213.0),
    ]
    .into();
    assert_eq!(source, want);
    assert_eq!(source, naive_sssp("alice", false));

    // Every seed agrees with the naive evaluator (heidi reaches only itself).
    for (n, ..) in PEOPLE {
        assert_eq!(sssp(&fx, n, "age, a"), naive_sssp(n, true), "seed {n}");
        assert_eq!(sssp(&fx, n, "age, a, source"), naive_sssp(n, false), "seed {n}");
    }
    assert_eq!(sssp(&fx, "heidi", "age, a").len(), 1);

    // The seed comes from a relational predicate, like bfs.
    let (_, rows) = table(&fx, "MATCH (a:Person) WHERE a.age = 41 CALL sssp(knows, age, a)");
    assert_eq!(rows.len(), 7, "bob reaches carol .. heidi and himself");
}

#[test]
fn sssp_refusals() {
    let fx = build();
    let bind = |t: &str| assert!(matches!(err(&fx, t), GqlError::Bind(_)), "{t}: {}", err(&fx, t));
    bind("CALL sssp(knows, age, a)"); // no MATCH to seed it
    bind("MATCH (a:Person) CALL sssp(knows, age)"); // arity
    bind("MATCH (a:Person) CALL sssp(knows, age, a, target, extra)");
    bind("MATCH (a:Person) CALL sssp(knows, age, a, sideways)");
    bind("MATCH (a:Person) CALL sssp(knows, 3, a)"); // column must be a name
    bind("MATCH (a:Person) CALL sssp(knows, age, 'a')"); // seed must be a variable
    bind("MATCH (a:Person) CALL sssp(knows, age, nobody)"); // unbound seed variable

    // Not exactly one seed vertex.
    let e = err(&fx, "MATCH (a:Person) CALL sssp(knows, age, a)");
    assert!(matches!(&e, GqlError::Eval(m) if m.contains("sssp needs exactly one seed vertex")), "{e}");
    let e = err(&fx, "MATCH (a:Person) WHERE a.age > 100 CALL sssp(knows, age, a)");
    assert!(matches!(&e, GqlError::Eval(m) if m.contains("produced 0")), "{e}");

    // Engine refusals pass through typed: unknown relation / column, non-numeric column,
    // hyper-relation given to a binary kernel.
    for t in [
        "MATCH (a:Person) WHERE a.name = 'alice' CALL sssp(nope, age, a)",
        "MATCH (a:Person) WHERE a.name = 'alice' CALL sssp(knows, nope, a)",
        "MATCH (a:Person) WHERE a.name = 'alice' CALL sssp(knows, name, a)",
        "MATCH (a:Person) WHERE a.name = 'alice' CALL sssp(meeting, age, a)",
    ] {
        assert!(matches!(err(&fx, t), GqlError::Engine(_)), "{t}: {}", err(&fx, t));
    }
}

#[test]
fn pagerank_arguments_are_validated() {
    let fx = build();
    for t in [
        "CALL pagerank(knows, 1.5)",
        "CALL pagerank(knows, 0.85, 0.0)",
        "CALL pagerank(knows, 0.85, 0.001, 0)",
        "CALL pagerank(knows, 0.85, 0.001, 2.5)",
        "CALL pagerank(knows, 'x')",
        "CALL pagerank(knows, 0.85, 0.001, 10, 1)",
    ] {
        assert!(matches!(err(&fx, t), GqlError::Bind(_)), "{t}: {}", err(&fx, t));
    }
    let (_, rows) = table(&fx, "CALL pagerank(knows, 0.85, 0.000001, 50)");
    let total: f64 = rows.iter().map(|r| float(&r[1])).sum();
    assert!((total - 1.0).abs() < 1e-6, "ranks sum to one, got {total}");
}

// ----------------------------------------------------------------------- hypergraph kernels

fn degrees(fx: &Fx, q: &str) -> BTreeMap<&'static str, i64> {
    let (cols, rows) = table(fx, q);
    assert_eq!(cols, ["vertex", "hyperdegree"]);
    rows.iter().map(|r| (name(fx, &r[0]), int(&r[1]))).filter(|(_, d)| *d > 0).collect()
}

#[test]
fn hyperdegree_and_size_match_the_naive_evaluator_and_literal_answers() {
    let fx = build();
    let ms = meeting_members();
    let mut want: BTreeMap<&str, i64> = BTreeMap::new();
    for m in &ms {
        for v in m {
            *want.entry(*v).or_default() += 1;
        }
    }
    // Literal: alice, bob, carol, dave are in two meetings each, erin in one.
    let literal: BTreeMap<&str, i64> = [("alice", 2), ("bob", 2), ("carol", 2), ("dave", 2), ("erin", 1)].into();
    assert_eq!(want, literal);
    assert_eq!(degrees(&fx, "CALL hyperdegree(meeting)"), literal);
    assert_eq!(degrees(&fx, "CALL hyperdegree(meeting, organizer, attendee)"), literal, "explicit roles");
    assert_eq!(degrees(&fx, "CALL hyperdegree(meeting, 'attendee')").get("alice"), None, "alice only organises");
    assert_eq!(degrees(&fx, "CALL hyperdegree(meeting, organizer)"), BTreeMap::from([("alice", 2), ("bob", 1)]));

    let (cols, rows) = table(&fx, "CALL hyperedge_size(meeting)");
    assert_eq!(cols, ["hyperedge", "size"]);
    let sizes: Vec<(usize, i64)> = rows.iter().map(|r| (edge_index(&fx, &r[0]), int(&r[1]))).collect();
    assert_eq!(sizes, ms.iter().enumerate().map(|(i, m)| (i, m.len() as i64)).collect::<Vec<_>>());
    assert_eq!(sizes, vec![(0, 3), (1, 3), (2, 3)]);

    let (cols, rows) = table(&fx, "CALL hyperdegree_summary(meeting)");
    assert_eq!(cols, ["vertex_min", "vertex_max", "vertex_mean", "edge_min", "edge_max", "edge_mean"]);
    let r = &rows[0];
    assert_eq!((int(&r[3]), int(&r[4])), (3, 3));
    assert!((float(&r[5]) - 3.0).abs() < 1e-12);
    assert_eq!(int(&r[1]), 2);
    assert!(float(&r[2]) > 0.0 && float(&r[2]) <= 2.0);
}

fn partition_of_vertices(fx: &Fx, q: &str) -> BTreeSet<Vec<&'static str>> {
    let (cols, rows) = table(fx, q);
    assert_eq!(cols, ["vertex", "component"]);
    let mut by: BTreeMap<&str, Vec<&'static str>> = BTreeMap::new();
    let rep_names: Vec<(&'static str, &'static str)> =
        rows.iter().map(|r| (name(fx, &r[0]), name(fx, &r[1]))).collect();
    for (v, rep) in &rep_names {
        by.entry(*rep).or_default().push(*v);
    }
    // The representative is itself a member of its component.
    for (rep, members) in &by {
        assert!(members.contains(rep), "{q}: representative {rep} not in {members:?}");
    }
    by.into_values()
        .map(|mut g| {
            g.sort_unstable();
            g
        })
        .collect()
}

fn naive_vertex_partition(s: usize) -> BTreeSet<Vec<&'static str>> {
    let ms = meeting_members();
    let verts: Vec<&'static str> = ms.iter().flatten().copied().collect::<BTreeSet<_>>().into_iter().collect();
    let shared = |a: &str, b: &str| ms.iter().filter(|m| m.contains(a) && m.contains(b)).count();
    components(verts.len(), |i, j| i != j && shared(verts[i], verts[j]) >= s)
        .into_iter()
        .map(|g| {
            let mut v: Vec<&str> = g.into_iter().map(|i| verts[i]).collect();
            v.sort_unstable();
            v
        })
        .collect()
}

#[test]
fn s_components_match_the_naive_evaluator_on_both_sides() {
    let fx = build();
    // Vertex side. The engine labels every vertex of the view, so isolated ones appear as
    // singletons; the naive partition is over vertices that are in some meeting.
    for s in 1..=3usize {
        let got = partition_of_vertices(&fx, &format!("CALL s_components(meeting, {s}, vertices)"));
        let in_a_meeting: BTreeSet<&str> = meeting_members().iter().flatten().copied().collect();
        let got: BTreeSet<Vec<&str>> = got
            .into_iter()
            .map(|g| g.into_iter().filter(|v| in_a_meeting.contains(v)).collect::<Vec<_>>())
            .filter(|g: &Vec<&str>| !g.is_empty())
            .collect();
        assert_eq!(got, naive_vertex_partition(s), "s = {s}");
    }
    // Literal: s = 1 joins everyone; s = 2 only bob and carol (they share m0 and m1).
    let s1 = naive_vertex_partition(1);
    assert_eq!(s1, BTreeSet::from([vec!["alice", "bob", "carol", "dave", "erin"]]));
    let s2 = naive_vertex_partition(2);
    assert!(s2.contains(&vec!["bob", "carol"]));
    assert_eq!(s2.len(), 4);

    // Hyperedge side (components of the s-line graph): m0 ~ m1 share {bob, carol}; m0 ~ m2
    // share {alice}; m1 ~ m2 share {dave}.
    let hyperedge_partition = |q: &str| -> BTreeSet<Vec<usize>> {
        let (cols, rows) = table(&fx, q);
        assert_eq!(cols, ["hyperedge", "component"]);
        let mut by: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for r in &rows {
            by.entry(edge_index(&fx, &r[1])).or_default().push(edge_index(&fx, &r[0]));
        }
        by.into_values().collect()
    };
    let ms = meeting_members();
    for s in 1..=4usize {
        let want: BTreeSet<Vec<usize>> =
            components(ms.len(), |i, j| i != j && ms[i].intersection(&ms[j]).count() >= s).into_iter().collect();
        assert_eq!(hyperedge_partition(&format!("CALL s_components(meeting, {s}, hyperedges)")), want, "s = {s}");
    }
    assert_eq!(hyperedge_partition("CALL s_components(meeting, 1, 'hyperedges')"), BTreeSet::from([vec![0, 1, 2]]));
    assert_eq!(hyperedge_partition("CALL s_components(meeting, 2, hyperedges)"), BTreeSet::from([vec![0, 1], vec![2]]));
    assert_eq!(
        hyperedge_partition("CALL s_components(meeting, 4, hyperedges)"),
        BTreeSet::from([vec![0], vec![1], vec![2]])
    );
}

#[test]
fn hyper_clustering_matches_the_naive_evaluator() {
    let fx = build();
    let (cols, rows) = table(&fx, "CALL hyper_clustering(meeting)");
    assert_eq!(cols, ["vertex", "coefficient"]);
    let got: BTreeMap<&str, f64> = rows.iter().map(|r| (name(&fx, &r[0]), float(&r[1]))).collect();
    let mut eligible = Vec::new();
    for v in ["alice", "bob", "carol", "dave", "erin"] {
        match naive_clustering(v) {
            Some(c) => {
                eligible.push(c);
                assert!((got[v] - c).abs() < 1e-12, "{v}: engine {} vs naive {c}", got[v]);
            }
            None => assert!(got.get(v).is_none_or(|c| *c == 0.0), "{v} has fewer than two neighbours"),
        }
    }
    let (cols, rows) = table(&fx, "CALL hyper_clustering_mean(meeting, 1000000)");
    assert_eq!(cols, ["mean_coefficient"]);
    let mean = eligible.iter().sum::<f64>() / eligible.len() as f64;
    assert!((float(&rows[0][0]) - mean).abs() < 1e-12);
    // Literal: bob's neighbours are alice, carol, dave; carol~dave (m1), alice~carol (m0),
    // alice~dave (m2): a full triangle, coefficient 1.
    assert!((got["bob"] - 1.0).abs() < 1e-12);
}

#[test]
fn hyper_kernel_refusals() {
    let fx = build();
    let bind = |t: &str| assert!(matches!(err(&fx, t), GqlError::Bind(_)), "{t}: {}", err(&fx, t));
    bind("CALL s_components(meeting)");
    bind("CALL s_components(meeting, 1)");
    bind("CALL s_components(meeting, 0, vertices)"); // s >= 1
    bind("CALL s_components(meeting, 1.5, vertices)");
    bind("CALL s_components(meeting, 1, sideways)");
    bind("CALL s_components(meeting, 1, vertices, 0)"); // budget must be positive
    bind("CALL s_components(meeting, 1, vertices, 5, 6)"); // one budget only
    bind("CALL s_components(meeting, 1, vertices, 1.5)");
    bind("CALL hyperdegree(meeting, 3)"); // roles are names
    bind("CALL hyperdegree(meeting, 1.5)");
    bind("CALL hyper_clustering(meeting, true)");

    // A hyper kernel takes no seed.
    let e = err(&fx, "MATCH (a:Person) CALL hyperdegree(meeting)");
    assert!(matches!(&e, GqlError::Unsupported(m) if m.contains("takes no seed")), "{e}");

    // Engine refusals: binary relation, unknown relation, unknown role, a budget too small.
    for t in [
        "CALL hyperdegree(knows)",
        "CALL hyperdegree(nope)",
        "CALL hyperdegree(meeting, nope)",
        "CALL s_components(meeting, 1, vertices, 1)",
        "CALL hyper_clustering(meeting, 1)",
    ] {
        assert!(matches!(err(&fx, t), GqlError::Engine(_)), "{t}: {}", err(&fx, t));
    }
    // The binary kernels refuse a hyper-relation, typed.
    assert!(matches!(err(&fx, "CALL triangle_count(meeting)"), GqlError::Engine(_)));
}

#[test]
fn kernels_not_in_the_facade_are_explicitly_unsupported() {
    let fx = build();
    // The facade offers no s-walk / line-graph kernel beyond `s_components(.., hyperedges)`
    // (the connected components of the s-line graph), nor betweenness or closeness.
    for k in ["s_walk(meeting, 1)", "line_graph(meeting)", "betweenness(knows)", "closeness(knows)", "louvain(knows)"] {
        let e = err(&fx, &format!("CALL {k}"));
        assert!(matches!(&e, GqlError::Unsupported(m) if m.contains("unknown kernel")), "{k}: {e}");
    }
}

// ------------------------------------------------------------------ ordered predicate pushdown

#[test]
fn ordered_predicates_lower_to_engine_masks_not_gather_and_intersect() {
    let fx = build();
    let snap = fx.db.snapshot();
    for (q, n) in [
        ("MATCH (p:Person) WHERE p.age > 40 RETURN p", 1),
        ("MATCH (p:Person) WHERE p.age >= 30 AND p.age < 40 RETURN p", 2),
        ("MATCH (a:Person)-[:knows]->(x) WHERE x.age <= 30 RETURN x", 1),
    ] {
        let spec = compile(q).unwrap().spec(&snap).unwrap().unwrap();
        let masks = spec.steps.iter().filter(|s| matches!(s, QueryStep::FilterMask { .. })).count();
        assert!(masks >= n, "{q}: {:?}", spec.steps);
        assert!(
            !spec.steps.iter().any(|s| matches!(s, QueryStep::Intersect { .. })),
            "{q}: no gather + Intersect workaround any more: {:?}",
            spec.steps
        );
    }
    // A plan is data: it no longer depends on the snapshot's contents for ordered predicates.
    let c = compile("MATCH (p:Person) WHERE p.age > 40 RETURN p").unwrap();
    let empty = nodus::Database::open_in_memory();
    assert_eq!(
        format!("{:?}", c.spec(&snap).unwrap().unwrap().steps),
        format!("{:?}", c.spec(&empty.snapshot()).unwrap().unwrap().steps)
    );
}

#[test]
fn ordered_predicates_agree_with_the_naive_evaluator_across_types() {
    let fx = build();
    let o = Oracle;
    for t in [0, 23, 29, 30, 35, 44, 52, 99] {
        for (op, f) in [
            ("<", (|a: i64, t: i64| a < t) as fn(i64, i64) -> bool),
            ("<=", |a, t| a <= t),
            (">", |a, t| a > t),
            (">=", |a, t| a >= t),
        ] {
            let got = verts(&fx, &format!("MATCH (p:Person) WHERE p.age {op} {t} RETURN p"));
            assert_eq!(got, o.persons(|p| f(p.1, t)), "age {op} {t}");
        }
    }
    // A float literal against an integer column compares as numbers.
    assert_eq!(verts(&fx, "MATCH (p:Person) WHERE p.age > 40.5 RETURN p"), o.persons(|p| p.1 > 40));
    // Strings compare bytewise; a null city never matches (carol has none).
    assert_eq!(
        verts(&fx, "MATCH (p:Person) WHERE p.city >= 'Geneva' AND p.city < 'Zurich' RETURN p"),
        o.persons(|p| p.2.is_some_and(|c| ("Geneva".."Zurich").contains(&c)))
    );
    // A mixed-kind comparison matches nothing, as equality across kinds does.
    assert!(verts(&fx, "MATCH (p:Person) WHERE p.age < 'x' RETURN p").is_empty());
    assert!(verts(&fx, "MATCH (p:Person) WHERE p.name > 3 RETURN p").is_empty());
}
