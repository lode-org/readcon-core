"""Column slabs match a full-frame read."""

from pathlib import Path

import numpy as np
import pytest

ROOT = Path(__file__).resolve().parents[2]
CORPUS = ROOT / "resources" / "test"
VALID = ROOT / "resources" / "conformance" / "valid"


def _compare(path: Path, threads: int) -> None:
    import readcon

    frames = readcon.read_con(str(path), n_threads=1)
    full = frames.columns()
    got = readcon.read_column_slabs(str(path), n_threads=threads)
    assert got["n_frames"] == len(frames)
    assert np.array_equal(np.asarray(got["positions"]), np.asarray(full["positions"]))
    assert np.array_equal(np.asarray(got["masses"]), np.asarray(full["masses"]))
    assert np.array_equal(np.asarray(got["fixed"]), np.asarray(full["fixed"]))
    assert np.array_equal(np.asarray(got["cell"]), np.asarray(full["cell"]))
    assert np.array_equal(np.asarray(got["atom_ids"]), np.asarray(full["atom_ids"]))
    assert np.array_equal(
        np.asarray(got["atomic_numbers"]), np.asarray(full["atomic_numbers"])
    )
    assert isinstance(got["symbols"], list)
    assert got["symbols"] and isinstance(got["symbols"][0], list)
    for key in ("velocities", "forces"):
        if full[key] is None:
            assert got[key] is None
        else:
            assert np.array_equal(np.asarray(got[key]), np.asarray(full[key]))
    for index, frame in enumerate(frames):
        assert np.array_equal(
            np.asarray(got["positions"][index]), np.asarray(frame.xyz)
        )
        assert [atom.symbol for atom in frame.atoms] == list(got["symbols"][index])
        if frame.vel is not None:
            assert np.array_equal(
                np.asarray(got["velocities"][index]), np.asarray(frame.vel)
            )


def test_column_slabs_match_full_frames() -> None:
    names = [
        "tiny_cuh2.con",
        "tiny_multi_cuh2.con",
        "tiny_cuh2.convel",
        "tiny_multi_cuh2.convel",
        "tiny_cuh2_forces.con",
    ]
    for name in names:
        for threads in (1, 4):
            _compare(CORPUS / name, threads)


def test_present_sections_match_the_frame(tmp_path: Path) -> None:
    import readcon

    names = [
        "tiny_cuh2_charges_spins_magmoms.con",
        "tiny_cuh2_displacements.con",
        "tiny_cuh2_spreads.con",
    ]
    for name in names:
        path = CORPUS / name
        frames = readcon.read_con(str(path))
        got = readcon.read_column_slabs(str(path))
        for index, frame in enumerate(frames):
            atoms = list(frame.atoms)
            if frame.disp is not None:
                assert np.array_equal(
                    np.asarray(got["displacements"][index]), np.asarray(frame.disp)
                )
            if frame.spread is not None:
                assert np.array_equal(
                    np.asarray(got["spreads"][index]), np.asarray(frame.spread)
                )
            charges = [atom.charge for atom in atoms]
            if any(value is not None for value in charges):
                assert np.allclose(
                    np.asarray(got["charges"][index], dtype=float),
                    np.asarray(charges, dtype=float),
                )
            spins = [atom.spin for atom in atoms]
            if any(value is not None for value in spins):
                assert np.allclose(
                    np.asarray(got["spins"][index], dtype=float),
                    np.asarray(spins, dtype=float),
                )
            mag = [(atom.mx, atom.my, atom.mz) for atom in atoms]
            if any(item[0] is not None for item in mag):
                assert np.allclose(
                    np.asarray(got["magmoms"][index], dtype=float),
                    np.asarray(mag, dtype=float),
                )
    energy = (
        "seed\n"
        '{"con_spec_version":2,"sections":["energies"]}\n'
        "1.0 1.0 1.0\n"
        "90 90 90\n"
        "0 0\n"
        "0 0 0\n"
        "1\n"
        "1\n"
        "1.0\n"
        "H\n"
        "Coordinates of Component 1\n"
        "0.1 -0.2 0.3 0 0\n"
        "\n"
        "H\n"
        "Energies of Component 1\n"
        "0.25 0 0\n"
    )
    path = tmp_path / "energy.con"
    path.write_text(energy, encoding="utf-8")
    frames = readcon.read_con(str(path))
    got = readcon.read_column_slabs(str(path))
    assert frames[0].atoms[0].energy == pytest.approx(float(got["energies"][0, 0]))


def test_float32_masses_match_the_stored_value(tmp_path: Path) -> None:
    import readcon

    text = (
        "seed\n"
        '{"con_spec_version":3,"units":{"length":"angstrom","energy":"eV"},'
        '"storage_dtypes":{"masses":"float32"}}\n'
        "1.0 1.0 1.0\n"
        "90 90 90\n"
        "0 0\n"
        "0 0 0\n"
        "1\n"
        "1\n"
        "0.1\n"
        "H\n"
        "Coordinates of Component 1\n"
        "0.0 0.0 0.0 0 0\n"
    )
    path = tmp_path / "mass.con"
    path.write_text(text, encoding="utf-8")
    got = readcon.read_column_slabs(str(path))
    columns = readcon.read_con(str(path)).columns()
    assert got["masses"][0, 0] == columns["masses"][0, 0]
    assert got["masses"][0, 0] == 0.1


def test_zero_atom_slabs_match_columns() -> None:
    import readcon

    for name in ("zero_atom.con", "zero_atom_eof.con"):
        path = VALID / name
        frames = readcon.read_con(str(path), n_threads=1)
        full = frames.columns()
        assert len(frames) == 1
        assert np.asarray(frames[0].xyz).shape == (0, 3)
        for threads in (1, 4):
            got = readcon.read_column_slabs(str(path), n_threads=threads)
            assert got["n_frames"] == 1
            assert got["n_atoms"] == 0
            assert got["positions"].shape == (1, 0, 3)
            assert got["positions"].dtype == np.float64
            assert got["positions"].flags.c_contiguous
            assert got["masses"].shape == (1, 0)
            assert got["masses"].dtype == np.float64
            assert got["fixed"].shape == (1, 0, 3)
            assert got["fixed"].dtype == np.float64
            assert got["atom_ids"].shape == (1, 0)
            assert got["atom_ids"].dtype == np.uint64
            assert got["atomic_numbers"].shape == (1, 0)
            assert got["atomic_numbers"].dtype == np.uint64
            assert got["cell"].shape == (1, 6)
            assert got["cell"].dtype == np.float64
            assert got["symbols"] == [[]]
            assert got["velocities"] is None
            assert got["forces"] is None
            for key in (
                "positions",
                "masses",
                "fixed",
                "cell",
                "atom_ids",
                "atomic_numbers",
            ):
                assert np.array_equal(np.asarray(got[key]), np.asarray(full[key]))
            assert np.array_equal(
                np.asarray(got["positions"][0]), np.asarray(frames[0].xyz)
            )


def test_repeated_zero_atom_frames_stay_empty(tmp_path: Path) -> None:
    import readcon

    one = (VALID / "zero_atom.con").read_text(encoding="utf-8")
    lines = one.splitlines(keepends=True)
    other = lines.copy()
    other[2] = "12.500000 8.000000 9.000000\n"
    other[3] = "90.000000 80.000000 70.000000\n"
    path = tmp_path / "twice.con"
    path.write_text(one + "".join(other), encoding="utf-8")
    frames = readcon.read_con(str(path))
    full = frames.columns()
    n = len(frames)
    assert n == 2
    for threads in (1, 4):
        got = readcon.read_column_slabs(str(path), n_threads=threads)
        assert got["n_frames"] == n
        assert got["n_atoms"] == 0
        assert got["positions"].shape == (n, 0, 3)
        assert got["cell"].shape == (n, 6)
        assert got["symbols"] == [[], []]
        assert np.array_equal(
            np.asarray(got["positions"]), np.asarray(full["positions"])
        )
        assert np.array_equal(np.asarray(got["cell"]), np.asarray(full["cell"]))
        assert np.array_equal(np.asarray(got["masses"]), np.asarray(full["masses"]))
    frames = readcon.read_con(str(path))
    got = readcon.read_column_slabs(str(path))
    for index, frame in enumerate(frames):
        expect = np.asarray([*frame.cell, *frame.angles], dtype=np.float64)
        assert np.array_equal(np.asarray(got["cell"][index]), expect)
        assert np.asarray(got["positions"][index]).shape == (0, 3)
    assert not np.array_equal(np.asarray(got["cell"][0]), np.asarray(got["cell"][1]))


def _assert_omitted_threads_are_one(path: Path) -> None:
    import readcon

    readcon.read_column_slabs(str(path))
    assert readcon.column_slab_threads() == 1


def _assert_no_frames(path: Path, threads: int) -> None:
    import readcon

    frames = readcon.read_con(str(path), n_threads=threads)
    assert len(frames) == 0
    full = frames.columns()
    got = readcon.read_column_slabs(str(path), n_threads=threads)
    assert got["n_frames"] == 0
    assert got["n_atoms"] == 0
    positions = np.asarray(got["positions"])
    assert positions.shape == (0, 0, 3)
    assert positions.dtype == np.float64
    assert positions.flags["C_CONTIGUOUS"]
    masses = np.asarray(got["masses"])
    assert masses.shape == (0, 0)
    assert masses.dtype == np.float64
    assert np.asarray(got["fixed"]).shape == (0, 0, 3)
    assert np.asarray(got["fixed"]).dtype == np.float64
    cell = np.asarray(got["cell"])
    assert cell.shape == (0, 6)
    assert cell.dtype == np.float64
    assert np.asarray(got["atom_ids"]).shape == (0, 0)
    assert np.asarray(got["atom_ids"]).dtype == np.uint64
    assert np.asarray(got["atomic_numbers"]).shape == (0, 0)
    assert np.asarray(got["atomic_numbers"]).dtype == np.uint64
    assert got["symbols"] == []
    for key in (
        "velocities",
        "forces",
        "energies",
        "charges",
        "spins",
        "magmoms",
        "displacements",
        "spreads",
    ):
        assert got[key] is None
    for key in ("positions", "masses", "fixed", "cell", "atom_ids", "atomic_numbers"):
        assert np.array_equal(np.asarray(got[key]), np.asarray(full[key]))


def _ragged_frame(n_atoms: int) -> str:
    rows = "\n".join(f"0.1 -0.2 0.3 0 {atom}" for atom in range(n_atoms))
    return (
        "seed\n"
        '{"con_spec_version":2}\n'
        "1.0 1.0 1.0\n"
        "90 90 90\n"
        "0 0\n"
        "0 0 0\n"
        "1\n"
        f"{n_atoms}\n"
        "1.0\n"
        "H\n"
        "Coordinates of Component 1\n"
        f"{rows}\n"
    )


def _assert_ragged_counts(path: Path, counts: list[int]) -> None:
    import readcon

    name = str(path)
    fresh = readcon.read_con(name)
    with pytest.raises(ValueError) as columns:
        fresh.columns()
    message = str(columns.value)
    assert message == "columns() needs the same atom count in every frame"
    assert "column fill failed" not in message
    for threads in (1, 2, 4):
        frames = readcon.read_con(name, n_threads=threads)
        assert [len(frame.atoms) for frame in frames] == counts
        with pytest.raises(ValueError) as slabs:
            readcon.read_column_slabs(name, n_threads=threads)
        assert type(slabs.value) is type(columns.value)
        assert str(slabs.value) == message


def test_zero_atom_then_frame_is_not_an_empty_file(tmp_path: Path) -> None:
    import readcon

    path = VALID / "zero_atom_then_frame.con"
    name = str(path)
    frames = readcon.read_con(name)
    with pytest.raises(ValueError) as columns:
        frames.columns()
    message = str(columns.value)
    assert message == "columns() needs the same atom count in every frame"
    for threads in (1, 2, 4):
        frames = readcon.read_con(name, n_threads=threads)
        assert [len(frame.atoms) for frame in frames] == [0, 1]
        with pytest.raises(ValueError) as slabs:
            readcon.read_column_slabs(name, n_threads=threads)
        assert type(slabs.value) is type(columns.value)
        assert str(slabs.value) == message
        assert "no frames" not in message
        assert "column fill failed" not in str(slabs.value)
    for counts in ([2, 1], [1, 2], [1, 3], [3, 3, 2], [1, 1, 2]):
        raw = "".join(_ragged_frame(count) for count in counts)
        shaped = tmp_path / (
            "ragged-" + "-".join(str(count) for count in counts) + ".con"
        )
        shaped.write_text(raw, encoding="ascii")
        _assert_ragged_counts(shaped, counts)


def test_empty_inputs_match_read_con(tmp_path: Path) -> None:
    import gzip

    two = (CORPUS / "tiny_multi_cuh2.con").read_bytes()
    cases = {
        "empty": b"",
        "whitespace-spaces": b"   \n\n\t",
        "whitespace-form-feed": b"\x0c",
        "whitespace-form-feed-line": b"\x0c\n",
        "whitespace-vt": b"\x0b",
        "whitespace-nbsp": "\u00a0".encode(),
        "whitespace-nel": "\u0085".encode(),
        "newlines": b"\n\n\n",
        "trunc-two-0": two[:0],
        "trunc-wide-abs-0": b"",
        "gzip-empty-file": b"",
    }
    for name, payload in cases.items():
        suffix = ".gz" if name.startswith("gzip-") else ".con"
        path = tmp_path / f"{name}{suffix}"
        path.write_bytes(payload)
        for threads in (1, 2, 4):
            _assert_no_frames(path, threads)
    gzip_path = tmp_path / "gzip-empty-payload.gz"
    gzip_path.write_bytes(gzip.compress(b""))
    for threads in (1, 2, 4):
        _assert_no_frames(gzip_path, threads)
    _assert_stock_scanner_matches_read_con(tmp_path)
    _assert_omitted_threads_are_one(tmp_path / "empty.con")


def _stock_body(n_atoms: int, rows: int) -> bytes:
    """One Cu frame. `rows` coordinate lines, which may be less than `n_atoms`."""
    return _stock_header("1", str(n_atoms), "63.546", rows)


def _stock_header(types: str, counts: str, mass: str, rows: int) -> bytes:
    lines = [
        "seed",
        '{"con_spec_version":2}',
        "1.0 1.0 1.0",
        "90 90 90",
        "0 0",
        "0 0 0",
        types,
        counts,
        mass,
        "Cu",
        "Coordinates of Component 1",
    ]
    for atom in range(rows):
        lines.append(f"0.1 -0.2 0.3 0 {atom}")
    return ("\n".join(lines) + "\n").encode()


def _zstd_bytes(raw: bytes) -> bytes:
    import subprocess

    proc = subprocess.run(
        ["zstd", "-c", "-q"],
        input=raw,
        capture_output=True,
        check=True,
    )
    return proc.stdout


def _assert_reader_pair(path: Path, threads: int) -> None:
    """`read_column_slabs` raises the same error `read_con` raises."""
    import readcon

    name = str(path)
    try:
        readcon.read_con(name, n_threads=1)
    except readcon.ConError as reader:
        with pytest.raises(type(reader)) as slabs:
            readcon.read_column_slabs(name, n_threads=threads)
        assert type(slabs.value) is type(reader)
        assert str(slabs.value) == str(reader)
        assert slabs.value.line == reader.line
        assert slabs.value.frame_index == reader.frame_index
        return
    raise AssertionError(f"read_con accepted {path.name}")


def _assert_stock_scanner_matches_read_con(tmp_path: Path) -> None:
    """Soft lines, huge counts, and short rows match `read_con`.

    A line of only space, tab, CR, or form feed is not skipped. A header
    count that does not fit the file is `IncompleteFrame` and does not
    reserve that count. An empty coordinate line is `InvalidVectorLength`.
    """
    import gzip

    import readcon

    frame = _stock_body(1, 1)
    wide = _stock_body(100_000, 100_000)
    cases = {
        "gz-lead-ff.con.gz": gzip.compress(b"\x0c\n" + frame, mtime=0),
        "gz-lead-nl.con.gz": gzip.compress(b"\n" + frame, mtime=0),
        "gz-mid-ff.con.gz": gzip.compress(frame + b"\x0c\n" + frame, mtime=0),
        "lead-ff.con.zst": _zstd_bytes(b"\x0c\n" + frame),
        "wide-lead-ff.con": b"\x0c\n" + wide,
        "empty-coord.con": _stock_body(1, 0) + b"\n",
        "missing-last-row.con": _stock_body(2, 1),
        "huge-2e63.con": _stock_header("1", "9223372036854775808", "63.546", 0),
        "huge-u64.con": _stock_header("1", "18446744073709551615", "63.546", 0),
        "huge-two-halves.con": _stock_header(
            "2",
            "4611686018427387904 4611686018427387904",
            "1.0 1.0",
            0,
        ),
    }
    assert b"9223372036854775808" in cases["huge-2e63.con"]
    assert b"18446744073709551615" in cases["huge-u64.con"]
    cases["gz-huge.con.gz"] = gzip.compress(cases["huge-2e63.con"], mtime=0)
    for name, payload in cases.items():
        path = tmp_path / name
        path.write_bytes(payload)
        for threads in (1, 4):
            _assert_reader_pair(path, threads)
    # Trailing form feed stays one frame. A form feed glued to the comment
    # is that comment.
    tail = tmp_path / "trail-ff.con.gz"
    tail.write_bytes(gzip.compress(frame + b"\x0c\n", mtime=0))
    glued = tmp_path / "lead-ff-raw.con"
    glued.write_bytes(b"\x0c" + frame)
    for path in (tail, glued):
        for threads in (1, 4):
            got = readcon.read_column_slabs(str(path), n_threads=threads)
            frames = readcon.read_con(str(path), n_threads=1)
            assert got["n_frames"] == len(frames) == 1
    # 200_000_000 atoms in a short file must not reserve ~1.6 GB.
    huge = tmp_path / "huge-200m.con"
    huge.write_bytes(
        _stock_body(1, 0).replace(b"\n1\n63.546\n", b"\n200000000\n63.546\n", 1)
    )
    before = _vm_peak()
    _assert_reader_pair(huge, 1)
    after = _vm_peak()
    assert after - before < 100_000, (before, after)
    # The plain file above has a known length, so it never takes the
    # unknown-length reserve. Gzip and zstd do. Each thread is its own
    # process: VmPeak only rises, and a later call would hide a reserve.
    for suffix, payload in (
        ("gz", gzip.compress(huge.read_bytes(), mtime=0)),
        ("zst", _zstd_level1(huge.read_bytes())),
    ):
        path = tmp_path / f"huge-200m.con.{suffix}"
        path.write_bytes(payload)
        _assert_compressed_huge_header(path)
    _assert_stock_row_errors(tmp_path)
    _assert_section_error_parity(tmp_path)


def _zstd_level1(raw: bytes) -> bytes:
    """Deterministic zstd. The shared helper stays at the CLI default."""
    import subprocess

    proc = subprocess.run(
        ["zstd", "-c", "-q", "-1", "--single-thread"],
        input=raw,
        capture_output=True,
        check=True,
    )
    return proc.stdout


def _assert_compressed_huge_header(path: Path) -> None:
    """A 200M-atom header reserves nothing and matches `read_con`."""
    import subprocess
    import sys

    script = """
import sys
import readcon

path, threads = sys.argv[1], int(sys.argv[2])

def peak():
    with open("/proc/self/status", encoding="ascii") as handle:
        for line in handle:
            if line.startswith("VmPeak:"):
                return int(line.split()[1])
    raise SystemExit("VmPeak missing")

def load(read):
    try:
        read()
    except readcon.IncompleteFrame as err:
        return err
    raise SystemExit("header was accepted")

before = peak()
reader = load(lambda: readcon.read_con(path, n_threads=1))
slabs = load(lambda: readcon.read_column_slabs(path, n_threads=threads))
if type(slabs) is not type(reader) or str(slabs) != str(reader):
    raise SystemExit("error text differs")
if slabs.line != reader.line or slabs.frame_index != reader.frame_index:
    raise SystemExit("line or frame differs")
after = peak()
if after - before >= 100_000:
    raise SystemExit(f"VmPeak {before} -> {after}")
"""
    for threads in (1, 4):
        proc = subprocess.run(
            [sys.executable, "-c", script, str(path), str(threads)],
            check=False,
            capture_output=True,
            text=True,
        )
        assert proc.returncode == 0, (path.name, threads, proc.stdout, proc.stderr)


def _assert_stock_row_errors(tmp_path: Path) -> None:
    """A bad stock row keeps `read_con`'s class, message, and line."""
    import readcon

    rows = (
        (
            "bad-float.con",
            "bad -0.2 0.3 0 0",
            readcon.InvalidNumberFormat,
            "invalid number format: invalid float: bad",
            12,
        ),
        (
            "bad-flag.con",
            "0.1 -0.2 0.3 99 0",
            readcon.InvalidFixedFlag,
            'invalid fixed flag: column 4 flag "99" is not a legal integer for spec 2',
            12,
        ),
        (
            "short-row.con",
            "0.1",
            readcon.InvalidVectorLength,
            "expected 5 values on line, found 1",
            12,
        ),
        (
            "inf-row.con",
            "inf -0.2 0.3 0 0",
            readcon.NonFiniteValue,
            "non-finite value: inf",
            12,
        ),
    )
    for name, row, cls, message, line in rows:
        path = tmp_path / name
        path.write_bytes(_stock_body(1, 0) + (row + "\n").encode())
        _assert_coord_error(path, cls, message, line)
    wrapped = tmp_path / "wrap-count.con"
    wrapped.write_text(
        "seed\n"
        '{"con_spec_version":2}\n'
        "1.0 1.0 1.0\n"
        "90 90 90\n"
        "0 0\n"
        "0 0 0\n"
        "2\n"
        "18446744073709551615 5\n"
        "1.0 1.0\n"
        "Cu\n"
        "Coordinates of Component 1\n"
        "0.1 -0.2 0.3 0 0\n"
        "0.1 -0.2 0.3 0 1\n"
        "0.1 -0.2 0.3 0 2\n"
        "0.1 -0.2 0.3 0 3\n"
        "0.1 -0.2 0.3 0 4\n"
        "He\n",
        encoding="ascii",
    )
    _assert_coord_error(
        wrapped,
        readcon.InvalidNumberFormat,
        "invalid number format: invalid float: He",
        17,
    )


def _section_file(
    section: str | None,
    n_atoms: int,
    tail: list[str],
    *,
    final_newline: bool = True,
) -> bytes:
    """Coordinates plus the start of one section. `section` None is legacy velocities."""
    meta = (
        '{"con_spec_version":2}'
        if section is None
        else f'{{"con_spec_version":2,"sections":["{section}"]}}'
    )
    lines = [
        "seed",
        meta,
        "1.0 1.0 1.0",
        "90 90 90",
        "0 0",
        "0 0 0",
        "1",
        str(n_atoms),
        "63.546",
        "Cu",
        "Coordinates of Component 1",
    ]
    lines.extend(f"0.1 -0.2 0.3 0 {atom}" for atom in range(n_atoms))
    lines.append("")
    lines.extend(tail)
    text = "\n".join(lines)
    if final_newline:
        text += "\n"
    return text.encode()


def _assert_error_parity(path: Path, cls: type, message: str, frame: int) -> None:
    """Slabs match `read_con` at threads 1, 2, 4, and 8."""
    import readcon

    name = str(path)
    for threads in (1, 2, 4, 8):
        with pytest.raises(cls) as reader:
            readcon.read_con(name, n_threads=threads)
        assert str(reader.value) == message
        assert reader.value.frame_index == frame
        with pytest.raises(cls) as slabs:
            readcon.read_column_slabs(name, n_threads=threads)
        assert type(slabs.value) is type(reader.value)
        assert str(slabs.value) == message
        assert slabs.value.line == reader.value.line
        assert slabs.value.frame_index == frame


def _assert_section_error_parity(tmp_path: Path) -> None:
    """Empty vector rows and a section that ends at EOF match `read_con`."""
    import gzip

    import readcon

    empty = "expected 5 values on line, found 0"
    cases = {
        "force-empty.con": (
            _section_file("forces", 1, ["Cu", "Forces of Component 1", ""]),
            readcon.InvalidVectorLength,
            empty,
        ),
        "vel-empty.con": (
            _section_file(None, 1, ["Cu", "Velocities of Component 1", ""]),
            readcon.IncompleteFrame,
            "file ended unexpectedly while reading atom data",
        ),
        "declared-vel-empty.con": (
            _section_file("velocities", 1, ["Cu", "Velocities of Component 1", ""]),
            readcon.InvalidVectorLength,
            empty,
        ),
        "trunc-energy-after-symbol.con": (
            _section_file("energies", 1, ["Cu"]),
            readcon.IncompleteSection,
            "file ended unexpectedly while reading energies section",
        ),
        "trunc-energy-after-label.con": (
            _section_file("energies", 1, ["Cu", "Energies of Component 1"]),
            readcon.IncompleteSection,
            "file ended unexpectedly while reading energies section",
        ),
        "trunc-energy-label-nonewline.con": (
            _section_file(
                "energies",
                1,
                ["Cu", "Energies of Component 1"],
                final_newline=False,
            ),
            readcon.IncompleteSection,
            "file ended unexpectedly while reading energies section",
        ),
        "trunc-energy-mid-rows.con": (
            _section_file(
                "energies",
                2,
                ["Cu", "Energies of Component 1", "0.010000 0 0"],
            ),
            readcon.IncompleteSection,
            "file ended unexpectedly while reading energies section",
        ),
        "trunc-forces-label.con": (
            _section_file("forces", 1, ["Cu", "Forces of Component 1"]),
            readcon.IncompleteSection,
            "file ended unexpectedly while reading forces section",
        ),
        "trunc-forces-mid.con": (
            _section_file(
                "forces",
                2,
                ["Cu", "Forces of Component 1", "0.010000 0.020000 0.030000 0 0"],
            ),
            readcon.IncompleteSection,
            "file ended unexpectedly while reading forces section",
        ),
        "trunc-declared-vel-label.con": (
            _section_file("velocities", 1, ["Cu", "Velocities of Component 1"]),
            readcon.IncompleteSection,
            "file ended unexpectedly while reading velocities section",
        ),
    }
    for name, (payload, cls, message) in cases.items():
        path = tmp_path / name
        path.write_bytes(payload)
        frame = int(cls is readcon.IncompleteFrame)
        _assert_error_parity(path, cls, message, frame)
        gzip_path = tmp_path / f"{name}.gz"
        gzip_path.write_bytes(gzip.compress(payload, mtime=0))
        _assert_error_parity(gzip_path, cls, message, frame)


def _complete_section(section: str | None) -> list[str]:
    if section == "forces":
        return ["Cu", "Forces of Component 1", "0.010000 0.020000 0.030000 0 0"]
    if section == "energies":
        return ["Cu", "Energies of Component 1", "0.010000 0 0"]
    return ["Cu", "Velocities of Component 1", "0.010000 0.020000 0.030000 0 0"]


def _framed_section(
    section: str | None,
    tail: list[str],
    frame: int,
    *,
    final_newline: bool = True,
) -> bytes:
    """Frame 0 is the bad section. Frame 1 puts a finished frame in front of it."""
    bad = _section_file(section, 1, tail, final_newline=final_newline)
    if frame == 0:
        return bad
    return _section_file(section, 1, _complete_section(section)) + bad


# Empty force row, empty velocity row, and a declared section that ends on
# its label. Each one is built at frame 0 and frame 1. The old reader
# reported IncompleteSection for the empty row and the previous line for
# the short section. An undeclared block with an empty row is not a velocity
# block, so its blank line opens the next frame and the error is there.
_SECTION_ERROR_CASES = (
    (
        "forces",
        ["Cu", "Forces of Component 1", ""],
        "InvalidVectorLength",
        "expected 5 values on line, found 0",
    ),
    (
        None,
        ["Cu", "Velocities of Component 1", ""],
        "IncompleteFrame",
        "file ended unexpectedly while reading atom data",
    ),
    (
        "energies",
        ["Cu", "Energies of Component 1"],
        "IncompleteSection",
        "file ended unexpectedly while reading energies section",
    ),
)


@pytest.mark.parametrize("frame", [0, 1])
@pytest.mark.parametrize(
    ("section", "tail", "exc_name", "message"),
    _SECTION_ERROR_CASES,
)
def test_section_errors_match_read_con(
    tmp_path: Path,
    section: str | None,
    tail: list[str],
    exc_name: str,
    message: str,
    frame: int,
) -> None:
    """Empty vector rows and a short declared section match `read_con`."""
    import gzip

    import readcon

    cls = getattr(readcon, exc_name)
    label = section or "legacy-vel"
    payload = _framed_section(section, tail, frame)
    frame += section is None
    path = tmp_path / f"{label}-f{frame}.con"
    path.write_bytes(payload)
    _assert_error_parity(path, cls, message, frame)
    gzip_path = tmp_path / f"{label}-f{frame}.con.gz"
    gzip_path.write_bytes(gzip.compress(payload, mtime=0))
    _assert_error_parity(gzip_path, cls, message, frame)


def _rows(n_atoms: int, row: str) -> list[str]:
    return [f"{row} 0 {atom}" for atom in range(n_atoms)]


def test_legacy_velocities_longer_than_the_read_window(tmp_path: Path) -> None:
    """A velocity block cut by the read window is still that frame's block."""
    import readcon

    path = tmp_path / "window.con"
    for n_atoms in (60, 140, 200, 260, 400, 900):
        frame = [
            "title",
            '{"con_spec_version":2,"energy":1.5}',
            "10.0 10.0 10.0",
            "90.0 90.0 90.0",
            "",
            "",
            "1",
            str(n_atoms),
            "63.546",
            "Cu",
            "Coordinates of Component 1",
            *_rows(n_atoms, "0.100000 0.200000 0.300000"),
            "",
            "Cu",
            "Velocities of Component 1",
            *_rows(n_atoms, "0.010000 0.020000 0.030000"),
        ]
        path.write_text("\n".join(frame * 3) + "\n")
        expected = np.stack([frame.vel for frame in readcon.read_con(str(path))])
        for threads in (1, 2, 4):
            slabs = readcon.read_column_slabs(str(path), n_threads=threads)
            np.testing.assert_array_equal(slabs["velocities"], expected)


@pytest.mark.parametrize(
    ("find", "replace"),
    [
        (b"seed", b"\xef\xbb\xbfseed"),
        (b"\nCu\nEnergies", b"\n\xff\nEnergies"),
        (b"0.010000 0 0", b"0.010000 0 0\x0c"),
        (b"0.010000 0 0", b"\x0c"),
        (b"0.010000 0 0\n", b"0.010000 0 0 7\r"),
        (b"\nCu\nEnergies of Component 1\n0.010000 0 0\n", b"\n"),
    ],
    ids=["bom", "utf8-symbol", "ff-id", "ff-row", "cr-at-eof", "blank-at-eof"],
)
def test_bad_bytes_match_read_con(tmp_path: Path, find: bytes, replace: bytes) -> None:
    """A byte the frame reader rejects is the same error here."""
    import readcon

    payload = _section_file("energies", 1, _complete_section("energies"))
    assert payload.count(find) == 1
    path = tmp_path / "bad.con"
    path.write_bytes(payload.replace(find, replace))
    with pytest.raises(readcon.ConError) as reader:
        readcon.read_con(str(path), n_threads=1)
    for threads in (1, 2, 4):
        with pytest.raises(type(reader.value)) as slabs:
            readcon.read_column_slabs(str(path), n_threads=threads)
        assert str(slabs.value) == str(reader.value)
        assert slabs.value.line == reader.value.line
        assert slabs.value.frame_index == reader.value.frame_index


def _assert_coord_error(path: Path, cls: type, message: str, line: int) -> None:
    import readcon

    name = str(path)
    with pytest.raises(cls) as reader:
        readcon.read_con(name, n_threads=1)
    assert str(reader.value) == message
    assert reader.value.line == line
    assert reader.value.frame_index == 0
    for threads in (1, 2, 4):
        with pytest.raises(cls) as slabs:
            readcon.read_column_slabs(name, n_threads=threads)
        assert type(slabs.value) is type(reader.value)
        assert str(slabs.value) == message
        assert slabs.value.line == line
        assert slabs.value.frame_index == 0


def _vm_peak() -> int:
    with open("/proc/self/status", encoding="ascii") as handle:
        for line in handle:
            if line.startswith("VmPeak:"):
                return int(line.split()[1])
    raise AssertionError("VmPeak missing")


def _assert_same_reader_error(
    path: Path,
    exc_type: type,
    message: str,
    line: int,
    frame: int,
) -> None:
    import readcon

    name = str(path)
    with pytest.raises(exc_type) as reader:
        readcon.read_con(name)
    assert str(reader.value) == message
    assert reader.value.line == line
    assert reader.value.frame_index == frame
    for threads in (1, 4):
        with pytest.raises(exc_type) as slabs:
            readcon.read_column_slabs(name, n_threads=threads)
        assert type(slabs.value) is type(reader.value)
        assert str(slabs.value) == message
        assert slabs.value.line == line
        assert slabs.value.frame_index == frame


def test_missing_column_slab_path_is_oserror(tmp_path: Path) -> None:
    import readcon

    path = tmp_path / "missing" / "no-such.con"
    with pytest.raises(OSError) as reader:
        readcon.read_con(str(path))
    assert not isinstance(reader.value, readcon.ConError)
    assert str(reader.value) == "No such file or directory (os error 2)"
    for threads in (1, 4):
        with pytest.raises(OSError) as slabs:
            readcon.read_column_slabs(str(path), n_threads=threads)
        assert type(slabs.value) is type(reader.value)
        assert str(slabs.value) == str(reader.value)
        assert not isinstance(slabs.value, readcon.ConError)


def test_vertical_tab_tail_keeps_incomplete_header(tmp_path: Path) -> None:
    import readcon

    frame = (
        "seed\n"
        '{"con_spec_version":2}\n'
        "1.0 1.0 1.0\n"
        "90 90 90\n"
        "0 0\n"
        "0 0 0\n"
        "1\n"
        "1\n"
        "1.0\n"
        "H\n"
        "Coordinates of Component 1\n"
        "0.1 -0.2 0.3 0 0\n"
    ).encode("ascii")
    assert len(frame) == 113
    raw = frame + b"\n\x0b"
    assert len(raw) == 115
    assert raw.endswith(b"\x0a\x0b")
    path = tmp_path / "tail.con"
    path.write_bytes(raw)
    _assert_same_reader_error(
        path,
        readcon.IncompleteHeader,
        "file ended unexpectedly while parsing frame header",
        15,
        1,
    )


def _zero_atom_tail(line_8: bytes, line_9: bytes) -> bytes:
    raw = (VALID / "zero_atom.con").read_bytes()
    suffix = b"\n0\n\n\n"
    assert raw.endswith(suffix)
    return raw[: -len(suffix)] + b"\n0\n" + line_8 + b"\n" + line_9 + b"\n"


def test_zero_atom_tail_keeps_invalid_count(tmp_path: Path) -> None:
    import readcon

    message = "invalid count: a zero-atom frame requires whitespace-only lines 8 and 9"
    cases = (
        (b"TOKEN", b"", 8),
        (b"", b"TOKEN", 9),
    )
    for line_8, line_9, line in cases:
        path = tmp_path / f"zero-{line}.con"
        path.write_bytes(_zero_atom_tail(line_8, line_9))
        _assert_same_reader_error(path, readcon.InvalidCount, message, line, 0)


def _persistent_frame(atom_id: int) -> str:
    return (
        "seed\n"
        '{"con_spec_version":4,"units":{"length":"angstrom","energy":"eV"},'
        '"sections":[],"ids_persistent":true}\n'
        "1.0 1.0 1.0\n"
        "90 90 90\n"
        "0 0\n"
        "0 0 0\n"
        "1\n"
        "1\n"
        "1.0\n"
        "H\n"
        "Coordinates of Component 1\n"
        f"0.0 0.0 0.0 0 {atom_id}\n"
    )


def test_persistent_id_mismatch_keeps_validation_error(tmp_path: Path) -> None:
    import readcon

    path = tmp_path / "persist.con"
    path.write_text(_persistent_frame(1) + _persistent_frame(2), encoding="utf-8")
    _assert_same_reader_error(
        path,
        readcon.ValidationError,
        "CON validation failed: ids_persistent requires the same ids in every frame",
        24,
        1,
    )


def test_non_utf8_column_slab_keeps_validation_error(tmp_path: Path) -> None:
    import readcon

    path = tmp_path / "bad.con"
    path.write_bytes(b"\xff" * (64 * 1024))
    _assert_same_reader_error(
        path,
        readcon.ValidationError,
        "CON validation failed: invalid UTF-8",
        1,
        0,
    )


def test_repeated_frames_match_full_frames(tmp_path: Path) -> None:
    text = (CORPUS / "tiny_cuh2.con").read_text(encoding="utf-8")
    path = tmp_path / "four.con"
    path.write_text(text * 4, encoding="utf-8")
    _compare(path, 1)
    _compare(path, 4)


def test_large_repeated_frames_match_read_con(tmp_path: Path) -> None:
    """A multi-frame file above the one-pass limit keeps every frame."""
    header = (
        'large\n{"con_spec_version":2}\n40.0 40.0 40.0\n90.0 90.0 90.0\n'
        "0 0\n0 0 0\n1\n22000\n63.546\nCu\nCoordinates of Component 1\n"
    )
    rows = "".join(f"0.000000 0.500000 -0.250000 0 {i}\n" for i in range(22000))
    one = header + rows
    many = tmp_path / "many.con"
    many.write_text(one * 3, encoding="utf-8")
    assert many.stat().st_size > 700 * 1024
    _compare(many, 1)
    _compare(many, 4)
    single = tmp_path / "single.con"
    single.write_text(one + "\n  \n", encoding="utf-8")
    assert single.stat().st_size > 700 * 1024
    _compare(single, 1)
    shifted = tmp_path / "shifted.con"
    shifted.write_text(one + one.replace("0 21999\n", "0 7\n"), encoding="utf-8")
    _compare(shifted, 1)
    grown = tmp_path / "grown.con"
    grown.write_text(one + "\n" * 200_000, encoding="utf-8")
    _compare(grown, 1)


_SCALARS = (
    "charges",
    "spins",
    "energies",
    "magmoms",
    "displacements",
    "spreads",
)
_MOTION = ("velocities", "forces")
_ALL_SECTIONS = _SCALARS + _MOTION
_ATOM_FIELDS = {
    "charges": ("charge",),
    "spins": ("spin",),
    "energies": ("energy",),
    "magmoms": ("mx", "my", "mz"),
    "displacements": ("dx", "dy", "dz"),
    "spreads": ("sx", "sy", "sz"),
    "velocities": ("vx", "vy", "vz"),
    "forces": ("fx", "fy", "fz"),
}
_LABELS = {
    "charges": "Charges of Component 1",
    "spins": "Spins of Component 1",
    "energies": "Energies of Component 1",
    "magmoms": "Magmoms of Component 1",
    "displacements": "Displacements of Component 1",
    "spreads": "Spreads of Component 1",
    "velocities": "Velocities of Component 1",
    "forces": "Forces of Component 1",
}


def _scalar_value(name: str, atom: int, *, zero_charge: bool) -> float:
    if zero_charge and name == "charges":
        return 0.0
    pair = {
        "charges": (-0.25, 0.0),
        "spins": (1.5, -2.0),
        "energies": (-3.25, 4.5),
    }[name]
    return pair[atom]


def _vector_value(name: str, atom: int) -> tuple[float, float, float]:
    row = {
        "velocities": (0.4, 0.5, 0.6),
        "forces": (-0.7, 0.8, -0.9),
        "magmoms": (0.25, -0.5, 0.75),
        "displacements": (1.25, 0.0, -1.5),
        "spreads": (0.0, 0.125, 0.375),
    }[name]
    if atom == 0:
        return row
    return (row[0] + 1.0, row[1] + 1.0, row[2] + 1.0)


def _ordered_con(
    order: tuple[str, ...], *, atoms: int = 2, zero_charge: bool = False
) -> str:
    listed = ",".join(f'"{name}"' for name in order)
    header = (
        "seed\n"
        f'{{"con_spec_version":2,"sections":[{listed}]}}\n'
        "1.0 1.0 1.0\n"
        "90 90 90\n"
        "0 0\n"
        "0 0 0\n"
        "1\n"
        f"{atoms}\n"
        "1.0\n"
        "H\n"
        "Coordinates of Component 1\n"
    )
    coords = ["0.1 -0.2 0.3 0 0\n", "0.4 -0.5 0.6 0 1\n"]
    text = header + "".join(coords[:atoms])
    for name in order:
        text += f"\nH\n{_LABELS[name]}\n"
        for atom in range(atoms):
            if name in ("charges", "spins", "energies"):
                value = _scalar_value(name, atom, zero_charge=zero_charge)
                text += f"{value} 0 {atom}\n"
            else:
                x, y, z = _vector_value(name, atom)
                text += f"{x} {y} {z} 0 {atom}\n"
    return text


def _covering_orders() -> list[tuple[str, ...]]:
    orders: list[tuple[str, ...]] = []
    for scalar in _SCALARS:
        without_velocity = [
            name for name in _ALL_SECTIONS if name not in (scalar, "velocities")
        ]
        without_force = [
            name for name in _ALL_SECTIONS if name not in (scalar, "forces")
        ]
        between = [
            name
            for name in _ALL_SECTIONS
            if name not in (scalar, "velocities", "forces")
        ]
        after = [
            name
            for name in _ALL_SECTIONS
            if name not in (scalar, "velocities", "forces")
        ]
        orders.append((scalar, "velocities", *without_velocity))
        orders.append((scalar, "forces", *without_force))
        orders.append(("velocities", scalar, "forces", *between))
        orders.append(("velocities", "forces", scalar, *after))
    orders.append(_ALL_SECTIONS)
    orders.append(tuple(reversed(_ALL_SECTIONS)))
    orders.append(("charges", "velocities"))
    return orders


def _assert_order(
    path: Path, order: tuple[str, ...], *, zero_charge: bool, atoms: int
) -> None:
    import readcon

    present = set(order)
    for threads in (1, 4):
        frames = readcon.read_con(str(path), n_threads=threads)
        got = readcon.read_column_slabs(str(path), n_threads=threads)
        assert len(frames) == 1
        assert got["n_atoms"] == atoms
        parsed = list(frames[0].atoms)
        assert len(parsed) == atoms
        for name, fields in _ATOM_FIELDS.items():
            slab = got[name]
            if name not in present:
                assert slab is None
                for atom in parsed:
                    for field in fields:
                        assert getattr(atom, field) is None
                continue
            values = np.asarray(slab)
            for index, atom in enumerate(parsed):
                if len(fields) == 1:
                    expect = _scalar_value(name, index, zero_charge=zero_charge)
                    assert getattr(atom, fields[0]) == expect
                    assert values[0, index] == expect
                else:
                    expect = _vector_value(name, index)
                    got_atom = tuple(getattr(atom, field) for field in fields)
                    assert got_atom == expect
                    assert tuple(values[0, index]) == expect


def test_declared_section_order_matches_read_con(tmp_path: Path) -> None:
    for index, order in enumerate(_covering_orders()):
        path = tmp_path / f"order-{index}.con"
        path.write_text(_ordered_con(order), encoding="utf-8")
        _assert_order(path, order, zero_charge=False, atoms=2)
    zero = tmp_path / "zero-charge.con"
    zero.write_text(
        _ordered_con(("charges", "velocities"), zero_charge=True),
        encoding="utf-8",
    )
    _assert_order(zero, ("charges", "velocities"), zero_charge=True, atoms=2)
    bare = tmp_path / "coords.con"
    bare.write_text(
        "seed\n"
        '{"con_spec_version":2}\n'
        "1.0 1.0 1.0\n"
        "90 90 90\n"
        "0 0\n"
        "0 0 0\n"
        "1\n"
        "2\n"
        "1.0\n"
        "H\n"
        "Coordinates of Component 1\n"
        "0.1 -0.2 0.3 0 0\n"
        "0.4 -0.5 0.6 0 1\n",
        encoding="utf-8",
    )
    _assert_order(bare, (), zero_charge=False, atoms=2)


def _wide_trajectory(n_frames: int = 60, n_atoms: int = 92) -> str:
    frames = []
    for frame_index in range(n_frames):
        lines = [
            "seed",
            '{"con_spec_version":2}',
            "1.0 1.0 1.0",
            "90 90 90",
            "0 0",
            "0 0 0",
            "1",
            str(n_atoms),
            "1.0",
            "H",
            "Coordinates of Component 1",
        ]
        for atom in range(n_atoms):
            x = frame_index * 0.01 + atom * 0.001
            lines.append(f"{x:.5f} {-x:.5f} {x + 0.2:.5f} 0 {atom}")
        frames.append("\n".join(lines) + "\n")
    return "".join(frames)


def _slice_container_refcount_falls(got: dict, key: str) -> None:
    import gc
    import sys

    array = got.pop(key)
    base = array.base
    assert type(base).__name__ == "PySliceContainer"
    before = sys.getrefcount(base)
    del array
    gc.collect()
    assert sys.getrefcount(base) < before


def test_wide_file_enters_the_threaded_painter(tmp_path: Path) -> None:
    """Sixty frames past the 48 KiB cutoff agree at one thread and four."""
    text = _wide_trajectory()
    raw = text.encode()
    assert len(raw) > 48 * 1024
    assert len(raw) > 170_000
    path = tmp_path / "wide.con"
    path.write_bytes(raw)
    for threads in (1, 4):
        _compare(path, threads)
        import readcon

        got = readcon.read_column_slabs(str(path), n_threads=threads)
        assert got["n_frames"] == 60
        assert got["n_atoms"] == 92
        positions = got["positions"]
        assert positions.shape == (60, 92, 3)
        assert positions.dtype == np.float64
        assert positions.flags.c_contiguous
        assert positions.flags.aligned
        assert positions.flags.writeable
        assert not positions.flags.owndata
        del positions
        _slice_container_refcount_falls(got, "positions")
        masses = got["masses"]
        assert masses.dtype == np.float64
        assert masses.flags.c_contiguous and masses.flags.aligned
        assert masses.flags.writeable and not masses.flags.owndata
        assert type(masses.base).__name__ == "PySliceContainer"
        atom_ids = got["atom_ids"]
        assert atom_ids.dtype == np.uint64
        assert atom_ids.flags.c_contiguous
        assert atom_ids.flags.aligned
        assert atom_ids.flags.writeable
        assert not atom_ids.flags.owndata
        del atom_ids
        _slice_container_refcount_falls(got, "atom_ids")


def _tile_frame(section: str, motion: str) -> str:
    labels = {
        "charges": "Charges of Component 1",
        "spins": "Spins of Component 1",
        "magmoms": "Magmoms of Component 1",
        "velocities": "Velocities of Component 1",
        "forces": "Forces of Component 1",
        "energies": "Energies of Component 1",
        "displacements": "Displacements of Component 1",
        "spreads": "Spreads of Component 1",
    }
    rows = {
        "charges": ("-0.25 0 0", "0.0 0 1"),
        "spins": ("1.5 0 0", "-2.0 0 1"),
        "magmoms": ("0.25 -0.5 0.75 0 0", "1.25 0.5 1.75 0 1"),
        "velocities": ("0.4 0.5 0.6 0 0", "1.4 1.5 1.6 0 1"),
        "forces": ("-0.7 0.8 -0.9 0 0", "0.3 1.8 0.1 0 1"),
        "energies": ("-3.25 0 0", "2.0 0 1"),
        "displacements": ("1.25 0.0 -1.5 0 0", "0.5 0.25 -0.5 0 1"),
        "spreads": ("0.0 0.125 0.375 0 0", "0.25 0.0 0.125 0 1"),
    }
    lines = [
        "seed",
        f'{{"con_spec_version":2,"sections":["{section}","{motion}"]}}',
        "1.0 1.0 1.0",
        "90 90 90",
        "0 0",
        "0 0 0",
        "1",
        "2",
        "1.0",
        "H",
        "Coordinates of Component 1",
        "0.1 -0.2 0.3 0 0",
        "1.1 -0.2 0.3 0 1",
        "",
        "H",
        labels[section],
        *rows[section],
        "",
        "H",
        labels[motion],
        *rows[motion],
    ]
    return "\n".join(lines) + "\n"


def test_repeated_scalar_tiles_match_read_con(tmp_path: Path) -> None:
    """Identical scalar frames match read_con at one, two, and four threads."""
    import readcon

    cases = (
        ("charges", "velocities", 4, 1084),
        ("charges", "forces", 4, 1060),
        ("magmoms", "velocities", 4, 1160),
        ("magmoms", "velocities", 170, 49300),
        ("spins", "velocities", 4, 1064),
        ("energies", "velocities", 4, None),
        ("displacements", "velocities", 4, None),
        ("spreads", "forces", 4, None),
    )
    for section, motion, copies, nbytes in cases:
        frame = _tile_frame(section, motion)
        raw = (frame * copies).encode()
        if nbytes is not None:
            assert len(raw) == nbytes
        if copies == 170:
            assert len(raw) > 48 * 1024
        path = tmp_path / f"{section}-{motion}-{copies}.con"
        path.write_bytes(raw)
        for threads in (1, 2, 4):
            frames = readcon.read_con(str(path), n_threads=threads)
            got = readcon.read_column_slabs(str(path), n_threads=threads)
            assert len(frames) == copies
            assert got["n_frames"] == copies
            assert got["n_atoms"] == 2
            where = f"{section}+{motion} x{copies} threads {threads}"
            for index, parsed in enumerate(frames):
                atoms = list(parsed.atoms)
                assert len(atoms) == 2
                if section == "charges":
                    slab = np.asarray(got["charges"])
                    assert atoms[0].charge == -0.25
                    assert slab[index, 0] == -0.25, where
                    assert slab[index, 0] == atoms[0].charge
                    assert slab[index, 1] == atoms[1].charge
                elif section == "spins":
                    slab = np.asarray(got["spins"])
                    assert atoms[0].spin == 1.5
                    assert slab[index, 0] == 1.5, where
                    assert slab[index, 0] == atoms[0].spin
                    assert slab[index, 1] == atoms[1].spin
                elif section == "energies":
                    slab = np.asarray(got["energies"])
                    assert atoms[0].energy == -3.25
                    assert atoms[1].energy == 2.0
                    assert slab[index, 0] == -3.25, where
                    assert slab[index, 1] == 2.0, where
                elif section == "displacements":
                    slab = np.asarray(got["displacements"])
                    expect = (1.25, 0.0, -1.5)
                    assert (atoms[0].dx, atoms[0].dy, atoms[0].dz) == expect
                    assert tuple(slab[index, 0]) == expect, where
                elif section == "spreads":
                    slab = np.asarray(got["spreads"])
                    expect = (0.0, 0.125, 0.375)
                    assert (atoms[0].sx, atoms[0].sy, atoms[0].sz) == expect
                    assert tuple(slab[index, 0]) == expect, where
                    assert tuple(slab[index, 1]) == (0.25, 0.0, 0.125), where
                else:
                    slab = np.asarray(got["magmoms"])
                    expect = (0.25, -0.5, 0.75)
                    assert (atoms[0].mx, atoms[0].my, atoms[0].mz) == expect
                    assert tuple(slab[index, 0]) == expect, where
                    assert tuple(slab[index, 0]) == (
                        atoms[0].mx,
                        atoms[0].my,
                        atoms[0].mz,
                    )
                    assert tuple(slab[index, 1]) == (
                        atoms[1].mx,
                        atoms[1].my,
                        atoms[1].mz,
                    )
                assert tuple(np.asarray(got["positions"])[index, 0]) == (
                    atoms[0].x,
                    atoms[0].y,
                    atoms[0].z,
                )
                if motion == "velocities":
                    slab = np.asarray(got["velocities"])
                    assert tuple(slab[index, 0]) == (
                        atoms[0].vx,
                        atoms[0].vy,
                        atoms[0].vz,
                    )
                    assert tuple(slab[index, 1]) == (
                        atoms[1].vx,
                        atoms[1].vy,
                        atoms[1].vz,
                    )
                else:
                    slab = np.asarray(got["forces"])
                    assert tuple(slab[index, 0]) == (
                        atoms[0].fx,
                        atoms[0].fy,
                        atoms[0].fz,
                    )
                    assert tuple(slab[index, 1]) == (
                        atoms[1].fx,
                        atoms[1].fy,
                        atoms[1].fz,
                    )
    _assert_later_charge(tmp_path)
    _assert_fourth_charge(tmp_path)
    _assert_middle_charge(tmp_path)
    _assert_second_charge(tmp_path)
    _assert_doubled_energy_file(tmp_path)
    _assert_symbol_identity(tmp_path)
    _assert_section_unions(tmp_path)
    _assert_omitted_energy_and_spread(tmp_path)


def _assert_later_charge(tmp_path: Path) -> None:
    """Copy 2 changes `-0.25` to `-1.25` at the same width."""
    import readcon

    frame = _tile_frame("charges", "velocities")
    # Three copies, not four. At two or more threads a fourth copy takes the
    # rayon check, and the serial `(1..copies).all` line would stay untested.
    raw = (frame * 3).encode()
    needle = b"-0.25"
    found = 0
    start = 0
    while True:
        at = raw.find(needle, start)
        if at < 0:
            break
        found += 1
        if found == 3:
            raw = raw[: at + 1] + b"1" + raw[at + 2 :]
            break
        start = at + 1
    assert found == 3
    assert raw.count(b"-1.25") == 1
    path = tmp_path / "later-charge.con"
    path.write_bytes(raw)
    for threads in (1, 2, 4):
        frames = readcon.read_con(str(path), n_threads=threads)
        got = readcon.read_column_slabs(str(path), n_threads=threads)
        charges = np.asarray(got["charges"])
        assert charges[0, 0] == -0.25
        assert charges[1, 0] == -0.25
        assert charges[2, 0] == -1.25, threads
        assert charges[2, 0] == next(iter(frames[2].atoms)).charge


def _assert_fourth_charge(tmp_path: Path) -> None:
    """Copy 4 changes `-0.25` to `-1.25` at the same width.

    Four copies at two or four threads take the rayon check in
    `repeated_span`. Accepting every copy paints frame 0 onto frame 3.
    """
    import readcon

    frame = _tile_frame("charges", "velocities")
    raw = (frame * 4).encode()
    needle = b"-0.25"
    found = 0
    start = 0
    while True:
        at = raw.find(needle, start)
        if at < 0:
            break
        found += 1
        if found == 4:
            raw = raw[: at + 1] + b"1" + raw[at + 2 :]
            break
        start = at + 1
    assert found == 4
    assert raw.count(b"-1.25") == 1
    assert len(raw) == len(frame.encode()) * 4
    path = tmp_path / "fourth-charge.con"
    path.write_bytes(raw)
    for threads in (1, 2, 4):
        frames = readcon.read_con(str(path), n_threads=threads)
        got = readcon.read_column_slabs(str(path), n_threads=threads)
        charges = np.asarray(got["charges"])
        assert charges.shape[0] == 4
        assert charges[0, 0] == -0.25
        assert charges[1, 0] == -0.25
        assert charges[2, 0] == -0.25
        assert charges[3, 0] == -1.25, threads
        assert charges[3, 0] == next(iter(frames[3].atoms)).charge


def _assert_second_charge(tmp_path: Path) -> None:
    """Copy 2 of four changes `-0.25` to `-1.25` at the same width.

    Four copies at two or four threads take the rayon check. Dropping
    the early second-frame reject and starting that check at copy 2
    paints frame 0 onto this frame.
    """
    import readcon

    frame = _tile_frame("charges", "velocities")
    raw = (frame * 4).encode()
    needle = b"-0.25"
    found = 0
    start = 0
    while True:
        at = raw.find(needle, start)
        if at < 0:
            break
        found += 1
        if found == 2:
            raw = raw[: at + 1] + b"1" + raw[at + 2 :]
            break
        start = at + 1
    assert found == 2
    assert raw.count(b"-1.25") == 1
    assert len(raw) == len(frame.encode()) * 4
    path = tmp_path / "second-charge.con"
    path.write_bytes(raw)
    for threads in (1, 2, 4):
        frames = readcon.read_con(str(path), n_threads=threads)
        got = readcon.read_column_slabs(str(path), n_threads=threads)
        charges = np.asarray(got["charges"])
        assert charges.shape[0] == 4
        assert list(charges[:, 0]) == [-0.25, -1.25, -0.25, -0.25]
        for index, frame_obj in enumerate(frames):
            assert charges[index, 0] == next(iter(frame_obj.atoms)).charge, threads


def _assert_middle_charge(tmp_path: Path) -> None:
    """Copy 3 of four changes `-0.25` to `-1.25` at the same width.

    The first repeat and the last copy still match frame 0. A span check
    that stops there paints frame 0 onto the middle copy.
    """
    import readcon

    frame = _tile_frame("charges", "velocities")
    raw = (frame * 4).encode()
    needle = b"-0.25"
    found = 0
    start = 0
    while True:
        at = raw.find(needle, start)
        if at < 0:
            break
        found += 1
        if found == 3:
            raw = raw[: at + 1] + b"1" + raw[at + 2 :]
            break
        start = at + 1
    assert found == 3
    assert raw.count(b"-1.25") == 1
    assert len(raw) == len(frame.encode()) * 4
    path = tmp_path / "middle-charge.con"
    path.write_bytes(raw)
    for threads in (1, 2, 4):
        frames = readcon.read_con(str(path), n_threads=threads)
        got = readcon.read_column_slabs(str(path), n_threads=threads)
        charges = np.asarray(got["charges"])
        assert charges.shape[0] == 4
        assert charges[0, 0] == -0.25
        assert charges[1, 0] == -0.25
        assert charges[2, 0] == -1.25, threads
        assert charges[3, 0] == -0.25, threads
        assert charges[2, 0] == next(iter(frames[2].atoms)).charge


def _assert_omitted_energy_and_spread(tmp_path: Path) -> None:
    """One frame omits energies or spreads. That row stays zero."""
    pairs = (
        (("energies",), ()),
        ((), ("energies",)),
        (("spreads",), ()),
        ((), ("spreads",)),
    )
    for index, (left, right) in enumerate(pairs):
        path = tmp_path / f"omit-{index}.con"
        path.write_text(
            _section_frame(2, left, shape=False)
            + _section_frame(2, right, shape=False),
            encoding="ascii",
        )
        for threads in (1, 2, 4):
            _assert_matches_columns(path, threads)


def _assert_symbol_identity(tmp_path: Path) -> None:
    """One interned Cu for two atoms, and a later frame keeps its own symbol."""
    import sys

    import readcon

    two = (
        "seed\n"
        '{"con_spec_version":2,"sections":["charges"]}\n'
        "1.0 1.0 1.0\n"
        "90 90 90\n"
        "0 0\n"
        "0 0 0\n"
        "1\n"
        "2\n"
        "63.546\n"
        "Cu\n"
        "Coordinates of Component 1\n"
        "0.0 0.0 0.0 0 0\n"
        "0.1 0.0 0.0 0 1\n"
        "\n"
        "Cu\n"
        "Charges of Component 1\n"
        "0.1 0 0\n"
        "0.2 0 1\n"
    )
    cu_path = tmp_path / "two-cu.con"
    cu_path.write_text(two, encoding="ascii")
    got = readcon.read_column_slabs(str(cu_path))
    row = got["symbols"][0]
    assert row[0] == "Cu" and row[1] == "Cu"
    assert row[0] is row[1]
    assert row[0] is sys.intern("Cu")

    def species(symbol: str) -> str:
        return (
            "seed\n"
            '{"con_spec_version":2}\n'
            "1.0 1.0 1.0\n"
            "90 90 90\n"
            "0 0\n"
            "0 0 0\n"
            "1\n"
            "1\n"
            "1.0\n"
            f"{symbol}\n"
            "Coordinates of Component 1\n"
            "0.1 -0.2 0.3 0 0\n"
        )

    species_path = tmp_path / "h-then-he.con"
    species_path.write_text(species("H") + species("He"), encoding="ascii")
    got = readcon.read_column_slabs(str(species_path), n_threads=2)
    assert [list(row) for row in got["symbols"]] == [["H"], ["He"]]
    assert got["symbols"][0][0] is sys.intern("H")
    assert got["symbols"][1][0] is sys.intern("He")


def _assert_doubled_energy_file(tmp_path: Path) -> None:
    import readcon

    one = (VALID / "energy_matches_rows.con").read_bytes()
    target = tmp_path / "energy-twice.con"
    target.write_bytes(one + one)
    for threads in (2, 4):
        got = readcon.read_column_slabs(str(target), n_threads=threads)
        energies = np.asarray(got["energies"])
        assert energies.shape == (2, 2)
        assert list(energies[0]) == [1.0, 2.0], threads
        assert list(energies[1]) == [1.0, 2.0], threads
        assert readcon.column_fill_staging_copies() == 0


def _section_frame(n_atoms: int, sections: tuple[str, ...], *, shape: bool) -> str:
    if shape:
        box = "10.0 12.0 14.0"
        coord = "-5.0 -7.9 0.2 0 0"
        vector = "0.1 -0.2 0.3 0 0"
    else:
        box = "1.0 1.0 1.0"
        coord = None
        vector = None
    meta = '{"con_spec_version":2}'
    if sections:
        listed = ",".join(f'"{name}"' for name in sections)
        meta = f'{{"con_spec_version":2,"sections":[{listed}]}}'
    coords = []
    for atom in range(n_atoms):
        if coord is not None:
            coords.append(coord)
        else:
            coords.append(f"0.1 -0.2 0.3 0 {atom}")
    lines = [
        "seed",
        meta,
        box,
        "90 90 90",
        "0 0",
        "0 0 0",
        "1",
        str(n_atoms),
        "1.0",
        "H",
        "Coordinates of Component 1",
        *coords,
    ]
    labels = {
        "charges": "Charges",
        "spins": "Spins",
        "magmoms": "Magmoms",
        "velocities": "Velocities",
        "forces": "Forces",
        "displacements": "Displacements",
        "energies": "Energies",
        "spreads": "Spreads",
    }
    scalar = {"charges", "spins", "energies"}
    for name in sections:
        lines.extend(["", "H", f"{labels[name]} of Component 1"])
        for atom in range(n_atoms):
            if name in scalar:
                value = "-0.25" if atom == 0 else "0.0"
                lines.append(f"{value} 0 {atom}")
            elif vector is not None and name in {"velocities", "forces"}:
                lines.append(vector)
            elif name == "displacements":
                lines.append(f"1.25 0.0 -1.5 0 {atom}")
            else:
                lines.append(f"0.4 0.5 0.6 0 {atom}")
    return "\n".join(lines) + "\n"


def _assert_matches_columns(path: Path, threads: int) -> None:
    import readcon

    frames = readcon.read_con(str(path), n_threads=threads)
    full = frames.columns()
    got = readcon.read_column_slabs(str(path), n_threads=threads)
    assert got["n_frames"] == full["n_frames"]
    assert got["n_atoms"] == full["n_atoms"]
    for key in (
        "positions",
        "masses",
        "fixed",
        "cell",
        "atom_ids",
        "atomic_numbers",
        "velocities",
        "forces",
    ):
        column = full[key]
        if column is None:
            assert got[key] is None, (path.name, key, threads)
            continue
        slab = np.asarray(got[key])
        expect = np.asarray(column)
        assert slab.dtype == expect.dtype, (path.name, key, slab.dtype, expect.dtype)
        assert slab.shape == expect.shape, (path.name, key)
        assert np.array_equal(slab, expect), (path.name, key, threads)
    parsed = [[list(frame.atoms) for frame in frames]]
    atoms = parsed[0]

    def present_scalar(field: str) -> bool:
        return any(
            getattr(atom, field) is not None
            for frame_atoms in atoms
            for atom in frame_atoms
        )

    def present_vector(has: str) -> bool:
        return any(getattr(atom, has) for frame_atoms in atoms for atom in frame_atoms)

    def assert_scalar(key: str, field: str) -> None:
        if not present_scalar(field):
            assert got[key] is None, (path.name, key, threads)
            return
        slab = np.asarray(got[key])
        for frame_index, frame_atoms in enumerate(atoms):
            for atom_index, atom in enumerate(frame_atoms):
                value = getattr(atom, field)
                expect = 0.0 if value is None else value
                assert slab[frame_index, atom_index] == expect, (
                    path.name,
                    key,
                    threads,
                )

    def assert_vector(key: str, has: str, fields: tuple[str, str, str]) -> None:
        if not present_vector(has):
            assert got[key] is None, (path.name, key, threads)
            return
        slab = np.asarray(got[key])
        for frame_index, frame_atoms in enumerate(atoms):
            for atom_index, atom in enumerate(frame_atoms):
                if not getattr(atom, has):
                    expect = (0.0, 0.0, 0.0)
                else:
                    expect = tuple(getattr(atom, name) for name in fields)
                assert tuple(slab[frame_index, atom_index]) == expect, (
                    path.name,
                    key,
                    threads,
                )

    assert_scalar("energies", "energy")
    assert_scalar("charges", "charge")
    assert_scalar("spins", "spin")
    assert_vector("magmoms", "mx", ("mx", "my", "mz"))
    assert_vector("displacements", "has_displacement", ("dx", "dy", "dz"))
    assert_vector("spreads", "has_spread", ("sx", "sy", "sz"))
    symbols = full["symbols"]
    if hasattr(symbols, "tolist"):
        symbols = symbols.tolist()
    assert got["symbols"] == symbols
    assert readcon.column_fill_staging_copies() == 0


def _assert_section_unions(tmp_path: Path) -> None:
    shapes = (
        (("charges",), ()),
        ((), ("velocities",)),
        (("velocities",), ("forces",)),
        (("charges", "spins"), ("charges",)),
        (("magmoms",), ("magmoms", "displacements")),
    )
    for atoms in (1, 4, 12):
        for index, (left, right) in enumerate(shapes):
            raw = _section_frame(atoms, left, shape=False) + _section_frame(
                atoms, right, shape=False
            )
            path = tmp_path / f"union-{atoms}-{index}.con"
            path.write_text(raw, encoding="ascii")
            for threads in (1, 2, 4, 8):
                _assert_matches_columns(path, threads)
    raw = _section_frame(1, ("velocities",), shape=True) + _section_frame(
        1, ("forces",), shape=True
    )
    path = tmp_path / "01120-shape.con"
    path.write_text(raw, encoding="ascii")
    for threads in (1, 2, 4, 8):
        _assert_matches_columns(path, threads)
        import readcon

        got = readcon.read_column_slabs(str(path), n_threads=threads)
        velocities = np.asarray(got["velocities"])
        forces = np.asarray(got["forces"])
        assert velocities.shape == (2, 1, 3)
        assert forces.shape == (2, 1, 3)
        assert list(velocities[0, 0]) == [0.1, -0.2, 0.3]
        assert list(velocities[1, 0]) == [0.0, 0.0, 0.0]
        assert list(forces[0, 0]) == [0.0, 0.0, 0.0]
        assert list(forces[1, 0]) == [0.1, -0.2, 0.3]
        positions = np.asarray(got["positions"])
        assert list(positions[0, 0]) == [-5.0, -7.9, 0.2]
        assert list(positions[1, 0]) == [-5.0, -7.9, 0.2]
