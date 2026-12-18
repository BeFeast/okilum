#!/usr/bin/env bash
# Cross-compile a portable read-only diagnostic. Never publish to an update feed.
set -euo pipefail
cd "$(dirname "$0")/.."
output=${1:-target/windows-dist}
mkdir -p "$output"
output=$(realpath "$output")
export OKILUM_SOURCE_COMMIT
OKILUM_SOURCE_COMMIT=$(git rev-parse HEAD)
export OKILUM_BUILD_VERSION="${OKILUM_BUILD_VERSION:-${OKILUM_SOURCE_COMMIT:0:8}}"
export OKILUM_RELEASE_VERSION="${OKILUM_RELEASE_VERSION:-0.1.0-windows-diagnostic-${OKILUM_SOURCE_COMMIT:0:8}}"
export OKILUM_WINDOWS_ICON="$output/okilum.ico"
python3 scripts/windows-icon.py crates/okilum-shell/assets/brand/app-icon-light.svg "$OKILUM_WINDOWS_ICON"
scripts/vendor-setup.sh --verify
# GPUI writes empty shader placeholders when cross-building without real bytecode.
export GPUI_SHADERS_DIR="${GPUI_SHADERS_DIR:?Set GPUI_SHADERS_DIR to the native fxc output}"
GPUI_SHADERS_DIR=$(realpath "$GPUI_SHADERS_DIR")
python3 scripts/ci/windows-shaders.py verify "$GPUI_SHADERS_DIR" \
    vendor/gpui_renderer_d3d11-0.3.0/src/shaders.hlsl
# Disable defaults in both shell and core: Windows never compiles managed writes.
export RUSTFLAGS="-C target-feature=+crt-static"
source scripts/ci/release-cache.sh
export RC_x86_64_pc_windows_msvc="$PWD/scripts/windows-rc.py"
# cc-rs checks the literal target key before the underscored key cargo-xwin
# overwrites. Only this Windows cross-build uses the per-file libwebp adapter.
windows_cc="CC_x86_64-pc-windows-msvc=$PWD/scripts/windows-clang-cl.py"
env "$windows_cc" cargo xwin build --locked --target x86_64-pc-windows-msvc \
    --profile windows-diagnostic -p okilum-shell --bin okilum --bin okilum-cli --no-default-features
cp "${CARGO_TARGET_DIR:-target}/x86_64-pc-windows-msvc/windows-diagnostic/okilum.exe" "$output/okilum.exe"
mkdir -p "$output/cli"
cp "${CARGO_TARGET_DIR:-target}/x86_64-pc-windows-msvc/windows-diagnostic/okilum-cli.exe" "$output/cli/okilum.exe"
# The sync supervisor (#1013) ships in the package; the Enable flow stages it outside
# `current`. Same profile and flags as the shell, so shared dependencies are reused.
env "$windows_cc" cargo xwin build --locked --target x86_64-pc-windows-msvc \
    --profile windows-diagnostic -p okilum-sync-supervisor
cp "${CARGO_TARGET_DIR:-target}/x86_64-pc-windows-msvc/windows-diagnostic/okilum-sync-supervisor.exe" "$output/okilum-sync-supervisor.exe"
python3 scripts/windows/pe.py gui "$output/okilum-sync-supervisor.exe"
python3 scripts/syncthing/windows_bundle.py stage --payload "$output"
python3 scripts/third-party-notices.py --stage "$output"
python3 scripts/pdfium-setup.py win-x64 "$output" "$output/licenses/PDFium"
cp docs/windows-diagnostic.md "$output/README.md"
cargo metadata --locked --format-version 1 > "$output/metadata.json"
python3 scripts/ci/stage-windows-shaders.py "$output"
# Built again after signing on the signer runner (#1104), so it is one script.
python3 scripts/windows/portable-zip.py "$output" "$OKILUM_RELEASE_VERSION"

release_cache_stats
