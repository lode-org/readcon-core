A scan of an extended XYZ file with 2 workers now gives the same tables
as 1 worker on a `species:S:1:pos:R:3` file.
It refused a NaN or infinite coordinate and a field after the last
column, which 1 worker keeps and ignores.
