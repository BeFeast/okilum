# GPUI 0.3.0 core patch proposal (#1814 S2)

Slice 2 of [#1814](https://git.oklabs.uk/BeFeast/okilum/issues/1814)
([#3938](https://git.oklabs.uk/BeFeast/okilum/issues/3938)). Every core GPUI
patch Okilum carries on `gpui-pre*` 0.3.3, rebased onto official GPUI 0.3.0
(`zed-industries/gpui` [`531fd5df`](https://github.com/zed-industries/gpui/commit/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9)),
for Oleg's approval one patch at a time.

**Nothing is applied.** `scripts/patches/gpui-pre*/`, `Cargo.toml` and
`Cargo.lock` are unchanged; the build still uses `gpui-pre*` 0.3.3. The rebased
diffs live in [`gpui-0.3.0-proposed-diffs/`](gpui-0.3.0-proposed-diffs/) until
approval. They move into the vendor patch mechanism in
[#3941](https://git.oklabs.uk/BeFeast/okilum/issues/3941), when the dependencies
switch. Opening any upstream issue, discussion or PR needs Oleg's separate
approval per patch.

## Asked of Oleg

One decision per row: approve the 0.3.0 form of a patch that was approved for
0.3.3, or drop it. Columns: `Kind` is how much the 0.3.0 diff differs from the
approved 0.3.3 diff (see [Rebase kinds](#rebase-kinds)); lines are added/removed
lines of the 0.3.0 diff.

| # | Patch (0.3.0 file) | Approved for 0.3.3 | 0.3.0 crate | Kind | Lines | Recommendation |
|---|---|---|---|---|---|---|
| 1 | [`gpui/0001-copy-shaped-glyphs`](gpui-0.3.0-proposed-diffs/gpui/0001-copy-shaped-glyphs.diff) | #2803 | `gpui` | unchanged | +1 −1 | keep; upstream PR |
| 2 | [`gpui/0002-external-data-drops`](gpui-0.3.0-proposed-diffs/gpui/0002-external-data-drops.diff) | #1615 (2026-11-17) | `gpui` | context | +188 −25 | keep; upstream discussion first |
| 3 | [`gpui/0003-window-ui-scale`](gpui-0.3.0-proposed-diffs/gpui/0003-window-ui-scale.diff) | #2848 (2026-11-22) | `gpui` | semantic | +173 −12 | keep; upstream discussion first |
| 4 | [`gpui_platform_linux/0001-external-data-drops`](gpui-0.3.0-proposed-diffs/gpui_platform_linux/0001-external-data-drops.diff) | #1615 | `gpui_platform_linux` | semantic | +807 −316 | keep, with 2 |
| 5 | [`gpui_platform_linux/0002-wayland-client-inset-window-geometry`](gpui-0.3.0-proposed-diffs/gpui_platform_linux/0002-wayland-client-inset-window-geometry.diff) | #3261 (2026-11-24) | `gpui_platform_linux` | unchanged | +17 −0 | keep; upstream PR |
| 6 | [`gpui_platform_linux/0003-x11-frame-after-input`](gpui-0.3.0-proposed-diffs/gpui_platform_linux/0003-x11-frame-after-input.diff) | #3564 (2026-12-04) | `gpui_platform_linux` | semantic | +151 −34 | keep; upstream PR after #3564 closes |
| 7 | [`gpui_platform_linux/0004-wayland-ignore-keyboard-events-before-keymap`](gpui-0.3.0-proposed-diffs/gpui_platform_linux/0004-wayland-ignore-keyboard-events-before-keymap.diff) | #3904 (2026-12-15) | `gpui_platform_linux` | unchanged | +10 −5 | keep; upstream PR first |
| 8 | [`gpui_platform_macos/0001-skip-tab-group-without-tabbing`](gpui-0.3.0-proposed-diffs/gpui_platform_macos/0001-skip-tab-group-without-tabbing.diff) | #2825 (2026-11-13) | `gpui_platform_macos` | port | +41 −0 | keep; upstream PR |
| 9 | [`gpui_platform_macos/0002-prepare-metal-pipelines-at-startup`](gpui-0.3.0-proposed-diffs/gpui_platform_macos/0002-prepare-metal-pipelines-at-startup.diff) | #2825 | `gpui_platform_macos` | unchanged | +5 −0 | keep with 12, or drop both |
| 10 | [`gpui_platform_macos/0003-external-data-drops`](gpui-0.3.0-proposed-diffs/gpui_platform_macos/0003-external-data-drops.diff) | #1615 | `gpui_platform_macos` | port | +318 −14 | keep, with 2 |
| 11 | [`gpui_platform_macos/0004-defer-startup-platform-init`](gpui-0.3.0-proposed-diffs/gpui_platform_macos/0004-defer-startup-platform-init.diff) | 2026-11-28 | `gpui_platform_macos` | rewrite | +153 −60 | keep; re-measure on the M4 |
| 12 | [`gpui_platform_apple/0001-shared-background-metal-pipelines`](gpui-0.3.0-proposed-diffs/gpui_platform_apple/0001-shared-background-metal-pipelines.diff) | #2825 | `gpui_platform_apple` | rewrite | +194 −124 | decide with `runtime_shaders`, see below |
| 13 | [`gpui_platform_apple/0002-background-metal-device-creation`](gpui-0.3.0-proposed-diffs/gpui_platform_apple/0002-background-metal-device-creation.diff) | 2026-11-28 | `gpui_platform_apple` | rewrite | +86 −86 | keep with 12 |
| 14 | [`gpui_platform_windows/0002-external-data-drops`](gpui-0.3.0-proposed-diffs/gpui_platform_windows/0002-external-data-drops.diff) | #1615 | `gpui_platform_windows` | context | +451 −51 | keep, with 2 |
| 15 | [`gpui_renderer_d3d11/0001-directx-atlas-upload`](gpui-0.3.0-proposed-diffs/gpui_renderer_d3d11/0001-directx-atlas-upload.diff) | 2026-11-12 | `gpui_renderer_d3d11` | rewrite | +227 −31 | keep; upstream PR |

Added after this proposal, directly on 0.3.0:

| # | Patch (0.3.0 file) | Approved | 0.3.0 crate | Kind | Lines | Recommendation |
|---|---|---|---|---|---|---|
| 16 | [`gpui/0004-right-to-left-decoration-ends`](gpui-0.3.0-proposed-diffs/gpui/0004-right-to-left-decoration-ends.diff) | #4407 (2026-12-26) | `gpui` | new | +160 −2 | keep; [not submitted](gpui-right-to-left-decorations.md) |
| 17 | [`gpui/0005-right-to-left-colors`](gpui-0.3.0-proposed-diffs/gpui/0005-right-to-left-colors.diff) | #4442 (2026-12-27) | `gpui` | new | +71 −0 | keep until a release has `87398e7bc`, then re-check; [not submitted](gpui-right-to-left-colors.md) |

Each diff starts with an upstream-style commit message. The apply order is
[`series`](gpui-0.3.0-proposed-diffs/series): diffs of one crate apply in that
order on the pristine crate, as the vendor setup applies them today.

### Rebase kinds

- **unchanged**: the 0.3.3 diff applies to 0.3.0 as is; only the hunk offsets
  differ.
- **context**: the same change; only imports or module lists around it moved.
- **semantic**: the same change, adapted to code 0.3.0 rewrote around it. The
  section names what changed.
- **port**: the same logic, translated from the `cocoa`/`objc` bindings to
  objc2, which 0.3.0 uses on macOS.
- **rewrite**: the same behaviour, re-implemented by hand on the 0.3.0 file,
  because the code it changed was restructured.

## Verification

| Check | Where | Result |
|---|---|---|
| All 15 diffs apply in `series` order to the published 0.3.0 archives (sha256 and `.cargo_vcs_info.json` = `531fd5df` checked) | `scripts/gpui-0.3.0-proposal-check.sh`, `mktemp -d` + `trap` scratch, build pool | **pass**, 15/15 |
| `scripts/vendor-setup.sh --verify` on the unchanged repository | worktree | **pass** (Kit stack, comrak, velopack and all five `gpui-pre*` 0.3.3 setups) |
| Linux compile: `cargo check -p gpui -p gpui_platform_linux --tests --features gpui/test-support` | build pool, Rust 1.100.0 | **pass** |
| gpui tests: `ui_scale_maps_native_input_and_dpi_resize_but_not_synthetic_input`, `dropped_external_data_reaches_the_drop_target_with_its_contents` | build pool | **pass**, 2/2 |
| `gpui_platform_linux` tests: the four new Wayland drag-state tests, the four `external_drop` tests, the X11 input-frame deferral test and 0.3.0's own matching tests | build pool | **pass**, 11/11 without a display |
| `gpui_platform_linux` X11 test `external_drop_x11_real_selection_and_incr` (a real selection owner; needs an X server) | build pool, `xvfb-run` | **pass**; without an X server it fails at `x11rb::connect`, as it is written to |
| macOS compile: `cargo check --target aarch64-apple-darwin -p gpui_platform_apple -p gpui_platform_macos --tests` with `runtime_shaders`, `font-kit`, `test-support` | build pool, Linux host | **pass** (compile only) |
| Windows compile: `cargo check --target x86_64-pc-windows-msvc -p gpui_platform_windows -p gpui_renderer_d3d11 --tests` | build pool, Linux host | **pass**, no warnings |
| macOS and Windows unit tests (tab-group flag, pasteboard reads, keyboard layout, power observers, WARP atlas upload) | — | **not run**: they need native hosts; #3942 |

The compile and test runs used the six patched crates as one workspace in
upstream's `crates/<crate>` layout, with `[patch.crates-io]` pointing at them,
Okilum's `rust-toolchain.toml`, and `assets/fonts` taken from `531fd5df`
(the crate archives omit the repository assets some tests embed). Two
harness-only edits, not part of any diff: on a non-Apple host the Apple build
script writes empty generated shader files, and gpui's `windows-manifest`
default feature is off (it needs `llvm-rc`). The runs found and fixed four
rebase errors that applying alone did not show: the UI-scale corner radii
moved a non-`Copy` value, the X11 drop handler used 0.3.0's `RefCell`-wrapped
`common` without borrowing it, the gpui data-drop test had landed in 0.3.0's
feature-gated inspector test module, and the Windows diff left two imports
unused.

The checker needs network access to crates.io unless the archives are already
in `~/.cargo/registry/cache`:

```sh
scripts/gpui-0.3.0-proposal-check.sh
```

## Ownership and upstream

GPUI now has its own repository. The [crate metadata](https://docs.rs/crate/gpui/0.3.0/source/Cargo.toml.orig)
names [`zed-industries/gpui`](https://github.com/zed-industries/gpui) as the
repository, and each archive's `.cargo_vcs_info.json` points at `531fd5df`
("Prepare v0.3.0 release") under `crates/<crate>` of that repository.
Publisher and owner are now the same organisation: the crates are owned by
Zed staff and the `zed-industries` crates.io team ([owners](https://crates.io/api/v1/crates/gpui/owners)),
and 0.3.0 was published by crates.io trusted publishing from a Zed Industries
GitHub Actions run ([version record](https://crates.io/api/v1/crates/gpui/0.3.0)).
This replaces the `gpui-pre*` arrangement, where Jason Lee (`huacnlee`)
published snapshots of `zed-industries/zed` code.

Upstream PRs therefore go to `zed-industries/gpui`, against the crate and file
named in each section. Its [CONTRIBUTING.md](https://github.com/zed-industries/gpui/blob/main/CONTRIBUTING.md)
sets three conditions that shape the plan:

1. Public API changes need a GitHub discussion with maintainers before a PR.
   That covers `Window::set_ui_scale` (3) and `ExternalData` /
   `FileDropEvent::DataEntered` / `DataSubmit` (2, with 4, 10 and 14).
2. Non-trivial changes need tests. All diffs carry unit tests except 1, 5, 7
   and 9, which are one-line or wiring changes, and 12 and 13. Those two had
   none on 0.3.3 either (their check was the macOS cold-launch trace); tests of
   the wait and failure paths should be written before they go upstream.
3. An agent may write and push the PR, but the review conversation must be
   held by a human who understands the change. Oleg, or someone he names,
   answers reviewers.

Suggested order, smallest and least contested first: 7 (the crash fix;
CONTRIBUTING lists removing `unwrap()`s as welcome), 5, 1, 15, 8, then 6. The
API patches start as one discussion each. The macOS launch patches (9, 11, 12,
13) wait for a native launch comparison on 0.3.0, because their measurements
were taken on 0.3.3.

## Patches

### 1. Copy-shaped glyphs (#2803)

- **Changes:** `ShapedGlyph` derives `Copy` (`gpui/src/text_system/line_layout.rs`).
  Bulk `Vec` clones of shaped runs become memcpys.
- **Rebase:** unchanged.
- **Upkeep:** none until a non-`Copy` field is added upstream; the build then
  fails at the derive, which is the right signal.
- **Alternatives:** clone element-wise (the old cost); keep a parallel Okilum
  struct (more code than the patch).
- **Upstream:** PR to `crates/gpui/src/text_system/line_layout.rs`. No API
  break: adding `Copy` is additive.

### 2. External data drops, core (#1615)

- **Changes:** `gpui/src/interactive.rs` adds `ExternalData` (offered type
  identifiers while dragging; contents at the drop) and the
  `FileDropEvent::DataEntered` / `DataSubmit` variants. `gpui/src/window.rs`
  turns them into the same internal drag a file drop becomes, so
  `on_drop::<ExternalData>` works like `on_drop::<ExternalPaths>`, and
  `DataSubmit` replaces the drag value with the dropped contents. Includes a
  window test for enter → drop with contents.
- **Rebase:** context only (import lists). 0.3.0 added `restore_platform_drag`
  to `FileDropEvent::Entered`; `DataEntered` keeps the 0.3.3 behaviour (create
  a drag only if none is active), because a data drag never comes from GPUI's
  own platform drag.
- **Upkeep:** medium. `FileDropEvent` is matched in every backend; a new
  upstream variant or a change to `AnyDrag` touches this patch and 4, 10, 14.
- **Alternatives:** a per-platform side channel outside GPUI (four bespoke
  adapters, no shared drag semantics); drop the feature (Okilum loses text,
  link and image drops).
- **Upstream:** discussion first (public API), then one PR with 4, 10 and 14,
  or the core first with one backend.

### 3. Window UI scale (#2848)

- **Changes:** `Window::set_ui_scale` / `ui_scale` in `gpui/src/window.rs`;
  rendering uses display scale × UI scale, the viewport is the content size
  divided by it, and native input is divided by it once in the platform input
  callback (`input_from_native`). Outgoing rectangles are multiplied back:
  input region, window menu position, client inset, traffic lights, and the
  IME/element bounds in `gpui/src/platform.rs`. Window bounds and synthetic
  `dispatch_event` input keep their coordinates. Includes a mapping test.
- **Rebase:** semantic. 0.3.0 renamed `PlatformInput::ScrollWheel` to `Scroll`
  and added `BackGesture`; both are mapped. `bounds_changed` in 0.3.0 clears
  the layout cache when the scale factor changes; it now does so for the
  composed factor, and `set_ui_scale` clears it too. 0.3.0 added
  `Window::set_client_corner_radii`; the radii are stored and scaled like the
  client inset, and re-sent on a scale change. The input callback now carries
  0.3.0's `with_context` error label.
- **Upkeep:** the largest of the set. Every GPUI upgrade must re-audit new
  `PlatformInput` variants (the `match` is exhaustive, so a new variant fails
  the build) and new `PlatformWindow` calls that take window-local
  coordinates (not caught by the compiler; this rebase found one, corner
  radii).
- **Alternatives:** scale inside Okilum's views (text and layout only; native
  input, IME and hit testing stay unscaled, which is what #2848 rejected);
  resize the native window (changes the window, not the UI).
- **Upstream:** discussion first. Zed's own zoom (`ui_font_size`) is a
  different mechanism, so the case to make is generic application zoom.

### 4. External data drops, Linux (#1615)

- **Changes:** `gpui_platform_linux/src/linux/external_drop.rs` (shared type
  selection, byte limits, URI-list parsing), `linux/x11/external_drop.rs`
  (XDND selection reads), and the Wayland and X11 drag handlers. Entering
  announces the offered types; payloads are read only at the drop, on the
  background executor, each within its limit and all within an aggregate
  limit. A URI list of local files still becomes a file drop.
- **Rebase:** semantic. 0.3.0 reads Wayland's URI list at enter and guards
  that async read with a generation counter (`begin_uri_read` /
  `complete_uri_read`) against a leave that arrives first. With this patch
  nothing is read at enter, so that guard has nothing to guard: it is replaced
  by synchronous `handle_enter` / `handle_leave` / `take_drop` on the same
  generic `DragState`, and 0.3.0's three race tests are replaced by four tests
  of the new model (types without contents at enter, one hand-over at drop,
  leave destroys the offer, a new enter destroys the previous offer). The drop
  read keeps the offer alive until it finishes and then finishes and destroys
  it. 0.3.0's `common` is now a `RefCell`, so executor access borrows it. In
  X11 the removed `SelectionNotify` file-list path was the last user of
  `http_client::Url`; the import goes too.
- **Upkeep:** high. Both drag protocols live in large dispatch files that
  change often upstream.
- **Alternatives:** keep 0.3.0's enter-time URI read and add data reads beside
  it (two read paths per drag, more state); file drops only.
- **Upstream:** with 2.

### 5. Wayland client-inset window geometry (#3261)

- **Changes:** `gpui_platform_linux/src/linux/wayland/window.rs`:
  `set_client_inset` also sends the new xdg window geometry.
- **Rebase:** unchanged.
- **Upkeep:** low.
- **Alternatives:** wait for the next configure (the stale outline #3261
  fixed).
- **Upstream:** PR. Small and self-contained.

### 6. X11 frame after input (#3564)

- **Changes:** `gpui_platform_linux/src/linux/x11/{client,window}.rs` implement
  `schedule_frame` during input and IME dispatch; requests are coalesced and
  serviced after the event batch, deferred when a frame was presented within
  the last interval, and the next timer tick moves one interval past an early
  frame.
- **Rebase:** semantic. 0.3.0 moved the `force_render_after_recovery` read
  from the timer into `X11WindowStatePtr::refresh`, so the timer keeps only
  the input-frame deadline check, and the early frame passes
  `force_render: false` like every other caller. 0.3.0's `RequestFrameOptions`
  gained `signal_at` / `signal_source`; the input frame reports
  `LocalSchedule` with the time it was requested. The field stays private in
  0.3.0; `last_present_finished` is the only field the client reads.
- **Upkeep:** medium; frame pacing is an active upstream area.
- **Alternatives:** shorten the refresh timer (more idle wakeups); schedule
  every invalidation immediately (breaks animation pacing).
- **Upstream:** after #3564 is closed with a measurement on 0.3.0.

### 7. Wayland keyboard events before the keymap (#3904)

- **Changes:** `gpui_platform_linux/src/linux/wayland/client.rs`: the
  `wl_keyboard` `Modifiers` and `Key` handlers return early when
  `keymap_state` is `None`.
- **Rebase:** unchanged. The `unwrap()` that crashes is still in 0.3.0.
- **Upkeep:** low.
- **Alternatives:** none worth carrying; the crash is a compositor ordering
  GPUI must tolerate.
- **Upstream:** PR first; it is a crash fix with a clear reproduction.

### 8. macOS: no tab-group query before tabbing (#2825)

- **Changes:** `gpui_platform_macos/src/window.rs`: `tab_bar_visible` answers
  `false` without sending `tabGroup` until a window gets a tabbing identifier
  or a native tabbing action runs. Includes the flag test.
- **Rebase:** port; the call sites are now objc2 (`Bool::YES`, `AnyObject`).
- **Upkeep:** low.
- **Alternatives:** none found that avoids AppKit building the tab group.
- **Upstream:** PR with the 0.3.3 measurement and a fresh one on 0.3.0.

### 9, 12, 13. Metal pipelines and device off the main thread (#2825, 2026-11-28)

- **Changes:** `gpui_platform_apple/src/metal_renderer.rs` builds the shader
  library and the nine pipeline states once per process on a
  `gpui-metal-pipelines` thread (12), which also selects the device and
  publishes it before compiling (13). `gpui_platform_macos/src/platform.rs`
  starts it from `MacPlatform::new` for windowed platforms (9). A renderer
  waits for the device only, and for the pipelines when it encodes its first
  frame.
- **Rebase:** rewrite. 0.3.0 replaced the `metal` crate with objc2-metal, has
  nine pipelines instead of eight (path tiles, opaque quads and native views
  are new), and returns construction errors instead of panicking. The rewrite
  keeps that: a build that already failed fails renderer creation; one that
  fails later fails the frames (logged by `draw`) instead of the 0.3.3
  first-draw panic. A panic on the build thread still wakes every waiter.
  Pipeline states and the device cross threads in `Send`/`Sync` wrappers,
  with Metal's documented thread safety as the safety argument.
- **New in 0.3.0:** without `runtime_shaders`, 0.3.0 compiles `shaders.metal`
  into a `.metallib` at build time (`build.rs`, `xcrun metal`) and loads it
  with `newLibraryWithData`. The ~810 ms of the 0.3.3 measurement was
  `newLibraryWithSource`, i.e. runtime compilation, which Okilum enables
  today (`runtime_shaders` in `Cargo.toml`). Dropping that feature on macOS
  removes most of what 12 saved and leaves ~50 ms of pipeline creation and
  the device enumeration (13). It needs the full Xcode Metal toolchain on
  every macOS build host (the M4 and the hosted macOS runners).
- **Upkeep:** high for 12/13 (renderer setup changes with every renderer
  feature); none for 9.
- **Alternatives:** (a) build-time `.metallib`, no patch 12, keep 13 only if a
  native trace still shows the device query; (b) keep 9, 12, 13 as proposed;
  (c) drop all three and accept the cold-window cost.
- **Recommendation:** approve the 0.3.0 form of 9/12/13 so the migration does
  not regress, and measure (a) against (b) on the M4 in
  [#3942](https://git.oklabs.uk/BeFeast/okilum/issues/3942). If (a) meets the
  2 s cold gate, drop 12 and revisit 13.
- **Upstream:** only after that measurement, for whichever form survives.

### 10. External data drops, macOS (#1615)

- **Changes:** `gpui_platform_macos/src/window.rs` registers text, HTML,
  RTF/RTFD, URL and image types next to file names, announces a data drag's
  pasteboard types, and at the drop reads the accepted types within byte
  limits (text 32 MiB, image 64 MiB, metadata 64 KiB, 128 MiB in all), one
  image at most. Private and dynamic types and file promises are never read.
- **Rebase:** port. `id`/`nil`/`NSAutoreleasePool`/`BOOL` become
  `*mut AnyObject`, `autoreleasepool`, `Bool`; pasteboard strings and data use
  objc2-foundation's `NSString`, `NSArray` and `NSData`, and registration
  builds the type array with `NSArray::from_slice` as 0.3.0 does for file
  names. The pasteboard tests are ported the same way.
- **Upkeep:** medium.
- **Alternatives:** as 2.
- **Upstream:** with 2.

### 11. macOS deferred launch init (2026-11-28)

- **Changes:** `gpui_platform_macos/src/keyboard.rs` and `platform.rs`. One
  lazy, main-thread keyboard layout query shared by the layout, the mapper and
  `App`; pasteboards created on first use; the OS version read once; the
  power observers registered on the main queue after the launch callback
  returns.
- **Rebase:** rewrite of `platform.rs`. 0.3.0 grew a sleep observer next to
  the wake observer (`on_system_sleep`, `ensure_system_power_observers`), made
  the pasteboards `Option` (their lookup can fail) and moved to objc2. The
  0.3.3 `SystemWakeObserver` is replaced by keeping 0.3.0's two callbacks and
  storing the launched delegate: `ensure_system_power_observers` registers
  only when a callback wants it and the launch callback has returned, through
  a main-queue hop that holds a retained delegate and checks the platform
  pointer `run` clears. Notification delivery stays 0.3.0's. Pasteboards
  become `OnceCell<Option<Pasteboard>>`. `keyboard.rs` merged with one fix:
  0.3.0's null input-source check now returns the cached info type.
- **Upkeep:** medium; launch code changes with each AppKit-facing feature.
- **Alternatives:** accept the ~57–83 ms measured on 0.3.3.
- **Recommendation:** approve, then re-measure on the M4 in #3942; the
  numbers were taken on 0.3.3.
- **Upstream:** after that measurement.

### 14. External data drops, Windows (#1615)

- **Changes:** `gpui_platform_windows/src/external_drop.rs` (format selection,
  limits, `IDataObject` reads) and the OLE drop target in `window.rs`.
- **Rebase:** context. The module moved from `gpui_windows.rs` to
  `gpui_platform_windows.rs`; the drop target code merged without conflict.
  Two imports the patch leaves unused on 0.3.0 are removed (`PathBuf` in
  `window.rs`, `Foundation` in the test module).
- **Upkeep:** medium.
- **Alternatives:** as 2.
- **Upstream:** with 2.

### 15. DirectX atlas upload (2026-11-12 exception)

- **Changes:** `gpui_renderer_d3d11/src/directx_atlas.rs` uploads a tile
  through a mapped staging texture and `CopySubresourceRegion` instead of
  `UpdateSubresource`, and returns an error (releasing the tile) when the
  upload cannot be done.
- **Rebase:** rewrite. The atlas moved from `gpui-pre-windows` to the
  `gpui_renderer_d3d11` crate, and its key cache moved into gpui's shared
  `AtlasState`; the backend's `insert` already returns `Result`. The upload
  change and the release-on-failure are re-applied there, and the two WARP
  tests are adapted to the `AtlasState` backend. 0.3.0's own atlas tests stay.
- **Upkeep:** low; the upload function is self-contained.
- **Alternatives:** keep 0.3.0's `UpdateSubresource` (the stall the exception
  was approved for).
- **Upstream:** PR with the WARP tests.

### 16. Right-to-left decoration ends (#4407)

- **Changes:** `gpui/src/text_system/line.rs`: in a line with right-to-left
  letters, underlines and strikethroughs take their ends from the glyphs they
  cover. Includes a unit test.
- **Rebase:** none; written for 0.3.0. It never existed on 0.3.3.
- **Upkeep, alternatives, upstream:**
  [gpui-right-to-left-decorations.md](gpui-right-to-left-decorations.md).

### 17. Right-to-left colors (#4442)

- **Changes:** `gpui/src/text_system/line.rs`: a glyph takes the color of its
  own style run also when the glyphs do not follow the text, and in a line with
  right-to-left letters a background is behind the glyphs it covers. Includes a
  unit test.
- **Rebase:** none; written for 0.3.0, on top of 16. It never existed on 0.3.3.
- **Upkeep, alternatives, upstream:**
  [gpui-right-to-left-colors.md](gpui-right-to-left-colors.md).

## What this slice did not do

- No native run: no patched 0.3.0 Okilum build exists until #3941 switches
  the dependencies. macOS and Windows launch, IME, drag-and-drop and zoom
  acceptance belongs to #3942.
- No upstream contact.
- The `gpui-pre*` setup scripts and manifests stay as they are. Their 0.3.0
  successors are written with #3941, from the approved subset of this
  directory.
