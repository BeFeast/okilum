#!/usr/bin/env bash
# The complete okilum-shell-platform suite on a hosted Mac (#4336), with the
# pinned PDFium staged for the PDF test. No filter and no skip.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/../.."
[ "$(uname -s)" = Darwin ] || { echo "macos-platform-suite: macOS only" >&2; exit 2; }
work="${RUNNER_TEMP:?}/macos-platform-suite"
mkdir -p "$work"

bash scripts/vendor-setup.sh
bash scripts/vendor-setup.sh --verify
archive="$work/Sparkle-2.10.0.tar.xz"
python3 scripts/updater/sparkle.py fetch "$archive"
python3 scripts/updater/sparkle.py prepare --archive "$archive" --destination vendor/sparkle
export DYLD_FRAMEWORK_PATH="$PWD/vendor/sparkle"
python3 scripts/pdfium-setup.py mac-arm64 "$work/pdfium" "$work/pdfium/licenses"
export OKILUM_PDFIUM_TEST_LIBRARY="$work/pdfium/libpdfium.dylib"

cargo test --locked -p okilum-shell-platform --lib -- --test-threads=1 2>&1 | tee "$work/suite.log"

# A green run must have executed the whole suite, native tests included.
grep -Eq '^test result: ok\. [1-9][0-9]* passed; 0 failed; .* 0 filtered out' "$work/suite.log" \
    || { echo "macos-platform-suite: the complete suite did not run" >&2; exit 1; }
for test in platform::shaped_line_cache::tests::edit2803_incremental_ascii_geometry_matches_the_real_platform_shaper \
            open_in::icons::macos::tests::a_system_bundle_has_an_icon_and_a_plain_file_falls_back \
            pdf_engine::tests::re_exports_core_engine_and_renders_fixture; do
    grep -Eq "^test $test \.\.\. ok" "$work/suite.log" \
        || { echo "macos-platform-suite: $test did not run" >&2; exit 1; }
done
