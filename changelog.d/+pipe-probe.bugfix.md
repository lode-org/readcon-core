When `read_all_frames_phased` opens a named pipe, it fills the
probe until four bytes or end of file and keeps those bytes on
that handle.

A plain pipe with fewer than two threads goes through the window
reader. The probed bytes are the prefix and the length passed down
is zero, matching `stream_frames` for a plain pipe. Two or more
threads read the chained bytes into one buffer. A gzip or zstd
pipe on this path uses that buffer with `compressed_bytes_phased`.

A plain file from one byte through 128 MiB is opened three times
with `O_RDONLY` on the serial path. `Some(2)` opens that file
twice. A broken symlink is opened twice, and both opens return
`ENOENT`.
