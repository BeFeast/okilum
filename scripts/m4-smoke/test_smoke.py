#!/usr/bin/env python3
"""Unit tests for the daily macOS smoke helpers and orchestration runner."""
from __future__ import annotations

import json
import re
import signal
import struct
import subprocess
import sys
import tempfile
import unittest
from contextlib import ExitStack
from pathlib import Path
from unittest import mock

SCRIPT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))

import lib  # noqa: E402
import macos_smoke  # noqa: E402
import run_via_t3  # noqa: E402


class TestBuildInfoAndDiagnostics(unittest.TestCase):
    def test_parse_build_info(self) -> None:
        sample = (
            "version: 0.1.43676\n"
            "build: 43676\n"
            "source: f58c3551d60836d287a5477c359307a54d45b7c2\n"
            "install: app in ~/Applications\n"
            "channel: Development\n"
        )
        parsed = lib.parse_build_info(sample)
        self.assertEqual(parsed["version"], "0.1.43676")
        self.assertEqual(parsed["build"], "43676")
        self.assertEqual(parsed["source"], "f58c3551d60836d287a5477c359307a54d45b7c2")
        self.assertEqual(parsed["channel"], "Development")

    def test_parse_diagnostic_tail_picks_newest_launch(self) -> None:
        lines = [
            json.dumps({"launch": "old-1", "phase": "process_start", "elapsed_ms": 1.0}),
            json.dumps({"launch": "old-1", "phase": "reader_first_paint", "elapsed_ms": 900.0}),
            "not valid json",
            json.dumps({"launch": "new-2", "phase": "process_start", "elapsed_ms": 0.5}),
            json.dumps(
                {
                    "launch": "new-2",
                    "phase": "ui_scale",
                    "elapsed_ms": 412.3,
                    "details": {"reason": "first_frame"},
                }
            ),
            json.dumps({"launch": "new-2", "phase": "reader_first_paint", "elapsed_ms": 420.1}),
            json.dumps({"launch": "new-2", "phase": "document_first_paint", "elapsed_ms": 588.7}),
            json.dumps({"launch": "new-2", "phase": "inventory_first_paint", "elapsed_ms": 640.0}),
        ]
        res = lib.parse_diagnostic_tail(lines)
        self.assertEqual(res["launch_id"], "new-2")
        self.assertEqual(res["first_frame_ms"], 412.3)
        self.assertEqual(res["reader_first_paint_ms"], 420.1)
        self.assertEqual(res["document_first_paint_ms"], 588.7)
        self.assertEqual(res["note_visible_ms"], 588.7)
        self.assertEqual(res["event_count"], 5)


class TestVisionOcrRecovery(unittest.TestCase):
    def setUp(self) -> None:
        contexts = ExitStack()
        self.addCleanup(contexts.close)
        temp = contexts.enter_context(tempfile.TemporaryDirectory())
        self.image = Path(temp) / "01-cold-start.png"
        self.helper = macos_smoke.MacHelper(Path("vision_ocr"))
        self.popen = contexts.enter_context(mock.patch.object(subprocess, "Popen"))
        self.kill_group = contexts.enter_context(mock.patch.object(macos_smoke.os, "killpg"))

    def write_png_header(self, width: int, height: int) -> bytes:
        header = b"\x89PNG\r\n\x1a\n" + struct.pack(">I4sII", 13, b"IHDR", width, height)
        self.image.write_bytes(header)
        return header

    def process(self, exit_code: int, *, stdout: str = "[]", stderr: str = "") -> mock.MagicMock:
        process = mock.MagicMock(pid=12345, returncode=exit_code)
        process.__enter__.return_value = process
        process.communicate.return_value = (stdout, stderr)
        process.wait.return_value = exit_code
        return process

    def test_retina_timeout_reaps_helper_and_retries_downscaled(self) -> None:
        original = self.write_png_header(5120, 2880)
        stalled = self.process(-signal.SIGKILL)
        stalled.communicate.side_effect = subprocess.TimeoutExpired(
            "vision_ocr", 30, stderr=b"Vision stalled\n"
        )
        lines = [{"text": "Vault", "x": 0.2, "y": 0.3}]
        succeeded = self.process(0, stdout=json.dumps(lines))
        self.popen.side_effect = [stalled, succeeded]

        self.assertEqual(self.helper.ocr(self.image, crop=(0.1, 0.2, 0.8, 0.7)), lines)
        first, retry = self.popen.call_args_list
        self.assertTrue(first.kwargs["start_new_session"])
        self.assertEqual(first.args[0][-2:], ["--crop", "0.1000,0.2000,0.8000,0.7000"])
        self.assertEqual(retry.args[0], first.args[0] + ["--max-edge", "2560"])
        stalled.communicate.assert_called_once_with(timeout=30)
        succeeded.communicate.assert_called_once_with(timeout=15)
        self.kill_group.assert_called_once_with(stalled.pid, signal.SIGKILL)
        stalled.wait.assert_called_once_with()
        self.assertEqual(self.image.read_bytes(), original)

        failed, recovered = self.helper.ocr_attempts
        self.assertEqual(failed["image"], "01-cold-start.png")
        self.assertEqual((failed["png_width"], failed["png_height"]), (5120, 2880))
        self.assertEqual((failed["attempt"], failed["outcome"]), (1, "timeout"))
        self.assertEqual(failed["exit_code"], -signal.SIGKILL)
        self.assertEqual(failed["stderr"], "Vision stalled\n")
        self.assertGreaterEqual(failed["elapsed_ms"], 0)
        self.assertEqual((recovered["attempt"], recovered["outcome"]), (2, "ok"))
        self.assertEqual(recovered["exit_code"], 0)
        self.assertEqual(recovered["max_edge"], 2560)

    def test_transient_vision_error_retries_without_resizing_small_image(self) -> None:
        self.write_png_header(1440, 900)
        self.popen.side_effect = [self.process(3, stderr="Vision perform error"), self.process(0)]

        self.assertEqual(self.helper.ocr(self.image), [])
        first, retry = self.popen.call_args_list
        self.assertEqual(first.args, retry.args)
        failed, recovered = self.helper.ocr_attempts
        self.assertEqual((failed["outcome"], failed["exit_code"], failed["stderr"]),
                         ("process_error", 3, "Vision perform error"))
        self.assertIsNone(recovered["max_edge"])
        self.kill_group.assert_not_called()

    def test_timeout_budget_exhaustion_remains_fatal(self) -> None:
        self.write_png_header(5120, 2880)
        attempts = [self.process(-signal.SIGKILL) for _ in range(2)]
        for process, timeout in zip(attempts, (30, 15)):
            process.communicate.side_effect = subprocess.TimeoutExpired("vision_ocr", timeout)
        self.popen.side_effect = attempts

        with self.assertRaises(subprocess.TimeoutExpired):
            self.helper.ocr(self.image)
        self.assertEqual(self.popen.call_count, 2)
        self.assertEqual(self.kill_group.call_count, 2)
        self.assertEqual([attempt["outcome"] for attempt in self.helper.ocr_attempts],
                         ["timeout", "timeout"])

    def test_unreadable_image_is_not_retried(self) -> None:
        self.image.touch()
        self.popen.return_value = self.process(2, stderr="Failed to load image")

        self.assertEqual(self.helper.ocr(self.image), [])
        self.popen.assert_called_once()
        self.assertIsNone(self.helper.ocr_attempts[0]["png_width"])
        self.assertEqual(self.helper.ocr_attempts[0]["exit_code"], 2)


class TestDraftsOcrValidation(unittest.TestCase):
    def test_unreadable_draft_titles_fail(self) -> None:
        for bad in ("", "   ", "``", "```", "#", "---", "**", "> ", "[]", "..."):
            self.assertTrue(lib.is_unreadable_draft_title(bad), f"expected unreadable: {bad!r}")

    def test_readable_draft_titles_pass(self) -> None:
        for good in ("Untitled", "Untitled 2", "Meeting notes", "Заметки", "2026-12-06", "שלום"):
            self.assertFalse(lib.is_unreadable_draft_title(good), f"expected readable: {good!r}")

    def test_validate_drafts_ocr_catches_backticks_title(self) -> None:
        ocr = [
            {"text": "Open / Drafts"},
            {"text": "Untitled"},
            {"text": "2m"},
            {"text": "`` 5m"},
            {"text": "inbox"},
            {"text": "state"},
        ]
        verdict = lib.validate_drafts_ocr(
            ocr,
            expected_drafts_min=1,
            stop_labels=("inbox", "state"),
        )
        self.assertFalse(verdict["ok"])
        self.assertTrue(verdict["heading_found"])
        self.assertEqual(verdict["bad_entries"], ["``"])
        self.assertEqual(verdict["entries"], ["Untitled", "``"])

    def test_validate_drafts_ocr_passes_clean_titles(self) -> None:
        ocr = [
            {"text": "Open / Drafts"},
            {"text": "Untitled 3m"},
            {"text": "Weekly plan"},
            {"text": "1h"},
            {"text": "inbox"},
        ]
        verdict = lib.validate_drafts_ocr(
            ocr,
            expected_drafts_min=1,
            stop_labels=("inbox",),
        )
        self.assertTrue(verdict["ok"])
        self.assertEqual(verdict["entries"], ["Untitled", "Weekly plan"])
        self.assertEqual(verdict["bad_entries"], [])

    def test_validate_drafts_ocr_accepts_leading_chevron_or_bullet_heading(self) -> None:
        for heading in ("• Open / Drafts", "› Open / Drafts", "> Open / Drafts", "v Open / Drafts"):
            ocr = [
                {"text": "Grove v"},
                {"text": heading},
                {"text": "• Untitled 2"},
                {"text": "now X"},
                {"text": "• Smoke draft note"},
                {"text": "now X"},
                {"text": "= Vault Index @"},
                {"text": "› inbox"},
            ]
            verdict = lib.validate_drafts_ocr(
                ocr,
                expected_drafts_min=1,
                stop_labels=("inbox", "state"),
            )
            self.assertTrue(verdict["ok"], f"heading={heading!r}: {verdict}")
            self.assertTrue(verdict["heading_found"])
            self.assertEqual(verdict["entries"], ["Untitled 2", "Smoke draft note"])
            self.assertEqual(verdict["bad_entries"], [])

        # Same real Vision OCR bullet prefix with a backticks-only draft title MUST FAIL.
        bad_ocr = [
            {"text": "• Open / Drafts"},
            {"text": "• ``"},
            {"text": "now X"},
            {"text": "• Feed • snapshot 03:40"},
        ]
        bad_verdict = lib.validate_drafts_ocr(bad_ocr, expected_drafts_min=1)
        self.assertFalse(bad_verdict["ok"])
        self.assertTrue(bad_verdict["heading_found"])
        self.assertEqual(bad_verdict["bad_entries"], ["``"])

    def test_validate_drafts_ocr_fails_when_drafts_removed_or_hidden(self) -> None:
        ocr = [
            {"text": "Open / Drafts"},
            {"text": "inbox"},
            {"text": "state"},
        ]
        verdict = lib.validate_drafts_ocr(
            ocr,
            expected_drafts_min=1,
            stop_labels=("inbox", "state"),
        )
        self.assertFalse(verdict["ok"])
        self.assertIn("0 entries", verdict["reason"])


class TestTreeSidebarVaultTops(unittest.TestCase):
    # Recorded Apple Vision OCR (2026-12-11 M4 smoke 02-open-grove-files.png, x < 0.18).
    GROVE_STEP2_OCR_LEFT = [
        {"text": "m Projects v", "x": 0.15407, "y": 0.015, "w": 0.063953, "h": 0.016},
        {"text": "Now / Tree", "x": 0.095921, "y": 0.02607, "w": 0.045077, "h": 0.01322},
        {"text": "= Tree O Now", "x": 0.101744, "y": 0.061, "w": 0.072674, "h": 0.015253},
        {"text": "• Open / Drafts", "x": 0.0625, "y": 0.095861, "w": 0.0625, "h": 0.013139},
        {"text": "• Temporary draft deleted before r... now X", "x": 0.002907, "y": 0.122, "w": 0.177326, "h": 0.015255},
        {"text": "• Untitled 2", "x": 0.002907, "y": 0.148, "w": 0.047965, "h": 0.015399},
        {"text": "now X", "x": 0.149709, "y": 0.15, "w": 0.030523, "h": 0.01122},
        {"text": "• Smoke draft note", "x": 0.002907, "y": 0.176, "w": 0.077035, "h": 0.014},
        {"text": "now X", "x": 0.149709, "y": 0.178649, "w": 0.030523, "h": 0.011351},
        {"text": "= Vault Index @", "x": 0.008721, "y": 0.209, "w": 0.071221, "h": 0.011044},
        {"text": "› inbox", "x": 0.008721, "y": 0.237, "w": 0.034884, "h": 0.014},
        {"text": "› knowledge", "x": 0.008721, "y": 0.265795, "w": 0.05814, "h": 0.015251},
        {"text": "› log", "x": 0.007778, "y": 0.290643, "w": 0.026791, "h": 0.020433},
        {"text": "› sources", "x": 0.008554, "y": 0.32341, "w": 0.043844, "h": 0.012821},
        {"text": "› state", "x": 0.008721, "y": 0.350763, "w": 0.031977, "h": 0.011237},
    ]
    GROVE_TOP_LOW = frozenset({"inbox", "knowledge", "log", "sources", "state"})

    def test_legacy_exact_match_fails_on_chevron_prefixed_rows(self) -> None:
        legacy = any(
            line.get("text", "").strip().lower() in self.GROVE_TOP_LOW
            for line in self.GROVE_STEP2_OCR_LEFT
            if float(line.get("x", 1.0)) < 0.18
        )
        self.assertFalse(legacy)

    def test_tree_sidebar_has_vault_tops_accepts_vision_ocr_chevrons(self) -> None:
        self.assertTrue(lib.tree_sidebar_has_vault_tops(self.GROVE_STEP2_OCR_LEFT, self.GROVE_TOP_LOW))
        self.assertEqual(lib.normalize_sidebar_tree_label("› inbox"), "inbox")
        self.assertEqual(lib.normalize_sidebar_tree_label("• Smoke draft note"), "smoke draft note")

    def test_tree_sidebar_ignores_header_rows_without_vault_names(self) -> None:
        header_only = [
            {"text": "m Projects v", "x": 0.15407, "y": 0.015, "w": 0.06, "h": 0.016},
            {"text": "= Vault Index @", "x": 0.008721, "y": 0.209, "w": 0.07, "h": 0.011},
        ]
        self.assertFalse(lib.tree_sidebar_has_vault_tops(header_only, self.GROVE_TOP_LOW))


class TestNoteOpenAndQuickSwitcher(unittest.TestCase):
    # Recorded from 2026-12-11 M4 smoke RED run (build 46002).
    STEP3_BREADCRUMB_OCR = (
        "Now / Tree\n"
        "= Tree • Now\n"
        "state › dev › okilum › Okilum (project index)\n"
        "v III Properties"
    )
    STEP5A_PALETTE_OCR = (
        "Search ⌘K\n"
        "Search notes and files...\n"
        "Projects\n"
        "okilum\n"
        "state/dev/okilum"
    )
    STEP6_PALETTE_HEADER_OCR = [{"text": "Search 9K", "x": 0.3, "y": 0.02, "w": 0.1, "h": 0.02}]
    STEP8_POST_HEADER_OCR = [{"text": "• state › dev › okilum › Okilum (project index)"}]

    def test_legacy_quick_open_detection_misses_search_palette(self) -> None:
        self.assertNotIn("quick open", self.STEP5A_PALETTE_OCR.casefold())
        self.assertFalse("quick open" in self.STEP5A_PALETTE_OCR.casefold())

    def test_quick_switcher_palette_visible_on_recorded_title(self) -> None:
        self.assertTrue(lib.quick_switcher_palette_visible(self.STEP5A_PALETTE_OCR))

    def test_note_open_confirms_from_breadcrumb_when_open_windows_stale(self) -> None:
        stale = {"notes": ["@AgentContract.md"]}
        self.assertFalse(lib.note_path_in_open_windows(stale, "state/dev/okilum/@index.md"))
        self.assertTrue(
            lib.note_open_confirmed(
                open_windows=stale,
                ocr_text=self.STEP3_BREADCRUMB_OCR,
                note_rel="state/dev/okilum/@index.md",
                note_marker="@index",
            )
        )

    def test_search_result_open_confirmed_after_palette_closes(self) -> None:
        # 2026-12-11 13:15 run: Enter opened the target note (already open), so
        # open-windows.json did not change; the palette closed and the breadcrumb names it.
        self.assertTrue(
            lib.search_result_open_confirmed(
                ocr_text_after=self.STEP3_BREADCRUMB_OCR,
                expected_stem="@index",
                note_rel="state/dev/okilum/@index.md",
            )
        )
        # Palette still open: nothing was opened.
        self.assertFalse(
            lib.search_result_open_confirmed(
                ocr_text_after=self.STEP5A_PALETTE_OCR + "\n" + self.STEP3_BREADCRUMB_OCR,
                expected_stem="@index",
                note_rel="state/dev/okilum/@index.md",
            )
        )
        # A different query must not be satisfied by the target note's breadcrumb.
        self.assertFalse(
            lib.search_result_open_confirmed(
                ocr_text_after=self.STEP3_BREADCRUMB_OCR,
                expected_stem="other",
                note_rel="state/dev/okilum/@index.md",
            )
        )

    def test_extract_note_header_skips_palette_and_preserves_breadcrumb(self) -> None:
        header = lib.extract_note_header(
            self.STEP6_PALETTE_HEADER_OCR + self.STEP8_POST_HEADER_OCR
        )
        self.assertEqual(
            header,
            "state > dev > okilum > Okilum (project index)",
        )
        verdict = lib.evaluate_restored_header(
            "Search 9K",
            "state > dev > okilum > Okilum (project index)",
        )
        self.assertFalse(verdict["ok"])
        verdict_ok = lib.evaluate_restored_header(
            header,
            "state > dev > okilum > Okilum (project index)",
        )
        self.assertTrue(verdict_ok["ok"])


class TestRestoreEvaluation(unittest.TestCase):
    def test_restore_passes_for_files_vault_and_note(self) -> None:
        verdict = lib.evaluate_restore_state(
            expected_vault="/tmp/vaults/grove",
            expected_note="notes/plan.md",
            open_windows={"roots": ["/tmp/vaults/grove"], "notes": ["notes/plan.md"]},
            reader_ui={
                "layouts": {
                    "/tmp/vaults/grove": {
                        "project": None,
                        "note": "notes/plan.md",
                    }
                }
            },
            ocr_text="grove\nOpen / Drafts\nProject Plan\nSome content",
            note_marker="Project Plan",
        )
        self.assertTrue(verdict["ok"])
        self.assertTrue(verdict["mode_ok"])
        self.assertTrue(verdict["vault_ok"])
        self.assertTrue(verdict["note_ok"])

    def test_restore_fails_when_project_dashboard_reopens(self) -> None:
        verdict = lib.evaluate_restore_state(
            expected_vault="/tmp/vaults/grove",
            expected_note="notes/plan.md",
            open_windows={"roots": ["/tmp/vaults/grove"], "notes": ["notes/plan.md"]},
            reader_ui={
                "layouts": {
                    "/tmp/vaults/grove": {
                        "project": None,
                        "note": "notes/plan.md",
                    }
                }
            },
            ocr_text="Files\nProjects\nManager unavailable\nControl Panel",
            note_marker="Project Plan",
        )
        self.assertFalse(verdict["ok"])
        self.assertFalse(verdict["mode_ok"])
        self.assertTrue(any("manager unavailable" in f for f in verdict["failures"]))

    def test_restored_header_3655_detects_filename_fallback(self) -> None:
        before = lib.extract_note_header([{"text": "← → ⊕ Hummingbird fixture body"}])
        after_bug = lib.extract_note_header([{"text": "← → ⊕ Hummingbird"}])
        after_ok = lib.extract_note_header([{"text": "← → ⊕ Hummingbird fixture body"}])
        v_bug = lib.evaluate_restored_header(before, after_bug)
        self.assertFalse(v_bug["ok"])
        self.assertIn("#3655", v_bug["reason"])
        v_ok = lib.evaluate_restored_header(before, after_ok)
        self.assertTrue(v_ok["ok"])

    def test_restored_tree_selection_3656_detects_lost_highlight(self) -> None:
        tree_ocr = [{"text": "Hummingbird"}]
        v_bug = lib.evaluate_restored_tree_selection(
            before_selection_px=590,
            after_selection_px=0,
            tree_ocr_lines=tree_ocr,
            expected_note="Hummingbird.md",
            note_title="Hummingbird fixture body",
        )
        self.assertFalse(v_bug["ok"])
        self.assertTrue(v_bug["note_in_tree"])
        self.assertFalse(v_bug["selected_after"])
        self.assertIn("#3656", v_bug["reason"])

        v_ok = lib.evaluate_restored_tree_selection(
            before_selection_px=590,
            after_selection_px=540,
            tree_ocr_lines=tree_ocr,
            expected_note="Hummingbird.md",
            note_title="Hummingbird fixture body",
        )
        self.assertTrue(v_ok["ok"])

    def test_no_scratch_vault_3658_detects_uuid_draft_json_and_toast(self) -> None:
        # Clean restored Grove view passes.
        v_clean = lib.evaluate_no_scratch_vault(
            window_title="Okilum — @index — Grove",
            open_windows={"roots": ["/tmp/vaults/grove"], "notes": ["state/dev/okilum/@index.md"]},
            post_restart_ocr_lines=[
                {"text": "Grove v", "x": 0.02, "y": 0.06, "w": 0.08, "h": 0.02},
                {"text": "• Open / Drafts", "x": 0.02, "y": 0.12, "w": 0.12, "h": 0.02},
                {"text": "• Untitled 2", "x": 0.02, "y": 0.15, "w": 0.10, "h": 0.02},
            ],
            draft_click_ocr_texts=["Untitled 2\nDraft body"],
        )
        self.assertTrue(v_clean["ok"])

        # UUID vault name + draft.json in tree fails (#3658).
        v_uuid = lib.evaluate_no_scratch_vault(
            window_title="Okilum — aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",
            open_windows={"roots": ["/tmp/state/untitled/aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee"]},
            post_restart_ocr_lines=[
                {"text": "aaaaaaaa-bbbb-4ccc", "x": 0.02, "y": 0.06, "w": 0.15, "h": 0.02},
                {"text": "draft.json", "x": 0.02, "y": 0.18, "w": 0.08, "h": 0.02},
            ],
        )
        self.assertFalse(v_uuid["ok"])
        self.assertTrue(v_uuid["uuid_vault_found"])
        self.assertTrue(v_uuid["draft_json_found"])
        self.assertIn("#3658", v_uuid["reason"])

        # Clicking a dead Open / Drafts entry producing "couldn't be opened" toast fails (#3658).
        v_toast = lib.evaluate_no_scratch_vault(
            window_title="Okilum — @index — Grove",
            open_windows={"roots": ["/tmp/vaults/grove"]},
            post_restart_ocr_lines=[{"text": "Grove v", "x": 0.02, "y": 0.06, "w": 0.08, "h": 0.02}],
            draft_click_ocr_texts=[
                "This note couldn’t be opened. Check that it is available and you have permission to read it"
            ],
        )
        self.assertFalse(v_toast["ok"])
        self.assertTrue(v_toast["couldnt_be_opened_toast"])
        self.assertIn("#3658", v_toast["reason"])

        # find_draft_entry_boxes returns clickable rows under "• Open / Drafts".
        boxes = lib.find_draft_entry_boxes(
            [
                {"text": "• Open / Drafts", "x": 0.1, "y": 0.10, "w": 0.5, "h": 0.03},
                {"text": "• Untitled 2", "x": 0.05, "y": 0.14, "w": 0.4, "h": 0.03},
                {"text": "now X", "x": 0.7, "y": 0.14, "w": 0.2, "h": 0.03},
                {"text": "• Smoke draft note", "x": 0.05, "y": 0.18, "w": 0.5, "h": 0.03},
                {"text": "= Vault Index", "x": 0.05, "y": 0.23, "w": 0.4, "h": 0.03},
            ]
        )
        self.assertEqual([b["text"] for b in boxes], ["Untitled 2", "Smoke draft note"])


class TestSummaryAndDailyLog(unittest.TestCase):
    def test_summarize_red_and_update_daily_log(self) -> None:
        result = {
            "status": "RED",
            "build_info": {"build": "43676", "source": "f58c3551d60836d2"},
            "steps": [
                {
                    "id": "01-cold-start",
                    "status": "PASS",
                    "timings_ms": {"first_frame_ms": 620.4, "note_visible_ms": 840.9},
                },
                {
                    "id": "04-drafts-titles",
                    "status": "FAIL",
                    "summary": "Unreadable draft title(s): ['``']",
                },
                {
                    "id": "08-check-view-restored",
                    "status": "FAIL",
                    "summary": "mode!=Files (ocr:manager unavailable)",
                },
            ],
        }
        line = lib.summarize_result(result)
        self.assertIn("M4 smoke: RED build 43676 (f58c3551d)", line)
        self.assertIn("first-frame 620 ms", line)
        self.assertIn("04-drafts-titles", line)
        self.assertIn("08-check-view-restored", line)

        with tempfile.TemporaryDirectory() as tmp:
            daily = Path(tmp) / "2026-12-06.md"
            daily.write_text("# Okilum — 06.12\n\n## Status: RED\n\n- Old bullet\n", encoding="utf-8")
            lib.update_daily_log(daily, line, "2026-12-06")
            content = daily.read_text(encoding="utf-8")
            self.assertIn(f"- {line}", content)

            # Updating again replaces the existing M4 smoke line instead of duplicating.
            line2 = "M4 smoke: GREEN build 43700 (abcdef123) (first-frame 410 ms, note 520 ms)"
            lib.update_daily_log(daily, line2, "2026-12-06")
            content2 = daily.read_text(encoding="utf-8")
            self.assertEqual(content2.count("M4 smoke:"), 1)
            self.assertIn(f"- {line2}", content2)

    def test_overall_status_prefers_step_outcomes_over_initial_blocked(self) -> None:
        res = {
            "status": "BLOCKED",
            "blocked_reason": None,
            "steps": [
                {"id": "01-cold-start", "status": "PASS"},
                {"id": "08-check-view-restored", "status": "FAIL", "summary": "reopened dashboard"},
            ],
        }
        self.assertEqual(lib.overall_status(res), "RED")
        self.assertIn("M4 smoke: RED", lib.summarize_result(res))

    def test_tree_tab_uses_sidebar_header_in_now_and_tree(self) -> None:
        note_text = {"text": "Tree", "x": 0.30, "y": 0.06, "w": 0.03, "h": 0.02}
        sidebar_title = {"text": "Reveal current note in Tree", "x": 0.01, "y": 0.18}
        self.assertIsNone(lib.find_sidebar_tree_tab([note_text, sidebar_title]))
        for text, width in [("Tree", 0.04), ("Tree Now", 0.08)]:
            label = {"text": text, "x": 0.10, "y": 0.06, "w": width, "h": 0.02}
            x, y = lib.find_sidebar_tree_tab([note_text, sidebar_title, label])
            self.assertAlmostEqual(x, 0.12)
            self.assertAlmostEqual(y, 0.07)

    def test_all_files_is_found_only_as_the_row_under_the_areas(self) -> None:
        row = {"text": "All files", "x": 0.035, "y": 0.92, "w": 0.04, "h": 0.02}
        others = [
            {"text": "All files", "x": 0.40, "y": 0.92, "w": 0.04, "h": 0.02},
            {"text": "All files", "x": 0.03, "y": 0.02, "w": 0.04, "h": 0.02},
            {"text": "All files moved", "x": 0.03, "y": 0.92, "w": 0.06, "h": 0.02},
            {"text": "Browse all files", "x": 0.03, "y": 0.92, "w": 0.06, "h": 0.02},
        ]
        self.assertIsNone(lib.find_sidebar_all_files(others))
        x, y = lib.find_sidebar_all_files([*others, {**row, "text": "© All files"}])
        self.assertAlmostEqual(x, 0.055)
        self.assertAlmostEqual(y, 0.93)

    def test_areas_is_found_only_as_the_row_under_the_tree(self) -> None:
        row = {"text": "88 Areas", "x": 0.02, "y": 0.90, "w": 0.04, "h": 0.02}
        others = [
            {"text": "Areas", "x": 0.03, "y": 0.13, "w": 0.04, "h": 0.02},
            {"text": "Areas", "x": 0.40, "y": 0.90, "w": 0.04, "h": 0.02},
            {"text": "Other areas", "x": 0.03, "y": 0.90, "w": 0.06, "h": 0.02},
        ]
        self.assertIsNone(lib.find_sidebar_areas(others))
        folder = {**row, "text": "› Areas", "y": 0.70}
        for order, rows in [
            ("footer before folder", [row, folder]),
            ("folder before footer", [folder, row]),
        ]:
            with self.subTest(order=order):
                x, y = lib.find_sidebar_areas([*others, *rows])
                self.assertAlmostEqual(x, 0.04)
                self.assertAlmostEqual(y, 0.91)

    def test_search_palette_is_seen_without_its_title(self) -> None:
        self.assertTrue(
            lib.quick_switcher_palette_visible("@index\nT3 unavailable - Choose a T3 connection in Settings")
        )
        self.assertTrue(lib.quick_switcher_palette_visible("100+ files - Open - Tab Next section - Esc Clear"))
        self.assertFalse(lib.quick_switcher_palette_visible("How to choose a T3 connection"))

    def _has_areas(self, content: str) -> bool:
        with tempfile.TemporaryDirectory() as directory:
            vault = Path(directory)
            (vault / ".okilum").mkdir()
            (vault / ".okilum" / "vault.json").write_text(content, "utf-8")
            return lib.vault_has_areas(vault)

    def _lifecycle_layout(self) -> dict:
        """The layout the app's own descriptor tests use."""
        fixture = Path(__file__).resolve().parents[2] / "tests/fixtures/lifecycle-vault"
        self.assertTrue(lib.vault_has_areas(fixture))
        return json.loads((fixture / ".okilum" / "vault.json").read_text("utf-8"))["layout"]

    def test_areas_are_expected_only_with_layout_domains(self) -> None:
        layout = self._lifecycle_layout()
        with tempfile.TemporaryDirectory() as directory:
            self.assertFalse(lib.vault_has_areas(Path(directory)))
        for descriptor, expected in [
            ({"name": "Named only"}, False),
            ([], False),
            ({"layout": {**layout, "domains": []}}, False),
            ({"layout": layout}, True),
            ({"layout": {**layout, "extension": True, "nested_roots": "ignored"}}, True),
            ({"layout": {**layout, "generated_at": "2026-12-31T23:59:60.5Z"}}, True),
        ]:
            with self.subTest(descriptor=descriptor):
                self.assertEqual(self._has_areas(json.dumps(descriptor)), expected)

    def test_areas_are_not_expected_with_a_layout_the_app_rejects(self) -> None:
        layout = self._lifecycle_layout()
        first = layout["domains"][0]
        invalid = {
            "incomplete": {"schema_version": 1, "domains": layout["domains"]},
            "root missing": {
                **layout, "roots": {k: v for k, v in layout["roots"].items() if k != "views"}
            },
            "root outside": {**layout, "roots": {**layout["roots"], "log": "../log"}},
            "attachments type": {**layout, "attachments": 1},
            "duplicate domain": {**layout, "domains": [first, first]},
        }
        for key in ("managed_by", "contract", "generated_at", "roots", "domains"):
            invalid[f"no {key}"] = {k: v for k, v in layout.items() if k != key}
        for version in (2, True, 1.0, "1"):
            invalid[f"version {version!r}"] = {**layout, "schema_version": version}
        for stamp in (
            "2026-02-31T08:00:00Z", "2026-01-01T08:00:00+00:00", "2026-01-01 08:00:00Z", "2026-01-01"
        ):
            invalid[f"generated_at {stamp}"] = {**layout, "generated_at": stamp}
        for key, value in [
            ("id", "Dev--team"), ("id", None), ("name", " "), ("path", "elsewhere/dev"),
            ("path", layout["roots"]["state"]), ("path", layout["roots"]["state"] + "/../dev"),
        ]:
            invalid[f"domain {key} {value!r}"] = {**layout, "domains": [{**first, key: value}]}
        for name, value in invalid.items():
            with self.subTest(name):
                self.assertFalse(self._has_areas(json.dumps({"layout": value})))

        text = json.dumps({"layout": layout})
        self.assertFalse(self._has_areas(text[:-1] + ', "name": "A", "name": "B"}'))
        self.assertFalse(self._has_areas(text[:-1] + ', "other": NaN}'))

    def test_project_mode_ocr_detects_header_files_button(self) -> None:
        ocr = [
            {"text": "Files", "x": 0.04, "y": 0.015, "w": 0.03, "h": 0.02},
            {"text": "No manager thread", "x": 0.72, "y": 0.12, "w": 0.15, "h": 0.02},
        ]
        in_proj, markers = lib.is_project_mode_ocr(ocr)
        self.assertTrue(in_proj)
        self.assertIn("header:Files-button", markers)
        btn = lib.find_header_files_button(ocr)
        self.assertIsNotNone(btn)

        # Files mode header has "Recent files" without a leading "Files" button — must NOT match.
        files_mode_ocr = [
            {"text": "• Recent files", "x": 0.08, "y": 0.015, "w": 0.07, "h": 0.02},
            {"text": "Projects v", "x": 0.17, "y": 0.015, "w": 0.05, "h": 0.02},
        ]
        self.assertIsNone(lib.find_header_files_button(files_mode_ocr))
        in_proj2, markers2 = lib.is_project_mode_ocr(files_mode_ocr)
        self.assertFalse(in_proj2)
        self.assertEqual(markers2, [])

        # Merged "D Files © Recent files" in Project mode MUST still match.
        merged_ocr = [
            {"text": "D Files © Recent files v", "x": 0.04, "y": 0.015, "w": 0.15, "h": 0.02},
        ]
        self.assertIsNotNone(lib.find_header_files_button(merged_ocr))

        # OCR arrow artifact "{ → • state › dev › okilum › @index" normalizes cleanly.
        self.assertEqual(
            lib.extract_note_header([{"text": "{ → • state › dev › okilum › @index"}]),
            "state > dev > okilum > @index",
        )

    def test_runner_read_result_exit_codes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / "result.json"
            p.write_text(json.dumps({"status": "GREEN", "build_info": {"build": "1"}, "steps": [{"id": "01-cold-start", "status": "PASS"}]}))
            self.assertEqual(run_via_t3.process_result_file(p), 0)

            p.write_text(json.dumps({"status": "RED", "build_info": {"build": "1"}, "steps": [{"id": "08-check-view-restored", "status": "FAIL", "summary": "bad"}]}))
            self.assertEqual(run_via_t3.process_result_file(p), 1)

            p.write_text(json.dumps({"status": "BLOCKED", "build_info": {"build": "1"}, "blocked_reason": "Accessibility missing", "steps": []}))
            self.assertEqual(run_via_t3.process_result_file(p), 2)

    def test_build_mac_command_uses_git_archive_and_machine_lease(self) -> None:
        cmd = run_via_t3.build_mac_command(
            mac_repo="~/Developer/okilum",
            ref="main",
            vault="~/vaults/notes",
            note="index.md",
            mac_output_dir="/tmp/out",
            use_machine_lease=True,
        )
        self.assertIn("machine-lease run", cmd)
        self.assertIn("git -C", cmd)
        self.assertIn("archive origin/main scripts/m4-smoke", cmd)
        self.assertNotIn("ssh ", cmd)


class TestRecordedFalseRedAudit(unittest.TestCase):
    """Detectors fixed from the 2026-12-11 run records (build 46003)."""

    TARGET = "state/dev/okilum/@index.md"

    def test_draft_rows_stop_at_merged_vault_index_heading(self) -> None:
        # 08c tree OCR: Vision merged "Vault Index" into "VaultIndex", so 08d
        # clicked the heading and the tree breadcrumb row as if they were drafts.
        texts = [
            "E Tree © Now", "stat", "v Open / Drafts", "• Untitled 2", "now X",
            "• Smoke draft note", "now X", "= VaultIndex @", "1 4 ' state › dev",
            "U nalenote", "› • hedroom",
        ]
        lines = [
            {"text": t, "x": 0.02, "y": 0.03 * i, "w": 0.2, "h": 0.02}
            for i, t in enumerate(texts)
        ]
        rows = lib.find_draft_entry_boxes(lines, stop_labels=["inbox", "state"])
        self.assertEqual([r["text"] for r in rows], ["Untitled 2", "Smoke draft note"])

    def test_drafts_check_stops_at_merged_vault_index_heading(self) -> None:
        res = lib.validate_drafts_ocr(
            ["v Open / Drafts", "• Untitled 2", "now X", "= VaultIndex @", "@"],
            expected_drafts_min=1,
        )
        self.assertTrue(res["ok"], res)
        self.assertEqual(res["entries"], ["Untitled 2"])

    def test_vault_layout_read_from_vaults_key(self) -> None:
        # reader-ui.json stores per-vault layouts under `vaults`; `last_layout`
        # belongs to whichever window was active last.
        reader_ui = {
            "vaults": {"/vaults/grove": {"note": self.TARGET, "tree_cursor": "state/dev/okilum"}},
            "last_layout": {"note": "@AgentContract.md"},
        }
        self.assertEqual(lib.layout_note(reader_ui, "/vaults/grove"), self.TARGET)
        self.assertEqual(lib.layout_note(None, "/vaults/grove"), "")
        self.assertEqual(
            lib.layout_note({"last_layout": {"note": "a.md"}}, "/vaults/grove"), "a.md"
        )

    def test_search_open_requires_a_note_change(self) -> None:
        # 13:15 run: the target was already open from step 03, so neither state
        # file could change when the search result was opened.
        self.assertFalse(
            lib.search_opened_note(
                before_note=self.TARGET, after_note=self.TARGET, expected_stem="@index"
            )
        )
        self.assertTrue(
            lib.search_opened_note(
                before_note="@AgentContract.md", after_note=self.TARGET, expected_stem="@index"
            )
        )
        self.assertFalse(
            lib.search_opened_note(
                before_note="@AgentContract.md", after_note="", expected_stem="@index"
            )
        )
        self.assertFalse(
            lib.search_opened_note(
                before_note="@AgentContract.md",
                after_note="@Assets/Clippings/Videos/2026/09/17.md",
                expected_stem="@index",
            )
        )

    def test_header_names_note_from_recorded_headers(self) -> None:
        target_header = [{"text": "• state › dev › okilum › Okilum (project index)"}]
        startup_header = [{"text": "Agent Contract — always-on rules (single source)"}]
        palette_over_header = [{"text": "state"}, {"text": "Search 9K"}]
        self.assertTrue(lib.header_names_note(target_header, self.TARGET))
        self.assertFalse(lib.header_names_note(startup_header, self.TARGET))
        self.assertFalse(lib.header_names_note(palette_over_header, self.TARGET))
        self.assertFalse(
            lib.header_names_note(target_header + [{"text": "Search ⌘K"}], self.TARGET)
        )

    def test_search_after_typing_on_build_48408(self) -> None:
        for title in ("Search 96K", "state Search 96K"):
            with self.subTest(title=title):
                frame = f"{title}\ndaily-release\nFiles"
                self.assertTrue(lib.quick_switcher_palette_visible(frame))
                self.assertTrue(lib.quick_switcher_query_visible(frame, "daily-release"))
        self.assertFalse(lib.quick_switcher_palette_visible("Search Grove..."))
        self.assertFalse(lib.quick_switcher_palette_visible("Search 96KB"))

    def test_obscured_header_on_build_48408(self) -> None:
        self.assertEqual(lib.extract_note_header(["Search 96K"]), "")
        self.assertFalse(lib.header_names_note(
            ["state › dev › okilum › @index", "Search 96K"], self.TARGET
        ))

    def test_palette_left_open_is_seen_in_header_not_sidebar(self) -> None:
        # Step 05 checked the sidebar crop for the palette, which never contains it.
        sidebar = ["E Tree © Now", "stat", "v Open / Drafts", "= Vault Index @", "1 4 ' state › dev"]
        header = ["state", "Search ⌘K"]
        self.assertFalse(lib.quick_switcher_palette_visible("\n".join(sidebar)))
        self.assertTrue(lib.quick_switcher_palette_visible("\n".join(header)))

    def test_restart_tree_cursor_waits_for_reveal(self) -> None:
        self.assertTrue(
            lib.restart_tree_cursor_down({"tree_cursor": "state/dev/okilum"}, self.TARGET)
        )
        self.assertFalse(lib.restart_tree_cursor_down({"tree_cursor": self.TARGET}, self.TARGET))
        self.assertIsNone(lib.restart_tree_cursor_down({"tree_cursor": "state"}, self.TARGET))
        self.assertIsNone(lib.restart_tree_cursor_down({}, self.TARGET))

    def test_restored_tree_before_reveal_is_not_settled(self) -> None:
        # 10.12 08c frame: the tree still showed only "› state" (reveal pending);
        # step 08 now re-captures until 08/08b/08c hold or 10 s pass.
        verdict = lib.evaluate_restored_tree_selection(
            before_selection_px=639,
            after_selection_px=42,
            tree_ocr_lines=["E Tree © Now", "• Open / Drafts", "= Vault Index", "› state"],
            expected_note=self.TARGET,
            note_title="Okilum (project index)",
        )
        self.assertFalse(verdict["ok"])


class FakeSidebar:
    """The app as step 02 sees it, on a clock that only sleeps and captures move."""

    CAPTURE_S = 0.5
    BUTTON = {"text": "Files", "x": 0.05, "y": 0.02, "w": 0.04, "h": 0.02}
    TREE = [
        {"text": "Tree", "x": 0.15, "y": 0.06, "w": 0.02, "h": 0.02},
        {"text": "state", "x": 0.02, "y": 0.35, "w": 0.03, "h": 0.02},
    ]
    AREAS_ROW = {"text": "Areas", "x": 0.035, "y": 0.90, "w": 0.03, "h": 0.02}
    ALL_FILES_ROW = {"text": "All files", "x": 0.035, "y": 0.90, "w": 0.04, "h": 0.02}

    def __init__(self, folder, *, row_after=0.0, lost=(), unsent=()):
        self.now = 0.0
        self.view = "project"
        self.tree_since = None
        self.row_after = row_after
        self.lost, self.unsent = set(lost), set(unsent)
        self.clicked = []
        self.png = Path(folder) / "02-open-grove-files.png"

    def sleep(self, seconds):
        self.now += seconds

    def show_tree(self):
        self.view, self.tree_since = "tree", self.now

    def ocr(self):
        if self.view == "project":
            return [self.BUTTON]
        if self.view == "areas":
            return [self.ALL_FILES_ROW, {"text": "Areas of work", "x": 0.4, "y": 0.9}]
        row = self.now - self.tree_since >= self.row_after
        return self.TREE + ([self.AREAS_ROW] if row else [])

    def snap(self, dest, crop=None):
        ocr = self.ocr()
        dest.write_text(self.view)
        self.now += self.CAPTURE_S
        return True, {}, "", ocr

    def snap_until(self, dest, cond, timeout_s, *, settle_s=0.3):
        self.sleep(settle_s)

        def check():
            frame = self.snap(dest)
            return cond(frame[3]), frame

        met, frame = macos_smoke.wait_until(check, timeout_s)
        return (met, *frame)

    def click(self, _win, _x, y):
        if self.view == "project":
            name = "files"
        elif y < 0.5:
            name = "tree-tab"
        else:
            name = "all-files" if self.view == "areas" else "areas"
        self.clicked.append(name)
        if name in self.unsent:
            return False
        if name in self.lost:
            return True
        if name == "areas":
            self.view = "areas"
        elif name != "tree-tab":
            self.show_tree()
        return True

    def run(self):
        clock = mock.Mock(monotonic=lambda: self.now, sleep=self.sleep)
        with mock.patch.object(macos_smoke, "time", clock):
            step = macos_smoke.OpenFilesStep(
                self.png,
                snap_ocr=self.snap,
                snap_until=self.snap_until,
                click=self.click,
                reveal_sidebar=self.show_tree,
                probe=lambda: {"app_frontmost": True, "saved_choice": None},
                started=0.0,
            )
            step.run(has_areas=True, vault_tops={"state"})
        return step


class TestOpenFilesStepNamesItsCause(unittest.TestCase):
    def setUp(self) -> None:
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = folder.name

    def events(self, step, kind):
        return [event for event in step.events if event["event"] == kind]

    def test_a_good_run_records_each_click_and_wait(self) -> None:
        step = FakeSidebar(self.folder).run()
        self.assertTrue(step.all_files_clicked)
        self.assertEqual(step.cause(), "")
        clicks = self.events(step, "click")
        self.assertEqual(
            [(c["name"], c["view"], c["frame"]) for c in clicks],
            [
                ("files", "project", "02-1-before-files.png"),
                ("areas", "tree", "02-2-before-areas.png"),
                ("all-files", "areas", "02-3-before-all-files.png"),
                ("tree-tab", "tree", "02-4-before-tree-tab.png"),
            ],
        )
        # The frame each click was decided on, not a later one.
        self.assertEqual(
            [frame.read_text() for frame in step.frames], ["project", "tree", "areas", "tree"]
        )
        self.assertIn("Areas", [line["text"] for line in clicks[1]["sidebar"]])
        self.assertNotIn("Areas of work", [line["text"] for line in clicks[2]["sidebar"]])
        self.assertEqual(
            [(w["name"], w["met"], w["polls"], w["waited_ms"]) for w in self.events(step, "wait")],
            [
                ("files-mode", True, 1, 800.0),
                ("areas-row", True, 1, 800.0),
                ("all-files-row", True, 1, 800.0),
                ("tree-tab", True, 1, 800.0),
                ("tree-rows", True, 1, 1100.0),
            ],
        )

    def test_a_lost_click_on_areas_is_named(self) -> None:
        app = FakeSidebar(self.folder, lost=["areas"])
        step = app.run()
        self.assertFalse(step.all_files_clicked)
        self.assertEqual(app.clicked.count("areas"), 1, "no silent second click")
        self.assertEqual(
            step.cause(),
            "all-files-row not seen in 5 s after the click on areas (sidebar: tree)",
        )
        timeout = next(w for w in self.events(step, "wait") if not w["met"])
        self.assertGreaterEqual(timeout["waited_ms"], 5000)
        self.assertTrue(timeout["app_frontmost"])
        self.assertIn("Areas", [line["text"] for line in timeout["sidebar"]])
        self.assertTrue((Path(self.folder) / timeout["frame"]).is_file())

    def test_a_late_areas_row_fails_only_after_ten_seconds(self) -> None:
        slow = FakeSidebar(self.folder, row_after=9.0).run()
        self.assertTrue(slow.all_files_clicked)
        row = next(w for w in self.events(slow, "wait") if w["name"] == "areas-row")
        self.assertGreater(row["waited_ms"], 8000)

        late = FakeSidebar(self.folder, row_after=11.2)
        step = late.run()
        self.assertFalse(step.all_files_clicked)
        self.assertNotIn("areas", late.clicked)
        self.assertEqual(step.cause(), "areas-row not seen in 10 s (sidebar: tree)")

    def test_a_click_that_was_not_sent_is_named(self) -> None:
        step = FakeSidebar(self.folder, unsent=["all-files"]).run()
        self.assertFalse(step.all_files_clicked)
        self.assertEqual(
            step.cause(),
            "click on all-files not sent; "
            "tree-tab not seen in 5 s after the click on all-files (sidebar: areas)",
        )

    def test_the_last_check_of_a_wait_starts_by_its_deadline(self) -> None:
        now, starts = [0.0], []
        clock = mock.Mock(
            monotonic=lambda: now[0], sleep=lambda s: now.__setitem__(0, now[0] + s)
        )

        def check():
            starts.append(now[0])
            # A check that ends 0.1 s before the deadline: a full pause would pass it.
            now[0] += 0.1
            return False, None

        with mock.patch.object(macos_smoke, "time", clock):
            self.assertEqual(macos_smoke.wait_until(check, 10.0), (False, None))
        self.assertLessEqual(starts[-1], 10.0 + 1e-6)
        self.assertGreater(starts[-1], 9.9)

    def test_the_saved_choice_tells_a_handled_click_from_a_lost_one(self) -> None:
        profile, vault = Path(self.folder), Path("/vault")
        self.assertIsNone(lib.saved_sidebar_choice(profile, vault))
        # The app names the file by the first 12 bytes of the root's SHA-256.
        saved = profile / "sidebar" / "27d33c883a0ee639bfd4331c.json"
        saved.parent.mkdir()
        saved.write_text('{"recent": []}')
        self.assertEqual(
            lib.saved_sidebar_choice(profile, vault), {"all_files": False, "all_files_at": 0}
        )
        saved.write_text('{"all_files": true, "all_files_at": 7}')
        self.assertEqual(
            lib.saved_sidebar_choice(profile, vault), {"all_files": True, "all_files_at": 7}
        )


class TestInputSourceAndShortcuts(unittest.TestCase):
    def test_ascii_input_source_is_left_alone(self) -> None:
        class FakeHelper:
            def __init__(self) -> None:
                self.selected: list[str] = []

            def input_source(self) -> dict[str, object]:
                return {"id": "com.apple.keylayout.ABC", "ascii_capable": True}

            def select_input_source(self, target: str) -> dict[str, object]:
                self.selected.append(target)
                return {"ok": True, "id": target, "status": 0}

        helper = FakeHelper()
        restore_id, info = macos_smoke.ensure_ascii_input_source(helper)
        self.assertIsNone(restore_id)
        self.assertFalse(info["switched"])
        self.assertEqual(info["initial"], "com.apple.keylayout.ABC")
        self.assertEqual(helper.selected, [])

    def test_non_latin_input_source_switches_to_ascii_and_returns_restore_id(self) -> None:
        class FakeHelper:
            def __init__(self) -> None:
                self.selected: list[str] = []

            def input_source(self) -> dict[str, object]:
                return {"id": "com.apple.keylayout.RussianWin", "ascii_capable": False}

            def select_input_source(self, target: str) -> dict[str, object]:
                self.selected.append(target)
                return {"ok": True, "id": "com.apple.keylayout.ABC", "status": 0}

        helper = FakeHelper()
        restore_id, info = macos_smoke.ensure_ascii_input_source(helper)
        self.assertEqual(restore_id, "com.apple.keylayout.RussianWin")
        self.assertTrue(info["switched"])
        self.assertEqual(info["switched_to"], "com.apple.keylayout.ABC")
        self.assertEqual(helper.selected, ["ascii"])

    def test_shortcuts_use_physical_key_codes_not_keystroke(self) -> None:
        src = (SCRIPT_DIR / "macos_smoke.py").read_text(encoding="utf-8")
        # Modified shortcuts must use send_key_code_pid so non-Latin layouts never drop Cmd+K (#3816).
        modified_keystroke = re.findall(r"(?<!def )send_keystroke_pid\([^)]*\[[^\]]+\]", src)
        self.assertEqual(modified_keystroke, [])


class TestPublicRepoHygiene(unittest.TestCase):
    def test_no_private_paths_or_identifiers_in_scripts(self) -> None:
        forbidden = [
            re.compile(r"/home/[a-z0-9_-]+/"),
            re.compile(r"/Users/[A-Za-z0-9_-]+/"),
            re.compile(r"/Volumes/[A-Za-z0-9_-]+/"),
            re.compile(r"\b10\.\d+\.\d+\.\d+\b"),
            re.compile(r"\b192\.168\.\d+\.\d+\b"),
        ]
        for path in SCRIPT_DIR.iterdir():
            if not path.is_file() or path.name == "test_smoke.py":
                continue
            text = path.read_text(encoding="utf-8", errors="replace")
            for pat in forbidden:
                self.assertIsNone(
                    pat.search(text),
                    f"Forbidden private pattern {pat.pattern!r} found in {path.name}",
                )


if __name__ == "__main__":
    unittest.main()
