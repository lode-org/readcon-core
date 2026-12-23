A gzip or zstd named pipe no longer hangs the Python `read_extxyz`
reader.
It read the first bytes of the path, closed the handle and opened the
path again for the decoder.
A second open of a pipe waits for a new writer, so the call never
returned.
When a writer was still attached, the second open read a stream with its
first bytes gone and failed with a number error.
The scan is now `scan_extxyz_path`.
It keeps a pipe on one handle, reads until end of input and inflates the
buffered bytes.
A gzip magic split across two writes is no longer read as text.
A regular file keeps its single probe read, its reopen for gzip and zstd,
its map and the same errors.
The frame readers `read_all_frames`, `read_all_frames_with_threads`
with one thread and `ConFrameReader::open` already read a pipe once.
New tests pin that for plain, gzip, split gzip magic, truncated gzip and
zstd input.
