# Defer macOS platform initialization at cold launch (GPUI 0.3.3)

**Approved by Oleg on 2026-11-28 and wired into the checksum-pinned vendor setup.**
The performance estimates below are based on the original M4 traces. The
patched build still needs a native launch comparison.

## Problem (measured on Apple Silicon M4)

In cold-launch traces (`after3/launch-1..5.jsonl`) and Instruments Time Profiler
(`after2/xctrace/prewindow-summary.txt`), `platform_application` takes
**118–151 ms (median 137 ms)** and the gap between `platform_application` and
`app_run_callback` takes **51–88 ms (median 69 ms)** — ~206 ms before Okilum's
`app.run` callback even executes. Four GPUI/AppKit platform-init operations
account for a large share of that main-thread stall:

| wait | baseline source | measured M4 cost | change | expected saving |
|---|---|---|---|---|
| `TISCopyCurrentKeyboardLayoutInputSource` (called **twice**: `MacPlatform::new` + `App::new_app`) | `gpui-pre-macos/src/platform.rs`, `src/keyboard.rs` | 5+ on-CPU ms + ~28 ms off-CPU XPC wait (~33 ms wall) | Make `MacKeyboardLayout` and `MacKeyboardMapper` lazy (`Rc<OnceCell<...>>`, main-thread-only) and share one cached instance across `MacPlatform` and `App` | **~30–35 ms** |
| `MacPlatform::on_system_wake` → `[GPUIApplication sharedApplication]` + `did_finish_launching` → `[NSWorkspace sharedWorkspace]` XPC | `gpui-pre-macos/src/platform.rs` | 9 on-CPU ms + ~17 ms off-CPU wait in `on_system_wake`; `NSWorkspace` XPC before `finish_launching` | Store the callback without touching AppKit and queue registration on the main queue after the launch callback | **~15–25 ms** |
| `MetalRenderer::create_device` (`MTLCopyAllDevices`) synchronous in `prepare_pipelines()` and repeated in `MetalRenderer::new()` | `gpui-pre-apple/src/metal_renderer.rs` | 7 on-CPU ms + XPC wait (~10–15 ms wall) in `MacPlatform::new`, plus second call in first `open_window` | Move `create_device()` inside the `gpui-metal-pipelines` background thread started by `prepare_pipelines()`, publish the selected device and reuse it in both renderer constructors | **~10–18 ms** |
| `Pasteboard::general()` / `find()` eager in `MacPlatform::new`; `MacPlatform::os_version()` called per menu item | `gpui-pre-macos/src/platform.rs` | ~2–5 ms pasteboard IPC + repeated `NSProcessInfo` calls during `create_menu_bar` | Lazy `Option<Pasteboard>` initialized on first clipboard access; cache `os_version()` in `OnceLock<Version>` | **~2–5 ms** |
| AppKit `-[NSApplication finishLaunching]` → `_customizeMainMenu` / `_addTextInputMenuItems:` / `+[NSWritingToolsCoordinator isWritingToolsAvailable]` | AppKit internal (before `applicationDidFinishLaunching:`) | ~8–12 ms on-CPU | **No GPUI core patch proposed** (see below) | 0 ms in GPUI; app-side menu deferral already removes the second pass (`_agent_pushMenuBarItems`) |

Total expected main-thread saving before the first window: **~57–83 ms**.

## Exact changes

### 1. `scripts/patches/gpui-pre-macos/0004-defer-startup-platform-init.diff`

1. **Lazy keyboard layout & mapper (`src/keyboard.rs`, `src/platform.rs`)**:
   - `MacKeyboardLayout` wraps `Rc<OnceCell<MacKeyboardLayoutInfo>>` (`Clone`).
     `MacKeyboardLayout::new()` only allocates the cache. On first use,
     `id()` and `name()` resolve the layout on the main thread, as required by
     `TISCopyCurrentKeyboardLayoutInputSource`.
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
   - `MacPlatform::on_system_wake` stores the callback without instantiating
     AppKit. After the launch callback returns, `did_finish_launching` makes
     the original GPUI delegate available for registration.
   - Once both the callback and delegate are available, the delegate is consumed
     as a one-shot registration token. This also covers a callback installed
     after launch. Registration uses the delegate from GPUI's launch even if
     application code wraps the current delegate.
   - Main-queue registration and wake delivery retain the delegate and check
     its platform pointer, which is cleared when `app.run()` returns. The
     observer starts receiving notifications when registration runs. Its
     initialization can still precede the first displayed frame.
   - Okilum installs its Finder Services provider at the start of the launch
     callback, after GPUI initializes its `NSApplication` subclass. The
     Objective-C bridge uses `[NSApplication sharedApplication]` at that point.
     The URL callback and the shared open queue are set up before launch so
     early macOS file and URL opens can still be queued.
3. **Lazy pasteboards and cached OS version (`src/platform.rs`)**:
   - `general_pasteboard` and `find_pasteboard` become `Option<Pasteboard>`,
     initialized on first read/write.
   - `MacPlatform::os_version()` caches `NSProcessInfo::operatingSystemVersion`
     in a `OnceLock<Version>`.

### 2. `scripts/patches/gpui-pre-apple/0002-background-metal-device-creation.diff`

- Extends `0001-shared-background-metal-pipelines.diff` in
  `src/metal_renderer.rs`. The existing `gpui-metal-pipelines` thread chooses a
  device with the existing selection rules and publishes the owned
  `metal::Device` before compiling the shaders. Both windowed and offscreen
  renderers use that device. Window-layer setup remains on its usual thread.
- Window creation waits only if device selection is still in progress. The
  first draw still waits for the pipelines if compilation is in progress. A
  panic during device selection or pipeline compilation wakes the waiters and
  propagates the error at the affected operation.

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
  `gpui_apple/src/metal_renderer.rs`. The patches preserve the GPUI trait
  signatures. Rebase against these three files on a GPUI snapshot upgrade
  and run the checksum-pinned vendor verifier and macOS vendor unit tests.
- **Alternatives considered**:
  - App-side changes alone (already implemented on `perf/launch-preinit`) cut
    ~75–90 ms from Okilum's own startup path, but cannot touch the ~206 ms spent
    inside `MacPlatform::new` + `App::new_app` + `NSApplication finishLaunching`.
  - Calling `TISCopyCurrentKeyboardLayoutInputSource` on a background thread is
    unsafe (Apple's HIToolbox/TSM asserts main-thread affinity on macOS).
    Main-thread lazy initialization postpones the query until a caller needs the layout or its key equivalents.

## Upstream plan

- **Code owner**: [zed-industries/zed](https://github.com/zed-industries/zed)
  (`crates/gpui_macos/src/keyboard.rs`, `crates/gpui_macos/src/platform.rs`,
  `crates/gpui_apple/src/metal_renderer.rs`).
- **Snapshot publisher**: [Jason Lee (`huacnlee`)](https://crates.io/api/v1/crates/gpui-pre/owners)
  publishes the `gpui-pre*` crates.io snapshots from `zed-industries/zed`
  (`Cargo.toml` metadata points to `zed-industries/zed`).
- **Upstreamability**: High. The changes (lazy TIS keyboard layout/mapper,
  deferred `NSWorkspace` wake observer without premature `sharedApplication`,
  background Metal device selection shared with pipeline compilation, plus lazy
  pasteboard/cached `os_version`) are completely general with zero Okilum hooks
  and benefit every GPUI macOS app's cold launch.
- **Submission**: Opening any upstream issue or PR to `zed-industries/zed`
  awaits Oleg's separate approval. Measure the wired build on M4 before
  proposing submission.

## Verification and rollback

- `scripts/vendor-setup.sh` applies both patches after their crate's existing
  patch stack. The manifests pin patch digests, the exact archives, the
  generated trees and the list of changed files.
- `scripts/ci/gpui-macos-vendor-tests.sh` requires the keyboard-cache and wake
  registration tests to run. The M4 smoke should measure cold launch to first
  frame, switch input sources and try a layout-specific shortcut, exercise
  clipboard and Find, check wake delivery after sleep, and invoke both Finder
  Services with the app closed and already running.
- Roll back the integration commit to restore the previous manifests and
  startup behavior together.
