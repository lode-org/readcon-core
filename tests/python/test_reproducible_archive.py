"""SOURCE_DATE_EPOCH lookup and byte-stable tarballs.

The clib backfill packs a tag checkout from scripts that live on the
workflow ref. The tag may have no pin, and a manylinux mount is owned by
another user. macOS tar is bsdtar and rejects GNU --sort=name.
"""

from __future__ import annotations

import gzip
import hashlib
import inspect
import os
import re
import shutil
import stat
import subprocess
import tarfile
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
EPOCH_SCRIPT = ROOT / "scripts" / "source-date-epoch.sh"
PIN_SCRIPT = ROOT / "scripts" / "accept-cxx-wrap-pin.sh"
TAR_SCRIPT = ROOT / "scripts" / "reproducible-tar.sh"
PIN = (
    (ROOT / "packaging" / "wrapdb" / "source-date-epoch")
    .read_text(encoding="utf-8")
    .strip()
)
VERSION = (ROOT / "VERSION").read_text(encoding="utf-8").strip()


def _run(
    script: Path, args: list[str], env: dict[str, str]
) -> subprocess.CompletedProcess[str]:
    merged = os.environ.copy()
    merged.pop("SOURCE_DATE_EPOCH", None)
    merged.update(env)
    return subprocess.run(
        ["bash", str(script), *args],
        cwd=ROOT,
        env=merged,
        text=True,
        capture_output=True,
        check=False,
    )


def _git(repo: Path, *args: str, env: dict[str, str] | None = None) -> None:
    merged = os.environ.copy()
    if env:
        merged.update(env)
    subprocess.run(
        ["git", "-C", str(repo), *args],
        cwd=repo,
        env=merged,
        check=True,
        capture_output=True,
        text=True,
    )


class SourceDateEpochTest(unittest.TestCase):
    def test_tree_pin_beats_the_packager_pin(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "tree"
            root.mkdir()
            (root / "VERSION").write_text(VERSION + "\n", encoding="utf-8")
            pin = root / "packaging" / "wrapdb"
            pin.mkdir(parents=True)
            (pin / "source-date-epoch").write_text("222\n", encoding="utf-8")
            done = _run(EPOCH_SCRIPT, [str(root)], {"HOME": tmp})
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(done.stdout.strip(), "222")

    def test_packager_pin_when_the_tag_has_none(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "tag"
            root.mkdir()
            (root / "VERSION").write_text(VERSION + "\n", encoding="utf-8")
            bindir = Path(tmp) / "bin"
            bindir.mkdir()
            git = bindir / "git"
            git.write_text(
                "#!/bin/sh\necho git-called >&2\nexit 99\n", encoding="utf-8"
            )
            git.chmod(git.stat().st_mode | stat.S_IEXEC)
            done = _run(
                EPOCH_SCRIPT,
                [str(root)],
                {"HOME": tmp, "PATH": f"{bindir}{os.pathsep}{os.environ['PATH']}"},
            )
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(done.stdout.strip(), PIN)
        self.assertNotIn("git-called", done.stderr)

    def test_packager_pin_is_not_used_for_another_version(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "old"
            root.mkdir()
            (root / "VERSION").write_text("9.9.9\n", encoding="utf-8")
            _git(root, "init", "-b", "main")
            _git(root, "add", "VERSION")
            commit_env = {
                "GIT_AUTHOR_NAME": "Test",
                "GIT_AUTHOR_EMAIL": "test@example.com",
                "GIT_COMMITTER_NAME": "Test",
                "GIT_COMMITTER_EMAIL": "test@example.com",
                "GIT_AUTHOR_DATE": "2020-01-02T03:04:05-0600",
                "GIT_COMMITTER_DATE": "2020-01-02T03:04:05-0600",
            }
            _git(root, "commit", "-m", "pin me", env=commit_env)
            expected = subprocess.run(
                ["git", "-C", str(root), "log", "-1", "--format=%ct"],
                check=True,
                capture_output=True,
                text=True,
            ).stdout.strip()
            done = _run(EPOCH_SCRIPT, [str(root)], {"HOME": tmp})
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(done.stdout.strip(), expected)
        self.assertNotEqual(done.stdout.strip(), PIN)

    def test_fresh_ignores_the_pin(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "fresh"
            root.mkdir()
            (root / "VERSION").write_text("1.2.3\n", encoding="utf-8")
            pin = root / "packaging" / "wrapdb"
            pin.mkdir(parents=True)
            (pin / "source-date-epoch").write_text("222\n", encoding="utf-8")
            _git(root, "init", "-b", "main")
            _git(root, "add", ".")
            commit_env = {
                "GIT_AUTHOR_NAME": "Test",
                "GIT_AUTHOR_EMAIL": "test@example.com",
                "GIT_COMMITTER_NAME": "Test",
                "GIT_COMMITTER_EMAIL": "test@example.com",
                "GIT_AUTHOR_DATE": "2020-01-02T03:04:05-0600",
                "GIT_COMMITTER_DATE": "2020-01-02T03:04:05-0600",
            }
            _git(root, "commit", "-m", "fresh", env=commit_env)
            expected = subprocess.run(
                ["git", "-C", str(root), "log", "-1", "--format=%ct"],
                check=True,
                capture_output=True,
                text=True,
            ).stdout.strip()
            done = _run(EPOCH_SCRIPT, ["--fresh", str(root)], {"HOME": tmp})
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(done.stdout.strip(), expected)
        self.assertNotEqual(done.stdout.strip(), "222")

    def test_root_owned_checkout_without_a_pin(self) -> None:
        if shutil.which("sudo") is None:
            self.skipTest("sudo is required")
        probe = subprocess.run(["sudo", "-n", "true"], check=False)
        if probe.returncode != 0:
            self.skipTest("passwordless sudo is required")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "mounted"
            root.mkdir()
            (root / "VERSION").write_text("9.9.9\n", encoding="utf-8")
            _git(root, "init", "-b", "main")
            _git(root, "add", "VERSION")
            commit_env = {
                "GIT_AUTHOR_NAME": "Test",
                "GIT_AUTHOR_EMAIL": "test@example.com",
                "GIT_COMMITTER_NAME": "Test",
                "GIT_COMMITTER_EMAIL": "test@example.com",
                "GIT_AUTHOR_DATE": "2020-01-02T03:04:05-0600",
                "GIT_COMMITTER_DATE": "2020-01-02T03:04:05-0600",
            }
            _git(root, "commit", "-m", "mounted", env=commit_env)
            expected = subprocess.run(
                ["git", "-C", str(root), "log", "-1", "--format=%ct"],
                check=True,
                capture_output=True,
                text=True,
            ).stdout.strip()
            subprocess.run(
                ["sudo", "-n", "chown", "-R", "root:root", str(root)], check=True
            )
            subprocess.run(["sudo", "-n", "chmod", "-R", "a+rX", str(root)], check=True)
            home = Path(tmp) / "home"
            home.mkdir()
            try:
                done = _run(EPOCH_SCRIPT, [str(root)], {"HOME": str(home)})
                self.assertEqual(done.returncode, 0, done.stderr)
                self.assertEqual(done.stdout.strip(), expected)
                self.assertNotIn("dubious ownership", done.stderr)
            finally:
                subprocess.run(
                    [
                        "sudo",
                        "-n",
                        "chown",
                        "-R",
                        f"{os.getuid()}:{os.getgid()}",
                        str(root),
                    ],
                    check=False,
                )


class AcceptCxxWrapPinTest(unittest.TestCase):
    def test_tag_pin_match_does_not_consult_the_workflow_ref(self) -> None:
        built = "3" * 64
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "tag"
            _write_pin(root, "9.9.9", built)
            done = _run(PIN_SCRIPT, [built, str(root)], {})
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(done.stdout, "")

    def test_same_tree_mismatch_is_a_refusal(self) -> None:
        built = "0" * 64
        done = _run(PIN_SCRIPT, [built, str(ROOT)], {})
        self.assertNotEqual(done.returncode, 0)
        self.assertIn(f"refusing upload: built {built} != wrap pin", done.stderr)
        self.assertNotIn("workflow-ref", done.stderr)
        self.assertNotIn("workflow-ref pin matches", done.stdout)

    def test_workflow_ref_pin_when_the_versions_match(self) -> None:
        pin = _wrap_digest(ROOT)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "tag"
            _write_pin(root, VERSION, "1" * 64)
            done = _run(PIN_SCRIPT, [pin, str(root)], {})
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("workflow-ref pin matches this build", done.stdout)

    def test_workflow_ref_pin_is_not_used_for_another_version(self) -> None:
        pin = _wrap_digest(ROOT)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "old"
            _write_pin(root, "9.9.9", "1" * 64)
            done = _run(PIN_SCRIPT, [pin, str(root)], {})
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("refusing upload", done.stderr)
        self.assertNotIn("workflow-ref pin matches", done.stdout)

    def test_workflow_ref_pin_must_be_this_build(self) -> None:
        built = "2" * 64
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "tag"
            _write_pin(root, VERSION, "1" * 64)
            done = _run(PIN_SCRIPT, [built, str(root)], {})
        self.assertNotEqual(done.returncode, 0)
        self.assertIn(
            f"refusing upload: built {built} != wrap pin {'1' * 64}",
            done.stderr,
        )
        self.assertIn("workflow-ref pin", done.stderr)
        self.assertIn("does not match this build either", done.stderr)

    def test_pin_read_failures_name_the_cause(self) -> None:
        digest = "a" * 64
        other = "b" * 64
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            unrecorded = base / "unrecorded"
            _write_pin(unrecorded, "9.9.9", "unrecorded")
            mismatch = base / "mismatch"
            _write_pin(mismatch, "9.9.9", digest)
            extra = mismatch / "subprojects"
            extra.mkdir()
            (extra / "readcon-core.wrap").write_text(
                (mismatch / "packaging" / "wrapdb" / "readcon-core.wrap")
                .read_text(encoding="utf-8")
                .replace(digest, other),
                encoding="utf-8",
            )
            absent = base / "absent"
            absent.mkdir()
            (absent / "VERSION").write_text("9.9.9\n", encoding="utf-8")
            structural = base / "structural"
            _write_pin(structural, "9.9.9", digest)
            wrap = structural / "packaging" / "wrapdb" / "readcon-core.wrap"
            wrap.write_text(
                wrap.read_text(encoding="utf-8").replace(
                    "source_filename = readcon-core-cxx-9.9.9.tar.gz",
                    "source_filename = not-the-archive",
                ),
                encoding="utf-8",
            )
            cases = (
                (unrecorded, "unrecorded"),
                (mismatch, "disagree"),
                (absent, "no readcon-core wrap pin"),
                (structural, "source_filename"),
            )
            for root, expected in cases:
                with self.subTest(expected=expected):
                    done = _run(PIN_SCRIPT, [digest, str(root)], {})
                    self.assertNotEqual(done.returncode, 0, done.stdout)
                    self.assertIn(expected, done.stderr)
                    self.assertNotIn("wrap source_hash is missing", done.stderr)


def _wrap_digest(root: Path) -> str:
    text = (root / "packaging" / "wrapdb" / "readcon-core.wrap").read_text(
        encoding="utf-8"
    )
    found = re.search(r"(?m)^source_hash\s*=\s*(\S+)\s*$", text)
    if found is None:
        raise AssertionError(f"{root} wrap has no source_hash")
    return found.group(1)


def _write_pin(root: Path, version: str, digest: str) -> None:
    root.mkdir(parents=True)
    (root / "VERSION").write_text(version + "\n", encoding="utf-8")
    pin = root / "packaging" / "wrapdb"
    pin.mkdir(parents=True)
    (pin / "readcon-core.wrap").write_text(
        "\n".join(
            [
                "[wrap-file]",
                f"directory = readcon-core-cxx-{version}",
                "source_url = https://github.com/lode-org/readcon-core/releases/download/"
                f"v{version}/readcon-core-cxx-{version}.tar.gz",
                f"source_filename = readcon-core-cxx-{version}.tar.gz",
                f"source_hash = {digest}",
                "",
                "[provide]",
                "dependency_names = readcon-core",
                "",
            ]
        ),
        encoding="utf-8",
    )


def _fill(root: Path, order: str) -> None:
    root.mkdir(parents=True)
    (root / "sub").mkdir()
    files = {
        "b.txt": "1\n",
        "a.txt": "2\n",
        "sub/c.txt": "3\n",
    }
    names = list(files) if order == "forward" else list(reversed(files))
    for name in names:
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(files[name], encoding="utf-8")


def _pack(
    tree: Path, out: Path, env: dict[str, str]
) -> subprocess.CompletedProcess[str]:
    parent = tree.parent
    merged = os.environ.copy()
    merged["SOURCE_DATE_EPOCH"] = "1794454673"
    merged.update(env)
    return subprocess.run(
        [
            "bash",
            str(TAR_SCRIPT),
            str(parent),
            str(parent),
            tree.name,
            str(out),
        ],
        cwd=ROOT,
        env=merged,
        text=True,
        capture_output=True,
        check=False,
    )


def _members(path: Path) -> list[tarfile.TarInfo]:
    with tarfile.open(path, "r:gz") as archive:
        return archive.getmembers()


class ReproducibleTarTest(unittest.TestCase):
    def test_gnu_tar_is_stable_across_creation_order(self) -> None:
        self._assert_stable({})

    def test_bsdtar_is_stable_across_creation_order(self) -> None:
        bsdtar = shutil.which("bsdtar")
        if bsdtar is None:
            self.skipTest("bsdtar is required")
        with tempfile.TemporaryDirectory() as tmp:
            bindir = Path(tmp) / "bin"
            bindir.mkdir()
            os.symlink(bsdtar, bindir / "tar")
            parts = [str(bindir)]
            for part in os.environ["PATH"].split(os.pathsep):
                if (Path(part) / "gtar").exists():
                    continue
                parts.append(part)
            self._assert_stable(
                {"PATH": os.pathsep.join(parts), "REPRO_TAR_EXPECT": "bsd"}
            )

    def _assert_stable(self, env: dict[str, str]) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            first = Path(tmp) / "a" / "pkg"
            second = Path(tmp) / "b" / "pkg"
            _fill(first, "forward")
            _fill(second, "reverse")
            out_a = Path(tmp) / "a.tar.gz"
            out_b = Path(tmp) / "b.tar.gz"
            done_a = _pack(first, out_a, env)
            done_b = _pack(second, out_b, env)
            self.assertEqual(done_a.returncode, 0, done_a.stderr)
            self.assertEqual(done_b.returncode, 0, done_b.stderr)
            self.assertEqual(out_a.read_bytes(), out_b.read_bytes())
            members = _members(out_a)
            names = [item.name for item in members]
            self.assertEqual(names, sorted(names))
            expect_root = env.get("REPRO_TAR_EXPECT") == "bsd"
            for item in members:
                self.assertEqual(item.mtime, 1794454673)
                self.assertEqual(item.uid, 0)
                self.assertEqual(item.gid, 0)
                self.assertEqual(item.pax_headers, {})
                if expect_root:
                    self.assertEqual(item.uname, "root")
                    self.assertEqual(item.gname, "root")
                else:
                    self.assertEqual(item.uname, "")
                    self.assertEqual(item.gname, "")
                if item.isdir():
                    self.assertEqual(item.mode, 0o755)
                else:
                    self.assertEqual(item.mode, 0o644)
            raw = out_a.read_bytes()
            self.assertEqual(raw[3] & 0x08, 0)
            self.assertEqual(int.from_bytes(raw[4:8], "little"), 0)


class ReproducibleTarSameFileGuardTest(unittest.TestCase):
    """A trailing slash on TAR_DIR spells the packed path differently
    from OUT even though both name the same file; the guard must not
    hand that pair to mv (mv then refuses to move a file onto itself).
    """

    def test_trailing_slash_on_tar_dir_does_not_self_move(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tree = Path(tmp) / "pkg"
            _fill(tree, "forward")
            out = Path(tmp) / "pkg.tar.gz"
            done = subprocess.run(
                [
                    "bash",
                    str(TAR_SCRIPT),
                    str(tmp),
                    f"{tmp}/",
                    tree.name,
                    str(out),
                ],
                cwd=ROOT,
                env={**os.environ, "SOURCE_DATE_EPOCH": "1794454673"},
                text=True,
                capture_output=True,
                check=False,
            )
            self.assertEqual(done.returncode, 0, done.stderr)
            self.assertTrue(out.is_file())


class CxxArchiveStabilityTest(unittest.TestCase):
    def test_slim_archive_ignores_directory_and_tag(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            bare = Path(tmp) / "no-tag"
            tagged = Path(tmp) / "tagged"
            _shared_clone(bare)
            _shared_clone(tagged)
            for repo in (bare, tagged):
                subprocess.run(
                    ["git", "-C", str(repo), "tag", "-d", f"v{VERSION}"],
                    check=False,
                    capture_output=True,
                    text=True,
                )
            _git(tagged, "tag", f"v{VERSION}", "HEAD")
            bare_out = Path(tmp) / "no-tag-out"
            tagged_out = Path(tmp) / "tagged-out"
            other_dir = Path(tmp) / "other-out"
            self.assertEqual(_slim_sha(bare, bare_out), _slim_sha(tagged, tagged_out))
            self.assertEqual(
                _slim_sha(bare, other_dir),
                _slim_sha(bare, bare_out),
            )

    def test_stability_check_does_not_read_the_removed_pin_sidecar(self) -> None:
        source = inspect.getsource(self.test_slim_archive_ignores_directory_and_tag)
        self.assertNotIn("CXX_PIN", source)
        self.assertNotIn("readcon-core.sha256", source)
        self.assertNotIn("_head_is_release", source)


_FAKE_CURL = """#!/usr/bin/env python3
import os
import sys
from pathlib import Path

args = sys.argv[1:]
if "-o" not in args:
    sys.stderr.write("fake curl: missing -o\\n")
    sys.exit(2)
dest = Path(args[args.index("-o") + 1])
url = args[-1]
if os.environ.get("CXX_WRAP_CURL_MODE", "missing") == "missing":
    dest.write_bytes(b"")
    sys.stdout.write("404")
    sys.exit(0)
src = Path(os.environ["CXX_WRAP_CURL_FIXTURE"]) / url.rsplit("/", 1)[-1]
if not src.is_file():
    dest.write_bytes(b"")
    sys.stdout.write("404")
    sys.exit(0)
dest.write_bytes(src.read_bytes())
sys.stdout.write("200")
"""

_STUB_SHA = "ab" * 32


def _curl_env(tmp: Path, mode: str, fixture: Path | None = None) -> dict[str, str]:
    """Point curl at a local stand-in so the pin scripts do not use the network."""
    bindir = tmp / "bin"
    bindir.mkdir(exist_ok=True)
    curl = bindir / "curl"
    curl.write_text(_FAKE_CURL, encoding="utf-8")
    curl.chmod(0o755)
    env = {
        "PATH": f"{bindir}{os.pathsep}{os.environ['PATH']}",
        "CXX_WRAP_CURL_MODE": mode,
    }
    if fixture is not None:
        env["CXX_WRAP_CURL_FIXTURE"] = str(fixture)
    return env


def _write_fixture(directory: Path, version: str, sidecar: str | None = None) -> str:
    directory.mkdir(parents=True, exist_ok=True)
    payload = gzip.compress(b"readcon-core cxx fixture\n")
    name = f"readcon-core-cxx-{version}.tar.gz"
    (directory / name).write_bytes(payload)
    digest = hashlib.sha256(payload).hexdigest()
    text = digest if sidecar is None else sidecar
    (directory / f"{name}.sha256").write_text(text + "\n", encoding="utf-8")
    return digest


def _replace_package(repo: Path, body: str) -> None:
    script = repo / "scripts" / "package-cxx.sh"
    script.write_text(body, encoding="utf-8")
    script.chmod(script.stat().st_mode | stat.S_IEXEC)


def _stub_package(repo: Path, sha: str) -> None:
    _replace_package(
        repo,
        """#!/usr/bin/env bash
set -euo pipefail
if [[ -n "${CXX_WRAP_EPOCH_SEEN:-}" ]]; then
  printf '%s\\n' "${SOURCE_DATE_EPOCH:-}" > "$CXX_WRAP_EPOCH_SEEN"
fi
ver="$(tr -d '[:space:]' < VERSION)"
mkdir -p "$1"
printf '%s\\n' "__SHA__" > "$1/readcon-core-cxx-${ver}.tar.gz.sha256"
""".replace("__SHA__", sha),
    )


def _bomb_package(repo: Path) -> None:
    _replace_package(
        repo,
        """#!/usr/bin/env bash
if [[ -n "${CXX_WRAP_PACKAGE_MARKER:-}" ]]; then
  printf 'called\\n' > "$CXX_WRAP_PACKAGE_MARKER"
fi
exit 99
""",
    )


def _pin_text(repo: Path) -> str:
    return _wrap_digest(repo) + "\n"


def _epoch_text(repo: Path) -> str:
    return (repo / "packaging" / "wrapdb" / "source-date-epoch").read_text(
        encoding="utf-8"
    )


class CallerEpochTest(unittest.TestCase):
    def test_a_caller_epoch_does_not_move_the_recorded_pin(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo = root / "repo"
            _shared_clone(repo)
            seen = root / "epoch-seen"
            _stub_package(repo, _STUB_SHA)
            env = _curl_env(root, "missing")
            env["CXX_WRAP_EPOCH_SEEN"] = str(seen)
            first = _repo_script(repo, "record-cxx-wrap.sh", None, env)
            self.assertEqual(first.returncode, 0, first.stderr + first.stdout)
            self.assertIn("hashing the local archive", first.stderr)
            pin = _pin_text(repo)
            epoch = _epoch_text(repo)
            self.assertEqual(pin.strip(), _STUB_SHA)
            self.assertEqual(seen.read_text(encoding="utf-8").strip(), epoch.strip())
            _git(
                repo,
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--quiet",
                "--allow-empty",
                "-am",
                "record the pin",
            )
            seen.write_text("", encoding="utf-8")
            second = _repo_script(repo, "record-cxx-wrap.sh", "123", env)
            self.assertEqual(second.returncode, 0, second.stderr + second.stdout)
            self.assertEqual(_pin_text(repo), pin)
            self.assertEqual(_epoch_text(repo), epoch)
            self.assertIn(
                f"ignoring SOURCE_DATE_EPOCH=123; using the committed epoch {epoch.strip()}",
                second.stderr,
            )
            self.assertEqual(seen.read_text(encoding="utf-8").strip(), epoch.strip())
            status = subprocess.run(
                [
                    "git",
                    "-C",
                    str(repo),
                    "status",
                    "--porcelain",
                    "--untracked-files=no",
                ],
                check=True,
                capture_output=True,
                text=True,
            )
            self.assertEqual(status.stdout, "")
            seen.write_text("", encoding="utf-8")
            check = _repo_script(repo, "check_cxx_wrap_pin.sh", "123", env)
            self.assertEqual(check.returncode, 0, check.stderr + check.stdout)
            self.assertIn("matches the packaged tree", check.stdout)
            self.assertIn("is not published", check.stderr)
            self.assertEqual(seen.read_text(encoding="utf-8").strip(), epoch.strip())
            other = "cd" * 32
            wrap = repo / "packaging" / "wrapdb" / "readcon-core.wrap"
            wrap.write_text(
                wrap.read_text(encoding="utf-8").replace(_STUB_SHA, other),
                encoding="utf-8",
            )
            mismatch = _repo_script(repo, "check_cxx_wrap_pin.sh", None, env)
            self.assertEqual(mismatch.returncode, 1, mismatch.stdout)
            self.assertIn("does not match the packaged tree", mismatch.stderr)

    def test_strict_check_uses_the_published_asset(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo = root / "repo"
            _shared_clone(repo)
            version = (repo / "VERSION").read_text(encoding="utf-8").strip()
            digest = _write_fixture(root / "fixture", version)
            marker = root / "packaged"
            _bomb_package(repo)
            env = _curl_env(root, "published", root / "fixture")
            env["CXX_WRAP_PACKAGE_MARKER"] = str(marker)
            before_epoch = _epoch_text(repo)
            done = _repo_script(repo, "record-cxx-wrap.sh", "123", env)
            self.assertEqual(done.returncode, 0, done.stderr + done.stdout)
            self.assertIn(f"sha256:{digest} (published)", done.stdout)
            self.assertFalse(marker.exists())
            self.assertEqual(_pin_text(repo).strip(), digest)
            self.assertEqual(_epoch_text(repo), before_epoch)
            check = _repo_script(repo, "check_cxx_wrap_pin.sh", None, env)
            self.assertEqual(check.returncode, 0, check.stderr + check.stdout)
            self.assertIn("matches the published asset", check.stdout)
            self.assertFalse(marker.exists())
            other = "cd" * 32
            wrap = repo / "packaging" / "wrapdb" / "readcon-core.wrap"
            wrap.write_text(
                wrap.read_text(encoding="utf-8").replace(digest, other),
                encoding="utf-8",
            )
            bad = _repo_script(repo, "check_cxx_wrap_pin.sh", None, env)
            self.assertEqual(bad.returncode, 1, bad.stdout)
            self.assertIn("does not match the published asset", bad.stderr)
            self.assertFalse(marker.exists())

    def test_published_sidecar_mismatch_does_not_record_a_pin(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo = root / "repo"
            _shared_clone(repo)
            version = (repo / "VERSION").read_text(encoding="utf-8").strip()
            digest = _write_fixture(root / "fixture", version, sidecar="0" * 64)
            marker = root / "packaged"
            _bomb_package(repo)
            env = _curl_env(root, "published", root / "fixture")
            env["CXX_WRAP_PACKAGE_MARKER"] = str(marker)
            before = _pin_text(repo)
            done = _repo_script(repo, "record-cxx-wrap.sh", None, env)
            self.assertNotEqual(done.returncode, 0, done.stdout)
            self.assertIn("asset is", done.stderr)
            self.assertIn(digest, done.stderr)
            self.assertEqual(_pin_text(repo), before)
            self.assertFalse(marker.exists())

    def test_uncommitted_bump_records_and_checks_one_digest(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo = root / "repo"
            _depth1_clone(repo)
            new = _uncommitted_bump(repo)
            env = _curl_env(root, "missing")
            recorded = _repo_script(repo, "record-cxx-wrap.sh", None, env)
            checked = _repo_script(repo, "check_cxx_wrap_pin.sh", None, env)
            dist = _repo_script(repo, "check-cxx-dist.sh", None, env)
            digest = _wrap_digest(repo)
            head = subprocess.run(
                ["git", "-C", str(repo), "show", "HEAD:VERSION"],
                check=True,
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(head.stdout.strip(), new)
            self.assertEqual(
                (repo / "VERSION").read_text(encoding="utf-8").strip(), new
            )
            self.assertEqual(recorded.returncode, 0, recorded.stderr + recorded.stdout)
            self.assertEqual(checked.returncode, 0, checked.stderr + checked.stdout)
            self.assertEqual(dist.returncode, 0, dist.stderr + dist.stdout)
            self.assertRegex(digest, r"^[0-9a-f]{64}$")
            self.assertIn(f"sha256:{digest}", recorded.stdout)
            self.assertIn(
                f"cxx wrap pin {digest} matches the packaged tree", checked.stdout
            )
            self.assertIn("check-cxx-dist: ok", dist.stdout)
            self.assertNotIn("worktree must be committed", checked.stderr + dist.stderr)
            self.assertNotIn("No such file", checked.stderr + dist.stderr)

    def test_uncommitted_edit_after_recording_fails_the_check(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo = root / "repo"
            _depth1_clone(repo)
            _uncommitted_bump(repo)
            env = _curl_env(root, "missing")
            recorded = _repo_script(repo, "record-cxx-wrap.sh", None, env)
            self.assertEqual(recorded.returncode, 0, recorded.stderr + recorded.stdout)
            digest = _wrap_digest(repo)
            lib = repo / "src" / "lib.rs"
            lib.write_text(
                lib.read_text(encoding="utf-8")
                + "\n// uncommitted edit after the pin\n",
                encoding="utf-8",
            )
            checked = _repo_script(repo, "check_cxx_wrap_pin.sh", None, env)
            packaged = re.search(r"packaged: ([0-9a-f]{64})", checked.stderr)
            self.assertNotEqual(checked.returncode, 0)
            self.assertIsNotNone(packaged)
            assert packaged is not None
            self.assertNotEqual(packaged.group(1), digest)
            self.assertIn(f"recorded: {digest}", checked.stderr)
            self.assertEqual(_wrap_digest(repo), digest)
            self.assertNotIn("worktree must be committed", checked.stderr)
            self.assertNotIn("No such file", checked.stderr)


def _repo_script(
    repo: Path,
    script: str,
    epoch: str | None,
    extra_env: dict[str, str] | None = None,
    args: list[str] | None = None,
) -> subprocess.CompletedProcess[str]:
    """Run a script of the clone from its root, with SOURCE_DATE_EPOCH set to epoch or unset."""
    env = os.environ.copy()
    env["RUSTUP_TOOLCHAIN"] = "1.88.0"
    env.pop("CARGO_TARGET_DIR", None)
    env.pop("SOURCE_DATE_EPOCH", None)
    if epoch is not None:
        env["SOURCE_DATE_EPOCH"] = epoch
    if extra_env:
        env.update(extra_env)
    return subprocess.run(
        ["bash", str(repo / "scripts" / script), *(args or [])],
        cwd=repo,
        env=env,
        text=True,
        capture_output=True,
        check=False,
    )


def _depth1_clone(dest: Path) -> None:
    subprocess.run(
        ["git", "clone", "--quiet", "--depth", "1", f"file://{ROOT}", str(dest)],
        check=True,
        capture_output=True,
        text=True,
    )


def _changelog_fragments(repo: Path) -> list[Path]:
    folder = repo / "changelog.d"
    if not folder.is_dir():
        return []
    return sorted(
        path
        for path in folder.rglob("*")
        if path.is_file()
        and path.suffix in {".md", ".rst"}
        and not path.name.startswith("README")
    )


def _uncommitted_bump(repo: Path) -> str:
    count = subprocess.run(
        ["git", "-C", str(repo), "rev-list", "--count", "HEAD"],
        check=True,
        capture_output=True,
        text=True,
    )
    if count.stdout.strip() != "1":
        raise AssertionError(count.stdout)
    shutil.copy(
        ROOT / "scripts" / "check_cxx_wrap_pin.sh",
        repo / "scripts" / "check_cxx_wrap_pin.sh",
    )
    changelog = repo / "CHANGELOG.md"
    text = changelog.read_text(encoding="utf-8")
    marker = "<!-- towncrier release notes start -->\n"
    if marker not in text:
        raise AssertionError("CHANGELOG.md has no towncrier marker")
    # bump-version.sh refuses a written ## Unreleased next to changelog.d
    # fragments. Towncrier writes the heading from those fragments.
    if not _changelog_fragments(repo):
        changelog.write_text(
            text.replace(marker, marker + "\n## Unreleased\n\n", 1),
            encoding="utf-8",
        )
    old = (repo / "VERSION").read_text(encoding="utf-8").strip()
    major, minor, patch = old.split(".")
    new = f"{major}.{minor}.{int(patch) + 1}"
    bump = _repo_script(repo, "bump-version.sh", None, args=[new])
    if bump.returncode != 0:
        raise AssertionError(bump.stderr + bump.stdout)
    return new


class UncommittedBumpHelperTest(unittest.TestCase):
    def test_changelog_fragments_become_the_release_heading(self) -> None:
        note = "A fragment that the uncommitted bump releases."
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            _depth1_clone(repo)
            fragment = repo / "changelog.d" / "+bump-helper.misc.md"
            fragment.parent.mkdir(exist_ok=True)
            fragment.write_text(f"{note}\n", encoding="utf-8")
            new = _uncommitted_bump(repo)
            text = (repo / "CHANGELOG.md").read_text(encoding="utf-8")
            left = _changelog_fragments(repo)
        self.assertRegex(text, rf"(?m)^## v{re.escape(new)} - ")
        self.assertIn(note, text)
        self.assertNotIn("## Unreleased", text)
        self.assertEqual(left, [])

    def test_without_fragments_the_written_unreleased_is_retitled(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            _depth1_clone(repo)
            for fragment in _changelog_fragments(repo):
                fragment.unlink()
            new = _uncommitted_bump(repo)
            text = (repo / "CHANGELOG.md").read_text(encoding="utf-8")
        self.assertRegex(text, rf"(?m)^## v{re.escape(new)} - \d{{4}}-\d{{2}}-\d{{2}}$")
        self.assertNotIn("## Unreleased", text)


# The commit that recorded the previous pin, and that pin. Its archive still carried paper/ and the other
# trees that the include list of Cargo.toml now leaves out.
BASE_PIN_COMMIT = "5b6edc092aeddbfb8edf228b6774bcdcbc4718e1"
BASE_PIN_SHA = "16b5bf09b1c47c09375bf7704c706399b0c7c721b3228bd285f0fc423477e7f2"
# The file edited on purpose since that pin, the manifest, and the copy of it cargo keeps.
EDITED = ("Cargo.toml", "Cargo.toml.orig")
# Library sources, the inputs build.rs reads, and the cxx wrap surface that package-cxx.sh lays over the crate.
LIBRARY_FILES = {
    "Cargo.lock",
    "build.rs",
    "VERSION",
    "LICENSE",
    "grammar/readcon.pest",
    "support/metatensor_install.rs",
    "support/chemfiles_link.rs",
    "schema/ReadCon.capnp",
    "CMakeLists.txt",
    "meson.build",
    "meson_options.txt",
    "README.md",
    "README.cxx.md",
    "scripts/meson_cargo_build.py",
    "examples/c_api_sample.c",
    "examples/cpp_api_sample.cpp",
    "examples/cpp_v31_units_roundtrip.cpp",
    "examples/frame_builder_consume.c",
    "examples/meson.build",
    "resources/test/tiny_multi_cuh2.con",
}
LIBRARY_TREES = ("src/", "include/", "cmake/", "third_party/metatensor-sys/")


def _meson_inputs() -> set[str]:
    """The wrap needs every case in the corpus and exactly its valid goldens."""
    root = "resources/conformance"
    manifest = f"{root}/manifest.toml"
    cases = tomllib.loads((ROOT / manifest).read_text(encoding="utf-8"))
    return {
        manifest,
        *(f"{root}/{case['path']}" for case in cases["valid"] + cases["invalid"]),
        *(f"{root}/golden/{case['id']}.json" for case in cases["valid"]),
        "bench/fidelity/fixtures/neb_band_3.con",
        "bench/h2h/fixtures/small-1.extxyz",
        "bench/h2h/fixtures/small-n.extxyz",
        "docs/orgmode/spec.org",
        "resources/examples/cuh2_band.con",
        "resources/test/cuh2.con",
        "resources/test/near_flat_slab.con",
        "resources/test/sulfolene.con",
        "resources/test/tiny_cuh2.con",
        "resources/test/tiny_cuh2.convel",
        "resources/test/tiny_cuh2_charges_spins_magmoms.con",
        "resources/test/tiny_cuh2_displacements.con",
        "resources/test/tiny_cuh2_forces.con",
        "resources/test/tiny_cuh2_spreads.con",
        "resources/test/tiny_cuh2_strict_invalid.con",
        "resources/test/tiny_cuh2_vel_forces.con",
        "resources/test/tiny_multi_cuh2.convel",
        "resources/test/v30_fs_label.convel",
        "scripts/check_shared_library_identity.py",
        "tests/c/test_cell_finite.cpp",
        "tests/c/test_conformance_goldens.c",
        "tests/c/test_cpp_positions.cpp",
        "tests/c/test_positions.c",
        "tests/c/test_trajectory.c",
        "tests/corpus31/make_corpus31.py",
        "tests/corpus31/manifest.toml",
        "tests/fixtures/minor_token_probes.json",
        "tests/fixtures/version_field_forms.json",
    }


class CxxArchiveAgainstBasePinTest(unittest.TestCase):
    def test_every_change_from_the_base_pin_archive_is_the_manifest_an_exclusion_or_library_source(
        self,
    ) -> None:
        from test_cargo_package_list import _tracked, allowed

        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp) / "base"
            head = Path(tmp) / "head"
            _shared_clone(base)
            _git(base, "checkout", "--quiet", "--detach", BASE_PIN_COMMIT)
            _shared_clone(head)
            for repo in (base, head):
                subprocess.run(
                    ["git", "-C", str(repo), "tag", "-d", f"v{VERSION}"],
                    check=False,
                    capture_output=True,
                    text=True,
                )
            self.assertEqual(_slim_sha(base, Path(tmp) / "base-out"), BASE_PIN_SHA)
            _slim_sha(head, Path(tmp) / "head-out")
            old = _archive_files(
                Path(tmp)
                / "base-out"
                / f"readcon-core-cxx-{_tree_version(base)}.tar.gz"
            )
            new = _archive_files(
                Path(tmp)
                / "head-out"
                / f"readcon-core-cxx-{_tree_version(head)}.tar.gz"
            )
        inputs = _meson_inputs()
        sources = {path for path in _tracked() if allowed(path)}
        helpers = {
            "tests/cmake-project/CMakeLists.txt",
            "tests/cmake-project/README.md",
            "tests/cmake-project/main.c",
            "tests/meson-wrap/main.c",
            "tests/meson-wrap/meson.build",
        }
        patch = {p for p in _tracked() if p.startswith("third_party/metatensor-sys/")}
        generated = {"Cargo.toml.orig", "README.cxx.md"}
        self.assertEqual(set(new), sources | helpers | patch | generated | inputs)
        for name in sorted(inputs | helpers):
            with self.subTest(path=name):
                self.assertEqual(new[name], (ROOT / name).read_bytes())
        changed = sorted(name for name in new if old.get(name) != new[name])
        removed = sorted(set(old) - set(new))
        library = [
            name
            for name in changed
            if name in LIBRARY_FILES or name in inputs or name.startswith(LIBRARY_TREES)
        ]
        # Only manifest, library and verified test inputs can differ from the pin.
        self.assertEqual(set(changed), {*EDITED, *library})
        self.assertEqual(
            [
                name
                for name in removed
                if allowed(name) and not name.startswith(LIBRARY_TREES)
            ],
            [],
        )


def _archive_files(path: Path) -> dict[str, bytes]:
    """Each regular file of the archive by its path below the top directory, with its bytes."""
    files = {}
    with tarfile.open(path) as archive:
        for item in archive.getmembers():
            if item.isfile():
                handle = archive.extractfile(item)
                assert handle is not None
                files[item.name.split("/", 1)[1]] = handle.read()
    return files


def _shared_clone(dest: Path) -> None:
    subprocess.run(
        ["git", "clone", "--shared", str(ROOT), str(dest)],
        check=True,
        capture_output=True,
        text=True,
    )


def _slim_sha(repo: Path, out: Path) -> str:
    out.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    env["RUSTUP_TOOLCHAIN"] = "1.88.0"
    env.pop("SOURCE_DATE_EPOCH", None)
    done = subprocess.run(
        [
            "bash",
            str(ROOT / "scripts" / "package-cxx.sh"),
            str(out),
            "--source-root",
            str(repo),
        ],
        cwd=ROOT,
        env=env,
        text=True,
        capture_output=True,
        check=False,
    )
    if done.returncode != 0:
        raise AssertionError(done.stderr or done.stdout)
    name = f"readcon-core-cxx-{_tree_version(repo)}.tar.gz.sha256"
    return (out / name).read_text(encoding="utf-8").strip()


def _tree_version(repo: Path) -> str:
    """Package version of one checkout, not the runner's working tree."""
    return (repo / "VERSION").read_text(encoding="utf-8").strip()


if __name__ == "__main__":
    raise SystemExit(unittest.main())
