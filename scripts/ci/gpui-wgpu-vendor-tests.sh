#!/usr/bin/env bash
# The patched gpui_renderer_wgpu's own tests (#3563). The pipeline and backend
# selection tests use wgpu's no-op backend; the headless_* and atlas tests need
# a Vulkan or OpenGL adapter (lavapipe is enough) and run only with
# GPUI_WGPU_ADAPTER_TESTS=1. The text system tests embed fonts that the
# published crate leaves out, so they get empty files and are not run.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"
python3 scripts/gpui-0.3.0-setup.py --verify --crate gpui_renderer_wgpu --crate gpui
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
# A fixed path, so that a warm target stays warm.
work="$CARGO_TARGET_DIR/gpui-wgpu-vendor-tests"
crate="$work/crates/gpui_renderer_wgpu"
mkdir -p "$crate" "$work/crates/gpui/test_fonts" "$work/assets/fonts/"{lilex,ibm-plex-sans}
touch "$work/crates/gpui/test_fonts/GpuiTestColor.ttf" \
    "$work/assets/fonts/lilex/Lilex-"{Regular,Bold}.ttf \
    "$work/assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf"
cp -RT vendor/gpui_renderer_wgpu-0.3.0 "$crate"
cp Cargo.lock "$crate/Cargo.lock"
skip=(--skip headless_renderer_)
filters=(wgpu_renderer:: wgpu_context::)
if [ "${GPUI_WGPU_ADAPTER_TESTS:-0}" = 1 ]; then
    skip=()
    filters+=(wgpu_atlas::)
fi
unset GPUI_DEVICE_ID GPUI_WGPU_VULKAN_FIRST
cargo test --manifest-path "$crate/Cargo.toml" \
  --config "patch.crates-io.gpui.path='$ROOT/vendor/gpui-0.3.0'" \
  --features test-support --lib -- "${filters[@]}" "${skip[@]}" 2>&1 | tee "$work/tests.log"
for test in \
    failed_vulkan_attempt_falls_back_to_every_backend \
    vulkan_choice_is_final_only_when_gl_cannot_outrank_it; do
    grep -q "$test ... ok" "$work/tests.log"
done
python3 scripts/gpui-0.3.0-setup.py --verify --crate gpui_renderer_wgpu --crate gpui
for setting in GPUI_DEVICE_ID=0x1234 GPUI_WGPU_VULKAN_FIRST=0; do
    env "$setting" cargo test --manifest-path "$crate/Cargo.toml" \
      --config "patch.crates-io.gpui.path='$ROOT/vendor/gpui-0.3.0'" \
      --features test-support --lib failed_vulkan_attempt_falls_back_to_every_backend
done
