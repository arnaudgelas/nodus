//! Determinism: the same query text gives the same result (or the same error) every time, on
//! the same snapshot and on an independently built identical database. Covers generated
//! queries, the golden documents' queries (via the corpus below) and the analytics kernels.
//!
//! Seeds and the long run are documented in `fuzz_common` and `docs/design/gql-conformance.md`.

mod common;
mod fuzz_common;

use fuzz_common::*;
use nodus_gql::{compile, execute};

const FIXED: &[&str] = &[
    "MATCH (a:Person)-[:knows*1..2]->(x), (x:Person) WHERE a.name = 'alice' AND x.city = 'Zurich' RETURN x",
    "MATCH (a:Person) WHERE a.age < 30 RETURN a UNION MATCH (p:Person) WHERE p.age > 50 RETURN p",
    "MATCH (a:Person)-[:knows]->(b:Person) RETURN a, b",
    "MATCH (a:Person) OPTIONAL MATCH (a)-[:knows]->(b) RETURN a, b",
    "MATCH (p:Person) RETURN p.city, COUNT(p)",
    "MATCH (p:Person) RETURN SUM(p.age), AVG(p.age), MIN(p.age), MAX(p.age)",
    "MATCH (a:Person)-[e:sent]->(b) RETURN e",
    "MATCH (b) =[h:meeting {organizer: a, attendee: b}]= RETURN h",
    "MATCH (a:Person)=[:meeting {organizer: a, attendee: b}]=(b) RETURN b",
    "MATCH (p:Person) WHERE p.age > 30 WITH p.name MATCH (p)-[:knows]->(x) RETURN x",
    "CALL triangle_count(knows)",
    "CALL degree_stats(knows)",
    "CALL connected_components(knows)",
    "CALL pagerank(knows)",
    "MATCH (a:Person) WHERE a.name = 'alice' CALL bfs(knows, a)",
    "MATCH (a:Person)-[:knows]-(b) RETURN b",       // refused: the error is deterministic too
    "MATCH (a:Person)-[:nope]->(b) RETURN b",        // engine error
    "MATCH (a:Person) WHERE z.age = 1 RETURN a",     // bind error
];

fn same_everywhere(f1: &common::Fx, f2: &common::Fx, text: &str) {
    let (s1, s2) = (f1.db.snapshot(), f2.db.snapshot());
    let show = |r: nodus_gql::Result<nodus_gql::Output>| match r {
        Ok(o) => format!("Ok({o:?})"),
        Err(e) => format!("Err({e:?})"),
    };
    let first = show(execute(&s1, text));
    assert_eq!(first, show(execute(&s1, text)), "same snapshot, second run: {text}");
    assert_eq!(first, show(execute(&s2, text)), "identically built database: {text}");
    // Compiling is pure too: one compiled query run twice.
    if let Ok(c) = compile(text) {
        assert_eq!(first, show(c.run(&s1)), "compiled once, run again: {text}");
    }
}

fn campaign(cases: usize) {
    let (f1, f2) = (common::build(), common::build());
    for q in FIXED {
        same_everywhere(&f1, &f2, q);
    }
    let master = master_seed();
    for case in 0..cases {
        let g = generate(&mut Rng::for_case(master, case));
        same_everywhere(&f1, &f2, &g.text());
    }
}

#[test]
fn same_query_twice_gives_the_same_output() {
    campaign(default_cases());
}

#[test]
#[ignore = "long run; see the fuzz_common docs for the command"]
fn determinism_long_run() {
    campaign(std::env::var("NODUS_FUZZ_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(50_000));
}
