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

## Lazy pipelines and first-frame compilation

0002 removes the need for the Linux helper and its duplicate shaders. Native
renderers create pipelines when bound, except GL where the EGL context lock
makes concurrent compilation unsafe. Browser rendering stays eager too.

On Linux Vulkan, one worker starts once device, format and layouts are known,
before sampler and buffer setup. It tries the five kinds observed in the
[December measurements](https://git.oklabs.uk/BeFeast/okilum/issues/3563),
starting with the most expensive (quads). A draw can build a different kind
concurrently. It waits at most 100 ms for a busy slot before trying the
ordinary synchronous path. That bound covers coordination only. Driver calls
can still block. A slow compile may duplicate work, but only one result wins.

Thread-local wgpu error scopes guard speculative creation. The worker keeps
its shader modules private until success. On failure the slot stays empty.
A dropped set has no worker to join. Only a current compile owns a strong
reference, and the worker stops between kinds on first present or teardown.
An alpha change replaces the slots and reuses parsed shaders. Device recovery
replaces the core. Unused kinds stay cold, so first use can still cost time.

- `GPUI_WGPU_FIRST_FRAME=0` leaves only demand-driven creation.
- `GPUI_WGPU_LAZY_PIPELINES=0` restores eager creation and disables the worker.
- Compare against the parent binary for the old helper. It is absent here.

On upgrade, recheck the draw sites and pipeline sharing against
[gpui#964](https://github.com/zed-industries/gpui/pull/964), then rerun the
vendor tests. Lazy slots could apply to a shared set. Propose them separately
after hardware measurements and approval. The prediction list needs evidence
across applications before proposing it upstream.
