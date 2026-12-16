Reading a plain CON file over 128 MiB by path no longer fails with
`InvalidNumberFormat` when an 8 MiB read ends right after a frame's
last coordinate row; the legacy velocity block is kept.
