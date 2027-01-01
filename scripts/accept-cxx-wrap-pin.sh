#!/usr/bin/env bash
# Accept the slim cxx archive when a committed wrap pin names this build.
#
# Usage: accept-cxx-wrap-pin.sh BUILT_SHA TAG_ROOT
#
# TAG_ROOT is the tree that was packed. A tag push runs this script from
# that tree, so the pin there is the only pin. workflow_dispatch checks
# the tag out separately from the workflow ref that holds this script.
# When the tag pin is not this build, the pin next to this script is
# accepted if both trees name the same VERSION and that pin is the
# archive just built. A retag is not required. The same holds for a tag
# whose pin is the literal unrecorded. Any other malformed tag pin is
# refused.
set -euo pipefail

if [[ $# -ne 2 ]]; then
    echo "usage: $0 BUILT_SHA TAG_ROOT" >&2
    exit 2
fi

built="$(printf '%s' "$1" | tr -d '[:space:]')"
ROOT="${2}"
if [[ ! -d "$ROOT" ]]; then
    echo "accept-cxx-wrap-pin: $ROOT is not a directory" >&2
    exit 1
fi

SCRIPT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
ROOT="$(cd "$ROOT" && pwd -P)"

read_version() {
    local file="$1/VERSION"
    if [[ ! -f "$file" ]]; then
        return 1
    fi
    tr -d '[:space:]' < "$file"
}

read_pin() {
    python3 - "$1" "$SCRIPT_ROOT" <<'PY'
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(sys.argv[2]) / "scripts"))
from version_sot import _wrap_structural_errors

root = Path(sys.argv[1])
expected_version = None
if (root / "VERSION").is_file():
    expected_version = (root / "VERSION").read_text(encoding="utf-8").strip()
paths = []
for directory in (root / "packaging" / "wrapdb", root / "subprojects"):
    if directory.is_dir():
        paths.extend(sorted(path for path in directory.glob("*.wrap") if path.is_file()))

def pins_readcon(path: Path) -> bool:
    text = path.read_text(encoding="utf-8")
    if path.name == "readcon-core.wrap":
        return True
    if re.search(r"(?m)^dependency_names\s*=.*\breadcon-core\b", text):
        return True
    for key in ("directory", "source_filename", "source_url", "url"):
        found = re.search(rf"(?m)^{key}\s*=\s*(.*)$", text)
        if found and "readcon-core" in found.group(1):
            return True
    return False

hashes = []
for path in paths:
    if not pins_readcon(path):
        continue
    text = path.read_text(encoding="utf-8")
    if expected_version is not None:
        errors = _wrap_structural_errors(path.relative_to(root).as_posix(), text, expected_version)
        if errors:
            print(f"accept-cxx-wrap-pin: {errors[0]}", file=sys.stderr)
            raise SystemExit(1)
    found = re.search(r"(?m)^source_hash\s*=\s*(\S+)\s*$", text)
    if found is None:
        print(f"accept-cxx-wrap-pin: {path} has no source_hash", file=sys.stderr)
        raise SystemExit(1)
    value = found.group(1)
    if value.startswith("sha256:"):
        value = value[len("sha256:") :]
    hashes.append(value)
if not hashes:
    print(f"accept-cxx-wrap-pin: {root} has no readcon-core wrap pin", file=sys.stderr)
    raise SystemExit(1)
if set(hashes) == {"unrecorded"}:
    print("accept-cxx-wrap-pin: wrap source_hash is unrecorded", file=sys.stderr)
    raise SystemExit(3)
if any(not re.fullmatch(r"[0-9a-f]{64}", item) for item in hashes):
    print("accept-cxx-wrap-pin: wrap source_hash is unrecorded", file=sys.stderr)
    raise SystemExit(1)
if len(set(hashes)) != 1:
    print("accept-cxx-wrap-pin: wrap source_hash values disagree", file=sys.stderr)
    raise SystemExit(1)
sys.stdout.write(hashes[0])
PY
}

refuse() {
    local pinned="$1"
    echo "refusing upload: built ${built} != wrap pin ${pinned}" >&2
    if [[ -n "${2:-}" ]]; then
        echo "workflow-ref pin ${2} does not match this build either." >&2
    fi
    echo "Run scripts/record-cxx-wrap.sh and commit that pin before tagging." >&2
    exit 1
}

pin_rc=0
pinned="$(read_pin "$ROOT")" || pin_rc=$?
if [[ "$pin_rc" -eq 3 && "$SCRIPT_ROOT" != "$ROOT" ]]; then
    pinned="unrecorded"
elif [[ "$pin_rc" -ne 0 ]]; then
    exit 1
fi

if [[ "$built" == "$pinned" ]]; then
    exit 0
fi

# Same layout as source-date-epoch.sh: a pin that lives next to this
# script counts only when the packed tree and the script tree name one
# VERSION. A tag push has one tree, so this branch does not run.
if [[ "$SCRIPT_ROOT" != "$ROOT" ]]; then
    root_version="$(read_version "$ROOT" || true)"
    script_version="$(read_version "$SCRIPT_ROOT" || true)"
    if [[ -n "$root_version" && "$root_version" == "$script_version" ]]; then
        if ! script_pin="$(read_pin "$SCRIPT_ROOT")"; then
            exit 1
        fi
        if [[ "$built" == "$script_pin" ]]; then
            echo "accept-cxx-wrap-pin: tag pin ${pinned} differs; workflow-ref pin matches this build"
            exit 0
        fi
        refuse "$pinned" "$script_pin"
    fi
fi

refuse "$pinned"
