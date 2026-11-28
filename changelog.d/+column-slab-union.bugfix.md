`read_column_slabs` keeps a section that any frame carries and leaves
a frame that omits it at zero, matching `columns()`. Gzip input is
painted while it is decoded. A frame that fails to parse does not
allocate slabs for the frames after it.
