//! Data-modification statements (INSERT / MERGE / SET / REMOVE / DELETE), checked against an
//! independent plain-collections model of the fixture graph (`Model`, written here from the
//! `common` constants and mutated by hand-coded operations, never by the engine), plus the
//! golden reads after a write-and-undo, atomicity, error paths, explicit transactions and a
//! durable reopen.

mod common;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use common::*;
use nodus::{Database, Error, Value, VertexId};
use nodus_gql::{execute, execute_write, execute_write_in, Cell, GqlError, Output, WriteOutput};

// --------------------------------------------------------------------------------------
// The model
// --------------------------------------------------------------------------------------

fn dbg(v: Value) -> String {
    format!("{v:?}")
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Mv {
    labels: BTreeSet<String>,
    props: BTreeMap<String, String>,
}

impl Mv {
    fn name(&self) -> String {
        match self.props.get("name") {
            Some(s) => s.trim_start_matches("String(\"").trim_end_matches("\")").to_string(),
            None => String::new(),
        }
    }
}

type Hyper = (BTreeSet<String>, BTreeSet<String>);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Model {
    verts: Vec<Mv>,
    knows: BTreeSet<(String, String)>,
    works_at: BTreeSet<(String, String)>,
    sent: BTreeMap<(String, String), usize>,
    meeting: Vec<Hyper>, // (organizer, attendee)
    sale: Vec<Hyper>,    // (buyer, seller)
}

fn s(x: &str) -> String {
    x.to_string()
}
fn set<const N: usize>(x: [&str; N]) -> BTreeSet<String> {
    x.iter().map(|y| s(y)).collect()
}

impl Model {
    fn fixture() -> Model {
        let mut verts = Vec::new();
        for (n, age, city, active) in PEOPLE {
            let mut props = BTreeMap::new();
            props.insert(s("name"), dbg(Value::String(n.into())));
            props.insert(s("age"), dbg(Value::I64(age)));
            if let Some(c) = city {
                props.insert(s("city"), dbg(Value::String(c.into())));
            }
            props.insert(s("active"), dbg(Value::Bool(active)));
            verts.push(Mv { labels: set(["Person"]), props });
        }
        for (label, list) in [("Org", &ORGS[..]), ("Topic", &TOPICS[..])] {
            for n in list {
                let mut props = BTreeMap::new();
                props.insert(s("name"), dbg(Value::String((*n).into())));
                verts.push(Mv { labels: set([label]), props });
            }
        }
        let pairs = |l: &[(&str, &str)]| l.iter().map(|(a, b)| (s(a), s(b))).collect::<BTreeSet<_>>();
        let mut sent = BTreeMap::new();
        for (a, b) in SENT {
            *sent.entry((s(a), s(b))).or_insert(0) += 1;
        }
        Model {
            verts,
            knows: pairs(&KNOWS),
            works_at: pairs(&WORKS_AT),
            sent,
            meeting: MEETINGS.iter().map(|(o, at)| (set([o]), at.iter().map(|x| s(x)).collect())).collect(),
            sale: vec![(set(["alice"]), set(["bob"])), (set(["bob"]), set(["alice"]))],
        }
    }
    fn add(&mut self, labels: &[&str], props: &[(&str, Value)]) {
        self.verts.push(Mv {
            labels: labels.iter().map(|l| s(l)).collect(),
            props: props.iter().map(|(k, v)| (s(k), dbg(v.clone()))).collect(),
        });
    }
    fn find(&mut self, name: &str) -> &mut Mv {
        self.verts.iter_mut().find(|v| v.name() == name).unwrap_or_else(|| panic!("model: no vertex {name}"))
    }
    fn set_prop(&mut self, name: &str, k: &str, v: Value) {
        let mv = self.find(name);
        if v == Value::Null {
            mv.props.remove(k);
        } else {
            mv.props.insert(s(k), dbg(v));
        }
    }
    fn delete_vertex(&mut self, name: &str) {
        self.verts.retain(|v| v.name() != name);
        self.knows.retain(|(a, b)| a != name && b != name);
        self.works_at.retain(|(a, b)| a != name && b != name);
        self.sent.retain(|(a, b), _| a != name && b != name);
        for h in self.meeting.iter_mut().chain(self.sale.iter_mut()) {
            h.0.remove(name);
            h.1.remove(name);
        }
    }
    fn normalised(&self) -> Model {
        let mut m = self.clone();
        m.verts.sort();
        for h in [&mut m.meeting, &mut m.sale] {
            h.retain(|(a, b)| !(a.is_empty() && b.is_empty()));
            h.sort();
        }
        m
    }
}

/// Read the engine's whole state back into a `Model`.
fn dump(db: &Database) -> Model {
    let snap = db.snapshot();
    let ids = snap.vertices();
    let name_of = |v: VertexId| match snap.get_property(v, "name").unwrap() {
        Some(Value::String(n)) => n,
        _ => String::new(),
    };
    let mut verts = Vec::new();
    for &v in &ids {
        let mut props = BTreeMap::new();
        for c in snap.columns() {
            if let Some(val) = snap.get_property(v, &c).unwrap() {
                if val != Value::Null {
                    props.insert(c, dbg(val));
                }
            }
        }
        verts.push(Mv { labels: snap.labels_of(v).unwrap().into_iter().collect(), props });
    }
    let rel = |r: &str| {
        let mut out = BTreeSet::new();
        for &v in &ids {
            for t in snap.neighbours_out(r, v).unwrap() {
                out.insert((name_of(v), name_of(t)));
            }
        }
        out
    };
    let mut sent = BTreeMap::new();
    for &v in &ids {
        for t in snap.neighbours_out("sent", v).unwrap() {
            let n = snap.edges_between("sent", v, t).unwrap().len();
            sent.insert((name_of(v), name_of(t)), n);
        }
    }
    let hyper = |h: &str, a: &str, b: &str| {
        let mut es = BTreeSet::new();
        for &v in &ids {
            for role in [a, b] {
                es.extend(snap.incident(h, v, role).unwrap());
            }
        }
        es.into_iter()
            .map(|e| {
                let get = |r: &str| snap.members(h, e, r).unwrap().into_iter().map(name_of).collect::<BTreeSet<_>>();
                (get(a), get(b))
            })
            .collect::<Vec<Hyper>>()
    };
    Model {
        verts,
        knows: rel("knows"),
        works_at: rel("works_at"),
        sent,
        meeting: hyper("meeting", "organizer", "attendee"),
        sale: hyper("Sale", "buyer", "seller"),
    }
}

fn check(fx: &Fx, m: &Model) {
    assert_eq!(dump(&fx.db).normalised(), m.normalised());
}

fn w(fx: &Fx, text: &str) -> WriteOutput {
    execute_write(&fx.db, text).unwrap_or_else(|e| panic!("{text}: {e}"))
}

fn werr(fx: &Fx, text: &str) -> GqlError {
    match execute_write(&fx.db, text) {
        Ok(o) => panic!("{text}: expected an error, got {o:?}"),
        Err(e) => e,
    }
}

fn unsupported(fx: &Fx, text: &str) -> String {
    match werr(fx, text) {
        GqlError::Unsupported(m) => m,
        e => panic!("{text}: expected Unsupported, got {e:?}"),
    }
}

fn bind_error(fx: &Fx, text: &str) -> String {
    match werr(fx, text) {
        GqlError::Bind(m) => m,
        e => panic!("{text}: expected Bind, got {e:?}"),
    }
}

/// Names (sorted) of the vertices a read query returns; works for vertices created by the
/// tests (unlike `common::verts`, which only knows the fixture's ids).
fn names(fx: &Fx, text: &str) -> Vec<String> {
    let snap = fx.db.snapshot();
    let vs = match execute(&snap, text).unwrap_or_else(|e| panic!("{text}: {e}")) {
        Output::Vertices(v) => v,
        Output::VertexSets(mut s) if s.len() == 1 => s.remove(0).1,
        o => panic!("{text}: {o:?}"),
    };
    let mut out: Vec<String> = vs
        .into_iter()
        .map(|v| match snap.get_property(v, "name").unwrap() {
            Some(Value::String(n)) => n,
            o => panic!("{o:?}"),
        })
        .collect();
    out.sort();
    out
}

fn st(x: &str) -> Value {
    Value::String(x.into())
}

#[test]
fn model_matches_fixture_before_any_write() {
    let fx = build();
    check(&fx, &Model::fixture());
}

// --------------------------------------------------------------------------------------
// INSERT
// --------------------------------------------------------------------------------------

#[test]
fn insert_vertices_properties_labels_and_edges() {
    let fx = build();
    let mut m = Model::fixture();
    let out = w(
        &fx,
        "INSERT (a:Person {name: 'ivan', age: 31, city: 'Bern'}), (b:Person:Admin {name: 'judy', age: 27}), \
         (a)-[:knows]->(b), (b)<-[:works_at]-(a)",
    );
    m.add(&["Person"], &[("name", st("ivan")), ("age", Value::I64(31)), ("city", st("Bern"))]);
    m.add(&["Person", "Admin"], &[("name", st("judy")), ("age", Value::I64(27))]);
    m.knows.insert((s("ivan"), s("judy")));
    // `(b)<-[:works_at]-(a)` creates a -> b.
    m.works_at.insert((s("ivan"), s("judy")));
    check(&fx, &m);
    assert_eq!(out.counts.vertices_created, 2);
    assert_eq!(out.counts.edges_created, 2);
    assert_eq!(out.counts.properties_set, 5);
    assert_eq!(out.counts.labels_added, 3);
    assert_eq!(out.created_vertices.len(), 2);
    assert!(out.rows.is_none());
    // The new data is queryable through the read language.
    assert_eq!(names(&fx, "MATCH (a:Person)-[:knows]->(x) WHERE a.name = 'ivan' RETURN x").len(), 1);
    assert_eq!(execute(&fx.db.snapshot(), "MATCH (p:Person) RETURN COUNT(p)").unwrap(), Output::Count(10));
    // A repeated structural edge is idempotent and not counted.
    let again = w(&fx, "MATCH (a:Person), (b:Person) WHERE a.name = 'ivan' AND b.name = 'judy' INSERT (a)-[:knows]->(b)");
    assert_eq!(again.counts.edges_created, 0);
    check(&fx, &m);
}

#[test]
fn insert_return_gives_ids_and_values() {
    let fx = build();
    let out = w(&fx, "INSERT (a:Person {name: 'ivan', age: 31}) RETURN a, a.name, a.age, a.city");
    let rows = out.rows.unwrap();
    assert_eq!(rows.columns, ["a", "a.name", "a.age", "a.city"]);
    assert_eq!(rows.rows.len(), 1);
    assert_eq!(rows.rows[0][0], Cell::Vertex(out.created_vertices[0]));
    assert_eq!(rows.rows[0][1], Cell::Value(st("ivan")));
    assert_eq!(rows.rows[0][2], Cell::Value(Value::I64(31)));
    assert_eq!(rows.rows[0][3], Cell::Null);
}

#[test]
fn match_insert_runs_once_per_row_and_binds_references() {
    let fx = build();
    let mut m = Model::fixture();
    // Two Bern people (dave, erin): one note each, copying the name.
    let out = w(&fx, "MATCH (p:Person) WHERE p.city = 'Bern' INSERT (p)-[:knows]->(n:Note {name: p.name}) RETURN n");
    for who in ["dave", "erin"] {
        m.add(&["Note"], &[("name", st(who))]);
    }
    // The dump keys edges by name, and the notes share their person's name: the edge set
    // model is therefore checked through counts and the read language instead.
    assert_eq!(out.counts.vertices_created, 2);
    assert_eq!(out.counts.edges_created, 2);
    assert_eq!(out.rows.as_ref().unwrap().rows.len(), 2);
    let snap = fx.db.snapshot();
    assert_eq!(
        execute(&snap, "MATCH (a:Person)-[:knows]->(n:Note) RETURN COUNT(n)").unwrap(),
        Output::Count(2)
    );
    let mut got = dump(&fx.db);
    got.knows.retain(|(a, b)| KNOWS.contains(&(a.as_str(), b.as_str())));
    m.knows = Model::fixture().knows;
    assert_eq!(got.normalised(), m.normalised());
}

#[test]
fn insert_identified_edges_parallel_and_bound() {
    let fx = build();
    let mut m = Model::fixture();
    let out = w(
        &fx,
        "MATCH (a:Person), (b:Person) WHERE a.name = 'alice' AND b.name = 'bob' \
         INSERT (a)-[e:sent]->(b), (a)-[:sent]->(b) RETURN e",
    );
    *m.sent.get_mut(&(s("alice"), s("bob"))).unwrap() += 2;
    check(&fx, &m);
    assert_eq!(out.counts.edges_created, 2);
    assert_eq!(out.created_edges.len(), 2);
    assert_eq!(out.rows.unwrap().rows[0][0], Cell::Edge(out.created_edges[0]));
    // GQ-21 after the write: four parallel alice -> bob edges, four distinct ids.
    let snap = fx.db.snapshot();
    match execute(&snap, "MATCH (a:Person)-[e:sent]->(b:Person) WHERE a.name = 'alice' AND b.name = 'bob' RETURN e").unwrap()
    {
        Output::Edges(e) => assert_eq!(e.len(), 4),
        o => panic!("{o:?}"),
    }
}

#[test]
fn insert_hyperedge_with_roles() {
    let fx = build();
    let mut m = Model::fixture();
    let out = w(
        &fx,
        "MATCH (a:Person), (b:Person), (c:Person) \
         WHERE a.name = 'heidi' AND b.name = 'frank' AND c.name = 'grace' \
         INSERT =[mm:meeting {organizer: a, attendee: b, attendee: c}]= RETURN mm",
    );
    m.meeting.push((set(["heidi"]), set(["frank", "grace"])));
    check(&fx, &m);
    assert_eq!(out.counts.hyperedges_created, 1);
    assert_eq!(out.created_hyperedges.len(), 1);
    assert_eq!(out.rows.unwrap().rows[0][0], Cell::Edge(out.created_hyperedges[0]));
    // The read side finds it (GQ-style role query).
    assert_eq!(
        names(&fx, "MATCH (a:Person) =[:meeting {organizer: a, attendee: ?}]= WHERE a.name = 'heidi' RETURN a"),
        ["heidi"]
    );
    // A hyperedge over freshly inserted vertices in one statement.
    w(&fx, "INSERT (x:Person {name: 'kim'}), (y:Person {name: 'lou'}), =[:Sale {buyer: x, seller: y}]=");
    m.add(&["Person"], &[("name", st("kim"))]);
    m.add(&["Person"], &[("name", st("lou"))]);
    m.sale.push((set(["kim"]), set(["lou"])));
    check(&fx, &m);
}

// --------------------------------------------------------------------------------------
// SET / REMOVE
// --------------------------------------------------------------------------------------

#[test]
fn set_properties_labels_copy_and_merge_map() {
    let fx = build();
    let mut m = Model::fixture();
    let out = w(&fx, "MATCH (p:Person) WHERE p.city = 'Zurich' SET p.country = 'CH', p.age = 99, p:Swiss:Local");
    for n in ["alice", "bob", "grace"] {
        m.set_prop(n, "country", st("CH"));
        m.set_prop(n, "age", Value::I64(99));
        let mv = m.find(n);
        mv.labels.insert(s("Swiss"));
        mv.labels.insert(s("Local"));
    }
    check(&fx, &m);
    assert_eq!(out.counts.properties_set, 6);
    assert_eq!(out.counts.labels_added, 6);
    // Copy a property from another vertex of the same row, and the `+=` map form.
    w(&fx, "MATCH (a:Person)-[:works_at]->(o:Org) WHERE a.name = 'alice' SET a.employer = o.name, o += {size: 12, kind: 'corp'}");
    m.set_prop("alice", "employer", st("acme"));
    m.set_prop("acme", "size", Value::I64(12));
    m.set_prop("acme", "kind", st("corp"));
    check(&fx, &m);
    // Setting NULL clears (and counts as a removal); setting it again is a no-op.
    let out = w(&fx, "MATCH (p:Person) WHERE p.name = 'alice' SET p.country = NULL");
    m.set_prop("alice", "country", Value::Null);
    assert_eq!((out.counts.properties_removed, out.counts.properties_set), (1, 0));
    check(&fx, &m);
    let out = w(&fx, "MATCH (p:Person) WHERE p.name = 'alice' SET p.country = NULL");
    assert_eq!(out.counts.properties_removed, 0);
    check(&fx, &m);
    // Re-setting an existing label is not counted.
    let out = w(&fx, "MATCH (p:Person) WHERE p.name = 'alice' SET p:Swiss");
    assert_eq!(out.counts.labels_added, 0);
    // Ordered predicates see the new values.
    assert_eq!(names(&fx, "MATCH (p:Person) WHERE p.age >= 99 RETURN p"), ["alice", "bob", "grace"]);
}

#[test]
fn remove_properties_and_labels() {
    let fx = build();
    let mut m = Model::fixture();
    let out = w(&fx, "MATCH (p:Person) WHERE p.city = 'Geneva' REMOVE p.city, p.nothing, p:Person");
    for n in ["frank", "heidi"] {
        m.set_prop(n, "city", Value::Null);
        m.find(n).labels.remove("Person");
    }
    check(&fx, &m);
    assert_eq!(out.counts.properties_removed, 2);
    assert_eq!(out.counts.labels_removed, 2);
    assert_eq!(names(&fx, "MATCH (p:Person) WHERE p.city = 'Geneva' RETURN p"), Vec::<&str>::new());
}

// --------------------------------------------------------------------------------------
// DELETE
// --------------------------------------------------------------------------------------

#[test]
fn delete_identified_edges_by_variable_and_by_pattern() {
    let fx = build();
    let mut m = Model::fixture();
    // GQ-21's two parallel edges, deleted one statement.
    let out = w(
        &fx,
        "MATCH (a:Person)-[e:sent]->(b:Person) WHERE a.name = 'alice' AND b.name = 'bob' DELETE e",
    );
    m.sent.remove(&(s("alice"), s("bob")));
    check(&fx, &m);
    assert_eq!(out.counts.edges_deleted, 2);
    // A reverse-written pattern, and an anonymous endpoint (synthesised internally).
    let out = w(&fx, "MATCH (c:Person)<-[e:sent]-(:Person) WHERE c.name = 'alice' DELETE e");
    m.sent.remove(&(s("carol"), s("alice")));
    check(&fx, &m);
    assert_eq!(out.counts.edges_deleted, 1);
    // By pattern, over an identified relation: every parallel edge between the endpoints.
    w(&fx, "MATCH (a:Person), (b:Person) WHERE a.name = 'bob' AND b.name = 'carol' INSERT (a)-[:sent]->(b)");
    *m.sent.get_mut(&(s("bob"), s("carol"))).unwrap() += 1;
    check(&fx, &m);
    let out = w(&fx, "MATCH (a:Person), (b:Person) WHERE a.name = 'bob' AND b.name = 'carol' DELETE (a)-[:sent]->(b)");
    m.sent.remove(&(s("bob"), s("carol")));
    assert_eq!(out.counts.edges_deleted, 2);
    check(&fx, &m);
}

#[test]
fn delete_structural_edges_by_pattern_forward_and_reverse() {
    let fx = build();
    let mut m = Model::fixture();
    let out = w(&fx, "MATCH (a:Person)-[:knows]->(b) WHERE a.name = 'alice' DELETE (a)-[:knows]->(b)");
    m.knows.remove(&(s("alice"), s("bob")));
    m.knows.remove(&(s("alice"), s("carol")));
    check(&fx, &m);
    assert_eq!(out.counts.edges_deleted, 2);
    let out = w(&fx, "MATCH (a:Person)-[:knows]->(b) WHERE a.name = 'dave' DELETE (b)<-[:knows]-(a)");
    m.knows.remove(&(s("dave"), s("erin")));
    check(&fx, &m);
    assert_eq!(out.counts.edges_deleted, 1);
    // An absent edge deletes nothing.
    let out = w(&fx, "MATCH (a:Person), (b:Person) WHERE a.name = 'alice' AND b.name = 'bob' DELETE (a)-[:knows]->(b)");
    assert_eq!(out.counts.edges_deleted, 0);
    check(&fx, &m);
}

#[test]
fn delete_hyperedges_by_variable() {
    let fx = build();
    let mut m = Model::fixture();
    // Both `Sale` hyperedges between alice and bob (GQ section 3 data).
    let out = w(
        &fx,
        "MATCH (a:Person), (b:Person) =[s:Sale {buyer: a, seller: b}]= WHERE a.name = 'alice' AND b.name = 'bob' DELETE s",
    );
    m.sale.retain(|(b, _)| !b.contains("alice"));
    check(&fx, &m);
    assert_eq!(out.counts.hyperedges_deleted, 1);
    let out = w(&fx, "MATCH (a:Person) =[mt:meeting {organizer: a, attendee: ?}]= WHERE a.name = 'alice' DELETE mt");
    m.meeting.retain(|(o, _)| !o.contains("alice"));
    check(&fx, &m);
    assert_eq!(out.counts.hyperedges_deleted, 2);
}

#[test]
fn detach_delete_cascades_over_every_relation() {
    let fx = build();
    let mut m = Model::fixture();
    let out = w(&fx, "MATCH (p:Person) WHERE p.name = 'bob' DETACH DELETE p");
    m.delete_vertex("bob");
    check(&fx, &m);
    assert_eq!(out.counts.vertices_deleted, 1);
    // bob: knows (alice->bob, bob->carol), works_at, sent (alice->bob x2 pairs counted once, bob->carol).
    assert_eq!(out.counts.edges_deleted, 2 + 1 + 2);
    // meeting 0 attendee, meeting 1 organizer, two Sale roles.
    assert_eq!(out.counts.memberships_removed, 4);
    // The vertex is gone for the read side too.
    assert_eq!(names(&fx, "MATCH (p:Person) WHERE p.name = 'bob' RETURN p"), Vec::<&str>::new());
    // GQ-07 style reach is what the oracle says once bob is out of the graph.
    assert_eq!(names(&fx, "MATCH (a:Person)-[:knows*1..]->(x) WHERE a.name = 'alice' RETURN x"), ["carol", "dave", "erin", "frank", "grace", "heidi"]);
}

#[test]
fn plain_delete_refuses_a_vertex_with_edges_and_commits_nothing() {
    let fx = build();
    let before = Model::fixture();
    let e = werr(&fx, "MATCH (p:Person) WHERE p.name = 'alice' SET p.touched = true DELETE p");
    match e {
        GqlError::Eval(m) => assert!(m.contains("DETACH DELETE"), "{m}"),
        e => panic!("{e:?}"),
    }
    // The SET that ran before the failing DELETE was rolled back with it.
    check(&fx, &before);
    assert!(fx.db.snapshot().columns().iter().all(|c| c != "touched"));
}

#[test]
fn plain_delete_succeeds_once_the_same_statement_removed_the_edges() {
    let fx = build();
    let mut m = Model::fixture();
    w(&fx, "INSERT (x:Tmp {name: 'x'}), (y:Tmp {name: 'y'}), (x)-[:knows]->(y), (x)-[:sent]->(y)");
    m.add(&["Tmp"], &[("name", st("x"))]);
    m.add(&["Tmp"], &[("name", st("y"))]);
    m.knows.insert((s("x"), s("y")));
    m.sent.insert((s("x"), s("y")), 1);
    check(&fx, &m);
    // Plain DELETE of x alone refuses.
    assert!(matches!(werr(&fx, "MATCH (x:Tmp) WHERE x.name = 'x' DELETE x"), GqlError::Eval(_)));
    let out = w(&fx, "MATCH (x:Tmp)-[e:sent]->(y:Tmp) DELETE (x)-[:knows]->(y), e, x, y");
    m.delete_vertex("x");
    m.delete_vertex("y");
    check(&fx, &m);
    assert_eq!((out.counts.vertices_deleted, out.counts.edges_deleted), (2, 2));
    // A vertex without edges deletes plainly.
    w(&fx, "INSERT (z:Tmp {name: 'z'})");
    let out = w(&fx, "MATCH (z:Tmp) DELETE z");
    assert_eq!(out.counts.vertices_deleted, 1);
    check(&fx, &m);
}

#[test]
fn delete_of_an_unmatched_optional_variable_is_skipped() {
    let fx = build();
    let m = Model::fixture();
    // heidi has no outgoing `sent`: the OPTIONAL MATCH leaves e null and nothing is deleted.
    let out = w(
        &fx,
        "MATCH (p:Person) WHERE p.name = 'heidi' OPTIONAL MATCH (p)-[e:sent]->(q:Person) DELETE e",
    );
    assert_eq!(out.counts, Default::default());
    check(&fx, &m);
}

// --------------------------------------------------------------------------------------
// MERGE
// --------------------------------------------------------------------------------------

#[test]
fn merge_node_matches_or_creates() {
    let fx = build();
    let mut m = Model::fixture();
    // Existing: matched, nothing created, bound for RETURN.
    let out = w(&fx, "MERGE (p:Person {name: 'alice'}) RETURN p, p.age");
    assert_eq!(out.counts, Default::default());
    assert_eq!(out.rows.unwrap().rows[0][1], Cell::Value(Value::I64(30)));
    check(&fx, &m);
    // Absent: created once; the second run matches it.
    let out = w(&fx, "MERGE (t:Topic {name: 'sets'}) SET t.rank = 1 RETURN t");
    m.add(&["Topic"], &[("name", st("sets")), ("rank", Value::I64(1))]);
    assert_eq!(out.counts.vertices_created, 1);
    check(&fx, &m);
    let out = w(&fx, "MERGE (t:Topic {name: 'sets'})");
    assert_eq!(out.counts.vertices_created, 0);
    check(&fx, &m);
    // Per row, with a statement-local view: both rows ask for the same key, one creation.
    let out = w(&fx, "MATCH (p:Person) WHERE p.city = 'Bern' MERGE (t:Topic {name: 'bernese'}) INSERT (p)-[:knows]->(t)");
    m.add(&["Topic"], &[("name", st("bernese"))]);
    m.knows.insert((s("dave"), s("bernese")));
    m.knows.insert((s("erin"), s("bernese")));
    assert_eq!(out.counts.vertices_created, 1);
    assert_eq!(out.counts.edges_created, 2);
    check(&fx, &m);
}

#[test]
fn merge_edge_between_bound_variables_is_idempotent() {
    let fx = build();
    let mut m = Model::fixture();
    let text = "MATCH (a:Person), (b:Person) WHERE a.name = 'alice' AND b.name = 'heidi' MERGE (a)-[:knows]->(b)";
    let out = w(&fx, text);
    m.knows.insert((s("alice"), s("heidi")));
    assert_eq!(out.counts.edges_created, 1);
    check(&fx, &m);
    assert_eq!(w(&fx, text).counts.edges_created, 0);
    // Identified relation, no variable: guarded by has_edge, so existing alice -> bob is kept.
    let out = w(
        &fx,
        "MATCH (a:Person), (b:Person) WHERE a.name = 'alice' AND b.name = 'bob' MERGE (a)-[:sent]->(b)",
    );
    assert_eq!(out.counts.edges_created, 0);
    check(&fx, &m);
}

// --------------------------------------------------------------------------------------
// Golden reads after write + undo
// --------------------------------------------------------------------------------------

#[test]
fn golden_answers_are_unchanged_after_a_write_and_its_undo() {
    let fx = build();
    let o = Oracle;
    w(
        &fx,
        "INSERT (x:Person {name: 'ivan', age: 31, city: 'Zurich'}), (y:Person {name: 'judy'}), (x)-[:knows]->(y), (y)-[:knows]->(x)",
    );
    // While present, the read side sees them (GQ-04 style predicate).
    assert_eq!(names(&fx, "MATCH (p:Person) WHERE p.city = 'Zurich' RETURN p").len(), 4);
    w(&fx, "MATCH (p:Person) WHERE p.name = 'ivan' DETACH DELETE p");
    w(&fx, "MATCH (p:Person) WHERE p.name = 'judy' DELETE p");
    check(&fx, &Model::fixture());
    // GQ-01..13 answers, against the literal documented values and the independent oracle.
    assert_eq!(names(&fx, "MATCH (p:Person) RETURN p"), o.persons(|_| true));
    assert_eq!(names(&fx, "MATCH (p:Person) WHERE p.city = 'Zurich' RETURN p"), ["alice", "bob", "grace"]);
    let got = names(&fx, "MATCH (a:Person)-[:knows*1..2]->(x) WHERE a.name = 'alice' RETURN x");
    assert_eq!(got, ["bob", "carol", "dave"]);
    assert_eq!(got, o.reach(&["alice"], &["knows"], 1, Some(2), false));
    let got = names(&fx, "MATCH (a:Person)-[:knows*1..]->(x) WHERE a.name = 'alice' RETURN x");
    assert_eq!(got, o.reach(&["alice"], &["knows"], 1, None, false));
    assert_eq!(
        execute(
            &fx.db.snapshot(),
            "MATCH (a:Person)-[e:sent]->(b:Person) WHERE a.name = 'alice' AND b.name = 'bob' RETURN COUNT(e)"
        )
        .unwrap(),
        Output::Count(2)
    );
    assert_eq!(
        names(&fx, "MATCH (a:Person), (b:Person) =[:Sale {buyer: a, seller: b}]= WHERE b.name = 'bob' RETURN a"),
        ["alice"]
    );
}

// --------------------------------------------------------------------------------------
// Errors: what is refused, and why
// --------------------------------------------------------------------------------------

#[test]
fn static_errors_refuse_before_mutating() {
    let fx = build();
    let before = Model::fixture();
    // Schema is never created implicitly.
    match werr(&fx, "INSERT (a:Person {name: 'q'}), (a)-[:nosuch]->(a)") {
        GqlError::Engine(Error::UnknownName(n)) => assert_eq!(n, "nosuch"),
        e => panic!("{e:?}"),
    }
    match werr(&fx, "MATCH (a:Person) INSERT =[:NoSuchHyper {r: a}]=") {
        GqlError::Engine(Error::UnknownName(n)) => assert_eq!(n, "NoSuchHyper"),
        e => panic!("{e:?}"),
    }
    // Wrong kinds: a hyper-relation used as a binary one and vice versa, an edge variable
    // on a structural relation.
    assert!(matches!(werr(&fx, "INSERT (a)-[:meeting]->(b)"), GqlError::Engine(Error::WrongRelationKind { .. })));
    assert!(matches!(
        werr(&fx, "MATCH (a:Person) INSERT =[:knows {r: a}]="),
        GqlError::Engine(Error::WrongRelationKind { .. })
    ));
    assert!(matches!(
        werr(&fx, "INSERT (a)-[e:knows]->(b)"),
        GqlError::Engine(Error::WrongRelationKind { expected: "identified", .. })
    ));
    assert!(bind_error(&fx, "MATCH (a:Person) INSERT =[:Sale {buyer: a, bidder: a}]=").contains("no role `bidder`"));
    // Variables.
    assert!(bind_error(&fx, "MATCH (a:Person) SET b.x = 1").contains("unbound variable `b`"));
    assert!(bind_error(&fx, "MATCH (a:Person) INSERT (a:Person {name: 'x'})").contains("already bound"));
    assert!(bind_error(&fx, "MATCH (a:Person) WHERE a.name = 'alice' DETACH DELETE a SET a.x = 1")
        .contains("deleted by an earlier clause"));
    assert!(bind_error(&fx, "MATCH (a:Person) WHERE a.name = 'alice' DETACH DELETE a RETURN a").contains("deleted"));
    assert!(bind_error(&fx, "MATCH (a:Person)-[e:sent]->(b) INSERT (c)-[e:sent]->(b)").contains("already bound"));
    assert!(bind_error(&fx, "MATCH (a:Person)-[e:sent]->(b) DELETE (a)-[:sent]->(e)").contains("is an edge"));
    assert!(bind_error(&fx, "MATCH (a:Person) WHERE a.name = 'alice' MERGE (a:Person {name: 'x'})").contains("already bound"));
    assert!(bind_error(&fx, "MERGE (t:Topic {name: null})").contains("null"));
    // The MATCH binds nothing to write through.
    assert!(bind_error(&fx, "MATCH (:Person) INSERT (:Log)").contains("binds no variable"));
    // Nothing above changed anything.
    check(&fx, &before);
}

#[test]
fn unsupported_constructs_are_explicit() {
    let fx = build();
    assert!(unsupported(&fx, "MATCH (a:Person) SET a = {x: 1}").contains("replace every property"));
    assert!(unsupported(&fx, "MERGE (t:Topic {name: 'x'}) ON CREATE SET t.n = 1").contains("ON CREATE"));
    assert!(unsupported(&fx, "MERGE (t:Topic {name: 'x'}), (u:Topic {name: 'y'})").contains("exactly one pattern"));
    assert!(unsupported(&fx, "MATCH (a:Person), (b:Person) MERGE (a)-[:knows]->(b)-[:knows]->(a)")
        .contains("longer than one hop"));
    assert!(unsupported(&fx, "MATCH (a:Person), (b:Person) MERGE (a)-[e:sent]->(b)").contains("edge variable"));
    assert!(unsupported(&fx, "MATCH (a:Person) MERGE =[:Sale {buyer: a, seller: a}]=").contains("hyperedge"));
    assert!(unsupported(&fx, "MERGE (v)").contains("every vertex"));
    assert!(unsupported(&fx, "MATCH (a:Person)-[e:sent]->(b) SET e.weight = 1").contains("vertices only"));
    assert!(unsupported(&fx, "MATCH (a:Person)-[e:sent]->(b) SET e:Hot").contains("vertices only"));
    assert!(unsupported(&fx, "INSERT (a)-[:knows|works_at]->(b)").contains("exactly one relation"));
    assert!(unsupported(&fx, "INSERT (a)-[:knows*2]->(b)").contains("exactly one relation"));
    assert!(unsupported(&fx, "INSERT (a)-[:knows]-(b)").contains("undirected"));
    assert!(unsupported(&fx, "INSERT (a)-[:sent {w: 1}]->(b)").contains("no properties"));
    assert!(unsupported(&fx, "MATCH (a:Person) INSERT =[:Sale {buyer: a, seller: ?}]=").contains("unbound role"));
    assert!(unsupported(&fx, "MATCH (a:Person) INSERT (b:Person {name: 'x'}) RETURN COUNT(b)").contains("aggregates"));
    assert!(unsupported(&fx, "MATCH (a:Person) =[mt:meeting {organizer: a, attendee: ?}]= SET mt.x = 1")
        .contains("vertices only"));
    assert!(unsupported(
        &fx,
        "MATCH (a:Person) =[mt:meeting {organizer: a, attendee: ?}]= INSERT (:X) RETURN mt.organizer"
    )
    .contains("only vertices have properties"));
}

#[test]
fn hyperedge_constraint_with_independent_sets_is_refused_as_rows() {
    let fx = build();
    // `b` ranges over four attendees: pairing them with `a` would invent rows.
    let m = unsupported(
        &fx,
        "MATCH (a:Person), (b:Person) =[:meeting {organizer: a, attendee: b}]= WHERE a.name = 'alice' \
         INSERT (a)-[:knows]->(b)",
    );
    assert!(m.contains("independent vertex sets"), "{m}");
    // With one vertex per variable the combination is exactly the match, so it is a row.
    let fx = build();
    let mut model = Model::fixture();
    let out = w(
        &fx,
        "MATCH (a:Person), (b:Person) =[:meeting {organizer: a, attendee: b}]= \
         WHERE a.name = 'alice' AND b.name = 'dave' INSERT (a)-[:knows]->(b)",
    );
    model.knows.insert((s("alice"), s("dave")));
    assert_eq!(out.counts.edges_created, 1);
    check(&fx, &model);
}

#[test]
fn syntax_errors_carry_positions_and_hints() {
    let fx = build();
    match werr(&fx, "MATCH (p:Person) RETURN p") {
        GqlError::Syntax { message, .. } => {
            assert!(message.contains("write clause") && message.contains("execute"), "{message}")
        }
        e => panic!("{e:?}"),
    }
    assert!(matches!(werr(&fx, "INSERT"), GqlError::Syntax { .. }));
    assert!(matches!(werr(&fx, "INSERT (a:Person {name: })"), GqlError::Syntax { .. }));
    assert!(matches!(werr(&fx, "MATCH (a) SET a.x"), GqlError::Syntax { .. }));
    assert!(matches!(werr(&fx, "MATCH (a) DETACH a"), GqlError::Syntax { .. }));
    match werr(&fx, "INSERT (a:Person) garbage") {
        GqlError::Syntax { pos, .. } => assert_eq!(pos, 18),
        e => panic!("{e:?}"),
    }
    assert!(matches!(werr(&fx, "MATCH (a) WHERE a.x > SET a.y = 1"), GqlError::Syntax { .. }));
    // A write keyword used as a property name is not mistaken for a clause.
    let fx2 = build();
    w(&fx2, "MATCH (p:Person) WHERE p.name = 'alice' SET p.set = 1, p.delete = 2");
    assert_eq!(names(&fx2, "MATCH (p:Person) WHERE p.set = 1 RETURN p"), ["alice"]);
}

fn temp_dir(tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir()
        .join(format!("nodus-gql-write-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn read_only_database_refuses_writes_with_an_error() {
    let dir = temp_dir("ro");
    {
        let db = Database::open(&dir).unwrap();
        db.commit(|t| t.declare_relation("r")).unwrap();
    }
    let ro = Database::open_read_only(&dir).unwrap();
    assert!(matches!(execute_write(&ro, "INSERT (a:X)"), Err(GqlError::Engine(Error::ReadOnly))));
    let _ = std::fs::remove_dir_all(&dir);
}

// --------------------------------------------------------------------------------------
// Atomicity, explicit transactions, durability
// --------------------------------------------------------------------------------------

#[test]
fn run_time_failure_mid_statement_rolls_everything_back() {
    let fx = build();
    let before = Model::fixture();
    // heidi has no outgoing `sent`: the OPTIONAL MATCH leaves `q` null, so the INSERT of the
    // edge fails at run time, after the clause already created `x` and set a new column.
    let e = werr(
        &fx,
        "MATCH (p:Person) WHERE p.name = 'heidi' OPTIONAL MATCH (p)-[:sent]->(q:Person) \
         INSERT (x:Tmp {name: 't', flag: true}), (p)-[:knows]->(q)",
    );
    match e {
        GqlError::Eval(m) => assert!(m.contains("`q` is null"), "{m}"),
        e => panic!("{e:?}"),
    }
    check(&fx, &before);
    assert!(fx.db.snapshot().columns().iter().all(|c| c != "flag"));
}

#[test]
fn failed_statement_leaves_the_database_writable_and_unchanged() {
    let fx = build();
    let epoch = fx.db.snapshot().epoch();
    assert!(execute_write(&fx.db, "INSERT (a:P {name: 'q'}), (a)-[:nosuch]->(a)").is_err());
    assert_eq!(fx.db.snapshot().epoch(), epoch, "no commit happened");
    // The writer slot was released.
    assert_eq!(w(&fx, "INSERT (a:P {name: 'q'})").counts.vertices_created, 1);
}

#[test]
fn explicit_transaction_shares_state_and_commits_once() {
    let fx = build();
    let mut m = Model::fixture();
    let epoch = fx.db.snapshot().epoch();
    let mut txn = fx.db.write();
    execute_write_in(&fx.db, &mut txn, "INSERT (a:Person {name: 'ivan', age: 31})").unwrap();
    // Direct facade calls and GQL statements interleave in one transaction.
    let v = txn.add_vertex().unwrap();
    txn.set_label(v, "Person").unwrap();
    txn.set_property(v, "name", st("judy")).unwrap();
    // The MATCH of a later statement reads the committed snapshot: it does not see ivan yet.
    let out =
        execute_write_in(&fx.db, &mut txn, "MATCH (p:Person) WHERE p.name = 'ivan' SET p.seen = true").unwrap();
    assert_eq!(out.counts, Default::default());
    execute_write_in(&fx.db, &mut txn, "MATCH (p:Person) WHERE p.name = 'alice' SET p.age = 31").unwrap();
    assert_eq!(fx.db.snapshot().epoch(), epoch, "nothing is visible before commit");
    txn.commit().unwrap();
    m.add(&["Person"], &[("name", st("ivan")), ("age", Value::I64(31))]);
    m.add(&["Person"], &[("name", st("judy"))]);
    m.set_prop("alice", "age", Value::I64(31));
    check(&fx, &m);
}

#[test]
fn explicit_transaction_error_then_abort_commits_nothing() {
    let fx = build();
    let before = Model::fixture();
    let mut txn = fx.db.write();
    execute_write_in(&fx.db, &mut txn, "INSERT (a:Person {name: 'ivan'})").unwrap();
    let err = execute_write_in(&fx.db, &mut txn, "MATCH (p:Person) WHERE p.name = 'bob' DELETE p").unwrap_err();
    assert!(matches!(err, GqlError::Eval(_)));
    txn.abort();
    check(&fx, &before);
}

#[test]
fn durable_database_commits_and_survives_reopen() {
    let dir = temp_dir("durable");
    {
        let db = Database::open(&dir).unwrap();
        db.commit(|t| {
            t.declare_relation("knows")?;
            t.declare_identified_relation("sent")?;
            t.declare_hyper_relation("meeting", &["organizer", "attendee"])
        })
        .unwrap();
        let out = execute_write(
            &db,
            "INSERT (a:Person {name: 'ivan', age: 31}), (b:Person {name: 'judy'}), (c:Person {name: 'kim'}), \
             (a)-[:knows]->(b), (a)-[:sent]->(b), =[:meeting {organizer: a, attendee: b, attendee: c}]=",
        )
        .unwrap();
        assert_eq!(out.counts.vertices_created, 3);
        execute_write(&db, "MATCH (p:Person) WHERE p.name = 'kim' SET p.age = 5, p:Child").unwrap();
        // A failing statement is not logged either.
        assert!(execute_write(&db, "MATCH (p:Person) WHERE p.name = 'ivan' DELETE p").is_err());
        execute_write(&db, "MATCH (p:Person) WHERE p.name = 'judy' DETACH DELETE p").unwrap();
    }
    let db = Database::open(&dir).unwrap();
    let snap = db.snapshot();
    let names = |t: &str| {
        let v = match execute(&snap, t).unwrap() {
            Output::Vertices(v) => v,
            Output::VertexSets(mut s) if s.len() == 1 => s.remove(0).1,
            o => panic!("{o:?}"),
        };
        let mut n: Vec<String> = v
            .into_iter()
            .map(|x| match snap.get_property(x, "name").unwrap() {
                Some(Value::String(s)) => s,
                o => panic!("{o:?}"),
            })
            .collect();
        n.sort();
        n
    };
    assert_eq!(names("MATCH (p:Person) RETURN p"), ["ivan", "kim"]);
    assert_eq!(names("MATCH (p:Child) RETURN p"), ["kim"]);
    assert_eq!(names("MATCH (a:Person)-[:knows]->(x) RETURN x"), Vec::<String>::new());
    assert_eq!(names("MATCH (a:Person) =[:meeting {organizer: a, attendee: ?}]= RETURN a"), ["ivan"]);
    drop(snap);
    // And the reopened database accepts further writes.
    execute_write(&db, "MATCH (p:Person) WHERE p.name = 'ivan' SET p.age = 32").unwrap();
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
