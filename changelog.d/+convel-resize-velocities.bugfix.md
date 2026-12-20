A parsed .convel frame keeps the velocities of its surviving atoms when
atoms are added or removed.
A resize changes the atom count before the velocity column is rebuilt.
The slot check kept a velocity only while the column had one row per
atom, so every surviving atom lost its velocity.
A slot that still addresses the column now keeps its value.
An atom added after the read has no velocity of its own, and its row in
the velocity column is zero.
