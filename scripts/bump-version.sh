#!/usr/bin/env bash
# Release version bump.
# 1. Write VERSION.
# 2. The release heading comes from towncrier when changelog.d has fragments.
#    Otherwise the written ## Unreleased section is retitled. Towncrier
#    would insert "No significant changes" and leave those notes unreleased.
# 3. python -m cogapp stamps copies, including compare links, which need that heading.
# https://towncrier.readthedocs.io/en/stable/
# https://cog.readthedocs.io/en/latest/
# Usage: scripts/bump-version.sh X.Y.Z
# cog.toml pre_bump_hooks runs this. cocogitto does not write a second heading.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
VER="${1:?usage: bump-version.sh X.Y.Z}"

OLD="$(python3 -c 'import sys; sys.path.insert(0, "scripts"); from version_sot import read_version; print(read_version(), end="")')"
# Version shape, changelog, every Cargo.lock entry, and every wrap pin
# are checked before VERSION or any pin is written.
python3 -c 'import sys; sys.path.insert(0, "scripts"); from version_sot import validate_version_pins; validate_version_pins(sys.argv[1], sys.argv[2])' "$OLD" "$VER"

printf '%s\n' "$VER" > VERSION
python3 -c 'import sys; sys.path.insert(0, "scripts"); from version_sot import refresh_rendered_pins; refresh_rendered_pins(sys.argv[1], sys.argv[2])' "$OLD" "$VER"
fragments=()
if [[ -d changelog.d ]]; then
    while IFS= read -r -d '' fragment; do
        fragments+=("$fragment")
    done < <(find changelog.d -type f \( -name '*.rst' -o -name '*.md' \) ! -name 'README*' -print0)
fi
if [[ ${#fragments[@]} -gt 0 ]]; then
    if grep -q '^## Unreleased$' CHANGELOG.md; then
        echo "bump-version: changelog.d fragments and a written ## Unreleased section would both become the release" >&2
        exit 1
    fi
    python3 -m towncrier build --yes --version "$VER"
else
    python3 - "$VER" <<'PY'
import datetime
import pathlib
import sys

version = sys.argv[1]
path = pathlib.Path("CHANGELOG.md")
text = path.read_text(encoding="utf-8")
heading = "## Unreleased\n"
if heading not in text:
    raise SystemExit(
        "CHANGELOG.md has no ## Unreleased section and changelog.d has no fragments"
    )
replacement = f"## v{version} - {datetime.date.today().isoformat()}\n"
path.write_text(text.replace(heading, replacement, 1), encoding="utf-8")
PY
fi
# stamp-version restamps cogapp copies. It does not edit lockfiles or
# Meson wraps. rewrite_version_pins does: every Cargo.lock readcon-core
# entry, and the version and revision fields of every wrap that pins
# readcon-core, including subprojects/*.wrap. source_hash becomes the
# literal unrecorded. record-cxx-wrap.sh writes a digest only after it
# has hashed the archive.
bash "$ROOT/scripts/stamp-version.sh"

python3 -c 'import sys; sys.path.insert(0, "scripts"); from version_sot import rewrite_version_pins; rewrite_version_pins(sys.argv[1], sys.argv[2])' "$OLD" "$VER"

echo "bump-version: VERSION is ${VER}"
