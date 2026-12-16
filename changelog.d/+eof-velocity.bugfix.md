A legacy tail cut off at EOF, fewer than six lines from its blank line
to the end of the file, reports `IncompleteFrame` from
`ConFrameIterator::next`, `read_all_frames` and `frames_from_bytes`,
matching `forward`. That covers a short velocity block, a `Forces`
label and a four-field row. The Python exception changes from
`InvalidNumberFormat` to `IncompleteFrame`; both subclass `ConError`.
The C status stays `RKR_STATUS_PARSE_ERROR`. A malformed number with
a later frame stays `InvalidNumberFormat`.
