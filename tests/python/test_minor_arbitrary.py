"""Arbitrary-size con_spec_minor acceptance, regression, and BASE-oracle parity tests."""

from __future__ import annotations

import json
import math
import subprocess
import sys
import tomllib
from pathlib import Path

import pytest

import readcon

REPO_ROOT = Path(__file__).resolve().parents[2]
BASE_ORACLE_PATH = REPO_ROOT / "tests" / "fixtures" / "base_oracle_9aff911e.json"
TWO_POW_64 = 2**64
TWO_POW_64_PLUS_1 = 2**64 + 1
FORTY_DIGITS = 10**39 + 7
THREE_HUNDRED_DIGITS = 10**299 + 7
FOUR_HUNDRED_DIGITS = 10**399 + 7
_F64_MAX_INT = (2**53 - 1) * 2**971
F64_MAX_PLUS_1 = _F64_MAX_INT + 1
F64_MAX_LAST_FINITE = _F64_MAX_INT + 2**970 - 1
F64_MAX_OVERFLOW = _F64_MAX_INT + 2**970


def _d14_minor_2pow64_text() -> str:
    return (
        "gen\n"
        f'{{"con_spec_version":3,"con_spec_minor":{TWO_POW_64},"units":{{"length":"angstrom","energy":"eV"}}}}\n'
        "10.0 10.0 10.0\n"
        "90.0 90.0 90.0\n"
        "\n"
        "\n"
        "1\n"
        "2\n"
        "1.0\n"
        "H\n"
        "Coordinates of Component 1\n"
        "0.0 0.0 0.0 0 0\n"
        "1.0 1.0 1.0 0 1\n"
    )


def _v2_minor_2pow64_text() -> str:
    return (
        "corpus31 version 2 con_spec_minor 2^64\n"
        f'{{"con_spec_version":2,"con_spec_minor":{TWO_POW_64}}}\n'
        "10.0 10.0 10.0\n"
        "90.0 90.0 90.0\n"
        "0 0\n"
        "0 0 0\n"
        "1\n"
        "2\n"
        "195.084\n"
        "Pt\n"
        "Coordinates of Component 1\n"
        "0.0 0.0 0.0 0 0\n"
        "2.5 2.5 0.0 0 1\n"
    )


def _v3_text(minor: int) -> str:
    return (
        "gen\n"
        f'{{"con_spec_version":3,"con_spec_minor":{minor},"units":{{"length":"angstrom","energy":"eV"}}}}\n'
        "10.0 10.0 10.0\n"
        "90.0 90.0 90.0\n"
        "0 0\n"
        "0 0 0\n"
        "1\n"
        "1\n"
        "1.0\n"
        "H\n"
        "Coordinates of Component 1\n"
        "0.0 0.0 0.0 0 0\n"
    )


def _json_value_eq(a, b) -> bool:
    if type(a) is not type(b):
        return False
    if isinstance(a, float):
        if a == 0.0 and b == 0.0:
            return math.copysign(1.0, a) == math.copysign(1.0, b)
        return a == b
    if isinstance(a, list):
        return len(a) == len(b) and all(_json_value_eq(x, y) for x, y in zip(a, b))
    if isinstance(a, dict):
        return a.keys() == b.keys() and all(_json_value_eq(a[k], b[k]) for k in a)
    return a == b


@pytest.mark.parametrize(
    ("name", "text", "expected_major", "expected_minor", "expected_atoms"),
    [
        ("d14_minor_2pow64.con", _d14_minor_2pow64_text(), 3, TWO_POW_64, 2),
        ("v2_minor_2pow64.con", _v2_minor_2pow64_text(), 2, TWO_POW_64, 2),
        (
            "minor_2pow64_plus_1.con",
            _v3_text(TWO_POW_64_PLUS_1),
            3,
            TWO_POW_64_PLUS_1,
            1,
        ),
        ("minor_40_digits.con", _v3_text(FORTY_DIGITS), 3, FORTY_DIGITS, 1),
        (
            "minor_300_digits.con",
            _v3_text(THREE_HUNDRED_DIGITS),
            3,
            THREE_HUNDRED_DIGITS,
            1,
        ),
    ],
)
def test_every_python_read_path_rejects_a_minor_above_u64(
    tmp_path, name, text, expected_major, expected_minor, expected_atoms
):
    """A minor above u64 is rejected on every read and on frame construction."""
    path = tmp_path / name
    path.write_text(text, encoding="utf-8")
    p = str(path)
    fit = "fits in an unsigned 64-bit integer"
    _ = (expected_major, expected_atoms)

    def reject(opener):
        with pytest.raises(readcon.InvalidMetadataJson) as exc:
            opener()
        assert exc.value.line == 2, name
        assert fit in str(exc.value), name

    for threads in (1, 4):
        reject(lambda threads=threads: readcon.read_con(p, n_threads=threads))
    reject(lambda: readcon.read_all_frames(p))
    reject(lambda: readcon.read_con_string(text))
    reject(lambda: readcon.read_first_frame(p))

    with pytest.raises(ValueError, match=fit):
        readcon.ConFrame(
            [10.0, 10.0, 10.0],
            [90.0, 90.0, 90.0],
            [readcon.Atom("H", 0.0, 0.0, 0.0, [False, False, False], 0, 1.0)],
            metadata={
                "con_spec_minor": expected_minor,
                "units": {"length": "angstrom", "energy": "eV"},
            },
        )

    manual = readcon.ConFrame(
        [10.0, 10.0, 10.0],
        [90.0, 90.0, 90.0],
        [readcon.Atom("H", 0.0, 0.0, 0.0, [False, False, False], 0, 1.0)],
        metadata={"units": {"length": "angstrom", "energy": "eV"}},
    )
    with pytest.raises(ValueError, match=fit):
        manual.set_metadata_json(
            json.dumps(
                {
                    "con_spec_version": 3,
                    "con_spec_minor": expected_minor,
                    "units": {"length": "angstrom", "energy": "eV"},
                }
            )
        )


def test_over_f64_max_minor_400_digits_rejected_like_base():
    with pytest.raises(
        readcon.InvalidMetadataJson,
        match="number out of range at line 1 column 439",
    ):
        readcon.read_con_string(_v3_text(FOUR_HUNDRED_DIGITS))

    with pytest.raises((OverflowError, ValueError)):
        readcon.ConFrame(
            [10.0, 10.0, 10.0],
            [90.0, 90.0, 90.0],
            [readcon.Atom("H", 0.0, 0.0, 0.0, [False, False, False], 0, 1.0)],
            metadata={
                "con_spec_minor": FOUR_HUNDRED_DIGITS,
                "units": {"length": "angstrom", "energy": "eV"},
            },
        )


def test_arbitrary_minor_ase_velocity_honors_units_time(tmp_path):
    pytest.importorskip("ase")
    template = (
        "gen\n"
        '{{"con_spec_version":{major},"con_spec_minor":{minor},"units":{{"length":"angstrom","energy":"eV","time":"fs"}},"sections":["velocities"]}}\n'
        "10.0 10.0 10.0\n"
        "90.0 90.0 90.0\n"
        "\n"
        "\n"
        "1\n"
        "1\n"
        "1.0\n"
        "H\n"
        "Coordinates of Component 1\n"
        "0.0 0.0 0.0 0 0\n"
        "\n"
        "H\n"
        "Velocities of Component 1\n"
        "1.0 0.0 0.0 0 0\n"
    )
    path_v4 = tmp_path / "vel_40_digits_v4.convel"
    path_v4.write_text(template.format(major=4, minor=FORTY_DIGITS), encoding="utf-8")
    with pytest.raises(readcon.InvalidMetadataJson) as exc:
        readcon.read_con_as_ase(str(path_v4))
    assert exc.value.line == 2

    path_v3 = tmp_path / "vel_40_digits_v3.convel"
    path_v3.write_text(template.format(major=3, minor=FORTY_DIGITS), encoding="utf-8")
    with pytest.raises(readcon.InvalidMetadataJson) as exc:
        readcon.read_con_as_ase(str(path_v3))
    assert exc.value.line == 2


@pytest.mark.parametrize(
    "bad_raw",
    [
        "-1",
        f"-{TWO_POW_64}",
        "-0",
        "+1",
        "01",
        "1.0",
        "1.5",
        f"{TWO_POW_64}.0",
        "1e0",
        "1e2",
        '"1"',
        f'"{TWO_POW_64}"',
    ],
)
def test_invalid_con_spec_minor_rejected_in_python(bad_raw):
    text = (
        "gen\n"
        f'{{"con_spec_version":3,"con_spec_minor":{bad_raw},"units":{{"length":"angstrom","energy":"eV"}}}}\n'
        "10.0 10.0 10.0\n"
        "90.0 90.0 90.0\n"
        "\n"
        "\n"
        "1\n"
        "1\n"
        "1.0\n"
        "H\n"
        "Coordinates of Component 1\n"
        "0.0 0.0 0.0 0 0\n"
    )
    with pytest.raises(readcon.InvalidMetadataJson):
        readcon.read_con_string(text)


def test_v4_blockers_and_duplicate_semantics_in_python():
    # 1. neb_band.con and neb_band_3.con write -1.2 (not -1.20) on borrow & materialized paths.
    for rel in (
        "resources/examples/neb_band.con",
        "bench/fidelity/fixtures/neb_band_3.con",
    ):
        frames = readcon.read_con(str(REPO_ROOT / rel))
        borrow_out = readcon.write_con_string(frames)
        assert '"energy":-1.2' in borrow_out
        assert "-1.20" not in borrow_out
        _ = frames[0].atoms
        mat_out = readcon.write_con_string(frames)
        assert '"energy":-1.2' in mat_out
        assert "-1.20" not in mat_out

    # 2. energy: -0 remains float(-0.0), not int(0).
    neg_zero_energy = (
        'gen\n{"con_spec_version":2,"energy":-0}\n10 10 10\n90 90 90\n\n\n'
        "1\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 0\n"
    )
    f = readcon.read_con_string(neg_zero_energy)[0]
    e = f.metadata["energy"]
    assert type(e) is float and e == 0.0 and math.copysign(1.0, e) < 0

    # 3. Repeated object keys are rejected (CON-line2.23).
    for line2 in (
        '{"con_spec_version":3,"con_spec_minor":-0,"con_spec_minor":0,"units":{"length":"angstrom","energy":"eV"}}',
        f'{{"con_spec_version":3,"con_spec_minor":-0,"con_spec_minor":{TWO_POW_64},"units":{{"length":"angstrom","energy":"eV"}}}}',
    ):
        txt = f"gen\n{line2}\n10 10 10\n90 90 90\n\n\n0\n\n\n"
        with pytest.raises(
            readcon.InvalidMetadataJson, match="duplicate con_spec_minor key"
        ):
            readcon.read_con_string(txt)
    for line2 in (
        '{"con_spec_version":-0,"con_spec_version":3,"units":{"length":"angstrom","energy":"eV"}}',
        '{"con_spec_version":2,"section_arity":{"widgets":-0,"widgets":2}}',
    ):
        txt = f"gen\n{line2}\n10 10 10\n90 90 90\n\n\n0\n\n\n"
        with pytest.raises(readcon.InvalidMetadataJson, match="repeats a name"):
            readcon.read_con_string(txt)

    # 4. Last-key -0, frame_index:-0, section_arity >= 2^64, and major overflow match BASE.
    #    con_spec_version -0 is major 0 (CON-line2.4, CON-line2.5).
    txt = 'gen\n{"con_spec_version":-0}\n10 10 10\n90 90 90\n\n\n0\n\n\n'
    with pytest.raises(readcon.UnsupportedVersion):
        readcon.read_con_string(txt)
    for line2 in (
        '{"con_spec_version":2,"sections":[],"validate":true,"frame_index":-0}',
        '{"con_spec_version":2,"section_arity":{"widgets":-0}}',
        f'{{"con_spec_version":2,"section_arity":{{"widgets":{TWO_POW_64}}}}}',
        f'{{"con_spec_version":3,"units":{{"length":"angstrom","energy":"eV"}},"section_arity":{{"velocities":{TWO_POW_64}}}}}',
        f'{{"con_spec_version":{TWO_POW_64}}}',
        '{"con_spec_version":3,"con_spec_minor":0,"con_spec_minor":-0,"units":{"length":"angstrom","energy":"eV"}}',
        f'{{"con_spec_version":3,"con_spec_minor":{TWO_POW_64},"con_spec_minor":-0,"units":{{"length":"angstrom","energy":"eV"}}}}',
    ):
        txt = f"gen\n{line2}\n10 10 10\n90 90 90\n\n\n0\n\n\n"
        with pytest.raises(readcon.InvalidMetadataJson) as exc_info:
            readcon.read_con_string(txt)
        if line2.count("con_spec_minor") > 1:
            assert "duplicate con_spec_minor key" in str(exc_info.value)

    # 5. Exact column positions preserved after serde-valid huge con_spec_minor;
    #    400-digit minor (> f64::MAX) surfaces BASE's own column 418 error.
    for line2, want_msg in (
        (
            f'{{"con_spec_minor":{TWO_POW_64},"energy":1e999,"con_spec_version":2}}',
            "number out of range at line 1 column 53",
        ),
        (
            f'{{"con_spec_minor":{FORTY_DIGITS},"energy":1e999,"con_spec_version":2}}',
            "number out of range at line 1 column 73",
        ),
        (
            f'{{"con_spec_minor":{THREE_HUNDRED_DIGITS},"energy":1e999,"con_spec_version":2}}',
            "number out of range at line 1 column 333",
        ),
        (
            f'{{"con_spec_minor":{FOUR_HUNDRED_DIGITS},"energy":1e999,"con_spec_version":2}}',
            "number out of range at line 1 column 418",
        ),
        (
            f'{{"con_spec_version":1{"0" * 398}7}}',
            "number out of range at line 1 column 420",
        ),
    ):
        txt = f"gen\n{line2}\n10 10 10\n90 90 90\n\n\n0\n\n\n"
        with pytest.raises(readcon.InvalidMetadataJson, match=want_msg):
            readcon.read_con_string(txt)


def test_python_v5_b1_b2_b3_b4_base_parity():
    atom = readcon.Atom("H", 0.0, 0.0, 0.0, [False, False, False], 0, 1.0)
    # B1: set_metadata_json keeps BASE's exact "invalid metadata JSON: ..." text for JSON errors
    # and "invalid metadata: ..." for schema errors.
    frame = readcon.ConFrame([10.0, 10.0, 10.0], [90.0, 90.0, 90.0], [atom])
    for bad_json in (
        '{"con_spec_version":2,"x":1e999}',
        '{"con_spec_version":2,"x":,}',
        "[1, 2, 3]",
        f'{{"con_spec_minor":{FOUR_HUNDRED_DIGITS},"con_spec_version":2}}',
    ):
        with pytest.raises(ValueError) as exc_info:
            frame.set_metadata_json(bad_json)
        msg = str(exc_info.value)
        assert msg.startswith("invalid metadata JSON: "), msg
        assert "line 2:" not in msg, msg

    with pytest.raises(ValueError) as exc_info:
        frame.set_metadata_json('{"pbc":"not-a-bool"}')
    assert str(exc_info.value).startswith("invalid metadata: "), str(exc_info.value)

    # B2: set_metadata_json does not trim, preserving exact line/column and rejecting Unicode WS.
    for bad, want_sub in (
        (
            '\n{"con_spec_version":2,"x":1e999}',
            "number out of range at line 2 column 31",
        ),
        ('\n\n{"con_spec_version":2,"x":,}', "expected value at line 3 column 27"),
        (
            '  {"con_spec_version":2,"x":1e999}',
            "number out of range at line 1 column 33",
        ),
        ('\u00a0{"con_spec_version":2}', "expected value at line 1 column 1"),
        ('{"con_spec_version":2}\u2028', "trailing characters at line 1 column 23"),
        ('{"con_spec_version":2}\u2003', "trailing characters at line 1 column 23"),
        ('\x0b{"con_spec_version":2}', "expected value at line 1 column 1"),
        (
            f'{{"con_spec_version":2,"con_spec_minor":{TWO_POW_64}}}\x0c',
            "trailing characters at line 1 column 61",
        ),
    ):
        with pytest.raises(ValueError) as exc_info:
            frame.set_metadata_json(bad)
        msg = str(exc_info.value)
        assert msg.startswith("invalid metadata JSON: "), msg
        assert want_sub in msg, f"{bad!r} -> {msg}"

    # B3: a repeated con_spec_minor is rejected.
    for line2 in (
        '{"con_spec_version":3,"con_spec_minor":0,"con_spec_minor":1,"units":{"length":"angstrom","energy":"eV"},"sections":["velocities"]}',
        '{"con_spec_version":3,"con_spec_minor":0,"con_spec_minor":2,"units":{"length":"angstrom","energy":"eV"},"sections":["velocities"]}',
        f'{{"con_spec_version":3,"con_spec_minor":{TWO_POW_64},"con_spec_minor":7,"units":{{"length":"angstrom","energy":"eV"}},"sections":["velocities"]}}',
        f'{{"con_spec_version":3,"con_spec_minor":{TWO_POW_64},"con_spec_minor":18446744073709551615,"units":{{"length":"angstrom","energy":"eV"}},"sections":["velocities"]}}',
        '{"con_spec_version":3,"con_spec_minor":1,"con_spec_minor":0,"units":{"length":"angstrom","energy":"eV"},"sections":["velocities"]}',
        '{"con_spec_version":3,"con_spec_minor":2,"con_spec_minor":0,"units":{"length":"angstrom","energy":"eV"},"sections":["velocities"]}',
    ):
        txt = (
            f"gen\n{line2}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\n"
            "Coordinates of Component 1\n0 0 0 0 0\n\n"
            "H\nVelocities of Component 1\n0.1 0 0 0 0\n"
        )
        with pytest.raises(
            readcon.InvalidMetadataJson, match="duplicate con_spec_minor key"
        ):
            readcon.read_con_string(txt)
    # CON-line2.10 says a missing minor is 0. A nested key does not
    # supply it.
    for line2 in (
        '{"con_spec_version":3,"x":{"con_spec_minor":1},"units":{"length":"angstrom","energy":"eV"},"sections":["velocities"]}',
        '{"con_spec_version":3,"x":{"con_spec_minor":1},"con_spec_minor":0,"units":{"length":"angstrom","energy":"eV"},"sections":["velocities"]}',
    ):
        txt = (
            f"gen\n{line2}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\n"
            "Coordinates of Component 1\n0 0 0 0 0\n\n"
            "H\nVelocities of Component 1\n0.1 0 0 0 0\n"
        )
        frames = readcon.read_con_string(txt)
        assert len(frames) == 1

    with pytest.raises(ValueError, match="duplicate con_spec_minor key") as exc_info:
        frame.set_metadata_json(
            '{"con_spec_version":3,"con_spec_minor":0,"con_spec_minor":1}'
        )
    set_msg = str(exc_info.value)
    assert set_msg.startswith("invalid metadata JSON: "), set_msg
    assert "line 2:" not in set_msg

    # B4: float minors >= 2^64 (1e20, 1e300, float(2**64)) stay floats like BASE.
    for fval in (1e20, 1e300, float(TWO_POW_64)):
        f = readcon.ConFrame(
            [10.0, 10.0, 10.0],
            [90.0, 90.0, 90.0],
            [atom],
            metadata={"con_spec_minor": fval},
        )
        written = readcon.write_con_string([f])
        parsed_line2 = json.loads(written.splitlines()[1])
        assert isinstance(parsed_line2["con_spec_minor"], float), written
        assert parsed_line2["con_spec_minor"] == fval, written
        with pytest.raises(readcon.InvalidMetadataJson):
            readcon.read_con_string(written)

    # int subclass with deceptive __str__ must use the true int value.
    # A true value above u64 is rejected. A fitting value is stored even
    # when __str__ returns a minor above u64.
    class DeceptiveInt(int):
        def __str__(self) -> str:
            return str(TWO_POW_64)

    with pytest.raises(ValueError, match="fits in an unsigned 64-bit integer"):
        readcon.ConFrame(
            [10.0, 10.0, 10.0],
            [90.0, 90.0, 90.0],
            [atom],
            metadata={"con_spec_minor": DeceptiveInt(TWO_POW_64_PLUS_1)},
        )

    fd = readcon.ConFrame(
        [10.0, 10.0, 10.0],
        [90.0, 90.0, 90.0],
        [atom],
        metadata={"con_spec_minor": DeceptiveInt(7)},
    )
    fd_out = readcon.write_con_string([fd])
    assert json.loads(fd_out.splitlines()[1])["con_spec_minor"] == 7


def test_dict_reserved_version_above_u64_matches_set_metadata_json():
    """A reserved integer above u64 is rejected from a metadata dict.

    ``con_spec_version`` used to be dropped, and the writer then stamped
    major 4. ``set_metadata_json`` already rejected that integer. The dict
    constructor raises the same ValueError and does not write the frame.
    """
    atom = readcon.Atom("H", 0.0, 0.0, 0.0, [False, False, False], 0, 1.0)
    for key in ("con_spec_version", "con_spec_minor", "con_spec_patch"):
        raw = '{"%s": %d}' % (key, TWO_POW_64)
        holder = readcon.ConFrame([10.0, 10.0, 10.0], [90.0, 90.0, 90.0], [atom])
        with pytest.raises(ValueError) as json_exc:
            holder.set_metadata_json(raw)
        with pytest.raises(ValueError) as dict_exc:
            readcon.ConFrame(
                [10.0, 10.0, 10.0],
                [90.0, 90.0, 90.0],
                [atom],
                metadata={key: TWO_POW_64},
            )
        assert str(dict_exc.value) == str(json_exc.value)
        assert key in str(dict_exc.value)
        assert "fits in an unsigned 64-bit integer" in str(dict_exc.value)

    kept = readcon.ConFrame(
        [10.0, 10.0, 10.0],
        [90.0, 90.0, 90.0],
        [atom],
        metadata={
            "units": {"length": "angstrom", "energy": "eV"},
            "con_spec_version": 4,
        },
    )
    written = readcon.write_con_string([kept])
    assert '"con_spec_version":4' in written.splitlines()[1]


def test_con_spec_patch_above_u64_is_not_written_then_read():
    """A reserved patch above u64 is rejected before a file is written.

    Constructing the frame used to succeed. Writing it and reading it
    back then failed.
    """
    atom = readcon.Atom("H", 0.0, 0.0, 0.0, [False, False, False], 0, 1.0)
    try:
        frame = readcon.ConFrame(
            [10.0, 10.0, 10.0],
            [90.0, 90.0, 90.0],
            [atom],
            metadata={
                "units": {"length": "angstrom", "energy": "eV"},
                "con_spec_patch": 2**64,
            },
        )
    except ValueError as err:
        message = str(err)
        assert "con_spec_patch" in message
        assert "fits in an unsigned 64-bit integer" in message
        return
    written = readcon.write_con_string([frame])
    readcon.read_con_string(written)
    raise AssertionError("con_spec_patch 2^64 was written and read back")


def _v4_body(line2: str) -> str:
    return (
        f"t\n{line2}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\n"
        "Coordinates of Component 1\n0 0 0 0 1\n"
    )


def test_unreserved_version_keys_match_base_on_write_then_read():
    """Unreserved version keys survive a Python write and a reread.

    ``schema_version``, ``abi_version``, and ``generator_version`` are
    not reserved. ``-0.0`` and ``-1`` round-trip from a metadata dict.
    ``-0``, ``-0.0``, ``-0e0``, ``-1e-400``, and ``-1`` round-trip from
    ``set_metadata_json``. ``1e309`` is read back as that token and is
    ``number out of range`` on the builder.
    """
    atom = readcon.Atom("H", 0.0, 0.0, 0.0, [False, False, False], 1, 1.0)
    frame = readcon.ConFrame(
        [10.0, 10.0, 10.0],
        [90.0, 90.0, 90.0],
        [atom],
        metadata={
            "units": {"length": "angstrom", "energy": "eV", "mass": "amu"},
            "schema_version": -0.0,
            "abi_version": -0.0,
            "generator_version": -1,
        },
    )
    written = readcon.write_con_string([frame])
    back = readcon.read_con_string(written)[0]
    for key in ("schema_version", "abi_version"):
        value = back.metadata[key]
        assert type(value) is float and value == 0.0 and math.copysign(1.0, value) < 0
    assert back.metadata["generator_version"] == -1

    keys = ("schema_version", "abi_version", "generator_version")
    for key in keys:
        for token in ("-0", "-0.0", "-0e0", "-1e-400", "-1"):
            meta = (
                '{"con_spec_version":4,'
                '"units":{"length":"angstrom","energy":"eV","mass":"amu"},'
                f'"sections":[],"{key}":{token}}}'
            )
            holder = readcon.ConFrame(
                [10.0, 10.0, 10.0],
                [90.0, 90.0, 90.0],
                [atom],
            )
            holder.set_metadata_json(meta)
            written = readcon.write_con_string([holder])
            reread = readcon.read_con_string(written)[0]
            got = reread.metadata[key]
            if token == "-1":
                assert got == -1, (key, token, got)
            else:
                assert (
                    type(got) is float and got == 0.0 and math.copysign(1.0, got) < 0
                ), (key, token, written.splitlines()[1], got)
            read = readcon.read_con_string(_v4_body(meta))[0]
            direct = read.metadata[key]
            if token == "-1":
                assert direct == -1, (key, token, direct)
            else:
                assert (
                    type(direct) is float
                    and direct == 0.0
                    and math.copysign(1.0, direct) < 0
                ), (key, token, direct)

        overflow = (
            '{"con_spec_version":4,'
            '"units":{"length":"angstrom","energy":"eV","mass":"amu"},'
            f'"sections":[],"{key}":1e309}}'
        )
        read = readcon.read_con_string(_v4_body(overflow))[0]
        assert read.metadata[key] == "1e309"
        rejected = readcon.ConFrame(
            [10.0, 10.0, 10.0],
            [90.0, 90.0, 90.0],
            [atom],
        )
        with pytest.raises(ValueError, match="number out of range"):
            rejected.set_metadata_json(overflow)


def _velocity_text(line2: str) -> str:
    return (
        f"gen\n{line2}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\n"
        "Coordinates of Component 1\n0 0 0 0 0\n\n"
        "H\nVelocities of Component 1\n0.1 0 0 0 0\n"
    )


def test_binary64_half_ulp_minor_matches_other_bindings():
    for minor in (F64_MAX_PLUS_1, F64_MAX_LAST_FINITE):
        with_time_v3 = (
            '{"con_spec_version":3,"con_spec_minor":'
            f"{minor}"
            ',"units":{"length":"angstrom","energy":"eV","time":"fs"},'
            '"sections":["velocities"]}'
        )
        with pytest.raises(readcon.InvalidMetadataJson) as exc:
            readcon.read_con_string(_velocity_text(with_time_v3))
        assert exc.value.line == 2

        with_time_v4 = (
            '{"con_spec_version":4,"con_spec_minor":'
            f"{minor}"
            ',"units":{"length":"angstrom","energy":"eV","time":"fs"},'
            '"sections":["velocities"]}'
        )
        with pytest.raises(readcon.InvalidMetadataJson) as exc:
            readcon.read_con_string(_velocity_text(with_time_v4))
        assert exc.value.line == 2

        no_time_v3 = (
            '{"con_spec_version":3,"con_spec_minor":'
            f"{minor}"
            ',"units":{"length":"angstrom","energy":"eV"},"sections":["velocities"]}'
        )
        with pytest.raises(readcon.InvalidMetadataJson):
            readcon.read_con_string(_velocity_text(no_time_v3))

        no_time_v4 = (
            '{"con_spec_version":4,"con_spec_minor":'
            f"{minor}"
            ',"units":{"length":"angstrom","energy":"eV"},"sections":["velocities"]}'
        )
        with pytest.raises(readcon.InvalidMetadataJson):
            readcon.read_con_string(_velocity_text(no_time_v4))

        frame = readcon.ConFrame(
            [10.0, 10.0, 10.0],
            [90.0, 90.0, 90.0],
            [readcon.Atom("H", 0.0, 0.0, 0.0, [False, False, False], 0, 1.0)],
        )
        with pytest.raises(ValueError, match="fits in an unsigned 64-bit integer"):
            frame.set_metadata_json(with_time_v3)

    over = (
        '{"con_spec_version":3,"con_spec_minor":'
        f"{F64_MAX_OVERFLOW}"
        ',"units":{"length":"angstrom","energy":"eV","time":"fs"}}'
    )
    with pytest.raises(readcon.InvalidMetadataJson, match="number out of range"):
        readcon.read_con_string(
            "gen\n"
            f"{over}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\n"
            "Coordinates of Component 1\n0 0 0 0 0\n"
        )
    frame = readcon.ConFrame(
        [10.0, 10.0, 10.0],
        [90.0, 90.0, 90.0],
        [readcon.Atom("H", 0.0, 0.0, 0.0, [False, False, False], 0, 1.0)],
    )
    with pytest.raises(ValueError, match="number out of range") as exc_info:
        frame.set_metadata_json(over)
    assert str(exc_info.value).startswith("invalid metadata JSON: ")


def test_differential_against_committed_base_oracle_in_python():
    oracle = json.loads(BASE_ORACLE_PATH.read_text(encoding="utf-8"))
    assert (
        oracle["provenance"]["base_commit"]
        == "4093f911c4fe7f81ad7d69521c6b321e00cc535d"
    )

    # 1. Tracked corpus files match the committed BASE oracle. The survey
    #    frame is the example the writer emits at the implemented spec.
    tracked = oracle["tracked_corpus"]
    assert len(tracked) == 70
    for rel, expected in tracked.items():
        p = str(REPO_ROOT / rel)
        if rel == "tests/fixtures/survey_frame.con":
            frames = readcon.read_con(p)
            assert len(frames) == 1, rel
            frame = frames[0]
            assert frame.spec_version == readcon.CON_SPEC_VERSION == 4, rel
            assert frame.metadata["con_spec_minor"] == 0, rel
            assert frame.metadata["con_spec_patch"] == 4, rel
            assert frame.metadata["units"]["time"] == "(u*Å^2/eV)^0.5", rel
            written = readcon.write_con_string(frames, canonical=True)
            current = (REPO_ROOT / rel).read_text(encoding="utf-8")
            assert written.splitlines()[1] == current.splitlines()[1], rel
            # Line 2 is the header this writer stamps. Every other line is
            # the file body at the oracle's base commit.
            base = oracle["provenance"]["base_commit"]
            # The base commit stored this frame in the manuscript tree.
            historical = "paper/cpc/src/figures/generated/survey_frame.con"
            shown = subprocess.run(
                ["git", "-C", str(REPO_ROOT), "show", f"{base}:{historical}"],
                check=True,
                capture_output=True,
                text=True,
            )
            current_lines = current.splitlines()
            historical_lines = shown.stdout.splitlines()
            assert len(current_lines) == len(historical_lines), rel
            for index, (now, then) in enumerate(
                zip(current_lines, historical_lines, strict=True)
            ):
                if index == 1:
                    continue
                assert now == then, (rel, index + 1)
            continue
        if expected["status"] == "ok":
            frames = readcon.read_con(p)
            exp_frames = expected["frames"]
            assert len(frames) == len(exp_frames), rel
            for fr, exp_fr in zip(frames, exp_frames):
                assert fr.spec_version == exp_fr["spec_version"], rel
                exp_meta = {
                    k: v
                    for k, v in json.loads(exp_fr["metadata_json"]).items()
                    if k not in ("con_spec_version", "sections")
                }
                assert _json_value_eq(dict(fr.metadata), exp_meta), rel
        else:
            with pytest.raises(Exception) as exc_info:
                readcon.read_con(p)
            if rel == "resources/conformance/invalid/unsupported_spec_version.con":
                assert str(exc_info.value) == "unsupported con_spec_version: 5", rel
            elif "file begins with a byte-order mark" in expected[
                "error_message"
            ] and "frame begins with a byte-order mark" in str(exc_info.value):
                pass
            else:
                assert str(exc_info.value) == expected["error_message"], rel

    # 2. All 105 adversarial lines. The oracle file stays the BASE record.
    plain_valid_2pow64_plus_1 = (
        f'{{"con_spec_version":2,"con_spec_minor":{TWO_POW_64_PLUS_1}}}'
    )
    plain_valid_40 = f'{{"con_spec_version":2,"con_spec_minor":{FORTY_DIGITS}}}'
    unreserved_overflow_prefix = '{"con_spec_version":2,"other":'
    duplicate_minor_lines = {
        '{"con_spec_version":3,"con_spec_minor":-0,"con_spec_minor":0,"units":{"length":"angstrom","energy":"eV"}}',
        '{"con_spec_version":3,"con_spec_minor":0,"con_spec_minor":-0,"units":{"length":"angstrom","energy":"eV"}}',
        '{"con_spec_version":3,"con_spec_minor":18446744073709551616,"con_spec_minor":-0,"units":{"length":"angstrom","energy":"eV"}}',
    }
    duplicate_object_lines = {
        '{"con_spec_version":2,"section_arity":{"widgets":-0,"widgets":2}}',
        '{"con_spec_version":2,"section_arity":{"widgets":2,"widgets":-0}}',
        '{"con_spec_version":-0,"con_spec_version":3,"units":{"length":"angstrom","energy":"eV"}}',
    }
    adv_huge_diffs = []
    unreserved_overflow_diffs = []
    dup_minor_diffs = []
    dup_object_diffs = []
    assert len(oracle["adversarial_lines"]) == 105
    for entry in oracle["adversarial_lines"]:
        line2 = entry["line2"]
        txt = f"adv\n{line2}\n10 10 10\n90 90 90\n\n\n0\n\n\n"
        if line2 in duplicate_minor_lines:
            with pytest.raises(
                readcon.InvalidMetadataJson, match="duplicate con_spec_minor key"
            ):
                readcon.read_con_string(txt)
            dup_minor_diffs.append(line2)
            continue
        if line2 in duplicate_object_lines:
            with pytest.raises(readcon.InvalidMetadataJson, match="repeats a name"):
                readcon.read_con_string(txt)
            dup_object_diffs.append(line2)
            continue
        if line2 in (plain_valid_2pow64_plus_1, plain_valid_40):
            assert entry["status"] == "err"
            with pytest.raises(
                readcon.InvalidMetadataJson, match="fits in an unsigned 64-bit integer"
            ) as exc:
                readcon.read_con_string(txt)
            assert exc.value.line == 2
            adv_huge_diffs.append(line2)
            continue
        if line2.startswith(unreserved_overflow_prefix):
            assert entry["status"] == "err"
            frames = readcon.read_con_string(txt)
            assert len(frames) == 1
            assert len(frames[0].metadata["other"]) == 400
            unreserved_overflow_diffs.append(line2)
            continue
        if entry["status"] == "ok":
            frames = readcon.read_con_string(txt)
            assert len(frames) == 1, line2
            assert frames[0].spec_version == entry["spec_version"], line2
            exp_meta = {
                k: v
                for k, v in json.loads(entry["metadata_json"]).items()
                if k not in ("con_spec_version", "sections")
            }
            assert _json_value_eq(dict(frames[0].metadata), exp_meta), line2
        else:
            try:
                frames = readcon.read_con_string(txt)
            except Exception as exc:
                assert type(exc).__name__ == entry["error_class"], line2
                expected_msg = entry["error_message"]
                if "number out of range" in expected_msg and "con_spec_minor" in str(
                    exc
                ):
                    continue
                if expected_msg.endswith(
                    "con_spec_minor must be a JSON integer >= 0"
                ) and str(exc).startswith(expected_msg):
                    continue
                if (
                    "con_spec_version must be a JSON integer, the major version"
                    in expected_msg
                    and "fits in an unsigned 64-bit integer" in str(exc)
                ):
                    continue
                assert str(exc) == expected_msg, line2
            else:
                assert "number out of range" in entry["error_message"], line2
    assert len(adv_huge_diffs) == 2
    assert len(unreserved_overflow_diffs) == 1
    assert len(dup_minor_diffs) == 3
    assert len(dup_object_diffs) == 3


def test_corpus31_differential_against_base_oracle_in_python(tmp_path):
    pytest.importorskip("zstandard")
    oracle = json.loads(BASE_ORACLE_PATH.read_text(encoding="utf-8"))
    assert (
        oracle["provenance"]["base_commit"]
        == "4093f911c4fe7f81ad7d69521c6b321e00cc535d"
    )

    # All 143 corpus31 files. d14_minor_2pow64.con and v2_minor_2pow64.con
    # are InvalidMetadataJson with the fits sentence. Python reads the zstd
    # files. Every other verdict that differs from BASE is the one
    # manifest.toml gives, except where CON 4 decides the file otherwise.
    con4_accepts = {}
    bom = "CON validation failed: frame begins with a byte-order mark"
    con4_messages = {
        "v31_bom.con": bom,
        "v31_bom_later_frame.con": bom,
        "v2_time_banana.con": "invalid units: units.time: CON validation failed: "
        "unknown unit 'banana'; unit symbols are case-sensitive "
        "(meV is milli, MeV is mega)",
        "v31_minor_string.con": "invalid JSON metadata on line 2: con_spec_minor "
        "must be a JSON integer >= 0 that fits in an unsigned 64-bit integer",
        "v31_validate_bad_label.convel": "CON validation failed: expected section "
        'label "Velocities of Component 1", found "Velocity of Component 1"',
    }
    corpus_dir = tmp_path / "corpus31"
    subprocess.run(
        [
            sys.executable,
            str(REPO_ROOT / "tests/corpus31/make_corpus31.py"),
            "--out",
            str(corpus_dir),
        ],
        check=True,
    )
    labels = {
        entry["file"]: entry["expected"]
        for entry in tomllib.loads(
            (corpus_dir / "manifest.toml").read_text(encoding="utf-8")
        )["file"]
    }
    c31_oracle = oracle["corpus31"]
    assert len(c31_oracle) == 143

    huge_minor_diffs = []
    con4_diffs = []
    manifest_diffs = []
    for name, expected in c31_oracle.items():
        p = str(corpus_dir / name)
        if name in ("d14_minor_2pow64.con", "v2_minor_2pow64.con"):
            assert expected["status"] == "err"
            with pytest.raises(readcon.InvalidMetadataJson) as exc:
                readcon.read_con(p, n_threads=1)
            assert exc.value.line == 2
            assert "fits in an unsigned 64-bit integer" in str(exc.value)
            with pytest.raises(readcon.InvalidMetadataJson) as exc4:
                readcon.read_con(p, n_threads=4)
            assert exc4.value.line == 2
            huge_minor_diffs.append(name)
            continue
        if name in con4_accepts:
            assert expected["status"] == "err", name
            assert labels[name] == "reject", name
            frames = readcon.read_con(p)
            assert len(frames) == 1, name
            assert frames[0].spec_version == con4_accepts[name], name
            con4_diffs.append(name)
            continue
        if name.endswith(".zst"):
            frames = readcon.read_con(p)
            assert len(frames) >= 1, name
            continue
        try:
            readcon.read_con(p)
            verdict = "ok"
        except Exception:
            verdict = "err"
        if verdict != expected["status"]:
            assert verdict == {"accept": "ok", "reject": "err"}[labels[name]], name
            manifest_diffs.append(name)
            continue
        if expected["status"] == "ok":
            frames = readcon.read_con(p)
            exp_frames = expected["frames"]
            assert len(frames) == len(exp_frames), name
            for fr, exp_fr in zip(frames, exp_frames):
                assert fr.spec_version == exp_fr["spec_version"], name
                exp_meta = {
                    k: v
                    for k, v in json.loads(exp_fr["metadata_json"]).items()
                    if k not in ("con_spec_version", "sections")
                }
                assert _json_value_eq(dict(fr.metadata), exp_meta), name
        else:
            with pytest.raises(Exception) as exc_info:
                readcon.read_con(p)
            message = con4_messages.get(name, expected["error_message"])
            assert str(exc_info.value) == message, name
    assert sorted(huge_minor_diffs) == ["d14_minor_2pow64.con", "v2_minor_2pow64.con"]
    assert sorted(con4_diffs) == sorted(con4_accepts)
    # The oracle still accepts these coordinate labels. CON-coord.1 rejects
    # them in every mode, and the manifest records that rejection.
    assert sorted(manifest_diffs) == [
        "d02_legacy_velocity_no_time.convel",
        "json_version_4.con",
        "v31_blank_symbol_velocities.convel",
        "v31_bom_later_frame.con",
        "v31_convel_no_time.convel",
        "v31_coord_label_mismatch.con",
        "v31_label_coordinates_1_xyz.con",
        "v31_label_coordinates_2.con",
        "v31_legacy_velocity_no_time.convel",
        "v31_units_compound.convel",
    ]


@pytest.mark.parametrize(
    "line2,expected_msg",
    [
        (
            '{"con_spec_version":2,"con_spec_minor":\x0c18446744073709551616}',
            "invalid JSON metadata on line 2: expected value at line 1 column 40",
        ),
        (
            '{"con_spec_version":2,"con_spec_minor":18446744073709551616\x0c}',
            "invalid JSON metadata on line 2: expected `,` or `}` at line 1 column 60",
        ),
        (
            '{"con_spec_version":3,"con_spec_minor":18446744073709551616,"units":\x0c{"length":"angstrom","energy":"eV"}}',
            "invalid JSON metadata on line 2: expected value at line 1 column 69",
        ),
        (
            '{"con_spec_version":3,"units":\x0c{"length":"angstrom","energy":"eV"},"con_spec_minor":18446744073709551616}',
            "invalid JSON metadata on line 2: expected value at line 1 column 31",
        ),
        (
            '{"con_spec_version":3,"con_spec_minor":18446744073709551616,"units":{"length":"ang\tstrom","energy":"eV"}}',
            "invalid JSON metadata on line 2: control character (\\u0000-\\u001F) found while parsing a string at line 1 column 83",
        ),
        (
            '{"con_spec_version":3,"con_spec_minor":18446744073709551616,"units":{"length":"angstrom","energy":"\x0beV"}}',
            "invalid JSON metadata on line 2: control character (\\u0000-\\u001F) found while parsing a string at line 1 column 100",
        ),
        (
            '{"con_spec_version":3,"con_spec_minor":18446744073709551616,"units":{"length":"angstrom","energy":"eV","time":"fs\r"}}',
            "invalid JSON metadata on line 2: control character (\\u0000-\\u001F) found while parsing a string at line 1 column 114",
        ),
        (
            '{"con_spec_version":3,"con_spec_minor":18446744073709551616,"units":{"length":"angstrom\x0c","energy":"eV"}}',
            "invalid JSON metadata on line 2: control character (\\u0000-\\u001F) found while parsing a string at line 1 column 88",
        ),
        (
            f'{{"con_spec_version":2,"con_spec_minor":{FORTY_DIGITS},"units":{{"length":"x\x0cy","energy":"z"}}}}',
            "invalid JSON metadata on line 2: control character (\\u0000-\\u001F) found while parsing a string at line 1 column 101",
        ),
        (
            f'{{"con_spec_version":2,"con_spec_minor":{FORTY_DIGITS},"units":{{"length":"x\x01y","energy":"z"}}}}',
            "invalid JSON metadata on line 2: control character (\\u0000-\\u001F) found while parsing a string at line 1 column 101",
        ),
        (
            f'{{"con_spec_version":2,"con_spec_minor":{FORTY_DIGITS},"units":{{"length":"x\x00y","energy":"z"}}}}',
            "invalid JSON metadata on line 2: control character (\\u0000-\\u001F) found while parsing a string at line 1 column 101",
        ),
    ],
)
def test_huge_minor_form_feed_and_quoted_control_bytes_match_base(line2, expected_msg):
    txt = f"adv\n{line2}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\nCoordinates of Component 1\n0 0 0 0 0\n"
    with pytest.raises(readcon.InvalidMetadataJson) as exc_info:
        readcon.read_con_string(txt)
    assert str(exc_info.value) == expected_msg

    if "\x00" not in line2:
        fr = readcon.ConFrame([10.0, 10.0, 10.0], [90.0, 90.0, 90.0], [])
        with pytest.raises(ValueError) as sm_exc:
            fr.set_metadata_json(line2)
        assert str(sm_exc.value).startswith("invalid metadata JSON:")


def _velocities_without_time(line2: str) -> str:
    return (
        f"gen\n{line2}\n10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\n"
        "Coordinates of Component 1\n0 0 0 0 0\n\n"
        "H\nVelocities of Component 1\n0.1 0 0 0 0\n"
    )


def test_form_feed_between_line2_tokens_requires_units_time():
    # Form feed is whitespace the fast path skips. Major 4 rejects velocities
    # without units.time (CON-units.11), while major 3 accepts them (CON-units.9).
    ff = "\x0c"
    units = '{"length":"angstrom","energy":"eV"}'
    for line2 in (
        f'{{"con_spec_version":4,{ff}"con_spec_minor":0,"units":{units}}}',
        f'{{"con_spec_version":4,"con_spec_minor"{ff}:0,"units":{units}}}',
        f'{{{ff}"con_spec_version":4,"con_spec_minor":0,"units":{units}}}',
        f'{{"con_spec_version":4,"units":{ff}{units},"con_spec_minor":0}}',
    ):
        with pytest.raises(readcon.InvalidUnits):
            readcon.read_con_string(_velocities_without_time(line2))
    for line2 in (
        f'{{"con_spec_version":3,{ff}"con_spec_minor":1,"units":{units}}}',
        f'{{"con_spec_version":3,"units":{ff}{units},"con_spec_minor":1}}',
    ):
        assert len(readcon.read_con_string(_velocities_without_time(line2))) == 1


def test_escaped_top_level_con_spec_minor_is_the_minor():
    text = (
        'gen\n{"con_spec_version":2,"con_spec_\\u006dinor":5}\n'
        "10 10 10\n90 90 90\n\n\n1\n1\n1.0\nH\n"
        "Coordinates of Component 1\n0 0 0 0 0\n"
    )
    frame = readcon.read_con_string(text)[0]
    assert frame.metadata["con_spec_minor"] == 5
