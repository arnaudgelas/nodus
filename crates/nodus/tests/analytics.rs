//! Analytics through the facade (§34): the kernels are already tested against naive oracles
//! in `nodus-algo`, so what is checked here is the facade's own contract -- results in
//! `VertexId`/`EdgeId` rather than slots, one view shared by several kernels, the one-shot
//! forms, and the two new error variants.

use std::collections::BTreeMap;

use nodus::{Database, Error, PageRankOptions, Result, SComponents, Side};

/// `n` vertices and the edges given as index pairs, in a structural relation `rel`.
fn graph(rel: &str, n: usize, edges: &[(usize, usize)]) -> (Database, Vec<nodus::VertexId>) {
    let db = Database::open_in_memory();
    let mut txn = db.write();
    txn.declare_relation(rel).unwrap();
    let vs: Vec<_> = (0..n).map(|_| txn.add_vertex().unwrap()).collect();
    for &(a, b) in edges {
        txn.add_edge(rel, vs[a], vs[b]).unwrap();
    }
    txn.commit().unwrap();
    (db, vs)
}

#[test]
fn bfs_levels_and_parents_are_vertex_ids() -> Result<()> {
    // 0 -> 1 -> 2 -> 3, plus an unreachable 4.
    let (db, vs) = graph("r", 5, &[(0, 1), (1, 2), (2, 3)]);
    let snap = db.snapshot();
    let bfs = snap.bfs("r", vs[0])?;
    let levels: BTreeMap<_, _> = bfs.level.iter().cloned().collect();
    assert_eq!(levels.get(&vs[0]), Some(&0));
    assert_eq!(levels.get(&vs[3]), Some(&3));
    assert_eq!(levels.get(&vs[4]), None);
    assert_eq!(bfs.level(vs[2]), Some(2));
    assert_eq!(bfs.reached(), vec![vs[0], vs[1], vs[2], vs[3]]);
    let parents: BTreeMap<_, _> = bfs.parent.iter().cloned().collect();
    assert_eq!(parents.get(&vs[1]), Some(&vs[0]));
    assert_eq!(parents.get(&vs[3]), Some(&vs[2]));
    Ok(())
}

#[test]
fn connected_components_label_by_smallest_slot_vertex() -> Result<()> {
    let (db, vs) = graph("r", 5, &[(0, 1), (1, 2), (3, 4)]);
    let snap = db.snapshot();
    let cc: BTreeMap<_, _> = snap.connected_components("r")?.into_iter().collect();
    assert_eq!(cc.len(), 5);
    assert_eq!(cc[&vs[0]], cc[&vs[2]]);
    assert_eq!(cc[&vs[3]], cc[&vs[4]]);
    assert_ne!(cc[&vs[0]], cc[&vs[3]]);
    assert_eq!(cc[&vs[0]], vs[0]);
    Ok(())
}

#[test]
fn pagerank_sums_to_one_and_ranks_the_hub_highest() -> Result<()> {
    // A star: everyone points at 0.
    let (db, vs) = graph("r", 5, &[(1, 0), (2, 0), (3, 0), (4, 0)]);
    let snap = db.snapshot();
    let pr = snap.pagerank("r", PageRankOptions::default())?;
    let total: f64 = pr.ranks.iter().map(|&(_, r)| r).sum();
    assert!((total - 1.0).abs() < 1e-9, "ranks sum to {total}");
    let by: BTreeMap<_, _> = pr.ranks.iter().map(|&(v, r)| (v, r)).collect();
    for v in &vs[1..] {
        assert!(by[&vs[0]] > by[v], "hub {:?} should outrank {v:?}", vs[0]);
    }
    assert!(pr.iterations >= 1);
    Ok(())
}

#[test]
fn triangle_count_and_degree_stats() -> Result<()> {
    // K4: 4 triangles.
    let mut edges = Vec::new();
    for a in 0..4 {
        for b in 0..4 {
            if a < b {
                edges.push((a, b));
            }
        }
    }
    let (db, vs) = graph("r", 4, &edges);
    let snap = db.snapshot();
    assert_eq!(snap.triangle_count("r")?, 4);
    let d = snap.degree_stats("r")?;
    assert_eq!(d.out_degree.len(), 4);
    assert_eq!(d.out_degree[0], (vs[0], 3));
    assert_eq!(d.in_degree[3], (vs[3], 3));
    assert_eq!(d.out.max, 3);
    assert_eq!(d.in_.max, 3);
    Ok(())
}

#[test]
fn one_view_runs_several_kernels_and_pins_nothing() -> Result<()> {
    let (db, vs) = graph("r", 6, &[(0, 1), (1, 2), (2, 0), (3, 4)]);
    let snap = db.snapshot();
    let view = snap.live_view("r")?;
    assert!(view.is_square());
    assert_eq!(view.vertex_count(), 6);
    assert_eq!(view.vertices(), &vs[..]);
    assert_eq!(view.nnz(), 4);

    let bfs = view.bfs(vs[0])?;
    let cc = view.connected_components()?;
    let pr = view.pagerank(PageRankOptions::default())?;
    let tri = view.triangle_count()?;
    let deg = view.degree_stats()?;
    assert_eq!(bfs.reached(), vec![vs[0], vs[1], vs[2]]);
    assert_eq!(cc.len(), 6);
    assert_eq!(pr.ranks.len(), 6);
    assert_eq!(tri, 1);
    assert_eq!(deg.out_degree.len(), 6);

    // The view survives the snapshot being dropped and further commits (it is a copy).
    drop(snap);
    let mut txn = db.write();
    txn.add_edge("r", vs[4], vs[5])?;
    txn.commit()?;
    assert_eq!(view.nnz(), 4, "the view is a point-in-time copy");
    assert_eq!(db.snapshot().live_view("r")?.nnz(), 5);
    Ok(())
}

#[test]
fn hyper_kernels_over_a_facade_view() -> Result<()> {
    let db = Database::open_in_memory();
    let mut txn = db.write();
    txn.declare_hyper_relation("meeting", &["organizer", "attendee"])?;
    let vs: Vec<_> = (0..5).map(|_| txn.add_vertex().unwrap()).collect();
    let e0 = txn.add_hyperedge("meeting", &[("organizer", &[vs[0]]), ("attendee", &[vs[1], vs[2]])])?;
    let e1 = txn.add_hyperedge("meeting", &[("organizer", &[vs[1]]), ("attendee", &[vs[2], vs[3]])])?;
    txn.commit()?;

    let snap = db.snapshot();
    let view = snap.hyper_live_view("meeting", &["organizer", "attendee"])?;
    assert!(!view.is_square());
    assert_eq!(view.hyperedges(), &[e0, e1]);

    let hd = view.hyperdegree()?;
    let vd: BTreeMap<_, _> = hd.vertex_degree.iter().cloned().collect();
    assert_eq!(vd[&vs[2]], 2, "vertex 2 is in both hyperedges");
    assert_eq!(vd[&vs[4]], 0, "vertex 4 is in none");
    let es: BTreeMap<_, _> = hd.edge_size.iter().cloned().collect();
    assert_eq!(es[&e0], 3);
    assert_eq!(es[&e1], 3);

    match view.s_components(1, Side::Vertices, nodus::analytics::DEFAULT_BUDGET)? {
        SComponents::Vertices(v) => assert_eq!(v.len(), 5),
        other => panic!("wrong side: {other:?}"),
    }
    match view.s_components(1, Side::Hyperedges, nodus::analytics::DEFAULT_BUDGET)? {
        SComponents::Hyperedges(e) => {
            assert_eq!(e.len(), 2);
            assert_eq!(e[0].1, e[1].1, "the two hyperedges share vertices 1 and 2");
        }
        other => panic!("wrong side: {other:?}"),
    }
    let hc = view.hyper_clustering(nodus::analytics::DEFAULT_BUDGET)?;
    assert_eq!(hc.coefficient.len(), 5);
    Ok(())
}

#[test]
fn view_not_square_and_not_in_view_are_real_variants() -> Result<()> {
    let db = Database::open_in_memory();
    let mut txn = db.write();
    txn.declare_relation("r")?;
    txn.declare_hyper_relation("h", &["m"])?;
    let vs: Vec<_> = (0..3).map(|_| txn.add_vertex().unwrap()).collect();
    txn.add_edge("r", vs[0], vs[1])?;
    txn.add_hyperedge("h", &[("m", &[vs[0], vs[1]])])?;
    txn.commit()?;
    let snap = db.snapshot();

    // A vertex kernel on a hyper view.
    let hview = snap.hyper_live_view("h", &["m"])?;
    assert!(matches!(hview.triangle_count(), Err(Error::ViewNotSquare)));
    assert!(matches!(hview.connected_components(), Err(Error::ViewNotSquare)));
    // A hypergraph kernel on a binary view.
    let bview = snap.live_view("r")?;
    assert!(matches!(bview.hyperdegree(), Err(Error::ViewNotSquare)));

    // A vertex that is not in the view: build the view, then delete the vertex and ask with
    // the stale id.
    let mut txn = db.write();
    txn.remove_vertex(vs[2])?;
    txn.commit()?;
    let view2 = db.snapshot().live_view("r")?;
    assert_eq!(view2.vertex_count(), 2);
    match view2.bfs(vs[2]) {
        Err(Error::NotInView { .. }) => {}
        other => panic!("expected NotInView, got {other:?}"),
    }

    // Wrong names still give the ordinary variants.
    assert!(matches!(snap.live_view("nope"), Err(Error::UnknownName(_))));
    assert!(matches!(snap.live_view("h"), Err(Error::WrongRelationKind { .. })));
    assert!(matches!(snap.hyper_live_view("h", &["nope"]), Err(Error::UnknownRole { .. })));
    Ok(())
}

#[test]
fn analytics_agree_with_a_naive_oracle_over_many_seeds() -> Result<()> {
    // A tiny deterministic PRNG so the test is reproducible without a dependency.
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for seed in 0..25u64 {
        let n = 6 + (seed as usize % 7);
        let mut edges = Vec::new();
        for a in 0..n {
            for b in 0..n {
                if a != b && next() % 4 == 0 {
                    edges.push((a, b));
                }
            }
        }
        let (db, vs) = graph("r", n, &edges);
        let snap = db.snapshot();

        // Oracle: undirected reachability by union-find.
        let mut parent: Vec<usize> = (0..n).collect();
        fn find(p: &mut Vec<usize>, x: usize) -> usize {
            if p[x] != x {
                let r = find(p, p[x]);
                p[x] = r;
            }
            p[x]
        }
        for &(a, b) in &edges {
            let (ra, rb) = (find(&mut parent, a), find(&mut parent, b));
            parent[ra.max(rb)] = ra.min(rb);
        }
        let cc: BTreeMap<_, _> = snap.connected_components("r")?.into_iter().collect();
        for a in 0..n {
            for b in 0..n {
                let same_oracle = find(&mut parent, a) == find(&mut parent, b);
                assert_eq!(same_oracle, cc[&vs[a]] == cc[&vs[b]], "seed {seed}: {a} vs {b}");
            }
        }

        // Oracle: out-degree by counting.
        let deg = snap.degree_stats("r")?;
        let by: BTreeMap<_, _> = deg.out_degree.iter().cloned().collect();
        for a in 0..n {
            let expect = edges.iter().filter(|&&(s, _)| s == a).count() as u64;
            assert_eq!(by[&vs[a]], expect, "seed {seed}: out-degree of {a}");
        }
    }
    Ok(())
}
