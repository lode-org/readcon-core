#!/usr/bin/env python3
"""Prebuild Cargo test artifacts for Meson cargo-tests in isolated directories."""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path


def _clean_env(extra: dict[str, str] | None = None) -> dict[str, str]:
    env = os.environ.copy()
    env.pop("READCON_MESON_CC_FILE", None)
    env.pop("READCON_MESON_LINK_ARGS_FILE", None)
    if extra:
        env.update(extra)
    return env


def _is_offline(env: dict[str, str]) -> bool:
    return env.get("CARGO_NET_OFFLINE", "").strip().lower() in (
        "1",
        "true",
        "yes",
        "on",
    )


def _run(cmd: list[str], *, cwd: Path, env: dict[str, str]) -> None:
    subprocess.check_call(cmd, cwd=str(cwd), env=env)


def _write_stamp(stamp: Path) -> None:
    stamp.parent.mkdir(parents=True, exist_ok=True)
    stamp.write_text("ok\n", encoding="utf-8")


def _write_file(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def _cargo_rustc(
    *,
    cargo: str,
    src_root: Path,
    target_dir: Path,
    crate_type: str,
    profile: str,
    features: str,
    mpicc: str,
    touch_artifact: str,
) -> None:
    cmd = [
        cargo,
        "rustc",
        "--locked",
        "--lib",
        "--crate-type",
        crate_type,
    ]
    if profile == "release":
        cmd.append("--release")
    if features:
        cmd.extend(["--features", features])
    cmd.extend(
        [
            "--target-dir",
            str(target_dir),
            "--manifest-path",
            str(src_root / "Cargo.toml"),
        ]
    )
    extra = {"MPICC": mpicc} if mpicc else None
    _run(cmd, cwd=src_root, env=_clean_env(extra))
    if touch_artifact:
        artifact = target_dir / touch_artifact
        if artifact.is_file():
            os.utime(artifact, None)


def _cmd_cargo_rustc(args: argparse.Namespace) -> None:
    _cargo_rustc(
        cargo=args.cargo,
        src_root=Path(args.src_root),
        target_dir=Path(args.target_dir),
        crate_type=args.crate_type,
        profile=args.profile,
        features=args.features,
        mpicc=args.mpicc,
        touch_artifact=args.touch_artifact,
    )
    _write_stamp(Path(args.stamp))


def _cmd_capi_gate_matrix(args: argparse.Namespace) -> None:
    src_root = Path(args.src_root)
    target_dir = Path(args.target_dir)
    self_contained = [
        "parallel",
        "zstd",
        "grammar",
        "mimalloc-allocator",
        "benchmark",
        "static_system_alloc",
        "local_dynamic_tls",
        "borrow-path-counts",
        "cuda",
    ]
    rows: list[str] = ["", *self_contained]
    combined = list(self_contained)
    if args.with_rpc:
        rows.append("rpc")
        combined.append("rpc")
    if args.with_mpi:
        rows.append("mpi")
        combined.append("mpi")
    rows.append(",".join(combined))
    if args.with_python:
        rows.append("python")
    if args.with_capi:
        rows.append("capi")
    if args.with_mpi:
        rows.append("capi,mpi")

    for features in rows:
        _cargo_rustc(
            cargo=args.cargo,
            src_root=src_root,
            target_dir=target_dir,
            crate_type="cdylib",
            profile="debug",
            features=features,
            mpicc="",
            touch_artifact="",
        )
    _write_stamp(Path(args.stamp))


def _cmd_capi_consumers(args: argparse.Namespace) -> None:
    src_root = Path(args.src_root)
    base = Path(args.target_dir)
    manifest_lit = json.dumps(str(src_root))
    env = _clean_env()

    dep_target = base / "capi-gate-dependent"
    dep_src = base / "capi-gate-dependent-src"
    shutil.rmtree(dep_src, ignore_errors=True)
    try:
        _write_file(
            dep_src / "names" / "Cargo.toml",
            """[package]
name = "names"
version = "0.0.0"
edition = "2024"
publish = false
""",
        )
        _write_file(
            dep_src / "names" / "src" / "lib.rs",
            """#[unsafe(no_mangle)]
pub extern "C" fn c_name_of_another_crate() -> i32 {
    7
}
""",
        )
        _write_file(
            dep_src / "Cargo.toml",
            f"""[package]
name = "names-host"
version = "0.0.0"
edition = "2024"
publish = false

[lib]
crate-type = ["cdylib"]

[dependencies]
names = {{ path = "names" }}
readcon-core = {{ path = {manifest_lit}, features = ["capi"] }}

[workspace]
""",
        )
        _write_file(
            dep_src / "src" / "lib.rs",
            "pub use names::c_name_of_another_crate;\npub use readcon_core::VERSION;\n",
        )
        _run(
            [
                args.cargo,
                "build",
                "--offline",
                "--manifest-path",
                str(dep_src / "Cargo.toml"),
                "--target-dir",
                str(dep_target),
            ],
            cwd=src_root,
            env=env,
        )
    finally:
        shutil.rmtree(dep_src, ignore_errors=True)

    cons_target = base / "capi-gate-consumer"
    cons_src = base / "capi-gate-consumer-src"
    shutil.rmtree(cons_src, ignore_errors=True)
    try:
        _write_file(
            cons_src / "Cargo.toml",
            f"""[package]
name = "rkr-symbol-clash-check"
version = "0.0.0"
edition = "2024"
publish = false

[dependencies]
readcon-core = {{ path = {manifest_lit} }}

[workspace]
""",
        )
        _write_file(
            cons_src / "src" / "main.rs",
            """#[unsafe(no_mangle)]
pub extern "C" fn rkr_library_version() -> *const std::ffi::c_char {
    c"downstream-rkr".as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn rkr_block_range(
    _n_frames: u64,
    _n_ranks: u32,
    _rank: u32,
    _start: *mut u64,
    _end: *mut u64,
) -> i32 {
    42
}

fn main() {
    assert!(!readcon_core::VERSION.is_empty());
    let s = unsafe { std::ffi::CStr::from_ptr(rkr_library_version()) };
    assert_eq!(s.to_bytes(), b"downstream-rkr");
    assert_eq!(rkr_block_range(0, 0, 0, std::ptr::null_mut(), std::ptr::null_mut()), 42);
}
""",
        )
        _run(
            [
                args.cargo,
                "build",
                "--offline",
                "--manifest-path",
                str(cons_src / "Cargo.toml"),
                "--target-dir",
                str(cons_target),
            ],
            cwd=src_root,
            env=env,
        )
    finally:
        shutil.rmtree(cons_src, ignore_errors=True)

    _write_stamp(Path(args.stamp))


def _cmd_staticlib_alloc(args: argparse.Namespace) -> None:
    src_root = Path(args.src_root)
    base = Path(args.target_dir)
    env = _clean_env()

    meson_work = base / "staticlib-system-alloc"
    shutil.rmtree(meson_work, ignore_errors=True)
    meson_work.mkdir(parents=True, exist_ok=True)
    try:
        _run(
            [
                sys.executable,
                str(src_root / "scripts" / "meson_cargo_build.py"),
                "--cargo",
                args.cargo,
                "--src-root",
                str(src_root),
                "--target-dir",
                str(meson_work / "cargo-target"),
                "--profile",
                "release",
                "--separate-crate-types",
                "--cdylib-features",
                "capi,mimalloc-allocator",
                "--staticlib-features",
                "capi,static_system_alloc",
                "--staticlib-no-lto",
                "--cxx-link-features",
                "zstd,chemfiles",
                "--meson-cc-file-env",
                "READCON_MESON_CC_FILE",
                "--meson-link-args-file-env",
                "READCON_MESON_LINK_ARGS_FILE",
                "--shared-name",
                "libreadcon_core.so",
                "--static-name",
                "libreadcon_core.a",
                "--out-shared",
                str(meson_work / "libreadcon_core.so"),
                "--out-static",
                str(meson_work / "libreadcon_core.a"),
            ],
            cwd=src_root,
            env=env,
        )
    finally:
        shutil.rmtree(meson_work, ignore_errors=True)

    if args.with_cmake:
        cmake_work = base / "cmake-both-system-alloc"
        shutil.rmtree(cmake_work, ignore_errors=True)
        cmake_work.mkdir(parents=True, exist_ok=True)
        try:
            _run(
                [
                    args.cargo,
                    "rustc",
                    "--lib",
                    "--locked",
                    f"--target-dir={cmake_work / 'cargo-target'}",
                    "--features=capi,mimalloc-allocator",
                    "--manifest-path",
                    str(src_root / "Cargo.toml"),
                    "--",
                    "--crate-type=cdylib",
                    "-Clink-arg=-Wl,-soname,libreadcon_core.so",
                ],
                cwd=src_root,
                env=env,
            )
            _run(
                [
                    args.cargo,
                    "rustc",
                    "--lib",
                    "--locked",
                    f"--target-dir={cmake_work / 'cargo-target-static'}",
                    "--features=capi,static_system_alloc",
                    "--manifest-path",
                    str(src_root / "Cargo.toml"),
                    "--",
                    "--crate-type=staticlib",
                ],
                cwd=src_root,
                env=env,
            )
        finally:
            shutil.rmtree(cmake_work, ignore_errors=True)

    _write_stamp(Path(args.stamp))


def _pyo3_requirement(src_root: Path) -> str:
    prefix = 'pyo3 = { version = "'
    for line in (src_root / "Cargo.toml").read_text(encoding="utf-8").splitlines():
        if line.startswith(prefix):
            return line[len(prefix) :].split('"', 1)[0]
    raise RuntimeError("Cargo.toml has no pyo3 version")


def _cmd_python_dlopen(args: argparse.Namespace) -> None:
    src_root = Path(args.src_root)
    base = Path(args.target_dir)
    env = _clean_env()
    work = base / "python-rlib-dlopen"
    shutil.rmtree(work, ignore_errors=True)
    try:
        wheel_target = work / "wheel-target"
        base_wheel_cmd = [
            args.cargo,
            "rustc",
            "--locked",
            "--offline",
            "--release",
            "--lib",
            "--features",
            "python",
            "--crate-type",
            "cdylib",
            "--target-dir",
            str(wheel_target),
            "--manifest-path",
            str(src_root / "Cargo.toml"),
        ]
        probe = subprocess.run(
            base_wheel_cmd,
            cwd=str(src_root),
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        if probe.returncode != 0:
            missing_crate = (
                "failed to download" in probe.stderr
                or "--offline was specified" in probe.stderr
            )
            if missing_crate and not _is_offline(env):
                online_cmd = [arg for arg in base_wheel_cmd if arg != "--offline"]
                _run(online_cmd, cwd=src_root, env=env)
            else:
                sys.stdout.write(probe.stdout)
                sys.stderr.write(probe.stderr)
                raise SystemExit(probe.returncode)

        consumer_dir = work / "consumer"
        _write_file(
            consumer_dir / "Cargo.toml",
            f"""[package]
name = "readcon-rlib-consumer"
version = "0.0.0"
edition = "2024"

[lib]
name = "_consumer"
crate-type = ["cdylib"]

[dependencies]
pyo3 = {{ version = "{_pyo3_requirement(src_root)}", features = ["extension-module"] }}
readcon-core = {{ path = "{src_root}" }}
""",
        )
        _write_file(
            consumer_dir / "src" / "lib.rs",
            """use pyo3::prelude::*;

#[pyfunction]
fn atomic_number(symbol: &str) -> u64 {
    readcon_core::helpers::symbol_to_atomic_number(symbol)
}

#[pymodule]
fn _consumer(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(atomic_number, module)?)?;
    Ok(())
}
""",
        )
        _run(
            [
                args.cargo,
                "build",
                "--release",
                "--offline",
                "--target-dir",
                str(work / "consumer-target"),
            ],
            cwd=consumer_dir,
            env=env,
        )
    finally:
        shutil.rmtree(work, ignore_errors=True)

    _write_stamp(Path(args.stamp))


def _cmd_cargo_test_no_run(args: argparse.Namespace) -> None:
    src_root = Path(args.src_root)
    _run(
        [
            args.cargo,
            "test",
            "--manifest-path",
            str(src_root / "Cargo.toml"),
            "--locked",
            "--no-run",
        ],
        cwd=src_root,
        env=_clean_env(),
    )
    _write_stamp(Path(args.stamp))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Prebuild Cargo test fixtures for Meson cargo-tests."
    )
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_rustc = sub.add_parser("cargo-rustc")
    p_rustc.add_argument("--cargo", required=True)
    p_rustc.add_argument("--src-root", required=True)
    p_rustc.add_argument("--target-dir", required=True)
    p_rustc.add_argument("--stamp", required=True)
    p_rustc.add_argument("--crate-type", default="cdylib")
    p_rustc.add_argument("--profile", choices=["debug", "release"], default="debug")
    p_rustc.add_argument("--features", default="")
    p_rustc.add_argument("--mpicc", default="")
    p_rustc.add_argument("--touch-artifact", default="")
    p_rustc.set_defaults(func=_cmd_cargo_rustc)

    p_capi = sub.add_parser("capi-gate-matrix")
    p_capi.add_argument("--cargo", required=True)
    p_capi.add_argument("--src-root", required=True)
    p_capi.add_argument("--target-dir", required=True)
    p_capi.add_argument("--stamp", required=True)
    p_capi.add_argument("--with-rpc", action="store_true")
    p_capi.add_argument("--with-mpi", action="store_true")
    p_capi.add_argument("--with-python", action="store_true")
    p_capi.add_argument("--with-capi", action="store_true")
    p_capi.set_defaults(func=_cmd_capi_gate_matrix)

    p_cons = sub.add_parser("capi-consumers")
    p_cons.add_argument("--cargo", required=True)
    p_cons.add_argument("--src-root", required=True)
    p_cons.add_argument("--target-dir", required=True)
    p_cons.add_argument("--stamp", required=True)
    p_cons.set_defaults(func=_cmd_capi_consumers)

    p_static = sub.add_parser("staticlib-alloc")
    p_static.add_argument("--cargo", required=True)
    p_static.add_argument("--src-root", required=True)
    p_static.add_argument("--target-dir", required=True)
    p_static.add_argument("--stamp", required=True)
    p_static.add_argument("--with-cmake", action="store_true")
    p_static.set_defaults(func=_cmd_staticlib_alloc)

    p_py = sub.add_parser("python-dlopen")
    p_py.add_argument("--cargo", required=True)
    p_py.add_argument("--src-root", required=True)
    p_py.add_argument("--target-dir", required=True)
    p_py.add_argument("--stamp", required=True)
    p_py.set_defaults(func=_cmd_python_dlopen)

    p_tests = sub.add_parser("cargo-test-no-run")
    p_tests.add_argument("--cargo", required=True)
    p_tests.add_argument("--src-root", required=True)
    p_tests.add_argument("--stamp", required=True)
    p_tests.set_defaults(func=_cmd_cargo_test_no_run)

    args = parser.parse_args(argv)
    args.func(args)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
