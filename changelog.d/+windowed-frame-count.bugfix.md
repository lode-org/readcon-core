`count_frames` and the C frame iterator no longer hold a whole plain file over 128 MiB in memory on a filesystem where files are not mapped.
