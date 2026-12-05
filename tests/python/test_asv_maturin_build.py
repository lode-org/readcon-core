"""The asv wheel build passes benchmark only when the checkout declares it."""

from __future__ import annotations

import importlib.util
import json
import os
import shlex
import subprocess
import sys
from pathlib import Path

import pytest


ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "asv_maturin_build.py"

# Keys asv 0.6 substitutes into build_command while it builds one commit.
ASV_VARS = {
    "project": "readcon-core",
    "conf_dir": "/repo",
    "env_name": "virtualenv-py3.12",
    "env_dir": "/repo/.asv/env/abc",
    "env_type": "virtualenv",
    "commit": "abc123",
    "build_dir": "/repo/.asv/env/abc/project",
    "build_cache_dir": "/repo/.asv/env/abc/asv-build-cache/abc123",
}

STUB = """#!/bin/sh
printf '%s\\n' "$@" > "$MATURIN_LOG"
printf 'CC=%s\\n' "$CC" >> "$MATURIN_LOG"
printf 'RUSTFLAGS=%s\\n' "$RUSTFLAGS" >> "$MATURIN_LOG"
printf 'CARGO_TARGET_DIR=%s\\n' "$CARGO_TARGET_DIR" >> "$MATURIN_LOG"
exit "$MATURIN_EXIT"
"""


def _load():
    spec = importlib.util.spec_from_file_location("asv_maturin_build", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    assert spec is not None and spec.loader is not None
    spec.loader.exec_module(module)
    return module


probe = _load()


def _asv_argv(command: str) -> list[str]:
    parts = [token.format(**ASV_VARS) for token in shlex.split(command)]
    argv = []
    for token in parts:
        name, sep, _value = token.partition("=")
        if sep and name.isidentifier():
            continue
        argv.append(token)
    return argv


def _venv_python(tmp_path: Path) -> Path:
    venv = tmp_path / "venv"
    subprocess.run(
        [sys.executable, "-m", "venv", "--without-pip", str(venv)],
        check=True,
    )
    stub = venv / "bin" / "maturin"
    stub.write_text(STUB)
    stub.chmod(0o755)
    return venv / "bin" / "python"


def _run(
    python: Path,
    cwd: Path,
    out: Path,
    log: Path,
    code: str,
    extra: dict[str, str],
) -> subprocess.CompletedProcess[str]:
    env = os.environ.copy()
    env.update(extra)
    env["MATURIN_LOG"] = str(log)
    env["MATURIN_EXIT"] = code
    return subprocess.run(
        [str(python), str(SCRIPT), str(out)],
        cwd=cwd,
        env=env,
        text=True,
        capture_output=True,
        check=False,
    )


def test_asv_build_command_points_at_the_checkout_probe() -> None:
    asv = json.loads((ROOT / "asv.conf.json").read_text(encoding="utf-8"))
    commands = asv["build_command"]
    assert commands[0] == "python -m pip install maturin==1.16.0"
    argv = _asv_argv(commands[1])
    assert argv == [
        "python",
        "/repo/scripts/asv_maturin_build.py",
        ASV_VARS["build_cache_dir"],
    ]
    assert "--features" not in commands[1]


def test_declared_benchmark_feature_is_selected() -> None:
    manifest = {
        "features": {
            "python": [],
            "chemfiles-from-sources": [],
            "benchmark": ["mimalloc-allocator"],
        }
    }
    assert probe.selected_features(manifest) == [
        "python",
        "chemfiles-from-sources",
        "benchmark",
    ]


def test_absent_benchmark_feature_is_omitted() -> None:
    manifest = {"features": {"python": [], "chemfiles-from-sources": []}}
    assert probe.selected_features(manifest) == [
        "python",
        "chemfiles-from-sources",
    ]


def test_required_features_and_comments_do_not_declare_benchmark() -> None:
    text = "\n".join(
        [
            "[features]",
            "python = []",
            "# benchmark = ['mimalloc-allocator']",
            "",
            "[[example]]",
            'name = "iterator_bench"',
            'required-features = ["benchmark"]',
        ]
    )
    import tomllib

    manifest = tomllib.loads(text)
    assert "benchmark" not in probe.selected_features(manifest)


def test_features_value_that_is_not_a_table_fails() -> None:
    with pytest.raises(SystemExit, match="not a table"):
        probe.selected_features({"features": "benchmark"})


def test_root_that_is_not_a_table_fails() -> None:
    with pytest.raises(SystemExit, match="not a table"):
        probe.selected_features([])  # type: ignore[arg-type]


def test_missing_manifest_does_not_run_maturin(tmp_path: Path) -> None:
    python = _venv_python(tmp_path)
    empty = tmp_path / "empty"
    empty.mkdir()
    log = tmp_path / "log"
    done = _run(python, empty, tmp_path / "out", log, "0", {})
    assert done.returncode != 0
    assert not log.exists()
    assert "Cargo.toml is missing" in done.stderr


def test_invalid_manifest_does_not_run_maturin(tmp_path: Path) -> None:
    python = _venv_python(tmp_path)
    tree = tmp_path / "tree"
    tree.mkdir()
    (tree / "Cargo.toml").write_text("[features\n", encoding="utf-8")
    log = tmp_path / "log"
    done = _run(python, tree, tmp_path / "out", log, "0", {})
    assert done.returncode != 0
    assert not log.exists()
    assert "could not be parsed" in done.stderr


def test_checkout_without_the_feature_omits_it_and_keeps_maturin_status(
    tmp_path: Path,
) -> None:
    python = _venv_python(tmp_path)
    tree = tmp_path / "tree"
    tree.mkdir()
    (tree / "Cargo.toml").write_text(
        "[features]\npython = []\nchemfiles-from-sources = []\n",
        encoding="utf-8",
    )
    log = tmp_path / "log"
    done = _run(
        python,
        tree,
        tmp_path / "wheels",
        log,
        "7",
        {
            "CC": "gcc",
            "RUSTFLAGS": "-Clink-arg=-fuse-ld=bfd",
            "CARGO_TARGET_DIR": "/repo/.asv/cargo-target",
        },
    )
    assert done.returncode == 7
    lines = log.read_text(encoding="utf-8").splitlines()
    assert lines[lines.index("--features") + 1] == "python,chemfiles-from-sources"
    assert "benchmark" not in lines[lines.index("--features") + 1]
    assert "CC=gcc" in lines
    assert "RUSTFLAGS=-Clink-arg=-fuse-ld=bfd" in lines
    assert "CARGO_TARGET_DIR=/repo/.asv/cargo-target" in lines
    assert lines[lines.index("--release") + 0] == "--release"
    assert lines[lines.index("--interpreter") + 1] == "python"
    assert lines[lines.index("--out") + 1] == str(tmp_path / "wheels")
    assert "asv maturin features: python,chemfiles-from-sources" in done.stderr


def test_checkout_with_the_feature_passes_it(tmp_path: Path) -> None:
    python = _venv_python(tmp_path)
    log = tmp_path / "log"
    done = _run(
        python,
        ROOT,
        tmp_path / "wheels",
        log,
        "0",
        {"CC": "gcc", "CXX": "g++"},
    )
    assert done.returncode == 0
    lines = log.read_text(encoding="utf-8").splitlines()
    assert lines[lines.index("--features") + 1] == (
        "python,chemfiles-from-sources,benchmark"
    )
    assert "asv maturin features: python,chemfiles-from-sources,benchmark" in (
        done.stderr
    )
