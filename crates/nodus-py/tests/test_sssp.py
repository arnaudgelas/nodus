"""Weighted SSSP through the Python bindings, checked against a naive Bellman-Ford written
here (shares nothing with the GraphBLAS kernel). Integer weights, so results compare exactly."""

import numpy as np
import pytest

import nodus


def build(db, n, edges, weights, rel="r", col="w"):
    with db.write() as txn:
        txn.declare_relation(rel)
        vs = [txn.add_vertex() for _ in range(n)]
        for v, w in zip(vs, weights):
            if w is not None:
                txn.set_property(v, col, w)
        for a, b in edges:
            txn.add_edge(rel, vs[a], vs[b])
    return vs


def naive(n, edges, weights, source, side):
    """Edge-list Bellman-Ford; returns {vertex index: dist} or None on a negative cycle."""
    lst = []
    for a, b in edges:
        w = weights[b if side == "target" else a]
        if w is not None:
            lst.append((a, b, float(w)))
    dist = {source: 0.0}
    for rnd in range(1, n + 1):
        changed = False
        for a, b, w in lst:
            if a in dist and (b not in dist or dist[a] + w < dist[b]):
                dist[b] = dist[a] + w
                changed = True
        if not changed:
            return dist
        if rnd == n:
            return None
    return dist


@pytest.mark.parametrize("seed", range(30))
def test_sssp_matches_naive_bellman_ford(seed):
    rng = np.random.default_rng(seed)
    n = int(rng.integers(2, 20))
    edges = sorted({(int(a), int(b)) for a, b in rng.integers(0, n, size=(n * 2, 2))})
    lo = 0 if seed % 3 else -2  # every third seed allows negative weights
    weights = [None if rng.random() < 0.1 else int(rng.integers(lo, 10)) for _ in range(n)]
    if seed % 5 == 0:  # floats too
        weights = [None if w is None else float(w) for w in weights]
    side = "target" if seed % 2 == 0 else "source"
    db = nodus.Database()
    vs = build(db, n, edges, weights)
    source = int(rng.integers(0, n))
    want = naive(n, edges, weights, source, side)
    snap = db.snapshot()
    if want is None:
        with pytest.raises(nodus.NegativeCycleError):
            snap.sssp("r", "w", vs[source], side=side)
        return
    got = snap.sssp("r", "w", vs[source], side=side)
    order = {v: i for i, v in enumerate(vs)}
    gd = {order[v]: d for v, d in zip(got["vertices"].tolist(), got["distance"].tolist())}
    assert gd == want
    assert got["distance"].dtype == np.float64


def test_unreachable_vertices_are_absent_and_source_is_zero():
    db = nodus.Database()
    vs = build(db, 4, [(0, 1), (1, 2)], [0, 5, -2, 1])
    got = db.snapshot().sssp("r", "w", vs[0])
    assert dict(zip(got["vertices"].tolist(), got["distance"].tolist())) == {vs[0]: 0.0, vs[1]: 5.0, vs[2]: 3.0}


def test_negative_cycle_and_bad_column_errors():
    db = nodus.Database()
    vs = build(db, 2, [(0, 1), (1, 0)], [-1, -1])
    snap = db.snapshot()
    with pytest.raises(nodus.NegativeCycleError):
        snap.sssp("r", "w", vs[0])
    with pytest.raises(nodus.NodusError):  # NegativeCycleError is a NodusError
        snap.sssp("r", "w", vs[1])
    with pytest.raises(KeyError):
        snap.sssp("r", "nope", vs[0])
    with pytest.raises(ValueError):
        snap.sssp("r", "w", vs[0], side="middle")

    db2 = nodus.Database()
    vs2 = build(db2, 2, [(0, 1)], ["a", "b"])
    with pytest.raises(ValueError):
        db2.snapshot().sssp("r", "w", vs2[0])
