"""Shared helpers for macOS Okilum smoke runs.

Pure Python 3.9+ stdlib so the same logic runs on macOS system Python and Linux
orchestration hosts, and is fully unit-testable without a GUI.
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import signal
import struct
import subprocess
import time
import unicodedata
from datetime import datetime
from pathlib import Path
from typing import Any, Dict, Iterable, List, Optional, Sequence, Tuple


OCR_ATTEMPT_TIMEOUTS = (30, 15)
OCR_RETRY_MAX_EDGE = 2560


def png_dimensions(path: Path) -> Tuple[Optional[int], Optional[int]]:
    try:
        with path.open("rb") as image:
            header = image.read(24)
    except OSError:
        return None, None
    if len(header) != 24 or not header.startswith(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR"):
        return None, None
    return struct.unpack(">II", header[16:24])


def run_vision_ocr(
    helper: Path,
    image_path: Path,
    *,
    attempts: Optional[List[Dict[str, Any]]] = None,
    crop: Optional[Tuple[float, float, float, float]] = None,
) -> Optional[List[Dict[str, Any]]]:
    """Read OCR, raising TimeoutExpired if a timed-out attempt never recovers."""
    cmd = [str(helper), "--ocr", str(image_path)]
    if crop is not None:
        cmd.extend(["--crop", ",".join(f"{value:.4f}" for value in crop)])
    width, height = png_dimensions(image_path)
    last_timeout = None
    for attempt, timeout in enumerate(OCR_ATTEMPT_TIMEOUTS, 1):
        max_edge = (
            OCR_RETRY_MAX_EDGE if attempt > 1 and max(width or 0, height or 0) > OCR_RETRY_MAX_EDGE
            else None
        )
        attempt_cmd = cmd + (["--max-edge", str(max_edge)] if max_edge else [])
        started = time.monotonic()
        data = None
        with subprocess.Popen(
            attempt_cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, encoding="utf-8", errors="replace", start_new_session=True,
        ) as proc:
            try:
                stdout, stderr = proc.communicate(timeout=timeout)
            except subprocess.TimeoutExpired as exc:
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                exit_code = proc.wait()
                stderr = (exc.stderr or b"").decode("utf-8", errors="replace")
                last_timeout = exc
                outcome = "timeout"
            else:
                exit_code = proc.returncode
                outcome = "process_error"
                if exit_code == 0:
                    try:
                        data = json.loads(stdout)
                    except ValueError:
                        pass
                    outcome = "ok" if isinstance(data, list) else "invalid_output"
        if attempts is not None:
            attempts.append({
                "image": image_path.name,
                "png_width": width,
                "png_height": height,
                "crop": crop,
                "attempt": attempt,
                "max_edge": max_edge,
                "timeout_s": timeout,
                "elapsed_ms": round((time.monotonic() - started) * 1000, 1),
                "outcome": outcome,
                "exit_code": exit_code,
                "stderr": stderr[:4096],
            })
        if isinstance(data, list):
            return data
        if outcome == "process_error" and exit_code in (1, 2):
            break
    if last_timeout is not None:
        raise last_timeout
    return None


def parse_build_info(stdout: str) -> Dict[str, str]:
    """Parse `okilum --build-info` key: value lines."""
    info: Dict[str, str] = {}
    for raw in stdout.splitlines():
        line = raw.strip()
        if not line or ":" not in line:
            continue
        key, value = line.split(":", 1)
        key = key.strip().lower().replace(" ", "_")
        value = value.strip()
        if key:
            info[key] = value
    return info


def parse_diagnostic_tail(lines: Iterable[str], *, fallback_to_reader: bool = True) -> Dict[str, Any]:
    """Extract startup timing metrics for the newest launch UUID in diagnostic JSONL.

    Reuses Okilum's native `reader-diagnostic.log` trace instrumentation:
    - `process_start`
    - `ui_scale` (`details.reason == "first_frame"`)
    - `reader_first_paint`
    - `document_first_paint`
    - `inventory_first_paint`
    - startup phases (`startup_history_and_root_validation`, `startup_snapshot_load`,
      `primary_source_and_render`, `first_worker_ready`, etc.)
    """
    events: List[Dict[str, Any]] = []
    for raw in lines:
        line = raw.strip()
        if not line or not line.startswith("{"):
            continue
        try:
            obj = json.loads(line)
        except ValueError:
            continue
        if isinstance(obj, dict) and obj.get("launch"):
            events.append(obj)

    if not events:
        return {
            "launch_id": None,
            "first_frame_ms": None,
            "reader_first_paint_ms": None,
            "document_first_paint_ms": None,
            "inventory_first_paint_ms": None,
            "note_visible_ms": None,
            "phases": {},
            "event_count": 0,
        }

    # Pick the newest launch that has a process_start, or fallback to the last event's launch.
    launch_id: Optional[str] = None
    for ev in reversed(events):
        if ev.get("phase") == "process_start":
            launch_id = str(ev["launch"])
            break
    if not launch_id:
        launch_id = str(events[-1]["launch"])

    launch_events = [ev for ev in events if str(ev.get("launch")) == launch_id]
    first_frame_ms: Optional[float] = None
    reader_first_paint_ms: Optional[float] = None
    document_first_paint_ms: Optional[float] = None
    inventory_first_paint_ms: Optional[float] = None
    phases: Dict[str, float] = {}

    for ev in launch_events:
        phase = str(ev.get("phase") or "")
        elapsed = ev.get("elapsed_ms")
        elapsed_f = float(elapsed) if isinstance(elapsed, (int, float)) else None
        details = ev.get("details") if isinstance(ev.get("details"), dict) else {}

        if phase == "ui_scale" and details.get("reason") == "first_frame" and elapsed_f is not None:
            if first_frame_ms is None:
                first_frame_ms = round(elapsed_f, 2)
        elif phase == "reader_first_paint" and elapsed_f is not None:
            if reader_first_paint_ms is None:
                reader_first_paint_ms = round(elapsed_f, 2)
        elif phase == "document_first_paint" and elapsed_f is not None:
            if document_first_paint_ms is None:
                document_first_paint_ms = round(elapsed_f, 2)
        elif phase == "inventory_first_paint" and elapsed_f is not None:
            if inventory_first_paint_ms is None:
                inventory_first_paint_ms = round(elapsed_f, 2)

        if phase and elapsed_f is not None and phase not in phases:
            phases[phase] = round(elapsed_f, 2)

    if first_frame_ms is None and fallback_to_reader:
        first_frame_ms = reader_first_paint_ms

    note_visible_ms = document_first_paint_ms
    if note_visible_ms is None:
        note_visible_ms = inventory_first_paint_ms

    return {
        "launch_id": launch_id,
        "first_frame_ms": first_frame_ms,
        "reader_first_paint_ms": reader_first_paint_ms,
        "document_first_paint_ms": document_first_paint_ms,
        "inventory_first_paint_ms": inventory_first_paint_ms,
        "note_visible_ms": note_visible_ms,
        "phases": phases,
        "event_count": len(launch_events),
    }


_DRAFT_HEADING_RE = re.compile(
    r"^\s*(?:[•·›>»⌄▾▸v\-*+]+\s*)?(open\s*/\s*drafts|drafts)\b",
    re.IGNORECASE,
)
_NEXT_SECTION_RE = re.compile(
    r"^\s*(?:[•·›>»⌄▾▸v=]+\s*)?(?:vault\s*index\b.*|feed\s*[•·].*|(?:recent|pinned|folders|files|tags|backlinks|outline|tree|now|inbox|projects)(?:\s*(?:\(\d+\)|\d+))?)\s*$",
    re.IGNORECASE,
)
_AGE_ONLY_RE = re.compile(
    r"^\s*(now|just now|\d+\s*[smhdw]|yesterday|today|\d{1,2}:\d{2})(?:\s*[x×])?\s*$",
    re.IGNORECASE,
)
_RAW_MARKDOWN_FENCE_RE = re.compile(r"^[\s`~*_#>\-\[\]()|:.,!?\"'\\/+]+$")


def is_unreadable_draft_title(title: str) -> bool:
    """Return True if a draft title is empty, raw Markdown punctuation, or backticks only.

    Accepts any readable human title (Latin, Cyrillic, Hebrew, digits, 'Untitled', etc.).
    Rejects strings like '``', '```', '#', '---', '**', or empty strings.
    """
    cleaned = title.strip()
    if not cleaned:
        return True
    if _RAW_MARKDOWN_FENCE_RE.match(cleaned):
        return True
    has_word_char = any(
        unicodedata.category(ch)[0] in ("L", "N") for ch in cleaned
    )
    return not has_word_char


def _extract_line_text(item: Any) -> str:
    if isinstance(item, dict):
        return str(item.get("text") or "").strip()
    return str(item or "").strip()


def validate_drafts_ocr(
    ocr_lines: Sequence[Any],
    *,
    expected_drafts_min: int = 0,
    stop_labels: Sequence[str] = (),
) -> Dict[str, Any]:
    """Validate the 'Open / Drafts' section in Tree sidebar OCR output.

    Rules:
    - If `expected_drafts_min > 0`, the 'Open / Drafts' heading and at least one
      draft entry MUST be visible (drafts must still be listed, never removed).
    - Every entry under 'Open / Drafts' must have a readable title: FAIL if any
      title is only punctuation/backticks (e.g. '``').
    """
    texts = [_extract_line_text(item) for item in ocr_lines]
    texts = [t for t in texts if t]
    stop_lower = {s.strip().lower() for s in stop_labels if s.strip()}

    heading_idx: Optional[int] = None
    for idx, line in enumerate(texts):
        if _DRAFT_HEADING_RE.match(line):
            heading_idx = idx
            break

    if heading_idx is None:
        if expected_drafts_min > 0:
            return {
                "ok": False,
                "heading_found": False,
                "entries": [],
                "bad_entries": [],
                "reason": (
                    f"'Open / Drafts' section not visible in Tree sidebar OCR "
                    f"(expected at least {expected_drafts_min} listed draft(s))"
                ),
            }
        return {
            "ok": True,
            "heading_found": False,
            "entries": [],
            "bad_entries": [],
            "reason": "No drafts on disk and no Open / Drafts section shown",
        }

    entries: List[str] = []
    for line in texts[heading_idx + 1 :]:
        if _AGE_ONLY_RE.match(line):
            continue
        stripped = re.sub(r"^\s*[•·›>»=]+\s*", "", line).strip()
        low = stripped.lower()
        if _NEXT_SECTION_RE.match(line) or low in stop_lower:
            break
        # Strip leading dirty-dot bullet and trailing relative timestamps / close-button
        # glyphs that OCR may merge onto the same line, e.g. "• `` 2m ×" or "• Untitled 2 now X".
        title = re.sub(
            r"\s+(just now|now|\d+\s*[smhdw]|today|yesterday)(?:\s*[x×])?$",
            "",
            stripped,
            flags=re.IGNORECASE,
        ).strip()
        if not title:
            title = stripped or line
        entries.append(title)

    bad_entries = [e for e in entries if is_unreadable_draft_title(e)]

    if expected_drafts_min > 0 and not entries:
        return {
            "ok": False,
            "heading_found": True,
            "entries": entries,
            "bad_entries": bad_entries,
            "reason": (
                f"'Open / Drafts' heading found but 0 entries listed "
                f"(expected at least {expected_drafts_min})"
            ),
        }

    if bad_entries:
        return {
            "ok": False,
            "heading_found": True,
            "entries": entries,
            "bad_entries": bad_entries,
            "reason": f"Unreadable draft title(s) in Open / Drafts: {bad_entries}",
        }

    return {
        "ok": True,
        "heading_found": True,
        "entries": entries,
        "bad_entries": [],
        "reason": f"All {len(entries)} listed Open / Drafts title(s) are readable",
    }


def normalize_path(path: str) -> str:
    return path.rstrip("/").replace("\\", "/")


def find_vault_layout(reader_ui: Dict[str, Any], vault_path: str) -> Optional[Dict[str, Any]]:
    """Find the per-vault layout entry in `reader-ui.json`."""
    target = normalize_path(vault_path)
    # The app writes per-vault layouts under `vaults`; `layouts` is the legacy name.
    for field in ("vaults", "layouts"):
        layouts = reader_ui.get(field)
        if isinstance(layouts, dict):
            for key, value in layouts.items():
                if normalize_path(str(key)) == target and isinstance(value, dict):
                    return value
    last_layout = reader_ui.get("last_layout")
    if isinstance(last_layout, dict):
        return last_layout
    return None


def layout_note(reader_ui: Optional[Dict[str, Any]], vault_path: str) -> str:
    """Vault-relative note the vault's window shows, from `reader-ui.json`.

    The app rewrites this ~250 ms after every note change, unlike
    `open-windows.json`, which only changes when a window opens, closes,
    switches vault, gains focus or the app quits.
    """
    layout = find_vault_layout(reader_ui or {}, vault_path) or {}
    return str(layout.get("note") or "").lstrip("/").replace("\\", "/")


def search_opened_note(*, before_note: str, after_note: str, expected_stem: str) -> bool:
    """True when the current note changed to one whose stem is `expected_stem`.

    A note that was already open before the search proves nothing, so an
    unchanged note never counts.
    """
    if not after_note or after_note == before_note:
        return False
    return Path(after_note).stem.casefold() == expected_stem.casefold()


def restart_tree_cursor_down(layout: Optional[Dict[str, Any]], note_rel: str) -> Optional[bool]:
    """After Reveal in Tree of an index note: True when the cursor is on its folder
    (press Down to reach the note row), False when it is on the note, None while
    the recorded cursor is neither yet."""
    cursor = str((layout or {}).get("tree_cursor") or "")
    if cursor == str(Path(note_rel).parent):
        return True
    if cursor == note_rel:
        return False
    return None


def find_header_files_button(ocr_lines: Sequence[Dict[str, Any]]) -> Optional[Tuple[float, float]]:
    """Return normalized (cx, cy) of the top-left 'Files' return button if visible.

    In Okilum, the top-left header shows a standalone 'Files' button (Return to
    Files) ONLY while a Project/Dashboard view is active, to the left of 'Recent
    files'. In Files mode, that slot is a sidebar icon and only 'Recent files'
    contains the word 'files' — which must NOT be mistaken for the 'Files' button.
    """
    for item in ocr_lines:
        if not isinstance(item, dict):
            continue
        text = str(item.get("text") or "").strip()
        x = float(item.get("x", 1.0))
        y = float(item.get("y", 1.0))
        w = float(item.get("w", 0.0))
        h = float(item.get("h", 0.0))
        if y >= 0.06 or x >= 0.16:
            continue
        low = text.lower()
        # Reject "Recent files" unless a separate "Files" appears before "Recent".
        if "recent" in low:
            files_m = re.search(r"\bfiles\b", low)
            recent_m = re.search(r"\brecent\b", low)
            if not (files_m and recent_m and files_m.start() < recent_m.start()):
                continue
            return (x + min(w * 0.18, 0.03), y + h * 0.5)
        if re.search(r"\bfiles\b", low):
            return (x + w * 0.5, y + h * 0.5)
    return None


def is_project_mode_ocr(ocr_lines: Sequence[Dict[str, Any]]) -> Tuple[bool, List[str]]:
    """Detect whether the screenshot OCR indicates Project/Dashboard mode."""
    markers: List[str] = []
    if find_header_files_button(ocr_lines) is not None:
        markers.append("header:Files-button")
    joined = "\n".join(_extract_line_text(item) for item in ocr_lines).lower()
    for phrase in (
        "manager unavailable",
        "no manager thread",
        "start manager",
        "control panel",
        "return to files",
        "open in t3",
    ):
        if phrase in joined:
            markers.append(f"ocr:{phrase}")
    return bool(markers), markers


def find_sidebar_tree_tab(ocr_lines: Sequence[Dict[str, Any]]) -> Optional[Tuple[float, float]]:
    """Locate Tree in the sidebar header, including a merged 'Tree Now' OCR box."""
    for line in ocr_lines:
        x, y = float(line.get("x", 1.0)), float(line.get("y", 1.0))
        w, h = float(line.get("w", 0.0)), float(line.get("h", 0.0))
        label = _extract_line_text(line).lower()
        if x < 0.21 and 0.04 <= y < 0.10 and re.search(r"\btree\b", label):
            return (x + w * (0.25 if "now" in label else 0.5), y + h * 0.5)
    return None


def _find_sidebar_bottom_row(
    ocr_lines: Sequence[Dict[str, Any]], name: str
) -> Optional[Tuple[float, float]]:
    """Locate a row at the bottom of the sidebar by its whole label.

    Vision can read the row's icon as up to two characters before the label. A
    folder of the same name can be listed above it, so the lowest match counts.
    """
    found = None
    for line in ocr_lines:
        x, y = float(line.get("x", 1.0)), float(line.get("y", 0.0))
        w, h = float(line.get("w", 0.0)), float(line.get("h", 0.0))
        label = _extract_line_text(line).strip().lower()
        if x < 0.18 and y > 0.5 and re.fullmatch(rf"(?:\S{{1,2}}\s+)?{name}", label):
            if found is None or y + h * 0.5 > found[1]:
                found = (x + w * 0.5, y + h * 0.5)
    return found


def _unique_object(pairs: List[Tuple[str, Any]]) -> Dict[str, Any]:
    """Refuse duplicate JSON keys, as the app's descriptor parser does."""
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("duplicate JSON key")
    return result


def _refuse_constant(name: str) -> Any:
    raise ValueError(f"{name} is not JSON")


def _layout_path(value: Any) -> bool:
    """A relative vault path, by the rules of `relative` in vault_descriptor.rs."""
    return (
        isinstance(value, str)
        and not any(c in "\\:{}" or unicodedata.category(c) == "Cc" for c in value)
        and all(part not in ("", ".", "..") for part in value.split("/"))
    )


def _layout_timestamp(value: Any) -> bool:
    """An RFC 3339 time that ends in Z."""
    if not isinstance(value, str):
        return False
    match = re.fullmatch(
        r"([0-9]{4}-[0-9]{2}-[0-9]{2})[Tt]([0-9]{2}:[0-9]{2}):([0-9]{2})(?:\.[0-9]+)?Z", value
    )
    if match is None:
        return False
    date, minutes, seconds = match.groups()
    # RFC 3339 allows a leap second; datetime does not.
    seconds = "59" if seconds == "60" else seconds
    try:
        datetime.strptime(f"{date} {minutes}:{seconds}", "%Y-%m-%d %H:%M:%S")
    except ValueError:
        return False
    return True


def layout_is_valid(layout: Any) -> bool:
    """Whether the app accepts this `layout` of `.okilum/vault.json`.

    Mirrors the fields of `Layout` and `Layout::valid` in
    `crates/okilum-core/src/vault_descriptor.rs`; keep the two in step.
    `nested_roots` is not checked: the app ignores malformed entries there.
    """
    if not isinstance(layout, dict):
        return False
    version, roots, domains = (layout.get(key) for key in ("schema_version", "roots", "domains"))
    if (
        type(version) is not int
        or version != 1
        or layout.get("managed_by") != "gardener"
        or layout.get("contract") != "@Schema/layout.yaml"
        or not _layout_timestamp(layout.get("generated_at"))
        or not isinstance(roots, dict)
        or not all(
            _layout_path(roots.get(key))
            for key in ("inbox", "sources", "knowledge", "state", "log", "views")
        )
        or not all(
            isinstance(layout.get(key), (str, type(None))) for key in ("attachments", "daily_notes")
        )
        or not isinstance(domains, list)
    ):
        return False
    ids, paths = set(), set()
    for domain in domains:
        if not isinstance(domain, dict):
            return False
        ident, name, path = (domain.get(key) for key in ("id", "name", "path"))
        if (
            not isinstance(ident, str)
            or re.fullmatch(r"[a-z0-9]+(?:-[a-z0-9]+)*", ident) is None
            or not isinstance(name, str)
            or not name.strip()
            or not _layout_path(path)
            or not path.startswith(roots["state"] + "/")
            or ident in ids
            or path in paths
        ):
            return False
        ids.add(ident)
        paths.add(path)
    return True


def vault_has_areas(vault_path: Path) -> bool:
    """Whether the sidebar opens on areas: the app accepts the layout and it has domains."""
    directory = vault_path / ".okilum"
    descriptor_path = directory / "vault.json"
    # The app refuses a symlinked descriptor.
    if directory.is_symlink() or descriptor_path.is_symlink():
        return False
    try:
        descriptor = json.loads(
            descriptor_path.read_bytes().decode("utf-8"),
            object_pairs_hook=_unique_object,
            parse_constant=_refuse_constant,
        )
    except (OSError, ValueError):
        return False
    layout = descriptor.get("layout") if isinstance(descriptor, dict) else None
    return layout_is_valid(layout) and bool(layout["domains"])


def find_sidebar_all_files(ocr_lines: Sequence[Dict[str, Any]]) -> Optional[Tuple[float, float]]:
    """Locate the «All files» row under the areas of a lifecycle vault."""
    return _find_sidebar_bottom_row(ocr_lines, "all files")


def find_sidebar_areas(ocr_lines: Sequence[Dict[str, Any]]) -> Optional[Tuple[float, float]]:
    """Locate the «Areas» row under the file tree of a lifecycle vault."""
    return _find_sidebar_bottom_row(ocr_lines, "areas")


def sidebar_lines(ocr_lines: Sequence[Dict[str, Any]]) -> List[Dict[str, Any]]:
    """The OCR lines that start in the sidebar, with their positions."""
    return [
        {
            "text": _extract_line_text(line),
            "x": round(float(line.get("x", 1.0)), 3),
            "y": round(float(line.get("y", 1.0)), 3),
        }
        for line in ocr_lines
        if float(line.get("x", 1.0)) < 0.19
    ]


def sidebar_view(ocr_lines: Sequence[Dict[str, Any]]) -> str:
    """What the sidebar shows: `project`, `tree`, `areas` or `unknown`."""
    if find_header_files_button(ocr_lines) is not None:
        return "project"
    if find_sidebar_tree_tab(ocr_lines) is not None:
        return "tree"
    return "areas" if find_sidebar_all_files(ocr_lines) is not None else "unknown"


def saved_sidebar_choice(profile_dir: Path, vault_path: Path) -> Optional[Dict[str, Any]]:
    """The choice between areas and All files the app saved for the vault.

    `all_files_at` is set whenever the app handles a click on either row, so 0
    after a click means that the click never reached the row.
    """
    key = hashlib.sha256(str(vault_path).encode("utf-8")).digest()[:12].hex()
    try:
        state = json.loads((profile_dir / "sidebar" / f"{key}.json").read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    if not isinstance(state, dict):
        return None
    return {
        "all_files": bool(state.get("all_files")),
        "all_files_at": state.get("all_files_at") or 0,
    }


def normalize_sidebar_tree_label(raw: str) -> str:
    """Strip Vision OCR bullets/chevrons from a Tree sidebar row label."""
    text = raw.strip()
    text = re.sub(r"^\s*[•·›>»⌄▾▸v=\-*+]+\s*", "", text)
    text = re.split(r"\s*[›>»]\s*", text, maxsplit=1)[0]
    return text.strip().lower()


def tree_sidebar_has_vault_tops(
    ocr_lines: Sequence[Dict[str, Any]],
    vault_top_low: Iterable[str],
    *,
    max_x: float = 0.18,
) -> bool:
    """True when a left-sidebar OCR row names a vault top-level folder."""
    tops = {str(n).strip().lower() for n in vault_top_low if str(n).strip()}
    for line in ocr_lines:
        if float(line.get("x", 1.0)) >= max_x:
            continue
        token = normalize_sidebar_tree_label(_extract_line_text(line))
        if token in tops:
            return True
    return False


_SEARCH_PALETTE_TITLE_RE = re.compile(
    r"^\s*(?:search\b.*(?:notes\s+and\s+files|⌘|cmd|9k|\bk\b)|quick\s+open\b)",
    re.IGNORECASE,
)
# Vision can drop the title once text is typed; the hints around the results stay.
_SEARCH_PALETTE_BODY_RE = re.compile(
    r"search\s+notes\s+and\s+files|t3\s+unavailable\W+choose\s+a\s+t3\s+connection"
    r"|tab\s+next\s+section\W+esc\b",
    re.IGNORECASE,
)


def is_search_palette_ocr_line(raw: str) -> bool:
    """True when an OCR line is the Quick Switcher / search palette, not a note breadcrumb."""
    text = raw.strip()
    if not text:
        return False
    if _SEARCH_PALETTE_TITLE_RE.match(text):
        return True
    if _SEARCH_PALETTE_BODY_RE.search(text):
        return True
    low = text.casefold()
    if "quick open" in low:
        return True
    # Vision can split the Command glyph into two digits (Search 96K).
    if re.search(r"\bsearch\b", low) and (
        "⌘" in text or "cmd" in low or re.search(r"\bsearch\s*(?:[89]|96)k\b", low)
    ):
        return True
    return False


def quick_switcher_palette_visible(ocr_text: str) -> bool:
    """Detect the Cmd+K search palette (current UI title or legacy 'Quick Open')."""
    for line in ocr_text.splitlines():
        if is_search_palette_ocr_line(line):
            return True
    return False


def quick_switcher_query_visible(ocr_text: str, query: str) -> bool:
    """Return True when the typed search query appears anywhere in palette OCR."""
    q = query.strip().casefold()
    if not q:
        return True
    return q in ocr_text.casefold()


def note_path_in_open_windows(open_windows: Optional[Dict[str, Any]], note_rel: str) -> bool:
    exp = note_rel.lstrip("/").replace("\\", "/")
    if not isinstance(open_windows, dict):
        return False
    notes = [
        str(n).lstrip("/").replace("\\", "/") for n in (open_windows.get("notes") or [])
    ]
    return exp in notes


def ocr_confirms_note_breadcrumb(ocr_text: str, note_rel: str) -> bool:
    """True when OCR shows the vault-relative parent path as a breadcrumb (not just open-windows.json)."""
    exp = note_rel.lstrip("/").replace("\\", "/")
    parent_parts = [p for p in Path(exp).parent.parts if p and p != "."]
    stem = Path(exp).stem.casefold()
    name = Path(exp).name.casefold()
    joined = ocr_text.casefold()
    if stem and stem in joined:
        return True
    if name and name in joined:
        return True
    if not parent_parts:
        return False
    for raw_line in ocr_text.splitlines():
        line = raw_line.strip()
        if not line:
            continue
        low = line.casefold()
        if not all(part.casefold() in low for part in parent_parts):
            continue
        if re.search(r"[›>»]", line) or " > " in normalize_header_text(line):
            return True
    return False


def note_open_confirmed(
    *,
    open_windows: Optional[Dict[str, Any]],
    ocr_text: str,
    note_rel: str,
    note_marker: str,
) -> bool:
    """Confirm the target note is open via open-windows.json and/or breadcrumb OCR."""
    if note_path_in_open_windows(open_windows, note_rel):
        return True
    if ocr_confirms_note_breadcrumb(ocr_text, note_rel):
        return True
    marker = note_marker.strip()
    if marker and marker.casefold() in ocr_text.casefold():
        return True
    leaf = Path(note_rel).name
    if leaf and leaf.casefold() in ocr_text.casefold():
        return True
    return False


def search_result_open_confirmed(
    *,
    ocr_text_after: str,
    expected_stem: str,
    note_rel: str,
) -> bool:
    """Confirm a search result was opened when open-windows.json did not change.

    The palette must be closed (Enter opened a result) and the breadcrumb must name
    the expected note. Only applies when the expected note is the smoke's target note,
    whose breadcrumb path is known.
    """
    if quick_switcher_palette_visible(ocr_text_after):
        return False
    if Path(note_rel).stem.casefold() != expected_stem.casefold():
        return False
    return ocr_confirms_note_breadcrumb(ocr_text_after, note_rel)


def normalize_header_text(raw: str) -> str:
    """Normalize a note header / breadcrumb OCR line for stable equality checks (#3655).

    Strips leading navigation icon OCR artifacts (arrows, circles, bullets) and
    normalizes breadcrumb chevrons and whitespace while preserving the actual
    note title vs filename distinction (e.g. 'Hummingbird fixture body' vs
    'Hummingbird', or 'Project Index' vs '@index').
    """
    text = raw.strip()
    # Strip leading navigation button glyphs OCR sometimes reads (← → ⊕ ○ o - > { } [ ])
    text = re.sub(r"^[\s←→↔⊕⊗⊙•·\-<>|+oO0{}\[\]()]+(?=\S)", "", text)
    text = re.sub(r"\s*[›>»]\s*", " > ", text)
    text = re.sub(r"\s+", " ", text).strip()
    return text


def extract_note_header(header_ocr_lines: Sequence[Any]) -> str:
    """Extract the note header/breadcrumb line from OCR of the note header bar."""
    candidates: List[str] = []
    for item in header_ocr_lines:
        raw = _extract_line_text(item)
        if is_search_palette_ocr_line(raw):
            continue
        norm = normalize_header_text(raw)
        if norm:
            candidates.append(norm)
    if not candidates:
        return ""
    # Prefer the longest non-empty line in the header strip (the breadcrumb + title).
    return max(candidates, key=len)


def header_names_note(header_ocr_lines: Sequence[Any], note_rel: str) -> bool:
    """True when the note header strip (not an open search palette) names `note_rel`."""
    texts = [_extract_line_text(item) for item in header_ocr_lines]
    if quick_switcher_palette_visible("\n".join(texts)):
        return False
    header = extract_note_header(header_ocr_lines)
    return bool(header) and ocr_confirms_note_breadcrumb(header, note_rel)


def evaluate_restored_header(before_header: str, after_header: str) -> Dict[str, Any]:
    """Check #3655: note header after restart must equal the header before quit."""
    before_norm = normalize_header_text(before_header)
    after_norm = normalize_header_text(after_header)
    if not before_norm:
        return {
            "ok": False,
            "before_header": before_norm,
            "after_header": after_norm,
            "reason": "Pre-quit note header could not be read from OCR",
        }
    if not after_norm:
        return {
            "ok": False,
            "before_header": before_norm,
            "after_header": after_norm,
            "reason": f"Post-restart note header missing (before={before_norm!r})",
        }
    if before_norm != after_norm:
        return {
            "ok": False,
            "before_header": before_norm,
            "after_header": after_norm,
            "reason": f"Header changed after restart (#3655): before={before_norm!r} != after={after_norm!r}",
        }
    return {
        "ok": True,
        "before_header": before_norm,
        "after_header": after_norm,
        "reason": f"Note header preserved across restart ({after_norm!r})",
    }


def evaluate_restored_tree_selection(
    *,
    before_selection_px: int,
    after_selection_px: int,
    tree_ocr_lines: Sequence[Any],
    expected_note: str,
    note_title: Optional[str] = None,
    min_selection_px: int = 80,
) -> Dict[str, Any]:
    """Check #3656: restored note must remain revealed and selected in the file tree."""
    stem = Path(expected_note).stem.lower()
    name = Path(expected_note).name.lower()
    title_low = (note_title or "").strip().lower()
    tree_texts = [_extract_line_text(item) for item in tree_ocr_lines if _extract_line_text(item)]
    tree_joined = "\n".join(tree_texts).lower()

    note_in_tree = any(
        needle and needle in tree_joined
        for needle in (stem, name, title_low)
    )
    selected_after = after_selection_px >= min_selection_px

    failures: List[str] = []
    if not note_in_tree:
        failures.append(f"restored note ({Path(expected_note).name}) not visible in Tree sidebar")
    if not selected_after:
        failures.append(
            f"no tree selection highlight after restart (#3656: after={after_selection_px}px < {min_selection_px}px, before={before_selection_px}px)"
        )

    return {
        "ok": note_in_tree and selected_after,
        "note_in_tree": note_in_tree,
        "selected_after": selected_after,
        "before_selection_px": before_selection_px,
        "after_selection_px": after_selection_px,
        "min_selection_px": min_selection_px,
        "reason": (
            f"Restored note selected in Tree ({after_selection_px}px highlight)"
            if not failures
            else "; ".join(failures)
        ),
    }


_UUID_VAULT_RE = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-", re.IGNORECASE)
_COULDNT_OPEN_RE = re.compile(r"couldn['’]t\s+be\s+opened", re.IGNORECASE)


def find_draft_entry_boxes(
    sidebar_ocr_lines: Sequence[Dict[str, Any]],
    *,
    stop_labels: Sequence[str] = (),
) -> List[Dict[str, Any]]:
    """Return OCR items (with normalized sidebar coords) for clickable Open / Drafts rows."""
    stop_lower = {s.strip().lower() for s in stop_labels if s.strip()}
    heading_idx: Optional[int] = None
    for idx, item in enumerate(sidebar_ocr_lines):
        if _DRAFT_HEADING_RE.match(_extract_line_text(item)):
            heading_idx = idx
            break
    if heading_idx is None:
        return []

    rows: List[Dict[str, Any]] = []
    for item in sidebar_ocr_lines[heading_idx + 1 :]:
        line = _extract_line_text(item)
        if not line:
            continue
        if _AGE_ONLY_RE.match(line):
            continue
        stripped = re.sub(r"^\s*[•·›>»=]+\s*", "", line).strip()
        if _NEXT_SECTION_RE.match(line) or stripped.lower() in stop_lower:
            break
        if isinstance(item, dict) and all(k in item for k in ("x", "y", "w", "h")):
            rows.append(
                {
                    "text": stripped or line,
                    "x": float(item["x"]),
                    "y": float(item["y"]),
                    "w": float(item["w"]),
                    "h": float(item["h"]),
                }
            )
    return rows


def evaluate_no_scratch_vault(
    *,
    window_title: Optional[str],
    open_windows: Optional[Dict[str, Any]],
    post_restart_ocr_lines: Sequence[Any],
    draft_click_ocr_texts: Sequence[str] = (),
) -> Dict[str, Any]:
    """Check #3658: restart never reopens a scratch draft folder as a UUID vault.

    Fails if:
    - Window title, top-left vault header OCR, or open-windows root basename
      looks like a UUID (`[0-9a-f]{8}-[0-9a-f]{4}-`);
    - Tree/window OCR exposes internal `draft.json`;
    - Clicking any Open / Drafts entry produces a "couldn't be opened" toast.
    """
    failures: List[str] = []
    uuid_hits: List[str] = []

    if window_title and _UUID_VAULT_RE.search(window_title):
        uuid_hits.append(f"window_title:{window_title}")

    roots = (open_windows or {}).get("roots") or []
    for root in roots:
        base = Path(str(root)).name
        if _UUID_VAULT_RE.search(base):
            uuid_hits.append(f"open_windows_root:{base}")

    ocr_texts: List[str] = []
    for item in post_restart_ocr_lines:
        txt = _extract_line_text(item)
        if not txt:
            continue
        ocr_texts.append(txt)
        is_header_area = (
            not isinstance(item, dict)
            or (float(item.get("y", 1.0)) < 0.14 and float(item.get("x", 1.0)) < 0.35)
        )
        if is_header_area and _UUID_VAULT_RE.search(txt):
            uuid_hits.append(f"header_ocr:{txt}")

    joined_post = "\n".join(ocr_texts)
    draft_json_found = "draft.json" in joined_post.lower()

    toast_hits: List[str] = []
    for text in (joined_post, *draft_click_ocr_texts):
        if _COULDNT_OPEN_RE.search(text or ""):
            m = _COULDNT_OPEN_RE.search(text or "")
            toast_hits.append(m.group(0) if m else "couldn't be opened")

    if uuid_hits:
        failures.append(f"UUID scratch vault title visible (#3658: {uuid_hits})")
    if draft_json_found:
        failures.append("internal 'draft.json' visible in tree/window OCR (#3658)")
    if toast_hits:
        failures.append(f"Open / Drafts entry showed '{toast_hits[0]}' toast (#3658)")

    return {
        "ok": len(failures) == 0,
        "uuid_vault_found": bool(uuid_hits),
        "uuid_hits": uuid_hits,
        "draft_json_found": draft_json_found,
        "couldnt_be_opened_toast": bool(toast_hits),
        "failures": failures,
        "reason": (
            "No UUID scratch vault, no draft.json, and no dead-draft open toast after restart"
            if not failures
            else "; ".join(failures)
        ),
    }


def evaluate_restore_state(
    *,
    expected_vault: str,
    expected_note: str,
    open_windows: Optional[Dict[str, Any]],
    reader_ui: Optional[Dict[str, Any]],
    ocr_text: str,
    ocr_lines: Optional[Sequence[Dict[str, Any]]] = None,
    note_marker: Optional[str] = None,
) -> Dict[str, Any]:
    """Verify whether restart restored Files mode, target vault, and target note."""
    exp_vault = normalize_path(expected_vault)
    exp_note = expected_note.lstrip("/").replace("\\", "/")
    ocr_low = ocr_text.lower()

    # 1. Vault check
    roots: List[str] = []
    notes: List[str] = []
    if isinstance(open_windows, dict):
        roots = [normalize_path(str(r)) for r in (open_windows.get("roots") or [])]
        notes = [str(n).lstrip("/").replace("\\", "/") for n in (open_windows.get("notes") or [])]

    vault_ok = exp_vault in roots
    if not vault_ok and not roots:
        vault_name = Path(exp_vault).name.lower()
        vault_ok = bool(vault_name and vault_name in ocr_low)

    # 2. Note check
    layout = find_vault_layout(reader_ui or {}, expected_vault)
    layout_note = str((layout or {}).get("note") or "").lstrip("/").replace("\\", "/")
    note_in_windows = exp_note in notes if exp_note else bool(notes)
    note_in_layout = (layout_note == exp_note) if exp_note else bool(layout_note)
    marker_ok = True
    if note_marker:
        marker_ok = note_marker.lower() in ocr_low

    note_ok = (note_in_windows or note_in_layout) and marker_ok

    # 3. Mode check (must be Files mode, NOT Project / Dashboard view)
    layout_project = (layout or {}).get("project")
    dashboard_markers: List[str] = []
    if layout_project:
        dashboard_markers.append(f"reader-ui.layout.project={layout_project!r}")
    if ocr_lines is not None and find_header_files_button(ocr_lines) is not None:
        dashboard_markers.append("header:Files-button")
    for phrase in (
        "manager unavailable",
        "no manager thread",
        "start manager",
        "control panel",
        "return to files",
        "open in t3",
    ):
        if phrase in ocr_low:
            dashboard_markers.append(f"ocr:{phrase}")

    # Check if the note content itself disappeared behind a dashboard view
    if note_marker and not marker_ok:
        dashboard_markers.append(f"note_marker_missing:{note_marker}")

    mode_ok = len(dashboard_markers) == 0

    failures: List[str] = []
    if not mode_ok:
        failures.append(f"mode!=Files ({', '.join(dashboard_markers)})")
    if not vault_ok:
        failures.append(f"vault!={exp_vault} (open_windows.roots={roots})")
    if not note_ok:
        failures.append(
            f"note!={exp_note} (open_windows.notes={notes}, layout.note={layout_note!r}, marker_ok={marker_ok})"
        )

    return {
        "ok": mode_ok and vault_ok and note_ok,
        "mode_ok": mode_ok,
        "vault_ok": vault_ok,
        "note_ok": note_ok,
        "dashboard_markers": dashboard_markers,
        "observed_roots": roots,
        "observed_notes": notes,
        "observed_layout_note": layout_note,
        "observed_layout_project": layout_project,
        "failures": failures,
    }


def overall_status(result: Dict[str, Any]) -> str:
    """Compute GREEN / RED / BLOCKED from a smoke result dictionary.

    Always derives status from `steps` when steps exist (so a stale pre-run
    status never masks step failures). Falls back to `blocked_reason` / explicit
    status when no steps were recorded (e.g. preflight or dry-run).
    """
    steps = result.get("steps") or []
    statuses = [str(s.get("status") or "").upper() for s in steps]
    if statuses:
        if any(st == "FAIL" for st in statuses):
            return "RED"
        if any(st == "BLOCKED" for st in statuses) or result.get("blocked_reason"):
            return "BLOCKED"
        if all(st == "PASS" for st in statuses):
            return "GREEN"
        return "RED"
    if result.get("blocked_reason"):
        return "BLOCKED"
    explicit = str(result.get("status") or "").upper()
    if explicit in ("GREEN", "RED", "BLOCKED"):
        return explicit
    return "BLOCKED"


def summarize_result(result: Dict[str, Any]) -> str:
    """Format the one-line status for the daily log note."""
    status = overall_status(result)
    build_info = result.get("build_info") or {}
    build = build_info.get("build") or "unknown"
    source = str(build_info.get("source") or "")[:9]
    build_tag = f"build {build}" + (f" ({source})" if source else "")

    steps = result.get("steps") or []
    cold = next((s for s in steps if s.get("id") == "01-cold-start"), None)
    timing_bits: List[str] = []
    if isinstance(cold, dict):
        timings = cold.get("timings_ms") or {}
        ff = timings.get("first_frame_ms") or timings.get("wall_first_frame_ms")
        nv = timings.get("note_visible_ms") or timings.get("wall_note_visible_ms")
        if ff is not None:
            timing_bits.append(f"first-frame {round(float(ff))} ms")
        if nv is not None:
            timing_bits.append(f"note {round(float(nv))} ms")
    timing_str = f" ({', '.join(timing_bits)})" if timing_bits else ""

    if status == "GREEN":
        return f"M4 smoke: GREEN {build_tag}{timing_str}"

    if status == "BLOCKED":
        reason = result.get("blocked_reason")
        if not reason:
            blocked_steps = [
                f"{s.get('id')} ({s.get('summary') or s.get('error') or 'blocked'})"
                for s in steps
                if str(s.get("status") or "").upper() == "BLOCKED"
            ]
            reason = "; ".join(blocked_steps) if blocked_steps else "unspecified"
        return f"M4 smoke: BLOCKED {build_tag}, {reason}"

    failing: List[str] = []
    for s in steps:
        st = str(s.get("status") or "").upper()
        if st in ("FAIL", "BLOCKED"):
            detail = s.get("summary") or s.get("error") or st
            failing.append(f"{s.get('id')} ({detail})")
    fail_str = ", ".join(failing) if failing else "unknown failure"
    return f"M4 smoke: RED {build_tag}{timing_str}, failing steps: {fail_str}"


def update_daily_log(path: Path, status_line: str, date_str: str) -> None:
    """Insert or replace the `M4 smoke:` line in a daily log Markdown file."""
    bullet = f"- {status_line}"
    if not path.exists():
        path.parent.mkdir(parents=True, exist_ok=True)
        status_word = "GREEN" if "M4 smoke: GREEN" in status_line else "RED"
        content = (
            f"# Okilum — {date_str}\n\n"
            f"## Status: {status_word}\n\n"
            f"{bullet}\n"
        )
        path.write_text(content, encoding="utf-8")
        return

    lines = path.read_text(encoding="utf-8").splitlines()
    replaced = False
    out: List[str] = []
    for line in lines:
        if re.match(r"^\s*(-\s*)?M4 smoke:\s*", line):
            out.append(bullet)
            replaced = True
        else:
            out.append(line)

    if not replaced:
        insert_at: Optional[int] = None
        for idx, line in enumerate(out):
            if line.startswith("## Status"):
                insert_at = idx + 1
                while insert_at < len(out) and out[insert_at].strip() == "":
                    insert_at += 1
                break
        if insert_at is not None:
            out.insert(insert_at, bullet)
        else:
            if out and out[-1].strip() != "":
                out.append("")
            out.append(bullet)

    path.write_text("\n".join(out) + "\n", encoding="utf-8")
