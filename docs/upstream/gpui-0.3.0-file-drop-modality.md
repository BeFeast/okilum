# Core GPUI Patch: Mouse Input Modality on External File Drops (#3942)

**Approved by Oleg on 2027-01-01** («Разрешить (рекомендую)»): local checksum-pinned patch only; no upstream submission without separate approval.

## Patch

- **Diff:** [`scripts/patches/gpui/0007-file-drop-mouse-modality.diff`](../../scripts/patches/gpui/0007-file-drop-mouse-modality.diff)
- **Pinned in:** [`scripts/gpui-0.3.0/manifest.json`](../../scripts/gpui-0.3.0/manifest.json)
- **Changed file:** `crates/gpui/src/window.rs` (5 behavior lines in `Window::dispatch_event` + 1 `#[gpui::test]` unit test `dropped_external_files_after_keyboard_input_reach_drop_target`).

## Problem

`Window::dispatch_event` in `gpui 0.3.0` latches `self.last_input_modality` **before** translating `PlatformInput::FileDrop(...)` into `PlatformInput::MouseMove(...)` / `PlatformInput::MouseUp(...)`. Okilum's `#4111` patch (`0002-external-data-drops.diff`) classified `FileDropEvent::DataEntered | DataSubmit` as `InputModality::Mouse`, but left `FileDropEvent::Entered | Pending | Submit` unchanged.

When a user types or uses a keyboard shortcut (`KeyDown` → `InputModality::Keyboard`) and then drags a file from Windows File Explorer (`DoDragDrop`), Explorer holds mouse capture and delivers `IDropTarget::DragEnter` / `DragOver` / `Drop` without sending `WM_MOUSEMOVE`. Because `last_input_modality` stayed `Keyboard`, `HitboxId::is_hovered(window)` returned `false`, every `on_drop::<ExternalPaths>` listener was skipped, and `dispatch_mouse_event` cleared `cx.active_drag = None`.

## Behavior

- Classifies `FileDropEvent::Entered { .. }`, `FileDropEvent::Pending { .. }`, and `FileDropEvent::Submit { .. }` as `InputModality::Mouse` alongside `DataEntered` and `DataSubmit`.
- Leaves `FileDropEvent::Exited`, `FileDropEvent::Ended`, and keyboard-only hover suppression unchanged.

## Upkeep on GPUI Upgrades

On every GPUI upgrade (beyond `0.3.0`):

1. Inspect `Window::dispatch_event` in upstream `crates/gpui/src/window.rs` where `self.last_input_modality` is updated.
2. **If upstream GPUI already classifies `FileDropEvent::{Entered, Pending, Submit}` as `InputModality::Mouse`** (or updates `last_input_modality` after translating `FileDropEvent` to `MouseMove` / `MouseUp`): **drop `0007-file-drop-mouse-modality.diff`** and keep the shell regression tests (`external_file_after_keyboard_in_{read,live_preview,source}`) to guard against regression.
3. **If upstream GPUI still leaves `last_input_modality` as `Keyboard` on `FileDropEvent::{Entered, Pending, Submit}`:** rebase this single hunk onto the new `crates/gpui/src/window.rs`, re-verify `FileDropEvent::Exited` does not clear keyboard modality, refresh the patch `sha256` and crate `tree_sha256` in `scripts/gpui-0.3.0/manifest.json`, and re-run both `gpui` (`dropped_external_files_after_keyboard_input_reach_drop_target`) and `okilum-shell` (`external_file_after_keyboard_*`) tests.
4. Keep the patch minimal and free of Okilum-specific hooks. Any upstream PR to `zed-industries/zed` requires separate approval.
