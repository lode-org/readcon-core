"""Bulk CON columns match the serial Rust read, field by field.

``ConFrameList.columns`` fills one NumPy array per field from the parsed
frames. ``write_columns`` reads those arrays back. Walking ``frame.atoms``
is the slow path these tests keep as the oracle.
"""

from __future__ import annotations

import json
from pathlib import Path

import numpy as np
import pytest


def _write_convel(path: Path) -> None:
    path.write_text(
        "bulk\n"
        '{"con_spec_version":2}\n'
        "4.000000 5.000000 6.000000\n"
        "90.000000 90.000000 90.000000\n"
        "0 0\n"
        "0 0\n"
        "1\n"
        "4\n"
        "63.546000\n"
        "Cu\n"
        "Coordinates of Component 1\n"
        " 0.000000 0.000000 0.000000 7 0\n"
        " 1.000000 0.000000 0.000000 0 1\n"
        " 0.000000 1.000000 0.000000 1 2\n"
        " 1.000000 1.000000 1.000000 0 3\n"
        "\n"
        "Cu\n"
        "Velocities of Component 1\n"
        " 0.000000 0.000000 0.000000 7 0\n"
        " 0.125000 -0.250000 0.500000 0 1\n"
        " -0.125000 0.250000 -0.500000 1 2\n"
        " 0.250000 0.000000 0.000000 0 3\n"
        "\n",
        encoding="utf-8",
    )


def test_columns_match_serial_rust_and_atoms(tmp_path: Path) -> None:
    import readcon

    path = tmp_path / "four.convel"
    _write_convel(path)
    serial = np.asarray(readcon.read_positions(str(path), n_threads=1))
    frames = readcon.read_con(str(path), n_threads=1)
    cols = frames.columns()
    positions = np.asarray(cols["positions"])
    assert positions.tobytes() == serial.tobytes()
    masses = np.asarray(cols["masses"])
    fixed = np.asarray(cols["fixed"])
    velocities = np.asarray(cols["velocities"])
    assert cols["forces"] is None
    for index, frame in enumerate(frames):
        assert np.array_equal(positions[index], np.asarray(frame.xyz))
        atom_mass = np.array([float(atom.mass) for atom in frame.atoms])
        atom_fixed = np.array(
            [[1.0 if flag else 0.0 for flag in atom.fixed] for atom in frame.atoms]
        )
        assert masses[index].tobytes() == atom_mass.tobytes()
        assert fixed[index].tobytes() == atom_fixed.tobytes()
        assert velocities[index].tobytes() == np.asarray(frame.vel).tobytes()


def test_write_columns_keeps_distinct_masses(tmp_path: Path) -> None:
    import readcon

    src = tmp_path / "in.convel"
    dst = tmp_path / "out.convel"
    _write_convel(src)
    frames = readcon.read_con(str(src), n_threads=1)
    cols = frames.columns()
    cols["masses"][0] = [1.0, 1.0, 12.0, 12.0]
    readcon.write_columns(str(dst), cols, n_threads=1)
    again = readcon.read_con(str(dst), n_threads=1).columns()
    assert np.array_equal(again["masses"][0], [1.0, 1.0, 12.0, 12.0])
    assert np.array_equal(again["positions"], cols["positions"])
    assert np.array_equal(again["velocities"], cols["velocities"])


def test_columns_can_run_beside_a_frame_index(tmp_path: Path) -> None:
    import threading

    import readcon

    path = tmp_path / "wide.con"
    n_atoms = 20000
    lines = [
        "wide",
        '{"con_spec_version":2}',
        "10.0 10.0 10.0",
        "90.0 90.0 90.0",
        "0 0",
        "0 0",
        "1",
        str(n_atoms),
        "63.546",
        "Cu",
        "Coordinates of Component 1",
    ]
    lines.extend(f" {i}.0 0.0 0.0 0 {i}" for i in range(n_atoms))
    lines.append("")
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")
    frames = readcon.read_con(str(path), n_threads=1)
    stop = threading.Event()

    def index_frames() -> None:
        while not stop.is_set():
            _ = len(frames)

    thread = threading.Thread(target=index_frames)
    thread.start()
    try:
        for _ in range(8):
            cols = frames.columns()
            assert cols["positions"].shape == (1, n_atoms, 3)
    finally:
        stop.set()
        thread.join(timeout=10)
    assert not thread.is_alive()


def test_write_columns_round_trip(tmp_path: Path) -> None:
    import readcon

    src = tmp_path / "in.convel"
    dst = tmp_path / "out.convel"
    _write_convel(src)
    frames = readcon.read_con(str(src), n_threads=1)
    cols = frames.columns()
    readcon.write_columns(str(dst), cols, n_threads=1)
    again = readcon.read_con(str(dst), n_threads=1).columns()
    for key in ("positions", "masses", "fixed", "cell", "velocities"):
        assert np.asarray(again[key]).tobytes() == np.asarray(cols[key]).tobytes()


def test_write_columns_matches_the_frame_writer(tmp_path: Path) -> None:
    """Column bytes match a binding rewrite, on one thread and on several."""
    import readcon

    src = tmp_path / "in.convel"
    columns_path = tmp_path / "columns.con"
    frames_path = tmp_path / "frames.con"
    _write_convel(src)
    cols = readcon.read_con(str(src), n_threads=1).columns()
    readcon.write_columns(str(columns_path), cols, n_threads=1)
    frames = readcon.read_con(str(columns_path), n_threads=1)
    readcon.write_con(str(frames_path), frames, n_threads=1)
    assert columns_path.read_bytes() == frames_path.read_bytes()
    readcon.write_columns(str(columns_path), cols, n_threads=4)
    assert columns_path.read_bytes() == frames_path.read_bytes()


def _line2(path: Path) -> dict:
    return json.loads(path.read_bytes().split(b"\n")[1])


def test_write_columns_spec_patch_changes_only_the_patch(tmp_path: Path) -> None:
    import readcon

    src = tmp_path / "in.convel"
    default = tmp_path / "default.con"
    unset = tmp_path / "unset.con"
    four = tmp_path / "four.con"
    _write_convel(src)
    cols = readcon.read_con(str(src), n_threads=1).columns()
    readcon.write_columns(str(default), cols, n_threads=1)
    readcon.write_columns(str(unset), cols, n_threads=1, spec_patch=None)
    readcon.write_columns(str(four), cols, n_threads=1, spec_patch=4)
    assert unset.read_bytes() == default.read_bytes()
    current = _line2(default)["con_spec_patch"]
    assert current != 4
    assert _line2(four)["con_spec_patch"] == 4
    old = f'"con_spec_patch":{current}'.encode()
    assert default.read_bytes().count(old) == 1
    assert four.read_bytes() == default.read_bytes().replace(old, b'"con_spec_patch":4')


def test_write_columns_refuses_a_patch_it_cannot_write(tmp_path: Path) -> None:
    import readcon

    src = tmp_path / "in.convel"
    dst = tmp_path / "out.con"
    _write_convel(src)
    cols = readcon.read_con(str(src), n_threads=1).columns()
    with pytest.raises(ValueError, match="spec_patch"):
        readcon.write_columns(str(dst), cols, spec_version=3, spec_patch=4)
    with pytest.raises(OverflowError):
        readcon.write_columns(str(dst), cols, spec_patch=-1)
    with pytest.raises(OverflowError):
        readcon.write_columns(str(dst), cols, spec_patch=2**32)
    assert not dst.exists()


def test_conbin_round_trip_keeps_masses_constraints_and_cell(tmp_path: Path) -> None:
    import readcon

    src = tmp_path / "in.convel"
    binary = tmp_path / "in.conbin"
    _write_convel(src)
    frames = readcon.read_con(str(src), n_threads=1)
    cols = frames.columns()
    readcon.write_conbin(str(src), str(binary))
    got = readcon.read_conbin_columns(str(binary), n_threads=1)
    n_frames = int(got["n_frames"])
    n_atoms = int(got["n_atoms"])
    assert np.allclose(
        np.asarray(got["positions"]).reshape(n_frames, n_atoms, 3), cols["positions"]
    )
    assert np.allclose(
        np.asarray(got["velocities"]).reshape(n_frames, n_atoms, 3), cols["velocities"]
    )
    assert np.allclose(
        np.asarray(got["masses"]).reshape(n_frames, n_atoms), cols["masses"]
    )
    assert np.allclose(np.asarray(got["cell"]).reshape(n_frames, 6), cols["cell"])
    masks = np.asarray(got["fixed_mask"], dtype=np.uint8).reshape(n_frames, n_atoms)
    fixed = np.stack(
        [(masks & 1) > 0, (masks >> 1) & 1 > 0, (masks >> 2) & 1 > 0], axis=-1
    )
    assert np.array_equal(fixed, np.asarray(cols["fixed"]) != 0)
