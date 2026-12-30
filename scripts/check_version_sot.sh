#!/usr/bin/env bash
# Fail when a package-version string disagrees with VERSION, or a release
# date in the citation files with the CHANGELOG.md heading.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

ver="$(python3 -c 'import sys; sys.path.insert(0, "scripts"); from version_sot import read_version; print(read_version(), end="")')"
fail=0
die() { echo "ERROR: $*" >&2; fail=1; }
ok() { echo "OK: $*"; }

for f in CMakeLists.txt meson.build docs/source/conf.py build.rs; do
  if grep -q -F "$ver" "$f"; then
    die "$f embeds ${ver}; it must read VERSION"
  else
    ok "$f has no literal package version"
  fi
done
if ! grep -q 'CMAKE_CONFIGURE_DEPENDS' CMakeLists.txt || ! grep -q 'file(READ' CMakeLists.txt; then
  die "CMakeLists.txt must read VERSION and set CMAKE_CONFIGURE_DEPENDS"
else
  ok "CMakeLists.txt rereads VERSION on configure"
fi
if ! grep -q "files('VERSION')" meson.build; then
  die "meson.build must pass files('VERSION') to project()"
else
  ok "meson.build uses files('VERSION')"
fi
if ! grep -q 'VERSION' docs/source/conf.py || ! grep -q 'VERSION' build.rs; then
  die "conf.py or build.rs does not reference VERSION"
else
  ok "conf.py and build.rs reference VERSION"
fi

if grep -q -F "$ver" src/lib.rs src/python.rs; then
  die "Rust sources embed ${ver}"
else
  ok "Rust sources take the version from the package at compile time"
fi

org_pins=(
  docs/orgmode/index.org
  docs/orgmode/migrate.org
  docs/orgmode/getting-started.org
  docs/orgmode/bindings.org
  docs/orgmode/chemfiles-howto.org
  docs/orgmode/howto.org
  docs/orgmode/architecture.org
)
for f in "${org_pins[@]}"; do
  if grep -q -F "$ver" "$f"; then
    die "$f still embeds ${ver}; use @READCON_VERSION@"
  fi
  if ! grep -q '@READCON_VERSION@' "$f"; then
    die "$f is missing @READCON_VERSION@"
  fi
  rst="docs/source/$(basename "$f" .org).rst"
  org_count="$( { grep -o '@READCON_VERSION@' "$f" || true; } | wc -l | tr -d ' ')"
  rst_count="$(python3 -c 'import sys; sys.path.insert(0, "scripts"); from pathlib import Path; from version_sot import version_tokens; ver, p = sys.argv[1], Path(sys.argv[2]); print(sum(1 for t in version_tokens(p.read_text(encoding="utf-8")) if t == ver), end="")' "$ver" "$rst")"
  if [[ "$org_count" != "$rst_count" ]]; then
    die "$f has ${org_count} placeholders but $rst has ${rst_count} copies"
  else
    ok "$rst matches $f (${org_count})"
  fi
done

tutorial_org="$(python3 -c 'import sys; sys.path.insert(0, "scripts"); from pathlib import Path; from version_sot import version_tokens; ver, p = sys.argv[1], Path(sys.argv[2]); print(sum(1 for t in version_tokens(p.read_text(encoding="utf-8")) if t == ver), end="")' "$ver" "docs/orgmode/chemfiles-tutorial.org")"
tutorial_rst="$(python3 -c 'import sys; sys.path.insert(0, "scripts"); from pathlib import Path; from version_sot import version_tokens; ver, p = sys.argv[1], Path(sys.argv[2]); print(sum(1 for t in version_tokens(p.read_text(encoding="utf-8")) if t == ver), end="")' "$ver" "docs/source/chemfiles-tutorial.rst")"
if [[ "$tutorial_org" != "$tutorial_rst" || "$tutorial_org" == 0 ]]; then
  die "chemfiles-tutorial pin count org=${tutorial_org} rst=${tutorial_rst}"
else
  ok "chemfiles-tutorial pin count ${tutorial_org}"
fi
if ! grep -q "^VER=${ver}$" fortran/README.md; then
  die "fortran/README.md VER= line does not match VERSION"
else
  ok "fortran/README.md VER= line"
fi

if ! python3 - "$ver" <<'PY'
import json
import pathlib
import re
import subprocess
import sys

sys.path.insert(0, "scripts")
from version_sot import (
    changelog_headings,
    marker_files,
    release_date_errors,
    render_codemeta,
    render_zenodo,
    version_pin_paths,
    version_pin_report,
    version_tokens,
)

version = sys.argv[1]
root = pathlib.Path(".")
fail = 0


def die(msg: str) -> None:
    global fail
    print(f"ERROR: {msg}", file=sys.stderr)
    fail = 1


zen_path = root / ".zenodo.json"
zen = json.loads(zen_path.read_text(encoding="utf-8"))
creators = zen.get("creators") or []
if len(creators) != 1:
    die(".zenodo.json must list one creator")
elif creators[0].get("affiliation") != "TurtleTech ehf":
    die('.zenodo.json affiliation must be "TurtleTech ehf"')
elif creators[0].get("orcid") != "0000-0002-2393-8056":
    die(".zenodo.json ORCID must be 0000-0002-2393-8056")
else:
    print("OK: .zenodo.json affiliation and ORCID")

cite = (root / "CITATION.cff").read_text(encoding="utf-8")
if 'affiliation: "TurtleTech ehf"' not in cite:
    die('CITATION.cff must list affiliation "TurtleTech ehf"')
elif "0000-0002-2393-8056" not in cite:
    die("CITATION.cff is missing ORCID 0000-0002-2393-8056")
else:
    print("OK: CITATION.cff affiliation and ORCID")
code = json.loads((root / "codemeta.json").read_text(encoding="utf-8"))
authors = code.get("author") or []
aff = authors[0].get("affiliation") if authors else None
aff_name = aff.get("name") if isinstance(aff, dict) else aff
if aff_name != "TurtleTech ehf":
    die("codemeta.json affiliation must be TurtleTech ehf")
else:
    print("OK: codemeta.json affiliation")

ok_lines, pin_errors = version_pin_report(version)
for line in ok_lines:
    print(line)
for line in pin_errors:
    die(line)
owned_pins = set(version_pin_paths())

changelog = (root / "CHANGELOG.md").read_text(encoding="utf-8")
headings = changelog_headings(changelog)
if not headings or headings[0] != f"v{version}":
    die(f"CHANGELOG.md first heading is {headings[:1]}, expected v{version}")
else:
    print(f"OK: CHANGELOG.md first heading is v{version}")
if f"[v{version}]:" not in changelog:
    die("CHANGELOG.md is missing the compare link for the current version")
else:
    print("OK: CHANGELOG.md compare link")
date_errors = release_date_errors()
for line in date_errors:
    die(line)
if not date_errors:
    print("OK: the citation files have the release date of CHANGELOG.md")
if "<!-- towncrier release notes start -->" not in changelog:
    die("CHANGELOG.md is missing the towncrier start marker")
else:
    print("OK: towncrier start marker")

import importlib.util

meta = root / "readcon_meta.py"
text = meta.read_text(encoding="utf-8")
if version in text:
    die("readcon_meta.py embeds the version; it must read VERSION")
else:
    print("OK: readcon_meta.py reads VERSION")
spec = importlib.util.spec_from_file_location("readcon_meta", meta)
module = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(module)
if module.__version__ != version:
    die(f"readcon_meta.__version__ is {module.__version__!r}")
else:
    print("OK: readcon_meta.__version__")

town = (root / "towncrier.toml").read_text(encoding="utf-8")
if version in town:
    die("towncrier.toml embeds the version; it must import readcon_meta")
elif 'package = "readcon_meta"' not in town:
    die("towncrier.toml must import readcon_meta")
else:
    print("OK: towncrier.toml points at readcon_meta")

allow_exact = {
    "VERSION",
    "CHANGELOG.md",
    "Cargo.lock",
    "fuzz/Cargo.lock",
    "Cargo.toml",
    "pyproject.toml",
    "pyproject.chemfiles.toml",
    "pixi.toml",
    "julia/ReadCon/Project.toml",
    "julia/ReadCon/README.md",
    "fortran/ReadCon/fpm.toml",
    "fortran/ReadCon/src/readcon.f90",
    "fortran/README.md",
    "docs/orgmode/chemfiles-tutorial.org",
    "CITATION.cff",
    ".zenodo.json",
    "codemeta.json",
    "include/readcon-core-version.h",
    "packaging/wrapdb/readcon-core.wrap",
    "README.md",
    # Cargo writes the path dependency's version into this lockfile.
    # A lockfile that omits it is not a lockfile cargo will keep.
    "tests/minimage-link/Cargo.lock",
    # tests/python/test_check_release_artifacts.py is a fixture of fixed
    # tags. It does not track VERSION, so it is not required to contain it.
}
# Measured campaigns keep the package version they were timed with.
# A later release must not rewrite that field to VERSION.
recorded_results = {
    "bench/fidelity/results/fidelity.json",
    "bench/fidelity/results/timing.json",
    "bench/h2h/versions.json",
}
skip_dirs = {
    ".git",
    "target",
    ".pixi",
    "bbdir",
    "builddir",
    "docs/build",
    "docs/doctrees",
    ".venv",
    "work",
}
# The bench/ tree is campaign harness, fixtures, and recorded rows. Its
# paths and payloads name the release they were measured with, so they
# are data, not package metadata. The library build and the cxx wrap
# both drop this tree wholesale (Cargo.toml ``exclude = ["bench/**"]``
# and scripts/package-cxx.sh), and the lockstep scan excludes it the
# same way. Any recorded-result file under bench/ is still version
# checked by the recorded_results walk below. bench/h2h/work is
# generated, gitignored output; the gate lists tracked files, so it is
# only reached by a stray walk, and this prefix drops it too.
skip_prefixes = (
    "bench/",
)
# A recorded result may name another file in ``record``. That file keeps
# the measured readcon version, and the source commit must be the one
# that stored those bytes.
measured_campaigns = set()
for rel in sorted(recorded_results):
    build_path = root / rel
    if not build_path.is_file():
        continue
    named = json.loads(build_path.read_text(encoding="utf-8")).get("record")
    if isinstance(named, str):
        measured_campaigns.add(named)

def readcon_core_package_entry(text: str, version: str) -> bool:
    """True when text declares the readcon-core package at this version.

    Another project's pin can use the same digits. A conda lock line for
    libintl is not a readcon-core entry. The package name has to sit
    on the entry: a Cargo package record (a cog-emitted ``version`` line
    may sit behind a leading ``#`` cog comment), a quoted pin (plain or
    an inline table with other keys before ``version``), an equality
    pin, a conda explicit pin, a hyphenated artifact name, or a
    ``[...dependencies.readcon-core]`` table with ``version`` on a
    following line.
    """
    ver = re.escape(version)
    patterns = (
        r'name = "readcon-core"\n(?:#[^\n]*\n)*version = "' + ver + '"',
        r"readcon-core\s*=\s*(?:\""
        + ver
        + r"\"|\{[^\n{}]*\bversion\s*=\s*\""
        + ver
        + r"\")",
        r"(?<![A-Za-z0-9_.-])readcon-core\s*==\s*" + ver + r"(?![0-9A-Za-z])",
        r"(?<![A-Za-z0-9_.-])readcon-core[ \t]+" + ver + r"(?![0-9A-Za-z])",
        r"(?<![A-Za-z0-9_])readcon-core(?:-[A-Za-z][A-Za-z0-9]*)*-"
        + ver
        + r"(?![0-9A-Za-z])",
        r"(?m)^[ \t]*\[[^\n\[\]]*\bdependencies\.readcon-core\][ \t]*(?:#[^\n]*)?\n"
        r"(?:(?![ \t]*\[)[^\n]*\n)*?[ \t]*version\s*=\s*\""
        + ver
        + r"\"",
    )
    return any(re.search(pat, text) for pat in patterns)

bad = []
listed = subprocess.check_output(["git", "ls-files", "-z"])
for raw in listed.split(b"\0"):
    if not raw:
        continue
    rel = raw.decode()
    path = root / rel
    if not path.is_file():
        continue
    parts = set(pathlib.PurePosixPath(rel).parts)
    if rel.startswith(skip_prefixes) or parts & skip_dirs or any(part in skip_dirs for part in parts):
        continue
    if (
        rel in allow_exact
        or rel in owned_pins
        or rel in recorded_results
        or rel in measured_campaigns
        or rel.startswith("docs/source/") and rel.endswith(".rst")
    ):
        continue
    try:
        data = path.read_text(encoding="utf-8")
    except (UnicodeDecodeError, OSError):
        continue
    # Match a readcon-core package entry. A bare token equal to VERSION
    # is not enough: pixi.lock pins unrelated conda packages at the same
    # digits, and a comparison bound such as ``trio>=0.22.0`` is not this
    # package either.
    if readcon_core_package_entry(data, version):
        bad.append(rel)
if bad:
    die("package version embedded outside the allowlist: " + ", ".join(bad))
else:
    print("OK: no stray package-version strings")

required = sorted(allow_exact - {"VERSION", "CHANGELOG.md", "Cargo.lock"})
measured = re.compile(r"^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.]+)?$")


def measured_is_older(recorded: str, current: str) -> bool:
    def key(text: str) -> tuple[tuple[int, ...], int]:
        core, dash, _rest = text.partition("-")
        core = core.split("+", 1)[0]
        numbers = tuple(int(part) for part in core.split("."))
        return (numbers, 0 if dash else 1)

    return key(recorded) < key(current)


for rel in sorted(recorded_results):
    payload = json.loads((root / rel).read_text(encoding="utf-8"))
    found = []
    source_commits = []

    def walk(node):
        if isinstance(node, dict):
            for key in ("readcon", "readcon_version"):
                value = node.get(key)
                if isinstance(value, str) and measured.fullmatch(value):
                    found.append(value)
            source_commit = node.get("source_commit")
            if isinstance(source_commit, str):
                source_commits.append(source_commit)
            for child in node.values():
                walk(child)
        elif isinstance(node, list):
            for child in node:
                walk(child)

    walk(payload)
    versions = sorted(set(found))
    if len(versions) != 1:
        die(f"{rel} must record one measured readcon version, found {versions}")
        continue
    recorded = versions[0]
    commits = sorted(set(source_commits))
    if not commits:
        tagged = subprocess.run(
            ["git", "rev-parse", "--verify", f"refs/tags/v{recorded}^{{commit}}"],
            cwd=root,
            capture_output=True,
            text=True,
        )
        if tagged.returncode != 0:
            # The row names the build that was measured. A later release
            # must not rewrite that field. An older version than VERSION
            # does not need a tag. Record-file and source_commit checks
            # below still run for every row.
            if measured_is_older(recorded, version):
                print(
                    f"OK: {rel} records measured readcon {recorded}, "
                    f"older than {version}; tag v{recorded} is not required"
                )
            else:
                die(f"{rel} records readcon {recorded} but has no source_commit or v{recorded} tag")
        else:
            commits = [tagged.stdout.strip()]
    for commit in commits:
        shown = subprocess.run(
            ["git", "show", f"{commit}:VERSION"],
            cwd=root,
            capture_output=True,
            text=True,
        )
        source_version = shown.stdout.strip()
        if shown.returncode != 0:
            die(f"{rel} source_commit {commit} has no readable VERSION")
        elif source_version != recorded:
            die(
                f"{rel} records readcon {recorded}, but source_commit {commit} "
                f"records VERSION {source_version!r}"
            )
        else:
            print(f"OK: {rel} records measured readcon {recorded} from {commit}")
    named = payload.get("record")
    if isinstance(named, str):
        named_path = root / named
        if not named_path.is_file():
            die(f"{rel} names {named}, which is absent")
        else:
            if len(source_commits) != 1 or not re.fullmatch(
                r"[0-9a-f]{40}", source_commits[0]
            ):
                die(
                    f"{rel} names {named} and must record one 40-char source_commit, "
                    f"found {source_commits}"
                )
            else:
                record_commit = source_commits[0]
                touched = subprocess.run(
                    [
                        "git",
                        "diff-tree",
                        "--no-commit-id",
                        "--name-only",
                        "-r",
                        "--root",
                        record_commit,
                        "--",
                        named,
                    ],
                    cwd=root,
                    capture_output=True,
                    text=True,
                )
                if touched.returncode != 0 or named not in touched.stdout.splitlines():
                    die(f"{rel} source_commit {record_commit} did not store {named}")
                stored = subprocess.run(
                    ["git", "cat-file", "blob", f"{record_commit}:{named}"],
                    cwd=root,
                    capture_output=True,
                )
                if stored.returncode != 0 or stored.stdout != named_path.read_bytes():
                    die(f"{named} does not match {record_commit}:{named}")

            named_versions = []

            def collect(node, into=named_versions):
                if isinstance(node, dict):
                    for key in ("readcon", "readcon_version"):
                        value = node.get(key)
                        if isinstance(value, str) and measured.fullmatch(value):
                            into.append(value)
                    for child in node.values():
                        collect(child)
                elif isinstance(node, list):
                    for child in node:
                        collect(child)

            collect(json.loads(named_path.read_text(encoding="utf-8")))
            named_found = sorted(set(named_versions))
            if named_found != [recorded]:
                die(f"{named} must record readcon {recorded}, found {named_found}")
            else:
                print(f"OK: {named} records measured readcon {recorded} via {rel}")
for rel in required:
    data = (root / rel).read_text(encoding="utf-8")
    tokens = version_tokens(data)
    if version not in tokens:
        die(f"{rel} does not contain {version}")
    else:
        print(f"OK: {rel} contains {version}")

for rel in marker_files():
    if rel == "CHANGELOG.md":
        continue
    data = (root / rel).read_text(encoding="utf-8")
    blocks = re.findall(r"\[\[\[cog.*?\]\]\](.*?)\[\[\[end\]\]\]", data, re.S)
    block_tokens = [tok for block in blocks for tok in version_tokens(block)]
    if not block_tokens or any(tok != version for tok in block_tokens):
        die(f"{rel} cog block pins {block_tokens}, expected {version}")

if (root / ".zenodo.json").read_text(encoding="utf-8") != render_zenodo():
    die(".zenodo.json does not match render_zenodo()")
if (root / "codemeta.json").read_text(encoding="utf-8") != render_codemeta():
    die("codemeta.json does not match render_codemeta()")

if fail:
    sys.exit(1)
PY
then
  fail=1
fi

if [[ "$fail" -eq 0 ]]; then
  if ! bash "$ROOT/scripts/check_cxx_wrap_pin.sh" --strict; then
    die "check_cxx_wrap_pin.sh failed"
  fi
fi

if [[ "$fail" -ne 0 ]]; then
  echo "check_version_sot: FAILED" >&2
  exit 1
fi
echo "check_version_sot: all checks passed"
