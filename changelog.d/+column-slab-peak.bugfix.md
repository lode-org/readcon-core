`read_column_slabs` keeps one coordinate frame on one thread at or under the peak memory of `read_con` at 20,000 and 70,000 atoms.
The line window stays at 8 KiB and is taken before the columns, and a frame under 700 KiB is read in one pass whatever its atom count.
A larger plain file of repeated coordinate frames continues from the first painted frame instead of reading the file again.
