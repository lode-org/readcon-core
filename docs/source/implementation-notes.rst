========================
CON implementation notes
========================

    :Date: 2026-10-11


Requirement words
-----------------

The words MUST, MUST NOT, SHOULD, SHOULD NOT, and MAY on this page follow `RFC 2119 <https://www.rfc-editor.org/rfc/rfc2119>`_.

Status
------

These notes are informative for the CON format.
The normative text is :doc:`spec`.
Nothing here changes a byte a conforming reader MUST accept.

Absent values in the C ABI
--------------------------

Several ``rkr_*`` getters return an IEEE NaN when a number is absent.
``rkr_frame_energy`` does this when the frame has no ``energy`` key.
That NaN is an API sentinel.
It is not a CON number, and it is not written to a file.
The format clauses are ``CON-num.1`` and ``CON-num.4``.

Clearing a section
------------------

One rule: clearing a section removes that section from the next build.
The on-disk result is the format rule.
A section is present exactly when its name is in ``sections``.
``clear_velocities_section``, ``clear_forces_section``, and
``clear_energies_section`` drop the stored block so the next build omits it.
The section name for per-atom energies is ``energies``.

In-memory arrays
----------------

The reference builder stores one column per field.
Positions are shape ``(N, 3)``.
Velocities, forces, magmoms, displacements, and spreads use the same shape when the section is present.
``energies``, charges, and spins are length ``N``.
Atom ids are integers, one per atom.
DLPack exports report their own shape, strides, dtype, and device.
The data pointer stays valid until a growth of the buffer reallocates it.
Callers that keep a raw pointer across an added atom MUST take a new view.
On-disk coordinates and section values stay decimal text.
``storage_dtypes`` describes the in-memory element type only.
It is not a change to the file encoding.

Filesystem class
----------------

The on-disk CON text does not change with the filesystem under it.
The reference reader and writer ask for the filesystem only where the answer
changes what they do, and put it in one of five classes.
On Linux and Android ``fstatfs`` names it.
That is a request to the server of a network filesystem, so the device of the
last one is remembered and its files are not asked about again.

- Local: btrfs, ZFS, bcachefs, overlay, EROFS, ramfs, and UBIFS,
  and on a block device ext2 to ext4, XFS, F2FS, FAT, exFAT, NTFS, HFS+,
  SquashFS, ISO 9660, UDF, JFS, ReiserFS, NILFS2, and FUSE.
  Large plain files are mapped, and each rank writes its own range.

- tmpfs: as local, with smaller write ranges.

- Parallel: Lustre, GPFS, BeeGFS, PanFS, CephFS, WekaFS, GFS2, and OCFS2.
  Ranked writes are collective MPI-IO.

- Ordered: OrangeFS.
  One thread of one rank writes a file from front to back.

- Network: every other filesystem.
  That covers NFS, SMB, AFS, 9p, and FUSE without a block device, and also one
  that the library has no name for.
  A cluster filesystem such as StorNext or ACFS has a block device that other
  nodes mount too, so a block device does not make a filesystem local.
  A 9p client can report the magic of its server.
  So a file without a block device is of another class only if
  ``/proc/self/mountinfo`` does not list its device as a 9p mount.
  The table is not read for a file that answers a system call which 9p does
  not have, as files on tmpfs, btrfs, ZFS, and most overlays do.
  Rank 0 writes the file.

macOS and FreeBSD report whether a mount is local, and Windows reports the
network protocol of an open file, so the class there is local or network.
Any other system is network.
``READCON_RANKED_WRITE`` overrides the ranked store.

On these shared filesystems, parallel, ordered, and network, a small ranked
file goes through rank 0.

A file on a shared filesystem is never mapped.
Its server can take a page back or refuse to store one, and a mapped
access reports that as ``SIGBUS`` where ``read`` and ``write`` return an error.
A write to a local file that the system refuses to map uses ``write`` too.
Such a client can also report a full quota after ``write`` returned, so the
data is synced before the rename that publishes it.
DAOS ``dfuse`` is an exception: with its write-back cache, which is on by
default, ``write``, ``fsync``, and ``close`` can all succeed after a failed write.
The library cannot see that, and a plain read back can be answered from the
page cache of the same node.
Mount it with ``dfuse --disable-wb-cache`` where a lost write must be an error.
The OrangeFS client of Linux 7.3 loses data without an error when two writes
that do not touch each other end up in one page that is not written back yet.
The first one then reads back as zeros.
Threads and ranks that write one file together do that at the borders of
their ranges, so a file there is written from front to back.
``READCON_RANKED_WRITE`` set to ``parallel`` or ``mpiio`` gives that up.
The file of a writer that stays open between frames is written in place and
not renamed.
Such a writer does not sync every frame, so an error that arrives later is
not always reported there.
A whole-file read that fails with ``ESTALE``, because another client
replaced the file, is started again up to two times.
A CON-bin read and a ranked read in shared mode do the same, and there all
ranks open the new file together.
Every rank compares the inode number of its file with that of rank 0, so a
range of the old file is found too where its handle still reads.
A reader that already returned frames, such as ``ConFrameReader``, returns the
error, since the new file does not continue the old one.
A read of one frame reads 1 MiB from the start of such a file, and twice as
much each time until no later line can change the frame.
The C frame iterator and ``count_frames`` parse a plain file over 128 MiB that is not mapped as they read it, with about one frame in memory.
A read error in the middle of that walk is returned, except that ``count_frames`` starts again after an ``ESTALE``.

A scratch file is ``.readcon-write-<pid>-<random>.tmp``, created with
``O_EXCL``, so nodes that share a directory do not share a scratch.
The ``.rcidx`` sidecar is published the same way.
On a local filesystem neither file is synced before its rename.
A scratch takes the group and the permission bits that the file it replaces
has when the write starts,
and its owner can always read and write it, since the ranks of a job open it
by name.
A group that the writer is not in is not kept, and neither is an access
control list.
A filesystem that refuses to set the bits leaves those of a new file.

An overlay mount reports overlay, not the filesystem under it, so a layer on
a network filesystem is not detected and the overlay is local.
The mount table names the layers by paths of the mount namespace that made the
overlay, and in a container these can be missing or name another directory.
Linux does not allow a layer to change under a mounted overlay, so a map of
such a file is safe as long as nobody else writes to the layers.
A late write error of a network upper layer is not reported.
eCryptfs does not name the filesystem under it either, and it counts as a
network filesystem.
When two nodes write one file on NFS through it, a node reads zeros in the
part that the other one wrote, without an error, so rank 0 writes there.

Velocity time-unit override
---------------------------

readcon bindings, readcon-db, and eOn keep an explicit
``velocity_time_unit`` override for a file that breaks the version rule
in the specification (``CON-units.11``).
The override does not change what a writer is allowed to emit.
