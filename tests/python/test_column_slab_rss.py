"""Peak RSS of read_column_slabs stays within read_con.

This is a correctness check of the resident set, not a timing benchmark.
The file is 50 frames of 40000 atoms. Coordinates change on every frame,
so the read does not take the repeated-tile path.
"""

from __future__ import annotations

import subprocess
import sys
import textwrap
from pathlib import Path

_CHILD = textwrap.dedent(
    """
    import hashlib
    import sys

    import numpy as np

    import readcon

    path, mode, threads = sys.argv[1:]
    threads = int(threads)

    def vmhwm() -> int:
        with open("/proc/self/status", encoding="ascii") as handle:
            for line in handle:
                if line.startswith("VmHWM:"):
                    return int(line.split()[1])
        raise SystemExit("VmHWM missing")

    if mode == "slabs":
        got = readcon.read_column_slabs(path, n_threads=threads)
        hwm = vmhwm()
        positions = np.asarray(got["positions"])
        assert positions.shape == (50, 40000, 3)
        digest = hashlib.sha256(np.ascontiguousarray(positions).tobytes()).hexdigest()
    elif mode == "con":
        frames = readcon.read_con(path, n_threads=threads)
        hwm = vmhwm()
        assert len(frames) == 50
        digest = hashlib.sha256()
        for frame in frames:
            xyz = np.ascontiguousarray(np.asarray(frame.xyz), dtype=np.float64)
            digest.update(xyz.tobytes())
        digest = digest.hexdigest()
    else:
        raise SystemExit(mode)
    print(f"{hwm} {digest}")
    """
)


def _write_large(path: Path) -> None:
    n_atoms = 40_000
    n_frames = 50
    header = (
        "large\n"
        '{"con_spec_version":2}\n'
        "40.0 40.0 40.0\n"
        "90.0 90.0 90.0\n"
        "0 0\n"
        "0 0 0\n"
        "1\n"
        f"{n_atoms}\n"
        "63.546\n"
        "Cu\n"
        "Coordinates of Component 1\n"
    )
    with path.open("w", encoding="ascii", newline="\n") as handle:
        for frame in range(n_frames):
            handle.write(header)
            shift = frame * 0.01
            for atom in range(n_atoms):
                handle.write(f"{shift + atom * 1e-5:.6f} 0.500000 -0.250000 0 {atom}\n")


def _measure(path: Path, mode: str, threads: int) -> tuple[int, str]:
    proc = subprocess.run(
        [sys.executable, "-c", _CHILD, str(path), mode, str(threads)],
        check=False,
        capture_output=True,
        text=True,
    )
    assert proc.returncode == 0, proc.stderr
    hwm, digest = proc.stdout.split()
    return int(hwm), digest


def test_column_slab_rss_stays_within_read_con(tmp_path: Path) -> None:
    path = tmp_path / "large.con"
    _write_large(path)
    size = path.stat().st_size
    assert size >= 60_000_000
    for threads in (1, 4):
        slab_hwm, slab_hash = _measure(path, "slabs", threads)
        con_hwm, con_hash = _measure(path, "con", threads)
        assert slab_hash == con_hash
        assert slab_hwm <= con_hwm, (threads, slab_hwm, con_hwm, size)
