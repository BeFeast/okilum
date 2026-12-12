#!/usr/bin/env python3
"""Measure two starts of the installed Sprint bundle with synthetic state."""
from contextlib import contextmanager
from datetime import datetime, timezone
import json
import math
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import tempfile
import time

from lib import parse_build_info, parse_diagnostic_tail

MIN_IDLE_S = 600
TIMEOUT_S = 15


def idle():
    try:
        result = subprocess.run(["/usr/sbin/ioreg", "-c", "IOHIDSystem"],
                                capture_output=True, text=True, check=True, timeout=3)
        match = re.search(r'"HIDIdleTime"\s*=\s*(\d+)\s*$', result.stdout, re.M)
        return bool(match and int(match[1]) >= MIN_IDLE_S * 1_000_000_000)
    except (OSError, subprocess.SubprocessError):
        return False


def assess(app):
    started = time.monotonic()
    print(f"Sprint assessment started: {datetime.now(timezone.utc).isoformat(timespec='milliseconds')}",
          flush=True)
    try:
        result = subprocess.run(["/usr/sbin/spctl", "--assess", "--type", "execute", str(app)],
                                capture_output=True, text=True, timeout=30)
        outcome = f"exit {result.returncode}"
    except (OSError, subprocess.TimeoutExpired) as error:
        outcome = type(error).__name__
    print(f"Sprint assessment: {outcome}, {(time.monotonic() - started) * 1000:.0f} ms", flush=True)


def isolated_env(home, profile):
    env = {key: value for key, value in os.environ.items() if not key.startswith("OKILUM_")}
    tmp = home / "tmp"
    tmp.mkdir()
    env.update(HOME=str(home), TMPDIR=str(tmp), OKILUM_STATE_DIR=str(profile))
    return env


def warm(executable, build, *, appkit=False):
    mode = "AppKit" if appkit else "headless"
    print(f"Sprint {mode} prewarm started: {datetime.now(timezone.utc).isoformat(timespec='milliseconds')}",
          flush=True)
    started = time.monotonic()
    with tempfile.TemporaryDirectory(prefix="okilum-sprint-warm.") as directory:
        home = Path(directory).resolve()
        profile = home / "profile"
        profile.mkdir()
        try:
            env = isolated_env(home, profile)
            if appkit:
                env["OKILUM_SPRINT_PREWARM_APPKIT"] = "1"
            result = subprocess.run([str(executable), "--build-info"], env=env,
                                    cwd=home, capture_output=True, text=True, timeout=30, check=True)
            if appkit:
                outcome = "OK" if result.stdout.strip() == "appkit-prewarm: ok" else "unsupported"
            else:
                actual = parse_build_info(result.stdout).get("build")
                outcome = "OK" if actual == build else "build mismatch"
        except (OSError, subprocess.SubprocessError) as error:
            outcome = type(error).__name__
    print(f"Sprint {mode} prewarm: {outcome}, {(time.monotonic() - started) * 1000:.0f} ms", flush=True)


@contextmanager
def isolated_process(executable, home, profile):
    # Own the PID directly. A timeout before Okilum writes its profile must
    # still let us clean up without targeting other copies by bundle ID.
    with subprocess.Popen([str(executable)], env=isolated_env(home, profile), cwd=home,
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as process:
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


def measure(executable, root, build):
    root.mkdir()
    profile, vault, home = (root / part for part in ("profile", "vault", "home"))
    for folder in (profile, vault, home):
        folder.mkdir()
    (vault / "Startup.md").write_text("# Sprint startup fixture\n", encoding="utf-8")
    (profile / "open-windows.json").write_text(json.dumps({
        "version": 1, "roots": [str(vault)], "notes": ["Startup.md"], "single_file": [False],
    }), encoding="utf-8")
    (profile / "reader-ui.json").write_text(json.dumps({
        "version": 1, "vaults": {str(vault): {
            "note": "Startup.md", "workspace_view": {"files": {"sidebar_tab": "tree"}},
        }},
    }), encoding="utf-8")
    (profile / "features.json").write_text('{"sync": false}', encoding="utf-8")
    if not idle():
        print("Sprint startup: HID idle below 600 s or unknown", file=sys.stderr)
        return None
    trace_path = profile / "reader-diagnostic.log"
    started = time.monotonic()
    with isolated_process(executable, home, profile) as process:
        while time.monotonic() - started < TIMEOUT_S:
            if trace_path.exists():
                with trace_path.open(encoding="utf-8") as lines:
                    trace = parse_diagnostic_tail(lines, fallback_to_reader=False)
                reader, frame = trace["reader_first_paint_ms"], trace["first_frame_ms"]
                if (trace["phases"].get("process_start") is not None
                        and all(value is not None and math.isfinite(value) and value >= 0
                                for value in (reader, frame))):
                    wall = (time.monotonic() - started) * 1000
                    phases = trace["phases"]
                    fields = ("platform_application", "app_run_enter", "app_run_callback",
                              "startup_saved_window_selection", "startup_saved_front_validation",
                              "startup_history_and_root_validation")
                    print("Sprint startup phases (elapsed ms): " + ", ".join(
                        f"{phase}={phases[phase]:.2f}" for phase in fields if phase in phases),
                        flush=True)
                    return reader, frame, wall
            if process.poll() is not None:
                print(f"Sprint startup: build {build} exited {process.returncode} before first frame",
                      file=sys.stderr)
                return None
            time.sleep(0.005)
    print(f"Sprint startup: build {build} had no frame within {TIMEOUT_S} s", file=sys.stderr)
    return None


def run(app, build, threshold):
    results = [None, None]
    try:
        with tempfile.TemporaryDirectory(prefix="okilum-sprint-start.") as directory:
            root = Path(directory).resolve()
            for index, label in enumerate(("first-after-update", "cold-repeat")):
                print(f"Sprint {label} probe: {datetime.now(timezone.utc).isoformat(timespec='milliseconds')}",
                      flush=True)
                results[index] = measure(app / "Contents/MacOS/okilum", root / label, build)
                if results[index] is not None:
                    reader, frame, wall = results[index]
                    print(f"Sprint {label}: reader {reader:.2f} ms, frame {frame:.2f} ms, "
                          f"observed wall {wall:.2f} ms", flush=True)
    except OSError as error:
        print(f"Sprint startup: {error}", file=sys.stderr)
    times = "/".join(f"{max(result[:2]):.2f}" if result else "NA" for result in results)
    if any(result and max(result) > threshold for result in results):
        status = "SLOW"
    elif all(results):
        status = "OK"
    else:
        status = "BLOCKED"
    print(f"start {times} ms · START {status} (limit {threshold:g} ms)", flush=True)


if __name__ == "__main__":
    action, path, *args = sys.argv[1:]
    app = Path(path).resolve(strict=True)
    if action == "assess":
        assess(app)
    elif action == "warm":
        warm(app / "Contents/MacOS/okilum", args[0])
    elif action == "idle":
        sys.exit(0 if idle() else 1)
    elif action == "run":
        def stop(signum, _frame):
            raise SystemExit(128 + signum)

        signal.signal(signal.SIGTERM, stop)
        signal.signal(signal.SIGHUP, stop)
        build, threshold_arg, *options = args
        if options not in ([], ["--prewarm-appkit"]):
            sys.exit("Expected optional --prewarm-appkit after the startup limit")
        threshold = float(threshold_arg)
        if not math.isfinite(threshold) or threshold <= 0:
            sys.exit("OKILUM_SPRINT_MAX_START_MS must be a positive finite number")
        if options and idle():
            warm(app / "Contents/MacOS/okilum", build, appkit=True)
        run(app, build, threshold)
    else:
        sys.exit(f"Unknown command: {action}")
