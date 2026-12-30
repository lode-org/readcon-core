"""Stage only the libraries that the Linux consumer tests inspect."""

from __future__ import annotations

import hashlib
import os
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
PRODUCTS: dict[str, tuple[str, ...]] = {
    "python-rlib-dlopen": (
        "wheel-target/release/libreadcon_core.so",
        "consumer-target/release/lib_consumer.so",
    ),
    "staticlib-system-alloc": ("libreadcon_core.a", "libreadcon_core.so"),
    "cmake-static-system-alloc": ("cargo-target/debug/libreadcon_core.a",),
    "cmake-both-system-alloc": (
        "cargo-target/debug/libreadcon_core.a",
        "cargo-target/debug/libreadcon_core.so",
    ),
    "tls-cdylib": ("release/libreadcon_core.so",),
    "rlib-system-alloc": ("release/libreadcon_core.rlib",),
}
FIXTURE_GROUP: dict[str, str] = {
    "python-rlib-dlopen": "python-rlib-dlopen",
    "staticlib-system-alloc": "staticlib-alloc",
    "cmake-static-system-alloc": "staticlib-alloc",
    "cmake-both-system-alloc": "staticlib-alloc",
    "tls-cdylib": "tls-cdylib",
    "rlib-system-alloc": "rlib-system-alloc",
}
GROUP_FIXTURES: dict[str, tuple[str, ...]] = {
    "python-rlib-dlopen": ("python-rlib-dlopen",),
    "staticlib-alloc": (
        "staticlib-system-alloc",
        "cmake-static-system-alloc",
        "cmake-both-system-alloc",
    ),
    "tls-cdylib": ("tls-cdylib",),
    "rlib-system-alloc": ("rlib-system-alloc",),
}


def _clean_env() -> dict[str, str]:
    env = os.environ.copy()
    env.pop("READCON_MESON_CC_FILE", None)
    env.pop("READCON_MESON_LINK_ARGS_FILE", None)
    env.pop("READCON_MESON_TEST_FIXTURES", None)
    return env


def digest(path: Path) -> str:
    result = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            result.update(chunk)
    return result.hexdigest()


def sources() -> str:
    inputs: list[Path] = []
    for name in (
        "Cargo.toml",
        "Cargo.lock",
        "VERSION",
        "build.rs",
        "CMakeLists.txt",
        "meson.build",
        "scripts/meson_cargo_build.py",
        "scripts/libstdcxx.cmake",
        "tests/cdylib_static_tls.rs",
        "tests/python_rlib_dlopen.rs",
        "tests/rlib_system_alloc.rs",
        "tests/staticlib_system_alloc.rs",
    ):
        candidate = ROOT / name
        if candidate.is_file():
            inputs.append(candidate)
    for folder in (".cargo", "src", "support", "schema", "cmake", "grammar", "include"):
        directory = ROOT / folder
        if directory.is_dir():
            inputs.extend(p for p in directory.rglob("*") if p.is_file())
    inputs.extend(HERE.glob("*.rs"))
    inputs.append(HERE / "stage.py")
    result = hashlib.sha256(os.fsencode(ROOT))
    for path in sorted(set(inputs)):
        result.update(os.fsencode(path.relative_to(ROOT)) + b"\0")
        result.update(bytes.fromhex(digest(path)))
    return result.hexdigest()


def configuration(rustc: str, env: dict[str, str]) -> str:
    result = hashlib.sha256(subprocess.check_output([rustc, "-vV"], env=env))
    for key in sorted(env):
        if key.startswith(("CARGO_", "CMAKE_", "PYO3_", "RUST", "READCON_")) or key in (
            "CC",
            "CXX",
            "CFLAGS",
            "CXXFLAGS",
            "LDFLAGS",
            "PATH",
            "VIRTUAL_ENV",
        ):
            result.update(os.fsencode(key + "=" + env[key]) + b"\0")
    return result.hexdigest()


def paths(names: list[str] | tuple[str, ...]):
    for name in names:
        if name not in PRODUCTS:
            raise ValueError(f"unknown consumer fixture: {name}")
        for filename in PRODUCTS[name]:
            yield Path(name) / filename


def resolve_report(
    target: Path, names: list[str] | tuple[str, ...]
) -> tuple[Path, tuple[str, ...]]:
    if target.is_dir():
        groups = {FIXTURE_GROUP[name] for name in names}
        if len(groups) != 1:
            raise ValueError(
                f"fixtures span multiple manifest groups: {sorted(groups)}"
            )
        group = next(iter(groups))
        return target / f"cargo-test-fixture-{group}.sha256", GROUP_FIXTURES[group]
    return target, tuple(PRODUCTS)


def verify(
    target: Path,
    names: list[str] | tuple[str, ...],
    *,
    config: str | None = None,
    expected_names: list[str] | tuple[str, ...] | None = None,
) -> None:
    report, allowed_names = resolve_report(target, names)
    entries: dict[str, str] = {}
    for line in report.read_text(encoding="utf-8").splitlines():
        checksum, path = line.split("  ", 1)
        if path in entries:
            raise ValueError(f"duplicate fixture entry: {path}")
        entries[path] = checksum
    if "@sources" not in entries or "@configuration" not in entries:
        raise ValueError("consumer fixture manifest is missing metadata")
    if expected_names is not None:
        expected = {"@sources", "@configuration"} | {
            str(p) for p in paths(expected_names)
        }
        if entries.keys() != expected:
            raise ValueError("consumer fixture manifest entries changed")
    else:
        allowed = {"@sources", "@configuration"} | {
            str(p) for p in paths(allowed_names)
        }
        required = {"@sources", "@configuration"} | {str(p) for p in paths(names)}
        if not required.issubset(entries.keys()) or not set(entries.keys()).issubset(
            allowed
        ):
            raise ValueError("consumer fixture manifest entries do not match group")
    if entries["@sources"] != sources():
        raise ValueError("consumer fixture inputs changed")
    if config is not None and entries["@configuration"] != config:
        raise ValueError("consumer build environment changed")
    for path in paths(names):
        product = report.parent / "cargo-test-fixtures" / path
        if not product.is_file() or digest(product) != entries[str(path)]:
            raise ValueError(f"consumer fixture differs from the build: {path}")


def build(report: Path, rustc: str, names: list[str]) -> None:
    if not names:
        raise ValueError("expected at least one fixture name")
    env = _clean_env()
    config = configuration(rustc, env)
    try:
        verify(report, names, config=config, expected_names=names)
    except (FileNotFoundError, ValueError):
        pass
    else:
        return
    checks = [f"{sources()}  @sources", f"{config}  @configuration"]
    with tempfile.TemporaryDirectory(dir=report.parent) as directory:
        tmp = Path(directory)
        runner = tmp / "prepare"
        subprocess.run(
            [rustc, "--edition=2024", HERE / "prepare.rs", "-o", runner],
            env=env,
            check=True,
        )
        subprocess.run([runner, ROOT, tmp, *names], cwd=ROOT, env=env, check=True)
        for path in paths(names):
            product = tmp / path
            checks.append(f"{digest(product)}  {path}")
            dest = report.parent / "cargo-test-fixtures" / path
            dest.parent.mkdir(parents=True, exist_ok=True)
            product.replace(dest)
        pending = tmp / report.name
        pending.write_text("\n".join(checks) + "\n", encoding="utf-8")
        pending.replace(report)
    verify(report, names, config=config, expected_names=names)


if __name__ == "__main__":
    action = sys.argv[1]
    if action == "build":
        manifest = Path(sys.argv[2]).resolve()
        rustc_bin = sys.argv[3]
        fixture_names = sys.argv[4:]
        build(manifest, rustc_bin, fixture_names)
    elif action == "verify":
        target_path = Path(sys.argv[2]).resolve()
        fixture_name = sys.argv[3]
        verify(target_path, [fixture_name])
    else:
        raise SystemExit(f"unknown fixture action: {action}")
