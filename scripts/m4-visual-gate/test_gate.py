"""Regression controls for image comparison, mockup rules and baseline receipts."""
import json
from pathlib import Path
import plistlib
import tempfile
import unittest
from argparse import Namespace
from unittest.mock import patch

from PIL import Image, ImageDraw

import compare
import gate


def line(text, x, y, w=0.065, h=0.05):
    return dict(text=text, x=x, y=y, w=w, h=h)


class CompareTests(unittest.TestCase):
    def test_small_channel_noise_is_allowed_but_strict_editor_gate_rejects_it(self):
        before = Image.new("RGB", (600, 100), (200, 200, 200))
        after = Image.new("RGB", before.size, (201, 200, 200))
        self.assertFalse(compare.compare(before, after)[0]["failed"])
        self.assertEqual(compare.compare(before, after, strict=True)[0]["changed_pixels"], 60000)

    def test_compact_change_fails_below_global_threshold(self):
        before = Image.new("RGB", (600, 100), "white")
        after = before.copy()
        ImageDraw.Draw(after).rectangle((60, 60, 67, 65), fill=(0, 0, 0))
        stats, diff = compare.compare(before, after)
        self.assertEqual(stats["changed_pixels"], 48)
        self.assertLess(stats["changed_pixels"], stats["allowed_pixels"])
        self.assertTrue(stats["failed"])
        self.assertEqual(diff.getpixel((62, 63)), (255, 40, 93))

    def test_unchanged_and_shape_change(self):
        before = Image.new("RGB", (120, 40), "black")
        self.assertFalse(compare.compare(before, before)[0]["failed"])
        stats, _ = compare.compare(before, Image.new("RGB", (121, 40), "black"))
        self.assertTrue(stats["failed"])
        self.assertTrue(stats["dimensions_changed"])

    def test_toolbar_and_sidebar_find_order_and_empty_strip(self):
        toolbar = [line("Everywhere", .08, .4), line("OrchardVault", .20, .4),
                   line("Projects", .30, .4), line("Pinned", .40, .4),
                   line("Search OrchardVault", .80, .4, .16)]
        compare.toolbar(toolbar)
        toolbar[1]["x"] = .33
        with self.assertRaisesRegex(ValueError, "toolbar order"):
            compare.toolbar(toolbar)
        compare.sidebar([line("Areas", .10, .2), line("Files", .55, .2)])
        with self.assertRaisesRegex(ValueError, "first row"):
            compare.sidebar([line("Areas", .10, .62), line("Files", .55, .62)])

    def test_whats_new_requires_rendered_notes_and_detects_apostrophe(self):
        result = [line("What's new", .1, .1), line("0.1.123", .1, .2)]
        compare.notes(result, "123")
        with self.assertRaisesRegex(ValueError, "unpublished"):
            compare.notes(result + [line("Some release notes haven’t been published yet.", .1, .3)], "123")
        with self.assertRaisesRegex(ValueError, "candidate build"):
            compare.notes(result, "1234")
        compare.notes([result[0], line("From commit history", .1, .2), line("Fix sidebar tabs", .1, .3)], "123")

    def test_switcher_search_accepts_path_only_match_and_checks_the_filter(self):
        results = [line("Switch vault", .1, .1), line("needle", .1, .2),
                   line("Current vault", .1, .3), line("OrchardVault", .1, .4),
                   line("Search results", .1, .5), line("Sample 11", .1, .6),
                   line("index-needle", .1, .7)]
        compare.vault_switcher(results, True)
        with self.assertRaisesRegex(ValueError, "path-only"):
            compare.vault_switcher(results[2:] + [results[0]], True)
        with self.assertRaisesRegex(ValueError, "unrelated"):
            compare.vault_switcher(results + [line("Sample 06", .1, .8)], True)


class ReceiptTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.app = self.root / "Okilum.app"
        self.app.joinpath("Contents").mkdir(parents=True)
        self.source = "a" * 40
        self.candidate = {"source": self.source, "build": "42"}
        self.app.joinpath("Contents/Info.plist").write_bytes(plistlib.dumps({
            "OkilumSourceCommit": self.source, "CFBundleVersion": "42", "CFBundleExecutable": "okilum",
        }))
        self.receipt = self.root / "receipt.json"
        self.args = Namespace(installed=self.app, app=self.app, report_root=self.root, receipt=self.receipt,
                              build="42", source=self.source, dry_run=False)

    def test_captures_are_accepted_only_after_matching_install(self):
        report = self.root / "42/run-pass"
        images = report / "after"
        images.mkdir(parents=True)
        for name in gate.REQUIRED:
            Image.new("RGB", (4, 4)).save(images / (name + ".png"))
        gate.write_json(self.receipt, {"report": "42/run-pass", "candidate": self.candidate})
        result_path = report / "result.json"
        result = {"schema": gate.SCHEMA, "status": "PASS", "dry_run": True, "candidate": self.candidate,
                  "report": "42/run-pass", "captures": gate.region_hashes(images)}
        gate.write_json(result_path, result)
        with self.assertRaisesRegex(ValueError, "does not match"):
            gate.accept(self.args)
        self.assertFalse((self.root / "accepted.json").exists())
        gate.write_json(result_path, {**result, "dry_run": False})
        gate.accept(self.args)
        self.assertEqual(gate.baseline(self.root, self.candidate), images)
        with self.assertRaisesRegex(ValueError, "currently installed"):
            gate.baseline(self.root, {**self.candidate, "build": "41"})
        Image.new("RGB", (1, 1)).save(images / "editor.png")
        with self.assertRaisesRegex(ValueError, "have changed"):
            gate.baseline(self.root, self.candidate)

    def test_unsupported_build_errors_without_capture_or_receipt(self):
        with patch.object(gate, "capability", side_effect=RuntimeError("Missing focus-safe mode")):
            self.assertEqual(gate.check(self.args), 1)
        self.assertFalse(self.receipt.exists())
        result = json.loads(next((self.root / "42").glob("*/result.json")).read_text())
        self.assertEqual(result["status"], "ERROR")
        self.assertIn("Missing focus-safe mode", result["reason"])

    def test_override_is_bound_to_source_and_cannot_bypass_mockup_assertions(self):
        failure = None

        def render(_, __, report, theme, build, errors):
            for name in gate.REQUIRED:
                Image.new("RGB", (2, 2)).save(report / "after" / f"{name}.png")
            if failure:
                errors.append(failure)

        override = self.root / "override"
        override.mkdir()
        helper = self.root / "helper"
        with (patch.object(gate, "capability"),
              patch.object(gate, "compile_swift_helper", return_value=helper),
              patch.object(gate.subprocess, "check_output", return_value=b'{"screen_recording":true}'),
              patch.object(gate, "run_theme", side_effect=render)):
            (override / "42").write_text("b" * 40)
            self.assertEqual(gate.check(self.args), 1)
            self.assertFalse(self.receipt.exists())
            (override / "42").write_text(self.source)
            failure = "Unexpected sidebar strip"
            self.assertEqual(gate.check(self.args), 1)
            self.assertFalse(self.receipt.exists())
            failure = None
            self.assertEqual(gate.check(self.args), 0)
            self.assertTrue(self.receipt.exists())
            self.assertFalse((self.root / "accepted.json").exists())


if __name__ == "__main__":
    unittest.main()
