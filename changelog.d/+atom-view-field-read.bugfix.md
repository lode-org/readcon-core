Reading one field of an `AtomView` copies that field. It no longer
builds a snapshot of the symbol and every other column.

An `Atom` field other than the coordinates is the class field
getter when the global interpreter lock is held. `x`, `y`, and `z`
still read the live buffer. A free-threaded build waits for a
writer. A store through `Atom`, the view, or `xyz` is what the
next read returns.
