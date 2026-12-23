The extended XYZ scan finds `Properties=` and `Lattice=` only outside the
quoted values of the comment line.
Such a word inside an earlier value, as in
`comment="Properties=species:S:1:pos:R:3 relaxed"`, won over the real key,
and one worker then dropped the columns it did not list, forces for
example, without an error.
