"""A cited commit is on the base. An unknown name is not a commit."""

from __future__ import annotations

import importlib.util
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
SCRIPT = ROOT / "paper" / "cpc" / "scripts" / "commit_cites.py"


def _load():
    spec = importlib.util.spec_from_file_location("commit_cites", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _git(cwd: Path, *args: str) -> str:
    done = subprocess.run(
        ["git", "-C", str(cwd), *args],
        capture_output=True,
        text=True,
        check=False,
    )
    assert done.returncode == 0, done.stderr
    return done.stdout.strip()


def test_reachable_passes_unreachable_and_nonexistent_fail(tmp_path: Path) -> None:
    module = _load()
    repo = tmp_path / "repo"
    repo.mkdir()
    _git(repo, "init", "-q")
    _git(repo, "config", "user.email", "cite@test.invalid")
    _git(repo, "config", "user.name", "cite test")
    _git(repo, "config", "commit.gpgsign", "false")
    note = repo / "f"
    note.write_text("root\n")
    _git(repo, "add", "f")
    _git(repo, "commit", "-q", "-m", "root")
    root = _git(repo, "rev-parse", "HEAD")
    note.write_text("base\n")
    _git(repo, "add", "f")
    _git(repo, "commit", "-q", "-m", "base")
    base = _git(repo, "rev-parse", "HEAD")
    note.write_text("ahead\n")
    _git(repo, "add", "f")
    _git(repo, "commit", "-q", "-m", "ahead")
    ahead = _git(repo, "rev-parse", "HEAD")
    missing = "0123456789abcdef" * 2 + "01234567"
    assert module.on_base(repo, root, base)
    assert module.on_base(repo, base, base)
    assert not module.on_base(repo, ahead, base)
    assert not module.on_base(repo, missing, base)
    rel = "paper/cpc/data/note.txt"
    shamap = "paper/cpc/data/history/old-shamap.json"
    (repo / rel).parent.mkdir(parents=True)
    (repo / shamap).parent.mkdir(parents=True)
    (repo / rel).write_text(missing + "\n" + root + "\n")
    (repo / shamap).write_text(ahead + "\n")
    _git(repo, "add", rel, shamap)
    assert module.violations(repo, base) == []
    (repo / rel).write_text(ahead + "\n")
    assert module.violations(repo, base) == [f"{rel}:1: {ahead}"]


def test_tracked_paper_files_cite_only_ancestors() -> None:
    module = _load()
    assert module.violations(ROOT) == []
