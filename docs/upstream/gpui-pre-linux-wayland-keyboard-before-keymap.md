# Wayland keyboard events before keymap initialization (#3904)

Approved by Oleg on 2026-12-15 (local core GPUI patch `0004` in
`gpui-pre-linux` only; no upstream issue or PR).

## Problem

`gpui-pre-linux` 0.3.3 (`src/linux/wayland/client.rs`) unwraps
`state.keymap_state` unconditionally in both `wl_keyboard::Event::Modifiers`
(lines 1830 and 1835) and `wl_keyboard::Event::Key` (line 1867).

If a Wayland compositor sends `wl_keyboard.modifiers` (or `wl_keyboard.key`)
before a valid `XkbV1` `wl_keyboard.keymap` event has initialized
`state.keymap_state`, the application panics with
`called Option::unwrap() on a None value` (exit 101) before presenting a window.

### Protocol and real-user impact

- **Wayland core protocol (`wayland.xml`, `wl_keyboard`)**: does not guarantee
  that `wl_keyboard.keymap` precedes `wl_keyboard.modifiers`, allows
  `wl_keyboard.modifiers` without keyboard focus, requires `modifiers` after
  `enter`, and permits `keymap_format::no_keymap = 0` (which GPUI's `Keymap`
  arm ignores without setting `keymap_state`).
- **wlroots / Sway / labwc**: in `types/seat/wlr_seat_keyboard.c`,
  `seat_client_create_keyboard` returns without sending a keymap when
  `seat->keyboard_state.keyboard == NULL` (e.g. after a virtual keyboard exits,
  a Bluetooth/USB keyboard disconnects, or sleep/resume), and
  `seat_client_send_keymap` sends `WL_KEYBOARD_KEYMAP_FORMAT_NO_KEYMAP` when
  `keyboard->keymap == NULL`. `wlr_seat_keyboard_enter` still sends
  `wl_keyboard.enter` followed by `wl_keyboard.modifiers`.
- **Hyprland**: `CWLKeyboardResource` (`src/protocols/core/Seat.cpp`) returns
  without sending a keymap if `Seat::mgr()->m_keyboard` is null at bind time.
- **KWin**: `KeyboardInterfacePrivate::keyboard_bind_resource`
  (`src/wayland/keyboard.cpp`) skips `sendKeymap` when `keymap.isNull()` while
  still sending `enter` + `modifiers` to a focused client.
- **Mutter**: `inform_client_of_keymap` (`src/wayland/meta-wayland-keyboard.c`)
  returns early without sending a keymap if opening the keymap fd fails, while
  `keyboard_send_modifiers` still dispatches.
- **Real-user reports**:
  - [zed-industries/gpui#159](https://github.com/zed-industries/gpui/issues/159)
    (desktop Sway user hitting the exact panic when launching via a keyboard
    launcher, after sleep/resume, or on close/reopen).
  - [zed-industries/zed#64959](https://github.com/zed-industries/zed/issues/64959)
    (headless `labwc` hitting the exact panic).

## The patch

`scripts/patches/gpui-pre-linux/0004-wayland-ignore-keyboard-events-before-keymap.diff`:

- In `wl_keyboard::Event::Modifiers`, return early if `state.keymap_state` is
  `None`, and compute both `modifiers` and `capslock` from the single mutable
  borrow (removing the redundant second `unwrap()`).
- In `wl_keyboard::Event::Key`, return early if `state.keymap_state` is `None`.

Matches upstream open PR
[zed-industries/zed#64970](https://github.com/zed-industries/zed/pull/64970)
("fix: Ignore Wayland keyboard events before keymap initialization").
Minimal, no Okilum-specific hooks, Linux/FreeBSD Wayland only; X11, macOS, and
Windows are untouched.

## Alternatives considered

1. **Rig-only workaround (`scripts/wayland_rig.py`)**: recreating the sway seat
   or sending a synthetic keymap event before relaunch would hide a confirmed
   real-user Sway/wlroots crash rather than fixing it.
2. **App-side workaround (`crates/okilum-*`)**: not possible; the panic occurs
   inside `gpui-pre-linux`'s Wayland `Dispatch<wl_keyboard::WlKeyboard, ()>`
   before any event reaches Okilum.
3. **Buffer `Modifiers` until `Keymap` arrives**: adds state to
   `WaylandClientState` with risk of applying a modifier mask from before a
   keymap to a different keymap later; compositors (`wlr_seat_set_keyboard`)
   already send fresh `modifiers` immediately after `keymap` when a keyboard
   becomes active. Early-return matches upstream PR #64970.

## Verification

`acceptance/wayland-relaunch-modifiers.yaml` (using the additive `keep_rig: true`
option on `restart` in `scripts/verify.py`) launches Okilum in headless sway,
exercises `Ctrl+Shift+|`, quits with `Ctrl+Q`, and relaunches in the same seat.

- Base (`d41eae112`, without patch): **FAIL** — second launch exits 101 with
  `panicked at vendor/gpui-pre-linux-0.3.3/src/linux/wayland/client.rs:1830:64`.
- With `0004-wayland-ignore-keyboard-events-before-keymap.diff`: **PASS** —
  second launch opens the reader and displays the note content.

## Ownership, upkeep, and upstream plan

- **Snapshot publisher**: [Jason Lee (`huacnlee`)](https://crates.io/api/v1/crates/gpui-pre-linux/owners)
  publishes `gpui-pre-linux` on crates.io.
- **Code owner**: [zed-industries/zed](https://github.com/zed-industries/zed)
  (snapshot `zed@5b055fa` per
  [crate metadata](https://docs.rs/crate/gpui-pre-linux/0.3.3/source/Cargo.toml.orig)),
  since moved on 2026-12-09 (Zed `#68052`) into
  [zed-industries/gpui](https://github.com/zed-industries/gpui) as
  `crates/gpui_platform_linux/src/linux/wayland/client.rs` (renamed in
  `zed-industries/gpui` `#284`, commit `f775af317b`).
- **Upstream status**: **not yet fixed on `main`** (verified at
  `zed-industries/gpui` `bcf01c850af39599443207298e9d4623d6863056`, line 2103
  still has `state.keymap_state.as_mut().unwrap()`). Issue
  [zed-industries/gpui#159](https://github.com/zed-industries/gpui/issues/159)
  is open and PR
  [zed-industries/zed#64970](https://github.com/zed-industries/zed/pull/64970)
  (fixing the same two arms before the repo split) is open and unmerged.
- **Upkeep on GPUI upgrades**: 14 lines in one file (`client.rs`). On each
  `gpui-pre-linux` upgrade, check whether upstream has merged a fix for
  `zed-industries/gpui#159`; if so, drop patch `0004`; otherwise rebase the two
  `let Some(keymap_state) = ... else { return; };` guards and rerun
  `scripts/verify wayland-relaunch-modifiers`.
- **Upstream submission**: general enough for upstream, already tracked by
  `zed-industries/gpui#159` and `zed-industries/zed#64970`. No upstream issue
  or PR has been opened by us (requires Oleg's separate approval).
