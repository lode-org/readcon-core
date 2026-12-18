Python `write_columns` takes an optional `spec_patch`.
When set, the header carries that `con_spec_patch`.
When omitted, the file is the same as before.
`spec_version=3` with `spec_patch` raises `ValueError`, as a major 3
header has no patch.
