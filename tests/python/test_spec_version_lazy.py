"""The selected major is written before atoms are materialised."""

import json
import warnings
from pathlib import Path

import pytest
import readcon

MAJOR4 = """\
seed
{"con_spec_version":4,"units":{"length":"angstrom","energy":"eV"}}
10 10 10
90 90 90
0 0
0 0 0
1
1
1.0
H
Coordinates of Component 1
0 0 0 0 0
"""

MAJOR4_FS = """\
seed
{"con_spec_version":4,"units":{"length":"angstrom","energy":"eV","time":"fs"},"sections":["velocities"]}
10 10 10
90 90 90
0 0
0 0 0
1
1
1.0
H
Coordinates of Component 1
0 0 0 0 0

H
Velocities of Component 1
0.1 0 0 0 0
"""


def _major(text: str) -> int:
    return json.loads(text.splitlines()[1])["con_spec_version"]


def test_spec_version_setter_before_atoms():
    frames = readcon.read_con_string(MAJOR4)
    frame = frames[0]
    assert frame.atoms_materialized is False
    assert frame.spec_version == 4
    frame.spec_version = 3
    assert frame.spec_version == 3
    assert frame.atoms_materialized is False
    assert _major(readcon.write_con_string([frame])) == 3
    assert frame.atoms_materialized is False
    assert _major(readcon.write_con_string(frames)) == 3


def test_spec_version_setter_before_atoms_with_legacy_time():
    frames = readcon.read_con_string(MAJOR4_FS)
    frame = frames[0]
    assert frame.atoms_materialized is False
    assert frame.has_velocities is True
    frame.spec_version = 3
    assert _major(readcon.write_con_string([frame])) == 3
    _ = frame.atoms
    assert _major(readcon.write_con_string([frame])) == 3


def test_spec_version_setter_after_atoms():
    frames = readcon.read_con_string(MAJOR4)
    frame = frames[0]
    _ = frame.atoms
    assert frame.atoms_materialized is True
    frame.spec_version = 3
    assert _major(readcon.write_con_string([frame])) == 3


MAJOR2 = MAJOR4.replace(
    '{"con_spec_version":4,"units":{"length":"angstrom","energy":"eV"}}',
    '{"con_spec_version":2}',
)


def _writers(tmp_path):
    path = tmp_path / "out.con"

    def to_file(frames, **kwargs):
        readcon.write_con(str(path), frames, **kwargs)
        return path.read_text()

    def alone(frames):
        frames[0].write_con(str(path))
        return path.read_text()

    return {
        "file": to_file,
        "generator": lambda frames: to_file(frame for frame in frames),
        "append": lambda frames: to_file(frames, append=True),
        "rewrite": lambda frames: to_file(frames, rewrite=True),
        "string": readcon.write_con_string,
        "string generator": lambda frames: readcon.write_con_string(iter(frames)),
        "one frame": alone,
    }


@pytest.mark.parametrize("stored", [True, False])
@pytest.mark.parametrize("touched", [True, False])
@pytest.mark.parametrize("writer", list(_writers(Path())))
def test_a_version_that_is_not_written_warns(tmp_path, writer, touched, stored):
    write = _writers(tmp_path)[writer]
    frames = readcon.read_con_string(MAJOR4)
    frame = frames[0]
    if touched:
        _ = frame.atoms
    frame.spec_version = 2
    with pytest.warns(
        UserWarning, match="spec_version = 2 is written as version 4"
    ) as seen:
        text = write(frames if stored else [frame])
    assert len(seen) == 1
    assert seen[0].filename == __file__
    assert _major(text) == 4
    frame.spec_version = 3
    with warnings.catch_warnings():
        warnings.simplefilter("error")
        (tmp_path / "out.con").unlink(missing_ok=True)
        assert _major(write(frames if stored else [frame])) == 3


@pytest.mark.parametrize("writer", list(_writers(Path())))
def test_a_frame_read_from_an_older_file_does_not_warn(tmp_path, writer):
    frames = readcon.read_con_string(MAJOR2)
    assert frames[0].spec_version == 2
    with warnings.catch_warnings():
        warnings.simplefilter("error")
        assert _major(_writers(tmp_path)[writer](frames)) == 4


def test_a_warning_as_an_error_leaves_the_file_alone(tmp_path):
    path = tmp_path / "kept.con"
    path.write_text("kept")
    frame = readcon.read_con_string(MAJOR4)[0]
    frame.spec_version = 2
    with warnings.catch_warnings():
        warnings.simplefilter("error")
        with pytest.raises(UserWarning):
            readcon.write_con(str(path), [frame])
    assert path.read_text() == "kept"


def test_a_generator_keeps_every_frame(tmp_path):
    frames = [readcon.read_con_string(MAJOR4)[0] for _ in range(3)]
    for frame in frames:
        _ = frame.atoms
    for name in ("all.con", "all.con.gz"):
        path = tmp_path / name
        readcon.write_con(str(path), (frame for frame in frames))
        assert len(readcon.read_con(str(path))) == 3


@pytest.mark.parametrize("read, chosen", [(MAJOR4, 3), (MAJOR4.replace(":4", ":3"), 4)])
@pytest.mark.parametrize("writer", list(_writers(Path())))
def test_a_version_set_on_a_read_result_is_written(tmp_path, writer, read, chosen):
    frames = readcon.read_con_string(read + read)
    frames[0].spec_version = chosen
    text = _writers(tmp_path)[writer](frames)
    assert _major(text) == chosen
    if writer != "one frame":
        kept = readcon.read_con_string(text)[1].spec_version
        assert kept == readcon.read_con_string(read)[0].spec_version


def test_a_string_of_some_frames_warns_about_those_alone():
    frames = readcon.read_con_string(MAJOR4 + MAJOR4)
    frames[0].spec_version = 2
    for source in (frames, list(frames)):
        with warnings.catch_warnings():
            warnings.simplefilter("error")
            readcon.write_con_string(source, start=1)
            readcon.write_con_string(source, stop=0)
        with pytest.warns(UserWarning, match="written as version 4"):
            readcon.write_con_string(source, stop=1)
