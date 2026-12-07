"""Shared parsing, validation, and reporting helpers for macOS Okilum smoke runs.

Pure Python 3.9+ stdlib so the same logic runs on macOS system Python and Linux
orchestration hosts, and is fully unit-testable without a GUI.
"""
from __future__ import annotations

import json
import re
import unicodedata
from pathlib import Path
from typing import Any, Dict, Iterable, List, Optional, Sequence, Tuple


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


def parse_diagnostic_tail(lines: Iterable[str]) -> Dict[str, Any]:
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

    if first_frame_ms is None and reader_first_paint_ms is not None:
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
    r"^\s*(?:[•·›>»⌄▾▸v=]+\s*)?(?:vault\s+index\b.*|feed\s*[•·].*|(?:recent|pinned|folders|files|tags|backlinks|outline|tree|now|inbox|projects)(?:\s*(?:\(\d+\)|\d+))?)\s*$",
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
    layouts = reader_ui.get("layouts")
    if isinstance(layouts, dict):
        for key, value in layouts.items():
            if normalize_path(str(key)) == target and isinstance(value, dict):
                return value
    last_layout = reader_ui.get("last_layout")
    if isinstance(last_layout, dict):
        return last_layout
    return None


def find_header_files_button(ocr_lines: Sequence[Dict[str, Any]]) -> Optional[Tuple[float, float]]:
    """Return normalized (cx, cy) of the top-left 'Files' return button if visible.

    In legacy toolbar layouts, the top-left titlebar (`y < 0.042`) showed a
    standalone 'Files' button ONLY while a Project/Dashboard view was active, to
    the left of 'Recent files'. In newer layouts with the `Areas | Files` sidebar
    tab switcher (`y >= 0.042`), neither the sidebar tab row nor a 'Files' hover
    tooltip above it may be mistaken for a Project-mode 'Files' return button.
    """
    if _has_files_sidebar(ocr_lines):
        return None
    for item in ocr_lines:
        if not isinstance(item, dict):
            continue
        text = str(item.get("text") or "").strip()
        x = float(item.get("x", 1.0))
        y = float(item.get("y", 1.0))
        w = float(item.get("w", 0.0))
        h = float(item.get("h", 0.0))
        if y >= 0.042 or x >= 0.16:
            continue
        low = text.lower()
        if "areas" in low:
            continue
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


# Vision OCR frequently reads one of the small sidebar tab icons (tree / list /
# clock) as either punctuation (`•`, `=`, `©`) or a single stray letter (`B`,
# `E`, `O`). Allow at most ONE isolated single-letter icon glyph total per
# combined line (leading OR inter-label, mutually exclusive) while rejecting
# real words like "› Areas and Files" or two-letter-glyph lines.
_COMBINED_AREAS_FILES_RE = re.compile(
    r"^(?:"
    r"[^a-zA-Z]*[a-zA-Z]\s+areas[^a-zA-Z]+files"
    r"|[^a-zA-Z]*areas(?:[^a-zA-Z]+|[^a-zA-Z]*\s+[a-zA-Z]\s+[^a-zA-Z]*)files"
    r")[^a-zA-Z]*$",
    re.IGNORECASE,
)
_COMBINED_TREE_NOW_RE = re.compile(
    r"^(?:"
    r"[^a-zA-Z]*[a-zA-Z]\s+tree[^a-zA-Z]+now"
    r"|[^a-zA-Z]*tree(?:[^a-zA-Z]+|[^a-zA-Z]*\s+[a-zA-Z]\s+[^a-zA-Z]*)now"
    r")[^a-zA-Z]*$",
    re.IGNORECASE,
)


def _strip_tab_glyphs(text: str) -> str:
    cleaned = re.sub(r"^[^a-zA-Z]+|[^a-zA-Z]+$", "", text.strip().lower())
    # Strip a single stray OCR-read icon letter before the tab label (e.g. "B Areas", "O Now").
    return re.sub(r"^[a-z]\s+", "", cleaned)


def find_sidebar_files_tab(ocr_lines: Sequence[Dict[str, Any]]) -> Optional[Tuple[float, float]]:
    """Return normalized (cx, cy) of the 'Files' tab in the `Areas | Files` sidebar switcher.

    Matches either a combined 'Areas | Files' switcher label (no alphabetic
    words before/between/after, rejecting tree rows like '› Areas and Files')
    or an exact 'Files' label paired with a neighboring exact 'Areas' label on
    the same visual row.
    """
    band_items: List[Tuple[str, float, float, float, float]] = []
    for item in ocr_lines:
        if not isinstance(item, dict):
            continue
        text = str(item.get("text") or "").strip()
        x = float(item.get("x", 1.0))
        y = float(item.get("y", 1.0))
        w = float(item.get("w", 0.0))
        h = float(item.get("h", 0.0))
        if y < 0.040 or y > 0.105 or x >= 0.25:
            continue
        low = text.lower()
        if "recent" in low:
            continue
        if _COMBINED_AREAS_FILES_RE.match(low):
            return (x + w * 0.78, y + h * 0.5)
        band_items.append((text, x, y, w, h))

    areas_boxes = [
        (x, y, w, h)
        for text, x, y, w, h in band_items
        if _strip_tab_glyphs(text) == "areas"
    ]
    for text, x, y, w, h in band_items:
        if _strip_tab_glyphs(text) != "files":
            continue
        for ax, ay, _aw, _ah in areas_boxes:
            if ax < x and abs(ay - y) <= 0.025:
                return (x + w * 0.5, y + h * 0.5)
    return None


_LEGACY_PROJECT_MODE_PHRASES = (
    "manager unavailable",
    "no manager thread",
    "start manager",
    "control panel",
    "return to files",
    "open in t3",
)
_MANAGER_PANE_PHRASES = (
    "manager unavailable",
    "no manager thread",
    "start manager",
    "open in t3",
)
_DASHBOARD_CARD_SUBTITLES: Tuple[Tuple[str, Tuple[str, ...]], ...] = (
    ("waiting for you", ("topics + questions", "waiting threads")),
    ("done today", ("merged prs", "finished threads")),
    ("notes", ("project folder + log",)),
    ("topics", ("ops/items",)),
)


def find_project_dashboard_markers(ocr_lines: Sequence[Dict[str, Any]]) -> List[str]:
    """Structurally detect Stage 1 Project and Grove dashboard chrome from OCR boxes.

    Covers:
    - Project dashboard with active threads: left column ('waiting for you',
      x < 0.19) + middle column ('running now', 0.25 <= x < 0.60) on one row.
    - Grove overview (`dashboard/grove.rs`): left column ('ждёт тебя', x < 0.19)
      + middle column ('работают сейчас', 0.25 <= x < 0.60) on one row.
    - Project dashboard when thread queries fail and 'Running now' is omitted:
      left-column card title (x < 0.19) paired with its dashboard card subtitle
      on the same row (e.g. 'Notes' + 'project folder + log', 'Topics' +
      'ops/items', 'Waiting for you' + 'topics + questions'), or the left-edge
      'Project unavailable' fallback.

    Anchoring the left column at x < 0.19 (the sidebar slot in Files mode)
    prevents single-column note body prose (x >= 0.20) from matching.
    """
    if _has_files_sidebar(ocr_lines):
        return []

    boxes: List[Tuple[str, float, float]] = []
    for item in ocr_lines:
        if not isinstance(item, dict):
            continue
        low = str(item.get("text") or "").strip().lower()
        if not low:
            continue
        boxes.append((low, float(item.get("x", 1.0)), float(item.get("y", 1.0))))

    markers: List[str] = []

    waiting_ys = [y for low, x, y in boxes if y < 0.35 and x < 0.19 and "waiting for you" in low]
    running_ys = [y for low, x, y in boxes if y < 0.35 and 0.25 <= x < 0.60 and "running now" in low]
    if any(abs(ry - wy) <= 0.03 for wy in waiting_ys for ry in running_ys):
        markers.append("dashboard:waiting-for-you+running-now")

    grove_wait_ys = [y for low, x, y in boxes if y < 0.70 and x < 0.19 and "ждёт тебя" in low]
    grove_run_ys = [y for low, x, y in boxes if y < 0.70 and 0.25 <= x < 0.60 and "работают сейчас" in low]
    if any(abs(ry - wy) <= 0.03 for wy in grove_wait_ys for ry in grove_run_ys):
        markers.append("dashboard:grove-overview")

    if not markers:
        for title, subtitles in _DASHBOARD_CARD_SUBTITLES:
            title_boxes = [
                (x, y)
                for low, x, y in boxes
                if y < 0.45 and x < 0.19 and _strip_tab_glyphs(low) == title
            ]
            if not title_boxes:
                continue
            for tx, ty in title_boxes:
                if any(
                    sx >= tx and sx < 0.65 and abs(sy - ty) <= 0.03 and any(sub in slow for sub in subtitles)
                    for slow, sx, sy in boxes
                ):
                    markers.append(f"dashboard:card:{title}")
                    break
            if markers:
                break

    if not markers and any(
        y < 0.20 and x < 0.19 and "project unavailable" in low for low, x, y in boxes
    ):
        markers.append("dashboard:project-unavailable")

    return markers


def _has_files_sidebar(ocr_lines: Sequence[Dict[str, Any]]) -> bool:
    """Return True when the top-of-sidebar tab switcher (`Areas | Files` or `Tree | Now`) is visible.

    Restricted strictly to the sidebar tab-bar band (`y in [0.040, 0.105], x < 0.25`)
    so note titles listed inside Project dashboard cards (e.g. 'Vault Index' at y=0.49)
    never suppress dashboard detection.
    """
    if find_sidebar_files_tab(ocr_lines) is not None:
        return True
    band: List[Tuple[str, float, float]] = []
    for item in ocr_lines:
        if not isinstance(item, dict):
            continue
        if item.get("x") is None or item.get("y") is None:
            continue
        x = float(item["x"])
        y = float(item["y"])
        if y < 0.040 or y > 0.105 or x >= 0.25:
            continue
        text = str(item.get("text") or "").strip()
        if _COMBINED_TREE_NOW_RE.match(text):
            return True
        band.append((text, x, y))
    tree_boxes = [(x, y) for text, x, y in band if _strip_tab_glyphs(text) == "tree"]
    for text, x, y in band:
        if _strip_tab_glyphs(text) != "now":
            continue
        if any(tx < x and abs(ty - y) <= 0.025 for tx, ty in tree_boxes):
            return True
    return False


def _scoped_legacy_project_markers(ocr_lines: Sequence[Dict[str, Any]]) -> List[str]:
    """Match legacy Project-mode phrases only in corroborated dashboard/Manager chrome."""
    markers: List[str] = []
    seen: set[str] = set()
    files_sidebar_open = _has_files_sidebar(ocr_lines)
    has_manager_pane_header = any(
        isinstance(item, dict)
        and item.get("x") is not None
        and item.get("y") is not None
        and float(item["x"]) >= 0.60
        and float(item["y"]) < 0.14
        and "manager" in str(item.get("text") or "").strip().lower()
        for item in ocr_lines
    )
    for item in ocr_lines:
        if not isinstance(item, dict):
            continue
        low = str(item.get("text") or "").strip().lower()
        if not low:
            continue
        has_coords = item.get("x") is not None and item.get("y") is not None
        x = float(item.get("x", 0.0))
        y = float(item.get("y", 0.0))

        if "return to files" in low and (not has_coords or (y < 0.06 and x < 0.20)):
            m = "ocr:return to files"
            if m not in seen:
                seen.add(m)
                markers.append(m)
        if files_sidebar_open and has_coords:
            # Files sidebar is open: text in the note pane or an auxiliary
            # panel is not a Project dashboard takeover.
            continue
        if "control panel" in low and (not has_coords or (y < 0.24 and x < 0.25)):
            m = "ocr:control panel"
            if m not in seen:
                seen.add(m)
                markers.append(m)
        for phrase in _MANAGER_PANE_PHRASES:
            if phrase not in low:
                continue
            if has_coords:
                if x < 0.62:
                    continue
                if phrase == "open in t3" and not has_manager_pane_header:
                    continue
            m = f"ocr:{phrase}"
            if m not in seen:
                seen.add(m)
                markers.append(m)
    return markers


def is_project_mode_ocr(ocr_lines: Sequence[Dict[str, Any]]) -> Tuple[bool, List[str]]:
    """Detect whether the screenshot OCR indicates Project/Dashboard mode."""
    markers: List[str] = []
    if find_header_files_button(ocr_lines) is not None:
        markers.append("header:Files-button")
    markers.extend(find_project_dashboard_markers(ocr_lines))
    markers.extend(_scoped_legacy_project_markers(ocr_lines))
    return bool(markers), markers


_PURPOSE_LINE_RE = re.compile(r"\bpurpose\s*:", re.IGNORECASE)
_LOCATION_LAYER_END_RE = re.compile(
    r"(?:^|>\s*)(now|knowledge|journal|sources)\s*$",
    re.IGNORECASE,
)
_NAV_PREFIX_RE = re.compile(r"^\s*[←→↔⊕⊗⊙⌖+{]")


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


def _pick_from_row(
    row: Sequence[Tuple[str, str, Optional[float]]],
    path_prefix: Optional[str],
) -> str:
    if path_prefix:
        matches = [norm for norm, _, _ in row if norm.lower().startswith(path_prefix)]
        if matches:
            return max(matches, key=len)
    return max((norm for norm, _, _ in row), key=len)


def extract_note_header(
    header_ocr_lines: Sequence[Any],
    *,
    note_path: Optional[str] = None,
) -> str:
    """Extract the note breadcrumb/title header line from OCR of the note header bar.

    Selects by visual row position first: drops any `#note-location` / `Purpose:`
    row at the top of the crop, then picks the note header row (never a body
    line lower in the crop, even if that body line contains `>` chevrons or
    matches the note's directory prefix).
    """
    parsed: List[Tuple[str, str, Optional[float]]] = []
    purpose_ys: List[float] = []
    for item in header_ocr_lines:
        raw = _extract_line_text(item)
        norm = normalize_header_text(raw)
        if not norm:
            continue
        y: Optional[float] = (
            float(item["y"])
            if isinstance(item, dict) and item.get("y") is not None
            else None
        )
        if _PURPOSE_LINE_RE.search(norm):
            if y is not None:
                purpose_ys.append(y)
            continue
        parsed.append((norm, raw, y))

    if purpose_ys:
        parsed = [
            (norm, raw, y)
            for norm, raw, y in parsed
            if y is None or all(abs(y - py) > 0.18 for py in purpose_ys)
        ]

    if not parsed:
        return ""

    path_prefix: Optional[str] = None
    if note_path:
        parent_parts = [
            p for p in Path(note_path.lstrip("/").replace("\\", "/")).parent.parts
            if p not in ("", ".")
        ]
        if parent_parts:
            path_prefix = " > ".join(parent_parts).lower() + " > "

    positioned = sorted(
        ((norm, raw, y) for norm, raw, y in parsed if y is not None),
        key=lambda t: t[2],
    )
    if positioned:
        rows: List[List[Tuple[str, str, float]]] = []
        for entry in positioned:
            if not rows or (entry[2] - rows[-1][0][2]) > 0.18:
                rows.append([entry])
            else:
                rows[-1].append(entry)

        chosen_row = rows[0]
        if len(rows) >= 2:
            row0_y = rows[0][0][2]
            row1_y = rows[1][0][2]
            row0_has_crumb = any(" > " in norm for norm, _, _ in rows[0])
            row0_is_layer_only = any(_LOCATION_LAYER_END_RE.match(norm) for norm, _, _ in rows[0])
            row1_has_header_signal = (
                (path_prefix is not None and any(norm.lower().startswith(path_prefix) for norm, _, _ in rows[1]))
                or any(_NAV_PREFIX_RE.match(raw) for _, raw, _ in rows[1])
                or any(" > " in norm for norm, _, _ in rows[1])
            )
            row0_is_location = (
                (row0_has_crumb and (row1_has_header_signal or any(_LOCATION_LAYER_END_RE.search(norm) for norm, _, _ in rows[0])))
                or (row0_is_layer_only and row1_has_header_signal)
            )
            if row0_y <= 0.22 and row1_y <= 0.65 and row0_is_location:
                chosen_row = rows[1]

        return _pick_from_row(chosen_row, path_prefix)

    return _pick_from_row(parsed, path_prefix)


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
    if ocr_lines is not None:
        if find_header_files_button(ocr_lines) is not None:
            dashboard_markers.append("header:Files-button")
        dashboard_markers.extend(find_project_dashboard_markers(ocr_lines))
        dashboard_markers.extend(_scoped_legacy_project_markers(ocr_lines))
    else:
        for phrase in _LEGACY_PROJECT_MODE_PHRASES:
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
