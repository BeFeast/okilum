#!/usr/bin/env python3
"""Synthetic vaults for #3563 click→paint measurements (isolated, public-safe)."""
from __future__ import annotations

import json
from pathlib import Path

AREAS_TARGET = "Areas/Beta/Deep/nested/target.md"
AREAS_HEADING = "# Areas fixture target"


def write_tiny(vault: Path, note_bytes: bytes, note_name: str) -> str:
    vault.mkdir(parents=True, exist_ok=True)
    (vault / note_name).write_bytes(note_bytes)
    return note_name


def write_areas(vault: Path) -> tuple[str, str]:
    """Many-folder tree with saved expansions; returns vault-relative note path and OCR needle."""
    vault.mkdir(parents=True, exist_ok=True)
    tops = ("Alpha", "Beta", "Gamma", "Delta", "Epsilon", "Zeta", "Eta", "Theta")
    for top in tops:
        for mid in range(5):
            branch = vault / "Areas" / top / f"stream-{mid}"
            branch.mkdir(parents=True, exist_ok=True)
            for leaf in range(3):
                path = branch / f"note-{leaf}.md"
                path.write_text(f"# {top} {mid}.{leaf}\n\nPlaceholder for tree sync cost.\n", encoding="utf-8")
    deep = vault / Path(AREAS_TARGET).parent
    deep.mkdir(parents=True, exist_ok=True)
    (vault / AREAS_TARGET).write_text(
        f"{AREAS_HEADING}\n\nThe river carried the morning light past the old stone bridge.\n",
        encoding="utf-8",
    )
    return AREAS_TARGET, AREAS_HEADING.lstrip("# ").strip()


def reader_ui(vault: Path, note: str, *, areas: bool, source_mode: bool) -> dict:
    layout: dict = {
        "note": note,
        "source": source_mode,
        "live_preview": False,
        "workspace_view": {"files": {"sidebar_tab": "areas"}} if areas else {"files": {"sidebar_tab": None}},
    }
    if areas:
        layout["folders"] = ["Areas", "Areas/Beta", "Areas/Beta/Deep", "Areas/Beta/Deep/nested"]
        layout["tree_cursor"] = "Areas/Beta/Deep/nested"
    state = {
        "version": 1,
        "appearance": "light",
        "last_layout": layout,
        "vaults": {str(vault): layout},
    }
    return state


def write_reader_ui(state_dir: Path, vault: Path, note: str, *, areas: bool, source_mode: bool) -> None:
    state_dir.mkdir(parents=True, exist_ok=True)
    ui = reader_ui(vault, note, areas=areas, source_mode=source_mode)
    (state_dir / "reader-ui.json").write_text(json.dumps(ui), encoding="utf-8")