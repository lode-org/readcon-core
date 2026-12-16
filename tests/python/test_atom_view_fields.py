"""One field read must not rebuild the whole atom, and a setter must show up."""

from __future__ import annotations

import os

import pytest

import readcon

RESOURCES = os.path.join(os.path.dirname(__file__), "..", "..", "resources", "test")
TINY = os.path.join(RESOURCES, "tiny_cuh2.con")

# Distinct from the constructor so each setter is visible on its own.
SETTERS = (
    ("symbol", "He"),
    ("x", 9.5),
    ("y", 8.5),
    ("z", 7.5),
    ("fixed", [True, False, True]),
    ("atom_id", 42),
    ("mass", 4.25),
    ("vx", 1.25),
    ("vy", 2.25),
    ("vz", 3.25),
    ("fx", -1.25),
    ("fy", -2.25),
    ("fz", -3.25),
    ("energy", 5.5),
    ("charge", 0.125),
    ("spin", 0.375),
    ("mx", 1.125),
    ("my", 1.25),
    ("mz", 1.375),
    ("dx", 2.125),
    ("dy", 2.25),
    ("dz", 2.375),
    ("sx", 0.125),
    ("sy", 0.25),
    ("sz", 0.375),
)


def _full_atom():
    return readcon.Atom(
        "H",
        1.0,
        2.0,
        3.0,
        fixed=[False, False, False],
        atom_id=7,
        mass=1.0,
        vx=0.1,
        vy=0.2,
        vz=0.3,
        fx=0.4,
        fy=0.5,
        fz=0.6,
        energy=0.7,
        charge=0.8,
        spin=0.9,
        mx=1.1,
        my=1.2,
        mz=1.3,
        dx=1.4,
        dy=1.5,
        dz=1.6,
        sx=0.01,
        sy=0.02,
        sz=0.03,
    )


def _frame():
    # One atom, so a symbol change cannot move the edited atom to another index.
    return readcon.ConFrame(
        cell=[10.0, 10.0, 10.0],
        angles=[90.0, 90.0, 90.0],
        atoms=[_full_atom()],
    )


def _same(got, want) -> None:
    if isinstance(want, float):
        assert got == pytest.approx(want)
        return
    if isinstance(want, list) and want and isinstance(want[0], bool):
        assert list(got) == want
        return
    assert got == want


def _others_unchanged(frame, name: str) -> None:
    """Fields this setter does not own stay put."""
    if name not in {"x", "y", "z"}:
        assert frame[0].x == pytest.approx(1.0)
        assert frame[0].y == pytest.approx(2.0)
        assert frame[0].z == pytest.approx(3.0)
    if name != "symbol":
        assert frame[0].symbol == "H"
    if name != "mass":
        assert frame[0].mass == pytest.approx(1.0)
    if name != "fixed":
        assert list(frame[0].fixed) == [False, False, False]
    if name != "atom_id":
        assert frame[0].atom_id == 7


# A second value, written through the atom, must replace the view's value.
# Reading the column from construction, or the view's own previous store,
# fails this table.
ROUNDTRIP = (
    ("symbol", "He", "Li"),
    ("x", 9.5, 4.5),
    ("y", 8.5, 3.5),
    ("z", 7.5, 2.5),
    ("fixed", [True, False, True], [False, True, False]),
    ("atom_id", 42, 99),
    ("mass", 4.25, 6.5),
    ("vx", 1.25, 4.5),
    ("vy", 2.25, 5.5),
    ("vz", 3.25, 6.5),
    ("fx", -1.25, -4.5),
    ("fy", -2.25, -5.5),
    ("fz", -3.25, -6.5),
    ("energy", 5.5, 8.5),
    ("charge", 0.125, 0.625),
    ("spin", 0.375, 0.875),
    ("mx", 1.125, 3.125),
    ("my", 1.25, 3.25),
    ("mz", 1.375, 3.375),
    ("dx", 2.125, 4.125),
    ("dy", 2.25, 4.25),
    ("dz", 2.375, 4.375),
    ("sx", 0.125, 0.625),
    ("sy", 0.25, 0.75),
    ("sz", 0.375, 0.875),
)


@pytest.mark.parametrize("name,via_view,via_atom", ROUNDTRIP)
def test_each_field_roundtrips_through_atom_and_view(
    name: str, via_view, via_atom
) -> None:
    frame = _frame()
    view = frame[0]
    atom = frame.atoms[0]
    setattr(view, name, via_view)
    _same(getattr(view, name), via_view)
    _same(getattr(atom, name), via_view)
    setattr(atom, name, via_atom)
    _same(getattr(atom, name), via_atom)
    _same(getattr(view, name), via_atom)


@pytest.mark.parametrize("name,value", SETTERS)
def test_view_setter_is_visible_on_every_accessor(name: str, value) -> None:
    frame = _frame()
    setattr(frame[0], name, value)
    _same(getattr(frame[0], name), value)
    _same(getattr(frame.atoms[0], name), value)
    _same(getattr(list(frame)[0], name), value)
    _others_unchanged(frame, name)
    if name == "x":
        assert float(frame.xyz[0, 0]) == pytest.approx(value)
    elif name == "y":
        assert float(frame.xyz[0, 1]) == pytest.approx(value)
    elif name == "z":
        assert float(frame.xyz[0, 2]) == pytest.approx(value)


@pytest.mark.parametrize("name,value", SETTERS)
def test_atom_setter_is_visible_on_the_view(name: str, value) -> None:
    frame = _frame()
    setattr(frame.atoms[0], name, value)
    _same(getattr(frame[0], name), value)
    _same(getattr(frame.atoms[0], name), value)
    _same(getattr(list(frame)[0], name), value)
    _others_unchanged(frame, name)
    if name == "x":
        assert float(frame.xyz[0, 0]) == pytest.approx(value)
    elif name == "y":
        assert float(frame.xyz[0, 1]) == pytest.approx(value)
    elif name == "z":
        assert float(frame.xyz[0, 2]) == pytest.approx(value)


def test_an_edit_leaves_the_other_atom_alone() -> None:
    other = readcon.Atom(
        "He",
        4.0,
        5.0,
        6.0,
        atom_id=8,
        mass=4.0,
        vx=0.5,
        vy=0.6,
        vz=0.7,
    )
    frame = readcon.ConFrame(
        cell=[10.0, 10.0, 10.0],
        angles=[90.0, 90.0, 90.0],
        atoms=[_full_atom(), other],
    )
    frame[0].x = 9.5
    frame.atoms[0].vx = 1.25
    assert frame[1].symbol == "He"
    assert frame[1].x == pytest.approx(4.0)
    assert frame.atoms[1].x == pytest.approx(4.0)
    assert frame[1].vx == pytest.approx(0.5)
    assert frame.atoms[1].vy == pytest.approx(0.6)
    assert frame[1].vz == pytest.approx(0.7)
    assert frame[0].x == pytest.approx(9.5)
    assert frame.atoms[0].vx == pytest.approx(1.25)
    assert frame[0].vx == pytest.approx(1.25)


def test_parsed_xyz_store_is_visible_on_the_view_and_the_atom() -> None:
    frame = readcon.read_first_frame(TINY)
    original = float(frame.xyz[1, 0])
    frame.xyz[0, 0] = 12.5
    assert frame[0].x == pytest.approx(12.5)
    assert frame.atoms[0].x == pytest.approx(12.5)
    assert float(frame.xyz[0, 0]) == pytest.approx(12.5)
    assert frame[1].x == pytest.approx(original)
    frame.atoms[0].y = 3.25
    assert frame[0].y == pytest.approx(3.25)
    assert float(frame.xyz[0, 1]) == pytest.approx(3.25)
    frame[0].z = 6.75
    assert frame.atoms[0].z == pytest.approx(6.75)
    assert float(frame.xyz[0, 2]) == pytest.approx(6.75)


def test_view_field_reads_build_at_most_one_snapshot() -> None:
    counter = getattr(readcon, "_atom_view_snapshot_count", None)
    assert counter is not None, "atom view snapshot counter is missing"
    frame = _frame()
    views = [frame[index] for index in range(len(frame))]
    names = ("x", "y", "z", "symbol", "mass", "fixed")
    before = counter()
    reads = 0
    for _ in range(4):
        for view in views:
            for name in names:
                getattr(view, name)
                reads += 1
        for view in frame:
            getattr(view, "symbol")
            getattr(view, "x")
            reads += 2
    delta = counter() - before
    assert reads > 1
    assert delta <= 1
