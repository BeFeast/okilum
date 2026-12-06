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


_DRAFT_HEADING_RE = re.compile(r"^\s*(open\s*/\s*drafts|drafts)\b", re.IGNORECASE)
_NEXT_SECTION_RE = re.compile(
    r"^\s*(recent|pinned|folders|files|tags|backlinks|outline|tree|now|inbox|projects)\s*(\(\d+\)|\d+)?\s*$",
    re.IGNORECASE,
)
_AGE_ONLY_RE = re.compile(
    r"^\s*(now|just now|\d+\s*[smhdw]|yesterday|today|\d{1,2}:\d{2})\s*$",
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
        low = line.lower()
        if _NEXT_SECTION_RE.match(line) or low in stop_lower:
            break
        if _AGE_ONLY_RE.match(line):
            continue
        # Strip trailing relative timestamps that OCR may merge onto the same line,
        # e.g. "`` 2m" or "Untitled 14h", so punctuation-only titles are still caught.
        title = re.sub(r"\s+(just now|\d+\s*[smhdw]|today|yesterday)$", "", line, flags=re.IGNORECASE).strip()
        if not title:
            title = line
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

    In Okilum, the top-left header shows a 'Files' button (Return to Files) ONLY
    while a Project/Dashboard view is active. In Files mode, that slot is an icon
    button with no 'Files' label.
    """
    for item in ocr_lines:
        if not isinstance(item, dict):
            continue
        text = str(item.get("text") or "").strip()
        x = float(item.get("x", 1.0))
        y = float(item.get("y", 1.0))
        w = float(item.get("w", 0.0))
        h = float(item.get("h", 0.0))
        if y < 0.06 and x < 0.16 and re.search(r"\bfiles\b", text, re.IGNORECASE):
            # If Vision merged "Files" with "Recent files", click near the left end of the box.
            if "recent" in text.lower():
                return (x + min(w * 0.18, 0.03), y + h * 0.5)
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
