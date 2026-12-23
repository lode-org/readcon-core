The chemfiles import stores the vectors of a triclinic cell as the rows
of `lattice_vectors`.
It stored the matrix transposed, so a tilted cell came in with other
vectors than the file has.
A cell with three right angles along the axes was not affected.
