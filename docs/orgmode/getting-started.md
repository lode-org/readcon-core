# Getting started

## Install

Pick **one** language. Version pins match this tree (`@READCON_VERSION@`).

| Package | Install | Destination |
|----|----|----|
| Python CON I/O | `pip install 'readcon==@READCON_VERSION@'` | [readcon on PyPI](https://pypi.org/project/readcon/) |
| Python + chemfiles | `pip install 'readcon-chemfiles==@READCON_VERSION@'` | [readcon-chemfiles on PyPI](https://pypi.org/project/readcon-chemfiles/) (do not mix with lean `readcon` in the same venv) |
| Rust CON I/O | `cargo add readcon-core@@READCON_VERSION@` | [docs.rs](https://docs.rs/readcon-core) |
| Rust + chemfiles | `cargo add readcon-core@@READCON_VERSION@ --features chemfiles` | same crate |
| readcon-db | `cargo add readcon-db` / `pip install readcon-db` | [readcon-db docs](https://lode-org.github.io/readcon-db/docs/) · [readcon-db on PyPI](https://pypi.org/project/readcon-db/) |
| Julia | from this repo: `julia --project=julia/ReadCon -e 'using Pkg; Pkg.instantiate()'` | [bindings](bindings.md) |
| C / C++ / Fortran | CMake FetchContent, Meson wrap, or `pkg-config readcon-core` | [bindings](bindings.md) |
| Prebuilt C ABI | `readcon-core-clib-$VER-$target.tar.gz` on the GitHub Release | [bindings](bindings.md) (Julia / Fortran / `pkg-config`) |

### Python: CON I/O

``` shell
pip install 'readcon==@READCON_VERSION@'
```

### Python: CON I/O plus format conversion

``` shell
pip install 'readcon-chemfiles==@READCON_VERSION@'
# do not also install lean readcon in the same venv
```

### Rust: CON I/O

``` shell
cargo add readcon-core@@READCON_VERSION@
```

### Rust: with conversion

``` shell
cargo add readcon-core@@READCON_VERSION@ --features chemfiles
```

### readcon-db

Separate package; CON text stays authoritative. Hosted docs: [lode-org.github.io/readcon-db/docs](https://lode-org.github.io/readcon-db/docs/).

``` shell
cargo add readcon-db
# or: pip install readcon-db
```

### Julia

From a checkout of this repository:

``` shell
julia --project=julia/ReadCon -e 'using Pkg; Pkg.instantiate()'
```

Language API notes: [bindings](bindings.md).

### Fortran / C / C++

Headers in `include/` are shipped. cbindgen is **not** required. CMake FetchContent / `find_package(readcon-core)`, Meson `dependency('readcon-core')`, or `pkg-config --libs readcon-core` after a prefix install. The cxx tarball on the GitHub Release is `readcon-core-cxx-$VERSION.tar.gz`.

``` cmake
include(FetchContent)
FetchContent_Declare(
  readcon-core
  URL https://github.com/lode-org/readcon-core/releases/download/v@READCON_VERSION@/readcon-core-cxx-@READCON_VERSION@.tar.gz
  URL_HASH SHA256=432a434fefc5cbee4a6340bf9534af280f08da9b0f351774e3adcd79588af1ff
)
FetchContent_MakeAvailable(readcon-core)
target_link_libraries(app PRIVATE readcon-core::shared)
```

The slim cxx tarball on the `v@READCON_VERSION@` GitHub Release is the FetchContent URL. A vendor tarball (`readcon-core-cxx-@READCON_VERSION@-vendor.tar.gz`) ships crates for offline builds. The Meson wrap file is `packaging/wrapdb/readcon-core.wrap` on that same release.

``` meson
readcon_dep = dependency('readcon-core')
```

From a git checkout:

``` shell
cmake -S . -B build -DCMAKE_INSTALL_PREFIX=$PWD/prefix
cmake --build build && cmake --install build
export PKG_CONFIG_PATH=$PWD/prefix/lib/pkgconfig
pkg-config --cflags --libs readcon-core
```

Fortran smoke from a checkout (after `cargo build --release --features capi`):

``` shell
cd fortran/ReadCon && fpm test --flag "-L../../target/release" \
  --link-flag "-L../../target/release -lreadcon_core -ldl -lpthread -lm"
```

Prebuilt C ABI (no local cargo): unpack `readcon-core-clib-$VERSION-$target.tar.gz` from the GitHub Release, then `export READCON_CORE_LIB` / `PKG_CONFIG_PATH`. Attach assets to an already-published tag with Actions → **C ABI library tarball** → `tag=vX.Y.Z`. Windows + chemfiles is not a clib asset.

### ASE

`ase-readcon` registers `readcon-con` and `readcon-convel` on the `ase.ioformats` entry point. `ase.io.read` and `ase.io.write` load that group when the format name is one of those two.

``` toml
[project.entry-points."ase.ioformats"]
readcon-con = "ase_readcon.io:readcon_con_format"
readcon-convel = "ase_readcon.io:readcon_convel_format"
```

``` shell
pip install 'readcon==@READCON_VERSION@' ase
pip install -e ase-readcon
```

## Smoke test

From the repository root (fixtures live under `resources/test/`):

``` python
import readcon
frame = readcon.read_first_frame("resources/test/tiny_cuh2.con")
print(frame.cell, len(frame))
```

``` rust
use readcon_core::iterators::read_first_frame;
let frame = read_first_frame(std::path::Path::new("resources/test/tiny_cuh2.con"))?;
println!("{:?} {}", frame.header.boxl, frame.atom_data.len());
```

## Command line

The `readcon-core` binary inspects a CON file and can rewrite it. `convert` copies a CON path with no extra features. XYZ, PDB, and GRO need a build with `chemfiles`.

``` shell
cargo build --release
./target/release/readcon-core resources/test/tiny_cuh2.con
./target/release/readcon-core resources/test/tiny_cuh2.con copy.con
cargo build --release --features chemfiles
./target/release/readcon-core convert water.xyz water.con
```

The library call behind `convert` is `convert_path_to_con`. A native CON input sets `native_con` and does not load chemfiles.

## Where to go next

Documentation follows [Diátaxis](https://diataxis.fr/). Use one quadrant at a time.

| Goal | Page | Kind |
|----|----|----|
| Learn CON I/O end-to-end | [tutorial](tutorial.md) | Tutorial |
| Migrate foreign formats → CON (+ db, selection) | [migrate](migrate.md) | How-to |
| Task recipes by language | [howto](howto.md) | How-to |
| XYZ / PDB / GRO → CON | [chemfiles-tutorial](chemfiles-tutorial.md) | Tutorial |
| Batch convert / C conversion API | [chemfiles-howto](chemfiles-howto.md) | How-to |
| Why conversion is optional; bonds | [chemfiles-explain](chemfiles-explain.md) | Explanation |
| Why CON / sections / stack | [faq](faq.md), [evolution](evolution.md) | Explanation |
| On-disk format | [spec](spec.md) | Reference |
| API tables | [bindings](bindings.md) | Reference |
| Measurements (ASV / Cachegrind / peers) | [benchmarks](benchmarks.md) | Explanation |

See for the package or optional feature that each task needs and for the library layout.
