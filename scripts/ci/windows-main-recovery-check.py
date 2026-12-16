#!/usr/bin/env python3
"""Require the three Windows main recovery regressions (#2700) to execute and pass."""
from pathlib import Path
import subprocess
import sys

QA = Path("qa/windows-main-recovery-2700")
CASES = (
    ("okilum-core", ["--test", "desktop_editor"],
     "windows_editor_changed_parent_keeps_the_latest_queued_draft"),
    ("okilum-shell", ["--lib"],
     "reader_deleted_note::tests::dont_save_cannot_leave_when_latest_recovery_write_fails"),
    ("okilum-shell", ["--lib"],
     "reader_deleted_note::tests::window_mode_switch_keeps_deleted_editor_on_cancel_and_failed_recovery"),
)


def run(case):
    package, target, test = case
    result = subprocess.run(
        ["cargo", "test", "--locked", "-p", package, *target, test,
         "--", "--exact", "--nocapture", "--test-threads=1"],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
        encoding="utf-8", errors="replace", check=False,
    )
    (QA / f"{test.rsplit('::', 1)[-1]}.log").write_text(result.stdout, encoding="utf-8")
    print(result.stdout, flush=True)
    assert "running 1 test" in result.stdout, "control did not execute"
    assert result.returncode == 0 and "1 passed; 0 failed" in result.stdout


def main():
    assert sys.platform == "win32", "Windows main recovery controls require Windows"
    QA.mkdir(parents=True, exist_ok=True)
    for case in CASES:
        run(case)


if __name__ == "__main__":
    main()
