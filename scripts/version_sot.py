"""Read the canonical package version and emit cogapp output.

cogapp: https://cog.readthedocs.io/en/latest/
"""

from __future__ import annotations

import datetime
import os
import re
from collections.abc import Iterator
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
VERSION_PATH = ROOT / "VERSION"
# Shared by read_version and the bump scripts.
VERSION_PATTERN = r"\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.]+)?"
VERSION_RE = re.compile(VERSION_PATTERN)


def generated_targets() -> list[tuple[str, str]]:
    """Outputs written with ``python -m cogapp -d -o``, in stamp order.

    The Meson wrap is not in this list. Its digest is the sha256 of the
    cxx archive, and that archive does not exist until
    ``record-cxx-wrap.sh`` downloads the published asset or builds the
    slim tarball. ``bump-version.sh`` retargets the wrap and sets
    ``source_hash`` to ``unrecorded``. ``record-cxx-wrap.sh`` writes the
    digest after it has hashed those bytes.

    https://cog.readthedocs.io/en/latest/
    """
    return [
        (".zenodo.json", "scripts/cog/zenodo.cog"),
        ("codemeta.json", "scripts/cog/codemeta.cog"),
    ]


def _scanned_files() -> Iterator[Path]:
    """Files below ROOT, without entering a directory in ``_SKIP_PARTS``.

    Before Python 3.12, ``Path.rglob`` raises when a directory is removed
    between its listing and the visit. ``os.walk`` passes over it, and a
    pruned ``build`` keeps the scratch of a running package out of the walk.
    """
    for base, dirs, names in os.walk(ROOT):
        dirs[:] = [name for name in dirs if name not in _SKIP_PARTS]
        for name in names:
            if name not in _SKIP_PARTS:
                yield Path(base, name)


def marker_files() -> list[str]:
    """Tracked and untracked sources with in-place cogapp markers.

    Generator inputs under ``scripts/cog/`` are applied with ``-o`` and are
    not part of this list.
    """
    found: list[str] = []
    for path in _scanned_files():
        if not path.is_file():
            continue
        rel = path.relative_to(ROOT)
        if rel.parts[:2] == ("scripts", "cog"):
            continue
        # docs/orgmode is authored text; markers live in package files.
        # _SKIP_PARTS drops all of docs/, which is intentional.
        try:
            text = path.read_text(encoding="utf-8")
        except (UnicodeDecodeError, OSError):
            continue
        # Split so this source does not contain a cogapp start marker.
        token = "[" * 3 + "cog"
        if token in text:
            found.append(rel.as_posix())
    return sorted(found)


RENDERED_PINS = (
    "README.md",
    "docs/source/index.rst",
    "docs/source/migrate.rst",
    "docs/source/getting-started.rst",
    "docs/source/bindings.rst",
    "docs/source/chemfiles-howto.rst",
    "docs/source/howto.rst",
    "docs/source/chemfiles-tutorial.rst",
    "docs/source/architecture.rst",
)


def _replace_version_token(text: str, old: str, new: str) -> tuple[str, int]:
    """Replace exact package-version tokens equal to ``old`` with ``new``."""
    count = 0

    def _sub(match: re.Match[str]) -> str:
        nonlocal count
        if match.group(1) != old:
            return match.group(0)
        count += 1
        prefix = "v" if match.group(0).startswith("v") else ""
        return f"{prefix}{new}"

    return _VERSION_TOKEN.sub(_sub, text), count


def refresh_rendered_pins(old: str, new: str) -> None:
    """Rewrite exported pages that embed the previous package version."""
    if old == new:
        return
    accept_version(old)
    accept_version(new)
    for rel in RENDERED_PINS:
        path = ROOT / rel
        text = path.read_text(encoding="utf-8")
        updated, count = _replace_version_token(text, old, new)
        if count == 0:
            raise SystemExit(f"{rel} does not contain the previous version {old}")
        path.write_text(updated, encoding="utf-8")


# ``8.8.8-rc1`` is a release. ``8.8.8-rc1.tar.gz`` is an archive name that
# the dotted pattern would otherwise accept because ``.`` is allowed.
_ARCHIVE_SUFFIX = re.compile(
    r"(?:-vendor)?\.(?:tar(?:\.gz|\.bz2|\.xz)?|tgz|zip|crate)$",
    re.IGNORECASE,
)
_STRICT_VERSION_RE = re.compile(
    r"\d+\.\d+\.\d+(?:[-+][0-9A-Za-z]+(?:\.[0-9A-Za-z]+)*)?"
)
# A token stops before ``.tar.gz``. ``1.0.0-alpha.1`` keeps its dot.
# A leading ``v`` is the tag prefix, not part of the version.
_VERSION_TOKEN = re.compile(
    r"(?<![0-9A-Za-z.])v?"
    r"(\d+\.\d+\.\d+"
    r"(?:[-+](?!vendor\b)[0-9A-Za-z]+(?:\.(?!tar\b|tgz\b|zip\b|crate\b)[0-9A-Za-z]+)*)?)"
)
_LOCK_ENTRY = re.compile(r'(?m)^name = "readcon-core"\nversion = "([^"]+)"')
_REQUIRED_LOCKS = {
    "Cargo.lock",
    "fuzz/Cargo.lock",
    "tests/minimage-link/Cargo.lock",
}
_DOC_HASH_FILES = (
    "docs/source/getting-started.rst",
    "docs/source/bindings.rst",
    "docs/orgmode/getting-started.org",
    "docs/orgmode/bindings.org",
)
_SKIP_PARTS = {
    ".git",
    "target",
    ".pixi",
    "bbdir",
    "build",
    "builddir",
    "docs",
    ".venv",
    "work",
    # scripts/scratch.sh: another gate can delete its archive during a walk.
    "scratch",
}


def accept_version(text: str) -> str:
    """Return text when it is a release version and not an archive name."""
    if (
        VERSION_RE.fullmatch(text) is None
        or _STRICT_VERSION_RE.fullmatch(text) is None
        or _ARCHIVE_SUFFIX.search(text)
    ):
        raise SystemExit(f"version is not a dotted release: {text}")
    return text


def read_version() -> str:
    """Return the package version from VERSION."""
    text = VERSION_PATH.read_text(encoding="utf-8")
    if text.count("\n") != 1 or not text.endswith("\n"):
        raise SystemExit("VERSION must be one line ending in a single newline")
    version = text[:-1]
    if not version or version.strip() != version:
        raise SystemExit("VERSION line must not have surrounding whitespace")
    return accept_version(version)


def emit(cog, template: str) -> None:
    """Write one line. ``template`` uses ``{v}`` for the package version."""
    cog.outl(template.format(v=read_version()))


def emit_c_version(cog) -> None:
    """Write the C preprocessor macros for the package version."""
    version = read_version()
    major, minor, patch = version.split(".", 2)
    patch_num = re.match(r"\d+", patch)
    if patch_num is None:
        raise SystemExit(f"VERSION patch is not numeric: {version}")
    cog.outl(f'#define READCON_CORE_VERSION "{version}"')
    cog.outl(f"#define READCON_CORE_VERSION_MAJOR {major}")
    cog.outl(f"#define READCON_CORE_VERSION_MINOR {minor}")
    cog.outl(f"#define READCON_CORE_VERSION_PATCH {patch_num.group(0)}")


def heading_re() -> re.Pattern[str]:
    """Match ``## v`` headings, including a pre-release suffix from VERSION_PATTERN."""
    return re.compile(rf"(?m)^## (v{VERSION_PATTERN})\b")


def changelog_headings(text: str) -> list[str]:
    """Return ``vX.Y.Z`` headings, keeping suffixes such as ``-rc1``."""
    return heading_re().findall(text)


# The files that name the release date, and the field that holds it. The
# templates keep a literal date, because .zenodo.json and codemeta.json
# are rendered from them.
_RELEASE_DATE_FIELDS = {
    "CITATION.cff": r'(?m)^(date-released: ")([^"\n]*)(")',
    "codemeta.json": r'("datePublished": ")([^"\n]*)(")',
    ".zenodo.json": r'("publication_date": ")([^"\n]*)(")',
    "scripts/cog/codemeta.json.in": r'("datePublished": ")([^"\n]*)(")',
    "scripts/cog/zenodo.json.in": r'("publication_date": ")([^"\n]*)(")',
}


def release_date() -> str:
    """Return the date that CHANGELOG.md gives the version in VERSION."""
    version = read_version()
    text = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    dates = re.findall(rf"(?m)^## v{re.escape(version)} - (.*)$", text)
    if len(dates) != 1:
        raise SystemExit(
            f"CHANGELOG.md has {len(dates)} dated headings for v{version}, expected 1"
        )
    try:
        parsed = datetime.datetime.strptime(dates[0], "%Y-%m-%d").date().isoformat()
    except ValueError:
        parsed = None
    if parsed != dates[0]:
        raise SystemExit(
            f"CHANGELOG.md dates v{version} {dates[0]!r}, expected YYYY-MM-DD"
        )
    return dates[0]


def named_release_dates() -> dict[str, str]:
    """Return the release date that each citation file and template names."""
    named: dict[str, str] = {}
    for rel, field in _RELEASE_DATE_FIELDS.items():
        found = re.findall(field, (ROOT / rel).read_text(encoding="utf-8"))
        if len(found) != 1:
            raise SystemExit(f"{rel} has {len(found)} release dates, expected 1")
        named[rel] = found[0][1]
    return named


def write_release_dates() -> None:
    """Write the changelog date of this version into each file that names it."""
    date = release_date()
    for rel, named in named_release_dates().items():
        if named == date:
            continue
        path = ROOT / rel
        text = path.read_text(encoding="utf-8")
        updated = re.sub(_RELEASE_DATE_FIELDS[rel], rf"\g<1>{date}\g<3>", text)
        path.write_text(updated, encoding="utf-8")


def release_date_errors() -> list[str]:
    """Return one line for each file whose date is not the changelog's."""
    date = release_date()
    return [
        f"{rel} has the release date {named}, but CHANGELOG.md has {date}"
        for rel, named in named_release_dates().items()
        if named != date
    ]


def emit_changelog_links(cog) -> None:
    """Write compare links for each ``## vX.Y.Z`` heading in CHANGELOG.md."""
    text = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    versions = changelog_headings(text)
    if not versions:
        raise SystemExit("CHANGELOG.md has no version headings")
    cargo = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    found = re.search(r'(?m)^repository = "([^"]+)"', cargo)
    if found is None:
        raise SystemExit("Cargo.toml has no repository URL")
    repo = found.group(1).rstrip("/")
    lines: list[str] = []
    for index, ver in enumerate(versions):
        if index + 1 < len(versions):
            prev = versions[index + 1]
            lines.append(f"[{ver}]: {repo}/compare/{prev}...{ver}")
        else:
            lines.append(f"[{ver}]: {repo}/releases/tag/{ver}")
    cog.out("\n".join(lines) + "\n")


def _fill_version(template_name: str, expected: int) -> str:
    """Substitute @VERSION@ in a template that is not the generated output."""
    version = read_version()
    text = (ROOT / template_name).read_text(encoding="utf-8")
    count = text.count("@VERSION@")
    if count != expected:
        raise SystemExit(
            f"{template_name} has {count} @VERSION@ slots, expected {expected}"
        )
    return text.replace("@VERSION@", version)


def render_codemeta() -> str:
    """Return codemeta.json from its template and VERSION.

    The template has one @VERSION@ slot: the package version key.
    """
    return _fill_version("scripts/cog/codemeta.json.in", 1)


def render_zenodo() -> str:
    """Return .zenodo.json from its template and VERSION.

    The template has three @VERSION@ slots: the version key, the tree URL
    and the deposit note.
    """
    text = _fill_version("scripts/cog/zenodo.json.in", 3)
    if 'affiliation": "TurtleTech ehf"' not in text:
        raise SystemExit('.zenodo.json template must list affiliation "TurtleTech ehf"')
    if "0000-0002-2393-8056" not in text:
        raise SystemExit(".zenodo.json template is missing ORCID 0000-0002-2393-8056")
    return text


def render_wrap(sha: str | None = None) -> str:
    """Return the wrap file from wrap.in, VERSION, and a sha256 digest.

    Without ``sha``, the digest is the one already recorded in the wrap.
    ``unrecorded`` is not a digest. This does not claim the digest matches
    an archive; ``record-cxx-wrap.sh`` passes the digest it just hashed.
    """
    version = read_version()
    if sha is None:
        wrap_path = ROOT / "packaging/wrapdb/readcon-core.wrap"
        sha = wrap_source_hash(wrap_path.read_text(encoding="utf-8"))
    if sha is None or not re.fullmatch(r"[0-9a-f]{64}", sha):
        raise SystemExit(
            "wrap source_hash is unrecorded; run scripts/record-cxx-wrap.sh"
        )
    template = (ROOT / "packaging/wrapdb/readcon-core.wrap.in").read_text(
        encoding="utf-8"
    )
    return template.replace("@VERSION@", version).replace("@SHA256@", sha)


def version_tokens(text: str) -> list[str]:
    """Return package-version tokens, not a trailing ``.tar.gz``."""
    return _VERSION_TOKEN.findall(text)


def wrap_source_hash(text: str) -> str | None:
    """Return the wrap ``source_hash`` value, without a ``sha256:`` prefix."""
    found = re.search(r"(?m)^source_hash\s*=\s*(\S+)\s*$", text)
    if found is None:
        return None
    value = found.group(1)
    if value.startswith("sha256:"):
        return value[len("sha256:") :]
    return value


def wrap_version_fields(text: str) -> list[tuple[str, str]]:
    """``(field, version)`` pairs. Hash fields are not versions."""
    pins: list[tuple[str, str]] = []
    for line in text.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#") or stripped.startswith("["):
            continue
        if "=" not in stripped:
            continue
        key, value = stripped.split("=", 1)
        key = key.strip()
        if key in {"source_hash", "patch_hash"}:
            continue
        pins.extend((key, token) for token in version_tokens(value))
    return pins


def _pins_readcon(path: Path) -> bool:
    if path.name == "readcon-core.wrap":
        return True
    try:
        text = path.read_text(encoding="utf-8")
    except (UnicodeDecodeError, OSError):
        return False
    if re.search(r"(?m)^dependency_names\s*=.*\breadcon-core\b", text):
        return True
    for key in ("directory", "source_filename", "source_url", "url"):
        found = re.search(rf"(?m)^{key}\s*=\s*(.*)$", text)
        if found and "readcon-core" in found.group(1):
            return True
    return False


def readcon_wrap_paths() -> list[Path]:
    """Wrap files that pin readcon-core, in ``subprojects`` and ``wrapdb``."""
    found: list[Path] = []
    for directory in (ROOT / "packaging" / "wrapdb", ROOT / "subprojects"):
        if not directory.is_dir():
            continue
        for path in sorted(directory.glob("*.wrap")):
            if path.is_file() and _pins_readcon(path):
                found.append(path)
    return found


def _wrap_kv(text: str) -> dict[str, str]:
    fields: dict[str, str] = {}
    for line in text.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#") or stripped.startswith("["):
            continue
        if "=" not in stripped:
            continue
        key, value = stripped.split("=", 1)
        fields[key.strip()] = value.strip()
    return fields


def _wrap_structural_errors(rel: str, text: str, version: str) -> list[str]:
    errors: list[str] = []
    pins = wrap_version_fields(text)
    tokens = [token for _key, token in pins]
    if not tokens or any(token != version for token in tokens):
        found = ", ".join(tokens) or "none"
        errors.append(f"{rel} version pins {found}, expected {version}")
    fields = _wrap_kv(text)
    for key in (
        "directory",
        "source_url",
        "source_filename",
        "revision",
        "patch_url",
        "patch_filename",
        "patch_directory",
    ):
        if key in fields:
            key_tokens = version_tokens(fields[key])
            if not key_tokens or any(tok != version for tok in key_tokens):
                found = ", ".join(key_tokens) or fields[key]
                errors.append(f"{rel} {key} pins {found}, expected {version}")
    is_wrap_file = (
        "[wrap-file]" in text
        or rel == "packaging/wrapdb/readcon-core.wrap"
        or any(k in fields for k in ("directory", "source_url", "source_filename"))
    )
    if is_wrap_file:
        expected_dir = f"readcon-core-cxx-{version}"
        expected_file = f"readcon-core-cxx-{version}.tar.gz"
        expected_url = (
            "https://github.com/lode-org/readcon-core/releases/download/"
            f"v{version}/{expected_file}"
        )
        if fields.get("directory") != expected_dir:
            errors.append(
                f"{rel} directory '{fields.get('directory', '')}' is not {expected_dir}"
            )
        if fields.get("source_url") != expected_url:
            errors.append(
                f"{rel} source_url '{fields.get('source_url', '')}' is not {expected_url}"
            )
        if fields.get("source_filename") != expected_file:
            errors.append(
                f"{rel} source_filename '{fields.get('source_filename', '')}' is not {expected_file}"
            )
    return errors


def cargo_lock_entries() -> list[tuple[Path, str]]:
    """``(lockfile, version)`` for each readcon-core package entry."""
    entries: list[tuple[Path, str]] = []
    locks = (path for path in _scanned_files() if path.name == "Cargo.lock")
    for path in sorted(locks):
        rel_posix = path.relative_to(ROOT).as_posix()
        text = path.read_text(encoding="utf-8")
        found = _LOCK_ENTRY.findall(text)
        if (rel_posix in _REQUIRED_LOCKS or 'name = "readcon-core"' in text) and len(
            found
        ) != 1:
            raise SystemExit(f"{rel_posix} is missing the readcon-core package entry")
        if len(found) == 1:
            entries.append((path, found[0]))
    return entries


def version_pin_paths() -> list[str]:
    """Lockfiles and wraps whose readcon-core pin is allowed to name VERSION."""
    paths = [path.relative_to(ROOT).as_posix() for path, _ver in cargo_lock_entries()]
    paths.extend(path.relative_to(ROOT).as_posix() for path in readcon_wrap_paths())
    return paths


def _changelog_fragments() -> list[Path]:
    directory = ROOT / "changelog.d"
    if not directory.is_dir():
        return []
    found: list[Path] = []
    for path in directory.rglob("*"):
        if (
            path.is_file()
            and path.suffix in {".rst", ".md"}
            and not path.name.startswith("README")
        ):
            found.append(path)
    return found


def _changelog_ready() -> None:
    fragments = _changelog_fragments()
    text = (ROOT / "CHANGELOG.md").read_text(encoding="utf-8")
    unreleased = re.search(r"(?m)^## Unreleased$", text) is not None
    if fragments and unreleased:
        raise SystemExit(
            "bump-version: changelog.d fragments and a written "
            "## Unreleased section would both become the release"
        )
    if not fragments and not unreleased:
        raise SystemExit(
            "CHANGELOG.md has no ## Unreleased section and changelog.d has no fragments"
        )


def _stamp_ready(old: str) -> None:
    for rel in RENDERED_PINS:
        if old not in version_tokens((ROOT / rel).read_text(encoding="utf-8")):
            raise SystemExit(f"{rel} does not contain the previous version {old}")
    if not marker_files():
        raise SystemExit("stamp-version: no cogapp markers")
    readme = (ROOT / "fortran/README.md").read_text(encoding="utf-8")
    if re.search(r"(?m)^VER=.*$", readme) is None:
        raise SystemExit("fortran/README.md is missing VER=")
    tutorial = (ROOT / "docs/orgmode/chemfiles-tutorial.org").read_text(
        encoding="utf-8"
    )
    if re.search(r"readcon-chemfiles==[^'\"\s]+", tutorial) is None:
        raise SystemExit(
            "docs/orgmode/chemfiles-tutorial.org is missing the install pin"
        )
    named_release_dates()


def validate_version_pins(old: str, new: str) -> None:
    """Fail before a bump writes, when any pin is not the single old version."""
    accept_version(old)
    accept_version(new)
    _changelog_ready()
    _stamp_ready(old)
    entries = cargo_lock_entries()
    if not entries:
        raise SystemExit("no Cargo.lock readcon-core entry")
    for path, ver in entries:
        rel = path.relative_to(ROOT).as_posix()
        if ver != old:
            raise SystemExit(f"{rel} pins {ver}, expected {old}")
    wraps = readcon_wrap_paths()
    if not wraps:
        raise SystemExit("no readcon-core wrap pin")
    for path in wraps:
        rel = path.relative_to(ROOT).as_posix()
        text = path.read_text(encoding="utf-8")
        pins = wrap_version_fields(text)
        if not pins:
            raise SystemExit(f"{rel} has no version pin")
        for key, token in pins:
            if token != old:
                raise SystemExit(f"{rel} {key} pins {token}, expected {old}")
        struct_errors = _wrap_structural_errors(rel, text, old)
        if struct_errors:
            raise SystemExit(struct_errors[0])
        if wrap_source_hash(text) is None:
            raise SystemExit(f"{rel} has no source_hash")


def rewrite_version_pins(old: str, new: str) -> None:
    """Retarget every readcon-core lock entry and wrap. Hash becomes ``unrecorded``."""
    accept_version(old)
    accept_version(new)
    for path, ver in cargo_lock_entries():
        rel = path.relative_to(ROOT).as_posix()
        if ver != old:
            raise SystemExit(f"{rel} pins {ver}, expected {old}")
        text = path.read_text(encoding="utf-8")
        updated, count = re.subn(
            r'(name = "readcon-core"\nversion = ")[^"]+(")',
            rf"\g<1>{new}\2",
            text,
            count=1,
        )
        if count != 1:
            raise SystemExit(f"{rel} is missing the readcon-core package entry")
        path.write_text(updated, encoding="utf-8")
    for path in readcon_wrap_paths():
        rel = path.relative_to(ROOT).as_posix()
        text = path.read_text(encoding="utf-8")
        for key, token in wrap_version_fields(text):
            if token != old:
                raise SystemExit(f"{rel} {key} pins {token}, expected {old}")
        struct_errors = _wrap_structural_errors(rel, text, old)
        if struct_errors:
            raise SystemExit(struct_errors[0])
        updated, _ = _replace_version_token(text, old, new)
        updated, count = re.subn(
            r"(?m)^(source_hash\s*=\s*)\S+",
            r"\1unrecorded",
            updated,
            count=1,
        )
        if count != 1:
            raise SystemExit(f"{rel} has no source_hash")
        path.write_text(updated, encoding="utf-8")
    doc_pattern = re.compile(r"SHA256=(?:[0-9a-f]{64}|unrecorded)")
    for rel in _DOC_HASH_FILES:
        doc_path = ROOT / rel
        if not doc_path.is_file():
            continue
        doc_text = doc_path.read_text(encoding="utf-8")
        updated_doc, count = doc_pattern.subn("SHA256=unrecorded", doc_text)
        if count < 1:
            raise SystemExit(f"{rel} has no SHA256= pin")
        doc_path.write_text(updated_doc, encoding="utf-8")


def version_pin_report(version: str) -> tuple[list[str], list[str]]:
    """Pin consistency for lockfiles and wraps."""
    accept_version(version)
    ok: list[str] = []
    bad: list[str] = []
    entries = cargo_lock_entries()
    if not entries:
        bad.append("no Cargo.lock readcon-core entry")
    for path, ver in entries:
        rel = path.relative_to(ROOT).as_posix()
        if ver != version:
            bad.append(f"{rel} readcon-core version does not match VERSION")
        else:
            ok.append(f"OK: {rel} readcon-core entry")
    hashes: list[str] = []
    wraps = readcon_wrap_paths()
    if not wraps:
        bad.append("no readcon-core wrap pin")
    canonical = ROOT / "packaging" / "wrapdb" / "readcon-core.wrap"
    for path in wraps:
        rel = path.relative_to(ROOT).as_posix()
        text = path.read_text(encoding="utf-8")
        struct_errors = _wrap_structural_errors(rel, text, version)
        if struct_errors:
            bad.extend(struct_errors)
        else:
            ok.append(f"OK: {rel} version is {version}")
        digest = wrap_source_hash(text)
        if (
            digest is None
            or digest == "unrecorded"
            or not re.fullmatch(r"[0-9a-f]{64}", digest)
        ):
            bad.append(f"{rel} source_hash is unrecorded")
        else:
            if path == canonical and text != render_wrap(digest):
                bad.append(f"{rel} does not match wrap.in + VERSION + source_hash")
            hashes.append(digest)
            ok.append(f"OK: {rel} source_hash is a recorded digest")
    if len(set(hashes)) > 1:
        bad.append("readcon-core wrap source_hash values disagree")
    return ok, bad


def recorded_wrap_digest() -> str:
    """The shared wrap digest, or an error when it is missing or ``unrecorded``."""
    _ok, bad = version_pin_report(read_version())
    if bad:
        first = bad[0]
        if "unrecorded" in first or "disagree" in first:
            digest = wrap_source_hash(
                (ROOT / "packaging/wrapdb/readcon-core.wrap").read_text(
                    encoding="utf-8"
                )
            )
            shown = digest if digest is not None else ""
            if shown == "unrecorded" or not re.fullmatch(r"[0-9a-f]{64}", shown or ""):
                raise SystemExit(
                    f"recorded cxx pin '{shown}' is not a 64-character sha256"
                )
        raise SystemExit(first)
    digest = wrap_source_hash(
        (ROOT / "packaging/wrapdb/readcon-core.wrap").read_text(encoding="utf-8")
    )
    if digest is None or not re.fullmatch(r"[0-9a-f]{64}", digest):
        raise SystemExit(
            f"recorded cxx pin '{digest or ''}' is not a 64-character sha256"
        )
    return digest


def write_wrap_digests(sha: str) -> None:
    """Write one archive digest into every readcon-core wrap."""
    if not re.fullmatch(r"[0-9a-f]{64}", sha):
        raise SystemExit(f"wrap digest is not a sha256 hex digest: {sha}")
    version = read_version()
    paths = readcon_wrap_paths()
    if not paths:
        raise SystemExit("no readcon-core wrap pin")
    canonical = ROOT / "packaging" / "wrapdb" / "readcon-core.wrap"
    for path in paths:
        rel = path.relative_to(ROOT).as_posix()
        text = path.read_text(encoding="utf-8")
        for key, token in wrap_version_fields(text):
            if token != version:
                raise SystemExit(f"{rel} {key} pins {token}, expected {version}")
        if path == canonical:
            path.write_text(render_wrap(sha), encoding="utf-8")
        else:
            updated, count = re.subn(
                r"(?m)^(source_hash\s*=\s*)\S+",
                rf"\g<1>{sha}",
                text,
                count=1,
            )
            if count != 1:
                raise SystemExit(f"{rel} has no source_hash")
            path.write_text(updated, encoding="utf-8")
        print(f"record-cxx-wrap: {rel}")
