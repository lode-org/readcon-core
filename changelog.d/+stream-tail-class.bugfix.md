`ConFrameReader` and `readcon.iter_con(path, stream=True)` report
`IncompleteFrame` for a short legacy tail at EOF when the input ends
exactly where a read stops, as `ConFrameIterator::from_bytes` does.
They reported `InvalidNumberFormat` before.
