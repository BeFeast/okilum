import json
from pathlib import Path
import sys
import tempfile
import time
import unittest
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "editor"))

import collect_gnome_wayland as cgw  # noqa: E402
import probe  # noqa: E402


class IsolationChecks(unittest.TestCase):
    def test_accepts_clean_gap_and_settle_frames(self):
        t0 = 1_000_000_000
        sent = t0 + int(185.5 * 1e6)
        res = cgw.check_harness_isolation(
            before_shot_done_ns=t0,
            sent_ns=sent,
            settle_frames=2,
            min_post_screenshot_gap_ms=50.0,
            min_settle_frames=2,
        )
        self.assertTrue(res["ok"])
        self.assertAlmostEqual(res["post_screenshot_gap_ms"], 185.5, places=3)
        self.assertEqual(res["settle_frames"], 2)

    def test_rejects_zero_ms_screenshot_overlap(self):
        """Regression guard for #3564: 0 ms post-screenshot gap must fail."""
        t0 = 1_000_000_000
        with self.assertRaises(probe.NoEvidence) as ctx:
            cgw.check_harness_isolation(
                before_shot_done_ns=t0,
                sent_ns=t0 + 100_000,  # 0.1 ms
                settle_frames=2,
                min_post_screenshot_gap_ms=50.0,
                min_settle_frames=2,
            )
        self.assertIn("post-screenshot gap", str(ctx.exception))

    def test_rejects_insufficient_compositor_settle_frames(self):
        t0 = 1_000_000_000
        with self.assertRaises(probe.NoEvidence) as ctx:
            cgw.check_harness_isolation(
                before_shot_done_ns=t0,
                sent_ns=t0 + int(200 * 1e6),
                settle_frames=1,
                min_post_screenshot_gap_ms=50.0,
                min_settle_frames=2,
            )
        self.assertIn("compositor settle frames", str(ctx.exception))

    def test_rejects_negative_gap(self):
        t0 = 1_000_000_000
        with self.assertRaises(probe.NoEvidence):
            cgw.check_harness_isolation(
                before_shot_done_ns=t0 + 5_000_000,
                sent_ns=t0,
                settle_frames=2,
            )


class Helpers(unittest.TestCase):
    def test_clutter_keyval_expr(self):
        self.assertEqual(cgw.clutter_keyval_expr("x"), "imports.gi.Clutter.KEY_x")
        self.assertEqual(cgw.clutter_keyval_expr("a"), "imports.gi.Clutter.KEY_a")
        for bad in ("", "ab", "!", " ", "é"):
            with self.assertRaises(ValueError):
                cgw.clutter_keyval_expr(bad)

    def test_in_app_ms(self):
        ev = {"key_received_ns": 10_000_000, "presented_ns": 16_500_000, "monotonic_ns": 32_000_000}
        self.assertAlmostEqual(cgw.in_app_ms(ev), 6.5, places=3)
        fallback = {"key_received_ns": 10_000_000, "presented_ns": 0, "monotonic_ns": 22_000_000}
        self.assertAlmostEqual(cgw.in_app_ms(fallback), 12.0, places=3)
        with self.assertRaises(probe.NoEvidence):
            cgw.in_app_ms({"key_received_ns": 20_000_000, "presented_ns": 15_000_000, "monotonic_ns": 25_000_000})

    def test_edit_frame_after_filters_generation_and_time(self):
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp) / "reader-diagnostic.log"
            lines = [
                json.dumps({"phase": "editor_latency_frame", "details": {"purpose": "open", "outcome": "painted", "generation": 1, "monotonic_ns": 100}}),
                json.dumps({"phase": "editor_latency_frame", "details": {"purpose": "edit", "outcome": "painted", "generation": 2, "monotonic_ns": 200}}),
                json.dumps({"phase": "editor_latency_frame", "details": {"purpose": "edit", "outcome": "painted", "generation": 3, "monotonic_ns": 300}}),
            ]
            log.write_text("\n".join(lines) + "\n")
            found = cgw._edit_frame_after(log, min_monotonic_ns=210, min_generation=2)
            self.assertIsNotNone(found)
            self.assertEqual(found["generation"], 3)
            self.assertIsNone(cgw._edit_frame_after(log, min_monotonic_ns=300, min_generation=2))
            self.assertIsNone(cgw._edit_frame_after(log, min_monotonic_ns=210, min_generation=3))


class FakeProc:
    def __init__(self, log_path):
        self.pid = 4242
        self._log_path = log_path
        self.returncode = None

    def poll(self):
        return self.returncode

    def terminate(self):
        self.returncode = 0

    def wait(self, timeout=None):
        self.returncode = 0
        return 0

    def kill(self):
        self.returncode = -9


class FakeSession:
    def __init__(self, log_path, *, settle_frames_returned=2, settle_sleep_s=0.0):
        self.log_path = log_path
        self.settle_frames_returned = settle_frames_returned
        self.settle_sleep_s = settle_sleep_s
        self.events = []
        self.generation = 1
        self._shot_n = 0

    def _append_frame(self, purpose, sent_ns):
        self.generation += 1
        rec = {
            "phase": "editor_latency_frame",
            "details": {
                "purpose": purpose,
                "outcome": "painted",
                "document": "doc-tiny",
                "generation": self.generation,
                "key_received_ns": sent_ns + 2_000_000,
                "mutation_ns": sent_ns + 4_000_000,
                "frame_start_ns": sent_ns + 6_000_000,
                "presented_ns": sent_ns + 7_500_000,
                "monotonic_ns": sent_ns + 23_500_000,
            },
        }
        with self.log_path.open("a") as f:
            f.write(json.dumps(rec) + "\n")

    def windows_for_pid(self, pid):
        return [{"id": 1, "pid": pid, "focused": True, "rect": [0, 0, 1366, 768]}]

    def focus_pid(self, pid):
        self.events.append("focus")
        return {"id": 1, "focused": True}

    def screenshot_hash(self, out_path):
        self._shot_n += 1
        Path(out_path).write_bytes(f"png-{self._shot_n}".encode())
        self.events.append(f"shot:{Path(out_path).name}")
        return f"hash-{self._shot_n}"

    def wait_compositor_frames(self, frames=2, timeout_s=2.0):
        self.events.append(f"settle:{frames}")
        if self.settle_sleep_s > 0:
            time.sleep(self.settle_sleep_s)
        return {
            "frames": self.settle_frames_returned,
            "elapsed_ms": round(self.settle_sleep_s * 1000, 3),
            "refresh_hz": 60.0,
        }

    def send_key(self, keyval_expr, ctrl=False):
        key_name = keyval_expr.rsplit("KEY_", 1)[-1]
        self.events.append(f"key:{'C-' if ctrl else ''}{key_name}")
        if not ctrl and len(key_name) == 1:
            self._append_frame("edit", time.monotonic_ns())
        return time.monotonic_ns() // 1000


class RunOnceWaylandFlow(unittest.TestCase):
    def test_before_shot_settle_warmup_burst_then_measured_key(self):
        source = b"# Tiny note\nhello\n"
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp) / "run"
            fake_bin = Path(tmp) / "okilum"
            fake_bin.write_bytes(b"#!/bin/sh\n")
            log_path = base / "home" / "okilum" / "reader-diagnostic.log"
            session = FakeSession(log_path, settle_frames_returned=2, settle_sleep_s=0.02)

            def fake_popen(cmd, env=None, stdout=None, stderr=None):
                log_path.parent.mkdir(parents=True, exist_ok=True)
                open_rec = {
                    "phase": "editor_latency_frame",
                    "details": {
                        "purpose": "open",
                        "outcome": "painted",
                        "document": "doc-tiny",
                        "generation": 1,
                        "monotonic_ns": time.monotonic_ns() + 1_000_000,
                    },
                }
                log_path.write_text(json.dumps(open_rec) + "\n")
                return FakeProc(log_path)

            def fake_run(cmd, env=None, capture_output=None, timeout=None):
                if cmd[:1] == ["wl-paste"]:
                    return mock.Mock(returncode=0, stdout=b"abcx" + source)
                return mock.Mock(returncode=0, stdout=b"")

            with mock.patch.object(cgw.subprocess, "Popen", side_effect=fake_popen), \
                 mock.patch.object(cgw.subprocess, "run", side_effect=fake_run):
                sample, proof = cgw.run_once_wayland(
                    session,
                    fake_bin,
                    base,
                    "tiny.md",
                    1,
                    time.monotonic() + 30,
                    source=source,
                    settle_frames=2,
                    min_post_screenshot_gap_ms=50.0,
                    warmup_keys="abc",
                    burst_interval_ms=20.0,
                )

            self.assertEqual(
                session.events,
                [
                    "focus",
                    "key:C-Home",
                    "shot:edit-before.png",
                    "settle:2",
                    "key:a",
                    "key:b",
                    "key:c",
                    "key:x",
                    "shot:edit-after.png",
                    "key:C-a",
                    "key:C-c",
                ],
            )
            self.assertTrue(proof["pixels_changed"])
            self.assertTrue(proof["buffer_verified"])
            self.assertTrue(proof["harness_isolation"]["ok"])
            self.assertGreaterEqual(proof["post_screenshot_gap_ms"], 50.0)
            self.assertEqual(proof["warmup_keys"], "abc")
            self.assertEqual(len(proof["warmup_key_events"]), 3)
            self.assertEqual([e["key"] for e in proof["warmup_key_events"]], ["a", "b", "c"])
            self.assertAlmostEqual(sample["in_app_ms"], 5.5, places=3)
            self.assertAlmostEqual(proof["in_app_ms"], 5.5, places=3)

    def test_fails_round_when_isolation_gap_is_violated(self):
        source = b"# Tiny note\nhello\n"
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp) / "run-overlap"
            fake_bin = Path(tmp) / "okilum"
            fake_bin.write_bytes(b"#!/bin/sh\n")
            log_path = base / "home" / "okilum" / "reader-diagnostic.log"
            session = FakeSession(log_path, settle_frames_returned=2, settle_sleep_s=0.0)

            def fake_popen(cmd, env=None, stdout=None, stderr=None):
                log_path.parent.mkdir(parents=True, exist_ok=True)
                open_rec = {
                    "phase": "editor_latency_frame",
                    "details": {
                        "purpose": "open",
                        "outcome": "painted",
                        "document": "doc-tiny",
                        "generation": 1,
                        "monotonic_ns": time.monotonic_ns() + 1_000_000,
                    },
                }
                log_path.write_text(json.dumps(open_rec) + "\n")
                return FakeProc(log_path)

            with mock.patch.object(cgw.subprocess, "Popen", side_effect=fake_popen), \
                 mock.patch.object(cgw.subprocess, "run", return_value=mock.Mock(returncode=0, stdout=b"")):
                with self.assertRaises(probe.NoEvidence) as ctx:
                    cgw.run_once_wayland(
                        session,
                        fake_bin,
                        base,
                        "tiny.md",
                        1,
                        time.monotonic() + 30,
                        source=source,
                        settle_frames=2,
                        min_post_screenshot_gap_ms=50.0,
                        warmup_keys="",
                        burst_interval_ms=0.0,
                    )
            self.assertIn("post-screenshot gap", str(ctx.exception))


if __name__ == "__main__":
    unittest.main()
