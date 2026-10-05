//! The pattern lane: undirected edges, label expressions, relation wildcards / negation,
//! quantified path patterns and `EXISTS { .. }` pattern predicates.
//!
//! Every answer is checked against an independent naive evaluator defined in this file (plain
//! loops over the fixture constants of `common`; no code shared with the engine or the
//! binder) and, where `docs/golden-queries.md` has a literal answer for the same relation
//! (GQ-07..13), against that literal. Each construct also has error-path tests.

mod common;
use std::collections::BTreeSet;

use common::*;
use nodus::{Error, Value};
use nodus_gql::{compile, execute, verify_scopes, Cell, GqlError, Origin, Output};

// ---------------------------------------------------------------------------- fixture

/// Extra labels on top of `common::build`: `Vip` and `Admin` overlap `Person` / `Org`, so
/// label expressions have something to combine.
const VIP: [&str; 4] = ["alice", "dave", "heidi", "acme"];
const ADMIN: [&str; 2] = ["alice", "bob"];

fn labelled() -> Fx {
    let fx = build();
    {
        let mut t = fx.db.write();
        for (label, list) in [("Vip", &VIP[..]), ("Admin", &ADMIN[..])] {
            for n in list {
                let i = fx.names.iter().position(|x| x == n).unwrap();
                t.set_label(fx.ids[i], label).unwrap();
            }
        }
        t.commit().unwrap();
    }
    fx
}

// ---------------------------------------------------------------------------- oracle

type Set = BTreeSet<&'static str>;

#[derive(Clone, Copy, PartialEq)]
enum D {
    Out,
    In,
    Both,
}

const ALL_RELS: [&str; 3] = ["knows", "works_at", "sent"];

fn pairs_of(rel: &str) -> Vec<(&'static str, &'static str)> {
    match rel {
        "knows" => KNOWS.to_vec(),
        "works_at" => WORKS_AT.to_vec(),
        "sent" => {
            let mut v: Vec<_> = SENT.to_vec();
            v.sort();
            v.dedup();
            v
        }
        _ => panic!("oracle has no relation {rel}"),
    }
}

fn step(rels: &[&str], d: D, v: &str) -> Set {
    let mut out = Set::new();
    for r in rels {
        for (s, t) in pairs_of(r) {
            if d != D::In && s == v {
                out.insert(t);
            }
            if d != D::Out && t == v {
                out.insert(s);
            }
        }
    }
    out
}

fn step_set(rels: &[&str], d: D, from: &Set) -> Set {
    from.iter().flat_map(|v| step(rels, d, v)).collect()
}

/// Walks of length `min..=max` (`None` = up to 40, beyond any cycle of the 14-vertex fixture).
fn walk(from: &str, rels: &[&str], d: D, min: usize, max: Option<usize>) -> Set {
    let mut cur: Set = std::iter::once(leak(from)).collect();
    let mut out = Set::new();
    if min == 0 {
        out.extend(cur.iter().copied());
    }
    for len in 1..=max.unwrap_or(40) {
        cur = step_set(rels, d, &cur);
        if len >= min {
            out.extend(cur.iter().copied());
        }
    }
    out
}

fn leak(n: &str) -> &'static str {
    Oracle
        .all()
        .into_iter()
        .find(|x| *x == n)
        .expect("a fixture name")
}

fn order(s: &Set) -> Vec<&'static str> {
    Oracle.all().into_iter().filter(|n| s.contains(n)).collect()
}

fn labels_of(n: &str) -> Vec<&'static str> {
    let mut v = Vec::new();
    if PEOPLE.iter().any(|p| p.0 == n) {
        v.push("Person");
    }
    if ORGS.contains(&n) {
        v.push("Org");
    }
    if TOPICS.contains(&n) {
        v.push("Topic");
    }
    if VIP.contains(&n) {
        v.push("Vip");
    }
    if ADMIN.contains(&n) {
        v.push("Admin");
    }
    v
}

fn has(n: &str, l: &str) -> bool {
    labels_of(n).contains(&l)
}

fn person(n: &str) -> Option<&'static (&'static str, i64, Option<&'static str>, bool)> {
    PEOPLE.iter().find(|p| p.0 == n)
}

fn persons() -> Vec<&'static str> {
    PEOPLE.iter().map(|p| p.0).collect()
}

// ---------------------------------------------------------------------------- helpers

fn show(fx: &Fx, c: &Cell) -> String {
    match c {
        Cell::Vertex(v) => fx.names_of(&[*v])[0].to_string(),
        Cell::Edge(e) => format!(
            "sent#{}",
            fx.sent.iter().position(|x| x == e).expect("a sent edge")
        ),
        Cell::Null => "null".into(),
        Cell::Value(Value::String(s)) => s.clone(),
        Cell::Value(Value::I64(n)) => n.to_string(),
        Cell::Value(other) => format!("{other:?}"),
        other => format!("{other:?}"),
    }
}

/// Sorted rows of a table result.
fn rows(fx: &Fx, text: &str) -> Vec<Vec<String>> {
    let snap = fx.db.snapshot();
    match execute(&snap, text).unwrap_or_else(|e| panic!("{text}: {e}")) {
        Output::Table { rows, .. } => {
            let mut r: Vec<Vec<String>> = rows
                .iter()
                .map(|r| r.iter().map(|c| show(fx, c)).collect())
                .collect();
            r.sort();
            r
        }
        other => panic!("{text}: expected a table, got {other:?}"),
    }
}

fn pair_rows(ps: impl IntoIterator<Item = (&'static str, &'static str)>) -> Vec<Vec<String>> {
    let mut r: Vec<Vec<String>> = ps
        .into_iter()
        .map(|(a, b)| vec![a.to_string(), b.to_string()])
        .collect();
    r.sort();
    r.dedup();
    r
}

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

fn syntax_error(text: &str) {
    assert!(
        matches!(compile(text), Err(GqlError::Syntax { .. })),
        "{text}: expected a syntax error"
    );
}

fn from_person(p: &str, hop: &str) -> String {
    format!("MATCH (a:Person){hop}(x) WHERE a.name = '{p}' RETURN x")
}

fn set_of(v: &[&'static str]) -> Set {
    v.iter().copied().collect()
}

// ---------------------------------------------------------------------------- undirected

#[test]
fn undirected_edges_match_the_oracle_and_the_golden_neighbourhoods() {
    let fx = labelled();
    // GQ-07 (out) and GQ-11 (in) golden literals; the undirected hop is their union.
    assert_eq!(
        verts(&fx, &from_person("alice", "-[:knows]->")),
        ["bob", "carol"]
    );
    assert_eq!(
        verts(&fx, &from_person("carol", "<-[:knows]-")),
        ["alice", "bob"]
    );
    let got = verts(&fx, &from_person("carol", "-[:knows]-"));
    assert_eq!(
        got,
        ["alice", "bob", "dave"],
        "carol: in {{alice, bob}} + out {{dave}}"
    );
    assert_eq!(
        verts(&fx, &from_person("carol", "<-[:knows]->")),
        got,
        "`<-[..]->` is also undirected"
    );

    for p in persons() {
        for (hop, rels) in [
            ("-[:knows]-", vec!["knows"]),
            ("-[:knows|works_at]-", vec!["knows", "works_at"]),
        ] {
            assert_eq!(
                verts(&fx, &from_person(p, hop)),
                order(&step(&rels, D::Both, p)),
                "{p} {hop}"
            );
        }
    }

    // A reversed plan: the filtered variable is on the right.
    assert_eq!(
        verts(
            &fx,
            "MATCH (x)-[:knows]-(a:Person) WHERE a.name = 'alice' RETURN x"
        ),
        ["bob", "carol"]
    );

    // Both orientations of every pair.
    let want = pair_rows(KNOWS.iter().flat_map(|(a, b)| [(*a, *b), (*b, *a)]));
    assert_eq!(
        rows(&fx, "MATCH (a:Person)-[:knows]-(b:Person) RETURN a, b"),
        want
    );
    assert_eq!(want.len(), 16);

    // COUNT over an undirected hop.
    let snap = fx.db.snapshot();
    assert_eq!(
        execute(
            &snap,
            "MATCH (a:Person)-[:knows]-(b) WHERE a.name = 'bob' RETURN COUNT(b)"
        )
        .unwrap(),
        Output::Count(2)
    );
}

#[test]
fn undirected_variable_length_hops_are_walks_with_either_direction_each_step() {
    let fx = labelled();
    let cases: [(&str, usize, Option<usize>); 7] = [
        ("*1..1", 1, Some(1)),
        ("*1..2", 1, Some(2)),
        ("*2", 2, Some(2)),
        ("*1..3", 1, Some(3)),
        ("*2..", 2, None),
        ("*", 1, None),
        ("*..2", 1, Some(2)),
    ];
    for p in ["alice", "carol", "grace", "acme"] {
        for (spec, min, max) in cases {
            let hop = format!("-[:knows{spec}]-");
            let q = format!("MATCH (a) -[:knows{spec}]-(x) WHERE a.name = '{p}' RETURN x");
            let _ = hop;
            assert_eq!(
                verts(&fx, &q),
                order(&walk(p, &["knows"], D::Both, min, max)),
                "{q}"
            );
        }
    }
    // A concrete hand check: from carol, one undirected hop is {alice, bob, dave}; two hops
    // reach back to carol herself (carol-alice-carol) and on to {erin} via dave.
    let two = verts(
        &fx,
        "MATCH (a) -[:knows*2]-(x) WHERE a.name = 'carol' RETURN x",
    );
    assert_eq!(two, ["alice", "bob", "carol", "erin"]);
    // Multi-relation walks.
    let q = "MATCH (a) -[:knows|works_at*1..2]-(x) WHERE a.name = 'alice' RETURN x";
    assert_eq!(
        verts(&fx, q),
        order(&walk("alice", &["knows", "works_at"], D::Both, 1, Some(2)))
    );
    // Backwards planning of an undirected variable-length hop.
    let q = "MATCH (x) -[:knows*1..2]-(a:Person) WHERE a.name = 'grace' RETURN x";
    assert_eq!(
        verts(&fx, q),
        order(&walk("grace", &["knows"], D::Both, 1, Some(2)))
    );
}

#[test]
fn undirected_edge_variables_bind_each_parallel_edge() {
    let fx = labelled();
    let snap = fx.db.snapshot();
    let edges = |text: &str| -> Vec<usize> {
        let Output::Edges(es) = execute(&snap, text).unwrap_or_else(|e| panic!("{text}: {e}"))
        else {
            panic!()
        };
        es.iter()
            .map(|e| fx.sent.iter().position(|x| x == e).unwrap())
            .collect()
    };
    // sent: 0 alice->bob, 1 alice->bob, 2 bob->carol, 3 carol->alice.
    assert_eq!(
        edges("MATCH (a)-[e:sent]-(b) WHERE a.name = 'bob' RETURN e"),
        [0, 1, 2]
    );
    assert_eq!(
        edges("MATCH (a)-[e:sent]-(b) WHERE a.name = 'carol' RETURN e"),
        [2, 3]
    );
    assert_eq!(
        edges("MATCH (a)<-[e:sent]-(b) WHERE a.name = 'bob' RETURN e"),
        [0, 1]
    );
    let r = rows(
        &fx,
        "MATCH (a)-[e:sent]-(b) WHERE a.name = 'alice' RETURN e, b",
    );
    assert_eq!(
        r,
        vec![
            vec!["sent#0".to_string(), "bob".into()],
            vec!["sent#1".into(), "bob".into()],
            vec!["sent#3".into(), "carol".into()],
        ]
    );
    // An edge variable cannot bind a wildcard, an expression or a variable-length hop.
    for q in [
        "MATCH (a)-[e]-(b) RETURN e",
        "MATCH (a)-[e:!knows]-(b) RETURN e",
        "MATCH (a)-[e:sent*1..2]-(b) RETURN e",
        "MATCH (a)-[e:sent|knows]-(b) RETURN e",
    ] {
        let m = if q.contains("sent|knows") {
            // A plain alternation is the classic form (refused by the existing rule).
            let snap = fx.db.snapshot();
            match execute(&snap, q) {
                Err(GqlError::Unsupported(m)) => m,
                other => panic!("{q}: {other:?}"),
            }
        } else {
            unsupported(&fx, q)
        };
        assert!(m.contains("single"), "{q}: {m}");
    }
}

#[test]
fn undirected_triangle_join() {
    let fx = labelled();
    let mut want = Vec::new();
    for a in persons() {
        for b in step(&["knows"], D::Both, a) {
            for c in step(&["knows"], D::Both, b) {
                if step(&["knows"], D::Both, c).contains(a) {
                    want.push(vec![a.to_string(), b.to_string(), c.to_string()]);
                }
            }
        }
    }
    want.sort();
    assert_eq!(
        want.len(),
        6,
        "one triangle (alice, bob, carol), six orderings"
    );
    let got = rows(
        &fx,
        "MATCH (a:Person)-[:knows]-(b), (b)-[:knows]-(c), (c)-[:knows]-(a) RETURN a, b, c",
    );
    assert_eq!(got, want);
}

// ---------------------------------------------------------------------------- label expressions

#[test]
fn label_expressions_are_set_algebra_over_label_columns() {
    let fx = labelled();
    type Case = (&'static str, fn(&str) -> bool);
    let cases: Vec<Case> = vec![
        ("Person|Org", |n| has(n, "Person") || has(n, "Org")),
        ("Person&Vip", |n| has(n, "Person") && has(n, "Vip")),
        ("!Person", |n| !has(n, "Person")),
        ("(Person|Org)&!Vip", |n| {
            (has(n, "Person") || has(n, "Org")) && !has(n, "Vip")
        }),
        ("Org&Person", |n| has(n, "Org") && has(n, "Person")),
        ("Vip|Admin", |n| has(n, "Vip") || has(n, "Admin")),
        ("!(Person|Org)", |n| !(has(n, "Person") || has(n, "Org"))),
        ("Person&!Vip&!Admin", |n| {
            has(n, "Person") && !has(n, "Vip") && !has(n, "Admin")
        }),
        ("!!Vip", |n| has(n, "Vip")),
        ("Person|Org&Vip", |n| {
            has(n, "Person") || (has(n, "Org") && has(n, "Vip"))
        }),
        ("Ghost|Org", |n| has(n, "Org")),
        ("!Ghost", |_| true),
        ("Ghost&Person", |_| false),
    ];
    for (expr, f) in cases {
        let want: Vec<&str> = Oracle.all().into_iter().filter(|n| f(n)).collect();
        assert_eq!(
            verts(&fx, &format!("MATCH (p:{expr}) RETURN p")),
            want,
            "(p:{expr})"
        );
    }
    // Disjunction golden: Persons and Orgs are the 11 non-Topic vertices.
    assert_eq!(verts(&fx, "MATCH (p:Person|Org) RETURN p").len(), 11);

    // As a hop target, with a property predicate, and in a join with both ends expressions.
    assert_eq!(
        verts(&fx, "MATCH (a:Person)-[:works_at]->(o:Org&Vip) RETURN o"),
        ["acme"]
    );
    assert_eq!(
        verts(&fx, "MATCH (a:Person)-[:works_at]->(o:!Vip) RETURN o"),
        ["globex", "initech"]
    );
    assert_eq!(
        verts(&fx, "MATCH (p:Person|Org) WHERE p.name = 'acme' RETURN p"),
        ["acme"]
    );
    assert_eq!(
        verts(&fx, "MATCH (p:Person|Org) WHERE p.age >= 50 RETURN p"),
        ["erin"]
    );
    let want =
        pair_rows(KNOWS.iter().copied().filter(|(a, b)| {
            (has(a, "Vip") || has(a, "Admin")) && has(b, "Person") && !has(b, "Vip")
        }));
    assert_eq!(
        rows(
            &fx,
            "MATCH (p:Vip|Admin)-[:knows]->(q:Person&!Vip) RETURN p, q"
        ),
        want
    );

    // A plain `:Label` is unchanged and an unknown plain label is still the engine's error.
    assert_eq!(
        verts(&fx, "MATCH (p:Org) RETURN p"),
        ["acme", "globex", "initech"]
    );
}

#[test]
fn label_expression_errors() {
    let fx = labelled();
    for bad in [
        "MATCH (p:Person|) RETURN p",
        "MATCH (p:&Person) RETURN p",
        "MATCH (p:!) RETURN p",
        "MATCH (p:(Person) RETURN p",
    ] {
        syntax_error(bad);
    }
    let m = unsupported(
        &fx,
        "MATCH (a:Person|Org), (b:Person) =[m:meeting {organizer: a, attendee: b}]= RETURN m",
    );
    assert!(m.contains("hyperedge constraint"), "{m}");
    // A label expression in a UNION branch runs on the branch-wise (staged) union.
    let snap = fx.db.snapshot();
    match execute(&snap, "MATCH (a:Person|Org) RETURN a UNION MATCH (b:Topic) RETURN b") {
        Ok(Output::Table { rows, .. }) => assert!(!rows.is_empty()),
        other => panic!("expected a table, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------- relation wildcards / negation

#[test]
fn relation_wildcards_and_negation_range_over_the_declared_binary_relations() {
    let fx = labelled();
    let from_alice = |hop: &str| verts(&fx, &from_person("alice", hop));
    let want = |rels: &[&str], d: D| order(&step(rels, d, "alice"));

    // GQ-13's golden literal, reached by negation: every relation but `sent`.
    assert_eq!(
        from_alice("-[:!sent]->"),
        ["bob", "carol", "acme"],
        "GQ-13 golden"
    );
    assert_eq!(
        from_alice("-[:!sent]->"),
        want(&["knows", "works_at"], D::Out)
    );

    // The wildcard is every binary relation (knows, works_at, sent); hyper-relations are not edges.
    assert_eq!(from_alice("-[]->"), want(&ALL_RELS, D::Out));
    assert_eq!(
        from_alice("-->"),
        want(&ALL_RELS, D::Out),
        "`-->` is the bracketless wildcard"
    );
    assert_eq!(
        from_alice("-[:!knows]->"),
        want(&["works_at", "sent"], D::Out)
    );
    assert_eq!(
        from_alice("-[:!(knows|works_at)]->"),
        want(&["sent"], D::Out)
    );
    assert_eq!(
        from_alice("-[:!knows&!works_at]->"),
        want(&["sent"], D::Out)
    );
    assert_eq!(
        from_alice("-[:knows|!works_at]->"),
        want(&["knows", "sent"], D::Out)
    );
    assert_eq!(
        from_alice("-[:!(knows|works_at|sent)]->"),
        Vec::<&str>::new()
    );
}

#[test]
fn relation_expression_directions_and_lengths() {
    let fx = labelled();
    let q = |p: &str, hop: &str| verts(&fx, &from_person(p, hop));
    let want = |p: &str, rels: &[&str], d: D| order(&step(rels, d, p));
    assert_eq!(q("carol", "<-[]-"), want("carol", &ALL_RELS, D::In));
    assert_eq!(q("carol", "<--"), want("carol", &ALL_RELS, D::In));
    assert_eq!(q("carol", "-[]-"), want("carol", &ALL_RELS, D::Both));
    assert_eq!(q("carol", "--"), want("carol", &ALL_RELS, D::Both));
    assert_eq!(q("carol", "<-->"), want("carol", &ALL_RELS, D::Both));
    assert_eq!(
        q("carol", "-[:!sent]-"),
        want("carol", &["knows", "works_at"], D::Both)
    );
    assert_eq!(
        q("carol", "<-[:!knows]-"),
        want("carol", &["works_at", "sent"], D::In)
    );
    for (spec, min, max) in [("*1..2", 1, Some(2)), ("*2", 2, Some(2)), ("*", 1, None)] {
        for (hop, d) in [
            (format!("-[{spec}]->"), D::Out),
            (format!("<-[{spec}]-"), D::In),
            (format!("-[{spec}]-"), D::Both),
        ] {
            for p in ["alice", "grace"] {
                assert_eq!(
                    q(p, &hop),
                    order(&walk(p, &ALL_RELS, d, min, max)),
                    "{p} {hop}"
                );
            }
        }
        let hop = format!("-[:!sent{spec}]->");
        assert_eq!(
            q("alice", &hop),
            order(&walk("alice", &["knows", "works_at"], D::Out, min, max)),
            "{hop}"
        );
    }
    // A planner-reversed wildcard.
    assert_eq!(
        verts(
            &fx,
            "MATCH (x)-[:!works_at]->(a:Person) WHERE a.name = 'carol' RETURN x"
        ),
        order(&step(&["knows", "sent"], D::In, "carol"))
    );
    // Joined: wildcard between two filtered variables is a membership test.
    assert_eq!(
        rows(
            &fx,
            "MATCH (a:Person)-[]->(b:Org) WHERE a.age < 30 RETURN a, b"
        ),
        pair_rows(
            WORKS_AT
                .iter()
                .copied()
                .filter(|(a, _)| person(a).unwrap().1 < 30)
        )
    );
}

#[test]
fn relation_expression_errors() {
    let fx = labelled();
    let snap = fx.db.snapshot();
    // A name that is not a declared binary relation is the engine's UnknownName, also under `!`
    // and for a hyper-relation (not an edge).
    for q in [
        "MATCH (a)-[:!nope]->(b) RETURN b",
        "MATCH (a)-[:!meeting]->(b) RETURN b",
        "MATCH (a)-[:knows|!nope]->(b) RETURN b",
        "MATCH (a)-[:nope]-(b) RETURN b",
    ] {
        assert!(
            matches!(
                execute(&snap, q),
                Err(GqlError::Engine(Error::UnknownName(_)))
            ),
            "{q}"
        );
    }
    for bad in [
        "MATCH (a)-[:]->(b) RETURN b",
        "MATCH (a)-[:!]->(b) RETURN b",
        "MATCH (a)-[:a&]->(b) RETURN b",
        "MATCH (a)-[:r->(b) RETURN b",
    ] {
        syntax_error(bad);
    }
}

// ---------------------------------------------------------------------------- quantified path patterns

fn qp(p: &str, quant: &str) -> String {
    format!("MATCH (a:Person) ((x)-[:knows]->(y)){quant} (b) WHERE a.name = '{p}' RETURN b")
}

#[test]
fn quantified_groups_reproduce_the_golden_variable_length_answers() {
    let fx = labelled();
    // GQ-08, GQ-09, GQ-10 golden literals.
    assert_eq!(
        verts(&fx, &qp("alice", "{1,2}")),
        ["bob", "carol", "dave"],
        "GQ-08"
    );
    assert_eq!(verts(&fx, &qp("alice", "{2}")), ["carol", "dave"], "GQ-09");
    assert_eq!(
        verts(&fx, &qp("alice", "{1,}")),
        ["bob", "carol", "dave", "erin", "frank", "grace", "heidi"],
        "GQ-10"
    );
    assert_eq!(
        verts(&fx, &qp("alice", "+")),
        verts(&fx, &qp("alice", "{1,}"))
    );
    // GQ-12 through a reversed group: dave, erin, frank at reverse distance 1..3 (not carol).
    let rev = |q: &str| {
        format!("MATCH (a:Person) ((x)<-[:knows]-(y)){q} (b) WHERE a.name = 'grace' RETURN b")
    };
    assert_eq!(
        verts(&fx, &rev("{1,3}")),
        ["dave", "erin", "frank"],
        "GQ-12"
    );
    assert_eq!(
        verts(&fx, &rev("{1,4}")),
        ["carol", "dave", "erin", "frank"],
        "GQ-12 at Bounded(4)"
    );
    // The quantifier forms against the oracle, for every person.
    let forms: [(&str, usize, Option<usize>); 9] = [
        ("{1}", 1, Some(1)),
        ("{2}", 2, Some(2)),
        ("{1,3}", 1, Some(3)),
        ("{0,2}", 0, Some(2)),
        ("{,2}", 0, Some(2)),
        ("{2,}", 2, None),
        ("*", 0, None),
        ("+", 1, None),
        ("?", 0, Some(1)),
    ];
    for p in persons() {
        for (quant, min, max) in forms {
            assert_eq!(
                verts(&fx, &qp(p, quant)),
                order(&walk(p, &["knows"], D::Out, min, max)),
                "{p} {quant}"
            );
        }
    }
    // `{0,..}` includes the start itself; `{1,..}` does not (alice is on no knows-cycle).
    assert!(verts(&fx, &qp("alice", "{0,1}")).contains(&"alice"));
    assert!(!verts(&fx, &qp("alice", "{1,}")).contains(&"alice"));
    // No quantifier is one repetition.
    assert_eq!(verts(&fx, &qp("alice", "")), ["bob", "carol"]);
}

#[test]
fn quantified_groups_with_longer_bodies_constraints_and_neighbours() {
    let fx = labelled();
    let q = |p: &str, body: &str, quant: &str| {
        verts(
            &fx,
            &format!("MATCH (a) ({body}){quant} (b) WHERE a.name = '{p}' RETURN b"),
        )
    };
    // Two-hop body: knows then knows = even walks.
    for p in ["alice", "bob", "dave"] {
        let two = |k: usize| walk(p, &["knows"], D::Out, 2 * k, Some(2 * k));
        let mut want = two(1);
        want.extend(two(2));
        assert_eq!(
            q(p, "(x)-[:knows]->(m)-[:knows]->(y)", "{1,2}"),
            order(&want),
            "{p}"
        );
    }
    // Heterogeneous body: knows then works_at; a second repetition has no knows out of an Org.
    for p in persons() {
        let mid = step(&["knows"], D::Out, p);
        let want: Set = step_set(&["works_at"], D::Out, &mid);
        assert_eq!(
            q(p, "(x)-[:knows]->(m)-[:works_at]->(o)", "{1,2}"),
            order(&want),
            "{p}"
        );
    }
    // Multi-relation body and an undirected body.
    for p in ["alice", "heidi"] {
        assert_eq!(
            q(p, "(x)-[:knows|works_at]->(y)", "{1,2}"),
            order(&walk(p, &["knows", "works_at"], D::Out, 1, Some(2)))
        );
        assert_eq!(
            q(p, "(x)-[:knows]-(y)", "{2}"),
            order(&walk(p, &["knows"], D::Both, 2, Some(2)))
        );
    }
    // A wildcard body.
    assert_eq!(
        q("alice", "(x)-[]->(y)", "{1,2}"),
        order(&walk("alice", &ALL_RELS, D::Out, 1, Some(2)))
    );

    // Inner predicate: every repetition must end on age > 30 (alice: bob only; carol: dave, erin).
    let aged = |p: &str| q(p, "(x)-[:knows]->(y) WHERE y.age > 30", "{1,3}");
    let oracle_aged = |p: &str| {
        let (mut cur, mut out) = (set_of(&[leak(p)]), Set::new());
        for _ in 0..3 {
            cur = step_set(&["knows"], D::Out, &cur)
                .into_iter()
                .filter(|n| person(n).is_some_and(|x| x.1 > 30))
                .collect();
            out.extend(cur.iter().copied());
        }
        order(&out)
    };
    assert_eq!(aged("alice"), ["bob"]);
    assert_eq!(aged("carol"), ["dave", "erin"]);
    for p in persons() {
        assert_eq!(aged(p), oracle_aged(p), "{p}");
    }
    // Inner start label expression: the start of every repetition must not be a Vip.
    // bob -> carol (bob is not Vip), then carol (not Vip) -> dave; dave is Vip, so it stops.
    assert_eq!(
        q("bob", "(x:!Vip)-[:knows]->(y)", "{1,3}"),
        ["carol", "dave"]
    );
    assert_eq!(
        q("alice", "(x:!Vip)-[:knows]->(y)", "{1,3}"),
        Vec::<&str>::new(),
        "alice is a Vip"
    );
    assert_eq!(
        q("acme", "(x:Person)-[:knows]->(y)", "{0,3}"),
        ["acme"],
        "zero repetitions keep the start"
    );

    // Neighbours: a hop before and a hop after the group.
    let acme_peers: Set = ["alice", "bob", "frank"].into_iter().collect();
    let mut want = Set::new();
    for p in &acme_peers {
        want.extend(walk(p, &["knows"], D::Out, 1, Some(2)));
    }
    assert_eq!(
        verts(&fx, "MATCH (o:Org)<-[:works_at]-(p) ((x)-[:knows]->(y)){1,2} (b) WHERE o.name = 'acme' RETURN b"),
        order(&want)
    );
    let want: Set = step_set(
        &["works_at"],
        D::Out,
        &walk("alice", &["knows"], D::Out, 2, Some(2)),
    );
    assert_eq!(
        verts(
            &fx,
            "MATCH (a:Person) ((x)-[:knows]->(y)){2} (b)-[:works_at]->(o) WHERE a.name = 'alice' RETURN o"
        ),
        order(&want)
    );

    // Both ends constrained (a membership test), and walked backwards from the right end.
    assert_eq!(
        verts(
            &fx,
            "MATCH (a) ((x)-[:knows]->(y)){2} (b) WHERE b.name = 'erin' RETURN a"
        ),
        ["carol"],
        "carol-dave-erin is the only knows walk of length 2 ending at erin"
    );
    assert_eq!(
        rows(&fx, "MATCH (a) ((x)-[:knows]->(y)){2} (b) WHERE a.name = 'carol' AND b.name = 'erin' RETURN a, b"),
        pair_rows([("carol", "erin")])
    );
    assert!(rows(&fx, "MATCH (a) ((x)-[:knows]->(y)){2} (b) WHERE a.name = 'carol' AND b.name = 'bob' RETURN a, b")
        .is_empty());
    // The whole relation, against the oracle.
    let want = pair_rows(persons().into_iter().flat_map(|p| {
        walk(p, &["knows"], D::Out, 1, Some(3))
            .into_iter()
            .filter(|n| person(n).is_some())
            .map(move |n| (p, n))
    }));
    assert_eq!(
        rows(
            &fx,
            "MATCH (a:Person) ((x)-[:knows]->(y)){1,3} (b:Person) RETURN a, b"
        ),
        want
    );

    let snap = fx.db.snapshot();
    assert_eq!(
        execute(
            &snap,
            &qp("alice", "{1,2}").replace("RETURN b", "RETURN COUNT(b)")
        )
        .unwrap(),
        Output::Count(3)
    );
}

#[test]
fn quantified_group_errors() {
    let fx = labelled();
    let m = unsupported(
        &fx,
        "MATCH (a) ((w) ((x)-[:knows]->(y)){2} (z)){2} (b) RETURN b",
    );
    assert!(m.contains("nested"), "{m}");
    let m = unsupported(
        &fx,
        "MATCH (a) ((x)=[:meeting {organizer: x, attendee: y}]=(y)){1,2} (b) RETURN b",
    );
    assert!(m.contains("hyperedge"), "{m}");
    let m = unsupported(&fx, "MATCH (a) ((x)-[e:sent]->(y)){1,2} (b) RETURN b");
    assert!(m.contains("edge variable"), "{m}");
    let m = unsupported(&fx, "MATCH (a) ((x)-[:knows]->(x)){1,2} (b) RETURN b");
    assert!(m.contains("twice"), "{m}");
    // Group variables are local: they cannot be returned or used outside the group.
    assert!(bind_error(&fx, "MATCH (a) ((x)-[:knows]->(y)){1,2} (b) RETURN y").contains("`y`"));
    assert!(bind_error(
        &fx,
        "MATCH (a) ((x)-[:knows]->(y)){1,2} (b) WHERE y.age > 1 RETURN b"
    )
    .contains("`y`"));
    assert!(bind_error(
        &fx,
        "MATCH (a) ((x)-[:knows]->(y) WHERE b.age > 1){1,2} (b) RETURN b"
    )
    .contains("`b`"));
    assert!(bind_error(&fx, "MATCH (a) ((x)-[:knows]->(y)){3,1} (b) RETURN b").contains("empty"));
    // A group is evaluated by the join evaluator: not combined with a hyperedge constraint or UNION.
    let m = unsupported(
        &fx,
        "MATCH (a) ((x)-[:knows]->(y)){1,2} (b), (c) =[m:meeting {organizer: b}]= RETURN m",
    );
    assert!(m.contains("hyperedge constraint"), "{m}");
    for bad in [
        "MATCH (a) ((x)-[:knows]->(y)){1,2} RETURN a",
        "MATCH (a) ((x)-[:knows]->(y)){1,2 (b) RETURN b",
        "MATCH (a) ((x)-[:knows]->(y)){} (b) RETURN b",
        "MATCH (a) ((x)-[:knows]->(y)){,} (b) RETURN b",
        "MATCH (a) ((x)-[:knows]->(y) (b) RETURN b",
    ] {
        syntax_error(bad);
    }
}

// ---------------------------------------------------------------------------- EXISTS

fn works_at(p: &str) -> Option<&'static str> {
    WORKS_AT.iter().find(|(a, _)| *a == p).map(|(_, o)| *o)
}

#[test]
fn exists_is_a_semi_join_and_not_exists_an_anti_join() {
    let fx = labelled();
    let q = |t: &str| verts(&fx, t);
    // Semi-join with an inner predicate.
    let want: Vec<&str> = persons()
        .into_iter()
        .filter(|p| works_at(p) == Some("acme"))
        .collect();
    assert_eq!(
        q("MATCH (p:Person) WHERE EXISTS { (p)-[:works_at]->(o:Org) WHERE o.name = 'acme' } RETURN p"),
        want
    );
    assert_eq!(want, ["alice", "bob", "frank"]);
    // The optional MATCH keyword inside the braces.
    assert_eq!(
        q("MATCH (p:Person) WHERE EXISTS { MATCH (p)-[:works_at]->(o:Org) WHERE o.name = 'acme' } RETURN p"),
        want
    );
    // Anti-join: nobody is known by heidi's... heidi is the only Person with no outgoing knows.
    let want: Vec<&str> = persons()
        .into_iter()
        .filter(|p| !KNOWS.iter().any(|(a, _)| a == p))
        .collect();
    assert_eq!(
        q("MATCH (p:Person) WHERE NOT EXISTS { (p)-[:knows]->(q) } RETURN p"),
        want
    );
    assert_eq!(want, ["heidi"]);
    // Incoming direction, undirected, wildcard and variable-length inner patterns.
    let want: Vec<&str> = persons()
        .into_iter()
        .filter(|p| KNOWS.iter().all(|(_, b)| b != p))
        .collect();
    assert_eq!(
        q("MATCH (p:Person) WHERE NOT EXISTS { (p)<-[:knows]-(q) } RETURN p"),
        want
    );
    assert_eq!(want, ["alice"]);
    let want: Vec<&str> = persons()
        .into_iter()
        .filter(|p| {
            walk(p, &["knows"], D::Both, 2, Some(2))
                .iter()
                .any(|n| has(n, "Vip"))
        })
        .collect();
    assert_eq!(
        q("MATCH (p:Person) WHERE EXISTS { (p)-[:knows*2]-(q:Vip) } RETURN p"),
        want
    );
    let want: Vec<&str> = persons()
        .into_iter()
        .filter(|p| !step(&["sent"], D::Both, p).is_empty())
        .collect();
    assert_eq!(
        q("MATCH (p:Person) WHERE EXISTS { (p)-[:sent]-() } RETURN p"),
        want
    );
    assert_eq!(
        q("MATCH (p:Person) WHERE EXISTS { (p)-[:sent]-(q) } RETURN p"),
        ["alice", "bob", "carol"]
    );
    let want: Vec<&str> = persons()
        .into_iter()
        .filter(|p| !step(&["knows", "works_at", "sent"], D::Out, p).is_empty())
        .collect();
    assert_eq!(
        q("MATCH (p:Person) WHERE EXISTS { (p)-[]->(q) } RETURN p"),
        want
    );
    // A quantified group and a label expression inside the predicate.
    let want: Vec<&str> = persons()
        .into_iter()
        .filter(|p| {
            walk(p, &["knows"], D::Out, 2, Some(2))
                .iter()
                .any(|n| has(n, "Vip") && has(n, "Person"))
        })
        .collect();
    assert_eq!(
        q("MATCH (p:Person) WHERE EXISTS { (p) ((x)-[:knows]->(y)){2} (z:Vip&Person) } RETURN p"),
        want
    );

    // Combined with ordinary predicates, several pattern predicates, and a negation.
    let want: Vec<&str> = persons()
        .into_iter()
        .filter(|p| person(p).unwrap().2 == Some("Zurich"))
        .filter(|p| works_at(p) == Some("acme"))
        .filter(|p| KNOWS.iter().any(|(a, _)| a == p))
        .collect();
    assert_eq!(
        q("MATCH (p:Person) WHERE p.city = 'Zurich' AND EXISTS { (p)-[:works_at]->(o) WHERE o.name = 'acme' } \
           AND EXISTS { (p)-[:knows]->(q) } RETURN p"),
        want
    );
    assert_eq!(want, ["alice", "bob"]);
    assert_eq!(
        q("MATCH (p:Person) WHERE EXISTS { (p)-[:works_at]->(o:Org) } AND NOT EXISTS { (p)-[:knows]->(q) } RETURN p"),
        ["heidi"]
    );
}

#[test]
fn exists_correlates_through_every_shared_variable_and_may_be_uncorrelated() {
    let fx = labelled();
    // Colleagues who know each other: correlated on (a, b); the organisation is local.
    let want = pair_rows(
        KNOWS
            .iter()
            .copied()
            .filter(|(a, b)| works_at(a) == works_at(b)),
    );
    assert_eq!(want, pair_rows([("alice", "bob"), ("carol", "dave")]));
    assert_eq!(
        rows(&fx, "MATCH (a:Person)-[:knows]->(b) WHERE EXISTS { (a)-[:works_at]->(o)<-[:works_at]-(b) } RETURN a, b"),
        want
    );
    let anti = pair_rows(
        KNOWS
            .iter()
            .copied()
            .filter(|(a, b)| works_at(a) != works_at(b)),
    );
    assert_eq!(
        rows(&fx, "MATCH (a:Person)-[:knows]->(b) WHERE NOT EXISTS { (a)-[:works_at]->(o)<-[:works_at]-(b) } RETURN a, b"),
        anti
    );
    assert_eq!(want.len() + anti.len(), KNOWS.len());

    // Uncorrelated: a global condition on the graph.
    let all: Vec<&str> = persons();
    assert_eq!(
        verts(
            &fx,
            "MATCH (p:Person) WHERE EXISTS { (x:Org) WHERE x.name = 'acme' } RETURN p"
        ),
        all
    );
    assert_eq!(
        verts(
            &fx,
            "MATCH (p:Person) WHERE EXISTS { (x:Org) WHERE x.name = 'nope' } RETURN p"
        ),
        Vec::<&str>::new()
    );
    assert_eq!(
        verts(
            &fx,
            "MATCH (p:Person) WHERE NOT EXISTS { (x:Org) WHERE x.name = 'nope' } RETURN p"
        ),
        all
    );

    // Locals are per predicate: the same local name in two predicates is two variables.
    assert_eq!(
        verts(
            &fx,
            "MATCH (p:Person) WHERE EXISTS { (p)-[:works_at]->(o) WHERE o.name = 'acme' } \
             AND EXISTS { (p)-[:knows]->(o) WHERE o.name = 'bob' } RETURN p"
        ),
        ["alice"]
    );
    // The result of an EXISTS query composes with COUNT and aggregates.
    let snap = fx.db.snapshot();
    assert_eq!(
        execute(&snap, "MATCH (p:Person) WHERE EXISTS { (p)-[:works_at]->(o:Org) WHERE o.name = 'acme' } RETURN COUNT(p)")
            .unwrap(),
        Output::Count(3)
    );
    let r = rows(
        &fx,
        "MATCH (p:Person) WHERE EXISTS { (p)-[:works_at]->(o:Org) WHERE o.name = 'acme' } RETURN SUM(p.age)",
    );
    assert_eq!(
        r,
        vec![vec!["94".to_string()]],
        "alice 30 + bob 41 + frank 23"
    );
}

#[test]
fn pattern_predicate_errors() {
    let fx = labelled();
    let m = unsupported(
        &fx,
        "MATCH (p:Person) WHERE EXISTS { (p)-[:knows]->(q) WHERE EXISTS { (q)-[:knows]->(r) } } RETURN p",
    );
    assert!(m.contains("nested"), "{m}");
    let m = unsupported(
        &fx,
        "MATCH (p:Person) OPTIONAL MATCH (p)-[:knows]->(q) WHERE EXISTS { (q)-[:works_at]->(o) } RETURN p, q",
    );
    assert!(m.contains("OPTIONAL"), "{m}");
    // The inner variables are local: not returnable.
    assert!(bind_error(
        &fx,
        "MATCH (p:Person) WHERE EXISTS { (p)-[:works_at]->(o) } RETURN o"
    )
    .contains("`o`"));
    // A predicate inside EXISTS on a variable the inner pattern does not mention.
    assert!(bind_error(
        &fx,
        "MATCH (p:Person) WHERE EXISTS { (p)-[:works_at]->(o) WHERE z.name = 'x' } RETURN p"
    )
    .contains("`z`"));
    // A predicate on an outer variable the inner pattern does not mention.
    assert!(
        bind_error(&fx, "MATCH (p:Person) WHERE EXISTS { (p)-[:works_at]->(o) WHERE p.age > 1 AND w.age > 1 } RETURN p")
            .contains("`w`")
    );
    // With a hyperedge constraint: refused with a reason.
    let m = unsupported(
        &fx,
        "MATCH (a:Person), (b:Person) =[m:meeting {organizer: a, attendee: b}]= WHERE EXISTS { (a)-[:knows]->(c) } RETURN m",
    );
    assert!(m.contains("hyperedge constraint"), "{m}");
    // EXISTS is a top-level conjunct only: under OR, NOT-free parentheses or arithmetic it is refused.
    for q in [
        "MATCH (p:Person) WHERE p.age > 3 OR EXISTS { (p)-[:knows]->(q) } RETURN p",
        "MATCH (p:Person) WHERE EXISTS { (p)-[:knows]->(q) } OR p.age > 3 RETURN p",
        "MATCH (p:Person) WHERE p.age > 3 OR p.age < 1 AND EXISTS { (p)-[:knows]->(q) } RETURN p",
        "MATCH (p:Person) WHERE EXISTS { (p)-[:knows]->(q) } AND p.age > 3 OR p.age < 1 RETURN p",
        "MATCH (p:Person) WHERE (p.age > 3 AND EXISTS { (p)-[:knows]->(q) }) RETURN p",
        "MATCH (p:Person) WHERE NOT (EXISTS { (p)-[:knows]->(q) }) RETURN p",
    ] {
        let m = unsupported(&fx, q);
        assert!(m.contains("EXISTS"), "{q}: {m}");
    }
    for bad in [
        "MATCH (p) WHERE EXISTS { (p)-[:knows]->(q) RETURN p",
        "MATCH (p) WHERE EXISTS { } RETURN p",
        "MATCH (p) WHERE EXISTS (p)-[:knows]->(q) RETURN p",
    ] {
        assert!(compile(bad).is_err(), "{bad}");
    }
}

#[test]
fn exists_locals_do_not_clash_with_later_optional_variables() {
    let fx = labelled();
    // `q` is local to the EXISTS and a different variable in the OPTIONAL MATCH after it.
    let got = rows(
        &fx,
        "MATCH (p:Person) WHERE EXISTS { (p)-[:knows]->(q) } OPTIONAL MATCH (p)-[:works_at]->(q) RETURN p, q",
    );
    let want = pair_rows(
        KNOWS
            .iter()
            .map(|(a, _)| *a)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|p| (p, works_at(p).unwrap())),
    );
    assert_eq!(got, want);
}

// ---------------------------------------------------------------------------- filter-before-expand

#[test]
fn filter_before_expand_holds_for_the_new_step_kinds() {
    let fx = labelled();
    let snap = fx.db.snapshot();
    let check = |q: &str| {
        let c = compile(q).unwrap_or_else(|e| panic!("{q}: {e}"));
        let origins = c.plan_origins(&snap).unwrap_or_else(|e| panic!("{q}: {e}"));
        verify_scopes(&origins).unwrap_or_else(|m| panic!("{q}: {m}"));
        c.explain(&snap).unwrap()
    };
    // The pattern predicate is a filter scoped to `a` and runs before the hop out of `a`.
    let plan = check(
        "MATCH (a:Person)-[:knows]->(b) WHERE a.name = 'alice' AND EXISTS { (a)-[:works_at]->(o:Org) } RETURN a, b",
    );
    let at = |needle: &str| {
        plan.lines()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("{needle} in\n{plan}"))
    };
    assert!(at("semi-join EXISTS") < at("extend a -> b"), "{plan}");
    assert!(plan.contains("exists clause"), "{plan}");
    let plan = check("MATCH (a:Person)-[:knows]->(b) WHERE a.name = 'alice' AND NOT EXISTS { (a)-[:sent]->(o) } RETURN a, b");
    assert!(plan.contains("anti-join NOT EXISTS"), "{plan}");

    // Correlated on both ends: the predicate waits for the later variable, then still precedes
    // any further expansion.
    let plan = check(
        "MATCH (a:Person)-[:knows]->(b)-[:works_at]->(o) WHERE a.name = 'alice' \
         AND EXISTS { (a)-[:works_at]->(x)<-[:works_at]-(b) } RETURN a, b, o",
    );
    assert!(
        at_of(&plan, "semi-join") < at_of(&plan, "extend b -> o"),
        "{plan}"
    );

    // Undirected, wildcard, expression and group steps keep every variable's filter ahead of its hops.
    for q in [
        "MATCH (a:Person)-[:knows]-(b:Person)-[:works_at]->(o:Org&Vip) WHERE a.age > 29 RETURN a, o",
        "MATCH (a:Person)-[:!sent]->(b)-[]-(c:Org) WHERE a.name = 'alice' RETURN a, c",
        "MATCH (a:Person) ((x)-[:knows]->(y)){1,3} (b:Person)-[:works_at]->(o) WHERE a.name = 'alice' AND b.age > 30 RETURN a, o",
        "MATCH (b:Person)<-[:knows*1..2]-(a) WHERE a.name = 'alice' RETURN a, b",
    ] {
        check(q);
    }

    // The invariant itself: a filter ordered after a hop out of its variable is refused, also
    // when the filter is the pattern-predicate's.
    let bad = [
        Origin::Hop {
            from: Some("a".into()),
            to: Some("b".into()),
        },
        Origin::Filter {
            var: Some("a".into()),
        },
    ];
    assert!(verify_scopes(&bad).is_err());
    let good = [
        Origin::Filter {
            var: Some("a".into()),
        },
        Origin::Hop {
            from: Some("a".into()),
            to: Some("b".into()),
        },
        Origin::Filter {
            var: Some("b".into()),
        },
    ];
    assert!(verify_scopes(&good).is_ok());
}

fn at_of(plan: &str, needle: &str) -> usize {
    plan.lines()
        .position(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("{needle} in\n{plan}"))
}

// ---------------------------------------------------------------------------- everything else still holds

#[test]
fn classic_forms_are_untouched() {
    let fx = labelled();
    // Directed plain hops still lower to the engine's set-valued chain (no join evaluator).
    let snap = fx.db.snapshot();
    let c = compile("MATCH (a:Person)-[:knows*1..2]->(x) WHERE a.name = 'alice' RETURN x").unwrap();
    assert!(
        c.spec(&snap).unwrap().is_some(),
        "plain directed hop is still a QuerySpec"
    );
    let c = compile("MATCH (a:Person)-[:knows]-(x) WHERE a.name = 'alice' RETURN x").unwrap();
    assert!(
        c.spec(&snap).unwrap().is_none(),
        "undirected runs on the join evaluator"
    );
    // A bracket without a colon is now the wildcard, `-[e:rel]->` still binds an edge.
    assert_eq!(
        verts(
            &fx,
            "MATCH (a:Person)-[]->(x) WHERE a.name = 'alice' RETURN x"
        ),
        ["bob", "carol", "acme"]
    );
    let Output::Edges(es) = execute(
        &snap,
        "MATCH (a)-[e:sent]->(b) WHERE a.name = 'alice' RETURN e",
    )
    .unwrap() else {
        panic!()
    };
    assert_eq!(es.len(), 2);
    // `!=` still lexes as not-equals, next to the new `!`.
    assert_eq!(
        verts(&fx, "MATCH (p:Person) WHERE p.city != 'Zurich' RETURN p"),
        ["dave", "erin", "frank", "heidi"]
    );
}
