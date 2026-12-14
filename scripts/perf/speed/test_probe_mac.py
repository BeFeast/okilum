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

    def test_verify_open_identity_rejects_intervening_second_note_in_same_launch(self):
        with tempfile.TemporaryDirectory() as tmp:
            vault = Path(tmp) / "notes"
            vault.mkdir()
            log = Path(tmp) / "reader-diagnostic.log"
            second_opened = {
                "purpose": "open", "outcome": "painted",
                "document": 5, "generation": 1,
                "current_document": 5, "current_generation": 1,
                "monotonic_ns": 900, "frame_start_ns": 850, "presented_ns": 880,
            }
            # Launch first selected/laid out ten-mib.md, then switched to other.md
            # whose self-consistent open frame (document=5) is sampled.
            rows = [
                {"launch": "L1", "phase": "primary_selection", "vault": str(vault.resolve()),
                 "details": {"path": "ten-mib.md", "cached": False}},
                {"launch": "L1", "phase": "source_open_layout", "vault": None,
                 "details": {"duration_ms": 19.5, "rows": 204803, "bytes": 10485760}},
                {"launch": "L1", "phase": "primary_selection", "vault": str(vault.resolve()),
                 "details": {"path": "other.md", "cached": False}},
                {"launch": "L1", "phase": "source_open_layout", "vault": None,
                 "details": {"duration_ms": 0.4, "rows": 10, "bytes": 128}},
                {"launch": "L1", "phase": "editor_latency_frame", "vault": str(vault.resolve()),
                 "details": second_opened},
            ]
            log.write_text("\n".join(map(json.dumps, rows)) + "\n", encoding="utf-8")

            with self.assertRaises(probe_mac.NoEvidence):
                probe_mac.verify_open_identity(log, second_opened, vault, "ten-mib.md", 10485760)

            # Even if the second note has not emitted a new layout yet, an intervening
            # primary_selection for another note must invalidate binding to ten-mib.md.
            rows_no_second_layout = rows[:3] + [rows[-1]]
            log.write_text("\n".join(map(json.dumps, rows_no_second_layout)) + "\n", encoding="utf-8")
            with self.assertRaises(probe_mac.NoEvidence):
                probe_mac.verify_open_identity(log, second_opened, vault, "ten-mib.md", 10485760)

            # A second open frame with a different document reusing an earlier layout
            # without a fresh layout after the previous open must also fail.
            first_opened = dict(second_opened, document=4, current_document=4, monotonic_ns=600)
            rows_two_docs = [
                rows[0],
                rows[1],
                {"launch": "L1", "phase": "editor_latency_frame", "vault": str(vault.resolve()),
                 "details": first_opened},
                {"launch": "L1", "phase": "editor_latency_frame", "vault": str(vault.resolve()),
                 "details": second_opened},
            ]
            log.write_text("\n".join(map(json.dumps, rows_two_docs)) + "\n", encoding="utf-8")
            with self.assertRaises(probe_mac.NoEvidence):
                probe_mac.verify_open_identity(log, second_opened, vault, "ten-mib.md", 10485760)

    def test_require_frontmost_refuses_foreign_foreground_pid(self):
        helper = Path("/fake/helper")
        with mock.patch("subprocess.run") as run:
            run.return_value = subprocess.CompletedProcess([str(helper), "frontpid"], 0, stdout="4242\n", stderr="")
            probe_mac._require_frontmost(helper, 4242, "key injection")

            run.return_value = subprocess.CompletedProcess([str(helper), "frontpid"], 0, stdout="9999\n", stderr="")
            with self.assertRaises(probe_mac.NoEvidence):
                probe_mac._require_frontmost(helper, 4242, "key injection")

    def test_verify_copied_buffer_uses_helper_snapshot_restore_and_redacts_foreign_text(self):
        helper = Path("/fake/helper")
        proc = FakeProc(pid=4242)
        foreign_secret = b"TOP_SECRET_CORPORATE_TOKEN_DO_NOT_LEAK"
        expected = b"x# Tiny\n"
        helper_calls = []

        def fake_run(cmd, **kwargs):
            if cmd[:2] == [str(helper), "pb-save"]:
                helper_calls.append(("pb-save", cmd[2]))
                Path(cmd[2]).write_text('[{"public.png":"AAAA"}]', encoding="utf-8")
                return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
            if cmd[:2] == [str(helper), "pb-restore"]:
                helper_calls.append(("pb-restore", cmd[2]))
                return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
            if cmd == ["pbpaste"]:
                return subprocess.CompletedProcess(cmd, 0, stdout=foreign_secret, stderr=b"")
            if cmd == ["pbcopy"]:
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
        self.assertEqual([c[0] for c in helper_calls], ["pb-save", "pb-restore"])
        self.assertEqual(helper_calls[0][1], helper_calls[1][1])

    def test_verify_copied_buffer_refuses_to_mutate_when_initial_save_fails(self):
        helper = Path("/fake/helper")
        proc = FakeProc(pid=4242)
        mutated = []

        def fake_run(cmd, **kwargs):
            if cmd == [str(helper), "frontpid"]:
                return subprocess.CompletedProcess(cmd, 0, stdout="4242\n", stderr="")
            if cmd[:2] == [str(helper), "pb-save"]:
                return subprocess.CompletedProcess(cmd, 1, stdout="", stderr="pasteboard unavailable")
            mutated.append(cmd)
            return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")

        with mock.patch("subprocess.run", side_effect=fake_run):
            with self.assertRaises(probe_mac.NoEvidence):
                probe_mac._verify_copied_buffer(helper, proc, b"x# Tiny\n", time.monotonic() + 0.5)

        self.assertEqual(mutated, [])

    def test_verify_copied_buffer_raises_when_restore_fails(self):
        helper = Path("/fake/helper")
        proc = FakeProc(pid=4242)
        expected = b"x# Tiny\n"

        def fake_run(cmd, **kwargs):
            if cmd == [str(helper), "frontpid"]:
                return subprocess.CompletedProcess(cmd, 0, stdout="4242\n", stderr="")
            if cmd[:2] == [str(helper), "pb-save"]:
                Path(cmd[2]).write_text("[]", encoding="utf-8")
                return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
            if cmd == ["pbcopy"]:
                return subprocess.CompletedProcess(cmd, 0, stdout=b"", stderr=b"")
            if cmd and cmd[0] == "osascript":
                return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
            if cmd == ["pbpaste"]:
                return subprocess.CompletedProcess(cmd, 0, stdout=expected, stderr=b"")
            if cmd[:2] == [str(helper), "pb-restore"]:
                return subprocess.CompletedProcess(cmd, 1, stdout="", stderr="restore failed")
            raise AssertionError(f"unexpected subprocess command: {cmd}")

        with mock.patch("subprocess.run", side_effect=fake_run):
            with self.assertRaises(probe_mac.NoEvidence) as ctx:
                probe_mac._verify_copied_buffer(helper, proc, expected, time.monotonic() + 0.5)

        self.assertIn("restore", str(ctx.exception).lower())

    def test_verify_copied_buffer_aborts_before_osascript_when_focus_lost(self):
        helper = Path("/fake/helper")
        proc = FakeProc(pid=4242)
        osascript_called = []
        pbcopy_inputs = []

        def fake_run(cmd, **kwargs):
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

    def test_swift_pasteboard_helpers_fail_closed_and_validate_before_clear(self):
        src = probe_mac.SWIFT_HELPER_SRC
        save_start = src.index("func savePasteboard(")
        restore_start = src.index("func restorePasteboard(")
        save_fn = src[save_start:restore_start]
        restore_fn = src[restore_start:src.index("let args = CommandLine.arguments")]

        # savePasteboard must fail on empty item.types and on nil data(forType:), never silently skip.
        self.assertIn("item.types.isEmpty", save_fn)
        self.assertIn("guard let data = item.data(forType: type) else", save_fn)
        self.assertNotIn("if let data = item.data(forType: type)", save_fn)
        self.assertNotIn("if !entry.isEmpty", save_fn)

        # restorePasteboard must validate every setData BEFORE clearContents.
        self.assertIn("if !item.setData(payload, forType:", restore_fn)
        self.assertLess(
            restore_fn.index("item.setData("),
            restore_fn.index("pb.clearContents()"),
        )
        self.assertLess(
            restore_fn.index("pb.clearContents()"),
            restore_fn.index("pb.writeObjects(items)"),
        )


if __name__ == "__main__":
    unittest.main()
