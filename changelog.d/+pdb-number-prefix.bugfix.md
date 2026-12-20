The PDB scan refuses a number that stops inside its token.
It read `1e2.3` as `100` and `1d0` as `1` in an `ATOM` coordinate and
in a `CRYST1` number.
A number must now end at the end of its field or at whitespace, as in
the extended XYZ scan.
