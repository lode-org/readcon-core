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


def test_zero_atom_then_frame_is_not_an_empty_file() -> None:
    import readcon

    path = VALID / "zero_atom_then_frame.con"
    frames = readcon.read_con(str(path))
    with pytest.raises(ValueError, match="same atom count"):
        frames.columns()
    frames = readcon.read_con(str(path))
    assert [len(frame.atoms) for frame in frames] == [0, 1]
    for threads in (1, 4):
        with pytest.raises(ValueError, match="column fill failed") as caught:
            readcon.read_column_slabs(str(path), n_threads=threads)
        assert "no frames" not in str(caught.value)


def test_an_empty_file_names_the_path(tmp_path: Path) -> None:
    import readcon

    path = tmp_path / "empty.con"
    path.write_bytes(b"")
    with pytest.raises(ValueError, match="no frames"):
        readcon.read_column_slabs(str(path))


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
