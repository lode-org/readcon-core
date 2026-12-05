#!/usr/bin/env python3
# Copyright (c) readcon-core developers
"""Build the asv wheel, omitting ``benchmark`` when that Cargo feature is absent.

asv runs one build command from the config that launched the run, with its
cwd set to the checkout of the commit being built. That command used to pass
``--features python,chemfiles-from-sources,benchmark`` for every commit. A
base checkout whose ``Cargo.toml`` has no ``benchmark`` feature then fails
before maturin compiles anything.

This reads ``Cargo.toml`` in the checkout and appends ``benchmark`` only when
``[features]`` declares it. A missing manifest, a ``Cargo.toml`` that is not
a table, a ``features`` value that is not a table, a TOML parse error, and a
failing maturin process all still fail the build.
"""

from __future__ import annotations

import os
import shutil
import sys
import tomllib
from pathlib import Path


BASE_FEATURES = ("python", "chemfiles-from-sources")
OPTIONAL_FEATURE = "benchmark"


def selected_features(manifest: dict) -> list[str]:
    if not isinstance(manifest, dict):
        raise SystemExit("Cargo.toml is not a table")
    declared = manifest.get("features", {})
    if not isinstance(declared, dict):
        raise SystemExit("Cargo.toml features is not a table")
    features = list(BASE_FEATURES)
    if OPTIONAL_FEATURE in declared:
        features.append(OPTIONAL_FEATURE)
    return features


def maturin_argv(out_dir: str, features: list[str]) -> list[str]:
    return [
        "maturin",
        "build",
        "--release",
        "--features",
        ",".join(features),
        "--interpreter",
        "python",
        "--out",
        out_dir,
    ]


def resolve_maturin() -> str:
    # asv's virtualenv python is often a symlink. Do not resolve it: maturin
    # is installed next to that symlink, not next to the base interpreter.
    sibling = Path(sys.executable).parent / "maturin"
    if sibling.is_file() and os.access(sibling, os.X_OK):
        return str(sibling)
    found = shutil.which("maturin")
    if not found:
        raise SystemExit("maturin is not installed")
    return found


def load_manifest(path: Path) -> dict:
    if not path.is_file():
        raise SystemExit(f"{path} is missing from the asv checkout")
    try:
        with path.open("rb") as handle:
            manifest = tomllib.load(handle)
    except tomllib.TOMLDecodeError as exc:
        raise SystemExit(f"{path} could not be parsed: {exc}") from exc
    return manifest


def main() -> None:
    if len(sys.argv) != 2 or not sys.argv[1]:
        raise SystemExit("usage: asv_maturin_build.py OUT_DIR")
    features = selected_features(load_manifest(Path("Cargo.toml")))
    argv = maturin_argv(sys.argv[1], features)
    resolved = resolve_maturin()
    print(
        "asv maturin features: " + ",".join(features),
        file=sys.stderr,
        flush=True,
    )
    os.execv(resolved, [resolved, *argv[1:]])


if __name__ == "__main__":
    main()
