#!/usr/bin/env python3
"""Helpers for the Snakemake ``rerun_release`` release-tip rerun driver."""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path

from paper_root import paper_cpc

BENCH = Path(__file__).resolve().parent
ROOT = BENCH.parents[1]

SAVED_RECORD_PREFIXES = (
    "bench/h2h/scaling",
    "bench/h2h/formats/v0.23.3",
    "bench/h2h/million/v0.23.3",
    "bench/h2h/results",
    "bench/h2h/logs",
    "bench/fidelity/results",
    "benches/results",
)
PAPER_SAVED_PREFIXES = (
    "bench/results/r0174",
    "bench/results/v0.23.3",
    "data",
    "logs",
)


def _git(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", "-C", str(ROOT), *args],
        check=False,
        capture_output=True,
        text=True,
    )


def require_clean_and_remote() -> str:
    status = _git("status", "--porcelain", "--untracked-files=all")
    if status.returncode != 0:
        raise SystemExit(status.stderr or "git status failed")
    if status.stdout.strip():
        raise SystemExit(
            "refusing release rerun on a dirty tree:\n" + status.stdout.strip()
        )
    head = _git("rev-parse", "HEAD")
    if head.returncode != 0:
        raise SystemExit(head.stderr or "git rev-parse HEAD failed")
    sha = head.stdout.strip()
    branches = _git("branch", "-r", "--contains", "HEAD")
    if branches.returncode != 0 or not branches.stdout.strip():
        raise SystemExit(
            f"refusing release rerun: {sha} is not contained on any remote branch "
            "(git branch -r --contains HEAD returned none)"
        )
    return sha


def refuse_saved_output(path_str: str) -> None:
    resolved = Path(path_str)
    if not resolved.is_absolute():
        resolved = (ROOT / path_str).resolve()
    else:
        resolved = resolved.resolve()
    raw_root = os.environ.get("READCON_PAPER_ROOT", "").strip()
    if raw_root:
        cpc = Path(raw_root).expanduser().resolve() / "cpc"
        try:
            rel_cpc = resolved.relative_to(cpc).as_posix()
        except ValueError:
            rel_cpc = ""
        if rel_cpc:
            for prefix in PAPER_SAVED_PREFIXES:
                if rel_cpc == prefix or rel_cpc.startswith(prefix + "/"):
                    raise SystemExit(
                        f"refusing to write a saved record directory: {resolved}"
                    )
            return
    try:
        rel = resolved.relative_to(ROOT.resolve()).as_posix()
    except ValueError as exc:
        raise SystemExit(f"refusing output outside repository: {path_str}") from exc
    for prefix in SAVED_RECORD_PREFIXES:
        if rel == prefix or rel.startswith(prefix + "/"):
            raise SystemExit(f"refusing to write a saved record directory: {rel}")


def run_dlpack_cost(cpc_out: Path, repeats: int) -> None:
    if repeats < 6:
        raise SystemExit("repeats must be at least 6")
    manifest = paper_cpc() / "bench" / "dlpack_cost" / "Cargo.toml"
    subprocess.run(
        ["cargo", "build", "--release", "--manifest-path", str(manifest)],
        cwd=ROOT,
        check=True,
    )
    from sample_protocol import core_list, serial_cpu

    binary = paper_cpc() / "bench" / "dlpack_cost" / "target" / "release" / "dlpack_cost"
    pin = serial_cpu()
    proc = subprocess.run(
        ["taskset", "-c", pin, str(binary)],
        cwd=ROOT,
        check=True,
        capture_output=True,
        text=True,
    )
    body = proc.stdout if proc.stdout.endswith("\n") else proc.stdout + "\n"
    when = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    header = (
        f"date_utc={when}\ncommand={binary}\n"
        f"cpus={core_list()}\npinned={pin}\n"
    )
    data_dir = cpc_out / "data"
    logs_dir = cpc_out / "logs"
    gen_dir = cpc_out / "generated"
    for folder in (data_dir, logs_dir, gen_dir):
        folder.mkdir(parents=True, exist_ok=True)
    record = data_dir / "dlpack_cost.txt"
    record.write_text(header + body + "exit=0\n", encoding="utf-8")
    (logs_dir / "dlpack_cost.log").write_text(
        header + body + "exit=0\n", encoding="utf-8"
    )

    sys.path.insert(0, str(paper_cpc() / "scripts"))
    import bench_dlpack

    bench_dlpack.OUT = gen_dir
    bench_dlpack.LOG = logs_dir / "dlpack-exchange.log"
    bench_dlpack.MACROS = gen_dir / "dlpack_exchange_values.tex"
    bench_dlpack.TABLE = gen_dir / "dlpack_table.tex"
    bench_dlpack.FIGURE = gen_dir / "dlpack.pdf"
    bench_dlpack.REPEATS = max(6, repeats)
    rc = bench_dlpack.main()
    if rc != 0:
        raise SystemExit(f"bench_dlpack failed with exit code {rc}")


def run_mpi_v2(cpc_out: Path, repeats: int) -> None:
    if repeats < 6:
        raise SystemExit("repeats must be at least 6")
    logs_dir = cpc_out / "logs"
    results_dir = cpc_out / "results" / "v2"
    logs_dir.mkdir(parents=True, exist_ok=True)
    results_dir.mkdir(parents=True, exist_ok=True)
    sys.path.insert(0, str(paper_cpc() / "bench"))
    import run_mpi_v2

    run_mpi_v2.OUT = results_dir
    run_mpi_v2.LOG = logs_dir / "mpi.log"
    run_mpi_v2.REPEATS = max(6, repeats)
    run_mpi_v2.main()


def run_mpi_fallback(cpc_out: Path) -> None:
    logs_dir = cpc_out / "logs"
    logs_dir.mkdir(parents=True, exist_ok=True)
    sys.path.insert(0, str(paper_cpc() / "scripts"))
    import mpi_fallback

    mpi_fallback.LOG = logs_dir / "mpi-fallback.log"
    rc = mpi_fallback.main()
    if rc != 0:
        raise SystemExit(f"mpi_fallback failed with exit code {rc}")


def run_reader_exchange_cpc(cpc_out: Path, repeats: int) -> None:
    if repeats < 6:
        raise SystemExit("repeats must be at least 6")
    logs_dir = cpc_out / "logs"
    logs_dir.mkdir(parents=True, exist_ok=True)
    sys.path.insert(0, str(paper_cpc() / "scripts"))
    import bench_readers

    bench_readers.LOG = logs_dir / "reader-exchange.log"
    bench_readers.REPEATS = max(6, repeats)
    rc = bench_readers.main()
    if rc != 0:
        raise SystemExit(f"bench_readers failed with exit code {rc}")


def run_db_appendix(cpc_out: Path, repeats: int) -> None:
    if repeats < 6:
        raise SystemExit("repeats must be at least 6")
    db_out = cpc_out / "data" / "db"
    db_out.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    env["READCON_DB_REPEATS"] = str(max(12, repeats))
    subprocess.run(
        [sys.executable, str(paper_cpc() / "scripts" / "make_db_traces.py")],
        cwd=ROOT,
        env=env,
        check=True,
    )
    subprocess.run(
        [
            sys.executable,
            str(paper_cpc() / "scripts" / "measure_db.py"),
            "--out",
            str(db_out),
        ],
        cwd=ROOT,
        env=env,
        check=True,
    )


def run_novel_fidelity(cpc_out: Path) -> None:
    novel_out = cpc_out / "data" / "novel"
    novel_out.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        [
            sys.executable,
            str(paper_cpc() / "scripts" / "measure_novel.py"),
            "--out",
            str(novel_out),
        ],
        cwd=ROOT,
        check=True,
    )


def run_camp24_extras(scaling_out: Path, repeats: int) -> None:
    if repeats < 6:
        raise SystemExit("repeats must be at least 6")
    camp_out = scaling_out / "camp24"
    camp_out.mkdir(parents=True, exist_ok=True)
    (camp_out / "logs").mkdir(parents=True, exist_ok=True)
    import camp24_run

    camp24_run.OUT = camp_out
    camp24_run.LOGS = camp_out / "logs"
    camp24_run.REPEATS = max(6, repeats)
    camp24_run.ranked()
    camp24_run.ab_ranked()
    camp24_run.conbin()
    camp24_run.conbin_writes()
    camp24_run.host()


def write_formats_lscpu(formats_dir: Path) -> None:
    host_json = formats_dir / "1m" / "host.json"
    if not host_json.is_file():
        raise SystemExit(f"missing {host_json} to extract lscpu.txt")
    data = json.loads(host_json.read_text(encoding="utf-8"))
    lscpu = data.get("lscpu")
    if not lscpu:
        lscpu = subprocess.check_output(["lscpu"], text=True)
    (formats_dir / "lscpu.txt").write_text(lscpu, encoding="utf-8")


def require_scaling_threadfix(scaling_out: Path) -> None:
    """Refuse a threadfix record that has no before phase."""
    sys.path.insert(0, str(BENCH))
    import gil_threadfix_bench

    gil_threadfix_bench.require_threadfix_record(
        scaling_out / "threadfix-before-after.json"
    )


def write_threadfix_table(scaling_out: Path, cpc_out: Path) -> None:
    """Write the paper table, refusing an after-only threadfix record."""
    sys.path.insert(0, str(BENCH))
    sys.path.insert(0, str(paper_cpc() / "scripts"))
    import threadfix_tables

    payload = threadfix_tables.load(scaling_out / "threadfix-before-after.json")
    dest = cpc_out / "generated" / "threadfix_table.tex"
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_text(threadfix_tables.table(payload), encoding="utf-8")


def write_superseded_markers(
    tip: str,
    scaling_out: Path,
    formats_out: Path,
    million_out: Path,
    million_results_out: Path,
    cpc_out: Path,
) -> None:
    require_scaling_threadfix(scaling_out)
    cpc = paper_cpc()
    replacements = {
        ROOT / "bench/h2h/scaling/rel1": scaling_out,
        ROOT / "bench/h2h/scaling/v0.23.3/mpi-pwrite": scaling_out / "camp24",
        ROOT / "bench/h2h/formats/v0.23.3": formats_out,
        ROOT / "bench/h2h/million/v0.23.3": million_out,
        cpc / "bench/results/v0.23.3/million": million_results_out,
        cpc / "data/db": cpc_out / "data" / "db",
        cpc / "data/novel": cpc_out / "data" / "novel",
        cpc / "data/mpi": cpc_out / "results" / "v2",
        cpc / "logs": cpc_out / "logs",
    }
    for old_dir, new_dir in replacements.items():
        if not old_dir.is_dir():
            continue
        try:
            rel_new = new_dir.resolve().relative_to(ROOT.resolve()).as_posix()
        except ValueError:
            rel_new = new_dir.resolve().as_posix()
        (old_dir / "SUPERSEDED.md").write_text(
            f"Superseded by {rel_new}.\nTip: {tip}.\n",
            encoding="utf-8",
        )
    marker = scaling_out / "SUPERSEDED.OK"
    marker.write_text(f"tip {tip}\n", encoding="utf-8")


def finalize_paper(
    scaling_out: Path,
    formats_out: Path,
    million_results_out: Path,
    cpc_out: Path,
) -> None:
    write_threadfix_table(scaling_out, cpc_out)
    env = os.environ.copy()
    env["FORMAT_H2H_RECORDS"] = str(formats_out.resolve())
    env["READS_JSON"] = str((scaling_out / "reads.json").resolve())
    env["READER_EXCHANGE_JSON"] = str((scaling_out / "reader-exchange.json").resolve())
    env["DLPACK_COST_RECORD"] = str((cpc_out / "data" / "dlpack_cost.txt").resolve())
    env["MPI_LOG"] = str((cpc_out / "logs" / "mpi.log").resolve())
    env["READCON_DB_LOG"] = str((scaling_out / "db.log").resolve())
    env["READER_EXCHANGE_LOG"] = str(
        (cpc_out / "logs" / "reader-exchange.log").resolve()
    )
    env["MILLION_RESULTS_DIR"] = str(million_results_out.resolve())

    subprocess.run(
        [sys.executable, str(paper_cpc() / "scripts" / "clause_coverage.py")],
        cwd=ROOT,
        env=env,
        check=True,
    )
    subprocess.run(
        [sys.executable, str(paper_cpc() / "scripts" / "regen_paper.py")],
        cwd=ROOT,
        env=env,
        check=True,
    )
    subprocess.run(
        [sys.executable, str(paper_cpc() / "scripts" / "trace_numbers.py"), "--check"],
        cwd=ROOT,
        env=env,
        check=True,
    )
    (scaling_out / "PAPER_OK").write_text("ok\n", encoding="utf-8")


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--cpus",
        default=None,
        help="CPU list or range inside the affinity mask (default: the mask)",
    )
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_dlpack = sub.add_parser("dlpack-cost")
    p_dlpack.add_argument("--cpc-out", type=Path, required=True)
    p_dlpack.add_argument("--repeats", type=int, default=6)

    p_mpi = sub.add_parser("mpi-v2")
    p_mpi.add_argument("--cpc-out", type=Path, required=True)
    p_mpi.add_argument("--repeats", type=int, default=6)

    p_fb = sub.add_parser("mpi-fallback")
    p_fb.add_argument("--cpc-out", type=Path, required=True)

    p_re = sub.add_parser("reader-exchange-cpc")
    p_re.add_argument("--cpc-out", type=Path, required=True)
    p_re.add_argument("--repeats", type=int, default=6)

    p_db = sub.add_parser("db-appendix")
    p_db.add_argument("--cpc-out", type=Path, required=True)
    p_db.add_argument("--repeats", type=int, default=12)

    p_nv = sub.add_parser("novel-fidelity")
    p_nv.add_argument("--cpc-out", type=Path, required=True)

    p_c24 = sub.add_parser("camp24-extras")
    p_c24.add_argument("--scaling-out", type=Path, required=True)
    p_c24.add_argument("--repeats", type=int, default=6)

    p_ls = sub.add_parser("formats-lscpu")
    p_ls.add_argument("--formats-out", type=Path, required=True)

    p_sup = sub.add_parser("supersede")
    p_sup.add_argument("--tip", required=True)
    p_sup.add_argument("--scaling-out", type=Path, required=True)
    p_sup.add_argument("--formats-out", type=Path, required=True)
    p_sup.add_argument("--million-out", type=Path, required=True)
    p_sup.add_argument("--million-results-out", type=Path, required=True)
    p_sup.add_argument("--cpc-out", type=Path, required=True)

    p_pap = sub.add_parser("finalize-paper")
    p_pap.add_argument("--scaling-out", type=Path, required=True)
    p_pap.add_argument("--formats-out", type=Path, required=True)
    p_pap.add_argument("--million-results-out", type=Path, required=True)
    p_pap.add_argument("--cpc-out", type=Path, required=True)

    args = parser.parse_args()
    from sample_protocol import use_cpus

    use_cpus(args.cpus)
    if args.cmd == "dlpack-cost":
        run_dlpack_cost(ROOT / args.cpc_out, args.repeats)
    elif args.cmd == "mpi-v2":
        run_mpi_v2(ROOT / args.cpc_out, args.repeats)
    elif args.cmd == "mpi-fallback":
        run_mpi_fallback(ROOT / args.cpc_out)
    elif args.cmd == "reader-exchange-cpc":
        run_reader_exchange_cpc(ROOT / args.cpc_out, args.repeats)
    elif args.cmd == "db-appendix":
        run_db_appendix(ROOT / args.cpc_out, args.repeats)
    elif args.cmd == "novel-fidelity":
        run_novel_fidelity(ROOT / args.cpc_out)
    elif args.cmd == "camp24-extras":
        run_camp24_extras(ROOT / args.scaling_out, args.repeats)
    elif args.cmd == "formats-lscpu":
        write_formats_lscpu(ROOT / args.formats_out)
    elif args.cmd == "supersede":
        write_superseded_markers(
            args.tip,
            ROOT / args.scaling_out,
            ROOT / args.formats_out,
            ROOT / args.million_out,
            ROOT / args.million_results_out,
            ROOT / args.cpc_out,
        )
    elif args.cmd == "finalize-paper":
        finalize_paper(
            ROOT / args.scaling_out,
            ROOT / args.formats_out,
            ROOT / args.million_results_out,
            ROOT / args.cpc_out,
        )


if __name__ == "__main__":
    main()
