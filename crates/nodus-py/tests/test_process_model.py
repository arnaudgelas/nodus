"""Process-isolated fork and spawn acceptance tests for EP-11."""

from __future__ import annotations

import os
import pathlib
import subprocess
import sys

import pytest


CASES = pathlib.Path(__file__).with_name("process_model_cases.py")


def _run_case(name: str) -> None:
    env = os.environ.copy()
    env.pop("NODUS_ALLOW_FORK", None)
    env["PYTHONFAULTHANDLER"] = "1"
    result = subprocess.run(
        [sys.executable, str(CASES), name],
        capture_output=True,
        env=env,
        text=True,
        timeout=45,
    )
    assert result.returncode == 0, (
        f"case {name!r} failed with {result.returncode}\n"
        f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
    )


def test_spawn_worker_reopens_durable_database():
    _run_case("spawn-reopen")


@pytest.mark.skipif(os.name != "posix", reason="fork is POSIX-only")
@pytest.mark.parametrize(
    "case",
    ["fork-database", "fork-transaction", "fork-before-open"],
)
def test_fork_contract_is_process_isolated(case):
    _run_case(case)
