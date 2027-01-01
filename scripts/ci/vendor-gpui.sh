# Sourced by scripts that build vendor/gpui-component's own tests (#653).
# Okilum ships patched GPUI 0.3.0 crates (Cargo.toml [patch.crates-io], #3938)
# whose API the vendor patch stack uses. vendor/gpui-component/Cargo.lock
# already pins GPUI 0.3.0, so Cargo only needs the path patches and a clean
# restore of the pinned vendor lock on exit (vendor-setup.sh --verify).
# Use as: cargo ... --manifest-path vendor/gpui-component/Cargo.toml "${VENDOR_GPUI[@]}"
# The vendor workspace also needs the Reader parser selected by our root.
VENDOR_GPUI=(--config "patch.crates-io.markdown.path='$PWD/vendor/markdown-1.0.0'")
for crate in gpui gpui_platform_linux gpui_platform_macos gpui_platform_apple gpui_platform_windows gpui_renderer_d3d11 gpui_renderer_wgpu; do
    VENDOR_GPUI+=(--config "patch.crates-io.$crate.path='$PWD/vendor/$crate-0.3.0'")
done
vendor_lock_backup=$(mktemp)
cp vendor/gpui-component/Cargo.lock "$vendor_lock_backup"
trap 'cp "$vendor_lock_backup" vendor/gpui-component/Cargo.lock; rm -f "$vendor_lock_backup"' EXIT
cargo tree --quiet --manifest-path vendor/gpui-component/Cargo.toml "${VENDOR_GPUI[@]}" \
    -p gpui-base -i gpui --depth 0 | grep -q "vendor/gpui-0.3.0" \
    || { echo "vendor tests: patched gpui not selected" >&2; exit 1; }
