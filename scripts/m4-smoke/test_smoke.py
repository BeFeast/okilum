#!/usr/bin/env python3
"""Unit tests for the daily macOS smoke helpers and orchestration runner."""
from __future__ import annotations

import json
import re
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))

import lib  # noqa: E402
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

    def test_areas_files_sidebar_tab_not_mistaken_for_project_mode(self) -> None:
        ocr = [
            {"text": "Everywhere v", "x": 0.08, "y": 0.015, "w": 0.08, "h": 0.02},
            {"text": "Projects v", "x": 0.24, "y": 0.015, "w": 0.07, "h": 0.02},
            {"text": "Files", "x": 0.06, "y": 0.020, "w": 0.03, "h": 0.02},
            {"text": "B Areas = Files", "x": 0.01, "y": 0.055, "w": 0.09, "h": 0.02},
        ]
        self.assertIsNone(lib.find_header_files_button(ocr))
        in_proj, markers = lib.is_project_mode_ocr(ocr)
        self.assertFalse(in_proj)
        self.assertEqual(markers, [])

        # Legacy `• Tree O Now` with one OCR-read icon glyph also suppresses hover tooltip.
        tree_now_ocr = [
            {"text": "Files", "x": 0.06, "y": 0.020, "w": 0.03, "h": 0.02},
            {"text": "• Tree O Now", "x": 0.01, "y": 0.055, "w": 0.10, "h": 0.02},
        ]
        self.assertIsNone(lib.find_header_files_button(tree_now_ocr))

        # Two stray letters (`B Areas E Files`, `B Tree O Now`) exceed the
        # single-glyph limit and MUST NOT suppress the header Files button.
        for bad_label in ("B Areas E Files", "B Tree O Now"):
            bad_ocr = [
                {"text": "Files", "x": 0.04, "y": 0.015, "w": 0.03, "h": 0.02},
                {"text": bad_label, "x": 0.01, "y": 0.055, "w": 0.10, "h": 0.02},
            ]
            self.assertIsNotNone(lib.find_header_files_button(bad_ocr), bad_label)

        tab = lib.find_sidebar_files_tab(ocr)
        self.assertIsNotNone(tab)
        assert tab is not None
        # Right half of the combined "Areas = Files" tab switcher.
        self.assertGreater(tab[0], 0.06)
        self.assertAlmostEqual(tab[1], 0.065, places=3)

        # Separate "Files" OCR box paired with neighboring "Areas" tab resolves cleanly.
        split_ocr = [
            {"text": "Areas", "x": 0.01, "y": 0.055, "w": 0.04, "h": 0.02},
            {"text": "Files", "x": 0.06, "y": 0.055, "w": 0.04, "h": 0.02},
        ]
        self.assertIsNone(lib.find_header_files_button(split_ocr))
        split_tab = lib.find_sidebar_files_tab(split_ocr)
        self.assertIsNotNone(split_tab)
        assert split_tab is not None
        self.assertAlmostEqual(split_tab[0], 0.08, places=3)

        # Legacy folder rows like "› Project Files" or "› Areas and Files" at
        # y=0.09 MUST NOT match as the sidebar Files tab.
        legacy_folder_ocr = [
            {"text": "Tree Now", "x": 0.01, "y": 0.055, "w": 0.10, "h": 0.02},
            {"text": "› Project Files", "x": 0.02, "y": 0.090, "w": 0.11, "h": 0.02},
        ]
        self.assertIsNone(lib.find_sidebar_files_tab(legacy_folder_ocr))
        areas_and_files_folder = [
            {"text": "› Areas and Files", "x": 0.02, "y": 0.090, "w": 0.12, "h": 0.02},
        ]
        self.assertIsNone(lib.find_sidebar_files_tab(areas_and_files_folder))

    def test_project_mode_detects_new_path_toolbar_dashboard_structurally(self) -> None:
        dashboard_ocr = [
            {"text": "Everywhere v", "x": 0.08, "y": 0.015, "w": 0.08, "h": 0.02},
            {"text": "WAITING FOR YOU", "x": 0.02, "y": 0.14, "w": 0.12, "h": 0.02},
            {"text": "RUNNING NOW", "x": 0.33, "y": 0.14, "w": 0.10, "h": 0.02},
            {"text": "project threads in T3", "x": 0.50, "y": 0.14, "w": 0.12, "h": 0.02},
            # Colliding note title in dashboard card body MUST NOT veto dashboard detection.
            {"text": "Vault Index", "x": 0.05, "y": 0.49, "w": 0.08, "h": 0.02},
        ]
        in_proj, markers = lib.is_project_mode_ocr(dashboard_ocr)
        self.assertTrue(in_proj)
        self.assertIn("dashboard:waiting-for-you+running-now", markers)

        # Grove overview (`dashboard/grove.rs`) with Russian activity cards.
        grove_overview_ocr = [
            {"text": "Everywhere v", "x": 0.08, "y": 0.015, "w": 0.08, "h": 0.02},
            {"text": "Ждёт тебя", "x": 0.03, "y": 0.28, "w": 0.10, "h": 0.02},
            {"text": "Работают сейчас", "x": 0.34, "y": 0.28, "w": 0.12, "h": 0.02},
        ]
        in_grove, grove_markers = lib.is_project_mode_ocr(grove_overview_ocr)
        self.assertTrue(in_grove)
        self.assertIn("dashboard:grove-overview", grove_markers)

        # Project dashboard when T3 thread query errors (omits "Running now")
        # and Manager panel has no fallback text: detected via card title+subtitle,
        # even when a recent note titled "Vault Index" appears in the left card.
        thread_error_dashboard_ocr = [
            {"text": "Everywhere v", "x": 0.08, "y": 0.015, "w": 0.08, "h": 0.02},
            {"text": "NOTES", "x": 0.03, "y": 0.14, "w": 0.06, "h": 0.02},
            {"text": "project folder + log", "x": 0.22, "y": 0.14, "w": 0.12, "h": 0.02},
            {"text": "Vault Index", "x": 0.05, "y": 0.49, "w": 0.08, "h": 0.02},
        ]
        in_err_dash, err_markers = lib.is_project_mode_ocr(thread_error_dashboard_ocr)
        self.assertTrue(in_err_dash)
        self.assertIn("dashboard:card:notes", err_markers)

        # Negative control: ordinary Stage 1 Files view with "Projects v",
        # "Areas = Files", and a note whose body mentions dashboard & Manager
        # phrases (including "Open in T3") MUST NOT trigger Project mode.
        note_body_ocr = [
            {"text": "Everywhere v", "x": 0.08, "y": 0.015, "w": 0.08, "h": 0.02},
            {"text": "Grove v", "x": 0.17, "y": 0.015, "w": 0.05, "h": 0.02},
            {"text": "Projects v", "x": 0.24, "y": 0.015, "w": 0.07, "h": 0.02},
            {"text": "Areas = Files", "x": 0.01, "y": 0.055, "w": 0.09, "h": 0.02},
            {"text": "Vault Index", "x": 0.02, "y": 0.12, "w": 0.08, "h": 0.02},
            {"text": "Meeting Notes", "x": 0.06, "y": 0.16, "w": 0.10, "h": 0.02},
            {"text": "Control Panel Setup", "x": 0.28, "y": 0.10, "w": 0.20, "h": 0.02},
            {"text": "project folder + log", "x": 0.28, "y": 0.17, "w": 0.18, "h": 0.02},
            {"text": "Project Plan", "x": 0.28, "y": 0.18, "w": 0.15, "h": 0.03},
            {"text": "Project threads in T3", "x": 0.28, "y": 0.35, "w": 0.20, "h": 0.02},
            {"text": "T3 activity unavailable", "x": 0.28, "y": 0.40, "w": 0.20, "h": 0.02},
            {"text": "Open in T3", "x": 0.68, "y": 0.45, "w": 0.12, "h": 0.02},
            {"text": "WAITING FOR YOU", "x": 0.28, "y": 0.50, "w": 0.14, "h": 0.02},
            {"text": "RUNNING NOW", "x": 0.28, "y": 0.55, "w": 0.12, "h": 0.02},
        ]
        in_proj_note, markers_note = lib.is_project_mode_ocr(note_body_ocr)
        self.assertFalse(in_proj_note)
        self.assertEqual(markers_note, [])
        verdict = lib.evaluate_restore_state(
            expected_vault="/tmp/vaults/grove",
            expected_note="notes/plan.md",
            open_windows={"roots": ["/tmp/vaults/grove"], "notes": ["notes/plan.md"]},
            reader_ui={"layouts": {"/tmp/vaults/grove": {"project": None, "note": "notes/plan.md"}}},
            ocr_text="\n".join(item["text"] for item in note_body_ocr),
            ocr_lines=note_body_ocr,
            note_marker="Project Plan",
        )
        self.assertTrue(verdict["ok"], f"unexpected restore failure: {verdict}")

    def test_extract_note_header_ignores_where_am_i_purpose_strip_and_body_text(self) -> None:
        header_ocr = [
            {
                "text": "Dev › okilum › Now Purpose: Build and test the app cleanly.",
                "x": 0.02,
                "y": 0.10,
                "w": 0.90,
                "h": 0.22,
            },
            {
                "text": "← → • state › dev › okilum › Project Title",
                "x": 0.02,
                "y": 0.56,
                "w": 0.60,
                "h": 0.22,
            },
        ]
        self.assertEqual(
            lib.extract_note_header(header_ocr),
            "state > dev > okilum > Project Title",
        )

        # Even if OCR splits the where-am-i breadcrumbs and Purpose onto two boxes on the same row.
        split_purpose_ocr = [
            {"text": "Dev › okilum › Now", "x": 0.02, "y": 0.10, "w": 0.20, "h": 0.20},
            {"text": "Purpose: Build and test.", "x": 0.25, "y": 0.11, "w": 0.40, "h": 0.20},
            {"text": "← → state › dev › okilum › Project Title", "x": 0.02, "y": 0.58, "w": 0.55, "h": 0.20},
        ]
        self.assertEqual(
            lib.extract_note_header(split_purpose_ocr),
            "state > dev > okilum > Project Title",
        )

        # Two breadcrumb rows without a Purpose suffix: lower row is the note header.
        no_purpose_location_ocr = [
            {"text": "Dev › okilum › Now", "x": 0.02, "y": 0.10, "w": 0.30, "h": 0.20},
            {"text": "← → state › dev › okilum › Project Title", "x": 0.02, "y": 0.56, "w": 0.55, "h": 0.20},
        ]
        self.assertEqual(
            lib.extract_note_header(no_purpose_location_ocr),
            "state > dev > okilum > Project Title",
        )

        # Layer-only `#note-location` ("Knowledge" at y=0.10, no area/purpose)
        # above note breadcrumb ("← → knowledge › Guide Title" at y=0.56):
        # MUST extract the note breadcrumb and catch title->filename fallback!
        layer_only_before = [
            {"text": "Knowledge", "x": 0.02, "y": 0.10, "w": 0.12, "h": 0.20},
            {"text": "← → knowledge › Guide Title", "x": 0.02, "y": 0.56, "w": 0.45, "h": 0.20},
        ]
        layer_only_after = [
            {"text": "Knowledge", "x": 0.02, "y": 0.10, "w": 0.12, "h": 0.20},
            {"text": "← → knowledge › guide", "x": 0.02, "y": 0.56, "w": 0.35, "h": 0.20},
        ]
        lob = lib.extract_note_header(layer_only_before, note_path="knowledge/guide.md")
        loa = lib.extract_note_header(layer_only_after, note_path="knowledge/guide.md")
        self.assertEqual(lob, "knowledge > Guide Title")
        self.assertEqual(loa, "knowledge > guide")
        self.assertFalse(lib.evaluate_restored_header(lob, loa)["ok"])

        # Legacy layout where widened crop includes note body text ("Introduction")
        # below the breadcrumb row: breadcrumb row MUST win, never the body line.
        legacy_with_body_ocr = [
            {"text": "← → state › dev › okilum › Project Title", "x": 0.02, "y": 0.30, "w": 0.55, "h": 0.18},
            {"text": "Introduction", "x": 0.02, "y": 0.77, "w": 0.25, "h": 0.20},
        ]
        self.assertEqual(
            lib.extract_note_header(legacy_with_body_ocr),
            "state > dev > okilum > Project Title",
        )

        # Legacy layout where body heading ALSO contains `>` ("Build > Release" at y=0.77)
        # while the breadcrumb header at y=0.30 changes after restart: MUST catch #3655!
        before_chevron_body = [
            {"text": "state › dev › okilum › Project Title", "x": 0.02, "y": 0.30, "w": 0.55, "h": 0.18},
            {"text": "Build > Release", "x": 0.02, "y": 0.77, "w": 0.30, "h": 0.20},
        ]
        after_chevron_body = [
            {"text": "state › dev › okilum › @index", "x": 0.02, "y": 0.30, "w": 0.45, "h": 0.18},
            {"text": "Build > Release", "x": 0.02, "y": 0.77, "w": 0.30, "h": 0.20},
        ]
        h_before = lib.extract_note_header(before_chevron_body)
        h_after = lib.extract_note_header(after_chevron_body)
        self.assertEqual(h_before, "state > dev > okilum > Project Title")
        self.assertEqual(h_after, "state > dev > okilum > @index")
        self.assertFalse(lib.evaluate_restored_header(h_before, h_after)["ok"])
        # Same with explicit note_path matching.
        self.assertEqual(
            lib.extract_note_header(before_chevron_body, note_path="state/dev/okilum/@index.md"),
            "state > dev > okilum > Project Title",
        )
        self.assertEqual(
            lib.extract_note_header(after_chevron_body, note_path="state/dev/okilum/@index.md"),
            "state > dev > okilum > @index",
        )

        # Root note ("Welcome.md") with header changing from "Welcome Guide" to
        # "Welcome" at y=0.30 while body has "Build > Release" at y=0.77: MUST catch #3655!
        root_before = [
            {"text": "Welcome Guide", "x": 0.02, "y": 0.30, "w": 0.30, "h": 0.18},
            {"text": "Build > Release", "x": 0.02, "y": 0.77, "w": 0.30, "h": 0.20},
        ]
        root_after = [
            {"text": "Welcome", "x": 0.02, "y": 0.30, "w": 0.20, "h": 0.18},
            {"text": "Build > Release", "x": 0.02, "y": 0.77, "w": 0.30, "h": 0.20},
        ]
        rb = lib.extract_note_header(root_before, note_path="Welcome.md")
        ra = lib.extract_note_header(root_after, note_path="Welcome.md")
        self.assertEqual(rb, "Welcome Guide")
        self.assertEqual(ra, "Welcome")
        self.assertFalse(lib.evaluate_restored_header(rb, ra)["ok"])

        # Nested note where a longer body line at y=0.77 ALSO starts with the
        # expected directory prefix: header row at y=0.30 MUST still win!
        nested_prefixed_before = [
            {"text": "state › dev › demo › Guide Title", "x": 0.02, "y": 0.30, "w": 0.45, "h": 0.18},
            {"text": "state > dev > demo > Build and Release Workflow", "x": 0.02, "y": 0.77, "w": 0.75, "h": 0.20},
        ]
        nested_prefixed_after = [
            {"text": "state › dev › demo › index", "x": 0.02, "y": 0.30, "w": 0.35, "h": 0.18},
            {"text": "state > dev > demo > Build and Release Workflow", "x": 0.02, "y": 0.77, "w": 0.75, "h": 0.20},
        ]
        npb = lib.extract_note_header(nested_prefixed_before, note_path="state/dev/demo/index.md")
        npa = lib.extract_note_header(nested_prefixed_after, note_path="state/dev/demo/index.md")
        self.assertEqual(npb, "state > dev > demo > Guide Title")
        self.assertEqual(npa, "state > dev > demo > index")
        self.assertFalse(lib.evaluate_restored_header(npb, npa)["ok"])

        # Flat root note (no breadcrumb separator) with body text below: top header row wins.
        flat_with_body_ocr = [
            {"text": "← → Hummingbird fixture body", "x": 0.02, "y": 0.24, "w": 0.45, "h": 0.18},
            {"text": "Introduction and long body paragraph line", "x": 0.02, "y": 0.77, "w": 0.75, "h": 0.20},
        ]
        self.assertEqual(
            lib.extract_note_header(flat_with_body_ocr),
            "Hummingbird fixture body",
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
