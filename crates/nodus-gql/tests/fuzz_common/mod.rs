//! Shared machinery of the `fuzz_*` suites: a fixed-seed PRNG, a grammar-based generator of
//! queries over the golden fixture, and an *independent* naive evaluator for them (it reads
//! only the constants of `common`; it shares no code with the engine, the binder or the join
//! evaluator).
//!
//! # Seeds, bounds, long runs (also documented in `docs/design/gql-conformance.md`)
//!
//! * Every case derives from `MASTER_SEED` and its index, so a failure message
//!   (`case N, seed 0x..`) is reproducible by itself.
//! * Default budget is [`default_cases`] cases per property (a few seconds at most).
//!   `NODUS_FUZZ_CASES=n` overrides it, `NODUS_FUZZ_SEED=s` (decimal or 0x hex) overrides
//!   the master seed.
//! * The long runs are `#[ignore]`d:
//!   `NODUS_FUZZ_CASES=200000 cargo test -p nodus-gql -p graphblas-sys --features graphblas-sys/system
//!   --test fuzz_differential --test fuzz_parser --test fuzz_determinism -- --ignored`
//!   (with a vendored GraphBLAS submodule the `--features` flag is not needed).
//!
//! # Decidable fragment
//!
//! The oracle returns `None` ("cannot decide") for what its authors would be guessing about
//! (`=`/`<>` between an integer column and a float literal, `<>` against a literal of another
//! type, aggregates over an empty set); such queries are skipped and counted, never failed.
#![allow(dead_code)]

use std::collections::BTreeSet;

use crate::common::*;

pub const MASTER_SEED: u64 = 0x6e6f_6475_735f_6771; // "nodus_gq"

pub fn default_cases() -> usize {
    std::env::var("NODUS_FUZZ_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(300)
}

pub fn master_seed() -> u64 {
    std::env::var("NODUS_FUZZ_SEED")
        .ok()
        .and_then(|s| match s.strip_prefix("0x") {
            Some(h) => u64::from_str_radix(h, 16).ok(),
            None => s.parse().ok(),
        })
        .unwrap_or(MASTER_SEED)
}

/// splitmix64: tiny, well-distributed, and stable across platforms and Rust versions.
pub struct Rng(pub u64);

impl Rng {
    pub fn for_case(master: u64, case: usize) -> Rng {
        let mut r = Rng(master ^ (case as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        r.next();
        r
    }
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    pub fn chance(&mut self, num: usize, den: usize) -> bool {
        self.below(den) < num
    }
    pub fn pick<T: Clone>(&mut self, xs: &[T]) -> T {
        xs[self.below(xs.len())].clone()
    }
}

// ---------------------------------------------------------------- the model of the data

#[derive(Clone, Debug, PartialEq)]
pub enum PV {
    I(i64),
    S(String),
    B(bool),
}

pub struct Vx {
    pub name: &'static str,
    pub label: &'static str,
    pub age: Option<i64>,
    pub city: Option<&'static str>,
    pub active: Option<bool>,
}

/// Every vertex in creation (= id) order.
pub fn model() -> Vec<Vx> {
    let mut v: Vec<Vx> = PEOPLE
        .iter()
        .map(|p| Vx { name: p.0, label: "Person", age: Some(p.1), city: p.2, active: Some(p.3) })
        .collect();
    v.extend(ORGS.iter().map(|n| Vx { name: n, label: "Org", age: None, city: None, active: None }));
    v.extend(TOPICS.iter().map(|n| Vx { name: n, label: "Topic", age: None, city: None, active: None }));
    v
}

impl Vx {
    fn prop(&self, col: &str) -> Option<PV> {
        match col {
            "name" => Some(PV::S(self.name.into())),
            "age" => self.age.map(PV::I),
            "city" => self.city.map(|c| PV::S(c.into())),
            "active" => self.active.map(PV::B),
            _ => unreachable!(),
        }
    }
}

// ---------------------------------------------------------------- predicates

#[derive(Clone, Debug)]
pub enum Lit {
    I(i64),
    F(f64),
    S(String),
    B(bool),
}

impl Lit {
    fn render(&self) -> String {
        match self {
            Lit::I(n) => n.to_string(),
            Lit::F(x) => format!("{x:?}"),
            Lit::S(s) => format!("'{s}'"),
            Lit::B(b) => b.to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Debug)]
pub enum Cmp {
    Op(Op, Lit),
    IsNull,
    IsNotNull,
}

#[derive(Clone, Debug)]
pub struct Pred {
    pub col: &'static str,
    pub cmp: Cmp,
}

impl Pred {
    pub fn render(&self, var: &str) -> String {
        let c = self.col;
        match &self.cmp {
            Cmp::IsNull => format!("{var}.{c} IS NULL"),
            Cmp::IsNotNull => format!("{var}.{c} IS NOT NULL"),
            Cmp::Op(op, l) => {
                let o = match op {
                    Op::Eq => "=",
                    Op::Ne => "<>",
                    Op::Lt => "<",
                    Op::Le => "<=",
                    Op::Gt => ">",
                    Op::Ge => ">=",
                };
                format!("{var}.{c} {o} {}", l.render())
            }
        }
    }

    /// `None`: the oracle cannot decide this predicate on this vertex.
    fn eval(&self, v: &Vx) -> Option<bool> {
        let p = v.prop(self.col);
        match &self.cmp {
            Cmp::IsNull => Some(p.is_none()),
            Cmp::IsNotNull => Some(p.is_some()),
            Cmp::Op(op, l) => {
                let Some(p) = p else { return Some(false) }; // a missing value never matches
                let ord = match (&p, l) {
                    (PV::I(a), Lit::I(b)) => Some(a.cmp(b)),
                    (PV::I(a), Lit::F(b)) => {
                        if matches!(op, Op::Eq | Op::Ne) {
                            return None;
                        }
                        (*a as f64).partial_cmp(b)
                    }
                    (PV::S(a), Lit::S(b)) => Some(a.as_str().cmp(b.as_str())),
                    (PV::B(a), Lit::B(b)) => Some(a.cmp(b)),
                    _ => {
                        // Different types: documented as "an incomparable pair never matches".
                        // `<>` against another type is not documented, so it is undecidable.
                        return if *op == Op::Ne { None } else { Some(false) };
                    }
                };
                let o = ord?;
                Some(match op {
                    Op::Eq => o.is_eq(),
                    Op::Ne => o.is_ne(),
                    Op::Lt => o.is_lt(),
                    Op::Le => o.is_le(),
                    Op::Gt => o.is_gt(),
                    Op::Ge => o.is_ge(),
                })
            }
        }
    }
}

// ---------------------------------------------------------------- patterns

#[derive(Clone, Debug, Default)]
pub struct Node {
    pub label: Option<&'static str>,
    pub preds: Vec<Pred>,
}

impl Node {
    fn render(&self, var: &str) -> String {
        match self.label {
            Some(l) => format!("({var}:{l})"),
            None => format!("({var})"),
        }
    }
    /// Indices (into [`model`]) of the vertices this node admits; `None` if undecidable.
    fn admit(&self, m: &[Vx]) -> Option<BTreeSet<usize>> {
        let mut out = BTreeSet::new();
        for (i, v) in m.iter().enumerate() {
            if self.label.is_some_and(|l| l != v.label) {
                continue;
            }
            let mut ok = true;
            for p in &self.preds {
                ok &= p.eval(v)?;
            }
            if ok {
                out.insert(i);
            }
        }
        Some(out)
    }
}

#[derive(Clone, Debug)]
pub struct Hop {
    pub out: bool,
    pub rels: Vec<&'static str>,
    pub min: usize,
    pub max: Option<usize>,
    pub text: String, // the rendered `-[:r*1..2]->`
}

/// One set-valued `MATCH` branch whose terminal variable is `x`:
/// `MATCH [(a)hop](x), [(x:L)] WHERE ..`.
#[derive(Clone, Debug)]
pub struct Branch {
    pub start: Node,
    pub hop: Option<Hop>,
    pub end: Node,
    pub extra: Option<Node>,
}

#[derive(Clone, Debug)]
pub enum Shape {
    Vertices,
    Limit(usize),
    Count,
}

#[derive(Clone, Debug)]
pub enum Gen {
    Set { branches: Vec<Branch>, shape: Shape },
    Pairs(Branch),
    /// SUM/MIN/MAX/AVG of `x.age` over a Person-labelled terminal.
    Agg { branch: Branch, func: &'static str },
}

impl Branch {
    pub fn render(&self, ret: &str) -> String {
        let mut s = String::from("MATCH ");
        match &self.hop {
            Some(h) => s += &format!("{}{}{}", self.start.render("a"), h.text, self.end.render("x")),
            None => s += &self.end.render("x"),
        }
        if let Some(e) = &self.extra {
            s += &format!(", {}", e.render("x"));
        }
        let mut preds: Vec<String> = Vec::new();
        if self.hop.is_some() {
            preds.extend(self.start.preds.iter().map(|p| p.render("a")));
        }
        preds.extend(self.end.preds.iter().map(|p| p.render("x")));
        if let Some(e) = &self.extra {
            preds.extend(e.preds.iter().map(|p| p.render("x")));
        }
        if !preds.is_empty() {
            s += &format!(" WHERE {}", preds.join(" AND "));
        }
        format!("{s} RETURN {ret}")
    }

    /// Pairs `(a, x)` (or `(x, x)` for a hop-less branch).
    fn pairs(&self, m: &[Vx]) -> Option<BTreeSet<(usize, usize)>> {
        let end = self.end.admit(m)?;
        let extra = match &self.extra {
            Some(e) => Some(e.admit(m)?),
            None => None,
        };
        let keep = |x: &usize| end.contains(x) && extra.as_ref().is_none_or(|e| e.contains(x));
        let mut out = BTreeSet::new();
        match &self.hop {
            None => out.extend(end.iter().filter(|x| keep(x)).map(|&x| (x, x))),
            Some(h) => {
                let o = Oracle;
                let all = o.all();
                for &a in &self.start.admit(m)? {
                    for r in o.reach(&[all[a]], &h.rels, h.min, h.max, !h.out) {
                        let x = all.iter().position(|n| *n == r).unwrap();
                        if keep(&x) {
                            out.insert((a, x));
                        }
                    }
                }
            }
        }
        Some(out)
    }

    pub fn eval(&self, m: &[Vx]) -> Option<BTreeSet<usize>> {
        Some(self.pairs(m)?.into_iter().map(|p| p.1).collect())
    }
}

/// The oracle's verdict, comparable against an `Output`.
#[derive(Debug, PartialEq)]
pub enum Want {
    Names(Vec<&'static str>),
    Count(usize),
    Pairs(BTreeSet<(&'static str, &'static str)>),
    Int(i64),
    Float(f64),
}

impl Gen {
    pub fn text(&self) -> String {
        match self {
            Gen::Set { branches, shape } => {
                let (last, init) = branches.split_last().unwrap();
                let mut parts: Vec<String> = init.iter().map(|b| b.render("x")).collect();
                parts.push(match shape {
                    Shape::Vertices => last.render("x"),
                    Shape::Limit(n) => format!("{} LIMIT {n}", last.render("x")),
                    Shape::Count => last.render("COUNT(x)"),
                });
                parts.join(" UNION ")
            }
            Gen::Pairs(b) => b.render("a, x"),
            Gen::Agg { branch, func } => branch.render(&format!("{func}(x.age)")),
        }
    }

    /// `None` = the oracle cannot decide (skip).
    pub fn want(&self) -> Option<Want> {
        let m = model();
        let names = |s: &BTreeSet<usize>| s.iter().map(|&i| m[i].name).collect::<Vec<_>>();
        match self {
            Gen::Set { branches, shape } => {
                let mut u = BTreeSet::new();
                for b in branches {
                    u.extend(b.eval(&m)?);
                }
                Some(match shape {
                    Shape::Vertices => Want::Names(names(&u)),
                    Shape::Limit(n) => Want::Names(names(&u).into_iter().take(*n).collect()),
                    Shape::Count => Want::Count(u.len()),
                })
            }
            Gen::Pairs(b) => {
                let p = b.pairs(&m)?;
                Some(Want::Pairs(p.into_iter().map(|(a, x)| (m[a].name, m[x].name)).collect()))
            }
            Gen::Agg { branch, func } => {
                let s = branch.eval(&m)?;
                let ages: Vec<i64> = s.iter().filter_map(|&i| m[i].age).collect();
                if ages.is_empty() {
                    return None; // what an empty aggregate yields is a design choice
                }
                Some(match *func {
                    "SUM" => Want::Int(ages.iter().sum()),
                    "MIN" => Want::Int(*ages.iter().min().unwrap()),
                    "MAX" => Want::Int(*ages.iter().max().unwrap()),
                    _ => Want::Float(ages.iter().sum::<i64>() as f64 / ages.len() as f64),
                })
            }
        }
    }
}

// ---------------------------------------------------------------- the generator

const LABELS: [&str; 3] = ["Person", "Org", "Topic"];
const COLS: [&str; 4] = ["name", "age", "city", "active"];
const STRS: [&str; 8] = ["alice", "bob", "Zurich", "Bern", "Geneva", "acme", "zzz", "A"];

fn gen_lit(r: &mut Rng, col: &str) -> Lit {
    if r.chance(1, 8) {
        // Deliberately a literal of any type (type-mismatch paths).
        return match r.below(4) {
            0 => Lit::I(r.below(60) as i64),
            1 => Lit::S(r.pick(&STRS).to_string()),
            2 => Lit::B(r.chance(1, 2)),
            _ => Lit::F(r.below(600) as f64 / 10.0),
        };
    }
    match col {
        "age" => {
            if r.chance(1, 6) {
                Lit::F(r.below(600) as f64 / 10.0 + 0.5)
            } else {
                Lit::I(20 + r.below(40) as i64)
            }
        }
        "active" => Lit::B(r.chance(1, 2)),
        "city" => Lit::S(r.pick(&["Zurich", "Bern", "Geneva", "Basel"]).to_string()),
        _ => Lit::S(r.pick(&STRS).to_string()),
    }
}

fn gen_pred(r: &mut Rng) -> Pred {
    let col = r.pick(&COLS);
    let cmp = match r.below(10) {
        0 => Cmp::IsNull,
        1 => Cmp::IsNotNull,
        k => {
            let op = match k {
                2 | 3 => Op::Eq,
                4 => Op::Ne,
                5 => Op::Lt,
                6 => Op::Le,
                7 => Op::Gt,
                _ => Op::Ge,
            };
            Cmp::Op(op, gen_lit(r, col))
        }
    };
    Pred { col, cmp }
}

fn gen_node(r: &mut Rng, label_odds: usize) -> Node {
    let label = r.chance(label_odds, 4).then(|| r.pick(&LABELS));
    let n = [0, 0, 1, 1, 2][r.below(5)];
    Node { label, preds: (0..n).map(|_| gen_pred(r)).collect() }
}

fn gen_hop(r: &mut Rng) -> Hop {
    let out = r.chance(2, 3);
    let rels: Vec<&'static str> = match r.below(4) {
        0 => vec!["knows", "works_at"],
        1 => vec!["works_at"],
        _ => vec!["knows"],
    };
    let (min, max, q) = match r.below(6) {
        0 => (1, None, "*".to_string()),
        1 => {
            let n = 1 + r.below(3);
            (n, Some(n), format!("*{n}"))
        }
        2 => {
            let (a, b) = (1 + r.below(2), 2 + r.below(3));
            (a, Some(b), format!("*{a}..{b}"))
        }
        3 => {
            let n = 1 + r.below(3);
            (n, None, format!("*{n}.."))
        }
        4 => {
            let m = 1 + r.below(4);
            (1, Some(m), format!("*..{m}"))
        }
        _ => (1, Some(1), String::new()),
    };
    let body = format!("[:{}{q}]", rels.join("|"));
    let text = if out { format!("-{body}->") } else { format!("<-{body}-") };
    Hop { out, rels, min, max, text }
}

fn gen_branch(r: &mut Rng) -> Branch {
    let hop = r.chance(2, 3).then(|| gen_hop(r));
    let start = gen_node(r, 2);
    let end = gen_node(r, 2);
    let extra = (hop.is_some() && r.chance(1, 4)).then(|| gen_node(r, 3));
    Branch { start, hop, end, extra }
}

fn gen_shape(r: &mut Rng) -> Shape {
    match r.below(6) {
        0 => Shape::Count,
        1 => Shape::Limit(1 + r.below(5)),
        _ => Shape::Vertices,
    }
}

pub fn generate(r: &mut Rng) -> Gen {
    match r.below(10) {
        0..=4 => Gen::Set { branches: vec![gen_branch(r)], shape: gen_shape(r) },
        5 | 6 => {
            let n = 2 + r.below(2);
            Gen::Set { branches: (0..n).map(|_| gen_branch(r)).collect(), shape: gen_shape(r) }
        }
        7 | 8 => {
            let mut b = gen_branch(r);
            b.hop.get_or_insert_with(|| Hop {
                out: true,
                rels: vec!["knows"],
                min: 1,
                max: Some(1),
                text: "-[:knows]->".into(),
            });
            Gen::Pairs(b)
        }
        _ => {
            let mut b = gen_branch(r);
            b.end.label = Some("Person");
            b.extra = None;
            Gen::Agg { branch: b, func: r.pick(&["SUM", "MIN", "MAX", "AVG"]) }
        }
    }
}
