# Defer macOS platform-init waits at cold launch (gpui-pre-macos / gpui-pre-apple 0.3.3) — PROPOSAL (needs Oleg OK)

Status: **Proposal only — not wired into the build.** Requires Oleg's approval per
`AGENTS.md` («Vendored `gpui-kit`»). Prepared un-wired patches live at:

- `scripts/patches/gpui-pre-macos/0004-defer-startup-platform-init.diff`
- `scripts/patches/gpui-pre-apple/0002-background-metal-device-creation.diff`

## Problem (measured on Apple Silicon M4)

In cold-launch traces (`after3/launch-1..5.jsonl`) and Instruments Time Profiler
(`after2/xctrace/prewindow-summary.txt`), `platform_application` takes
**118–151 ms (median 137 ms)** and the gap between `platform_application` and
`app_run_callback` takes **51–88 ms (median 69 ms)** — ~206 ms before Okilum's
`app.run` callback even executes. Four GPUI/AppKit platform-init operations
account for a large share of that main-thread stall:

| wait | where today | measured M4 cost | proposed change | expected saving |
|---|---|---|---|---|
| `TISCopyCurrentKeyboardLayoutInputSource` (called **twice**: `MacPlatform::new` + `App::new_app`) | `gpui-pre-macos/src/platform.rs`, `src/keyboard.rs` | 5+ on-CPU ms + ~28 ms off-CPU XPC wait (~33 ms wall) | Make `MacKeyboardLayout` and `MacKeyboardMapper` lazy (`Rc<OnceCell<...>>`, main-thread-only) and share one cached instance across `MacPlatform` and `App` | **~30–35 ms** |
| `MacPlatform::on_system_wake` → `[GPUIApplication sharedApplication]` + `did_finish_launching` → `[NSWorkspace sharedWorkspace]` XPC | `gpui-pre-macos/src/platform.rs` | 9 on-CPU ms + ~17 ms off-CPU wait in `on_system_wake`; `NSWorkspace` XPC before `finish_launching` | Track `delegate_installed` in `MacPlatformState` (avoid premature `sharedApplication` before `run()`), and defer `register_system_wake_observer` via `DispatchQueue::main().exec_async_f` until after `finish_launching` returns | **~15–25 ms** |
| `MetalRenderer::create_device` (`MTLCopyAllDevices`) synchronous in `prepare_pipelines()` and repeated in `MetalRenderer::new()` | `gpui-pre-apple/src/metal_renderer.rs` | 7 on-CPU ms + XPC wait (~10–15 ms wall) in `MacPlatform::new`, plus second call in first `open_window` | Move `create_device()` inside the `gpui-metal-pipelines` background thread started by `prepare_pipelines()`, cache in `SharedDevice`, and reuse in `MetalRenderer::new()` | **~10–18 ms** |
| `Pasteboard::general()` / `find()` eager in `MacPlatform::new`; `MacPlatform::os_version()` called per menu item | `gpui-pre-macos/src/platform.rs` | ~2–5 ms pasteboard IPC + repeated `NSProcessInfo` calls during `create_menu_bar` | Lazy `Option<Pasteboard>` initialized on first clipboard access; cache `os_version()` in `OnceLock<Version>` | **~2–5 ms** |
| AppKit `-[NSApplication finishLaunching]` → `_customizeMainMenu` / `_addTextInputMenuItems:` / `+[NSWritingToolsCoordinator isWritingToolsAvailable]` | AppKit internal (before `applicationDidFinishLaunching:`) | ~8–12 ms on-CPU | **No GPUI core patch proposed** (see below) | 0 ms in GPUI; app-side menu deferral already removes the second pass (`_agent_pushMenuBarItems`) |

Total expected main-thread saving before the first window: **~57–83 ms**.

## Exact changes

### 1. `scripts/patches/gpui-pre-macos/0004-defer-startup-platform-init.diff`

1. **Lazy keyboard layout & mapper (`src/keyboard.rs`, `src/platform.rs`)**:
   - `MacKeyboardLayout` wraps `Rc<OnceCell<MacKeyboardLayoutInfo>>` (`Clone`).
     `MacKeyboardLayout::lazy()` performs no Carbon/TIS call; `id()` / `name()`
     initialize it on first use on the main thread (preserving Apple's
     main-thread requirement for `TISCopyCurrentKeyboardLayoutInputSource`).
   - `MacKeyboardMapper` holds a clone of that `MacKeyboardLayout` plus
     `OnceCell<Option<HashMap<char, char>>>`. `map_key_equivalent(..., false)`
     (used by `KeyBinding::new`) never queries TIS; `map_key_equivalent(..., true)`
     and `get_key_equivalents()` resolve on first use.
   - `MacPlatformState` stores both `keyboard_layout` and `keyboard_mapper`, so
     `MacPlatform::keyboard_layout()` clones the shared lazy handle instead of
     issuing a second `TISCopyCurrentKeyboardLayoutInputSource` in `App::new_app`.
   - `on_keyboard_layout_change` swaps in fresh lazy instances so layout
     switches still refresh accurately with at most one TIS query.
2. **Deferred system-wake observer (`src/platform.rs`)**:
   - `MacPlatformState` tracks `delegate_installed: bool`, set in `MacPlatform::run`
     after `app.setDelegate_(app_delegate)`.
   - `MacPlatform::on_system_wake` skips `[APP_CLASS sharedApplication]` while
     `!state.delegate_installed` (before `run()`, `delegate` was always `nil`,
     so the `sharedApplication` call in `App::new_app` did wasted work).
   - `did_finish_launching` invokes `finish_launching()` first, then defers
     `register_system_wake_observer(observer)` onto `DispatchQueue::main()` via
     `exec_async_f` (retaining `observer` until the deferred registration
     finishes and releases it). System wake cannot occur during the cold-launch
     callback.
   - **Okilum integration note**: `crates/okilum-shell/src/folder_service/bridge.m`
     currently calls `[NSApp setServicesProvider:provider]` before `app.run()`,
     which relied on `on_system_wake` having already called `sharedApplication`.
     When wiring this patch in, either call `[NSApplication sharedApplication]`
     or move `folder_service::install` into `app.run` (or `will_finish_launching`).
3. **Lazy pasteboards and cached OS version (`src/platform.rs`)**:
   - `general_pasteboard` and `find_pasteboard` become `Option<Pasteboard>`,
     initialized on first read/write.
   - `MacPlatform::os_version()` caches `NSProcessInfo::operatingSystemVersion`
     in a `OnceLock<Version>`.

### 2. `scripts/patches/gpui-pre-apple/0002-background-metal-device-creation.diff`

- Extends `0001-shared-background-metal-pipelines.diff` in `src/metal_renderer.rs`:
  - Adds a process-wide `SharedDevice` (`Mutex<Option<metal::Device>>` +
    `Condvar`) initialized inside the `gpui-metal-pipelines` background thread
    that `prepare_pipelines()` spawns from `MacPlatform::new`.
  - `prepare_pipelines()` spawns the thread immediately without calling
    `MetalRenderer::create_device()` (`MTLCopyAllDevices`) on the main thread.
  - `MetalRenderer::new()` obtains its device from `shared_device()` (reusing
    the already-enumerated device from the background thread, or waiting if
    still in flight) instead of calling `MTLCopyAllDevices` a second time when
    opening the first window.

### 3. Why `_customizeMainMenu` / `_addTextInputMenuItems:` is not patched in GPUI

Instruments shows ~8–12 ms inside AppKit's private
`-[NSApplication finishLaunching]` → `_customizeMainMenu` →
`_addTextInputMenuItems:` → `+[NSWritingToolsCoordinator isWritingToolsAvailable]`.
This runs inside AppKit before `applicationDidFinishLaunching:` and before GPUI
sets any menu. Suppressing it would require either undocumented `NSUserDefaults`
keys that remove system Edit menu items (Dictation, Emoji & Symbols, Writing
Tools) or private selector swizzling, neither of which is safe or upstreamable.
Deferring `cx.set_menus(...)` on the app side (implemented separately on
`perf/launch-preinit`) already avoids the second menu-bar sync pass
(`_agent_pushMenuBarItems`) before the first window appears.

## Upkeep cost & alternatives

- **Upkeep cost**: Low. All changes are self-contained inside
  `gpui_macos/src/{keyboard.rs,platform.rs}` and
  `gpui_apple/src/metal_renderer.rs` (three files that Okilum already patches
  for #2825 and #1615). No GPUI trait signatures change (`Platform`,
  `PlatformKeyboardLayout`, `PlatformKeyboardMapper` stay identical). On a
  `gpui-pre*` upgrade, rebasing ~120 lines across those three files takes
  minutes and is guarded by the existing checksum-pinned `gpui-pre-apple-setup.py`
  verifier and macOS vendor unit tests (`scripts/ci/gpui-macos-vendor-tests.sh`).
- **Alternatives considered**:
  - App-side changes alone (already implemented on `perf/launch-preinit`) cut
    ~75–90 ms from Okilum's own startup path, but cannot touch the ~206 ms spent
    inside `MacPlatform::new` + `App::new_app` + `NSApplication finishLaunching`.
  - Calling `TISCopyCurrentKeyboardLayoutInputSource` on a background thread is
    unsafe (Apple's HIToolbox/TSM asserts main-thread affinity on macOS).
    Main-thread lazy initialization is safe and removes it from startup entirely.

## Upstream plan

- **Code owner**: [zed-industries/zed](https://github.com/zed-industries/zed)
  (`crates/gpui_macos/src/keyboard.rs`, `crates/gpui_macos/src/platform.rs`,
  `crates/gpui_apple/src/metal_renderer.rs`).
- **Snapshot publisher**: [Jason Lee (`huacnlee`)](https://crates.io/api/v1/crates/gpui-pre/owners)
  publishes the `gpui-pre*` crates.io snapshots from `zed-industries/zed`
  (`Cargo.toml` metadata points to `zed-industries/zed`).
- **Upstreamability**: High. All three changes (lazy TIS keyboard layout/mapper,
  deferred `NSWorkspace` wake observer without premature `sharedApplication`,
  background Metal device selection shared with pipeline compilation, plus lazy
  pasteboard/cached `os_version`) are completely general with zero Okilum hooks
  and benefit every GPUI macOS app's cold launch.
- **Submission**: Opening any upstream issue or PR to `zed-industries/zed`
  awaits Oleg's separate approval after this proposal is approved and measured on
  M4.

## Wiring & rollback (once approved)

- Wiring: add the patch entries and updated `tree_sha256` / `changed_files` to
  `scripts/gpui-pre-macos/manifest.json` and `scripts/gpui-pre-apple/manifest.json`,
  add a unit test in `gpui-pre-macos` covering lazy layout/mapper and
  `delegate_installed`, and update `crates/okilum-shell/src/folder_service/bridge.m`
  to ensure `NSApplication` exists before `setServicesProvider:`.
- Rollback: remove the two patch entries from the manifests and restore the
  prior `tree_sha256` / `changed_files` values.
