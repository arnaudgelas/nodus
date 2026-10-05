//! Differential fuzzing: random queries from a grammar (see `fuzz_common`) are compiled and
//! executed by the real pipeline and compared with the independent naive evaluator over the
//! golden fixture. Queries the evaluator cannot decide are skipped, not failed; queries the
//! engine refuses with `GqlError::Unsupported` are counted (a refusal is an honest answer, but
//! a high count would mean the generator no longer exercises the engine).
//!
//! Seeds and the long run are documented in `fuzz_common` and `docs/design/gql-conformance.md`.

mod common;
mod fuzz_common;

use common::*;
use fuzz_common::*;
use nodus_gql::{execute, Cell, GqlError, Output};
use nodus::Value;

#[derive(Default, Debug)]
struct Stats {
    cases: usize,
    compared: usize,
    skipped_undecidable: usize,
    refused_unsupported: usize,
}

fn name_of(fx: &Fx, c: &Cell) -> &'static str {
    match c {
        Cell::Vertex(v) => fx.names_of(&[*v])[0],
        other => panic!("expected a vertex cell, got {other:?}"),
    }
}

/// `Ok(None)`: engine refused as Unsupported. `Err`: a mismatch or an unexpected error.
fn check(fx: &Fx, g: &Gen, want: &Want) -> Result<Option<()>, String> {
    let snap = fx.db.snapshot();
    let got = match execute(&snap, &g.text()) {
        Ok(o) => o,
        Err(GqlError::Unsupported(_)) => return Ok(None),
        Err(e) => return Err(format!("unexpected error: {e}")),
    };
    let bad = |what: &str| Err(format!("{what}: got {got:?}, want {want:?}"));
    match (want, &got) {
        (Want::Names(w), Output::Vertices(v)) => {
            if &fx.names_of(v) != w {
                return bad("vertices differ");
            }
        }
        (Want::Count(w), Output::Count(c)) => {
            if c != w {
                return bad("count differs");
            }
        }
        (Want::Pairs(w), Output::Table { rows, .. }) => {
            let got: std::collections::BTreeSet<_> =
                rows.iter().map(|r| (name_of(fx, &r[0]), name_of(fx, &r[1]))).collect();
            if rows.iter().any(|r| r.len() != 2) || &got != w || got.len() != rows.len() {
                return bad("pair table differs");
            }
        }
        (Want::Int(w), Output::Table { rows, .. }) => match rows.as_slice() {
            [r] if r.len() == 1 && r[0] == Cell::Value(Value::I64(*w)) => {}
            _ => return bad("integer aggregate differs"),
        },
        (Want::Float(w), Output::Table { rows, .. }) => match rows.as_slice() {
            [r] if r.len() == 1 => match &r[0] {
                Cell::Value(Value::F64(x)) if (x - w).abs() < 1e-9 => {}
                _ => return bad("AVG differs"),
            },
            _ => return bad("AVG differs (shape)"),
        },
        _ => return bad("output shape differs"),
    }
    Ok(Some(()))
}

fn run(cases: usize) -> Stats {
    let fx = build();
    let master = master_seed();
    let mut st = Stats::default();
    let mut failures = Vec::new();
    for case in 0..cases {
        let mut r = Rng::for_case(master, case);
        let g = generate(&mut r);
        st.cases += 1;
        let Some(want) = g.want() else {
            st.skipped_undecidable += 1;
            continue;
        };
        match check(&fx, &g, &want) {
            Ok(Some(())) => st.compared += 1,
            Ok(None) => st.refused_unsupported += 1,
            Err(e) => failures.push(format!("case {case} (master seed {master:#x}): {}\n    {e}", g.text())),
        }
    }
    eprintln!("fuzz_differential: {st:?}");
    assert!(failures.is_empty(), "{} mismatches, first {}:\n{}", failures.len(), failures.len().min(5), failures[..failures.len().min(5)].join("\n"));
    st
}

/// Default bounded run (300 cases unless `NODUS_FUZZ_CASES` says otherwise).
#[test]
fn differential_random_queries_match_the_naive_evaluator() {
    let st = run(default_cases());
    assert!(st.compared * 2 >= st.cases, "generator is too often undecidable/refused: {st:?}");
}

/// Long run: `NODUS_FUZZ_CASES=200000 cargo test -p nodus-gql --test fuzz_differential -- --ignored`
#[test]
#[ignore = "long run; see the module docs for the command"]
fn differential_long_run() {
    let n = std::env::var("NODUS_FUZZ_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(50_000);
    run(n);
}

/// The generator is a pure function of the seed (so failures reproduce).
#[test]
fn generator_is_a_pure_function_of_the_seed() {
    for case in 0..50 {
        let a = generate(&mut Rng::for_case(MASTER_SEED, case)).text();
        let b = generate(&mut Rng::for_case(MASTER_SEED, case)).text();
        assert_eq!(a, b);
    }
    let texts: std::collections::BTreeSet<String> =
        (0..200).map(|c| generate(&mut Rng::for_case(MASTER_SEED, c)).text()).collect();
    assert!(texts.len() > 150, "generator should be varied, got {}", texts.len());
}
