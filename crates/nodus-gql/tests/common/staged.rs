//! Naive oracle helpers and result renderers for the staged-pipeline tests. Plain loops over the
//! fixture constants; no engine, binder or evaluator code.
#![allow(dead_code)]

use nodus::Value;
use nodus_gql::{execute, Cell, Output};

use super::{Fx, KNOWS, PEOPLE, SENT, WORKS_AT};

pub type Tab = Vec<Vec<String>>;

pub fn show(fx: &Fx, c: &Cell) -> String {
    match c {
        Cell::Vertex(v) => fx.names_of(&[*v])[0].to_string(),
        Cell::Edge(e) => match fx.sent.iter().position(|x| x == e) {
            Some(i) => format!("sent#{i}"),
            None => format!("edge{e:?}"),
        },
        Cell::Null => "null".into(),
        Cell::Value(Value::String(s)) => s.clone(),
        Cell::Value(Value::I64(n)) => n.to_string(),
        Cell::Value(Value::F64(x)) => format!("{x:.3}"),
        Cell::Value(other) => format!("{other:?}"),
        other => format!("{other:?}"),
    }
}

/// Run `text` and render the table (columns, rows in output order).
pub fn table(fx: &Fx, text: &str) -> (Vec<String>, Tab) {
    let snap = fx.db.snapshot();
    match execute(&snap, text).unwrap_or_else(|e| panic!("{text}: {e}")) {
        Output::Table { columns, rows } => (columns, rows.iter().map(|r| r.iter().map(|c| show(fx, c)).collect()).collect()),
        other => panic!("{text}: expected a table, got {other:?}"),
    }
}

pub fn sorted(mut rows: Tab) -> Tab {
    rows.sort();
    rows
}

pub fn tab(rows: &[&[&str]]) -> Tab {
    rows.iter().map(|r| r.iter().map(|s| (*s).to_string()).collect()).collect()
}

pub fn person(n: &str) -> Option<&'static (&'static str, i64, Option<&'static str>, bool)> {
    PEOPLE.iter().find(|p| p.0 == n)
}

pub fn age(n: &str) -> i64 {
    person(n).expect("a person").1
}

pub fn people() -> Vec<&'static str> {
    PEOPLE.iter().map(|p| p.0).collect()
}

/// Successors of `n` over `knows` (`works_at` when `rel == "works_at"`).
pub fn out(rel: &str, n: &str) -> Vec<&'static str> {
    let edges: &[(&str, &str)] = if rel == "knows" { &KNOWS } else { &WORKS_AT };
    edges.iter().filter(|(s, _)| *s == n).map(|(_, d)| *d).collect()
}

pub fn inn(rel: &str, n: &str) -> Vec<&'static str> {
    let edges: &[(&str, &str)] = if rel == "knows" { &KNOWS } else { &WORKS_AT };
    edges.iter().filter(|(_, d)| *d == n).map(|(s, _)| *s).collect()
}

pub fn sent_from(n: &str) -> usize {
    SENT.iter().filter(|(s, _)| *s == n).count()
}

pub fn dedup_sorted(mut v: Vec<Vec<String>>) -> Tab {
    v.sort();
    v.dedup();
    v
}
