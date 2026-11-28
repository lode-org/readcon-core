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
            assert got["fixed"].shape == (1, 0, 3)
            assert got["atom_ids"].shape == (1, 0)
            assert got["atom_ids"].dtype == np.uint64
            assert got["atomic_numbers"].shape == (1, 0)
            assert got["cell"].shape == (1, 6)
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
    assert np.asarray(got["masses"]).shape == (0, 0)
    assert np.asarray(got["fixed"]).shape == (0, 0, 3)
    assert np.asarray(got["fixed"]).dtype == np.float64
    assert np.asarray(got["cell"]).shape == (0, 6)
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


def test_zero_atom_then_frame_is_not_an_empty_file() -> None:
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


def test_empty_inputs_match_read_con(tmp_path: Path) -> None:
    import gzip

    two = (CORPUS / "tiny_multi_cuh2.con").read_bytes()
    cases = {
        "empty": b"",
        "whitespace-spaces": b"   \n\n\t",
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
    ).encode()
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
    }
    rows = {
        "charges": ("-0.25 0 0", "0.0 0 1"),
        "spins": ("1.5 0 0", "-2.0 0 1"),
        "magmoms": ("0.25 -0.5 0.75 0 0", "1.25 0.5 1.75 0 1"),
        "velocities": ("0.4 0.5 0.6 0 0", "1.4 1.5 1.6 0 1"),
        "forces": ("-0.7 0.8 -0.9 0 0", "0.3 1.8 0.1 0 1"),
    }
    lines = [
        "seed",
        '{"con_spec_version":2,"sections":["%s","%s"]}' % (section, motion),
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
    )
    for section, motion, copies, nbytes in cases:
        frame = _tile_frame(section, motion)
        raw = (frame * copies).encode()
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
