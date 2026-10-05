//! The staged pipeline: general `WITH`, repeated `MATCH` / `OPTIONAL MATCH`, `UNION [ALL]` over
//! arbitrary queries. Every answer is checked against hand-derived literals (marked "golden")
//! and against the naive oracle in `common::staged` (plain loops over the fixture constants).

mod common;
use std::collections::BTreeSet;

use common::staged::*;
use common::*;
use nodus_gql::{compile, execute, verify_scopes, Cell, GqlError, Output};

fn unsupported(fx: &Fx, text: &str) -> String {
    let snap = fx.db.snapshot();
    match execute(&snap, text) {
        Err(GqlError::Unsupported(m)) => m,
        other => panic!("{text}: expected Unsupported, got {other:?}"),
    }
}

fn bind_error(fx: &Fx, text: &str) -> String {
    let snap = fx.db.snapshot();
    match execute(&snap, text) {
        Err(GqlError::Bind(m)) => m,
        other => panic!("{text}: expected a binding error, got {other:?}"),
    }
}

fn syntax_error(fx: &Fx, text: &str) {
    let snap = fx.db.snapshot();
    match execute(&snap, text) {
        Err(GqlError::Syntax { .. }) => {}
        other => panic!("{text}: expected a syntax error, got {other:?}"),
    }
}

// ---------------------------------------------------------------- WITH: projection

#[test]
fn with_rename_and_filter() {
    let fx = build();
    let got = verts(&fx, "MATCH (p:Person) WITH p AS q WHERE q.age > 40 RETURN q");
    assert_eq!(got, ["bob", "erin", "grace"], "golden: ages 41, 52, 44");
    let want: Vec<&str> = people().into_iter().filter(|n| age(n) > 40).collect();
    assert_eq!(got, want);

    // Same name carried; every operator of the WHERE.
    for (op, f) in [
        ("<", (|a| a < 35) as fn(i64) -> bool),
        ("<=", |a| a <= 35),
        (">=", |a| a >= 35),
        ("=", |a| a == 35),
        ("<>", |a| a != 35),
    ] {
        let q = format!("MATCH (p:Person) WITH p WHERE p.age {op} 35 RETURN p");
        let want: Vec<&str> = people().into_iter().filter(|n| f(age(n))).collect();
        assert_eq!(verts(&fx, &q), want, "{q}");
    }
    let got = verts(&fx, "MATCH (p:Person) WITH p WHERE p.city IS NULL RETURN p");
    assert_eq!(got, ["carol"], "golden: carol has no city");
    let got = verts(&fx, "MATCH (p:Person) WITH p WHERE p.city IS NOT NULL AND p.active = true RETURN p");
    let want: Vec<&str> = PEOPLE.iter().filter(|p| p.2.is_some() && p.3).map(|p| p.0).collect();
    assert_eq!(got, want);
}

#[test]
fn with_property_projection_and_scalar_filter() {
    let fx = build();
    let (cols, rows) = table(&fx, "MATCH (p:Person) WHERE p.city = 'Zurich' WITH p, p.age AS a WHERE a > 30 RETURN p, a");
    assert_eq!(cols, ["p", "a"]);
    assert_eq!(sorted(rows), tab(&[&["bob", "41"], &["grace", "44"]]), "golden: alice is 30, not > 30");

    // A scalar flows through several stages and can be returned under an alias.
    let (cols, rows) = table(&fx, "MATCH (p:Person) WITH p, p.name AS n, p.age AS a WHERE a < 30 RETURN n AS who, a");
    assert_eq!(cols, ["who", "a"]);
    assert_eq!(sorted(rows), tab(&[&["carol", "29"], &["frank", "23"]]));

    // A property that is missing is a null scalar; IS NULL / IS NOT NULL see it.
    let (_, rows) = table(&fx, "MATCH (p:Person) WITH p, p.city AS c WHERE c IS NULL RETURN p, c");
    assert_eq!(rows, tab(&[&["carol", "null"]]));
    let (_, rows) = table(&fx, "MATCH (p:Person) WITH p.city AS c WHERE c IS NOT NULL AND c <> 'Zurich' RETURN c");
    assert_eq!(sorted(rows), tab(&[&["Bern"], &["Geneva"]]), "a WITH result is a set: one row per city");
}

#[test]
fn chained_with_stages() {
    let fx = build();
    let got = verts(
        &fx,
        "MATCH (p:Person) WITH p WHERE p.age > 30 WITH p, p.city AS c WHERE c = 'Zurich' RETURN p",
    );
    assert_eq!(got, ["bob", "grace"], "golden");
    let want: Vec<&str> =
        people().into_iter().filter(|n| age(n) > 30 && person(n).unwrap().2 == Some("Zurich")).collect();
    assert_eq!(got, want);

    // LIMIT inside a WITH keeps the first rows in vertex-id order; WHERE then filters those.
    assert_eq!(verts(&fx, "MATCH (p:Person) WITH p LIMIT 3 RETURN p"), ["alice", "bob", "carol"]);
    assert_eq!(verts(&fx, "MATCH (p:Person) WITH p LIMIT 3 WHERE p.age > 29 RETURN p"), ["alice", "bob"]);
    // DISTINCT is accepted (a WITH result is already a set).
    assert_eq!(
        verts(&fx, "MATCH (p:Person)-[:works_at]->(o) WITH DISTINCT o RETURN o").len(),
        3,
        "three orgs"
    );
}

#[test]
fn with_renames_shadow_and_drop() {
    let fx = build();
    // `q AS p` makes the old `p` unreachable: the next MATCH starts from the renamed vertex.
    let (_, rows) = table(&fx, "MATCH (p:Person)-[:knows]->(q) WITH q AS p MATCH (p)-[:works_at]->(o) RETURN p, o");
    let mut want = Vec::new();
    for (_, q) in KNOWS {
        for o in out("works_at", q) {
            want.push(vec![q.to_string(), o.to_string()]);
        }
    }
    assert_eq!(rows, dedup_sorted(want));

    // A dropped variable can be introduced again as a fresh one.
    let (_, rows) = table(&fx, "MATCH (a:Person)-[:knows]->(b) WITH b MATCH (b)-[:knows]->(a) RETURN a, b");
    let mut want = Vec::new();
    for b in people() {
        if inn("knows", b).is_empty() {
            continue;
        }
        for a in out("knows", b) {
            want.push(vec![a.to_string(), b.to_string()]);
        }
    }
    assert_eq!(rows, dedup_sorted(want));
    assert_eq!(rows.len(), 6, "golden: every knows edge whose source has an incoming knows edge");

    // The dropped name is out of scope.
    assert!(bind_error(&fx, "MATCH (p:Person) WITH p AS q RETURN p").contains("unbound variable `p`"));
}

// ---------------------------------------------------------------- WITH: aggregation

#[test]
fn with_aggregation_then_match() {
    let fx = build();
    // Orgs with more than two employees, then their members.
    let q = "MATCH (p:Person)-[:works_at]->(o:Org) WITH o, COUNT(p) AS n WHERE n > 2 \
             MATCH (q:Person)-[:works_at]->(o) RETURN o, q";
    let (_, rows) = table(&fx, q);
    let mut want = Vec::new();
    for org in ORGS {
        let members = inn("works_at", org);
        if members.len() > 2 {
            for m in members {
                want.push(vec![org.to_string(), m.to_string()]);
            }
        }
    }
    assert_eq!(rows, dedup_sorted(want));
    assert_eq!(rows.len(), 6, "golden: acme and globex have 3 each, initech 2");

    // The counts themselves.
    let (cols, rows) = table(&fx, "MATCH (p:Person)-[:works_at]->(o:Org) WITH o, COUNT(p) AS n RETURN o.name, n");
    assert_eq!(cols, ["o.name", "n"]);
    assert_eq!(sorted(rows), tab(&[&["acme", "3"], &["globex", "3"], &["initech", "2"]]));
}

#[test]
fn aggregate_over_a_scalar_sums_every_row() {
    let fx = build();
    // in-degree per person, then the sum per org: equal in-degrees of different people must not
    // collapse before they are summed (a scalar has no identity).
    let q = "MATCH (a:Person)-[:knows]->(b) WITH b, COUNT(a) AS indeg MATCH (b)-[:works_at]->(o) \
             RETURN o.name, SUM(indeg)";
    let (cols, rows) = table(&fx, q);
    assert_eq!(cols, ["o.name", "SUM(indeg)"]);
    let mut want = Vec::new();
    for org in ORGS {
        let total: usize = inn("works_at", org).into_iter().map(|b| inn("knows", b).len()).sum();
        if total > 0 {
            want.push(vec![org.to_string(), total.to_string()]);
        }
    }
    assert_eq!(sorted(rows.clone()), sorted(want));
    assert_eq!(sorted(rows), tab(&[&["acme", "2"], &["globex", "4"], &["initech", "2"]]), "golden");

    // COUNT over a scalar counts non-null rows; MIN / MAX over scalars.
    let snap = fx.db.snapshot();
    assert_eq!(
        execute(&snap, "MATCH (p:Person) WITH p, p.city AS c RETURN COUNT(c)").unwrap(),
        Output::Count(7),
        "golden: carol has no city"
    );
    let (_, rows) = table(&fx, "MATCH (p:Person) WITH p, p.age AS a RETURN MIN(a), MAX(a)");
    assert_eq!(rows, tab(&[&["23", "52"]]));
}

#[test]
fn with_group_by_property_with_null_key() {
    let fx = build();
    let q = "MATCH (p:Person) WITH p.city AS c, AVG(p.age) AS av WHERE av > 35 RETURN c, av";
    let (_, rows) = table(&fx, q);
    let mut want = Vec::new();
    let mut cities: BTreeSet<Option<&str>> = BTreeSet::new();
    for p in PEOPLE {
        cities.insert(p.2);
    }
    for c in cities {
        let ages: Vec<i64> = PEOPLE.iter().filter(|p| p.2 == c).map(|p| p.1).collect();
        let avg = ages.iter().sum::<i64>() as f64 / ages.len() as f64;
        if avg > 35.0 {
            want.push(vec![c.unwrap_or("null").to_string(), format!("{avg:.3}")]);
        }
    }
    assert_eq!(sorted(rows.clone()), sorted(want));
    assert_eq!(sorted(rows), tab(&[&["Bern", "43.500"], &["Zurich", "38.333"]]), "golden");
}

#[test]
fn aggregate_over_no_rows_still_has_one_group() {
    let fx = build();
    let (_, rows) = table(&fx, "MATCH (p:Person) WHERE p.age > 100 WITH COUNT(p) AS n RETURN n");
    assert_eq!(rows, tab(&[&["0"]]));
    // ... and a grouped aggregate over no rows has none.
    let (_, rows) = table(&fx, "MATCH (p:Person) WHERE p.age > 100 WITH p.city AS c, COUNT(p) AS n RETURN c, n");
    assert!(rows.is_empty());
}

#[test]
fn edge_identity_through_with() {
    let fx = build();
    let (_, rows) = table(&fx, "MATCH (a:Person)-[e:sent]->(b) WITH a, COUNT(e) AS n RETURN a, n");
    let want: Vec<Vec<String>> = ["alice", "bob", "carol"]
        .iter()
        .map(|a| vec![a.to_string(), sent_from(a).to_string()])
        .collect();
    assert_eq!(sorted(rows.clone()), sorted(want));
    assert_eq!(sorted(rows), tab(&[&["alice", "2"], &["bob", "1"], &["carol", "1"]]), "parallel edges count twice");

    // An edge variable carried through WITH is still an edge.
    let snap = fx.db.snapshot();
    let out = execute(&snap, "MATCH (a:Person)-[e:sent]->(b) WITH e RETURN e").unwrap();
    let Output::Edges(es) = out else { panic!("{out:?}") };
    let mut want = fx.sent.clone();
    want.sort();
    assert_eq!(es, want);
}

// ---------------------------------------------------------------- repeated MATCH

#[test]
fn multiple_match_clauses() {
    let fx = build();
    let (_, rows) = table(&fx, "MATCH (a:Person)-[:knows]->(b) MATCH (b)-[:works_at]->(o) RETURN a, o");
    let mut want = Vec::new();
    for (a, b) in KNOWS {
        for o in out("works_at", b) {
            want.push(vec![a.to_string(), o.to_string()]);
        }
    }
    assert_eq!(rows, dedup_sorted(want));

    let got = verts(
        &fx,
        "MATCH (a:Person) WHERE a.name = 'alice' MATCH (a)-[:knows]->(b) MATCH (b)-[:knows]->(c) RETURN c",
    );
    assert_eq!(got, ["carol", "dave"], "golden: alice-bob-carol and alice-carol-dave");

    // A later MATCH may filter a variable bound by an earlier one.
    let got = verts(
        &fx,
        "MATCH (a:Person)-[:knows]->(b) MATCH (b)-[:works_at]->(o) WHERE b.age > 40 AND o.name = 'acme' RETURN b",
    );
    let want: Vec<&str> =
        people().into_iter().filter(|b| age(b) > 40 && !inn("knows", b).is_empty() && out("works_at", b) == ["acme"]).collect();
    assert_eq!(got, want, "bob (41) works at acme and is known by alice");
}

#[test]
fn comma_patterns_compose_across_clauses() {
    let fx = build();
    // Triangle-ish: a knows b and c, b knows c.
    let (_, rows) = table(&fx, "MATCH (a)-[:knows]->(b), (b)-[:knows]->(c), (a)-[:knows]->(c) RETURN a, b, c");
    assert_eq!(rows, tab(&[&["alice", "bob", "carol"]]), "golden");
    // The same, with the closing edge in a later MATCH over carried variables.
    let (_, rows) = table(&fx, "MATCH (a)-[:knows]->(b), (b)-[:knows]->(c) MATCH (a)-[:knows]->(c) RETURN a, b, c");
    assert_eq!(rows, tab(&[&["alice", "bob", "carol"]]));
    let (_, rows) =
        table(&fx, "MATCH (a)-[:knows]->(b) WITH a, b MATCH (b)-[:knows]->(c), (a)-[:knows]->(c) RETURN a, b, c");
    assert_eq!(rows, tab(&[&["alice", "bob", "carol"]]));

    // Colleagues who know each other, comma patterns in a MATCH after a WITH.
    let (_, rows) = table(
        &fx,
        "MATCH (a:Person) WITH a WHERE a.age < 50 MATCH (a)-[:knows]->(b), (a)-[:works_at]->(o), (b)-[:works_at]->(o) \
         RETURN a, b, o",
    );
    let mut want = Vec::new();
    for a in people().into_iter().filter(|a| age(a) < 50) {
        for b in out("knows", a) {
            for o in out("works_at", a) {
                if out("works_at", b).contains(&o) {
                    want.push(vec![a.to_string(), b.to_string(), o.to_string()]);
                }
            }
        }
    }
    assert_eq!(rows, dedup_sorted(want));
    assert_eq!(
        rows,
        tab(&[&["alice", "bob", "acme"], &["carol", "dave", "globex"]]),
        "golden: the knows edges inside one org"
    );

    // A disconnected comma pattern is a cross product.
    let (_, rows) = table(
        &fx,
        "MATCH (a:Person) WHERE a.name = 'alice' WITH a MATCH (o:Org), (t:Topic) WHERE o.name = 'acme' RETURN a, o, t",
    );
    assert_eq!(rows.len(), 3, "one org, three topics");
}

// ---------------------------------------------------------------- OPTIONAL MATCH in a pipeline

#[test]
fn optional_match_after_with() {
    let fx = build();
    let (_, rows) = table(&fx, "MATCH (p:Person) WITH p WHERE p.age > 40 OPTIONAL MATCH (p)-[:knows]->(q) RETURN p, q");
    assert_eq!(sorted(rows), tab(&[&["bob", "carol"], &["erin", "frank"], &["grace", "heidi"]]), "golden");

    let (_, rows) =
        table(&fx, "MATCH (p:Person) WITH p WHERE p.name = 'heidi' OPTIONAL MATCH (p)-[:knows]->(q) RETURN p, q");
    assert_eq!(rows, tab(&[&["heidi", "null"]]), "heidi knows nobody: a null row");

    // A row filter on a carried scalar in an OPTIONAL MATCH: failing rows keep their outer
    // bindings and bind null.
    let (_, rows) = table(
        &fx,
        "MATCH (p:Person) WITH p, p.age AS a OPTIONAL MATCH (p)-[:knows]->(q) WHERE a > 40 RETURN p, q",
    );
    let mut want = Vec::new();
    for p in people() {
        let ns = if age(p) > 40 { out("knows", p) } else { Vec::new() };
        if ns.is_empty() {
            want.push(vec![p.to_string(), "null".to_string()]);
        }
        for q in ns {
            want.push(vec![p.to_string(), q.to_string()]);
        }
    }
    assert_eq!(sorted(rows), sorted(want));

    // A null binding propagates: a MATCH over it drops the row, WITH carries it.
    let (_, rows) = table(
        &fx,
        "MATCH (p:Person) OPTIONAL MATCH (p)-[:knows]->(q) MATCH (q)-[:works_at]->(o) RETURN p, o",
    );
    let mut want = Vec::new();
    for (p, q) in KNOWS {
        for o in out("works_at", q) {
            want.push(vec![p.to_string(), o.to_string()]);
        }
    }
    assert_eq!(rows, dedup_sorted(want));
    let (_, rows) = table(
        &fx,
        "MATCH (p:Person) WHERE p.name = 'heidi' OPTIONAL MATCH (p)-[:knows]->(q) WITH p, q RETURN p, q",
    );
    assert_eq!(rows, tab(&[&["heidi", "null"]]));
    let (_, rows) = table(
        &fx,
        "MATCH (p:Person) WHERE p.name = 'heidi' OPTIONAL MATCH (p)-[:knows]->(q) WITH p, COUNT(q) AS n RETURN p, n",
    );
    assert_eq!(rows, tab(&[&["heidi", "0"]]), "COUNT skips nulls");
}

#[test]
fn optional_match_as_first_clause() {
    let fx = build();
    let (_, rows) = table(&fx, "OPTIONAL MATCH (p:Person) WHERE p.age > 100 WITH p RETURN p");
    assert_eq!(rows, tab(&[&["null"]]), "no match: one row of nulls");
}

// ---------------------------------------------------------------- UNION

#[test]
fn union_of_joins() {
    let fx = build();
    let q = "MATCH (a:Person)-[:knows]->(b) WHERE a.name = 'alice' RETURN a, b \
             UNION MATCH (a:Person)-[:works_at]->(o) WHERE a.name = 'alice' RETURN a, o";
    let (cols, rows) = table(&fx, q);
    assert_eq!(cols, ["a", "b"], "column names come from the first branch");
    assert_eq!(sorted(rows), tab(&[&["alice", "acme"], &["alice", "bob"], &["alice", "carol"]]), "golden");
    // UNION DISTINCT spelled out is the same query.
    let (_, again) = table(&fx, &q.replace("UNION MATCH", "UNION DISTINCT MATCH"));
    assert_eq!(sorted(again), tab(&[&["alice", "acme"], &["alice", "bob"], &["alice", "carol"]]));
    // The same row from both branches appears once.
    let (_, rows) = table(
        &fx,
        "MATCH (a:Person)-[:knows]->(b) WHERE a.name = 'alice' RETURN a, b \
         UNION MATCH (a:Person)-[:knows]->(b) WHERE b.name = 'bob' RETURN a, b",
    );
    assert_eq!(rows, tab(&[&["alice", "bob"], &["alice", "carol"]]));
}

#[test]
fn union_all_keeps_duplicates() {
    let fx = build();
    let (cols, rows) = table(
        &fx,
        "MATCH (p:Person) WHERE p.city = 'Zurich' RETURN p UNION ALL MATCH (p:Person) WHERE p.age > 40 RETURN p",
    );
    assert_eq!(cols, ["p"]);
    let mut want: Vec<Vec<String>> = Vec::new();
    for p in PEOPLE.iter().filter(|p| p.2 == Some("Zurich")) {
        want.push(vec![p.0.to_string()]);
    }
    for p in PEOPLE.iter().filter(|p| p.1 > 40) {
        want.push(vec![p.0.to_string()]);
    }
    assert_eq!(rows.len(), 6, "golden: 3 + 3 rows, bob and grace twice");
    assert_eq!(rows, want, "branches concatenate in order");
    // ... while UNION de-duplicates and sorts.
    let set = verts(
        &fx,
        "MATCH (p:Person) WHERE p.city = 'Zurich' RETURN p UNION MATCH (p:Person) WHERE p.age > 40 RETURN p",
    );
    assert_eq!(set, ["alice", "bob", "erin", "grace"], "the set-valued union is unchanged");
    // A union branch's LIMIT, on the last branch, shapes the union.
    let (_, rows) = table(
        &fx,
        "MATCH (p:Person) WHERE p.city = 'Zurich' RETURN p UNION ALL MATCH (p:Person) WHERE p.age > 40 RETURN p LIMIT 4",
    );
    assert_eq!(rows, want[..4].to_vec());
}

#[test]
fn union_over_aggregates_optionals_and_projections() {
    let fx = build();
    let q = "MATCH (p:Person)-[:works_at]->(o) RETURN o.name, COUNT(p) \
             UNION MATCH (p:Person)-[:knows]->(q) RETURN p.name, COUNT(q)";
    let (cols, rows) = table(&fx, q);
    assert_eq!(cols, ["o.name", "COUNT(p)"]);
    let mut want: Vec<Vec<String>> =
        ORGS.iter().map(|o| vec![o.to_string(), inn("works_at", o).len().to_string()]).collect();
    for p in people() {
        let n = out("knows", p).len();
        if n > 0 {
            want.push(vec![p.to_string(), n.to_string()]);
        }
    }
    assert_eq!(rows, dedup_sorted(want));

    // An OPTIONAL MATCH branch next to a plain one.
    let (_, rows) = table(
        &fx,
        "MATCH (p:Person) WHERE p.name = 'heidi' OPTIONAL MATCH (p)-[:knows]->(q) RETURN p, q \
         UNION MATCH (a:Person)-[:knows]->(b) WHERE a.name = 'alice' RETURN a, b",
    );
    assert_eq!(rows, tab(&[&["alice", "bob"], &["alice", "carol"], &["heidi", "null"]]));

    // Projections in non-last branches (refused by the set-valued union, fine here).
    let (_, rows) = table(
        &fx,
        "MATCH (p:Person) WHERE p.name = 'alice' RETURN p.name UNION MATCH (o:Org) WHERE o.name = 'acme' RETURN o.name",
    );
    assert_eq!(rows, tab(&[&["acme"], &["alice"]]));
}

#[test]
fn union_of_pipelines_and_mixed_branches() {
    let fx = build();
    let q = "MATCH (p:Person) WITH p WHERE p.age > 50 RETURN p \
             UNION MATCH (p:Person) WITH p WHERE p.age < 25 RETURN p";
    let (cols, rows) = table(&fx, q);
    assert_eq!(cols, ["p"]);
    assert_eq!(rows, tab(&[&["erin"], &["frank"]]), "golden: 52 and 23");

    // pipeline branch, classic branch, pipeline branch with aggregation
    let (_, rows) = table(
        &fx,
        "MATCH (p:Person)-[:works_at]->(o) WITH o, COUNT(p) AS n WHERE n = 2 RETURN o \
         UNION MATCH (o:Org) WHERE o.name = 'acme' RETURN o \
         UNION MATCH (a:Person)-[:works_at]->(o) WITH o, COUNT(a) AS n WHERE n > 2 RETURN o",
    );
    assert_eq!(rows, tab(&[&["acme"], &["globex"], &["initech"]]));

    // The `WITH v.col MATCH (v)` set bridge keeps its classic meaning inside a union branch.
    let got = verts(
        &fx,
        "MATCH (p:Person) WHERE p.city = 'Zurich' WITH p.name MATCH (p)-[:knows]->(x) RETURN x \
         UNION MATCH (o:Org) WHERE o.name = 'acme' RETURN o",
    );
    assert_eq!(got, ["bob", "carol", "heidi", "acme"]);
}

#[test]
fn union_with_hyperedge_constraints() {
    let fx = build();
    let snap = fx.db.snapshot();
    // Two hyperedge-constraint branches (edge ids), one over `meeting`, one over `Sale`.
    let q = "MATCH (a:Person) =[m:meeting {organizer: a, attendee: ?}]= WHERE a.name = 'alice' RETURN m \
             UNION ALL MATCH (a:Person), (b:Person) =[s:Sale {buyer: a, seller: b}]= \
             WHERE a.name = 'alice' AND b.name = 'bob' RETURN s";
    let Output::Table { rows, .. } = execute(&snap, q).unwrap() else { panic!() };
    assert_eq!(rows.len(), 3, "golden: alice organises two meetings, one Sale(alice, bob)");
    assert!(rows.iter().all(|r| matches!(r[0], Cell::Edge(_))));
    // A hyperedge branch beside a join branch: members of a role as vertices.
    let (_, rows) = table(
        &fx,
        "MATCH (a:Person) =[m:meeting {organizer: a, attendee: ?}]= WHERE a.name = 'bob' RETURN m.attendee \
         UNION MATCH (a:Person)-[:knows]->(b) WHERE a.name = 'dave' RETURN b",
    );
    assert_eq!(rows, tab(&[&["carol"], &["dave"], &["erin"]]), "bob organises one meeting (carol, dave); dave knows erin");
}

#[test]
fn union_errors_say_why() {
    let fx = build();
    assert!(unsupported(
        &fx,
        "MATCH (p:Person) RETURN p UNION ALL MATCH (o:Org) RETURN o UNION MATCH (t:Topic) RETURN t"
    )
    .contains("cannot be mixed"));
    assert!(unsupported(
        &fx,
        "MATCH (p:Person) WITH p RETURN p LIMIT 1 UNION MATCH (o:Org) RETURN o"
    )
    .contains("last UNION branch"));
    // Branches must agree on the number of columns.
    let snap = fx.db.snapshot();
    match execute(&snap, "MATCH (a:Person)-[:knows]->(b) RETURN a, b UNION MATCH (o:Org) RETURN o") {
        Err(GqlError::Bind(m)) => assert!(m.contains("same number of columns"), "{m}"),
        other => panic!("{other:?}"),
    }
    // Several role variables are a tuple of sets, not a table.
    let m = unsupported(
        &fx,
        "MATCH (a:Person), (d:Person) =[m:meeting {organizer: a, attendee: d}]= \
         WHERE a.name = 'alice' AND d.name = 'bob' RETURN a, d UNION MATCH (o:Org) RETURN o, o",
    );
    assert!(m.contains("role variables"), "{m}");
    // The classic reading's reason survives when the staged reading cannot help either.
    assert!(!unsupported(&fx, "CALL nope(knows)").is_empty());
    syntax_error(&fx, "MATCH (a) RETURN a UNION ALL");
}

// ---------------------------------------------------------------- refusals and diagnostics

#[test]
fn what_the_pipeline_refuses_has_a_reason() {
    let fx = build();
    assert!(unsupported(&fx, "MATCH (p:Person) WITH * RETURN p").contains("WITH *"));
    assert!(unsupported(&fx, "MATCH (p:Person) WITH p RETURN COUNT(*)").contains("COUNT(*)"));
    assert!(unsupported(&fx, "MATCH (p:Person) WITH p, p.age AS a MATCH (q:Person) WHERE q.age = a RETURN q")
        .contains("right-hand side"));
    assert!(unsupported(&fx, "MATCH (p:Person) WITH p MATCH (p) =[m:meeting {organizer: p}]= RETURN m")
        .contains("hyperedge constraint"));
    assert!(unsupported(&fx, "MATCH (p:Person) WITH p MATCH (p) WHERE EXISTS { (p)-[:knows]->(q) } RETURN p")
        .contains("EXISTS"));
}

#[test]
fn pipeline_binding_errors() {
    let fx = build();
    assert!(bind_error(&fx, "MATCH (p:Person) WITH p.age RETURN p").contains("must be aliased"));
    assert!(bind_error(&fx, "MATCH (p:Person) WITH p, p.age AS x, p.name AS x RETURN p").contains("twice"));
    assert!(bind_error(&fx, "MATCH (p:Person) WITH p.age AS a MATCH (a)-[:knows]->(q) RETURN q").contains("scalar"));
    assert!(bind_error(&fx, "MATCH (p:Person) WITH p.age AS a RETURN a.x").contains("scalar"));
    assert!(bind_error(&fx, "MATCH (p:Person) WITH p, p.age AS a WHERE p > 3 RETURN p").contains("vertex"));
    assert!(bind_error(&fx, "MATCH (p:Person) WITH p, p.age AS a WHERE a.x > 3 RETURN p").contains("scalar"));
    assert!(bind_error(&fx, "MATCH (p:Person) WITH p WHERE z.x = 1 RETURN p").contains("unbound variable `z`"));
    assert!(bind_error(&fx, "MATCH (p:Person) WITH p MATCH (p)-[:knows]->(q) RETURN r").contains("unbound variable `r`"));
    assert!(bind_error(&fx, "MATCH (a)-[e:sent]->(b) WITH e RETURN e.x").contains("edge"));
    // Aggregates over a vertex take a property, which is a grammar matter.
    syntax_error(&fx, "MATCH (p:Person) WITH p, p.age AS a RETURN SUM(p)");
    // Engine errors still surface typed.
    let snap = fx.db.snapshot();
    assert!(matches!(
        execute(&snap, "MATCH (p:Person) WITH p MATCH (p)-[:nope]->(q) RETURN q"),
        Err(GqlError::Engine(_))
    ));
}

#[test]
fn pipeline_syntax_errors() {
    let fx = build();
    for t in [
        "WITH p RETURN p",
        "MATCH (p) WITH p",
        "MATCH (p) WITH RETURN p",
        "MATCH (p) WITH p WHERE RETURN p",
        "MATCH (p) WITH p LIMIT RETURN p",
        "MATCH (p) WITH p AS RETURN p",
        "MATCH (p) WITH p WHERE p.age > RETURN p",
        "MATCH (p) WITH p MATCH RETURN p",
        "MATCH (p) WITH p WHERE p.age > 1 LIMIT 2 RETURN p",
    ] {
        let snap = fx.db.snapshot();
        assert!(
            matches!(execute(&snap, t), Err(GqlError::Syntax { .. })),
            "{t}: {:?}",
            execute(&snap, t).err()
        );
    }
}

// ---------------------------------------------------------------- plan inspection

#[test]
fn pipeline_plans_are_inspectable_and_scoped() {
    let fx = build();
    let snap = fx.db.snapshot();
    let c = compile(
        "MATCH (p:Person)-[:works_at]->(o) WITH o, COUNT(p) AS n WHERE n > 2 \
         MATCH (q:Person)-[:works_at]->(o) WHERE q.age > 30 RETURN o, q",
    )
    .unwrap();
    let text = c.explain(&snap).unwrap();
    assert!(text.contains("with o, n"), "{text}");
    assert!(text.contains("match clause 0"), "{text}");
    assert!(text.contains("match clause 1"), "{text}");
    assert!(text.contains("return o, q"), "{text}");
    // Per-clause scope check (filter-before-expand), re-verified here.
    let origins = c.plan_origins(&snap).unwrap();
    assert!(!origins.is_empty());
    verify_scopes(&origins).unwrap();
    // The union explains each branch.
    let c = compile("MATCH (p:Person) WITH p RETURN p UNION ALL MATCH (o:Org) RETURN o").unwrap();
    let text = c.explain(&snap).unwrap();
    assert!(text.contains("branch 0") && text.contains("branch 1"), "{text}");
}

// ---------------------------------------------------------------- oracle sweep

#[test]
fn threshold_sweep_matches_the_oracle() {
    let fx = build();
    for t in (20..=55).step_by(5) {
        for rel in ["knows", "works_at"] {
            let q = format!("MATCH (p:Person) WITH p WHERE p.age > {t} MATCH (p)-[:{rel}]->(q) RETURN q");
            let mut want: Vec<&str> =
                people().into_iter().filter(|p| age(p) > t).flat_map(|p| out(rel, p)).collect();
            want.sort_by_key(|n| fx.names.iter().position(|x| x == n));
            want.dedup();
            assert_eq!(verts(&fx, &q), want, "{q}");

            // The same through a scalar and an aggregate.
            let q = format!(
                "MATCH (p:Person)-[:{rel}]->(q) WITH p, COUNT(q) AS n WHERE n >= 1 \
                 MATCH (p)-[:{rel}]->(x) WHERE p.age > {t} RETURN p, x"
            );
            let (_, rows) = table(&fx, &q);
            let mut want = Vec::new();
            for p in people().into_iter().filter(|p| age(p) > t) {
                for x in out(rel, p) {
                    want.push(vec![p.to_string(), x.to_string()]);
                }
            }
            assert_eq!(rows, dedup_sorted(want), "{q}");
        }
    }
    for city in ["Zurich", "Bern", "Geneva", "Basel"] {
        let q = format!(
            "MATCH (p:Person) WHERE p.city = '{city}' WITH p MATCH (p)-[:knows]->(q) WITH q, COUNT(p) AS k RETURN q, k"
        );
        let (_, rows) = table(&fx, &q);
        let mut want = Vec::new();
        for q in people() {
            let k = inn("knows", q).into_iter().filter(|p| person(p).unwrap().2 == Some(city)).count();
            if k > 0 {
                want.push(vec![q.to_string(), k.to_string()]);
            }
        }
        assert_eq!(sorted(rows), sorted(want), "{q}");
    }
}

// ---------------------------------------------------------------- golden doc answers, pipeline route

#[test]
fn golden_gq_15_and_gq_23_through_the_pipeline() {
    let fx = build();
    // GQ-15 (docs/golden-queries.md): expand(alice, knows, 1) U (Persons in Geneva) = bob, carol, frank, heidi.
    let (_, rows) = table(
        &fx,
        "MATCH (a:Person)-[:knows]->(x) WHERE a.name = 'alice' RETURN x \
         UNION DISTINCT MATCH (p:Person) WHERE p.city = 'Geneva' RETURN p",
    );
    assert_eq!(rows, tab(&[&["bob"], &["carol"], &["frank"], &["heidi"]]), "GQ-15 golden");
    // GQ-23: Persons in Zurich, carried through a WITH, then expand(knows) = bob, carol, heidi.
    assert_eq!(
        verts(&fx, "MATCH (p:Person) WHERE p.city = 'Zurich' WITH p MATCH (p)-[:knows]->(x) RETURN x"),
        ["bob", "carol", "heidi"],
        "GQ-23 golden"
    );
}
