"""Unit tests for macOS Sprint pre-swap visual verification (#4281)."""
from contextlib import contextmanager
import io
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import signal
import tempfile
import time
import unittest
from unittest.mock import call, patch

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import sprint_visual


def _make_fake_helper(directory: Path, *, locked: bool = False, on_console: bool = True,
                      session_available: bool = True, screen_recording: bool = True,
                      ocr_lines=None, window_found: bool = True,
                      lock_after_calls: int = 0, ocr_timeout: str = "") -> Path:
    if ocr_lines is None:
        ocr_lines = [
            {"text": "SidebarCheck", "x": 0.05, "y": 0.14, "w": 0.10, "h": 0.02, "confidence": 0.99},
            {"text": "Sprint visual check", "x": 0.30, "y": 0.12, "w": 0.25, "h": 0.03, "confidence": 0.99},
            {"text": "Pre-swap verification body for isolated visual check.", "x": 0.30, "y": 0.20, "w": 0.45, "h": 0.02, "confidence": 0.99},
        ]
    counter_file = directory / "lock_calls.txt"
    helper = directory / "fake_vision_ocr"
    helper.write_text(
        f"""#!/usr/bin/env python3
import json, pathlib, sys, time
mode = sys.argv[1]
if mode == "--screen-locked":
    counter = pathlib.Path({str(counter_file)!r})
    n = int(counter.read_text()) if counter.exists() else 0
    n += 1
    counter.write_text(str(n))
    is_locked = {locked!r} or ({lock_after_calls!r} > 0 and n > {lock_after_calls!r})
    print(json.dumps({{"locked": is_locked, "on_console": {on_console!r}, "session_available": {session_available!r}}}))
elif mode == "--check-permissions":
    print(json.dumps({{"accessibility": True, "screen_recording": {screen_recording!r}}}))
elif mode == "--find-window-pid":
    pid = int(sys.argv[2])
    if {window_found!r}:
        print(json.dumps({{"found": True, "window_id": 4242, "pid": pid, "owner": "Okilum", "title": "VisualCheck", "x": 0.0, "y": 0.0, "w": 1200.0, "h": 760.0}}))
    else:
        print(json.dumps({{"found": False}}))
elif mode == "--ocr":
    if {ocr_timeout!r} == "always" or ({ocr_timeout!r} == "original" and "--max-edge" not in sys.argv):
        print("Vision stalled", file=sys.stderr, flush=True)
        time.sleep(10)
    print(json.dumps({ocr_lines!r}))
else:
    sys.exit(2)
""",
        encoding="utf-8",
    )
    helper.chmod(0o755)
    return helper


def _make_fake_app(directory: Path, *, write_trace: bool = True, exit_early: bool = False) -> Path:
    app = directory / "Staged-Okilum.app"
    exe = app / "Contents/MacOS/okilum"
    exe.parent.mkdir(parents=True, exist_ok=True)
    if exit_early:
        exe.write_text("#!/usr/bin/env python3\nimport sys\nsys.exit(2)\n", encoding="utf-8")
    elif write_trace:
        exe.write_text(
            """#!/usr/bin/env python3
import json, os, signal, time
from pathlib import Path
state = Path(os.environ["OKILUM_STATE_DIR"])
log = state / "reader-diagnostic.log"
events = [
    {"launch": "l1", "phase": "process_start", "elapsed_ms": 0.0, "details": {}},
    {"launch": "l1", "phase": "reader_first_paint", "elapsed_ms": 42.0, "details": {}},
    {"launch": "l1", "phase": "ui_scale", "elapsed_ms": 55.0, "details": {"reason": "first_frame"}},
]
log.write_text("\\n".join(json.dumps(e) for e in events) + "\\n", encoding="utf-8")
signal.signal(signal.SIGTERM, lambda *_: exit(0))
time.sleep(30)
""",
            encoding="utf-8",
        )
    else:
        exe.write_text(
            "#!/usr/bin/env python3\nimport signal, time\nsignal.signal(signal.SIGTERM, lambda *_: exit(0))\ntime.sleep(30)\n",
            encoding="utf-8",
        )
    exe.chmod(0o755)
    return app


class SprintVisualValidationTests(unittest.TestCase):
    def test_validate_visual_ocr_accepts_all_landmarks_in_expected_regions(self):
        verdict = sprint_visual.validate_visual_ocr(
            [
                {"text": "SidebarCheck", "x": 0.04, "y": 0.16},
                {"text": "Sprint visual check", "x": 0.28, "y": 0.14},
                {"text": "Pre-swap verification body for isolated visual check.", "x": 0.28, "y": 0.22},
            ]
        )
        self.assertTrue(verdict["ok"], verdict)
        self.assertEqual(verdict["missing"], [])

    def test_validate_visual_ocr_rejects_blank_window(self):
        verdict = sprint_visual.validate_visual_ocr([])
        self.assertFalse(verdict["ok"])
        self.assertEqual(len(verdict["missing"]), 3)

    def test_validate_visual_ocr_rejects_missing_sidebar_or_wrong_region(self):
        verdict = sprint_visual.validate_visual_ocr(
            [
                {"text": "SidebarCheck", "x": 0.60, "y": 0.16},
                {"text": "Sprint visual check", "x": 0.28, "y": 0.14},
                {"text": "Pre-swap verification body for isolated visual check.", "x": 0.28, "y": 0.22},
            ]
        )
        self.assertFalse(verdict["ok"])
        self.assertFalse(verdict["sidebar_found"])
        self.assertIn("sidebar entry 'SidebarCheck'", verdict["missing"])

    def test_validate_visual_ocr_rejects_missing_body_text(self):
        verdict = sprint_visual.validate_visual_ocr(
            [
                {"text": "SidebarCheck", "x": 0.04, "y": 0.16},
                {"text": "Sprint visual check", "x": 0.28, "y": 0.14},
            ]
        )
        self.assertFalse(verdict["ok"])
        self.assertFalse(verdict["body_found"])


class SprintVisualGuardTests(unittest.TestCase):
    def test_locked_screen_skips_without_spawning_okilum(self):
        for kwargs in (
            {"locked": True, "on_console": True, "session_available": True},
            {"locked": False, "on_console": False, "session_available": True},
            {"locked": False, "on_console": True, "session_available": False},
        ):
            with self.subTest(**kwargs), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                helper = _make_fake_helper(root, **kwargs)
                app = _make_fake_app(root)
                evidence = root / "evidence"
                status_file = root / "status"
                with patch.object(sprint_visual, "isolated_process") as spawn:
                    code, payload = sprint_visual.run_visual_check(
                        app, "900", explicit_helper=helper, evidence_dir=evidence, status_file=status_file
                    )
                self.assertEqual(code, 0)
                self.assertEqual(payload["status"], "SKIPPED")
                self.assertEqual(status_file.read_text(encoding="utf-8").splitlines()[0], "SKIPPED")
                spawn.assert_not_called()
                self.assertTrue((evidence / "result.json").is_file())

    def test_running_okilum_defers_without_stealing_focus(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            helper = _make_fake_helper(root, locked=False)
            app = _make_fake_app(root)
            status_file = root / "status"
            with patch.object(sprint_visual, "other_okilum_running", return_value=True), \
                    patch.object(sprint_visual, "isolated_process") as spawn:
                code, payload = sprint_visual.run_visual_check(
                    app, "901", explicit_helper=helper, status_file=status_file
                )
            self.assertEqual(code, sprint_visual.SPRINT_DEFERRED)
            self.assertEqual(payload["status"], "DEFERRED")
            self.assertEqual(status_file.read_text(encoding="utf-8").splitlines()[0], "DEFERRED")
            spawn.assert_not_called()

    def test_other_okilum_running_fails_safe_on_ps_error(self):
        with patch.object(sprint_visual.subprocess, "run", side_effect=OSError("ps missing")):
            self.assertTrue(sprint_visual.other_okilum_running())

    def test_other_okilum_running_matches_user_okilum_and_ignores_unrelated(self):
        uid = os.getuid()
        fake_stdout = (
            f"101 {uid} /usr/bin/python3\n"
            f"102 {uid + 1} /Applications/Okilum.app/Contents/MacOS/okilum\n"
            f"103 {uid} /Applications/Okilum.app/Contents/Library/Helpers/okilum-sync-supervisor\n"
        )
        with patch.object(sprint_visual.subprocess, "run") as run_mock:
            run_mock.return_value.returncode = 0
            run_mock.return_value.stdout = fake_stdout
            self.assertFalse(sprint_visual.other_okilum_running())

            run_mock.return_value.stdout = fake_stdout + f"204 {uid} /Applications/Okilum.app/Contents/MacOS/okilum\n"
            self.assertTrue(sprint_visual.other_okilum_running())
            self.assertFalse(sprint_visual.other_okilum_running(exclude_pids=(204,)))


class SprintVisualToolVsBuildFailureTests(unittest.TestCase):
    def test_failed_cli_uses_distinct_exit_code_when_status_cannot_be_written(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            helper = _make_fake_helper(root)
            app = _make_fake_app(root, exit_early=True)
            with patch.object(sprint_visual, "other_okilum_running", return_value=False), \
                    patch("sys.stderr", new_callable=io.StringIO) as errors:
                code = sprint_visual.main(["run", str(app), "921", "--helper", str(helper),
                                           "--status-file", tmp])
            self.assertIn("could not write status file", errors.getvalue())
            self.assertIn("FAILED", errors.getvalue())
            self.assertEqual(code, 65)

    def test_pid_window_list_error_is_not_an_empty_search(self):
        # CoreGraphics is unavailable on Linux. Check the Swift error branch
        # separately from the valid list with no matching PID.
        source = (SCRIPT_DIR / "vision_ocr.swift").read_text(encoding="utf-8")
        function = source.split("func findWindowByPID(", 1)[1].split("\n}", 1)[0]
        guard, search = function.split("CGWindowListCopyWindowInfo(", 1)[1].split("\n    }", 1)
        self.assertRegex(guard, r"exit\([1-9]\d*\)")
        self.assertNotIn("emitJSON", guard)
        self.assertIn("WindowInfoOut(found: false", search)

    def test_interrupted_prepare_removes_partial_helper(self):
        for sig in (signal.SIGTERM, signal.SIGHUP):
            self.addCleanup(signal.signal, sig, signal.getsignal(sig))
        for sig in (signal.SIGTERM, signal.SIGHUP):
            with self.subTest(sig=sig), tempfile.TemporaryDirectory() as tmp:
                def interrupt(command, **kwargs):
                    Path(command[-1]).write_bytes(b"partial")
                    signal.getsignal(sig)(sig, None)

                with patch.object(sprint_visual.subprocess, "run", side_effect=interrupt), \
                        self.assertRaises(SystemExit) as stopped:
                    sprint_visual.main(["prepare", "--cache-dir", tmp])
                self.assertEqual(stopped.exception.code, 128 + sig)
                self.assertEqual(list(Path(tmp).iterdir()), [])

    def test_successful_ocr_cannot_pass_a_build_that_exited_after_capture(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            app = _make_fake_app(root)
            helper = _make_fake_helper(root)
            real_process = sprint_visual.isolated_process
            real_ocr = sprint_visual.run_vision_ocr
            process = None

            @contextmanager
            def launch(*args):
                nonlocal process
                with real_process(*args) as process:
                    yield process

            def read_after_exit(helper, shot, **kwargs):
                process.terminate()
                process.wait(timeout=5)
                return real_ocr(helper, shot, **kwargs)

            with patch.object(sprint_visual, "other_okilum_running", return_value=False), \
                    patch.object(sprint_visual, "isolated_process", launch), \
                    patch.object(sprint_visual, "capture_window_screenshot", return_value=(True, "")), \
                    patch.object(sprint_visual, "run_vision_ocr", side_effect=read_after_exit):
                code, payload = sprint_visual.run_visual_check(app, "919", explicit_helper=helper)
            self.assertTrue(payload["ocr"]["ok"])
            self.assertEqual(payload["status"], "FAILED")
            self.assertNotEqual(code, 0)
            self.assertIn("after its window appeared", payload["reason"])

    def test_bad_frame_survives_later_capture_or_ocr_failure(self):
        for error in ("capture", "ocr"):
            with self.subTest(error=error), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                app = _make_fake_app(root)
                helper = _make_fake_helper(root)
                clock = [0.0]

                def capture(_wid, shot):
                    clock[0] += 1.0
                    shot.unlink(missing_ok=True)
                    if clock[0] == 2 and error == "capture":
                        return False, "capture failed"
                    shot.write_bytes(b"blank" if clock[0] == 1 else b"unreadable")
                    return True, ""

                with patch.object(sprint_visual, "other_okilum_running", return_value=False), \
                        patch.object(sprint_visual, "capture_window_screenshot", side_effect=capture), \
                        patch.object(sprint_visual, "run_vision_ocr", side_effect=[[], None]), \
                        patch.object(sprint_visual.time, "monotonic", side_effect=lambda: clock[0]):
                    code, payload = sprint_visual.run_visual_check(
                        app, "920", explicit_helper=helper, evidence_dir=root, settle_timeout_s=2.0
                    )
                self.assertEqual(clock[0], 2.0)
                self.assertEqual(payload["status"], "FAILED")
                self.assertNotEqual(code, 0)
                self.assertIn("Missing visual landmark", payload["reason"])
                self.assertEqual((root / "pre-swap.png").read_bytes(), b"blank")

    def test_tool_failure_missing_helper_lets_install_proceed(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            app = _make_fake_app(root)
            status_file = root / "status"
            buf = io.StringIO()
            with patch.object(sprint_visual, "ensure_helper", return_value=None), \
                    patch("sys.stdout", buf):
                code, payload = sprint_visual.run_visual_check(app, "910", status_file=status_file)
            self.assertEqual(code, 0)
            self.assertEqual(payload["status"], "TOOL_ERROR")
            self.assertIn("visual check did not run:", buf.getvalue())
            self.assertEqual(status_file.read_text(encoding="utf-8").splitlines()[0], "TOOL_ERROR")

    def test_tool_failure_missing_screen_recording_permission_lets_install_proceed(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            helper = _make_fake_helper(root, screen_recording=False)
            app = _make_fake_app(root)
            status_file = root / "status"
            buf = io.StringIO()
            with patch.object(sprint_visual, "other_okilum_running", return_value=False), \
                    patch.object(sprint_visual, "isolated_process") as spawn, \
                    patch("sys.stdout", buf):
                code, payload = sprint_visual.run_visual_check(
                    app, "911", explicit_helper=helper, status_file=status_file
                )
            self.assertEqual(code, 0)
            self.assertEqual(payload["status"], "TOOL_ERROR")
            self.assertIn("visual check did not run:", buf.getvalue())
            self.assertIn("Screen Recording", buf.getvalue())
            spawn.assert_not_called()

    def test_tool_failure_screencapture_crash_lets_install_proceed(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            helper = _make_fake_helper(root)
            app = _make_fake_app(root, write_trace=True)
            status_file = root / "status"
            buf = io.StringIO()
            with patch.object(sprint_visual, "other_okilum_running", return_value=False), \
                    patch.object(sprint_visual, "capture_window_screenshot", return_value=(False, "screencapture exited 1")), \
                    patch("sys.stdout", buf):
                code, payload = sprint_visual.run_visual_check(
                    app, "912", explicit_helper=helper, status_file=status_file, timeout_s=5.0, settle_timeout_s=0.1
                )
            self.assertEqual(code, 0)
            self.assertEqual(payload["status"], "TOOL_ERROR")
            self.assertIn("visual check did not run: screencapture exited 1", buf.getvalue())
            self.assertEqual(status_file.read_text(encoding="utf-8").splitlines()[0], "TOOL_ERROR")

    def test_tool_failure_vision_ocr_crash_lets_install_proceed(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            helper = _make_fake_helper(root)
            app = _make_fake_app(root, write_trace=True)
            status_file = root / "status"
            buf = io.StringIO()

            def fake_capture(_wid, target_png):
                target_png.write_bytes(b"\x89PNG\r\n\x1a\n" + b"0" * 2048)
                return True, ""

            with patch.object(sprint_visual, "other_okilum_running", return_value=False), \
                    patch.object(sprint_visual, "capture_window_screenshot", side_effect=fake_capture), \
                    patch.object(sprint_visual, "run_vision_ocr", return_value=None), \
                    patch("sys.stdout", buf):
                code, payload = sprint_visual.run_visual_check(
                    app, "913", explicit_helper=helper, status_file=status_file, timeout_s=5.0, settle_timeout_s=0.1
                )
            self.assertEqual(code, 0)
            self.assertEqual(payload["status"], "TOOL_ERROR")
            self.assertIn("visual check did not run: Vision OCR failed", buf.getvalue())
            self.assertEqual(status_file.read_text(encoding="utf-8").splitlines()[0], "TOOL_ERROR")

    def test_build_failure_no_window_within_timeout_blocks_install(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            helper = _make_fake_helper(root, window_found=False)
            app = _make_fake_app(root, write_trace=True)
            status_file = root / "status"
            with patch.object(sprint_visual, "other_okilum_running", return_value=False):
                code, payload = sprint_visual.run_visual_check(
                    app, "914", explicit_helper=helper, status_file=status_file, timeout_s=0.25
                )
            self.assertEqual(code, sprint_visual.SPRINT_BUILD_FAILED)
            self.assertEqual(payload["status"], "FAILED")
            self.assertIn("had no visible window", payload["reason"])
            self.assertEqual(status_file.read_text(encoding="utf-8").splitlines()[0], "FAILED")

    def test_tool_failure_window_search_lets_install_proceed(self):
        failures = {
            "exit": "#!/bin/sh\nexit 3\n",
            "garbage": "#!/bin/sh\necho nonsense\n",
            "no answer": "#!/bin/sh\necho '{}'\n",
        }
        for name, script in failures.items():
            with self.subTest(name), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                broken = root / "broken"
                broken.write_text(script, encoding="utf-8")
                broken.chmod(0o755)
                self.assertIsNone(sprint_visual.find_window_by_pid(broken, 1))
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            helper = _make_fake_helper(root)
            app = _make_fake_app(root, write_trace=True)
            status_file = root / "status"
            with patch.object(sprint_visual, "other_okilum_running", return_value=False), \
                    patch.object(sprint_visual, "find_window_by_pid", return_value=None):
                code, payload = sprint_visual.run_visual_check(
                    app, "916", explicit_helper=helper, status_file=status_file, timeout_s=1.5
                )
            self.assertEqual(code, 0)
            self.assertIn("could not list windows", payload["reason"])
            self.assertEqual(status_file.read_text(encoding="utf-8").splitlines()[0], "TOOL_ERROR")

    def test_one_failed_search_does_not_hide_a_build_without_window(self):
        def searches(failures_at_end):
            clock = {"now": 0.0}

            def search(_helper, _pid):
                clock["now"] += 1.0
                return None if clock["now"] > 10 - failures_at_end else {"found": False}

            return clock, search

        for failures, status in ((1, "FAILED"), (2, "FAILED"), (3, "TOOL_ERROR")):
            with self.subTest(failures), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                helper = _make_fake_helper(root)
                app = _make_fake_app(root, write_trace=True)
                clock, search = searches(failures)
                with patch.object(sprint_visual, "other_okilum_running", return_value=False), \
                        patch.object(sprint_visual, "is_screen_locked", return_value=False), \
                        patch.object(sprint_visual, "find_window_by_pid", side_effect=search), \
                        patch.object(sprint_visual.time, "monotonic", side_effect=lambda: clock["now"]):
                    _code, payload = sprint_visual.run_visual_check(
                        app, "918", explicit_helper=helper, timeout_s=10.0
                    )
                self.assertEqual(payload["status"], status)

    def test_screen_lock_ends_the_wait_for_a_window_early(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            helper = _make_fake_helper(root, window_found=False)
            app = _make_fake_app(root, write_trace=True)
            started = time.monotonic()
            with patch.object(sprint_visual, "other_okilum_running", return_value=False), \
                    patch.object(sprint_visual, "is_screen_locked", side_effect=[False, True, True]):
                code, payload = sprint_visual.run_visual_check(app, "917", explicit_helper=helper, timeout_s=20.0)
            self.assertEqual((code, payload["status"]), (0, "SKIPPED"))
            self.assertLess(time.monotonic() - started, 10.0)

    def test_only_prepare_compiles_the_helper(self):
        with tempfile.TemporaryDirectory() as tmp, \
                patch.object(sprint_visual.subprocess, "run", side_effect=FileNotFoundError("swiftc")) as run:
            cache = Path(tmp)
            self.assertIsNone(sprint_visual.ensure_helper(cache))
            self.assertEqual(sprint_visual.main(["screen-locked", "--cache-dir", tmp]), 1)
            run.assert_not_called()
            self.assertEqual(sprint_visual.main(["prepare", "--cache-dir", tmp]), 0)
            run.assert_called_once()

    def test_build_that_ends_after_its_window_blocks_install(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            helper = _make_fake_helper(root)
            app = _make_fake_app(root, write_trace=True)
            status_file = root / "status"
            pids = []

            def window(_helper, pid):
                pids.append(pid)
                return {"found": True, "window_id": 7, "w": 900, "h": 700}

            def capture(_wid, _png):
                os.kill(pids[-1], signal.SIGKILL)
                return False, "could not create image from window"

            with patch.object(sprint_visual, "other_okilum_running", return_value=False), \
                    patch.object(sprint_visual, "find_window_by_pid", side_effect=window), \
                    patch.object(sprint_visual, "capture_window_screenshot", side_effect=capture):
                code, payload = sprint_visual.run_visual_check(
                    app, "915", explicit_helper=helper, status_file=status_file, timeout_s=5.0, settle_timeout_s=3.0
                )
            self.assertEqual(code, sprint_visual.SPRINT_BUILD_FAILED)
            self.assertIn("after its window appeared", payload["reason"])
            self.assertEqual(status_file.read_text(encoding="utf-8").splitlines()[0], "FAILED")

    def test_screen_locked_mid_check_during_ocr_skips_instead_of_failing(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            # First --screen-locked call returns unlocked, second (mid-check re-check) returns locked.
            helper = _make_fake_helper(root, ocr_lines=[], lock_after_calls=1)
            app = _make_fake_app(root, write_trace=True)
            status_file = root / "status"

            def fake_capture(_wid, target_png):
                target_png.write_bytes(b"\x89PNG\r\n\x1a\n" + b"0" * 2048)
                return True, ""

            with patch.object(sprint_visual, "other_okilum_running", return_value=False), \
                    patch.object(sprint_visual, "capture_window_screenshot", side_effect=fake_capture):
                code, payload = sprint_visual.run_visual_check(
                    app, "915", explicit_helper=helper, status_file=status_file, timeout_s=5.0, settle_timeout_s=0.1
                )
            self.assertEqual(code, 0)
            self.assertEqual(payload["status"], "SKIPPED")
            self.assertIn("screen locked during visual check", payload["reason"])

    def test_screen_locked_mid_check_during_window_wait_skips_instead_of_failing(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            helper = _make_fake_helper(root, window_found=False, lock_after_calls=1)
            app = _make_fake_app(root, write_trace=True)
            with patch.object(sprint_visual, "other_okilum_running", return_value=False):
                code, payload = sprint_visual.run_visual_check(
                    app, "916", explicit_helper=helper, timeout_s=0.25
                )
            self.assertEqual(code, 0)
            self.assertEqual(payload["status"], "SKIPPED")
            self.assertIn("screen locked during visual check", payload["reason"])

    def test_prepare_subcommand_never_fails(self):
        buf = io.StringIO()
        with patch.object(sprint_visual, "ensure_helper", return_value=None), \
                patch("sys.stdout", buf):
            rc = sprint_visual.main(["prepare"])
        self.assertEqual(rc, 0)
        self.assertIn("visual check did not run:", buf.getvalue())


class SprintVisualEndToEndTests(unittest.TestCase):
    def run_ocr_timeout_case(self, timeout_mode):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            helper = _make_fake_helper(root, ocr_timeout=timeout_mode)
            app = _make_fake_app(root)
            evidence = root / "evidence"
            status_file = root / "status"
            png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR" + struct.pack(">II", 5120, 2880)
            png += bytes(2048)
            attempts = []
            communicate = subprocess.Popen.communicate

            def capture(_window_id, target_png):
                target_png.write_bytes(png)
                return True, ""

            def short_ocr_timeout(process, input=None, timeout=None):
                if process.args[1:2] == ["--ocr"]:
                    attempts.append((process.pid, process.args[3:], timeout))
                    timeout = 0.5
                return communicate(process, input=input, timeout=timeout)

            with patch.object(sprint_visual, "other_okilum_running", return_value=False), \
                    patch.object(sprint_visual, "capture_window_screenshot", side_effect=capture) as capture_mock, \
                    patch.object(subprocess.Popen, "communicate", short_ocr_timeout), \
                    patch.object(os, "killpg", wraps=os.killpg) as kill_group:
                code, payload = sprint_visual.run_visual_check(
                    app, "921", explicit_helper=helper, evidence_dir=evidence,
                    status_file=status_file, timeout_s=5.0, settle_timeout_s=0.0,
                )

            saved = json.loads((evidence / "result.json").read_text(encoding="utf-8"))
            self.assertEqual(saved, payload)
            self.assertEqual((evidence / "pre-swap.png").read_bytes(), png)
            self.assertEqual(status_file.read_text(encoding="utf-8").splitlines()[0], payload["status"])
            capture_mock.assert_called_once()
            return code, saved, attempts, kill_group.call_args_list

    def test_ocr_timeout_retries_with_downscale_and_records_diagnostics(self):
        code, saved, attempts, kills = self.run_ocr_timeout_case("original")
        self.assertEqual((code, saved["status"]), (0, "OK"))
        self.assertEqual([(args, timeout) for _, args, timeout in attempts],
                         [([], 30), (["--max-edge", "2560"], 15)])
        self.assertEqual(kills, [call(attempts[0][0], signal.SIGKILL)])
        failed, recovered = saved["ocr_attempts"]
        for index, attempt in enumerate((failed, recovered), 1):
            self.assertEqual(attempt["attempt"], index)
            self.assertEqual((attempt["png_width"], attempt["png_height"]), (5120, 2880))
            self.assertGreater(attempt["elapsed_ms"], 0)
        self.assertEqual((failed["outcome"], failed["exit_code"], failed["stderr"], failed["max_edge"]),
                         ("timeout", -signal.SIGKILL, "Vision stalled\n", None))
        self.assertEqual((recovered["outcome"], recovered["exit_code"], recovered["stderr"], recovered["max_edge"]),
                         ("ok", 0, "", 2560))

    def test_exhausted_ocr_timeout_blocks_install(self):
        code, saved, attempts, kills = self.run_ocr_timeout_case("always")
        self.assertEqual((code, saved["status"]), (sprint_visual.SPRINT_BUILD_FAILED, "FAILED"))
        self.assertIn("timed out", saved["reason"])
        self.assertEqual(len(attempts), 2)
        self.assertEqual(kills, [call(pid, signal.SIGKILL) for pid, _, _ in attempts])
        self.assertEqual([attempt["outcome"] for attempt in saved["ocr_attempts"]], ["timeout", "timeout"])

    def test_passes_with_isolated_profile_single_screenshot_and_evidence(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            helper = _make_fake_helper(root)
            app = _make_fake_app(root, write_trace=True)
            evidence = root / "evidence"
            status_file = root / "status"
            captures = []

            def fake_capture(window_id, target_png):
                captures.append(window_id)
                target_png.write_bytes(b"\x89PNG\r\n\x1a\n" + b"0" * 2048)
                return True, ""

            with patch.object(sprint_visual, "other_okilum_running", return_value=False), \
                    patch.object(sprint_visual, "capture_window_screenshot", side_effect=fake_capture):
                code, payload = sprint_visual.run_visual_check(
                    app, "902", explicit_helper=helper, evidence_dir=evidence,
                    status_file=status_file, timeout_s=5.0, settle_timeout_s=1.0
                )

            self.assertEqual(code, 0, payload)
            self.assertEqual(payload["status"], "OK")
            self.assertEqual(captures, [4242])
            self.assertTrue((evidence / "pre-swap.png").is_file())
            self.assertEqual(status_file.read_text(encoding="utf-8").splitlines()[0], "OK")
            saved = json.loads((evidence / "result.json").read_text(encoding="utf-8"))
            self.assertEqual(saved["status"], "OK")
            self.assertEqual(saved["build"], "902")

    def test_fails_when_ocr_shows_blank_window(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            helper = _make_fake_helper(root, ocr_lines=[])
            app = _make_fake_app(root, write_trace=True)
            evidence = root / "evidence"
            status_file = root / "status"

            def fake_capture(_window_id, target_png):
                target_png.write_bytes(b"\x89PNG\r\n\x1a\n" + b"0" * 2048)
                return True, ""

            with patch.object(sprint_visual, "other_okilum_running", return_value=False), \
                    patch.object(sprint_visual, "capture_window_screenshot", side_effect=fake_capture):
                code, payload = sprint_visual.run_visual_check(
                    app, "903", explicit_helper=helper, evidence_dir=evidence,
                    status_file=status_file, timeout_s=5.0, settle_timeout_s=0.1
                )

            self.assertEqual(code, sprint_visual.SPRINT_BUILD_FAILED)
            self.assertEqual(payload["status"], "FAILED")
            self.assertEqual(status_file.read_text(encoding="utf-8").splitlines()[0], "FAILED")
            self.assertIn("Missing visual landmark", payload["reason"])
            self.assertTrue((evidence / "pre-swap.png").is_file())

    def test_fails_when_staged_app_exits_before_first_frame(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            helper = _make_fake_helper(root)
            app = _make_fake_app(root, exit_early=True)
            status_file = root / "status"
            with patch.object(sprint_visual, "other_okilum_running", return_value=False):
                code, payload = sprint_visual.run_visual_check(
                    app, "904", explicit_helper=helper, status_file=status_file, timeout_s=5.0
                )
            self.assertEqual(code, sprint_visual.SPRINT_BUILD_FAILED)
            self.assertEqual(payload["status"], "FAILED")
            self.assertEqual(status_file.read_text(encoding="utf-8").splitlines()[0], "FAILED")
            self.assertIn("exited 2 before first frame", payload["reason"])


if __name__ == "__main__":
    unittest.main()
