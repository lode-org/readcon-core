"""A path write replaces a file and goes through a link."""

import os
import sys

import numpy as np
import pytest

import readcon

pytestmark = pytest.mark.skipif(sys.platform == "win32", reason="symbolic links")


def frame():
    return readcon.ConFrame(
        cell=[10.0] * 3,
        angles=[90.0] * 3,
        atoms=[readcon.Atom(symbol="Cu", x=0.5, y=1.5, z=2.5, atom_id=0, mass=63.5)],
    )


def extxyz(path, n_atoms, n_threads):
    pos = np.full((1, n_atoms, 3), 0.5)
    data = {
        "positions": pos,
        "species": ["Cu"] * n_atoms,
        "cell": np.array([[10.0, 10.0, 10.0, 90.0, 90.0, 90.0]]),
        "arrays": {"species": ["Cu"] * n_atoms, "pos": pos},
    }
    readcon.write_extxyz(str(path), data, n_threads=n_threads)


WRITERS = {
    "frame.con": lambda path: frame().write_con(str(path)),
    "out.con.gz": lambda path: readcon.write_con(str(path), [frame()]),
    "out.con.zst": lambda path: readcon.write_con(str(path), [frame()]),
    "small.xyz": lambda path: extxyz(path, 4, 1),
    "wide.xyz": lambda path: extxyz(path, 100_000, 4),
}


@pytest.mark.parametrize("name", WRITERS)
def test_a_file_is_replaced_and_a_link_is_kept(tmp_path, name):
    write, path = WRITERS[name], tmp_path / name
    write(path)
    expect = path.read_bytes()
    assert expect

    path.write_bytes(b"old")
    with open(path, "rb") as reader:
        write(path)
        assert reader.read() == b"old"
    assert path.read_bytes() == expect

    link = tmp_path / ("link-" + name)
    link.symlink_to(path)
    path.write_bytes(b"old")
    inode = path.stat().st_ino
    write(link)
    assert link.is_symlink()
    assert (path.read_bytes(), path.stat().st_ino) == (expect, inode)
    assert sorted(os.listdir(tmp_path)) == sorted([name, link.name])
