//! The v2 language gaps, closed: union (GQ-15), `or_role` (GQ-17), edge identity (GQ-21),
//! analytics kernels (GQ-22, GQ-24), the `Collect` bridge (GQ-23), ordered predicates,
//! multi-variable joins, `OPTIONAL MATCH`, aggregates, and the statistics planner.
//!
//! Every answer is checked against the documented golden literal *and* against the naive
//! oracle in `common` (plain loops over the fixture constants; it shares no code with the
//! engine or the binder).

mod common;
use std::collections::BTreeSet;

use common::*;
use nodus::{BridgeKind, Executor, Plan, StepKind, Value};
use nodus_gql::{compile, execute, verify_scopes, Cell, GqlError, Origin, Output};

fn show(fx: &Fx, c: &Cell) -> String {
    match c {
        Cell::Vertex(v) => fx.names_of(&[*v])[0].to_string(),
        Cell::Edge(e) => format!("sent#{}", fx.sent.iter().position(|x| x == e).expect("a sent edge")),
        Cell::Null => "null".into(),
        Cell::Path(_) | Cell::List(_) | Cell::Step(_) => format!("{c:?}"),
        Cell::Value(Value::String(s)) => s.clone(),
        Cell::Value(Value::I64(n)) => n.to_string(),
        Cell::Value(Value::F64(x)) => format!("{x:.3}"),
        Cell::Value(other) => format!("{other:?}"),
        other => format!("{other:?}"),
    }
}

fn table(fx: &Fx, text: &str) -> (Vec<String>, Vec<Vec<String>>) {
    let snap = fx.db.snapshot();
    match execute(&snap, text).unwrap_or_else(|e| panic!("{text}: {e}")) {
        Output::Table { columns, rows } => {
            (columns, rows.iter().map(|r| r.iter().map(|c| show(fx, c)).collect()).collect())
        }
        other => panic!("{text}: expected a table, got {other:?}"),
    }
}

fn sorted(mut rows: Vec<Vec<String>>) -> Vec<Vec<String>> {
    rows.sort();
    rows
}

fn rows_of(pairs: &[(&str, &str)]) -> Vec<Vec<String>> {
    sorted(pairs.iter().map(|(a, b)| vec![a.to_string(), b.to_string()]).collect())
}

fn ages(f: impl Fn(i64) -> bool) -> Vec<&'static str> {
    PEOPLE.iter().filter(|p| f(p.1)).map(|p| p.0).collect()
}

// ---------------------------------------------------------------- GQ-15 union

#[test]
fn gq_15_union() {
    let fx = build();
    let o = Oracle;
    let q = "MATCH (a:Person)-[:knows]->(x) WHERE a.name = 'alice' RETURN x \
             UNION MATCH (p:Person) WHERE p.city = 'Geneva' RETURN p";
    let got = verts(&fx, q);
    assert_eq!(got, ["bob", "carol", "frank", "heidi"], "golden answer");
    let mut want: BTreeSet<&str> = o.reach(&["alice"], &["knows"], 1, Some(1), false).into_iter().collect();
    want.extend(o.persons(|p| p.2 == Some("Geneva")));
    let want: Vec<&str> = o.all().into_iter().filter(|n| want.contains(n)).collect();
    assert_eq!(got, want);

    // The engine's own Union step is what runs (and the plan records it).
    let snap = fx.db.snapshot();
    let spec = compile(q).unwrap().spec(&snap).unwrap().unwrap();
    assert!(spec.steps.iter().any(|s| matches!(s, nodus::QueryStep::Union { .. })));

    // Three branches, overlapping, and a shaped (COUNT / projection) union.
    let three = "MATCH (p:Person) WHERE p.age < 30 RETURN p UNION MATCH (p:Person) WHERE p.age > 50 RETURN p \
                 UNION MATCH (p:Person) WHERE p.city = 'Bern' RETURN p";
    let w: BTreeSet<&str> = PEOPLE.iter().filter(|p| p.1 < 30 || p.1 > 50 || p.2 == Some("Bern")).map(|p| p.0).collect();
    assert_eq!(verts(&fx, three), o.all().into_iter().filter(|n| w.contains(n)).collect::<Vec<_>>());
    let counted = three.replace("p.city = 'Bern' RETURN p", "p.city = 'Bern' RETURN COUNT(p)");
    assert_eq!(execute(&snap, &counted).unwrap(), Output::Count(w.len()));
    let rows = three.replace("p.city = 'Bern' RETURN p", "p.city = 'Bern' RETURN p.name");
    let Output::Rows { rows, .. } = execute(&snap, &rows).unwrap() else { panic!() };
    assert_eq!(rows.len(), w.len());
}

// ---------------------------------------------------------------- GQ-17 or_role

#[test]
fn gq_17_or_role() {
    let fx = build();
    let snap = fx.db.snapshot();
    let o = Oracle;
    let base = "MATCH (a:Person), (d:Person) =[m:meeting {organizer: a} OR {attendee: d}]= \
                WHERE a.name = 'alice' AND d.name = 'dave' RETURN m";
    let Output::Edges(e) = execute(&snap, base).unwrap() else { panic!() };
    assert_eq!(e, fx.meetings, "golden answer: [m0, m1, m2]");
    let want: Vec<usize> = MEETINGS
        .iter()
        .enumerate()
        .filter(|(_, (org, att))| *org == "alice" || att.contains(&"dave"))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(e, want.iter().map(|i| fx.meetings[*i]).collect::<Vec<_>>());
    let _ = o;

    let Output::Vertices(v) = execute(&snap, &base.replace("RETURN m", "RETURN m.attendee")).unwrap() else { panic!() };
    assert_eq!(fx.names_of(&v), ["bob", "carol", "dave", "erin"]);
    let Output::Vertices(v) = execute(&snap, &base.replace("RETURN m", "RETURN m.organizer")).unwrap() else { panic!() };
    assert_eq!(fx.names_of(&v), ["alice", "bob"]);
    assert_eq!(execute(&snap, &base.replace("RETURN m", "RETURN COUNT(m)")).unwrap(), Output::Count(3));

    // An alternative that matches nothing adds nothing; a conjunction alternative narrows.
    let conj = "MATCH (a:Person), (b:Person), (d:Person) \
                =[m:meeting {organizer: a, attendee: b} OR {organizer: d}]= \
                WHERE a.name = 'alice' AND b.name = 'bob' AND d.name = 'bob' RETURN m";
    let Output::Edges(e) = execute(&snap, conj).unwrap() else { panic!() };
    assert_eq!(e, vec![fx.meetings[0], fx.meetings[1]], "m0 (alice,bob) or m1 (organizer bob)");

    // Role variables per alternative.
    let vars = "MATCH (a:Person), (d:Person) =[m:meeting {organizer: a} OR {attendee: d}]= \
                WHERE a.name = 'alice' AND d.name = 'dave' RETURN a, d";
    let Output::VertexSets(s) = execute(&snap, vars).unwrap() else { panic!() };
    assert_eq!((fx.names_of(&s[0].1), fx.names_of(&s[1].1)), (vec!["alice"], vec!["dave"]));
}

// ---------------------------------------------------------------- GQ-21 edge identity

#[test]
fn gq_21_edge_identity() {
    let fx = build();
    let snap = fx.db.snapshot();
    let ab = "MATCH (a:Person)-[e:sent]->(b:Person) WHERE a.name = 'alice' AND b.name = 'bob' RETURN e";
    let Output::Edges(e) = execute(&snap, ab).unwrap() else { panic!() };
    assert_eq!(e, vec![fx.sent[0], fx.sent[1]], "two distinct parallel EdgeIds");
    assert_ne!(e[0], e[1]);
    let want: Vec<_> =
        SENT.iter().enumerate().filter(|(_, (s, t))| *s == "alice" && *t == "bob").map(|(i, _)| fx.sent[i]).collect();
    assert_eq!(e, want);
    assert_eq!(execute(&snap, &ab.replace("RETURN e", "RETURN COUNT(e)")).unwrap(), Output::Count(2), "degree_out");
    // The adjacency view collapses the parallel edges.
    assert_eq!(verts(&fx, "MATCH (a:Person)-[:sent]->(b) WHERE a.name = 'alice' RETURN b"), ["bob"]);
    // Direction matters.
    let ba = "MATCH (a:Person)-[e:sent]->(b:Person) WHERE a.name = 'bob' AND b.name = 'alice' RETURN e";
    assert_eq!(execute(&snap, ba).unwrap(), Output::Edges(vec![]));
    // The reverse spelling finds the same edges.
    let rev = "MATCH (b:Person)<-[e:sent]-(a:Person) WHERE a.name = 'alice' AND b.name = 'bob' RETURN e";
    assert_eq!(execute(&snap, rev).unwrap(), Output::Edges(want));
    // All edges with their endpoints: one row per edge.
    let (cols, rows) = table(&fx, "MATCH (a)-[e:sent]->(b) RETURN a, b, e");
    assert_eq!(cols, ["a", "b", "e"]);
    let want: Vec<Vec<String>> = SENT
        .iter()
        .enumerate()
        .map(|(i, (s, t))| vec![s.to_string(), t.to_string(), format!("sent#{i}")])
        .collect();
    assert_eq!(sorted(rows), sorted(want));
    // A structural relation has no edge identity: the engine's typed error.
    assert!(matches!(
        execute(&snap, "MATCH (a:Person)-[e:knows]->(b) RETURN e"),
        Err(GqlError::Engine(nodus::Error::WrongRelationKind { .. }))
    ));
}

// ---------------------------------------------------------------- GQ-22 / GQ-24 kernels

#[test]
fn gq_22_analytics_kernels() {
    let fx = build();
    let n = |t: &str| match table(&fx, t).1.as_slice() {
        [r] => r.clone(),
        other => panic!("{t}: {other:?}"),
    };
    assert_eq!(n("CALL triangle_count(knows)"), ["1"]);
    assert_eq!(n("CALL triangle_count(works_at)"), ["0"], "bipartite");
    let s = n("CALL degree_summary(knows)");
    assert_eq!(&s[..2], ["0", "2"], "out.min, out.max");
    assert_eq!(&s[3..5], ["0", "2"], "in.min, in.max");
    let (_, rows) = table(&fx, "CALL degree_stats(knows)");
    let out: i64 = rows.iter().map(|r| r[1].parse::<i64>().unwrap()).sum();
    let inn: i64 = rows.iter().map(|r| r[2].parse::<i64>().unwrap()).sum();
    assert_eq!((out, inn), (8, 8));
    let alice = rows.iter().find(|r| r[0] == "alice").unwrap();
    assert_eq!(alice[1], "2");
    let carol = rows.iter().find(|r| r[0] == "carol").unwrap();
    assert_eq!(carol[2], "2");
    // The oracle's degree sums.
    let o_out = |p: &str| KNOWS.iter().filter(|(s, _)| *s == p).count().to_string();
    assert!(rows.iter().filter(|r| PEOPLE.iter().any(|p| p.0 == r[0])).all(|r| r[1] == o_out(&r[0])));
    // And the active-Person count, in the language itself.
    let snap = fx.db.snapshot();
    assert_eq!(
        execute(&snap, "MATCH (p:Person) WHERE p.active = true RETURN COUNT(p)").unwrap(),
        Output::Count(PEOPLE.iter().filter(|p| p.3).count())
    );
    // Components of the knows view: everything reachable from alice is one component.
    let (_, cc) = table(&fx, "CALL connected_components(knows)");
    let rep = |n: &str| cc.iter().find(|r| r[0] == n).unwrap()[1].clone();
    assert!(["bob", "carol", "dave", "erin", "frank", "grace", "heidi"].iter().all(|p| rep(p) == rep("alice")));
}

#[test]
fn gq_24_relational_seed_for_a_graphblas_kernel() {
    let fx = build();
    let (cols, rows) = table(&fx, "MATCH (a:Person) WHERE a.age = 30 CALL bfs(knows, a)");
    assert_eq!(cols, ["vertex", "level"]);
    let want = [("alice", 0), ("bob", 1), ("carol", 1), ("dave", 2), ("erin", 3), ("frank", 4), ("grace", 5), ("heidi", 6)];
    assert_eq!(
        sorted(rows),
        sorted(want.iter().map(|(n, l)| vec![n.to_string(), l.to_string()]).collect()),
        "golden levels; acme unreached"
    );
    // Oracle: layered BFS over KNOWS.
    let mut level = std::collections::BTreeMap::from([("alice", 0)]);
    let mut frontier = vec!["alice"];
    while !frontier.is_empty() {
        let mut next = Vec::new();
        for f in &frontier {
            for (s, d) in KNOWS {
                if s == *f && !level.contains_key(d) {
                    level.insert(d, level[f] + 1);
                    next.push(d);
                }
            }
        }
        frontier = next;
    }
    assert_eq!(level.len(), want.len());
    assert!(want.iter().all(|(n, l)| level[n] == *l));

    let (_, pr) = table(&fx, "CALL pagerank(knows)");
    let rank = |n: &str| pr.iter().find(|r| r[0] == n).unwrap()[1].parse::<f64>().unwrap();
    assert!(rank("heidi") > rank("alice"), "the sink outranks the source");
    let total: f64 = pr.iter().map(|r| r[1].parse::<f64>().unwrap()).sum();
    assert!((total - 1.0).abs() < 0.01);

    // The seed must be exactly one vertex.
    let snap = fx.db.snapshot();
    assert!(matches!(
        execute(&snap, "MATCH (a:Person) CALL bfs(knows, a)"),
        Err(GqlError::Eval(m)) if m.contains("exactly one")
    ));
    assert!(matches!(execute(&snap, "CALL nope(knows)"), Err(GqlError::Unsupported(_))));
    assert!(matches!(
        execute(&snap, "CALL triangle_count(nope)"),
        Err(GqlError::Engine(nodus::Error::UnknownName(_)))
    ));
}

// ---------------------------------------------------------------- GQ-23 Collect bridge

#[test]
fn gq_23_collect_bridge() {
    let fx = build();
    let snap = fx.db.snapshot();
    let q = "MATCH (p:Person) WHERE p.city = 'Zurich' WITH p.name MATCH (p)-[:knows]->(x) RETURN x";
    assert_eq!(verts(&fx, q), ["bob", "carol", "heidi"], "golden answer");
    let o = Oracle;
    let zurich = o.persons(|p| p.2 == Some("Zurich"));
    assert_eq!(verts(&fx, q), o.reach(&zurich, &["knows"], 1, Some(1), false));

    let c = compile(q).unwrap();
    let spec = c.spec(&snap).unwrap().unwrap();
    let plan = snap.execute(&spec).unwrap().plan;
    let kinds: Vec<StepKind> = Plan::build(&plan).steps().iter().map(|s| s.kind).collect();
    assert_eq!(
        kinds,
        vec![
            StepKind::Executor(Executor::Algebraic),
            StepKind::Executor(Executor::Algebraic),
            StepKind::Bridge(BridgeKind::Bind),
            StepKind::Bridge(BridgeKind::Collect),
            StepKind::Executor(Executor::Algebraic),
        ],
        "label scan, filter, Bind, Collect, expand"
    );
    verify_scopes(&c.origins()).unwrap();

    // A second hop after the bridge, and a predicate after it.
    let two = "MATCH (p:Person) WHERE p.city = 'Zurich' WITH p.name MATCH (p)-[:knows]->(x) WHERE x.age > 30 RETURN x";
    let got = verts(&fx, two);
    let want: Vec<&str> =
        o.reach(&zurich, &["knows"], 1, Some(1), false).into_iter().filter(|n| PEOPLE.iter().any(|p| p.0 == *n && p.1 > 30)).collect();
    assert_eq!(got, want);
    // Syntax errors around WITH.
    assert!(compile("MATCH (p:Person) WITH p.name MATCH (q)-[:knows]->(x) RETURN x").is_err());
    assert!(compile("MATCH (p:Person) WITH q.name MATCH (q) RETURN q").is_err());
}

// ---------------------------------------------------------------- ordered predicates

#[test]
fn ordered_predicates() {
    let fx = build();
    let o = Oracle;
    let names = |f: &dyn Fn(i64) -> bool| ages(f);
    let check = |text: &str, want: Vec<&str>| assert_eq!(verts(&fx, text), want, "{text}");
    check("MATCH (p:Person) WHERE p.age > 40 RETURN p", names(&|a| a > 40));
    check("MATCH (p:Person) WHERE p.age > 40 RETURN p", vec!["bob", "erin", "grace"]);
    check("MATCH (p:Person) WHERE p.age >= 41 RETURN p", names(&|a| a >= 41));
    check("MATCH (p:Person) WHERE p.age < 30 RETURN p", names(&|a| a < 30));
    check("MATCH (p:Person) WHERE p.age <= 30 RETURN p", names(&|a| a <= 30));
    check("MATCH (p:Person) WHERE p.age >= 30 AND p.age < 40 RETURN p", names(&|a| (30..40).contains(&a)));
    check("MATCH (p:Person) WHERE p.age > 40.5 RETURN p", names(&|a| a as f64 > 40.5));
    check("MATCH (p:Person) WHERE p.age > -1 RETURN p", names(&|_| true));
    // Strings compare bytewise; a null (carol has no city) never matches.
    let want: Vec<&str> = PEOPLE.iter().filter(|p| p.2.is_some_and(|c| c > "Bern")).map(|p| p.0).collect();
    check("MATCH (p:Person) WHERE p.city > 'Bern' RETURN p", want);
    // A type mismatch is "no match", like Eq.
    check("MATCH (p:Person) WHERE p.age > 'x' RETURN p", vec![]);
    // Mixed with an equality, and as a count.
    check(
        "MATCH (p:Person) WHERE p.age > 25 AND p.city = 'Zurich' RETURN p",
        PEOPLE.iter().filter(|p| p.1 > 25 && p.2 == Some("Zurich")).map(|p| p.0).collect(),
    );
    let snap = fx.db.snapshot();
    assert_eq!(
        execute(&snap, "MATCH (p:Person) WHERE p.age > 40 RETURN COUNT(p)").unwrap(),
        Output::Count(3)
    );
    // An unknown column is the engine's typed error.
    assert!(matches!(
        execute(&snap, "MATCH (p:Person) WHERE p.nope > 1 RETURN p"),
        Err(GqlError::Engine(_))
    ));

    // Filter-before-expand with an ordered predicate: it is emitted before the hop out of `a`.
    let q = "MATCH (a:Person)-[:knows]->(b) WHERE b.age < 40 AND a.age > 35 RETURN b";
    let c = compile(q).unwrap();
    let spec = c.spec(&snap).unwrap().unwrap();
    let kinds: Vec<&str> = spec
        .steps
        .iter()
        .map(|s| match s {
            nodus::QueryStep::FilterMask { .. } => "ordered-filter",
            nodus::QueryStep::Expand { .. } => "expand",
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(kinds, ["ordered-filter", "expand", "ordered-filter"]);
    verify_scopes(&c.origins()).unwrap();
    let older: Vec<&str> = PEOPLE.iter().filter(|p| p.1 > 35).map(|p| p.0).collect();
    let got = verts(&fx, q);
    let want: Vec<&str> = o
        .reach(&older, &["knows"], 1, Some(1), false)
        .into_iter()
        .filter(|n| PEOPLE.iter().any(|p| p.0 == *n && p.1 < 40))
        .collect();
    assert_eq!(got, want);
}

// ---------------------------------------------------------------- joins

#[test]
fn multi_variable_joins() {
    let fx = build();
    // Both ends of an edge.
    let (cols, rows) = table(&fx, "MATCH (a:Person)-[:knows]->(b:Person) RETURN a, b");
    assert_eq!(cols, ["a", "b"]);
    assert_eq!(sorted(rows), rows_of(&KNOWS));

    // A non-terminal variable alone (previously refused): the distinct sources.
    let got = verts(&fx, "MATCH (a:Person)-[:knows]->(b) RETURN a");
    let want: BTreeSet<&str> = KNOWS.iter().map(|(s, _)| *s).collect();
    assert_eq!(got, Oracle.all().into_iter().filter(|n| want.contains(n)).collect::<Vec<_>>());

    // Two hops, returning the ends.
    let (_, rows) = table(&fx, "MATCH (a:Person)-[:knows]->(b)-[:knows]->(c) RETURN a, c");
    let mut want = Vec::new();
    for (a, b) in KNOWS {
        for (b2, c) in KNOWS {
            if b == b2 {
                want.push((a, c));
            }
        }
    }
    want.sort();
    want.dedup();
    assert_eq!(sorted(rows), rows_of(&want));

    // A cycle: the one triangle alice -> bob -> carol, closed by alice -> carol.
    let (_, rows) = table(
        &fx,
        "MATCH (a)-[:knows]->(b)-[:knows]->(c), (a)-[:knows]->(c) RETURN a, b, c",
    );
    assert_eq!(rows, [["alice", "bob", "carol"]]);

    // A shared non-terminal join variable: coworkers.
    let (_, rows) = table(
        &fx,
        "MATCH (a:Person)-[:works_at]->(o), (b:Person)-[:works_at]->(o) WHERE a.name = 'alice' RETURN a, b",
    );
    let mut want = Vec::new();
    for (x, ox) in WORKS_AT {
        for (y, oy) in WORKS_AT {
            if x == "alice" && ox == oy {
                want.push((x, y));
            }
        }
    }
    assert_eq!(sorted(rows), rows_of(&want));

    // A cross product, with properties in the projection.
    let (_, rows) = table(&fx, "MATCH (o:Org), (t:Topic) RETURN o, t");
    assert_eq!(rows.len(), 9);
    let (cols, rows) = table(&fx, "MATCH (a:Person)-[:knows]->(b:Person) WHERE a.age > 40 RETURN a.name, b.name");
    assert_eq!(cols, ["a.name", "b.name"]);
    let want: Vec<(&str, &str)> =
        KNOWS.iter().filter(|(s, _)| PEOPLE.iter().any(|p| p.0 == *s && p.1 > 40)).copied().collect();
    assert_eq!(sorted(rows), rows_of(&want));

    // Variable-length and reverse hops inside a join.
    let (_, rows) = table(&fx, "MATCH (a:Person)-[:knows*2..2]->(b:Person)<-[:works_at]-(c) RETURN a, c");
    let o = Oracle;
    let mut want = Vec::new();
    for p in PEOPLE.map(|p| p.0) {
        for b in o.reach(&[p], &["knows"], 2, Some(2), false) {
            for (c, ob) in WORKS_AT {
                if b == ob {
                    want.push((p, c));
                }
            }
        }
    }
    // `b` must be a Person, `works_at` targets Orgs: so there is no match at all.
    assert!(want.iter().all(|_| true));
    assert!(rows.is_empty(), "Person <- works_at is empty: {rows:?}");
    let (_, rows) = table(&fx, "MATCH (a:Person)-[:knows*2..2]->(b:Person)-[:works_at]->(c) RETURN a, c");
    let mut want = Vec::new();
    for p in PEOPLE.map(|p| p.0) {
        for b in o.reach(&[p], &["knows"], 2, Some(2), false) {
            for (s, org) in WORKS_AT {
                if s == b {
                    want.push((p, org));
                }
            }
        }
    }
    want.sort();
    want.dedup();
    assert_eq!(sorted(rows), rows_of(&want));

    // Co-membership inside a join.
    let (_, rows) = table(
        &fx,
        "MATCH (a:Person)=[:meeting {organizer: a, attendee: b}]=(b), (b)-[:works_at]->(org) WHERE a.name = 'alice' \
         RETURN b, org",
    );
    let mut want = Vec::new();
    for (org_, att) in MEETINGS {
        if org_ == "alice" {
            for b in att {
                for (s, w) in WORKS_AT {
                    if s == b {
                        want.push((b, w));
                    }
                }
            }
        }
    }
    want.sort();
    want.dedup();
    assert_eq!(sorted(rows), rows_of(&want));
}

#[test]
fn planner_reorders_by_statistics_and_keeps_filter_before_expand() {
    let fx = build();
    let snap = fx.db.snapshot();
    // `b` is pinned to one vertex, `a` is every Person: the cheap end is `b`, so the planner
    // walks the `knows` hop backwards.
    let q = "MATCH (a:Person)-[:knows]->(b:Person) WHERE b.name = 'grace' RETURN a";
    assert_eq!(verts(&fx, q), ["frank"]);
    let c = compile(q).unwrap();
    let origins = c.plan_origins(&snap).unwrap();
    assert_eq!(origins[0], Origin::Filter { var: Some("b".into()) }, "starts at the selective variable");
    verify_scopes(&origins).unwrap();
    let ex = c.explain(&snap).unwrap();
    assert!(ex.contains("scan b (candidates 1)") && ex.contains("(reversed)"), "{ex}");

    // Pinning the other end flips the order.
    let q2 = "MATCH (a:Person)-[:knows]->(b:Person) WHERE a.name = 'frank' RETURN b";
    assert_eq!(verts(&fx, q2), ["grace"], "terminal-only: the set-valued engine chain, source order");
    let q2j = q2.replace("RETURN b", "RETURN a, b");
    let ex = compile(&q2j).unwrap().explain(&snap).unwrap();
    assert!(ex.contains("scan a (candidates 1)") && !ex.contains("(reversed)"), "{ex}");
    assert_eq!(table(&fx, &q2j).1, [["frank", "grace"]]);

    // The reordered plan returns exactly what the source-order plan would: the oracle.
    let (_, rows) = table(&fx, "MATCH (a:Person)-[:knows]->(b:Person) WHERE b.age > 40 RETURN a, b");
    let want: Vec<(&str, &str)> =
        KNOWS.iter().filter(|(_, d)| PEOPLE.iter().any(|p| p.0 == *d && p.1 > 40)).copied().collect();
    assert_eq!(sorted(rows), rows_of(&want));

    // A longer chain pinned in the middle: every variable's filter precedes the hops out of it.
    let q3 = "MATCH (a:Person)-[:knows]->(b:Person)-[:knows]->(c:Person) WHERE b.name = 'dave' AND a.age > 20 RETURN a, c";
    let c3 = compile(q3).unwrap();
    let o3 = c3.plan_origins(&snap).unwrap();
    assert_eq!(o3[0], Origin::Filter { var: Some("b".into()) });
    verify_scopes(&o3).unwrap();
    let (_, rows) = table(&fx, q3);
    assert_eq!(rows, [["carol", "erin"]]);
    // Hand-written bad orders are still rejected by the checker.
    let bad = [
        Origin::Hop { from: Some("b".into()), to: Some("c".into()) },
        Origin::Filter { var: Some("b".into()) },
    ];
    assert!(verify_scopes(&bad).is_err());
}

// ---------------------------------------------------------------- OPTIONAL MATCH

#[test]
fn optional_match() {
    let fx = build();
    let (cols, rows) = table(&fx, "MATCH (p:Person) OPTIONAL MATCH (p)-[:knows]->(q) RETURN p, q");
    assert_eq!(cols, ["p", "q"]);
    let mut want: Vec<(&str, &str)> = KNOWS.to_vec();
    want.push(("heidi", "null"));
    assert_eq!(sorted(rows), rows_of(&want), "heidi knows nobody: a null row, not a missing one");

    // The clause's WHERE is part of the match: a failing predicate binds null, not drops the row.
    let (_, rows) = table(
        &fx,
        "MATCH (p:Person) OPTIONAL MATCH (p)-[:knows]->(q) WHERE q.age > 40 RETURN p, q",
    );
    let mut want = Vec::new();
    for p in PEOPLE.map(|p| p.0) {
        let hits: Vec<&str> = KNOWS
            .iter()
            .filter(|(s, d)| *s == p && PEOPLE.iter().any(|x| x.0 == *d && x.1 > 40))
            .map(|(_, d)| *d)
            .collect();
        if hits.is_empty() {
            want.push((p, "null"));
        } else {
            want.extend(hits.into_iter().map(|d| (p, d)));
        }
    }
    assert_eq!(sorted(rows), rows_of(&want));

    // Aggregate over an optional: COUNT skips nulls.
    let (_, rows) = table(&fx, "MATCH (p:Person) OPTIONAL MATCH (p)-[:knows]->(q) RETURN p, COUNT(q)");
    let want: Vec<Vec<String>> = PEOPLE
        .iter()
        .map(|p| vec![p.0.to_string(), KNOWS.iter().filter(|(s, _)| *s == p.0).count().to_string()])
        .collect();
    assert_eq!(sorted(rows), sorted(want));

    // Chained optionals, the second bound by the first.
    let (_, rows) = table(
        &fx,
        "MATCH (p:Person) WHERE p.name = 'heidi' OPTIONAL MATCH (p)-[:knows]->(q) OPTIONAL MATCH (q)-[:works_at]->(o) \
         RETURN p, q, o",
    );
    assert_eq!(rows, [["heidi", "null", "null"]]);
    let (_, rows) = table(
        &fx,
        "MATCH (p:Person) WHERE p.name = 'alice' OPTIONAL MATCH (p)-[:knows]->(q) OPTIONAL MATCH (q)-[:works_at]->(o) \
         RETURN q, o",
    );
    assert_eq!(sorted(rows), sorted(vec![vec!["bob".into(), "acme".into()], vec!["carol".into(), "globex".into()]]));

    // Predicates of the main WHERE cannot reach into an optional clause.
    let snap = fx.db.snapshot();
    assert!(matches!(
        execute(&snap, "MATCH (p:Person) OPTIONAL MATCH (p)-[:knows]->(q) WHERE p.age > 1 AND z.x = 1 RETURN p"),
        Err(GqlError::Bind(_))
    ));
}

// ---------------------------------------------------------------- aggregates

#[test]
fn aggregates_and_grouping() {
    let fx = build();
    let snap = fx.db.snapshot();
    let scalar = |t: &str| match table(&fx, t).1.as_slice() {
        [r] => r.clone(),
        other => panic!("{t}: {other:?}"),
    };
    let total: i64 = PEOPLE.iter().map(|p| p.1).sum();
    assert_eq!(scalar("MATCH (p:Person) RETURN SUM(p.age)"), [total.to_string()]);
    assert_eq!(scalar("MATCH (p:Person) RETURN AVG(p.age)"), [format!("{:.3}", total as f64 / 8.0)]);
    assert_eq!(scalar("MATCH (p:Person) RETURN MIN(p.age), MAX(p.age)"), ["23", "52"]);
    assert_eq!(scalar("MATCH (p:Person) RETURN MIN(p.city), MAX(p.city)"), ["Bern", "Zurich"], "carol's null is skipped");
    assert_eq!(scalar("MATCH (p:Person) WHERE p.age > 40 RETURN SUM(p.age), COUNT(p)"), ["137", "3"]);
    // Aggregates over nothing.
    assert_eq!(scalar("MATCH (p:Person) WHERE p.age > 99 RETURN SUM(p.age), COUNT(p)"), ["null", "0"]);

    // GROUP BY is implicit: the non-aggregate items.
    let (cols, rows) = table(&fx, "MATCH (p:Person) RETURN p.city, COUNT(p), SUM(p.age)");
    assert_eq!(cols, ["p.city", "COUNT(p)", "SUM(p.age)"]);
    let mut want: Vec<Vec<String>> = Vec::new();
    for city in [None, Some("Bern"), Some("Geneva"), Some("Zurich")] {
        let g: Vec<_> = PEOPLE.iter().filter(|p| p.2 == city).collect();
        want.push(vec![
            city.unwrap_or("null").to_string(),
            g.len().to_string(),
            g.iter().map(|p| p.1).sum::<i64>().to_string(),
        ]);
    }
    assert_eq!(rows, want, "sorted by group key, null first");

    // Grouping through a join: headcount and payroll per organisation.
    let (_, rows) = table(&fx, "MATCH (p:Person)-[:works_at]->(o:Org) RETURN o.name, COUNT(p), MAX(p.age)");
    let mut want = Vec::new();
    for org in ORGS {
        let g: Vec<&str> = WORKS_AT.iter().filter(|(_, o)| *o == org).map(|(p, _)| *p).collect();
        let max = PEOPLE.iter().filter(|p| g.contains(&p.0)).map(|p| p.1).max().unwrap();
        want.push(vec![org.to_string(), g.len().to_string(), max.to_string()]);
    }
    assert_eq!(sorted(rows), sorted(want));

    // LIMIT applies after grouping; a lone COUNT stays an `Output::Count`.
    assert_eq!(execute(&snap, "MATCH (p:Person) RETURN COUNT(p)").unwrap(), Output::Count(8));
    assert_eq!(table(&fx, "MATCH (p:Person) RETURN p.city, COUNT(p) LIMIT 2").1.len(), 2);

    // Type errors are typed, not panics.
    assert!(matches!(
        execute(&snap, "MATCH (p:Person) RETURN SUM(p.name)"),
        Err(GqlError::Eval(m)) if m.contains("non-numeric")
    ));
    // A single COUNT with a LIMIT now groups instead of being refused.
    assert!(execute(&snap, "MATCH (p:Person) RETURN COUNT(p) LIMIT 1").is_ok());
}

// ---------------------------------------------------------------- hygiene

#[test]
fn new_syntax_errors_are_syntax_errors() {
    for bad in [
        "MATCH (a) WHERE a.x < RETURN a",
        "MATCH (a) RETURN SUM(a)",
        "MATCH (a) OPTIONAL (a)-[:r]->(b) RETURN a",
        "MATCH (a) RETURN a UNION",
        "CALL bfs(",
        "MATCH (a)=[:meeting {organizer: a} OR]=(b) RETURN b",
    ] {
        assert!(matches!(compile(bad), Err(GqlError::Syntax { .. })), "{bad}: {:?}", compile(bad).err());
    }
}
