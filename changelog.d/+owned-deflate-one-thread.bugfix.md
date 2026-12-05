A Python gzip or zstd write with n_threads=1 compresses its members on the calling thread. It used to treat 1 as unset and start one deflate worker per core. None and 0 still use the machine default.
