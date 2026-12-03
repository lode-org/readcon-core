"""Negative checks from the rerun-driver review."""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "bench" / "h2h"))

import gil_threadfix_bench
import rerun_helpers
import sample_protocol


def _after_only() -> dict:
    return {
        "commit": "a" * 40,
        "before_commit": None,
        "after_commit": "a" * 40,
        "rows": [
            {
                "phase": "after",
                "op": "read_con",
                "threads": 1,
                "median_s": 1.0,
            }
        ],
    }


def test_after_only_threadfix_record_is_refused(tmp_path: Path) -> None:
    payload = _after_only()
    record = tmp_path / "threadfix-before-after.json"
    record.write_text(__import__("json").dumps(payload), encoding="utf-8")

    with pytest.raises(SystemExit, match="after-only"):
        gil_threadfix_bench.require_threadfix_record(record)

    scaling = tmp_path / "scaling"
    scaling.mkdir()
    (scaling / "threadfix-before-after.json").write_text(
        record.read_text(encoding="utf-8"), encoding="utf-8"
    )
    with pytest.raises(SystemExit, match="after-only"):
        rerun_helpers.write_superseded_markers(
            "c" * 40,
            scaling,
            tmp_path / "formats",
            tmp_path / "million",
            tmp_path / "million-results",
            tmp_path / "cpc",
        )
    assert not (scaling / "SUPERSEDED.OK").exists()

    checked = subprocess.run(
        [
            sys.executable,
            str(ROOT / "bench" / "h2h" / "gil_threadfix_bench.py"),
            "--require-record",
            str(record),
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    assert checked.returncode != 0
    assert "after-only" in (checked.stdout + checked.stderr)

    skipped = subprocess.run(
        [
            sys.executable,
            str(ROOT / "bench" / "h2h" / "gil_threadfix_bench.py"),
            "--out",
            str(tmp_path / "out"),
            "--skip-before",
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    assert skipped.returncode != 0
    assert "skip-before" in (skipped.stdout + skipped.stderr)
    assert not (tmp_path / "out" / "threadfix-before-after.json").exists()


def test_cpu_override_stays_inside_the_affinity_mask(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(sample_protocol.os, "sched_getaffinity", lambda _pid: {1, 2, 4})
    monkeypatch.delenv("READCON_CPU_SET", raising=False)
    sample_protocol._AFFINITY = None
    try:
        assert sample_protocol.resolve_cpus(None) == [1, 2, 4]
        assert sample_protocol.resolve_cpus("2,4") == [2, 4]
        assert sample_protocol.resolve_cpus("1-2") == [1, 2]
        assert sample_protocol.use_cpus("4") == [4]
        assert sample_protocol.cpu_record() == {"cpus": [4], "pinned": 4}
        with pytest.raises(SystemExit, match="outside"):
            sample_protocol.resolve_cpus("0")
    finally:
        sample_protocol._AFFINITY = None
        os.environ.pop("READCON_CPU_SET", None)
