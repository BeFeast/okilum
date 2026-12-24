#!/usr/bin/env python3
"""Real native selection/batch inventory with a compiled click-dispatch control."""
from pathlib import Path
import re
import subprocess

QA = Path("qa/tree-batch-2681")
BASE = ["cargo", "test", "--locked"]
SHELL = ["-p", "okilum-shell", "--features", "reader-test-support"]
# The #2681 suite after the shell split (#3241): Reader tests in the app's
# unit harness and the reader_batch harness, batch preflight in
# okilum-shell-text and the selection model in okilum-shell-kit.
TARGETS = {
    "shell-lib": [*SHELL, "--lib"],
    "shell-reader-batch": [*SHELL, "--test", "reader"],
    "text-lib": ["-p", "okilum-shell-text", "--lib"],
    "kit-lib": ["-p", "okilum-shell-kit", "--lib"],
}
REGRESSION = "reader_batch::tests::issue2681_mounted_modified_clicks_select_without_opening_and_show_batch_actions"
REGRESSION_TARGET = TARGETS["shell-reader-batch"]
RETAINED = "reader_move::tests::native_preview_cancel_move_and_recovery_guard"
RETAINED_TARGET = TARGETS["shell-reader-batch"]


def run(label, *args):
    result = subprocess.run([*BASE, *args], text=True, encoding="utf-8", errors="replace",
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False)
    (QA / f"{label}.log").write_text(result.stdout, encoding="utf-8")
    print(result.stdout, flush=True)
    return result


def main():
    QA.mkdir(parents=True, exist_ok=True)
    every = []
    for label, target in TARGETS.items():
        listed = run(f"inventory-{label}", *target, "issue2681_", "--", "--list")
        assert listed.returncode == 0
        cases = [line.removesuffix(": test") for line in listed.stdout.splitlines() if line.endswith(": test")]
        assert cases, f"{label}: no #2681 case listed"
        complete = run(f"complete-{label}", *target, "issue2681_", "--", "--nocapture", "--test-threads=1")
        assert complete.returncode == 0 and "0 failed" in complete.stdout
        verdict = re.search(r"test result: ok\. (\d+) passed; 0 failed; 0 ignored;", complete.stdout)
        assert verdict and int(verdict[1]) == len(cases), f"{label}: every inventoried case must pass without ignores"
        for case in cases:
            # --nocapture diagnostics may separate a test's name from its final ok.
            assert f"test {case} ..." in complete.stdout, f"case did not execute: {case}"
        every += cases
    assert len(every) >= 4 and REGRESSION in every, "require the complete new inventory"
    source = Path("crates/okilum-shell/src/reader_sidebar_view.rs")
    original = source.read_bytes()
    condition = b"if *control_or_platform || *shift {"
    assert original.count(condition) == 1
    try:
        source.write_bytes(original.replace(condition, b"if false && (*control_or_platform || *shift) {", 1))
        negative = run("single-selection-negative", *REGRESSION_TARGET, REGRESSION, "--", "--exact", "--nocapture", "--test-threads=1")
        assert negative.returncode != 0 and "running 1 test" in negative.stdout and "0 passed; 1 failed" in negative.stdout
    finally:
        source.write_bytes(original)
    restored = run("restored", *REGRESSION_TARGET, REGRESSION, "--", "--exact", "--nocapture", "--test-threads=1")
    assert restored.returncode == 0 and "1 passed; 0 failed" in restored.stdout
    retained = run("retained-single-item", *RETAINED_TARGET, RETAINED, "--", "--exact", "--nocapture", "--test-threads=1")
    assert retained.returncode == 0 and "1 passed; 0 failed" in retained.stdout
    assert source.read_bytes() == original


if __name__ == "__main__":
    main()
