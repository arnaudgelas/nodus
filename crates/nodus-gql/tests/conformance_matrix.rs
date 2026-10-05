//! Keeps `docs/design/gql-conformance.md` honest.
//!
//! * The matrix is parsed from the document. A row whose status is `supported`, `partial`,
//!   `extension` or `unsupported` must name at least one test, every test any row names must
//!   exist (`<file>::<fn>`, a `#[test]` function in `crates/nodus-gql/tests/<file>.rs`), and
//!   `in progress` rows must name the lane doing the work (`in progress: <lane>`).
//! * The refusal tables below are the proof of the `unsupported` and `partial` rows: each
//!   construct must keep failing with a typed `GqlError` (a syntax error whose position points at
//!   the construct, or an `Unsupported` / `Bind` error whose message names it). When a lane
//!   implements one, this test fails on purpose: move the row to `supported`, add its tests,
//!   and delete the case here.
//! * The "Known gaps" table of the document is executed too: every example must still be refused.
//! * A few small behaviour tests prove rows that no other test file covers.
//!
//! No GQL (ISO/IEC 39075) compatibility is claimed anywhere; the matrix states that too, and a
//! test below checks the statement is still there.

mod common;
use std::collections::BTreeSet;
use std::path::PathBuf;

use common::*;
use nodus_gql::{execute, execute_write, Cell, GqlError, Output};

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
            && !lines[..i].iter().rev().take(4).any(|p| p.trim().starts_with("#[ignore"))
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

const REFUSAL_TEST: &str = "refused_constructs_are_typed_errors_pointing_at_the_construct";

fn head(r: &Row) -> &str {
    r.status.split(':').next().unwrap().trim()
}

#[test]
fn every_named_test_exists_and_every_claim_has_a_proof() {
    let mut problems = Vec::new();
    for r in rows() {
        let head = head(&r);
        if head != "in progress" && r.tests.is_empty() {
            problems.push(format!("row {} ({head}) names no test", r.id));
        }
        for (f, n) in &r.tests {
            if !test_exists(f, n) {
                problems.push(format!("row {} names `{f}::{n}`, which is not a (non-ignored) #[test] in tests/{f}.rs", r.id));
            }
        }
        let positive = r.tests.iter().any(|(f, n)| !(f == "conformance_matrix" && n == REFUSAL_TEST));
        // A row that claims the construct works needs a test that runs it, not only a refusal case.
        if matches!(head, "supported" | "partial" | "extension") && !positive {
            problems.push(format!("row {} ({head}) is proven only by the refusal table; name a test that runs the construct", r.id));
        }
        let refused_here = REFUSED.iter().any(|c| c.0 == r.id) || WRITE_REFUSED.iter().any(|c| c.0 == r.id);
        // Every unsupported / partial row keeps a refusal case that fails if the construct appears.
        if matches!(head, "unsupported" | "partial") && !refused_here && !(head == "unsupported" && positive) {
            problems.push(format!("row {} ({head}) has no refusal case in REFUSED / WRITE_REFUSED", r.id));
        }
        if r.tests.iter().any(|(f, n)| f == "conformance_matrix" && n == REFUSAL_TEST) && !refused_here {
            problems.push(format!("row {} cites the refusal test but has no case in it", r.id));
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
    /// `GqlError::Syntax`; `at` is the construct, the error position must be inside it.
    Syntax,
    /// `GqlError::Unsupported`; `at` is a phrase the message must contain (case-insensitive).
    Unsupported,
    /// `GqlError::Bind`; `at` is a phrase the message must contain (case-insensitive).
    Bind,
}
use Kind::*;

type Case = (&'static str, &'static str, &'static str, Kind);

/// (matrix row, query, the construct / message phrase, error kind). Read queries, run through
/// `execute`. The row must be `unsupported` or `partial`: a `partial` row lists here what its
/// still-missing part is.
const REFUSED: &[Case] = &[
    // Patterns
    ("N03", "MATCH (p:Person {name: 'alice'}) RETURN p", "{name", Syntax),
    ("N04", "MATCH (p:%) RETURN p", "%", Syntax),
    ("N04", "MATCH (p:Person:Org) RETURN p", ":Org", Syntax),
    ("N04", "MATCH (p:Person/Org) RETURN p", "/Org", Syntax),
    ("E02", "MATCH (a)->(b) RETURN b", "->", Syntax),
    ("E04", "MATCH (a:Person)-[e:knows*1..2]->(b) RETURN b", "single relation", Unsupported),
    ("E04", "MATCH (a:Person)-[e]->(b) RETURN e", "single named relation", Unsupported),
    ("Q02", "MATCH (a)-[:knows]->{1,3}(b) RETURN b", "{1,3}", Syntax),
    ("Q02", "MATCH (a)-[:knows]->+(b) RETURN b", "+(b)", Syntax),
    ("Q02", "MATCH (a)-[:knows]->?(b) RETURN b", "?(b)", Syntax),
    ("Q04", "MATCH TRAIL (a)-[:knows*]->(b) RETURN b", "TRAIL", Syntax),
    ("Q04", "MATCH ALL (a)-[:knows]->(b) RETURN b", "ALL", Syntax),
    ("Q04", "MATCH p = (a)-[:knows*]->(b) RETURN p LIMIT 2", "unbounded WALK", Unsupported),
    ("Q05", "MATCH p = (a)-[:knows]->(b), (b)-[:knows]->(c) RETURN p", "cannot be joined", Unsupported),
    ("Q05", "MATCH p = (a)-[:knows*1..2]->(b) OPTIONAL MATCH (b)-[:works_at]->(c) RETURN p", "OPTIONAL MATCH", Unsupported),
    ("Q05", "MATCH p = (a)-[:knows*1..2]->(b) RETURN p UNION MATCH p = (a)-[:knows*1..2]->(b) RETURN p", "UNION", Unsupported),
    ("Q05", "MATCH p = (a)-[:knows*1..2]->(b) WITH p RETURN p", "not in scope", Bind),
    ("Q05", "MATCH p = (a)-[:knows*1..3]-(b) RETURN p", "cannot be combined with a path variable", Unsupported),
    ("Q06", "MATCH ANY SHORTEST (a)-[:knows*]->(b) RETURN b", "ANY", Syntax),
    ("Q07", "MATCH (a) (((x)-[:knows]->(y)){1,2}){1,2} (b) RETURN b", "(((", Syntax),
    ("Q07", "MATCH p = (a) ((x)-[:knows]->(y)){1,2} (b) RETURN p", "cannot be combined with a path variable", Unsupported),
    ("Q07", "MATCH (a) ((x)-[:knows]->(y)){1,2} (b) RETURN x", "unbound variable `x`", Bind),
    ("Q08", "MATCH p = (a)-[:knows]->(b) WHERE length(p) > 1 RETURN p", "path patterns", Unsupported),
    // Filtering and values
    ("W05", "MATCH (p:Person) WHERE p.age IN [1,2] RETURN p", "IN [", Syntax),
    ("W05", "MATCH (p:Person) WHERE p.name STARTS WITH 'a' RETURN p", "STARTS", Syntax),
    ("W05", "MATCH (p:Person) WHERE p.name CONTAINS 'a' RETURN p", "CONTAINS", Syntax),
    ("W05", "MATCH (p:Person) WHERE p.age BETWEEN 1 AND 3 RETURN p", "BETWEEN", Syntax),
    ("W05", "MATCH (p:Person) WHERE p.name LIKE 'a%' RETURN p", "LIKE", Syntax),
    ("W06", "MATCH (p:Person) WHERE p.age > $x RETURN p", "$x", Syntax),
    ("W07", "MATCH (p) WHERE EXISTS { (p)-[:knows]->() } OR p.age > 3 RETURN p", "OR", Unsupported),
    ("W07", "MATCH (p) WHERE NOT (EXISTS { (p)-[:knows]->() }) RETURN p", "top-level AND conjunct", Unsupported),
    ("W07", "MATCH (p:Person) WHERE EXISTS { (p)-[:knows]->() } WITH p RETURN p", "WITH pipeline", Unsupported),
    ("W07", "MATCH (p:Person) OPTIONAL MATCH (p)-[:knows]->(q) WHERE EXISTS { (q)-[:knows]->() } RETURN p, q", "OPTIONAL MATCH", Unsupported),
    ("W07", "MATCH (p:Person) WHERE EXISTS { (p)-[:knows]->(q) WHERE q.age > p.age } RETURN p", "var.col <op> literal", Unsupported),
    ("W07", "MATCH (p:Person) WHERE EXISTS { (p)-[:knows]->(q) WHERE q.age > 3 OR q.age < 2 } RETURN p", "var.col <op> literal", Unsupported),
    ("W08", "MATCH (p) WHERE COUNT { (p)-[:knows]->() } > 1 RETURN p", "{ (p)", Syntax),
    ("V01", "MATCH (p:Person) RETURN p.name, CASE WHEN p.age > 30 THEN 1 ELSE 0 END", "CASE WHEN", Syntax),
    ("V02", "MATCH (p:Person) RETURN [1,2]", "[1,2]", Syntax),
    ("V02", "MATCH (p:Person) RETURN {a: 1}", "{a", Syntax),
    ("L01", "MATCH (p:Person) WHERE p.age = 0x10 RETURN p", "0x10", Syntax),
    // Result shaping
    ("R09", "MATCH (p) RETURN *", "*", Syntax),
    ("R04", "MATCH (p:Person) RETURN COUNT(*)", "COUNT(*)", Unsupported),
    ("R04", "MATCH (p:Person) RETURN COUNT(DISTINCT p.city)", "DISTINCT", Unsupported),
    ("R04", "MATCH (p:Person) RETURN COUNT(p.city)", "COUNT(var.col)", Unsupported),
    ("R04", "MATCH (p) RETURN p GROUP BY p.city", "GROUP BY", Syntax),
    ("R04", "MATCH (p:Person) RETURN COLLECT(p.name)", "COLLECT", Bind),
    ("R10", "MATCH (p:Person) RETURN COUNT(p) + 1", "expressions over aggregates", Unsupported),
    ("R10", "MATCH (p:Person) RETURN SUM(p.age) / COUNT(p)", "expressions over aggregates", Unsupported),
    ("R11", "MATCH q = (a)-[:knows]->(b) RETURN q ORDER BY length(q)", "path patterns", Unsupported),
    ("R11", "MATCH q = (a)-[:knows]->(b) RETURN length(q) AS l", "alias", Unsupported),
    ("R11", "MATCH p = (a)-[:knows*1..2]->(b) RETURN DISTINCT length(p)", "DISTINCT", Unsupported),
    ("R12", "MATCH (b)=[h:Sale {buyer: b, seller: ?}]= RETURN b ORDER BY b.name", "hyperedge", Unsupported),
    ("R13", "MATCH (p:Person) WITH p RETURN p.name AS n ORDER BY n", "ORDER BY", Syntax),
    ("R13", "MATCH (p:Person) WITH p RETURN DISTINCT p.city", "DISTINCT p", Syntax),
    ("R13", "MATCH (a)-[:knows]->(b) WITH a, b RETURN a, b ORDER BY a.name", "ORDER BY", Syntax),
    ("R07", "MATCH (p:Person) RETURN p SKIP 1 OFFSET 1", "OFFSET", Syntax),
    ("R07", "MATCH (p:Person) RETURN p SKIP -1", "-1", Syntax),
    // Set operators
    ("S02", "MATCH (p) RETURN p EXCEPT MATCH (q) RETURN q", "EXCEPT", Syntax),
    ("S02", "MATCH (p) RETURN p INTERSECT MATCH (q) RETURN q", "INTERSECT", Syntax),
    ("S02", "MATCH (p) RETURN p OTHERWISE MATCH (q) RETURN q", "OTHERWISE", Syntax),
    ("S04", "MATCH (p:Person) RETURN p.name UNION MATCH (o:Org) RETURN o.name UNION ALL MATCH (t:Topic) RETURN t.name", "cannot be mixed", Unsupported),
    ("S05", "MATCH (p:Person) RETURN p.name AS n ORDER BY n UNION MATCH (q:Org) RETURN q.name AS n", "UNION branch", Unsupported),
    ("S05", "MATCH (p:Person) RETURN DISTINCT p.city UNION MATCH (q:Org) RETURN q.name", "UNION branch", Unsupported),
    ("S05", "MATCH (p:Person) RETURN p LIMIT 2 UNION MATCH (q:Org) RETURN q", "last UNION branch", Unsupported),
    // Composition
    ("C03", "MATCH (p:Person) LET y = p.age RETURN y", "LET", Syntax),
    ("C03", "MATCH (p:Person) FILTER p.age > 3 RETURN p", "FILTER", Syntax),
    ("C03", "MATCH (p:Person) NEXT MATCH (q) RETURN q", "NEXT", Syntax),
    ("C03", "MATCH (p:Person) FOR x IN [1,2] RETURN x", "FOR", Syntax),
    ("C04", "MATCH (p:Person) WITH * RETURN p", "WITH *", Unsupported),
    ("C04", "MATCH (p:Person) WITH p ORDER BY p.age LIMIT 3 RETURN p", "ORDER BY", Syntax),
    ("C04", "MATCH (p:Person) WITH p SKIP 1 RETURN p", "SKIP", Syntax),
    ("C04", "MATCH (p:Person) WITH p.age + 1 AS x RETURN x", "+ 1", Syntax),
    ("C04", "MATCH (a)-[:knows]->(b) WITH a, b WHERE a.age > b.age RETURN a", "literal", Unsupported),
    ("M01", "CREATE (p:Person)", "CREATE", Syntax),
    ("M02", "USE g MATCH (p) RETURN p", "USE", Syntax),
    ("T02", "MATCH (p) RETURN p;", ";", Syntax),
    ("T02", "MATCH (p) RETURN p # c", "# c", Syntax),
    ("T02", "MATCH (p) RETURN p // c", "// c", Syntax),
    // Kernels
    ("K04", "CALL pagerank(knows) ORDER BY rank", "ORDER BY", Syntax),
    ("K04", "CALL pagerank(knows) RETURN vertex", "RETURN", Syntax),
    ("K04", "MATCH (a:Person) WHERE a.name = 'alice' CALL bfs(knows, a) ORDER BY level", "ORDER BY", Syntax),
    ("K04", "MATCH (a:Person) WHERE a.name = 'alice' OR a.name = 'bob' CALL bfs(knows, a)", "expression WHERE before CALL", Unsupported),
    ("K05", "CALL louvain(knows)", "unknown kernel", Unsupported),
    ("K05", "CALL betweenness(knows)", "unknown kernel", Unsupported),
];

/// Write statements, run through `execute_write` on a fresh fixture each (nothing may change).
const WRITE_REFUSED: &[Case] = &[
    ("M01", "CREATE (p:Person {name: 'x'})", "CREATE", Syntax),
    ("M07", "MERGE (p:Person {name: 'zed'}) ON CREATE SET p.age = 1", "ON CREATE", Unsupported),
    ("M08", "MATCH (a:Person|Org) SET a.x = 1", "MATCH prefix", Unsupported),
    ("M08", "MATCH (a:Person) WHERE EXISTS { (a)-[:knows]->() } SET a.x = 1", "MATCH prefix", Unsupported),
    ("M08", "MATCH (a:Person) WITH a SET a.x = 1", "SET", Syntax),
    ("M10", "MATCH (p:Person) SET p.age = p.age + 1", "+", Syntax),
    ("M10", "INSERT (:Person {name: 'x'}) RETURN 1", "1", Syntax),
];

fn check_refusal(row: &str, text: &str, at: &str, kind: Kind, got: Result<(), GqlError>, bad: &mut Vec<String>) {
    let has = |m: &str| m.to_lowercase().contains(&at.to_lowercase());
    match (got, kind) {
        (Err(GqlError::Syntax { pos, message }), Syntax) => {
            let lo = text.find(at).unwrap_or_else(|| panic!("{text}: `{at}` not in text"));
            if !(lo..=lo + at.len()).contains(&pos) || message.is_empty() {
                bad.push(format!("{row}: `{text}`: error at byte {pos} ({message}), expected inside `{at}` ({lo}..{})", lo + at.len()));
            }
        }
        (Err(GqlError::Unsupported(m)), Unsupported) | (Err(GqlError::Bind(m)), Bind) => {
            if !has(&m) {
                bad.push(format!("{row}: `{text}`: message `{m}` does not mention `{at}`"));
            }
        }
        (other, _) => bad.push(format!(
            "{row}: `{text}`: expected a {kind:?} error, got {other:?} (implemented now? update the matrix and delete this case)"
        )),
    }
}

fn status_allows_refusal(rows: &[Row], row: &str, text: &str, bad: &mut Vec<String>) {
    let Some(r) = rows.iter().find(|r| r.id == row) else {
        bad.push(format!("{row}: no such row in the matrix"));
        return;
    };
    if !matches!(head(r), "unsupported" | "in progress" | "partial") {
        bad.push(format!("{row}: matrix says `{}` but `{text}` is still in the refusal table; update the row and drop the case", r.status));
    }
}

/// Everything a write could change on the fixture, as comparable query outputs.
fn fingerprint(fx: &Fx) -> Vec<Output> {
    let snap = fx.db.snapshot();
    ["MATCH (p) RETURN p", "MATCH (p) RETURN p.name, p.age, p.city", "MATCH (a)-[:knows]->(b) RETURN a, b", "MATCH (a)-[:works_at]->(b) RETURN a, b", "MATCH (a)-[e:sent]->(b) RETURN e"]
        .iter()
        .map(|q| execute(&snap, q).unwrap_or_else(|e| panic!("{q}: {e}")))
        .collect()
}

#[test]
fn refused_constructs_are_typed_errors_pointing_at_the_construct() {
    let fx = build();
    let snap = fx.db.snapshot();
    let rows = rows();
    let mut bad = Vec::new();
    for &(row, text, at, kind) in REFUSED {
        status_allows_refusal(&rows, row, text, &mut bad);
        check_refusal(row, text, at, kind, execute(&snap, text).map(|_| ()), &mut bad);
    }
    for &(row, text, at, kind) in WRITE_REFUSED {
        status_allows_refusal(&rows, row, text, &mut bad);
        let wfx = build();
        let before = fingerprint(&wfx);
        check_refusal(row, text, at, kind, execute_write(&wfx.db, text).map(|_| ()), &mut bad);
        if fingerprint(&wfx) != before {
            bad.push(format!("{row}: `{text}` was refused but changed the database"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// The "Known gaps" table: `| GAP-nn | `example` | what is missing |`. Every example (prefix
/// `write: ` for a write statement) must still be refused with a typed error, so the list cannot
/// silently go stale when a lane implements one.
#[test]
fn known_gaps_are_still_refused() {
    let d = doc();
    let (mut n, mut bad) = (0, Vec::new());
    let fx = build();
    let snap = fx.db.snapshot();
    for line in d.lines() {
        let cells: Vec<&str> = line.trim().trim_matches('|').split('|').map(str::trim).collect();
        if cells.len() != 3 || !cells[0].starts_with("GAP-") {
            continue;
        }
        n += 1;
        let Some(q) = cells[1].strip_prefix('`').and_then(|c| c.strip_suffix('`')) else {
            bad.push(format!("{}: example is not a backticked query", cells[0]));
            continue;
        };
        let res = match q.strip_prefix("write: ") {
            Some(w) => execute_write(&build().db, w).map(|_| ()),
            None => execute(&snap, q).map(|_| ()),
        };
        match res {
            Err(GqlError::Syntax { .. } | GqlError::Unsupported(_) | GqlError::Bind(_)) => {}
            other => bad.push(format!("{}: `{q}` should be refused with a typed error, got {other:?} (implemented now? update the gap list)", cells[0])),
        }
    }
    assert!(n >= 20, "the Known gaps table looks truncated: {n} entries");
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

// --------------------------------------------------------------------------------- positive
// Constructs the first version of this matrix listed as refused. Each runs on the golden fixture
// and the answer is derived by hand from the `common` constants, not from the engine.

fn count_of(out: Output) -> i64 {
    match out {
        Output::Count(n) => n as i64,
        Output::Table { rows, .. } if rows.len() == 1 => match &rows[0][0] {
            Cell::Value(nodus::Value::I64(n)) => *n,
            c => panic!("{c:?}"),
        },
        o => panic!("{o:?}"),
    }
}

/// The first column of a table as names (vertex cells) or strings.
fn names_col(fx: &Fx, out: Output) -> Vec<String> {
    let Output::Table { rows, .. } = out else { panic!("expected a table, got {out:?}") };
    rows.iter()
        .map(|r| match &r[0] {
            Cell::Vertex(v) => fx.names_of(&[*v])[0].to_string(),
            Cell::Value(nodus::Value::String(s)) => s.to_string(),
            c => panic!("{c:?}"),
        })
        .collect()
}

#[test]
fn formerly_refused_pattern_constructs_now_run() {
    let fx = build();
    let snap = fx.db.snapshot();
    // Label expressions: 8 persons + 3 orgs; everything that is not a person is 3 orgs + 3 topics.
    assert_eq!(count_of(execute(&snap, "MATCH (p:Person|Org) RETURN COUNT(p)").unwrap()), 11);
    assert_eq!(count_of(execute(&snap, "MATCH (p:!Person) RETURN COUNT(p)").unwrap()), 6);
    assert_eq!(count_of(execute(&snap, "MATCH (p:Person&Org) RETURN COUNT(p)").unwrap()), 0);
    // Any-direction edge: bob is adjacent to alice (alice -> bob) and carol (bob -> carol).
    assert_eq!(verts(&fx, "MATCH (a)-[:knows]-(b) WHERE a.name = 'bob' RETURN b"), ["alice", "carol"]);
    // Quantified group: walks of exactly two `knows` steps from alice end at carol and dave.
    assert_eq!(verts(&fx, "MATCH (a) ((x)-[:knows]->(y)){2} (b) WHERE a.name = 'alice' RETURN b"), ["carol", "dave"]);
    // EXISTS and NOT EXISTS: heidi is the only person without an outgoing `knows`.
    assert_eq!(verts(&fx, "MATCH (p:Person) WHERE NOT EXISTS { (p)-[:knows]->() } RETURN p"), ["heidi"]);
    assert_eq!(verts(&fx, "MATCH (p:Person) WHERE EXISTS { (p)<-[:knows]-() } AND p.age < 30 RETURN p"), ["carol", "frank"]);
    // Relation wildcard: the only relation that reaches an Org is `works_at` (3 distinct orgs).
    assert_eq!(count_of(execute(&snap, "MATCH (a:Person)-[]->(b:Org) RETURN COUNT(b)").unwrap()), 3);
}

#[test]
fn formerly_refused_shaping_and_expression_constructs_now_run() {
    let fx = build();
    let snap = fx.db.snapshot();
    // OR / NOT in WHERE, ORDER BY: erin is 52, frank 23.
    let out = execute(&snap, "MATCH (p:Person) WHERE p.age > 50 OR p.age < 25 RETURN p ORDER BY p.name").unwrap();
    assert_eq!(names_col(&fx, out), ["erin", "frank"]);
    let out = execute(&snap, "MATCH (p:Person) WHERE NOT (p.age < 52) RETURN p").unwrap();
    assert_eq!(names_col(&fx, out), ["erin"]);
    // Property-vs-property comparison and arithmetic.
    let out = execute(&snap, "MATCH (a:Person)-[:knows]->(b) WHERE a.age > b.age RETURN a.name ORDER BY a.name").unwrap();
    assert_eq!(names_col(&fx, out), ["alice", "bob", "erin", "grace"]);
    let out = execute(&snap, "MATCH (p:Person) WHERE p.age + 1 = 24 RETURN p").unwrap();
    assert_eq!(names_col(&fx, out), ["frank"]);
    // Aliases, ORDER BY .. DESC, SKIP, LIMIT: names descending are heidi, grace, frank, erin, ..
    let out = execute(&snap, "MATCH (p:Person) RETURN p.name AS n ORDER BY n DESC SKIP 1 LIMIT 2").unwrap();
    assert_eq!(names_col(&fx, out), ["grace", "frank"]);
    let out = execute(&snap, "MATCH (p:Person) RETURN p.name AS n ORDER BY n DESC OFFSET 1 LIMIT 2").unwrap();
    assert_eq!(names_col(&fx, out), ["grace", "frank"]);
    // DISTINCT: eight people live in three cities and one has none.
    let Output::Table { rows, .. } = execute(&snap, "MATCH (p:Person) RETURN DISTINCT p.city").unwrap() else { panic!() };
    assert_eq!(rows.len(), 4);
    // UNION ALL keeps the duplicate that UNION removes.
    let q = "MATCH (p:Person) WHERE p.name = 'alice' RETURN p UNION ALL MATCH (q:Person) WHERE q.name = 'alice' RETURN q";
    let Output::Table { rows, .. } = execute(&snap, q).unwrap() else { panic!() };
    assert_eq!(rows.len(), 2);
    assert_eq!(verts(&fx, &q.replace("UNION ALL", "UNION")), ["alice"]);
    // General WITH: aggregate, filter on the alias, continue.
    let out = execute(&snap, "MATCH (p:Person) WITH p.city AS c, COUNT(p) AS n WHERE n > 2 RETURN c").unwrap();
    assert_eq!(names_col(&fx, out), ["Zurich"]);
}

#[test]
fn formerly_refused_path_constructs_now_run() {
    let fx = build();
    let snap = fx.db.snapshot();
    // alice knows bob and carol: two paths of length 1.
    let Output::Table { rows, .. } = execute(&snap, "MATCH q = (a)-[:knows]->(b) WHERE a.name = 'alice' RETURN q").unwrap() else { panic!() };
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| matches!(&r[0], Cell::Path(p) if p.edges.len() == 1 && fx.names_of(&p.vertices[..1]) == ["alice"])));
    // Path modes and selectors need a path variable. alice -> carol -> dave -> erin is the
    // shortest route to erin (3 hops).
    let q = "MATCH q = ANY SHORTEST TRAIL (a)-[:knows*]->(b) WHERE a.name = 'alice' AND b.name = 'erin' RETURN length(q)";
    let Output::Table { rows, .. } = execute(&snap, q).unwrap() else { panic!() };
    assert_eq!(rows, vec![vec![Cell::Value(nodus::Value::I64(3))]]);
}

#[test]
fn formerly_refused_write_constructs_now_run_and_execute_stays_read_only() {
    let fx = build();
    // The read entry point refuses write statements outright and changes nothing.
    let before = fingerprint(&fx);
    for w in ["INSERT (:Person {name: 'x'})", "MATCH (p:Person) SET p.age = 1", "MATCH (p:Person) DELETE p", "MERGE (:Person {name: 'x'})"] {
        assert!(matches!(execute(&fx.db.snapshot(), w), Err(GqlError::Syntax { .. } | GqlError::Unsupported(_))), "{w}");
    }
    assert_eq!(fingerprint(&fx), before);
    // INSERT, SET, REMOVE, DETACH DELETE through `execute_write`.
    let out = execute_write(&fx.db, "INSERT (:Person {name: 'zed', age: 1})").unwrap();
    assert_eq!(out.counts.vertices_created, 1);
    assert_eq!(count_of(execute(&fx.db.snapshot(), "MATCH (p:Person) WHERE p.age = 1 RETURN COUNT(p)").unwrap()), 1);
    execute_write(&fx.db, "MATCH (p:Person) WHERE p.name = 'zed' SET p.age = 2").unwrap();
    assert_eq!(count_of(execute(&fx.db.snapshot(), "MATCH (p:Person) WHERE p.age = 2 RETURN COUNT(p)").unwrap()), 1);
    execute_write(&fx.db, "MATCH (p:Person) WHERE p.name = 'zed' REMOVE p.age").unwrap();
    assert_eq!(count_of(execute(&fx.db.snapshot(), "MATCH (p:Person) WHERE p.age IS NULL RETURN COUNT(p)").unwrap()), 1);
    let out = execute_write(&fx.db, "MATCH (p:Person) WHERE p.name = 'zed' DETACH DELETE p").unwrap();
    assert_eq!(out.counts.vertices_deleted, 1);
    assert_eq!(count_of(execute(&fx.db.snapshot(), "MATCH (p:Person) RETURN COUNT(p)").unwrap()), 8);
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
