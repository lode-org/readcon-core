Files on network and parallel filesystems, and on FUSE without a block device, are read and written without a memory map, so a lost server or a full quota is an error and not a `SIGBUS`.
Plain CON text and CON-bin are synced there before the rename that publishes them, and a whole-file read that fails with `ESTALE` is started again.
A read of one frame reads only the start of such a file.
Ranked writes use collective MPI-IO on Lustre, GPFS, BeeGFS, PanFS, CephFS, WekaFS, GFS2, and OCFS2, and gather on rank 0 on OrangeFS, NFS, SMB, and other network filesystems.
Scratch names differ between nodes, a new file takes its mode from the umask, and a replaced file keeps its mode and group.
The CON bytes are unchanged.
