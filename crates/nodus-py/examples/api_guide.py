"""Every Python code sample in docs/api-guide.md is a contiguous excerpt of this file, and
scripts/check-api-guide.py fails if one is not. Run it after `maturin develop`:

    python crates/nodus-py/examples/api_guide.py

Each section asserts what the guide says.
"""

import multiprocessing
import os
import tempfile
import threading

import nodus


# [py-fixture]
def build():
    db = nodus.Database()
    ids = {}
    with db.write() as txn:  # commits on normal exit, aborts if the block raises
        txn.declare_relation("knows")
        txn.declare_relation("works_at")
        txn.declare_identified_relation("sent")
        txn.declare_hyper_relation("meeting", ["organizer", "attendee"])

        people = [
            ("alice", 30, "Zurich", True), ("bob", 41, "Zurich", True),
            ("carol", 29, None, False), ("dave", 35, "Bern", True),
            ("erin", 52, "Bern", False), ("frank", 23, "Geneva", True),
            ("grace", 44, "Zurich", True), ("heidi", 38, "Geneva", True),
        ]
        for name, age, city, active in people:
            v = txn.add_vertex()
            txn.set_label(v, "Person")
            txn.set_property(v, "name", name)
            txn.set_property(v, "age", age)
            if city is not None:  # carol has no city at all
                txn.set_property(v, "city", city)
            txn.set_property(v, "active", active)
            ids[name] = v
        for name in ["acme", "globex", "initech"]:
            v = txn.add_vertex()
            txn.set_label(v, "Org")
            txn.set_property(v, "name", name)
            ids[name] = v
        for name in ["graphs", "algebra", "storage"]:
            v = txn.add_vertex()
            txn.set_label(v, "Topic")
            txn.set_property(v, "name", name)
            ids[name] = v

        for s, t in [("alice", "bob"), ("alice", "carol"), ("bob", "carol"), ("carol", "dave"),
                     ("dave", "erin"), ("erin", "frank"), ("frank", "grace"), ("grace", "heidi")]:
            txn.add_edge("knows", ids[s], ids[t])
        for s, t in [("alice", "acme"), ("bob", "acme"), ("carol", "globex"), ("dave", "globex"),
                     ("erin", "initech"), ("frank", "acme"), ("grace", "globex"), ("heidi", "initech")]:
            txn.add_edge("works_at", ids[s], ids[t])

        sent_ab = [txn.add_identified_edge("sent", ids["alice"], ids["bob"]) for _ in range(2)]
        txn.add_identified_edge("sent", ids["bob"], ids["carol"])
        txn.add_identified_edge("sent", ids["carol"], ids["alice"])

        meetings = [
            txn.add_hyperedge("meeting", {"organizer": [ids[o]], "attendee": [ids[a] for a in att]})
            for o, att in [("alice", ["bob", "carol"]), ("bob", ["carol", "dave"]), ("alice", ["dave", "erin"])]
        ]
    return db, ids, sent_ab, meetings
# [/py-fixture]


def open_save_load():
    # [py-open-save-load]
    db = nodus.Database()  # in memory
    with db.write() as txn:
        txn.declare_relation("knows")
        a, b = txn.add_vertex(), txn.add_vertex()
        txn.add_edge("knows", a, b)

    with tempfile.TemporaryDirectory() as tmp:
        seq = db.save(os.path.join(tmp, "ckpt"))  # checkpoint sequence number
        db2 = nodus.Database.load(os.path.join(tmp, "ckpt"))
        assert db2.snapshot().vertex_count() == 2
        assert db.save(os.path.join(tmp, "ckpt")) > seq
        # A directory with no checkpoint loads as an empty database.
        assert nodus.Database.load(os.path.join(tmp, "new")).snapshot().vertex_count() == 0
    # [/py-open-save-load]


def durable_compaction_gql():
    # [py-durable]
    with tempfile.TemporaryDirectory() as tmp:
        path = os.path.join(tmp, "db")
        db = nodus.Database.open(path)  # durable: every commit is logged before it is published
        assert db.is_durable and db.needs_reopen is None
        with db.write() as txn:
            txn.declare_relation("knows")
            a, b = txn.add_vertex(), txn.add_vertex()
            txn.add_edge("knows", a, b)
        assert db.wal_bytes > 0
        db.checkpoint()  # fold the log into a new checkpoint
        del db  # one opener per directory: drop it before reopening
        db = nodus.Database.open(path)
        assert db.snapshot().vertex_count() == 2
    # [/py-durable]

    # [py-compact]
    db = nodus.Database()
    db.set_policy("deferred", min_levels=8)  # cheap commits, compact later
    db.set_slot_reuse("epoch_retired")  # a pinned reader's slots are never re-bound
    assert db.slot_reuse == "epoch_retired"
    report = db.compact()  # off the commit path; returns a dict of counters
    assert report["levels_after"] <= report["levels_before"]
    # [/py-compact]

    # [py-gql]
    db = nodus.Database()
    with db.write() as txn:
        txn.declare_relation("knows")
        a, b = txn.add_vertex(), txn.add_vertex()
        for v, name in ((a, "alice"), (b, "bob")):
            txn.set_label(v, "Person")
            txn.set_property(v, "name", name)
        txn.add_edge("knows", a, b)
    rows = db.query("MATCH (a:Person)-[:knows]->(x) WHERE a.name = 'alice' RETURN x.name")
    assert rows == [{"vertex": b, "name": "bob"}]
    assert db.snapshot().query("MATCH (x:Person) RETURN COUNT(x)") == [{"count": 2}]
    try:
        db.query("MATCH (x RETURN x")
    except nodus.GqlError:  # a NodusError subclass
        pass
    # [/py-gql]


def crud():
    # [py-crud]
    db = nodus.Database()
    with db.write() as txn:
        txn.declare_relation("knows")
        txn.declare_identified_relation("sent")
        a, b = txn.add_vertex(), txn.add_vertex()  # ids are plain ints
        txn.set_label(a, "Person")
        txn.set_property(a, "name", "alice")
        txn.set_property(a, "age", 30)
        txn.set_property(a, "seen", nodus.Timestamp(1_700_000_000_123))  # an instant, not an int
        txn.set_property(a, "age", None)  # None clears the value
        assert txn.get_property(a, "age") is None

        assert txn.add_edge("knows", a, b) is True
        assert txn.add_edge("knows", a, b) is False  # already there
        e1 = txn.add_identified_edge("sent", a, b)
        e2 = txn.add_identified_edge("sent", a, b)  # parallel edge, distinct id
        assert e1 != e2
        assert txn.remove_identified_edge("sent", a, b, e1)
        txn.remove_vertex(b)  # removes its edges and memberships too

    s = db.snapshot()
    assert s.vertices() == [a]
    assert s.labels_of(a) == ["Person"]
    assert isinstance(s.get_property(a, "seen"), nodus.Timestamp)
    try:
        s.get_property(b, "name")
    except nodus.StaleIdError:
        pass  # the id of a removed vertex is stale
    else:
        raise AssertionError("expected StaleIdError")
    # [/py-crud]


def hyperedges():
    # [py-hyperedges]
    db = nodus.Database()
    with db.write() as txn:
        txn.declare_hyper_relation("meeting", ["organizer", "attendee"])
        a, b, c, d = (txn.add_vertex() for _ in range(4))
        m = txn.add_hyperedge("meeting", {"organizer": [a], "attendee": [b, c]})
        assert txn.add_member("meeting", m, "attendee", d)
        assert txn.remove_member("meeting", m, "attendee", c)
        assert txn.members("meeting", m, "attendee") == [b, d]
        try:
            txn.add_member("meeting", m, "chair", a)  # undeclared role
        except KeyError:
            pass
        else:
            raise AssertionError("expected KeyError")

    s = db.snapshot()
    assert s.roles("meeting") == ["organizer", "attendee"]
    assert s.incident("meeting", a, "organizer") == [m]

    with db.write() as txn:  # bulk form
        ids = txn.add_hyperedges_batch("meeting", [{"organizer": [b], "attendee": [a]}, {"organizer": [d]}])
        txn.remove_hyperedge("meeting", ids[1])
    # [/py-hyperedges]


def golden_queries():
    db, ids, sent_ab, meetings = build()
    s = db.snapshot()
    alice, bob, carol, dave = ids["alice"], ids["bob"], ids["carol"], ids["dave"]
    erin, frank, grace, heidi, acme = ids["erin"], ids["frank"], ids["grace"], ids["heidi"], ids["acme"]

    # [py-gq-01-06]
    # GQ-01: label filter. Results are in slot (creation) order.
    people = s.with_label("Person").vertices()
    assert people == [alice, bob, carol, dave, erin, frank, grace, heidi]

    # GQ-02: counts. The Python builder is lazy: an unknown label raises at the terminal.
    assert s.with_label("Org").count() == 3
    try:
        s.with_label("Nonexistent").count()
    except KeyError:
        pass

    # GQ-03, GQ-04: Ne does not match a null, so carol (no city) is excluded.
    assert s.with_label("Person").filter_mask("city", nodus.eq("Zurich")).vertices() == [alice, bob, grace]
    assert s.with_label("Person").filter_mask("city", nodus.ne("Zurich")).vertices() == [dave, erin, frank, heidi]

    # GQ-05, GQ-06: null tests.
    assert s.with_label("Person").filter_mask("city", nodus.is_null()).vertices() == [carol]
    assert s.with_label("Person").filter_mask("age", nodus.is_not_null()).count() == 8
    assert s.with_label("Org").filter_mask("age", nodus.is_not_null()).vertices() == []
    # [/py-gq-01-06]

    # [py-gq-07-13]
    # GQ-07: one hop forward ("out"); the snapshot also answers directly.
    assert s.from_vertices([alice]).expand("knows", "out").vertices() == [bob, carol]
    assert s.neighbours_out("knows", alice) == [bob, carol]
    assert s.degree_out("knows", alice) == 2

    # GQ-08: walks of length 1..=2.  GQ-09: exactly 2.  GQ-10: max_hops=None is unbounded.
    from_alice = s.from_vertices([alice])
    assert from_alice.reach(["knows"], 1, 2, "out").vertices() == [bob, carol, dave]
    assert from_alice.reach(["knows"], 2, 2, "out").vertices() == [carol, dave]
    assert from_alice.reach(["knows"], 1, None, "out").vertices() == [bob, carol, dave, erin, frank, grace, heidi]

    # GQ-11: reverse direction is "in".
    assert s.from_vertices([carol]).expand("knows", "in").vertices() == [alice, bob]
    assert s.degree_in("knows", carol) == 2

    # GQ-12: the bound is on walk length: carol is 4 reverse hops from grace.
    assert s.from_vertices([grace]).reach(["knows"], 1, 3, "in").vertices() == [dave, erin, frank]
    assert s.from_vertices([grace]).reach(["knows"], 1, 4, "in").vertices() == [carol, dave, erin, frank]

    # GQ-13: several relations in one step are a union.
    assert from_alice.reach(["knows", "works_at"], 1, 1, "out").vertices() == [bob, carol, acme]
    # [/py-gq-07-13]

    # [py-gq-14-15]
    # GQ-14: intersection.  GQ-15: union.
    near_alice = s.from_vertices([alice]).reach(["knows"], 1, 2, "out")
    zurich = s.with_label("Person").filter_mask("city", nodus.eq("Zurich"))
    assert near_alice.intersect(zurich).vertices() == [bob]

    geneva = s.with_label("Person").filter_mask("city", nodus.eq("Geneva"))
    one_hop = s.from_vertices([alice]).expand("knows", "out")
    assert one_hop.union(geneva).vertices() == [bob, carol, frank, heidi]
    # [/py-gq-14-15]

    # [py-gq-16-19]
    # GQ-16: hyperedges where alice organises, then also hosts bob.
    organised = s.hyperedges_where("meeting", "organizer", alice)
    assert organised.edges() == [meetings[0], meetings[2]]
    assert organised.and_role("attendee", bob).edges() == [meetings[0]]

    # GQ-17: or_role is a union; members() collects a role across the result.
    q = organised.or_role("attendee", dave)
    assert q.edges() == meetings
    assert q.members("attendee") == [bob, carol, dave, erin]

    # GQ-18: co-membership, frontier form (the default).
    co = s.from_vertices([alice]).comembership("meeting", "organizer", "attendee")
    assert co.vertices() == [bob, carol, dave, erin]

    # GQ-19: the guarded matrix form agrees, or refuses and says by how much.
    matrix = s.from_vertices([alice]).comembership("meeting", "organizer", "attendee", "matrix")
    assert matrix.vertices() == [bob, carol, dave, erin]
    try:
        s.from_vertices([alice]).comembership("meeting", "organizer", "attendee", "matrix", budget=1).vertices()
    except nodus.CardinalityGuardError as e:
        assert "estimate 6" in str(e) and "budget 1" in str(e)
    else:
        raise AssertionError("expected CardinalityGuardError")
    # [/py-gq-16-19]

    # [py-gq-20-21]
    # GQ-20: gather vertex properties into rows (dicts that also carry the row's "vertex").
    rows = s.from_vertices([alice]).reach(["knows"], 1, 2, "out").gather(["name", "age"]).rows()
    assert rows[0] == {"vertex": bob, "name": "bob", "age": 41}
    names = s.from_vertices([alice]).reach(["knows"], 1, 2, "out").gather(["name", "age"]).project(["name"]).limit(2)
    assert names.rows() == [{"vertex": bob, "name": "bob"}, {"vertex": carol, "name": "carol"}]

    # GQ-21: an identified relation keeps parallel edges apart...
    assert s.edges_between("sent", alice, bob) == sent_ab
    # ...while the adjacency view collapses them, and degree_out counts edges.
    assert s.neighbours_out("sent", alice) == [bob]
    assert s.degree_out("sent", alice) == 2
    assert s.edges_between("sent", bob, alice) == []  # direction matters
    # [/py-gq-20-21]

    # [py-gq-22]
    # GQ-22: aggregation. Kernel results are dicts of NumPy arrays.
    stats = s.degree_stats("knows")
    assert (stats["out"]["max"], stats["in"]["max"], stats["out"]["min"]) == (2, 2, 0)
    assert int(stats["out_degree"].sum()) == 8
    assert s.triangle_count("knows") == 1
    assert s.triangle_count("works_at") == 0
    assert s.with_label("Person").filter_mask("active", nodus.eq(True)).count() == 6
    # [/py-gq-22]

    # [py-gq-23]
    # GQ-23: a relational step between two algebraic ones. gather() binds (set -> rows),
    # collect() collects (rows -> set). plan() returns the engine's plan, one string per step.
    q = (
        s.with_label("Person")
        .filter_mask("city", nodus.eq("Zurich"))
        .gather(["name"])
        .collect()
        .expand("knows", "out")
    )
    assert q.vertices() == [bob, carol, heidi]
    assert [p.split(" ")[0] for p in q.plan()] == ["LabelScan", "FilterMask", "Gather", "Collect", "Expand"]
    print(q.explain())  # the same plan, rendered by executor phase
    # [/py-gq-23]

    # [py-gq-24]
    # GQ-24: a relational predicate picks the seed of a real GraphBLAS kernel.
    seed = s.with_label("Person").filter_mask("age", nodus.eq(30)).vertices()
    assert seed == [alice]
    view = s.live_view("knows")  # built once...
    bfs = view.bfs(seed[0])  # ...used for BFS...
    levels = dict(zip(bfs["vertices"].tolist(), bfs["level"].tolist()))
    assert (levels[alice], levels[carol], levels[heidi]) == (0, 1, 6)
    assert acme not in levels  # not reachable over `knows`
    pr = view.pagerank()  # ...and for PageRank
    rank = dict(zip(pr["vertices"].tolist(), pr["rank"].tolist()))
    assert rank[heidi] > rank[alice]
    # [/py-gq-24]


def analytics():
    db, ids, _, _ = build()
    s = db.snapshot()
    # [py-analytics]
    view = s.live_view("knows")  # one view, several kernels
    assert view.is_square and view.nnz == 8
    cc = view.connected_components()
    assert len(set(cc["component"].tolist())) == 7  # the 8-person chain plus 6 isolated vertices
    assert view.triangle_count() == 1
    pr = view.pagerank(damping=0.85, tolerance=1e-9, max_iterations=100)
    assert abs(float(pr["rank"].sum()) - 1.0) < 1e-6

    hv = s.hyper_live_view("meeting", ["organizer", "attendee"])
    assert len(hv.hyperdegree()["hyperedges"]) == 3
    sc = hv.s_components(s=1, side="hyperedges")
    assert sc["component_count"] == 1
    try:
        hv.triangle_count()  # a vertex-graph kernel on a hyper view
    except nodus.ViewError:
        pass
    else:
        raise AssertionError("expected ViewError")
    # [/py-analytics]


def csr():
    db, *_ = build()
    s = db.snapshot()
    # [py-csr]
    m = s.csr("knows")
    assert m.nnz == 8 and m.zero_copy
    assert m.indptr.dtype.name == "uint64" and not m.indptr.flags.writeable
    sp = m.to_scipy()  # needs SciPy; SciPy may recast the index arrays to int32
    assert sp.shape == m.shape and sp.nnz == 8
    # [/py-csr]


def interchange():
    with tempfile.TemporaryDirectory() as tmp:
        p = lambda name: os.path.join(tmp, name)  # noqa: E731
        # [py-matrix-market]
        with open(p("g.mtx"), "w") as f:
            f.write("%%MatrixMarket matrix coordinate pattern general\n3 3 2\n1 2\n2 3\n")
        db = nodus.Database()
        r = nodus.import_matrix_market(db, p("g.mtx"), "links")
        assert r["edges"] == 2 and len(r["vertices"]) == 3  # index i (1-based) is r["vertices"][i - 1]
        nodus.export_matrix_market(db.snapshot(), p("out.mtx"), "links")  # field="pattern", symmetric=False

        with open(p("bad.mtx"), "w") as f:
            f.write("%%MatrixMarket matrix coordinate pattern general\n3 3 1\n9 1\n")
        try:
            nodus.import_matrix_market(nodus.Database(), p("bad.mtx"), "links")
        except nodus.FormatError as e:
            assert "ids" in str(e)  # the stage that rejected it
        # [/py-matrix-market]

        # [py-csv]
        with open(p("v.csv"), "w") as f:
            f.write("id,name,age,:label\nu1,alice,30,Person\nu2,bob,41,Person\n")
        with open(p("e.csv"), "w") as f:
            f.write("src,dst\nu1,u2\n")
        db = nodus.Database()
        r = nodus.import_csv(db, p("v.csv"), p("e.csv"), "knows", types={"age": "int"})
        alice = r["vertices"]["u1"]  # external id -> vertex id
        s = db.snapshot()
        assert s.get_property(alice, "age") == 30 and s.has_label(alice, "Person")
        assert nodus.export_csv(s, p("v2.csv"), p("e2.csv"), "knows") == (2, 1)
        # [/py-csv]

        # [py-hif]
        with open(p("g.hif.json"), "w") as f:
            f.write('{"network-type": "undirected", "nodes": [{"node": "a"}, {"node": "b"}],'
                    ' "edges": [{"edge": "e1"}],'
                    ' "incidences": [{"edge": "e1", "node": "a"}, {"edge": "e1", "node": "b"}]}')
        db = nodus.Database()
        r = nodus.import_hif(db, p("g.hif.json"), "collab")
        assert r["roles"] == ["member"] and r["incidences"] == 2
        assert nodus.export_hif(db.snapshot(), p("out.hif.json"), "collab") == 2
        # [/py-hif]


def snapshots_and_transactions():
    # [py-snapshots]
    db = nodus.Database()
    with db.write() as txn:
        txn.declare_relation("r")
        txn.add_vertex()
    before = db.snapshot()  # O(1), immutable
    with db.write() as txn:
        txn.add_vertex()
    assert before.vertex_count() == 1 and db.snapshot().vertex_count() == 2
    assert db.snapshot().epoch > before.epoch
    # [/py-snapshots]

    # [py-transactions]
    # Python never blocks on a second writer: write() raises WriterBusyError instead.
    txn = db.write()
    try:
        db.write()
    except nodus.WriterBusyError:
        pass
    else:
        raise AssertionError("expected WriterBusyError")
    txn.add_vertex()
    txn.abort()  # or leave a `with` block by raising: nothing is published
    assert db.snapshot().vertex_count() == 2

    try:
        with db.write() as txn:
            txn.add_vertex()
            raise RuntimeError("changed my mind")
    except RuntimeError:
        pass
    assert db.snapshot().vertex_count() == 2

    db.set_policy("size_tiered", fanout=4, min_levels=2)
    assert db.policy == ("size_tiered", 4, 2)
    db.set_policy("every_commit")
    assert db.policy == "every_commit"
    # [/py-transactions]


def threads():
    db, ids, _, _ = build()
    alice, bob, carol = ids["alice"], ids["bob"], ids["carol"]
    # [py-threads]
    snap = db.snapshot()
    out = []
    ts = [threading.Thread(target=lambda: out.append(snap.neighbours_out("knows", alice))) for _ in range(4)]
    for t in ts:
        t.start()
    for t in ts:
        t.join()
    assert out == [[bob, carol]] * 4
    # [/py-threads]


def _worker(path):
    import nodus as n

    db = n.Database.load(path)  # each worker opens its own database
    return db.snapshot().vertex_count()


def processes():
    db, *_ = build()
    with tempfile.TemporaryDirectory() as tmp:
        ckpt = os.path.join(tmp, "ckpt")
        db.save(ckpt)
        # [py-spawn]
        ctx = multiprocessing.get_context("spawn")  # supported; "fork" with an open Database is refused
        with ctx.Pool(2) as pool:
            assert pool.map(_worker, [ckpt, ckpt]) == [14, 14]
        # [/py-spawn]


def sssp():
    db, ids, _, _ = build()
    s = db.snapshot()
    alice, bob, carol, dave = ids["alice"], ids["bob"], ids["carol"], ids["dave"]
    # [py-sssp]
    # Weighted shortest paths over "knows"; with side="target" the edge u -> v weighs the `age` at v.
    r = s.sssp("knows", "age", alice, side="target")
    dist = dict(zip(r["vertices"].tolist(), r["distance"].tolist()))
    assert dist[alice] == 0.0 and dist[bob] == 41.0
    assert dist[carol] == 29.0 and dist[dave] == 64.0  # alice -> carol beats alice -> bob -> carol
    try:
        s.sssp("knows", "city", alice)  # a string column cannot be a weight
    except ValueError:
        pass
    else:
        raise AssertionError("expected ValueError")
    # [/py-sssp]


def joins():
    db, *_ = build()
    s = db.snapshot()
    # [py-join]
    everyone = s.with_label("Person").gather(["name", "city"])
    zurich = s.with_label("Person").filter_mask("city", nodus.eq("Zurich")).gather(["name", "city"])
    inner = everyone.join(zurich, "city", "city")  # kind="inner" is the default
    assert inner.count() == 9  # 3 Zurich people x 3 Zurich people
    left = everyone.join(zurich, "city", "city", kind="left")  # inner / left / right / full
    assert left.count() == 9 + 5  # + dave, erin, frank, heidi, and carol (null key)
    padded = [r for r in left.rows() if r["right"] is None]  # None marks the padded side
    assert len(padded) == 5 and all(r["left"] is not None for r in padded)
    assert left.right_columns() == ["name", "city"]
    try:
        everyone.join(zurich, "nope", "city").rows()  # a key that was not gathered
    except ValueError:
        pass
    else:
        raise AssertionError("expected ValueError")
    # [/py-join]


def errors():
    db, ids, _, _ = build()
    s = db.snapshot()
    # [py-errors]
    try:
        s.neighbours_out("friends", ids["alice"])
    except KeyError:  # UnknownName / UnknownRole
        pass
    try:
        s.degree_out("knows", 2**63)
    except nodus.StaleIdError:  # a NodusError subclass
        pass
    try:
        with db.write() as txn:
            txn.declare_relation("knows")  # name already taken
    except ValueError:  # NameAlreadyExists, InvalidRoles, UngatheredColumn, WrongRelationKind
        pass
    assert issubclass(nodus.StaleIdError, nodus.NodusError)
    # [/py-errors]


if __name__ == "__main__":
    open_save_load()
    durable_compaction_gql()
    crud()
    hyperedges()
    golden_queries()
    analytics()
    csr()
    interchange()
    snapshots_and_transactions()
    threads()
    processes()
    sssp()
    joins()
    errors()
    print("api_guide.py: all sections passed")
