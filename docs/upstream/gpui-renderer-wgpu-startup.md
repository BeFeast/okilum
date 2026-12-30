# Linux renderer startup (#3563)

## Vulkan first

Drop 0001 when the pin includes [gpui#452](https://github.com/zed-industries/gpui/commit/dfc73a4344d8d53cc7517033d57490585b0a0aa2).
The [source](https://github.com/zed-industries/gpui/tree/main/crates/gpui_renderer_wgpu)
and [published crate](https://crates.io/crates/gpui_renderer_wgpu) belong to GPUI.
The backport adds fallback tests and a measurement switch. No upstream work is needed.

A first window or device recovery can skip EGL initialization when Vulkan
settles the adapter choice. A device override uses the original combined
instance. Failure, software, a virtual GPU or an uncertain compositor match
retry with both backends and the original ranking. This can load Vulkan twice.
Existing windows keep sharing the selected instance.

Set `GPUI_WGPU_VULKAN_FIRST=0` for the original combined path.
Run `scripts/ci/gpui-wgpu-vendor-tests.sh` after vendor setup. The fixture
rejects surface creation on each attempt. Check real presentation separately
on a GL machine or with `VK_DRIVER_FILES=/nonexistent`.
