"""T-086: the Python mirror of the 24 golden queries.

Every test here is the same query, on the same fixture, with the same expected result as
``crates/nodus/tests/golden_queries.rs`` and ``docs/golden-queries.md``. If the two ever
disagree, one of the two surfaces has drifted -- that is what this file is for.

LDBC SNB and DBLP/HIF are **not present on this machine** and nothing is downloaded, so the
fixture is built here, deterministically. See ``docs/golden-queries.md`` §1.
"""

import pytest

import nodus

PEOPLE = [
    ("alice", 30, "Zurich", True),
    ("bob", 41, "Zurich", True),
    ("carol", 29, None, False),
    ("dave", 35, "Bern", True),
    ("erin", 52, "Bern", False),
    ("frank", 23, "Geneva", True),
    ("grace", 44, "Zurich", True),
    ("heidi", 38, "Geneva", True),
]
ORGS = ["acme", "globex", "initech"]
TOPICS = ["graphs", "algebra", "storage"]

KNOWS = [
    ("alice", "bob"),
    ("alice", "carol"),
    ("bob", "carol"),
    ("carol", "dave"),
    ("dave", "erin"),
    ("erin", "frank"),
    ("frank", "grace"),
    ("grace", "heidi"),
]
WORKS_AT = [
    ("alice", "acme"),
    ("bob", "acme"),
    ("carol", "globex"),
    ("dave", "globex"),
    ("erin", "initech"),
    ("frank", "acme"),
    ("grace", "globex"),
    ("heidi", "initech"),
]


class Fixture:
    def __init__(self):
        self.db = nodus.Database()
        self.ids = {}
        self.name_of = {}
        self.meetings = []
        self.sent_alice_bob = []
        with self.db.write() as txn:
            txn.declare_relation("knows")
            txn.declare_relation("works_at")
            txn.declare_identified_relation("sent")
            txn.declare_hyper_relation("meeting", ["organizer", "attendee"])

            def vertex(name, label, props):
                v = txn.add_vertex()
                txn.set_label(v, label)
                txn.set_property(v, "name", name)
                for k, val in props.items():
                    if val is not None:
                        txn.set_property(v, k, val)
                self.ids[name] = v
                self.name_of[v] = name
                return v

            for name, age, city, active in PEOPLE:
                vertex(name, "Person", {"age": age, "city": city, "active": active})
            for name in ORGS:
                vertex(name, "Org", {})
            for name in TOPICS:
                vertex(name, "Topic", {})

            for s, t in KNOWS:
                txn.add_edge("knows", self.ids[s], self.ids[t])
            for s, t in WORKS_AT:
                txn.add_edge("works_at", self.ids[s], self.ids[t])

            self.sent_alice_bob.append(txn.add_identified_edge("sent", self.ids["alice"], self.ids["bob"]))
            self.sent_alice_bob.append(txn.add_identified_edge("sent", self.ids["alice"], self.ids["bob"]))
            txn.add_identified_edge("sent", self.ids["bob"], self.ids["carol"])
            txn.add_identified_edge("sent", self.ids["carol"], self.ids["alice"])

            for org, atts in [
                ("alice", ["bob", "carol"]),
                ("bob", ["carol", "dave"]),
                ("alice", ["dave", "erin"]),
            ]:
                self.meetings.append(
                    txn.add_hyperedge(
                        "meeting",
                        {"organizer": [self.ids[org]], "attendee": [self.ids[a] for a in atts]},
                    )
                )

    def names(self, vs):
        return [self.name_of[v] for v in vs]

    def id(self, name):
        return self.ids[name]


@pytest.fixture(scope="module")
def f():
    return Fixture()


@pytest.fixture(scope="module")
def s(f):
    return f.db.snapshot()


# --- GQ-01 .. GQ-06: label filters and property predicates ---------------------------------


def test_gq_01_label_filter(f, s):
    assert f.names(s.with_label("Person").vertices()) == [
        "alice", "bob", "carol", "dave", "erin", "frank", "grace", "heidi",
    ]


def test_gq_02_label_filter_counted_and_unknown_label(f, s):
    assert s.with_label("Org").count() == 3
    assert s.with_label("Topic").count() == 3
    # Parity note: the Rust builder validates eagerly (`with_label` itself returns Err),
    # the Python builder is lazy -- each step only appends to a QuerySpec, so the unknown
    # column surfaces at the terminal instead. Same error, later.
    with pytest.raises(KeyError):
        s.with_label("Nonexistent").count()


def test_gq_03_property_equality(f, s):
    got = s.with_label("Person").filter_mask("city", nodus.eq("Zurich")).vertices()
    assert f.names(got) == ["alice", "bob", "grace"]


def test_gq_04_property_inequality_excludes_null(f, s):
    got = s.with_label("Person").filter_mask("city", nodus.ne("Zurich")).vertices()
    assert f.names(got) == ["dave", "erin", "frank", "heidi"]


def test_gq_05_is_null(f, s):
    got = s.with_label("Person").filter_mask("city", nodus.is_null()).vertices()
    assert f.names(got) == ["carol"]


def test_gq_06_is_not_null(f, s):
    assert len(s.with_label("Person").filter_mask("age", nodus.is_not_null()).vertices()) == 8
    assert s.with_label("Org").filter_mask("age", nodus.is_not_null()).vertices() == []


# --- GQ-07 .. GQ-13: traversal -------------------------------------------------------------


def test_gq_07_one_hop_forward(f, s):
    got = s.from_vertices([f.id("alice")]).expand("knows", "out").vertices()
    assert f.names(got) == ["bob", "carol"]
    assert f.names(s.neighbours_out("knows", f.id("alice"))) == ["bob", "carol"]
    assert s.degree_out("knows", f.id("alice")) == 2


def test_gq_08_bounded_multi_hop(f, s):
    got = s.from_vertices([f.id("alice")]).reach(["knows"], 1, 2, "out").vertices()
    assert f.names(got) == ["bob", "carol", "dave"]


def test_gq_09_exact_hop_count(f, s):
    got = s.from_vertices([f.id("alice")]).reach(["knows"], 2, 2, "out").vertices()
    assert f.names(got) == ["carol", "dave"]


def test_gq_10_unbounded_reach(f, s):
    got = s.from_vertices([f.id("alice")]).reach(["knows"], 1, None, "out").vertices()
    assert f.names(got) == ["bob", "carol", "dave", "erin", "frank", "grace", "heidi"]


def test_gq_11_reverse_one_hop(f, s):
    got = s.from_vertices([f.id("carol")]).expand("knows", "in").vertices()
    assert f.names(got) == ["alice", "bob"]
    assert f.names(s.neighbours_in("knows", f.id("carol"))) == ["alice", "bob"]
    assert s.degree_in("knows", f.id("carol")) == 2


def test_gq_12_reverse_bounded_multi_hop(f, s):
    got = s.from_vertices([f.id("grace")]).reach(["knows"], 1, 3, "in").vertices()
    assert f.names(got) == ["dave", "erin", "frank"]
    four = s.from_vertices([f.id("grace")]).reach(["knows"], 1, 4, "in").vertices()
    assert f.names(four) == ["carol", "dave", "erin", "frank"]


def test_gq_13_multi_relation_reach(f, s):
    got = s.from_vertices([f.id("alice")]).reach(["knows", "works_at"], 1, 1, "out").vertices()
    assert f.names(got) == ["bob", "carol", "acme"]


# --- GQ-14, GQ-15: set algebra -------------------------------------------------------------


def test_gq_14_intersect(f, s):
    zurich = s.with_label("Person").filter_mask("city", nodus.eq("Zurich"))
    near = s.from_vertices([f.id("alice")]).reach(["knows"], 1, 2, "out")
    assert f.names(near.intersect(zurich).vertices()) == ["bob"]


def test_gq_15_union(f, s):
    geneva = s.with_label("Person").filter_mask("city", nodus.eq("Geneva"))
    one_hop = s.from_vertices([f.id("alice")]).expand("knows", "out")
    assert f.names(one_hop.union(geneva).vertices()) == ["bob", "carol", "frank", "heidi"]


# --- GQ-16 .. GQ-19: hyper-relations, roles, co-membership and its guard -------------------


def test_gq_16_role_intersection(f, s):
    q = s.hyperedges_where("meeting", "organizer", f.id("alice"))
    assert q.edges() == [f.meetings[0], f.meetings[2]]
    both = q.and_role("attendee", f.id("bob"))
    assert both.edges() == [f.meetings[0]]
    assert both.count() == 1


def test_gq_17_role_union_and_members(f, s):
    q = s.hyperedges_where("meeting", "organizer", f.id("alice")).or_role("attendee", f.id("dave"))
    assert q.edges() == f.meetings
    assert f.names(q.members("attendee")) == ["bob", "carol", "dave", "erin"]
    assert f.names(q.members("organizer")) == ["alice", "bob"]


def test_gq_18_comembership_frontier(f, s):
    got = s.from_vertices([f.id("alice")]).comembership("meeting", "organizer", "attendee").vertices()
    assert f.names(got) == ["bob", "carol", "dave", "erin"]


def test_gq_19_comembership_matrix_guard(f, s):
    ok = (
        s.from_vertices([f.id("alice")])
        .comembership("meeting", "organizer", "attendee", "matrix")
        .vertices()
    )
    assert f.names(ok) == ["bob", "carol", "dave", "erin"]

    with pytest.raises(nodus.CardinalityGuardError) as exc:
        s.from_vertices([f.id("alice")]).comembership(
            "meeting", "organizer", "attendee", "matrix", budget=1
        ).vertices()
    # The refusal names its estimate (Sum_e |e|_organizer * |e|_attendee = 6) and the budget.
    assert "estimate 6" in str(exc.value)
    assert "budget 1" in str(exc.value)


# --- GQ-20, GQ-21: gather, projection, multi-edge expansion --------------------------------


def test_gq_20_gather_project_limit(f, s):
    rows = (
        s.from_vertices([f.id("alice")]).reach(["knows"], 1, 2, "out").gather(["name", "age"]).rows()
    )
    # Parity note: a Python row dict also carries the `vertex` key (the row's vertex id);
    # the Rust `Row` keeps that in a field rather than among the gathered columns.
    assert rows == [
        {"vertex": f.id("bob"), "name": "bob", "age": 41},
        {"vertex": f.id("carol"), "name": "carol", "age": 29},
        {"vertex": f.id("dave"), "name": "dave", "age": 35},
    ]
    projected = (
        s.from_vertices([f.id("alice")])
        .reach(["knows"], 1, 2, "out")
        .gather(["name", "age"])
        .project(["name"])
        .limit(2)
        .rows()
    )
    assert projected == [
        {"vertex": f.id("bob"), "name": "bob"},
        {"vertex": f.id("carol"), "name": "carol"},
    ]


def test_gq_21_multi_edge_expansion(f, s):
    alice, bob = f.id("alice"), f.id("bob")
    between = s.edges_between("sent", alice, bob)
    assert between == f.sent_alice_bob
    assert len(between) == 2 and between[0] != between[1]
    # The adjacency view collapses the two into one neighbour...
    assert f.names(s.neighbours_out("sent", alice)) == ["bob"]
    # ... while `degree_out` on an Identified relation counts edges, so it reports 2.
    assert s.degree_out("sent", alice) == 2
    assert s.has_edge("sent", alice, bob)
    assert s.edges_between("sent", bob, alice) == []
    # There is no edge-property store in v0 (columns are indexed by vertex slot, D-09), so
    # gathering an edge property is not expressible; edge identity is all there is.


# --- GQ-22: aggregation --------------------------------------------------------------------


def test_gq_22_degree_aggregation(f, s):
    stats = s.degree_stats("knows")
    assert stats["out"]["max"] == 2
    assert stats["in"]["max"] == 2
    assert stats["out"]["min"] == 0
    assert int(stats["out_degree"].sum()) == 8
    assert int(stats["in_degree"].sum()) == 8
    assert s.triangle_count("knows") == 1
    assert s.triangle_count("works_at") == 0
    assert s.with_label("Person").filter_mask("active", nodus.eq(True)).count() == 6


# --- GQ-23, GQ-24: D-28's two bridges ------------------------------------------------------


def test_gq_23_bind_then_collect_bridge(f, s):
    q = (
        s.with_label("Person")
        .filter_mask("city", nodus.eq("Zurich"))
        .gather(["name"])
        .collect()
        .expand("knows", "out")
    )
    assert f.names(q.vertices()) == ["bob", "carol", "heidi"]
    plan = q.plan()
    assert len(plan) == 5
    assert plan[0].startswith("LabelScan")
    assert plan[1].startswith("FilterMask")
    assert plan[2].startswith("Gather")
    assert plan[3].startswith("Collect")
    assert plan[4].startswith("Expand")


def test_gq_24_property_predicate_chooses_a_graphblas_bfs_source(f, s):
    sources = s.with_label("Person").filter_mask("age", nodus.eq(30)).vertices()
    assert f.names(sources) == ["alice"]

    view = s.live_view("knows")
    assert view.nnz == 8
    assert view.is_square
    bfs = view.bfs(sources[0])
    levels = dict(zip(bfs["vertices"].tolist(), bfs["level"].tolist()))
    for name, lvl in [
        ("alice", 0), ("bob", 1), ("carol", 1), ("dave", 2),
        ("erin", 3), ("frank", 4), ("grace", 5), ("heidi", 6),
    ]:
        assert levels[f.id(name)] == lvl, name
    assert f.id("acme") not in levels

    pr = view.pagerank()
    rank = dict(zip(pr["vertices"].tolist(), pr["rank"].tolist()))
    assert rank[f.id("heidi")] > rank[f.id("alice")]
    assert abs(sum(pr["rank"].tolist()) - 1.0) < 1e-6


# --- The whole set survives a checkpoint round trip ----------------------------------------


def test_every_golden_answer_survives_save_and_load(f, tmp_path):
    d = tmp_path / "ck"
    f.db.save(str(d))
    db2 = nodus.Database.load(str(d))
    s2 = db2.snapshot()
    assert s2.with_label("Person").count() == 8
    assert f.names(s2.from_vertices([f.id("alice")]).reach(["knows"], 1, 2, "out").vertices()) == [
        "bob", "carol", "dave",
    ]
    assert s2.edges_between("sent", f.id("alice"), f.id("bob")) == f.sent_alice_bob
    assert f.names(
        s2.from_vertices([f.id("alice")]).comembership("meeting", "organizer", "attendee").vertices()
    ) == ["bob", "carol", "dave", "erin"]
    assert s2.degree_stats("knows")["out"]["max"] == 2


# --- Python parity additions closed in this pass (see the Python deferred list in docs/V0-SCAFFOLD-STATUS.md §31, 'Deferred / not done') ------


def test_timestamp_round_trips_through_a_property(f):
    db = nodus.Database()
    with db.write() as txn:
        v = txn.add_vertex()
        txn.set_property(v, "seen", nodus.Timestamp(1_700_000_000_123))
    s = db.snapshot()
    got = s.get_property(next(iter(s.vertices())), "seen")
    assert isinstance(got, nodus.Timestamp)
    assert got.millis == 1_700_000_000_123
    assert int(got) == 1_700_000_000_123
    assert got == nodus.Timestamp(1_700_000_000_123)
    assert repr(got) == "Timestamp(1700000000123)"
    # A plain int is still Value::I64, distinct from an instant.
    with db.write() as txn:
        txn.set_property(next(iter(s.vertices())), "n", 5)
    assert db.snapshot().get_property(next(iter(s.vertices())), "n") == 5


def test_timestamp_is_filterable(f):
    db = nodus.Database()
    with db.write() as txn:
        a = txn.add_vertex()
        b = txn.add_vertex()
        txn.set_property(a, "seen", nodus.Timestamp(100))
        txn.set_property(b, "seen", nodus.Timestamp(200))
    s = db.snapshot()
    got = s.label_scan("seen", nodus.eq(nodus.Timestamp(200))).vertices()
    assert got == [b]


def test_label_column_helper():
    assert nodus.label_column("Person") == nodus.LABEL_COLUMN_PREFIX + "Person"


def test_hyperedge_at_slot_is_the_inverse_of_hyperedge_slot_of(f, s):
    for e in f.meetings:
        assert s.hyperedge_at_slot(s.hyperedge_slot_of(e)) == e


def test_one_shot_hyper_kernels_on_snapshot(f, s):
    roles = ["organizer", "attendee"]
    comps = s.s_components("meeting", roles, s=1, side="vertices")
    assert comps["side"] == "vertices"
    assert comps["component_count"] >= 1
    clus = s.hyper_clustering("meeting", roles)
    assert "coefficient" in clus
    # The one-shot forms agree with the LiveView forms they delegate to.
    view = s.hyper_live_view("meeting", roles)
    assert view.s_components(s=1, side="vertices")["component_count"] == comps["component_count"]
