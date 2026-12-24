#!/usr/bin/env bash
# Exact-head regression gate for the source projection / native patch boundary.
# Called by fast.sh (OKILUM_LIVE_PREVIEW_TESTS=1) inside its source, compiler and target.
set -euo pipefail
scripts/vendor-setup.sh --verify
# A renamed filter must fail loudly instead of silently running zero tests.
cargo test --locked -p okilum-shell --features okilum-shell/reader-test-support --test reader reader_editor::live_preview:: -- --list > "$RUNNER_TEMP/live-preview-tests.txt"
for test in large_note_native_typing_ime_undo_and_scroll long_note_native_typing_ime_undo_and_scroll; do
    grep -q "::$test: test$" "$RUNNER_TEMP/live-preview-tests.txt"
done
# Execute independent suites even after an assertion fails, then fail the gate.
# One cold test-binary build should report all regressions, not just the first.
failures=0
run_suite() {
    "$@" || failures=$((failures + 1))
}
run_suite cargo test --locked -p okilum-core --lib source_projection::
run_suite cargo test --locked -p okilum-core --lib source_classifier::
run_suite cargo test --locked -p okilum-core --lib file_editor::
run_suite cargo test --locked -p okilum-shell-text --lib source_presentation::
run_suite cargo test --locked -p okilum-shell --features okilum-shell/reader-test-support --test reader reader_editor::live_preview:: -- --nocapture
run_suite cargo test --locked -p okilum-shell-text --lib input_anchor_tests::
run_suite cargo test --locked -p okilum-shell --lib reader_editor::tables::grid::
# Vendor workspace lock resolution follows vendor-tests.sh: patches add deps.
# Built against the workspace's patched gpui-pre, as vendor-tests.sh does.
source scripts/ci/vendor-gpui.sh
# Root Cargo.lock and gpui core remain unchanged.
# Live Preview renders over the Kit's editor_host since Kit 1.0.0 (#3957).
# #653: a long note parsed in chunks gives the tree of a single parse.
vendor_filters=(text::editor_host::tests:: text::format::markdown::tests::chunked_parse)
if cargo test --manifest-path vendor/gpui-component/Cargo.toml "${VENDOR_GPUI[@]}" -p gpui-base --lib -- --list > "$RUNNER_TEMP/vendor-tests.txt"; then
    for filter in "${vendor_filters[@]}"; do
        if grep -q "^$filter.*: test$" "$RUNNER_TEMP/vendor-tests.txt"; then
            run_suite cargo test --manifest-path vendor/gpui-component/Cargo.toml "${VENDOR_GPUI[@]}" -p gpui-base --lib "$filter"
        else
            printf 'no vendored test matches %s\n' "$filter" >&2
            failures=$((failures + 1))
        fi
    done
else
    failures=$((failures + 1))
fi
printf 'LIVE_PREVIEW_REGRESSION_FAILURES=%s\n' "$failures"
test "$failures" = 0
