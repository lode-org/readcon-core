When `read_all_frames` holds the rest of a plain CON file over 128 MiB
in one buffer, such as one frame that runs to EOF, it confirms EOF with
a one-byte read. It no longer zero-fills another 8 MiB window for a
read that returns nothing, and peak memory is about 4 MB lower.
