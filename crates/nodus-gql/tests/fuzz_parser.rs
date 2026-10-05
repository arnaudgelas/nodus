//! Parser robustness fuzzing: random, mutated and truncated text must never panic or hang, and
//! every syntax error must carry a byte position inside the text (on a char boundary).
//! Texts that do compile are also executed against the fixture, which must not panic either.
//!
//! Seeds and the long run are documented in `fuzz_common` and `docs/design/gql-conformance.md`.

mod common;
mod fuzz_common;

use std::panic::{catch_unwind, AssertUnwindSafe};

use fuzz_common::*;
use nodus_gql::{compile, execute, parse, GqlError};

/// Seed corpus: one query per construct of the language (and a few refused ones).
const CORPUS: &[&str] = &[
    "MATCH (p:Person) RETURN p",
    "MATCH (o:Org) RETURN COUNT(o)",
    "MATCH (p:Person) WHERE p.city = 'Zurich' RETURN p",
    "MATCH (p:Person) WHERE p.city <> 'Zurich' AND p.age >= 30 RETURN p",
    "MATCH (p:Person) WHERE p.city IS NULL RETURN p",
    "MATCH (p:Person) WHERE p.age IS NOT NULL RETURN p.name, p.age LIMIT 3",
    "MATCH (a:Person)-[:knows]->(x) WHERE a.name = 'alice' RETURN x",
    "MATCH (a:Person)-[:knows*1..2]->(x) WHERE a.name = 'alice' RETURN x",
    "MATCH (a:Person)-[:knows*2]->(x) RETURN x",
    "MATCH (a:Person)-[:knows*1..]->(x) RETURN x",
    "MATCH (a:Person)-[:knows*]->(x) RETURN x",
    "MATCH (a:Person)-[:knows*..3]->(x) RETURN x",
    "MATCH (a:Person)<-[:knows]-(x) RETURN x",
    "MATCH (a:Person)-[:knows|works_at]->(x) RETURN x",
    "MATCH (a:Person)-[:knows*1..2]->(x), (x:Person) WHERE a.name = 'alice' AND x.city = 'Zurich' RETURN x",
    "MATCH (a:Person) WHERE a.age < 30 RETURN a UNION MATCH (p:Person) WHERE p.age > 50 RETURN p",
    "MATCH (b) =[h:meeting {organizer: a, attendee: b}]= RETURN h",
    "MATCH (a:Person) =[:meeting {organizer: a, attendee: ?}]= RETURN a",
    "MATCH (m) =[m:Sale {buyer: a} OR {seller: d}]= RETURN COUNT(m)",
    "MATCH (a:Person)=[:meeting {organizer: a, attendee: b}]=(b) RETURN b",
    "MATCH (a:Person)=[:meeting {organizer: a, attendee: b} USING MATRIX BUDGET 100]=(b) RETURN b",
    "MATCH (a:Person)-[e:sent]->(b) RETURN e",
    "MATCH (a:Person)-[e:sent]->(b) RETURN COUNT(e)",
    "MATCH (p:Person) WHERE p.age > 30 WITH p.name MATCH (p)-[:knows]->(x) RETURN x",
    "MATCH (a:Person)-[:knows]->(b:Person) RETURN a, b",
    "MATCH (a:Person) OPTIONAL MATCH (a)-[:knows]->(b) RETURN a, b",
    "MATCH (p:Person) RETURN p.city, COUNT(p)",
    "MATCH (p:Person) RETURN SUM(p.age), AVG(p.age), MIN(p.age), MAX(p.age)",
    "CALL triangle_count(knows)",
    "CALL degree_stats(knows)",
    "CALL pagerank(knows, 0.85, 1e-6, 20)",
    "MATCH (a:Person) WHERE a.name = 'alice' CALL bfs(knows, a)",
    "MATCH (a:Person)-[:knows]-(b) RETURN b",
    "match (p:person) where p.name = \"alice\" return p limit 2",
];

const ATOMS: &[&str] = &[
    "MATCH", "WHERE", "RETURN", "OPTIONAL", "UNION", "WITH", "CALL", "LIMIT", "AND", "OR", "NOT", "IS", "NULL", "USING",
    "MATRIX", "BUDGET", "COUNT", "SUM", "(", ")", "[", "]", "{", "}", ":", ",", ".", "..", "-", "->", "<-", "=[", "]=",
    "=", "<>", "!=", "<", "<=", ">", ">=", "*", "?", "|", "x", "p", "a", "knows", "Person", "name", "age", "'str'",
    "\"dq\"", "0", "1", "2", "42", "99999999999999999999", "-1", "1.5", "1e9", "true", "é", "😀", "\u{0}", ";", "//",
    "/*", "`", "\\", "'", "\"",
];

fn render_pos(t: &str, p: usize) -> String {
    format!("{p} of {} bytes in {t:?}", t.len())
}

/// Run `text` through the whole pipeline; `Err` describes a robustness bug.
fn probe(fx: &common::Fx, text: &str) -> Result<(), String> {
    let r = catch_unwind(AssertUnwindSafe(|| {
        let parsed = parse(text);
        if let Err(e) = &parsed {
            match e {
                GqlError::Syntax { pos, .. } => {
                    if *pos > text.len() || !text.is_char_boundary(*pos) {
                        return Err(format!("syntax error position out of range / off a char boundary: {}", render_pos(text, *pos)));
                    }
                }
                GqlError::Unsupported(_) => {} // the parser refuses some well-formed constructs itself
                // An unknown scalar function is reported as a binding error naming its byte offset.
                GqlError::Bind(m) if m.contains("unknown function") && m.contains(" at byte ") => {}
                other => return Err(format!("parse() returned an error kind it should not: {other}")),
            }
        }
        match compile(text) {
            Err(GqlError::Syntax { pos, .. }) if pos > text.len() || !text.is_char_boundary(pos) => {
                Err(format!("compile: syntax position {}", render_pos(text, pos)))
            }
            Err(e) => {
                let _ = e.to_string(); // Display must not panic either
                Ok(())
            }
            Ok(c) => {
                let snap = fx.db.snapshot();
                let _ = c.run(&snap); // any Ok/Err, no panic
                let _ = execute(&snap, text);
                Ok(())
            }
        }
    }));
    match r {
        Ok(v) => v,
        Err(p) => {
            let m = p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()));
            Err(format!("PANIC: {}", m.unwrap_or_default()))
        }
    }
}

fn report(failures: Vec<(String, String)>) {
    let mut seen = std::collections::BTreeSet::new();
    let uniq: Vec<_> = failures.iter().filter(|(_, e)| seen.insert(e.split(':').next().unwrap_or("").to_string() + &e.len().to_string())).take(8).collect();
    assert!(
        failures.is_empty(),
        "{} robustness failures, first {}:\n{}",
        failures.len(),
        uniq.len(),
        uniq.iter().map(|(t, e)| format!("  {t:?}\n    -> {e}")).collect::<Vec<_>>().join("\n")
    );
}

fn quiet_panics<T>(f: impl FnOnce() -> T) -> T {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let out = f();
    std::panic::set_hook(prev);
    out
}

fn mutate(r: &mut Rng, src: &str) -> String {
    let mut chars: Vec<char> = src.chars().collect();
    for _ in 0..1 + r.below(4) {
        let n = chars.len();
        match r.below(7) {
            0 if n > 0 => {
                chars.remove(r.below(n));
            }
            1 => {
                let at = r.below(n + 1);
                let atom = r.pick(ATOMS);
                for (k, c) in atom.chars().enumerate() {
                    chars.insert(at + k, c);
                }
            }
            2 if n > 0 => {
                let i = r.below(n);
                chars[i] = char::from_u32(r.below(0x250) as u32).unwrap_or('?');
            }
            3 if n > 1 => {
                let (i, j) = (r.below(n), r.below(n));
                chars.swap(i, j);
            }
            4 if n > 0 => {
                let (i, len) = (r.below(n), 1 + r.below(8));
                let span: Vec<char> = chars[i..(i + len).min(n)].to_vec();
                let at = r.below(n + 1);
                for (k, c) in span.into_iter().enumerate() {
                    chars.insert(at + k, c);
                }
            }
            5 => chars.truncate(r.below(n + 1)),
            _ if n > 0 => {
                let i = r.below(n);
                chars.drain(i..(i + 1 + r.below(6)).min(n));
            }
            _ => {}
        }
    }
    chars.into_iter().collect()
}

fn soup(r: &mut Rng) -> String {
    let mut s = String::new();
    for _ in 0..1 + r.below(24) {
        s += r.pick(ATOMS);
        if r.chance(3, 4) {
            s.push(' ');
        }
    }
    s
}

fn noise(r: &mut Rng) -> String {
    (0..r.below(80))
        .map(|_| match r.below(4) {
            0 => char::from_u32(r.next() as u32 % 0x11_0000).unwrap_or('\u{fffd}'),
            1 => char::from_u32(r.below(0x80) as u32).unwrap(),
            2 => r.pick(&['(', ')', '[', ']', '{', '}', '\'', '"', '-', '>', '<', '=', '.', '*', ' ']),
            _ => r.pick(&['a', 'Z', '0', '9', '_', ' ']),
        })
        .collect()
}

fn campaign(cases: usize) {
    let fx = common::build();
    let master = master_seed();
    let mut failures = Vec::new();
    quiet_panics(|| {
        // 1. Every prefix and every suffix of every corpus query (char-boundary safe).
        for q in CORPUS {
            let idx: Vec<usize> = q.char_indices().map(|(i, _)| i).chain([q.len()]).collect();
            for &i in &idx {
                for t in [&q[..i], &q[i..]] {
                    if let Err(e) = probe(&fx, t) {
                        failures.push((t.to_string(), e));
                    }
                }
            }
            if let Err(e) = probe(&fx, q) {
                failures.push((q.to_string(), e));
            }
        }
        // 2. Mutants, token soup and noise.
        for case in 0..cases {
            let mut r = Rng::for_case(master, case);
            let text = match case % 3 {
                0 => mutate(&mut r, CORPUS[case / 3 % CORPUS.len()]),
                1 => soup(&mut r),
                _ => noise(&mut r),
            };
            if let Err(e) = probe(&fx, &text) {
                failures.push((format!("{text} [case {case}, master seed {master:#x}]"), e));
            }
        }
    });
    report(failures);
}

#[test]
fn parser_never_panics_and_errors_carry_positions() {
    campaign(default_cases() * 10);
}

#[test]
#[ignore = "long run; see the fuzz_common docs for the command"]
fn parser_long_run() {
    campaign(std::env::var("NODUS_FUZZ_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(500_000));
}

/// Hand-picked pathological inputs: overflowing literals, degenerate bounds, huge nesting.
#[test]
fn parser_pathological_inputs() {
    let fx = common::build();
    let mut texts: Vec<String> = [
        "MATCH (a)-[:knows*99999999999999999999]->(x) RETURN x",
        "MATCH (a)-[:knows*1..99999999999999999999]->(x) RETURN x",
        "MATCH (a)-[:knows*99999999999999999999..]->(x) RETURN x",
        "MATCH (a)-[:knows*0]->(x) RETURN x",
        "MATCH (a)-[:knows*5..2]->(x) RETURN x",
        "MATCH (a)-[:knows*0..0]->(x) RETURN x",
        "MATCH (p:Person) RETURN p LIMIT 99999999999999999999",
        "MATCH (p:Person) RETURN p LIMIT -1",
        "MATCH (p:Person) RETURN p LIMIT 0",
        "MATCH (p:Person) WHERE p.age = 99999999999999999999 RETURN p",
        "MATCH (p:Person) WHERE p.age = 9223372036854775807 RETURN p",
        "MATCH (p:Person) WHERE p.age = -9223372036854775808 RETURN p",
        "MATCH (p:Person) WHERE p.age < 1e999 RETURN p",
        "MATCH (p:Person) WHERE p.name = 'unterminated RETURN p",
        "MATCH (a)=[:meeting {organizer: a}]= USING MATRIX BUDGET 99999999999999999999",
        "CALL pagerank(knows, 1e999, -1, 99999999999999999999)",
        "CALL pagerank(knows, nan, inf)",
        "",
        " ",
        "\u{0}",
        "MATCH",
        "RETURN",
        "😀",
        "é",
        "MATCH (é:Pérson) RETURN é",
        "MATCH (p:Person) RETURN p -- comment",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    texts.push("(".repeat(200_000));
    texts.push(format!("MATCH {} RETURN a", "(a)-[:knows]->".repeat(20_000) + "(z)"));
    texts.push(format!("MATCH (a) WHERE {} RETURN a", vec!["a.age > 1"; 20_000].join(" AND ")));
    texts.push(format!("MATCH (a) RETURN a{}", " UNION MATCH (a) RETURN a".repeat(3_000)));
    texts.push("'".repeat(100_001));
    let mut failures = Vec::new();
    quiet_panics(|| {
        for t in &texts {
            if let Err(e) = probe(&fx, t) {
                failures.push((t.chars().take(80).collect::<String>(), e));
            }
        }
    });
    report(failures);
}
