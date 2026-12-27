`read_column_slabs(path, n_threads=1)` reads a CON file whose frames
share one atom count into one array per column: positions, masses,
fixed flags, cell, ids, atomic numbers, and every section some frame
carries. The values match `read_con`, and a frame without a section is
zero there, as in `columns()`. A bad file raises the error `read_con`
raises, with its line and frame. Unequal atom counts raise the
`ValueError` of `columns()`. A file with no frames gives empty arrays.
Standard files are streamed, so peak memory stays near `read_con`.
