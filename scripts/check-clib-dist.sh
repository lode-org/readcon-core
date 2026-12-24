#!/usr/bin/env bash
# Structural + tarball gate: a prebuilt C ABI archive must ship headers,
# libreadcon_core, and readcon-core.pc. cbindgen is not required.
# Does not compile. Run from the repository root.
#
# Usage:
#   scripts/check-clib-dist.sh                  # source gate + fixture unpack
#   scripts/check-clib-dist.sh TARBALL...       # source gate + unpack each
#   scripts/check-clib-dist.sh --self-test      # fixture prefix -> package -> unpack
#   scripts/check-clib-dist.sh --no-self-test   # source gate only
set -euo pipefail
# shellcheck source=scripts/scratch.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/scratch.sh"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
fail=0
SELFTEST=0
TARBALLS=()

die() { echo "check-clib-dist: $*" >&2; fail=1; }

usage() {
    echo "usage: $0 [--self-test|--no-self-test] [TARBALL...]" >&2
    exit 2
}

if [[ $# -eq 0 ]]; then
    SELFTEST=1
fi
while [[ $# -gt 0 ]]; do
    case "$1" in
        --self-test) SELFTEST=1; shift ;;
        --no-self-test) SELFTEST=0; shift ;;
        -h|--help) usage ;;
        -*)
            echo "unknown argument: $1" >&2
            usage
            ;;
        *)
            TARBALLS+=("$1")
            shift
            ;;
    esac
done

# --- source-tree structural gate (peer of check-cxx-dist.sh) ---

for h in include/readcon-core.h include/readcon-core.hpp; do
    [[ -f "$h" ]] || die "missing shipped header $h"
done

[[ -x scripts/package-clib.sh ]] || die "scripts/package-clib.sh must be executable"
[[ -f .github/workflows/c_lib_tarball.yml ]] || die "missing .github/workflows/c_lib_tarball.yml"

grep -q 'generation = false' Cargo.toml || die "Cargo.toml capi.header.generation must stay false"
grep -q 'filename = "readcon-core"' Cargo.toml || die "cargo-c pkg-config filename must be readcon-core"

if grep -nE 'cbindgen[[:space:]]+REQUIRED|find_program[[:space:]]*\([[:space:]]*CBINDGEN' CMakeLists.txt; then
    die "CMakeLists.txt still requires cbindgen"
fi
if grep -nE "find_program\('cbindgen'|cbindgen_prog" meson.build; then
    die "meson.build still requires cbindgen"
fi

if grep -nE 'cargo install cbindgen|cbindgen@|uses: .*cbindgen' .github/workflows/c_lib_tarball.yml; then
    die "c_lib_tarball.yml must not install cbindgen"
fi
grep -q 'package-clib.sh' .github/workflows/c_lib_tarball.yml \
    || die "c_lib_tarball.yml must call scripts/package-clib.sh"
if ! grep -q 'workflow_dispatch:' .github/workflows/c_lib_tarball.yml \
    || ! grep -q 'tag:' .github/workflows/c_lib_tarball.yml \
    || ! grep -Fq "'v*'" .github/workflows/c_lib_tarball.yml \
    || ! grep -q 'upload-release-assets.sh' .github/workflows/c_lib_tarball.yml \
    || ! grep -q 'persist-credentials: false' .github/workflows/c_lib_tarball.yml; then
    die "c_lib_tarball.yml must run on v* tags, accept a tag input, and upload without git credentials"
fi
if grep -q 'types: \[published\]' .github/workflows/c_lib_tarball.yml \
    || grep -q 'action-gh-release' .github/workflows/c_lib_tarball.yml \
    || grep -q 'cargo publish' .github/workflows/c_lib_tarball.yml; then
    die "c_lib_tarball.yml must not use the release event, create the release, or publish crates"
fi

# Windows chemfiles stays the official prebuilt wheel, never from-sources.
if grep -nE 'windows.*chemfiles-from-sources|chemfiles-from-sources.*windows' \
    .github/workflows/c_lib_tarball.yml .github/workflows/python_wheels.yml; then
    die "Windows chemfiles must use official prebuilt, not chemfiles-from-sources"
fi
if ! grep -q 'windows-chemfiles-skip' .github/workflows/c_lib_tarball.yml \
    && ! grep -q 'Windows + chemfiles is not a clib' .github/workflows/c_lib_tarball.yml; then
    die "c_lib_tarball.yml must make the Windows chemfiles skip explicit"
fi

# Two Windows builds must match. Linux and macOS re-pack the same libraries.
if ! grep -q 'dist-clib-rebuild' .github/workflows/c_lib_tarball.yml \
    || ! grep -q 'compare-repro-archives.py' .github/workflows/c_lib_tarball.yml \
    || ! grep -q 'rm -rf src/target' .github/workflows/c_lib_tarball.yml \
    || ! grep -q 'GNU tar' .github/workflows/c_lib_tarball.yml \
    || ! grep -q -- '--backfill' .github/workflows/c_lib_tarball.yml \
    || ! grep -q 'reproducible-rustflags.sh' scripts/package-clib.sh \
    || ! grep -q 'link-arg=/Brepro' scripts/reproducible-rustflags.sh \
    || ! grep -q 'MSYS2_ENV_CONV_EXCL' scripts/reproducible-rustflags.sh \
    || ! grep -q 'remap-path-prefix' scripts/reproducible-rustflags.sh \
    || ! grep -q '::warning::' scripts/upload-release-assets.sh \
    || ! grep -q -- '--backfill' scripts/upload-release-assets.sh \
    || ! grep -q -- '--format=gnu' scripts/reproducible-tar.sh \
    || ! grep -q 'COPYFILE_DISABLE' scripts/reproducible-tar.sh \
    || ! grep -q 'target/clib-static' scripts/package-clib.sh \
    || ! grep -Fq "cygpath -w \"\$STATIC_TARGET_DIR\"" scripts/package-clib.sh \
    || grep -q 'cargo-static' scripts/package-clib.sh; then
    die "clib archives must be reproducible and a backfill must warn instead of overwriting"
fi

# --- unpack one tarball and assert the cargo-c / prefix layout ---

assert_unpacked() {
    local tarpath="$1"
    local unpack
    local leaf=".clib-unpack.tar.gz"
    unpack="$(scratch_dir)"
    # shellcheck disable=SC2064
    trap "rm -rf '$unpack'" RETURN

    if [[ ! -f "$tarpath" ]]; then
        die "tarball not found: $tarpath"
        return
    fi

    # GNU tar treats a D:/ or D:\ archive operand as host:path. Stage the
    # archive inside the unpack directory under a name the archive does not
    # use, then pass that relative name. The two steps are checked apart so
    # a staging failure (disk full, permissions) is never reported as the
    # tarball not being gzip.
    local stage_err
    if ! stage_err="$(cp -a "$tarpath" "$unpack/$leaf" 2>&1)"; then
        die "$tarpath: failed to stage for unpack: $stage_err"
        return
    fi
    local unpack_err
    if ! unpack_err="$(cd "$unpack" && tar -xzf "$leaf" 2>&1)"; then
        die "$tarpath: not a gzip tarball ($unpack_err)"
        return
    fi
    rm -f "$unpack/$leaf"
    local root
    root="$(find "$unpack" -mindepth 1 -maxdepth 1 -type d | head -1)"
    if [[ -z "$root" ]]; then
        die "$tarpath: empty archive"
        return
    fi

    [[ -f "$root/include/readcon-core.h" ]] \
        || die "$tarpath: missing include/readcon-core.h"
    [[ -f "$root/include/readcon-core.hpp" ]] \
        || die "$tarpath: missing include/readcon-core.hpp"
    [[ -f "$root/include/readcon-core-version.h" ]] \
        || die "$tarpath: missing include/readcon-core-version.h"

    local lib=""
    local candidate
    for candidate in \
        "$root/lib/libreadcon_core.so" \
        "$root/lib/libreadcon_core.dylib" \
        "$root/lib/libreadcon_core.dll" \
        "$root/lib/readcon_core.dll" \
        "$root/bin/readcon_core.dll"
    do
        if [[ -f "$candidate" ]]; then
            lib="$candidate"
            break
        fi
    done
    if [[ -z "$lib" ]]; then
        die "$tarpath: missing libreadcon_core.so or .dylib or .dll"
    fi

    local pc=""
    for candidate in \
        "$root/lib/pkgconfig/readcon-core.pc" \
        "$root/lib64/pkgconfig/readcon-core.pc" \
        "$root/share/pkgconfig/readcon-core.pc"
    do
        if [[ -f "$candidate" ]]; then
            pc="$candidate"
            break
        fi
    done
    if [[ -z "$pc" ]]; then
        die "$tarpath: missing lib/pkgconfig/readcon-core.pc (or Windows equivalent)"
    else
        grep -q 'Name: readcon-core' "$pc" \
            || die "$tarpath: pkg-config Name must be readcon-core"
        grep -q -- '-lreadcon_core' "$pc" \
            || die "$tarpath: pkg-config Libs must name -lreadcon_core"
    fi

    if find "$root" \( -name 'cbindgen' -o -name 'cbindgen.exe' -o -name 'cbindgen.toml' \) \
        | grep -q .; then
        die "$tarpath: must not ship cbindgen or cbindgen.toml"
    fi
}

# --- fixture prefix so the unpack path runs without cargo ---

if [[ "$SELFTEST" -eq 1 ]]; then
    FIX="$(scratch_dir)"
    OUT="$(scratch_dir)"
    # shellcheck disable=SC2064
    trap "rm -rf '$FIX' '$OUT'" EXIT
    mkdir -p "$FIX/include" "$FIX/lib/pkgconfig"
    cp -a include/readcon-core.h include/readcon-core.hpp "$FIX/include/"
    if [[ -f include/readcon-metatensor.h ]]; then
        cp -a include/readcon-metatensor.h "$FIX/include/"
    fi
    printf 'stub-libreadcon_core\n' > "$FIX/lib/libreadcon_core.so"
    cat > "$FIX/lib/pkgconfig/readcon-core.pc" <<'EOF'
prefix=/usr
libdir=${prefix}/lib
includedir=${prefix}/include
Name: readcon-core
Description: CON/convel file reader and writer with FFI, Python, Julia bindings
Version: 0.0.0-fixture
Libs: -L${libdir} -lreadcon_core
Cflags: -I${includedir}
EOF
    bash scripts/package-clib.sh "$OUT" --from-prefix "$FIX" --target fixture
    local_tar="$(find "$OUT" -maxdepth 1 -name 'readcon-core-clib-*.tar.gz' | head -1)"
    if [[ -z "$local_tar" ]]; then
        die "package-clib.sh --from-prefix produced no tarball"
    else
        assert_unpacked "$local_tar"
    fi
fi

for tarpath in "${TARBALLS[@]+"${TARBALLS[@]}"}"; do
    assert_unpacked "$tarpath"
done

if [[ "$fail" -ne 0 ]]; then
    echo "check-clib-dist: FAILED" >&2
    exit 1
fi
echo "check-clib-dist: ok"
