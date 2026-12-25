A frame can hold H and D together. `ConFrameBuilder::build`, and with it `ConFrame.from_ase` and every write of a built frame, gives each mass of a symbol its own type block instead of returning `MassMismatch`. The symbol stays `H`, so the blocks need no newer reader. `MassMismatch` now means that one atom of a symbol has no positive mass while another has one.

`reorder_like`, `write_coords` and the ASE `readcon-con` writer no longer give an atom the mass of an earlier atom with the same symbol.
