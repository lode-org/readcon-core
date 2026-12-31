import pytest

import readcon


def test_missing_path_is_oserror():
    try:
        readcon.read_con("/nonexistent/readcon-missing.con")
    except OSError as exc:
        assert not isinstance(exc, readcon.ConError)
    else:
        raise AssertionError("missing path did not raise")


def test_non_utf8_path_is_validation_error(tmp_path):
    # CON-file.1: a file that is not UTF-8 is ValidationError on every read.
    path = tmp_path / "bad.con"
    path.write_bytes(b"\xff" * (64 * 1024))
    name = str(path)
    openers = (
        ("read_con", lambda: readcon.read_con(name)),
        ("read_first_frame", lambda: readcon.read_first_frame(name)),
        ("read_all_frames", lambda: readcon.read_all_frames(name)),
        ("iter_con", lambda: list(readcon.iter_con(name))),
        ("count_frames", lambda: readcon.count_frames(name)),
    )
    for label, opener in openers:
        try:
            opener()
        except readcon.ValidationError as exc:
            assert "utf-8" in str(exc).lower()
        else:
            raise AssertionError(f"{label} did not raise")
    # read_nth_frame still reports IncompleteHeader for this file.
    try:
        readcon.read_nth_frame(name, 3)
    except readcon.IncompleteHeader:
        pass
    else:
        raise AssertionError("read_nth_frame did not raise")


def _good_frame():
    return (
        "seed\n"
        '{"con_spec_version":2}\n'
        "10 10 10\n"
        "90 90 90\n"
        "0 0\n"
        "0 0 0\n"
        "1\n"
        "1\n"
        "1.0\n"
        "H\n"
        "Coordinates of Component 1\n"
        "0 0 0 0 0\n"
    )


def _bad_count_frame():
    return (
        "seed\n"
        '{"con_spec_version":2}\n'
        "10 10 10\n"
        "90 90 90\n"
        "0 0\n"
        "0 0 0\n"
        "1\n"
        "-1\n"
        "1.0\n"
        "H\n"
        "Coordinates of Component 1\n"
        "0 0 0 0 0\n"
    )


def _later_frame_path(tmp_path):
    path = tmp_path / "later-frame.con"
    path.write_text(_good_frame() + _bad_count_frame())
    return str(path)


def _assert_later_invalid_count(exc):
    # Line 8 of frame 1 is file line 20.
    assert isinstance(exc, readcon.InvalidCount)
    assert isinstance(exc, readcon.ConError)
    assert exc.line == 20
    assert exc.frame_index == 1


def test_streaming_iterator_locates_the_later_frame(tmp_path):
    path = _later_frame_path(tmp_path)

    iterator = readcon.iter_con(path)
    next(iterator)
    try:
        next(iterator)
    except readcon.InvalidCount as exc:
        _assert_later_invalid_count(exc)
    else:
        raise AssertionError("next accepted the bad second frame")

    iterator = readcon.iter_con(path)
    assert iterator.forward() is True
    try:
        iterator.forward()
    except readcon.InvalidCount as exc:
        _assert_later_invalid_count(exc)
    else:
        raise AssertionError("forward accepted the bad second frame")

    iterator = readcon.iter_con(path)
    try:
        iterator.skip(3)
    except readcon.InvalidCount as exc:
        _assert_later_invalid_count(exc)
    else:
        raise AssertionError("skip accepted the bad second frame")


def test_streaming_iterator_rejects_a_bom_on_a_later_frame(tmp_path):
    # CON-file.2: no frame may begin with U+FEFF.
    path = tmp_path / "bom-frame-2.con"
    path.write_text(_good_frame() + "\ufeff" + _good_frame(), encoding="utf-8")
    name = str(path)
    try:
        readcon.read_con(name)
    except readcon.ValidationError:
        pass
    else:
        raise AssertionError("read_con accepted a later frame BOM")
    for kwargs in ({}, {"mmap": True}, {"stream": True}):
        iterator = readcon.iter_con(name, **kwargs)
        assert iterator.forward() is True
        try:
            iterator.forward()
        except readcon.ValidationError:
            pass
        else:
            raise AssertionError(f"iter_con accepted a later frame BOM {kwargs}")


def test_count_frames_locates_the_later_frame(tmp_path):
    path = _later_frame_path(tmp_path)
    try:
        readcon.count_frames(path)
    except readcon.InvalidCount as exc:
        _assert_later_invalid_count(exc)
    else:
        raise AssertionError("count_frames accepted the bad second frame")


def test_trailing_non_utf8_keeps_the_later_frame_class(tmp_path):
    # Past the map threshold the batch readers parse bytes. A trailing
    # non-UTF-8 byte used to make the recovery read fail the whole file
    # as OSError and drop the count error in frame 1.
    payload = (_good_frame() + _bad_count_frame()).encode()
    payload = payload + b" " * (64 * 1024 - len(payload)) + b"\xff"
    path = tmp_path / "later-frame-tail.con"
    path.write_bytes(payload)
    name = str(path)
    openers = (
        lambda: readcon.read_con(name),
        lambda: readcon.read_con(name, n_threads=2),
        lambda: readcon.read_all_frames(name),
        lambda: readcon.read_all_frames(name, n_threads=2),
        lambda: readcon.read_coords(name),
        lambda: readcon.read_positions(name),
        lambda: readcon.read_positions(name, n_threads=2),
    )
    for opener in openers:
        try:
            opener()
        except readcon.InvalidCount as exc:
            _assert_later_invalid_count(exc)
        except OSError as exc:
            raise AssertionError(
                f"original InvalidCount became OSError: {exc}"
            ) from exc
        else:
            raise AssertionError("batch read accepted the bad second frame")


def test_batch_reads_locate_the_later_frame(tmp_path):
    path = _later_frame_path(tmp_path)
    openers = (
        lambda: readcon.read_con(path),
        lambda: readcon.read_con(path, n_threads=1),
        lambda: readcon.read_con(path, n_threads=2),
        lambda: readcon.read_all_frames(path),
        lambda: readcon.read_all_frames(path, n_threads=2),
        lambda: readcon.read_coords(path),
        lambda: readcon.read_positions(path),
        lambda: readcon.read_positions(path, n_threads=1),
        lambda: readcon.read_positions(path, n_threads=2),
    )
    for opener in openers:
        try:
            opener()
        except readcon.InvalidCount as exc:
            _assert_later_invalid_count(exc)
        else:
            raise AssertionError("batch read accepted the bad second frame")


def test_non_finite_is_a_con_error_with_a_line():
    text = (
        "seed\n"
        '{"con_spec_version":2}\n'
        "10 10 10\n"
        "90 90 90\n"
        "0 0\n"
        "0 0 0\n"
        "1\n"
        "1\n"
        "1.0\n"
        "H\n"
        "Coordinates of Component 1\n"
        "nan 0 0 0 0\n"
    )
    try:
        readcon.read_con_string(text)
    except readcon.NonFiniteValue as exc:
        assert exc.line == 12
        assert exc.frame_index == 0
        assert isinstance(exc, readcon.ConError)
        assert isinstance(exc, ValueError)
    else:
        raise AssertionError("nan was accepted")


def _raises(reader):
    try:
        reader()
    except readcon.ConError as exc:
        return type(exc)
    raise AssertionError("reader accepted the cut tail")


def test_iterators_agree_on_a_short_tail_at_eof(tmp_path):
    # A short tail after a frame with no `sections` key is
    # IncompleteFrame. After `sections: []` the blank is the next frame
    # (CON-section.1, CON-frame.7), so its line 3 stays a bad number.
    declared = _good_frame().replace(
        '{"con_spec_version":2}',
        '{"con_spec_version":3,"con_spec_minor":1,'
        '"units":{"length":"angstrom","energy":"eV"},"sections":[]}',
    )
    cases = (
        (
            _good_frame(),
            "\nH\nVelocities of Component 1\n0 0 0 0\n",
            readcon.IncompleteFrame,
        ),
        (
            _good_frame(),
            "\nPt\nForces of Component 1\n0 0 0 0 0\n",
            readcon.IncompleteFrame,
        ),
        (
            declared,
            "\nH\nVelocities of Component 1\n0 0 0 0 1\n",
            readcon.InvalidNumberFormat,
        ),
    )
    for index, (head, tail, want) in enumerate(cases):
        text = head + tail
        path = tmp_path / f"tail-{index}.con"
        path.write_text(text, encoding="utf-8")
        name = str(path)

        def forward_then_next(**kwargs):
            iterator = readcon.iter_con(name, **kwargs)
            assert iterator.forward() is True
            next(iterator)

        readers = {
            "read_con": lambda: readcon.read_con(name),
            "read_con_string": lambda: readcon.read_con_string(text),
            "iter_con_string": lambda: list(readcon.iter_con_string(text)),
            "iter_con": lambda: list(readcon.iter_con(name)),
            "iter_con mmap": lambda: list(readcon.iter_con(name, mmap=True)),
            "iter_con stream": lambda: list(readcon.iter_con(name, stream=True)),
            "forward then next": forward_then_next,
            "forward then next, stream": lambda: forward_then_next(stream=True),
        }
        got = {label: _raises(reader) for label, reader in readers.items()}
        assert got == dict.fromkeys(readers, want), (index, got)


def test_a_streamed_file_names_the_line_of_an_error(tmp_path):
    path = tmp_path / "bad.con"
    path.write_text(
        _good_frame() * 2 + _good_frame().replace("90", "x", 1), encoding="utf-8"
    )

    def error(**kwargs):
        with pytest.raises(readcon.ConError) as caught:
            list(readcon.iter_con(str(path), **kwargs))
        return type(caught.value), caught.value.line, caught.value.frame_index

    assert error(stream=True) == error()
    assert error()[2] == 2
