A chemfiles import of a LAMMPS dump with an element column and no mass column gives each atom the standard mass of its element.
  Every atom had mass 1. A mass in the file still counts, also a mass of 1. A dump with types alone still gives mass 1, because nothing in it tells the element.
