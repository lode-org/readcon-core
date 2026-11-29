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


def _commit(path: Path, *args: str) -> None:
    _git(
        path,
        "-c",
        "user.email=cite@test.invalid",
        "-c",
        "user.name=cite test",
        "-c",
        "commit.gpgsign=false",
        *args,
    )


def _history(path: Path) -> tuple[str, str]:
    path.mkdir()
    _git(path, "init", "-q")
    note = path / "paper/cpc/data/note.txt"
    note.parent.mkdir(parents=True)
    made = []
    for word in ("base", "ahead"):
        note.write_text(word + "\n")
        _git(path, "add", "paper/cpc/data/note.txt")
        _commit(path, "commit", "-q", "-m", word)
        made.append(_git(path, "rev-parse", "HEAD"))
    return made[0], made[1]


def _cite(repo: Path, ahead: str) -> list[str]:
    note = repo / "paper/cpc/data/note.txt"
    note.parent.mkdir(parents=True, exist_ok=True)
    note.write_text(f"{ahead}\n{ahead[:12]}\n")
    _git(repo, "add", "paper/cpc/data/note.txt")
    _commit(repo, "commit", "-q", "-m", "cite")
    return [
        f"paper/cpc/data/note.txt:1: {ahead}",
        f"paper/cpc/data/note.txt:2: {ahead[:12]}",
    ]


def test_linked_worktree_reports_an_unlanded_sha(tmp_path: Path) -> None:
    module = _load()
    repo, wt = tmp_path / "repo", tmp_path / "wt"
    base, ahead = _history(repo)
    _git(repo, "worktree", "add", "-q", "--detach", str(wt), base)
    assert _cite(wt, ahead) == module.violations(wt, base)


def test_alternates_file_reports_an_unlanded_sha(tmp_path: Path, monkeypatch) -> None:
    module = _load()
    src, scan = tmp_path / "src", tmp_path / "scan"
    base, ahead = _history(src)
    _git(tmp_path, "init", "-q", str(scan))
    alt = scan / ".git/objects/info/alternates"
    alt.parent.mkdir(exist_ok=True)
    alt.write_text(f"{src / '.git/objects'}\n")
    cited = _cite(scan, ahead)
    assert module.violations(scan, base) == cited
    alt.unlink()
    monkeypatch.setenv("GIT_ALTERNATE_OBJECT_DIRECTORIES", f"{src / '.git/objects'}")
    assert module.violations(scan, base) == cited
