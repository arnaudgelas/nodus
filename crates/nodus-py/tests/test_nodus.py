"""pytest suite for the `nodus` Python module (T-094). Run after `maturin develop`."""

import json
import os
import pathlib

import numpy as np
import pytest

import nodus

FIXTURES = pathlib.Path(__file__).parent / "fixtures"


def build_sample(db):
    with db.write() as txn:
        txn.declare_relation("knows")
        txn.declare_identified_relation("sent")
        txn.declare_hyper_relation("meeting", ["organizer", "attendee"])
        a, b, c = txn.add_vertex(), txn.add_vertex(), txn.add_vertex()
        for v, name in ((a, "alice"), (b, "bob"), (c, "carol")):
            txn.set_label(v, "Person")
            txn.set_property(v, "name", name)
        txn.set_property(a, "age", 30)
        txn.set_property(b, "age", 41)
        txn.add_edge("knows", a, b)
        txn.add_edge("knows", b, c)
        e = txn.add_identified_edge("sent", a, c)
        m = txn.add_hyperedge("meeting", {"organizer": [a], "attendee": [b, c]})
    return a, b, c, e, m


def test_crud_and_reads():
    db = nodus.Database()
    a, b, c, e, m = build_sample(db)
    s = db.snapshot()
    assert s.epoch == 1
    assert s.vertices() == [a, b, c]
    assert s.vertex_count() == 3
    assert s.relations() == [("knows", "structural"), ("sent", "identified")]
    assert s.hyper_relations() == ["meeting"]
    assert s.roles("meeting") == ["organizer", "attendee"]
    assert s.columns() == ["age", "name"]
    assert s.labels() == ["Person"]
    assert s.has_label(a, "Person") and s.labels_of(a) == ["Person"]
    assert s.get_property(a, "age") == 30
    assert s.get_property(c, "age") is None
    assert s.get_property(b, "name") == "bob"
    assert s.neighbours_out("knows", a) == [b]
    assert s.neighbours_in("knows", c) == [b]
    assert s.degree_out("knows", b) == 1 and s.degree_in("knows", a) == 0
    assert s.has_edge("knows", a, b) and not s.has_edge("knows", b, a)
    assert s.edges_between("sent", a, c) == [e]
    assert s.incident("meeting", a, "organizer") == [m]
    assert s.members("meeting", m, "attendee") == [b, c]
    assert s.is_member("meeting", m, "organizer", a)
    assert s.slot_of(a) == 0 and s.vertex_at_slot(0) == a and s.vertex_at_slot(9) is None
    assert s.reach(["knows"], [a], min_hops=1, max_hops=2) == [b, c]
    assert s.reach(["knows"], [a], min_hops=1, max_hops=None) == [b, c]
    rows = s.gather([c, a], ["name"])
    assert rows == [{"vertex": a, "name": "alice"}, {"vertex": c, "name": "carol"}]


def test_txn_context_manager_commits_and_aborts():
    db = nodus.Database()
    with db.write() as txn:
        v = txn.add_vertex()
    assert db.snapshot().contains_vertex(v)

    with pytest.raises(RuntimeError, match="boom"):
        with db.write() as txn:
            ghost = txn.add_vertex()
            txn.remove_vertex(v)
            raise RuntimeError("boom")
    s = db.snapshot()
    assert s.contains_vertex(v)  # the removal was aborted
    assert not s.contains_vertex(ghost)
    assert s.epoch == 1

    txn = db.write()
    with pytest.raises(nodus.WriterBusyError):
        db.write()
    txn.abort()
    with db.write() as txn2:
        txn2.add_vertex()
    assert db.snapshot().vertex_count() == 2


def test_errors_map_to_python_exceptions():
    db = nodus.Database()
    a, b, c, e, m = build_sample(db)
    with db.write() as txn:
        txn.remove_vertex(c)
    s = db.snapshot()
    with pytest.raises(nodus.StaleIdError):
        s.get_property(c, "age")
    with pytest.raises(KeyError):
        s.neighbours_out("nope", a)
    with pytest.raises(KeyError):
        s.incident("meeting", a, "chair")
    with pytest.raises(ValueError):
        s.edges_between("knows", a, b)
    with db.write() as txn:
        with pytest.raises(ValueError):
            txn.declare_relation("knows")
        with pytest.raises(ValueError):
            txn.declare_hyper_relation("h", [])
        with pytest.raises(TypeError):
            txn.set_property(a, "x", object())
    assert issubclass(nodus.StaleIdError, nodus.NodusError)


def test_query_builder_mirrors_rust_ir():
    db = nodus.Database()
    a, b, c, e, m = build_sample(db)
    s = db.snapshot()
    q = s.with_label("Person").filter_mask("name", nodus.eq("alice")).reach(["knows"], min_hops=1, max_hops=2)
    assert q.vertices() == [b, c]
    assert q.count() == 2
    rows = q.gather(["name", "age"]).project(["name"]).limit(1).rows()
    assert rows == [{"vertex": b, "name": "bob"}]
    # The plan is the engine's IR, recorded by the same typed builder Rust uses (compare with
    # `crates/nodus/tests/no_graphblas_in_api.rs`, which asserts QuerySpec plan == typed plan).
    plan = q.plan()
    assert plan == [
        'LabelScan { column: "@label:Person", predicate: Eq(Bool(true)) }',
        'FilterMask { column: "name", predicate: Eq(String("alice")) }',
        'Reach { relations: ["knows"], min: 1, max: Bounded(2), dir: Forward }',
    ]
    assert "Algebraic" in q.explain() or "algebraic" in q.explain().lower()
    co = s.from_vertices([a]).comembership("meeting", "organizer", "attendee")
    assert co.vertices() == [b, c]
    co_m = s.from_vertices([a]).comembership("meeting", "organizer", "attendee", form="matrix")
    assert co_m.vertices() == [b, c]
    with pytest.raises(nodus.CardinalityGuardError):
        s.from_vertices([a]).comembership("meeting", "organizer", "attendee", form="matrix", budget=1).vertices()
    he = s.from_vertices([a]).hyper_expand("meeting", "organizer", "attendee")
    assert he.vertices() == [b, c]
    both = s.from_vertices([a, b]).intersect(s.from_vertices([b, c])).union(s.from_vertices([a]))
    assert both.vertices() == [a, b]
    assert both.plan()[1].startswith("Intersect")
    with pytest.raises(ValueError):
        s.from_vertices([a]).limit(1).vertices()  # limit before gather is a shape error
    with pytest.raises(ValueError):
        s.from_vertices([a]).rows()
    h = s.hyperedges_where("meeting", "organizer", a).and_role("attendee", b)
    assert h.edges() == [m] and h.members("attendee") == [b, c] and h.count() == 1
    assert h.plan()[0].startswith("From")
    assert s.hyperedges_where("meeting", "organizer", b).count() == 0


def test_save_and_load(tmp_path):
    db = nodus.Database()
    a, b, c, e, m = build_sample(db)
    path = str(tmp_path / "ckpt")
    assert db.save(path) == 0
    assert db.save(path) == 1
    db2 = nodus.Database.load(path)
    s = db2.snapshot()
    assert s.vertices() == [a, b, c]
    assert s.neighbours_out("knows", a) == [b]
    assert s.edges_between("sent", a, c) == [e]
    assert s.members("meeting", m, "attendee") == [b, c]
    assert s.get_property(b, "age") == 41
    assert s.has_label(c, "Person")
    empty = nodus.Database.load(str(tmp_path / "fresh"))
    assert empty.snapshot().vertex_count() == 0


def test_policy():
    db = nodus.Database()
    assert db.policy == "every_commit"
    db.set_policy("size_tiered", fanout=4, min_levels=3)
    assert db.policy == ("size_tiered", 4, 3)
    with pytest.raises(ValueError):
        db.set_policy("size_tiered", min_levels=1)
    with pytest.raises(ValueError):
        db.set_policy("bogus")


def test_csr_export_is_zero_copy_under_every_commit():
    db = nodus.Database()
    a, b, c, e, m = build_sample(db)
    s = db.snapshot()
    csr = s.csr("knows")
    assert csr.zero_copy is True
    assert csr.level_count == 1
    assert csr.shape == (16, 16)
    assert csr.nnz == 2
    indptr, indices = csr.indptr, csr.indices
    assert indptr.dtype == np.uint64 and indices.dtype == np.uint64
    assert indptr.shape == (17,) and indices.shape == (2,)
    assert indices.tolist() == [1, 2]
    assert indptr[:4].tolist() == [0, 1, 2, 2]
    # The zero-copy proof: NumPy's data pointer is the Rust-side pointer.
    rust_indptr_ptr, rust_indices_ptr = csr._debug_data_ptrs()
    assert indptr.__array_interface__["data"][0] == rust_indptr_ptr
    assert indices.__array_interface__["data"][0] == rust_indices_ptr
    # A second access hands out the same memory (no copy per call either).
    assert csr.indptr.__array_interface__["data"][0] == rust_indptr_ptr
    # The base object keeps the engine memory alive, and the arrays are read-only.
    assert indptr.base is csr
    assert not indptr.flags.writeable
    with pytest.raises(ValueError):
        indices[0] = 5
    assert csr.values is None
    # The arrays outlive the snapshot handle and the database handle.
    del s, db, csr
    assert indices.tolist() == [1, 2]

    db = nodus.Database()
    a, b, c, e, m = build_sample(db)
    s = db.snapshot()
    ident = s.csr("sent")
    assert ident.values.tolist() == [e]
    inc = s.incidence_csr("meeting", "attendee")
    assert inc.zero_copy and inc.nnz == 2
    assert inc.indices.tolist() == [s.hyperedge_slot_of(m)] * 2
    assert inc.indptr[:4].tolist() == [0, 0, 1, 2]
    with pytest.raises(KeyError):
        s.incidence_csr("meeting", "chair")


def test_csr_export_merges_levels_under_size_tiered():
    db = nodus.Database()
    db.set_policy("size_tiered", fanout=1, min_levels=8)
    with db.write() as txn:
        txn.declare_relation("r")
        vs = [txn.add_vertex() for _ in range(4)]
    for k in range(3):
        with db.write() as txn:
            txn.add_edge("r", vs[k], vs[k + 1])
    csr = db.snapshot().csr("r")
    assert csr.level_count > 1
    assert csr.zero_copy is False  # a Rust merge ran; the arrays are the merge's output
    # Still backed by Rust memory owned by the view (no per-access copy), still read-only.
    p0 = csr.indptr.__array_interface__["data"][0]
    assert p0 == csr._debug_data_ptrs()[0]
    assert csr.indices.tolist() == [1, 2, 3]
    assert csr.indptr[:5].tolist() == [0, 1, 2, 3, 3]


def test_to_scipy():
    scipy_sparse = pytest.importorskip("scipy.sparse")
    db = nodus.Database()
    a, b, c, e, m = build_sample(db)
    s = db.snapshot()
    csr = s.csr("knows")
    mat = csr.to_scipy()
    assert isinstance(mat, scipy_sparse.csr_matrix)
    assert mat.shape == (16, 16)
    assert mat.nnz == 2
    assert mat[s.slot_of(a), s.slot_of(b)] and not mat[s.slot_of(b), s.slot_of(a)]
    # Report (do not assert) whether SciPy kept our buffers or re-cast them; SciPy chooses the
    # index dtype itself (int32 when the shape fits), which forces a copy.
    kept = mat.indptr.__array_interface__["data"][0] == csr._debug_data_ptrs()[0]
    print(f"scipy kept engine buffers: {kept}; scipy index dtype: {mat.indptr.dtype}")
    inc = s.incidence_csr("meeting", "attendee").to_scipy()
    assert inc.sum() == 2


def test_import_hif(tmp_path):
    db = nodus.Database()
    report = nodus.import_hif(db, str(FIXTURES / "small.hif.json"))
    assert report["hyper_relation"] == "hif"
    assert report["roles"] == ["head", "tail", "member"]
    assert set(report["vertices"]) == {"alice", "bob", "carol", "7", "dave"}
    assert set(report["hyperedges"]) == {"e1", "e2", "e3"}
    assert report["incidences"] == 7
    assert report["skipped_edge_attrs"] == 1  # e1.weight
    assert report["skipped_node_attrs"] == 1  # bob.tags (a list)
    s = db.snapshot()
    v = report["vertices"]
    assert s.get_property(v["alice"], nodus.HIF_ID_COLUMN) == "alice"
    assert s.get_property(v["7"], nodus.HIF_ID_COLUMN) == 7
    assert s.get_property(v["alice"], "age") == 30
    assert s.get_property(v["7"], "score") == 0.5
    e1 = report["hyperedges"]["e1"]
    assert s.members("hif", e1, "head") == [v["alice"]]
    assert sorted(s.members("hif", e1, "tail")) == sorted([v["bob"], v["carol"]])
    assert sorted(s.members("hif", report["hyperedges"]["e3"], "member")) == sorted([v["alice"], v["dave"]])
    # Role intersection over the imported hypergraph.
    q = s.hyperedges_where("hif", "head", v["alice"]).and_role("tail", v["bob"])
    assert q.edges() == [e1]

    # Staged validation: schema, then ids; a rejected document leaves the database untouched.
    bad_schema = tmp_path / "bad_schema.json"
    bad_schema.write_text(json.dumps({"incidences": [{"edge": "e"}]}))
    with pytest.raises(nodus.HifError, match="schema"):
        nodus.import_hif(db, str(bad_schema), "h2")
    bad_ids = tmp_path / "bad_ids.json"
    bad_ids.write_text(json.dumps({"edges": [{"edge": "e"}], "incidences": [{"edge": "zzz", "node": "n"}]}))
    with pytest.raises(nodus.HifError, match="ids"):
        nodus.import_hif(db, str(bad_ids), "h2")
    dup = tmp_path / "dup.json"
    dup.write_text(json.dumps({"nodes": [{"node": "n"}, {"node": "n"}], "incidences": []}))
    with pytest.raises(nodus.HifError, match="duplicate node"):
        nodus.import_hif(db, str(dup), "h2")
    with pytest.raises(OSError):
        nodus.import_hif(db, str(tmp_path / "missing.json"), "h2")
    assert db.snapshot().hyper_relations() == ["hif"]
    assert db.snapshot().epoch == 1
