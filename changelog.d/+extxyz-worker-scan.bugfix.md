A scan of an extended XYZ `species:S:1:pos:R:3` file with 2 workers
now keeps a NaN or infinite coordinate and ignores a field after the
last column, as 1 worker does.
It refused such a line, so 2 workers failed on a file that 1 worker
read.
Both worker counts now give the same positions and species for it.
