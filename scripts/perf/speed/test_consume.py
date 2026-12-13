"""Unit tests for Stable exact-source speed-budget report consumption (#3561)."""

import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from contextlib import redirect_stdout, redirect_stderr

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import consume  # noqa: E402
import judge  # noqa: E402

CANDIDATE_SHA = "419ddca614792c828e280b15ff73d98449f1e149"
OTHER_SHA = "2396a273330deff4dd7681fce60be2fab2f58219"


def measured(median, p90=None):
    return {
        "status": "measured",
        "median_ms": median,
        "p90_ms": median + 1.0 if p90 is None else p90,
    }


def make_summary(source_commit=CANDIDATE_SHA, **overrides):
    metrics = {
        "cold_start_ms": measured(241.2, 270.3),
        "typing_ms": measured(8.2, 9.1),
        "open_10mib_ms": measured(312.0, 321.0),
        "search_10k_ms": measured(17.1, 17.9),
    }
    metrics.update(overrides)
    summary = {
        "schema": 1,
        "source_commit": source_commit,
        "host": {"cpu_models": ["Intel i7-1185G7"], "available_cpus": 8},
        "binary": {"sha256": "c" * 64},
        "metrics": metrics,
    }
    if source_commit is None:
        del summary["source_commit"]
    return summary


class ExactSourceMatching(unittest.TestCase):
    budgets = judge.load_budgets(HERE / "budgets.json")

    def test_exact_sha_match_passes_case_insensitively(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "summary.json"
            path.write_text(json.dumps(make_summary(CANDIDATE_SHA.upper())))
            report = consume.consume_reports(
                CANDIDATE_SHA,
                [("linux-gpu", "reference", path)],
                self.budgets,
            )
        self.assertEqual(report["result"], "PASS")
        self.assertEqual(report["candidate_sha"], CANDIDATE_SHA)
        self.assertEqual(report["reports"][0]["status"], "PASS")
        self.assertTrue(report["reports"][0]["source_match"])
        self.assertEqual(report["stale_reports"], [])

    def test_mismatched_sha_rejected_as_stale(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "summary.json"
            path.write_text(json.dumps(make_summary(OTHER_SHA)))
            report = consume.consume_reports(
                CANDIDATE_SHA,
                [("linux-gpu", "reference", path)],
                self.budgets,
            )
        self.assertEqual(report["result"], "STALE")
        self.assertEqual(report["stale_reports"], ["linux-gpu"])
        entry = report["reports"][0]
        self.assertEqual(entry["status"], "STALE")
        self.assertFalse(entry["source_match"])
        self.assertEqual(entry["source_commit"], OTHER_SHA)

    def test_short_or_missing_source_commit_is_unavailable(self):
        for bad_sha in (None, "", "419ddca61", "not-a-sha", "g" * 40):
            with self.subTest(bad_sha=bad_sha):
                with tempfile.TemporaryDirectory() as tmp:
                    path = Path(tmp) / "summary.json"
                    path.write_text(json.dumps(make_summary(bad_sha)))
                    report = consume.consume_reports(
                        CANDIDATE_SHA,
                        [("linux-gpu", "reference", path)],
                        self.budgets,
                    )
                self.assertEqual(report["result"], "UNAVAILABLE")
                self.assertEqual(report["unavailable_reports"], ["linux-gpu"])
                self.assertEqual(report["reports"][0]["status"], "UNAVAILABLE")

    def test_invalid_candidate_sha_rejected(self):
        with self.assertRaises(ValueError):
            consume.consume_reports("short", [], self.budgets)


class MissingAndUnavailableEvidence(unittest.TestCase):
    budgets = judge.load_budgets(HERE / "budgets.json")

    def test_no_reports_is_unavailable_never_silent_pass(self):
        report = consume.consume_reports(CANDIDATE_SHA, [], self.budgets)
        self.assertEqual(report["result"], "UNAVAILABLE")
        self.assertFalse(report["has_reference"])

    def test_missing_file_is_unavailable(self):
        with tempfile.TemporaryDirectory() as tmp:
            missing = Path(tmp) / "does-not-exist.json"
            report = consume.consume_reports(
                CANDIDATE_SHA,
                [("macos-m4", "reference", missing)],
                self.budgets,
            )
        self.assertEqual(report["result"], "UNAVAILABLE")
        self.assertEqual(report["unavailable_reports"], ["macos-m4"])
        self.assertEqual(report["reports"][0]["status"], "UNAVAILABLE")

    def test_corrupt_json_is_unavailable(self):
        with tempfile.TemporaryDirectory() as tmp:
            bad = Path(tmp) / "corrupt.json"
            bad.write_text("{not valid json")
            report = consume.consume_reports(
                CANDIDATE_SHA,
                [("linux-gpu", "reference", bad)],
                self.budgets,
            )
        self.assertEqual(report["result"], "UNAVAILABLE")
        self.assertEqual(report["reports"][0]["status"], "UNAVAILABLE")

    def test_missing_metric_or_no_evidence_metric_is_unavailable(self):
        with tempfile.TemporaryDirectory() as tmp:
            p1 = Path(tmp) / "no_ev.json"
            p1.write_text(
                json.dumps(
                    make_summary(
                        typing_ms={"status": "no_evidence", "reason": "control failed"}
                    )
                )
            )
            r1 = consume.consume_reports(
                CANDIDATE_SHA, [("linux-gpu", "reference", p1)], self.budgets
            )
            self.assertEqual(r1["result"], "UNAVAILABLE")
            self.assertEqual(r1["reports"][0]["no_evidence"], ["typing_ms"])

            s2 = make_summary()
            del s2["metrics"]["search_10k_ms"]
            p2 = Path(tmp) / "absent.json"
            p2.write_text(json.dumps(s2))
            r2 = consume.consume_reports(
                CANDIDATE_SHA, [("linux-gpu", "reference", p2)], self.budgets
            )
            self.assertEqual(r2["result"], "UNAVAILABLE")
            self.assertEqual(r2["reports"][0]["no_evidence"], ["search_10k_ms"])

            p3 = Path(tmp) / "nan.json"
            p3.write_text(json.dumps(make_summary(cold_start_ms=measured(float("nan")))))
            r3 = consume.consume_reports(
                CANDIDATE_SHA, [("linux-gpu", "reference", p3)], self.budgets
            )
            self.assertEqual(r3["result"], "UNAVAILABLE")
            self.assertEqual(r3["reports"][0]["no_evidence"], ["cold_start_ms"])


class ReferenceStrictVsHostedCeilings(unittest.TestCase):
    budgets = judge.load_budgets(HERE / "budgets.json")

    def test_reference_strict_pass_and_p1_regression(self):
        with tempfile.TemporaryDirectory() as tmp:
            ok_path = Path(tmp) / "ok.json"
            ok_path.write_text(json.dumps(make_summary()))
            ok_report = consume.consume_reports(
                CANDIDATE_SHA, [("linux-gpu", "reference", ok_path)], self.budgets
            )
            self.assertEqual(ok_report["result"], "PASS")
            self.assertTrue(ok_report["has_reference"])
            self.assertEqual(ok_report["p1_regressions"], [])

            # Typing at 16.0 ms violates strict `< 16 ms` product budget -> P1 regression.
            bad_path = Path(tmp) / "p1.json"
            bad_path.write_text(
                json.dumps(make_summary(typing_ms=measured(16.0), cold_start_ms=measured(310.0)))
            )
            bad_report = consume.consume_reports(
                CANDIDATE_SHA, [("linux-gpu", "reference", bad_path)], self.budgets
            )
            self.assertEqual(bad_report["result"], "P1_REGRESSION")
            self.assertEqual(bad_report["p1_regressions"], ["linux-gpu"])
            entry = bad_report["reports"][0]
            self.assertEqual(entry["status"], "P1_REGRESSION")
            self.assertEqual(entry["p1_metrics"], ["cold_start_ms", "typing_ms"])

    def test_hosted_and_xvfb_ct_ceilings_distinct_from_strict_product_budget(self):
        # 61 ms typing: over product (16) and over xvfb-ct (60), but within hosted (75).
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "sw.json"
            path.write_text(
                json.dumps(make_summary(cold_start_ms=measured(452.5), typing_ms=measured(61.0)))
            )
            hosted_report = consume.consume_reports(
                CANDIDATE_SHA, [("github-hosted", "hosted", path)], self.budgets
            )
            self.assertEqual(hosted_report["result"], "PASS")
            self.assertEqual(hosted_report["p1_regressions"], [])
            self.assertEqual(hosted_report["ceiling_failures"], [])
            self.assertEqual(
                hosted_report["reports"][0]["over_product"],
                ["cold_start_ms", "typing_ms"],
            )

            ct_report = consume.consume_reports(
                CANDIDATE_SHA, [("linux-ct", "xvfb-ct", path)], self.budgets
            )
            self.assertEqual(ct_report["result"], "CEILING_FAIL")
            self.assertEqual(ct_report["p1_regressions"], [])
            self.assertEqual(ct_report["ceiling_failures"], ["linux-ct"])
            self.assertEqual(ct_report["reports"][0]["over_ceiling"], ["typing_ms"])

    def test_accepts_judge_report_json_as_well_as_summary_json(self):
        with tempfile.TemporaryDirectory() as tmp:
            judged = judge.judge(make_summary(), self.budgets, ceiling="hosted")
            path = Path(tmp) / "report.json"
            path.write_text(json.dumps(judged))
            result = consume.consume_reports(
                CANDIDATE_SHA, [("linux-gpu", "reference", path)], self.budgets
            )
        self.assertEqual(result["result"], "PASS")

    def test_precedence_reports_all_issues_while_surfacing_p1_first(self):
        with tempfile.TemporaryDirectory() as tmp:
            p1_path = Path(tmp) / "p1.json"
            p1_path.write_text(json.dumps(make_summary(cold_start_ms=measured(350.0))))
            stale_path = Path(tmp) / "stale.json"
            stale_path.write_text(json.dumps(make_summary(OTHER_SHA)))
            missing_path = Path(tmp) / "missing.json"

            result = consume.consume_reports(
                CANDIDATE_SHA,
                [
                    ("linux-gpu", "reference", p1_path),
                    ("github-hosted", "hosted", stale_path),
                    ("macos-m4", "reference", missing_path),
                ],
                self.budgets,
            )
        self.assertEqual(result["result"], "P1_REGRESSION")
        self.assertEqual(result["p1_regressions"], ["linux-gpu"])
        self.assertEqual(result["stale_reports"], ["github-hosted"])
        self.assertEqual(result["unavailable_reports"], ["macos-m4"])


class ReportOnlyCliBehavior(unittest.TestCase):
    def run_cli(self, argv):
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err):
            code = consume.main(argv)
        return code, out.getvalue(), err.getvalue()

    def test_report_only_exits_zero_for_p1_ceiling_stale_and_unavailable(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            p1 = tmp_path / "p1.json"
            p1.write_text(json.dumps(make_summary(typing_ms=measured(22.0))))
            stale = tmp_path / "stale.json"
            stale.write_text(json.dumps(make_summary(OTHER_SHA)))
            ct_fail = tmp_path / "ct_fail.json"
            ct_fail.write_text(json.dumps(make_summary(typing_ms=measured(65.0))))
            missing = tmp_path / "missing.json"
            out_json = tmp_path / "out.json"
            out_md = tmp_path / "out.md"

            cases = [
                (["--candidate-sha", CANDIDATE_SHA], "UNAVAILABLE", 2),
                (["--candidate-sha", CANDIDATE_SHA, "--report", f"linux-gpu:reference={missing}"], "UNAVAILABLE", 2),
                (["--candidate-sha", CANDIDATE_SHA, "--report", f"linux-gpu:reference={stale}"], "STALE", 2),
                (["--candidate-sha", CANDIDATE_SHA, "--report", f"linux-gpu:reference={p1}"], "P1_REGRESSION", 1),
                (["--candidate-sha", CANDIDATE_SHA, "--report", f"linux-ct:xvfb-ct={ct_fail}"], "CEILING_FAIL", 1),
            ]
            for base_args, expected_status, enforce_exit in cases:
                with self.subTest(expected_status=expected_status):
                    code, stdout, _ = self.run_cli(
                        base_args + ["--output-json", str(out_json), "--markdown", str(out_md)]
                    )
                    self.assertEqual(code, 0, f"report-only must never block Stable: {stdout}")
                    data = json.loads(out_json.read_text())
                    self.assertEqual(data["result"], expected_status)
                    self.assertFalse(data["enforced"])
                    self.assertIn("report-only", stdout)
                    self.assertIn(expected_status, stdout)

                    enforced_code, enforced_out, _ = self.run_cli(base_args + ["--enforce"])
                    self.assertEqual(enforced_code, enforce_exit)
                    self.assertIn("enforced", enforced_out)

    def test_pass_exits_zero_in_both_modes(self):
        with tempfile.TemporaryDirectory() as tmp:
            ok = Path(tmp) / "ok.json"
            ok.write_text(json.dumps(make_summary()))
            code_ro, out_ro, _ = self.run_cli(
                ["--candidate-sha", CANDIDATE_SHA, "--report", f"linux-gpu:reference={ok}"]
            )
            code_enf, out_enf, _ = self.run_cli(
                ["--candidate-sha", CANDIDATE_SHA, "--report", f"linux-gpu:reference={ok}", "--enforce"]
            )
            self.assertEqual(code_ro, 0)
            self.assertEqual(code_enf, 0)
            self.assertIn("**PASS** (report-only)", out_ro)
            self.assertIn("**PASS** (enforced)", out_enf)

    def test_shorthand_report_spec_uses_profile_as_label(self):
        with tempfile.TemporaryDirectory() as tmp:
            ok = Path(tmp) / "ok.json"
            ok.write_text(json.dumps(make_summary(cold_start_ms=measured(450.0), typing_ms=measured(35.0))))
            out_json = Path(tmp) / "out.json"
            code, _, _ = self.run_cli(
                ["--candidate-sha", CANDIDATE_SHA, "--report", f"hosted={ok}", "--output-json", str(out_json)]
            )
            self.assertEqual(code, 0)
            data = json.loads(out_json.read_text())
            self.assertEqual(data["result"], "PASS")
            self.assertEqual(data["reports"][0]["label"], "hosted")
            self.assertEqual(data["reports"][0]["profile"], "hosted")


if __name__ == "__main__":
    unittest.main()
