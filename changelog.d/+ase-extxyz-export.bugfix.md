`ase convert` through the `ase-readcon` plugin turns a `.con` file into extended XYZ, also when it has an energy.
  The plugin gives `atom_id` as signed integers, because ASE writes no unsigned ones.
  It no longer repeats the energy in `atoms.info["energy"]`, which ASE's writer refuses. Use `atoms.get_potential_energy()`. `to_ase()` keeps both.
