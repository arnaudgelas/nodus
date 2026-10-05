//! The pattern lane (undirected edges, label expressions, quantified groups, `EXISTS`) next
//! to the other lanes: result shaping, staged `WITH` / `UNION`, `CALL` kernels, writes and
//! path variables. Each composition that works is checked against hand-derived literals over
//! the `common` fixture; each one that does not is a typed `GqlError::Unsupported` (or a
//! `Bind` error for scoping) whose message names the construct.

mod common;

use common::*;
use nodus::Value;
use nodus_gql::{compile, execute, execute_write, Cell, GqlError, Output};

fn show(fx: &Fx, c: &Cell) -> String {
    match c {
        Cell::Vertex(v) => fx.names_of(&[*v])[0].to_string(),
        Cell::Null => "null".into(),
        Cell::Value(Value::String(s)) => s.clone(),
        Cell::Value(Value::I64(n)) => n.to_string(),
        other => format!("{other:?}"),
    }
}

/// Rows of a query, in the order the engine returned them.
fn rows(fx: &Fx, text: &str) -> Vec<Vec<String>> {
    let snap = fx.db.snapshot();
    match execute(&snap, text).unwrap_or_else(|e| panic!("{text}: {e}")) {
        Output::Table { rows, .. } => rows.iter().map(|r| r.iter().map(|c| show(fx, c)).collect()).collect(),
        Output::Vertices(vs) => vs.iter().map(|v| vec![fx.names_of(&[*v])[0].to_string()]).collect(),
        other => panic!("{text}: unexpected output {other:?}"),
    }
}

fn col(fx: &Fx, text: &str) -> Vec<String> {
    rows(fx, text).into_iter().map(|mut r| r.remove(0)).collect()
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

fn refused(fx: &Fx, text: &str) -> String {
    let snap = fx.db.snapshot();
    match execute(&snap, text) {
        Err(GqlError::Unsupported(m)) => m,
        other => panic!("{text}: expected Unsupported, got {other:?}"),
    }
}

// ------------------------------------------------------------------ result shaping

#[test]
fn undirected_hop_with_order_by_skip_limit_and_aliases() {
    let fx = build();
    // carol's undirected `knows` neighbours: alice, bob (in), dave (out).
    assert_eq!(
        col(&fx, "MATCH (a:Person)-[:knows]-(b:Person) WHERE a.name = 'carol' RETURN b.name ORDER BY b.name DESC"),
        strs(&["dave", "bob", "alice"])
    );
    assert_eq!(
        col(
            &fx,
            "MATCH (a:Person)-[:knows]-(b:Person) WHERE a.name = 'carol' RETURN b.name AS n ORDER BY n SKIP 1 LIMIT 1"
        ),
        strs(&["bob"])
    );
}

#[test]
fn undirected_expression_where_keeps_the_matching_rows() {
    let fx = build();
    assert_eq!(
        col(
            &fx,
            "MATCH (a:Person)-[:knows]-(b:Person) WHERE a.name = 'carol' AND b.age + 1 > 36 RETURN b.name ORDER BY b.name"
        ),
        strs(&["bob"]),
        "alice 31, bob 42, dave 36: only bob + 1 > 36"
    );
}

#[test]
fn undirected_grouping_and_ordering_by_the_aggregate() {
    let fx = build();
    // Undirected `knows` degrees: carol 3, heidi 1, everybody else 2.
    assert_eq!(
        rows(
            &fx,
            "MATCH (a:Person)-[:knows]-(b) RETURN a.name AS n, COUNT(b) AS c ORDER BY c DESC, n"
        ),
        vec![
            strs(&["carol", "3"]),
            strs(&["alice", "2"]),
            strs(&["bob", "2"]),
            strs(&["dave", "2"]),
            strs(&["erin", "2"]),
            strs(&["frank", "2"]),
            strs(&["grace", "2"]),
            strs(&["heidi", "1"]),
        ]
    );
}

#[test]
fn label_expression_with_shaping() {
    let fx = build();
    // acme, algebra, globex, graphs, initech, storage -> descending, skip two, take three.
    assert_eq!(
        col(&fx, "MATCH (n:Org|Topic) RETURN n.name ORDER BY n.name DESC SKIP 2 LIMIT 3"),
        strs(&["graphs", "globex", "algebra"])
    );
}

#[test]
fn quantified_group_with_shaping() {
    let fx = build();
    // From alice: one hop {bob, carol}; two hops {carol, dave}.
    assert_eq!(
        col(
            &fx,
            "MATCH (a:Person)((x)-[:knows]->(y)){1,2}(b) WHERE a.name = 'alice' RETURN b.name ORDER BY b.name DESC"
        ),
        strs(&["dave", "carol", "bob"])
    );
}

#[test]
fn exists_with_an_expression_conjunct_and_order_by() {
    let fx = build();
    // Both a residual expression conjunct and a semi-join: neither is dropped.
    assert_eq!(
        col(
            &fx,
            "MATCH (p:Person) WHERE p.age + 0 > 30 AND EXISTS { (p)-[:works_at]->(o:Org) WHERE o.name = 'acme' } \
             RETURN p.name ORDER BY p.name"
        ),
        strs(&["bob"]),
        "acme employees: alice 30, bob 41, frank 23"
    );
    // The EXISTS first, the expression after it.
    assert_eq!(
        col(
            &fx,
            "MATCH (p:Person) WHERE EXISTS { (p)-[:works_at]->(o:Org) } AND p.age + 0 > 36 RETURN p.name ORDER BY p.name"
        ),
        strs(&["bob", "erin", "grace", "heidi"])
    );
    // Engine predicate, expression, EXISTS and NOT EXISTS together.
    assert_eq!(
        col(
            &fx,
            "MATCH (p:Person) WHERE p.age > 30 AND p.age * 2 < 100 AND EXISTS { (p)-[:works_at]->(o:Org) } \
             AND NOT EXISTS { (p)-[:knows]->(q:Person) WHERE q.age < 40 } RETURN p.name ORDER BY p.name"
        ),
        // age in (30, 50): bob 41, dave 35, grace 44, heidi 38; knows someone younger than 40:
        // bob -> carol (29) yes, dave -> erin (52) no, grace -> heidi (38) yes, heidi knows nobody.
        strs(&["dave", "heidi"])
    );
}

#[test]
fn not_exists_with_shaping_and_distinct() {
    let fx = build();
    // Only heidi knows nobody.
    assert_eq!(
        col(&fx, "MATCH (p:Person) WHERE NOT EXISTS { (p)-[:knows]->(q) } RETURN p.name ORDER BY p.name"),
        strs(&["heidi"])
    );
    assert_eq!(
        col(
            &fx,
            "MATCH (p:Person) WHERE EXISTS { (p)-[:works_at]->(o) } RETURN DISTINCT p.city AS c ORDER BY c"
        ),
        strs(&["Bern", "Geneva", "Zurich", "null"])
    );
}

// ------------------------------------------------------------------ UNION and WITH

#[test]
fn quantified_group_in_a_union_branch() {
    let fx = build();
    let got = sorted(col(
        &fx,
        "MATCH (a:Person)((x)-[:knows]->(y)){2}(b) WHERE a.name = 'alice' RETURN b \
         UNION MATCH (c:Org) RETURN c",
    ));
    assert_eq!(got, strs(&["acme", "carol", "dave", "globex", "initech"]));
    // UNION ALL concatenates the branches (each a set): alice's 1-hop {bob, carol} and the
    // {1,2}-hop set {bob, carol, dave} share bob and carol.
    let got = sorted(col(
        &fx,
        "MATCH (a:Person)-[:knows]->(b) WHERE a.name = 'alice' RETURN b \
         UNION ALL MATCH (a:Person)((x)-[:knows]->(y)){1,2}(b) WHERE a.name = 'alice' RETURN b",
    ));
    assert_eq!(got, strs(&["bob", "bob", "carol", "carol", "dave"]));
}

#[test]
fn undirected_and_exists_in_union_branches() {
    let fx = build();
    let got = sorted(col(
        &fx,
        "MATCH (p:Person) WHERE EXISTS { (p)-[:works_at]->(o:Org) WHERE o.name = 'initech' } RETURN p \
         UNION MATCH (a:Person)-[:knows]-(b:Person) WHERE a.name = 'heidi' RETURN b \
         UNION MATCH (t:Topic) RETURN t",
    ));
    assert_eq!(got, strs(&["algebra", "erin", "grace", "graphs", "heidi", "storage"]));
}

#[test]
fn label_expression_in_a_union_branch() {
    let fx = build();
    let got = sorted(col(&fx, "MATCH (a:Org|Topic) RETURN a UNION MATCH (b:Person) WHERE b.age > 50 RETURN b"));
    assert_eq!(got, strs(&["acme", "algebra", "erin", "globex", "graphs", "initech", "storage"]));
}

#[test]
fn undirected_hop_through_a_with_pipeline() {
    let fx = build();
    // The staged pipeline binds the undirected clause through the same evaluator.
    assert_eq!(
        sorted(col(&fx, "MATCH (a:Person)-[:knows]-(b) WITH a, COUNT(b) AS n WHERE n > 2 RETURN a")),
        strs(&["carol"])
    );
    assert_eq!(
        sorted(col(&fx, "MATCH (p:Person) WITH p WHERE p.age > 50 MATCH (p)-[:knows]-(q) RETURN q")),
        strs(&["dave", "frank"]),
        "erin (52) knows dave and is known by frank"
    );
}

#[test]
fn label_expression_through_a_with_pipeline() {
    let fx = build();
    assert_eq!(
        sorted(col(&fx, "MATCH (a:Org|Topic) WITH a, COUNT(a) AS n RETURN a")),
        strs(&["acme", "algebra", "globex", "graphs", "initech", "storage"])
    );
}

#[test]
fn undirected_with_optional_match() {
    let fx = build();
    assert_eq!(
        rows(
            &fx,
            "MATCH (a:Person)-[:knows]-(b:Person) WHERE a.name = 'heidi' OPTIONAL MATCH (b)-[:works_at]->(o:Org) \
             RETURN b.name, o.name"
        ),
        vec![strs(&["grace", "globex"])]
    );
    assert_eq!(
        sorted(col(
            &fx,
            "MATCH (p:Person) WHERE NOT EXISTS { (p)-[:knows]->(q) } OPTIONAL MATCH (p)-[:works_at]->(o) RETURN o.name"
        )),
        strs(&["initech"])
    );
}

// ------------------------------------------------------------------ kernels

#[test]
fn exists_filtered_seed_of_a_kernel() {
    let fx = build();
    let seeded = |pred: &str| sorted(col(&fx, &format!("MATCH (a:Person) WHERE {pred} CALL bfs(knows, a)")));
    // erin (52) and heidi (38) work at initech: the age conjunct leaves erin as the one seed.
    let by_exists = seeded("a.age > 50 AND EXISTS { (a)-[:works_at]->(o:Org) WHERE o.name = 'initech' }");
    assert!(!by_exists.is_empty());
    assert_eq!(by_exists, seeded("a.name = 'erin'"));
    // Two seeds are still an error, whichever way they were selected.
    let snap = fx.db.snapshot();
    let q = "MATCH (a:Person) WHERE EXISTS { (a)-[:works_at]->(o:Org) WHERE o.name = 'initech' } CALL bfs(knows, a)";
    assert!(execute(&snap, q).is_err());
}

#[test]
fn undirected_seed_of_a_kernel() {
    let fx = build();
    let a = sorted(col(&fx, "MATCH (a:Person)-[:knows]-(b:Person) WHERE b.name = 'heidi' CALL bfs(knows, a)"));
    let b = sorted(col(&fx, "MATCH (a:Person) WHERE a.name = 'grace' CALL bfs(knows, a)"));
    assert_eq!(a, b, "heidi's only undirected neighbour is grace");
}

// ------------------------------------------------------------------ explicit refusals

#[test]
fn path_variables_do_not_compose_with_the_pattern_lane() {
    let fx = build();
    for q in [
        "MATCH p = (a:Person)-[:knows*]-(b) RETURN p",
        "MATCH p = (a:Person|Org)-[:knows]->(b) RETURN p",
        "MATCH p = (a:Person)((x)-[:knows]->(y)){1,2}(b) RETURN p",
        "MATCH p = ANY SHORTEST (a:Person)-[]->(b) RETURN p",
        "MATCH p = (a:Person)-[:knows]->(b) WHERE EXISTS { (b)-[:works_at]->(o) } RETURN p",
    ] {
        let m = refused(&fx, q);
        assert!(m.contains("path"), "{q}: {m}");
    }
}

#[test]
fn write_match_prefixes_refuse_the_pattern_lane() {
    let fx = build();
    for q in [
        "MATCH (a:Person)-[:knows]-(b:Person) WHERE a.name = 'alice' SET b.flag = true",
        "MATCH (a:Person)-[]->(b:Person) WHERE a.name = 'alice' SET b.flag = true",
        "MATCH (a:Person|Org) SET a.flag = true",
        "MATCH (p:Person) WHERE EXISTS { (p)-[:knows]->(q) } SET p.flag = true",
        "MATCH (a:Person)((x)-[:knows]->(y)){1,2}(b) SET b.flag = true",
        "MATCH (a:Person)-[:knows]-(b:Person) DETACH DELETE b",
    ] {
        match execute_write(&fx.db, q) {
            Err(GqlError::Unsupported(m)) => assert!(m.contains("write"), "{q}: {m}"),
            other => panic!("{q}: expected Unsupported, got {other:?}"),
        }
    }
    // Nothing was written: the property was never created.
    assert!(execute(&fx.db.snapshot(), "MATCH (p:Person) WHERE p.flag = true RETURN p.name").is_err());
}

#[test]
fn exists_does_not_compose_with_staged_with_pipelines() {
    let fx = build();
    for q in [
        // classic `WITH v.col MATCH (v)` bridge
        "MATCH (p:Person) WHERE EXISTS { (p)-[:knows]->(q) } WITH p.name MATCH (p)-[:works_at]->(o) RETURN o",
        // staged pipeline
        "MATCH (p:Person) WITH p, COUNT(p) AS n WHERE n > 0 MATCH (p) WHERE EXISTS { (p)-[:knows]->(q) } RETURN p",
        "MATCH (p:Person) WHERE EXISTS { (p)-[:knows]->(q) } WITH p, COUNT(p) AS n RETURN p, n",
    ] {
        let m = refused(&fx, q);
        assert!(m.contains("EXISTS") || m.contains("WITH"), "{q}: {m}");
    }
}

#[test]
fn exists_is_a_top_level_conjunct_only() {
    let fx = build();
    for q in [
        "MATCH (p:Person) WHERE p.age > 3 OR EXISTS { (p)-[:knows]->(q) } RETURN p.name ORDER BY p.name",
        "MATCH (p:Person) WHERE EXISTS { (p)-[:knows]->(q) } OR p.age > 3 RETURN p.name ORDER BY p.name",
        "MATCH (p:Person) WHERE p.age + 1 > (3) AND (EXISTS { (p)-[:knows]->(q) }) RETURN p.name",
        "MATCH (p:Person) WHERE NOT EXISTS { (p)-[:knows]->(q) } XOR p.age > 3 RETURN p.name",
    ] {
        let m = refused(&fx, q);
        assert!(m.contains("EXISTS"), "{q}: {m}");
    }
}

#[test]
fn expression_conditions_inside_groups_and_pattern_predicates_are_refused() {
    let fx = build();
    for q in [
        "MATCH (p:Person) WHERE EXISTS { (p)-[:knows]->(q) WHERE q.age + 1 > 3 } RETURN p",
        "MATCH (a:Person)((x)-[:knows]->(y) WHERE y.age + 1 > 3){1,2}(b) RETURN b",
    ] {
        let m = refused(&fx, q);
        assert!(m.contains("var.col"), "{q}: {m}");
    }
    let m = refused(&fx, "MATCH (a:Person)((x)-[:knows]->(y) WHERE EXISTS { (y)-[:knows]->(z) }){1,2}(b) RETURN b");
    assert!(m.contains("EXISTS"), "{m}");
}

#[test]
fn group_variables_are_local_to_the_group() {
    let fx = build();
    let snap = fx.db.snapshot();
    for q in [
        "MATCH (a:Person)((x)-[:knows]->(y)){1,2}(b) RETURN x.name ORDER BY x.name",
        "MATCH (a:Person)((x)-[:knows]->(y)){1,2}(b) RETURN b.name ORDER BY y.name",
    ] {
        match execute(&snap, q) {
            Err(GqlError::Bind(m)) => assert!(m.contains("unbound"), "{q}: {m}"),
            other => panic!("{q}: expected a Bind error, got {other:?}"),
        }
    }
}

#[test]
fn pathological_nesting_is_refused_without_recursing() {
    // Run on a small stack: an unbounded recursion would overflow it.
    let handle = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            let n = 20_000;
            let cases = [
                format!("MATCH (a:{}A{}) RETURN a", "(".repeat(n), ")".repeat(n)),
                format!("MATCH (a:{}A) RETURN a", "!".repeat(n)),
                format!("MATCH (a){}(x)-[:r]->(y){}(b) RETURN b", "(".repeat(n), ")".repeat(n)),
                format!("MATCH (a)((x)-[:r]->(y){}(b) RETURN b", "((".repeat(n)),
                format!("MATCH (a) WHERE {}EXISTS {{ (a)-[:r]->(b) }}{} RETURN a", "EXISTS { (a) WHERE ".repeat(n), " }".repeat(n)),
                format!("MATCH (a) WHERE {} RETURN a", "EXISTS { (a)-[:r]->(b) } AND ".repeat(n) + "a.x = 1"),
            ];
            for q in &cases {
                assert!(compile(q).is_err(), "pathological input accepted: {}...", &q[..40.min(q.len())]);
            }
        })
        .unwrap();
    handle.join().expect("no stack overflow");
}

#[test]
fn hyperedge_constraints_still_refuse_the_pattern_lane() {
    let fx = build();
    let m = refused(
        &fx,
        "MATCH (a:Person|Org), (b:Person) =[m:meeting {organizer: a, attendee: b}]= RETURN m",
    );
    assert!(m.contains("hyperedge constraint"), "{m}");
}
