A frame whose `lattice_vectors` hold a vector of length zero can be
written.
A slab or a wire has such a vector.
The angles at it are written as 90, as `from_ase` writes them. They came
out as NaN before, and the writer refused the frame.
The chemfiles import takes such a triclinic cell as well.
