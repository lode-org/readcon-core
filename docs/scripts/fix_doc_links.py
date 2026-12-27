#!/usr/bin/env python3
"""Rewrite org-exported RST into the Sphinx pages committed in docs/source.

Org 9.7 drops the blank line between list items and definition terms and
renumbers every ordered item as ``1.``. Org 9.3 and 9.6 keep an extra blank
line before two headings. Both exports run through this script (docs/export.el
and the docs pixi task). The result matches the committed pages, which Sphinx
builds with no docutils ERROR or WARNING.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2] / "docs" / "source"


def pad_grid_tables(text: str) -> str:
    """Pad org-export grid tables so every row matches the widest cells."""
    lines = text.splitlines(keepends=True)
    out: list[str] = []
    i = 0
    while i < len(lines):
        raw = lines[i]
        body = raw[:-1] if raw.endswith("\n") else raw
        if body.endswith("\r"):
            body = body[:-1]
        stripped = body.lstrip(" ")
        if stripped.startswith("+") and set(stripped) <= set("+-= "):
            block = [body]
            j = i + 1
            while j < len(lines):
                b = lines[j].rstrip("\n").rstrip("\r")
                s = b.lstrip(" ")
                if s.startswith("+") or s.startswith("|"):
                    block.append(b)
                    j += 1
                else:
                    break
            ncols = None
            widths: list[int] = []
            parsed: list[tuple[str, str, list[str]]] = []
            ok = True
            for row in block:
                s = row.lstrip(" ")
                ind = row[: len(row) - len(s)]
                sep = s[0]
                parts = s.split(sep)
                if len(parts) < 3 or parts[0] != "" or parts[-1] != "":
                    ok = False
                    break
                cells = parts[1:-1]
                if ncols is None:
                    ncols = len(cells)
                    widths = [0] * ncols
                if len(cells) != ncols:
                    ok = False
                    break
                for k, cell in enumerate(cells):
                    widths[k] = max(
                        widths[k], len(cell.rstrip()) if sep == "|" else len(cell)
                    )
                parsed.append((ind, sep, cells))
            if not ok or ncols is None:
                out.extend(row + "\n" for row in block)
            else:
                for ind, sep, cells in parsed:
                    padded = []
                    for cell, w in zip(cells, widths):
                        if sep == "+":
                            fill = "=" if set(cell) == {"="} else "-"
                            padded.append(fill * w)
                        else:
                            content = cell.rstrip()
                            padded.append(content + " " * (w - len(content)))
                    out.append(ind + sep + sep.join(padded) + sep + "\n")
            i = j
            continue
        out.append(raw)
        i += 1
    return "".join(out)


def fix_text(t: str) -> str:
    def repl(m: re.Match[str]) -> str:
        stem = Path(m.group(2)).stem
        return f":doc:`{stem}`"

    # Relative targets only: absolute URLs (https://.../foo.org) are real links.
    # Newlines and '<' stay out of both classes so a backtick in a code block
    # cannot swallow the following section up to the next .rst link.
    t = re.sub(
        r"`([^`<>\n]+)\s+<((?![a-z][a-z0-9+.-]*:)[^>\n<]+?\.(?:rst|org))>`_",
        repl,
        t,
    )
    t = re.sub(r"(\S)\./(\s|$)", r"\1.\2", t)
    return pad_grid_tables(t)


ENUM = re.compile(r"^(\s*)(\d+)\. (.*)$")
BULLET = re.compile(r"^(\s*)- (.*)$")
BAR = re.compile(r"^[=\-~^\"]{3,}$")
FIELD = re.compile(r"^    :[A-Za-z]+:")


def _indent(line: str) -> int:
    return len(line) - len(line.lstrip(" "))


def _is_bar(line: str) -> bool:
    return bool(BAR.match(line))


def _is_heading_text(lines: list[str], i: int) -> bool:
    if i < 0 or i + 1 >= len(lines):
        return False
    title = lines[i]
    under = lines[i + 1]
    if not title or title[0].isspace() or not _is_bar(under):
        return False
    return len(under) >= len(title.strip())


def _is_overline_title(lines: list[str], i: int) -> bool:
    return (
        i >= 1
        and _is_heading_text(lines, i)
        and _is_bar(lines[i - 1])
        and lines[i - 1] == lines[i + 1]
    )


def _is_directive(line: str) -> bool:
    return line.startswith(".. ")


def _is_def_term(lines: list[str], i: int) -> bool:
    line = lines[i]
    if not line or line[0].isspace() or line.startswith((".. ", "+ ", "|")):
        return False
    if BULLET.match(line) or ENUM.match(line) or _is_bar(line):
        return False
    if _is_heading_text(lines, i) or _is_overline_title(lines, i):
        return False
    nxt = lines[i + 1] if i + 1 < len(lines) else ""
    return nxt.startswith("    ")


def _body_between(lines: list[str], start: int, end: int, ind: int) -> bool:
    for j in range(start + 1, end):
        line = lines[j]
        if line == "":
            continue
        if _indent(line) <= ind:
            return False
    return True


def _repair_enums(lines: list[str]) -> list[str]:
    lines = list(lines)
    idxs = [i for i, line in enumerate(lines) if ENUM.match(line)]
    groups: list[tuple[int, list[int]]] = []
    consumed: set[int] = set()
    pos = {i: n for n, i in enumerate(idxs)}
    for i in idxs:
        if i in consumed:
            continue
        match = ENUM.match(lines[i])
        assert match is not None
        ind = len(match.group(1))
        if int(match.group(2)) != 1:
            continue
        group = [i]
        consumed.add(i)
        for j in idxs[pos[i] + 1 :]:
            match_j = ENUM.match(lines[j])
            assert match_j is not None
            ind_j = len(match_j.group(1))
            if ind_j < ind:
                break
            if ind_j != ind:
                continue
            if int(match_j.group(2)) != 1:
                break
            if not _body_between(lines, group[-1], j, ind):
                break
            group.append(j)
            consumed.add(j)
        if len(group) > 1:
            groups.append((ind, group))
    for _ind, group in sorted(groups, key=lambda item: -item[0]):
        for number, i in enumerate(group, start=1):
            match = ENUM.match(lines[i])
            assert match is not None
            old = match.group(2)
            new = str(number)
            delta = (len(new) + 2) - (len(old) + 2)
            lines[i] = f"{match.group(1)}{new}. {match.group(3)}"
            if not delta:
                continue
            nxt = (
                group[group.index(i) + 1]
                if group.index(i) + 1 < len(group)
                else len(lines)
            )
            for j in range(i + 1, nxt):
                line = lines[j]
                if line == "":
                    continue
                if _indent(line) <= len(match.group(1)):
                    break
                lines[j] = (" " * delta) + line
    return lines


def _insert_structural_blanks(lines: list[str]) -> list[str]:
    out: list[str] = []
    for i, line in enumerate(lines):
        needs_blank = False
        if BULLET.match(line) or ENUM.match(line) or _is_directive(line):
            needs_blank = bool(out) and out[-1] != ""
        elif _is_heading_text(lines, i) and not _is_overline_title(lines, i):
            needs_blank = bool(out) and out[-1] != "" and not _is_bar(out[-1])
        elif _is_def_term(lines, i):
            needs_blank = bool(out) and out[-1] != ""
        if needs_blank:
            out.append("")
        out.append(line)
    return out


def _set_blank_run(lines: list[str], heading_at: int, target: int) -> None:
    j = heading_at - 1
    while j >= 0 and lines[j] == "":
        j -= 1
    current = heading_at - 1 - j
    if current == target:
        return
    if current > target:
        del lines[j + 1 : j + 1 + (current - target)]
    else:
        lines[j + 1 : j + 1] = [""] * (target - current)


def _normalize_heading_gaps(lines: list[str]) -> list[str]:
    lines = list(lines)
    i = 0
    while i < len(lines):
        if not _is_heading_text(lines, i) or _is_overline_title(lines, i):
            i += 1
            continue
        j = i - 1
        while j >= 0 and lines[j] == "":
            j -= 1
        prev = lines[j] if j >= 0 else ""
        if (
            j >= 2
            and _is_bar(prev)
            and lines[j] == lines[j - 2]
            and lines[j - 1]
            and not lines[j - 1][0].isspace()
        ):
            target = 3
        elif FIELD.match(prev):
            target = 2
        else:
            target = 1
        before = i
        _set_blank_run(lines, i, target)
        i += 1 + (target - (before - 1 - j))
    return lines


def normalize_org_rst(text: str) -> str:
    lines = text.splitlines()
    lines = _repair_enums(lines)
    lines = _insert_structural_blanks(lines)
    lines = _normalize_heading_gaps(lines)
    body = "\n".join(lines)
    return body + ("\n" if text.endswith("\n") else "")


def main() -> int:
    org_pages = {path.stem for path in (ROOT.parent / "orgmode").glob("*.org")}
    n = 0
    for path in ROOT.rglob("*.rst"):
        orig = path.read_text(encoding="utf-8")
        new = fix_text(orig)
        if path.parent == ROOT and path.stem in org_pages:
            new = normalize_org_rst(new)
        if new != orig:
            path.write_text(new, encoding="utf-8")
            n += 1
            print(f"fixed {path.relative_to(ROOT.parent.parent)}")
    print(f"fix_doc_links: {n} files")
    return 0


if __name__ == "__main__":
    sys.exit(main())
