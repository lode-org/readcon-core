A gzip or zstd named pipe no longer hangs the path readers behind the
iterator API.
`read_con_file_iterator`, `read_first_frame`, `read_nth_frame`,
`count_frames` and `read_all_frames_with_threads` with two or more
threads probed four bytes, closed the handle and opened the path again
for the decoder.
A second open of a pipe waits for a new writer, so these calls never
returned.
The Julia binding and the C++ wrapper call `read_con_file_iterator` and
hung the same way.
`read_bytes_owned` now keeps a pipe on one handle and inflates the
buffered bytes.
The probe reads until four bytes or end of input, so a short first read
cannot hide the magic bytes.
Four zstd magic bytes alone, on a build without the `zstd` feature,
return the unsupported error at once.
A regular file keeps its single probe read and its reopen for gzip and
zstd, with the same errors.
