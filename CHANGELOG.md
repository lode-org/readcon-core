# Changelog
All notable changes to this project will be documented in this file. See [conventional commits](https://www.conventionalcommits.org/) for commit guidelines.

- - -

<!-- towncrier release notes start -->

## v0.29.0 - 2026-12-31

### Features

- Cell geometry, force norms, and unit powers now call `rgsafemath-core`
  (0.25.0). Parallel CON-bin sums merge exact superaccumulators, and
  `clippy.toml` denies raw `f64` transcendental methods.
- `readcon_core::rcso::RcsoExtended` writes and reads RCSO blobs that also hold
  masses, constraints, the cell, energy, frame index, pbc, and symbol runs,
  under the new flag bits 2 to 6.
  These are the bytes that readcon-db stores in its cooked tier.

### Bugfixes

- A 9p mount of a btrfs, ZFS, overlay, tmpfs, or parallel server is treated as
  a network filesystem and not as the filesystem of its server.
- A failed rewrite with `keep_spare=False` removes its spare file.
- A file on eCryptfs is treated as one on a network filesystem, so ranks on two
  nodes no longer read zeros in the part that the other node wrote.
- A filesystem on a block device that the library does not know, such as
  StorNext or Oracle ACFS, is treated as a network filesystem and not as a
  local disk.
- A gzip, zstd or extxyz write to a pipe, such as `/dev/stdout` or a FIFO on
  NFS, no longer fails after all bytes were written.
- A parse error of `iter_con(path, stream=True)` names its line in the file,
  and `ConFrameReader` checks `ids_persistent` across frames.
- A ranked gather whose write fails on rank 0 returns an error on every rank
  instead of blocking the job.
  On a filesystem that other nodes share, every rank syncs what it wrote before
  the rename, and a small file is read and written by rank 0 alone.
  A shared-mode read opens the file once per rank, and the gather mode replaces
  the destination with a rename.
- A scatter-mode ranked read no longer sleeps on a file lock, which could add
  30 s over several 9p clients and could block for as long as another program
  locked the file.
- A thread that ends no longer leaves parsed metadata lines in memory: all
  threads share one cache of at most 64 lines.
- A threaded write of many frames, and an extxyz write of one wide frame,
  return the error of a full disk or quota instead of blocking.
- A write no longer fails when the system refuses to map the file, and stores
  the text with plain writes instead.
- A write to NFS or SMB makes fewer requests: the class of a filesystem is not
  asked for again while a process stays on it, a large write no longer reads
  pages of the file it creates, and a ranked write opens and syncs that file
  once.
- A write to an NFS or SMB file that another node replaces or reads at the same
  time tries the last rename again instead of failing.
- CON-bin, extxyz, PDB and ranked shared-mode reads start again when another
  node replaced the file and the read fails with `ESTALE`; the ranks of a
  shared-mode read open the file again when one of them has the old one, and a
  CON-bin read takes its header and its columns from one open file.
- Converting a CON file to CON-bin returns the header it wrote, also when
  another process replaces the file at the same time.
- Files on network and parallel filesystems, and on FUSE without a block
  device, are read and written without a memory map, so a lost server or a full
  quota is an error and not a `SIGBUS`.
  Plain CON text and CON-bin are synced there before the rename that publishes
  them, and a whole-file read that fails with `ESTALE` is started again.
  A read of one frame reads only the start of such a file.
  Ranked writes use collective MPI-IO on Lustre, GPFS, BeeGFS, PanFS, CephFS,
  WekaFS, GFS2, and OCFS2, and gather on rank 0 on OrangeFS, NFS, SMB, and
  other network filesystems.
  Scratch names differ between nodes, a new file takes its mode from the umask,
  and a replaced file keeps its mode and group.
  The CON bytes are unchanged.
- Gzip, zstd, extxyz, and converted files, and those of `ConFrame.write_con`,
  replace the old file only when they are complete, and are written in place
  only for a symbolic link, a pipe, a device, a directory that takes no new
  file, and on Unix a file with several hard links or another owner.
- On CephFS, a stream read of a file that another node had just published could
  return no frames and no error; the reader now asks for the length of the file
  before it takes an empty read for the end.
- On Linux a write that replaces a file no longer fails after the replacement
  when another wait of the program collects the helper process first.
- Overwriting a file on an SMB share no longer deletes it on Linux kernels
  whose SMB client supports unnamed files.
- The length unit `a0` is stored as `bohr`.
  Its value is the same, and the bytes of a frame that is written with `a0`
  change.
  A frame whose units name `electron_charge` can be written. It was refused as
  `InvalidUnits`.
- The natural time unit is recognised in every accepted spelling, such as
  `(u*angstrom^2/eV)^0.5` or `(Da*Å^2/eV)^0.5`.
  It is stored as `(u*Å^2/eV)^0.5` on CON major 4 and as
  `(amu*angstrom^2/eV)^0.5` on major 3 and earlier.
  Before, 29 of the 30 spellings with `u`, `Da`, or `dalton` were stored as `(u
  * angstrom^2 / eV) ^0.5`, so the bytes of a frame that is written with one of
  them change.
  `is_natural_time_spelling` and the `override_unit` of
  `velocity_file_time_unit` accept the same spellings, and Python no longer
  warns that such a label on major 3 is not applied.
- Threaded and ranked writes to OrangeFS store a file from front to back on one
  thread, because the Linux client can lose a range that is written out of
  order.
- `count_frames` and the C frame iterator no longer hold a whole plain file
  over 128 MiB in memory on a filesystem where files are not mapped.
- `rcso::decode_batch` no longer reserves memory for the blob count that a
  damaged RCSB envelope claims.
  A count near `u32::MAX` asked for about 100 GB before the first blob was
  read.

### Misc

- On Linux a new plain CON text file gets its name from one `linkat`, and only
  a replaced file starts the helper process that links and renames.
- On Linux the helper process that replaces a file uses the memory of the
  writer instead of a copy of its page tables.


## v0.28.0 - 2026-12-29

### Features

- `read_column_slabs(path, n_threads=1)` reads a CON file whose frames
  share one atom count into one array per column: positions, masses,
  fixed flags, cell, ids, atomic numbers, and every section some frame
  carries. The values match `read_con`, and a frame without a section is
  zero there, as in `columns()`. A bad file raises the error `read_con`
  raises, with its line and frame. Unequal atom counts raise the
  `ValueError` of `columns()`. A file with no frames gives empty arrays.
  Standard files are streamed, so peak memory stays near `read_con`.

### Bugfixes

- A chemfiles import of a LAMMPS dump with a type and an element column names
  the atoms by element.
  It named them by type number. Without an element the number stays the symbol,
  and Python gives a `UserWarning`.
- A chemfiles import of a LAMMPS dump with an element column and no mass column
  gives each atom the standard mass of its element.
  Every atom had mass 1. A mass in the file still counts, also a mass of 1. A
  dump with types alone still gives mass 1, because nothing in it tells the
  element.
- Python `write_con_string` with `start` or `stop` gives the `spec_version`
  warning only for the frames that it writes.
- The Python coverage run builds readcon with the `zstd` feature, so the
  compressed extended XYZ tests can write `.zst` files.
  The coverage environment `.venv-coverage-python` is ignored, and the
  release-rerun test copies an untracked directory instead of failing on it.
- The `ase-readcon` plugin reads a file without a `pbc` key as periodic on
  every route, as the format says.
  A read of the whole file gave no periodic direction, and a read of some
  frames gave three.
- The cross-binding rewrite check starts Open MPI when it runs as root.
- The docs export keeps its private ox-rst directory in the temporary directory
  Emacs already uses.
- When `c++` is clang, the chemfiles build from sources finds GCC's C++
  headers, and the rust-lld link of the static library finds `libstdc++`.
- `ase convert` through the `ase-readcon` plugin turns a `.con` file into
  extended XYZ, also when it has an energy.
  The plugin gives `atom_id` as signed integers, because ASE writes no unsigned
  ones.
  It no longer repeats the energy in `atoms.info["energy"]`, which ASE's writer
  refuses. Use `atoms.get_potential_energy()`. `to_ase()` keeps both.
- `read_column_slabs` keeps one coordinate frame on one thread at or under the
  peak memory of `read_con` at 20,000 and 70,000 atoms.
  The line window stays at 8 KiB and is taken before the columns, and a frame
  under 700 KiB is read in one pass whatever its atom count.
  A larger plain file of repeated coordinate frames continues from the first
  painted frame instead of reading the file again.
- `read_con` keeps a charge, spin, energy, or magmom section declared
  before velocities or forces. The values used to be dropped from the
  atoms without an error.
- `scripts/source-date-epoch.sh` reads the commit date when the global git
  config cannot be written. It marks the checkout as `safe.directory` on
  each git lookup instead of saving that setting in the global config.
- `meson install --tags runtime` installs `libreadcon_core.dylib` on macOS.
  Meson leaves `.dylib` untagged, so macOS `--tags=runtime` wheels omitted it.

### Improved Documentation

- The Org export keeps the committed spacing and numbering of the manual pages
  across Org 9.3 and Org 9.7.
- The manual pages carry a description and share one structure preview image
  for link cards.

### Misc

- Closing or merging a pull request cancels its workflow runs.
  The closed run starts no job.
- The MPI bindings check uses the compiler wrappers of the chosen launcher.
- The Python coverage report drops raw profiles that rustc's llvm-profdata
  cannot merge.
  A profile from another LLVM version stopped the whole merge.
- The benchmark noise check accepts a memory peak of 0.
  No change on a zero peak stays inside the band.
  The path-read timing writes a valid file before it reads it.
- The release dist archives are built on the runners without a container.


## v0.27.4 - 2026-12-25

### Deprecations and Removals

- There are no wheels for free-threaded Python 3.13 any more, because PyO3 0.29
  supports the free-threaded build only from Python 3.14 on. A source build
  stops there too. The wheels for free-threaded Python 3.14 and for Python 3.13
  with the global interpreter lock stay.

### Features

- Python `write_coords` takes an optional `metadata` list with one line-2 dict
  per frame, and `read_coords` returns that list under `metadata`.
  Without it the file is the same as before.

### Bugfixes

- The Meson wrap for the C++ sources records the SHA-256 of the published `readcon-core-cxx-0.27.4.tar.gz`.

- The rlib consumer test takes its pyo3 version from Cargo.toml, so
  the offline consumer build uses the pyo3 this crate already fetched.

- The machine-path check accepts the archiver probe in the shared Meson
  cargo helper.
  That probe makes a scratch directory and removes it.
  The helper stays the shared copy.

- A Linux build with the `chemfiles` feature no longer stops with SIGFPE on the
  first chemfiles frame when LLD links it, including a C link of
  `libreadcon_core.a`.
- A parsed .convel frame keeps the velocities of its surviving atoms when
  atoms are added or removed.
  A resize changes the atom count before the velocity column is rebuilt.
  The slot check kept a velocity only while the column had one row per
  atom, so every surviving atom lost its velocity.
  A slot that still addresses the column now keeps its value.
  An atom added after the read has no velocity of its own, and its row in
  the velocity column is zero.
- The mimalloc allocator stops its hugepage-file scan at the bytes it read.
- The `readcon-con` format of `ase-readcon` keeps the data of every image.
  A read of a whole file gave each image the energy, the `info` and the periodic
  flags of the first one.
  A write lost the energy and the forces of the calculator, and for one element
  also `info`, the periodic flags, the direction of the cell vectors and the
  constraints of every image but the first.
  A write stores the results the calculator already has and starts no
  calculation in an ASE `Calculator`.
- A chemfiles import keeps every mass of a symbol. It used to give all atoms of
  a symbol one mass, so a structure with H and D came out with H alone or D
  alone. An atom without a mass takes the mass of its symbol, as before.
- `ConFrame.from_ase` stores the energy of the attached calculator. It used to
  drop it without a warning. The forces are stored as the calculator returns
  them: an atom held by a constraint used to get a force of 0. A calculation
  that fails now gives a `RuntimeWarning`.
- A frame can hold H and D together. `ConFrameBuilder::build`, and with it
  `ConFrame.from_ase` and every write of a built frame, gives each mass of a
  symbol its own type block instead of returning `MassMismatch`. The symbol
  stays `H`, so the blocks need no newer reader. `MassMismatch` now means that
  one atom of a symbol has no positive mass while another has one.
  `reorder_like`, `write_coords` and the ASE `readcon-con` writer no longer give
  an atom the mass of an earlier atom with the same symbol.
- `minimum_image_displacements` and `minimum_image_delta` return the shortest
  image when all three axes are periodic.
  They rounded each fraction, which is the shortest image only in a cell with
  perpendicular vectors.
  In a hexagonal cell about a sixth of random pairs came out too long.
  In the primitive cells of the face-centred and body-centred cubic lattices
  about a quarter did, and in a strongly slanted cell nearly all.
  A cube or an orthorhombic cell gives the same numbers as before.
- Python `write_con` keeps a `spec_version` that was set on a frame of a
  `read_con` result. It wrote the version of the file that was read, so
  `frames[0].spec_version = 3` had no effect.
  A write of a frame whose `spec_version` was set to 1 or 2 gives a
  `UserWarning`, because such a file is version 4. `write_con` also no longer
  loses the first frame of a generator.

### Improved Documentation

- The manual links to its public dashboard, usage figures and citations and
  lets readers display one sentence per line.

### Misc

- readcon-core requires Rust 1.91.1, and its CI, Meson and pixi toolchains use
  1.91.1.
  The cxx packager stays on 1.88.0.
  The wrap records the digest of this tree.


## v0.27.3 - 2026-12-23

### Features

- Python `write_columns` takes an optional `spec_patch`.
  When set, the header carries that `con_spec_patch`.
  When omitted, the file is the same as before.
  `spec_version=3` with `spec_patch` raises `ValueError`, as a major 3
  header has no patch.
- Writers stamp `con_spec_patch` 6 on a new frame.
  That patch is the patch of specification text 4.0.6.
  A reader accepts a frame stamped with any earlier patch.

### Bugfixes

- A frame whose `lattice_vectors` hold a vector of length zero can be
  written.
  A slab or a wire has such a vector.
  The angles at it are written as 90, as `from_ase` writes them. They came
  out as NaN before, and the writer refused the frame.
  The chemfiles import takes such a triclinic cell as well.
- A gzip or zstd named pipe no longer hangs the Python `read_extxyz`
  reader.
  It read the first bytes of the path, closed the handle and opened the
  path again for the decoder.
  A second open of a pipe waits for a new writer, so the call never
  returned.
  When a writer was still attached, the second open read a stream with its
  first bytes gone and failed with a number error.
  The scan is now `scan_extxyz_path`.
  It keeps a pipe on one handle, reads until end of input and inflates the
  buffered bytes.
  A gzip magic split across two writes is no longer read as text.
  A regular file keeps its single probe read, its reopen for gzip and zstd,
  its map and the same errors.
  The frame readers `read_all_frames`, `read_all_frames_with_threads`
  with one thread and `ConFrameReader::open` already read a pipe once.
  New tests pin that for plain, gzip, split gzip magic, truncated gzip and
  zstd input.
- A gzip or zstd named pipe no longer hangs the path readers behind the
  iterator API.
  `read_con_file_iterator`, `read_first_frame`, `read_nth_frame`,
  `count_frames` and `read_all_frames_with_threads` with two or more
  threads probed four bytes, closed the handle and opened the path again
  for the decoder.
  A second open of a pipe waits for a new writer, so these calls never
  returned.
  The Julia binding and the C++ wrapper call `read_con_file_iterator` and
  hung the same way.
  `read_bytes_owned` now keeps a pipe on one handle and inflates the
  buffered bytes.
  The probe reads until four bytes or end of input, so a short first read
  cannot hide the magic bytes.
  Four zstd magic bytes alone, on a build without the `zstd` feature,
  return the unsupported error at once.
  A regular file keeps its single probe read and its reopen for gzip and
  zstd, with the same errors.
- A scan of an extended XYZ `species:S:1:pos:R:3` file with 2 workers
  now keeps a NaN or infinite coordinate and ignores a field after the
  last column, as 1 worker does.
  It refused such a line, so 2 workers failed on a file that 1 worker
  read.
  Both worker counts now give the same positions and species for it.
- A write keeps a velocity, force, energy, charge, spin, magnetic moment,
  displacement or spread that only an atom after the first carries.
  The writer looked at the first atom alone and left the section out.
- A shared library that links readcon-core on Linux exports the C names of
  its Rust crates again.
  Since 0.25.0 the build script asked the linker to hide the names of every
  archive, and cargo hands that argument on to the shared library of a
  dependent crate.
  Its own C functions stayed, but those of readcon-core with `capi` and of
  every other crate were gone.
- On a Linux kernel before 5.14, which has no `MADV_POPULATE_READ`, the CON-bin
  reader returns an error for a range that is not mapped, as it does on a newer
  kernel. It read the page and ended in a segmentation fault.
- The PDB scan refuses a number that stops inside its token.
  It read `1e2.3` as `100` and `1d0` as `1` in an `ATOM` coordinate and
  in a `CRYST1` number.
  A number must now end at the end of its field or at whitespace, as in
  the extended XYZ scan.
- The chemfiles import keeps forces.
  The column `forces` or `force` of an extended XYZ file becomes the
  `forces` section of the frame when every atom has it. It was left in the
  per-atom property bag, so `has_forces()` was false and an export dropped
  them.
  Imported velocities and forces also fill the frame's columns.
  `ConFrame::velocities` had no rows after an import, although each atom had
  its velocity.
- The chemfiles import sets `pbc` for each axis.
  An axis whose cell vector has length zero is open, and so is an axis that
  the `pbc` of an extended XYZ comment line calls open.
  A frame with any cell came in as periodic along all three axes, and the
  text of the comment line was kept as `chemfiles::pbc`.
  That key is now left only for a text that is not made of logicals, or
  that calls an axis without a cell vector periodic.
- The chemfiles import stores the vectors of a triclinic cell as the rows
  of `lattice_vectors`.
  It stored the matrix transposed, so a tilted cell came in with other
  vectors than the file has.
  A cell with three right angles along the axes was not affected.
- The energy of an extended XYZ frame that comes in through chemfiles is a
  number.
  So are the time, the time step, the maximum force, the convergence
  thresholds, and the frame, bead and band index. `converged` is a boolean.
  The values of the comment line arrive as text, and the import kept them
  as `chemfiles::energy` and so on, so `energy()` found nothing.
  A text that is not a finite number stays under that key.
  A file with both `energy` and `total_energy` always gives the first as
  the energy.
- The extended XYZ scan finds `Properties=` and `Lattice=` only outside the
  quoted values of the comment line.
  Such a word inside an earlier value, as in
  `comment="Properties=species:S:1:pos:R:3 relaxed"`, won over the real key,
  and one worker then dropped the columns it did not list, forces for
  example, without an error.
- The extended XYZ scan gives a decimal with 15 or more digits after the
  point the bits of `str::parse`.
  The last bit could differ, because the digits were rounded twice.
- The extended XYZ scan refuses a number that stops inside its token, with
  one worker as with two.
  One worker read `1e2.3` as `100`, a lattice entry `1foo` as `1` and an
  atom count `2abc` as `2`.
- The metadata schema names `con_spec_patch`.
  It is an integer from 0 through 18446744073709551615.
  That matches CON line 2, clauses 15 and 22.
- The metadata schema types `bonds` order as an integer with
  endpoints -9223372036854775808 and 9223372036854775807.
  CON line 2, clause 24, says that the schema is informative and the
  clauses decide.
  Those endpoints are not an exact match for the strict check.
  Some integers just below the minimum still validate.
  A fractional order such as `1.5` no longer validates.
- `read_all_frames_indexed` opens a named pipe once. After that
  read, a gzip pipe whose text is not UTF-8, or whose index span
  is not one frame, used to be opened again. A zstd pipe does the
  same when the `zstd` feature is on. A plain pipe that is not
  UTF-8 did too. The second open waits for a new writer, so the
  read never returned. The bytes from the first read stay on that
  error, and the pipe is parsed from them. A regular file is still
  opened again for that second parse, with the same error.
- `read_all_frames` opens a named pipe once. The probe reads until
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
- `read_all_frames`, and `read_all_frames_with_threads` and
  `read_all_frames_located` with one thread, no longer open a plain
  pipe a second time when its reported length is not 0. macOS reports
  the bytes queued in a pipe opened through `/dev/fd`, such as
  `/dev/stdin` or a shell `<(...)`, as its length. The reader closed
  the handle that took the four probe bytes and opened the path again,
  so the first header line lost those bytes. A plain regular file up
  to 128 MiB is still opened again for its one-buffer read.


## v0.27.2 - 2026-12-17

### Bugfixes

- A non-finite number under `bonds`, such as an index `1e999`, is
  `InvalidMetadataJson` on line 2. That class also comes before a
  missing `con_spec_version`. CON line 2, clause 19, names the reserved
  keys that must hold a finite number.
- A version 2 line whose length or energy unit has the wrong dimension
  is `InvalidUnits` on line 2. So is a unit spelling the specification
  does not list, such as `furlong` or an empty string, which was also
  accepted before. The same units with another key were already that
  class. The two lines now agree, including when `con_spec_minor` is
  present. A stock line `{"con_spec_version":2}` is unchanged.


## v0.27.1 - 2026-12-17

### Bugfixes

- Reading one field of an `AtomView` copies that field. It no longer
  builds a snapshot of the symbol and every other column.

  An `Atom` field other than the coordinates is the class field
  getter when the global interpreter lock is held. `x`, `y`, and `z`
  still read the live buffer. A free-threaded build waits for a
  writer. A store through `Atom`, the view, or `xyz` is what the
  next read returns.
- The Coverage job puts only `capnp` from the pixi environment on `PATH`.
  Conda `cargo` no longer hides rustup, so the cxx archive is packaged
  with toolchain `1.88.0` and matches the recorded wrap pin.
- When `read_all_frames_phased` opens a named pipe, it fills the
  probe until four bytes or end of file and keeps those bytes on
  that handle.

  A plain pipe with fewer than two threads goes through the window
  reader. The probed bytes are the prefix and the length passed down
  is zero, matching `stream_frames` for a plain pipe. Two or more
  threads read the chained bytes into one buffer. A gzip or zstd
  pipe on this path uses that buffer with `compressed_bytes_phased`.

  A plain file from one byte through 128 MiB is opened three times
  with `O_RDONLY` on the serial path. `Some(2)` opens that file
  twice. A broken symlink is opened twice, and both opens return
  `ENOENT`.
- When `read_all_frames` holds the rest of a plain CON file over 128 MiB
  in one buffer, such as one frame that runs to EOF, it confirms EOF with
  a one-byte read. It no longer zero-fills another 8 MiB window for a
  read that returns nothing, and peak memory is about 4 MB lower.
- When `read_all_frames` reads a plain CON file over 128 MiB in windows,
  a box-length or angle token that cannot become a number now stops the
  read in the window that holds it.
  It no longer reads a long run of data after that token.
  An unfinished token of 256 bytes or more is reported by its shortest
  leading part that cannot become a number, not by the whole run.
- `ConFrameReader` and `readcon.iter_con(path, stream=True)` report
  `IncompleteFrame` for a short legacy tail at EOF when the input ends
  exactly where a read stops, as `ConFrameIterator::from_bytes` does.
  They reported `InvalidNumberFormat` before.
- `stream_reader` reads the next window when an unfinished box or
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


## v0.27.0 - 2026-12-16

### Bugfixes

- A blank symbol line can still complete a legacy velocity block.
- A legacy tail cut off at EOF, fewer than six lines from its blank line
  to the end of the file, reports `IncompleteFrame` from
  `ConFrameIterator::next`, `read_all_frames` and `frames_from_bytes`,
  matching `forward`. That covers a short velocity block, a `Forces`
  label and a four-field row. The Python exception changes from
  `InvalidNumberFormat` to `IncompleteFrame`; both subclass `ConError`.
  The C status stays `RKR_STATUS_PARSE_ERROR`. A malformed number with
  a later frame stays `InvalidNumberFormat`.
- A negative `con_spec_version` integer is `UnsupportedVersion`.
- A three-line `abc` header stays `InvalidNumberFormat` while more
  input can arrive, and that read does not set `need_more`.
  `IncompleteFrame` is the EOF class of a short legacy velocity tail.
- In `validate` mode, an angle outside (0, 180) is reported before a
  later count error.
- In `validate` mode, cell lengths are checked on the box line before
  the count line.
- Major 3 minor 1 reports unknown section `stress` as `UnknownSection`.
- Reading a plain CON file over 128 MiB by path no longer fails with
  `InvalidNumberFormat` when an 8 MiB read ends on a zero-atom count
  line, or on that frame's first blank tail line. The frame is kept.
- Reading a plain CON file over 128 MiB by path no longer fails with
  `InvalidNumberFormat` when an 8 MiB read ends right after a frame's
  last coordinate row; the legacy velocity block is kept.
- Reading a plain CON file over 128 MiB with `read_all_frames` no longer
  reparses a legacy velocity block on every 8 MiB read when the block
  is longer than one read. A finished line that is not a five-field
  velocity row stops that read.
- With no `sections` key, an incomplete velocity blank is the next
  frame.
- `IncompleteFrame` at EOF is limited to a short legacy tail after a
  frame with no `sections` key. A short frame after `sections: []`, and
  a first frame whose line 3 is not a number, report
  `InvalidNumberFormat`.


## v0.26.1 - 2026-12-08

### Improved Documentation

- Dropped unused `myst-parser` from the Org-mode Sphinx documentation build.


## v0.26.0 - 2026-12-05

### Features

- read_chemfiles takes n_threads, and rkr_read_chemfiles_n_threads and a C++
  read_chemfiles overload take the same count. It sets the species-scan workers
  for a frame of at least 65536 atoms without velocities. None or 0 uses the
  machine count capped at 8, 1 is one worker, and a larger count is capped at
  64.

### Bugfixes

- A Python gzip or zstd write with n_threads=1 compresses its members on the
  calling thread. It used to treat 1 as unset and start one deflate worker per
  core. None and 0 still use the machine default.
- A chemfiles frame of at least 65536 atoms gets the same kind masses at every
  scan worker count. When atoms of one symbol had different masses and an empty
  atomic type, a later scan range could replace the mass that the serial scan
  keeps.
- A one-thread compressed read inflates indexed gzip and zstd members in
  parallel again. An unset decode budget caps inflate workers at the available
  cores for a one-thread read, for Rust stream_frames, and for C reads. On a
  one-thread compressed read, decode_threads=1 uses one streaming decoder on
  the calling thread. When decode_threads is set and at least 2, and n_threads
  is set, the parse count is the maximum of the two.


## v0.25.1 - 2026-12-04

### Bugfixes

- Build Linux x86-64 and AArch64 wheels for free-threaded CPython 3.13 and exercise each installed wheel with a CON frame.
- The readcon and readcon-chemfiles source distributions include the vendored
  metatensor-sys dependency so Cargo can resolve the package when installing
  from source.


## v0.25.0 - 2026-12-03

### Breaking

- The library CON spec major is 4, up from 3. `units.time` is
  authoritative for velocities (CON-units.10). Writers emit canonical
  names (`angstrom`, `eV`) and, when a frame has velocities,
  `units.time`. Spec v3 does not trust `units.time`.

- **Rust API:** `AtomDatum` stores no coordinates and no pointer.
  `ConFrame::xyz_at`, `x_at`, `y_at`, and `z_at` copy the row of
  `positions` at that atom's index in `atom_data`. `set_xyz_at`,
  `set_x_at`, `set_y_at`, and `set_z_at` write that row. A store through
  the column is the value those accessors return. Cloning a frame shares
  the column until a write copies it. Replacing `positions` is what a
  later accessor reads. `AtomDatum`'s `x`, `y`, and `z` getters and
  setters are removed. `PartialEq` for `AtomDatum` ignores coordinates.
  `AtomDatum::coords` discards its xyz arguments.
  `con_frame_from_atom_data` takes a `coords` argument.
  `format_coordinate_lines` takes a `coords` argument. `write_frame`
  returns `InvalidCount` when the header atom count and the atom list
  disagree.
- **C ABI:** function signatures are unchanged. `rkr_frame_xyz_view` still
  borrows the positions column. Per-atom coordinates (`CAtom` `x`/`y`/`z`)
  are a copy of that row at export. `rkr_frame_positions_from_dlpack`
  writes the imported rows onto the column.
- **Python:** `ConFrame.xyz`, `atoms[i].x`, and `write_con` keep their
  call shape. `read_con` and `iter_con` move a contiguous f64 column
  into the NumPy array and drop the parsed column. `coords_array`
  returns a fresh array read from that live column. `to_ase`,
  `reorder_like`, and `minimum_image_displacements` each copy one
  private column. `write_con` snapshots the slab when Python can
  store into it, and borrows it otherwise. A string write copies
  the borrowed row onto the cloned frame. Once the atom list exists,
  writes read that list, so an edit, pop, or append keeps each atom's
  coordinates with its metadata. Gzip and zstd fused writes read the
  borrowed column. A float32 column is promoted into that array.
- **Rust API:** `FrameHeader::set_lattice_vectors` now returns
  `Result<(), ParseError>` instead of `()`. It returns
  `ParseError::NonFiniteValue` for a NaN or infinite component and leaves the
  header as it was. Every caller must handle or `unwrap` the result. A call
  that ignored the old unit return still compiles, but `#[must_use]` on
  `Result` warns, and the error is dropped.
- **Rust API:** the extended-XYZ and PDB scanners and writers
  (`extxyz_scan::tables_from_extxyz_bytes`, `tables_from_extxyz_bytes_reporting`,
  `tables_from_extxyz_path`, `lattice_from_cell`, `extxyz_bytes`,
  `extxyz_bytes_with_threads`, `extxyz_path_with_threads`,
  `tables_to_extxyz_bytes`, `write_extxyz_path`, and
  `pdb_scan::tables_from_pdb_bytes`) and the Cap'n Proto converters
  (`rpc::convert::fill_frame_builder`, `frame_from_reader`) return
  `error::ConvertError` instead of `String`. A non-finite cell is
  `ConvertError::Parse(ParseError::NonFiniteValue)`; every other failure is
  `ConvertError::Message` with the text it had before. The new
  `extxyz_scan::scan_extxyz_bytes` and `pdb_scan::scan_pdb_path` are the typed
  forms of `tables_from_extxyz_bytes_with_threads` and `tables_from_pdb_path`,
  which still return the error as text. `ConvertError` converts into that
  `String`, and `ParseError::from_cell_text` recovers the cell error from it.
  `rpc::convert::name_frame` is removed; use `ConvertError::in_frame`.
- **Rust API:** `rpc::client::RpcClient::write_frames` and `parse_bytes`
  return a boxed `ConvertError` for a non-finite number, in a cell or, from
  the server, in an atom row. Downcast the `Box<dyn Error>` to read it. The
  server names the frame of a `.con` file it cannot parse.
- **C API:** `rkr_frame_new` returns NULL, with `RKR_STATUS_PARSE_ERROR` in
  `rkr_last_error`, for a NaN or infinite `cell` or `angles` entry. It used to
  return a builder that carried the value. Check the pointer before
  `rkr_frame_add_atom`.
- **C ABI:** `RKR_ABI_VERSION_MAJOR` is 2, `RKR_ABI_VERSION_MINOR` 0, and
  `RKR_ABI_LAYOUT_REVISION` 0, for the `rkr_frame_new` change above. A host
  that checks for major 1 must be rebuilt. The rpc compatibility stamp carries
  the major, so a 2.x server refuses a 1.x client and the reverse.
- **Python:** `ConFrame(...)`, `from_ase`, the column writers, and `write_con`
  raise `readcon.NonFiniteValue` (a `ValueError`) for a NaN or infinite cell
  where they used to accept it. `NonFiniteValue` is already the error for a
  non-finite number in a `.con` file.
- **Julia:** every `ConFrame` constructor throws `ReadCon.NonFiniteValue`
  for a NaN or infinite `cell` or `angles` entry, where it used to build the
  frame. `err.field` names the entry with Julia's 1-based index (`cell[2]`)
  and `err.value` holds it. `write_con` can no longer be handed such a frame.

- **C ABI / Rust API:** default builds no longer compile `readcon_core::ffi`
  or export any unmangled C ABI symbols (`rkr_*` as well as legacy
  `create_writer_*_c`, `read_con_*_iterator`, `con_frame_iterator_*`, and
  `free_*` entry points — previously `pub mod ffi` was compiled unconditionally
  even though `capi = []` was off by default, causing duplicate-symbol link
  clashes when two versions of `readcon-core` linked into one Rust binary).
  Pure Rust `rlib` consumers are unaffected, and Python wheels remain unaffected
  for Python callers (the extension module now exports only `PyInit_readcon`
  with no C ABI symbols); C, C++, Fortran, Julia, and `cargo-c` consumers that
  link `libreadcon_core` or import `readcon_core::ffi` must enable the `capi`
  feature:
  - **Cargo (direct / Rust / Julia / Fortran):** pass `--features capi` (for
    example `cargo build --release --features capi`,
    `cargo build --release --features capi,chemfiles`,
    `cargo build --release --features capi,mpi`, or in `Cargo.toml`
    `features = ["capi"]`; Fortran test script:
    `READCON_FORTRAN_FEATURES=capi,chemfiles scripts/run_fortran_tests.sh`).
  - **CMake:** `CMakeLists.txt` enables `capi` automatically for both shared
    (`--features=capi,mimalloc-allocator`) and static
    (`--features=capi,static_system_alloc`) targets (`cmake -S . -B build`,
    optional extras via `-DREADCON_CORE_CARGO_FEATURES="chemfiles zstd"`).
  - **Meson:** `scripts/meson_cargo_build.py` enables `capi` automatically for
    both shared and static targets (`meson setup build`, optional extras via
    `-Dcargo_features=chemfiles,zstd`).
  - **cargo-c:** `cargo cbuild --release --features capi` /
    `cargo cinstall --release --features capi --prefix=$PREFIX` (`cargo-c` also
    enables the `capi` feature automatically when declared in `[features]`).

- **Rust API:** `array::Array::as_dlpack` on `Arc<RwLock<ArrayD<T>>>`
  returns a read-only tensor over the array's buffer instead of a copy, and
  holds a read lock until the tensor is deleted. Meanwhile `try_write`
  fails and `write` blocks; `write` on a thread that still holds a live
  tensor blocks forever. While a writer waits, std's `RwLock` admits no new
  reader, so a new export returns an error until the writer is done.
  Exporting while a writer holds the lock is an error, as before. Delete
  each tensor once: its deleter frees the tensor, so a second call is a
  use-after-free.

- **Python:** for a frame from a read, `vel`, `frc` and `mass_column` are
  read-only NumPy views of the parsed columns instead of fresh writeable
  copies. Until `frame.atoms` is first used, `velocities_array()`,
  `forces_array()`, `displacements_array()`, `spreads_array()`,
  `energies_array()` and `atom_ids_array()` return the same kind of view.
  Each view's `base` is one `readcon._FrameColumns` object per frame that
  shares the frame's columns, so no array is copied and no `Atom` object
  is built; `has_velocities`, `has_forces`, `has_displacements` and
  `has_spreads` likewise no longer build the atom list. A store into one of
  these views raises `ValueError`; call `.copy()` for a writeable array.
  Values and dtypes are unchanged. After `frame.atoms` has been built the
  `*_array()` methods walk it and return writeable copies, as before, so
  Atom edits still show up. `coords_array()` still returns a fresh copy.
  DLPack: `np.from_dlpack(view)` and other DLPack 1.0 consumers import a
  read-only view without a copy, but a consumer that calls `__dlpack__()`
  without `max_version` gets NumPy's `BufferError` for a read-only array;
  pass `view.copy()` to such a consumer.

### Features

- A ranked write gathers each rank's byte length and frame count in one
  `MPI_Allgather`. Each rank stores into a fresh file. Rank 0 renames that
  file onto the path only after every byte is stored, then one gather of the
  frame offsets and block hashes writes the `.rcidx` sidecar. Spare reuse is
  opt-in through the same `rewrite` / `keep_spare` switch: `write_block` and
  `write_ranked_bytes` in Rust, `write_con(..., comm=..., rewrite=True)` in
  Python, and `rkr_mpi_rewrite_block` in C. `keep_spare` parks the previous
  inode at `path.rewrite`, a second copy of the file. The default leaves no
  spare. The default store is Parallel: one pwrite per rank at the
  precomputed offsets, on every filesystem except Lustre, GPFS, BeeGFS, and
  PanFS, which use collective MPI-IO. `READCON_RANKED_WRITE` selects
  `sequential`, `parallel`, or `mpiio`. Rank 0 reads it and broadcasts the
  choice.
- `rewrite_frame_refs_to_path`, `write_con(..., rewrite=True)`, and
  `rkr_rewrite_path` replace a same-length trajectory from a spare named
  `path.rewrite`. `keep_spare=True` parks the previous inode there, which
  doubles the disk the trajectory occupies. `keep_spare=False` deletes the
  spare after the rename.
- Round-trip coordinates that are an exact decimal of at most six places are
  spelled directly. A tie takes the even last digit, the same side ryu prints,
  and a shorter place is kept when it still round-trips. Other values use ryu.
- The serial CON writer formats from the column arrays. The bytes match a
  binding rewrite, without a heap tail per atom.
- Gzip members are deflated in parallel. Formatting stays on the caller's
  thread count. Deflate uses one worker per core when the caller did not ask
  for two or more threads. The members stay independent, so a reader can
  still open them together.
- A CON-bin file can be mapped and faulted in place. `write_uniform` and
  the column writer publish that file by rename. A mapped read started
  after the rename sees the published inode, not a mapping of the file
  the rename replaced. The `conbin-reader` fuzz target checks the mapped
  reader against the copy. The `conbin-binary-spec` page describes the
  layout.

- **C ABI:** `rkr_frame_{positions,velocities,forces,atom_energies}_dlpack_ex`
  with float64 on the CPU (including NULL `opts`, and so the non-`_ex`
  velocity, force and energy exports) return a read-only tensor over the
  frame's column instead of a gathered copy, as `rkr_frame_positions_dlpack`
  already did. The tensor stays valid after the frame is freed, and
  `rkr_frame_positions_from_dlpack` copies a shared column before writing,
  so an earlier tensor keeps its values. The tensor is not a snapshot for
  Rust code that also edits the frame: the `AtomDatum` setters on a parsed
  frame write the positions column in place, so the tensor shows the edit
  and a reader on another thread races with it, while `set_energy`,
  `set_velocity(None)` and `set_force(None)` leave the column, and so the
  tensor, unchanged. Other dtypes and CUDA still copy, because they need a
  cast or a device buffer.

- **Python:** `read_con`, `read_con_string` and `read_all_frames` no longer
  copy every frame's coordinates into one slab. Each frame keeps the buffer
  its parse wrote, and those buffers move into one owner object per read
  (`readcon._PositionStore`) without a copy. `frame.xyz` is a writeable
  NumPy view of that buffer whose `base` is the owner, the same object for
  every frame of the read, so a view stays valid after the list and the
  frame are dropped. A store into `xyz` is still what a later write of the
  frame sees. `ConFrameList.columns()` now builds its `positions` array on
  the first call: a one-frame read returns the parse buffer as
  `[1, N, 3]`, and a longer read packs the frames once and then serves
  `xyz` from that array, as before. `read_first_frame` and
  `read_nth_frame` move the parse buffer into `xyz` instead of copying a
  clone of the frame. `read_con_phases()` keeps its keys; `slab_s` is now
  the time to move the buffers into the owner and `release_s` is zero.
  Builds with the `borrow-path-counts` feature export
  `binding_copy_count()`, the number of per-atom buffers the binding had to
  copy (for example a float32 column), for tests.
- **Python:** a parsed frame builds its `metadata` dict on first use (the
  `metadata` property, the `energy`-style getters, a setter or a write)
  instead of when the frame object is made. It is still one live dict per
  frame with the same contents.
- **Python:** `ConFrame.symbols` returns the chemical symbol of every atom as
  a `readcon.FrameSymbols`: one interned string per run of equal symbols,
  so a parsed frame answers from its per-type counts without building the
  `Atom` list or one string per atom. It behaves as a tuple of strings
  (length, index, slice, iteration, equality with a list or tuple, hash,
  pickle) and adds `tolist()`, `table()` (distinct symbols in order of first
  use) and `ids()` (per-atom `uint32` index into `table()`). Once
  `frame.atoms` has been built it reads the atoms, so an edited
  `Atom.symbol` shows up.
- **Python:** `read_con_string` parses the argument string's UTF-8 buffer
  in place with the GIL released, instead of copying the whole text first.
  Its `read_con_phases()` reports `open_mmap_s` as zero.

- Python `ConFrame` addition returns a new frame. The right operand
  is a `ConFrame` or an iterable of atoms. The stored order is CON
  type-group order, the same order `append` uses. Addition does not
  build the operands' `.atoms`.
- Python `ConFrame` keeps `frame[i]` views and columns on one store.
  `frame[i]` writes that store, `frame.atoms` edits keep CON type-group order,
  and `iter_con` keeps each frame's source text.
- Python atom_ids_array, velocities_array, forces_array, vel, frc,
  and mass_column read the parsed frame columns as read-only NumPy
  views until .atoms is built. A store raises ValueError. Once the atom
  list exists, those getters, composition_formula, len, and the other
  getters follow that list, including an edit, a pop, an append, or an
  insert. write_con writes the list and a metadata edit made before
  .atoms exists. frame.symbols() returns a dtype-object NumPy array from
  the interned FrameSymbols runs. ConFrameList.columns adds atom_ids,
  atomic_numbers, and symbols. iter_con_string walks CON text the caller
  already holds.
- The `conbin-reader` fuzz target reads each input with the mapped reader, the
  `pread` copy, `read_owned_f64` and `sum_mapped`.
  Where a mapped read and a copied read both succeed, they return the same
  bits.
  A column the file cannot hold still fails before `read_owned_f64` reserves
  it.
- `subframe(frame, indices)` returns the atoms of a frame at the given indices,
  in that order, as a frame of their own.
  Each atom keeps its position, symbol, mass, fixed flags, `atom_id` and its
  row of every per-atom section, the cell and the metadata are the frame's, and
  a bond is kept when both of its atoms are selected.
  It is `readcon_core::subframe` in Rust, `rkr_frame_subframe` in C,
  `ConFrame::subframe` in C++ and `readcon.subframe` in Python.
- Python `ConFrame.cell_matrix` is the `(3, 3)` lattice in angstroms.
  A stored `lattice_vectors` matrix wins; otherwise the matrix is built
  from `cell` and `angles`. `ConFrame.pbc_effective` is the three
  periodic axes, and a missing `pbc` key means fully periodic.
- `write_uniform` writes a binary64 CON-bin whose two runs come from a seed.
  `conbin_perf` times one warm-cache mapped read against the `pread` copy of
  that file.
  The header block is one host page. The payload offset stored there is that
  page size, and it has to be an 8-byte aligned address inside the file.

### Bugfixes

- A byte-order mark at the start of a later frame is rejected on the
  full parse and on the skip path. Previously only the first frame was
  rejected.

- A packed `write_con` of a frame list reused the first frame's header
  whenever the atom skeleton matched. Later frames came back with that
  frame's energy, bead, and any other metadata key. The header is reused
  only when that metadata matches too.
- The metatensor build no longer deadlocks on the cargo target-directory
  lock. The fix is a `[patch.crates-io]` of `metatensor-sys` in this
  repository. `cargo package` drops `[patch]`, so a crates.io install of
  this version still builds the published `metatensor-sys` and can
  deadlock the same way.
- The published library does not embed the build machine's path. Test
  scratch uses the tempfile crate. A conbin readahead test that needs a
  real disk uses a test-only directory under `target/` or `build/`, and
  skips when both are tmpfs.
- A trajectory of equal frames is filled straight into one coordinate slab.
  A trailing newline used to reject that tiling, and each frame was parsed
  into its own buffer. One hundred thousand frames of 32 atoms now scale
  across the requested threads.
- A failed CON-bin populate hint leaves the mapping in place, and one
  byte of each page is read so the caller still sees the file. When
  `mmap` itself fails, the file is read into a private mapping and the
  accessors return those bytes.
- An equal-frame MPI read learns the frame length on rank 0. The other
  ranks check the file length instead of mapping the whole file.
- An indexed gzip or zstd read keeps a member concatenated after the index.
  The parallel reader used to stop at the indexed slices and drop the rest,
  so it disagreed with the serial decoder. A truncated tail is still rejected.
- A million-atom frame stores each coordinate row in the column walk.
  The reader used to copy that three-float row once per atom.
- A cdylib and a Python extension build mimalloc with `local_dynamic_tls`.
  The default initial-exec TLS made `dlopen` fail with "cannot allocate
  memory in static TLS block" once the process surplus was spent. Static
  Rust binaries leave the feature off and keep initial-exec.
- The static archive uses the system allocator. Feature
  `static_system_alloc` leaves the global allocator unset, and the meson
  staticlib build enables it. A C host that links `libreadcon_core.a`
  beside another Rust staticlib then frees with one allocator. The
  cdylib keeps mimalloc.
- A coordinate line spells an exact `N.0` in `0` ..= `9999` from the integer
  table. Signed zero stays `-0.0`, the spelling ryu uses.
- Writing an unmodified frame borrows the stored atoms instead of
  rebuilding them through `add_atom`, which boxed a coordinate triple per
  atom. A million-atom chemfiles lattice was several times slower than the
  column writer of the same numbers.
- A gzip or zstd read drops the inflated text after the frames own their
  coordinates. A piped member parse that falls back to the full parser frees
  the spare atom buffer instead of leaving it resident next to the frames.
  A one-thread read inflates on that thread. Leaving the decoder budget
  unset started one thread per gzip member, and a million-atom file has
  32 of those. An indexed read still inflates each member straight into
  its output slice.

- A path write publishes only after every byte is stored. On Linux the store
  is an unnamed file, and `linkat` plus `rename` run in a helper that outlives
  the writer. macOS reserves that file with `fcntl(F_PREALLOCATE)` and
  `set_len`, because libSystem has no `posix_fallocate`. Windows extends
  the named scratch with `set_len`. Both publish by renaming that scratch.
  The published path is either the previous complete file or the finished
  new one. CON-bin uses the same publish.
- A text round trip keeps the cell, symbols, coordinates, masses, atom ids,
  fixed flags, and velocities when they were present. NaN and infinity are
  spelled and rejected on read. CON-bin version 2 stores positions, velocities
  (a missing section as zeros), forces when any frame has them, masses, the
  cell, atom ids, and the per-axis fixed flags. It does not store symbols.
  Version 1 files still open and hold positions and velocities only. binary32
  does not keep binary64 bits. CON-bin is published with the same unnamed-file
  rule as a path write.

- A NaN or infinite cell length, angle, or lattice component passed through
  every constructor and writer that took one. These entry points now refuse
  it, each with a message that names the field and, when the entry point
  knows it, the frame, such as `cell field boxl[1] of frame 1 is NaN`:
  - Rust: the `.con` text readers, the builder, the writers,
    `set_lattice_vectors`, and CON-bin return `ParseError::NonFiniteValue`.
    The extended-XYZ, PDB, and rpc paths return it inside
    `ConvertError::Parse`. Chemfiles import returns
    `ChemfilesImportError::InvalidFrame` with that error's text.
  - Python: `readcon.NonFiniteValue`.
  - C and C++: a NULL builder from `rkr_frame_new`, or a thrown
    `readcon::Error`, with `RKR_STATUS_PARSE_ERROR` and a
    `NonFiniteValue: ...` message on the error channel.
  - Fortran: an invalid builder from `new_builder`, with the same error
    channel.
  - Julia: the `ConFrame` constructors throw `ReadCon.NonFiniteValue`.
    `read_con` does not throw. It returns the frames before the one it cannot
    read and leaves the `NonFiniteValue` error, with that frame's index, for
    `ReadCon.last_error()`.

  The `.con` readers in every binding also refuse a non-finite atom
  coordinate, as before. CON-bin also refuses a cell that is finite in
  binary64 and infinite in binary32. Reading a finite cell costs nothing, and
  a finite cell round-trips bit for bit.

- **Rust API:** an atom's velocity and force are rows of the frame's
  `velocities` and `forces` columns. A write that gave a column a new
  allocation (copy on write after a clone or an export, a section repack,
  a dtype projection, `reorder_like`) left the atoms on the old block, so
  they read stale values or freed memory. Every such path now moves the
  atoms with the column, and a clone owns its own columns.
  `ConFrame::unshare_slot_columns` gives the frame a private copy of a
  column another handle shares, and `ConFrame::with_section_columns` runs
  an edit that replaces the columns and rebinds the atoms after it.
- **Python:** editing an atom's velocity or force while a NumPy view of a
  parsed column (`vel`, `frc`, `velocities_array`, `forces_array`) was
  alive wrote into the view and left the atom pointing at memory freed with
  the view. A later edit corrupted the heap. The edit now moves the frame's
  column and its atoms to a private copy first.
- **Python:** an atom view edit of a frame backed by the read slab or the
  owned `xyz` array stores one atomic double instead of writing through a
  mutable slice of the whole buffer, which raced readers on a
  free-threaded build. The slab row uses the frame's atom count, as reads
  do.
- **C ABI:** `rkr_frame_to_c_frame` and the converting velocity and force
  DLPack exports read rows from the columns, so they agree with
  `rkr_frame_velocities_f64` and `rkr_frame_forces_f64`. The borrowed
  `*_f64` accessors document how long their pointer stays valid.
- A positions column without one `(x, y, z)` row per atom (not three
  columns, too few rows, or empty while the frame holds atoms) made the
  writers, `rkr_frame_to_c_frame`, and `rkr_frame_copy_positions` panic.
  The Rust writers return `WriteError::Format(ParseError::ValidationError)`,
  and the C calls return NULL or `RKR_STATUS_VALIDATION_ERROR`. A
  Fortran-ordered coordinate block writes the same text as a row-major
  one, and `set_f64_row` writes the right row of it.
- **Rust API:** setting the velocity of an atom parsed with forces but
  no velocities dropped its force. `sync_atom_data_from_arrays` wrote
  through slots a copy on write had left on the other handle, and
  adopting a float32 velocity or force column left the atoms on the
  freed float64 buffer. The atoms keep their force, and both paths
  rebind the atoms to the frame's own columns.
- **C ABI:** `rkr_frame_copy_masses` and `rkr_frame_copy_atom_ids` read
  past a column shorter than the atom count, and
  `rkr_frame_positions_from_dlpack` panicked on a positions column that
  was not `(N, 3)`. An empty mass or id column now reads the header
  masses or the atom ids, and the other mismatches return
  `RKR_STATUS_VALIDATION_ERROR`. `rkr_frame_to_c_frame` returns NULL
  when the header type counts do not add up to the atoms instead of
  dropping the rest.
- **Python:** packing velocities or forces for a frame whose column was
  not `(N, 3)` panicked. The packer reads the atoms instead.

- **Writer:** a repeat write of two or more frames no longer corrupts memory
  when the text changed since the frames were priced. The price is keyed by
  frame address. A store into `positions`, a replaced `positions` column, a
  header edit, or a Python `read_con` list whose frames were taken out and
  whose slots were reused by a later list kept the old lengths, and the
  formatter then grew a buffer over the output mapping (a segfault, or
  `realloc(): invalid pointer`). Each group is now spelled through a bounded
  writer. A length that drifted retires the price and the write falls back to
  the unpriced path, which produces the serial bytes.
- **metatensor:** the position, velocity, force and energy blocks label
  samples with `atom_id`, and metatensor labels are `i32`. An id above
  `i32::MAX` used to be cast with `as i32`, so `2^32` became label `0`, or
  a row-index label when `0` was already taken. Such an id is now an error naming
  the atom and the id (`MTS_INVALID_PARAMETER_ERROR` in Rust; the C ABI
  block exports return `RKR_STATUS_INTERNAL_ERROR`, as for any other
  metatensor error). Ids up to `i32::MAX` keep their labels.
- Rust library builds no longer install mimalloc as the process-wide global
  allocator. The optional `mimalloc-allocator` feature is reserved for final
  readcon artifacts, and `default-features = false` removes both the mimalloc
  dependency and allocator symbol. This allows downstream binaries to link
  minimage's `capi` feature without a duplicate `mi_version` definition. The
  Python module and C shared library enable the feature with local-dynamic TLS;
  the C static archive and the compatibility `static_system_alloc` feature
  continue to use the system allocator.

- A failed `MADV_POPULATE_READ` on the default span prefetch no longer fails
  `map_file`.
  The mapping stays in place, and one byte of each page is read before the
  function returns.
  When `mmap` itself fails, the file is read into a private mapping and the
  accessors return the same values.
- A materialized frame copies its atom list under one critical section.
  On free-threaded Python 3.13 a nested list lock no longer lets one
  read mix two writes.
- Android links libc++, which is what the NDK ships. The libstdc++
  search stays on Linux, matching meson.
- Armv7 Android links libc++. The androideabi triple has no android
  component, and a Linux host does not put its libstdc++ directory on
  LIBRARY_PATH for an Android cargo target.
- CON 3 unit symbols are case-sensitive: `MEV`, `Mev`, and `mEV` are rejected,
  `meV` is millielectronvolt, and `MeV` is megaelectronvolt.
- CON-bin payload values are written and copied as little-endian.
  The on-disk bytes of a value no longer follow the host byte order.
- Meson c_link_args are passed to cargo as rustc link arguments.
  Flags other than -l are kept on the static archive. A shared
  soname is still only applied to the cdylib.
- Meson passes its C compiler on to cargo only when that command is not
  plain cc. A ccache prefix is left off, extra arguments are kept, and
  the linker variable is named for the cargo target.
- On free-threaded Python, threads sharing one `ConFrame`, its `frame.atoms`,
  its atom views, or an `Atom` from it wait for each other instead of panicking
  with `Already mutably borrowed`.
  A call that reenters a frame its own thread is still editing raises
  `RuntimeError`, as it does with the GIL.
- On two periodic axes the wrap now Gauss-reduces the periodic pair and
  searches the 9 neighbours, which can be shorter than the per-axis fractional
  wrap that three periodic axes still use. A flat 3x3 cell whose periodic pair
  is non-degenerate now wraps instead of raising SingularCell.
- Python `ConFrame.atoms.pop()` now removes and returns an atom while keeping
  the owning frame, storage-backed getters, length, and writes synchronized.
- Six-decimal coordinate formatting matches the standard formatter. The old
  scale-and-cast path drifted on short values and on magnitudes past 2^53.
- The chemfiles scan follows the libstdc++ string ABI of the linked
  libchemfiles. The prebuilt GCC 4.8 archive uses the old string, so an
  atom is 80 bytes; a from-source build uses the cxx11 string, 128 bytes.
  nm chooses the macro. A missing nm, both __cxx11 and ERKSs, or a
  CXXFLAGS -D_GLIBCXX_USE_CXX11_ABI that disagrees, fails the build.
- The libstdc++ cmake toolchain file is set for the host build only.
  A cross build keeps the target C and C++ compilers. MSVC still links
  with link.exe; cl.exe is not passed as the linker.
- Zstd and chemfiles builds name libstdc++ on Linux and libc++ on macOS.
  clang does not search GCC's libstdc++ directory, so the link used to
  fail with "cannot find -lstdc++". scripts/libstdcxx.cmake adds the
  directory g++ reports before chemfiles-sys reaches project(). The
  host g++ is not forced onto a cross compile.
- A JSON integer above `u64` is `InvalidMetadataJson` only on
  `con_spec_version`, `con_spec_minor`, and `con_spec_patch`, matched
  by exact name. The reader, the builder, RPC, and both Python metadata
  paths reject it, so it is never written, and a Python dict does not
  replace `con_spec_version` with major 4. `2^64-1` still parses. Any
  other key is unchanged, including `schema_version` `-1`. An unreserved
  `1e309` still parses on the reader.
  `rkr_frame_builder_set_metadata_json` replaces the generic `invalid JSON`
  text on `rkr_last_error` with the `ParseError` detail whenever the error
  message contains `duplicate con_spec_minor key`, `number out of range`,
  or `fits in an unsigned 64-bit integer`. That covers a duplicate
  top-level `con_spec_minor` key, a `serde_json` number out of range, an
  integer above `u64` on `con_spec_version`, `con_spec_minor`, or
  `con_spec_patch`, and any other parsed non-`u64` value on
  `con_spec_minor` or `con_spec_patch` (such as a negative, `-0`, a
  fraction, an exponent, a string, a boolean, `null`, an array, or an
  object). JSON failures whose message contains none of those three
  phrases keep `invalid JSON`, including syntax errors such as `00`,
  other `con_spec_version` errors (such as `-1`, `1.5`, `"4"`, or an
  unsupported major), and other schema errors such as `ids_persistent`.
- Julia no longer feeds a synthesized `con_spec_version` 1 back into the
  frame builder. On a spec-version 1 frame whose top-level token is `1`,
  the rewrite drops that member before
  `rkr_frame_builder_set_metadata_json`. `con_spec_minor` above `u64` is
  rejected instead of saturating to `typemax(UInt64)`, and
  `con_spec_patch` above `u64` is rejected by the builder instead of
  being stripped on a major below 4.
- The shipped C header `CON_SPEC_VERSION` is 4, the same value as
  `RKR_CON_SPEC_VERSION` and the crate constant. Downstream gpridge
  compared written frames to the stale macro.

### Improved Documentation

- The page `conbin-binary-spec` describes the layout that
  `readcon_core::conbin` writes and reads.
  It covers the host-page header, the little-endian position and velocity runs,
  and what each reader checks.
- `_atom_list_race` and the helpers that drive it are compiled only with
  the `race-hooks` feature. Release wheels do not export them. The Python
  CI jobs and `pixi run python-test` enable the feature.

### Deprecations and Removals

- The `paper/` directory moved out of this repository. The CPC paper
  lives in a separate repository. This tree no longer carries the
  manuscript, its pixi tasks, or its workflow.

### Misc

- CI rebuilds the slim cxx archive and fails when the wrap pin does not match
  that tree. A change that touches only `bench/**` does not run the job.

## v0.23.2 - 2026-11-14

### Bugfixes

- A one-thread position read no longer reserves the declared atom count before
  it counts coordinate rows. The reservation is the smaller of that count and
  the rows the remaining bytes can hold, so a header of 50 million atoms over
  one row does not ask for about 1.2 GiB.
- The Release host step attaches the cargo-dist archives when wheels, the cxx
  upload, or the clib upload already created the GitHub Release. It creates the
  release only when the tag has none, then uploads with `--clobber` and edits
  the notes. A second run does the same work.
- The prebuilt C ABI tarball ships `include/readcon-core-version.h`.
  `readcon-core.h` includes that header, and a compile against the previous
  tarball failed because the file was absent.


## v0.23.1 - 2026-11-14

### Bugfixes

- A CON-bin column the file cannot hold is rejected. The reader used to reserve
  both binary64 columns from the header first, so a 40-byte header declaring
  50000000 atoms asked for 1.2 GiB.
- The perf23 CON-bin bench records one read. The warm clock still loops, and
  the sample is that sum divided by the loop count, instead of the sum itself.
- This release publishes the cargo-dist archives. The v0.23.0 Windows link
  failed, so those archives were not uploaded, and that tag stays as published.
- Windows builds use flate2's pure-Rust backend, so the cargo-dist Windows
  asset links. cargo-dist 0.28 keeps the static CRT, and zlib-ng's cmake
  objects import `__imp__wassert`. Other targets stay on zlib-ng.

### Misc

- Rust sources match rustfmt 1.88, and Python sources match ruff 0.15.2.


## v0.23.0 - 2026-11-12

### Features

- An MPI read tiles equal frames even when the file ends in whitespace, and
  splits one frame by atom lines. A ranked write defaults to Parallel: one
  pwrite per rank at the offsets from the layout pass, on every filesystem
  except Lustre, GPFS, BeeGFS, and PanFS, which use collective MPI-IO.
  `READCON_RANKED_WRITE` selects `sequential`, `parallel`, or `mpiio`. Rank 0
  reads that variable and broadcasts the choice. The file matches the serial
  writer.
- Threaded CON and extended XYZ reads and writes split frames, or the atoms of
  one wide frame, across the requested workers. A uniform extended XYZ file is
  one scan. Mixed symbols, or a header that changes from frame to frame, stay
  on the general scan.
- An extended XYZ frame of 4096 atoms or more returns `species` as
  `SpeciesFrames`, an immutable sequence of `SpeciesRow` views over interned
  symbols. `species.ids()` is the `(frames, atoms)` id array. A row supports
  len, index, iteration, slicing, equality with a tuple or a list, pickling,
  and hashing. A shorter frame is still a tuple.
- Compressed CON and extended XYZ read and write gzip (`.gz`) and zstd
  (`.zst`). A wide file is split into independent members with an index, so a
  read inflates those members together. `ConFrameReader` streams a compressed
  file one frame at a time. The default Python wheel is built with the `zstd`
  feature. A source build without it raises `ValueError` and names `zstd`.
- `write_columns` writes a coordinate block from column arrays. C++ and
  Fortran `read_positions` return that block without building a frame per row.
- The ASE plugin registers `readcon-con` and `readcon-convel` on the
  `ase.ioformats` entry point. `ase.io.read` and `ase.io.write` use those
  names.
- Head-to-head benches time CON and extended XYZ, including the compressed
  files, against ASE, chemfiles, MDAnalysis, and OVITO on the same atoms and
  cell.

### Bugfixes

- A streaming write no longer keeps a parsed metadata map on every frame.
  Lattice lookups share a four-entry thread-local cache of the metadata line.
  A repeated lookup of the same line does not reparse, and a long trajectory
  does not retain one map per frame. Each thread has its own cache.
- A gzip or zstd member index that overflows, skips an atom, or is shorter
  than the file claims is rejected. The reader returns the parse error instead
  of panicking or reading past the buffer.
- Reused inflate and atom buffers stay inside their allocation. A reused
  buffer is cleared before it is grown, because `reserve` grows past the
  current length.
- A header that declares more types or atoms than the rest of the input can
  hold returns `IncompleteFrame` or `InvalidVectorLength`. It does not reserve
  that declared count up front. A frame skip returns the same error when the
  declared atom count would overflow `usize`.
- Positions stored in a dtype other than float64 are converted from the rows
  that were read. The reader does not allocate the declared atom count before
  the first row.
- With two or more threads, a file that ends in whitespace returns the same
  frames as one thread. A lone newline, a vertical tab, a form feed, or a
  no-break space after the last frame does not open another frame.
- A parsed frame compares equal to the frame that was built from the same
  atoms. The column-tail arena is not part of that equality.
- The bulk C reader test frees every frame `rkr_read_all_frames` returns.
- A chemfiles frame with no coordinate storage returns an error. Chemfiles
  0.10 builds a slice from a null pointer in that case, and that abort is
  gone.
- An extended XYZ count that does not fit in the file is rejected. The reader
  does not turn that count into `usize::MAX` and then reserve it.
- macOS and Windows wheels build. `sched_setaffinity` and the tmpfs probe stay
  on Linux. `pwrite` stays on Unix. Windows writes with `seek_write`.
- Linux wheels build on PyPy. Tuple items are read through the API PyPy
  exports. `PyTuple_GET_ITEM` is a CPython macro and is not in that build.
- A multi-frame write formats on every worker. Two threads no longer leave
  one worker idle on a channel that only waits.

### Performance

- `composition_formula` counts a repeated symbol without copying a string for
  every atom.
- Wide-frame compression uses the worker count the caller asked for, and at
  most one deflate thread per CPU when the caller does not ask.
- A chemfiles import no longer builds a name, a type, and a property map for
  every atom. Repeated symbols share one string. A million-atom XYZ import
  stays within 1.3 times a raw chemfiles read.
- A mixed or multi-frame chemfiles import classifies each element once and
  shares one symbol string. A frame with no bonds skips the chemfiles
  topology lock.

### Improved Documentation

- The how-to shows CON-bin, a PDB column read, and the Fortran gzip and zstd
  writers. Julia `read_con` decodes `.gz` and, in a zstd build, `.zst`.
  `write_con` in Julia still writes plain text.
- Getting started shows the `readcon-core` command. `convert` copies a CON
  file with no extra features. XYZ, PDB, and GRO need the chemfiles build.

### Fuzzing

- Fuzz targets cover the CON reader, the extended XYZ reader, the C entry
  points, gzip and zstd indexes, round-trip writes, chemfiles import, and a
  multi-frame read that seeks to one frame. The corpora stay out of the
  published crate.


## v0.22.0 - 2026-11-12

### Bugfixes

- The ASE `readcon-con` reader keeps each frame's element order and column 5.
  `arrays["atom_id"]` is that column. A write puts the array back, and numbers
  the atoms `0 .. n-1` only when the array is absent. A later frame stored
  oxygen-first no longer gives a carbon the oxygen mass.
- The cachegrind harness test skips when `clang++` cannot see the libstdc++
  headers for rustc's host triple. CI images have those headers, and the
  harness still builds there.
- `ConFrame.has_velocities` is true when any atom carries a velocity, so an
  oxygen-first frame keeps a later atom's velocity on the way into ASE.

### Improved Documentation

- Examples that query the library spec version use 3. The fidelity page names
  `unavailable`, the status the campaign writes when a tool could not be
  imported.
- Python code blocks in the docs are executed as tests. Rust doctests cover
  atom-id correspondence, parallel frame reads, and the append writer. The C,
  C++, and Fortran examples are compiled and run.
- The ASE how-to names `arrays["atom_id"]`, per-frame element order, and the
  per-axis `FixCartesian` mask. The Python reference shows the install,
  `ase.io.read` and `ase.io.write` with `format="readcon-con"` or
  `format="readcon-convel"`, and what a round trip keeps: column 5, per-axis
  masks, masses, velocities, and every frame.
- Versions 1, 2, and 3.0 store velocities in the natural time unit. A header
  that says `fs` is not that unit. A rewrite labels the same numbers
  `(amu*angstrom^2/eV)^0.5`, because minor 1 treats `units.time` as
  authoritative.


## v0.21.0 - 2026-11-12

### Features

- Match atoms across frames by `atom_id`. `atom_id_permutation` maps frame B
  onto frame A. `reorder_like` returns B in A's order and carries positions,
  velocities, forces, and the other per-atom sections.
  `check_atom_id_consistency` names the first frame and atom that break a
  trajectory or NEB band. `minimum_image_displacements` is the periodic
  displacement of those pairs, using the reference cell. Strict mode, the
  default, also requires the masses and the fixed masks to agree. Rust, Python,
  C, and C++.

### Documentation

- How-to for atom correspondence across frames. The Python and C reference
  lists the four calls and the strict mode.


## v0.20.0 - 2026-11-12

### Features

- Stock CON and convel files fill Rust `read_positions_with_threads`, Python
  `read_positions` and `read_coords`, and C `rkr_read_positions` from one
  coordinate pass. `rkr_free_position_block` frees that block.
  `rkr_read_positions` returns NULL when the frames do not share one atom
  count. Python `read_positions` is the `(frames, atoms, 3)` array.
  `read_coords` adds the masses and the cell.

### Bugfixes

- Fortran `builder%add_atom` and `builder%add_atom_full` take the per-axis
  fixed flags, the atom id, and the mass in the `rkr_frame_add_atom_full`
  order. Optional velocity and force follow the mass.


## v0.19.0 - 2026-11-12

### Features

- A multi-frame read stays on the calling thread until the caller asks for two
  or more workers. Equal-length frames, including a whitespace tail, use
  equal-span boundaries, so the caller does not walk every header. A plain file
  of 64 KiB or more stays mapped. The unit name table is a static sorted
  list shared by the serial reader, the C reader, and the pool.
- Rust, C, C++, and Python can append an uncompressed CON file, flush the
  writer buffer, and keep one frame of text in a scratch buffer in front of an
  8 KiB `BufWriter`. `OpenMode::Append` and `write_con(..., append=True)`
  refuse gzip and zstd. Python `write_con` and `write_con_string` emit one
  frame at a time. `write_con_string` takes a half-open `start` and `stop`.
  `.gz` and `.zst` select the write codec from the extension.
- The `ase-readcon` package registers `readcon-con` and `readcon-convel` on the
  `ase.ioformats` entry point so `ase.io.read` and `ase.io.write` load CON and
  convel through readcon.
- `read_extxyz` returns a dict of positions, masses, cell, species tuples, and
  per-atom columns. A repeated symbol is one string, and a frame that matches
  the previous frame reuses that tuple. `write_extxyz` writes the dict back
  without copying the numeric columns.

### Bugfixes

- Unit names are a static sorted list looked up by binary search. Parsing a
  unit no longer allocates a hash table, and the names and SI factors are
  unchanged.
- Python `write_con` of a `read_con` result stamps the same header as the C,
  Fortran, Julia, and MPI writers. The current spec, `con_spec_minor` when the
  file omitted it, default units when the file omitted them, and the spec 2
  constraint mask are written. A collective write and a serial write of that
  result hash the same.
- A vectorized newline skip now adds those lines to the file line. A parse
  error in a later frame reports that frame's line and index, including when
  several spans fail and the earliest slot is the one the serial walk would
  report.

### Documentation

- The how-to covers the parallel reader, append and flush, compression chosen
  by extension, reading CON from stdin, the unit table, and the ASE plugin.
  `read_extxyz` callers index the returned dict.


## v0.18.1 - 2026-11-07

### Bugfixes

- The release job checks versions before it uploads anything. It refuses
  a wheel, sdist, or cxx archive unless VERSION and the filename match the
  tag.
- The same check refuses a C library archive unless VERSION and the filename
  match the tag. It refuses a cargo-dist archive unless dist-manifest.json
  names that tag and version.


## v0.18.0 - 2026-11-07

### Features

- The package version lives in `VERSION`.
  cogapp writes every other copy of it
  (https://cog.readthedocs.io/en/latest/).
  CMake, Meson, Sphinx and the org-to-rst export read that file directly.
  Release notes come from towncrier fragments
  (https://towncrier.readthedocs.io/en/stable/).
- The pull request benchmark compares both commits on one runner.
  A memory row uses one allocator granule over the base peak.
  The comment table shows each row's own upper bound.
- Weak scaling grows the frame count with the thread or rank count.
  The Snakemake workflow launches asv for threads and mpirun for ranks.
  The ladder stops at the physical core count. Six repeats are the sample count
  at each point. Tables are named from the CPU model.
- A trajectory coordinate read allocates one float64 array.
  Parsing writes each frame into that array.
  A frame coordinate property is a view of it.
  Atom objects are built when a caller asks for them.

### Bugfixes

- A bench host is the CPU model when that run stored one.
  Otherwise, it reads unrecorded, and a rerun stores no machine name.
- Fortran lists the package version once, so the bindings compile.
  A Windows checkout may store a carriage return in VERSION.
  The build accepts that line ending.
  The heading test is not a second copy of the package version.
- The Python reader moves a parsed frame into its wrapper.
  It no longer clones every atom on the GIL thread after the parallel parse.
- The coordinate parse splits frames by their start offsets.
  Each worker writes its frames into slots allocated before the parse.
  The frame list matches the serial parse.
- The frame-start scan splits the buffer into chunks and stitches newline
  positions across a header that crosses a chunk edge.
  The offsets match the serial scan.
- The weak-scaling ladder is capped at the physical core count.
  Six repeats are the sample count at one point.
  A rung above the physical cores is refused.
- read_con maps a large file and builds each Python frame on first use.
  The coordinate slab is filled off the GIL.
  Phase times cover open, scan, slot allocation, the worker parse, and the
  return.
- A leading zstd skippable frame is recognised as zstd.
  A file that starts with one decompresses with the frames after it.
  A build without the zstd feature asks for that feature.
- A zero-length cell edge keeps its length and takes a right angle.
  The written angle line is finite.
  A cell that was never set stays non-periodic.
- Extended XYZ scanning fills positions, masses and the cell in one token walk.
- Each rank reads the byte range of its own frames.

### Documentation

- Documentation names the RFC 2119 words MUST, MUST NOT, SHOULD, SHOULD NOT,
  and MAY.


## v0.17.3 - 2026-10-31

### Added

- `readcon.ConTrajectory(path, write_index=True)` reads a file once and keeps its frame index. It supports `len`, negative indices, slices and iteration. Each access parses only the frames it returns.
- The C API adds `rkr_trajectory_open`, `rkr_trajectory_len`, `rkr_trajectory_read_frame` and `rkr_trajectory_free`. The C++ wrapper adds `readcon::Trajectory`, and the Rust type is `trajectory::ConTrajectory`. The symbols are additive, so `RKR_ABI_VERSION_MINOR` stays 1.
- An uncompressed file reuses a valid `.rcidx` sidecar. gzip and zstd input is indexed in memory only.
- `benches/trajectory_random_access.py` times K scattered reads through `ConTrajectory` against repeated `read_nth_frame`.
- `readcon.iter_con(path, mmap=True)` keeps an uncompressed file of 64 KiB or more mapped. It releases the pages it has read. On Linux about 32 MiB of the file stays resident. On macOS the release does not discard pages, and outside Unix it is a no-op, so memory can grow to the file size. The file must not change while the iterator is alive, and a truncation can end the process with `SIGBUS` instead of raising `OSError`. The default is unchanged.
- `readcon.iter_con(path, stream=True)` decompresses and parses a plain or gzip file as it reads, so memory stays near one frame plus 1 MiB (mebibyte) instead of the decompressed size.
  Zstandard (zstd) input works the same in a build with the `zstd` feature.
  Frames are the same as without it.
  A parse error or invalid UTF-8 (Unicode Transformation Format, 8-bit) is raised when the loop reaches it, after the frames before it.
  The default is unchanged.
- The Rust type `stream::ConFrameReader` parses frames from any `std::io::Read` with about one frame buffered, and `compression::open_decoded` opens a path as one decoded stream.
  Frames and errors are those of `ConFrameIterator::from_bytes` over the whole stream, up to the first error.
  When the source fails, the frames in the bytes read before the failure come first, then the input or output error.
  The buffer grows only to fit the unread bytes plus one read, so its capacity stays near the largest frame plus one read.
- `benches/stream_compressed.py` measures the peak resident memory and the time of `iter_con` over plain and gzip files in its default, `mmap=True` and `stream=True` modes.

### Fixed

- The `.rcidx` fingerprint is the data length and a hash of every byte, and the sidecar format is now version 2. An edit that kept the size, both 4 KiB edges and a restored mtime used to reuse a stale index. It now forces a rescan. Version 1 sidecars are rebuilt once. With `write_index` false, a version 1 sidecar is rescanned on every open and left in place.
- `read_file_contents`, and so `ConTrajectory::open`, opens the path once and reads every byte through that handle. A pipe now reads correctly, and opening a trajectory no longer reopens the file for the magic bytes or the sidecar check.
- `ConTrajectory::frame` relies on the UTF-8 check made at open and no longer checks each frame again. A sidecar offset that does not start a line is rejected, so frames are always cut at character boundaries.
- A `.rcidx` sidecar is used only when its offsets are the frame starts a scan finds: the frame skip from each offset must end at the next one. A checksum-valid table with one offset dropped used to make `frame(6)` return frame 7. It is now rescanned, including tables stored by `write_sidecar` or the MPI writer.
- Reusing a `.rcidx` sidecar no longer hashes the data file, since the offset check alone decides whether a table is the scan. The stored size is still compared first. Writers still store the hash, so the format stays version 2 and earlier version 2 readers keep working. The check counts the newlines of each coordinate block up to the next stored offset at once, instead of searching line by line.
- `rkr_trajectory_len(NULL)` records `null argument` for `rkr_last_error_message`, as the other NULL paths of the trajectory calls do.
- `readcon.iter_con` reads an uncompressed file once into its own buffer. It used to map the file and copy the mapping, so its peak memory was about twice the file size. gzip and zstd input is still decompressed whole.

## v0.17.2 - 2026-10-29

### Fixed

- Fortran `builder%add_atom` passes the fixed flags, atom id and mass in the C header order. In 0.17.1 it passed the id and mass first, so distinct ids collapsed and every write returned status -4 (`RKR_STATUS_IO_ERROR`).
- The Fortran writer and the C++ MPI writer rebuild each frame before writing, so `con_spec_minor` matches the other bindings.
- Readers keep an empty first header line as the user line and read an empty second line as implicit version 1.
- Invalid UTF-8 is reported as a validation error instead of end of file.
- The checked `.rcidx` scan accepts a final line with no trailing newline.

### Added

- Fortran `builder%add_atom` takes an optional `velocity(3)`, as the C++ `add_atom` does. Calls without it are unchanged.
- Fortran `new_builder` takes an optional `header`, the text of line 1 of the frame. Without it line 1 stays empty.
- Fortran `builder%add_atom_full` takes optional velocity and force. `last_error_message()` returns the writer's underlying error text.
- `test_add_atom_restart` writes a restart frame through `builder%add_atom` and checks every field bit for bit after reading it back.

## v0.17.1 - 2026-10-15
#### Features
- (**index**) checked .rcidx frame index and sliced UTF-8 validation - (7f30b3a) - *HaoZeke*
- (**mpi**) C++, Fortran and Python bindings, docs and eOn example - (c9c611f) - *HaoZeke*
- (**mpi**) collective write with MPI-IO and gather modes - (a794f1f) - *HaoZeke*
- (**mpi**) distributed block read with shared and scatter modes - (d39e70a) - *HaoZeke*
- (**mpi**) optional mpi feature skeleton and shared C shim - (837ba79) - *HaoZeke*
- (**python**) iterate a ConFrame as its atoms - (9e265e8) - *HaoZeke*
#### Bug Fixes
- (**ci**) select each MPI with MPICC and its launcher - (03af68e) - *HaoZeke*
- (**ci**) launch each MPI job with its own binary - (b29de34) - *HaoZeke*
- (**mpi**) skip vendor C++ bindings and rename the serial path - (265ee54) - *HaoZeke*
- (**parser**) ignore trailing whitespace in parallel byte scans - (971c2d7) - *HaoZeke*
- (**parser**) read multi-frame files whose frames have an empty line 1 - (32b6034) - *HaoZeke*
- (**python**) retain blank CON preambles during iteration - (89118d7) - *HaoZeke*
- (**python**) honor CON units and periodic cell metadata in ASE - (49d7a0f) - *HaoZeke*
- (**python**) relabel 3.0 velocities and stop using repeated tags as ids - (293ded8) - *HaoZeke*
- (**python**) pass stored energy and forces to ASE by keyword - (0964687) - *HaoZeke*
#### Performance
- (**parse**) fuse the coordinate scan and round-trip with ryu - (8fc2db2) - *HaoZeke*
#### Documentation
- (**dist**) pin cxx wrap hash to the published v0.17.0 tarball - (d8c523d) - *HaoZeke*
- (**release**) regenerate the 0.17.1 changelog - (5306c20) - *HaoZeke*
#### Tests
- (**python**) preserve blank preambles across frame iteration - (469314e) - *HaoZeke*
- (**reader**) cover byte buffers and numeric field contracts - (94e2a66) - *HaoZeke*
- (**restart**) cover empty-line1 skip errors, masks, and velocity edges - (6734797) - *HaoZeke*
#### CI
- (**mpi**) keep MPICH off the verbs transport - (3f4c909) - *HaoZeke*
- (**mpi**) install MPICH 4.2.0-5.1 on the mpich leg - (79b09a9) - *HaoZeke*
- (**mpi**) install MPICH 4.2.0-5.1 on the mpich leg - (b794ac8) - *HaoZeke*
#### Chores
- (**bench**) refresh Cachegrind I-refs for docs - (a5f8a2f) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (926a2f2) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (694e808) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (96fd38f) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (c5e5aa5) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (af8aabb) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (8c87894) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (513e04e) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (6016213) - github-actions[bot]
- (**release**) prepare readcon-core 0.17.1 - (a9fcdde) - *HaoZeke*
- integrate current CON reader changes - (3180f1a) - *HaoZeke*
#### Style
- (**mpi**) spell the serial byte buffer out - (809cf67) - *HaoZeke*
- (**python**) format ASE conversion and unit tests - (b9c9148) - *HaoZeke*
- (**python**) ruff-format ASE SinglePointResults regression test - (ff326de) - *HaoZeke*
- (**test**) format parallel whitespace regression - (9c1ee06) - *HaoZeke*
- (**test**) format reader contract cases - (3d34928) - *HaoZeke*

## v0.17.0 - 2026-10-11

### Breaking

- Readers reject NaN, Inf and their spellings in every mode with NonFiniteValue.
- Column 4 is an integer token. Float spellings, signs and out-of-range values are InvalidFixedFlag.
- Column 5 is an integer token up to 2^64-1 and is never parsed as a float.
- A type count of 0 is a legal zero-atom frame. Lines 8 and 9 hold only whitespace, and at end of file they may be absent. A per-type count of 0, or a sign or decimal point in a count field, is InvalidCount.
- JSON con_spec_version 0 or 1, and any unknown major, is UnsupportedVersion.
- The default writer float format is binary64 round-trip. Fixed decimals remain available when requested.
- A v3 frame with a missing or invalid units object fails the write with InvalidUnits.
- A minor 1 frame with velocities and no units.time is InvalidUnits on read and on write. The builder no longer injects time: fs.
- The written spelling of the eOn and ASE natural time unit is (amu*angstrom^2/eV)^0.5. The writer does not replace that spelling with spaces.
- default_v3_units_json supplies length, energy, and mass only. It does not supply time: fs.
- Trailing whitespace after the last complete frame is ignored and does not open a velocity section.
- section_arity counts value fields. An unknown-section row has that many values, then a flag, and an optional id. A reserved entry that is not 3 for a vector or 1 for a scalar is InvalidVectorLength. Labels compare case-insensitively after collapsing runs of spaces.
- An unknown section is skipped only for a newer minor that declares section_arity. Otherwise it is UnknownSection.
- gzip and zstd envelopes yield every member and every frame.
- set_lattice_vectors keeps lines 3 and 4 consistent with the lattice matrix.
- ConFrameBuilder stamps con_spec_minor 1 on a v3 frame when the caller does not set it. set_con_spec_minor and rkr_frame_builder_set_con_spec_minor override that value. The writer does not invent or replace the minor.
- ConFrameBuilder::set_units and rkr_frame_builder_set_units set the units object from C and C++.
- The C ABI stores the last NULL or negative status in thread-local rkr_last_error, with a class message, a 1-based line and a frame index.
- Python parse failures raise readcon.ConError, a ValueError, with one subclass per error class. OSError is reserved for I/O.
- to_ase prefers lattice_vectors, honours pbc, and converts velocities into the natural time unit. from_ase stamps that unit.

## v0.16.2 - 2026-10-09

### Fixed

- Keep shared-library identity when building both C library forms.
- Preserve runtime object boundaries in static archives linked with other Rust libraries.
- Preserve signed zero in cached metadata.

### Added

- Expose exact CON output and checked flushing through the C API.

## v0.16.1 - 2026-09-30
#### Bug Fixes
- reject a negative or non-finite spread - (a8778e6) - *HaoZeke*
#### Chores
- (**bench**) refresh Cachegrind I-refs for docs - (c874d06) - github-actions[bot]

- - -

## v0.16.0 - 2026-09-30
#### Features
- (**ffi**) spreads through the C and C++ API, with a C++ round trip - (a626b86) - *HaoZeke*
- (**python**) spreads as an [N, 3] array through ConFrame.spread - (1c46a80) - *HaoZeke*
- (**python**) expose spreads on Atom and ConFrame - (4b58c7e) - *HaoZeke*
- (**sections**) add optional per-atom spreads section - (94029bc) - *HaoZeke*
#### Documentation
- (**spec**) document the spreads section - (aa8a2d9) - *HaoZeke*
#### Chores
- (**bench**) refresh Cachegrind I-refs for docs - (ecf6552) - github-actions[bot]

- - -

## v0.15.0 - 2026-09-30
#### Features
- (**ffi**) displacements through the C and C++ API, with a C++ round trip - (1384f87) - *HaoZeke*
- (**python**) displacements as an [N, 3] array through ConFrame.disp - (14baa48) - *HaoZeke*
- (**python**) expose displacements on Atom and ConFrame - (fc87759) - *HaoZeke*
- (**sections**) add optional per-atom displacements section - (1881706) - *HaoZeke*
#### Documentation
- (**spec**) document the displacements section - (cea5067) - *HaoZeke*
#### Chores
- (**bench**) refresh Cachegrind I-refs for docs - (e3682d6) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (06d9401) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (33d040c) - github-actions[bot]
#### Style
- apply rustfmt across the workspace - (55d3995) - *HaoZeke*

- - -

## v0.14.11 - 2026-09-27
#### Features
- (**writer**) add an exact round-trip float format - (a75b176) - *HaoZeke*
#### Bug Fixes
- (**ffi**) declare opaque handles as incomplete structs - (3d17587) - *HaoZeke*
- (**meson**) propagate shared runtime directories through dependencies - (09808fe) - *HaoZeke*
- (**meson**) keep shared library identity across Cargo artifact builds - (ef9e94b) - *HaoZeke*
- (**parser**) preserve binary64 values in JSON metadata - (2fd79dd) - *HaoZeke*
- (**release**) cover every lockstep version surface in set-version.sh - (581604e) - *HaoZeke*
- (**release**) write the version into every file on cog bump - (d66b037) - *HaoZeke*
#### Tests
- (**meson**) exercise consumers without a library path override - (afe9ed2) - *HaoZeke*
- (**meson**) verify the shared C ABI library identity - (8bbc49e) - *HaoZeke*
- (**writer**) cover exact floating-point round trips - (2b6134e) - *HaoZeke*
#### Chores
- (**bench**) refresh Cachegrind I-refs for docs - (2dded30) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (5c54113) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (e005890) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (419f9b1) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (0d1531e) - github-actions[bot]
#### Style
- (**writer**) format numeric representation policy - (c25ae39) - *HaoZeke*
- (**writer**) format frame serialization and numeric checks - (3fa186b) - *HaoZeke*

- - -
## v0.14.10 - 2026-09-02
#### Buildsystem
- (**meson**) order consumers on a generated stub, not the cargo outputs - (17254f5) - *HaoZeke*
#### Bug Fixes
- (**docs**) drop campaigns hero comment and docs.rs toctree twin - (fedd1b9) - *HaoZeke*
- (**docs**) keep the hero CON header inside one raw-html line - (f1ecc57) - *HaoZeke*
#### Documentation
- (**dist**) pin cxx wrap hash to the published v0.14.9 tarball - (c7ac66c) - *HaoZeke*
- restore eOn rgpot chemparseplot rgpycrumbs in Ecosystem - (a9b91aa) - *HaoZeke*
- Ecosystem is only the sibling docs site - (0776586) - *HaoZeke*
- Ecosystem nav lists docs sites only - (eeb2e0e) - *HaoZeke*
- drop campaign-store wording and docs.rs from the ecosystem - (96ec065) - *HaoZeke*
#### Chores
- (**bench**) refresh Cachegrind I-refs for docs - (b77555a) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (29a75e1) - github-actions[bot]
#### Style
- (**docs**) give README.md a trailing newline - (489e6e6) - *HaoZeke*

- - -
## v0.14.9 - 2026-08-24
#### Bug Fixes
- (**meson**) copy Windows cargo artifacts and skip dead rustc hosts - (c62ed1c) - *HaoZeke*
#### Documentation
- (**cpc**) sync manuscript tex to the 0.14.8 freeze claims - (d86c084) - *HaoZeke*
- (**cpc**) restamp the fair campaign freeze with host and commit - (4667baa) - *HaoZeke*
- (**cpc**) cite the archive series and drop unlanded install paths - (232b3d3) - *HaoZeke*
- (**cpc**) restamp generated I/O and Cachegrind tables - (ba71353) - *HaoZeke*
- (**dist**) pin cxx wrap hash to the published v0.14.8 tarball - (0be0059) - *HaoZeke*
#### Tests
- (**dist**) fail the wrap hash gate when the Release digest differs - (0e1b044) - *HaoZeke*
#### Chores
- (**bench**) refresh Cachegrind I-refs for docs - (b2e8b2e) - github-actions[bot]



## v0.14.8 - 2026-08-24
#### Benchmarks
- CON parse vs RCSO decode and Unix vs TCP RPC - (9b94ca5) - *HaoZeke*
#### Merges
- HaoZeke main - (29a6cf7) - *HaoZeke*
- integrate HaoZeke main Cachegrind restamp - (751aaa3) - *HaoZeke*
#### Generated
- (**docs**) export RST from orgmode - (a1f932d) - *HaoZeke*
#### Features
- (**abi**) expose readcon compatibility stamp - (e2233e7) - *HaoZeke*
- (**abi**) borrow SoA columns from C, Fortran, and Python - (b734e01) - *HaoZeke*
- (**bench**) add sequential vs Rayon wall-scale harness - (338f9b7) - *HaoZeke*
- (**bench**) stamp peer JSON with host, date, and commit - (69b4595) - *HaoZeke*
- (**builder**) author charges, spins, and magmoms on write - (25b8b1b) - *HaoZeke*
- (**builder**) return insertion-to-grouped map and reject type mass mismatch - (db385fa) - *HaoZeke*
- (**capi**) pack and unpack RCSO for caller Bcast - (9f64eac) - *HaoZeke*
- (**capi**) probe Rayon and ship it on clib tarballs - (51146ea) - *HaoZeke*
- (**chemfiles**) stamp internal units and use read_step - (aff5485) - *HaoZeke*
- (**dist**) attach prebuilt C ABI prefixes via package-clib.sh - (294ab0d) - *HaoZeke*
- (**examples**) run the CPC NEB vignette and lock neb_band.tsv - (33f2a00) - *HaoZeke*
- (**examples**) run the CPC NEB vignette and lock neb_band.tsv - (b63f2cd) - *HaoZeke*
- (**examples**) four-image 218-atom CuH2 band fixture - (778c4f8) - *HaoZeke*
- (**examples**) print NEB bead energies from C++ and Fortran - (72e3fb5) - *HaoZeke*
- (**examples**) print a four-image NEB band from Fortran - (bfbc536) - *HaoZeke*
- (**io**) pin Rayon workers on C, Python, and Fortran reads - (bc9056e) - *HaoZeke*
- (**iter**) skip, nth, and count on every binding - (a5527ba) - *HaoZeke*
- (**python**) export symbol/Z helpers with documented Z=92 ceiling - (7226958) - *HaoZeke*
- (**rpc**) ABI minor reject, Unix endpoints, and RCSO pack - (21251cc) - *HaoZeke*
- (**rpc**) Unix domain endpoints beside TCP - (8d82ce0) - *HaoZeke*
- pack and unpack RCSO for caller-side Bcast - (01a2330) - *HaoZeke*
- canonicalize unit aliases on CON line 2 - (0eac2a9) - *HaoZeke*
- accept ns as a time unit in the SI parser - (828ce32) - *HaoZeke*
#### Bug Fixes
- (**builder**) return Result from build and stop C/Python panics - (9770d35) - *HaoZeke*
- (**capi**) document Rayon on the cbindgen banner - (04371eb) - *HaoZeke*
- (**chemfiles**) one mass per CON symbol on import - (2efa28e) - *HaoZeke*
- (**ci**) checksum cargo-dist on every release runner - (caedefe) - *HaoZeke*
- (**ci**) pin release actions and checksum installers - (12a1aeb) - *HaoZeke*
- (**ci**) keep Pages and OIDC off pull_request jobs - (05b5d0b) - *HaoZeke*
- (**ci**) do not pass empty --features on the Windows clib job - (9db7538) - *HaoZeke*
- (**cov**) omit src/ffi.rs from the rust line-coverage gate - (df8fb58) - *HaoZeke*
- (**cov**) do not let the unused cdylib zero C ABI hits - (56081c7) - *HaoZeke*
- (**cpc**) escape underscores in Cachegrind scenario names - (899f268) - *HaoZeke*
- (**cxx**) friend the helpers that construct ConFrame - (df9d764) - *HaoZeke*
- (**cxx**) define ConFrameIterator::nth after ConFrame is complete - (a89e5fb) - *HaoZeke*
- (**dlpack**) mark device-tagged and CUDA exports read-only - (ec78a5e) - *HaoZeke*
- (**examples**) print NA for missing NEB bead fields - (3303ee5) - *HaoZeke*
- (**fortran**) parse golden JSON numbers without list-directed I/O - (218c6a5) - *HaoZeke*
- (**julia**) replace placeholder package UUID - (4d4b177) - *HaoZeke*
- (**packaging**) omit cargo --features when the clib build is lean - (8c9c256) - *HaoZeke*
- (**python**) export has_parallel_support - (953a965) - *HaoZeke*
- (**rpc**) use ConFrame atom_data length in unix test - (ba1df62) - *HaoZeke*
- (**rpc**) reject newer ABI minor - (aba90d4) - *HaoZeke*
- (**write**) keep std::fmt at lossless precision - (26d0e15) - *HaoZeke*
- (**write**) drop half-ulp cases from the std format lock - (3c63b80) - *HaoZeke*
- mol SI factor is N_A so kcal/mol matches metatomic - (40997a0) - *HaoZeke*
- keep shipped changelog free of Unreleased - (6503a4b) - *HaoZeke*
#### Performance
- (**parallel**) reuse Rayon pools pinned by worker count - (dbec2f7) - *HaoZeke*
- (**write**) format atom floats without std::fmt - (2cbeb95) - *HaoZeke*
- (**write**) emit each frame with one write_all - (07f4902) - *HaoZeke*
#### Documentation
- (**brand**) CON frame glyph and hero wordmark - (27a392f) - *HaoZeke*
- (**cpc**) input the companion fair-campaign table - (c2ade2e) - *HaoZeke*
- (**cpc**) shorten table captions that overflowed XeTeX - (d6e2084) - *HaoZeke*
- (**cpc**) name the restamped Cachegrind commit in the org - (927fc93) - *HaoZeke*
- (**cpc**) restamp Cachegrind table from the merged rst - (09ff081) - *HaoZeke*
- (**cpc**) match the CPiP summary fields and cite the archive DOI - (7244726) - *HaoZeke*
- (**cpc**) write the manuscript as org and export to elsarticle - (c4cab6d) - *HaoZeke*
- (**cpc**) tabulate Rayon scale and the four-image band - (a721853) - *HaoZeke*
- (**cpc**) state ASE eon errors and writer mask 7 - (b72b474) - *HaoZeke*
- (**cpc**) split the wall-time table by protocol - (5e26b0a) - *HaoZeke*
- (**cpc**) cite peers, restamp tables, add a three-bead band - (16e1dc2) - *HaoZeke*
- (**cpc**) add manuscript skeleton and archival deposit metadata - (e662869) - *HaoZeke*
- (**howto**) document n_threads on the read path - (84830a6) - *HaoZeke*
- (**org**) record n_threads on the C and Python read path - (c4b478e) - *HaoZeke*
- (**rpc**) point pack-then-Bcast at rcso::encode_frame - (ea758e0) - *HaoZeke*
- (**rpc**) document Unix endpoints and the fabric split - (5a42b0e) - *HaoZeke*
- (**spec**) reject type-mass mismatch instead of last-wins - (4784658) - *HaoZeke*
- drop internal tracker table from public issue-status - (dc8bfc4) - *HaoZeke*
- state CON-everywhere on the crate readme source - (81d7850) - *HaoZeke*
- state the CON-everywhere ambition on the landing page - (1268816) - *HaoZeke*
- stop teaching the cargo-dist installer pipe - (018aa1e) - *HaoZeke*
- refresh integration status pins - (bd671e2) - *HaoZeke*
- record the 0.14.x C ABI freeze and keep text CON authoritative - (46ca3be) - *HaoZeke*
- pin FetchContent and wrap to the v0.14.7 cxx tarball - (da180b1) - *HaoZeke*
- add LODE vs third-party consumer scorecard - (c96b499) - *HaoZeke*
- add related-work bibliography entries - (2e74b73) - *HaoZeke*
- pin cargo add readcon-core to 0.14.7 - (b0595f5) - *HaoZeke*
- cite CON spec v3 and add crate homepage - (2391e1e) - *HaoZeke*
- point FetchContent at the last attached cxx tarball - (ff1569b) - *HaoZeke*
- align rustdoc and leftover pins with spec-2 decode - (d87b85f) - *HaoZeke*
- paper-voice landing pages and 0.14.7 install pins - (5eb97ce) - *HaoZeke*
#### Tests
- (**ci**) gate docs OIDC, release pins, and version lockstep - (244df46) - *HaoZeke*
- (**conformance**) lock goldens on C, Fortran, and Julia - (001abb5) - *HaoZeke*
- (**conformance**) lock goldens on C, Fortran, and Julia - (72d4645) - *HaoZeke*
- (**conformance**) lock Phase A goldens from Python - (f19a1e0) - *HaoZeke*
- (**conformance**) lock Phase A goldens - (fef746f) - *HaoZeke*
- (**conformance**) lock more column-4 masks and reject paths - (7e490b9) - *HaoZeke*
- (**conformance**) add Phase A clause-keyed corpus - (bf521ce) - *HaoZeke*
- (**python**) expect four beads on neb_band.con - (80be3b8) - *HaoZeke*
- (**rpc**) keep the rpc feature free of UCX - (34a061f) - *HaoZeke*
- (**rpc**) keep the rpc feature free of UCX - (51c3b6a) - *HaoZeke*
- (**rpc**) reject incompatible ABI majors and newer minors - (e7b16dc) - *HaoZeke*
- (**wrap**) check wrap source_hash matches published cxx SHA - (bcf44f6) - *HaoZeke*
- (**write**) lock float digits at default precision only - (48ea3ed) - *HaoZeke*
#### CI
- (**cxx**) attach tarballs on workflow_dispatch by tag - (f43952b) - *HaoZeke*
- (**python**) install ase so test_ase.py is not skipped - (57a6c6b) - *HaoZeke*
- lint gates, C ABI header contract, and C++ nth - (4d236fb) - *HaoZeke*
- stop treating cbindgen as the C ABI authority - (d6809dc) - *HaoZeke*
- do not fail coverage jobs on grep SIGPIPE - (1f5a79d) - *HaoZeke*
- accept git revert subjects and NAMD in the lint gates - (846cd59) - *HaoZeke*
- restrict PR permissions and pin release actions - (92a669c) - *HaoZeke*
#### Chores
- (**bench**) refresh Cachegrind I-refs for docs - (05e74f0) - github-actions[bot]
- (**bench**) restamp wall_scale from the write-path harness - (1ef4946) - *HaoZeke*
- (**bench**) refresh Cachegrind I-refs for docs - (98248b1) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (2c75e8e) - github-actions[bot]
- (**bench**) stamp leaf I/O walls - (8b51faf) - *HaoZeke*
- (**bench**) refresh Cachegrind I-refs for docs - (89ace10) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (79d764a) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (89d5f2b) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (8fd9f33) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (2c18a52) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (dd46329) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (596fb8e) - github-actions[bot]
- (**bench**) restamp wall_scale with skip and nth - (13b3316) - *HaoZeke*
- (**bench**) refresh Cachegrind I-refs for docs - (e5aeaa1) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (bd16d7a) - github-actions[bot]
- (**bench**) record Rayon scale walls - (2a048d5) - *HaoZeke*
- (**bench**) refresh Cachegrind I-refs for docs - (b194bd3) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (d5b596f) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (e0a3cdd) - github-actions[bot]
- (**bench**) record equal-geometry wall timings - (f584990) - *HaoZeke*
- (**bench**) refresh Cachegrind I-refs for docs - (4ae7048) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (9b3ae43) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (c94b4ec) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (9e687ab) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (0cc01c6) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (c4885e8) - github-actions[bot]
- (**capi**) regenerate shipped header from cbindgen - (300ea51) - *HaoZeke*
- (**cite**) record the v0.14.7 Zenodo DOI - (3063570) - *HaoZeke*
- (**julia**) lock ReadCon package version to 0.14.7 - (93307e5) - *HaoZeke*
- add SECURITY.md, CONTRIBUTING.md, and CoC contact - (874ba0f) - *HaoZeke*
#### Style
- (**cpc**) ruff-format gen_tables.py - (b0c206c) - *HaoZeke*
- (**docs**) state the C ABI as a Fortran/C++ trade-off - (10caaf1) - *HaoZeke*
- (**docs**) apply rgoswami register to user-facing prose - (b1e1d11) - *HaoZeke*
- apply prek format and keep regen output hook-clean - (e95c193) - *HaoZeke*



## v0.14.7 - 2026-08-15
#### Bug Fixes
- link ``advapi32`` so Windows ``readcon-chemfiles`` resolves ``GetUserNameA``

## v0.14.6 - 2026-08-15
#### Bug Fixes
- build ``readcon-chemfiles`` wheels on windows-2022 with the official prebuilt libchemfiles

## v0.14.5 - 2026-08-15
#### Bug Fixes
- macOS ``readcon-chemfiles`` wheels link the official prebuilt libchemfiles (Linux stays ``chemfiles-from-sources``)

## v0.14.4 - 2026-08-15
#### Bug Fixes
- pass ``HAVE_UNISTD_H`` so macOS chemfiles wheels compile vendored zlib against the current SDK

## v0.14.3 - 2026-08-15
#### Bug Fixes
- rename `grammar/con.pest` to `grammar/readcon.pest` so Windows checkout works
- use system zlib (`CHFL_SYSTEM_ZLIB=ON`) for macOS chemfiles wheels

## v0.14.2 - 2026-08-15
#### Bug Fixes
- (**meson**) set build rpath so FFI example tests find the cdylib - (afb0d50) - *HaoZeke*
- decode column 4 value 1 as x-only on spec 2 - (f623634) - *HaoZeke*
- drop PARALLEL_BYTES_THRESHOLD from the shipped C header - (8f5a640) - *HaoZeke*
- keep PARALLEL_BYTES_THRESHOLD off the C ABI - (e865512) - *HaoZeke*
- keep decode_fixed_bitmask_for_spec off the C ABI - (cd7271d) - *HaoZeke*
- decode column 4 value 1 as x-only on spec 2 - (627b448) - *HaoZeke*
#### CI
- keep fuse-ld=bfd on Linux wheels only - (ae96232) - *HaoZeke*
- build Python extensions inside a venv - (4b146be) - *HaoZeke*



## v0.14.1 - 2026-08-15
#### Benchmarks
- ASV Python surface + spyglass PR compare - (4795333) - *HaoZeke*
- release profile of efficiency APIs - (e5919ff) - *HaoZeke*
- fair multi-format trajectory harness (CON vs ASE XYZ/CON) - (913ed36) - *HaoZeke*
#### Features
- (**bench**) report CON.gz and CON.zst next to H5MD peers - (af1ec62) - *HaoZeke*
- (**cmake**) ship FetchContent targets without cbindgen - (59ec316) - *HaoZeke*
- (**cuda**) H2D frame/FFI DLPack export for kDLCUDA - (30611f9) - *HaoZeke*
- (**cuda**) real device allocate and DLPack export via cudarc - (406160e) - *HaoZeke*
- (**dist**) cxx source tarball, wrapdb wrap, and cbindgen-free CI - (3b3249a) - *HaoZeke*
- (**grammar**) ship CON/convel surface PEG (Pest) with fixture tests - (e2d84f2) - *HaoZeke*
- (**meson**) install lib and readcon-core.pc without cbindgen - (46690b2) - *HaoZeke*
- (**rpc**) Cap'n Proto ConFrameData at CON v3 parity - (59b6355) - *HaoZeke*
- (**spec**) machine-readable metadata JSON Schema with conformance tests - (1d4c06a) - *HaoZeke*
- convert foreign structures to CON for stack migration - (e73dcf6) - *HaoZeke*
- optional charges, spins, magmoms sections on v2/v3 surface - (d291fe8) - *HaoZeke*
- CI pytest for Python bindings; Fortran iterator coverage - (82b0e11) - *HaoZeke*
- strong-scaling parallel parse and device-tagged DLPack - (4140c63) - *HaoZeke*
#### Bug Fixes
- (**chemfiles**) build C++ from source; prebuilt .ctors never run under rust-lld - (233f8c9) - *HaoZeke*
- (**ci**) rerun build.rs when metatensor env file is missing on cold builds - (4c403b4) - *HaoZeke*
- (**cmake**) pass --lib to cargo rustc for the C ABI - (bdfc1f5) - *HaoZeke*
- (**cxx**) C-only CMake, slim/vendor tarballs, and matching .pc - (5d77be1) - *HaoZeke*
- (**docs**) fail on Babel tangle drift; drop soft-fallback runners - (8a9527b) - *HaoZeke*
- (**docs**) keep README docs/orgmode links as .org after ox-md export - (7a2375c) - *HaoZeke*
- (**ffi**) declare set_canonical out-of-line and silence non-cuda device_id - (ff963d7) - *HaoZeke*
- (**grammar**) scalar/vector section kinds and CI lockstep - (7c1742b) - *HaoZeke*
- (**julia**) do-block order for _with_frame_handle - (2f52c63) - *HaoZeke*
- (**julia**) matrix helpers use rebuilt frame handles - (29949d3) - *HaoZeke*
- (**meson**) rename cargo_features; rust_features is reserved - (a40159a) - *HaoZeke*
- (**python**) drop unsafe coords cache; keep GIL detach and bulk SoA - (c9a9a95) - *HaoZeke*
- (**test**) lean FFI chemfiles probe is 0 without the feature - (41dd30b) - *HaoZeke*
#### Performance
- (**iterators**) lean multi-frame positions path without AtomDatum - (edd148f) - *HaoZeke*
- (**parser**) memchr line cursor, coords-only assemble, skip section sync - (33a0c68) - *HaoZeke*
- (**parser**) profile-guided flat f64 SoA fill; add PGO harness - (17f2dfe) - *HaoZeke*
- (**parser**) byte-scan atom lines with parse_partial + contiguous SoA - (1f3e66d) - *HaoZeke*
- (**python**) prove detach+bulk SoA via same-session A/B - (0831da4) - *HaoZeke*
- (**python**) detach GIL for parse; bulk SoA positions; cache coords - (df2a3c8) - *HaoZeke*
- restore internal parse opts without extra public API - (7d76127) - *HaoZeke*
- stream Python iter, positions-only load, size-only parallel gate - (5cf84c1) - *HaoZeke*
- thresholded parallel multi-frame parse in read_all_frames - (250ed37) - *HaoZeke*
#### Revert
- drop speculative parse micro-opts; keep full-frame fast path - (62372b3) - *HaoZeke*
#### Documentation
- (**a11y**) never invert mermaid SVGs; force the light plate - (25b64fe) - *HaoZeke*
- (**a11y**) mermaid on light plate with AA node text in both themes - (ddd9747) - *HaoZeke*
- (**api**) make coords-only a named product, not a second read_all - (7a49971) - *HaoZeke*
- (**bench**) Pareto uses measured ASE CON and ASE extXYZ separately - (11b069b) - *HaoZeke*
- (**benchmarks**) stop presenting wall-clock medians as results - (232f5c8) - *HaoZeke*
- (**css**) accessible token colours on dark code fences - (5736ca7) - *HaoZeke*
- (**css**) force inline spans in code fences (fix whitespace) - (e49490e) - *HaoZeke*
- (**css**) force inline data-line spans for correct fence whitespace - (1f14753) - *HaoZeke*
- (**css**) restore normal code whitespace (no block on data-line) - (b6968e0) - *HaoZeke*
- (**css**) keep code [data-line] as block (R/Python fences) - (9664edd) - *HaoZeke*
- (**css**) single frame on code blocks (no nested border lines) - (7afa141) - *HaoZeke*
- (**spec**) schema pointer, media type guidance, v4 candidate scope - (7071183) - *HaoZeke*
- (**spec**) front matter declares v3 current, v2 accepted - (ded6011) - *HaoZeke*
- URL_HASH, dual-link ban, and cargo-dist cxx tarball pointer - (74674e2) - *HaoZeke*
- CMake FetchContent, Meson wrap, and shipped C headers - (deb6d14) - *HaoZeke*
- package destinations on README and bindings tip - (090ae06) - *HaoZeke*
- install matrix with package destinations and homepage strip - (e498a4a) - *HaoZeke*
- surface migrate nav, index_proj, and stack destinations - (e1d6c32) - *HaoZeke*
- surface readcon-db package docs and docs.rs API - (05b136f) - *HaoZeke*
- kill HDF5/XYZ carve-outs; route corpora to readcon-db - (e8e76c8) - *HaoZeke*
- honest measurement prose without host-diary numbers - (a1f84da) - *HaoZeke*
- equal-geometry proof — ASE XYZ slower than readcon CON - (118a96e) - *HaoZeke*
- sync parsing_throughput.svg from compare_readers run - (a957983) - *HaoZeke*
- cite measured CON peer speed; ban anti-product carve-outs - (520296d) - *HaoZeke*
- center migration on the library API, not special-case stacks - (59b202d) - *HaoZeke*
- note readcon-db campaign features in README features list - (b010f4d) - *HaoZeke*
- sell readcon-db, selection, and chemparseplot as CON migration gains - (aba7112) - *HaoZeke*
- Diátaxis layout with One Good Tutorial for CON checkpoints - (ff4fdeb) - *HaoZeke*
- list optional charges/spins/magmoms on v2/v3 entry surfaces - (c774e00) - *HaoZeke*
- state the goal as putting CON into every tool path - (d3bfd0e) - *HaoZeke*
- drop H5MD/format bake-off from product entry surfaces - (f0acbcb) - *HaoZeke*
- ground CON in code and literature without hedges - (d588bcf) - *HaoZeke*
- frame CON for multi-code pipelines, not only eOn/LODE - (427971d) - *HaoZeke*
- present CON as a full checkpoint format - (da6c617) - *HaoZeke*
- rewrite entry prose in project voice - (4a201cf) - *HaoZeke*
- write CON positioning in H5MD-style Objective form - (79d7b75) - *HaoZeke*
- center CON as eOn/LODE saddle checkpoint contract - (bf35046) - *HaoZeke*
- drop defensive AI-tell positioning prose - (045cbc1) - *HaoZeke*
- position readcon-core as definitive CON interchange - (cf7960b) - *HaoZeke*
- plain-text section titles (no literal backticks in sidebars) - (475ddae) - *HaoZeke*
- serve metadata schema at its $id URL - (10c56cf) - *HaoZeke*
- last markdown-bold leak in bindings ingest table - (89bdbc6) - *HaoZeke*
- fix org export (subscripts, TOC dumps, bold leaks, parity table, crate API link) - (1bfd4e1) - *HaoZeke*
- dedupe Ecosystem nav group and harden navbar logo theme swap - (5b7f8a0) - *HaoZeke*
- align design rationale with formal paper tone - (0715560) - *HaoZeke*
- field-wide best interchange thesis for CON and readcon-db - (0335d0a) - *HaoZeke*
- assert CON+hourglass as default optimizer interchange - (b2b2738) - *HaoZeke*
- ecosystem placement over checklist superiority claims - (44ad9e8) - *HaoZeke*
- reviewer-facing design rationale in architecture, evolution, FAQ - (47873fe) - *HaoZeke*
- optional cuda allocate/H2D in bindings and issue-status - (1f93fd3) - *HaoZeke*
- link readcon-db install and Pages from ecosystem nav - (fec39f9) - *HaoZeke*
- point ecosystem links at live readcon-db install - (fa40f17) - *HaoZeke*
- override theme pre{display:grid} for code fences - (61925a9) - *HaoZeke*
- setProperty important for inline code token spans - (e28a613) - *HaoZeke*
- force inline code token spans in page JS - (ba2ada2) - *HaoZeke*
- fix code fence whitespace (unwrap data-line + inline tokens) - (b7cba74) - *HaoZeke*
- unwrap Sphinx data-line spans for correct code whitespace - (b7e9b3a) - *HaoZeke*
#### Tests
- (**coverage**) push library line coverage to ≥90% - (cf6772e) - *HaoZeke*
- (**cuda**) gate allocate_non_cpu on not(feature=cuda) - (9500223) - *HaoZeke*
- (**docs**) run Org Babel tutorials in CI via tangle + execute - (45cfe3d) - *HaoZeke*
- (**docs**) ban deliberately-small hedging phrases - (23e0104) - *HaoZeke*
- (**python**) gate Diátaxis tutorials on CI pytest - (c8ced7b) - *HaoZeke*
#### CI
- (**bench**) criterion continue-on-error so ASV comment posts - (faa9a8e) - *HaoZeke*
- (**bench**) rebase before pushing refreshed Cachegrind numbers - (3251721) - *HaoZeke*
- (**coverage**) instrument Python/Julia/Fortran bindings for Codecov flags - (d84c739) - *HaoZeke*
- (**coverage**) raise library coverage via full features and FFI bulk tests - (b4c32c3) - *HaoZeke*
- (**coverage**) install emacs-nox for Python tutorial Babel tests - (8e51a8d) - *HaoZeke*
- (**coverage**) OIDC Codecov uploads for lode-org + Python venv - (a37128d) - *HaoZeke*
- (**coverage**) wire Codecov multi-flag uploads for rust/python/julia/fortran - (4cf1bb7) - *HaoZeke*
- (**docs**) retry Pages deploy once on transient API failure - (bda3557) - *HaoZeke*
#### Refactoring
- (**api**) drop coords-only load path; full frames only - (08a387e) - *HaoZeke*
#### Chores
- (**bench**) refresh Cachegrind I-refs for docs - (cda13ca) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (3879e4e) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (d924369) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (843b399) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (18dcbd6) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (905a310) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (9b779aa) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (25b30e8) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (dc52d66) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (fd84eb7) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (ced8ed1) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (cbe86e8) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (14df55d) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (9bffde8) - github-actions[bot]
- (**bench**) refresh Cachegrind I-refs for docs - (2f3b47a) - github-actions[bot]
- (**capi**) regenerate C header after DLPack device status additions - (22321bc) - *HaoZeke*
- (**fortran**) lock fpm package version to 0.14.0 - (8258776) - *HaoZeke*
- (**python**) drop unused frame_positions_pyarray helper - (b99522c) - *HaoZeke*
- add cxx-dist-verify workflow for cbindgen-free packaging - (b22c999) - *HaoZeke*
- remove median wall-clock measure from API tooling - (89abcea) - *HaoZeke*
#### Style
- (**docs**) flatten admonition double-line chrome - (2d3048a) - *HaoZeke*
- (**docs**) rtrash-style hero card and nav brand strip - (5af94e2) - *HaoZeke*
- (**docs**) use icon-only marks in the site nav bar - (5251a78) - *HaoZeke*
- (**docs**) fix ghost hero logo and tighten homepage lead - (33864bd) - *HaoZeke*
- (**docs**) kill double borders on admonitions, cards, code - (b9a6b3a) - *HaoZeke*
- (**docs**) regenerate benchmark SVGs from make_plots.py - (fd8e346) - *HaoZeke*
- (**readme**) re-export README.md anchors from readme_src.org - (5f58a7d) - *HaoZeke*



## v0.14.0 - 2026-06-28
#### Features
- (**core**) `index_proj` campaign screening projection (formula, finite scalars, sections mask) with C/Python/Fortran exposure
- (**ffi**) projection and writer-canonical C ABI surfaces for corpus alignment
#### Performance
- (**parser**) SoA-primary coordinate write + stack line floats; section SoA sync without redundant position rewrite
#### Bug Fixes
- (**parse**) iterator fills SoA velocities/forces after declared sections (`sync_arrays_from_atom_data`)
#### Tests
- SoA/AoS agreement, projection equality, chemfiles pytest gated on `has_chemfiles_support()`, integration force SoA asserts

- - -

- - -

## v0.13.1 - 2026-06-26
#### Features
- (**docs**) papermill-executable chemfiles ingress notebook - (6cc9895) - *HaoZeke*
- (**python**) idiomatic chemfiles ingress and frame.select APIs - (0a12c24) - *HaoZeke*
#### Documentation
- (**chemfiles**) Diátaxis tutorial, how-to, explanation, and reference - (486fd8f) - *HaoZeke*
#### Chores
- (**release**) prepare v0.13.1 - (94b9f53) - *HaoZeke*

- - -

## v0.13.0 - 2026-06-26
#### Maintenance
- (**release**) sync meson and sphinx version to 0.13.0 - (da94d13) - *HaoZeke*
#### Merges
- land v0.11–v0.12 builder mutation, SoA, DLPack, ArcArray - (eb2101f) - *HaoZeke*
#### Features
- (**bindings**) chemfiles selection parity across C/Python/Julia surfaces - (ecfa758) - *HaoZeke*
- (**chemfiles**) Python chemfiles extra and always-on Rust API stubs - (376b407) - *HaoZeke*
- (**chemfiles**) selection grammar via C/C++/Python when enabled - (af76eea) - *HaoZeke*
- (**cpp**) compressed ConFrameWriter - (ef1c924) - *HaoZeke*
- (**ffi**) C ABI for gzip/zstd compressed writers - (c5ccbaf) - *HaoZeke*
- (**topology**) optional frame bonds + chemfiles projection (v0.13.0) - (84c7ab3) - *HaoZeke*
- optional chemfiles import into ConFrame with metadata - (c7d68a5) - *HaoZeke*
#### Bug Fixes
- (**capi**) always export chemfiles selection FFI; skip Win chemfiles wheels - (a17339e) - *HaoZeke*
- (**chemfiles**) preserve display name/type sidecars for selection parity - (fae51fe) - *HaoZeke*
- (**cpp**) use RKR_STATUS_SUCCESS in compressed writer wrapper - (aaa0932) - *HaoZeke*
- (**docs**) bind antics tracker to site token - (5b54192) - *HaoZeke*
#### Documentation
- (**changelog**) complete v0.11–v0.13 narrative for the v0.13.0 cut - (d696f08) - *HaoZeke*
- (**contributing**) release-PR, crates.io token, and tag CI map - (1aa4c3e) - *HaoZeke*
- (**faq,bindings**) point chemfiles FAQ and matrix at tutorials - (8f8d275) - *HaoZeke*
- (**tutorials**) chemfiles converter and bond-angle selection guides - (492fb3a) - *HaoZeke*
#### Tests
- (**chemfiles**) port selection.cpp topology regression + fix bond index remap - (59efd43) - *HaoZeke*
- cover compressed writer round-trip through the C ABI - (dae4743) - *HaoZeke*
#### Build system
- (**cbindgen**) sync header and define chemfiles feature guard - (0e92d3a) - *HaoZeke*
- (**cbindgen**) regenerate C header for compressed writers - (4182f9b) - *HaoZeke*
- (**chemfiles**) set CMAKE_POLICY_VERSION_MINIMUM for chemfiles-sys - (6d1b173) - *HaoZeke*
#### CI
- (**crates**) resolve publish version from Cargo.toml - (6595554) - *HaoZeke*
- (**release**) cargo-dist PR plan, crates.io secret workflow, checklist script - (b8a80c8) - *HaoZeke*
- (**wheels**) run pyproject variant select under bash on Windows - (d5212e5) - *HaoZeke*
- (**wheels**) use include-only matrix for dual distributions - (f1de0d8) - *HaoZeke*
- (**wheels**) dual matrix for readcon and readcon-chemfiles on PyPI - (2d294b0) - *HaoZeke*
- (**wheels**) retry maturin on transient crates.io failures - (2f843e8) - *HaoZeke*
#### Chores
- (**release**) prepare v0.13.0 - (9d34e66) - *HaoZeke*

- - -

## v0.12.0 - 2026-05-11
#### Work in progress
- (**builder**) arc-push helpers + drop positions_dlpack_mut for v0.12 - (7548148) - *HaoZeke*
- (**builder**) switch storage from Array2/Array1 to ArcArray2/ArcArray1 - (cd45814) - *HaoZeke*
#### Features
- (**ffi+cpp**) rkr_frame_builder_clone + C++ ConFrameBuilder::clone() - (00e6e08) - *HaoZeke*
#### Tests
- (**builder**) clone_shares_storage_until_cow demonstrates ArcArray semantics - (512872c) - *HaoZeke*
#### Build system
- (**cbindgen**) regenerate readcon-core.h with rkr_frame_builder_clone - (6c2a676) - *HaoZeke*

- - -

## v0.11.4 - 2026-05-10
#### Features
- (**builder**) add set_atom_id(i, atom_id) for post-add atom-id mutation - (8fed5a5) - *HaoZeke*
#### Documentation
- (**bib**) cite Bigi et al. (metatensor JCP 2026) via sphinxcontrib-bibtex - (a3a9d6c) - *HaoZeke*
#### Build system
- (**cbindgen**) regenerate readcon-core.h with set_atom_id - (876eaaa) - *HaoZeke*

- - -

## v0.11.3 - 2026-05-10
#### Features
- (**helpers**) map D and T to Z=1; clarify informational/non-binding semantics - (a3e3c3a) - *HaoZeke*

- - -

## v0.11.2 - 2026-05-10
#### Features
- (**ffi+cpp**) raw-pointer data accessors for in-process hot path - (67d364d) - *HaoZeke*
#### Build system
- (**cbindgen**) regenerate readcon-core.h with raw-pointer data accessors - (b5f9de1) - *HaoZeke*

- - -

## v0.11.1 - 2026-05-10
#### Bug Fixes
- (**cbindgen**) forward-declare RKRDLManagedTensorVersioned in C header - (99967fc) - *HaoZeke*
#### Documentation
- (**changelog**) add v0.11.0 entry - (f7f7941) - *HaoZeke*

- - -

## v0.11.0 - 2026-05-10
#### Dependencies
- (**builder**) hard-dep dlpk + ndarray for v0.11 SoA storage - (bb3e7bd) - *HaoZeke*
#### Features
- (**array**) introduce src/array.rs with Array trait + ndarray backing - (23a02bd) - *HaoZeke*
- (**builder**) in-place mutation API for ConFrameBuilder - (4dcdd76) - *HaoZeke*
- (**cpp**) C++ wrapper for v0.11.0 in-place builder mutation - (e093b7e) - *HaoZeke*
- (**ffi**) tier-3 DLPack export functions for builder fields - (40a4de6) - *HaoZeke*
- (**ffi**) C ABI for v0.11.0 in-place builder mutation - (82ce7a6) - *HaoZeke*
#### Documentation
- (**spec**) codify v0.11 ndarray storage + DLPack contract in §17 - (58048e1) - *HaoZeke*
- (**spec**) add builder mutation surface (informative) to spec.org - (b92b6a6) - *HaoZeke*
#### Tests
- (**dlpack**) pin cross-language export contract for builder fields - (64ac443) - *HaoZeke*
- (**ffi**) smoke tests for DLPack tier-3 export - (f7c187f) - *HaoZeke*
#### Refactoring
- (**builder**) SoA storage via ndarray::Array2/Array1 with DLPack - (1fe6dc6) - *HaoZeke*
#### Chores
- (**version**) bump readcon-core to 0.11.0 - (e2fb998) - *HaoZeke*

- - -

## v0.10.0 - 2026-05-10
#### Generated
- regenerate CHANGELOG.md from cog - (303be90) - *HaoZeke*
- regenerate CHANGELOG.md from cog - (b3caca7) - *HaoZeke*
#### Maintenance
- bump to v0.10.0 - (35ee566) - *HaoZeke*
#### Documentation
- (**analytics**) swap site-foot Umami credit for antics - (4ac3f97) - *HaoZeke*
- (**architecture**) document cargo-c install contract - (9a64ac4) - *HaoZeke*
- (**contributing**) document profile-guided optimisation workflow - (9822fda) - *HaoZeke*
- (**export**) publish docs/orgmode/img/ assets to docs/source/img/ - (0381f18) - *HaoZeke*
- (**faq,bindings**) cover v0.10.0 surface (energies, zstd, atom_id index, NumPy views, metatensor) - (17ce6fc) - *HaoZeke*
- (**spec**) expand energies section with RFC 2119 normative language - (1c4020f) - *HaoZeke*
- (**spec**) document the energies section format - (effb179) - *HaoZeke*
#### Benchmarks
- add trajectory-style write fixture with heavy shared metadata - (71cbbb5) - *HaoZeke*
- write 100-frame trajectory through ConFrameWriter - (4b960b9) - *HaoZeke*
#### Features
- (**bindings**) plumb per-atom energies through every binding - (596862c) - *HaoZeke*
- (**cpp**) morton_sort + atom_index_by_id mirroring the FFI - (a198e57) - *HaoZeke*
- (**helpers**) expose symbol/atomic-number lookup via FFI - (f214fd6) - *HaoZeke*
- (**julia**) morton_sort, atom_index_by_id, build_atom_id_index - (ade1551) - *HaoZeke*
- (**metatensor**) export per-atom positions / velocities / forces / energies as TensorBlocks - (737dc0d) - *HaoZeke*
- (**perf**) Morton spatial sort + O(1) atom_id reverse index - (ed8079d) - *HaoZeke*
- (**python**) NumPy array views for coords / velocities / forces / energies / atom_ids - (55940cc) - *HaoZeke*
- (**python**) add morton_sort, atom_index_by_id, build_atom_id_index - (b3d0a8a) - *HaoZeke*
- (**spec**) add energies section for per-atom energy contributions - (32afa53) - *HaoZeke*
- (**zstd**) add transparent zstd compression behind feature flag - (51dd170) - *HaoZeke*
#### Bug Fixes
- (**metatensor**) use Labels::count for row count in test (size = ndim) - (1582e08) - *HaoZeke*
- (**metatensor**) use as_ndarray_lock + RwLock read in shape assertion - (0ec5616) - *HaoZeke*
- (**metatensor**) pass ArrayD (dynamic dim) to TensorBlock::new - (eec2a8c) - *HaoZeke*
- (**parser**) keep string-based identity parsing for strict v2 semantics - (9572c96) - *HaoZeke*
- (**python**) align ndarray dep with numpy 0.28's transitive ndarray 0.17 - (7024d26) - *HaoZeke*
- (**release**) set User-Agent on crates.io skip check; skip existing wheels on PyPI - (342b0d1) - *HaoZeke*
- (**wheels**) skip-existing on PyPI publish so re-runs fill missing wheels - (29480aa) - *HaoZeke*
#### Performance
- (**iterators**) add memchr-backed forward_fast skip path - (c41abf5) - *HaoZeke*
- (**parallel**) boundary scan via forward_fast (O(N), not O(N^2)) - (48134ee) - *HaoZeke*
- (**parser**) arena-back per-atom parse buffers via bumpalo - (a94aa9b) - *HaoZeke*
- (**parser**) lift identity columns from already-parsed floats; fix energies validate - (dfb5bcf) - *HaoZeke*
- (**profile**) tighten release and dist build profiles - (9538ea1) - *HaoZeke*
- (**writer**) cache the serialised JSON metadata line across frames - (5663a6c) - *HaoZeke*
#### Revert
- (**parser**) drop bumpalo arena experiment - (ba74d8e) - *HaoZeke*
- (**perf**) drop Morton spatial sort from v0.10.0 surface - (2ee6daa) - *HaoZeke*
#### Tests
- (**julia**) update CAtom/CFrame field order tests for energy fields - (6bdab08) - *HaoZeke*
- (**metatensor**) smoke test the four block builders - (14f861a) - *HaoZeke*
- (**python**) cover NumPy array views + atom_id index - (6070251) - *HaoZeke*
- (**types**) cover morton_encode locality, sort+type grouping, atom_id index - (971c04f) - *HaoZeke*
#### Build system
- (**pixi**) refresh lockfile for numpy>=1.22 in python feature env - (230ef4c) - *HaoZeke*
- (**pixi**) add numpy to python feature env so array tests run - (2d0092d) - *HaoZeke*
- (**release**) add publish-crates-io job to release workflow - (039d1a5) - *HaoZeke*

- - -

## v0.9.0 - 2026-05-10
#### Maintenance
- bump to v0.9.0 - (b1cc006) - *HaoZeke*
#### Buildsystem
- (**capi**) trim cargo-c metadata to defaults, fold drift check into script - (71c1380) - *HaoZeke*
- (**capi**) ship pre-generated header, drop cbindgen build dep - (c4379bd) - *HaoZeke*
#### Features
- (**builder**) validate metadata schema in set_metadata_json - (ed1b470) - *HaoZeke*
- (**cpp**) mark legacy fields deprecated, document standard, polish iterator - (df5f6b4) - *HaoZeke*
- (**cpp**) improve C++ wrapper ergonomics - (d81eefd) - *HaoZeke*
- (**ffi**) preserve builder masks and forces - (c849c90) - *HaoZeke*
- (**ffi**) use structured RKRStatus enum for error handling - (184c0ba) - *HaoZeke*
- (**julia**) add metadata and writer support - (7b936d1) - *HaoZeke*
- (**parser**) enforce strict v2 validation - (f55e4e4) - *HaoZeke*
- (**parser**) validate section identity on request - (758a30f) - *HaoZeke*
- (**python**) expose live frame containers - (cb22ebf) - *HaoZeke*
- (**repo**) add CITATION.cff - (d76985e) - *HaoZeke*
#### Bug Fixes
- (**capi**) restore pkg_config filename so install drops readcon-core.pc - (c98224b) - *HaoZeke*
- (**ffi**) harden status and Julia ABI bindings - (f110726) - *HaoZeke*
- (**python**) preserve [String; 2] prebox_header for Python ABI - (f11a565) - *HaoZeke*
- (**python**) convert metadata through native objects - (172a422) - *HaoZeke*
- (**python**) expose native metadata values - (4232740) - *HaoZeke*
- (**types**) exclude cached fields from FrameHeader equality - (f7ce57f) - *HaoZeke*
#### Performance
- (**parser**) drop intermediate String for Arc<str> symbol; fold validate extraction - (bde2fce) - *HaoZeke*
- (**parser**) cache sections_declared flag instead of re-parsing JSON - (cb1e4b9) - *HaoZeke*
- (**parser**) cache validate flag on FrameHeader - (aa68afa) - *HaoZeke*
- (**parser**) single-pass metadata extraction in parse_frame_header - (3520198) - *HaoZeke*
- (**parser**) drop unconditional is_finite from float parsers - (18a28ab) - *HaoZeke*
- (**parser**) swap sections vec via mem::take instead of clone - (1959da5) - *HaoZeke*
- (**python**) drop serde_json::Value roundtrip in metadata getters - (fdfe6ed) - *HaoZeke*
#### Documentation
- (**analytics**) replace dead Umami snippet with antics tracker - (35007b8) - *HaoZeke*
- (**analytics**) replace dead Umami snippet with antics tracker - (1bff978) - *HaoZeke*
- (**bindings**) add parity matrix; document Python and Julia typed metadata setters - (5fefc40) - *HaoZeke*
- (**bindings**) document ergonomic binding parity - (20620ce) - *HaoZeke*
- (**bindings**) refresh FFI and metadata references - (d94412d) - *HaoZeke*
- (**ffi**) document ownership, sentinels, threading, error signaling - (33d0a81) - *HaoZeke*
- (**ffi**) add safety sections and optimize symbol storage with Arc<str> - (db2a680) - *HaoZeke*
- (**readme**) expand to Diataxis structure - (86c4ca2) - *HaoZeke*
- (**readme**) remove quick-start trailing whitespace - (63a9a6e) - *HaoZeke*
- (**spec**) enumerate validation rules with ParseError variants - (cfabf9c) - *HaoZeke*
- (**types**) document each meta:: constant with JSON type and semantics - (52ff5ca) - *HaoZeke*
#### Tests
- (**lint**) satisfy strict clippy checks - (08acf7f) - *HaoZeke*
#### Refactoring
- (**builder**) unify ConFrameBuilder on &mut self -> &mut Self - (1df0561) - *HaoZeke*
- (**builder,ffi**) collapse add_atom fan-out - (afffbc5) - *HaoZeke*
- (**core**) drive-by ergonomic cleanups - (1082d72) - *HaoZeke*
- (**core**) replace Rc with Arc for thread-safety and fix clippy warnings - (f43728d) - *HaoZeke*
- (**python**) use [String; 2] for prebox/postbox header in PyConFrame - (0f73aca) - *HaoZeke*
- (**types**) wrap managed JSON line in PreboxHeader struct - (d04620b) - *HaoZeke*
- (**types**) collapse per-axis Option<f64> velocity/force fields - (3893985) - *HaoZeke*
- (**types**) centralize JSON metadata key constants - (ece4d94) - *HaoZeke*
- (**types**) derive PartialEq for AtomDatum and ConFrame - (c4f429b) - *HaoZeke*
#### Chores
- (**julia**) ignore local test manifest - (321cd28) - *HaoZeke*
#### Style
- (**lints**) scope clippy allows from crate-level to call sites - (334aaec) - *HaoZeke*
- (**parser**) satisfy strict validation lints - (36dbb89) - *HaoZeke*
- apply rustfmt - (76e4aa8) - *HaoZeke*

- - -

## v0.8.0 - 2026-04-20
#### Buildsystem
- (**capi**) add cargo-c metadata and compatibility feature - (f776281) - *HaoZeke*
#### Maintenance
- bump to v0.8.0 - (f5b14a8) - *HaoZeke*
#### Generated
- regenerate CHANGELOG.md from cog - (4520b3e) - *HaoZeke*
#### Features
- (**ffi**) add builder metadata setters and JSON escape hatch - (75a756e) - *HaoZeke*
- (**python**) add metadata helper parity across bindings - (3d6ca04) - *HaoZeke*
#### Bug Fixes
- (**parallel**) use Arc for shared atom symbols - (5224b02) - *HaoZeke*
#### Documentation
- (**readme**) regenerate from readme_src.org - (ec03eb9) - *HaoZeke*

- - -

## v0.7.3 - 2026-03-27
#### Generated
- regenerate CHANGELOG.md from cog - (0cc3353) - *HaoZeke*
#### Chores
- bump to v0.7.3 - (180a49d) - *HaoZeke*

- - -

## v0.7.2 - 2026-03-27
#### Features
- pbc + lattice_vectors metadata, changelog catch-up, v0.7.2 - (e2df964) - *HaoZeke*
- pbc and lattice_vectors metadata keys, bump to v0.7.1 - (c370728) - *HaoZeke*

- - -

## v0.7.1 - 2026-03-26
#### Bug Fixes
- use path.string().c_str() for Windows wchar_t compatibility - (ce8f6ba) - *HaoZeke*

- - -

## v0.7.0 - 2026-03-25
#### Benchmarks
- publication-quality plots, feature matrix, Pareto front - (a44e269) - *HaoZeke*
- scaling benchmarks with memory usage across file sizes - (851076a) - *HaoZeke*
- add C sscanf reader, real 4-way comparison - (861191e) - *HaoZeke*
- real cross-implementation numbers (readcon 8-9x faster than ASE) - (3e40cdd) - *HaoZeke*
#### Documentation
- rewrite spec.org as implementation-neutral format standard - (75f55b6) - *HaoZeke*
- evolution rationale, reference impls, benchmark script, spec bitmask table - (06c26d2) - *HaoZeke*
- spec update for forces/sections/compression, FAQ, benchmarks - (73e4edd) - *HaoZeke*
- add recommended metadata keys to CON spec - (389d16f) - *HaoZeke*
#### Maintenance
- rebuild .gitignore with gibo (Rust, C++, C, Python, CMake, macOS, Linux) - (e4458cb) - *HaoZeke*
#### Features
- per-direction constraint bitmask (column 4) - (c67a499) - *HaoZeke*
- test fixtures, integration tests, version bump to v0.7.0 - (e018c08) - *HaoZeke*
- transparent gzip compression for read and write - (41ef92a) - *HaoZeke*
- forces support with JSON-declared sections - (d24e1d5) - *HaoZeke*
- typed metadata helpers on FrameHeader - (33c74ec) - *HaoZeke*
#### Bug Fixes
- (**ci**) update C/C++ headers and RPC for bitmask + force fields - (c6f9444) - *HaoZeke*
- (**ci**) target bench binary in benchmark workflow - (7e5d910) - *HaoZeke*
- remove compiled benchmark binary from repo, add to gitignore - (634b8d7) - *HaoZeke*
- update Python tests for fixed: [bool; 3] API - (37f9dd5) - *HaoZeke*
- remove archived ASE/eOn Python (use installed packages instead) - (91b0f79) - *HaoZeke*
#### CI
- add doc preview commenter workflow for PRs - (7de693c) - *HaoZeke*
#### Chores
- (**docs**) orgmode fixes - (c41f3e9) - *HaoZeke*
- (**docs**) exclude auto-generated binary docs from sphinx build - (8469e90) - *HaoZeke*
- (**docs**) standardize atom_id terminology across all org files - (28d9917) - *HaoZeke*
- (**docs**) fix broken link - (875f4b1) - *HaoZeke*
- (**docs**) rework - (84addba) - *HaoZeke*
- (**org**) format - (cbfb637) - *HaoZeke*
- (**spec**) cleanup - (4787b8f) - *HaoZeke*
- (**title**) no  ~~ - (e699b01) - *HaoZeke*

- - -

## v0.6.0 - 2026-03-25
#### Features
- JSON metadata line on line 2 of CON header (spec v2) - (ac94cd1) - *HaoZeke*

- - -

## v0.5.2 - 2026-03-25
#### Features
- transfer velocities and masses in ASE conversion - (633adfa) - *HaoZeke*
#### Chores
- bump to v0.5.2 - (9fbae89) - *HaoZeke*

- - -

## v0.5.1 - 2026-03-25
#### Features
- transfer atom_id to/from ASE Atoms via tags and custom array - (75fc1ef) - *HaoZeke*
#### Bug Fixes
- do not overwrite ASE tags in to_ase(), use only atom_id array - (3f99f49) - *HaoZeke*

- - -

## v0.5.0 - 2026-03-22
#### Features
- (**spec**) clarify column 5 as original atom index, make optional - (b9df215) - *HaoZeke*
- expose spec version as compile-time and runtime constants - (be99967) - *HaoZeke*
#### Bug Fixes
- (**ci**) use explicit features for coverage, skip parallel - (18723c5) - *HaoZeke*
- (**rpc**) capnpc src_prefix, capnp-rpc 0.20 API compat - (9a2407f) - *HaoZeke*
- update TurtleTech turtle SVG (closed arm paths) - (2020bc3) - *HaoZeke*
#### Documentation
- (**spec**) rewrite as versioned normative spec (v1, v2) - (9c2caf2) - *HaoZeke*
- update orgmode docs for spec v2 and version query APIs - (81e61ab) - *HaoZeke*

- - -

## v0.4.4 - 2026-03-16
#### Documentation
- add v0.4.0-v0.4.3 changelog, update tutorials and bindings - (3eed202) - *HaoZeke*
#### Features
- (**docs**) add Umami analytics and TurtleTech footer - (9f5606b) - *HaoZeke*
#### Bug Fixes
- (**bld**) use link_args instead of link_with in declare_dependency - (261aa19) - *HaoZeke*
- (**bld**) do not install cargo custom_target - (a861711) - *HaoZeke*
- Windows support for meson build - (3b80468) - *HaoZeke*
#### Chores
- bump to v0.4.4 - (ec241bc) - *HaoZeke*

- - -

## v0.4.3 - 2026-02-24
#### Bug Fixes
- (**ci**) set PYO3_PYTHON for coverage with --all-features - (7ebbd3c) - *HaoZeke*
#### Performance
- use read_to_string for small files, add read_first_frame - (fc1b0d6) - *HaoZeke*
#### Chores
- bump to v0.4.3 - (d797dc3) - *HaoZeke*

- - -

## v0.4.2 - 2026-02-24
#### Tests
- add coverage for precision, constructors, mass roundtrip - (ebc3873) - *HaoZeke*
#### Features
- (**py**) expose per-atom mass in Python bindings, bump v0.4.2 - (0c08b7f) - *HaoZeke*
#### Bug Fixes
- (**ci**) add cargo bin to PATH for sphinx-rustdocgen - (e36eabb) - *HaoZeke*

- - -

## v0.4.1 - 2026-02-24
#### Bug Fixes
- (**docs**) toctree rendering, add sphinxcontrib-rust for Rust API docs - (1f5aa2b) - *HaoZeke*
#### CI
- add release workflow for native library artifacts - (dfdc873) - *HaoZeke*
#### Chores
- (**version**) v0.4.1 - (a37ef79) - *HaoZeke*

- - -

## v0.4.0 - 2026-02-24
#### Buildsystem
- modernize CI workflows - (5b93a7f) - *HaoZeke*
#### Features
- add Python constructors, precision, and ASE conversion - (32ed476) - *HaoZeke*
- add frame builder and mmap reader FFI - (c73a971) - *HaoZeke*
- add configurable writer precision - (b5b2752) - *HaoZeke*
- add Rust-native ConFrameBuilder - (406bee3) - *HaoZeke*
#### Bug Fixes
- (**ci**) use pixi for coverage workflow capnproto - (7edfff3) - *HaoZeke*
- (**ci**) regenerate pixi.lock - (e219ce2) - *HaoZeke*
- (**ci**) switch meson build to cargo custom_target - (bd0627d) - *HaoZeke*
- docs build with MELPA ox-rst, pixi pypi deps, setup-pixi v0.9.4 - (9988860) - *HaoZeke*
#### Chores
- (**version**) v0.4.0 - (16d9d01) - *HaoZeke*

- - -

## v0.3.2 - 2026-02-24
#### Buildsystem
- add benchmark regression CI, fix wheel builds, update README - (317258f) - *HaoZeke*
#### Chores
- (**version**) v0.3.2 - (bf38176) - *HaoZeke*

- - -

## v0.3.1 - 2026-02-24
#### Chores
- (**version**) v0.3.1 - (46d9b38) - *HaoZeke*

- - -

## v0.3.0 - 2026-02-24
#### Buildsystem
- add CMakeLists.txt and update meson.build for subproject use - (01738af) - *HaoZeke*
#### Documentation
- add developer workflow, release guidelines, contributing guide - (7792fe3) - *HaoZeke*
- update README source with convel, bindings, and performance features - (eda3109) - *HaoZeke*
- add tutorials page with examples for all languages - (931823a) - *HaoZeke*
- add Sphinx docs site with org-mode source and con/convel spec - (e6c8c23) - *HaoZeke*
#### Enhancements
- update C/C++ examples with velocity field access - (d37ac52) - *HaoZeke*
- integrate fast-float2, memmap2 reader, and parallel parsing - (13dc682) - *HaoZeke*
#### Features
- add Rust standalone usage example - (f4d2838) - *HaoZeke*
- add Julia ccall bindings package - (07e0288) - *HaoZeke*
- add PyO3 Python bindings with read/write functions - (eb2b971) - *HaoZeke*
- add Cap'n Proto RPC schema, server, and client - (f5e01df) - *HaoZeke*
- add convel format support with optional velocity fields - (d4c699f) - *HaoZeke*
#### Bug Fixes
- add readme to pyproject.toml for PyPI long description - (934073e) - *HaoZeke*
- bump PyO3 to 0.28 and fix Python build configuration - (13f3837) - *HaoZeke*
#### CI
- add Python wheel CI/CD with PyPI publishing via trusted publisher - (89cd7eb) - *HaoZeke*
#### Chores
- (**version**) v0.3.0 - (55838f6) - *HaoZeke*

- - -

## v0.2.0 - 2025-08-14
#### Buildsystem
- Bump for doctests - (bfe85e1) - *HaoZeke*
- Enable doctests - (1d79f3a) - *HaoZeke*, *bonzini*
#### Maintenance
- Bump versions - (3619311) - *HaoZeke*
- Even faster fails - (f729de5) - *HaoZeke*
- Cleanup and reduce scope - (a734715) - *HaoZeke*
- Cleanup - (3575fcf) - *HaoZeke*
- Fail faster for the FFI writer - (a343b86) - *HaoZeke*
- Nicer documentation - (84b33db) - *HaoZeke*
- Cleanup with constants - (70cad4f) - *HaoZeke*
- Minor cleanup - (a9892c6) - *HaoZeke*
- Remove dup - (dade44d) - *HaoZeke*
- Update format string - (a874a98) - *HaoZeke*
- Fix test [BENCH] - (b53fa91) - *HaoZeke*
- Use more constants - (973f924) - *HaoZeke*
- Update gitig - (64e9a79) - *HaoZeke*
- Add an inverse helper for writes - (6170681) - *HaoZeke*
- Minor documentation update - (b89931a) - *HaoZeke*
#### Tests
- Add some for writers - (0a59fcd) - *HaoZeke*
#### Generated
- Update generated readme - (0277e8b) - *HaoZeke*
- Update with a void pointer - (f415740) - *HaoZeke*
#### Documentation
- Discuss the design.. - (9229f0d) - *HaoZeke*
#### Enhancements
- Single pass for the writer - (ae39401) - *HaoZeke*
- More ergonomic without constants for C++ - (7d78227) - *HaoZeke*
- Add a cache for better performance - (ec8244d) - *HaoZeke*
- Rework to use a writer object - (7029562) - *HaoZeke*
- Update to do better on benchmarks - (063a89c) - *HaoZeke*
- Setup the C++ API - (c54daf7) - *HaoZeke*
- Rework to use opaque pointers - (736bb71) - *HaoZeke*
- Rework the FFI for writes - (baae1c8) - *HaoZeke*
- Update the C API sample - (5854ccc) - *HaoZeke*
- Rework CLI to test things a bit - (a1177b6) - *HaoZeke*
- Add a basic writer - (9b825f8) - *HaoZeke*
#### CI
- Try to run benchmarks more - (049c077) - *HaoZeke*
#### Chores
- (**version**) v0.2.0 - (6b762d9) - *HaoZeke*

- - -

## v0.1.1 - 2025-07-19
#### Maintenance
- Fix category tags - (19b7499) - *HaoZeke*
- Bump version - (09ae400) - *HaoZeke*
- Stop hardcoding paths - (7dbb381) - *HaoZeke*
- More sane returns - (66fed6a) - *HaoZeke*
- Add a valgrind suppression file - (9ea9c89) - *HaoZeke*
- Rework to better explain behavior - (d65634a) - *HaoZeke*
- Try to use cargo-dist for generating things - (2ff5ce6) - *HaoZeke*
- Fix license and keywords - (aa016b2) - *HaoZeke*
#### Bugfixes
- Fixup a misunderstanding of lifetimes - (038cc5c) - *HaoZeke*
#### Generated
- Update for criterion - (f1fcfa2) - *HaoZeke*
#### Enhancements
- Demonstrate more of the C++ usage - (f9f838c) - *HaoZeke*
- Setup the iterator usage in the C example - (596f65a) - *HaoZeke*
- Add a more elegant iterator interface to C++ - (706f14b) - *HaoZeke*
- Expose iterators through C interface - (aad794a) - *HaoZeke*
- Implement a basic forward skipper - (6e2c8a4) - *HaoZeke*
#### Benchmarks
- Add iterator validation - (9c49c86) - *HaoZeke*
#### Tests
- Add a test for the forward iterator - (0917875) - *HaoZeke*
#### Buildsystem
- Use the multi con for examples - (cbdfd6a) - *HaoZeke*
#### CI
- Only run benchmarks on request - (222d727) - *HaoZeke*
- Kill useless release thing - (96aa79a) - *HaoZeke*
- Run benchmarks - (f60a32a) - *HaoZeke*
- Use valgrind for gha - (0b2179e) - *HaoZeke*
#### Chores
- (**version**) v0.1.1 - (17cb3b0) - *HaoZeke*

- - -

## v0.1.0 - 2025-07-19
#### Tests
- Update for multi con reads - (6590e83) - *HaoZeke*
- Add more unit tests - (7cd595d) - *HaoZeke*
- Add a more interesting test - (b4c0049) - *HaoZeke*
- Start with a simple test - (fbd71c7) - *HaoZeke*
#### Data
- Import test data from readCon - (c5cf85e) - *HaoZeke*
#### Enhancements
- Add and check a C++ interface - (b713997) - *HaoZeke*
- Add an example for the C API usage - (94cd71d) - *HaoZeke*
- First pass at a baseline C FFI - (577d185) - *HaoZeke*
- Start wiring up C connections for readcon - (5f35e54) - *HaoZeke*
- Add in first working CLI - (74c25fb) - *HaoZeke*
- Add in an iterator - (f7a618d) - *HaoZeke*
- Parse a single frame - (d79938a) - *HaoZeke*
- Setup the parse header function - (4491175) - *HaoZeke*
- Start with error types and a parser - (817e8a8) - *HaoZeke*
- Setup some nicer error handling - (f054edd) - *HaoZeke*
- Use cog - (7d09a68) - *HaoZeke*
#### Maintenance
- Use a tag prefix - (f1f68af) - *HaoZeke*
- Minor renaming - (a871512) - *HaoZeke*
- Be safer to ensure null termination - (ca239bc) - *HaoZeke*
- Update cog setup - (96cbe69) - *HaoZeke*
- Cleanup build for release details - (9af5629) - *HaoZeke*
- Additions for coverage - (3d985ee) - *HaoZeke*
- Stop using designated initializers for hpp - (9bab1f9) - *HaoZeke*
- Finish renaming things - (9e8b5d2) - *HaoZeke*
- Saner default settings, switch to C - (c93c562) - *HaoZeke*
- Enhance the cbindgen file - (54d2fcb) - *HaoZeke*
- Pin a rust version - (d7a6c76) - *HaoZeke*
- Silence clippy - (45dbe6c) - *HaoZeke*
- More output from the header - (04f0715) - *HaoZeke*
- Restructure into a helper and use mass - (eb8d91b) - *HaoZeke*
- Add cbindgen as a build dep - (97cb1c9) - *HaoZeke*
- Fixup for subproject usage - (699d8df) - *HaoZeke*
- Rename project - (2ed99c3) - *HaoZeke*
- Actually link up error struct - (94fb2bf) - *HaoZeke*
- Remember that usize is used for len() - (e51e012) - *HaoZeke*
- Start parsing a bit better - (5de8060) - *HaoZeke*
- Start working through lines - (c076bb5) - *HaoZeke*
- Add in a quick file reading CLI sample - (37422d4) - *HaoZeke*
- Add a test helper - (c896963) - *HaoZeke*
- Start with a project configuration - (5730540) - *HaoZeke*
- Initialize with cargo new - (059e4eb) - *HaoZeke*
#### Documentation
- Kang from rgpycrumbs - (07435a7) - *HaoZeke*
- Minor updates - (f46b178) - *HaoZeke*
- Minor updates - (bcd4df7) - *HaoZeke*
- Add some more - (6529b22) - *HaoZeke*
- Add a bunch - (0ba1212) - *HaoZeke*
- Minor note - (1ecc856) - *HaoZeke*
- Minor update - (489e9df) - *HaoZeke*
- Update readme from readCon - (7751124) - *HaoZeke*
#### Buildsystem
- Remove unstable rust module for stable - (bb7a200) - *HaoZeke*
- Let meson run cargo tests too - (99d4362) - *HaoZeke*
- Finalize first pass for readcon core - (ddff2bc) - *HaoZeke*
#### Generated
- Update readme - (6524e55) - *HaoZeke*
- Vendor a copy of the generated header - (127dd98) - *HaoZeke*
#### CI
- Check commits too - (0f636f1) - *HaoZeke*
- Setup a basic build and run workflow - (ff9be41) - *HaoZeke*
- Import lint and coverage - (36a3a54) - *HaoZeke*
#### Chores
- (**version**) v0.1.0 - (fd6972a) - *HaoZeke*

<!-- [[[cog exec(open("scripts/cog_inline.py").read()); emit_changelog_links(cog)]]] -->
[v0.29.0]: https://github.com/lode-org/readcon-core/compare/v0.28.0...v0.29.0
[v0.28.0]: https://github.com/lode-org/readcon-core/compare/v0.27.4...v0.28.0
[v0.27.4]: https://github.com/lode-org/readcon-core/compare/v0.27.3...v0.27.4
[v0.27.3]: https://github.com/lode-org/readcon-core/compare/v0.27.2...v0.27.3
[v0.27.2]: https://github.com/lode-org/readcon-core/compare/v0.27.1...v0.27.2
[v0.27.1]: https://github.com/lode-org/readcon-core/compare/v0.27.0...v0.27.1
[v0.27.0]: https://github.com/lode-org/readcon-core/compare/v0.26.1...v0.27.0
[v0.26.1]: https://github.com/lode-org/readcon-core/compare/v0.26.0...v0.26.1
[v0.26.0]: https://github.com/lode-org/readcon-core/compare/v0.25.1...v0.26.0
[v0.25.1]: https://github.com/lode-org/readcon-core/compare/v0.25.0...v0.25.1
[v0.25.0]: https://github.com/lode-org/readcon-core/compare/v0.23.2...v0.25.0
[v0.23.2]: https://github.com/lode-org/readcon-core/compare/v0.23.1...v0.23.2
[v0.23.1]: https://github.com/lode-org/readcon-core/compare/v0.23.0...v0.23.1
[v0.23.0]: https://github.com/lode-org/readcon-core/compare/v0.22.0...v0.23.0
[v0.22.0]: https://github.com/lode-org/readcon-core/compare/v0.21.0...v0.22.0
[v0.21.0]: https://github.com/lode-org/readcon-core/compare/v0.20.0...v0.21.0
[v0.20.0]: https://github.com/lode-org/readcon-core/compare/v0.19.0...v0.20.0
[v0.19.0]: https://github.com/lode-org/readcon-core/compare/v0.18.1...v0.19.0
[v0.18.1]: https://github.com/lode-org/readcon-core/compare/v0.18.0...v0.18.1
[v0.18.0]: https://github.com/lode-org/readcon-core/compare/v0.17.3...v0.18.0
[v0.17.3]: https://github.com/lode-org/readcon-core/compare/v0.17.2...v0.17.3
[v0.17.2]: https://github.com/lode-org/readcon-core/compare/v0.17.1...v0.17.2
[v0.17.1]: https://github.com/lode-org/readcon-core/compare/v0.17.0...v0.17.1
[v0.17.0]: https://github.com/lode-org/readcon-core/compare/v0.16.2...v0.17.0
[v0.16.2]: https://github.com/lode-org/readcon-core/compare/v0.16.1...v0.16.2
[v0.16.1]: https://github.com/lode-org/readcon-core/compare/v0.16.0...v0.16.1
[v0.16.0]: https://github.com/lode-org/readcon-core/compare/v0.15.0...v0.16.0
[v0.15.0]: https://github.com/lode-org/readcon-core/compare/v0.14.11...v0.15.0
[v0.14.11]: https://github.com/lode-org/readcon-core/compare/v0.14.10...v0.14.11
[v0.14.10]: https://github.com/lode-org/readcon-core/compare/v0.14.9...v0.14.10
[v0.14.9]: https://github.com/lode-org/readcon-core/compare/v0.14.8...v0.14.9
[v0.14.8]: https://github.com/lode-org/readcon-core/compare/v0.14.7...v0.14.8
[v0.14.7]: https://github.com/lode-org/readcon-core/compare/v0.14.6...v0.14.7
[v0.14.6]: https://github.com/lode-org/readcon-core/compare/v0.14.5...v0.14.6
[v0.14.5]: https://github.com/lode-org/readcon-core/compare/v0.14.4...v0.14.5
[v0.14.4]: https://github.com/lode-org/readcon-core/compare/v0.14.3...v0.14.4
[v0.14.3]: https://github.com/lode-org/readcon-core/compare/v0.14.2...v0.14.3
[v0.14.2]: https://github.com/lode-org/readcon-core/compare/v0.14.1...v0.14.2
[v0.14.1]: https://github.com/lode-org/readcon-core/compare/v0.14.0...v0.14.1
[v0.14.0]: https://github.com/lode-org/readcon-core/compare/v0.13.1...v0.14.0
[v0.13.1]: https://github.com/lode-org/readcon-core/compare/v0.13.0...v0.13.1
[v0.13.0]: https://github.com/lode-org/readcon-core/compare/v0.12.0...v0.13.0
[v0.12.0]: https://github.com/lode-org/readcon-core/compare/v0.11.4...v0.12.0
[v0.11.4]: https://github.com/lode-org/readcon-core/compare/v0.11.3...v0.11.4
[v0.11.3]: https://github.com/lode-org/readcon-core/compare/v0.11.2...v0.11.3
[v0.11.2]: https://github.com/lode-org/readcon-core/compare/v0.11.1...v0.11.2
[v0.11.1]: https://github.com/lode-org/readcon-core/compare/v0.11.0...v0.11.1
[v0.11.0]: https://github.com/lode-org/readcon-core/compare/v0.10.0...v0.11.0
[v0.10.0]: https://github.com/lode-org/readcon-core/compare/v0.9.0...v0.10.0
[v0.9.0]: https://github.com/lode-org/readcon-core/compare/v0.8.0...v0.9.0
[v0.8.0]: https://github.com/lode-org/readcon-core/compare/v0.7.3...v0.8.0
[v0.7.3]: https://github.com/lode-org/readcon-core/compare/v0.7.2...v0.7.3
[v0.7.2]: https://github.com/lode-org/readcon-core/compare/v0.7.1...v0.7.2
[v0.7.1]: https://github.com/lode-org/readcon-core/compare/v0.7.0...v0.7.1
[v0.7.0]: https://github.com/lode-org/readcon-core/compare/v0.6.0...v0.7.0
[v0.6.0]: https://github.com/lode-org/readcon-core/compare/v0.5.2...v0.6.0
[v0.5.2]: https://github.com/lode-org/readcon-core/compare/v0.5.1...v0.5.2
[v0.5.1]: https://github.com/lode-org/readcon-core/compare/v0.5.0...v0.5.1
[v0.5.0]: https://github.com/lode-org/readcon-core/compare/v0.4.4...v0.5.0
[v0.4.4]: https://github.com/lode-org/readcon-core/compare/v0.4.3...v0.4.4
[v0.4.3]: https://github.com/lode-org/readcon-core/compare/v0.4.2...v0.4.3
[v0.4.2]: https://github.com/lode-org/readcon-core/compare/v0.4.1...v0.4.2
[v0.4.1]: https://github.com/lode-org/readcon-core/compare/v0.4.0...v0.4.1
[v0.4.0]: https://github.com/lode-org/readcon-core/compare/v0.3.2...v0.4.0
[v0.3.2]: https://github.com/lode-org/readcon-core/compare/v0.3.1...v0.3.2
[v0.3.1]: https://github.com/lode-org/readcon-core/compare/v0.3.0...v0.3.1
[v0.3.0]: https://github.com/lode-org/readcon-core/compare/v0.2.0...v0.3.0
[v0.2.0]: https://github.com/lode-org/readcon-core/compare/v0.1.1...v0.2.0
[v0.1.1]: https://github.com/lode-org/readcon-core/compare/v0.1.0...v0.1.1
[v0.1.0]: https://github.com/lode-org/readcon-core/releases/tag/v0.1.0
<!-- [[[end]]] -->
