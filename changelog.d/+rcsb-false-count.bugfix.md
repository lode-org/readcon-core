`rcso::decode_batch` no longer reserves memory for the blob count that a damaged RCSB envelope claims.
A count near `u32::MAX` asked for about 100 GB before the first blob was read.
