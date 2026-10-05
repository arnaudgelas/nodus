//! Path modes and path values: WALK / TRAIL / ACYCLIC / SIMPLE, ANY / ALL SHORTEST, ANY k,
//! SHORTEST k, path variables, `length` / `nodes` / `edges`, budgets, and every refusal.
//!
//! Every positive answer is checked against the naive exhaustive enumerator of
//! `common::paths_oracle` (no code shared with the evaluator) and, where the golden fixture has
//! the answer, against the literal.

mod common;
use std::collections::BTreeSet;

use common::paths_oracle::*;
use common::{build, Fx};
use nodus::{Database, EdgeId, Value, VertexId};
use nodus_gql::{compile, execute, Cell, GqlError, Output, Path, PathBudget};

// ------------------------------------------------------------------ a small cyclic graph

/// Six vertices `v0..v5` (`v0..v3` labelled `A`, `v4..v5` labelled `B`, `w = 10 * index`).
/// `e`: 0>1 1>2 2>0 2>3 3>4 1>3 4>5 5>3. `f`: 0>4 4>0 3>3. `m` (identified): 0>1 twice, 1>2, 2>0.
struct G {
    db: Database,
    ids: Vec<VertexId>,
    m: Vec<EdgeId>,
}

const E: [(usize, usize); 8] = [(0, 1), (1, 2), (2, 0), (2, 3), (3, 4), (1, 3), (4, 5), (5, 3)];
const F: [(usize, usize); 3] = [(0, 4), (4, 0), (3, 3)];
const M: [(usize, usize); 4] = [(0, 1), (0, 1), (1, 2), (2, 0)];

fn graph() -> G {
    let db = Database::open_in_memory();
    let (mut ids, mut m) = (Vec::new(), Vec::new());
    {
        let mut t = db.write();
        t.declare_relation("e").unwrap();
        t.declare_relation("f").unwrap();
        t.declare_identified_relation("m").unwrap();
        for i in 0..6 {
            let v = t.add_vertex().unwrap();
            t.set_label(v, if i < 4 { "A" } else { "B" }).unwrap();
            t.set_property(v, "name", Value::String(format!("v{i}"))).unwrap();
            t.set_property(v, "w", Value::I64(10 * i as i64)).unwrap();
            ids.push(v);
        }
        for (s, d) in E {
            t.add_edge("e", ids[s], ids[d]).unwrap();
        }
        for (s, d) in F {
            t.add_edge("f", ids[s], ids[d]).unwrap();
        }
        for (s, d) in M {
            m.push(t.add_identified_edge("m", ids[s], ids[d]).unwrap());
        }
        t.commit().unwrap();
    }
    assert!(ids.windows(2).all(|w| w[0] < w[1]) && m.windows(2).all(|w| w[0] < w[1]), "ids ascend with creation");
    G { db, ids, m }
}

fn graph_model() -> Graph {
    let mut edges = Vec::new();
    edges.extend(E.iter().map(|&(s, d)| ("e", s, d, None)));
    edges.extend(F.iter().map(|&(s, d)| ("f", s, d, None)));
    edges.extend(M.iter().enumerate().map(|(i, &(s, d))| ("m", s, d, Some(i))));
    Graph { n: 6, edges }
}

impl G {
    fn idx(&self, v: VertexId) -> usize {
        self.ids.iter().position(|x| *x == v).unwrap()
    }
    fn path_str(&self, p: &Path) -> String {
        let vs: Vec<usize> = p.vertices.iter().map(|v| self.idx(*v)).collect();
        let es: Vec<OEdge> = p
            .edges
            .iter()
            .map(|e| OEdge {
                rel: Box::leak(e.relation.clone().into_boxed_str()),
                src: self.idx(e.src),
                dst: self.idx(e.dst),
                id: e.id.map(|i| self.m.iter().position(|x| *x == i).expect("an m edge")),
                fwd: e.forward,
            })
            .collect();
        show_path(&vs, &es)
    }
    fn rows(&self, q: &str) -> Vec<Vec<Cell>> {
        let snap = self.db.snapshot();
        match execute(&snap, q).unwrap_or_else(|e| panic!("{q}: {e}")) {
            Output::Table { rows, .. } => rows,
            other => panic!("{q}: expected a table, got {other:?}"),
        }
    }
    fn paths(&self, q: &str) -> Vec<String> {
        self.rows(q)
            .iter()
            .map(|r| match &r[0] {
                Cell::Path(p) => self.path_str(p),
                other => panic!("{q}: expected a path, got {other:?}"),
            })
            .collect()
    }
    fn err(&self, q: &str) -> GqlError {
        match compile(q) {
            Err(e) => e,
            Ok(c) => match c.run(&self.db.snapshot()) {
                Err(e) => e,
                Ok(o) => panic!("{q}: expected an error, got {o:?}"),
            },
        }
    }
}

fn seg(rels: &[&'static str], fwd: bool, lo: usize, hi: Option<usize>) -> OSeg {
    OSeg { rels: rels.to_vec(), fwd, lo, hi }
}

fn spec(segs: Vec<OSeg>, restrictor: Restr, selector: Sel, max_len: usize) -> Spec<'static> {
    let n = segs.len() + 1;
    Spec { segs, node_ok: (0..n).map(|_| Box::new(|_| true) as Box<dyn Fn(usize) -> bool>).collect(), restrictor, selector, max_len }
}

/// The query's paths equal the oracle's, in the documented canonical order.
fn same(g: &G, q: &str, s: &Spec<'_>) -> usize {
    let got = g.paths(q);
    let want: Vec<String> = graph_model().paths(s).iter().map(OPath::show).collect();
    assert!(!want.is_empty(), "{q}: a vacuous check");
    assert_eq!(got, want, "{q}");
    got.len()
}

// ------------------------------------------------------------------------ restrictors

#[test]
fn walk_bounded_hops_repeat_vertices_and_edges() {
    let g = graph();
    let n = same(&g, "MATCH p = (a)-[:e*1..3]->(b) RETURN p", &spec(vec![seg(&["e"], true, 1, Some(3))], Restr::Walk, Sel::All, 3));
    assert!(n > 8, "more walks than edges: cycles are walked");
    same(&g, "MATCH p = WALK (a)-[:e*2]->(b) RETURN p", &spec(vec![seg(&["e"], true, 2, Some(2))], Restr::Walk, Sel::All, 2));
    same(&g, "MATCH p = (a)-[:e]->(b) RETURN p", &spec(vec![seg(&["e"], true, 1, Some(1))], Restr::Walk, Sel::All, 1));
    same(&g, "MATCH p = (a)-[:e*..2]->(b) RETURN p", &spec(vec![seg(&["e"], true, 1, Some(2))], Restr::Walk, Sel::All, 2));
    // The 3-cycle 0>1>2>0 is a walk of length 3 from v0 back to v0.
    let walks = g.paths("MATCH p = (a)-[:e*3]->(b) WHERE a.name = 'v0' AND b.name = 'v0' RETURN p");
    assert_eq!(walks.len(), 1);
}

#[test]
fn trail_acyclic_simple_unbounded() {
    let g = graph();
    let trail = same(&g, "MATCH p = TRAIL (a)-[:e*]->(b) RETURN p", &spec(vec![seg(&["e"], true, 1, None)], Restr::Trail, Sel::All, 8));
    let acyc = same(&g, "MATCH p = ACYCLIC (a)-[:e*]->(b) RETURN p", &spec(vec![seg(&["e"], true, 1, None)], Restr::Acyclic, Sel::All, 5));
    let simple = same(&g, "MATCH p = SIMPLE (a)-[:e*]->(b) RETURN p", &spec(vec![seg(&["e"], true, 1, None)], Restr::Simple, Sel::All, 6));
    assert!(acyc < simple && simple <= trail, "acyclic {acyc} < simple {simple} <= trail {trail}");
    // SIMPLE admits exactly the closed cycles ACYCLIC refuses.
    let closed = g.paths("MATCH p = SIMPLE (a)-[:e*]->(b) WHERE a.name = 'v0' AND b.name = 'v0' RETURN p");
    assert_eq!(closed.len(), 1, "only 0>1>2>0");
    assert!(g.paths("MATCH p = ACYCLIC (a)-[:e*]->(b) WHERE a.name = 'v0' AND b.name = 'v0' RETURN p").is_empty());
}

#[test]
fn trail_forbids_reusing_an_edge_in_either_direction() {
    let g = graph();
    let q = |mode: &str| format!("MATCH p = {mode} (a)-[:e]->(b)<-[:e]-(c) RETURN p");
    let segs = || vec![seg(&["e"], true, 1, Some(1)), seg(&["e"], false, 1, Some(1))];
    let walk = same(&g, &q("WALK"), &spec(segs(), Restr::Walk, Sel::All, 2));
    let trail = same(&g, &q("TRAIL"), &spec(segs(), Restr::Trail, Sel::All, 2));
    let acyc = same(&g, &q("ACYCLIC"), &spec(segs(), Restr::Acyclic, Sel::All, 2));
    assert_eq!(walk - trail, E.len(), "each edge forwards then backwards is a walk, not a trail");
    assert_eq!(acyc, trail, "in-neighbour pairs: distinct edges into one vertex have distinct sources");
}

// ------------------------------------------------------------------------ selectors

#[test]
fn shortest_selectors_on_walks() {
    let g = graph();
    let one = || vec![seg(&["e"], true, 1, None)];
    same(&g, "MATCH p = ANY SHORTEST (a)-[:e*]->(b) RETURN p", &spec(one(), Restr::Walk, Sel::AnyShortest, 6));
    same(&g, "MATCH p = ALL SHORTEST (a)-[:e*]->(b) RETURN p", &spec(one(), Restr::Walk, Sel::AllShortest, 6));
    same(&g, "MATCH p = SHORTEST 3 (a)-[:e*]->(b) RETURN p", &spec(one(), Restr::Walk, Sel::Shortest(3), 12));
    same(&g, "MATCH p = SHORTEST 1 (a)-[:e*]->(b) RETURN p", &spec(one(), Restr::Walk, Sel::Shortest(1), 6));
    same(&g, "MATCH p = ANY 2 (a)-[:e*]->(b) RETURN p", &spec(one(), Restr::Walk, Sel::Any(2), 9));
    // Several relations, both directions.
    let ef = || vec![seg(&["e", "f"], true, 1, None)];
    same(&g, "MATCH p = ANY SHORTEST (a)-[:e|f*]->(b) RETURN p", &spec(ef(), Restr::Walk, Sel::AnyShortest, 6));
    same(&g, "MATCH p = ALL SHORTEST (a)-[:e|f*]->(b) RETURN p", &spec(ef(), Restr::Walk, Sel::AllShortest, 6));
    // v2 -> v4 has two shortest walks of length 2 (2>3>4 over e, 2>0>4 over e then f).
    let ends = "WHERE a.name = 'v2' AND b.name = 'v4'";
    assert_eq!(g.paths(&format!("MATCH p = ALL SHORTEST (a)-[:e|f*]->(b) {ends} RETURN p")).len(), 2);
    assert_eq!(g.paths(&format!("MATCH p = ANY SHORTEST (a)-[:e|f*]->(b) {ends} RETURN p")).len(), 1);
    same(&g, "MATCH p = SHORTEST 2 (a)<-[:e*]-(b) RETURN p", &spec(vec![seg(&["e"], false, 1, None)], Restr::Walk, Sel::Shortest(2), 10));
}

#[test]
fn selectors_compose_with_restrictors() {
    let g = graph();
    let one = || vec![seg(&["e"], true, 1, None)];
    for (mode, r, sel, max) in [
        ("ANY SHORTEST TRAIL", Restr::Trail, Sel::AnyShortest, 8),
        ("ALL SHORTEST ACYCLIC", Restr::Acyclic, Sel::AllShortest, 5),
        ("SHORTEST 2 SIMPLE", Restr::Simple, Sel::Shortest(2), 6),
        ("ANY 2 TRAIL", Restr::Trail, Sel::Any(2), 8),
        ("ALL SHORTEST TRAIL", Restr::Trail, Sel::AllShortest, 8),
    ] {
        same(&g, &format!("MATCH p = {mode} (a)-[:e*]->(b) RETURN p"), &spec(one(), r, sel, max));
    }
    // A shortest *trail* can be longer than the shortest walk: v0 to v0 is the 3-cycle either
    // way, but with the cycle removed from the walk's reach the two differ elsewhere; check the
    // concrete case v3 -> v3 over e: the walk and the trail are both the 3-cycle 3>4>5>3.
    let q = "MATCH p = ANY SHORTEST TRAIL (a)-[:e*]->(b) WHERE a.name = 'v3' AND b.name = 'v3' RETURN p, length(p)";
    let rows = g.rows(q);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][1], Cell::Value(Value::I64(3)));
}

#[test]
fn identified_relation_parallel_edges_are_distinct_paths() {
    let g = graph();
    let one = |lo, hi| vec![seg(&["m"], true, lo, hi)];
    let n = same(&g, "MATCH p = (a)-[:m*1..2]->(b) RETURN p", &spec(one(1, Some(2)), Restr::Walk, Sel::All, 2));
    assert!(n >= 6);
    // 0>1 appears twice, once per parallel edge id.
    let ab = g.paths("MATCH p = (a)-[:m]->(b) WHERE a.name = 'v0' AND b.name = 'v1' RETURN p");
    assert_eq!(ab.len(), 2);
    assert_ne!(ab[0], ab[1]);
    same(&g, "MATCH p = TRAIL (a)-[:m*]->(b) RETURN p", &spec(one(1, None), Restr::Trail, Sel::All, 4));
    same(&g, "MATCH p = ACYCLIC (a)-[:m*]->(b) RETURN p", &spec(one(1, None), Restr::Acyclic, Sel::All, 3));
    // ANY SHORTEST breaks the tie between the parallel edges by the smaller edge id.
    let any = g.paths("MATCH p = ANY SHORTEST (a)-[:m*]->(b) WHERE a.name = 'v0' AND b.name = 'v1' RETURN p");
    assert_eq!(any, vec![ab[0].clone()]);
    same(&g, "MATCH p = ALL SHORTEST (a)-[:m*]->(b) RETURN p", &spec(one(1, None), Restr::Walk, Sel::AllShortest, 6));
}

// -------------------------------------------------------------- composed patterns, bindings

#[test]
fn mixed_hops_labels_and_predicates() {
    let g = graph();
    let q = "MATCH p = (a:A)-[:e]->(b:A)-[:e*1..2]->(c:B)<-[:f]-(d) WHERE a.w < 30 RETURN p";
    let s = Spec {
        segs: vec![seg(&["e"], true, 1, Some(1)), seg(&["e"], true, 1, Some(2)), seg(&["f"], false, 1, Some(1))],
        node_ok: vec![
            Box::new(|v| v < 3),
            Box::new(|v| v < 4),
            Box::new(|v| v >= 4),
            Box::new(|_| true),
        ],
        restrictor: Restr::Walk,
        selector: Sel::All,
        max_len: 4,
    };
    let n = same(&g, q, &s);
    assert!(n >= 2);
    // A label that excludes everything yields no rows, not an error.
    assert!(g.rows("MATCH p = (a:B)-[:e]->(b:B)-[:e]->(c:B)-[:e]->(d:B)-[:e]->(e:B) RETURN p").is_empty());
    // IS NOT NULL / <> predicates travel through the engine filter.
    assert!(!g.rows("MATCH p = (a)-[:e]->(b) WHERE b.w <> 10 AND a.name IS NOT NULL RETURN p").is_empty());
}

#[test]
fn several_decompositions_yield_one_row_per_binding() {
    let g = graph();
    let q = "MATCH p = (a)-[:e*1..2]->(b)-[:e*1..2]->(c) RETURN p, b, c";
    let want_paths = graph_model().paths(&spec(
        vec![seg(&["e"], true, 1, Some(2)), seg(&["e"], true, 1, Some(2))],
        Restr::Walk,
        Sel::All,
        4,
    ));
    let mut want: BTreeSet<String> = BTreeSet::new();
    for p in &want_paths {
        for sp in &p.splits {
            want.insert(format!("{} b={} c={}", p.show(), p.vertices[sp[1]], p.vertices[sp[2]]));
        }
    }
    let got: BTreeSet<String> = g
        .rows(q)
        .iter()
        .map(|r| {
            let (Cell::Path(p), Cell::Vertex(b), Cell::Vertex(c)) = (&r[0], &r[1], &r[2]) else { panic!() };
            format!("{} b={} c={}", g.path_str(p), g.idx(*b), g.idx(*c))
        })
        .collect();
    assert_eq!(got, want);
    assert!(want_paths.iter().any(|p| p.splits.len() > 1), "a path with two decompositions is exercised");
    // Projection de-duplicates: (a, c) pairs only once.
    let pairs = g.rows("MATCH p = (a)-[:e*1..2]->(b)-[:e*1..2]->(c) RETURN a, c");
    let distinct: BTreeSet<(usize, usize)> = want_paths.iter().map(|p| (p.vertices[0], *p.vertices.last().unwrap())).collect();
    assert_eq!(pairs.len(), distinct.len());
}

#[test]
fn zero_length_hops() {
    let g = graph();
    let n = same(&g, "MATCH p = (a)-[:e*0..2]->(b) RETURN p", &spec(vec![seg(&["e"], true, 0, Some(2))], Restr::Walk, Sel::All, 2));
    assert!(g.paths("MATCH p = (a)-[:e*0..2]->(b) RETURN p").iter().take(6).all(|s| s.contains("[")) && n > 6);
    same(&g, "MATCH p = ANY SHORTEST (a)-[:e*0..]->(b) RETURN p", &spec(vec![seg(&["e"], true, 0, None)], Restr::Walk, Sel::AnyShortest, 6));
    let rows = g.rows("MATCH p = (a)-[:e*0]->(b) RETURN length(p)");
    assert_eq!(rows.len(), 1, "every zero-length path has length 0");
    assert_eq!(rows[0][0], Cell::Value(Value::I64(0)));
}

// ------------------------------------------------------------------- path values

#[test]
fn path_functions_and_projections() {
    let g = graph();
    let q = "MATCH p = ANY SHORTEST (a)-[:e*]->(b) WHERE a.name = 'v0' AND b.name = 'v5' \
             RETURN p, length(p), nodes(p), edges(p), a, b.name, a.w";
    let rows = g.rows(q);
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    let Cell::Path(p) = &r[0] else { panic!() };
    // Shortest 0 -> 5 over e: 0>1>3>4>5.
    let want = graph_model().paths(&Spec {
        node_ok: vec![Box::new(|v| v == 0), Box::new(|v| v == 5)],
        ..spec(vec![seg(&["e"], true, 1, None)], Restr::Walk, Sel::AnyShortest, 6)
    });
    assert_eq!(g.path_str(p), want[0].show());
    assert_eq!(p.vertices.iter().map(|v| g.idx(*v)).collect::<Vec<_>>(), [0, 1, 3, 4, 5]);
    assert_eq!(r[1], Cell::Value(Value::I64(4)));
    assert_eq!(r[2], Cell::List(p.vertices.iter().map(|v| Cell::Vertex(*v)).collect()));
    let Cell::List(es) = &r[3] else { panic!() };
    assert_eq!(es.len(), 4);
    for (i, c) in es.iter().enumerate() {
        let Cell::Step(e) = c else { panic!() };
        assert_eq!((e.src, e.dst, e.forward, e.id), (p.vertices[i], p.vertices[i + 1], true, None));
        assert_eq!(e.relation, "e");
    }
    assert_eq!(r[4], Cell::Vertex(g.ids[0]));
    assert_eq!(r[5], Cell::Value(Value::String("v5".into())));
    assert_eq!(r[6], Cell::Value(Value::I64(0)));

    // A reverse hop records the stored direction and `forward == false`.
    let rows = g.rows("MATCH p = (a)<-[:e]-(b) WHERE a.name = 'v1' RETURN edges(p)");
    let Cell::List(es) = &rows[0][0] else { panic!() };
    let Cell::Step(e) = &es[0] else { panic!() };
    assert_eq!((e.src, e.dst, e.forward), (g.ids[0], g.ids[1], false));

    // Identified edges carry their id.
    let rows = g.rows("MATCH p = (a)-[:m]->(b) WHERE a.name = 'v1' RETURN edges(p)");
    let Cell::List(es) = &rows[0][0] else { panic!() };
    let Cell::Step(e) = &es[0] else { panic!() };
    assert_eq!(e.id, Some(g.m[2]));
}

#[test]
fn count_limit_and_grouping() {
    let g = graph();
    let all = graph_model().paths(&spec(vec![seg(&["e"], true, 1, Some(3))], Restr::Walk, Sel::All, 3));
    let rows = g.rows("MATCH p = (a)-[:e*1..3]->(b) RETURN COUNT(p)");
    assert_eq!(rows, vec![vec![Cell::Value(Value::I64(all.len() as i64))]]);
    // Per start vertex.
    let rows = g.rows("MATCH p = (a)-[:e*1..3]->(b) RETURN a, COUNT(p)");
    let got: BTreeSet<(usize, i64)> = rows
        .iter()
        .map(|r| {
            let (Cell::Vertex(a), Cell::Value(Value::I64(n))) = (&r[0], &r[1]) else { panic!() };
            (g.idx(*a), *n)
        })
        .collect();
    let want: BTreeSet<(usize, i64)> = (0..6)
        .filter_map(|s| {
            let n = all.iter().filter(|p| p.vertices[0] == s).count() as i64;
            (n > 0).then_some((s, n))
        })
        .collect();
    assert_eq!(got, want);
    // Distinct endpoints, not paths.
    let rows = g.rows("MATCH p = (a)-[:e*1..3]->(b) WHERE a.name = 'v0' RETURN COUNT(b)");
    let ends: BTreeSet<usize> = all.iter().filter(|p| p.vertices[0] == 0).map(|p| *p.vertices.last().unwrap()).collect();
    assert_eq!(rows, vec![vec![Cell::Value(Value::I64(ends.len() as i64))]]);
    // No match: COUNT is 0, a plain projection is empty.
    let rows = g.rows("MATCH p = (a:B)-[:m]->(b) RETURN COUNT(p)");
    assert_eq!(rows, vec![vec![Cell::Value(Value::I64(0))]]);
    // LIMIT keeps the canonical prefix.
    let first = g.paths("MATCH p = (a)-[:e*1..3]->(b) RETURN p LIMIT 4");
    let want: Vec<String> = all.iter().take(4).map(OPath::show).collect();
    assert_eq!(first, want);
}

// ------------------------------------------------------------ golden literals (fixture)

fn names(fx: &Fx, c: &Cell) -> Vec<&'static str> {
    let Cell::Path(p) = c else { panic!("a path, got {c:?}") };
    fx.names_of(&p.vertices)
}

fn golden(fx: &Fx, q: &str) -> Vec<Vec<&'static str>> {
    let snap = fx.db.snapshot();
    let Output::Table { rows, .. } = execute(&snap, q).unwrap_or_else(|e| panic!("{q}: {e}")) else { panic!() };
    rows.iter().map(|r| names(fx, &r[0])).collect()
}

#[test]
fn golden_knows_chain_and_sent_cycle() {
    let fx = build();
    // docs/golden-queries.md: "alice -> bob -> carol and alice -> carol" (the shortcut).
    let ac = "WHERE a.name = 'alice' AND b.name = 'carol'";
    assert_eq!(
        golden(&fx, &format!("MATCH p = (a)-[:knows*]->(b) {ac} RETURN p").replace("p = (", "p = ACYCLIC (")),
        vec![vec!["alice", "carol"], vec!["alice", "bob", "carol"]],
        "every path, shortest first"
    );
    assert_eq!(golden(&fx, &format!("MATCH p = ANY SHORTEST (a)-[:knows*]->(b) {ac} RETURN p")), vec![vec!["alice", "carol"]]);
    assert_eq!(golden(&fx, &format!("MATCH p = SHORTEST 2 (a)-[:knows*]->(b) {ac} RETURN p")).len(), 2);
    assert_eq!(golden(&fx, &format!("MATCH p = ALL SHORTEST (a)-[:knows*]->(b) {ac} RETURN p")), vec![vec!["alice", "carol"]]);
    // The whole chain: two paths from alice to heidi, six and seven hops.
    let ah = "WHERE a.name = 'alice' AND b.name = 'heidi'";
    assert_eq!(
        golden(&fx, &format!("MATCH p = TRAIL (a)-[:knows*]->(b) {ah} RETURN p")),
        vec![
            vec!["alice", "carol", "dave", "erin", "frank", "grace", "heidi"],
            vec!["alice", "bob", "carol", "dave", "erin", "frank", "grace", "heidi"],
        ]
    );
    // `sent`: alice -> bob (two parallel edges) -> carol -> alice.
    let aa = "WHERE a.name = 'alice' AND b.name = 'alice'";
    let snap = fx.db.snapshot();
    let Output::Table { rows, .. } =
        execute(&snap, &format!("MATCH p = TRAIL (a)-[:sent*]->(b) {aa} RETURN p")).unwrap() else { panic!() };
    assert_eq!(rows.len(), 2, "one trail per parallel alice->bob edge");
    for r in &rows {
        assert_eq!(names(&fx, &r[0]), ["alice", "bob", "carol", "alice"]);
    }
    let ids: Vec<Option<EdgeId>> = rows
        .iter()
        .map(|r| {
            let Cell::Path(p) = &r[0] else { panic!() };
            p.edges[0].id
        })
        .collect();
    assert_eq!(ids, vec![Some(fx.sent[0]), Some(fx.sent[1])]);
    assert!(golden(&fx, &format!("MATCH p = ACYCLIC (a)-[:sent*]->(b) {aa} RETURN p")).is_empty());
    assert_eq!(golden(&fx, &format!("MATCH p = SIMPLE (a)-[:sent*]->(b) {aa} RETURN p")).len(), 2);
}

// --------------------------------------------------------------------------- refusals

fn is_unsupported(e: &GqlError, needle: &str) {
    assert!(matches!(e, GqlError::Unsupported(m) if m.contains(needle)), "expected Unsupported({needle}), got {e}");
}
fn is_bind(e: &GqlError, needle: &str) {
    assert!(matches!(e, GqlError::Bind(m) if m.contains(needle)), "expected Bind({needle}), got {e}");
}
fn is_syntax(e: &GqlError, needle: &str) {
    assert!(matches!(e, GqlError::Syntax { message, .. } if message.contains(needle)), "expected Syntax({needle}), got {e}");
}

#[test]
fn refusals_say_what_and_why() {
    let g = graph();
    // Infinite without a bound, selector or restrictor.
    is_unsupported(&g.err("MATCH p = (a)-[:e*]->(b) RETURN p"), "unbounded WALK");
    is_unsupported(&g.err("MATCH p = WALK (a)-[:e*2..]->(b) RETURN p"), "unbounded WALK");
    // Edge variables, repeated nodes, bridges, hyperedges, joins, unions, optionals.
    is_unsupported(&g.err("MATCH p = (a)-[x:e]->(b) RETURN p"), "edges(p)");
    is_unsupported(&g.err("MATCH p = (a)-[:e]->(a) RETURN p"), "twice");
    is_unsupported(&g.err("MATCH p = (a)=[:T {r: a}]= RETURN p"), "hyperedge");
    is_unsupported(&g.err("MATCH p = (a)-[:e]->(b), (b)-[:e]->(c) RETURN p"), "joined");
    is_unsupported(&g.err("MATCH p = (a)-[:e]->(b) RETURN b UNION MATCH (c) RETURN c"), "UNION");
    is_unsupported(&g.err("MATCH p = (a)-[:e]->(b) OPTIONAL MATCH (b)-[:e]->(c) RETURN p"), "OPTIONAL");
    is_unsupported(&g.err("MATCH p = (a)-[:e]->(b) RETURN SUM(b.w)"), "COUNT");
    is_unsupported(&g.err("MATCH p = SHORTEST 2 GROUP (a)-[:e*]->(b) RETURN p"), "GROUP");
    is_unsupported(&g.err("MATCH p = (a)-[:e*1..3]->(b) WHERE length(p) > 2 RETURN p"), "path functions");
    is_unsupported(&g.err("MATCH p = (a)-[:e]-(b) RETURN p"), "undirected");
    // Binding errors.
    is_bind(&g.err("MATCH p = (a)-[:e]->(p) RETURN p"), "both the path and a node");
    is_bind(&g.err("MATCH p = (a)-[:e]->(b) WHERE p.x = 1 RETURN p"), "path variable");
    is_bind(&g.err("MATCH p = (a)-[:e]->(b) WHERE z.x = 1 RETURN p"), "unbound");
    is_bind(&g.err("MATCH p = (a)-[:e]->(b) RETURN q"), "unbound");
    is_bind(&g.err("MATCH p = (a)-[:e]->(b) RETURN p.name"), "no property store");
    is_bind(&g.err("MATCH p = (a)-[:e]->(b) RETURN length(a)"), "not a path variable");
    is_bind(&g.err("MATCH p = (a)-[:e*3..1]->(b) RETURN p"), "empty");
    is_bind(&g.err("MATCH p = (a)-[:nope]->(b) RETURN p"), "unknown relation");
    is_bind(&g.err("MATCH (a)-[:e]->(b) RETURN length(a)"), "path variable");
    // Syntax.
    is_syntax(&g.err("MATCH TRAIL (a)-[:e*]->(b) RETURN b"), "needs a path variable");
    is_syntax(&g.err("MATCH p = ANY 0 (a)-[:e*]->(b) RETURN p"), "at least 1");
    is_syntax(&g.err("MATCH p = SHORTEST (a)-[:e*]->(b) RETURN p"), "path count");
    is_syntax(&g.err("MATCH p = ALL (a)-[:e*]->(b) RETURN p"), "SHORTEST");
}

#[test]
fn budgets_are_typed_errors_not_truncation() {
    let g = graph();
    let q = "MATCH p = TRAIL (a)-[:e*]->(b) RETURN p";
    let full = g.paths(q).len();
    // Exactly at the budget passes, one below fails with a result-budget error.
    let at = |results, work| {
        compile(q).unwrap().with_path_budget(PathBudget { max_results: results, max_work: work }).run(&g.db.snapshot())
    };
    assert!(matches!(at(full, usize::MAX), Ok(Output::Table { rows, .. }) if rows.len() == full));
    match at(full - 1, usize::MAX) {
        Err(GqlError::Eval(m)) => assert!(m.contains("result budget"), "{m}"),
        other => panic!("expected a result-budget error, got {other:?}"),
    }
    match at(usize::MAX, 5) {
        Err(GqlError::Eval(m)) => assert!(m.contains("work budget"), "{m}"),
        other => panic!("expected a work-budget error, got {other:?}"),
    }
    // A cyclic bounded WALK explodes the same way and says how to fix it.
    let walk = compile("MATCH p = (a)-[:e|f*1..8]->(b) RETURN p")
        .unwrap()
        .with_path_budget(PathBudget { max_results: 1000, max_work: usize::MAX });
    match walk.run(&g.db.snapshot()) {
        Err(GqlError::Eval(m)) => assert!(m.contains("budget") && m.contains("with_path_budget"), "{m}"),
        other => panic!("expected a budget error, got {other:?}"),
    }
    // The defaults are generous enough for the ordinary queries above and are the documented ones.
    let d = PathBudget::default();
    assert_eq!((d.max_results, d.max_work), (nodus_gql::paths::PATH_RESULT_BUDGET, nodus_gql::paths::PATH_WORK_BUDGET));
    // Pruned selector searches stay inside a tiny work budget on a cyclic graph (they terminate).
    let tiny = compile("MATCH p = ANY SHORTEST (a)-[:e|f*]->(b) RETURN p")
        .unwrap()
        .with_path_budget(PathBudget { max_results: 1000, max_work: 1000 });
    assert!(tiny.run(&g.db.snapshot()).is_ok());
}

#[test]
fn explain_describes_the_strategy() {
    let g = graph();
    let snap = g.db.snapshot();
    let e = compile("MATCH p = ANY SHORTEST (a)-[:e*]->(b) RETURN p").unwrap().explain(&snap).unwrap();
    assert!(e.contains("pruned") && e.contains("AnyShortest"), "{e}");
    let e = compile("MATCH p = TRAIL (a)-[:e*]->(b) RETURN p").unwrap().explain(&snap).unwrap();
    assert!(e.contains("exhaustive") && e.contains("Trail"), "{e}");
}

#[test]
fn queries_without_a_path_variable_are_unchanged() {
    let g = graph();
    let snap = g.db.snapshot();
    let o = execute(&snap, "MATCH (a:A)-[:e*1..2]->(x) WHERE a.name = 'v0' RETURN x").unwrap();
    let Output::Vertices(v) = o else { panic!("set semantics: {o:?}") };
    assert_eq!(v.iter().map(|x| g.idx(*x)).collect::<Vec<_>>(), [1, 2, 3]);
}
