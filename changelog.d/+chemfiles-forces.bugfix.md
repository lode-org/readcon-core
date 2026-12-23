The chemfiles import keeps forces.
The column `forces` or `force` of an extended XYZ file becomes the
`forces` section of the frame when every atom has it. It was left in the
per-atom property bag, so `has_forces()` was false and an export dropped
them.
Imported velocities and forces also fill the frame's columns.
`ConFrame::velocities` had no rows after an import, although each atom had
its velocity.
