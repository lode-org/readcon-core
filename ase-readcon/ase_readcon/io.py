"""ASE formats ``readcon-con`` and ``readcon-convel``.

ASE looks up :data:`readcon_con_format` and :data:`readcon_convel_format`.
The format names become ``read_readcon_con`` and ``write_readcon_con``
(hyphens replaced by underscores).

A read walks the file with ``readcon.iter_con(stream=True)`` and parses
only the frames the slice asks for. A negative index uses
``count_frames`` and ``ConTrajectory``, which parse one frame at a time.

A write stores the energy and the forces that the calculator already has
for the current positions. It starts no calculation in a calculator that
derives from ``ase.calculators.calculator.Calculator``.
"""

from __future__ import annotations

import os
import time
from collections.abc import Iterator

import numpy as np
import readcon
from ase.atoms import Atoms
from ase.calculators.calculator import PropertyNotImplementedError
from ase.calculators.singlepoint import SinglePointCalculator
from ase.constraints import FixAtoms, FixCartesian
from ase.data import atomic_numbers
from ase.geometry import cellpar_to_cell
from ase.utils.plugins import ExternalIOFormat

# Filled by a bulk read: readcon parse versus Atoms construction.
last_split = {"parse_s": None, "atoms_s": None}

readcon_con_format = ExternalIOFormat(
    desc="CON trajectory via readcon",
    code="+S",
    module="ase_readcon.io",
)

readcon_convel_format = ExternalIOFormat(
    desc="convel trajectory via readcon",
    code="+S",
    module="ase_readcon.io",
)

_RESERVED = {
    "con_spec_version",
    "con_spec_minor",
    "sections",
    "pbc",
    "lattice_vectors",
    "units",
    "section_arity",
}


def read_readcon_con(filename, index=-1, **kwargs):
    """Yield Atoms for a CON file. ``index`` is an int, slice, or ASE string."""
    yield from _read(filename, index)


def read_readcon_convel(filename, index=-1, **kwargs):
    """Yield Atoms for a convel file, including velocities."""
    yield from _read(filename, index)


def write_readcon_con(filename, images, append=False, **kwargs):
    """Write Atoms as CON geometry. Velocities are left out of the file."""
    _write(filename, images, velocities=False, append=append)


def write_readcon_convel(filename, images, append=False, **kwargs):
    """Write Atoms as convel, including velocities."""
    _write(filename, images, velocities=True, append=append)


def _read(filename, index) -> Iterator[Atoms]:
    path = os.fspath(filename)
    selection = _as_slice(index)
    step = 1 if selection.step is None else selection.step
    if step == 0:
        raise ValueError("slice step cannot be zero")
    needs_length = step < 0 or _negative(selection.start) or _negative(selection.stop)
    if needs_length:
        start, stop, step = selection.indices(readcon.count_frames(path))
        traj = readcon.ConTrajectory(path, write_index=False)
        for frame_index in range(start, stop, step):
            yield _frame_to_atoms(traj[frame_index])
        return
    start = 0 if selection.start is None else selection.start
    stop = selection.stop
    if start == 0 and stop is None and step == 1:
        bulk = _read_bulk(path)
        if bulk is not None:
            yield from bulk
            return
    frames = readcon.iter_con(path, stream=True)
    if start:
        frames.skip(start)
    cursor = start
    while stop is None or cursor < stop:
        frame = next(frames, None)
        if frame is None:
            break
        yield _frame_to_atoms(frame)
        gap = step - 1
        if gap:
            skipped = frames.skip(gap)
            cursor += 1 + skipped
            if skipped < gap:
                break
        else:
            cursor += 1


def _write(filename, images, velocities: bool, append: bool) -> None:
    path = os.fspath(filename)
    if isinstance(images, Atoms):
        images = [images]
    if images and not (append or velocities or _custom_atom_ids(images)):
        metadata = _batch_metadata(images)
        batch = None if metadata is None else _batch_geometry(images)
        if batch is not None:
            positions, masses, cell, symbol = batch
            readcon.write_coords(
                path, positions, masses, cell, symbol=symbol, metadata=metadata
            )
            return
    frames = []
    if append and os.path.isfile(path) and os.path.getsize(path):
        frames.extend(readcon.iter_con(path, stream=True))
    frames.extend(_atoms_to_frame(atoms, velocities) for atoms in images)
    readcon.write_con(path, frames)


def _custom_atom_ids(images) -> bool:
    """True when column 5 is present and is not the fallback 0..n-1."""
    for atoms in images:
        if "atom_id" not in atoms.arrays:
            continue
        ids = np.asarray(atoms.arrays["atom_id"]).reshape(-1)
        if ids.shape != (len(atoms),) or not np.array_equal(ids, np.arange(len(atoms))):
            return True
    return False


def _read_bulk(path: str):
    """Build every frame from readcon's coordinate arrays.

    Returns None when a frame carries velocities, forces, a per-axis
    constraint, or units other than ASE's. Those need the frame objects.
    So does a readcon whose ``read_coords`` returns no metadata. Element
    order, column 5 and line 2 are read per frame: a later frame may store
    oxygen before carbon, and it has its own energy.
    """
    probe = next(readcon.iter_con(path, stream=True), None)
    if probe is None or _needs_slow_frame(probe):
        return None
    data = readcon.read_coords(path)
    if data.get("has_section") or data.get("partial_fixed"):
        return None
    if "metadata" not in data:
        return None
    metadata = data["metadata"] or [{}] * int(data["n_frames"])
    if not all(_ase_units(meta.get("units")) for meta in metadata):
        return None
    if "atom_ids" not in data or "fixed" not in data or not data.get("species"):
        return None
    positions = np.asarray(data["positions"])
    masses = np.asarray(data["masses"])
    cell = np.asarray(data["cell"])
    atom_ids = np.asarray(data["atom_ids"])
    if atom_ids.size == 0 or atom_ids.max() <= np.iinfo(np.int64).max:
        # ASE's extended XYZ writer has no unsigned columns.
        atom_ids = atom_ids.astype(np.int64)
    fixed = np.asarray(data["fixed"])
    n_frames = int(data["n_frames"])
    n_atoms = int(data["n_atoms"])
    species = data["species"]
    if atom_ids.shape != (n_frames, n_atoms) or fixed.shape != (n_frames, n_atoms):
        return None
    if len(species) == 1:
        numbers = _numbers_from_runs(species[0])
        if numbers is None or numbers.shape != (n_atoms,):
            return None
        numbers_per_frame = None
    elif len(species) == n_frames:
        numbers_per_frame = []
        for runs in species:
            row = _numbers_from_runs(runs)
            if row is None or row.shape != (n_atoms,):
                return None
            numbers_per_frame.append(row)
        numbers = None
    else:
        return None
    started = time.perf_counter()
    same_cell = n_frames == 0 or bool(np.all(cell == cell[0]))
    cell_matrix = cellpar_to_cell(cell[0]) if same_cell and n_frames else None
    same_mass = n_frames == 0 or bool(np.all(masses == masses[0]))
    mass_row = np.ascontiguousarray(masses[0]) if same_mass and n_frames else None
    images = []
    for index in range(n_frames):
        meta = metadata[index]
        vectors = meta.get("lattice_vectors")
        held = np.flatnonzero(fixed[index] == 7)
        frame_numbers = numbers if numbers is not None else numbers_per_frame[index]
        atoms = Atoms(
            numbers=np.array(frame_numbers, dtype=int, copy=True),
            positions=positions[index],
            cell=_cell_matrix(cell[index], cell_matrix, vectors),
            # CON-cell.3: a missing key is periodic in all three directions.
            pbc=meta.get("pbc", True),
            masses=mass_row if mass_row is not None else masses[index],
            constraint=FixAtoms(indices=held) if held.size else None,
        )
        atoms.set_array("atom_id", np.array(atom_ids[index], copy=True))
        for key, value in meta.items():
            # The energy goes to the calculator, see _frame_to_atoms.
            if key not in _RESERVED and key != "energy":
                atoms.info[key] = value
        if meta.get("energy") is not None:
            atoms.calc = SinglePointCalculator(atoms, energy=meta["energy"])
        images.append(atoms)
    last_split["parse_s"] = float(data["parse_s"])
    last_split["atoms_s"] = time.perf_counter() - started
    return images


def _ase_units(units) -> bool:
    """True when the numbers of the file are Angstrom, eV and amu."""
    units = units or {}
    return all(
        str(units.get(quantity, unit)).lower() == unit
        for quantity, unit in (
            ("length", "angstrom"),
            ("energy", "ev"),
            ("mass", "amu"),
        )
    )


def _cell_matrix(cellpar, shared, vectors):
    """The stored vectors, which keep the orientation, or lengths and angles."""
    if vectors is not None:
        return vectors
    return cellpar_to_cell(cellpar) if shared is None else shared


def _numbers_from_runs(runs):
    """Atomic numbers for one frame's `(symbol, count)` runs, or None."""
    if not runs:
        return np.zeros(0, dtype=int)
    parts = []
    for symbol, count in runs:
        try:
            number = atomic_numbers[symbol]
        except KeyError:
            return None
        parts.append(np.full(int(count), number, dtype=int))
    if not parts:
        return np.zeros(0, dtype=int)
    return np.concatenate(parts)


def _needs_slow_frame(frame) -> bool:
    if frame.has_velocities:
        return True
    for atom in frame.atoms:
        if any(atom.fixed) and not all(atom.fixed):
            return True
    return False


def _batch_metadata(images):
    """Line 2 of every image, or None when ``write_coords`` would lose data."""
    if "metadata" not in (readcon.write_coords.__text_signature__ or ""):
        return None
    metadata = []
    cell, vectors = None, None
    for atoms in images:
        if any(_holds_atoms(constraint) for constraint in atoms.constraints):
            return None
        results = _stored_results(atoms)
        # from_ase warns about an energy that is not finite.
        if (
            results is None
            or "forces" in results
            or not np.isfinite(results.get("energy", 0.0))
        ):
            return None
        if cell is None or not np.array_equal(atoms.cell.array, cell):
            cell = atoms.cell.array.copy()
            vectors = _oriented_vectors(atoms.cell)
        meta = {"pbc": [bool(flag) for flag in atoms.pbc]}
        if vectors is not None:
            meta["lattice_vectors"] = vectors
        if "energy" in results:
            meta["energy"] = results["energy"]
        _add_info(meta, atoms)
        metadata.append(meta)
    return metadata


def _holds_atoms(constraint) -> bool:
    if isinstance(constraint, FixCartesian):
        return True
    return np.asarray(getattr(constraint, "index", [])).size != 0


def _oriented_vectors(cell):
    """The cell vectors when lengths and angles do not give them back."""
    if cell.rank < 3 or np.array_equal(cellpar_to_cell(cell.cellpar()), cell.array):
        return None
    return cell.array.tolist()


def _stored_results(atoms):
    """Energy and forces the calculator has for these positions, no calculation.

    None when the calculator can not say what it has. ``from_ase`` then asks
    it for the values, and only the calculator decides what that starts.
    """
    calc = atoms.calc
    if calc is None:
        return {}
    if not hasattr(calc, "get_property") or not hasattr(calc, "calculation_required"):
        return None
    results = {}
    for name in ("energy", "forces"):
        # A plain get_property drops the results of a calculator whose atoms
        # have moved. Ask first, so a write leaves the calculator as it was.
        if calc.calculation_required(atoms, [name]):
            continue
        try:
            value = calc.get_property(name, atoms, allow_calculation=False)
        except PropertyNotImplementedError:
            continue
        if value is not None:
            value = np.asarray(value)
            results[name] = float(value.item()) if name == "energy" else value
    return results


def _add_info(meta: dict, atoms: Atoms) -> None:
    """Add ``atoms.info`` to the line-2 keys. A key that is there stays."""
    # The caller may keep the energy in info as well. When the calculator has
    # an energy for other positions, the one in info is as old.
    stale = "energy" in (getattr(atoms.calc, "results", None) or {})
    for key, value in atoms.info.items():
        if key in _RESERVED or key in meta or (key == "energy" and stale):
            continue
        plain = _plain(value)
        if plain is not _SKIP:
            meta[key] = plain


def _batch_geometry(images):
    """Contiguous positions, masses and cell when one write_coords call is enough."""
    numbers = np.ascontiguousarray(images[0].numbers)
    if numbers.size == 0 or len(set(numbers.tolist())) != 1:
        return None
    symbol = images[0].get_chemical_symbols()[0]
    masses = np.ascontiguousarray(images[0].get_masses(), dtype=np.float64)
    if not np.all(masses == masses[0]):
        return None
    n_frames = len(images)
    n_atoms = numbers.size
    positions = np.empty((n_frames, n_atoms, 3), dtype=np.float64)
    cell = np.empty((n_frames, 6), dtype=np.float64)
    cell_ref = np.ascontiguousarray(images[0].cell.array)
    same_cell = True
    for index, atoms in enumerate(images):
        if atoms.numbers.shape != numbers.shape or not np.array_equal(
            atoms.numbers, numbers
        ):
            return None
        if not np.array_equal(atoms.get_masses(), masses):
            return None
        positions[index] = atoms.positions
        if same_cell and not np.array_equal(atoms.cell.array, cell_ref):
            same_cell = False
    if same_cell:
        row = np.empty(6, dtype=np.float64)
        row[:3] = images[0].cell.lengths()
        row[3:] = images[0].cell.angles()
        cell[:] = row
    else:
        for index, atoms in enumerate(images):
            cell[index, :3] = atoms.cell.lengths()
            cell[index, 3:] = atoms.cell.angles()
    mass = np.ascontiguousarray(np.broadcast_to(masses, (n_frames, n_atoms)))
    return positions, mass, cell, symbol


def _frame_to_atoms(frame) -> Atoms:
    atoms = frame.to_ase()
    info = atoms.info
    # to_ase() gives the energy to the calculator and to info. ASE's extended
    # XYZ writer refuses a result that is in both.
    info.pop("energy", None)
    for key, value in dict(frame.metadata).items():
        if key not in info and key != "energy":
            info[key] = value
    return atoms


def _atoms_to_frame(atoms: Atoms, velocities: bool):
    source = atoms
    results = _stored_results(atoms)
    # A copy has no calculator.
    atoms = atoms.copy()
    # Column 5 is arrays["atom_id"]. A missing array is 0..n-1, not ASE tags.
    if "atom_id" not in atoms.arrays:
        atoms.set_array("atom_id", np.arange(len(atoms), dtype=np.uint64))
    if results is None:
        atoms.calc = source.calc
    elif results:
        atoms.calc = SinglePointCalculator(atoms, **results)
    frame = readcon.ConFrame.from_ase(atoms)
    if not velocities:
        for atom in frame.atoms:
            atom.vx = None
            atom.vy = None
            atom.vz = None
    meta = dict(frame.metadata)
    _add_info(meta, source)
    frame.metadata = meta
    return frame


class _Skip:
    pass


_SKIP = _Skip()


def _plain(value):
    if isinstance(value, np.generic):
        value = value.item()
    if value is None or isinstance(value, (str, bool, int, float)):
        if isinstance(value, float) and not np.isfinite(value):
            return _SKIP
        return value
    if isinstance(value, np.ndarray):
        return _plain(value.tolist())
    if isinstance(value, (list, tuple)):
        items = []
        for item in value:
            plain = _plain(item)
            if plain is _SKIP:
                return _SKIP
            items.append(plain)
        return items
    if isinstance(value, dict):
        out = {}
        for key, item in value.items():
            plain = _plain(item)
            if plain is not _SKIP:
                out[str(key)] = plain
        return out
    return _SKIP


def _negative(value) -> bool:
    return value is not None and value < 0


def _as_slice(index) -> slice:
    if index is None or index == ":":
        return slice(None)
    if isinstance(index, str):
        from ase.utils import string2index

        return _as_slice(string2index(index))
    if isinstance(index, int):
        if index < 0:
            return slice(index, None)
        return slice(index, index + 1)
    if isinstance(index, slice):
        return index
    raise TypeError(f"unsupported index {index!r}")
