import os
import warnings

import pytest

ase = pytest.importorskip("ase")
import numpy as np

import readcon

RESOURCES = os.path.join(os.path.dirname(__file__), "..", "..", "resources", "test")


def _resource(fname):
    return os.path.join(RESOURCES, fname)


class TestAseAtomId:
    """atom_id roundtrip through ASE Atoms."""

    def test_to_ase_does_not_modify_tags(self):
        frames = readcon.read_con(_resource("tiny_cuh2.con"))
        ase_atoms = frames[0].to_ase()
        tags = ase_atoms.get_tags()
        # tags must remain at default (all zeros), not overwritten
        assert all(t == 0 for t in tags)

    def test_to_ase_sets_atom_id_array(self):
        frames = readcon.read_con(_resource("tiny_cuh2.con"))
        ase_atoms = frames[0].to_ase()
        atom_id_arr = ase_atoms.get_array("atom_id")
        for i, atom in enumerate(frames[0].atoms):
            assert atom_id_arr[i] == atom.atom_id

    def test_roundtrip_via_ase(self):
        frames = readcon.read_con(_resource("tiny_cuh2.con"))
        original_ids = [a.atom_id for a in frames[0].atoms]
        ase_atoms = frames[0].to_ase()
        frame_back = readcon.ConFrame.from_ase(ase_atoms)
        roundtrip_ids = [a.atom_id for a in frame_back.atoms]
        assert roundtrip_ids == original_ids

        con3_aliases = (
            't\n{"con_spec_version":3,"units":{"length":"Angstrom","energy":"Ha","mass":"AMU"},"sections":[]}\n'
            "10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\nCoordinates of Component 1\n1.0 2.0 3.0 0 0\n"
        )
        legacy_atoms = readcon.read_con_string(con3_aliases)[0].to_ase()
        assert np.allclose(legacy_atoms.positions[0], [1.0, 2.0, 3.0])

    def test_from_ase_falls_back_to_tags(self):
        atoms = ase.Atoms(
            "CuH", positions=[[0, 0, 0], [1, 1, 1]], cell=[10, 10, 10], pbc=True
        )
        atoms.set_tags([42, 7])
        frame = readcon.ConFrame.from_ase(atoms)
        assert frame.atoms[0].atom_id == 42
        assert frame.atoms[1].atom_id == 7

    def test_from_ase_falls_back_to_sequential(self):
        atoms = ase.Atoms(
            "CuH", positions=[[0, 0, 0], [1, 1, 1]], cell=[10, 10, 10], pbc=True
        )
        frame = readcon.ConFrame.from_ase(atoms)
        assert frame.atoms[0].atom_id == 0
        assert frame.atoms[1].atom_id == 1

    def test_from_ase_prefers_atom_id_over_tags(self):
        atoms = ase.Atoms(
            "CuH", positions=[[0, 0, 0], [1, 1, 1]], cell=[10, 10, 10], pbc=True
        )
        atoms.set_tags([99, 99])
        atoms.set_array("atom_id", np.array([10, 20]))
        frame = readcon.ConFrame.from_ase(atoms)
        assert frame.atoms[0].atom_id == 10
        assert frame.atoms[1].atom_id == 20

    def test_nonsequential_atom_id_roundtrip(self):
        atoms_list = [
            readcon.Atom(
                symbol="Cu",
                x=0.0,
                y=0.0,
                z=0.0,
                fixed=[True, True, True],
                atom_id=3,
                mass=63.546,
            ),
            readcon.Atom(
                symbol="H",
                x=1.0,
                y=2.0,
                z=3.0,
                fixed=[False, False, False],
                atom_id=1,
                mass=1.008,
            ),
        ]
        frame = readcon.ConFrame(
            cell=[10.0, 10.0, 10.0],
            angles=[90.0, 90.0, 90.0],
            atoms=atoms_list,
        )
        ase_atoms = frame.to_ase()
        frame_back = readcon.ConFrame.from_ase(ase_atoms)
        assert frame_back.atoms[0].atom_id == 3
        assert frame_back.atoms[1].atom_id == 1


class TestAseVelocities:
    """Velocity roundtrip through ASE Atoms."""

    def test_to_ase_sets_velocities(self):
        frames = readcon.read_con(_resource("tiny_cuh2.convel"))
        assert frames[0].has_velocities
        ase_atoms = frames[0].to_ase()
        vels = ase_atoms.get_velocities()
        assert vels is not None
        atom0 = frames[0].atoms[0]
        assert vels[0][0] == pytest.approx(atom0.vx, abs=1e-8)
        assert vels[0][1] == pytest.approx(atom0.vy, abs=1e-8)
        assert vels[0][2] == pytest.approx(atom0.vz, abs=1e-8)

    def test_to_ase_no_velocities_when_absent(self):
        frames = readcon.read_con(_resource("tiny_cuh2.con"))
        assert not frames[0].has_velocities
        ase_atoms = frames[0].to_ase()
        vels = ase_atoms.get_velocities()
        # ASE may return None or all-zero array when velocities are not set
        if vels is not None:
            assert np.allclose(vels, 0.0)

    def test_velocity_roundtrip_via_ase(self):
        frames = readcon.read_con(_resource("tiny_cuh2.convel"))
        ase_atoms = frames[0].to_ase()
        frame_back = readcon.ConFrame.from_ase(ase_atoms)
        assert frame_back.has_velocities
        for orig, back in zip(frames[0].atoms, frame_back.atoms):
            assert back.vx == pytest.approx(orig.vx, abs=1e-8)
            assert back.vy == pytest.approx(orig.vy, abs=1e-8)
            assert back.vz == pytest.approx(orig.vz, abs=1e-8)

    def test_from_ase_with_velocities(self):
        atoms = ase.Atoms(
            "CuH", positions=[[0, 0, 0], [1, 1, 1]], cell=[10, 10, 10], pbc=True
        )
        atoms.set_velocities([[0.1, 0.2, 0.3], [0.4, 0.5, 0.6]])
        frame = readcon.ConFrame.from_ase(atoms)
        assert frame.has_velocities
        assert frame.atoms[0].vx == pytest.approx(0.1)
        assert frame.atoms[1].vz == pytest.approx(0.6)

    def test_missing_momenta_with_zero_masses(self):
        atoms = ase.Atoms(
            "CuH", positions=[[0, 0, 0], [1, 0, 0]], masses=[0.0, 0.0], cell=[10] * 3
        )
        assert not atoms.has("momenta")
        with warnings.catch_warnings(record=True) as caught:
            warnings.simplefilter("always", RuntimeWarning)
            frame = readcon.ConFrame.from_ase(atoms)
        assert not [w for w in caught if issubclass(w.category, RuntimeWarning)]
        assert not frame.has_velocities
        assert [atom.mass for atom in frame] == [0.0, 0.0]
        for atom in frame:
            assert not atom.has_velocity
            assert (atom.vx, atom.vy, atom.vz) == (None, None, None)
        assert not frame.to_ase().has("momenta")

    def test_from_ase_no_velocities(self):
        atoms = ase.Atoms(
            "CuH", positions=[[0, 0, 0], [1, 1, 1]], cell=[10, 10, 10], pbc=True
        )
        frame = readcon.ConFrame.from_ase(atoms)
        assert not frame.has_velocities
        assert frame.atoms[0].vx is None


class TestAseMasses:
    """Mass roundtrip through ASE Atoms."""

    def test_to_ase_sets_masses(self):
        frames = readcon.read_con(_resource("tiny_cuh2.con"))
        ase_atoms = frames[0].to_ase()
        masses = ase_atoms.get_masses()
        cu_atom = frames[0].atoms[0]
        assert masses[0] == pytest.approx(cu_atom.mass, abs=0.01)

    def test_mass_roundtrip_via_ase(self):
        atoms_list = [
            readcon.Atom(symbol="Pt", x=0.0, y=0.0, z=0.0, mass=195.08, atom_id=0),
        ]
        frame = readcon.ConFrame(
            cell=[10.0, 10.0, 10.0],
            angles=[90.0, 90.0, 90.0],
            atoms=atoms_list,
        )
        ase_atoms = frame.to_ase()
        assert ase_atoms.get_masses()[0] == pytest.approx(195.08, abs=0.01)
        frame_back = readcon.ConFrame.from_ase(ase_atoms)
        assert frame_back.atoms[0].mass == pytest.approx(195.08, abs=0.01)

    def test_convel_full_roundtrip(self):
        """Full convel -> ASE -> convel roundtrip preserving everything."""
        frames = readcon.read_con(_resource("tiny_cuh2.convel"))
        ase_atoms = frames[0].to_ase()
        frame_back = readcon.ConFrame.from_ase(ase_atoms)

        # Check all fields survived
        assert frame_back.has_velocities
        assert len(frame_back) == len(frames[0])
        for orig, back in zip(frames[0].atoms, frame_back.atoms):
            assert back.symbol == orig.symbol
            assert back.x == pytest.approx(orig.x, abs=1e-10)
            assert back.y == pytest.approx(orig.y, abs=1e-10)
            assert back.z == pytest.approx(orig.z, abs=1e-10)
            assert back.mass == pytest.approx(orig.mass, abs=0.01)
            assert back.vx == pytest.approx(orig.vx, abs=1e-8)
            assert back.vy == pytest.approx(orig.vy, abs=1e-8)
            assert back.vz == pytest.approx(orig.vz, abs=1e-8)


class TestAseConstraints:
    """Fixed-coordinate masks roundtrip through ASE constraints."""

    def test_to_ase_uses_fixcartesian_for_partial_masks(self):
        frame = readcon.ConFrame(
            cell=[10.0, 10.0, 10.0],
            angles=[90.0, 90.0, 90.0],
            atoms=[
                readcon.Atom(
                    symbol="Cu",
                    x=0.0,
                    y=0.0,
                    z=0.0,
                    fixed=[True, False, True],
                    atom_id=0,
                ),
                readcon.Atom(
                    symbol="H", x=1.0, y=1.0, z=1.0, fixed=[True, True, True], atom_id=1
                ),
            ],
        )

        ase_atoms = frame.to_ase()
        fix_cartesian = [
            constraint
            for constraint in ase_atoms.constraints
            if constraint.__class__.__name__ == "FixCartesian"
        ]
        fix_atoms = [
            constraint
            for constraint in ase_atoms.constraints
            if constraint.__class__.__name__ == "FixAtoms"
        ]

        assert len(fix_cartesian) == 1
        assert fix_cartesian[0].index.tolist() == [0]
        assert fix_cartesian[0].mask.tolist() == [True, False, True]
        assert len(fix_atoms) == 1
        assert fix_atoms[0].index.tolist() == [1]

    def test_partial_fixed_masks_roundtrip_via_ase(self):
        frame = readcon.ConFrame(
            cell=[10.0, 10.0, 10.0],
            angles=[90.0, 90.0, 90.0],
            atoms=[
                readcon.Atom(
                    symbol="Cu",
                    x=0.0,
                    y=0.0,
                    z=0.0,
                    fixed=[True, False, True],
                    atom_id=0,
                ),
                readcon.Atom(
                    symbol="H",
                    x=1.0,
                    y=1.0,
                    z=1.0,
                    fixed=[False, True, False],
                    atom_id=1,
                ),
                readcon.Atom(
                    symbol="H", x=2.0, y=2.0, z=2.0, fixed=[True, True, True], atom_id=2
                ),
            ],
        )

        frame_back = readcon.ConFrame.from_ase(frame.to_ase())

        assert [atom.fixed for atom in frame_back.atoms] == [
            [True, False, True],
            [False, True, False],
            [True, True, True],
        ]


class TestAseSinglePointResults:
    """Stored energy and forces reach ASE as calculator results."""

    @pytest.mark.parametrize(
        "fname", ["tiny_cuh2_forces.con", "tiny_cuh2_vel_forces.con"]
    )
    def test_to_ase_attaches_forces_and_energy(self, fname):
        frame = readcon.read_con(_resource(fname))[0]
        atoms = frame.to_ase()
        expected = np.array([[a.fx, a.fy, a.fz] for a in frame.atoms])
        np.testing.assert_array_equal(
            atoms.get_forces(apply_constraint=False), expected
        )
        if frame.energy is not None and not np.isnan(frame.energy):
            assert atoms.get_potential_energy() == frame.energy


class TestFromAseCalculator:
    """The calculator's energy and forces reach the frame and the file."""

    FORCES = np.arange(9.0).reshape(3, 3) + 1.0

    def _water(self, **results):
        from ase.calculators.singlepoint import SinglePointCalculator

        atoms = ase.Atoms("OH2", np.eye(3), cell=[9, 9, 9], pbc=True)
        atoms.calc = SinglePointCalculator(atoms, **results)
        return atoms

    @staticmethod
    def _written(atoms):
        frame = readcon.ConFrame.from_ase(atoms)
        return readcon.read_con_string(readcon.write_con_string([frame]))[0]

    def test_energy_and_forces_round_trip(self):
        frame = self._written(self._water(energy=-1.25, forces=self.FORCES))
        assert frame.energy == -1.25
        back = frame.to_ase()
        assert back.get_potential_energy() == -1.25
        np.testing.assert_array_equal(back.get_forces(), self.FORCES)

    @pytest.mark.parametrize("energy", [-1.25, np.float64(-1.25), np.array([-1.25])])
    def test_energy_without_forces(self, energy):
        frame = self._written(self._water(energy=energy))
        assert frame.energy == -1.25
        assert not frame.has_forces

    def test_held_atom_keeps_its_force(self):
        from ase.constraints import FixAtoms, FixCartesian

        atoms = self._water(energy=-1.25, forces=self.FORCES)
        atoms.set_constraint([FixAtoms([0]), FixCartesian(1, [False, False, True])])
        back = self._written(atoms).to_ase()
        np.testing.assert_array_equal(
            back.get_forces(apply_constraint=False), self.FORCES
        )
        np.testing.assert_array_equal(back.get_forces(), atoms.get_forces())

    def test_results_of_other_positions_are_left_out(self):
        atoms = self._water(energy=-1.25, forces=self.FORCES)
        atoms.positions[0, 0] += 0.1
        frame = self._written(atoms)
        assert frame.energy is None
        assert not frame.has_forces

    def test_live_calculator_is_evaluated(self):
        from ase.build import bulk
        from ase.calculators.emt import EMT

        atoms = bulk("Cu", cubic=True)
        atoms.rattle(0.05, seed=1)
        atoms.calc = EMT()
        frame = self._written(atoms)
        assert frame.energy == atoms.get_potential_energy()
        np.testing.assert_array_equal(
            [[a.fx, a.fy, a.fz] for a in frame.atoms], atoms.get_forces()
        )

    def test_failed_calculation_warns(self):
        from ase.calculators.calculator import Calculator

        class Failing(Calculator):
            implemented_properties = ["energy", "forces"]

            def calculate(self, *args, **kwargs):
                raise RuntimeError("SCF did not converge")

        atoms = ase.Atoms("H", cell=[9, 9, 9])
        atoms.calc = Failing()
        with pytest.warns(RuntimeWarning, match="SCF did not converge") as caught:
            frame = readcon.ConFrame.from_ase(atoms)
        assert len(caught) == 2
        assert frame.energy is None
        assert not frame.has_forces


class TestRestartDefects:
    """Regressions for defects found while resuming saddle searches."""

    def test_from_ase_repeated_tags_not_used_as_ids(self):
        from ase.build import fcc100

        slab = fcc100("Pt", (2, 2, 3), vacuum=5.0)
        assert len(set(slab.get_tags())) < len(slab)
        ids = [a.atom_id for a in readcon.ConFrame.from_ase(slab).atoms]
        assert ids == list(range(len(slab)))

    def test_from_ase_distinct_tags_still_used_as_ids(self):
        atoms = ase.Atoms("H3", positions=np.eye(3), cell=[5, 5, 5])
        atoms.set_tags([7, 3, 5])
        ids = [a.atom_id for a in readcon.ConFrame.from_ase(atoms).atoms]
        assert ids == [7, 3, 5]

    def test_from_ase_scalar_pbc_is_stored(self):
        atoms = ase.Atoms(
            "H", positions=[[0.0, 0.0, 0.0]], cell=[2.0, 2.0, 2.0], pbc=True
        )
        frame = readcon.ConFrame.from_ase(atoms)
        assert list(frame.metadata["pbc"]) == [True, True, True]

    def test_multi_frame_empty_line1_round_trip(self, tmp_path):
        atoms = ase.Atoms("H2", positions=[[0, 0, 0], [0, 0, 0.74]], cell=[8, 8, 8])
        frame = readcon.ConFrame.from_ase(atoms)
        assert frame.prebox_header[0] == ""
        path = tmp_path / "band.con"
        readcon.write_con(str(path), [frame, frame, frame])
        assert len(readcon.read_con(str(path))) == 3


class TestAseZeroCell:
    """A cell that was never set must not write a non-finite angle."""

    def _round_trip(self, atoms):
        frame = readcon.ConFrame.from_ase(atoms)
        assert frame.cell == pytest.approx([0.0, 0.0, 0.0])
        assert frame.angles == pytest.approx([90.0, 90.0, 90.0])
        assert list(frame.metadata["pbc"]) == [False, False, False]
        for text in (
            readcon.write_con_string([frame]),
            readcon.write_con_string([frame], precision=6),
        ):
            assert "NaN" not in text and "nan" not in text
            lines = text.splitlines()
            lengths = [float(token) for token in lines[2].split()]
            angles = [float(token) for token in lines[3].split()]
            assert lengths == pytest.approx([0.0, 0.0, 0.0])
            assert angles == pytest.approx([90.0, 90.0, 90.0])
            self._read_back(text, atoms)
        assert "lattice_vectors" not in frame.metadata

    def _read_back(self, text, atoms):
        back = readcon.read_con_string(text)[0]
        assert back.cell == pytest.approx([0.0, 0.0, 0.0])
        assert back.angles == pytest.approx([90.0, 90.0, 90.0])
        assert list(back.metadata["pbc"]) == [False, False, False]
        assert [atom.z for atom in back.atoms] == pytest.approx(
            [atom.position[2] for atom in atoms]
        )

    def test_from_ase_zero_cell_round_trip(self):
        missing = ase.Atoms("H2", positions=[[0, 0, 0], [0, 0, 0.7]])
        explicit = ase.Atoms(
            "H2",
            positions=[[0, 0, 0], [0, 0, 0.7]],
            cell=[0.0, 0.0, 0.0],
            pbc=[False, False, False],
        )
        self._round_trip(missing)
        self._round_trip(explicit)


class TestLegacyVelocityLabel:
    """A 3.0 file's time label is ignored on read (CON-units.9)."""

    def test_v30_fs_label_rewritten_as_natural(self, tmp_path):
        src = readcon.read_con(_resource("v30_fs_label.convel"))[0]
        out = tmp_path / "out.convel"
        readcon.write_con(str(out), [src])
        header = out.read_text().splitlines()[1]
        assert '"con_spec_version":4' in header
        assert '"con_spec_minor":0' in header
        assert '"con_spec_patch":6' in header
        assert '"time":"fs"' not in header
        assert '"(u*Å^2/eV)^0.5"' in header
        again = readcon.read_con(str(out))[0]
        assert again.atoms[0].vx == pytest.approx(src.atoms[0].vx, rel=0, abs=0)


class TestAseNonFiniteCell:
    """A NaN or infinite ASE cell is refused with NonFiniteValue."""

    @pytest.mark.parametrize("value", [float("nan"), float("inf"), float("-inf")])
    def test_from_ase_names_the_lattice_entry(self, value):
        from ase import Atoms

        atoms = Atoms("Cu", positions=[[0.0, 0.0, 0.0]], cell=np.eye(3) * 4.0, pbc=True)
        cell = np.array(atoms.cell)
        cell[1, 2] = value
        atoms.set_cell(cell, scale_atoms=False)
        with pytest.raises(readcon.NonFiniteValue) as info:
            readcon.ConFrame.from_ase(atoms)
        assert "cell field lattice_vectors[1][2]" in str(info.value)

    def test_from_ase_refuses_a_cell_whose_length_overflows(self):
        from ase import Atoms

        atoms = Atoms("Cu", positions=[[0.0, 0.0, 0.0]], pbc=True)
        atoms.set_cell(np.diag([1e200, 1.0, 1.0]), scale_atoms=False)
        with pytest.raises(readcon.NonFiniteValue) as info:
            readcon.ConFrame.from_ase(atoms)
        assert "cell field cell[0] is inf" in str(info.value)
