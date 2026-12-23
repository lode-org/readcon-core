The extended XYZ scan refuses a number that stops inside its token, with
one worker as with two.
One worker read `1e2.3` as `100`, a lattice entry `1foo` as `1` and an
atom count `2abc` as `2`.
