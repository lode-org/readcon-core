The energy of an extended XYZ frame that comes in through chemfiles is a
number.
So are the time, the time step, the maximum force, the convergence
thresholds, and the frame, bead and band index. `converged` is a boolean.
The values of the comment line arrive as text, and the import kept them
as `chemfiles::energy` and so on, so `energy()` found nothing.
A text that is not a finite number stays under that key.
A file with both `energy` and `total_energy` always gives the first as
the energy.
