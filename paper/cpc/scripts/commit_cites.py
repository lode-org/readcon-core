#!/usr/bin/env python3
"""Report a paper citation of a commit that is not on the base.

A 7-40 hex token that ``git cat-file -t`` resolves as one commit must be
an ancestor of the base. The base is ``COMMIT_CITE_BASE``, or
``origin/develop`` when that is unset. ``git merge-base --is-ancestor``
decides. A token that does not resolve as a commit is not a citation.
"""

from __future__ import annotations

import bisect
import fnmatch
import os
import re
import subprocess
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
ROOTS = (
    "paper/cpc/src",
    "paper/cpc/data",
    "paper/cpc/logs",
    "paper/cpc/bench",
    "paper/cpc/evidence",
)
# paper/cpc/data/history/*shamap*.json is a frozen archive of a
# rewritten history. It stores pre-rewrite commits, patch-ids, blob
# ids and a lease, not citations, so this guard does not read it.
SHAMAP = "paper/cpc/data/history/*shamap*.json"
TOKEN = re.compile(r"(?<![0-9A-Fa-f])([0-9A-Fa-f]{7,40})(?![0-9A-Fa-f])")
BASE_ENV = "COMMIT_CITE_BASE"


def _git(repo: Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", "-C", str(repo), *args],
        capture_output=True,
        text=True,
        check=False,
    )


def object_type(repo: Path, token: str) -> str | None:
    """The type ``git cat-file -t`` prints, or None when it does not resolve."""
    done = _git(repo, "cat-file", "-t", "--", token)
    if done.returncode != 0:
        return None
    return done.stdout.strip() or None


def on_base(repo: Path, token: str, base: str) -> bool:
    """True when ``token`` is a commit and an ancestor of ``base``."""
    if object_type(repo, token) != "commit":
        return False
    return _git(repo, "merge-base", "--is-ancestor", token, base).returncode == 0


def _index(repo: Path) -> tuple[list[str], dict[str, str]]:
    done = _git(repo, "cat-file", "--batch-check", "--batch-all-objects", "--unordered")
    rows = []
    for line in done.stdout.splitlines():
        parts = line.split()
        if len(parts) >= 2:
            rows.append((parts[0], parts[1]))
    rows.sort()
    return [sha for sha, _ in rows], dict(rows)


def _commit(shas: list[str], types: dict[str, str], token: str) -> str | None:
    """Full name when ``token`` is exactly one commit, else None."""
    token = token.lower()
    if len(token) == 40:
        return token if types.get(token) == "commit" else None
    start = bisect.bisect_left(shas, token)
    if start >= len(shas) or not shas[start].startswith(token):
        return None
    end = start + 1
    while end < len(shas) and shas[end].startswith(token):
        end += 1
    if end - start != 1 or types[shas[start]] != "commit":
        return None
    return shas[start]


def violations(repo: Path, base: str | None = None) -> list[str]:
    """Citations of commits that ``git merge-base --is-ancestor`` rejects."""
    if base is None:
        name = os.environ.get(BASE_ENV, "origin/develop")
        found = _git(repo, "rev-parse", "--verify", "--end-of-options", name)
        if found.returncode != 0:
            raise RuntimeError(found.stderr.strip() or f"no such base {name}")
        base = found.stdout.strip()
    listed = _git(repo, "ls-files", "-z", "--", *ROOTS)
    shas, types = _index(repo)
    known: dict[str, bool] = {}
    bad: list[str] = []
    for rel in listed.stdout.split("\0"):
        if not rel or fnmatch.fnmatch(rel, SHAMAP):
            continue
        path = repo / rel
        if not path.is_file():
            continue
        text = path.read_text(encoding="utf-8", errors="replace")
        for number, line in enumerate(text.splitlines(), 1):
            for match in TOKEN.finditer(line):
                sha = _commit(shas, types, match.group(1))
                if sha is None:
                    continue
                if sha not in known:
                    known[sha] = on_base(repo, sha, base)
                if not known[sha]:
                    bad.append(f"{rel}:{number}: {match.group(1).lower()}")
    return bad


def main() -> int:
    found = violations(REPO)
    if found:
        print("\n".join(found))
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
