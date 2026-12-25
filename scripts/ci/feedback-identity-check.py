#!/usr/bin/env python3
"""Execute native Feedback inventory and a real missing-private-field control."""
from pathlib import Path
import subprocess
import sys

# Windows hosted Python otherwise encodes assertion diagnostics as cp1252.
sys.stdout.reconfigure(encoding="utf-8", errors="replace")

QA = Path("qa/feedback-identity-2683")
SHELL = ["cargo", "test", "--locked", "-p", "okilum-shell", "--features", "reader-test-support"]
# Both Feedback suites run from the Reader integration harness (#4016).
HARNESS = [*SHELL, "--test", "reader"]
RECOVERY = HARNESS
UI = "reader_feedback::ui_tests::"
# The Feedback payload model lives below the app crate (epic #3241).
MODEL = ["cargo", "test", "--locked", "-p", "okilum-shell-feedback", "--lib"]
REGRESSION = "model::tests::feedback2683_identity_uses_private_parts_and_is_omitted_when_name_is_empty"
FAST_REPORTING = "reader_feedback::ui_tests::feedback2749_"


def run(label, *args, base):
    result = subprocess.run([*base, *args], text=True, encoding="utf-8", errors="replace",
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False)
    (QA / f"{label}.log").write_text(result.stdout, encoding="utf-8")
    print(result.stdout, flush=True)
    return result


def fast_reporting_controls():
    path = Path("crates/okilum-shell-platform/src/reader_feedback.rs")
    original = path.read_bytes()
    description = original.index(b'            .child(\n                div()\n                    .debug_selector(|| "feedback-description"')
    reporter = original.index(b'            .child(div().debug_selector(|| "feedback-reporter"')
    metadata = original.index(b'            .child(\n                div()\n                    .debug_selector(|| "feedback-metadata"', reporter)
    name_first = original[:description] + original[reporter:metadata] + original[description:reporter] + original[metadata:]
    keyboard = b"if action.secondary || action.shift {"
    composition = b"if this.text.read(cx).ime_settling(cx) {"
    assert original.count(keyboard) == original.count(composition) == 1
    cases = [
        ("name-first", "description_precedes_name_and_keeps_initial_focus", name_first, "description precedes name"),
        ("reversed-keys", "description_keys_send_once_and_name_enter_does_not_send",
         original.replace(keyboard, b"if !action.secondary || action.shift {"), "newline must not send"),
        ("unguarded-ime", "composition_settle_and_busy_guards",
         original.replace(composition, b"if false {"), "composition cannot send"),
    ]
    try:
        for label, test, mutated, assertion in cases:
            path.write_bytes(mutated)
            negative = run("fast-report-" + label, FAST_REPORTING + test,
                           "--", "--exact", "--nocapture", "--test-threads=1", base=HARNESS)
            assert negative.returncode != 0 and "running 1 test" in negative.stdout
            assert "0 passed; 1 failed" in negative.stdout and assertion in negative.stdout, label
    finally:
        path.write_bytes(original)
    restored = run("fast-report-restored", FAST_REPORTING, "--", "--nocapture", "--test-threads=1",
                   base=HARNESS)
    assert restored.returncode == 0 and "3 passed; 0 failed" in restored.stdout


def missing_field_control():
    path = Path("crates/oklabs-feedback-client/wire/src/lib.rs")
    original = path.read_bytes()
    field = b'fields.push(Field::Text("install_id", id.to_string()));'
    assert original.count(field) == 1
    try:
        path.write_bytes(original.replace(field, b"let _ = id;"))
        negative = run("missing-field-negative", REGRESSION, "--", "--exact", "--nocapture", "--test-threads=1",
                       base=MODEL)
        assert negative.returncode != 0 and "running 1 test" in negative.stdout and "0 passed; 1 failed" in negative.stdout
        assert "install_id" in negative.stdout, "missing-field assertion did not fire"
    finally:
        path.write_bytes(original)
    restored = run("restored", REGRESSION, "--", "--exact", "--nocapture", "--test-threads=1", base=MODEL)
    assert restored.returncode == 0 and "1 passed; 0 failed" in restored.stdout


def main():
    QA.mkdir(parents=True, exist_ok=True)
    model = run("model-inventory", "model::", "--", "--list", base=MODEL)
    assert model.returncode == 0 and f"{REGRESSION}: test" in model.stdout.splitlines()
    listed = run("inventory", UI, "--", "--list", base=HARNESS)
    assert listed.returncode == 0
    assert "reader_feedback::ui_tests::feedback2683_mounted_reporter_persists_privately_and_clears_without_changing_install: test" in listed.stdout.splitlines()
    assert sum(line.startswith(FAST_REPORTING) and line.endswith(": test") for line in listed.stdout.splitlines()) == 3
    complete = run("complete", UI, "--", "--nocapture", "--test-threads=1", base=HARNESS)
    assert complete.returncode == 0 and "0 failed" in complete.stdout
    recovery = run("recovery-complete", "reader_feedback::recovery_mounted_tests::", "--",
                   "--nocapture", "--test-threads=1", base=RECOVERY)
    assert recovery.returncode == 0 and "0 failed" in recovery.stdout
    expected = 7 if sys.platform.startswith("linux") else 6  # Drawn close button is Linux-only.
    assert f"{expected} passed; 0 failed" in recovery.stdout
    complete = run("model-complete", "--", "--nocapture", "--test-threads=1", base=MODEL)
    assert complete.returncode == 0 and "0 failed" in complete.stdout
    missing_field_control()
    fast_reporting_controls()


if __name__ == "__main__":
    main()
