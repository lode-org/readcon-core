The `readcon-con` format of `ase-readcon` keeps the data of every image.
  A read of a whole file gave each image the energy, the `info` and the periodic flags of the first one.
  A write lost the energy and the forces of the calculator, and for one element also `info`, the periodic flags, the direction of the cell vectors and the constraints of every image but the first.
  A write stores the results the calculator already has and starts no calculation in an ASE `Calculator`.
