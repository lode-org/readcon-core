The chemfiles import sets `pbc` for each axis.
An axis whose cell vector has length zero is open, and so is an axis that
the `pbc` of an extended XYZ comment line calls open.
A frame with any cell came in as periodic along all three axes, and the
text of the comment line was kept as `chemfiles::pbc`.
That key is now left only for a text that is not made of logicals, or
that calls an axis without a cell vector periodic.
