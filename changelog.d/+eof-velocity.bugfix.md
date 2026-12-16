`ConFrameIterator::next` reports `IncompleteFrame` when a legacy
velocity tail is cut off at EOF, matching `forward`. A malformed
number with a later frame stays `InvalidNumberFormat`.
