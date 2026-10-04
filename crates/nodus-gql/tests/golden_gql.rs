//! The golden / MVP acceptance queries of `docs/golden-queries.md`, written in the text
//! language and checked two ways: against the documented literal answers, and against an
//! independent naive evaluator (`Oracle`, plain `std` collections, its own walk semantics)
//! over the same fixture constants.
//!
//! Not expressible in the language by design (see the crate docs and `docs/design/09`):
//! GQ-15/GQ-17 (union / `or_role`), GQ-21 (edge identity), GQ-22 (analytics), GQ-23 (`Collect`
//! bridge), GQ-24 (GraphBLAS kernels). Those stay on the builder API.

use std::collections::{BTreeMap, BTreeSet};

use nodus::{Database, Error, Value, VertexId};
use nodus_gql::{compile, execute, verify_scopes, GqlError, Origin, Output};

const PEOPLE: [(&str, i64, Option<&str>, bool); 8] = [
    ("alice", 30, Some("Zurich"), true),
    ("bob", 41, Some("Zurich"), true),
    ("carol", 29, None, false),
    ("dave", 35, Some("Bern"), true),
    ("erin", 52, Some("Bern"), false),
    ("frank", 23, Some("Geneva"), true),
    ("grace", 44, Some("Zurich"), true),
    ("heidi", 38, Some("Geneva"), true),
];
const ORGS: [&str; 3] = ["acme", "globex", "initech"];
const TOPICS: [&str; 3] = ["graphs", "algebra", "storage"];
const KNOWS: [(&str, &str); 8] = [
    ("alice", "bob"),
    ("alice", "carol"),
    ("bob", "carol"),
    ("carol", "dave"),
    ("dave", "erin"),
    ("erin", "frank"),
    ("frank", "grace"),
    ("grace", "heidi"),
];
const WORKS_AT: [(&str, &str); 8] = [
    ("alice", "acme"),
    ("bob", "acme"),
    ("carol", "globex"),
    ("dave", "globex"),
    ("erin", "initech"),
    ("frank", "acme"),
    ("grace", "globex"),
    ("heidi", "initech"),
];
const MEETINGS: [(&str, [&str; 2]); 3] =
    [("alice", ["bob", "carol"]), ("bob", ["carol", "dave"]), ("alice", ["dave", "erin"])];

struct Fx {
    db: Database,
    ids: Vec<VertexId>,
    names: Vec<&'static str>,
    meetings: Vec<nodus::EdgeId>,
}

impl Fx {
    fn names_of(&self, vs: &[VertexId]) -> Vec<&'static str> {
        vs.iter().map(|v| self.names[self.ids.iter().position(|x| x == v).unwrap()]).collect()
    }
}

fn build() -> Fx {
    let db = Database::open_in_memory();
    let (mut names, mut ids, mut meetings) = (Vec::new(), Vec::new(), Vec::new());
    {
        let mut t = db.write();
        t.declare_relation("knows").unwrap();
        t.declare_relation("works_at").unwrap();
        t.declare_hyper_relation("meeting", &["organizer", "attendee"]).unwrap();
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
        // The canonical "Alice as buyer AND Bob as seller" (PLAN P-003).
        t.add_hyperedge("Sale", &[("buyer", &[ids[idx("alice")]][..]), ("seller", &[ids[idx("bob")]][..])]).unwrap();
        t.add_hyperedge("Sale", &[("buyer", &[ids[idx("bob")]][..]), ("seller", &[ids[idx("alice")]][..])]).unwrap();
        t.commit().unwrap();
    }
    Fx { db, ids, names, meetings }
}

// --------------------------------------------------------------------------------------
// The oracle: naive evaluator over the constants, written independently of the engine.
// --------------------------------------------------------------------------------------

struct Oracle;

impl Oracle {
    fn all(&self) -> Vec<&'static str> {
        let mut v: Vec<&str> = PEOPLE.iter().map(|p| p.0).collect();
        v.extend(ORGS);
        v.extend(TOPICS);
        v
    }
    fn persons(&self, f: impl Fn(&(&str, i64, Option<&str>, bool)) -> bool) -> Vec<&'static str> {
        PEOPLE.iter().filter(|p| f(p)).map(|p| p.0).collect()
    }
    fn edges(rel: &str) -> &'static [(&'static str, &'static str)] {
        if rel == "knows" {
            &KNOWS
        } else {
            &WORKS_AT
        }
    }
    /// Walk semantics by explicit per-length frontier sets.
    fn reach(&self, from: &[&str], rels: &[&str], min: usize, max: Option<usize>, rev: bool) -> Vec<&'static str> {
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
    fn meetings_where(&self, org: &str, att: Option<&str>) -> Vec<usize> {
        MEETINGS
            .iter()
            .enumerate()
            .filter(|(_, (o, a))| *o == org && att.is_none_or(|x| a.contains(&x)))
            .map(|(i, _)| i)
            .collect()
    }
}

fn verts(fx: &Fx, text: &str) -> Vec<&'static str> {
    let snap = fx.db.snapshot();
    match execute(&snap, text).unwrap_or_else(|e| panic!("{text}: {e}")) {
        Output::Vertices(v) => fx.names_of(&v),
        other => panic!("{text}: expected vertices, got {other:?}"),
    }
}

// --------------------------------------------------------------------------------------

#[test]
fn gq_01_to_06_labels_and_predicates() {
    let fx = build();
    let o = Oracle;
    assert_eq!(verts(&fx, "MATCH (p:Person) RETURN p"), o.persons(|_| true));
    assert_eq!(verts(&fx, "MATCH (p:Person) RETURN p"), ["alice", "bob", "carol", "dave", "erin", "frank", "grace", "heidi"]);
    let snap = fx.db.snapshot();
    assert_eq!(execute(&snap, "MATCH (o:Org) RETURN COUNT(o)").unwrap(), Output::Count(3));
    assert_eq!(execute(&snap, "MATCH (t:Topic) RETURN COUNT(t)").unwrap(), Output::Count(3));
    match execute(&snap, "MATCH (x:Nonexistent) RETURN x") {
        Err(GqlError::Engine(Error::UnknownName(n))) => assert_eq!(n, "@label:Nonexistent"),
        other => panic!("{other:?}"),
    }
    let zurich = verts(&fx, "MATCH (p:Person) WHERE p.city = 'Zurich' RETURN p");
    assert_eq!(zurich, ["alice", "bob", "grace"]);
    assert_eq!(zurich, o.persons(|p| p.2 == Some("Zurich")));
    let ne = verts(&fx, "MATCH (p:Person) WHERE p.city <> 'Zurich' RETURN p");
    assert_eq!(ne, ["dave", "erin", "frank", "heidi"]);
    assert_eq!(ne, o.persons(|p| p.2.is_some_and(|c| c != "Zurich")));
    assert_eq!(verts(&fx, "MATCH (p:Person) WHERE p.city IS NULL RETURN p"), ["carol"]);
    assert_eq!(verts(&fx, "MATCH (p:Person) WHERE p.age IS NOT NULL RETURN p").len(), 8);
    assert!(verts(&fx, "MATCH (p:Org) WHERE p.age IS NOT NULL RETURN p").is_empty());
    assert_eq!(verts(&fx, "MATCH (p:Person) WHERE p.age = 30 RETURN p"), ["alice"]);
    assert_eq!(execute(&snap, "MATCH (p:Person) WHERE p.active = true RETURN COUNT(p)").unwrap(), Output::Count(6));
}

#[test]
fn gq_07_to_13_traversal() {
    let fx = build();
    let o = Oracle;
    let from = |p: &str, hop: &str| format!("MATCH (a:Person){hop}(x) WHERE a.name = '{p}' RETURN x");

    let got = verts(&fx, &from("alice", "-[:knows]->"));
    assert_eq!(got, ["bob", "carol"]);
    assert_eq!(got, o.reach(&["alice"], &["knows"], 1, Some(1), false));

    let got = verts(&fx, &from("alice", "-[:knows*1..2]->"));
    assert_eq!(got, ["bob", "carol", "dave"]);
    assert_eq!(got, o.reach(&["alice"], &["knows"], 1, Some(2), false));

    let got = verts(&fx, &from("alice", "-[:knows*2..2]->"));
    assert_eq!(got, ["carol", "dave"]);
    assert_eq!(verts(&fx, &from("alice", "-[:knows*2]->")), got, "`*n` is exactly n hops");

    let got = verts(&fx, &from("alice", "-[:knows*1..]->"));
    assert_eq!(got, ["bob", "carol", "dave", "erin", "frank", "grace", "heidi"]);
    assert_eq!(got, o.reach(&["alice"], &["knows"], 1, None, false));
    assert_eq!(verts(&fx, &from("alice", "-[:knows*]->")), got);

    let got = verts(&fx, &from("carol", "<-[:knows]-"));
    assert_eq!(got, ["alice", "bob"]);
    assert_eq!(got, o.reach(&["carol"], &["knows"], 1, Some(1), true));

    let got = verts(&fx, &from("grace", "<-[:knows*1..3]-"));
    assert_eq!(got, ["dave", "erin", "frank"], "carol is at reverse hop 4");
    assert_eq!(got, o.reach(&["grace"], &["knows"], 1, Some(3), true));
    assert_eq!(verts(&fx, &from("grace", "<-[:knows*1..4]-")), ["carol", "dave", "erin", "frank"]);

    let got = verts(&fx, &from("alice", "-[:knows|works_at]->"));
    assert_eq!(got, ["bob", "carol", "acme"]);
    assert_eq!(got, o.reach(&["alice"], &["knows", "works_at"], 1, Some(1), false));
}

#[test]
fn gq_14_intersection_of_two_patterns_and_scoped_filters() {
    let fx = build();
    let text = "MATCH (a:Person)-[:knows*1..2]->(x), (x:Person) \
                WHERE a.name = 'alice' AND x.city = 'Zurich' RETURN x";
    assert_eq!(verts(&fx, text), ["bob"]);
    let o = Oracle;
    let near = o.reach(&["alice"], &["knows"], 1, Some(2), false);
    let zurich = o.persons(|p| p.2 == Some("Zurich"));
    assert_eq!(verts(&fx, text), near.into_iter().filter(|n| zurich.contains(n)).collect::<Vec<_>>());
}

#[test]
fn gq_20_gather_project_limit() {
    let fx = build();
    let snap = fx.db.snapshot();
    let base = "MATCH (a:Person)-[:knows*1..2]->(x) WHERE a.name = 'alice' RETURN x.name, x.age";
    let Output::Rows { columns, rows } = execute(&snap, base).unwrap() else { panic!() };
    assert_eq!(columns, ["name", "age"]);
    let got: Vec<(Value, Value)> =
        rows.iter().map(|r| (r.get("name").unwrap().clone(), r.get("age").unwrap().clone())).collect();
    assert_eq!(
        got,
        [
            (Value::String("bob".into()), Value::I64(41)),
            (Value::String("carol".into()), Value::I64(29)),
            (Value::String("dave".into()), Value::I64(35)),
        ]
    );
    let lim = "MATCH (a:Person)-[:knows*1..2]->(x) WHERE a.name = 'alice' RETURN x.name LIMIT 2";
    let Output::Rows { columns, rows } = execute(&snap, lim).unwrap() else { panic!() };
    assert_eq!((columns, rows.len()), (vec!["name".to_string()], 2));
    assert!(rows[0].get("age").is_none(), "age projected away");
}

#[test]
fn gq_16_role_intersection_hyperedge_pattern() {
    let fx = build();
    let snap = fx.db.snapshot();
    let o = Oracle;
    // organiser alice only.
    let r = execute(
        &snap,
        "MATCH (a:Person), (h) =[m:meeting {organizer: a, attendee: ?}]= WHERE a.name = 'alice' RETURN m",
    );
    // `(h)` defines an unused variable `h`: refused, since no role binds it.
    assert!(matches!(r, Err(GqlError::Bind(_))), "{r:?}");
    let q1 = "MATCH (a:Person), (b:Person) =[m:meeting {organizer: a, attendee: ?}]= \
              WHERE a.name = 'alice' RETURN m";
    // `b` is not a role var here -> binding error too; use the constraint's own start instead.
    assert!(matches!(execute(&snap, q1), Err(GqlError::Bind(_))));

    let one = "MATCH (a:Person), (b:Person) =[m:meeting {organizer: a, attendee: b}]= \
               WHERE a.name = 'alice' AND b.name = 'bob' RETURN m";
    let Output::Edges(e) = execute(&snap, one).unwrap() else { panic!() };
    assert_eq!(e, vec![fx.meetings[0]]);
    assert_eq!(e, o.meetings_where("alice", Some("bob")).iter().map(|i| fx.meetings[*i]).collect::<Vec<_>>());

    // Organiser only (one bound role: `incident`).
    let org = "MATCH (a:Person) =[m:meeting {organizer: a, attendee: ?}]= WHERE a.name = 'alice' RETURN m";
    let Output::Edges(e) = execute(&snap, org).unwrap() else { panic!() };
    assert_eq!(e, vec![fx.meetings[0], fx.meetings[2]]);
    assert_eq!(
        execute(&snap, &org.replace("RETURN m", "RETURN COUNT(m)")).unwrap(),
        Output::Count(2)
    );
    let Output::Vertices(v) = execute(&snap, &org.replace("RETURN m", "RETURN m.attendee")).unwrap() else { panic!() };
    assert_eq!(fx.names_of(&v), ["bob", "carol", "dave", "erin"]);
}

#[test]
fn doc_section_3_sale_example_alice_buyer_and_bob_seller() {
    let fx = build();
    let snap = fx.db.snapshot();
    let text = "MATCH (a:Person), (b:Person) =[:Sale {buyer: a, seller: b}]= \
                WHERE a.name = 'alice' AND b.name = 'bob' RETURN a, b";
    let Output::VertexSets(sets) = execute(&snap, text).unwrap() else { panic!() };
    assert_eq!(sets.len(), 2);
    assert_eq!(fx.names_of(&sets[0].1), ["alice"]);
    assert_eq!(fx.names_of(&sets[1].1), ["bob"]);
    // Reverse the roles: bob bought from alice also exists; carol/bob does not.
    let none = "MATCH (a:Person), (b:Person) =[s:Sale {buyer: a, seller: b}]= \
                WHERE a.name = 'carol' AND b.name = 'bob' RETURN COUNT(s)";
    assert_eq!(execute(&snap, none).unwrap(), Output::Count(0));
    // Three-role style conjunction with a multi-vertex variable (all Persons as buyers).
    let many = "MATCH (a:Person), (b:Person) =[s:Sale {buyer: a, seller: b}]= WHERE b.name = 'bob' RETURN s";
    let Output::Edges(e) = execute(&snap, many).unwrap() else { panic!() };
    assert_eq!(e.len(), 1, "only alice bought from bob");
}

#[test]
fn gq_18_19_comembership_and_guard() {
    let fx = build();
    let snap = fx.db.snapshot();
    let frontier = "MATCH (a:Person)=[:meeting {organizer: a, attendee: b}]=(b) WHERE a.name = 'alice' RETURN b";
    assert_eq!(verts(&fx, frontier), ["bob", "carol", "dave", "erin"]);
    let m = Oracle.meetings_where("alice", None);
    let mut want: Vec<&str> = m.iter().flat_map(|i| MEETINGS[*i].1).collect();
    want.sort_by_key(|n| fx.names.iter().position(|x| x == n));
    want.dedup();
    assert_eq!(verts(&fx, frontier), want);

    let matrix = frontier.replace("]=(b)", " USING MATRIX]=(b)");
    assert_eq!(verts(&fx, &matrix), ["bob", "carol", "dave", "erin"]);
    let tight = frontier.replace("]=(b)", " USING MATRIX BUDGET 1]=(b)");
    match execute(&snap, &tight) {
        Err(GqlError::Engine(Error::CardinalityGuardExceeded { estimate: 6, budget: 1 })) => {}
        other => panic!("{other:?}"),
    }
}

#[test]
fn filter_before_expand_is_mechanical() {
    let fx = build();
    let snap = fx.db.snapshot();
    // The predicate on `a` is written last but must be evaluated before the hop out of `a`.
    let c = compile("MATCH (a:Person)-[:knows]->(b) WHERE b.age IS NOT NULL AND a.city = 'Zurich' RETURN b").unwrap();
    let spec = c.spec(&snap).unwrap();
    let kinds: Vec<&str> = spec
        .steps
        .iter()
        .map(|s| match s {
            nodus::QueryStep::FilterMask { column, .. } => {
                if column == "city" {
                    "filter:a"
                } else {
                    "filter:b"
                }
            }
            nodus::QueryStep::Expand { .. } => "expand",
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(kinds, ["filter:a", "expand", "filter:b"]);
    verify_scopes(&c.origins()).unwrap();

    // The verifier rejects the bad order.
    let bad = [
        Origin::Hop { from: Some("a".into()), to: Some("b".into()) },
        Origin::Filter { var: Some("a".into()) },
    ];
    assert!(verify_scopes(&bad).is_err());

    // And the reordering does not change the answer.
    let eager = verts(&fx, "MATCH (a:Person)-[:knows]->(b) WHERE a.city = 'Zurich' RETURN b");
    assert_eq!(eager, ["bob", "carol", "heidi"]);
    let o = Oracle;
    let zurich = o.persons(|p| p.2 == Some("Zurich"));
    assert_eq!(eager, o.reach(&zurich, &["knows"], 1, Some(1), false));
}

#[test]
fn joins_and_unsupported_constructs_are_refused_with_reasons() {
    let fx = build();
    let snap = fx.db.snapshot();
    let refused = |t: &str| match execute(&snap, t) {
        Err(GqlError::Unsupported(m)) => m,
        other => panic!("{t}: {other:?}"),
    };
    assert!(refused("MATCH (a:Person)-[:knows]->(b) RETURN a").contains("terminal"));
    assert!(refused("MATCH (a:Person), (b:Person) RETURN a").contains("same named variable"));
    assert!(refused("MATCH (a:Person)-[:knows]->(b)-[:knows]->(a) RETURN b").contains("twice"));
    assert!(refused("MATCH (a:Person) WHERE a.age > 40 RETURN a").contains("Eq, Ne"));
    assert!(refused("MATCH (a:Person)-[:knows]-(b) RETURN b").contains("undirected"));
    assert!(refused("MATCH (a:Person)-[:knows]->(b), (b)<-[:knows]-(c)-[:works_at]->(d) RETURN d")
        .contains("join"));
    assert!(matches!(
        execute(&snap, "MATCH (a:Person) WHERE z.age = 1 RETURN a"),
        Err(GqlError::Bind(_))
    ));
    assert!(matches!(parse_err("MATCH (a RETURN a"), GqlError::Syntax { .. }));
    assert!(matches!(parse_err("MATCH (a) RETURN a extra"), GqlError::Syntax { .. }));
    assert!(matches!(parse_err("MATCH (a) WHERE a.x = 'oops RETURN a"), GqlError::Syntax { .. }));
    // Unknown relation / role are engine errors, not panics.
    assert!(matches!(
        execute(&snap, "MATCH (a:Person)-[:nope]->(b) RETURN b"),
        Err(GqlError::Engine(Error::UnknownName(_)))
    ));
    assert!(matches!(
        execute(&snap, "MATCH (a:Person) =[:meeting {boss: a}]= RETURN a"),
        Err(GqlError::Engine(Error::UnknownRole { .. }))
    ));
}

fn parse_err(t: &str) -> GqlError {
    compile(t).expect_err(t)
}

#[test]
fn manifest_has_no_graphblas_or_third_party_dependency() {
    let manifest = include_str!("../Cargo.toml");
    let deps = manifest.split("[dependencies]").nth(1).unwrap().split("[lints]").next().unwrap();
    let names: BTreeMap<&str, ()> =
        deps.lines().filter(|l| l.contains('=') && !l.trim_start().starts_with('#')).map(|l| (l.split('=').next().unwrap().trim(), ())).collect();
    assert!(!names.keys().any(|k| k.contains("graphblas")), "no GraphBLAS crate may appear in nodus-gql's dependencies");
    assert_eq!(names.keys().copied().collect::<Vec<_>>(), ["nodus"]);
}
