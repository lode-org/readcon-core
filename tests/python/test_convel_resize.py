"""Resizing a parsed .convel keeps the velocities of the atoms that remain."""

import os
import struct

import readcon

RESOURCES = os.path.join(os.path.dirname(__file__), "..", "..", "resources", "test")


def _resource(fname):
    return os.path.join(RESOURCES, fname)


def _bits(vx, vy, vz):
    return struct.pack("<ddd", vx, vy, vz)


def _velocity(atom):
    return (atom.vx, atom.vy, atom.vz)


def _assert_same(atom, expect):
    assert _bits(*_velocity(atom)) == _bits(*expect)


def test_parsed_convel_resize_keeps_exact_velocities():
    frame = readcon.read_con(_resource("tiny_cuh2.convel"))[0]
    original = {atom.atom_id: _velocity(atom) for atom in frame.atoms}
    assert any(row != (0.0, 0.0, 0.0) for row in original.values())
    assert frame.has_velocities

    removed = frame.atoms.pop()
    assert removed.atom_id not in {atom.atom_id for atom in frame.atoms}
    for atom in frame.atoms:
        _assert_same(atom, original[atom.atom_id])

    donor = next(atom for atom in frame.atoms if atom.symbol == "H")
    new_id = max(atom.atom_id for atom in frame.atoms) + 1
    frame.atoms.append(
        readcon.Atom("H", 1.0, 2.0, 3.0, atom_id=new_id, mass=donor.mass)
    )
    by_id = {atom.atom_id: atom for atom in frame.atoms}
    assert set(by_id) == set(original) - {removed.atom_id} | {new_id}
    for atom_id, expect in original.items():
        if atom_id == removed.atom_id:
            continue
        _assert_same(by_id[atom_id], expect)
    # A new atom on a frame that already has velocities is the zero row.
    # `ConFrameBuilder.add_atom` stores that default, and the binding copies
    # it onto the atom.
    _assert_same(by_id[new_id], (0.0, 0.0, 0.0))
    assert frame.has_velocities

    del frame.atoms[0]
    by_id = {atom.atom_id: atom for atom in frame.atoms}
    assert new_id in by_id
    for atom_id, atom in by_id.items():
        if atom_id == new_id:
            _assert_same(atom, (0.0, 0.0, 0.0))
        else:
            _assert_same(atom, original[atom_id])
