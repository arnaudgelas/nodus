"""Durable open/checkpoint, compaction, slot-reuse policy and the GQL `query` entry."""

import pytest

import nodus


def populate(db):
    with db.write() as txn:
        txn.declare_relation("knows")
        a, b, c = txn.add_vertex(), txn.add_vertex(), txn.add_vertex()
        for v, name, age in ((a, "alice", 30), (b, "bob", 41), (c, "carol", 29)):
            txn.set_label(v, "Person")
            txn.set_property(v, "name", name)
            txn.set_property(v, "age", age)
        txn.add_edge("knows", a, b)
        txn.add_edge("knows", b, c)
    return a, b, c


def test_open_is_durable_and_survives_reopen(tmp_path):
    path = str(tmp_path / "db")
    db = nodus.Database.open(path)
    assert db.is_durable is True
    assert db.needs_reopen is None
    populate(db)
    assert db.wal_bytes > 0
    del db  # releases the directory lock
    db2 = nodus.Database.open(path)
    assert db2.snapshot().vertex_count() == 3


def test_second_open_of_same_directory_fails(tmp_path):
    path = str(tmp_path / "db")
    db = nodus.Database.open(path)
    with pytest.raises(OSError):
        nodus.Database.open(path)
    assert db.is_durable


def test_checkpoint_discards_log_and_reopens(tmp_path):
    path = str(tmp_path / "db")
    db = nodus.Database.open(path, segment_size_bytes=1 << 20)
    populate(db)
    seq = db.checkpoint()
    assert isinstance(seq, int)
    assert db.checkpoint() > seq
    del db
    assert nodus.Database.open(path).snapshot().vertex_count() == 3


def test_in_memory_is_not_durable_and_checkpoint_errors():
    db = nodus.Database()
    assert db.is_durable is False
    assert db.needs_reopen is None
    assert db.wal_bytes is None
    with pytest.raises(nodus.NodusError):
        db.checkpoint()


def test_needs_reopen_error_mapping():
    assert issubclass(nodus.NeedsReopenError, nodus.NodusError)
    assert issubclass(nodus.GqlError, nodus.NodusError)


def test_compact_reports_and_preserves_content():
    db = nodus.Database()
    db.set_policy("deferred", min_levels=64)
    for _ in range(4):
        populate_extra(db)
    before = db.snapshot().vertex_count()
    report = db.compact()
    assert set(report) == {
        "merges_planned", "merges_applied", "merges_stale",
        "levels_before", "levels_after", "plan_micros", "apply_micros",
    }
    assert report["levels_after"] <= report["levels_before"]
    assert db.snapshot().vertex_count() == before
    r2 = db.compact_with("size_tiered", fanout=2, min_levels=2)
    assert r2["merges_stale"] == 0
    with pytest.raises(ValueError):
        db.compact_with("bogus")


def populate_extra(db):
    with db.write() as txn:
        try:
            txn.declare_relation("r")
        except ValueError:
            pass
        a, b = txn.add_vertex(), txn.add_vertex()
        txn.add_edge("r", a, b)


def test_slot_reuse_policy():
    db = nodus.Database()
    assert db.slot_reuse == "immediate"
    db.set_slot_reuse("epoch_retired")
    assert db.slot_reuse == "epoch_retired"
    assert db.live_snapshots >= 1
    with pytest.raises(ValueError):
        db.set_slot_reuse("never")
    db.set_slot_reuse("immediate")
    assert db.slot_reuse == "immediate"


def test_slot_reuse_epoch_retired_does_not_rebind_pinned_slot():
    db = nodus.Database()
    db.set_slot_reuse("epoch_retired")
    with db.write() as txn:
        v = txn.add_vertex()
    pinned = db.snapshot()
    with db.write() as txn:
        txn.remove_vertex(v)
    with db.write() as txn:
        w = txn.add_vertex()
    assert w != v
    assert pinned.vertex_count() == 1


def test_gql_query_rows_and_counts():
    db = nodus.Database()
    a, b, c = populate(db)
    rows = db.query("MATCH (x:Person) RETURN x")
    assert sorted(r["vertex"] for r in rows) == sorted([a, b, c])
    rows = db.query("MATCH (x:Person) WHERE x.name = 'bob' RETURN x.age")
    assert rows == [{"vertex": b, "age": 41}]
    assert db.query("MATCH (x:Person) RETURN COUNT(x)") == [{"count": 3}]
    hop = db.snapshot().query("MATCH (a:Person)-[:knows]->(x) WHERE a.name = 'alice' RETURN x.name")
    assert hop == [{"vertex": b, "name": "bob"}]
    assert len(db.query("MATCH (x:Person) RETURN x LIMIT 2")) == 2


def test_gql_shaping_ordering_and_ordered_predicates():
    db = nodus.Database()
    populate(db)
    rows = db.query("MATCH (x:Person) WHERE x.age > 29 RETURN x.name AS n, x.age ORDER BY x.age DESC")
    assert rows == [{"n": "bob", "x.age": 41}, {"n": "alice", "x.age": 30}]
    rows = db.query("MATCH (x:Person) RETURN x.name AS n ORDER BY n SKIP 1 LIMIT 1")
    assert rows == [{"n": "bob"}]


def test_gql_errors():
    db = nodus.Database()
    populate(db)
    with pytest.raises(nodus.GqlError):
        db.query("MATCH (x RETURN x")  # syntax
    with pytest.raises(nodus.GqlError):
        db.query("MATCH (x:Person) RETURN COUNT(*)")  # unsupported: write COUNT(var)
    with pytest.raises(KeyError):
        db.query("MATCH (x:Person)-[:nosuch]->(y) RETURN y")  # engine UnknownName


def test_gql_on_durable_database(tmp_path):
    db = nodus.Database.open(str(tmp_path / "db"))
    populate(db)
    assert db.query("MATCH (x:Person) RETURN COUNT(x)") == [{"count": 3}]
