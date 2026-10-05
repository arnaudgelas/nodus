//! Independent naive oracle for result shaping (ORDER BY / DISTINCT / SKIP / LIMIT), written
//! over plain Rust values and the fixture constants; it shares no code with `nodus_gql`.
//! The sort is a hand-written insertion sort (stable), not `sort_by`.
#![allow(dead_code)]

use super::PEOPLE;

#[derive(Debug, Clone, PartialEq)]
pub enum V {
    Null,
    I(i64),
    F(f64),
    S(String),
    B(bool),
}

pub fn s(x: &str) -> V {
    V::S(x.to_string())
}

/// One person as a row: `name, age, city, active`.
pub fn person(p: &(&str, i64, Option<&str>, bool)) -> Vec<V> {
    vec![s(p.0), V::I(p.1), p.2.map_or(V::Null, s), V::B(p.3)]
}

pub fn people() -> Vec<Vec<V>> {
    PEOPLE.iter().map(person).collect()
}

fn num(v: &V) -> Option<f64> {
    match v {
        V::I(n) => Some(*n as f64),
        V::F(x) => Some(*x),
        _ => None,
    }
}

/// -1 / 0 / 1 over two non-null values of the same family.
fn cmp_nonnull(a: &V, b: &V) -> i32 {
    if let (Some(x), Some(y)) = (num(a), num(b)) {
        return if x < y {
            -1
        } else if x > y {
            1
        } else {
            0
        };
    }
    match (a, b) {
        (V::S(x), V::S(y)) => match x.as_str().cmp(y.as_str()) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        },
        (V::B(x), V::B(y)) => (*x as i32) - (*y as i32),
        _ => panic!("oracle: incomparable {a:?} {b:?}"),
    }
}

/// `nulls_first = None`: null is the greatest value (last ascending, first descending).
#[derive(Clone, Copy)]
pub struct Key {
    pub col: usize,
    pub desc: bool,
    pub nulls_first: Option<bool>,
}

pub fn key(col: usize, desc: bool) -> Key {
    Key {
        col,
        desc,
        nulls_first: None,
    }
}

fn before(a: &[V], b: &[V], keys: &[Key]) -> bool {
    for k in keys {
        let (x, y) = (&a[k.col], &b[k.col]);
        let c = match (x == &V::Null, y == &V::Null) {
            (true, true) => 0,
            (true, false) | (false, true) => {
                let nf = k.nulls_first.unwrap_or(k.desc);
                if (x == &V::Null) == nf {
                    -1
                } else {
                    1
                }
            }
            _ => {
                let c = cmp_nonnull(x, y);
                if k.desc {
                    -c
                } else {
                    c
                }
            }
        };
        if c != 0 {
            return c < 0;
        }
    }
    false
}

/// Stable insertion sort.
pub fn order(rows: &[Vec<V>], keys: &[Key]) -> Vec<Vec<V>> {
    let mut out: Vec<Vec<V>> = Vec::new();
    for r in rows {
        let mut at = out.len();
        while at > 0 && before(r, &out[at - 1], keys) {
            at -= 1;
        }
        out.insert(at, r.clone());
    }
    out
}

pub fn project(rows: &[Vec<V>], cols: &[usize]) -> Vec<Vec<V>> {
    rows.iter()
        .map(|r| cols.iter().map(|&c| r[c].clone()).collect())
        .collect()
}

/// Keep the first occurrence of each row.
pub fn dedup(rows: Vec<Vec<V>>) -> Vec<Vec<V>> {
    let mut out: Vec<Vec<V>> = Vec::new();
    for r in rows {
        if !out.contains(&r) {
            out.push(r);
        }
    }
    out
}

pub fn slice(rows: Vec<Vec<V>>, skip: usize, limit: Option<usize>) -> Vec<Vec<V>> {
    let rest: Vec<Vec<V>> = rows.into_iter().skip(skip).collect();
    match limit {
        Some(n) => rest.into_iter().take(n).collect(),
        None => rest,
    }
}
