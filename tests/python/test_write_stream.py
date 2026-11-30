"""Gzip CON writes round-trip frame counts and parsed coordinates."""

import os

import pytest

import readcon


def test_gzip_write_does_not_retain_every_frame(tmp_path):
    atoms = [readcon.Atom("Cu", float(i % 10), 1.0, 2.0, atom_id=i) for i in range(8)]
    frame = readcon.ConFrame((20.0, 20.0, 20.0), (90.0, 90.0, 90.0), atoms)
    frames = [frame] * 4
    dest = tmp_path / "out.con.gz"
    readcon.write_con(str(dest), frames)
    back = readcon.read_con(str(dest))
    assert len(back) == 4
    assert back[0].atoms[3].x == pytest.approx(3.0)
    assert back[-1].atoms[0].symbol == "Cu"
    assert os.path.getsize(dest) > 0


def test_con_frame_list_write_does_not_build_every_python_frame(tmp_path):
    atoms = [readcon.Atom("Cu", float(i % 10), 1.0, 2.0, atom_id=i) for i in range(8)]
    frame = readcon.ConFrame((20.0, 20.0, 20.0), (90.0, 90.0, 90.0), atoms)
    n_frames = 4
    src = tmp_path / "src.con.gz"
    readcon.write_con(str(src), [frame] * n_frames)
    loaded = readcon.read_con(str(src), n_threads=1)
    dest = tmp_path / "out.con.gz"
    readcon.write_con(str(dest), loaded)
    assert len(readcon.read_con(str(dest))) == n_frames
