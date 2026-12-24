#!/usr/bin/env python3
"""Require the three #2700 Windows recovery tests to fail without the fix and pass on the restored tree."""
from pathlib import Path
import re
import subprocess
import sys

QA = Path("qa/windows-main-recovery-2700")
SHELL_EDITOR = Path("crates/okilum-shell/src/reader_editor.rs")
CORE_EDITOR = Path("crates/okilum-core/src/file_editor.rs")

SHELL_RECOVERY_GUARD = """\
        if let Some(editing) = &mut self.pane.editing {
            if let Err(error) = editing
                .store
                .set_text(editing.input.read(cx).value().to_string())
            {
                self.link_notice = Some(
                    format!("Cannot protect this draft: {error:#}. Copy the draft before closing.")
                        .into(),
                );
                return false;
            }
        }"""

SHELL_RECOVERY_REVERT = """\
        if let Some(editing) = &mut self.pane.editing {
            let _ = editing
                .store
                .set_text(editing.input.read(cx).value().to_string());
        }"""

CORE_PERSIST_GUARD = """\
        let _admission = if self.dirty() || self.draft.pending_input {
            self.persist()?;
            Some(self.authority.operation()?)
        } else {
            None
        };"""

CORE_PERSIST_REVERT = """\
        let _admission = if self.dirty() || self.draft.pending_input {
            Some(self.authority.operation()?)
        } else {
            None
        };"""

# The okilum-shell cases run from its Reader harness, not the library (#4178).
READER = ["--features", "reader-test-support", "--test", "reader"]

# Run okilum-shell before okilum-core so mutating file_editor.rs does not
# invalidate okilum-shell and its intermediate workspace crates.
GROUPS = (
    (
        SHELL_EDITOR,
        SHELL_RECOVERY_GUARD,
        SHELL_RECOVERY_REVERT,
        (
            ("okilum-shell", READER,
             "reader_deleted_note::tests::dont_save_cannot_leave_when_latest_recovery_write_fails"),
            ("okilum-shell", READER,
             "reader_deleted_note::tests::window_mode_switch_keeps_deleted_editor_on_cancel_and_failed_recovery"),
        ),
    ),
    (
        CORE_EDITOR,
        CORE_PERSIST_GUARD,
        CORE_PERSIST_REVERT,
        (
            ("okilum-core", ["--test", "desktop_editor"],
             "windows_editor_changed_parent_keeps_the_latest_queued_draft"),
        ),
    ),
)

ANSI_RE = re.compile(r"\x1b\[[0-9;]*m")


def apply_revert(source_text, anchor, replacement, path):
    count = source_text.count(anchor)
    if count != 1:
        raise ValueError(
            f"negative-control anchor in {path} matched {count} times (expected 1)"
        )
    return source_text.replace(anchor, replacement, 1)


def run(case, label, negative=False):
    package, target, test = case
    result = subprocess.run(
        ["cargo", "test", "--locked", "-p", package, *target, test,
         "--", "--exact", "--nocapture", "--test-threads=1"],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
        encoding="utf-8", errors="replace", check=False,
    )
    (QA / f"{test.rsplit('::', 1)[-1]}-{label}.log").write_text(result.stdout, encoding="utf-8")
    print(result.stdout, flush=True)
    plain = ANSI_RE.sub("", result.stdout)
    assert "running 1 test" in plain, "control did not execute"
    if negative:
        assert "error[E" not in plain, "negative control failed to compile"
        assert result.returncode != 0 and "1 failed" in plain, (
            f"negative control unexpectedly passed: {test}"
        )
    else:
        assert result.returncode == 0 and "1 passed; 0 failed" in plain, (
            f"restored control failed: {test}"
        )


def verify_group(path, anchor, replacement, cases):
    original = path.read_bytes()
    reverted = apply_revert(original.decode("utf-8"), anchor, replacement, path).encode("utf-8")
    try:
        path.write_bytes(reverted)
        for case in cases:
            run(case, "negative", negative=True)
    finally:
        path.write_bytes(original)
    assert path.read_bytes() == original, f"could not restore {path}"
    for case in cases:
        run(case, "restored", negative=False)


def main():
    assert sys.platform == "win32", "Windows main recovery controls require Windows"
    QA.mkdir(parents=True, exist_ok=True)
    for path, anchor, replacement, cases in GROUPS:
        verify_group(path, anchor, replacement, cases)


if __name__ == "__main__":
    main()
