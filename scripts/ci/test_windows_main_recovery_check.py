"""The Windows main recovery check must verify all three exact controls without overlaying stale git history."""
import importlib.util
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch


spec = importlib.util.spec_from_file_location(
    "windows_main_recovery", Path(__file__).with_name("windows-main-recovery-check.py"))
check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)


class WindowsMainRecoveryCheckTests(unittest.TestCase):
    def test_runs_all_three_exact_recovery_cases_without_git_overlay(self):
        with tempfile.TemporaryDirectory() as tmp:
            qa_dir = Path(tmp) / "qa"
            ok = subprocess.CompletedProcess(
                [], 0, "running 1 test\ntest result: ok. 1 passed; 0 failed\n")
            with patch.object(check.sys, "platform", "win32"), \
                    patch.object(check, "QA", qa_dir), \
                    patch.object(check.subprocess, "run", return_value=ok) as run, \
                    patch.object(check.subprocess, "check_output") as check_output:
                check.main()
            self.assertEqual(check_output.call_count, 0)
            self.assertEqual(run.call_count, 3)
            for call in run.call_args_list:
                cmd = call.args[0]
                self.assertEqual(cmd[:3], ["cargo", "test", "--locked"])
                self.assertIn("--exact", cmd)
                self.assertIn("--test-threads=1", cmd)
            logs = sorted(p.name for p in qa_dir.iterdir())
            self.assertEqual(len(logs), 3)

    def test_fails_when_control_does_not_execute(self):
        with tempfile.TemporaryDirectory() as tmp:
            qa_dir = Path(tmp) / "qa"
            empty = subprocess.CompletedProcess([], 0, "running 0 tests\n")
            with patch.object(check.sys, "platform", "win32"), \
                    patch.object(check, "QA", qa_dir), \
                    patch.object(check.subprocess, "run", return_value=empty):
                with self.assertRaisesRegex(AssertionError, "control did not execute"):
                    check.main()

    def test_fails_when_control_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            qa_dir = Path(tmp) / "qa"
            failed = subprocess.CompletedProcess(
                [], 101, "running 1 test\ntest result: FAILED. 0 passed; 1 failed\n")
            with patch.object(check.sys, "platform", "win32"), \
                    patch.object(check, "QA", qa_dir), \
                    patch.object(check.subprocess, "run", return_value=failed):
                with self.assertRaises(AssertionError):
                    check.main()

    def test_requires_windows(self):
        with patch.object(check.sys, "platform", "linux"):
            with self.assertRaisesRegex(AssertionError, "require Windows"):
                check.main()
