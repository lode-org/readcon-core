The natural time unit is recognised in every accepted spelling, such as `(u*angstrom^2/eV)^0.5` or `(Da*Å^2/eV)^0.5`.
It is stored as `(u*Å^2/eV)^0.5` on CON major 4 and as `(amu*angstrom^2/eV)^0.5` on major 3 and earlier.
Before, 29 of the 30 spellings with `u`, `Da`, or `dalton` were stored as `(u * angstrom^2 / eV) ^0.5`, so the bytes of a frame that is written with one of them change.
`is_natural_time_spelling` and the `override_unit` of `velocity_file_time_unit` accept the same spellings, and Python no longer warns that such a label on major 3 is not applied.
