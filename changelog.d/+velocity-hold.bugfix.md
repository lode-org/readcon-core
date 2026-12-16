Reading a plain CON file over 128 MiB with `read_all_frames` no longer
reparses a legacy velocity block on every 8 MiB read when the block
is longer than one read. A finished line that is not a five-field
velocity row stops that read.
