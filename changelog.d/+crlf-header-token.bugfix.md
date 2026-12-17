`stream_reader` reads the next window when an unfinished box or
angle line ends in a carriage return. That byte may start a CRLF
pair. The read is one whole window, the same read used for any
other unfinished line. A carriage return earlier in the line
leaves the decision in place. A closed token stops in the window
that holds it. An open token of 256 bytes stops once its leading
bytes are already illegal, and the error names that short head.
A run of carriage returns is read by whole windows. When the next
window finishes the line, the error matches
`frames_from_bytes_located`.

`read_all_frames` uses that reader for an empty file, a plain
pipe, and a plain file over 128 MiB. A gzip or zstd pipe is
opened again after the four-byte probe. The serial
`read_all_frames_phased` path uses the reader for a plain pipe
under two threads.

A plain file from one byte through 128 MiB stays on the
whole-file reader. A compressed file is still loaded whole.
