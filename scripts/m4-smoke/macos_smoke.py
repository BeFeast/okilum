#!/usr/bin/env python3
"""Daily macOS end-to-end smoke test of the installed Okilum app.

Runs against the REAL target vault (read-only: opens and searches, never writes
notes) inside a SEPARATE isolated Okilum profile (`OKILUM_STATE_DIR`), leaving
the user's live Okilum profile and any running live Okilum process untouched.

Steps:
  01-cold-start                Launch isolated profile on target vault; measure timings
  02-open-grove-files          Switch to Files mode with Tree sidebar visible
  03-open-note                 Open a known note via `okilum://v/...` (single-instance)
  04-drafts-titles             Check Open / Drafts in Tree view by OCR (no raw `` titles)
  05-find-note-search-and-tree Find a note via Quick Switcher (Cmd+K) and Tree reveal
  06-switch-project-files      Switch Project <-> Files, settle in Files + reveal note
  07-restart                   Quit isolated instance (Cmd+Q) and relaunch with no args
  08-check-view-restored       Verify mode (Files), vault, and note are restored
  08b-restored-note-header     Verify restored note header equals pre-quit header (#3655)
  08c-restored-tree-selection  Verify restored note stays selected in the Tree (#3656)
"""
from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import re
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import time
import urllib.parse
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional, Tuple

SCRIPT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))

import lib  # noqa: E402

BUNDLE_ID = "com.befeast.okilum"
LIVE_STATE_DIR = (Path.home() / "Library" / "Application Support" / BUNDLE_ID).resolve()
HEADER_CROP = (0.18, 0.04, 0.56, 0.06)
SIDEBAR_CROP = (0.0, 0.04, 0.28, 0.85)
TREE_SELECT_CROP = (0.0, 0.10, 0.24, 0.85)
OCR_ATTEMPT_TIMEOUTS = (30, 15)
OCR_RETRY_MAX_EDGE = 2560

# Physical ANSI virtual key codes (HIToolbox/Events.h) so shortcuts do not
# break when macOS is left on a non-Latin keyboard layout (#3816).
KEY_CODE_Q = 12
KEY_CODE_4 = 21
KEY_CODE_P = 35
KEY_CODE_L = 37
KEY_CODE_K = 40


def run_cmd(
    cmd: List[str],
    *,
    timeout: float = 30.0,
    check: bool = False,
    env: Optional[Dict[str, str]] = None,
) -> subprocess.CompletedProcess:
    return subprocess.run(
        cmd,
        capture_output=True,
        text=True,
        timeout=timeout,
        check=check,
        env=env,
    )


def hid_idle_seconds() -> Optional[float]:
    """Return macOS HID idle time in seconds via `ioreg`, or None if unavailable."""
    try:
        r = run_cmd(["ioreg", "-c", "IOHIDSystem"], timeout=10)
    except Exception:
        return None
    m = re.search(r'"HIDIdleTime"\s*=\s*(\d+)', r.stdout)
    if not m:
        return None
    return round(int(m.group(1)) / 1_000_000_000.0, 2)


def detect_installed_app(explicit: Optional[str]) -> Optional[Path]:
    if explicit:
        p = Path(explicit).expanduser()
        return p if (p / "Contents" / "MacOS").is_dir() else None

    for candidate in (
        Path.home() / "Applications" / "Okilum.app",
        Path("/Applications/Okilum.app"),
    ):
        if (candidate / "Contents" / "MacOS").is_dir():
            return candidate
    return None


def find_app_executable(app: Path) -> Path:
    macos_dir = app / "Contents" / "MacOS"
    for name in ("okilum", "Okilum"):
        cand = macos_dir / name
        if cand.is_file() and os.access(cand, os.X_OK):
            return cand
    for cand in sorted(macos_dir.iterdir()):
        if cand.is_file() and os.access(cand, os.X_OK):
            return cand
    raise FileNotFoundError(f"No executable found in {macos_dir}")


def pid_alive(pid: Optional[int]) -> bool:
    if not pid or pid <= 0:
        return False
    try:
        os.kill(pid, 0)
        return True
    except OSError:
        return False


def frontmost_app_name() -> Optional[str]:
    r = run_cmd(
        [
            "osascript",
            "-e",
            'tell application "System Events" to get name of first application process whose frontmost is true',
        ],
        timeout=10,
    )
    return r.stdout.strip() if r.returncode == 0 and r.stdout.strip() else None


def frontmost_pid() -> Optional[int]:
    ok, out, _ = osascript(
        'tell application "System Events" to get unix id of first application process whose frontmost is true',
        timeout=10,
    )
    return int(out) if ok and out.isdigit() else None


def osascript(script: str, timeout: float = 15.0) -> Tuple[bool, str, str]:
    try:
        r = run_cmd(["osascript", "-e", script], timeout=timeout)
        return r.returncode == 0, r.stdout.strip(), r.stderr.strip()
    except subprocess.TimeoutExpired:
        return False, "", "osascript timed out"


def check_osascript_accessibility() -> Tuple[bool, str]:
    ok, _out, err = osascript(
        'tell application "System Events" to get name of first application process whose frontmost is true',
        timeout=10,
    )
    return (True, "") if ok else (False, err)


def activate_pid(pid: int) -> bool:
    script = (
        'tell application "System Events"\n'
        f"  set frontmost of (first application process whose unix id is {pid}) to true\n"
        "end tell"
    )
    ok, _, _ = osascript(script, timeout=10)
    time.sleep(0.35)
    return ok


def send_keystroke_pid(pid: int, char: str, modifiers: Optional[List[str]] = None) -> Tuple[bool, str]:
    mods = modifiers or []
    mod_clause = ""
    if mods:
        mod_clause = " using {" + ", ".join(f"{m} down" for m in mods) + "}"
    escaped = char.replace("\\", "\\\\").replace('"', '\\"')
    script = (
        'tell application "System Events"\n'
        f"  set frontmost of (first application process whose unix id is {pid}) to true\n"
        "  delay 0.15\n"
        f'  keystroke "{escaped}"{mod_clause}\n'
        "end tell"
    )
    ok, _, err = osascript(script, timeout=15)
    return ok, err


def send_key_code_pid(pid: int, code: int, modifiers: Optional[List[str]] = None) -> Tuple[bool, str]:
    mods = modifiers or []
    mod_clause = ""
    if mods:
        mod_clause = " using {" + ", ".join(f"{m} down" for m in mods) + "}"
    script = (
        'tell application "System Events"\n'
        f"  set frontmost of (first application process whose unix id is {pid}) to true\n"
        "  delay 0.15\n"
        f"  key code {code}{mod_clause}\n"
        "end tell"
    )
    ok, _, err = osascript(script, timeout=15)
    return ok, err


def click_menu_item_pid(pid: int, menu_name: str, item_name: str) -> Tuple[bool, str]:
    script = (
        'tell application "System Events"\n'
        f"  tell (first application process whose unix id is {pid})\n"
        "    set frontmost to true\n"
        "    delay 0.15\n"
        f'    click menu item "{item_name}" of menu 1 of menu bar item "{menu_name}" of menu bar 1\n'
        "  end tell\n"
        "end tell"
    )
    ok, _, err = osascript(script, timeout=15)
    return ok, err


def quit_isolated_process(proc: Optional[subprocess.Popen], *, ax_ok: bool, timeout: float = 15.0) -> bool:
    """Cleanly quit ONLY the isolated smoke process (never the user's live Okilum)."""
    if proc is None:
        return True
    pid = proc.pid
    if proc.poll() is not None and not pid_alive(pid):
        return True

    if ax_ok:
        send_key_code_pid(pid, KEY_CODE_Q, ["command"])
        deadline = time.monotonic() + min(timeout, 10.0)
        while time.monotonic() < deadline:
            if proc.poll() is not None:
                return True
            time.sleep(0.25)

    # Fallback: SIGTERM to our isolated PID only.
    try:
        proc.terminate()
    except OSError:
        pass
    deadline2 = time.monotonic() + 5.0
    while time.monotonic() < deadline2:
        if proc.poll() is not None:
            return True
        time.sleep(0.25)

    try:
        proc.kill()
        proc.wait(timeout=3.0)
    except Exception:
        pass
    return proc.poll() is not None


def seed_isolated_profile(profile_dir: Path) -> Tuple[int, Path]:
    """Prepare a clean isolated Okilum state directory.

    - Enables Agents (`features.json`) so vault dashboards and Project View match
      the #3648 isolated verification setup.
    - Seeds two live isolated scratch drafts (`Smoke draft note` and `` `` ``)
      plus one UUID-named scratch draft whose `Untitled.md` will be deleted
      before Step 07 restart to exercise #3658 (`08d-no-scratch-vault`).
    """
    profile_dir.mkdir(parents=True, exist_ok=True)
    (profile_dir / "features.json").write_text('{"agents": true}\n', encoding="utf-8")

    now_s = int(time.time())
    untitled = profile_dir / "untitled"
    seeded = [
        ("smoke-draft-readable", 1, "Smoke draft note\n"),
        ("smoke-draft-backticks", 2, "``\n"),
    ]
    for folder_name, number, body in seeded:
        d = untitled / folder_name
        d.mkdir(parents=True, exist_ok=True)
        (d / "draft.json").write_text(
            json.dumps({"created": now_s - number * 60, "number": number}) + "\n",
            encoding="utf-8",
        )
        (d / "Untitled.md").write_text(body, encoding="utf-8")

    # Seed a UUID scratch draft whose file will be deleted before restart (#3658).
    deleted_dir = untitled / "11111111-2222-4333-8444-555555555555"
    deleted_dir.mkdir(parents=True, exist_ok=True)
    (deleted_dir / "draft.json").write_text(
        json.dumps({"created": now_s - 180, "number": 3}) + "\n",
        encoding="utf-8",
    )
    deleted_file = deleted_dir / "Untitled.md"
    deleted_file.write_text("Temporary draft deleted before restart\n", encoding="utf-8")
    return len(seeded), deleted_file


def read_json_file(path: Path) -> Optional[Dict[str, Any]]:
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
        return data if isinstance(data, dict) else None
    except Exception:
        return None


def file_size(path: Path) -> int:
    try:
        return path.stat().st_size
    except OSError:
        return 0


def read_lines_from_offset(path: Path, offset: int) -> List[str]:
    try:
        with path.open("rb") as fh:
            size = fh.seek(0, os.SEEK_END)
            start = offset if offset <= size else 0
            fh.seek(start)
            chunk = fh.read().decode("utf-8", errors="replace")
            return chunk.splitlines()
    except OSError:
        return []


def compile_swift_helper(work_dir: Path) -> Optional[Path]:
    swift_src = SCRIPT_DIR / "vision_ocr.swift"
    if not swift_src.is_file():
        return None
    out_bin = work_dir / "vision_ocr"
    r = run_cmd(
        ["swiftc", "-O", str(swift_src), "-o", str(out_bin)],
        timeout=90,
    )
    if r.returncode == 0 and out_bin.is_file():
        return out_bin
    return None


def png_dimensions(path: Path) -> Tuple[Optional[int], Optional[int]]:
    try:
        with path.open("rb") as image:
            header = image.read(24)
    except OSError:
        return None, None
    if len(header) != 24 or not header.startswith(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR"):
        return None, None
    return struct.unpack(">II", header[16:24])


class MacHelper:
    """Wrapper around the compiled Swift Vision/Window/TCC helper."""

    def __init__(self, binary: Optional[Path]) -> None:
        self.binary = binary
        self.ocr_attempts: List[Dict[str, Any]] = []

    def check_permissions(self) -> Dict[str, Any]:
        swift_ax: Optional[bool] = None
        swift_sr: Optional[bool] = None
        if self.binary:
            r = run_cmd([str(self.binary), "--check-permissions"], timeout=15)
            if r.returncode == 0:
                try:
                    data = json.loads(r.stdout)
                    swift_ax = bool(data.get("accessibility"))
                    swift_sr = bool(data.get("screen_recording"))
                except ValueError:
                    pass
        osa_ax, osa_err = check_osascript_accessibility()
        ax_ok = osa_ax and (swift_ax is not False)
        return {
            "accessibility": ax_ok,
            "accessibility_swift": swift_ax,
            "accessibility_osascript": osa_ax,
            "accessibility_error": osa_err or None,
            "screen_recording": swift_sr,
            "remediation": (
                None
                if (ax_ok and swift_sr is not False)
                else "Enable Privacy & Security -> Accessibility and Screen & System Audio Recording for the runner/terminal app in System Settings."
            ),
        }

    def find_window_by_pid(self, pid: int) -> Dict[str, Any]:
        if not self.binary:
            return {"found": False}
        r = run_cmd([str(self.binary), "--find-window-pid", str(pid)], timeout=15)
        if r.returncode != 0:
            return {"found": False}
        try:
            return json.loads(r.stdout)
        except ValueError:
            return {"found": False}

    def ocr(
        self,
        image_path: Path,
        crop: Optional[Tuple[float, float, float, float]] = None,
    ) -> List[Dict[str, Any]]:
        if not self.binary or not image_path.is_file():
            return []
        cmd = [str(self.binary), "--ocr", str(image_path)]
        if crop is not None:
            cmd.extend(["--crop", ",".join(f"{v:.4f}" for v in crop)])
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
            self.ocr_attempts.append({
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
        return []

    def crop_save(self, src: Path, dst: Path, crop: Tuple[float, float, float, float]) -> bool:
        if not self.binary or not src.is_file():
            return False
        cmd = [
            str(self.binary),
            "--crop-save",
            str(src),
            str(dst),
            ",".join(f"{v:.4f}" for v in crop),
        ]
        r = run_cmd(cmd, timeout=20)
        return r.returncode == 0 and dst.is_file()

    def tree_selection_pixels(
        self,
        image_path: Path,
        crop: Tuple[float, float, float, float] = TREE_SELECT_CROP,
    ) -> int:
        if not self.binary or not image_path.is_file():
            return 0
        r = run_cmd(
            [
                str(self.binary),
                "--tree-selection",
                str(image_path),
                ",".join(f"{v:.4f}" for v in crop),
            ],
            timeout=20,
        )
        if r.returncode != 0:
            return 0
        try:
            return int(json.loads(r.stdout).get("selection_pixels", 0))
        except (ValueError, TypeError):
            return 0

    def input_source(self) -> Dict[str, Any]:
        if not self.binary:
            return {"id": None, "ascii_capable": True}
        r = run_cmd([str(self.binary), "--input-source"], timeout=10)
        if r.returncode != 0:
            return {"id": None, "ascii_capable": True}
        try:
            data = json.loads(r.stdout)
            return data if isinstance(data, dict) else {"id": None, "ascii_capable": True}
        except ValueError:
            return {"id": None, "ascii_capable": True}

    def select_input_source(self, target: str) -> Dict[str, Any]:
        if not self.binary or not target:
            return {"ok": False, "id": None, "status": -1}
        r = run_cmd([str(self.binary), "--select-input-source", target], timeout=10)
        try:
            data = json.loads(r.stdout)
            if isinstance(data, dict):
                return data
        except ValueError:
            pass
        return {"ok": r.returncode == 0, "id": None, "status": r.returncode}

    def click_window_norm(self, win: Dict[str, Any], nx: float, ny: float) -> bool:
        if not self.binary or not all(win.get(k) is not None for k in ("x", "y", "w", "h")):
            return False
        sx = float(win["x"]) + float(win["w"]) * nx
        sy = float(win["y"]) + float(win["h"]) * ny
        r = run_cmd([str(self.binary), "--click", f"{sx:.1f}", f"{sy:.1f}"], timeout=10)
        return r.returncode == 0


def capture_window_by_pid(
    helper: MacHelper,
    pid: int,
    out_png: Path,
    local_tmp: Path,
) -> Tuple[bool, Dict[str, Any], str]:
    """Capture ONLY the isolated Okilum PID's window via local APFS temp file."""
    out_png.parent.mkdir(parents=True, exist_ok=True)
    target_png = local_tmp / out_png.name
    if target_png.exists():
        try:
            target_png.unlink()
        except OSError:
            pass

    win = helper.find_window_by_pid(pid)
    if win.get("found") and win.get("window_id"):
        wid = str(win["window_id"])
        err_msg = ""
        try:
            r = run_cmd(["screencapture", "-x", "-o", "-l", wid, str(target_png)], timeout=15)
            if r.returncode == 0 and target_png.is_file() and target_png.stat().st_size > 1024:
                shutil.copyfile(target_png, out_png)
                return True, win, ""
            err_msg = r.stderr.strip()
        except subprocess.TimeoutExpired:
            err_msg = "screencapture -l timed out after 15s"

        if all(win.get(k) is not None for k in ("x", "y", "w", "h")):
            rect = f"{int(win['x'])},{int(win['y'])},{int(win['w'])},{int(win['h'])}"
            try:
                r2 = run_cmd(["screencapture", "-x", "-R", rect, str(target_png)], timeout=15)
                if r2.returncode == 0 and target_png.is_file() and target_png.stat().st_size > 1024:
                    shutil.copyfile(target_png, out_png)
                    return True, win, ""
                err_msg = err_msg or r2.stderr.strip()
            except subprocess.TimeoutExpired:
                err_msg = err_msg or "screencapture -R timed out after 15s"
        return False, win, (err_msg or "screencapture failed (Screen Recording permission may be missing)")
    return False, win, f"Isolated Okilum window (pid={pid}) not found on screen"


def deep_link_for_note(vault_path: Path, rel_note: str) -> str:
    vault_name = urllib.parse.quote(vault_path.name, safe="")
    parts = [urllib.parse.quote(p, safe="") for p in rel_note.lstrip("/").split("/")]
    return f"okilum://v/{vault_name}/" + "/".join(parts)


def wait_for_launch_metrics(
    diag_log: Path,
    offset: int,
    helper: MacHelper,
    pid: int,
    t0: float,
    timeout_s: float = 25.0,
) -> Dict[str, Any]:
    """Poll the isolated profile's `reader-diagnostic.log` and window server."""
    deadline = t0 + timeout_s
    wall_window_ms: Optional[float] = None
    wall_first_frame_ms: Optional[float] = None
    wall_note_visible_ms: Optional[float] = None
    trace: Dict[str, Any] = {}

    while time.monotonic() < deadline:
        now = time.monotonic()
        if wall_window_ms is None:
            win = helper.find_window_by_pid(pid)
            if win.get("found"):
                wall_window_ms = round((now - t0) * 1000.0, 1)

        lines = read_lines_from_offset(diag_log, offset)
        if lines:
            trace = lib.parse_diagnostic_tail(lines)
            if wall_first_frame_ms is None and trace.get("first_frame_ms") is not None:
                wall_first_frame_ms = round((now - t0) * 1000.0, 1)
            if wall_note_visible_ms is None and trace.get("note_visible_ms") is not None:
                wall_note_visible_ms = round((now - t0) * 1000.0, 1)
            if (
                wall_window_ms is not None
                and trace.get("first_frame_ms") is not None
                and trace.get("note_visible_ms") is not None
            ):
                break
        time.sleep(0.15)

    return {
        "wall_window_ms": wall_window_ms,
        "wall_first_frame_ms": wall_first_frame_ms,
        "wall_note_visible_ms": wall_note_visible_ms,
        "first_frame_ms": trace.get("first_frame_ms"),
        "reader_first_paint_ms": trace.get("reader_first_paint_ms"),
        "document_first_paint_ms": trace.get("document_first_paint_ms"),
        "inventory_first_paint_ms": trace.get("inventory_first_paint_ms"),
        "note_visible_ms": trace.get("note_visible_ms"),
        "launch_id": trace.get("launch_id"),
        "phases": trace.get("phases") or {},
    }


def ocr_text_joined(lines: List[Dict[str, Any]]) -> str:
    return "\n".join(str(item.get("text") or "") for item in lines)


def ensure_ascii_input_source(helper: Any) -> Tuple[Optional[str], Dict[str, Any]]:
    """Temporarily switch to an ASCII-capable layout when a non-Latin one is active (#3816).

    Returns `(restore_id, info_dict)`. Callers must pass `restore_id` back to
    `helper.select_input_source` in a `finally:` block whenever it is not None.
    """
    initial = helper.input_source() or {}
    initial_id = initial.get("id")
    ascii_capable = initial.get("ascii_capable")
    info: Dict[str, Any] = {
        "initial": initial_id,
        "ascii_capable": ascii_capable,
        "switched": False,
    }
    if initial_id and ascii_capable is False:
        selected = helper.select_input_source("ascii") or {}
        switched = bool(selected.get("ok"))
        info["switched"] = switched
        info["switched_to"] = selected.get("id")
        if switched:
            return str(initial_id), info
    return None, info


def wait_until(
    check: Callable[[], Tuple[bool, Any]],
    timeout_s: float,
    interval_s: float = 0.25,
) -> Tuple[bool, Any]:
    """Call `check` until it reports True or `timeout_s` passes; return its last result.

    The last check starts at the deadline, never after it.
    """
    deadline = time.monotonic() + timeout_s
    while True:
        ok, value = check()
        left = deadline - time.monotonic()
        if ok or left <= 0:
            return ok, value
        time.sleep(min(interval_s, left))


Ocr = List[Dict[str, Any]]
Frame = Tuple[bool, Dict[str, Any], str, Ocr]


class OpenFilesStep:
    """Step 02: from the start view to the file tree, with All files chosen.

    Records every wait and click in order (`events`), and keeps the frame and
    the sidebar's OCR lines before each click and at each timeout.
    """

    def __init__(
        self,
        png: Path,
        *,
        snap_ocr: Callable[[Path], Frame],
        snap_until: Callable[..., Tuple[bool, bool, Dict[str, Any], str, Ocr]],
        click: Callable[[Dict[str, Any], float, float], bool],
        reveal_sidebar: Callable[[], Any],
        probe: Callable[[], Dict[str, Any]],
        started: float,
    ) -> None:
        self.png = png
        self._snap_until = snap_until
        self._click = click
        self._reveal_sidebar = reveal_sidebar
        self._probe = probe
        self._started = started
        self.events: List[Dict[str, Any]] = []
        self.frames: List[Path] = []
        self.all_files_clicked = False
        self.cap_ok, self.win, self.err, self.ocr = snap_ocr(png)

    def _at_ms(self) -> float:
        return round((time.monotonic() - self._started) * 1000.0, 1)

    def _keep_frame(self, name: str) -> Dict[str, Any]:
        kept: Dict[str, Any] = {
            "view": lib.sidebar_view(self.ocr),
            "sidebar": lib.sidebar_lines(self.ocr),
        }
        frame = self.png.with_name(f"02-{len(self.frames) + 1}-{name}.png")
        # Without a capture the file on disk is an older frame.
        if self.cap_ok:
            try:
                shutil.copyfile(self.png, frame)
                self.frames.append(frame)
                kept["frame"] = frame.name
            except OSError as error:
                kept["frame_error"] = str(error)
        else:
            kept["frame_error"] = self.err
        return kept

    def click(self, name: str, at: Tuple[float, float]) -> bool:
        event = {"event": "click", "name": name, "at_ms": self._at_ms(), "x": at[0], "y": at[1]}
        event["sent"] = bool(self._click(self.win, *at))
        # After the click, so that keeping the frame does not delay it.
        event.update(self._keep_frame(f"before-{name}"))
        self.events.append(event)
        return event["sent"]

    def wait(
        self, name: str, cond: Callable[[Ocr], bool], limit_s: float, settle_s: float = 0.3
    ) -> bool:
        polls = 0

        def counted(ocr: Ocr) -> bool:
            nonlocal polls
            polls += 1
            return cond(ocr)

        at_ms = self._at_ms()
        met, self.cap_ok, self.win, self.err, self.ocr = self._snap_until(
            self.png, counted, limit_s, settle_s=settle_s
        )
        event: Dict[str, Any] = {
            "event": "wait",
            "name": name,
            "at_ms": at_ms,
            "limit_s": limit_s,
            "waited_ms": round(self._at_ms() - at_ms, 1),
            "polls": polls,
            "met": met,
        }
        if not met:
            event.update(self._keep_frame(f"timeout-{name}"))
            event.update(self._probe())
        self.events.append(event)
        return met

    def run(self, *, has_areas: bool, vault_tops: Any) -> None:
        files_btn = lib.find_header_files_button(self.ocr)
        if files_btn is not None:
            self.click("files", files_btn)
            # Wait for Files mode before judging the sidebar: a stale frame
            # without the Tree tab would toggle an open sidebar closed.
            self.wait("files-mode", lambda o: lib.find_header_files_button(o) is None, 5.0)
        if (
            lib.find_sidebar_tree_tab(self.ocr) is None
            and lib.find_sidebar_all_files(self.ocr) is None
        ):
            self.events.append({"event": "shortcut", "name": "sidebar", "at_ms": self._at_ms()})
            self._reveal_sidebar()
            self.wait(
                "sidebar",
                lambda o: lib.find_sidebar_tree_tab(o) is not None
                or lib.find_sidebar_all_files(o) is not None,
                5.0,
            )
        if has_areas and lib.find_sidebar_tree_tab(self.ocr) is not None:
            # Files or the shortcut only reveals the tree until the window
            # closes. Return to the areas to choose All files from there.
            self.wait("areas-row", lambda o: lib.find_sidebar_areas(o) is not None, 10.0)
            areas_row = lib.find_sidebar_areas(self.ocr)
            if areas_row is not None:
                self.click("areas", areas_row)
                self.wait(
                    "all-files-row", lambda o: lib.find_sidebar_all_files(o) is not None, 5.0
                )
        all_files = lib.find_sidebar_all_files(self.ocr)
        if lib.find_sidebar_tree_tab(self.ocr) is None and all_files is not None:
            # A lifecycle vault opens on its areas. Choose All files as a
            # user does: that choice, unlike a reveal, survives the
            # restart that step 08c checks.
            self.all_files_clicked = self.click("all-files", all_files)
            self.wait("tree-tab", lambda o: lib.find_sidebar_tree_tab(o) is not None, 5.0)
        tree_tab = lib.find_sidebar_tree_tab(self.ocr)
        if tree_tab is not None:
            self.click("tree-tab", tree_tab)
            self.wait(
                "tree-rows",
                lambda o: lib.tree_sidebar_has_vault_tops(o, vault_tops),
                6.0,
                settle_s=0.6,
            )

    def cause(self) -> str:
        """The clicks not sent and the waits that ran out, for the step's summary."""
        found: List[str] = []
        previous: Dict[str, Any] = {}
        for event in self.events:
            if event["event"] == "click" and not event["sent"]:
                found.append(f"click on {event['name']} not sent")
            elif event["event"] == "wait" and not event["met"]:
                text = f"{event['name']} not seen in {event['limit_s']:g} s"
                if previous.get("event") == "click":
                    text += f" after the click on {previous['name']}"
                found.append(f"{text} (sidebar: {event['view']})")
            previous = event
        return "; ".join(found)


def parse_args(argv: Optional[List[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description="Daily macOS isolated-profile smoke test of the installed Okilum app.")
    ap.add_argument("--app", help="Path to Okilum.app (default: ~/Applications/Okilum.app or /Applications/Okilum.app)")
    ap.add_argument("--vault", required=True, help="Path to the real target vault directory (read-only usage)")
    ap.add_argument("--note", required=True, help="Vault-relative note path to open and verify (H1 != filename recommended)")
    ap.add_argument("--note-marker", help="Text expected in OCR when --note is visible")
    ap.add_argument("--search-query", help="Search query for Quick Switcher (default: stem of --note)")
    ap.add_argument("--search-marker", help="Expected text in Quick Switcher OCR (default: --search-query)")
    ap.add_argument("--output-dir", required=True, help="Directory for screenshots and result.json")
    ap.add_argument("--profile-dir", help="Optional explicit isolated OKILUM_STATE_DIR (must NOT be the live profile)")
    ap.add_argument("--min-idle-s", type=float, default=0.0, help="Refuse to run GUI steps if HID idle < N s")
    ap.add_argument("--max-first-frame-ms", type=float, default=None, help="Optional cold-start first-frame gate in ms")
    ap.add_argument("--max-note-visible-ms", type=float, default=None, help="Optional cold-start note-visible gate in ms")
    ap.add_argument("--dry-run", action="store_true", help="Preflight only (build-info, permissions, idle); no GUI")
    return ap.parse_args(argv)


def main(argv: Optional[List[str]] = None) -> int:
    if sys.platform != "darwin":
        print("macos_smoke.py must run on macOS (darwin).", file=sys.stderr)
        return 2

    args = parse_args(argv)
    out_dir = Path(args.output_dir).expanduser()
    out_dir.mkdir(parents=True, exist_ok=True)
    vault_path = Path(args.vault).expanduser().resolve()

    note_rel = args.note.lstrip("/")
    note_marker = args.note_marker or Path(note_rel).stem
    search_query = args.search_query or Path(note_rel).stem
    search_marker = args.search_marker or search_query

    started_utc = dt.datetime.now(dt.timezone.utc).isoformat()
    result: Dict[str, Any] = {
        "schema": 2,
        "profile_mode": "isolated",
        "started_utc": started_utc,
        "finished_utc": None,
        "status": None,
        "blocked_reason": None,
        "app_path": None,
        "build_info": {},
        "permissions": {},
        "hid_idle_s": hid_idle_seconds(),
        "vault": str(vault_path),
        "note": note_rel,
        "output_dir": str(out_dir),
        "steps": [],
    }

    def save_result() -> None:
        result["finished_utc"] = dt.datetime.now(dt.timezone.utc).isoformat()
        result["status"] = lib.overall_status(result)
        result["summary_line"] = lib.summarize_result(result)
        (out_dir / "result.json").write_text(
            json.dumps(result, indent=2, ensure_ascii=False) + "\n",
            encoding="utf-8",
        )

    app_path = detect_installed_app(args.app)
    if not app_path:
        result["blocked_reason"] = "Installed Okilum.app not found in ~/Applications or /Applications"
        save_result()
        print(result["summary_line"])
        return 2

    exe_path = find_app_executable(app_path)
    result["app_path"] = str(app_path)

    bi_proc = run_cmd([str(exe_path), "--build-info"], timeout=15)
    result["build_info"] = lib.parse_build_info(bi_proc.stdout)

    if not vault_path.is_dir():
        result["blocked_reason"] = f"Target vault directory not found: {vault_path}"
        save_result()
        print(result["summary_line"])
        return 2

    if args.profile_dir:
        explicit_profile = Path(args.profile_dir).expanduser().resolve()
        if explicit_profile == LIVE_STATE_DIR:
            result["blocked_reason"] = "Refusing to use the live Okilum state directory; an isolated profile is required"
            save_result()
            print(result["summary_line"])
            return 2

    with tempfile.TemporaryDirectory(prefix="okilum-m4-smoke-") as tmp_str:
        tmp_dir = Path(tmp_str)
        profile_dir = (
            Path(args.profile_dir).expanduser().resolve()
            if args.profile_dir
            else (tmp_dir / "isolated-profile").resolve()
        )
        diag_log = profile_dir / "reader-diagnostic.log"
        cap_tmp = tmp_dir / "captures"
        cap_tmp.mkdir(parents=True, exist_ok=True)

        helper_bin = compile_swift_helper(tmp_dir)
        helper = MacHelper(helper_bin)
        result["ocr_attempts"] = helper.ocr_attempts
        perms = helper.check_permissions()
        result["permissions"] = perms

        if args.dry_run:
            result["status"] = "GREEN" if perms.get("accessibility") else "BLOCKED"
            if not perms.get("accessibility"):
                result["blocked_reason"] = perms.get("remediation")
            save_result()
            print(json.dumps(result, indent=2, ensure_ascii=False))
            return 0 if result["status"] == "GREEN" else 2

        if args.min_idle_s > 0:
            idle_now = result["hid_idle_s"]
            if idle_now is None or idle_now < args.min_idle_s:
                result["blocked_reason"] = (
                    f"user_active (HID idle {idle_now}s < min {args.min_idle_s}s)"
                )
                save_result()
                print(result["summary_line"])
                return 2

        if perms.get("screen_recording") is False:
            result["blocked_reason"] = (
                "Screen Recording permission denied: " + str(perms.get("remediation") or "")
            )
            save_result()
            print(result["summary_line"])
            return 2

        prev_frontmost = frontmost_app_name()
        ax_ok = bool(perms.get("accessibility"))
        prev_input_source, input_source_info = ensure_ascii_input_source(helper)
        result["input_source"] = input_source_info
        seeded_drafts, deleted_draft_file = seed_isolated_profile(profile_dir)
        iso_env = dict(os.environ)
        iso_env["OKILUM_STATE_DIR"] = str(profile_dir)

        active_proc: Optional[subprocess.Popen] = None

        def launch_isolated(extra_args: List[str]) -> subprocess.Popen:
            return subprocess.Popen(
                [str(exe_path), *extra_args],
                env=iso_env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                start_new_session=True,
            )

        def forward_isolated(extra_args: List[str]) -> subprocess.CompletedProcess:
            return run_cmd([str(exe_path), *extra_args], timeout=15, env=iso_env)

        def snap(dest: Path) -> Tuple[bool, Dict[str, Any], str]:
            if active_proc is None:
                return False, {"found": False}, "No active isolated Okilum process"
            return capture_window_by_pid(helper, active_proc.pid, dest, local_tmp=cap_tmp)

        def add_step(
            step_id: str,
            status: str,
            summary: str,
            *,
            screenshot: Optional[Path] = None,
            extra_screenshots: Optional[List[Path]] = None,
            timings_ms: Optional[Dict[str, Any]] = None,
            details: Optional[Dict[str, Any]] = None,
        ) -> None:
            entry: Dict[str, Any] = {
                "id": step_id,
                "status": status,
                "summary": summary,
            }
            if screenshot and screenshot.is_file():
                entry["screenshot"] = screenshot.name
            if extra_screenshots:
                entry["extra_screenshots"] = [p.name for p in extra_screenshots if p.is_file()]
            if timings_ms:
                entry["timings_ms"] = timings_ms
            if details:
                entry["details"] = details
            result["steps"].append(entry)

        vault_top_names = sorted(
            p.name for p in vault_path.iterdir() if not p.name.startswith(".")
        )
        vault_top_low = {n.lower() for n in vault_top_names}
        note_url = deep_link_for_note(vault_path, note_rel)

        pre_quit_header = ""
        pre_quit_selection_px = 0

        def read_layout() -> Dict[str, Any]:
            return lib.find_vault_layout(
                read_json_file(profile_dir / "reader-ui.json") or {}, str(vault_path)
            ) or {}

        def current_note() -> str:
            """The note the window shows, from reader-ui.json (rewritten on every note change)."""
            return lib.layout_note(read_json_file(profile_dir / "reader-ui.json"), str(vault_path))

        def open_windows_note() -> str:
            notes = (read_json_file(profile_dir / "open-windows.json") or {}).get("notes") or []
            return str(notes[-1]).lstrip("/") if notes else ""

        def snap_ocr(
            dest: Path, crop: Optional[Tuple[float, float, float, float]] = None
        ) -> Tuple[bool, Dict[str, Any], str, List[Dict[str, Any]]]:
            cap_ok, win, err = snap(dest)
            return cap_ok, win, err, (helper.ocr(dest, crop=crop) if cap_ok else [])

        def snap_until(
            dest: Path,
            cond: Callable[[List[Dict[str, Any]]], bool],
            timeout_s: float,
            *,
            crop: Optional[Tuple[float, float, float, float]] = None,
            settle_s: float = 0.3,
        ) -> Tuple[bool, bool, Dict[str, Any], str, List[Dict[str, Any]]]:
            """Re-capture until `cond(ocr)` holds or the timeout passes (last frame kept)."""
            time.sleep(settle_s)

            def check() -> Tuple[bool, Any]:
                frame = snap_ocr(dest, crop)
                return frame[0] and cond(frame[3]), frame

            met, (cap_ok, win, err, ocr) = wait_until(check, timeout_s)
            return met, cap_ok, win, err, ocr

        def focus_restart_note() -> None:
            send_key_code_pid(active_proc.pid, KEY_CODE_L, ["command", "shift"])
            time.sleep(1.0)
            if Path(note_rel).stem == "@index":
                # reader-ui.json lags the reveal by its write debounce: wait for the
                # cursor to land on the folder or the note before deciding.
                _, need_down = wait_until(
                    lambda: (lambda d: (d is not None, d))(
                        lib.restart_tree_cursor_down(read_layout(), note_rel)
                    ),
                    3.0,
                )
                if need_down:
                    # Reveal selects the folder for an index note. Focus its visible
                    # index row without invoking Return, which starts a rename.
                    send_key_code_pid(active_proc.pid, 125)  # Down
                    time.sleep(0.3)

        try:
            # ------------------------------------------------------------------
            # Step 1: Cold start on isolated profile pointed at real Grove vault
            # ------------------------------------------------------------------
            diag_offset = file_size(diag_log)
            t0 = time.monotonic()
            active_proc = launch_isolated(["--vault", str(vault_path)])
            metrics = wait_for_launch_metrics(
                diag_log, diag_offset, helper, active_proc.pid, t0, timeout_s=25.0
            )
            time.sleep(1.5)
            activate_pid(active_proc.pid)
            png1 = out_dir / "01-cold-start.png"
            cap1_ok, win1, cap1_err = snap(png1)
            ocr1 = helper.ocr(png1) if cap1_ok else []

            ff = metrics.get("first_frame_ms") or metrics.get("wall_first_frame_ms")
            nv = metrics.get("note_visible_ms") or metrics.get("wall_note_visible_ms")
            step1_fail: List[str] = []
            if not pid_alive(active_proc.pid):
                step1_fail.append(f"isolated process exited early (rc={active_proc.poll()})")
            if not win1.get("found"):
                step1_fail.append("window not visible after cold start")
            if not cap1_ok:
                step1_fail.append(f"screenshot failed: {cap1_err}")
            if ff is None:
                step1_fail.append("first_frame trace not observed")
            if args.max_first_frame_ms is not None and ff is not None and float(ff) > args.max_first_frame_ms:
                step1_fail.append(f"first_frame {ff}ms > budget {args.max_first_frame_ms}ms")
            if args.max_note_visible_ms is not None and nv is not None and float(nv) > args.max_note_visible_ms:
                step1_fail.append(f"note_visible {nv}ms > budget {args.max_note_visible_ms}ms")

            add_step(
                "01-cold-start",
                "PASS" if not step1_fail else "FAIL",
                (
                    f"first_frame={ff}ms, note_visible={nv}ms"
                    if not step1_fail
                    else "; ".join(step1_fail)
                ),
                screenshot=png1,
                timings_ms={
                    "first_frame_ms": metrics.get("first_frame_ms"),
                    "reader_first_paint_ms": metrics.get("reader_first_paint_ms"),
                    "document_first_paint_ms": metrics.get("document_first_paint_ms"),
                    "inventory_first_paint_ms": metrics.get("inventory_first_paint_ms"),
                    "note_visible_ms": metrics.get("note_visible_ms"),
                    "wall_window_ms": metrics.get("wall_window_ms"),
                    "wall_first_frame_ms": metrics.get("wall_first_frame_ms"),
                    "wall_note_visible_ms": metrics.get("wall_note_visible_ms"),
                },
                details={
                    "launch_id": metrics.get("launch_id"),
                    "isolated_pid": active_proc.pid,
                    "phases": metrics.get("phases"),
                    "ocr_sample": [l.get("text") for l in ocr1[:12]],
                },
            )

            # ------------------------------------------------------------------
            # Step 2: Open Grove vault in Files mode with Tree sidebar visible
            # ------------------------------------------------------------------
            t2 = time.monotonic()
            activate_pid(active_proc.pid)
            png2 = out_dir / "02-open-grove-files.png"
            has_areas = lib.vault_has_areas(vault_path)
            step2 = OpenFilesStep(
                png2,
                snap_ocr=snap_ocr,
                snap_until=snap_until,
                click=helper.click_window_norm,
                reveal_sidebar=lambda: send_key_code_pid(
                    active_proc.pid, 42, ["command", "shift"]
                ),
                probe=lambda: {
                    "app_frontmost": frontmost_pid() == active_proc.pid,
                    "saved_choice": lib.saved_sidebar_choice(profile_dir, vault_path),
                },
                started=t2,
            )
            if ax_ok:
                step2.run(has_areas=has_areas, vault_tops=vault_top_low)
            cap2_ok, ocr2 = step2.cap_ok, step2.ocr
            opened_from_areas = step2.all_files_clicked

            text2 = ocr_text_joined(ocr2)
            in_proj2 = lib.find_header_files_button(ocr2) is not None
            sidebar_visible2 = lib.find_sidebar_tree_tab(ocr2) is not None
            tree_populated = lib.tree_sidebar_has_vault_tops(ocr2, vault_top_low)

            ow2 = read_json_file(profile_dir / "open-windows.json") or {}
            roots2 = [lib.normalize_path(str(r)) for r in (ow2.get("roots") or [])]
            # The note shown before step 03; step 05 returns to it when the search
            # target is already open, so opening the result must change the note.
            startup_note = current_note() or open_windows_note()
            vault_open = (
                lib.normalize_path(str(vault_path)) in roots2
                or vault_path.name.lower() in text2.lower()
            )
            # Without that choice step 08c fails later for a reason of its own.
            all_files_chosen = opened_from_areas or not has_areas or not ax_ok
            step2_ok = (
                cap2_ok
                and vault_open
                and not in_proj2
                and sidebar_visible2
                and tree_populated
                and all_files_chosen
            )
            add_step(
                "02-open-grove-files",
                "PASS" if step2_ok else "FAIL",
                (
                    f"vault={vault_path.name} open in Files (sidebar={sidebar_visible2})"
                    if step2_ok
                    else f"Files mode not confirmed (vault_open={vault_open}, in_project={in_proj2}, tree_populated={tree_populated}, all_files_chosen={all_files_chosen})"
                    + (f": {step2.cause()}" if step2.cause() else "")
                ),
                screenshot=png2,
                extra_screenshots=step2.frames,
                timings_ms={"step_ms": round((time.monotonic() - t2) * 1000.0, 1)},
                details={
                    "open_windows_roots": roots2,
                    "startup_note": startup_note,
                    "in_project_mode": in_proj2,
                    "tree_populated": tree_populated,
                    "sidebar_visible": sidebar_visible2,
                    "opened_from_areas": opened_from_areas,
                    "saved_choice": lib.saved_sidebar_choice(profile_dir, vault_path),
                    "events": step2.events,
                    "ocr_lines": len(ocr2),
                },
            )

            # ------------------------------------------------------------------
            # Step 3: Open a known note in Grove
            # ------------------------------------------------------------------
            t3 = time.monotonic()
            open_note_proc = forward_isolated([note_url])
            activate_pid(active_proc.pid)
            # open-windows.json does not change on a note switch inside a window;
            # reader-ui.json records the shown note ~250 ms after every change.
            def note_state3() -> Tuple[bool, Any]:
                ow = read_json_file(profile_dir / "open-windows.json") or {}
                return (
                    lib.note_path_in_open_windows(ow, note_rel) or current_note() == note_rel,
                    ow,
                )

            note_visible, ow3 = wait_until(note_state3, 8.0)
            png3 = out_dir / "03-open-note.png"
            _, cap3_ok, _win3, cap3_err, ocr3 = snap_until(
                png3,
                lambda o: lib.note_open_confirmed(
                    open_windows=ow3,
                    ocr_text=ocr_text_joined(o),
                    note_rel=note_rel,
                    note_marker=note_marker,
                ),
                5.0,
                settle_s=0.0,
            )
            text3 = ocr_text_joined(ocr3)
            notes3 = [
                str(n).lstrip("/").replace("\\", "/") for n in (ow3.get("notes") or [])
            ]
            if not note_visible:
                note_visible = lib.note_open_confirmed(
                    open_windows=ow3,
                    ocr_text=text3,
                    note_rel=note_rel,
                    note_marker=note_marker,
                )
            step3_ok = cap3_ok and open_note_proc.returncode == 0 and note_visible
            add_step(
                "03-open-note",
                "PASS" if step3_ok else "FAIL",
                (
                    f"opened {note_rel}"
                    if step3_ok
                    else f"note {note_rel} not confirmed (rc={open_note_proc.returncode}, notes={notes3})"
                ),
                screenshot=png3,
                timings_ms={"step_ms": round((time.monotonic() - t3) * 1000.0, 1)},
                details={
                    "url": note_url,
                    "open_windows_notes": notes3,
                    "layout_note": current_note(),
                    "marker": note_marker,
                },
            )

            # ------------------------------------------------------------------
            # Step 4: Tree view — check Open / Drafts titles by OCR (#3647)
            # ------------------------------------------------------------------
            t4 = time.monotonic()
            png4 = out_dir / "04-drafts-titles.png"
            png4_crop = out_dir / "04-drafts-section.png"
            cap4_ok, win4, cap4_err = snap(png4)
            drafts_ocr_lines: List[Dict[str, Any]] = []

            def drafts_heading(o: List[Dict[str, Any]]) -> bool:
                return lib.validate_drafts_ocr(
                    o, expected_drafts_min=1, stop_labels=vault_top_names
                )["heading_found"]

            if cap4_ok:
                ocr4_full = helper.ocr(png4)
                files_btn4 = lib.find_header_files_button(ocr4_full)
                if ax_ok and files_btn4 is not None:
                    helper.click_window_norm(win4, files_btn4[0], files_btn4[1])
                    snap_until(png4, lambda o: lib.find_header_files_button(o) is None, 5.0)
                # Give a late sidebar repaint a chance before toggling anything below.
                _, cap4_ok, win4, cap4_err, drafts_ocr_lines = snap_until(
                    png4,
                    drafts_heading if seeded_drafts > 0 else (lambda o: True),
                    3.0,
                    crop=SIDEBAR_CROP,
                    settle_s=0.0,
                )
                helper.crop_save(png4, png4_crop, SIDEBAR_CROP)
                check4 = lib.validate_drafts_ocr(
                    drafts_ocr_lines,
                    expected_drafts_min=1 if seeded_drafts > 0 else 0,
                    stop_labels=vault_top_names,
                )
                if not check4["heading_found"] and seeded_drafts > 0 and ax_ok:
                    # Only toggle Notes sidebar if it looks closed (no Vault Index / vault folder visible).
                    crop_joined4 = "\n".join(str(l.get("text") or "").lower() for l in drafts_ocr_lines)
                    sidebar_looks_open4 = (
                        "vault index" in crop_joined4
                        or any(n in crop_joined4 for n in vault_top_low)
                    )
                    if not sidebar_looks_open4:
                        send_key_code_pid(active_proc.pid, 42, ["command", "shift"])
                    else:
                        click_menu_item_pid(active_proc.pid, "View", "Now / Tree")
                    _, cap4_ok, win4, cap4_err, drafts_ocr_lines = snap_until(
                        png4, drafts_heading, 5.0, crop=SIDEBAR_CROP, settle_s=0.6
                    )
                    if cap4_ok:
                        helper.crop_save(png4, png4_crop, SIDEBAR_CROP)
                        check4 = lib.validate_drafts_ocr(
                            drafts_ocr_lines,
                            expected_drafts_min=1,
                            stop_labels=vault_top_names,
                        )
            else:
                check4 = {
                    "ok": False,
                    "heading_found": False,
                    "entries": [],
                    "bad_entries": [],
                    "reason": f"screenshot failed: {cap4_err}",
                }

            add_step(
                "04-drafts-titles",
                "PASS" if (cap4_ok and check4["ok"]) else "FAIL",
                check4["reason"],
                screenshot=png4,
                extra_screenshots=[png4_crop],
                timings_ms={"step_ms": round((time.monotonic() - t4) * 1000.0, 1)},
                details={
                    "seeded_drafts": seeded_drafts,
                    "heading_found": check4["heading_found"],
                    "entries": check4["entries"],
                    "bad_entries": check4["bad_entries"],
                    "sidebar_ocr_raw": [l.get("text") for l in drafts_ocr_lines],
                },
            )

            # ------------------------------------------------------------------
            # Step 5: Find a note via Quick Switcher (Cmd+K) and via Tree
            # ------------------------------------------------------------------
            t5 = time.monotonic()
            png5a = out_dir / "05a-quick-switcher.png"
            png5b = out_dir / "05b-tree-navigation.png"
            (out_dir / "05a-after-open.png").unlink(missing_ok=True)  # stale from an earlier run
            if not ax_ok:
                add_step(
                    "05-find-note-search-and-tree",
                    "BLOCKED",
                    f"Accessibility permission required ({perms.get('accessibility_error') or 'AXIsProcessTrusted=false'})",
                    timings_ms={"step_ms": round((time.monotonic() - t5) * 1000.0, 1)},
                    details={"remediation": perms.get("remediation")},
                )
            else:
                def dismiss_search_palette() -> None:
                    send_key_code_pid(active_proc.pid, 53)  # Escape
                    time.sleep(0.35)

                def palette_shown(o: List[Dict[str, Any]]) -> bool:
                    return lib.quick_switcher_palette_visible(ocr_text_joined(o))

                def query_shown(o: List[Dict[str, Any]]) -> bool:
                    return palette_shown(o) and lib.quick_switcher_query_visible(
                        ocr_text_joined(o), search_query
                    )

                def palette_attempt() -> Tuple[
                    bool, str, bool, str, List[Dict[str, Any]], bool, bool, str, bool
                ]:
                    ok_k_local, err_k_local = send_key_code_pid(
                        active_proc.pid, KEY_CODE_K, ["command"]
                    )
                    _, cap_ok, _, cap_err, ocr_local = snap_until(png5a, palette_shown, 5.0)
                    palette = cap_ok and palette_shown(ocr_local)
                    if not palette:
                        return ok_k_local, err_k_local, True, "", ocr_local, False, cap_ok, cap_err, False
                    ok_type_local, err_type_local = send_keystroke_pid(active_proc.pid, search_query)
                    _, cap_ok, _, cap_err, ocr_local = snap_until(png5a, query_shown, 5.0)
                    # Full-window OCR may merge the title with nearby text after typing.
                    # Check the same frame's header before giving up on the palette.
                    if cap_ok and not palette_shown(ocr_local):
                        ocr_local = ocr_local + helper.ocr(png5a, crop=HEADER_CROP)
                    palette = cap_ok and palette_shown(ocr_local)
                    typed = cap_ok and query_shown(ocr_local)
                    return (
                        ok_k_local, err_k_local, ok_type_local, err_type_local,
                        ocr_local, palette, cap_ok, cap_err, typed,
                    )

                def open_quick_switcher_and_type() -> Tuple[
                    bool, str, bool, str, List[Dict[str, Any]], bool, bool, str
                ]:
                    (
                        ok_k_local, err_k_local, ok_type_local, err_type_local,
                        ocr_local, palette, cap_ok, cap_err, typed_ok,
                    ) = palette_attempt()
                    if palette and not typed_ok:
                        dismiss_search_palette()
                        (
                            ok_k_retry, err_k_retry, ok_type_retry, err_type_retry,
                            ocr_local, palette, cap_ok, cap_err, typed_ok,
                        ) = palette_attempt()
                        ok_k_local = ok_k_local and ok_k_retry
                        err_k_local = err_k_local or err_k_retry
                        if not palette:
                            ok_type_local, err_type_local = False, "palette missing on retry"
                        else:
                            ok_type_local = ok_type_retry
                            err_type_local = err_type_retry or err_type_local
                            if not typed_ok:
                                ok_type_local = False
                                err_type_local = (
                                    err_type_local
                                    or f"search query {search_query!r} not visible in palette OCR after retry"
                                )
                    return (
                        ok_k_local,
                        err_k_local,
                        ok_type_local,
                        err_type_local,
                        ocr_local,
                        palette,
                        cap_ok,
                        cap_err,
                    )

                expected_stem = Path(search_query).stem.casefold()
                # Opening a result proves nothing when that note is already shown (it
                # is, after step 03): first return to the startup note.
                switched_away = False
                if (
                    Path(current_note()).stem.casefold() == expected_stem
                    and startup_note
                    and Path(startup_note).stem.casefold() != expected_stem
                ):
                    forward_isolated([deep_link_for_note(vault_path, startup_note)])
                    activate_pid(active_proc.pid)
                    switched_away, _ = wait_until(
                        lambda: (current_note() == startup_note, None), 8.0
                    )
                before_note5 = current_note()
                before_ow_note5 = open_windows_note()
                # Also read the header, in case reader-ui.json lags the real note.
                cap_hdr5, _, _, header_ocr5 = snap_ocr(png5a, HEADER_CROP)
                header_before_target5 = cap_hdr5 and lib.header_names_note(header_ocr5, note_rel)

                (
                    ok_k,
                    err_k,
                    ok_type,
                    err_type,
                    ocr5a,
                    palette_visible,
                    cap5a_ok,
                    cap5a_err,
                ) = open_quick_switcher_and_type()
                text5a = ocr_text_joined(ocr5a).casefold()
                if palette_visible and ok_type:
                    send_key_code_pid(active_proc.pid, KEY_CODE_4, ["command"])  # Files section
                    send_key_code_pid(active_proc.pid, 36)  # Open selected result
                search_found = False
                search_proof = ""
                after_note5 = ""
                if palette_visible and ok_type:
                    # Neither state file is rewritten instantly; poll for a change to
                    # a note with the expected stem.
                    def opened5() -> Tuple[bool, Any]:
                        after = current_note()
                        return (
                            lib.search_opened_note(
                                before_note=before_note5, after_note=after, expected_stem=expected_stem
                            )
                            or lib.search_opened_note(
                                before_note=before_ow_note5,
                                after_note=open_windows_note(),
                                expected_stem=expected_stem,
                            ),
                            after,
                        )

                    search_found, after_note5 = wait_until(opened5, 8.0)
                    if search_found:
                        search_proof = "state"
                    else:
                        png5a_after = out_dir / "05a-after-open.png"
                        target_is_query = Path(note_rel).stem.casefold() == expected_stem
                        before_is_target = (
                            Path(before_note5).stem.casefold() == expected_stem
                            or header_before_target5
                        )
                        if target_is_query and not before_is_target:
                            # A different note was shown before the search: the header
                            # must now name the target and the palette must be closed.
                            search_found, _, _, _, _ = snap_until(
                                png5a_after,
                                lambda o: lib.header_names_note(o, note_rel),
                                5.0,
                                crop=HEADER_CROP,
                                settle_s=0.0,
                            )
                            search_proof = "header" if search_found else ""
                        elif target_is_query:
                            # Could not switch away: the palette must be closed (a result
                            # was opened) and the breadcrumb must name the expected note.
                            search_found, _, _, _, _ = snap_until(
                                png5a_after,
                                lambda o: lib.search_result_open_confirmed(
                                    ocr_text_after=ocr_text_joined(o),
                                    expected_stem=expected_stem,
                                    note_rel=note_rel,
                                ),
                                5.0,
                                settle_s=0.0,
                            )
                            search_proof = "breadcrumb-unchanged-note" if search_found else ""
                if not search_found:
                    search_found = palette_visible and (
                        args.search_marker is not None
                        and search_marker.casefold() in text5a
                    )
                    search_proof = "palette-marker" if search_found else search_proof
                ok_tree, err_tree = send_key_code_pid(
                    active_proc.pid, KEY_CODE_L, ["command", "shift"]
                )
                time.sleep(0.9)
                cap5b_ok, _, cap5b_err = snap(png5b)
                ocr5b = helper.ocr(png5b, crop=SIDEBAR_CROP) if cap5b_ok else []
                tree_lines = [str(l.get("text") or "") for l in ocr5b if str(l.get("text") or "").strip()]

                step5_fails: List[str] = []
                if not ok_k:
                    step5_fails.append(f"Cmd+K failed: {err_k}")
                if not ok_type:
                    step5_fails.append(f"typing search query failed: {err_type}")
                if not cap5a_ok:
                    step5_fails.append(f"quick-switcher screenshot failed: {cap5a_err}")
                elif not palette_visible:
                    step5_fails.append("Quick Switcher did not open")
                elif not search_found:
                    step5_fails.append(f"Quick Switcher did not open a result for {search_query!r}")
                if not ok_tree:
                    step5_fails.append(f"Reveal in Tree failed: {err_tree}")
                if not cap5b_ok:
                    step5_fails.append(f"tree screenshot failed: {cap5b_err}")
                elif len(tree_lines) < 2:
                    step5_fails.append("Tree sidebar OCR showed fewer than 2 items")

                # The palette sits over the header strip, outside the sidebar crop.
                if cap5b_ok and lib.quick_switcher_palette_visible(
                    ocr_text_joined(helper.ocr(png5b, crop=HEADER_CROP))
                ):
                    dismiss_search_palette()
                    time.sleep(0.4)

                add_step(
                    "05-find-note-search-and-tree",
                    "PASS" if not step5_fails else "FAIL",
                    (
                        f"Quick Switcher matched {search_marker!r}; Tree showed {len(tree_lines)} items"
                        if not step5_fails
                        else "; ".join(step5_fails)
                    ),
                    screenshot=png5a,
                    extra_screenshots=[png5b, out_dir / "05a-after-open.png"],
                    timings_ms={"step_ms": round((time.monotonic() - t5) * 1000.0, 1)},
                    details={
                        "search_query": search_query,
                        "palette_visible": palette_visible,
                        "search_found": search_found,
                        "search_proof": search_proof,
                        "switched_away_to": startup_note if switched_away else None,
                        "note_before_search": before_note5,
                        "header_named_target_before_search": header_before_target5,
                        "note_after_search": after_note5,
                        "tree_items_count": len(tree_lines),
                        "tree_items_sample": tree_lines[:12],
                    },
                )

            # ------------------------------------------------------------------
            # Step 6: Switch Project <-> Files, then settle on target note + Tree
            # ------------------------------------------------------------------
            t6 = time.monotonic()
            png6a = out_dir / "06a-project-view.png"
            png6b = out_dir / "06b-back-to-files.png"
            if not ax_ok:
                forward_isolated([note_url])
                time.sleep(1.5)
                add_step(
                    "06-switch-project-files",
                    "BLOCKED",
                    "Accessibility permission required for Project <-> Files toggle (Cmd+Option+P)",
                    timings_ms={"step_ms": round((time.monotonic() - t6) * 1000.0, 1)},
                    details={"remediation": perms.get("remediation")},
                )
            else:
                ok_proj, err_proj = send_key_code_pid(
                    active_proc.pid, KEY_CODE_P, ["command", "option"]
                )
                time.sleep(1.5)
                send_key_code_pid(active_proc.pid, 36)  # Return
                time.sleep(2.0)
                cap6a_ok, win6a, cap6a_err = snap(png6a)
                ocr6a = helper.ocr(png6a) if cap6a_ok else []
                text6a = ocr_text_joined(ocr6a)
                manager_unavailable = "manager unavailable" in text6a.lower()
                project_view_seen = any(
                    k in text6a.lower()
                    for k in ("projects", "files", "manager", "control panel", "t3")
                )

                # Switch back to Files mode and open + reveal target note in Tree before quit.
                def back_in_files6(o: List[Dict[str, Any]]) -> bool:
                    text = ocr_text_joined(o).lower()
                    return not lib.is_project_mode_ocr(o)[0] and (
                        note_marker.lower() in text or Path(note_rel).name.lower() in text
                    )

                def open_target_and_reveal() -> Tuple[bool, Dict[str, Any], str, List[Dict[str, Any]]]:
                    forward_isolated([note_url])
                    wait_until(lambda: (current_note() == note_rel, None), 8.0)
                    activate_pid(active_proc.pid)
                    # Reveal in Tree (Cmd+Shift+L) so the note is selected in Tree before quit (#3656).
                    focus_restart_note()
                    _, cap_ok, win, err, ocr = snap_until(png6b, back_in_files6, 6.0, settle_s=0.0)
                    return cap_ok, win, err, ocr

                files_btn6 = lib.find_header_files_button(ocr6a)
                if files_btn6 is not None:
                    helper.click_window_norm(win6a, files_btn6[0], files_btn6[1])
                else:
                    send_key_code_pid(active_proc.pid, KEY_CODE_P, ["command", "option"])
                snap_until(png6b, lambda o: lib.find_header_files_button(o) is None, 5.0, settle_s=0.6)
                cap6b_ok, win6b, cap6b_err, ocr6b = open_target_and_reveal()
                files_btn6b = lib.find_header_files_button(ocr6b)
                if files_btn6b is not None:
                    helper.click_window_norm(win6b, files_btn6b[0], files_btn6b[1])
                    snap_until(png6b, lambda o: lib.find_header_files_button(o) is None, 5.0, settle_s=0.6)
                    cap6b_ok, win6b, cap6b_err, ocr6b = open_target_and_reveal()

                in_proj6b, proj_markers6b = lib.is_project_mode_ocr(ocr6b)
                back_in_files = cap6b_ok and back_in_files6(ocr6b)

                if cap6b_ok:
                    header_probe6 = helper.ocr(png6b, crop=HEADER_CROP)
                    if lib.quick_switcher_palette_visible(ocr_text_joined(header_probe6)):
                        send_key_code_pid(active_proc.pid, 53)  # Escape
                    # The reference header for 08b: wait until the strip names the target
                    # note with no palette over it (last frame kept on timeout).
                    header_ready, cap6b_ok, win6b, cap6b_err, header_ocr6 = snap_until(
                        png6b,
                        lambda o: lib.header_names_note(o, note_rel),
                        5.0,
                        crop=HEADER_CROP,
                        settle_s=0.0,
                    )
                    if header_ready:
                        pre_quit_header = lib.extract_note_header(header_ocr6)
                    pre_quit_selection_px = (
                        helper.tree_selection_pixels(png6b, crop=TREE_SELECT_CROP) if cap6b_ok else 0
                    )

                step6_fails: List[str] = []
                if not ok_proj:
                    step6_fails.append(f"Cmd+Option+P failed: {err_proj}")
                if not cap6a_ok:
                    step6_fails.append(f"project screenshot failed: {cap6a_err}")
                elif not project_view_seen:
                    step6_fails.append("Project view not detected in OCR")
                if not cap6b_ok:
                    step6_fails.append(f"back-to-files screenshot failed: {cap6b_err}")
                elif not back_in_files:
                    step6_fails.append(f"Return to Files + target note not confirmed (in_project={in_proj6b} {proj_markers6b})")

                summary6 = (
                    "Project <-> Files round-trip OK"
                    + (" (note: #3646 'Manager unavailable' observed in Project view)" if manager_unavailable else "")
                    if not step6_fails
                    else "; ".join(step6_fails)
                )
                add_step(
                    "06-switch-project-files",
                    "PASS" if not step6_fails else "FAIL",
                    summary6,
                    screenshot=png6a,
                    extra_screenshots=[png6b],
                    timings_ms={"step_ms": round((time.monotonic() - t6) * 1000.0, 1)},
                    details={
                        "project_view_seen": project_view_seen,
                        "manager_unavailable_3646": manager_unavailable,
                        "back_in_files": back_in_files,
                        "pre_quit_header": pre_quit_header,
                        "pre_quit_selection_px": pre_quit_selection_px,
                    },
                )

            # Delete the #3658 probe draft's Untitled.md right before restart,
            # leaving its UUID folder and draft.json behind.
            try:
                if deleted_draft_file.exists():
                    deleted_draft_file.unlink()
            except OSError:
                pass

            time.sleep(1.0)
            pre_restart_open_windows = read_json_file(profile_dir / "open-windows.json")
            pre_restart_reader_ui = read_json_file(profile_dir / "reader-ui.json")

            # ------------------------------------------------------------------
            # Step 7: Restart isolated Okilum (Cmd+Q + no-arg relaunch)
            # ------------------------------------------------------------------
            t7 = time.monotonic()
            quit7_ok = quit_isolated_process(active_proc, ax_ok=ax_ok, timeout=15.0)
            active_proc = None
            time.sleep(1.5)
            diag_offset7 = file_size(diag_log)
            t7_launch = time.monotonic()
            active_proc = launch_isolated([])
            metrics7 = wait_for_launch_metrics(
                diag_log, diag_offset7, helper, active_proc.pid, t7_launch, timeout_s=25.0
            )
            time.sleep(2.5)
            activate_pid(active_proc.pid)
            png7 = out_dir / "07-restart.png"
            cap7_ok, win7, cap7_err = snap(png7)

            step7_fails: List[str] = []
            if not quit7_ok:
                step7_fails.append("isolated app did not quit cleanly before restart")
            if not pid_alive(active_proc.pid):
                step7_fails.append(f"relaunch exited early (rc={active_proc.poll()})")
            if not win7.get("found"):
                step7_fails.append("window not visible after restart")
            if not cap7_ok:
                step7_fails.append(f"restart screenshot failed: {cap7_err}")

            add_step(
                "07-restart",
                "PASS" if not step7_fails else "FAIL",
                (
                    f"restarted cleanly (first_frame={metrics7.get('first_frame_ms') or metrics7.get('wall_first_frame_ms')}ms)"
                    if not step7_fails
                    else "; ".join(step7_fails)
                ),
                screenshot=png7,
                timings_ms={
                    "step_ms": round((time.monotonic() - t7) * 1000.0, 1),
                    "first_frame_ms": metrics7.get("first_frame_ms"),
                    "note_visible_ms": metrics7.get("note_visible_ms"),
                    "wall_window_ms": metrics7.get("wall_window_ms"),
                },
                details={
                    "launch_id": metrics7.get("launch_id"),
                    "isolated_pid": active_proc.pid,
                    "phases": metrics7.get("phases"),
                },
            )

            # ------------------------------------------------------------------
            # Step 8: Check restored view (mode, vault, note)
            # ------------------------------------------------------------------
            t8 = time.monotonic()
            png8 = out_dir / "08-view-restored.png"
            # Derive display title from pre_quit_header's final breadcrumb segment if available.
            note_display_title = (
                pre_quit_header.split(">")[-1].strip() if pre_quit_header else note_marker
            )

            def restored_frame() -> Tuple[bool, Dict[str, Any]]:
                """One capture judged by 08, 08b and 08c alike."""
                cap_ok, win, err, ocr = snap_ocr(png8)
                f: Dict[str, Any] = {"cap_ok": cap_ok, "win": win, "err": err, "ocr": ocr}
                f["open_windows"] = read_json_file(profile_dir / "open-windows.json")
                f["reader_ui"] = read_json_file(profile_dir / "reader-ui.json")
                f["verdict8"] = lib.evaluate_restore_state(
                    expected_vault=str(vault_path),
                    expected_note=note_rel,
                    open_windows=f["open_windows"],
                    reader_ui=f["reader_ui"],
                    ocr_text=ocr_text_joined(ocr),
                    ocr_lines=ocr,
                    note_marker=note_marker,
                )
                f["header_ocr"] = helper.ocr(png8, crop=HEADER_CROP) if cap_ok else []
                f["verdict8b"] = lib.evaluate_restored_header(
                    pre_quit_header, lib.extract_note_header(f["header_ocr"])
                )
                f["tree_ocr"] = helper.ocr(png8, crop=SIDEBAR_CROP) if cap_ok else []
                f["selection_px"] = (
                    helper.tree_selection_pixels(png8, crop=TREE_SELECT_CROP) if cap_ok else 0
                )
                f["verdict8c"] = lib.evaluate_restored_tree_selection(
                    before_selection_px=pre_quit_selection_px,
                    after_selection_px=f["selection_px"],
                    tree_ocr_lines=f["tree_ocr"],
                    expected_note=note_rel,
                    note_title=note_display_title,
                )
                settled = cap_ok and all(f[k]["ok"] for k in ("verdict8", "verdict8b", "verdict8c"))
                return settled, f

            # Restore finishes asynchronously (tree reveal, header, indexing):
            # judge the first frame where everything holds, else the last one.
            _, frame8 = wait_until(restored_frame, 10.0, interval_s=0.5)
            cap8_ok, win8, cap8_err, ocr8 = (
                frame8["cap_ok"], frame8["win"], frame8["err"], frame8["ocr"]
            )
            post_open_windows = frame8["open_windows"]
            verdict8 = frame8["verdict8"]
            add_step(
                "08-check-view-restored",
                "PASS" if (cap8_ok and verdict8["ok"]) else "FAIL",
                (
                    f"restored Files + {vault_path.name} + {note_rel}"
                    if (cap8_ok and verdict8["ok"])
                    else ("; ".join(verdict8["failures"]) or cap8_err or "restore check failed")
                ),
                screenshot=png8,
                timings_ms={"step_ms": round((time.monotonic() - t8) * 1000.0, 1)},
                details={
                    **verdict8,
                    "window_title": win8.get("title"),
                    "pre_restart_open_windows": pre_restart_open_windows,
                    "pre_restart_layout_project": (
                        lib.find_vault_layout(pre_restart_reader_ui or {}, str(vault_path)) or {}
                    ).get("project"),
                    "ocr_sample": [l.get("text") for l in ocr8[:25]],
                },
            )

            # ------------------------------------------------------------------
            # Step 8b (#3655): Note header after restart equals header before quit
            # ------------------------------------------------------------------
            t8b = time.monotonic()
            post_header_ocr = frame8["header_ocr"]
            verdict8b = frame8["verdict8b"]
            add_step(
                "08b-restored-note-header",
                "PASS" if (cap8_ok and verdict8b["ok"]) else "FAIL",
                verdict8b["reason"],
                screenshot=png8,
                timings_ms={"step_ms": round((time.monotonic() - t8b) * 1000.0, 1)},
                details={
                    "issue": "#3655",
                    **verdict8b,
                    "post_header_ocr_raw": [l.get("text") for l in post_header_ocr],
                },
            )

            # ------------------------------------------------------------------
            # Step 8c (#3656): Restored note remains selected in the Tree
            # ------------------------------------------------------------------
            t8c = time.monotonic()
            post_tree_ocr = frame8["tree_ocr"]
            verdict8c = frame8["verdict8c"]
            add_step(
                "08c-restored-tree-selection",
                "PASS" if (cap8_ok and verdict8c["ok"]) else "FAIL",
                verdict8c["reason"],
                screenshot=png8,
                timings_ms={"step_ms": round((time.monotonic() - t8c) * 1000.0, 1)},
                details={
                    "issue": "#3656",
                    **verdict8c,
                    "tree_ocr_sample": [l.get("text") for l in post_tree_ocr[:20]],
                },
            )

            # ------------------------------------------------------------------
            # Step 8d (#3658): No UUID scratch vault, no draft.json, no dead-draft toast
            # ------------------------------------------------------------------
            t8d = time.monotonic()
            png8d = out_dir / "08d-no-scratch-vault.png"
            draft_click_texts: List[str] = []
            clicked_drafts: List[str] = []
            if cap8_ok and ax_ok and win8.get("found"):
                draft_boxes = lib.find_draft_entry_boxes(
                    post_tree_ocr, stop_labels=vault_top_names
                )
                sx0, sy0, sw, sh = SIDEBAR_CROP
                for box in draft_boxes[:4]:
                    # Convert sidebar-crop normalized coords to full-window normalized coords.
                    nx = sx0 + (box["x"] + box["w"] * 0.45) * sw
                    ny = sy0 + (box["y"] + box["h"] * 0.5) * sh
                    helper.click_window_norm(win8, nx, ny)
                    time.sleep(0.8)
                    cap_click_ok, _, _ = snap(png8d)
                    clicked_drafts.append(box["text"])
                    if cap_click_ok:
                        click_ocr = helper.ocr(png8d)
                        click_joined = ocr_text_joined(click_ocr)
                        draft_click_texts.append(click_joined)
                        if lib._COULDNT_OPEN_RE.search(click_joined):
                            break
            if not png8d.is_file() and png8.is_file():
                shutil.copyfile(png8, png8d)

            verdict8d = lib.evaluate_no_scratch_vault(
                window_title=win8.get("title"),
                open_windows=post_open_windows,
                post_restart_ocr_lines=ocr8,
                draft_click_ocr_texts=draft_click_texts,
            )
            add_step(
                "08d-no-scratch-vault",
                "PASS" if (cap8_ok and verdict8d["ok"]) else "FAIL",
                verdict8d["reason"],
                screenshot=png8d,
                timings_ms={"step_ms": round((time.monotonic() - t8d) * 1000.0, 1)},
                details={
                    "issue": "#3658",
                    "deleted_draft_folder": deleted_draft_file.parent.name,
                    "clicked_drafts": clicked_drafts,
                    **verdict8d,
                },
            )

        except Exception as exc:
            result["blocked_reason"] = f"Unhandled smoke error: {type(exc).__name__}: {exc}"
        finally:
            # Quit ONLY our isolated Okilum process and restore prior frontmost app
            # and keyboard input source. The user's live Okilum profile and process
            # are never touched.
            try:
                quit_isolated_process(active_proc, ax_ok=ax_ok, timeout=10.0)
                if prev_input_source:
                    restored = helper.select_input_source(prev_input_source)
                    result["input_source"]["restored"] = bool(restored.get("ok"))
                if prev_frontmost and prev_frontmost.lower() != "okilum":
                    escaped_app = prev_frontmost.replace('"', '\\"')
                    osascript(f'tell application "{escaped_app}" to activate', timeout=10)
            except Exception as cleanup_err:
                result["cleanup_error"] = str(cleanup_err)
            save_result()

        print(result["summary_line"])
        st = result["status"]
        return 0 if st == "GREEN" else (2 if st == "BLOCKED" else 1)


if __name__ == "__main__":
    raise SystemExit(main())
