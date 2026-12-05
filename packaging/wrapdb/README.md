# wrapdb submission for readcon-core

Wrap name is `readcon-core`, matching the pkg-config file and
`meson.override_dependency('readcon-core', ...)`.

The wrap points at the **cxx source tarball** (`readcon-core-cxx-$VERSION.tar.gz`),
not the git tag archive. That tarball already contains `meson.build` and
shipped headers, so wrapdb does **not** need a `packagefiles/` meson patch.

## Produce the wrap

From the repository root, after the version bump:

```bash
# The pin is the sha256 of readcon-core-cxx-$VERSION.tar.gz for the
# version in Cargo.toml. When that release asset exists, the script
# hashes it and checks the published .sha256 sidecar. When the asset
# is not published yet, the script hashes the local slim archive.
# The vendor tarball must not supply this pin.
scripts/record-cxx-wrap.sh
```

`scripts/release-prep.sh` runs that step before the tag exists, so the
pin is the local slim archive. The cxx release job uploads that archive
and refuses a different digest. After the asset is published, a later
run keeps the published digest.

Attach the tarball to the GitHub Release for `v$VERSION` so `source_url` resolves.

## wrapdb repository layout

In a wrapdb checkout:

```
subprojects/readcon-core.wrap          # generated file above
releases.json                          # add a readcon-core entry
```

No `subprojects/packagefiles/readcon-core/` overlay: upstream meson is the wrap.

`tools/sanity_checks.py` after `meson subprojects purge --confirm`.
The wrap requires cargo/rustc on the wrapdb CI image (same as other
cargo-backed wraps). It does **not** require cbindgen.

## Local wrap without wrapdb

A consumer project:

```
# subprojects/readcon-core.wrap  (same contents as the generated file)
readcon_dep = dependency('readcon-core')
```

Or, before the first cxx release is published, `meson.override_dependency`
from an `add_subdirectory`-equivalent `subproject()` of a git checkout.
