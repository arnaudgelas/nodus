"""Analytics and interchange through the Python binding (section 34). Run after
`maturin develop`.

The PageRank test is the end-to-end check the task asked for: build a graph in nodus, run
`Snapshot.pagerank`, and compare against a SciPy/NumPy reference power iteration written
straight from the definition.
"""

import pathlib

import numpy as np
import pytest
import scipy.sparse as sp

import nodus


def ring(db, n, rel="r"):
    """A directed ring 0 -> 1 -> ... -> n-1 -> 0, plus a chord 0 -> n//2."""
    with db.write() as txn:
        txn.declare_relation(rel)
        vs = [txn.add_vertex() for _ in range(n)]
        pairs = [(vs[i], vs[(i + 1) % n]) for i in range(n)]
        pairs.append((vs[0], vs[n // 2]))
        txn.add_edges_batch(rel, pairs) if hasattr(txn, "add_edges_batch") else [
            txn.add_edge(rel, s, t) for s, t in pairs
        ]
    return vs


def build_edges(db, n, edges, rel="r"):
    with db.write() as txn:
        txn.declare_relation(rel)
        vs = [txn.add_vertex() for _ in range(n)]
        for a, b in edges:
            txn.add_edge(rel, vs[a], vs[b])
    return vs


# ---------------------------------------------------------------------------------------
# Analytics
# ---------------------------------------------------------------------------------------


def test_live_view_is_reusable_and_reports_shape():
    db = nodus.Database()
    vs = build_edges(db, 6, [(0, 1), (1, 2), (2, 0), (3, 4)])
    view = db.snapshot().live_view("r")
    assert view.is_square
    assert view.vertex_count == 6
    assert view.column_count == 6
    assert view.nnz == 4
    assert view.relation_name == "r"
    assert list(view.vertices()) == vs

    bfs = view.bfs(vs[0])
    cc = view.connected_components()
    pr = view.pagerank()
    tri = view.triangle_count()
    deg = view.degree_stats()
    assert set(bfs["vertices"].tolist()) == {vs[0], vs[1], vs[2]}
    assert cc["vertices"].dtype == np.uint64
    assert len(cc["component"]) == 6
    assert pr["rank"].dtype == np.float64
    assert tri == 1
    assert deg["out_degree"].sum() == 4


def test_bfs_levels_and_parents():
    db = nodus.Database()
    vs = build_edges(db, 5, [(0, 1), (1, 2), (2, 3)])
    bfs = db.snapshot().bfs("r", vs[0])
    levels = dict(zip(bfs["vertices"].tolist(), bfs["level"].tolist()))
    assert levels == {vs[0]: 0, vs[1]: 1, vs[2]: 2, vs[3]: 3}
    parents = dict(zip(bfs["parent_of"].tolist(), bfs["parent"].tolist()))
    assert parents[vs[1]] == vs[0]
    assert parents[vs[3]] == vs[2]


def test_connected_components_and_degree_stats():
    db = nodus.Database()
    vs = build_edges(db, 5, [(0, 1), (1, 2), (3, 4)])
    s = db.snapshot()
    cc = s.connected_components("r")
    comp = dict(zip(cc["vertices"].tolist(), cc["component"].tolist()))
    assert comp[vs[0]] == comp[vs[2]]
    assert comp[vs[3]] == comp[vs[4]]
    assert comp[vs[0]] != comp[vs[3]]

    deg = s.degree_stats("r")
    assert deg["out"]["max"] == 1
    assert deg["in"]["max"] == 1
    assert deg["out_degree"].dtype == np.uint64
    assert isinstance(deg["out"]["histogram"], np.ndarray)


def scipy_pagerank(adj, damping=0.85, tolerance=1e-10, max_iterations=500):
    """Reference PageRank straight from the definition, over a SciPy CSR adjacency.

    Dangling vertices (no out-edge) have their mass redistributed uniformly, which is what
    the engine's kernel does (LAGraph's formulation).
    """
    n = adj.shape[0]
    out = np.asarray(adj.sum(axis=1)).ravel()
    dangling = out == 0
    safe = np.where(dangling, 1.0, out)
    # Column-stochastic transition matrix, applied as x @ P.
    p = sp.diags(1.0 / safe) @ adj
    x = np.full(n, 1.0 / n)
    for _ in range(max_iterations):
        nxt = damping * (x @ p) + damping * x[dangling].sum() / n + (1.0 - damping) / n
        if np.abs(nxt - x).sum() < tolerance:
            x = nxt
            break
        x = nxt
    return x / x.sum()


@pytest.mark.parametrize("seed", range(6))
def test_pagerank_matches_a_scipy_reference(seed):
    rng = np.random.default_rng(seed)
    n = int(rng.integers(6, 15))
    edges = sorted({(int(a), int(b)) for a, b in rng.integers(0, n, size=(n * 3, 2)) if a != b})
    db = nodus.Database()
    vs = build_edges(db, n, edges)
    snap = db.snapshot()

    got = snap.pagerank("r", damping=0.85, tolerance=1e-12, max_iterations=500)
    order = {v: i for i, v in enumerate(vs)}
    ranks = np.zeros(n)
    for v, r in zip(got["vertices"].tolist(), got["rank"].tolist()):
        ranks[order[v]] = r
    assert abs(ranks.sum() - 1.0) < 1e-9

    adj = sp.csr_matrix(
        (np.ones(len(edges)), ([a for a, _ in edges], [b for _, b in edges])), shape=(n, n)
    )
    expected = scipy_pagerank(adj)
    assert np.allclose(ranks, expected, atol=1e-6), f"seed {seed}: {ranks} vs {expected}"


def test_pagerank_on_a_star_ranks_the_hub_highest():
    db = nodus.Database()
    vs = build_edges(db, 5, [(1, 0), (2, 0), (3, 0), (4, 0)])
    pr = db.snapshot().pagerank("r")
    ranks = dict(zip(pr["vertices"].tolist(), pr["rank"].tolist()))
    assert all(ranks[vs[0]] > ranks[v] for v in vs[1:])
    assert pr["iterations"] >= 1


def test_triangle_count_matches_numpy():
    rng = np.random.default_rng(7)
    n = 12
    a = (rng.random((n, n)) < 0.3).astype(np.int64)
    np.fill_diagonal(a, 0)
    edges = [(int(i), int(j)) for i in range(n) for j in range(n) if a[i, j]]
    db = nodus.Database()
    build_edges(db, n, edges)
    sym = ((a + a.T) > 0).astype(np.int64)
    expected = int(np.trace(sym @ sym @ sym) // 6)
    assert db.snapshot().triangle_count("r") == expected


def test_hyper_kernels():
    db = nodus.Database()
    with db.write() as txn:
        txn.declare_hyper_relation("meeting", ["organizer", "attendee"])
        vs = [txn.add_vertex() for _ in range(5)]
        txn.add_hyperedge("meeting", {"organizer": [vs[0]], "attendee": [vs[1], vs[2]]})
        txn.add_hyperedge("meeting", {"organizer": [vs[1]], "attendee": [vs[2], vs[3]]})
    snap = db.snapshot()
    view = snap.hyper_live_view("meeting", ["organizer", "attendee"])
    assert not view.is_square
    assert view.column_count == 2

    hd = view.hyperdegree()
    vdeg = dict(zip(hd["vertices"].tolist(), hd["vertex_degree"].tolist()))
    assert vdeg[vs[2]] == 2
    assert vdeg[vs[4]] == 0
    assert hd["edge_size"].tolist() == [3, 3]

    sc = view.s_components(s=1, side="hyperedges")
    assert sc["side"] == "hyperedges"
    assert sc["component_count"] == 1

    hc = view.hyper_clustering()
    assert len(hc["coefficient"]) == 5
    assert hc["coefficient"].dtype == np.float64

    # The one-shot form agrees.
    assert snap.hyperdegree("meeting", ["organizer", "attendee"])["edge_size"].tolist() == [3, 3]


def test_analytics_error_types():
    db = nodus.Database()
    with db.write() as txn:
        txn.declare_relation("r")
        txn.declare_hyper_relation("h", ["m"])
        vs = [txn.add_vertex() for _ in range(3)]
        txn.add_edge("r", vs[0], vs[1])
        txn.add_hyperedge("h", {"m": [vs[0], vs[1]]})
    snap = db.snapshot()
    with pytest.raises(nodus.ViewError):
        snap.hyper_live_view("h", ["m"]).triangle_count()
    with pytest.raises(nodus.ViewError):
        snap.live_view("r").hyperdegree()
    with pytest.raises(KeyError):
        snap.live_view("nope")
    with pytest.raises(ValueError):
        snap.live_view("h")

    with db.write() as txn:
        txn.remove_vertex(vs[2])
    with pytest.raises(nodus.ViewError):
        db.snapshot().live_view("r").bfs(vs[2])


# ---------------------------------------------------------------------------------------
# Interchange
# ---------------------------------------------------------------------------------------


def test_matrix_market_round_trip(tmp_path):
    src = tmp_path / "a.mtx"
    src.write_text("%%MatrixMarket matrix coordinate pattern general\n% c\n3 3 3\n1 2\n2 3\n3 1\n")
    db = nodus.Database()
    rep = nodus.import_matrix_market(db, str(src), "r")
    assert rep["edges"] == 3
    assert rep["field"] == "pattern"
    assert rep["symmetric"] is False
    assert rep["vertices"].dtype == np.uint64
    assert len(rep["vertices"]) == 3

    out = tmp_path / "b.mtx"
    assert nodus.export_matrix_market(db.snapshot(), str(out), "r") == 3
    db2 = nodus.Database()
    rep2 = nodus.import_matrix_market(db2, str(out), "r")
    assert rep2["edges"] == 3
    out2 = tmp_path / "c.mtx"
    nodus.export_matrix_market(db2.snapshot(), str(out2), "r")
    assert out.read_text() == out2.read_text()


def test_matrix_market_symmetric_and_errors(tmp_path):
    sym = tmp_path / "s.mtx"
    sym.write_text("%%MatrixMarket matrix coordinate pattern symmetric\n3 3 2\n2 1\n3 2\n")
    db = nodus.Database()
    rep = nodus.import_matrix_market(db, str(sym), "r")
    assert rep["symmetric"] is True
    assert rep["edges"] == 4
    back = tmp_path / "s2.mtx"
    nodus.export_matrix_market(db.snapshot(), str(back), "r", symmetric=True)
    assert back.read_text().splitlines()[0].endswith("symmetric")

    bad = tmp_path / "bad.mtx"
    for text in (
        "nonsense\n",
        "%%MatrixMarket matrix coordinate pattern general\n2 3 1\n1 2\n",
        "%%MatrixMarket matrix coordinate pattern general\n2 2 1\n1 9\n",
        "%%MatrixMarket matrix coordinate pattern general\n2 2 3\n1 2\n",
        "%%MatrixMarket matrix coordinate pattern general\n2 2 2\n1 2\n1 2\n",
    ):
        bad.write_text(text)
        with pytest.raises(nodus.FormatError):
            nodus.import_matrix_market(nodus.Database(), str(bad), "r")

    with pytest.raises(ValueError):
        nodus.export_matrix_market(db.snapshot(), str(tmp_path / "x.mtx"), "r", field="real")


def test_csv_round_trip_and_types(tmp_path):
    v = tmp_path / "v.csv"
    e = tmp_path / "e.csv"
    v.write_text("id,name,age,:label\na,alice,30,Person\nb,bob,41,Person\nc,carol,,Person Admin\n")
    e.write_text("src,dst\na,b\nb,c\n")
    db = nodus.Database()
    rep = nodus.import_csv(db, str(v), str(e), "knows")
    assert rep["edges"] == 2
    assert rep["columns"] == {"name": "str", "age": "int"}
    assert rep["labels"] == ["Admin", "Person"]
    snap = db.snapshot()
    a = rep["vertices"]["a"]
    assert snap.get_property(a, "age") == 30
    assert snap.has_label(a, "Person")
    assert snap.get_property(rep["vertices"]["c"], "age") is None

    v2, e2 = tmp_path / "v2.csv", tmp_path / "e2.csv"
    assert nodus.export_csv(snap, str(v2), str(e2), "knows") == (3, 2)
    db2 = nodus.Database()
    rep2 = nodus.import_csv(db2, str(v2), str(e2), "knows")
    assert rep2["edges"] == 2
    assert set(rep2["vertices"]) == {"a", "b", "c"}

    # Declared types win over inference.
    db3 = nodus.Database()
    rep3 = nodus.import_csv(db3, str(v), str(e), "knows", types={"age": "str"})
    assert rep3["columns"]["age"] == "str"
    assert db3.snapshot().get_property(rep3["vertices"]["a"], "age") == "30"


def test_csv_malformed_raises_format_error(tmp_path):
    v, e = tmp_path / "v.csv", tmp_path / "e.csv"
    e.write_text("src,dst\na,b\n")
    for text in ("", "key,n\na,1\n", "id,n\na,1\na,2\n", 'id,n\na,"unterminated\n'):
        v.write_text(text)
        with pytest.raises(nodus.FormatError):
            nodus.import_csv(nodus.Database(), str(v), str(e), "r")
    v.write_text("id,n\na,1\nb,2\n")
    for text in ("src,dst\nzz,b\n", "src,dst\na,b\na,b\n", "from,to\na,b\n"):
        e.write_text(text)
        with pytest.raises(nodus.FormatError):
            nodus.import_csv(nodus.Database(), str(v), str(e), "r")


def test_hif_export_round_trip(tmp_path):
    doc = tmp_path / "in.json"
    doc.write_text(
        '{"nodes":[{"node":"a","attrs":{"w":3}},{"node":"b"}],'
        '"edges":[{"edge":"e1"}],'
        '"incidences":[{"edge":"e1","node":"a"},{"edge":"e1","node":"b","direction":"guest"}]}'
    )
    db = nodus.Database()
    rep = nodus.import_hif(db, str(doc), "h")
    assert rep["incidences"] == 2
    out = tmp_path / "out.json"
    assert nodus.export_hif(db.snapshot(), str(out), "h") == 2

    db2 = nodus.Database()
    rep2 = nodus.import_hif(db2, str(out), "h")
    assert rep2["incidences"] == 2
    assert sorted(rep2["roles"]) == sorted(rep["roles"])
    snap2 = db2.snapshot()
    assert snap2.get_property(rep2["vertices"]["a"], "w") == 3


# ---------------------------------------------------------------------------------------
# Batch build (T-025)
# ---------------------------------------------------------------------------------------


def test_add_edges_batch_matches_per_edge():
    edges = [(i % 7, (i * 3) % 7) for i in range(40)]
    a = nodus.Database()
    with a.write() as txn:
        txn.declare_relation("r")
        va = [txn.add_vertex() for _ in range(7)]
        added_one = sum(1 for s, t in edges if txn.add_edge("r", va[s], va[t]))
    b = nodus.Database()
    with b.write() as txn:
        txn.declare_relation("r")
        vb = [txn.add_vertex() for _ in range(7)]
        added_batch = txn.add_edges_batch("r", [(vb[s], vb[t]) for s, t in edges])
    assert added_one == added_batch
    sa, sb = a.snapshot(), b.snapshot()
    for i in range(7):
        for j in range(7):
            assert sa.has_edge("r", va[i], va[j]) == sb.has_edge("r", vb[i], vb[j])
    assert sb.csr("r").nnz == sa.csr("r").nnz


def test_add_hyperedges_batch():
    db = nodus.Database()
    with db.write() as txn:
        txn.declare_hyper_relation("h", ["a", "b"])
        v = [txn.add_vertex() for _ in range(4)]
        ids = txn.add_hyperedges_batch(
            "h", [{"a": [v[0]], "b": [v[1], v[2]]}, {"a": [v[3]]}]
        )
    assert len(ids) == 2
    snap = db.snapshot()
    assert snap.members("h", ids[0], "b") == [v[1], v[2]]
    assert snap.members("h", ids[1], "a") == [v[3]]
