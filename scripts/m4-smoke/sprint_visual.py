#!/usr/bin/env python3
"""Pre-swap visual verification for a staged macOS Sprint bundle (#4281).

Launches the staged bundle with an isolated profile and a synthetic vault,
takes one window-only screenshot, and verifies a few stable text landmarks
via Apple Vision OCR before the installed bundle is replaced.

Safety guarantees:
- Never modifies or launches the installed Okilum bundle or live profile.
- Refuses to launch when another Okilum process is running (exits 75), so it
  never steals focus from a running Okilum.
- Skips immediately (exits 0) when the macOS screen is locked or no console
  WindowServer session is active (including if locked mid-check), so it never
  delays or blocks installs.
- Distinguishes tool failures (missing swiftc/helper, missing Screen Recording
  permission, screencapture/OCR crash) from build failures (app crash, missing
  window/first frame, valid screenshot lacking expected labels): tool failures
  log a visible line and let the install proceed; only build failures block.
"""
from __future__ import annotations

import argparse
from contextlib import contextmanager
from datetime import datetime, timezone
import hashlib
import json
import math
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from typing import Any, Dict, Iterable, List, Optional, Sequence, Tuple

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from lib import parse_diagnostic_tail, run_vision_ocr as run_vision_ocr_attempts

# Reserved by okilum-sprint.sh so a missing status file cannot hide a bad build.
SPRINT_BUILD_FAILED = 65
SPRINT_DEFERRED = 75
TIMEOUT_S = 20.0
SETTLE_TIMEOUT_S = 4.0
MIN_WINDOW_W = 300.0
MIN_WINDOW_H = 200.0
MIN_PNG_BYTES = 1024

PRIMARY_NOTE = "VisualCheck.md"
SIDEBAR_NOTE = "SidebarCheck.md"
HEADING_TEXT = "Sprint visual check"
BODY_TEXT = "Pre-swap verification body for isolated visual check."
PRIMARY_CONTENT = f"# {HEADING_TEXT}\n\n{BODY_TEXT}\n"
SIDEBAR_CONTENT = "# Sidebar check\n\nSibling note so the file tree sidebar lists a distinct entry.\n"

# Normalized coordinate bounds for stable landmarks in one screenshot:
# - Sidebar file entry on the left side of the window
# - Note heading and body in the main pane to the right of the sidebar
SIDEBAR_MAX_X = 0.35
NOTE_MIN_X = 0.15


def isolated_env(home: Path, profile: Path) -> Dict[str, str]:
    env = {key: value for key, value in os.environ.items() if not key.startswith("OKILUM_")}
    tmp = home / "tmp"
    tmp.mkdir(exist_ok=True)
    env.update(HOME=str(home), TMPDIR=str(tmp), OKILUM_STATE_DIR=str(profile))
    return env


def prepare_fixture(root: Path) -> Tuple[Path, Path, Path]:
    """Create an isolated home, profile, and synthetic vault under `root`."""
    root.mkdir(parents=True, exist_ok=True)
    profile, vault, home = (root / part for part in ("profile", "vault", "home"))
    for folder in (profile, vault, home):
        folder.mkdir(parents=True, exist_ok=True)
    (vault / PRIMARY_NOTE).write_text(PRIMARY_CONTENT, encoding="utf-8")
    (vault / SIDEBAR_NOTE).write_text(SIDEBAR_CONTENT, encoding="utf-8")
    (profile / "open-windows.json").write_text(
        json.dumps(
            {
                "version": 1,
                "roots": [str(vault)],
                "notes": [PRIMARY_NOTE],
                "single_file": [False],
            }
        ),
        encoding="utf-8",
    )
    (profile / "reader-ui.json").write_text(
        json.dumps(
            {
                "version": 1,
                "appearance": "light",
                "note_open_mode": "read",
                "vaults": {
                    str(vault): {
                        "note": PRIMARY_NOTE,
                        "workspace_view": {"files": {"sidebar_tab": "tree"}},
                    }
                },
            }
        ),
        encoding="utf-8",
    )
    (profile / "features.json").write_text('{"sync": false}', encoding="utf-8")
    return home, profile, vault


def ensure_helper(
    cache_dir: Optional[Path] = None,
    *,
    swift_source: Optional[Path] = None,
    explicit_helper: Optional[Path] = None,
    compile_missing: bool = False,
) -> Optional[Path]:
    """Return the cached `vision_ocr` helper. Only `prepare` compiles it: later the
    owner's Okilum is closed and nothing may wait for a compiler."""
    if explicit_helper is not None:
        return explicit_helper if explicit_helper.is_file() and os.access(explicit_helper, os.X_OK) else None
    src = swift_source or (SCRIPT_DIR / "vision_ocr.swift")
    if not src.is_file():
        return None
    digest = hashlib.sha256(src.read_bytes()).hexdigest()[:12]
    target_dir = cache_dir if cache_dir is not None else Path(tempfile.gettempdir()) / "okilum-sprint-cache"
    target_dir.mkdir(parents=True, exist_ok=True)
    cached = target_dir / f"vision_ocr-{digest}"
    if cached.is_file() and os.access(cached, os.X_OK):
        return cached
    if not compile_missing:
        return None
    fd, tmp_name = tempfile.mkstemp(prefix="vision_ocr.", dir=str(target_dir))
    os.close(fd)
    tmp_path = Path(tmp_name)
    try:
        result = subprocess.run(
            ["swiftc", "-O", str(src), "-o", str(tmp_path)],
            capture_output=True,
            text=True,
            timeout=90,
        )
        if result.returncode != 0 or not tmp_path.is_file():
            return None
        tmp_path.chmod(0o755)
        os.replace(tmp_path, cached)
        return cached
    except (OSError, subprocess.SubprocessError):
        return None
    finally:
        tmp_path.unlink(missing_ok=True)


def query_screen_lock(helper: Path) -> Optional[Dict[str, bool]]:
    """Query CoreGraphics session state via `vision_ocr --screen-locked`."""
    try:
        result = subprocess.run(
            [str(helper), "--screen-locked"],
            capture_output=True,
            text=True,
            timeout=3,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if result.returncode != 0:
        return None
    try:
        data = json.loads(result.stdout)
    except ValueError:
        return None
    if not isinstance(data, dict):
        return None
    return {
        "locked": bool(data.get("locked", False)),
        "on_console": bool(data.get("on_console", True)),
        "session_available": bool(data.get("session_available", True)),
    }


def is_screen_locked(helper: Path) -> bool:
    """True when the screen is locked or no active console display session exists."""
    state = query_screen_lock(helper)
    if state is None:
        return False
    return bool(state["locked"] or not state["on_console"] or not state["session_available"])


def check_screen_recording(helper: Path) -> Optional[bool]:
    """Return Screen Recording TCC preflight status, or None if unavailable."""
    try:
        result = subprocess.run(
            [str(helper), "--check-permissions"],
            capture_output=True,
            text=True,
            timeout=10,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if result.returncode != 0:
        return None
    try:
        data = json.loads(result.stdout)
    except ValueError:
        return None
    if isinstance(data, dict) and "screen_recording" in data:
        return bool(data["screen_recording"])
    return None


def other_okilum_running(exclude_pids: Iterable[int] = ()) -> bool:
    """Return True if another Okilum app process is running for this user (or ps fails).

    Fails safe: if `ps` cannot be read, returns True so the visual check refuses
    to launch and risk stealing focus from an active Okilum.
    """
    excluded = {os.getpid(), *(int(p) for p in exclude_pids)}
    uid = os.getuid()
    try:
        result = subprocess.run(
            ["ps", "-axo", "pid=,uid=,comm="],
            capture_output=True,
            text=True,
            timeout=10,
        )
    except (OSError, subprocess.SubprocessError):
        return True
    if result.returncode != 0:
        return True
    for raw in result.stdout.splitlines():
        parts = raw.strip().split(None, 2)
        if len(parts) < 3:
            continue
        try:
            pid = int(parts[0])
            owner = int(parts[1])
        except ValueError:
            continue
        if owner != uid or pid in excluded:
            continue
        comm = parts[2].strip()
        low = comm.lower()
        if low.endswith("/contents/macos/okilum") or Path(low).name == "okilum":
            return True
    return False


def find_window_by_pid(helper: Path, pid: int) -> Optional[Dict[str, Any]]:
    """The helper's answer, or None when the helper itself failed."""
    try:
        result = subprocess.run(
            [str(helper), "--find-window-pid", str(pid)],
            capture_output=True,
            text=True,
            timeout=5,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if result.returncode != 0:
        return None
    try:
        data = json.loads(result.stdout)
    except ValueError:
        return None
    return data if isinstance(data, dict) and "found" in data else None


def capture_window_screenshot(window_id: int, target_png: Path) -> Tuple[bool, str]:
    """Capture a single window-only PNG via `screencapture -x -o -l <wid>`."""
    target_png.parent.mkdir(parents=True, exist_ok=True)
    target_png.unlink(missing_ok=True)
    try:
        result = subprocess.run(
            ["screencapture", "-x", "-o", "-l", str(window_id), str(target_png)],
            capture_output=True,
            text=True,
            timeout=15,
        )
    except (OSError, subprocess.SubprocessError) as error:
        return False, f"screencapture failed: {error}"
    if result.returncode != 0:
        return False, result.stderr.strip() or f"screencapture exited {result.returncode}"
    if not target_png.is_file() or target_png.stat().st_size <= MIN_PNG_BYTES:
        return False, "captured screenshot is missing or too small"
    return True, ""


def run_vision_ocr(
    helper: Path, image_path: Path, *, attempts: Optional[List[Dict[str, Any]]] = None
) -> Optional[List[Dict[str, Any]]]:
    try:
        return run_vision_ocr_attempts(helper, image_path, attempts=attempts)
    except subprocess.TimeoutExpired:
        raise
    except (OSError, subprocess.SubprocessError):
        return None


def validate_visual_ocr(ocr_lines: Sequence[Dict[str, Any]]) -> Dict[str, Any]:
    """Verify the stable text landmarks in a single pre-swap screenshot.

    Checks three independent landmarks that prove the window is not blank and
    both the sidebar and main note pane rendered legible text:
    1. `SidebarCheck` in the left sidebar (`x < 0.35`)
    2. `Sprint visual check` (note heading) in the main pane (`x >= 0.15`)
    3. `Pre-swap verification body` (note body) in the main pane (`x >= 0.15`)
    """
    sidebar_found = False
    heading_found = False
    body_found = False
    observed_texts: List[str] = []

    for item in ocr_lines:
        if not isinstance(item, dict):
            continue
        text = str(item.get("text") or "").strip()
        if not text:
            continue
        observed_texts.append(text)
        low = text.casefold()
        try:
            x = float(item.get("x", 1.0))
        except (TypeError, ValueError):
            x = 1.0
        if x < SIDEBAR_MAX_X and "sidebarcheck" in low:
            sidebar_found = True
        if x >= NOTE_MIN_X and HEADING_TEXT.casefold() in low:
            heading_found = True
        if x >= NOTE_MIN_X and "pre-swap verification body" in low:
            body_found = True

    missing: List[str] = []
    if not sidebar_found:
        missing.append("sidebar entry 'SidebarCheck'")
    if not heading_found:
        missing.append(f"note heading '{HEADING_TEXT}'")
    if not body_found:
        missing.append("note body 'Pre-swap verification body'")

    ok = not missing
    reason = (
        "All visual landmarks verified (sidebar, note heading, note body)"
        if ok
        else "Missing visual landmark(s): " + ", ".join(missing)
    )
    return {
        "ok": ok,
        "sidebar_found": sidebar_found,
        "heading_found": heading_found,
        "body_found": body_found,
        "missing": missing,
        "line_count": len(observed_texts),
        "reason": reason,
    }


@contextmanager
def isolated_process(executable: Path, home: Path, profile: Path):
    """Own the isolated staged PID directly and always terminate on exit."""
    with subprocess.Popen(
        [str(executable)],
        env=isolated_env(home, profile),
        cwd=home,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    ) as process:
        try:
            yield process
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()


def _write_evidence(
    evidence_dir: Optional[Path],
    result_payload: Dict[str, Any],
    screenshot: Optional[Path] = None,
) -> None:
    if evidence_dir is None:
        return
    try:
        evidence_dir.mkdir(parents=True, exist_ok=True)
        if screenshot is not None and screenshot.is_file():
            shutil.copyfile(screenshot, evidence_dir / "pre-swap.png")
        (evidence_dir / "result.json").write_text(
            json.dumps(result_payload, indent=2) + "\n",
            encoding="utf-8",
        )
    except OSError as error:
        print(f"Sprint visual check: could not write evidence: {error}", file=sys.stderr)


def _write_status(status_file: Optional[Path], status: str, reason: str) -> None:
    if status_file is None:
        return
    try:
        status_file.parent.mkdir(parents=True, exist_ok=True)
        status_file.write_text(f"{status}\n{reason}\n", encoding="utf-8")
    except OSError as error:
        print(f"Sprint visual check: could not write status file: {error}", file=sys.stderr)


def _finish_tool_error(
    payload: Dict[str, Any],
    reason: str,
    *,
    evidence_dir: Optional[Path],
    status_file: Optional[Path],
    screenshot: Optional[Path] = None,
) -> Tuple[int, Dict[str, Any]]:
    payload["status"] = "TOOL_ERROR"
    payload["reason"] = reason
    _write_evidence(evidence_dir, payload, screenshot)
    _write_status(status_file, "TOOL_ERROR", reason)
    print(f"Sprint visual check: visual check did not run: {reason}", flush=True)
    return 0, payload


def _finish_skipped(
    payload: Dict[str, Any],
    reason: str,
    *,
    evidence_dir: Optional[Path],
    status_file: Optional[Path],
) -> Tuple[int, Dict[str, Any]]:
    payload["status"] = "SKIPPED"
    payload["reason"] = reason
    _write_evidence(evidence_dir, payload)
    _write_status(status_file, "SKIPPED", reason)
    print(f"Sprint visual check: SKIPPED ({reason}); proceeding with install.", flush=True)
    return 0, payload


def _finish_build_failure(
    payload: Dict[str, Any],
    reason: str,
    *,
    evidence_dir: Optional[Path],
    status_file: Optional[Path],
    screenshot: Optional[Path] = None,
) -> Tuple[int, Dict[str, Any]]:
    payload["status"] = "FAILED"
    payload["reason"] = reason
    _write_evidence(evidence_dir, payload, screenshot)
    _write_status(status_file, "FAILED", reason)
    print(f"Sprint visual check: FAILED ({reason})", file=sys.stderr)
    return SPRINT_BUILD_FAILED, payload


def run_visual_check(
    app: Path,
    build: str,
    *,
    cache_dir: Optional[Path] = None,
    evidence_dir: Optional[Path] = None,
    explicit_helper: Optional[Path] = None,
    status_file: Optional[Path] = None,
    timeout_s: float = TIMEOUT_S,
    settle_timeout_s: float = SETTLE_TIMEOUT_S,
) -> Tuple[int, Dict[str, Any]]:
    """Run the pre-swap visual check against a staged bundle.

    Returns `(exit_code, result_dict)`:
    - `0`: PASS, SKIPPED (screen locked), or TOOL_ERROR (check could not run; install proceeds)
    - `75`: DEFERRED (another Okilum process is running; refuses to steal focus)
    - `65`: FAILED (app crash, missing window/first frame, missing landmarks, or unrecovered OCR timeout)
    """
    started_at = datetime.now(timezone.utc).isoformat(timespec="milliseconds")
    base_result: Dict[str, Any] = {
        "build": build,
        "app": str(app),
        "started_at": started_at,
        "status": "FAILED",
        "reason": "",
        "ocr_attempts": [],
    }

    helper = ensure_helper(cache_dir=cache_dir, explicit_helper=explicit_helper)
    if helper is None:
        return _finish_tool_error(
            base_result,
            "Vision OCR helper (vision_ocr.swift) could not be built or found",
            evidence_dir=evidence_dir,
            status_file=status_file,
        )

    if is_screen_locked(helper):
        return _finish_skipped(
            base_result,
            "screen locked or no active console session",
            evidence_dir=evidence_dir,
            status_file=status_file,
        )

    if other_okilum_running():
        base_result["status"] = "DEFERRED"
        base_result["reason"] = "another Okilum process is running; refusing to steal focus"
        _write_evidence(evidence_dir, base_result)
        _write_status(status_file, "DEFERRED", base_result["reason"])
        print(
            "Sprint visual check: DEFERRED (another Okilum process is running; refusing to steal focus).",
            flush=True,
        )
        return SPRINT_DEFERRED, base_result

    sr_ok = check_screen_recording(helper)
    if sr_ok is False:
        return _finish_tool_error(
            base_result,
            "Screen Recording permission is not granted",
            evidence_dir=evidence_dir,
            status_file=status_file,
        )

    executable = app / "Contents/MacOS/okilum"
    if not executable.is_file():
        return _finish_build_failure(
            base_result,
            f"staged executable missing: {executable}",
            evidence_dir=evidence_dir,
            status_file=status_file,
        )

    with tempfile.TemporaryDirectory(prefix="okilum-sprint-visual.") as directory:
        root = Path(directory).resolve()
        home, profile, _vault = prepare_fixture(root)
        trace_path = profile / "reader-diagnostic.log"
        shot_path = root / "pre-swap.png"

        started = time.monotonic()
        with isolated_process(executable, home, profile) as process:
            window_info: Dict[str, Any] = {"found": False}
            first_frame_ready = False
            # One failed search after good answers does not excuse a build without
            # a window; no answer at all, or three failures in a row, is the tool.
            window_answered = False
            failed_searches = 0
            next_lock_look = started + 1.0
            while time.monotonic() - started < timeout_s:
                if time.monotonic() >= next_lock_look:
                    if is_screen_locked(helper):
                        break
                    next_lock_look = time.monotonic() + 1.0
                if process.poll() is not None:
                    return _finish_build_failure(
                        base_result,
                        f"build {build} exited {process.returncode} before first frame",
                        evidence_dir=evidence_dir,
                        status_file=status_file,
                    )

                if not first_frame_ready and trace_path.exists():
                    try:
                        with trace_path.open(encoding="utf-8") as lines:
                            trace = parse_diagnostic_tail(lines, fallback_to_reader=False)
                        reader_ms = trace["reader_first_paint_ms"]
                        frame_ms = trace["first_frame_ms"]
                        if (
                            trace["phases"].get("process_start") is not None
                            and all(
                                v is not None and math.isfinite(v) and v >= 0
                                for v in (reader_ms, frame_ms)
                            )
                        ):
                            first_frame_ready = True
                            base_result["reader_first_paint_ms"] = reader_ms
                            base_result["first_frame_ms"] = frame_ms
                    except OSError:
                        pass

                if first_frame_ready:
                    answer = find_window_by_pid(helper, process.pid)
                    failed_searches = failed_searches + 1 if answer is None else 0
                    window_answered = window_answered or answer is not None
                    win = answer or {}
                    w = float(win.get("w") or 0.0)
                    h = float(win.get("h") or 0.0)
                    if win.get("found") and win.get("window_id") and w >= MIN_WINDOW_W and h >= MIN_WINDOW_H:
                        window_info = win
                        break

                time.sleep(0.05)

            if not window_info.get("found") or not window_info.get("window_id"):
                if is_screen_locked(helper):
                    return _finish_skipped(
                        base_result,
                        "screen locked during visual check",
                        evidence_dir=evidence_dir,
                        status_file=status_file,
                    )
                if failed_searches and (not window_answered or failed_searches >= 3):
                    return _finish_tool_error(
                        base_result,
                        "the helper could not list windows",
                        evidence_dir=evidence_dir,
                        status_file=status_file,
                    )
                return _finish_build_failure(
                    base_result,
                    f"build {build} had no visible window ({int(MIN_WINDOW_W)}x{int(MIN_WINDOW_H)}+) "
                    f"after first frame within {timeout_s:g}s",
                    evidence_dir=evidence_dir,
                    status_file=status_file,
                )

            base_result["window"] = {
                "window_id": window_info.get("window_id"),
                "w": window_info.get("w"),
                "h": window_info.get("h"),
            }
            window_id = int(window_info["window_id"])

            settle_deadline = time.monotonic() + settle_timeout_s
            last_verdict: Dict[str, Any]
            verdict_shot: Optional[Path] = None
            retry_path = root / "retry.png"
            while True:
                ok_cap, cap_err = capture_window_screenshot(window_id, shot_path)
                try:
                    ocr_lines = (
                        run_vision_ocr(helper, shot_path, attempts=base_result["ocr_attempts"])
                        if ok_cap else None
                    )
                except subprocess.TimeoutExpired:
                    base_result["elapsed_ms"] = round((time.monotonic() - started) * 1000, 1)
                    return _finish_build_failure(
                        base_result,
                        "Vision OCR timed out without a usable result for the pre-swap screenshot",
                        evidence_dir=evidence_dir,
                        status_file=status_file,
                        screenshot=shot_path,
                    )
                if ocr_lines is not None:
                    last_verdict = validate_visual_ocr(ocr_lines)
                    verdict_shot = shot_path
                    if last_verdict["ok"]:
                        break
                    # Retry into the other file. Only a readable frame can
                    # replace this verdict and its matching screenshot.
                    shot_path, retry_path = retry_path, shot_path
                elif verdict_shot is None:
                    last_verdict = {
                        "ok": False,
                        "reason": "Vision OCR failed on pre-swap screenshot" if ok_cap else cap_err,
                        "missing": ["ocr" if ok_cap else "screenshot"],
                        "line_count": 0,
                    }
                if time.monotonic() >= settle_deadline or process.poll() is not None:
                    break
                time.sleep(0.35)

            base_result["ocr"] = last_verdict
            base_result["elapsed_ms"] = round((time.monotonic() - started) * 1000.0, 1)
            screenshot = verdict_shot or (shot_path if ok_cap else None)
            if process.poll() is not None:
                return _finish_build_failure(
                    base_result,
                    f"build {build} exited {process.returncode} after its window appeared",
                    evidence_dir=evidence_dir,
                    status_file=status_file,
                    screenshot=screenshot,
                )

            if last_verdict["ok"]:
                base_result["status"] = "OK"
                base_result["reason"] = last_verdict["reason"]
                _write_evidence(evidence_dir, base_result, screenshot)
                _write_status(status_file, "OK", last_verdict["reason"])
                print(
                    f"Sprint visual check: OK (build {build}, {base_result['elapsed_ms']:.0f} ms, "
                    f"{last_verdict['line_count']} OCR lines)",
                    flush=True,
                )
                return 0, base_result

            # If the screen locked while capturing or reading OCR, do not block install.
            if is_screen_locked(helper):
                return _finish_skipped(
                    base_result,
                    "screen locked during visual check",
                    evidence_dir=evidence_dir,
                    status_file=status_file,
                )

            if verdict_shot is None:
                return _finish_tool_error(
                    base_result,
                    last_verdict["reason"],
                    evidence_dir=evidence_dir,
                    status_file=status_file,
                    screenshot=screenshot,
                )

            return _finish_build_failure(
                base_result,
                last_verdict["reason"],
                evidence_dir=evidence_dir,
                status_file=status_file,
                screenshot=screenshot,
            )


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="Pre-swap visual verification for macOS Sprint.")
    subparsers = parser.add_subparsers(dest="command", required=True)

    prep_cmd = subparsers.add_parser("prepare", help="Precompile and cache the Vision OCR helper.")
    prep_cmd.add_argument("--cache-dir", type=Path, default=None)
    prep_cmd.add_argument("--helper", type=Path, default=None)

    lock_cmd = subparsers.add_parser("screen-locked", help="Exit 0 if the screen is locked, 1 if unlocked.")
    lock_cmd.add_argument("--cache-dir", type=Path, default=None)
    lock_cmd.add_argument("--helper", type=Path, default=None)

    run_cmd = subparsers.add_parser("run", help="Verify a staged Sprint app bundle before replacement.")
    run_cmd.add_argument("app", type=Path)
    run_cmd.add_argument("build")
    run_cmd.add_argument("--cache-dir", type=Path, default=None)
    run_cmd.add_argument("--evidence-dir", type=Path, default=None)
    run_cmd.add_argument("--helper", type=Path, default=None)
    run_cmd.add_argument("--status-file", type=Path, default=None)
    run_cmd.add_argument("--timeout", type=float, default=TIMEOUT_S)

    args = parser.parse_args(argv)

    def _stop(signum, _frame):
        raise SystemExit(128 + signum)

    signal.signal(signal.SIGTERM, _stop)
    signal.signal(signal.SIGHUP, _stop)

    if args.command == "prepare":
        helper = ensure_helper(
            cache_dir=args.cache_dir, explicit_helper=args.helper, compile_missing=True
        )
        if helper is None:
            print(
                "Sprint visual check: visual check did not run: "
                "Vision OCR helper (vision_ocr.swift) could not be built or found",
                flush=True,
            )
        return 0

    if args.command == "screen-locked":
        helper = ensure_helper(cache_dir=args.cache_dir, explicit_helper=args.helper)
        if helper is None:
            return 1
        return 0 if is_screen_locked(helper) else 1

    if args.command == "run":
        app = args.app.resolve(strict=True)
        code, _payload = run_visual_check(
            app,
            args.build,
            cache_dir=args.cache_dir,
            evidence_dir=args.evidence_dir,
            explicit_helper=args.helper,
            status_file=args.status_file,
            timeout_s=args.timeout,
        )
        return code

    return 2


if __name__ == "__main__":
    raise SystemExit(main())
