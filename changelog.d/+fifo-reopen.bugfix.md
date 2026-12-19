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
as a regular file when a byte is not UTF-8. `\n{\x80A` is
`CON validation failed: invalid UTF-8` at line 2, frame 0. The
pipe used to report `invalid JSON metadata on line 2: EOF while
parsing an object at line 1 column 1`. A finished frame plus a
trailing non-UTF-8 byte is that validation error too. The pipe
used to report `invalid utf-8 sequence of 1 bytes from index N`.

Regular files keep their open and `statx` counts. On a plain file
of 134218026 bytes, `read_all_frames` is one `O_RDONLY` and one
`statx`, and `read_all_frames_phased` is two of each. The gzip of
that file, 1887297 bytes, is two `O_RDONLY` for `read_all_frames`,
plus one `lseek` after the probe, and one `statx` plus two
`O_RDONLY` for `read_all_frames_phased`. A 499-byte plain file is
still opened twice by `read_all_frames` and three times on the
serial phased path.

Release builds, one core (`taskset -c 0`), eight interleaved
runs. Median milliseconds, this tree over the parent: plain
`read_all_frames` 871.333 / 869.477, plain phased 863.861 /
873.631, gzip `read_all_frames` 904.979 / 901.370, gzip phased
913.718 / 906.130. `rchar` and `syscr` matched on every run.
Plain `read_all_frames` was 134218121 and 23, plain phased
134218125 and 24, and both gzip readers 1887396 and 7. Plain
`VmHWM` stayed inside 360772 to 360984 KiB. Gzip readers stayed
inside 470284 to 470488 KiB and 472104 to 472360 KiB.
