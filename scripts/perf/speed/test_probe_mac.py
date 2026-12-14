import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import probe_mac  # noqa: E402


class FakeProc:
    def __init__(self, pid=4242):
        self.pid = pid
        self.returncode = None

    def poll(self):
        return self.returncode


class MacProbeSecurityAndIdentityTests(unittest.TestCase):
    def test_verify_open_identity_accepts_matching_fixture_and_rejects_mismatch(self):
        with tempfile.TemporaryDirectory() as tmp:
            vault = Path(tmp) / "notes"
            vault.mkdir()
            log = Path(tmp) / "reader-diagnostic.log"
            opened = {
                "purpose": "open", "outcome": "painted",
                "document": 4, "generation": 1,
                "current_document": 4, "current_generation": 1,
                "monotonic_ns": 500, "frame_start_ns": 450, "presented_ns": 480,
            }
            rows = [
                {"launch": "L1", "phase": "primary_selection", "vault": str(vault.resolve()),
                 "details": {"path": "ten-mib.md", "cached": False}},
                {"launch": "L1", "phase": "source_open_layout", "vault": None,
                 "details": {"duration_ms": 19.5, "rows": 204803, "bytes": 10485760}},
                {"launch": "L1", "phase": "editor_latency_frame", "vault": str(vault.resolve()),
                 "details": opened},
            ]
            log.write_text("\n".join(map(json.dumps, rows)) + "\n", encoding="utf-8")

            # Matching fixture passes.
            probe_mac.verify_open_identity(log, opened, vault, "ten-mib.md", 10485760)

            # Wrong expected note name must fail.
            with self.assertRaises(probe_mac.NoEvidence):
                probe_mac.verify_open_identity(log, opened, vault, "tiny.md", 10485760)

            # Wrong expected byte size must fail.
            with self.assertRaises(probe_mac.NoEvidence):
                probe_mac.verify_open_identity(log, opened, vault, "ten-mib.md", 3072)

            # Missing primary_selection or source_open_layout must fail.
            log.write_text(json.dumps(rows[-1]) + "\n", encoding="utf-8")
            with self.assertRaises(probe_mac.NoEvidence):
                probe_mac.verify_open_identity(log, opened, vault, "ten-mib.md", 10485760)

    def test_require_frontmost_refuses_foreign_foreground_pid(self):
        helper = Path("/fake/helper")
        with mock.patch("subprocess.run") as run:
            run.return_value = subprocess.CompletedProcess([str(helper), "frontpid"], 0, stdout="4242\n", stderr="")
            probe_mac._require_frontmost(helper, 4242, "key injection")

            run.return_value = subprocess.CompletedProcess([str(helper), "frontpid"], 0, stdout="9999\n", stderr="")
            with self.assertRaises(probe_mac.NoEvidence):
                probe_mac._require_frontmost(helper, 4242, "key injection")

    def test_verify_copied_buffer_restores_pasteboard_and_redacts_foreign_text(self):
        helper = Path("/fake/helper")
        proc = FakeProc(pid=4242)
        previous_clipboard = b"USER_ORIGINAL_CLIPBOARD_DATA"
        foreign_secret = b"TOP_SECRET_CORPORATE_TOKEN_DO_NOT_LEAK"
        expected = b"x# Tiny\n"
        pbcopy_inputs = []

        def fake_run(cmd, **kwargs):
            if cmd == ["pbpaste"]:
                # First call saves previous clipboard; later calls simulate foreign app copy.
                data = previous_clipboard if not pbcopy_inputs else foreign_secret
                return subprocess.CompletedProcess(cmd, 0, stdout=data, stderr=b"")
            if cmd == ["pbcopy"]:
                pbcopy_inputs.append(kwargs.get("input"))
                return subprocess.CompletedProcess(cmd, 0, stdout=b"", stderr=b"")
            if cmd == [str(helper), "frontpid"]:
                return subprocess.CompletedProcess(cmd, 0, stdout="4242\n", stderr="")
            if cmd and cmd[0] == "osascript":
                return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
            raise AssertionError(f"unexpected subprocess command: {cmd}")

        with mock.patch("subprocess.run", side_effect=fake_run):
            with self.assertRaises(probe_mac.NoEvidence) as ctx:
                probe_mac._verify_copied_buffer(helper, proc, expected, time.monotonic() + 0.05)

        message = str(ctx.exception)
        self.assertNotIn("TOP_SECRET", message)
        self.assertNotIn("CORPORATE", message)
        self.assertIn(hashlib.sha256(foreign_secret).hexdigest()[:12], message)
        self.assertIn(f"{len(foreign_secret)} B", message)
        # First pbcopy cleared the pasteboard; finally restored previous_clipboard.
        self.assertEqual(pbcopy_inputs[0], b"")
        self.assertEqual(pbcopy_inputs[-1], previous_clipboard)

    def test_verify_copied_buffer_aborts_before_osascript_when_focus_lost(self):
        helper = Path("/fake/helper")
        proc = FakeProc(pid=4242)
        previous_clipboard = b"KEEP_ME"
        osascript_called = []
        pbcopy_inputs = []

        def fake_run(cmd, **kwargs):
            if cmd == ["pbpaste"]:
                return subprocess.CompletedProcess(cmd, 0, stdout=previous_clipboard, stderr=b"")
            if cmd == ["pbcopy"]:
                pbcopy_inputs.append(kwargs.get("input"))
                return subprocess.CompletedProcess(cmd, 0, stdout=b"", stderr=b"")
            if cmd == [str(helper), "frontpid"]:
                return subprocess.CompletedProcess(cmd, 0, stdout="7777\n", stderr="")
            if cmd and cmd[0] == "osascript":
                osascript_called.append(cmd)
                return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
            raise AssertionError(f"unexpected subprocess command: {cmd}")

        with mock.patch("subprocess.run", side_effect=fake_run):
            with self.assertRaises(probe_mac.NoEvidence):
                probe_mac._verify_copied_buffer(helper, proc, b"x# Tiny\n", time.monotonic() + 0.5)

        self.assertEqual(osascript_called, [])
        self.assertEqual(pbcopy_inputs, [])


if __name__ == "__main__":
    unittest.main()
