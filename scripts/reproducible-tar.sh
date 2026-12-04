#!/usr/bin/env bash
# Pack one directory into a byte-stable gzip tarball.
#
# Usage: reproducible-tar.sh SOURCE_ROOT TAR_DIR ARCHIVE_NAME OUT_TGZ
# ARCHIVE_NAME is a directory inside TAR_DIR. OUT_TGZ ends in .tar.gz.
# Members are sorted by name, owned by uid 0, and dated SOURCE_DATE_EPOCH.
# gzip -n strips the header timestamp and original filename.
#
# gtar, or a GNU tar, uses --sort=name. BSD tar rejects that flag, so the
# member list is sorted here and passed with --files-from. Two runs on the
# same tar produce the same bytes. The archive operand is a relative name:
# GNU tar reads D:/... and D:\... as host:path.
set -euo pipefail

if [[ $# -ne 4 ]]; then
    echo "usage: $0 SOURCE_ROOT TAR_DIR ARCHIVE_NAME OUT_TGZ" >&2
    exit 2
fi

SOURCE_ROOT="$1"
TAR_DIR="$2"
ARCHIVE_NAME="$3"
OUT="$4"

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SOURCE_DATE_EPOCH="$(bash "$HERE/source-date-epoch.sh" "$SOURCE_ROOT")"
export SOURCE_DATE_EPOCH
if [[ ! "$SOURCE_DATE_EPOCH" =~ ^[0-9]+$ ]]; then
    echo "reproducible-tar: SOURCE_DATE_EPOCH must be seconds since the epoch" >&2
    exit 1
fi

tar_path="${OUT%.gz}"
if [[ "$tar_path" == "$OUT" ]]; then
    echo "reproducible-tar: $OUT must end in .gz" >&2
    exit 2
fi

if [[ ! -d "$TAR_DIR/$ARCHIVE_NAME" ]]; then
    echo "reproducible-tar: $TAR_DIR/$ARCHIVE_NAME is not a directory" >&2
    exit 1
fi

# Directories are 0755. Shared libraries stay executable. Every other
# file is 0644, so a Windows ACL cannot change the tar mode between runs.
# chmod can bump mtime on some hosts; the stamp below puts it back.
archive_root="$TAR_DIR/$ARCHIVE_NAME"
find "$archive_root" -type d -exec chmod 0755 {} +
find "$archive_root" -type f -exec chmod 0644 {} +
find "$archive_root" -type f \
    \( -name '*.dll' -o -name '*.dylib' -o -name '*.so' -o -name '*.so.*' \) \
    -exec chmod 0755 {} +

# Stamp the staging tree. Some bsdtar builds have no --mtime flag; the
# header time is then the file mtime, which has to already be the epoch.
# AppleDouble and xattrs become pax headers. Keep them out of the archive.
export COPYFILE_DISABLE=1
python3 - "$SOURCE_DATE_EPOCH" "$archive_root" <<'PY'
import os
import sys

epoch = int(sys.argv[1])
root = sys.argv[2]


def stamp(path):
    try:
        os.utime(path, (epoch, epoch), follow_symlinks=False)
    except NotImplementedError:
        if not os.path.islink(path):
            os.utime(path, (epoch, epoch))


for dirpath, dirnames, filenames in os.walk(root, topdown=False, followlinks=False):
    for name in dirnames + filenames:
        stamp(os.path.join(dirpath, name))
    stamp(dirpath)
PY

# Member order and the gzip header follow the C locale, not the runner clock.
export LC_ALL=C
export TZ=UTC

is_gnu() {
    # grep -q can SIGPIPE tar and, with pipefail, hide a GNU tar.
    "$1" --version 2>&1 | grep 'GNU tar' >/dev/null
}

TAR_BIN=""
if command -v gtar >/dev/null 2>&1 && is_gnu gtar; then
    TAR_BIN="gtar"
elif is_gnu tar; then
    TAR_BIN="tar"
fi

# GNU tar parses an archive operand like D:/... or D:\... as host:path
# ("Cannot connect to D: resolve failed"). --force-local is GNU-only;
# bsdtar rejects it. cd and a relative -f name work for both.
archive_leaf="$(basename "$tar_path")"
run_tar() {
    (
        cd "$TAR_DIR" || exit 1
        "$@"
    )
    local packed="${TAR_DIR}/${archive_leaf}"
    # A string match is the common case (TAR_DIR + leaf == tar_path).
    # A trailing slash on TAR_DIR, a ./ segment, or /d/ vs D:/ on Git
    # Bash can spell the same file two ways; -ef catches that by
    # device and inode once both paths exist, so mv is never asked
    # to move a file onto itself under a different name.
    if [[ "$packed" == "$tar_path" ]]; then
        return 0
    fi
    if [[ -e "$tar_path" ]] && [[ "$packed" -ef "$tar_path" ]]; then
        return 0
    fi
    mv -- "$packed" "$tar_path"
}

# --format=gnu stores mtime only. pax would also store atime and ctime,
# which differ every run. --numeric-owner leaves uname and gname empty.
if [[ -n "$TAR_BIN" ]]; then
    gnu_args=(
        --format=gnu
        --sort=name
        --mtime="@${SOURCE_DATE_EPOCH}"
        --owner=0 --group=0 --numeric-owner
    )
    if "$TAR_BIN" --help 2>&1 | grep -F -q -- '--no-xattrs'; then
        gnu_args+=(--no-xattrs)
    fi
    run_tar "$TAR_BIN" "${gnu_args[@]}" -cf "$archive_leaf" "$ARCHIVE_NAME"
else
    # The member list sits next to the archive, not under ARCHIVE_NAME,
    # and its name is relative so it is not a D:\ path either.
    list_leaf=".reproducible-tar-files"
    (
        cd "$TAR_DIR" || exit 1
        find "$ARCHIVE_NAME" -print | LC_ALL=C sort
    ) > "${TAR_DIR}/${list_leaf}"
    # macOS bsdtar accepts --mtime. The libarchive build in some Linux
    # packages does not; the tree was stamped above either way.
    # gnutar format keeps long vendor paths and does not store atime/ctime.
    # ustar cannot. --no-xattrs drops SCHILY pax headers when libarchive
    # would otherwise copy them. An empty array is unbound on bash 3.2.
    mtime_args=()
    if tar --mtime "@${SOURCE_DATE_EPOCH}" -cf /dev/null --files-from /dev/null >/dev/null 2>&1; then
        mtime_args=(--mtime "@${SOURCE_DATE_EPOCH}")
    fi
    xattr_args=()
    if tar --help 2>&1 | grep -F -q -- '--no-xattrs'; then
        xattr_args=(--no-xattrs)
    fi
    if [[ ${#mtime_args[@]} -gt 0 && ${#xattr_args[@]} -gt 0 ]]; then
        run_tar tar \
            --format gnutar \
            --no-recursion \
            "${mtime_args[@]}" \
            "${xattr_args[@]}" \
            --uid 0 --gid 0 \
            --uname root --gname root \
            -cf "$archive_leaf" \
            --files-from "$list_leaf"
    elif [[ ${#mtime_args[@]} -gt 0 ]]; then
        run_tar tar \
            --format gnutar \
            --no-recursion \
            "${mtime_args[@]}" \
            --uid 0 --gid 0 \
            --uname root --gname root \
            -cf "$archive_leaf" \
            --files-from "$list_leaf"
    elif [[ ${#xattr_args[@]} -gt 0 ]]; then
        run_tar tar \
            --format gnutar \
            --no-recursion \
            "${xattr_args[@]}" \
            --uid 0 --gid 0 \
            --uname root --gname root \
            -cf "$archive_leaf" \
            --files-from "$list_leaf"
    else
        run_tar tar \
            --format gnutar \
            --no-recursion \
            --uid 0 --gid 0 \
            --uname root --gname root \
            -cf "$archive_leaf" \
            --files-from "$list_leaf"
    fi
    rm -f "${TAR_DIR}/${list_leaf}"
fi

gzip -n -9 "$tar_path"
