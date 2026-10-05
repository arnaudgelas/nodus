//! Shared fixture and independent naive evaluator for the nodus-gql integration tests.
#![allow(dead_code)]

pub mod shape_oracle;
pub mod staged;

use std::collections::BTreeSet;

use nodus::{Database, Value, VertexId};
use nodus_gql::{execute, Output};

pub const PEOPLE: [(&str, i64, Option<&str>, bool); 8] = [
    ("alice", 30, Some("Zurich"), true),
    ("bob", 41, Some("Zurich"), true),
    ("carol", 29, None, false),
    ("dave", 35, Some("Bern"), true),
    ("erin", 52, Some("Bern"), false),
    ("frank", 23, Some("Geneva"), true),
    ("grace", 44, Some("Zurich"), true),
    ("heidi", 38, Some("Geneva"), true),
];
pub const ORGS: [&str; 3] = ["acme", "globex", "initech"];
pub const TOPICS: [&str; 3] = ["graphs", "algebra", "storage"];
pub const KNOWS: [(&str, &str); 8] = [
    ("alice", "bob"),
    ("alice", "carol"),
    ("bob", "carol"),
    ("carol", "dave"),
    ("dave", "erin"),
    ("erin", "frank"),
    ("frank", "grace"),
    ("grace", "heidi"),
];
pub const WORKS_AT: [(&str, &str); 8] = [
    ("alice", "acme"),
    ("bob", "acme"),
    ("carol", "globex"),
    ("dave", "globex"),
    ("erin", "initech"),
    ("frank", "acme"),
    ("grace", "globex"),
    ("heidi", "initech"),
];
pub const SENT: [(&str, &str); 4] = [("alice", "bob"), ("alice", "bob"), ("bob", "carol"), ("carol", "alice")];
pub const MEETINGS: [(&str, [&str; 2]); 3] =
    [("alice", ["bob", "carol"]), ("bob", ["carol", "dave"]), ("alice", ["dave", "erin"])];

pub struct Fx {
    pub db: Database,
    pub ids: Vec<VertexId>,
    pub names: Vec<&'static str>,
    pub meetings: Vec<nodus::EdgeId>,
    pub sent: Vec<nodus::EdgeId>,
}

impl Fx {
    pub fn names_of(&self, vs: &[VertexId]) -> Vec<&'static str> {
        vs.iter().map(|v| self.names[self.ids.iter().position(|x| x == v).unwrap()]).collect()
    }
}

pub fn build() -> Fx {
    let db = Database::open_in_memory();
    let (mut names, mut ids, mut meetings, mut sent) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    {
        let mut t = db.write();
        t.declare_relation("knows").unwrap();
        t.declare_relation("works_at").unwrap();
        t.declare_hyper_relation("meeting", &["organizer", "attendee"]).unwrap();
        t.declare_identified_relation("sent").unwrap();
        t.declare_hyper_relation("Sale", &["buyer", "seller"]).unwrap();
        for (n, age, city, active) in PEOPLE {
            let id = t.add_vertex().unwrap();
            t.set_label(id, "Person").unwrap();
            t.set_property(id, "name", Value::String(n.into())).unwrap();
            t.set_property(id, "age", Value::I64(age)).unwrap();
            if let Some(c) = city {
                t.set_property(id, "city", Value::String(c.into())).unwrap();
            }
            t.set_property(id, "active", Value::Bool(active)).unwrap();
            names.push(n);
            ids.push(id);
        }
        for (label, list) in [("Org", &ORGS[..]), ("Topic", &TOPICS[..])] {
            for n in list {
                let id = t.add_vertex().unwrap();
                t.set_label(id, label).unwrap();
                t.set_property(id, "name", Value::String((*n).into())).unwrap();
                names.push(n);
                ids.push(id);
            }
        }
        let idx = |n: &str| names.iter().position(|x| *x == n).unwrap();
        for (s, d) in KNOWS {
            t.add_edge("knows", ids[idx(s)], ids[idx(d)]).unwrap();
        }
        for (s, d) in WORKS_AT {
            t.add_edge("works_at", ids[idx(s)], ids[idx(d)]).unwrap();
        }
        for (o, at) in MEETINGS {
            let m = [ids[idx(at[0])], ids[idx(at[1])]];
            meetings.push(
                t.add_hyperedge("meeting", &[("organizer", &[ids[idx(o)]][..]), ("attendee", &m[..])]).unwrap(),
            );
        }
        // `sent`: two parallel alice -> bob edges (GQ-21), then bob -> carol, carol -> alice.
        for (a, b) in SENT {
            sent.push(t.add_identified_edge("sent", ids[idx(a)], ids[idx(b)]).unwrap());
        }
        // The canonical "Alice as buyer AND Bob as seller" (PLAN P-003).
        t.add_hyperedge("Sale", &[("buyer", &[ids[idx("alice")]][..]), ("seller", &[ids[idx("bob")]][..])]).unwrap();
        t.add_hyperedge("Sale", &[("buyer", &[ids[idx("bob")]][..]), ("seller", &[ids[idx("alice")]][..])]).unwrap();
        t.commit().unwrap();
    }
    Fx { db, ids, names, meetings, sent }
}

// --------------------------------------------------------------------------------------
// The oracle: naive evaluator over the constants, written independently of the engine.
// --------------------------------------------------------------------------------------

pub struct Oracle;

impl Oracle {
    pub fn all(&self) -> Vec<&'static str> {
        let mut v: Vec<&str> = PEOPLE.iter().map(|p| p.0).collect();
        v.extend(ORGS);
        v.extend(TOPICS);
        v
    }
    pub fn persons(&self, f: impl Fn(&(&str, i64, Option<&str>, bool)) -> bool) -> Vec<&'static str> {
        PEOPLE.iter().filter(|p| f(p)).map(|p| p.0).collect()
    }
    pub fn edges(rel: &str) -> &'static [(&'static str, &'static str)] {
        if rel == "knows" {
            &KNOWS
        } else {
            &WORKS_AT
        }
    }
    /// Walk semantics by explicit per-length frontier sets.
    pub fn reach(&self, from: &[&str], rels: &[&str], min: usize, max: Option<usize>, rev: bool) -> Vec<&'static str> {
        let limit = max.unwrap_or(self.all().len());
        let mut cur: BTreeSet<&str> = from.iter().copied().collect();
        let mut out = BTreeSet::new();
        for len in 1..=limit {
            let mut next = BTreeSet::new();
            for r in rels {
                for (s, d) in Self::edges(r) {
                    let (a, b) = if rev { (d, s) } else { (s, d) };
                    if cur.contains(a) {
                        next.insert(*b);
                    }
                }
            }
            if len >= min {
                out.extend(next.iter().copied());
            }
            cur = next;
        }
        self.all().into_iter().filter(|n| out.contains(n)).collect()
    }
    pub fn meetings_where(&self, org: &str, att: Option<&str>) -> Vec<usize> {
        MEETINGS
            .iter()
            .enumerate()
            .filter(|(_, (o, a))| *o == org && att.is_none_or(|x| a.contains(&x)))
            .map(|(i, _)| i)
            .collect()
    }
}

pub fn verts(fx: &Fx, text: &str) -> Vec<&'static str> {
    let snap = fx.db.snapshot();
    match execute(&snap, text).unwrap_or_else(|e| panic!("{text}: {e}")) {
        Output::Vertices(v) => fx.names_of(&v),
        other => panic!("{text}: expected vertices, got {other:?}"),
    }
}

