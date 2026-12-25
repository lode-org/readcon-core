Python `write_con` keeps a `spec_version` that was set on a frame of a `read_con` result. It wrote the version of the file that was read, so `frames[0].spec_version = 3` had no effect.

  A write of a frame whose `spec_version` was set to 1 or 2 gives a `UserWarning`, because such a file is version 4. `write_con` also no longer loses the first frame of a generator.
