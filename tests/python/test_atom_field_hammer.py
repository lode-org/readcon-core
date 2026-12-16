"""Readers must wait for a writer, and a view must not answer with an older column.

One writer and four readers share one atom for a bounded time. On a
free-threaded build the getters used to fail the borrow, and the view
then returned the column from construction. Both builds have to follow
the last completed store.
"""

from __future__ import annotations

import threading
import time

import pytest

import readcon

SECONDS = 0.5
N_READERS = 4
SYMBOLS = ("Mg", "Cu")
XS = (1000.0, 1001.0, 1002.0, 1003.0, 1004.0)
MASSES = (24.305, 63.546)


def _run(worker_fns: list, seconds: float) -> list[BaseException]:
    stop = threading.Event()
    failures: list[BaseException] = []
    lock = threading.Lock()

    def run(fn) -> None:
        try:
            fn(stop)
        except BaseException as err:  # noqa: BLE001
            with lock:
                failures.append(err)

    threads = [threading.Thread(target=run, args=(fn,)) for fn in worker_fns]
    for thread in threads:
        thread.start()
    time.sleep(seconds)
    stop.set()
    for thread in threads:
        thread.join(timeout=30.0)
    assert not any(thread.is_alive() for thread in threads), "a worker hung"
    return failures


def _format(failures: list[BaseException]) -> list[str]:
    return [f"{type(err).__name__}: {err}" for err in failures[:5]]


def test_atom_getters_wait_for_a_writer() -> None:
    atom = readcon.Atom(symbol="Mg", x=1000.0, y=0.0, z=0.0, atom_id=1, mass=24.305)
    stale: list[tuple] = []
    lock = threading.Lock()

    def writer(stop: threading.Event) -> None:
        step = 0
        while not stop.is_set():
            atom.symbol = SYMBOLS[step % 2]
            atom.x = XS[step % 5]
            atom.mass = MASSES[step % 2]
            step += 1

    def reader(stop: threading.Event) -> None:
        while not stop.is_set():
            symbol = atom.symbol
            coord = atom.x
            mass = atom.mass
            if symbol not in SYMBOLS or coord not in XS or mass not in MASSES:
                with lock:
                    if len(stale) < 5:
                        stale.append((symbol, coord, mass))

    failures = _run([writer, *([reader] * N_READERS)], SECONDS)
    assert not failures, _format(failures)
    assert not stale, stale


def test_atom_view_reads_do_not_return_a_stale_column() -> None:
    frame = readcon.ConFrame(
        cell=[10.0, 10.0, 10.0],
        angles=[90.0, 90.0, 90.0],
        atoms=[
            readcon.Atom(symbol="Al", x=1.0, y=0.0, z=0.0, atom_id=1, mass=26.9815385)
        ],
    )
    atom = frame.atoms[0]
    view = frame[0]
    atom.symbol = "Mg"
    atom.x = 1000.0
    assert view.symbol == "Mg"
    assert view.x == pytest.approx(1000.0)
    stale: list[tuple] = []
    lock = threading.Lock()

    def writer(stop: threading.Event) -> None:
        step = 0
        while not stop.is_set():
            atom.symbol = SYMBOLS[step % 2]
            atom.x = XS[step % 5]
            step += 1

    def reader(stop: threading.Event) -> None:
        while not stop.is_set():
            symbol = view.symbol
            coord = view.x
            if symbol not in SYMBOLS or coord not in XS:
                with lock:
                    if len(stale) < 5:
                        stale.append((symbol, coord))

    failures = _run([writer, *([reader] * N_READERS)], SECONDS)
    assert not failures, _format(failures)
    assert not stale, stale
    assert view.symbol == atom.symbol
    assert view.x == pytest.approx(atom.x)
