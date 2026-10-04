"""Joins through the Python bindings (`Query.join`), against a nested-loop oracle written
here from the gathered rows (shares nothing with the engine's hash join)."""

import random

import pytest

import nodus


def build(seed):
    rng = random.Random(seed)
    db = nodus.Database()
    with db.write() as txn:
        left = [txn.add_vertex() for _ in range(rng.randint(1, 14))]
        right = [txn.add_vertex() for _ in range(rng.randint(1, 14))]
        for v in left:
            txn.set_label(v, "L")
            if v == left[0] or rng.random() < 0.85:  # some null keys: they never match
                txn.set_property(v, "k", rng.randint(0, 5))
            txn.set_property(v, "lv", rng.randint(0, 99))
        for v in right:
            txn.set_label(v, "R")
            if v == right[0] or rng.random() < 0.85:
                txn.set_property(v, "k2", rng.randint(0, 5))
            txn.set_property(v, "rv", rng.randint(0, 99))
    return db.snapshot()


def oracle(lrows, rrows, kind):
    out, rmatched = [], set()
    for lr in lrows:
        hit = False
        for i, rr in enumerate(rrows):
            if lr.get("k") is not None and lr.get("k") == rr.get("k2"):
                out.append((lr, rr))
                rmatched.add(i)
                hit = True
        if not hit and kind in ("left", "full"):
            out.append((lr, None))
    if kind in ("right", "full"):
        out += [(None, rr) for i, rr in enumerate(rrows) if i not in rmatched]
    return out


def canon(pairs):
    key = lambda p: (p[0]["vertex"] if p[0] else -1, p[1]["vertex"] if p[1] else -1)
    return sorted(pairs, key=key)


@pytest.mark.parametrize("kind", ["inner", "left", "right", "full"])
def test_join_matches_nested_loop_oracle(kind):
    seen_padding = False
    for seed in range(25):
        s = build(seed)
        lq = s.with_label("L").gather(["k", "lv"])
        rq = s.with_label("R").gather(["k2", "rv"])
        j = lq.join(rq, "k", "k2", kind)
        got = [(r["left"], r["right"]) for r in j.rows()]
        want = oracle(lq.rows(), rq.rows(), kind)
        assert canon(got) == canon(want), (kind, seed)
        assert j.count() == len(want)
        assert j.left_columns() == ["k", "lv"]
        assert j.right_columns() == ["k2", "rv"]
        seen_padding |= any(a is None or b is None for a, b in got)
    assert seen_padding == (kind != "inner")


def test_join_defaults_to_inner_and_validates_input():
    s = build(1)
    lq = s.with_label("L").gather(["k"])
    rq = s.with_label("R").gather(["k2"])
    assert lq.join(rq, "k", "k2").count() == lq.join(rq, "k", "k2", "inner").count()
    with pytest.raises(ValueError):
        lq.join(rq, "k", "k2", "cross")
    # an operand that never gathered cannot be joined
    with pytest.raises(ValueError):
        s.with_label("L").join(rq, "k", "k2").rows()
    # a key column that was not gathered is reported, not silently empty
    with pytest.raises(ValueError):
        lq.join(rq, "nope", "k2").rows()
