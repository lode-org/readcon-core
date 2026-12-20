`read_all_frames_indexed` opens a named pipe once. After that
read, a gzip pipe whose text is not UTF-8, or whose index span
is not one frame, used to be opened again. A zstd pipe does the
same when the `zstd` feature is on. A plain pipe that is not
UTF-8 did too. The second open waits for a new writer, so the
read never returned. The bytes from the first read stay on that
error, and the pipe is parsed from them. A regular file is still
opened again for that second parse, with the same error.
