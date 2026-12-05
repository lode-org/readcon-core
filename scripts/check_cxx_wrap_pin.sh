#!/usr/bin/env bash
# Compare the recorded cxx wrap pin with the tarball for this version.
#
# The pin is the sha256 of readcon-core-cxx-$VERSION.tar.gz for the
# version in Cargo.toml. When that release asset exists, this check
# hashes the published bytes and requires the .sha256 sidecar to match.
# A local archive that differs is expected once the tree moves past the
# tag, and --strict does not fail for that.
#
# When the asset is not published yet, this check packages the tree with
# scripts/package-cxx.sh. It keeps the saved source-date-epoch. --fresh
# would replace that epoch with the v$VERSION tag date and reject a pin
# that is already current. A SOURCE_DATE_EPOCH from the caller is ignored
# for the same reason.
#
# packaging/wrapdb is not a member of the archive, so updating the pin
# does not change a later local digest.
set -euo pipefail
# shellcheck source=scripts/scratch.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/scratch.sh"
# shellcheck source=scripts/cxx-wrap-fetch.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/cxx-wrap-fetch.sh"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

mode="${1:---strict}"
case "$mode" in
    --strict | --pull-request) ;;
    *)
        echo "usage: $0 [--strict|--pull-request]" >&2
        exit 2
        ;;
esac

structural_error() {
    echo "ERROR: $1" >&2
    exit 1
}

finish_mismatch() {
    local message="$1"
    local got_label="$2"
    local got="$3"
    local prefix="ERROR"
    if [[ "$mode" == "--pull-request" ]]; then
        echo "::warning file=packaging/wrapdb/readcon-core.sha256::${message}"
        prefix="WARNING"
    fi
    cat >&2 <<EOF
${prefix}: ${message}.
  ${got_label}: ${got}
  recorded: ${recorded}
EOF
    if [[ "$mode" == "--pull-request" ]]; then
        exit 0
    fi
    exit 1
}

recorded="$(tr -d '[:space:]' < packaging/wrapdb/readcon-core.sha256)"
wrap_hash="$(
    sed -n 's/^source_hash[[:space:]]*=[[:space:]]*//p' packaging/wrapdb/readcon-core.wrap \
        | head -1
)"
wrap_hash="${wrap_hash#sha256:}"

if [[ ! "$recorded" =~ ^[0-9a-f]{64}$ ]]; then
    structural_error \
        "recorded cxx pin '${recorded}' is not a 64-character sha256"
fi
if [[ "$wrap_hash" != "$recorded" ]]; then
    structural_error \
        "wrap hash ${wrap_hash} and sidecar ${recorded} disagree"
fi

ver="$(cxx_wrap_version)"
archive="readcon-core-cxx-${ver}.tar.gz"

fetch_rc=0
published="$(cxx_wrap_published_sha "$ver")" || fetch_rc=$?
if [[ "$fetch_rc" -eq 0 ]]; then
    if [[ "$published" == "$recorded" ]]; then
        echo "OK: cxx wrap pin ${recorded} matches the published asset"
        exit 0
    fi
    finish_mismatch \
        "cxx wrap pin does not match the published asset" \
        "published" \
        "$published"
fi
if [[ "$fetch_rc" -ne 2 ]]; then
    exit 1
fi

echo "check_cxx_wrap_pin: v${ver} asset is not published; comparing the local archive" >&2

epoch="$(env -u SOURCE_DATE_EPOCH bash scripts/source-date-epoch.sh "$ROOT")"
if [[ -n "${SOURCE_DATE_EPOCH:-}" && "$SOURCE_DATE_EPOCH" != "$epoch" ]]; then
    echo "check_cxx_wrap_pin: ignoring SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH}; using the committed epoch ${epoch}" >&2
fi
export SOURCE_DATE_EPOCH="$epoch"

out="$(scratch_dir)"
trap 'rm -rf "$out"' EXIT
bash scripts/package-cxx.sh "$out" >/dev/null
packaged="$(tr -d '[:space:]' < "${out}/${archive}.sha256")"

if [[ "$packaged" == "$recorded" ]]; then
    echo "OK: cxx wrap pin ${recorded} matches the packaged tree"
    exit 0
fi

message="cxx wrap pin does not match the packaged tree"
if [[ "$mode" == "--pull-request" ]]; then
    echo "::warning file=packaging/wrapdb/readcon-core.sha256::${message}"
    prefix="WARNING"
else
    prefix="ERROR"
fi
cat >&2 <<EOF
${prefix}: ${message}.
  packaged: ${packaged}
  recorded: ${recorded}
Pull requests do not re-record this generated pin. The develop branch
automation records it after merge. The cxx upload refuses a digest that
differs from the pin.
EOF
if [[ "$mode" == "--pull-request" ]]; then
    exit 0
fi
exit 1
