"""Locate the CPC paper checkout. It is not part of this repository."""

from __future__ import annotations

import os
from pathlib import Path

MISSING = (
    "READCON_PAPER_ROOT is unset. Set it to a checkout of "
    "HaoZeke/readcon_paper. The CPC manuscript and its campaign "
    "scripts live in that checkout under cpc/."
)


def paper_root() -> Path:
    raw = os.environ.get("READCON_PAPER_ROOT", "").strip()
    if not raw:
        raise SystemExit(MISSING)
    root = Path(raw).expanduser().resolve()
    if not root.is_dir():
        raise SystemExit(f"READCON_PAPER_ROOT is not a directory: {root}")
    return root


def paper_cpc() -> Path:
    cpc = paper_root() / "cpc"
    if not cpc.is_dir():
        raise SystemExit(
            f"READCON_PAPER_ROOT has no cpc directory: {cpc}. "
            "The paper checkout keeps the manuscript under cpc/."
        )
    return cpc
