#!/usr/bin/env python3
"""macOS native Metal app probe for the #2094 Stable speed budget.

Mirrors ``scripts/perf/editor/probe.py`` (`run_once`) on macOS with the same
isolation, timing boundaries (``CLOCK_UPTIME_RAW`` / ``time.monotonic_ns()``),
and positive controls:

- ``cold_start_ms``: process launch -> first painted Source content frame of
  ``tiny.md``, fresh isolated profile/state/vault, OS file cache warm, one
  visible window verified via ``CGWindowListCopyWindowInfo``.
- ``typing_ms``: ``CGEvent`` key injection (``x`` at BOF) -> ``presented_ns``
  of the matching ``editor_latency_frame`` event, with changed window pixels
  (``screencapture -x -l <wid>``, decoded pixel SHA-256) and copied buffer
  (``Cmd+A``, ``Cmd+C``, ``pbpaste == b"x" + source``) verified outside the
  timed interval.
- ``open_10mib_ms``: launch -> first painted Source content frame of
  ``ten-mib.md`` (paired minus the same round's tiny launch in ``collect.py``).
"""
import atexit
from functools import lru_cache
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "editor"))

import fixtures  # noqa: E402
import probe  # noqa: E402

NoEvidence = probe.NoEvidence

SWIFT_HELPER_SRC = r"""
import AppKit
import ApplicationServices
import CoreGraphics
import CryptoKit
import Foundation
import ImageIO

func listWindows(pid: pid_t) -> [UInt32] {
    guard let list = CGWindowListCopyWindowInfo(
        [.optionOnScreenOnly, .excludeDesktopElements],
        kCGNullWindowID
    ) as? [[String: Any]] else {
        return []
    }
    var result: [UInt32] = []
    for info in list {
        guard let owner = info[kCGWindowOwnerPID as String] as? Int32, owner == pid,
              let layer = info[kCGWindowLayer as String] as? Int, layer == 0,
              let wid = info[kCGWindowNumber as String] as? UInt32,
              let bounds = info[kCGWindowBounds as String] as? [String: Any],
              let w = bounds["Width"] as? Double,
              let h = bounds["Height"] as? Double,
              w > 100.0 && h > 100.0 else {
            continue
        }
        result.append(wid)
    }
    return result
}

func windowOrigin(pid: pid_t) -> CGPoint? {
    guard let list = CGWindowListCopyWindowInfo(
        [.optionOnScreenOnly, .excludeDesktopElements],
        kCGNullWindowID
    ) as? [[String: Any]] else {
        return nil
    }
    for info in list {
        guard let owner = info[kCGWindowOwnerPID as String] as? Int32, owner == pid,
              let layer = info[kCGWindowLayer as String] as? Int, layer == 0,
              let bounds = info[kCGWindowBounds as String] as? [String: Any],
              let x = bounds["X"] as? Double,
              let y = bounds["Y"] as? Double,
              let w = bounds["Width"] as? Double,
              let h = bounds["Height"] as? Double,
              w > 100.0 && h > 100.0 else {
            continue
        }
        return CGPoint(x: x, y: y)
    }
    return nil
}

func focusAndResize(pid: pid_t, width: Double, height: Double) {
    if let app = NSRunningApplication(processIdentifier: pid) {
        app.activate(options: [.activateAllWindows, .activateIgnoringOtherApps])
    }
    let axApp = AXUIElementCreateApplication(pid)
    var value: CFTypeRef?
    if AXUIElementCopyAttributeValue(axApp, kAXWindowsAttribute as CFString, &value) == .success,
       let windows = value as? [AXUIElement], let win = windows.first {
        var size = CGSize(width: width, height: height)
        if let axSize = AXValueCreate(.cgSize, &size) {
            AXUIElementSetAttributeValue(win, kAXSizeAttribute as CFString, axSize)
        }
        AXUIElementPerformAction(win, kAXRaiseAction as CFString)
    }
    Thread.sleep(forTimeInterval: 0.08)
    // Click directly at the Source editor BOF inside the window so macOS makes
    // this standalone binary's window key and focuses the editor deterministically.
    if let origin = windowOrigin(pid: pid) {
        let pt = CGPoint(x: origin.x + 361.0, y: origin.y + 112.0)
        let src = CGEventSource(stateID: .privateState)
        if let move = CGEvent(mouseEventSource: src, mouseType: .mouseMoved, mouseCursorPosition: pt, mouseButton: .left),
           let down = CGEvent(mouseEventSource: src, mouseType: .leftMouseDown, mouseCursorPosition: pt, mouseButton: .left),
           let up = CGEvent(mouseEventSource: src, mouseType: .leftMouseUp, mouseCursorPosition: pt, mouseButton: .left) {
            move.post(tap: .cghidEventTap)
            Thread.sleep(forTimeInterval: 0.02)
            down.post(tap: .cghidEventTap)
            up.post(tap: .cghidEventTap)
        }
    }
}

func sendKey(pid: pid_t, code: UInt16, cmd: Bool) {
    let src = CGEventSource(stateID: .privateState)
    let flags: CGEventFlags = cmd ? .maskCommand : []
    guard let down = CGEvent(keyboardEventSource: src, virtualKey: code, keyDown: true),
          let up = CGEvent(keyboardEventSource: src, virtualKey: code, keyDown: false) else {
        fputs("failed to create CGEvent\n", stderr)
        exit(2)
    }
    down.flags = flags
    up.flags = flags
    let sentNs = clock_gettime_nsec_np(CLOCK_UPTIME_RAW)
    down.postToPid(pid)
    up.postToPid(pid)
    print(sentNs)
}

func pixelHash(path: String) {
    let url = URL(fileURLWithPath: path)
    guard let src = CGImageSourceCreateWithURL(url as CFURL, nil),
          let img = CGImageSourceCreateImageAtIndex(src, 0, nil),
          let provider = img.dataProvider,
          let data = provider.data as Data?,
          !data.isEmpty else {
        fputs("failed to decode image pixels\n", stderr)
        exit(2)
    }
    let digest = SHA256.hash(data: data)
    print(digest.map { String(format: "%02x", $0) }.joined())
}

let args = CommandLine.arguments
guard args.count >= 2 else { exit(2) }
switch args[1] {
case "win":
    guard args.count == 3, let pid = Int32(args[2]) else { exit(2) }
    let wins = listWindows(pid: pid)
    if wins.count == 1 { print(wins[0]) }
case "focus":
    guard args.count == 5, let pid = Int32(args[2]),
          let w = Double(args[3]), let h = Double(args[4]) else { exit(2) }
    focusAndResize(pid: pid, width: w, height: h)
case "key":
    guard args.count >= 4, let pid = Int32(args[2]), let code = UInt16(args[3]) else { exit(2) }
    let cmd = args.count >= 5 && args[4] == "cmd"
    sendKey(pid: pid, code: code, cmd: cmd)
case "pxhash":
    guard args.count == 3 else { exit(2) }
    pixelHash(path: args[2])
default:
    fputs("unknown command\n", stderr)
    exit(2)
}
"""


@lru_cache(maxsize=1)
def _helper_binary() -> Path:
    cache_dir = Path(tempfile.mkdtemp(prefix="okilum-mac-speed-helper."))
    atexit.register(shutil.rmtree, cache_dir, True)
    src = cache_dir / "helper.swift"
    exe = cache_dir / "helper"
    src.write_text(SWIFT_HELPER_SRC, encoding="utf-8")
    subprocess.run(
        [
            "swiftc", "-O", str(src), "-o", str(exe),
            "-framework", "AppKit",
            "-framework", "ApplicationServices",
            "-framework", "CoreGraphics",
            "-framework", "CryptoKit",
            "-framework", "ImageIO",
        ],
        check=True,
        capture_output=True,
        text=True,
        timeout=60,
    )
    return exe


def hardware() -> dict:
    def sysctl(key: str) -> str:
        res = subprocess.run(["sysctl", "-n", key], capture_output=True, text=True, timeout=5)
        return res.stdout.strip() if res.returncode == 0 else ""

    model = sysctl("machdep.cpu.brand_string") or sysctl("hw.model") or platform.processor()
    mem_str = sysctl("hw.memsize")
    mem_gib = round(int(mem_str) / (1024 ** 3), 1) if mem_str.isdigit() else None
    cpus = os.cpu_count()
    return {
        "cpu_models": [model],
        "hw_model": sysctl("hw.model"),
        "memory_gib": mem_gib,
        "logical_cpus": cpus,
        "available_cpus": cpus,
        "machine": platform.machine(),
        "macos_version": platform.mac_ver()[0],
        "kernel": platform.release(),
    }


def _window_pixels(helper: Path, wid: str, snapshot: Path) -> str:
    res = subprocess.run(
        ["screencapture", "-x", "-l", wid, "-t", "png", str(snapshot)],
        capture_output=True,
        text=True,
        timeout=10,
    )
    if res.returncode != 0 or not snapshot.exists() or snapshot.stat().st_size < 256:
        raise NoEvidence(f"screencapture failed (rc={res.returncode}): {res.stderr.strip()}")
    hashed = subprocess.run(
        [str(helper), "pxhash", str(snapshot)],
        capture_output=True,
        text=True,
        timeout=10,
    )
    if hashed.returncode != 0 or not hashed.stdout.strip():
        raise NoEvidence(f"pixel hash failed: {hashed.stderr.strip()}")
    return hashed.stdout.strip()


def run_once(binary, base, name, live, rep, deadline, *, input_only=False,
             source=None, open_only=False, keep_open=False, open_limit=12):
    helper = _helper_binary()
    raw_tail = name == "raw-tail-60k.md"
    home = base / "home"
    state = home / "okilum"
    vault = base / "notes"
    state.mkdir(parents=True, mode=0o700)
    os.chmod(home, 0o700)
    os.chmod(state, 0o700)
    vault.mkdir(mode=0o700)
    source = fixtures.notes()[name] if source is None else source
    (vault / name).write_bytes(source)
    layout = {"note": name, "source": True, "live_preview": live}
    (state / "reader-ui.json").write_text(json.dumps({
        "version": 1, "appearance": "light", "last_layout": layout,
        "vaults": {str(vault): layout},
    }))
    log = state / "reader-diagnostic.log"
    env = dict(
        os.environ,
        HOME=str(home),
        XDG_CONFIG_HOME=str(home / "config"),
        XDG_CACHE_HOME=str(home / "cache"),
        XDG_DATA_HOME=str(home / "data"),
        XDG_STATE_HOME=str(home / "state"),
        OKILUM_STATE_DIR=str(state),
        OKILUM_EDITOR_LATENCY_DIAGNOSTICS="1",
        OKILUM_EDITOR_LAYOUT_DIAGNOSTICS="1",
    )
    sparkle_dir = os.environ.get("SPARKLE_DIR")
    if not sparkle_dir:
        candidate = HERE.parents[2] / "vendor" / "sparkle"
        if candidate.is_dir():
            sparkle_dir = str(candidate)
    if sparkle_dir:
        prev = env.get("DYLD_FRAMEWORK_PATH", "")
        env["DYLD_FRAMEWORK_PATH"] = f"{sparkle_dir}:{prev}" if prev else sparkle_dir

    launch_ns = time.monotonic_ns()
    app_log = (base / "app.log").open("wb")
    proc = subprocess.Popen(
        [str(binary), "--vault", str(vault), "--index-dir",
         str(base / "index"), "--note", name],
        env=env,
        stdout=app_log,
        stderr=subprocess.STDOUT,
    )
    try:
        opened = probe.wait_for(
            lambda: probe.frame_event(log, "open"), proc, deadline,
            "source content frame", open_limit,
        )
        sample = {"open_first_ms": (opened["monotonic_ns"] - launch_ns) / 1e6}
        if live:
            full = probe.wait_for(
                lambda: probe.frame_event(log, "live"), proc, deadline, "full LP frame"
            )
            if not full["live"] or full.get("limited") is not False:
                raise NoEvidence("the small fixture did not produce a complete Live Preview")
            sample["open_full_ms"] = (full["monotonic_ns"] - launch_ns) / 1e6

        def find_window():
            out = subprocess.run(
                [str(helper), "win", str(proc.pid)],
                capture_output=True, text=True, timeout=2,
            ).stdout.strip()
            return out or None

        win = probe.wait_for(find_window, proc, deadline, "one visible app window")
        if open_only:
            proof = {
                "scenario": f"{'live' if live else 'source'}:{name}", "rep": rep,
                "opened": opened, "bytes": len(source), "window": win,
                "boundary": "launch to first painted Source content frame",
            }
            (base / "sample.json").write_text(json.dumps({"sample": sample, "evidence": proof}, indent=2))
            return sample, proof

        subprocess.run([str(helper), "focus", str(proc.pid), "1366", "768"], check=True, timeout=5)
        time.sleep(0.15)
        if raw_tail:
            # Cmd+Down (125) for EOF on macOS (BOF is already the initial caret position).
            subprocess.run(
                [str(helper), "key", str(proc.pid), "125", "cmd"],
                check=True, capture_output=True, timeout=5,
            )
            time.sleep(0.15)
        before_edit = _window_pixels(helper, win, base / "edit-before.png")
        # Let WindowServer finish the capture before timing key injection.
        time.sleep(0.2)
        before_call_ns = time.monotonic_ns()
        # kVK_Return = 36, kVK_ANSI_X = 7; helper prints CLOCK_UPTIME_RAW ns right before CGEvent.postToPid
        # so Swift dyld launch (~70 ms) is excluded while full CoreGraphics -> AppKit -> GPUI is included.
        key_res = subprocess.run(
            [str(helper), "key", str(proc.pid), "36" if raw_tail else "7"],
            check=True, capture_output=True, text=True, timeout=5,
        )
        after_call_ns = time.monotonic_ns()
        try:
            sent_ns = int(key_res.stdout.strip())
        except ValueError as exc:
            raise NoEvidence(f"invalid sent_ns from mac helper: {key_res.stdout!r}") from exc
        if not (before_call_ns <= sent_ns <= after_call_ns):
            raise NoEvidence(f"helper sent_ns {sent_ns} outside [{before_call_ns}, {after_call_ns}]")
        edited = probe.wait_for(
            lambda: probe.frame_event(log, "edit", sent_ns), proc, deadline,
            "matching mutation/content frame",
        )
        if (edited["document"] != opened["document"]
                or edited["generation"] <= opened["generation"]
                or edited["mutation_ns"] < sent_ns):
            raise NoEvidence("edit frame has a stale or foreign source identity")
        sample["input_frame_ms"] = (edited["monotonic_ns"] - sent_ns) / 1e6

        # Positive control 1: window pixels changed (outside timed interval).
        if _window_pixels(helper, win, base / "edit-after.png") == before_edit:
            probe.wait_for(
                lambda: _window_pixels(helper, win, base / "edit-after.png") != before_edit,
                proc, min(deadline, time.monotonic() + 2),
                "changed edit pixels after submission",
            )
        pixel_verified_ns = time.monotonic_ns()

        # Positive control 2: copied editor buffer holds the edit.
        subprocess.run(["pbcopy"], input=b"", check=True, timeout=5)
        subprocess.run([str(helper), "key", str(proc.pid), "0", "cmd"], check=True, capture_output=True, timeout=5)
        time.sleep(0.08)
        subprocess.run([str(helper), "key", str(proc.pid), "8", "cmd"], check=True, capture_output=True, timeout=5)

        expected = source + b"\n" if raw_tail else b"x" + source
        last_copied = [b""]

        def buffer_changed():
            copied = subprocess.run(["pbpaste"], capture_output=True, timeout=2)
            last_copied[0] = copied.stdout
            return copied.returncode == 0 and copied.stdout == expected

        try:
            probe.wait_for(buffer_changed, proc, min(deadline, time.monotonic() + 2), "copied buffer via postToPid")
        except NoEvidence:
            subprocess.run(
                ["osascript", "-e",
                 'tell application "System Events" to keystroke "a" using command down',
                 "-e", "delay 0.08",
                 "-e", 'tell application "System Events" to keystroke "c" using command down'],
                capture_output=True, text=True, timeout=5,
            )
            try:
                probe.wait_for(buffer_changed, proc, deadline, "injected edit in the actual copied buffer")
            except NoEvidence as exc:
                preview = repr(last_copied[0][:80])
                raise NoEvidence(
                    f"{exc} (got {len(last_copied[0])} B vs expected {len(expected)} B, head={preview})"
                ) from exc
        proof = {
            "scenario": f"{'live' if live else 'source'}:{name}", "rep": rep,
            "opened": opened, "edited": edited, "pixels_changed": True,
            "buffer_verified": True, "binary_kind": "shipped-unpatched",
            "input": "Enter at EOF inside unclosed fence" if raw_tail else "x at BOF",
            "sent_ns": sent_ns, "edit_pixel_verified_ns": pixel_verified_ns,
        }
        if input_only:
            sample = {key: sample[key] for key in
                      (("open_first_ms", "input_frame_ms") if keep_open else ("input_frame_ms",))}
        (base / "sample.json").write_text(json.dumps({"sample": sample, "evidence": proof}, indent=2))
        return sample, proof
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=3)
        app_log.close()
