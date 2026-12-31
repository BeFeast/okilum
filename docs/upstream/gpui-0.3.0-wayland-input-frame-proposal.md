# Core GPUI Proposal: Wayland Input Frame Scheduling and `InputRateTracker` (#3564)

Status: Owner approved the core change in step 1. The optional Wayland backend
change and the key-up path remain outside this patch. Upstream submission needs
separate approval.

## Implementation

[`0006-input-burst-presentation.diff`](../../scripts/patches/gpui/0006-input-burst-presentation.diff)
skips input-only presents on Linux and FreeBSD, covering Wayland and X11.
GPUI 0.3.0 exposes no per-display VRR capability here. A target check keeps
the existing behavior on macOS (including ProMotion), Windows and every other
target without extending the platform API. On Linux and FreeBSD the check
also applies to VRR displays.

On X11 an empty present can delay the next input frame as well as cost work.
After `renderer.draw(scene)`, `X11Window::draw` updates `last_present_finished`.
The [X11 input patch](../../scripts/patches/gpui_platform_linux/0003-x11-frame-after-input.diff)
calls `refresh_after_input` after the event batch. Its `should_defer_input_frame`
defers an early frame to the periodic timer when less than one refresh interval
has elapsed since that present. This follows from the code. The latency
measurements below cover Wayland only.

The tracker still participates in pacing and inactive-window throttling.
Callbacks run before the decision as before. Dirty and forced draws still
present, as do pending scenes, animations and explicit presentation requests.
The [manifest](../../scripts/gpui-0.3.0/manifest.json) pins both the diff and
the resulting source tree.

The GPUI test `input_burst_respects_platform_presentation_policy` records six
inputs and checks that the tracker is active. The test window schedules a
compositor callback on every present. After the dirty frame the callback must
run, then the clean window must park on Linux and FreeBSD and keep presenting
elsewhere. An explicit request must still present. Compare separate builds for
latency. The target check has no runtime switch.

## Problem

On `muninn` (Intel i7-6600U, HD Graphics 520, 60 Hz GNOME Wayland), after
isolating `OpenDraftsView` (PR #4068) and deferring post-initial syntax/injection
reparsing off the typing frame (`0221-defer-edit-syntax-highlight.diff`, which
cut `apply` from 3.39 / 6.07 ms to 0.39 / 0.54 ms median / p90):

- App-side typing work is ~6 ms (`apply` 0.39 ms + `draw` ~4.0 ms + `present` 1.47 ms).
- `typing_ms` (`sent_ns -> presented_ns`) median dropped to **14.30 ms** (< 16 ms),
  but **p90 remains 21.53 ms** (`in_app_ms` p90 **16.08 ms**).
- The entire remaining p90 tail is `tick` (mutation → frame start): **14.08 ms p90**
  (`apply p90 + tick p90 = 0.54 + 14.08 = 14.62 ms`, matching `origin/main`'s
  `6.07 + 8.59 = 14.66 ms` — pinned to one 60 Hz refresh period, 16.67 ms).

## Root Cause in Core GPUI (`gpui 0.3.0` + `gpui_platform_linux 0.3.0`)

Microsecond `CLOCK_MONOTONIC` traces on `muninn` identified two interacting
core-GPUI mechanisms:

1. **`InputRateTracker` (`high_rate_input`) forces 60 Hz empty presents on fixed-rate Wayland**
   (`crates/gpui/src/window.rs` lines 1625–1720, 2257, 2357–2392):
   - Designed for macOS ProMotion (VRR) so displays do not downclock from 120 Hz
     to 24 Hz during continuous input.
   - When `>= 6` invalidating input events arrive within 100 ms (triggered by
     shortcuts like `Ctrl+Home`, scrolling, or pointer motion), `sustain_until`
     stays active for **1 full second**.
   - While active, `request_frame` sets `needs_present = true` and calls
     `window.present()` on every `wl_callback::Event::Done` even when
     `should_draw` is `false` (no scene change).
   - On Wayland (`crates/gpui_platform_linux/src/linux/wayland/window.rs` lines
     2099–2105), every `draw()` arms a new `wl_surface.frame()` callback and sets
     `frame_loop = FrameLoop::AwaitingCallback`.
   - While `frame_loop == FrameLoop::AwaitingCallback`, `WaylandWindow::schedule_frame()`
     (lines 1061–1075) is a **no-op**: instead of waking immediately via
     `self.frame_ping.ping()`, keystrokes wait 0–16.67 ms for the next 60 Hz
     compositor frame callback.

2. **Synchronous `window.draw(cx)` on `KeyUp` without presenting**
   (`crates/gpui/src/window.rs` line 7169):
   - `Window::dispatch_key_event` checks `if self.invalidator.is_dirty() { self.draw(cx).clear(cx); }`.
   - Because `KeyDown` marks the window dirty, the paired `KeyUp` runs a full CPU
     `window.draw(cx)` (~3.5–4.5 ms) synchronously without calling `present()`,
     shifting draw work into `tick` and delaying `frame_ping` / event-loop return.

## Proposed Patch (Minimal, Upstreamable)

1. **`crates/gpui/src/window.rs` (primary fix):**
   - Gate `high_rate_input` VRR sustain on platforms/displays that benefit from
     VRR (or skip empty `window.present()` when `should_draw == false` on
     Wayland / non-VRR Linux). Without continuous empty 60 Hz presents, idle
     Wayland windows return to `FrameLoop::Parked` after one frame callback, so
     `WaylandWindow::schedule_frame()` wakes immediately via `frame_ping`
     (~0.05 ms instead of 0–16.67 ms).
2. **`crates/gpui_platform_linux/src/linux/wayland/window.rs` (optional second step if needed):**
   - If back-to-back keystrokes within 16.67 ms still hit `FrameLoop::AwaitingCallback`,
     consider whether an input-scoped frame can present on the next vsync without
     re-arming idle callbacks (analogous to `0003-x11-frame-after-input.diff`,
     respecting Wayland's compositor-paced `wl_surface.frame()` contract).

Expected impact on `muninn` (60 Hz GNOME Wayland):
- Eliminates the 0–16.67 ms idle vsync wait on keystrokes after shortcuts/scroll,
  reducing `tick` p90 from ~14 ms to ~4–5 ms and bringing `typing_ms` p90 from
  ~21.5 ms into the **~11–13 ms** range (under the 16 ms budget).

## Alternatives Considered

- **App-side only (implemented in `0221-defer-edit-syntax-highlight.diff`):**
  Cut `apply` by 90% (3.39 → 0.39 ms median, 6.07 → 0.54 ms p90), lowering
  `typing_ms` median to 14.30 ms. Cannot move p90 below 16 ms because
  `inject (~5 ms) + 60 Hz vsync wait (up to 16.67 ms)` exceeds 16 ms even at
  0 ms app work.
- **Avoid invalidation on `Ctrl+Home` / modifiers:**
  Only masks the benchmark's `Ctrl+Home` step; real users still trigger
  `InputRateTracker` whenever they scroll, move the mouse, or use shortcuts
  within 1 s of typing.

## Upkeep on GPUI Upgrades

- **Scope:** ~5–15 lines in `crates/gpui/src/window.rs` (plus unit test).
- **On GPUI upgrades:** Inspect upstream `InputRateTracker` / `high_rate_input`
  in `crates/gpui/src/window.rs`; drop the patch if upstream scopes VRR sustain
  to VRR-capable platforms, otherwise rebase the single hunk and refresh the
  `scripts/gpui-0.3.0/manifest.json` checksums. Re-run the 20-round `muninn`
  GNOME Wayland typing benchmark.

## Ownership and Upstream Plan

- **Crate publisher:** Zed Industries ([`gpui 0.3.0`](https://crates.io/crates/gpui/0.3.0),
  [`gpui_platform_linux 0.3.0`](https://crates.io/crates/gpui_platform_linux/0.3.0)).
- **Code owner:** [zed-industries/gpui](https://github.com/zed-industries/gpui) at
  `531fd5df2f7fb9c6f8406f885c5254dfa5755ba9`
  ([`crates/gpui/src/window.rs`](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/crates/gpui/src/window.rs),
  [`crates/gpui_platform_linux/src/linux/wayland/window.rs`](https://github.com/zed-industries/gpui/blob/531fd5df2f7fb9c6f8406f885c5254dfa5755ba9/crates/gpui_platform_linux/src/linux/wayland/window.rs)).
- **Upstreamability:** High — empty 60 Hz presents on fixed-rate Wayland waste
  GPU/battery and add up to 16.67 ms input latency for every Wayland GPUI app.
  With separate approval, propose the core change and callback test there after
  confirming the effect on hardware.
