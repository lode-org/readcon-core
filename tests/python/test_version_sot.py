"""Heading capture keeps a pre-release suffix."""

from __future__ import annotations

import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))

import version_sot
from version_sot import (
    ROOT,
    VERSION_PATTERN,
    accept_version,
    changelog_headings,
    generated_targets,
    heading_re,
    marker_files,
    named_release_dates,
    read_version,
    release_date,
    release_date_errors,
    render_wrap,
    version_pin_report,
    version_tokens,
    write_release_dates,
)


def test_prerelease_suffix_survives_the_heading_check():
    accept_version("1.0.0-rc1")
    text = "## v1.0.0-rc1 - 2026-11-02\n## v9.9.9 - 2026-10-31\n"
    assert changelog_headings(text) == ["v1.0.0-rc1", "v9.9.9"]
    assert heading_re().pattern == rf"(?m)^## (v{VERSION_PATTERN})\b"


def test_version_stamp_does_not_retarget_the_wrap():
    outs = [path for path, _src in generated_targets()]
    assert "packaging/wrapdb/readcon-core.wrap" not in outs


def _git_out(repo: Path, *args: str) -> str:
    return subprocess.run(
        ["git", "-C", str(repo), *args],
        check=True,
        capture_output=True,
        text=True,
    ).stdout


@pytest.mark.parametrize("changelog_d", ["tracked", "absent"])
def test_release_prep_stages_the_whole_bump(tmp_path: Path, changelog_d: str):
    # Towncrier removes each fragment, so changelog.d can leave the index.
    # A git add pathspec that matches nothing makes git add stage nothing.
    text = (ROOT / "scripts" / "release-prep.sh").read_text(encoding="utf-8")
    staging = re.search(
        r'(?ms)^echo "==> stage release files"$.*?(?=^echo "Ready\.)', text
    )
    assert staging is not None
    repo = tmp_path / "repo"
    subprocess.run(
        ["git", "clone", "--quiet", "--depth", "1", f"file://{ROOT}", str(repo)],
        check=True,
        capture_output=True,
    )
    folder = repo / "changelog.d"
    _git_out(repo, "rm", "-r", "--quiet", "--ignore-unmatch", "changelog.d")
    folder.mkdir(exist_ok=True)
    fragment = folder / "+staging.misc.md"
    fragment.write_text("A fragment that the bump releases.\n", encoding="utf-8")
    if changelog_d == "tracked":
        (folder / ".gitkeep").write_text("", encoding="utf-8")
    _git_out(repo, "add", "changelog.d")
    _git_out(
        repo,
        "-c",
        "user.name=release-prep test",
        "-c",
        "user.email=release-prep@example.invalid",
        "commit",
        "--quiet",
        "--no-verify",
        "--no-gpg-sign",
        "-m",
        "changelog.d fixture",
    )
    old = (repo / "VERSION").read_text(encoding="utf-8").strip()
    major, minor, patch = old.split(".")
    new = f"{major}.{minor}.{int(patch) + 1}"
    bump = subprocess.run(
        ["bash", "scripts/bump-version.sh", new],
        cwd=repo,
        capture_output=True,
        text=True,
        check=False,
    )
    assert bump.returncode == 0, bump.stderr + bump.stdout
    heading = re.search(
        rf"(?m)^## v{re.escape(new)} - (\S+)$",
        (repo / "CHANGELOG.md").read_text(encoding="utf-8"),
    )
    assert heading is not None
    for rel in named_release_dates():
        assert f'"{heading.group(1)}"' in (repo / rel).read_text(encoding="utf-8"), rel
    expected = ["changelog.d/.gitkeep"] if changelog_d == "tracked" else []
    assert _git_out(repo, "ls-files", "changelog.d").split() == expected

    staged_run = subprocess.run(
        ["bash", "-c", "set -euo pipefail\n" + staging.group(0)],
        cwd=repo,
        capture_output=True,
        text=True,
        check=False,
    )
    assert staged_run.returncode == 0, staged_run.stderr + staged_run.stdout

    assert _git_out(repo, "diff", "--name-only") == ""
    staged = _git_out(repo, "diff", "--cached", "--name-only").split()
    for rel in ("VERSION", "README.md", "CHANGELOG.md", "changelog.d/+staging.misc.md"):
        assert rel in staged
    assert _git_out(repo, "ls-files", "changelog.d").split() == expected


@pytest.fixture
def dated_copy(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    for rel in ("VERSION", "CHANGELOG.md", *named_release_dates()):
        (tmp_path / rel).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(ROOT / rel, tmp_path / rel)
    monkeypatch.setattr(version_sot, "ROOT", tmp_path)
    monkeypatch.setattr(version_sot, "VERSION_PATH", tmp_path / "VERSION")
    return tmp_path


def _date_the_heading(copy: Path, date: str) -> None:
    changelog = copy / "CHANGELOG.md"
    text = changelog.read_text(encoding="utf-8")
    heading = f"## v{read_version()} - "
    assert text.count(heading) == 1
    changelog.write_text(
        re.sub(rf"(?m)^{re.escape(heading)}.*$", heading + date, text),
        encoding="utf-8",
    )


def test_release_dates_follow_the_changelog_heading(dated_copy: Path):
    before = {rel: (dated_copy / rel).read_bytes() for rel in named_release_dates()}
    assert len(before) == 5
    assert release_date_errors() == []
    write_release_dates()
    assert {rel: (dated_copy / rel).read_bytes() for rel in before} == before

    _date_the_heading(dated_copy, "2031-02-03")
    assert len(release_date_errors()) == 5
    write_release_dates()
    assert release_date() == "2031-02-03"
    assert set(named_release_dates().values()) == {"2031-02-03"}
    assert release_date_errors() == []


@pytest.mark.parametrize("rel", sorted(named_release_dates()))
def test_one_differing_release_date_is_an_error(dated_copy: Path, rel: str):
    path = dated_copy / rel
    text = path.read_text(encoding="utf-8")
    path.write_text(text.replace(release_date(), "2031-02-03"), encoding="utf-8")
    errors = release_date_errors()
    assert len(errors) == 1
    assert errors[0].startswith(f"{rel} has the release date 2031-02-03")


@pytest.mark.parametrize("date", ["2031-02-30", "2031-2-3", "unreleased"])
def test_a_heading_without_a_date_is_refused(dated_copy: Path, date: str):
    _date_the_heading(dated_copy, date)
    with pytest.raises(SystemExit, match="expected YYYY-MM-DD"):
        write_release_dates()


def test_accept_version_rejects_an_archive_suffix():
    try:
        accept_version("8.8.8-rc1.tar.gz")
    except SystemExit as exc:
        assert "8.8.8-rc1.tar.gz" in str(exc)
    else:
        raise AssertionError("archive suffix was accepted")
    accept_version("8.8.8-rc1")


def test_render_wrap_matches_the_wrap_file():
    wrap = ROOT / "packaging" / "wrapdb" / "readcon-core.wrap"
    assert render_wrap() == wrap.read_text(encoding="utf-8")


def test_render_wrap_refuses_an_unrecorded_digest():
    wrap = ROOT / "packaging" / "wrapdb" / "readcon-core.wrap"
    original = wrap.read_text(encoding="utf-8")
    stale, count = re.subn(
        r"(?m)^source_hash\s*=\s*\S+",
        "source_hash = unrecorded",
        original,
        count=1,
    )
    assert count == 1
    wrap.write_text(stale, encoding="utf-8")
    try:
        try:
            render_wrap()
        except SystemExit as exc:
            message = str(exc)
            assert "unrecorded" in message
            assert "record-cxx-wrap.sh" in message
        else:
            raise AssertionError("unrecorded digest was rendered")
    finally:
        wrap.write_text(original, encoding="utf-8")


def test_version_sot_tests_do_not_embed_the_package_version():
    source = Path(__file__).read_text(encoding="utf-8")
    assert read_version() not in source


def test_lockstep_gate_catches_a_mismatched_real_manifest():
    """Excluding bench/ records must not blind the gate to a package
    manifest whose declared version drifts from VERSION."""
    gate = ROOT / "scripts" / "check_version_sot.sh"
    cargo = ROOT / "Cargo.toml"
    version = read_version()
    original = cargo.read_text(encoding="utf-8")
    pin = f'version = "{version}"'
    assert pin in original
    major, minor, patch = version.split(".", 2)
    patch_num = re.match(r"\d+", patch)
    assert patch_num is not None
    other = f"{major}.{minor}.{int(patch_num.group(0)) + 1}"
    tampered = original.replace(pin, f'version = "{other}"', 1)
    assert tampered != original
    cargo.write_text(tampered, encoding="utf-8")
    try:
        result = subprocess.run(
            ["bash", str(gate)],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
    finally:
        cargo.write_text(original, encoding="utf-8")
    assert result.returncode != 0, "gate passed a mismatched Cargo.toml version"
    assert "Cargo.toml" in result.stdout + result.stderr


def test_lockstep_gate_ignores_unrelated_conda_pins():
    """A conda pin whose version digits equal VERSION is another package.

    The pin is synthetic rather than a real dependency (e.g. libintl) so
    this test does not break the next time VERSION happens to drift from
    that dependency's own version.
    """
    gate = ROOT / "scripts" / "check_version_sot.sh"
    lock = ROOT / "pixi.lock"
    original = lock.read_text(encoding="utf-8")
    version = read_version()
    lock.write_text(
        original + "\n- libfoo " + version + " h0_0\n",
        encoding="utf-8",
    )
    try:
        result = subprocess.run(
            ["bash", str(gate)],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
    finally:
        lock.write_text(original, encoding="utf-8")
    assert result.returncode == 0, result.stderr
    assert "pixi.lock" not in result.stdout + result.stderr


def test_lockstep_gate_reports_a_stray_readcon_core_entry():
    gate = ROOT / "scripts" / "check_version_sot.sh"
    lock = ROOT / "pixi.lock"
    original = lock.read_text(encoding="utf-8")
    version = read_version()
    lock.write_text(
        original + "\n- readcon-core " + version + " h0_0\n",
        encoding="utf-8",
    )
    try:
        result = subprocess.run(
            ["bash", str(gate)],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
    finally:
        lock.write_text(original, encoding="utf-8")
    assert result.returncode != 0, "gate ignored a stray readcon-core pin"
    assert "pixi.lock" in result.stdout + result.stderr


def test_lockstep_gate_reports_a_cog_commented_readcon_core_entry():
    """A cog comment between ``name`` and ``version`` (as in Cargo.toml and
    pixi.toml) must not hide a stray readcon-core entry elsewhere."""
    gate = ROOT / "scripts" / "check_version_sot.sh"
    lock = ROOT / "pixi.lock"
    original = lock.read_text(encoding="utf-8")
    version = read_version()
    # Split markers so marker_files() does not treat this test as a cog file.
    open_mark = "[" * 3
    close_mark = "]" * 3
    lock.write_text(
        original
        + '\nname = "readcon-core"\n'
        + f'# {open_mark}cog exec(open("scripts/cog_inline.py").read());'
        + f" emit(cog, 'version = \"{{v}}\"'){close_mark}\n"
        + 'version = "'
        + version
        + f'"\n# {open_mark}end{close_mark}\n',
        encoding="utf-8",
    )
    try:
        result = subprocess.run(
            ["bash", str(gate)],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
    finally:
        lock.write_text(original, encoding="utf-8")
    assert result.returncode != 0, "gate ignored a cog-commented readcon-core entry"
    assert "pixi.lock" in result.stdout + result.stderr


def test_lockstep_gate_reports_a_path_first_inline_pin():
    """``version`` need not be the first key of an inline table pin."""
    gate = ROOT / "scripts" / "check_version_sot.sh"
    lock = ROOT / "pixi.lock"
    original = lock.read_text(encoding="utf-8")
    version = read_version()
    lock.write_text(
        original + '\nreadcon-core = { path = "../..", version = "' + version + '" }\n',
        encoding="utf-8",
    )
    try:
        result = subprocess.run(
            ["bash", str(gate)],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
    finally:
        lock.write_text(original, encoding="utf-8")
    assert result.returncode != 0, "gate ignored a path-first inline pin"
    assert "pixi.lock" in result.stdout + result.stderr


def test_lockstep_gate_reports_a_dependencies_table_entry():
    """A ``[dependencies.readcon-core]`` table with ``version`` on a later
    line is still a readcon-core entry."""
    gate = ROOT / "scripts" / "check_version_sot.sh"
    lock = ROOT / "pixi.lock"
    original = lock.read_text(encoding="utf-8")
    version = read_version()
    lock.write_text(
        original
        + '\n[dev-dependencies.readcon-core]\npath = "../.."\nversion = "'
        + version
        + '"\n',
        encoding="utf-8",
    )
    try:
        result = subprocess.run(
            ["bash", str(gate)],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
    finally:
        lock.write_text(original, encoding="utf-8")
    assert result.returncode != 0, "gate ignored a dependencies.readcon-core table"
    assert "pixi.lock" in result.stdout + result.stderr


def test_lockstep_gate_reports_a_dependencies_table_after_blank_line():
    """Blank lines inside ``[dependencies.readcon-core]`` stay in the table."""
    gate = ROOT / "scripts" / "check_version_sot.sh"
    lock = ROOT / "pixi.lock"
    original = lock.read_text(encoding="utf-8")
    version = read_version()
    lock.write_text(
        original
        + '\n[dependencies.readcon-core]\npath = "../.."\n\nversion = "'
        + version
        + '"\n',
        encoding="utf-8",
    )
    try:
        result = subprocess.run(
            ["bash", str(gate)],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
    finally:
        lock.write_text(original, encoding="utf-8")
    assert result.returncode != 0, "gate missed version after blank line"
    assert "pixi.lock" in result.stdout + result.stderr


def test_lockstep_gate_does_not_backtrack_or_cross_tables():
    """A path-only ``[dependencies.readcon-core]`` table without ``version``
    must finish quickly and must not match ``version`` in a following table."""
    gate = ROOT / "scripts" / "check_version_sot.sh"
    lock = ROOT / "pixi.lock"
    original = lock.read_text(encoding="utf-8")
    version = read_version()
    lock.write_text(
        original
        + "\n[dependencies.readcon-core]\n"
        + 'path = "../../../../readcon-core"\n'
        + "default-features = false\n"
        + "  [dependencies.other]\n"
        + 'version = "'
        + version
        + '"\n',
        encoding="utf-8",
    )
    try:
        result = subprocess.run(
            ["bash", str(gate)],
            cwd=ROOT,
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )
    finally:
        lock.write_text(original, encoding="utf-8")
    assert result.returncode == 0, result.stderr
    assert "pixi.lock" not in result.stdout + result.stderr


def test_marker_files_ignores_venv_work_and_scratch_cog_markers():
    """A CI virtualenv, a work tree and a scratch archive are not cog sources.

    ``marker_files`` walks the checkout, and a third-party METADATA file
    can contain a cog start marker. Those trees are not version pins.
    """
    opener = "[" * 3
    closer = "]" * 3
    body = f"{opener}cog\n{closer}\n{opener}end{closer}\n"
    planted = (
        ROOT / ".venv" / "lib" / "x" / "METADATA",
        ROOT / "work" / "METADATA",
        ROOT / "build" / "scratch" / "test-marker-files" / "Cargo.toml.orig",
    )
    for path in planted:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(body, encoding="utf-8")
    try:
        found = marker_files()
    finally:
        for path in reversed(planted):
            path.unlink(missing_ok=True)
            parent = path.parent
            while parent != ROOT:
                try:
                    parent.rmdir()
                except OSError:
                    break
                parent = parent.parent
    assert ".venv/lib/x/METADATA" not in found
    assert "work/METADATA" not in found
    assert "build/scratch/test-marker-files/Cargo.toml.orig" not in found
    assert "pyproject.toml" in found


def test_recorded_result_version_must_match_its_source_commit():
    gate = ROOT / "scripts" / "check_version_sot.sh"
    record = ROOT / "bench" / "h2h" / "versions.json"
    original = record.read_text(encoding="utf-8")
    payload = json.loads(original)
    measured = payload["readcon"]
    assert re.fullmatch(r"\d+\.\d+\.\d+", measured)
    payload["readcon"] = "9.9.9"
    record.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
    try:
        result = subprocess.run(
            ["bash", str(gate)],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
    finally:
        record.write_text(original, encoding="utf-8")
    assert result.returncode != 0, "gate passed an invented measured version"
    output = result.stdout + result.stderr
    assert "bench/h2h/versions.json" in output
    assert "9.9.9" in output


def test_vendor_archive_and_malformed_prerelease_tokens_are_rejected():
    for bad_ver in ("8.8.8-vendor.tar.gz", "8.8.8-rc1.", "8.8.8-rc..1"):
        try:
            accept_version(bad_ver)
        except SystemExit:
            pass
        else:
            raise AssertionError(f"accepted malformed version {bad_ver}")
    assert version_tokens("readcon-core-cxx-8.8.8-vendor.tar.gz") == ["8.8.8"]
    assert version_tokens("readcon-core-cxx-8.8.8-rc1.tar.gz") == ["8.8.8-rc1"]


def test_lockstep_gate_catches_rc_suffix_drift():
    gate = ROOT / "scripts" / "check_version_sot.sh"
    readme = ROOT / "README.md"
    version = read_version()
    original = readme.read_text(encoding="utf-8")
    tampered = original.replace(version, f"{version}-rc1", 1)
    assert tampered != original
    readme.write_text(tampered, encoding="utf-8")
    try:
        result = subprocess.run(
            ["bash", str(gate)],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
    finally:
        readme.write_text(original, encoding="utf-8")
    assert result.returncode != 0, "gate passed README.md with -rc1 suffix drift"
    assert "README.md" in result.stdout + result.stderr


def test_version_pin_report_rejects_mismatched_wrap_url():
    wrap = ROOT / "packaging" / "wrapdb" / "readcon-core.wrap"
    version = read_version()
    original = wrap.read_text(encoding="utf-8")
    tampered = re.sub(
        r"(?m)^source_url\s*=.*$",
        f"source_url = https://example.invalid/v{version}/readcon-core-cxx-{version}.tar.gz",
        original,
    )
    assert tampered != original
    wrap.write_text(tampered, encoding="utf-8")
    try:
        _ok, bad = version_pin_report(version)
    finally:
        wrap.write_text(original, encoding="utf-8")
    assert any("source_url" in item for item in bad), bad
