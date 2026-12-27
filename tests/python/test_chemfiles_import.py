"""Chemfiles → CON ingress via Python (read_chemfiles*).

Skips when the wheel is lean (has_chemfiles_support is False).
"""

from __future__ import annotations

import warnings
from pathlib import Path

import numpy as np
import pytest

import readcon

pytestmark = pytest.mark.skipif(
    not getattr(readcon, "has_chemfiles_support", lambda: False)(),
    reason="chemfiles not linked in this wheel (install readcon-chemfiles)",
)


@pytest.fixture
def water_xyz(tmp_path: Path) -> Path:
    p = tmp_path / "water.xyz"
    p.write_text(
        "3\n"
        "water for readcon chemfiles import\n"
        "O  0.000  0.000  0.000\n"
        "H  0.957  0.000  0.000\n"
        "H -0.240  0.927  0.000\n"
    )
    return p


def test_read_chemfiles_first_xyz(water_xyz: Path, tmp_path: Path):
    frame = readcon.read_chemfiles_first(str(water_xyz))
    assert len(frame.atoms) == 3
    out = tmp_path / "water.con"
    frame.write_con(str(out))
    assert out.is_file()
    back = readcon.read_first_frame(str(out))
    assert len(back.atoms) == 3


def test_read_chemfiles_all_and_memory(water_xyz: Path):
    frames = readcon.read_chemfiles(str(water_xyz))
    assert len(frames) == 1
    serial = readcon.read_chemfiles(str(water_xyz), n_threads=1)
    assert len(serial) == 1
    assert [atom.symbol for atom in serial[0].atoms] == [
        atom.symbol for atom in frames[0].atoms
    ]
    assert [atom.x for atom in serial[0].atoms] == [atom.x for atom in frames[0].atoms]
    data = water_xyz.read_text()
    mem = readcon.read_chemfiles_memory(data, "XYZ")
    assert len(mem) == 1
    assert len(mem[0].atoms) == 3


def test_read_chemfiles_wide_frame_is_the_same_at_every_thread_count(tmp_path: Path):
    # 65536 atoms reaches the multi-worker species scan.
    n = 65_536
    symbols = ("O", "H", "H", "Na", "Cl")
    lines = [str(n), "wide"]
    lines += [
        f"{symbols[i % 5]} {(i % 97) * 0.25:.4f} {(i % 89) * 0.5:.4f} {i * 0.001:.4f}"
        for i in range(n)
    ]
    src = tmp_path / "wide.xyz"
    src.write_text("\n".join(lines) + "\n")
    outputs = []
    for n_threads in (None, 0, 1, 3, 1000):
        frames = readcon.read_chemfiles(str(src), n_threads=n_threads)
        assert len(frames) == 1
        assert len(frames[0].atoms) == n
        out = tmp_path / f"wide_{n_threads}.con"
        frames[0].write_con(str(out))
        outputs.append(out.read_bytes())
    assert all(data == outputs[0] for data in outputs[1:])
    with pytest.raises(OverflowError):
        readcon.read_chemfiles(str(src), n_threads=-1)


def test_chemfiles_stamps_internal_units(water_xyz: Path):
    frame = readcon.read_chemfiles_first(str(water_xyz))
    units = frame.metadata["units"]
    assert units["length"] == "angstrom"
    assert units["time"] == "ps"
    assert units["mass"] == "amu"
    assert frame.metadata["chemfiles::unit_system"]["velocity"] == "angstrom/ps"


# The cell is tilted along all three axes, so its rows and columns differ.
EXTENDED_XYZ = {
    "triclinic, open along b": (
        "3\n"
        'Lattice="6.0 0.25 0.0 1.5 5.0 0.0 0.5 -0.25 8.0" '
        'Properties=species:S:1:pos:R:3:forces:R:3 energy=-12.5 pbc="T F T"\n'
        "H 0.5 1.25 2.0 0.125 -0.25 0.5\n"
        "Cu 1.5 2.25 3.5 -0.5 0.75 0.25\n"
        "H 2.5 3.25 4.5 0.375 -0.5 -0.75\n"
    ),
    "triclinic, no pbc": (
        "2\n"
        'Lattice="6.0 0.25 0.0 1.5 5.0 0.0 0.5 -0.25 8.0" '
        "Properties=species:S:1:pos:R:3:forces:R:3 energy=-3.25\n"
        "Cu 1.5 2.25 3.5 -0.5 0.75 0.25\n"
        "H 2.5 3.25 4.5 0.5 -0.75 -0.25\n"
    ),
    "no cell": (
        "2\n"
        "Properties=species:S:1:pos:R:3:forces:R:3 energy=-1.25\n"
        "O 0.0 0.0 0.0 0.125 0.0 0.0\n"
        "H 0.75 0.5 0.0 -0.125 0.0 0.0\n"
    ),
}


@pytest.mark.parametrize("text", EXTENDED_XYZ.values(), ids=EXTENDED_XYZ.keys())
def test_extended_xyz_import_agrees_with_ase(tmp_path: Path, text: str):
    """Cell, periodicity, energy and forces are those of ASE's own reader."""
    ase_io = pytest.importorskip("ase.io")
    source = tmp_path / "frame.xyz"
    source.write_text(text)
    expected = ase_io.read(str(source), format="extxyz")

    frame = readcon.read_chemfiles_first(str(source))
    assert frame.has_forces
    assert list(frame.pbc_effective) == list(expected.pbc)
    # chemfiles sums the decimal digits of a number. Up to three decimals are
    # three divisions and three additions of half an epsilon each at most.
    close = {"rtol": 3 * np.finfo(float).eps, "atol": 0.0}
    if expected.cell.rank:
        np.testing.assert_allclose(frame.cell_matrix, expected.cell.array, **close)
    np.testing.assert_allclose(
        frame.metadata["energy"], expected.get_potential_energy(), **close
    )
    # The import groups the atoms by species. `atom_id` is the place in the file.
    file_order = np.argsort(frame.atom_ids_array())
    np.testing.assert_allclose(
        frame.forces_array()[file_order], expected.get_forces(), **close
    )

    back = frame.to_ase()
    np.testing.assert_allclose(back.cell.array, expected.cell.array, **close)
    assert list(back.pbc) == list(expected.pbc)
    assert back.get_potential_energy() == frame.metadata["energy"]
    np.testing.assert_allclose(
        back.get_forces()[file_order], expected.get_forces(), **close
    )


def test_read_chemfiles_nth_and_nsteps(tmp_path: Path):
    p = tmp_path / "three.xyz"
    p.write_text(
        "2\nframe0\nCu 0.0 0.0 0.0\nH 1.0 0.0 0.0\n"
        "2\nframe1\nCu 2.0 0.0 0.0\nH 3.0 0.0 0.0\n"
        "2\nframe2\nCu 4.0 0.0 0.0\nH 5.0 0.0 0.0\n"
    )
    assert readcon.read_chemfiles_nsteps(str(p)) == 3
    mid = readcon.read_chemfiles_nth(str(p), 1)
    xs = [a.x for a in mid.atoms if a.symbol == "Cu"]
    assert xs and xs[0] == pytest.approx(2.0)
    strided = readcon.read_chemfiles(str(p), skip=0, step=2)
    assert len(strided) == 2
    guessed = readcon.read_chemfiles_memory(
        "3\nwater\nO 0 0 0\nH 0.957 0 0\nH -0.240 0.927 0\n",
        "XYZ",
        guess_bonds=True,
    )
    assert guessed[0].has_bonds


def test_select_methods_on_frame_with_bonds():
    atoms = [
        readcon.Atom(
            "O", 0.0, 0.0, 0.0, fixed=[False, False, False], atom_id=0, mass=16.0
        ),
        readcon.Atom(
            "H", 1.0, 0.0, 0.0, fixed=[False, False, False], atom_id=1, mass=1.0
        ),
        readcon.Atom(
            "H", 0.0, 1.0, 0.0, fixed=[False, False, False], atom_id=2, mass=1.0
        ),
    ]
    frame = readcon.ConFrame(
        cell=[10.0, 10.0, 10.0],
        angles=[90.0, 90.0, 90.0],
        atoms=atoms,
        metadata={"con_spec_version": 2, "bonds": [[0, 1], [0, 2]]},
    )
    assert frame.has_bonds
    assert frame.select_atoms("name O") == [0]
    angles = frame.select("angles: all")
    assert angles["context_size"] == 3
    assert len(angles["matches"]) >= 1


def test_hydrogen_and_deuterium_keep_their_masses(tmp_path: Path):
    dump = tmp_path / "hdo.lammpstrj"
    dump.write_text(
        "ITEM: TIMESTEP\n0\nITEM: NUMBER OF ATOMS\n3\n"
        "ITEM: BOX BOUNDS pp pp pp\n0.0 10.0\n0.0 10.0\n0.0 10.0\n"
        "ITEM: ATOMS id element mass x y z\n"
        "1 O 15.999 5.0 5.0 5.0\n2 H 1.008 5.76 5.59 5.0\n3 H 2.014 4.24 5.59 5.0\n",
        encoding="utf-8",
    )
    path = tmp_path / "hdo.con"
    readcon.write_con(str(path), readcon.read_chemfiles(str(dump)))
    (frame,) = readcon.read_con(str(path))
    assert [(atom.symbol, atom.mass) for atom in frame.atoms] == [
        ("O", 15.999),
        ("H", 1.008),
        ("H", 2.014),
    ]


def _lammps_dump(path: Path, columns: str, rows: list[str]) -> str:
    path.write_text(
        f"ITEM: TIMESTEP\n0\nITEM: NUMBER OF ATOMS\n{len(rows)}\n"
        "ITEM: BOX BOUNDS pp pp pp\n0.0 10.0\n0.0 10.0\n0.0 10.0\n"
        f"ITEM: ATOMS {columns}\n" + "\n".join(rows) + "\n",
        encoding="utf-8",
    )
    return str(path)


def test_an_element_column_names_the_atoms_of_numbered_types(tmp_path: Path):
    dump = _lammps_dump(
        tmp_path / "hdo.lammpstrj",
        "id type element mass x y z",
        ["1 1 O 15.999 5 5 5", "2 2 H 1.008 6 6 5", "3 3 H 2.014 4 6 5"],
    )
    with warnings.catch_warnings():
        warnings.simplefilter("error", UserWarning)
        (frame,) = readcon.read_chemfiles(dump)
        first = readcon.read_chemfiles_first(dump)
    for got in (frame, first):
        assert [(atom.symbol, atom.mass) for atom in got.atoms] == [
            ("O", 15.999),
            ("H", 1.008),
            ("H", 2.014),
        ]
    assert frame.select_atoms('type "3"') == [2]
    assert frame.select_atoms("name H") == [1, 2]


@pytest.mark.parametrize("element", [True, False])
def test_a_wide_frame_of_numbered_types_is_the_same_at_every_thread_count(
    tmp_path: Path, element: bool
):
    n = 70_000
    if element:
        rows = [f"{i + 1} {i % 2 + 1} {'HO'[i % 2]} 1 1 1" for i in range(n)]
    else:
        rows = [f"{i + 1} {i % 2 + 1} 1 1 1" for i in range(n)]
    dump = _lammps_dump(
        tmp_path / "wide.lammpstrj",
        "id type element x y z" if element else "id type x y z",
        rows,
    )
    expected = {"H", "O"} if element else {"1", "2"}
    for threads in (1, 4):
        with warnings.catch_warnings():
            warnings.simplefilter("ignore", UserWarning)
            (frame,) = readcon.read_chemfiles(dump, n_threads=threads)
        assert {atom.symbol for atom in frame.atoms} == expected


def test_type_numbers_without_an_element_stay_and_warn(tmp_path: Path):
    dump = _lammps_dump(
        tmp_path / "typed.lammpstrj", "id type x y z", ["1 1 5 5 5", "2 2 6 6 5"]
    )
    text = Path(dump).read_text(encoding="utf-8")
    for read in (
        lambda: readcon.read_chemfiles(dump)[0],
        lambda: readcon.read_chemfiles_first(dump),
        lambda: readcon.read_chemfiles_nth(dump, 0),
        lambda: readcon.read_chemfiles_memory(text, "LAMMPS")[0],
    ):
        with pytest.warns(UserWarning, match="atom types 1, 2 and no element") as seen:
            frame = read()
        assert len(seen) == 1
        assert [atom.symbol for atom in frame.atoms] == ["1", "2"]

    topology = tmp_path / "oh.xyz"
    topology.write_text("2\n\nO 0 0 0\nH 0 0 0\n", encoding="utf-8")
    with warnings.catch_warnings():
        warnings.simplefilter("error", UserWarning)
        (frame,) = readcon.read_chemfiles(dump, topology=str(topology))
    assert [atom.symbol for atom in frame.atoms] == ["O", "H"]


@pytest.mark.parametrize("columns", ["id element x y z", "id type element x y z"])
def test_an_element_without_a_mass_column_gets_its_standard_mass(
    tmp_path: Path, columns: str
):
    elements = ["O", "H", "H"]
    typed = "type" in columns
    rows = [
        f"{i + 1} {f'{i + 1} ' if typed else ''}{element} {i} 5 5"
        for i, element in enumerate(elements)
    ]
    dump = _lammps_dump(tmp_path / "water.lammpstrj", columns, rows)
    for frame in (readcon.read_chemfiles(dump)[0], readcon.read_chemfiles_first(dump)):
        assert [(atom.symbol, atom.mass) for atom in frame.atoms] == [
            ("O", 15.999),
            ("H", 1.008),
            ("H", 1.008),
        ]


def test_a_mass_of_one_in_the_file_is_kept(tmp_path: Path):
    dump = _lammps_dump(
        tmp_path / "one.lammpstrj",
        "id type element mass x y z",
        ["1 1 O 1.0 5 5 5", "2 2 H 1.0 6 6 5"],
    )
    (frame,) = readcon.read_chemfiles(dump)
    assert [(atom.symbol, atom.mass) for atom in frame.atoms] == [
        ("O", 1.0),
        ("H", 1.0),
    ]


def test_types_without_an_element_keep_the_mass_one(tmp_path: Path):
    dump = _lammps_dump(
        tmp_path / "typed.lammpstrj", "id type x y z", ["1 8 5 5 5", "2 1 6 6 5"]
    )
    with pytest.warns(UserWarning, match="no element"):
        (frame,) = readcon.read_chemfiles(dump)
    assert [(atom.symbol, atom.mass) for atom in frame.atoms] == [
        ("8", 1.0),
        ("1", 1.0),
    ]


@pytest.mark.parametrize("mass", [None, 1.0])
@pytest.mark.parametrize("elements", ["O", "HO"])
def test_a_wide_frame_gets_the_same_masses_at_every_thread_count(
    tmp_path: Path, elements: str, mass: float | None
):
    column = "" if mass is None else f"{mass} "
    rows = [
        f"{i + 1} {elements[i % len(elements)]} {column}1 1 1" for i in range(70_000)
    ]
    columns = "id element x y z" if mass is None else "id element mass x y z"
    dump = _lammps_dump(tmp_path / "wide.lammpstrj", columns, rows)
    standard = {"H": 1.008, "O": 15.999}
    expected = {(e, standard[e] if mass is None else mass) for e in elements}
    for threads in (1, 4):
        (frame,) = readcon.read_chemfiles(dump, n_threads=threads)
        assert {(atom.symbol, atom.mass) for atom in frame.atoms} == expected
