"""H and D of one frame: one type block per isotope, both under the symbol H."""

from __future__ import annotations

from pathlib import Path

import numpy as np
import pytest

import readcon

H, D, OXYGEN = 1.008, 2.014, 15.995


def _hdo() -> readcon.ConFrame:
    """D first, so the atom order and the ids differ from the block order."""
    rows = [("H", 0.76, D), ("O", 0.0, OXYGEN), ("H", -0.76, H), ("H", 3.0, D)]
    return readcon.ConFrame(
        cell=[10.0] * 3,
        angles=[90.0] * 3,
        atoms=[
            readcon.Atom(symbol=symbol, x=x, y=0.0, z=0.0, mass=mass, atom_id=index)
            for index, (symbol, x, mass) in enumerate(rows)
        ],
    )


def _by_id(frame) -> dict[int, tuple[str, float, float]]:
    return {atom.atom_id: (atom.symbol, atom.x, atom.mass) for atom in frame.atoms}


WANTED = {
    0: ("H", 0.76, D),
    1: ("O", 0.0, OXYGEN),
    2: ("H", -0.76, H),
    3: ("H", 3.0, D),
}


def test_each_isotope_is_a_type_block():
    text = readcon.write_con_string([_hdo()])
    lines = text.splitlines()
    assert lines[6:9] == ["3", "2 1 1", "2.014 15.995 1.008"]
    assert [lines[9], lines[13], lines[16]] == ["H", "O", "H"]
    (back,) = readcon.read_con_string(text)
    assert _by_id(back) == WANTED
    assert readcon.write_con_string([back]) == text


def test_sections_follow_the_isotope_blocks():
    frame = _hdo()
    for atom in frame.atoms:
        atom.fx, atom.fy, atom.fz = float(atom.atom_id), 0.0, 0.0
        atom.vx, atom.vy, atom.vz = 0.0, float(atom.atom_id), 0.0
    (back,) = readcon.read_con_string(readcon.write_con_string([frame]))
    assert _by_id(back) == WANTED
    assert all(atom.fx == atom.atom_id == atom.vy for atom in back.atoms)


def test_edits_and_slices_keep_the_masses():
    (frame,) = readcon.read_con_string(readcon.write_con_string([_hdo()]))
    assert _by_id(frame[1:]) == {k: v for k, v in WANTED.items() if k != 0}
    frame[1].mass = H
    (back,) = readcon.read_con_string(readcon.write_con_string([frame]))
    assert sorted(atom.mass for atom in back.atoms) == [H, H, D, OXYGEN]


def test_reorder_keeps_the_masses():
    (frame,) = readcon.read_con_string(readcon.write_con_string([_hdo()]))
    template = readcon.ConFrame(
        cell=[10.0] * 3,
        angles=[90.0] * 3,
        atoms=[
            readcon.Atom(symbol=symbol, x=x, y=0.0, z=0.0, mass=mass, atom_id=index)
            for index, (symbol, x, mass) in sorted(
                WANTED.items(), key=lambda item: item[1][0]
            )
        ],
    )
    moved = readcon.reorder_like(template, frame)
    (back,) = readcon.read_con_string(readcon.write_con_string([moved]))
    assert _by_id(moved) == _by_id(back) == WANTED


def test_write_coords_keeps_each_mass(tmp_path: Path):
    path = str(tmp_path / "hd.con")
    positions = np.arange(18.0).reshape(2, 3, 3)
    masses = np.array([[H, D, D], [D, H, D]])
    cell = np.array([[10.0, 10.0, 10.0, 90.0, 90.0, 90.0]] * 2)
    readcon.write_coords(path, positions, masses, cell, symbol="H")
    back = readcon.read_coords(path)
    np.testing.assert_array_equal(back["masses"], masses)
    np.testing.assert_array_equal(back["positions"], positions)


def test_ase_round_trip():
    ase = pytest.importorskip("ase")
    atoms = ase.Atoms("OH2", np.arange(9.0).reshape(3, 3), cell=[10] * 3, pbc=True)
    atoms.set_masses([OXYGEN, H, D])
    text = readcon.write_con_string([readcon.ConFrame.from_ase(atoms)])
    back = readcon.read_con_string(text)[0].to_ase()
    assert back.get_chemical_symbols() == ["O", "H", "H"]
    np.testing.assert_array_equal(back.get_masses(), [OXYGEN, H, D])
    np.testing.assert_array_equal(back.positions, atoms.positions)


def test_ase_plugin_keeps_the_masses_of_every_image(tmp_path: Path):
    ase = pytest.importorskip("ase")
    pytest.importorskip("ase_readcon")
    from ase.io import read, write

    images = []
    for masses in ([H, H], [D, D], [H, D]):
        atoms = ase.Atoms("H2", [[0, 0, 0], [0.74, 0, 0]], cell=[10] * 3, pbc=True)
        atoms.set_masses(masses)
        images.append(atoms)
    path = tmp_path / "h2.con"
    write(path, images, format="readcon-con")
    back = read(path, index=":", format="readcon-con")
    for got, atoms in zip(back, images, strict=True):
        np.testing.assert_array_equal(got.get_masses(), atoms.get_masses())
