Reading a plain CON file over 128 MiB by path no longer fails with
`InvalidNumberFormat` when an 8 MiB read ends on a zero-atom count
line, or on that frame's first blank tail line. The frame is kept.
