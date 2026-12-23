`read_all_frames`, and `read_all_frames_with_threads` and
`read_all_frames_located` with one thread, no longer open a plain
pipe a second time when its reported length is not 0. macOS reports
the bytes queued in a pipe opened through `/dev/fd`, such as
`/dev/stdin` or a shell `<(...)`, as its length. The reader closed
the handle that took the four probe bytes and opened the path again,
so the first header line lost those bytes. A plain regular file up
to 128 MiB is still opened again for its one-buffer read.
