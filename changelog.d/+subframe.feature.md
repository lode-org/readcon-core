`subframe(frame, indices)` returns the atoms of a frame at the given indices, in that order, as a frame of their own.
Each atom keeps its position, symbol, mass, fixed flags, `atom_id` and its row of every per-atom section, the cell and the metadata are the frame's, and a bond is kept when both of its atoms are selected.
It is `readcon_core::subframe` in Rust, `rkr_frame_subframe` in C, `ConFrame::subframe` in C++ and `readcon.subframe` in Python.
