"""ASE readcon-con and readcon-convel formats."""

import sys
from pathlib import Path

import numpy as np
import pytest
import readcon
from ase import Atoms
from ase.calculators.calculator import Calculator
from ase.calculators.singlepoint import SinglePointCalculator
from ase.constraints import FixAtoms, FixCartesian
from ase.io import iread, read, write

_PLUGIN = Path(__file__).resolve().parents[2] / "ase-readcon"
if str(_PLUGIN) not in sys.path:
    sys.path.insert(0, str(_PLUGIN))


def _ensure_formats() -> None:
    """Register the plugin when ASE has not loaded the entry point."""
    from ase.io.formats import define_io_format, ioformats
    from ase_readcon.io import readcon_con_format, readcon_convel_format

    for name, fmt in (
        ("readcon-con", readcon_con_format),
        ("readcon-convel", readcon_convel_format),
    ):
        if name in ioformats:
            continue
        define_io_format(name, **fmt._asdict(), external=True)


_ensure_formats()


def _atoms(shift=0.0, velocity=False, cartesian=False):
    atoms = Atoms(
        "CuH",
        positions=[[0.2 + shift, 0.3, 0.4], [1.5, 1.6, 1.7]],
        cell=[4.0, 5.0, 6.0],
        pbc=[True, True, False],
    )
    atoms.set_masses([63.546, 1.008])
    if cartesian:
        atoms.set_constraint(FixCartesian(1, mask=[True, False, True]))
    else:
        atoms.set_constraint(FixAtoms(indices=[0]))
    atoms.info["label"] = "grid"
    if velocity:
        atoms.set_velocities([[0.1, -0.2, 0.3], [0.0, 0.4, -0.5]])
    return atoms


def _fixed_indices(atoms):
    found = []
    for constraint in atoms.constraints:
        if isinstance(constraint, FixAtoms):
            found.extend(int(i) for i in constraint.index)
    return found


def _cartesian(atoms):
    found = []
    for constraint in atoms.constraints:
        if isinstance(constraint, FixCartesian):
            found.append(
                (
                    int(np.asarray(constraint.index).reshape(-1)[0]),
                    [bool(v) for v in np.asarray(constraint.mask).reshape(-1)],
                )
            )
    return found


def _same_atoms(got, expect):
    assert got.get_chemical_symbols() == expect.get_chemical_symbols()
    np.testing.assert_allclose(got.positions, expect.positions)
    np.testing.assert_allclose(got.get_masses(), expect.get_masses())
    np.testing.assert_allclose(got.cell.array, expect.cell.array)
    assert list(got.pbc) == list(expect.pbc)
    assert _fixed_indices(got) == _fixed_indices(expect)
    assert _cartesian(got) == _cartesian(expect)
    assert dict(got.info) == dict(expect.info)
    np.testing.assert_allclose(got.get_velocities(), expect.get_velocities())


def test_matches_eon_reader_on_fixture(tmp_path):
    images = [_atoms(0.0), _atoms(0.25)]
    path = tmp_path / "fixture.con"
    write(path, images, format="eon")
    via_eon = read(path, index=":", format="eon")
    via_plugin = read(path, index=":", format="readcon-con")
    assert len(via_plugin) == len(via_eon)
    for got, expect in zip(via_plugin, via_eon):
        # The file has no pbc key. CON-cell.3 reads it as periodic, and ASE's
        # own reader does not.
        assert list(got.pbc) == [True, True, True]
        expect.pbc = True
        _same_atoms(got, expect)


def test_round_trip_against_ase_eon_writer(tmp_path):
    images = [_atoms(0.0), _atoms(0.25)]
    path = tmp_path / "ase.con"
    write(path, images, format="eon")
    via_eon = read(path, index=":", format="eon")
    via_plugin = read(path, index=":", format="readcon-con")
    assert len(via_plugin) == len(via_eon) == 2
    for got, expect in zip(via_plugin, via_eon):
        assert got.get_chemical_symbols() == expect.get_chemical_symbols()
        np.testing.assert_allclose(got.positions, expect.positions)
        np.testing.assert_allclose(got.get_masses(), expect.get_masses())
        np.testing.assert_allclose(got.cell.lengths(), expect.cell.lengths())
        assert _fixed_indices(got) == _fixed_indices(expect)

    out = tmp_path / "plugin.con"
    write(out, via_plugin, format="readcon-con")
    back = read(out, index=":", format="eon")
    for got, expect in zip(back, via_eon):
        np.testing.assert_allclose(got.positions, expect.positions, atol=1e-8)
        assert _fixed_indices(got) == _fixed_indices(expect)


def test_convel_velocities_and_metadata(tmp_path):
    atoms = _atoms(velocity=True)
    path = tmp_path / "v.convel"
    write(path, atoms, format="readcon-convel")
    got = read(path, format="readcon-convel")
    np.testing.assert_allclose(got.get_velocities(), atoms.get_velocities())
    assert got.info["label"] == "grid"
    assert list(got.pbc) == [True, True, False]
    con_path = tmp_path / "v.con"
    write(con_path, atoms, format="readcon-con")
    bare = read(con_path, format="readcon-con")
    velocities = bare.get_velocities()
    assert velocities is None or np.max(np.abs(velocities)) == 0.0


def test_constraints_round_trip(tmp_path):
    atoms = _atoms(cartesian=True)
    path = tmp_path / "fix.con"
    write(path, atoms, format="readcon-con")
    got = read(path, format="readcon-con")
    assert _cartesian(got) == [(1, [True, False, True])]
    np.testing.assert_allclose(got.positions, atoms.positions)
    np.testing.assert_allclose(got.get_masses(), atoms.get_masses())


def test_atom_id_round_trip_on_the_bulk_path(tmp_path):
    """Column 5 survives a single-species read of every frame and the write back."""
    images = []
    for shift, ident in ((0.0, [4, 9, 1]), (0.2, [8, 3, 6])):
        atoms = Atoms(
            "Cu3",
            positions=[[0.0 + shift, 0.0, 0.0], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0]],
            cell=[5.0, 5.0, 5.0],
            pbc=True,
        )
        atoms.set_array("atom_id", np.array(ident, dtype=np.uint64))
        images.append(atoms)
    path = tmp_path / "ids.con"
    write(path, images, format="readcon-con")
    got = read(path, index=":", format="readcon-con")
    assert len(got) == 2
    np.testing.assert_array_equal(got[0].arrays["atom_id"], [4, 9, 1])
    np.testing.assert_array_equal(got[1].arrays["atom_id"], [8, 3, 6])
    np.testing.assert_allclose(got[1].positions, images[1].positions)


def test_claisen_species_order_round_trip(tmp_path):
    """Oxygen-first product keeps its masses when the reactant was carbon-first.

    The bulk reader used to stamp frame 0's elements onto later frames, so a
    carbon was built with the oxygen mass and the write raised MassMismatch.
    """
    _tests = Path(__file__).resolve().parent
    if str(_tests) not in sys.path:
        sys.path.insert(0, str(_tests))
    from test_atom_correspondence import _claisen, _frame

    reactant_rows, product_rows, *_rest = _claisen()
    reactant = _frame(reactant_rows)
    product = _frame(product_rows)
    source = tmp_path / "band.con"
    readcon.write_con(str(source), [reactant, product])
    images = read(source, index=":", format="readcon-con")
    out = tmp_path / "back.con"
    write(out, images, format="readcon-con")
    back = read(out, index=":", format="readcon-con")
    original = readcon.read_con(str(source))
    assert len(back) == len(original) == 2
    for got, frame in zip(back, original):
        assert got.get_chemical_symbols() == [atom.symbol for atom in frame.atoms]
        np.testing.assert_allclose(
            got.get_masses(), [atom.mass for atom in frame.atoms]
        )
        np.testing.assert_array_equal(
            got.arrays["atom_id"], [atom.atom_id for atom in frame.atoms]
        )
        np.testing.assert_allclose(
            got.positions, [(atom.x, atom.y, atom.z) for atom in frame.atoms]
        )


def test_oxygen_first_velocity_reaches_ase(tmp_path):
    """A velocity on a later atom is not dropped because the first atom is still."""
    _tests = Path(__file__).resolve().parent
    if str(_tests) not in sys.path:
        sys.path.insert(0, str(_tests))
    from test_atom_correspondence import _claisen, _frame

    _reactant, product_rows, *_rest = _claisen()
    product = _frame(product_rows, velocity=(5, (0.2, -0.1, 0.05)))
    atoms = product.to_ase()
    carbon = next(i for i, atom in enumerate(product.atoms) if atom.atom_id == 5)
    np.testing.assert_allclose(atoms.get_velocities()[carbon], [0.2, -0.1, 0.05])
    path = tmp_path / "product.convel"
    write(path, atoms, format="readcon-convel")
    got = read(path, format="readcon-convel")
    np.testing.assert_allclose(got.get_velocities()[carbon], [0.2, -0.1, 0.05])
    assert got.get_chemical_symbols()[0] == "O"
    np.testing.assert_allclose(got.get_masses()[0], 15.999)


def test_pt100_adatom_fixed_in_z_only(tmp_path):
    """Per-axis FixCartesian on the Pt(100) adatom survives the plugin."""
    from ase.build import add_adsorbate, fcc100

    slab = fcc100("Pt", (3, 3, 3), vacuum=7.0)
    a0 = slab.cell[0, 0] / 3
    add_adsorbate(slab, "Pt", 1.5, position=(0.5 * a0, 0.5 * a0))
    n = len(slab)
    bottom = [i for i, tag in enumerate(slab.get_tags()) if tag == 3]
    slab.set_constraint(
        [
            FixAtoms(indices=bottom),
            FixCartesian(n - 1, mask=(False, False, True)),
        ]
    )
    path = tmp_path / "slab.con"
    write(path, slab, format="readcon-con")
    got = read(path, index=":", format="readcon-con")
    assert len(got) == 1
    assert _fixed_indices(got[0]) == bottom
    assert _cartesian(got[0]) == [(n - 1, [False, False, True])]
    np.testing.assert_allclose(got[0].positions, slab.positions)


def test_multiframe_index_does_not_call_read_con(tmp_path, monkeypatch):
    images = [_atoms(i * 0.1) for i in range(5)]
    path = tmp_path / "many.con"
    write(path, images, format="readcon-con")

    def fail_read_con(*_args, **_kwargs):
        raise AssertionError("read_con loaded the whole file")

    monkeypatch.setattr(readcon, "read_con", fail_read_con)
    first = read(path, index=0, format="readcon-con")
    second = next(iread(path, index=1, format="readcon-con"))
    last = read(path, index=-1, format="readcon-con")
    middle = read(path, index="1:4:2", format="readcon-con")
    np.testing.assert_allclose(first.positions, images[0].positions)
    np.testing.assert_allclose(second.positions, images[1].positions)
    np.testing.assert_allclose(last.positions, images[-1].positions)
    assert len(middle) == 2
    np.testing.assert_allclose(middle[0].positions, images[1].positions)
    np.testing.assert_allclose(middle[1].positions, images[3].positions)
    streamed = list(iread(path, format="readcon-con"))
    assert len(streamed) == 5
    with pytest.raises(AssertionError, match="whole file"):
        readcon.read_con(str(path))


def _copper(shift=0.0):
    return Atoms(
        "Cu2",
        positions=[[0.2 + shift, 0.3, 0.4], [2.5, 1.6, 1.7]],
        cell=[4.0, 5.0, 6.0],
    )


def _with_results(atoms, **results):
    atoms.calc = SinglePointCalculator(atoms, **results)
    return atoms


def _round_trip(path, images):
    write(path, images, format="readcon-con")
    return read(path, index=":", format="readcon-con")


@pytest.mark.parametrize("make", [_copper, _atoms], ids=["one-element", "two-elements"])
def test_each_image_reads_its_own_line_2(tmp_path, make):
    frames = []
    for index in range(2):
        frame = readcon.ConFrame.from_ase(make(0.1 * index))
        meta = dict(frame.metadata)
        meta.update(
            energy=-1.0 - index, label=f"image {index}", pbc=[bool(index), True, False]
        )
        frame.metadata = meta
        frames.append(frame)
    path = tmp_path / "band.con"
    readcon.write_con(str(path), frames)
    images = read(path, index=":", format="readcon-con")
    assert [atoms.get_potential_energy() for atoms in images] == [-1.0, -2.0]
    assert all("energy" not in atoms.info for atoms in images)
    assert [atoms.info["label"] for atoms in images] == ["image 0", "image 1"]
    assert [list(atoms.pbc) for atoms in images] == [
        [False, True, False],
        [True, True, False],
    ]


@pytest.mark.parametrize("make", [_copper, _atoms], ids=["one-element", "two-elements"])
def test_a_write_keeps_the_stored_energy_and_forces(tmp_path, make):
    forces = np.array([[0.1, 0.2, 0.3], [-0.1, -0.2, -0.3]])
    energies = [_with_results(make(0.1 * i), energy=-1.0 - i) for i in range(2)]
    got = _round_trip(tmp_path / "energy.con", energies)
    assert [atoms.get_potential_energy() for atoms in got] == [-1.0, -2.0]
    both = _with_results(make(), energy=-3.0, forces=forces)
    got = _round_trip(tmp_path / "forces.con", [make(), both])
    assert got[0].calc is None
    assert got[1].get_potential_energy() == -3.0
    np.testing.assert_allclose(got[1].get_forces(apply_constraint=False), forces)


def test_a_constraint_of_a_later_image_is_kept(tmp_path):
    images = [_copper(), _copper(0.1)]
    images[1].set_constraint(FixAtoms(indices=[1]))
    got = _round_trip(tmp_path / "fixed.con", images)
    assert [_fixed_indices(atoms) for atoms in got] == [[], [1]]


def test_one_element_keeps_info_pbc_and_cell_vectors(tmp_path):
    images = [_copper(), _copper(0.1)]
    images[0].info["label"] = "first"
    images[1].info["step"] = 7
    images[0].pbc = True
    images[1].pbc = [True, False, True]
    turned = [[0.0, 4.0, 0.0], [-5.0, 0.0, 0.0], [0.0, 0.0, 6.0]]
    images[1].set_cell(turned)
    path = tmp_path / "copper.con"
    got = _round_trip(path, images)
    assert [dict(atoms.info) for atoms in got] == [{"label": "first"}, {"step": 7}]
    assert [list(atoms.pbc) for atoms in got] == [
        [True, True, True],
        [True, False, True],
    ]
    np.testing.assert_array_equal(got[0].cell.array, np.diag([4.0, 5.0, 6.0]))
    np.testing.assert_array_equal(got[1].cell.array, turned)
    # eOn 3.7.1 does not read version 4.
    assert [frame.spec_version for frame in readcon.read_con(str(path))] == [2, 2]


@pytest.mark.parametrize("custom_ids", [False, True])
def test_a_write_never_starts_a_calculation(tmp_path, custom_ids):
    class Counting(Calculator):
        implemented_properties = ["energy", "forces"]
        calls = 0

        def calculate(self, atoms=None, properties=("energy",), system_changes=()):
            super().calculate(atoms, properties, system_changes)
            self.calls += 1
            self.results = {"energy": -4.0, "forces": np.zeros((len(atoms), 3))}

    atoms = _copper()
    if custom_ids:
        atoms.set_array("atom_id", np.array([7, 3], dtype=np.uint64))
    atoms.calc = Counting()
    (got,) = _round_trip(tmp_path / "none.con", atoms)
    assert atoms.calc.calls == 0
    assert got.calc is None

    atoms.get_potential_energy()
    (got,) = _round_trip(tmp_path / "stored.con", atoms)
    assert atoms.calc.calls == 1
    assert got.get_potential_energy() == -4.0

    # The energy belongs to the old positions. The calculator keeps it.
    atoms.positions[0, 0] += 0.5
    atoms.info["energy"] = -4.0
    (got,) = _round_trip(tmp_path / "moved.con", atoms)
    assert atoms.calc.calls == 1
    assert atoms.calc.results["energy"] == -4.0
    assert got.calc is None
    assert "energy" not in got.info


def test_other_units_are_converted_in_a_whole_file_read(tmp_path):
    frame = readcon.ConFrame.from_ase(_copper())
    meta = dict(frame.metadata)
    meta["units"] = {**meta["units"], "length": "nm"}
    meta.pop("lattice_vectors")
    frame.metadata = meta
    path = tmp_path / "nm.con"
    readcon.write_con(str(path), [frame, frame])
    whole = read(path, index=":", format="readcon-con")
    single = read(path, index=0, format="readcon-con")
    np.testing.assert_allclose(whole[0].positions, single.positions)
    np.testing.assert_allclose(whole[0].positions, 10 * _copper().positions)


def test_a_readcon_without_line_2_columns_still_keeps_every_image(
    tmp_path, monkeypatch
):
    """readcon 0.27.3 and older."""
    read_coords, write_coords = readcon.read_coords, readcon.write_coords

    def old_read(path):
        data = read_coords(path)
        del data["metadata"]
        return data

    def old_write(path, positions, masses, cell, symbol="Cu"):
        return write_coords(path, positions, masses, cell, symbol=symbol)

    old_write.__text_signature__ = "(path, positions, masses, cell, symbol='Cu')"
    monkeypatch.setattr(readcon, "read_coords", old_read)
    monkeypatch.setattr(readcon, "write_coords", old_write)
    images = [_with_results(_copper(0.1 * i), energy=-1.0 - i) for i in range(2)]
    images[1].set_constraint(FixAtoms(indices=[1]))
    got = _round_trip(tmp_path / "old.con", images)
    assert [atoms.get_potential_energy() for atoms in got] == [-1.0, -2.0]
    assert [_fixed_indices(atoms) for atoms in got] == [[], [1]]


def test_write_coords_metadata(tmp_path):
    positions = np.zeros((2, 1, 3))
    masses = np.full((2, 1), 63.546)
    cell = np.array([[5.0, 5.0, 5.0, 90.0, 90.0, 90.0]] * 2)
    plain, empty, full = (str(tmp_path / name) for name in ("p.con", "e.con", "f.con"))
    readcon.write_coords(plain, positions, masses, cell)
    readcon.write_coords(empty, positions, masses, cell, metadata=[{}, {}])
    assert Path(plain).read_bytes() == Path(empty).read_bytes()
    assert readcon.read_coords(plain)["metadata"] is None
    metadata = [{"energy": -1.0}, {"energy": -2.0, "tag": "b"}]
    # The writer owns the version and the section list.
    sent = [{**row, "con_spec_version": 9, "sections": ["forces"]} for row in metadata]
    readcon.write_coords(full, positions, masses, cell, metadata=sent)
    assert readcon.read_coords(full)["metadata"] == metadata
    assert [frame.energy for frame in readcon.read_con(full)] == [-1.0, -2.0]
    with pytest.raises(ValueError, match="1 entries for 2 frames"):
        readcon.write_coords(full, positions, masses, cell, metadata=[{}])


@pytest.mark.parametrize("index", [":", -1, "::1", slice(0, 1)])
@pytest.mark.parametrize("extra", ["", ',"label":"no pbc"'], ids=["stock", "metadata"])
def test_a_missing_pbc_key_is_periodic_on_every_route(tmp_path, index, extra):
    path = tmp_path / "open.con"
    readcon.write_con(str(path), [readcon.ConFrame.from_ase(_copper())])
    lines = path.read_text().splitlines()
    units = '"units":{"length":"angstrom","energy":"eV"}'
    lines[1] = '{"con_spec_version":3,"con_spec_minor":1,' + units + extra + "}"
    path.write_text("\n".join(lines) + "\n")
    images = read(path, index=index, format="readcon-con")
    atoms = images[0] if isinstance(images, list) else images
    assert list(atoms.pbc) == [True, True, True]


@pytest.mark.parametrize("index", [":", -1])
@pytest.mark.parametrize("forces", [False, True], ids=["energy", "energy-forces"])
def test_a_file_with_an_energy_goes_to_extxyz(tmp_path, index, forces):
    atoms = _copper()
    atoms.info["label"] = "kept"
    results = {"energy": -1.5}
    if forces:
        results["forces"] = np.array([[0.1, 0.2, 0.3], [-0.1, -0.2, -0.3]])
    source, target = tmp_path / "in.con", tmp_path / "out.extxyz"
    write(source, _with_results(atoms, **results), format="readcon-con")
    write(target, read(source, index=index, format="readcon-con"))
    got = read(target)
    assert got.get_potential_energy() == -1.5
    assert got.info["label"] == "kept"
    assert got.arrays["atom_id"].tolist() == [0, 1]
    if forces:
        np.testing.assert_allclose(got.get_forces(), results["forces"])


def test_a_column_5_value_beyond_int64_is_kept(tmp_path):
    ids = [2**64 - 1, 3]
    atoms = [readcon.Atom("Cu", i, 0, 0, atom_id=value) for i, value in enumerate(ids)]
    frame = readcon.ConFrame(cell=[4, 5, 6], angles=[90, 90, 90], atoms=atoms)
    readcon.write_con(str(tmp_path / "ids.con"), [frame])
    for index in (":", slice(-1, None)):
        (got,) = read(tmp_path / "ids.con", index=index, format="readcon-con")
        assert [int(value) for value in got.arrays["atom_id"]] == ids
