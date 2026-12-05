#!/usr/bin/env bash
# Shared by scripts/record-cxx-wrap.sh and scripts/check_cxx_wrap_pin.sh.
# Sourced, not executed. ROOT must be set. scripts/scratch.sh must be sourced.
#
# cxx_wrap_version prints the Cargo.toml package version when it matches
# VERSION.
#
# cxx_wrap_published_sha VERSION prints the sha256 of the published
# readcon-core-cxx-$VERSION.tar.gz asset. The published .sha256 sidecar
# must match those bytes. Exit 2 when the asset is missing (HTTP 404).
# Any other failure exits 1.

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    echo "cxx-wrap-fetch.sh is sourced, not executed" >&2
    exit 1
fi

cxx_wrap_version() {
    local cargo file_ver
    cargo="$(
        python3 - <<'PY'
import re
import sys
from pathlib import Path

sys.path.insert(0, "scripts")
from version_sot import accept_version

text = Path("Cargo.toml").read_text(encoding="utf-8")
match = re.search(r"(?m)^\[package\]\s*$", text)
if match is None:
    raise SystemExit("cxx wrap: Cargo.toml has no [package] table")
rest = text[match.end() :]
next_table = re.search(r"(?m)^\[", rest)
body = rest if next_table is None else rest[: next_table.start()]
found = re.search(r'(?m)^version\s*=\s*"([^"]+)"\s*$', body)
if found is None:
    raise SystemExit("cxx wrap: Cargo.toml [package] has no version")
print(accept_version(found.group(1)), end="")
PY
    )"
    file_ver="$(tr -d '[:space:]' < "${ROOT}/VERSION")"
    if [[ "$cargo" != "$file_ver" ]]; then
        echo "cxx wrap: Cargo.toml version ${cargo} does not match VERSION ${file_ver}" >&2
        return 1
    fi
    printf '%s\n' "$cargo"
}

cxx_wrap_sha256() {
    local file="$1"
    local sha
    if command -v sha256sum >/dev/null 2>&1; then
        sha="$(sha256sum "$file" | awk '{print $1}')"
    elif command -v shasum >/dev/null 2>&1; then
        sha="$(shasum -a 256 "$file" | awk '{print $1}')"
    else
        sha="$(python3 -c 'import hashlib,sys; print(hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest())' "$file")"
    fi
    if [[ ! "$sha" =~ ^[0-9a-f]{64}$ ]]; then
        echo "cxx wrap: ${file} has no sha256" >&2
        return 1
    fi
    printf '%s\n' "$sha"
}

cxx_wrap_published_sha() {
    local ver="$1"
    if [[ -z "$ver" ]]; then
        echo "cxx wrap: version is empty" >&2
        return 1
    fi
    if ! command -v curl >/dev/null 2>&1; then
        echo "cxx wrap: curl is required to fetch the published asset" >&2
        return 1
    fi
    (
        set -euo pipefail
        archive="readcon-core-cxx-${ver}.tar.gz"
        url="https://github.com/lode-org/readcon-core/releases/download/v${ver}/${archive}"
        tmp="$(scratch_dir)"
        trap 'rm -rf "$tmp"' EXIT
        asset="${tmp}/${archive}"
        sidecar="${tmp}/${archive}.sha256"
        curl_status=0
        http_code="$(curl -sS -L --connect-timeout 20 --max-time 180 -o "$asset" -w '%{http_code}' "$url")" || curl_status=$?
        if [[ "$curl_status" -eq 0 && "$http_code" == "404" ]]; then
            exit 2
        fi
        if [[ "$curl_status" -ne 0 || "$http_code" != "200" ]]; then
            echo "cxx wrap: published asset ${url} could not be downloaded (HTTP ${http_code:-none}, curl exit ${curl_status})" >&2
            exit 1
        fi
        if ! gzip -t "$asset" 2>/dev/null; then
            echo "cxx wrap: published asset ${url} is not a gzip archive" >&2
            exit 1
        fi
        sha="$(cxx_wrap_sha256 "$asset")"
        curl_status=0
        http_code="$(curl -sS -L --connect-timeout 20 --max-time 60 -o "$sidecar" -w '%{http_code}' "${url}.sha256")" || curl_status=$?
        if [[ "$curl_status" -ne 0 || "$http_code" != "200" ]]; then
            echo "cxx wrap: published sidecar ${url}.sha256 could not be downloaded (HTTP ${http_code:-none}, curl exit ${curl_status})" >&2
            exit 1
        fi
        live_side="$(awk 'NR==1 {print $1}' "$sidecar")"
        if [[ "$live_side" != "$sha" ]]; then
            echo "cxx wrap: published ${url}.sha256 is '${live_side}', asset is '${sha}'" >&2
            exit 1
        fi
        printf '%s\n' "$sha"
    )
}
