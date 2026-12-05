#!/usr/bin/env bash
# Pin the Meson wrap to the cxx tarball for the version in Cargo.toml.
#
# When that version's release asset exists, the pin is the sha256 of
# those bytes and the published .sha256 sidecar must match. A later
# local archive is a different file and must not replace this pin.
#
# When the asset is not published yet, the pin is the local slim
# archive from scripts/package-cxx.sh. The vendor tarball is a different
# archive and must not supply the pin. packaging/wrapdb is omitted from
# the archive, so committing the pin does not change the digest.
#
# The local path reads packaging/wrapdb/source-date-epoch. Without that
# file it is the v$VERSION tag's committer date when that tag exists,
# otherwise HEAD. A SOURCE_DATE_EPOCH from the caller is ignored, so the
# shell that runs this script cannot move the pin.
set -euo pipefail
# shellcheck source=scripts/scratch.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/scratch.sh"
# shellcheck source=scripts/cxx-wrap-fetch.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/cxx-wrap-fetch.sh"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

write_recorded_pin() {
    local sha="$1"
    printf '%s\n' "$sha" > "$ROOT/packaging/wrapdb/readcon-core.sha256"
    python3 - <<'PY'
import sys
from pathlib import Path

sys.path.insert(0, "scripts")
from version_sot import render_wrap

Path("packaging/wrapdb/readcon-core.wrap").write_text(
    render_wrap(), encoding="utf-8"
)
PY
    python3 - "$sha" <<'PY'
import re
import sys
from pathlib import Path

sha = sys.argv[1]
files = (
    "docs/source/getting-started.rst",
    "docs/source/bindings.rst",
    "docs/orgmode/getting-started.org",
    "docs/orgmode/bindings.org",
)
pattern = re.compile(r"SHA256=[0-9a-f]{64}")
for rel in files:
    path = Path(rel)
    text = path.read_text(encoding="utf-8")
    updated, count = pattern.subn(f"SHA256={sha}", text)
    if count < 1:
        raise SystemExit(f"{rel} has no SHA256= pin")
    path.write_text(updated, encoding="utf-8")
PY
}

ver="$(cxx_wrap_version)"
archive="readcon-core-cxx-${ver}.tar.gz"

fetch_rc=0
sha="$(cxx_wrap_published_sha "$ver")" || fetch_rc=$?
if [[ "$fetch_rc" -eq 0 ]]; then
    write_recorded_pin "$sha"
    echo "record-cxx-wrap: ${archive} sha256:${sha} (published)"
    exit 0
fi
if [[ "$fetch_rc" -ne 2 ]]; then
    exit 1
fi

echo "record-cxx-wrap: published asset for v${ver} is missing; hashing the local archive" >&2

epoch="$(env -u SOURCE_DATE_EPOCH bash "$ROOT/scripts/source-date-epoch.sh" "$ROOT")"
if [[ -n "${SOURCE_DATE_EPOCH:-}" && "$SOURCE_DATE_EPOCH" != "$epoch" ]]; then
    echo "record-cxx-wrap: ignoring SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH}; using the committed epoch ${epoch}" >&2
fi
export SOURCE_DATE_EPOCH="$epoch"

out="$(scratch_dir)"
trap 'rm -rf "$out"' EXIT
bash "$ROOT/scripts/package-cxx.sh" "$out"

sha="$(tr -d '[:space:]' < "$out/${archive}.sha256")"
if [[ ! "$sha" =~ ^[0-9a-f]{64}$ ]]; then
    echo "record-cxx-wrap: slim archive has no sha256" >&2
    exit 1
fi

printf '%s\n' "$epoch" > "$ROOT/packaging/wrapdb/source-date-epoch"
write_recorded_pin "$sha"
echo "record-cxx-wrap: ${archive} sha256:${sha}"
echo "SOURCE_DATE_EPOCH=${epoch}"
echo "Commit this pin with the cxx tarball job. It refuses an upload whose digest differs."
