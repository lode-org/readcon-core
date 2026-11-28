`read_column_slabs` returns empty slabs for a file with no frames,
matching `read_con`, including whitespace, a form feed, VT, NBSP, NEL, a zero-byte
truncation, and a gzip of an empty payload. `positions` and `fixed`
have shape `(0, 0, 3)` and dtype float64, `masses` has shape `(0, 0)`
and dtype float64, `atom_ids` and `atomic_numbers` have shape `(0, 0)`
and dtype uint64, `cell` has shape `(0, 6)` and dtype float64,
`symbols` is `[]`, and every section slab is `None`. Frames that do
not share one atom count raise the `ValueError` `columns()` raises.
A section present on any frame is a slab. A frame that omits it is
zero there, matching `columns()`.
