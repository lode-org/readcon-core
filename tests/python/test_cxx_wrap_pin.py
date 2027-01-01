"""Structural cxx wrap pin errors are never stale-pin warnings."""

from __future__ import annotations

import os
import re
import subprocess
import textwrap
import tomllib
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
PIN = ROOT / "packaging" / "wrapdb" / "readcon-core.wrap"
CHECK = ROOT / "scripts" / "check_cxx_wrap_pin.sh"


def _rewrite_hash(text: str, digest: str) -> str:
    updated, count = re.subn(
        r"(?m)^(source_hash\s*=\s*)\S+",
        rf"\g<1>{digest}",
        text,
        count=1,
    )
    assert count == 1
    return updated


def run_check(mode: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["bash", str(CHECK), mode],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=False,
    )


@pytest.mark.parametrize("mode", ["--pull-request", "--strict"])
def test_malformed_pin_fails_before_packaging(mode: str):
    original = PIN.read_text(encoding="utf-8")
    PIN.write_text(_rewrite_hash(original, "abc"), encoding="utf-8")
    try:
        result = run_check(mode)
    finally:
        PIN.write_text(original, encoding="utf-8")

    assert result.returncode == 1
    assert "not a 64-character sha256" in result.stderr
    assert "Packaging readcon-core" not in result.stdout + result.stderr


@pytest.mark.parametrize("mode", ["--pull-request", "--strict"])
def test_unrecorded_pin_fails_before_packaging(mode: str):
    original = PIN.read_text(encoding="utf-8")
    PIN.write_text(_rewrite_hash(original, "unrecorded"), encoding="utf-8")
    try:
        result = run_check(mode)
    finally:
        PIN.write_text(original, encoding="utf-8")

    assert result.returncode == 1
    assert "unrecorded" in result.stderr
    assert "not a 64-character sha256" in result.stderr
    assert "Packaging readcon-core" not in result.stdout + result.stderr


def test_mismatched_wrap_url_fails_before_packaging():
    original = PIN.read_text(encoding="utf-8")
    tampered = re.sub(
        r"(?m)^source_url\s*=.*$",
        "source_url = https://example.invalid/readcon-core-cxx.tar.gz",
        original,
    )
    PIN.write_text(tampered, encoding="utf-8")
    try:
        result = run_check("--strict")
    finally:
        PIN.write_text(original, encoding="utf-8")

    assert result.returncode == 1
    assert "source_url" in result.stderr
    assert "Packaging readcon-core" not in result.stdout + result.stderr


def test_cog_bump_records_the_hash_before_it_tags():
    config = tomllib.loads((ROOT / "cog.toml").read_text(encoding="utf-8"))
    assert config["pre_bump_hooks"] == [
        "bash scripts/bump-version.sh {{version}}",
        "bash scripts/record-cxx-wrap.sh",
    ]


@pytest.mark.parametrize(
    ("workflow", "condition", "later"),
    [
        (
            "crates_publish.yml",
            "steps.check.outputs.already_published != 'true'",
            "cargo publish --locked",
        ),
        (
            "python_wheels.yml",
            "startsWith(github.ref, 'refs/tags/v')",
            "- name: Build sdist",
        ),
    ],
)
def test_registry_uploads_refuse_an_unrecorded_hash(
    workflow: str, condition: str, later: str
):
    text = (ROOT / ".github" / "workflows" / workflow).read_text(encoding="utf-8")
    start = text.index("- name: Refuse a version without a recorded cxx wrap hash")
    step = text[start : text.index("\n\n", start)]
    assert f"if: {condition}\n" in step
    assert "continue-on-error" not in step
    assert start < text.index(later)
    command = step.split("run: ", maxsplit=1)[1].split()

    original = PIN.read_text(encoding="utf-8")
    env = {**os.environ, "CHECK_WRAP_HASH_SKIP_ARCHIVE": "1"}
    PIN.write_text(_rewrite_hash(original, "unrecorded"), encoding="utf-8")
    try:
        refused = subprocess.run(
            command, cwd=ROOT, env=env, capture_output=True, text=True, check=False
        )
    finally:
        PIN.write_text(original, encoding="utf-8")
    assert refused.returncode == 1
    assert "source_hash is unrecorded" in refused.stderr


def recorder_functions() -> str:
    workflow = (ROOT / ".github" / "workflows" / "record_cxx_wrap_pin.yml").read_text(
        encoding="utf-8"
    )
    step = workflow.index("      - name: Record and push the pin")
    start = workflow.index("          pin_paths=(", step)
    end = workflow.index("\n          set +e\n          record_and_commit", start)
    return textwrap.dedent(workflow[start:end])


@pytest.mark.parametrize(
    ("record_body", "current_status", "changed", "expected", "error"),
    [
        (
            "exit 0\n",
            1,
            "docs/orgmode/bindings.org\nunexpected.txt\n",
            1,
            "Unexpected recorder change: unexpected.txt",
        ),
        (
            'printf "partial\\n" > partial-pin\nexit 7\n',
            1,
            "docs/orgmode/bindings.org\n",
            1,
            "",
        ),
        ("exit 0\n", 0, "", 0, ""),
    ],
)
def test_recorder_failures_never_create_a_commit(
    tmp_path: Path,
    record_body: str,
    current_status: int,
    changed: str,
    expected: int,
    error: str,
) -> None:
    scripts = tmp_path / "scripts"
    scripts.mkdir()
    (scripts / "record-cxx-wrap.sh").write_text(record_body, encoding="utf-8")
    (scripts / "cxx-wrap-pin-current.sh").write_text(
        f"exit {current_status}\n", encoding="utf-8"
    )

    marker = tmp_path / "commit-called"
    harness = tmp_path / "run-recorder.sh"
    harness.write_text(
        "set -euo pipefail\n"
        + recorder_functions()
        + textwrap.dedent(
            """

            git() {
              if [[ "$1" == "diff" && "$2" == "--name-only" ]]; then
                printf '%s' "${GIT_DIFF_OUTPUT:-}"
                return 0
              fi
              return 1
            }

            create_commit() {
              printf 'called\\n' > "$COMMIT_MARKER"
              return 0
            }

            set +e
            record_and_commit
            rc=$?
            set -e
            case "$rc" in
              0) exit 0 ;;
              2) exit 0 ;;
              *) exit 1 ;;
            esac
            """
        ),
        encoding="utf-8",
    )
    env = {
        **os.environ,
        "COMMIT_MARKER": str(marker),
        "GIT_DIFF_OUTPUT": changed,
    }
    result = subprocess.run(
        ["bash", str(harness)],
        cwd=tmp_path,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )

    assert result.returncode == expected
    assert not marker.exists()
    if error:
        assert error in result.stderr
