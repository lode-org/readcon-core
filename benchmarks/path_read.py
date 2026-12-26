"""ASV timing of ``readcon.read_con`` on a plain CON path.

One warmup is outside the sample. asv repeats the call. The file is a
32-atom frame with small shifts per copy, the shape of the 100k-frame read.
"""

from __future__ import annotations

from pathlib import Path


_repo = next(
    _p for _p in Path(__file__).resolve().parents if (_p / "readcon_bench.py").is_file()
)
__import__("sys").path.insert(0, str(_repo))
_BENCH = __import__("readcon_bench")
bench_scratch = _BENCH.bench_scratch
bench_file = _BENCH.bench_file
bench_dir = _BENCH.bench_dir


HEADER = (
    '{"con_spec_version":3,"con_spec_minor":1,'
    '"units":{"length":"angstrom","energy":"eV"}}\n'
    "20.0 20.0 20.0\n90.0 90.0 90.0\n\n\n1\n32\n63.546\nCu\n"
    "Coordinates of Component 1\n"
)
BODY = "".join(
    f"{(atom * 3 % 10000) / 1000:.8f} {(atom * 3 + 1) % 10000 / 1000:.8f} "
    f"{(atom * 3 + 2) % 10000 / 1000:.8f} 0 {atom}\n"
    for atom in range(32)
)
# The blank line is the first header line of the frame.
FRAME = "\n" + HEADER + BODY


def _path(n_frames: int) -> str:
    import sys

    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "bench" / "h2h"))
    from frames_guard import write_distinct_copies

    path = bench_file("path-read", ".con")
    write_distinct_copies(path, FRAME, n_frames)
    return str(path)


class PathRead:
    timeout = 600
    repeat = 6
    number = 1

    def setup(self):
        import readcon

        self.readcon = readcon
        self.path = _path(200)
        self.n = 200

    def teardown(self):
        Path(self.path).unlink(missing_ok=True)

    def time_read_con(self):
        frames = self.readcon.read_con(self.path, n_threads=1)
        if len(frames) != self.n:
            raise AssertionError(len(frames))
