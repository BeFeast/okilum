#!/usr/bin/env python3
"""Generator pin, interleaving and verdict tests for the #3667 probe."""

import json
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))

import probe  # noqa: E402
import vault  # noqa: E402


class VaultTest(unittest.TestCase):
    def test_pinned_shape(self):
        generated = vault.checked()
        shape = vault.manifest(generated)
        self.assertEqual((shape["notes"], shape["domains"], shape["contexts"]), (5000, 9, 200))
        self.assertEqual(shape["home_notes"], 9 + 200)
        layout = json.loads(generated[".okilum/vault.json"])["layout"]
        self.assertEqual([d["path"] for d in layout["domains"]],
                         [f"state/{d}" for d in vault.DOMAINS])

    def test_feed_points_at_real_notes(self):
        generated = vault.files()
        feed = json.loads(generated["@views/out/now.json"])
        items = [item for group in feed["groups"] for item in group["items"]]
        self.assertEqual(len(items), vault.FEED_ITEMS)
        for item in items:
            self.assertIn(item["source_path"], generated)

    def test_drift_is_refused(self):
        original = vault.files
        vault.files = lambda: dict(original(), **{"inbox/extra.md": b"# extra\n"})
        try:
            with self.assertRaises(ValueError):
                vault.checked()
        finally:
            vault.files = original

    def test_write_round_trip(self):
        with tempfile.TemporaryDirectory() as tmp:
            vault.write(Path(tmp), vault.files())
            self.assertEqual(sum(1 for _ in Path(tmp).rglob("*.md")), 5000)


class ProbeTest(unittest.TestCase):
    def test_rounds_alternate_first_binary(self):
        firsts = [probe.order(r)[0] for r in range(probe.ROUNDS)]
        self.assertEqual(firsts.count("parent"), firsts.count("head"))

    def test_verdict_bounds(self):
        self.assertEqual(probe.verdict(300, 310)["status"], "PASS")  # 10 ms floor
        self.assertEqual(probe.verdict(300, 311)["status"], "FAIL")
        self.assertEqual(probe.verdict(1000, 1029)["allowed_ms"], 30)  # 3% above 333 ms
        self.assertEqual(probe.verdict(1000, 1029)["status"], "PASS")
        self.assertEqual(probe.verdict(1080, 1110)["checks"],
                         {"difference": True, "ceiling": False})
        self.assertEqual(probe.verdict(500, 400)["status"], "PASS")  # faster is no regression
        self.assertEqual(probe.verdict(500, 515)["status"], "PASS")
        self.assertEqual(probe.verdict(500, 516)["status"], "FAIL")

    def test_missing_binary_is_not_a_pass(self):
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaises(FileNotFoundError):
                probe.main([f"{tmp}/none", f"{tmp}/none", f"{tmp}/out"])

    def test_no_evidence_exits_2(self):
        with tempfile.TemporaryDirectory() as tmp:
            fake = Path(tmp) / "fake"
            fake.write_text("#!/bin/sh\nexit 3\n")
            fake.chmod(0o755)
            code = probe.main([str(fake), str(fake), f"{tmp}/out"])
            self.assertEqual(code, 2)
            summary = json.loads(Path(f"{tmp}/out/summary.json").read_text())
            self.assertEqual(summary["status"], "NO_EVIDENCE")
            self.assertIn("exited 3", summary["reason"])


if __name__ == "__main__":
    unittest.main()
