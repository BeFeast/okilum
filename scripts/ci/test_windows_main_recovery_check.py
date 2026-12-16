"""The Windows main recovery check must prove negative failure without the fix and pass on the restored tree."""
import importlib.util
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch


REPO_ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location(
    "windows_main_recovery", Path(__file__).with_name("windows-main-recovery-check.py"))
check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)


def make_fixture_groups(tmp_path):
    shell_file = tmp_path / "reader_editor.rs"
    core_file = tmp_path / "file_editor.rs"
    shell_original = f"fn release_deleted_editor() {{\n{check.SHELL_RECOVERY_GUARD}\n}}\n"
    core_original = f"fn save_before_exchange() {{\n{check.CORE_PERSIST_GUARD}\n}}\n"
    shell_file.write_text(shell_original, encoding="utf-8")
    core_file.write_text(core_original, encoding="utf-8")
    groups = (
        (shell_file, check.SHELL_RECOVERY_GUARD, check.SHELL_RECOVERY_REVERT, check.GROUPS[0][3]),
        (core_file, check.CORE_PERSIST_GUARD, check.CORE_PERSIST_REVERT, check.GROUPS[1][3]),
    )
    return groups, {shell_file: shell_original.encode("utf-8"), core_file: core_original.encode("utf-8")}


class WindowsMainRecoveryCheckTests(unittest.TestCase):
    def test_anchors_match_current_sources_uniquely(self):
        for rel_path, anchor, replacement, _cases in check.GROUPS:
            source = (REPO_ROOT / rel_path).read_text(encoding="utf-8")
            reverted = check.apply_revert(source, anchor, replacement, rel_path)
            self.assertNotEqual(reverted, source)
            self.assertIn(replacement, reverted)
            self.assertNotIn(anchor, reverted)

    def test_runs_negative_and_restored_controls_and_restores_sources(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            qa_dir = tmp_path / "qa"
            groups, originals = make_fixture_groups(tmp_path)
            shell_file, core_file = groups[0][0], groups[1][0]
            observed = []

            def fake_run(cmd, **_kwargs):
                pkg = cmd[cmd.index("-p") + 1]
                src = shell_file if pkg == "okilum-shell" else core_file
                is_reverted = src.read_bytes() != originals[src]
                observed.append((pkg, is_reverted))
                if is_reverted:
                    return subprocess.CompletedProcess(
                        cmd, 101, "running 1 test\ntest result: FAILED. 0 passed; 1 failed\n")
                return subprocess.CompletedProcess(
                    cmd, 0, "running 1 test\ntest result: ok. 1 passed; 0 failed\n")

            with patch.object(check.sys, "platform", "win32"), \
                    patch.object(check, "QA", qa_dir), \
                    patch.object(check, "GROUPS", groups), \
                    patch.object(check.subprocess, "run", side_effect=fake_run) as run, \
                    patch.object(check.subprocess, "check_output") as check_output:
                check.main()

            self.assertEqual(check_output.call_count, 0)
            self.assertEqual(run.call_count, 6)
            self.assertEqual(
                observed,
                [
                    ("okilum-shell", True),
                    ("okilum-shell", True),
                    ("okilum-shell", False),
                    ("okilum-shell", False),
                    ("okilum-core", True),
                    ("okilum-core", False),
                ],
            )
            for call in run.call_args_list:
                cmd = call.args[0]
                self.assertEqual(cmd[:3], ["cargo", "test", "--locked"])
                self.assertIn("--exact", cmd)
                self.assertIn("--test-threads=1", cmd)
            for path, content in originals.items():
                self.assertEqual(path.read_bytes(), content)
            logs = sorted(p.name for p in qa_dir.iterdir())
            self.assertEqual(len(logs), 6)
            self.assertEqual(sum(name.endswith("-negative.log") for name in logs), 3)
            self.assertEqual(sum(name.endswith("-restored.log") for name in logs), 3)

    def test_fails_and_restores_when_negative_control_unexpectedly_passes(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            qa_dir = tmp_path / "qa"
            groups, originals = make_fixture_groups(tmp_path)
            ok = subprocess.CompletedProcess(
                [], 0, "running 1 test\ntest result: ok. 1 passed; 0 failed\n")
            with patch.object(check.sys, "platform", "win32"), \
                    patch.object(check, "QA", qa_dir), \
                    patch.object(check, "GROUPS", groups), \
                    patch.object(check.subprocess, "run", return_value=ok):
                with self.assertRaisesRegex(AssertionError, "negative control unexpectedly passed"):
                    check.main()
            for path, content in originals.items():
                self.assertEqual(path.read_bytes(), content)

    def test_fails_and_restores_when_negative_control_does_not_execute(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            qa_dir = tmp_path / "qa"
            groups, originals = make_fixture_groups(tmp_path)
            empty = subprocess.CompletedProcess([], 101, "error[E0425]: cannot find value\n")
            with patch.object(check.sys, "platform", "win32"), \
                    patch.object(check, "QA", qa_dir), \
                    patch.object(check, "GROUPS", groups), \
                    patch.object(check.subprocess, "run", return_value=empty):
                with self.assertRaisesRegex(AssertionError, "control did not execute"):
                    check.main()
            for path, content in originals.items():
                self.assertEqual(path.read_bytes(), content)

    def test_fails_when_restored_control_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            qa_dir = tmp_path / "qa"
            groups, originals = make_fixture_groups(tmp_path)
            failed = subprocess.CompletedProcess(
                [], 101, "running 1 test\ntest result: FAILED. 0 passed; 1 failed\n")
            with patch.object(check.sys, "platform", "win32"), \
                    patch.object(check, "QA", qa_dir), \
                    patch.object(check, "GROUPS", groups), \
                    patch.object(check.subprocess, "run", return_value=failed):
                with self.assertRaisesRegex(AssertionError, "restored control failed"):
                    check.main()
            for path, content in originals.items():
                self.assertEqual(path.read_bytes(), content)

    def test_fails_when_anchor_is_missing_or_duplicated(self):
        with self.assertRaisesRegex(ValueError, "matched 0 times"):
            check.apply_revert("nothing here", "needle", "rep", Path("a.rs"))
        with self.assertRaisesRegex(ValueError, "matched 2 times"):
            check.apply_revert("needle\nneedle\n", "needle", "rep", Path("a.rs"))

    def test_requires_windows(self):
        with patch.object(check.sys, "platform", "linux"):
            with self.assertRaisesRegex(AssertionError, "require Windows"):
                check.main()
