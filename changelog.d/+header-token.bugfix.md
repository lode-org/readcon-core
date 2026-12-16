When `read_all_frames` reads a plain CON file over 128 MiB in windows,
a box-length or angle token that cannot become a number now stops the
read in the window that holds it.
It no longer reads a long run of data after that token.
An unfinished token of 256 bytes or more is reported by its shortest
leading part that cannot become a number, not by the whole run.
