//! Keeps `docs/design/gql-conformance.md` honest.
//!
//! * The matrix is parsed from the document. A row whose status is `supported`, `partial`,
//!   `extension` or `unsupported` must name at least one test, every test any row names must
//!   exist (`<file>::<fn>`, a `#[test]` function in `crates/nodus-gql/tests/<file>.rs`), and
//!   `in progress` rows must name the lane doing the work (`in progress: <lane>`).
//! * The refusal table below is the proof of the `unsupported` rows: each construct must keep
//!   failing with a typed `GqlError` whose position points at the construct. When a lane
//!   implements one, this test fails on purpose: move the row to `supported`, add its tests,
//!   and delete the case here.
//! * A few small behaviour tests prove rows that no other test file covers.
//!
//! No GQL (ISO/IEC 39075) compatibility is claimed anywhere; the matrix states that too, and a
//! test below checks the statement is still there.

mod common;
use std::collections::BTreeSet;
use std::path::PathBuf;

use common::*;
use nodus_gql::{execute, Cell, GqlError, Output};

const STATUSES: [&str; 5] = ["supported", "partial", "unsupported", "extension", "in progress"];

#[derive(Debug)]
struct Row {
    id: String,
    iso: String,
    status: String,
    tests: Vec<(String, String)>,
}

fn doc() -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/design/gql-conformance.md");
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// Rows of every table with six columns: `| Row | ISO ID | Feature | Status | Tests | Notes |`.
fn rows() -> Vec<Row> {
    let mut out = Vec::new();
    for line in doc().lines() {
        let line = line.trim();
        if !line.starts_with('|') {
            continue;
        }
        let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
        if cells.len() != 6 || cells[0] == "Row" || cells[0].starts_with('-') || cells[0].starts_with(':') {
            continue;
        }
        let mut tests = Vec::new();
        for part in cells[4].split('`').skip(1).step_by(2) {
            let (f, n) = part.split_once("::").unwrap_or_else(|| panic!("row {}: test `{part}` is not file::fn", cells[0]));
            tests.push((f.to_string(), n.to_string()));
        }
        out.push(Row { id: cells[0].into(), iso: cells[1].into(), status: cells[3].to_lowercase(), tests });
    }
    out
}

fn test_exists(file: &str, name: &str) -> bool {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join(format!("{file}.rs"));
    let Ok(src) = std::fs::read_to_string(p) else { return false };
    let lines: Vec<&str> = src.lines().collect();
    lines.iter().enumerate().any(|(i, l)| {
        l.trim_start().starts_with(&format!("fn {name}("))
            && lines[..i].iter().rev().take(4).any(|p| p.trim() == "#[test]" || p.trim().starts_with("#[test]"))
    })
}

fn is_iso_id(tok: &str) -> bool {
    let t = tok.trim();
    let letters = t.chars().take_while(|c| c.is_ascii_uppercase()).count();
    (1..=2).contains(&letters) && t.len() > letters && t[letters..].chars().all(|c| c.is_ascii_digit()) && t.len() - letters >= 2
}

// --------------------------------------------------------------------------------- matrix

#[test]
fn matrix_parses_and_has_unique_rows() {
    let rows = rows();
    assert!(rows.len() >= 40, "the matrix looks truncated: {} rows", rows.len());
    let ids: BTreeSet<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids.len(), rows.len(), "duplicate row ids");
    for r in &rows {
        let head = r.status.split(':').next().unwrap().trim();
        assert!(STATUSES.contains(&head), "row {}: unknown status `{}`", r.id, r.status);
        let ok = r.iso.starts_with("unverified ID")
            || r.iso.starts_with("n/a") || r.iso == "core"
            || r.iso.split(',').all(is_iso_id);
        assert!(ok, "row {}: ISO ID cell `{}` is neither IDs, `unverified ID`, nor `n/a ..`", r.id, r.iso);
    }
}

#[test]
fn every_named_test_exists_and_every_claim_has_a_proof() {
    let mut problems = Vec::new();
    for r in rows() {
        let head = r.status.split(':').next().unwrap().trim();
        if head != "in progress" && r.tests.is_empty() {
            problems.push(format!("row {} ({head}) names no test", r.id));
        }
        for (f, n) in &r.tests {
            if !test_exists(f, n) {
                problems.push(format!("row {} names `{f}::{n}`, which is not a #[test] in tests/{f}.rs", r.id));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn in_progress_rows_name_their_lane() {
    for r in rows().iter().filter(|r| r.status.starts_with("in progress")) {
        let lane = r.status.strip_prefix("in progress:").map(str::trim).unwrap_or("");
        assert!(!lane.is_empty(), "row {}: write `in progress: <lane>`", r.id);
    }
}

#[test]
fn matrix_states_that_no_compatibility_is_claimed() {
    let d = doc();
    assert!(d.contains("No compatibility claim"), "the explicit non-claim must stay in the document");
    assert!(d.contains("openCypher"), "the openCypher-vs-GQL section must stay");
}

// --------------------------------------------------------------------------------- refusals

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Syntax,
    Unsupported,
}
use Kind::*;

/// (matrix row, query, the construct the error must point at (or into), error kind).
const REFUSED: &[(&str, &str, &str, Kind)] = &[
    ("N02", "MATCH (p:Person|Org) RETURN p", "|Org", Syntax),
    ("N02", "MATCH (p:Person&Org) RETURN p", "&Org", Syntax),
    ("N02", "MATCH (p:!Person) RETURN p", "!Person", Syntax),
    ("N03", "MATCH (p:Person {name: 'alice'}) RETURN p", "{name", Syntax),
    ("E03", "MATCH (a)-[:knows]-(b) RETURN b", "", Unsupported),
    ("Q02", "MATCH (a)-[:knows]->{1,3}(b) RETURN b", "{1,3}", Syntax),
    ("Q04", "MATCH TRAIL (a)-[:knows*]->(b) RETURN b", "TRAIL", Syntax),
    ("Q04", "MATCH ALL (a)-[:knows]->(b) RETURN b", "ALL", Syntax),
    ("Q05", "MATCH q = (a)-[:knows]->(b) RETURN q", "q =", Syntax),
    ("Q06", "MATCH ANY SHORTEST (a)-[:knows*]->(b) RETURN b", "ANY", Syntax),
    ("W03", "MATCH (p:Person) WHERE p.age > 3 OR p.age < 1 RETURN p", "OR p.age", Syntax),
    ("W03", "MATCH (p:Person) WHERE NOT p.age > 3 RETURN p", "NOT p.age", Syntax),
    ("W04", "MATCH (p:Person) WHERE p.age + 1 > 3 RETURN p", "+ 1", Syntax),
    ("W04", "MATCH (a)-[:knows]->(b) WHERE a.age > b.age RETURN b", "b.age", Syntax),
    ("W05", "MATCH (p:Person) WHERE p.age IN [1,2] RETURN p", "IN [", Syntax),
    ("W05", "MATCH (p:Person) WHERE p.name STARTS WITH 'a' RETURN p", "STARTS", Syntax),
    ("W05", "MATCH (p:Person) WHERE p.age BETWEEN 1 AND 3 RETURN p", "BETWEEN", Syntax),
    ("W06", "MATCH (p:Person) WHERE p.age > $x RETURN p", "$x", Syntax),
    ("W07", "MATCH (p) WHERE EXISTS { (p)-[:knows]->() } RETURN p", "EXISTS {", Syntax),
    ("R02", "MATCH (p:Person) RETURN p AS q", "AS q", Syntax),
    ("R02", "MATCH (p) RETURN *", "*", Syntax),
    ("R04", "MATCH (p:Person) RETURN COUNT(*)", "*)", Syntax),
    ("R04", "MATCH (p:Person) RETURN COUNT(DISTINCT p)", "DISTINCT p)", Syntax),
    ("R04", "MATCH (p) RETURN p GROUP BY p.city", "GROUP BY", Syntax),
    ("S02", "MATCH (p) RETURN p UNION ALL MATCH (q) RETURN q", "ALL MATCH", Syntax),
    ("S02", "MATCH (p) RETURN p EXCEPT MATCH (q) RETURN q", "EXCEPT", Syntax),
    ("S02", "MATCH (p) RETURN p INTERSECT MATCH (q) RETURN q", "INTERSECT", Syntax),
    ("C03", "MATCH (p:Person) LET y = p.age RETURN y", "LET", Syntax),
    ("C03", "MATCH (p:Person) FILTER p.age > 3 RETURN p", "FILTER", Syntax),
    ("C03", "MATCH (p:Person) NEXT MATCH (q) RETURN q", "NEXT", Syntax),
    ("M01", "INSERT (:Person {name: 'x'})", "INSERT", Syntax),
    ("M01", "CREATE (p:Person)", "CREATE", Syntax),
    ("M01", "MATCH (p:Person) SET p.age = 1", "SET p.age", Syntax),
    ("M01", "MATCH (p:Person) DELETE p", "DELETE", Syntax),
    ("M02", "USE g MATCH (p) RETURN p", "USE", Syntax),
    ("T02", "MATCH (p) RETURN p;", ";", Syntax),
    ("T02", "MATCH (p) RETURN p -- c", "-- c", Syntax),
    ("E02", "MATCH (a)->(b) RETURN b", "->", Syntax),
    // The rows below are `in progress`: they are refused today and fail here once merged.
    ("R06", "MATCH (p:Person) RETURN p ORDER BY p.age", "ORDER BY", Syntax),
    ("R07", "MATCH (p:Person) RETURN p SKIP 2", "SKIP", Syntax),
    ("R07", "MATCH (p:Person) RETURN p OFFSET 2", "OFFSET", Syntax),
    ("R08", "MATCH (p:Person) RETURN DISTINCT p", "DISTINCT p", Syntax),
];

#[test]
fn refused_constructs_are_typed_errors_pointing_at_the_construct() {
    let fx = build();
    let snap = fx.db.snapshot();
    let rows = rows();
    let mut bad = Vec::new();
    for (row, text, at, kind) in REFUSED {
        let Some(r) = rows.iter().find(|r| r.id == *row) else {
            bad.push(format!("{row}: no such row in the matrix"));
            continue;
        };
        if !(r.status.starts_with("unsupported") || r.status.starts_with("in progress") || r.status.starts_with("partial")) {
            bad.push(format!("{row}: matrix says `{}` but `{text}` is still in the refusal table; update the row and drop the case", r.status));
        }
        match (execute(&snap, text), kind) {
            (Err(GqlError::Syntax { pos, message }), Syntax) => {
                let lo = text.find(at).unwrap_or_else(|| panic!("{text}: `{at}` not in text"));
                if !(lo..=lo + at.len()).contains(&pos) || message.is_empty() {
                    bad.push(format!("{row}: `{text}`: error at byte {pos} ({message}), expected inside `{at}` ({lo}..{})", lo + at.len()));
                }
            }
            (Err(GqlError::Unsupported(m)), Unsupported) => {
                if m.is_empty() {
                    bad.push(format!("{row}: `{text}`: empty Unsupported message"));
                }
            }
            (other, _) => bad.push(format!(
                "{row}: `{text}`: expected a {kind:?} error, got {:?} (implemented now? update the matrix and delete this case)",
                other.map(|_| "Ok").map_err(|e| e.to_string())
            )),
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

// --------------------------------------------------------------------------------- behaviour

#[test]
fn keywords_are_case_insensitive_names_are_not() {
    let fx = build();
    let up = verts(&fx, "MATCH (p:Person) WHERE p.city = 'Zurich' RETURN p");
    let lo = verts(&fx, "match (p:Person) where p.city = 'Zurich' return p");
    let mixed = verts(&fx, "Match (p:Person) Where p.city = 'Zurich' Return p");
    assert_eq!(up, ["alice", "bob", "grace"]);
    assert_eq!(up, lo);
    assert_eq!(up, mixed);
    // Labels are names: `person` is not `Person` (the engine reports an unknown label).
    let snap = fx.db.snapshot();
    assert!(matches!(execute(&snap, "MATCH (p:person) RETURN p"), Err(GqlError::Engine(_))));
}

#[test]
fn both_not_equal_spellings_agree() {
    let fx = build();
    let a = verts(&fx, "MATCH (p:Person) WHERE p.city <> 'Zurich' RETURN p");
    let b = verts(&fx, "MATCH (p:Person) WHERE p.city != 'Zurich' RETURN p");
    assert_eq!(a, b);
    assert_eq!(a, ["dave", "erin", "frank", "heidi"]);
}

#[test]
fn results_are_sets_not_bags() {
    let fx = build();
    let snap = fx.db.snapshot();
    // carol is reached by two edges (alice -> carol, bob -> carol); GQL's bag semantics would
    // return her twice, this language returns her once.
    let q = "MATCH (a:Person)-[:knows]->(b) WHERE b.name = 'carol' RETURN b";
    assert_eq!(verts(&fx, q), ["carol"]);
    assert_eq!(execute(&snap, "MATCH (a:Person)-[:knows]->(b) WHERE b.name = 'carol' RETURN COUNT(b)").unwrap(), Output::Count(1));
}

#[test]
fn edges_may_repeat_within_a_pattern_unlike_different_edges_match_mode() {
    let fx = build();
    let snap = fx.db.snapshot();
    // alice knows bob and carol. Under GQL's default DIFFERENT EDGES match mode the two
    // `knows` hops must use different edges, so (bob, bob) could not occur. Here it does.
    let q = "MATCH (a:Person)-[:knows]->(b), (a)-[:knows]->(c) WHERE a.name = 'alice' RETURN b, c";
    let Output::Table { rows, .. } = execute(&snap, q).unwrap() else { panic!("expected a table") };
    let names: BTreeSet<(&str, &str)> = rows
        .iter()
        .map(|r| match (&r[0], &r[1]) {
            (Cell::Vertex(b), Cell::Vertex(c)) => (fx.names_of(&[*b])[0], fx.names_of(&[*c])[0]),
            other => panic!("{other:?}"),
        })
        .collect();
    assert!(names.contains(&("bob", "bob")) && names.contains(&("carol", "carol")));
    assert_eq!(names.len(), 4);
}
