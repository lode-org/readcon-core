## About

`readcon-core` is the reference implementation of versioned `.con` / `.convel`. This tree is package version @READCON<sub>VERSION</sub>@. The paper lives in a separate repository. Rare-event codes already checkpoint on CON. This library is the spec and the hourglass API so the rest of the atomistic stack reads the same file everywhere: optimizers, potential drivers, analysis tools, and ML hand-off.

One frame is complete: cell, type-grouped coordinates, per-direction fixed masks, column-5 `atom_id`, optional per-atom sections (velocities, forces, energies, charges, spins, magmoms, displacements, spreads), and JSON metadata (spec v2-v4, [docs/orgmode/spec.org](docs/orgmode/spec.md)). Saddle, dimer, and NEB codes already depend on that payload.

|  |  |
|----|----|
| Layer | Role |
| Spec + hot path | Spec v4 parse/write, `validate`, units, `sections`, SoA, Cachegrind CI |
| Hourglass ABI | C / C++ / Python / Julia / Fortran (`rkr_*`): link CON into any language |
| Device / ML hand-off | DLPack (optional CUDA); optional metatensor `TensorBlock` without leaving CON authority |
| Ingress | Chemfiles import/selection: foreign structures **into** CON |
| Corpora | `index_proj` + [readcon-db](https://github.com/lode-org/readcon-db) (`cargo add` / `pip install`; [docs](https://lode-org.github.io/readcon-db/docs/)) |

Already on that path: rare-event clients, rgpot, rgpycrumbs, ASE adapters, amsel, and anything that takes DLPack or metatensor blocks.

Rust rewrite of [readCon](https://github.com/HaoZeke/readCon). Chemfiles owns format diversity at the edge; this crate owns CON fidelity on the wire and in memory.

Measurements: Cachegrind I-refs (`examples/cachegrind_harness.rs`); Python ASV on PRs (`benchmarks/`, Snakemake, memray peaks); CON peers via `benches/compare_readers.py` (and other scripts under `benches/`). See [docs/orgmode/benchmarks.org](docs/orgmode/benchmarks.md).

### Features

- **CON and convel:** Coordinates; optional sections declared in `sections` (velocities, forces, energies, charges, spins, magmoms, displacements, spreads). Velocities also auto-detect on legacy `.convel` without a `sections` key.
- **Lazy iteration:** `ConFrameIterator`; `next_with_raw_span` keeps the on-disk blob for corpus ingest.
- **Hot path:** [fast-float2](https://github.com/aldanor/fast-float-rust), [memmap2](https://docs.rs/memmap2), Cachegrind-tracked scenarios. Stock CON and convel coordinates go through the column walker: Python `read_positions` / `read_coords`, and C `rkr_read_positions` freed with `rkr_free_position_block`.
- **Fortran builder:** `builder%add_atom` and `builder%add_atom_full` take the fixed flags, then the atom id, then the mass, matching `rkr_frame_add_atom_full`.
- **Parallel frames:** Rayon behind the `parallel` Cargo feature. Pass `n_threads` of 2 or more. The default read stays on the calling thread. Equal-length frames skip the serial header walk.
- **Writers:** append an uncompressed file, flush the 8 KiB buffer, and stream one Python frame at a time. `.gz` and `.zst` select the codec.
- **ASE:** the `ase-readcon` package registers `readcon-con` and `readcon-convel` on `ase.ioformats`.
- **Bindings:** Python (PyO3), Julia (ccall), C (shipped header), C++ (RAII header), Fortran (fpm); hourglass ABI patterned on [metatensor](https://github.com/metatensor/metatensor).
- **Allocators:** Rust library builds do not install a process-wide allocator, and `default-features = false` does not include mimalloc. Applications choose their allocator in their final binary. The `mimalloc-allocator` feature is for final readcon artifacts only; the Python module and C cdylib enable it with local-dynamic TLS. The C static archive keeps the system allocator, and `static_system_alloc` remains accepted for compatibility.
- **Metadata helpers:** Typed `energy`, `frame_index`, `time`, `timestep`, `neb_bead`, `neb_band` across bindings; raw JSON still available.
- **Validation:** `validate=true` enforces finiteness, reserved keys, geometry, labels, symbols, section presence, identity columns.
- **Fidelity:** `atom_id`, per-direction fixed masks, and declared optional sections round-trip through the core reader/writer.
- **Correspondence:** `atom_id_permutation`, `reorder_like`, `check_atom_id_consistency`, and `minimum_image_displacements` pair frames by `atom_id` in Rust, Python, C, and C++.
- **Corpora:** Pair with [readcon-db](https://github.com/lode-org/readcon-db) (CON-text indexes, dedup, multi-reader; [docs](https://lode-org.github.io/readcon-db/docs/)).
- **RPC:** Cap'n Proto behind the `rpc` feature.

### Migrate onto CON

Why switch: use a real frame API and multi-language library instead of hand-rolling XYZ and a private atoms object.

- **API:** parse/write, builders, metadata, validation, compression, lazy multi-frame iteration
- **Payload:** constraints, `atom_id`, optional sections, versioned JSON on one frame
- **Selection:** `select_atoms` / `rkr_frame_select` (`name H`, bonds/angles when topology is present)
- **Languages:** hourglass `rkr_*` in Fortran / C / C++ / Python / Julia / Rust (same semantics when you add a language)
- **Corpora:** [readcon-db](https://github.com/lode-org/readcon-db) on CON text (energy / formula / sections, dedup, multi-reader; [docs](https://lode-org.github.io/readcon-db/docs/))
- **Plotting:** [chemparseplot](https://chemparseplot.rgoswami.me) (+ [rgpycrumbs](https://rgpycrumbs.rgoswami.me)) on the same files
- **Measurements:** Cachegrind I-refs; PR ASV (one runner, memray peaks); peer scripts in `benches/`. [benchmarks.org](docs/orgmode/benchmarks.md)

``` shell
# foreign → CON (needs --features chemfiles)
cargo run --release --features chemfiles -- convert structure.xyz structure.con
# Python (readcon-chemfiles or maturin --features python,chemfiles)
# python -c "import readcon; readcon.convert_to_con('structure.xyz','structure.con')"
```

How-to: [docs/orgmode/migrate.org](docs/orgmode/migrate.md). Chemfiles path (CI-run): [chemfiles-notebook](docs/orgmode/chemfiles-notebook.md). Corpora: [readcon-db docs](https://lode-org.github.io/readcon-db/docs/). Plotting: [chemparseplot](https://chemparseplot.rgoswami.me).

### Install

| Language | Install | Destination |
|----|----|----|
| Rust | `cargo add readcon-core` | [docs.rs](https://docs.rs/readcon-core) |
| Python | `pip install readcon` | [PyPI](https://pypi.org/project/readcon/) |
| Python + chemfiles | `pip install readcon-chemfiles` | [PyPI](https://pypi.org/project/readcon-chemfiles/) |
| readcon-db | `cargo add readcon-db` / `pip install readcon-db` | [docs](https://lode-org.github.io/readcon-db/docs/) |
| Julia | `julia --project=julia/ReadCon -e 'using Pkg; Pkg.instantiate()'` | [bindings](docs/orgmode/bindings.md) |
| C / C++ CMake | `FetchContent` / `find_package(readcon-core)` (cxx tarball) | headers + `libreadcon_core` + `readcon-core.pc` |
| C / C++ Meson | `dependency('readcon-core')` (in-tree wrap-file) | same |
| C / C++ cargo-c | `cargo cinstall --release --prefix /usr/local` | same |

The C/C++ headers are **shipped** (`include/readcon-core.h`). cbindgen is a maintainer tool, not a consumer dependency. C99 (`readcon-core.h`) or C++17 (`readcon-core.hpp`) compiler. FetchContent URL: `readcon-core-cxx-$VERSION.tar.gz` on the GitHub Release. Full matrix: [getting-started](docs/orgmode/getting-started.md).

### Tutorial

Install, read a multi-frame fixture, inspect `atom_id`, write a round-trip, build a frame with energy. Full steps: [docs/orgmode/tutorial.org](docs/orgmode/tutorial.md) (or the published HTML `tutorial` page).

Short Python path from the repository root:

``` python
import readcon

for frame in readcon.iter_con("resources/test/tiny_multi_cuh2.con"):
    print(frame.cell, len(frame), frame.energy)

frames = readcon.read_con("resources/test/tiny_multi_cuh2.con")
readcon.write_con("out.con", frames)

atoms = [readcon.Atom("Cu", 0.0, 0.0, 0.0, atom_id=0, mass=63.546)]
frame = readcon.ConFrame(cell=[10.0, 10.0, 10.0], angles=[90.0, 90.0, 90.0], atoms=atoms)
frame.set_energy(-42.5)
frame.write_con("built.con")
```

Rust smoke (same fixture):

``` shell
cargo run --example rust_usage -- resources/test/tiny_multi_cuh2.con
```

Other languages and task recipes: [docs/orgmode/howto.org](docs/orgmode/howto.md). Conversion from XYZ/PDB/GRO: [chemfiles-tutorial](docs/orgmode/chemfiles-tutorial.md).

### Design Decisions

- **Lazy parsing:** `ConFrameIterator` parses one frame at a time for large trajectories.
- **Hourglass FFI:** shipped C header plus a hand-written C++ RAII wrapper, same pattern as [metatensor](https://github.com/metatensor/metatensor). CMake FetchContent, Meson wrap, and `readcon-core.pc` do not run cbindgen.

#### FFI Layer

Two exposure modes:

1.  **Opaque handles** (`RKRConFrame*`): client calls Rust accessors (`rkr_frame_get_header_line`, …). Hides layout; ABI can evolve behind the handle.
2.  **Transparent `#[repr(C)]` extract** (`rkr_frame_to_c_frame` → `CFrame`): client owns a flat atom table for hot loops and frees it with `free_c_frame`.

### Specification

See [docs/orgmode/spec.org](docs/orgmode/spec.md) (or the [published HTML build](https://lode-org.github.io/readcon-core/spec.html)) for the full specification. A summary follows.

#### CON format

- A 9-line header (comments, cell dimensions, cell angles, atom type/count/mass metadata)
- Line 2 is reserved for spec-v2 JSON metadata
- Per-type coordinate blocks (symbol, label, atom lines with x y z fixed atomID)
- Optional spec-v2 `sections` and `validate` metadata for declared per-atom sections and strict validation
- Multiple frames are concatenated directly with no separator

#### convel format

Same as CON, with an additional velocity section after each frame's coordinates:

- A blank separator line
- Per-type velocity blocks (symbol, label, atom lines with vx vy vz fixed atomID)

### Capabilities

| Area | Surface |
|----|----|
| Payload | Constraints, `atom_id`; optional velocities / forces / energies / charges / spins / magmoms / displacements / spreads; versioned JSON |
| Languages | One `rkr_*` surface for Fortran / C / C++ / Python / Julia |
| Spec | v2-v4, `validate=true`, declared sections (including optional physics blocks above), units (units.time authoritative in v4) |
| Tensors | DLPack; optional metatensor `TensorBlock` |
| Corpora | `index_proj` + [readcon-db](https://github.com/lode-org/readcon-db) ([docs](https://lode-org.github.io/readcon-db/docs/)) |
| Import | Optional chemfiles → CON |
| Measurements | Cachegrind I-refs; PR ASV (one runner, memray peaks); `benches/compare_readers.py` |

Predecessor: [readCon](https://github.com/HaoZeke/readCon).

### Citation

If you use `readcon-core` in academic work, please cite it via the metadata in [CITATION.cff](CITATION.cff). A Zenodo DOI is minted on a freeze tag and recorded in `CITATION.cff` identifiers; this tree does not invent one.

## License

MIT.
