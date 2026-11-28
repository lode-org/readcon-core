`read_column_slabs` returns empty slabs for a file with no frames,
matching `read_con`, including whitespace, VT, NBSP, NEL, a zero-byte
truncation, and a gzip of an empty payload. Frames that do not share
one atom count raise the `ValueError` `columns()` raises.
