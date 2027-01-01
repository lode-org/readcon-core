A ranked gather whose write fails on rank 0 returns an error on every rank instead of blocking the job.
On a filesystem that other nodes share, every rank syncs what it wrote before the rename, and a small file is read and written by rank 0 alone.
A shared-mode read opens the file once per rank, and the gather mode replaces the destination with a rename.
