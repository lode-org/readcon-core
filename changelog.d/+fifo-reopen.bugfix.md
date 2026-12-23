`read_all_frames` opens a named pipe once. The probe reads until
four bytes or end of file, and those bytes stay in front of the
rest of that handle. A gzip or zstd pipe is not opened again. A
short first read of a gzip or zstd magic used to be reported as
`invalid utf-8 sequence of 1 bytes from index 1`, and a probe that
already held the magic waited on a second open. An early close of
a gzip pipe now returns `unexpected end of file`. Four zstd magic
bytes, without the `zstd` feature, return `zstd-compressed input
detected; rebuild readcon-core with --features zstd`.

`read_all_frames_phased` already kept the pipe open. A pipe
shorter than four bytes returns the same error as a regular file
of those bytes, for every such input. Three zstd magic bytes are
`CON validation failed: invalid UTF-8` at line 1, frame 0.
`\n{` plus one byte that is not UTF-8 is that same validation
error at line 2, frame 0. It used to be `invalid JSON metadata on
line 2: EOF while parsing an object at line 1 column 1` on the
pipe. A plain pipe of four or more bytes reports the same error
as a regular file that fits in one buffer, when a byte is not
UTF-8. A regular file past that cutoff keeps the raw UTF-8
error. A regular file whose reported length is 0 keeps that
same error. A length of 0 is not what selects the pipe.
`\n{\x80A` is
`CON validation failed: invalid UTF-8` at line 2, frame 0. The
pipe used to report `invalid JSON metadata on line 2: EOF while
parsing an object at line 1 column 1`. A finished frame plus a
trailing non-UTF-8 byte is that validation error too. The pipe
used to report `invalid utf-8 sequence of 1 bytes from index N`.

A regular file is opened and read as before.
