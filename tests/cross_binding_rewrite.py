#!/usr/bin/env python3
"""Rewrite every accepted conformance file through C, Python, Julia, and Fortran.

The four outputs must be byte-identical. Accepted files are the [[valid]]
entries in resources/conformance/manifest.toml.

When READCON_MPI_LIB points at a cdylib built with the mpi feature, the
C++ and Fortran collective writers are checked at 1, 2, and 4 ranks.
"""

from __future__ import annotations

import difflib
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / "resources" / "conformance" / "manifest.toml"


def unquote(raw: str) -> str:
    text = raw.strip()
    if len(text) >= 2 and text[0] == '"' and text[-1] == '"':
        return text[1:-1]
    return text


def accepted_paths() -> list[Path]:
    paths: list[Path] = []
    kind = None
    current: dict[str, str] = {}
    for raw in MANIFEST.read_text().splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line in ("[[valid]]", "[[invalid]]"):
            if kind == "valid" and current.get("path"):
                paths.append(ROOT / "resources" / "conformance" / current["path"])
            kind = "valid" if line == "[[valid]]" else "invalid"
            current = {}
            continue
        if kind != "valid" or "=" not in line:
            continue
        key, val = [part.strip() for part in line.split("=", 1)]
        if key == "path":
            current["path"] = unquote(val)
    if kind == "valid" and current.get("path"):
        paths.append(ROOT / "resources" / "conformance" / current["path"])
    return paths


def exports_symbol(lib: Path, symbol: str) -> bool:
    proc = subprocess.run(
        ["nm", "-D", str(lib)], capture_output=True, text=True, check=False
    )
    return any(line.split()[-1:] == [symbol] for line in proc.stdout.splitlines())


def python_link_flags() -> list[str]:
    """The Python-enabled cdylib leaves libpython unresolved (extension-module)."""
    proc = subprocess.run(
        ["python3-config", "--ldflags", "--embed"],
        text=True,
        capture_output=True,
        check=False,
    )
    if proc.returncode == 0:
        return proc.stdout.split()
    return ["-lpython3.12"]


def run(cmd: list[str], **kwargs) -> None:
    proc = subprocess.run(cmd, check=False, text=True, capture_output=True, **kwargs)
    if proc.returncode != 0:
        sys.stderr.write(proc.stdout)
        sys.stderr.write(proc.stderr)
        raise SystemExit(f"command failed ({proc.returncode}): {' '.join(cmd)}")


def openmpi_allows_root_flag() -> bool:
    # Open MPI refuses root unless this flag is given. MPICH has no such flag.
    proc = subprocess.run(
        ["mpirun", "--help"],
        text=True,
        capture_output=True,
        check=False,
    )
    return "--allow-run-as-root" in (proc.stdout + proc.stderr)


def mpi_launch(n: int, args: list[str]) -> list[str]:
    launch = ["mpirun", "--oversubscribe"]
    if hasattr(os, "geteuid") and os.geteuid() == 0 and openmpi_allows_root_flag():
        launch.append("--allow-run-as-root")
    return [*launch, "-n", str(n), *args]


def compile_mpi(work: Path, lib: Path, env: dict[str, str]) -> tuple[Path, Path]:
    lib_dir = str(lib.parent)
    cxx = work / "eon_mpi_band"
    run(
        [
            "mpicxx",
            "-std=c++17",
            "-Wall",
            "-Wextra",
            "-Werror",
            f"-I{ROOT / 'include'}",
            str(ROOT / "examples" / "eon_mpi_band.cpp"),
            f"-L{lib_dir}",
            str(work / "check_readcon_library.o"),
            "-lreadcon_core",
            "-ldl",
            "-lpthread",
            "-lm",
            "-o",
            str(cxx),
        ],
        env=env,
    )
    mod = work / "mpimod"
    mod.mkdir()
    base = work / "readcon_mpi_base.o"
    mpi_obj = work / "readcon_mpi.o"
    run(
        [
            "mpifort",
            "-Wall",
            "-J",
            str(mod),
            "-c",
            str(ROOT / "fortran" / "ReadCon" / "src" / "readcon.f90"),
            "-o",
            str(base),
        ],
        env=env,
    )
    run(
        [
            "mpifort",
            "-Wall",
            "-J",
            str(mod),
            "-c",
            str(ROOT / "fortran" / "ReadCon" / "mpi" / "readcon_mpi.f90"),
            "-o",
            str(mpi_obj),
        ],
        env=env,
    )
    fort = work / "test_mpi_rw"
    run(
        [
            "mpifort",
            "-Wall",
            "-I",
            str(mod),
            str(ROOT / "fortran" / "ReadCon" / "mpi" / "test_mpi_rw.f90"),
            str(mpi_obj),
            str(base),
            f"-L{lib_dir}",
            str(work / "check_readcon_library.o"),
            "-lreadcon_core",
            "-ldl",
            "-lpthread",
            "-lm",
            "-o",
            str(fort),
        ],
        env=env,
    )
    return cxx, fort


def compare_file(label: str, path: Path, expected: bytes) -> int:
    got = path.read_bytes()
    if got == expected:
        return 0
    show_diff(label, expected, got)
    return 1


def mpi_rewrites(
    src: Path,
    expected: bytes,
    work: Path,
    env: dict[str, str],
    cxx: Path,
    fort: Path,
) -> int:
    mismatches = 0
    for n in (1, 2, 4):
        cxx_out = work / f"{src.stem}.cxx.n{n}.con"
        run(mpi_launch(n, [str(cxx), str(src), str(cxx_out)]), env=env)
        mismatches += compare_file(f"C++ MPI n={n} {src.name}", cxx_out, expected)
        mismatches += compare_file(
            f"C++ serial n={n} {src.name}",
            Path(str(cxx_out) + ".serial"),
            expected,
        )
        fort_base = work / f"{src.stem}.fort.n{n}"
        run(mpi_launch(n, [str(fort), str(src), str(fort_base)]), env=env)
        for suffix, kind in (
            (".f08", "Fortran MPI-IO"),
            (".fint", "Fortran gather"),
            (".serial", "Fortran serial"),
        ):
            mismatches += compare_file(
                f"{kind} n={n} {src.name}",
                Path(str(fort_base) + suffix),
                expected,
            )
        print(f"ok mpi {src.name} n={n}")
    return mismatches


def show_diff(label: str, expected: bytes, actual: bytes) -> None:
    diff = difflib.unified_diff(
        expected.decode().splitlines(keepends=True),
        actual.decode(errors="replace").splitlines(keepends=True),
        fromfile="python",
        tofile=label,
    )
    sys.stderr.write(f"\n{label} differs from Python\n")
    sys.stderr.writelines(diff)


def library_env(base: dict[str, str], shared: Path) -> dict[str, str]:
    """Prefer one ReadCon build while retaining the runtime's dependencies."""
    updated = base.copy()
    existing = [p for p in updated.get("LD_LIBRARY_PATH", "").split(os.pathsep) if p]
    parent = str(shared.parent)
    updated["LD_LIBRARY_PATH"] = os.pathsep.join(
        [parent, *(p for p in existing if p != parent)]
    )
    updated["READCON_CORE_LIB"] = str(shared)
    return updated


def main() -> None:
    lib = Path(os.environ["READCON_CORE_LIB"])
    py_lib = Path(os.environ.get("READCON_PYTHON_LIB", str(lib)))
    if not lib.is_file():
        raise SystemExit(f"missing shared library: {lib}")
    if not py_lib.is_file():
        raise SystemExit(f"missing Python extension: {py_lib}")
    files = accepted_paths()
    if not files:
        raise SystemExit("manifest has no accepted files")

    env = library_env(os.environ.copy(), lib)
    lib_dir = str(lib.parent)
    env["READCON_CORE_ROOT"] = str(ROOT)

    with tempfile.TemporaryDirectory(prefix="readcon-rewrite-") as tmp:
        work = Path(tmp)
        run(
            [
                "cc",
                "-Wall",
                "-Wextra",
                "-Werror",
                "-c",
                str(ROOT / "tests" / "c" / "check_readcon_library.c"),
                "-o",
                str(work / "check_readcon_library.o"),
            ],
            env=env,
        )
        py_dir = work / "pyimport"
        py_dir.mkdir()
        shutil.copy(py_lib, py_dir / "readcon.so")
        env["PYTHONPATH"] = str(py_dir) + os.pathsep + env.get("PYTHONPATH", "")

        py_link = python_link_flags() if exports_symbol(lib, "PyInit_readcon") else []
        cc = work / "rewrite_corpus_c"
        run(
            [
                "cc",
                "-O2",
                f"-I{ROOT / 'include'}",
                str(ROOT / "tests" / "c" / "rewrite_corpus.c"),
                f"-L{lib_dir}",
                str(work / "check_readcon_library.o"),
                "-lreadcon_core",
                *py_link,
                "-ldl",
                "-lpthread",
                "-o",
                str(cc),
            ],
            env=env,
        )

        mod_dir = work / "fmod"
        mod_dir.mkdir()
        run(
            [
                "gfortran",
                "-J",
                str(mod_dir),
                "-c",
                str(ROOT / "fortran" / "ReadCon" / "src" / "readcon.f90"),
                "-o",
                str(work / "readcon.o"),
            ],
            env=env,
        )
        fc = work / "rewrite_corpus_f"
        run(
            [
                "gfortran",
                "-I",
                str(mod_dir),
                str(ROOT / "tests" / "fortran" / "rewrite_corpus.f90"),
                str(work / "readcon.o"),
                f"-L{lib_dir}",
                str(work / "check_readcon_library.o"),
                "-lreadcon_core",
                *py_link,
                "-ldl",
                "-lpthread",
                "-lstdc++",
                "-o",
                str(fc),
            ],
            env=env,
        )

        julia_snippet = (
            "using ReadCon, Libdl\n"
            "frames = read_con(ARGS[1])\n"
            "loaded = Libdl.dlpath(ReadCon._get_lib())\n"
            '@assert samefile(loaded, ENV["READCON_CORE_LIB"]) loaded\n'
            "write_con(ARGS[2], frames)\n"
        )

        mpi_lib = os.environ.get("READCON_MPI_LIB")
        mpi_env = None
        cxx_bin = fort_bin = None
        if mpi_lib:
            mpi_env = library_env(env, Path(mpi_lib))
            mpi_env.setdefault("UCX_TLS", "tcp")
            mpi_env.setdefault("OMPI_ALLOW_RUN_AS_ROOT", "1")
            mpi_env.setdefault("OMPI_ALLOW_RUN_AS_ROOT_CONFIRM", "1")
            mpi_env.setdefault("PRTE_MCA_prte_allow_run_as_root", "1")
            mpi_env.setdefault("OMPI_MCA_btl", "tcp,self")
            mpi_env.setdefault("OMPI_MCA_pml", "ob1")
            cxx_bin, fort_bin = compile_mpi(work, Path(mpi_lib), mpi_env)

        mismatches = 0
        for src in files:
            out = work / src.name
            py_out = out.with_suffix(".py.con")
            c_out = out.with_suffix(".c.con")
            jl_out = out.with_suffix(".jl.con")
            f_out = out.with_suffix(".f.con")
            run(
                [
                    sys.executable,
                    "-c",
                    (
                        "import os, readcon, sys\n"
                        "if not os.path.samefile(readcon.__file__, sys.argv[3]):\n"
                        "    raise SystemExit(f'Unexpected extension: {readcon.__file__}')\n"
                        "frames = readcon.read_con(sys.argv[1])\n"
                        "readcon.write_con(sys.argv[2], frames)\n"
                    ),
                    str(src),
                    str(py_out),
                    str(py_dir / "readcon.so"),
                ],
                env=env,
            )
            run([str(cc), str(src), str(c_out)], env=env)
            run(
                [
                    "julia",
                    f"--project={ROOT / 'julia' / 'ReadCon'}",
                    "-e",
                    julia_snippet,
                    str(src),
                    str(jl_out),
                ],
                env=env,
            )
            run([str(fc), str(src), str(f_out)], env=env)
            py_bytes = py_out.read_bytes()
            for label, path in (("C", c_out), ("Julia", jl_out), ("Fortran", f_out)):
                got = path.read_bytes()
                if got != py_bytes:
                    mismatches += 1
                    show_diff(f"{label} {src.name}", py_bytes, got)
            print(f"ok {src.name} ({len(py_bytes)} bytes)")
            if cxx_bin is not None and fort_bin is not None and mpi_env is not None:
                mismatches += mpi_rewrites(
                    src, py_bytes, work, mpi_env, cxx_bin, fort_bin
                )

    if mismatches:
        raise SystemExit(f"{mismatches} rewrite(s) were not byte-identical")
    mpi = (
        " plus C++ and Fortran MPI at 1, 2, and 4 ranks"
        if os.environ.get("READCON_MPI_LIB")
        else ""
    )
    print(
        f"byte-identical rewrites: {len(files)} accepted files, C Python Julia Fortran{mpi}"
    )


if __name__ == "__main__":
    main()
