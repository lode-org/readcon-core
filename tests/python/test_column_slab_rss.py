"""Peak RSS of read_column_slabs stays under read_con.

This is a correctness check of the resident set, not a timing benchmark.
The plain file is 50 frames of 40000 atoms. Coordinates change on every
frame, so the read does not take the repeated-tile path. The copying
fill sits within about 8 MB of read_con, so the plain-file bound is
read_con minus 20 MB. A fresh interpreter measures each sample. A sample
is the peak minus the resident set right before the read. It starts from
the same mapped pages in every interpreter, also when another process has
read its memory.
"""

from __future__ import annotations

import gzip
import statistics
import subprocess
import sys
import textwrap
from pathlib import Path

# KB. The in-place fill is about 30 MB under read_con. The copying fill
# is at most about 8 MB under it, so 20 MB rejects that path.
_PLAIN_MARGIN_KB = 20 * 1024

_CHILD = textwrap.dedent(
    """
    import ctypes
    import hashlib
    import os
    import sys
    import time

    import numpy as np

    import readcon

    path, mode, threads, n_frames, n_atoms, kind = sys.argv[1:]
    threads = int(threads)
    n_frames = int(n_frames)
    n_atoms = int(n_atoms)

    def status(key) -> int:
        with open("/proc/self/status", encoding="ascii") as handle:
            for line in handle:
                if line.startswith(key + ":"):
                    return int(line.split()[1])
        raise SystemExit(key + " missing")

    # GitHub's runner agent reads each new process through /proc/<pid>/mem
    # for about 0.1 s after the import. That maps library pages here, which
    # VmHWM counts. It also maps the zero page into untouched parts of the
    # mimalloc arena, and the first write there then takes 4 KiB instead of
    # a 2 MiB huge page, which hides a read that touches one more of them.
    libc = ctypes.CDLL(None, use_errno=True)
    libc.madvise.argtypes = (ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int)
    huge = 2 * 1024 * 1024

    def mappings() -> list:
        found = []
        with open("/proc/self/smaps", encoding="utf-8") as handle:
            for line in handle:
                words = line.split()
                if words[0] == "VmFlags:":
                    found.append((low, high, perms, name, words[1:]))
                elif not words[0].endswith(":"):
                    low, high = (int(end, 16) for end in words[0].split("-"))
                    perms = words[1]
                    name = line.split(None, 5)[5].strip() if len(words) > 5 else ""
        return found

    def unmap(low, size) -> None:
        # 4 is MADV_DONTNEED.
        if libc.madvise(low, size, 4) != 0:
            raise SystemExit("madvise: " + os.strerror(ctypes.get_errno()))

    def give_back_zero_pages() -> int:
        # In the top byte of a pagemap entry, 0x80 is present, 0x40 is
        # swapped, and 0x01 is mapped only here, which a zero page never is.
        # A chunk without a page of its own reads as zeros either way.
        given = 0
        with open("/proc/self/pagemap", "rb", buffering=0) as handle:
            for low, high, _, _, flags in mappings():
                if "hg" not in flags:
                    continue
                for at in range(-(-low // huge) * huge, high // huge * huge, huge):
                    handle.seek(at // 4096 * 8)
                    tops = handle.read(huge // 4096 * 8)[7::8]
                    if any(top & 0x80 for top in tops) and not any(
                        top & 0x41 for top in tops
                    ):
                        unmap(at, huge)
                        given += 1
        return given

    def settle() -> None:
        size = status("RssFile")
        quiet = time.monotonic()
        limit = quiet + 5.0
        while (now := time.monotonic()) < limit and now - quiet < 0.15:
            time.sleep(0.01)
            seen = status("RssFile")
            if give_back_zero_pages() or seen != size:
                size = seen
                quiet = time.monotonic()

    def fix_library_pages() -> None:
        # Every library is mapped in full, so neither the agent nor the read
        # adds to it. The code of readcon alone is unmapped again: a read
        # that enters more of it still counts, always from the same start.
        home = os.path.dirname(readcon.__file__) + "/"
        with open("/proc/self/mem", "rb", buffering=0) as handle:
            for low, high, perms, name, _ in mappings():
                if not (perms.startswith("r") and name.startswith("/")):
                    continue
                for at in range(low, high, 65536):
                    handle.seek(at)
                    try:
                        handle.read(min(65536, high - at))
                    except OSError:
                        break
        for low, high, perms, name, _ in mappings():
            if perms == "r-xp" and name.startswith(home):
                unmap(low, high - low)
                break
        else:
            raise SystemExit("no code of readcon is mapped")

    settle()
    fix_library_pages()
    with open("/proc/self/clear_refs", "w", encoding="ascii") as handle:
        handle.write("5")
    start = status("VmRSS")

    def vmhwm() -> int:
        return status("VmHWM") - start

    digest = ""
    copies = 0
    inplace = 0
    caught = {"type": "", "message": "", "line": "", "frame": ""}

    def note_exc(err) -> None:
        caught["type"] = type(err).__name__
        caught["message"] = str(err)
        line = getattr(err, "line", None)
        frame = getattr(err, "frame_index", None)
        caught["line"] = "" if line is None else str(line)
        caught["frame"] = "" if frame is None else str(frame)

    if mode == "slabs":
        try:
            got = readcon.read_column_slabs(path, n_threads=threads)
        except Exception as exc:
            hwm = vmhwm()
            note_exc(exc)
        else:
            hwm = vmhwm()
            copies = readcon.column_fill_staging_copies()
            inplace = readcon.column_plain_inplace_fills()
            if kind in ("ok", "vel", "energy", "force", "charge", "spread"):
                positions = np.asarray(got["positions"])
                assert positions.shape == (n_frames, n_atoms, 3)
                digest_hash = hashlib.sha256(np.ascontiguousarray(positions).tobytes())
                if kind == "vel":
                    velocities = np.asarray(got["velocities"])
                    assert velocities.shape == (n_frames, n_atoms, 3)
                    digest_hash.update(np.ascontiguousarray(velocities).tobytes())
                elif kind == "energy":
                    energies = np.asarray(got["energies"])
                    assert energies.shape == (n_frames, n_atoms)
                    digest_hash.update(np.ascontiguousarray(energies).tobytes())
                elif kind == "force":
                    forces = np.asarray(got["forces"])
                    assert forces.shape == (n_frames, n_atoms, 3)
                    digest_hash.update(np.ascontiguousarray(forces).tobytes())
                elif kind == "charge":
                    charges = np.asarray(got["charges"])
                    assert charges.shape == (n_frames, n_atoms)
                    digest_hash.update(np.ascontiguousarray(charges).tobytes())
                elif kind == "spread":
                    spreads = np.asarray(got["spreads"])
                    assert spreads.shape == (n_frames, n_atoms, 3)
                    digest_hash.update(np.ascontiguousarray(spreads).tobytes())
                digest = digest_hash.hexdigest()
    elif mode == "con":
        try:
            frames = readcon.read_con(path, n_threads=threads)
        except Exception as exc:
            hwm = vmhwm()
            note_exc(exc)
        else:
            hwm = vmhwm()
            if kind in ("ok", "vel", "energy", "force", "charge", "spread"):
                assert len(frames) == n_frames
                digest_hash = hashlib.sha256()
                for frame in frames:
                    xyz = np.ascontiguousarray(
                        np.asarray(frame.xyz), dtype=np.float64
                    )
                    digest_hash.update(xyz.tobytes())
                    if kind == "vel":
                        vel = np.ascontiguousarray(
                            np.asarray(frame.vel), dtype=np.float64
                        )
                        digest_hash.update(vel.tobytes())
                    elif kind == "energy":
                        energy = np.ascontiguousarray(
                            np.asarray(frame.energies_array()), dtype=np.float64
                        )
                        digest_hash.update(energy.tobytes())
                    elif kind == "force":
                        force = np.ascontiguousarray(
                            np.asarray(frame.forces_array()), dtype=np.float64
                        )
                        digest_hash.update(force.tobytes())
                    elif kind == "charge":
                        charge = np.ascontiguousarray(
                            [atom.charge for atom in frame.atoms], dtype=np.float64
                        )
                        digest_hash.update(charge.tobytes())
                    elif kind == "spread":
                        spread = np.ascontiguousarray(
                            np.asarray(frame.spread), dtype=np.float64
                        )
                        digest_hash.update(spread.tobytes())
                digest = digest_hash.hexdigest()
    else:
        raise SystemExit(mode)
    print(hwm)
    print(digest)
    print(copies)
    print(caught["type"])
    print(caught["message"])
    print(inplace)
    print(caught["line"])
    print(caught["frame"])
    """
)


def _write_velocities(path: Path, n_atoms: int, opener: str = "") -> None:
    """One frame of coordinates plus a legacy velocity section.

    `opener` is the section blank before the newline. An empty opener is
    a newline. VT, NBSP, and NEL are the blanks the stock scan used to
    leave on the buffered path.
    """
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
    with path.open("w", encoding="utf-8", newline="\n") as handle:
        handle.write(header)
        for atom in range(n_atoms):
            handle.write(f"{atom * 1e-5:.6f} 0.500000 -0.250000 0 {atom}\n")
        handle.write(f"{opener}\nCu\nVelocities of Component 1\n")
        for atom in range(n_atoms):
            handle.write(f"0.010000 -0.020000 0.030000 0 {atom}\n")


def _write_declared_section(
    path: Path,
    n_atoms: int,
    section: str,
    opener: str = "",
    bad_row: bool = False,
) -> None:
    """One frame whose metadata names one stock section.

    `opener` is the section blank before the newline. `bad_row` makes the
    first section row the token `bad`.
    """
    label = {
        "energies": "Energies",
        "forces": "Forces",
        "velocities": "Velocities",
        "charges": "Charges",
        "spreads": "Spreads",
    }[section]
    header = (
        "large\n"
        f'{{"con_spec_version":2,"sections":["{section}"]}}\n'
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
    with path.open("w", encoding="utf-8", newline="\n") as handle:
        handle.write(header)
        for atom in range(n_atoms):
            handle.write(f"{atom * 1e-5:.6f} 0.500000 -0.250000 0 {atom}\n")
        handle.write(f"{opener}\nCu\n{label} of Component 1\n")
        for atom in range(n_atoms):
            if bad_row and atom == 0:
                handle.write("bad\n")
            elif section in ("energies", "charges"):
                handle.write(f"{atom * 1e-4:.6f} 0 {atom}\n")
            elif section == "spreads":
                handle.write(f"0.010000 0.020000 0.030000 0 {atom}\n")
            else:
                handle.write(f"0.010000 -0.020000 0.030000 0 {atom}\n")


def _write_bad_velocity(path: Path, n_atoms: int) -> None:
    """One wide velocity frame. The first velocity row does not parse."""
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
        handle.write(header)
        for atom in range(n_atoms):
            handle.write(f"{atom * 1e-5:.6f} 0.500000 -0.250000 0 {atom}\n")
        handle.write("\nCu\nVelocities of Component 1\nbad\n")
        for atom in range(1, n_atoms):
            handle.write(f"0.010000 -0.020000 0.030000 0 {atom}\n")


def _write_coords(
    path: Path, n_atoms: int, n_frames: int, *, bad_frame: int | None
) -> None:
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
                if bad_frame == frame and atom == 0:
                    handle.write(f"bad 0.500000 -0.250000 0 {atom}\n")
                else:
                    handle.write(
                        f"{shift + atom * 1e-5:.6f} 0.500000 -0.250000 0 {atom}\n"
                    )


def _write_undeclared_energies(path: Path, n_atoms: int) -> None:
    """Coordinates, then an Energies block, with no sections list.

    The metadata is ``{"con_spec_version":2}``. The blank opens the next
    frame, so the frame reader reports the Energies label as a bad box line
    of frame 1 and does not read the rows. Buffering the file reads them.
    """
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
        handle.write(header)
        for atom in range(n_atoms):
            handle.write(f"{atom * 1e-5:.6f} 0.500000 -0.250000 0 {atom}\n")
        handle.write("\nCu\nEnergies of Component 1\n")
        for atom in range(n_atoms):
            handle.write(f"{atom * 1e-4:.6f} 0 {atom}\n")


def _measure(
    path: Path, mode: str, threads: int, n_frames: int, n_atoms: int, kind: str
) -> tuple[int, str, int, str, str]:
    proc = subprocess.run(
        [
            sys.executable,
            "-c",
            _CHILD,
            str(path),
            mode,
            str(threads),
            str(n_frames),
            str(n_atoms),
            kind,
        ],
        check=False,
        capture_output=True,
        text=True,
    )
    assert proc.returncode == 0, proc.stderr
    lines = proc.stdout.splitlines()
    hwm, digest, copies, exc_type, exc_message, inplace, exc_line, exc_frame = lines
    return (
        int(hwm),
        digest,
        int(copies),
        exc_type,
        exc_message,
        int(inplace),
        exc_line,
        exc_frame,
    )


def _pair(
    path: Path,
    threads: int,
    n_frames: int,
    n_atoms: int,
    *,
    kind: str,
    margin_kb: int,
    expect_inplace: bool | None = None,
    expect_line: int | None = None,
    expect_frame: int | None = None,
) -> None:
    diffs = []
    for _ in range(5):
        (
            slab_hwm,
            slab_hash,
            copies,
            slab_type,
            slab_message,
            inplace,
            slab_line,
            slab_frame,
        ) = _measure(path, "slabs", threads, n_frames, n_atoms, kind)
        con_hwm, con_hash, _, con_type, con_message, _, con_line, con_frame = _measure(
            path, "con", threads, n_frames, n_atoms, kind
        )
        if kind in ("ok", "vel", "energy", "force", "charge", "spread"):
            assert slab_hash == con_hash, (threads, path.name)
            assert copies == 0, (threads, copies, path.name)
            assert slab_type == "" and con_type == ""
            if expect_inplace is not None:
                assert (inplace == 1) is expect_inplace, (threads, inplace, path.name)
        else:
            assert slab_type == con_type, (slab_type, con_type, threads, path.name)
            assert slab_message == con_message
            assert slab_type != ""
            assert slab_line == con_line, (slab_line, con_line, threads, path.name)
            assert slab_frame == con_frame, (slab_frame, con_frame, threads, path.name)
            if expect_line is not None:
                assert slab_line == str(expect_line), (
                    slab_line,
                    expect_line,
                    path.name,
                )
            if expect_frame is not None:
                assert slab_frame == str(expect_frame), (
                    slab_frame,
                    expect_frame,
                    path.name,
                )
        diffs.append(slab_hwm - con_hwm)
    median = statistics.median(diffs)
    assert median + margin_kb <= 0, (
        threads,
        diffs,
        median,
        margin_kb,
        path.name,
        path.stat().st_size,
    )


def _median_pair(
    path: Path, threads: int, n_frames: int, n_atoms: int, pairs: int
) -> None:
    diffs = []
    for _ in range(pairs):
        slab_hwm, slab_hash, copies, slab_type, _, inplace, _, _ = _measure(
            path, "slabs", threads, n_frames, n_atoms, "ok"
        )
        con_hwm, con_hash, _, con_type, _, _, _, _ = _measure(
            path, "con", threads, n_frames, n_atoms, "ok"
        )
        assert slab_hash == con_hash, (threads, path.name)
        assert copies == 0, (threads, copies, path.name)
        assert slab_type == "" and con_type == ""
        assert inplace == 0, (threads, inplace, path.name)
        diffs.append(slab_hwm - con_hwm)
    median = statistics.median(diffs)
    assert median <= 0, (threads, diffs, median, path.name, path.stat().st_size)


def test_one_coordinate_frame_stays_within_read_con(tmp_path: Path) -> None:
    for atoms in (20_000, 70_000):
        path = tmp_path / f"one-{atoms}.con"
        _write_coords(path, atoms, 1, bad_frame=None)
        _median_pair(path, 1, 1, atoms, pairs=5)


def test_column_slab_rss_stays_within_read_con(tmp_path: Path) -> None:
    # One coordinate frame under 700 KiB. The column scanner's code pages
    # sit over read_con at a few thousand atoms. Plain and gzip, one
    # thread and four.
    for atoms in (1, 10, 100, 1_000, 10_000):
        path = tmp_path / f"small-{atoms}.con"
        _write_coords(path, atoms, 1, bad_frame=None)
        small_gz = tmp_path / f"small-{atoms}.con.gz"
        small_gz.write_bytes(gzip.compress(path.read_bytes(), mtime=0))
        for count in (1, 4):
            _pair(
                path,
                count,
                1,
                atoms,
                kind="ok",
                margin_kb=0,
                expect_inplace=False,
            )
            _pair(
                small_gz,
                count,
                1,
                atoms,
                kind="ok",
                margin_kb=0,
                expect_inplace=False,
            )
    # One coordinate frame. Holding its text and a parsed frame, or a
    # separate id column, sits about 30 MB over read_con at 40_000 atoms
    # and about 45 MB at 99_999. Writing the ids and fixed flags into the
    # output stays at or under read_con. Repeated coordinate frames continue
    # from the first painted frame.
    for atoms in (40_000, 99_999):
        path = tmp_path / f"one-{atoms}.con"
        _write_coords(path, atoms, 1, bad_frame=None)
        for count in (1, 4):
            _pair(
                path,
                count,
                1,
                atoms,
                kind="ok",
                margin_kb=0,
                expect_inplace=False,
            )
    plain = tmp_path / "large.con"
    _write_coords(plain, 40_000, 50, bad_frame=None)
    size = plain.stat().st_size
    assert size >= 60_000_000
    gzip_path = tmp_path / "large.con.gz"
    gzip_path.write_bytes(gzip.compress(plain.read_bytes(), mtime=0))
    wide = tmp_path / "wide.con"
    _write_coords(wide, 1_000_000, 1, bad_frame=None)
    bad = tmp_path / "bad.con"
    _write_coords(bad, 40_000, 50, bad_frame=1)
    bad_gz = tmp_path / "bad.con.gz"
    bad_gz.write_bytes(gzip.compress(bad.read_bytes(), mtime=0))
    threads = (1, 2, 4, 8)
    for count in threads:
        _pair(
            plain,
            count,
            50,
            40_000,
            kind="ok",
            margin_kb=_PLAIN_MARGIN_KB,
            expect_inplace=False,
        )
        _pair(
            gzip_path,
            count,
            50,
            40_000,
            kind="ok",
            margin_kb=0,
            expect_inplace=False,
        )
        _pair(
            wide,
            count,
            1,
            1_000_000,
            kind="ok",
            margin_kb=0,
            expect_inplace=False,
        )
        _pair(bad, count, 50, 40_000, kind="err", margin_kb=0)
        _pair(bad_gz, count, 50, 40_000, kind="err", margin_kb=0)
    vel = tmp_path / "wide-vel.con"
    _write_velocities(vel, 1_000_000)
    vel_gz = tmp_path / "wide-vel.con.gz"
    vel_gz.write_bytes(gzip.compress(vel.read_bytes(), mtime=0))
    for count in (1, 4):
        _pair(vel, count, 1, 1_000_000, kind="vel", margin_kb=0)
        _pair(vel_gz, count, 1, 1_000_000, kind="vel", margin_kb=0)
    # 120_000 is above the plain in-place cutoff, so a hard blank that
    # misses the stock reader keeps the decoded text beside the slabs.
    blanks = {
        "nl": "",
        "ff": "\x0c",
        "sp": " ",
        "vt": "\x0b",
        "nbsp": "\u00a0",
        "nel": "\u0085",
    }
    blank_paths = []
    for name, opener in blanks.items():
        path = tmp_path / f"vel-blank-{name}.con"
        _write_velocities(path, 120_000, opener)
        blank_paths.append(path)
    for count in (1, 2, 8):
        for path in blank_paths:
            _pair(path, count, 1, 120_000, kind="vel", margin_kb=0)
    energy = tmp_path / "wide-energy.con"
    _write_declared_section(energy, 1_000_000, "energies")
    energy_gz = tmp_path / "wide-energy.con.gz"
    energy_gz.write_bytes(gzip.compress(energy.read_bytes(), mtime=0))
    forces = tmp_path / "wide-forces.con"
    _write_declared_section(forces, 1_000_000, "forces")
    bad_vel = tmp_path / "wide-vel-bad.con"
    _write_bad_velocity(bad_vel, 1_000_000)
    for count in (1, 4):
        _pair(energy, count, 1, 1_000_000, kind="energy", margin_kb=0)
        _pair(energy_gz, count, 1, 1_000_000, kind="energy", margin_kb=0)
        _pair(forces, count, 1, 1_000_000, kind="force", margin_kb=0)
        _pair(bad_vel, count, 1, 1_000_000, kind="err", margin_kb=0)
    # 120_000 atoms. Dropping the velocities plan, accepting only a soft
    # blank, or turning a declared-row parse error into NotStock keeps the
    # decoded text and lifts VmHWM above read_con.
    declared_vel = tmp_path / "decl-vel.con"
    _write_declared_section(declared_vel, 120_000, "velocities")
    for count in (1, 4):
        _pair(declared_vel, count, 1, 120_000, kind="vel", margin_kb=0)
    # A hard blank is not text. Narrowing that check to soft whitespace
    # accepts a newline and buffers VT, NBSP, and NEL for every declared
    # section. Energies, forces, and declared velocities share the check.
    for section, kind, stem in (
        ("energies", "energy", "energy"),
        ("forces", "force", "force"),
        ("velocities", "vel", "vel"),
    ):
        for name, opener in (("vt", "\x0b"), ("nel", "\u0085"), ("nbsp", "\u00a0")):
            path = tmp_path / f"decl-{stem}-{name}.con"
            _write_declared_section(path, 120_000, section, opener)
            for count in (1, 4):
                _pair(path, count, 1, 120_000, kind=kind, margin_kb=0)
    bad_energy = tmp_path / "decl-energy-bad.con"
    _write_declared_section(bad_energy, 120_000, "energies", bad_row=True)
    bad_force = tmp_path / "decl-force-bad.con"
    _write_declared_section(bad_force, 120_000, "forces", bad_row=True)
    for count in (1, 4):
        _pair(bad_energy, count, 1, 120_000, kind="err", margin_kb=0)
        _pair(bad_force, count, 1, 120_000, kind="err", margin_kb=0)
    # A trailing VT, NBSP, or NEL after a finished frame is whitespace to
    # read_con. Treating it as a hard tail keeps the decoded text.
    for name, tail in (("vt", "\x0b"), ("nbsp", "\u00a0"), ("nel", "\u0085")):
        path = tmp_path / f"trail-{name}.con"
        _write_velocities(path, 120_000)
        path.write_bytes(path.read_bytes() + tail.encode("utf-8") + b"\n")
        gzip_tail = tmp_path / f"trail-{name}.con.gz"
        gzip_tail.write_bytes(gzip.compress(path.read_bytes(), mtime=0))
        for count in (1, 4):
            _pair(path, count, 1, 120_000, kind="vel", margin_kb=0)
            _pair(gzip_tail, count, 1, 120_000, kind="vel", margin_kb=0)
    charges = tmp_path / "wide-charges.con"
    _write_declared_section(charges, 1_000_000, "charges")
    charges_gz = tmp_path / "wide-charges.con.gz"
    charges_gz.write_bytes(gzip.compress(charges.read_bytes(), mtime=0))
    spreads = tmp_path / "wide-spreads.con"
    _write_declared_section(spreads, 1_000_000, "spreads")
    spreads_gz = tmp_path / "wide-spreads.con.gz"
    spreads_gz.write_bytes(gzip.compress(spreads.read_bytes(), mtime=0))
    for count in (1, 4):
        _pair(charges, count, 1, 1_000_000, kind="charge", margin_kb=0)
        _pair(charges_gz, count, 1, 1_000_000, kind="charge", margin_kb=0)
        _pair(spreads, count, 1, 1_000_000, kind="spread", margin_kb=0)
        _pair(spreads_gz, count, 1, 1_000_000, kind="spread", margin_kb=0)
    # No sections list, then an Energies block. The label is not
    # velocities, so the block is the start of frame 1. Reading the energy
    # rows keeps the file beside the parse. The error is the label line.
    undeclared = tmp_path / "undeclared-energy.con"
    _write_undeclared_energies(undeclared, 1_000_000)
    undeclared_gz = tmp_path / "undeclared-energy.con.gz"
    undeclared_gz.write_bytes(gzip.compress(undeclared.read_bytes(), mtime=0))
    for count in (1, 4):
        for path in (undeclared, undeclared_gz):
            _pair(
                path,
                count,
                1,
                1_000_000,
                kind="err",
                margin_kb=0,
                expect_line=1_000_014,
                expect_frame=1,
            )
