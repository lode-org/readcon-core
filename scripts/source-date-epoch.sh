#!/usr/bin/env bash
# Print the SOURCE_DATE_EPOCH for a reproducible archive of this tree.
#
# Resolution order:
#   1. A caller-supplied SOURCE_DATE_EPOCH (skipped with --fresh).
#   2. packaging/wrapdb/source-date-epoch in ROOT. record-cxx-wrap.sh
#      writes this when it packages a local archive because the release
#      asset is not published yet (skipped with --fresh).
#   3. That same pin next to this script, when ROOT has no pin and both
#      trees name the same VERSION. A clib backfill checks the tag out
#      separately from the workflow ref that holds the pin.
#   4. The committer date of the v$VERSION tag, when that tag exists.
#   5. The committer date of HEAD.
#
# Git lookups mark ROOT as a safe.directory for that call. A manylinux
# container mounts the checkout as another user, and git otherwise refuses
# it. The setting stays on the command line, so a read-only global config
# does not stop the lookup.
# --fresh is how a release records a new pin. A later build of that
# commit reads the pin, so a new committer date cannot move the archive.
set -euo pipefail

fresh=0
if [[ "${1:-}" == "--fresh" ]]; then
    fresh=1
    shift
fi

ROOT="${1:-.}"
if [[ ! -d "$ROOT" ]]; then
    echo "source-date-epoch: $ROOT is not a directory" >&2
    exit 1
fi

SCRIPT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
ROOT="$(cd "$ROOT" && pwd -P)"

if [[ "$fresh" -eq 0 && -n "${SOURCE_DATE_EPOCH:-}" ]]; then
    printf '%s\n' "$SOURCE_DATE_EPOCH"
    exit 0
fi

# Missing pin: keep looking. A pin that is not a unix time is a hard error.
consider_pin() {
    local pin="$1"
    local val
    if [[ ! -f "$pin" ]]; then
        return 0
    fi
    val="$(tr -d '[:space:]' < "$pin")"
    if [[ ! "$val" =~ ^[0-9]+$ ]]; then
        echo "source-date-epoch: $pin is not a unix time" >&2
        exit 1
    fi
    printf '%s\n' "$val"
    exit 0
}

read_version() {
    local file="$1/VERSION"
    if [[ ! -f "$file" ]]; then
        return 1
    fi
    tr -d '[:space:]' < "$file"
}

if [[ "$fresh" -eq 0 ]]; then
    consider_pin "$ROOT/packaging/wrapdb/source-date-epoch"
    if [[ "$SCRIPT_ROOT" != "$ROOT" ]]; then
        root_version="$(read_version "$ROOT" || true)"
        script_version="$(read_version "$SCRIPT_ROOT" || true)"
        if [[ -n "$root_version" && "$root_version" == "$script_version" ]]; then
            consider_pin "$SCRIPT_ROOT/packaging/wrapdb/source-date-epoch"
        fi
    fi
fi

# safe.directory is passed with -c. Writing it with git config --global
# fails when GIT_CONFIG_GLOBAL is /dev/null or otherwise not writable.
safe_git() {
    git -c "safe.directory=${ROOT}" -C "$ROOT" "$@"
}

version=""
if [[ -f "$ROOT/VERSION" ]]; then
    version="$(tr -d '[:space:]' < "$ROOT/VERSION")"
fi

if [[ -n "$version" ]] && safe_git rev-parse --verify -q "refs/tags/v${version}^{}" >/dev/null; then
    safe_git log -1 --format=%ct "v${version}^{}"
    exit 0
fi

if safe_git rev-parse --verify -q HEAD >/dev/null; then
    safe_git log -1 --format=%ct HEAD
    exit 0
fi

echo "source-date-epoch: no pin, tag, or HEAD in $ROOT" >&2
exit 1
