"""Process-isolated cases invoked by test_process_model.py."""

from __future__ import annotations

import gc
import multiprocessing
import os
import pathlib
import sys
import tempfile

import nodus


def _join(process: multiprocessing.Process) -> None:
    process.join(30)
    if process.is_alive():
        process.kill()
        process.join(5)
        raise RuntimeError("child process timed out")
    if process.exitcode != 0:
        raise RuntimeError(f"child process exited with {process.exitcode}")


def _spawn_durable_worker(path: str) -> None:
    db = nodus.Database.open(path)
    if db.snapshot().vertex_count() != 1:
        raise RuntimeError("spawned worker recovered the wrong state")
    with db.write() as txn:
        txn.add_vertex()
    db.checkpoint()


def spawn_reopens_durable_database() -> None:
    with tempfile.TemporaryDirectory() as temp:
        path = str(pathlib.Path(temp) / "db")
        db = nodus.Database.open(path)
        with db.write() as txn:
            txn.add_vertex()
        db.checkpoint()
        del db
        gc.collect()

        ctx = multiprocessing.get_context("spawn")
        process = ctx.Process(target=_spawn_durable_worker, args=(path,))
        process.start()
        _join(process)

        reopened = nodus.Database.open(path)
        if reopened.snapshot().vertex_count() != 2:
            raise RuntimeError("spawned worker did not persist its commit")


def _fork_inherited_database(db: nodus.Database) -> None:
    try:
        db.snapshot()
    except nodus.ForkUnsafeError:
        os._exit(0)
    except BaseException:
        os._exit(2)
    os._exit(1)


def fork_refuses_inherited_database() -> None:
    ctx = multiprocessing.get_context("fork")
    db = nodus.Database()
    with db.write() as txn:
        txn.add_vertex()
    process = ctx.Process(target=_fork_inherited_database, args=(db,))
    process.start()
    _join(process)
    if db.snapshot().vertex_count() != 1:
        raise RuntimeError("forked child changed parent state")


def _fork_inherited_transaction(txn: nodus.WriteTxn) -> None:
    try:
        txn.add_vertex()
    except nodus.ForkUnsafeError:
        os._exit(0)
    except BaseException:
        os._exit(2)
    os._exit(1)


def fork_refuses_inherited_transaction() -> None:
    ctx = multiprocessing.get_context("fork")
    db = nodus.Database()
    txn = db.write()
    txn.add_vertex()
    process = ctx.Process(target=_fork_inherited_transaction, args=(txn,))
    process.start()
    _join(process)
    txn.commit()
    if db.snapshot().vertex_count() != 1:
        raise RuntimeError("parent transaction did not remain usable")


def _fork_before_open_worker() -> None:
    try:
        db = nodus.Database()
        with db.write() as txn:
            txn.add_vertex()
        if db.snapshot().vertex_count() != 1:
            os._exit(2)
    except BaseException:
        os._exit(3)
    os._exit(0)


def fork_before_open_is_supported() -> None:
    ctx = multiprocessing.get_context("fork")
    process = ctx.Process(target=_fork_before_open_worker)
    process.start()
    _join(process)


CASES = {
    "spawn-reopen": spawn_reopens_durable_database,
    "fork-database": fork_refuses_inherited_database,
    "fork-transaction": fork_refuses_inherited_transaction,
    "fork-before-open": fork_before_open_is_supported,
}


if __name__ == "__main__":
    case = sys.argv[1]
    CASES[case]()
