"""Stage only the libraries that the Linux consumer tests inspect."""

import hashlib
import os
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
PRODUCTS = {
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
}


def digest(path):
    result = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            result.update(chunk)
    return result.hexdigest()


def sources():
    inputs = [
        ROOT / name
        for name in (
            "Cargo.toml",
            "Cargo.lock",
            "VERSION",
            "build.rs",
            "CMakeLists.txt",
            "meson.build",
            "scripts/meson_cargo_build.py",
            "scripts/libstdcxx.cmake",
            "tests/python_rlib_dlopen.rs",
            "tests/staticlib_system_alloc.rs",
        )
    ]
    for folder in (".cargo", "src", "support", "schema", "cmake", "grammar", "include"):
        inputs.extend(p for p in (ROOT / folder).rglob("*") if p.is_file())
    inputs.extend(HERE.glob("*.rs"))
    inputs.append(HERE / "stage.py")
    result = hashlib.sha256(os.fsencode(ROOT))
    for path in sorted(inputs):
        result.update(os.fsencode(path.relative_to(ROOT)) + b"\0")
        result.update(bytes.fromhex(digest(path)))
    return result.hexdigest()


def configuration(rustc):
    result = hashlib.sha256(subprocess.check_output([rustc, "-vV"]))
    for key in sorted(os.environ):
        if key.startswith(("CARGO_", "CMAKE_", "PYO3_", "RUST", "READCON_")) or key in (
            "CC",
            "CXX",
            "CFLAGS",
            "CXXFLAGS",
            "LDFLAGS",
            "PATH",
            "VIRTUAL_ENV",
        ):
            result.update(os.fsencode(key + "=" + os.environ[key]) + b"\0")
    return result.hexdigest()


def paths(names):
    for name in names:
        for filename in PRODUCTS[name]:
            yield Path(name) / filename


def verify(report, names, config=None):
    entries = {}
    for line in report.read_text().splitlines():
        checksum, path = line.split("  ", 1)
        if path in entries:
            raise ValueError(f"duplicate fixture entry: {path}")
        entries[path] = checksum
    expected = {"@sources", "@configuration"} | {str(p) for p in paths(PRODUCTS)}
    if entries.keys() != expected or entries["@sources"] != sources():
        raise ValueError("consumer fixture inputs changed")
    if config is not None and entries["@configuration"] != config:
        raise ValueError("consumer build environment changed")
    for path in paths(names):
        product = report.parent / "cargo-test-fixtures" / path
        if digest(product) != entries[str(path)]:
            raise ValueError(f"consumer fixture differs from the build: {path}")


def build(report, rustc):
    config = configuration(rustc)
    # Meson can request a rebuild before every test invocation.
    try:
        verify(report, PRODUCTS, config)
    except (FileNotFoundError, ValueError):
        pass
    else:
        return
    checks = [f"{sources()}  @sources", f"{config}  @configuration"]
    with tempfile.TemporaryDirectory(dir=report.parent) as directory:
        tmp = Path(directory)
        runner = tmp / "prepare"
        subprocess.run(
            [rustc, "--edition=2024", HERE / "prepare.rs", "-o", runner], check=True
        )
        subprocess.run([runner, ROOT, tmp], cwd=ROOT, check=True)
        for path in paths(PRODUCTS):
            product = tmp / path
            checks.append(f"{digest(product)}  {path}")
            dest = report.parent / "cargo-test-fixtures" / path
            dest.parent.mkdir(parents=True, exist_ok=True)
            product.replace(dest)
        pending = tmp / report.name
        pending.write_text("\n".join(checks) + "\n")
        pending.replace(report)
    verify(report, PRODUCTS, config)


if __name__ == "__main__":
    action, manifest, value = sys.argv[1:]
    output = Path(manifest).resolve()
    if action == "build":
        build(output, value)
    elif action == "verify":
        verify(output, [value])
    else:
        raise SystemExit(f"unknown fixture action: {action}")
