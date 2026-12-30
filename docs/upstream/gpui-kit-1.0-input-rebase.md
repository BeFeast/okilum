# Input/editor Kit patches on GPUI Kit 1.0.0 (#3941)

Slice 5 of [#1814](https://git.oklabs.uk/BeFeast/okilum/issues/1814)
([#3941](https://git.oklabs.uk/BeFeast/okilum/issues/3941)), staged on
`vendor/gpui-kit-1.0-read-rebase` on top of the completed Read-side rebase
([`gpui-kit-1.0-read-rebase.md`](gpui-kit-1.0-read-rebase.md), #3940).
`main`, `scripts/patches/`, `vendor/gpui-component` and Okilum's Cargo files
stay untouched until the final switch PR (S5f, #3957).

## Slicing

| Slice | Issue | Scope |
|---|---|---|
| S5a | [#3952](https://git.oklabs.uk/BeFeast/okilum/issues/3952) | F6 Clipboard & paste (6) + F10 Search (3) — 9 patches (done below) |
| S5b | [#3953](https://git.oklabs.uk/BeFeast/okilum/issues/3953) | F5 Source text/history/newlines (8, incl. 0007 drop) + F7 IME/typed-text/pointer (7, excl. 0146) — 15 patches (done below) |
| S5c | [#3954](https://git.oklabs.uk/BeFeast/okilum/issues/3954) | F11 Highlighting/folding/gutters/adornments/emoji (7) + F8 Scroll/view anchors (9 carried; 4 LP retired) — 20 patches (done below) |
| S5d | [#3955](https://git.oklabs.uk/BeFeast/okilum/issues/3955) | F4 Source-mode RTL/BiDi (9) + F9 Wrapping/frame cost re-measurement on v1.0.0 (13) — 22 patches (done below) |
| S5e | [#3956](https://git.oklabs.uk/BeFeast/okilum/issues/3956) | Deferred 6 Read/mixed patches (`0141`, `0142`, `0144`, `0145`, `0146`, `0159`) — done below |
| S5f | [#3957](https://git.oklabs.uk/BeFeast/okilum/issues/3957) | Final switch PR (one-way door, cross-family review): `vendor-setup.sh` → `9c586e3a`, GPUI 0.3.0 + 15 approved patches, Cargo, B1–B4, Live Preview `editor_host` |

## Slice S5a: clipboard, paste and search (F6 + F10), 2026-12-16

S5a (#3952) rebased all 9 patches in F6 (`0013`, `0081`, `0082`, `0083`, `0099`,
`0143`) and F10 (`0034` input half, `0130`, `0131`) onto GPUI Kit v1.0.0
`9c586e3a` in strict numeric order on top of the 82 Read-side diffs in
`scripts/patches-kit-1.0/`. The staged stack now holds **90 diffs** (82 Read +
8 input-only; `0034` now carries both its Read and input halves).

What upstream v1.0.0 already covers, and what changed against upstream's design:

- **Exact clipboard & ABA protection (`0013`, `0081`, `0083`).** Upstream v1.0.0
  has `PasteTarget` (`document_revision` + `selections`) for async web clipboard
  reads, but no `ExactClipboardProvider`, `ClipboardPasteEvent`, `PasteMode` or
  `PasteContext`. Rebased `0013` removes all dependency on the retired
  `projection` module and guards async paste with `ClipboardSession` +
  `(PasteTarget, cursor_line_end_affinity, ime_marked_range)`, invalidating on
  every text, selection, direction, affinity, IME, readonly/disabled, focus,
  window or provider transition. `0081` adds `read_text_now` and stops
  invalidating on window activation / `on_focus` (#1602); `clipboard_newlines`
  from `0046` wires into `apply_exact_paste` in S5b (#3953). `0083` adds
  `PasteMode`, `PasteContext`, `read_paste_now`, `paste_with_mode` and
  `source_offset_for_point` (returning `None` before `last_bounds`/`last_layout`
  exist).
- **Non-macOS clipboard shortcuts (`0082`, `0099`).** Upstream v1.0.0 still lacks
  `shift-insert` (`Paste`) and `ctrl-insert` (`Copy`) on non-macOS; both are
  carried with `gpui::test` regressions.
- **Full-row `SharedString` allocation (`0143`).** Upstream v1.0.0 added
  windowed cell shaping for lines `>= WINDOWED_LINE_MIN_BYTES` (2048 B), but
  the full-row shaping path (`element.rs`) still allocates an intermediate
  `String` (`line_text[range.clone()].to_string().into()`). Rebased `0143`
  carries `source_row_text` using `SharedString::new(text)` and tests both the
  2+ MiB conversion directly and an actual layout frame below 2048 B.
- **Unicode case-insensitive search (`0034` input half).** Upstream v1.0.0
  still uses `AhoCorasick::ascii_case_insensitive` in `input/editor/search.rs`
  and added `whole_word` overlapping match filtering (#4760, `3464dc10`).
  Rebased `0034` switches `SearchMatcher` to `regex::Regex` while preserving
  overlapping `whole_word` scanning via `find_at` (all 10 upstream
  `input::search::tests` pass alongside the new Unicode case-folding test).
- **External search presentation & worker find results (`0130`, `0131`).**
  Upstream #2533 (`fb26e617`) added `SearchSession::active` / `is_active()` and
  already gates `element.rs::layout_search_matches` on `is_active()`, so the
  `element.rs` production hunk of `0130` was dropped. Rebased `0130` keeps
  `SearchSession::external_presentation`, `set_external_search_presentation`,
  the `overlay.rs` suppression that prevents an LSP overlay mount from calling
  `panel.hide_with_focus` and stealing host focus, and `search-panel`'s
  `debug_selector`. `0131` carries `select_external_search_match` and
  `set_external_search_results` (keeping `session.active` in sync).

Verification (Kit `9c586e3a` + GPUI 0.3.0, Rust 1.100.0, Linux build slot,
`okilum-slot run --label kit-1.0-s5a --source-dir "$PWD" -- bash scripts/gpui-kit-1.0-read-check.sh --test`):

- all 90 diffs apply cumulatively on v1.0.0 `9c586e3a`;
- `cargo check --locked --tests -p gpui-base -p gpui-component` passes with
  default features and with `gpui-component/tree-sitter-languages`;
- all Read-side suites pass, plus all 24 S5a tests:
  - `input::clipboard::tests::projection_clipboard_busy_preserves_first_and_aba_cancels` (`0013`)
  - `input::state::tests::projection_exact_async_paste_preserves_text_and_rejects_aba` (`0013`)
  - `input::search::tests::*` (12 tests: 10 upstream + `0034` `unicode_case_insensitive_search_matches_non_ascii_and_whole_word` + `0131` `worker_external_search_results_install_and_select_without_rescanning`)
  - `input::state::tests::exact_paste_in_command_lands_before_the_activation_is_recorded` and `exact_async_paste_survives_activation_and_cancels_on_deactivation` (`0081`)
  - `input::state::tests::shift_insert_pastes_on_non_macos` (`0082`)
  - `input::state::tests::paste_with_mode_passes_context_and_source_offset_for_point_gates_on_layout` (`0083`)
  - `input::state::tests::ctrl_insert_copies_on_non_macos` (`0099`)
  - `input::element::tests::external_search_paints_real_match_paths_without_an_open_strip` and `input::overlay::tests::external_search_keeps_its_session_and_host_focus_when_lsp_mounts` (`0130`)
  - `input::element::row_copy_tests::*` (3 tests, `0143`).

## Slice S5b: source text, history, newlines, IME and typed-text (F5 + F7), 2026-12-16

S5b (#3953) resolved all 15 patches in F5 (`0007`, `0046`, `0061`, `0062`,
`0087`, `0108`, `0118`, `0138`) and F7 (`0012`, `0042`, `0052`, `0075`, `0086`,
`0088`, `0106`; `0146` stays in S5e) on GPUI Kit v1.0.0 `9c586e3a` in strict
numeric order. The staged stack now holds **97 diffs** (82 Read + 8 S5a + 7 S5b):

- **7 rebased** (`0046`, `0061`, `0062`, `0086`, `0087` incorporating `0138`,
  `0088`, `0106`), plus S5a's `0081` updated to wire `0046`'s
  `clipboard_newlines` into `apply_exact_paste` (and `0082`/`0099` test-tail
  context refreshed).
- **5 dropped as upstream-covered in v1.0.0**:
  - `0007` — upstream [#2986](https://github.com/longbridge/gpui-kit/pull/2986)
    (`d88fc052`): CRLF `cursor_boundary`, non-macOS `ctrl-home`/`ctrl-end`/
    `ctrl-shift-home`/`ctrl-shift-end`, and
    `textarea_cursor_treats_crlf_as_one_newline`.
  - `0012` — upstream [#3827](https://github.com/longbridge/gpui-kit/pull/3827)
    (`6309631a`): `element.rs` tracks `state.ime_anchor` and calls
    `window.invalidate_character_coordinates()` when the focused caret or
    origin moves (`a_focused_input_reports_a_moved_caret_to_the_platform`).
  - `0075` — upstream [#3643](https://github.com/longbridge/gpui-kit/pull/3643)
    (`5bece8fc`): covers both Read-side and input (`cancel_mouse_gesture`,
    `observe_window_bounds`, `observe_window_activation`, `MouseExitEvent`,
    capture `MouseMoveEvent` without Left).
  - `0108` — `checked_native_range` was projection-only; upstream
    `RopeExt::offset_utf16_to_offset` already uses O(log n) `utf16_to_byte_idx`
    and [#3887](https://github.com/longbridge/gpui-kit/pull/3887) (`d739ad29`)
    added chunk-local `previous_grapheme_boundary`/`next_grapheme_boundary`
    without flattening (`test_cursor_moves_and_deletes_whole_graphemes`).
  - `0118` — `SourceText`/`SourceStamp` move to `okilum-shell-editor` in S5f;
    upstream [#3751](https://github.com/longbridge/gpui-kit/pull/3751)
    (`73cbcf72`) provides `InputEditsEvent` (`edits() -> &[(InputEdit, Rope)]`)
    emitted before `InputEvent::Change`, plus public `text() -> &Rope`
    (`test_last_input_edits_*`).
- **2 retired to Live Preview `editor_host` (S5f)**: `0042`
  (`projection_mouse_hold`) and `0052` (`projection_lease_release`) have zero
  non-projection behaviour; holding projection during pointer gestures moves to
  Okilum's `editor_host` per [`gpui-kit-1.0-live-preview-plan.md`](gpui-kit-1.0-live-preview-plan.md).
- **1 folded**: `0138` (rope-indexed validation and selection clipping for
  `replace_source_edits`) is folded directly into rebased `0087`.

What changed against upstream v1.0.0's design in the 7 rebased diffs:

- **Document newlines (`0046` + `0081` wiring).** Adds `input/document_newlines.rs`,
  `document_newlines(bool)`, `insertion_newline()` and `clipboard_newlines()`,
  wired into `enter()` (single cursor, multi-cursor and v1.0.0 bracket-split,
  adjusting cursor placement by `newline.len()`), `insert_clipboard()`,
  `paste_exact()` and `0081`'s `apply_exact_paste()`.
- **Leading UTF-8 BOM guard (`0061`).** Adds `keep_leading_bom(bool)`,
  `exact_replacement` and `after_leading_bom()` guarding
  `replace_text_in_range()` and `replace_and_mark_text_in_range()` while
  keeping `set_value()`/`replace_all()` exact.
- **Edit history hand-off (`0062`).** Adds opaque `EditHistory` (re-exported in
  `gpui-component::input`), `take_edit_history()` and `restore_edit_history()`
  using v1.0.0's `selected_range()`, `is_selection_reversed()` and
  `set_selected_range_with_direction()`.
- **IME settle window (`0086`).** Adds `ime_committed_at`, `ime_settle`,
  `set_ime_settle()`, `ime_composing()` (delegating to upstream `is_composing()`),
  and `ime_settling()`, wired into `enter()` (suppressing completion menu,
  bracket-split and auto-indent), `unmark_text()`, `replace_text_in_range()`
  (both single- and multi-line commit paths) and `indent.rs::on_action_indent_inline`.
- **Grouped source edits (`0087` + `0138`).** Rebased onto v1.0.0's
  `replace_text_in_ranges()` + `UndoManager` transactions (no custom `group`
  field in `undo_manager.rs`), validating and clipping directly on `Rope`
  without `to_string()` (`0138`), recording the caller's target selection for
  Redo, and exposing `completion_active()`.
- **Typed-text hook (`0088`).** Adds `TypedText`, `TypedEdit`, `TypedTextHook`
  (re-exported in `gpui-component::input`), `set_typed_text_hook()`,
  `revert_typed_autoformat()` (keyed on `document_revision` instead of retired
  `SourceStamp`) and `run_typed_text_hook()`. Suppresses v1.0.0's built-in
  `auto_close_target()` and `skip_over_target()` while `typed_hook_busy` so an
  `insert_typed: true` hook does not double-close delimiters.
- **Caret visual edge (`0106`).** Adds `LastLayout::document_revision` and
  `InputBaseState::is_caret_on_visual_edge(bool)` over v1.0.0's `display_map`.

Verification (Kit `9c586e3a` + GPUI 0.3.0, Rust 1.100.0, Linux build slot,
`okilum-slot run --label kit-1.0-s5b --source-dir "$PWD" -- bash scripts/gpui-kit-1.0-read-check.sh --test`):

- all 97 diffs apply cumulatively on v1.0.0 `9c586e3a`;
- `cargo check --locked --tests -p gpui-base -p gpui-component` passes with
  default features and with `gpui-component/tree-sitter-languages`;
- all Read-side and S5a suites pass, plus all 20 S5b tests (8 upstream-coverage
  probes + 12 new regression tests):
  - `textarea_cursor_treats_crlf_as_one_newline` (`0007` upstream #2986)
  - `a_focused_input_reports_a_moved_caret_to_the_platform` (`0012` upstream #3827)
  - `test_cursor_moves_and_deletes_whole_graphemes` (`0108` upstream #3887)
  - `test_last_input_edits_*` (5 tests, `0118` upstream #3751)
  - `input::document_newlines::tests::*` (4 tests, `0046`)
  - `document_newlines_preserves_crlf_on_enter_and_paste` (`0046`)
  - `exact_paste_normalizes_newlines_when_document_newlines_enabled` (`0046` + `0081`)
  - `edits_never_land_before_a_leading_bom` (`0061`)
  - `edit_history_round_trips_undo_redo_and_selection_only_for_matching_text` (`0062`)
  - `ime_settle_guards_enter_and_tab_until_window_elapses` (`0086`)
  - `replace_source_edits_groups_multi_range_undo_redo_and_validates_rope_boundaries` (`0087` + `0138`)
  - `typed_text_hook_autoformats_and_backspace_reverts_only_autoformat` (`0088`)
  - `textarea_visual_edges_follow_wrap_resize_affinity_and_selection` (`0106`).

## Slice S5c: highlighting, folding, gutters, adornments, emoji and scroll anchors (F11 + F8), 2026-12-16

S5c (#3954) resolved all 20 patches in F11 (`0015`, `0032` input half, `0069`,
`0096` input half, `0122`, `0126`, `0181`) and F8 (`0014`, `0043-raw-layout`,
`0073`, `0080` input half, `0085`, `0104`, `0119`, `0123`, `0124`, `0134`,
`0136`, `0150`, `0169`) on GPUI Kit v1.0.0 `9c586e3a` in strict numeric order.
The staged stack now holds **104 diffs** (82 Read + 8 S5a + 7 S5b + 7 S5c;
`0032`, `0080`, `0096` now carry both their Read and input halves):

- **7 new rebased diffs** (`0015` incorporating `0069`, `0073`, `0126`, `0134`,
  `0136`, `0169`, `0181`), plus **3 existing Read-side diffs extended** with
  their input halves (`0032`, `0080`, `0096`), and S5a's `0143` context
  refreshed around `element.rs::shape_input_runs`.
- **1 dropped as upstream-covered in v1.0.0**:
  - `0124` — upstream [#2988](https://github.com/longbridge/gpui-kit/pull/2988)
    (`16a3051c`): `element.rs` gates `cx.notify()` on `geometry_changed`,
    `update_scroll_offset_parts` notifies only on change, and `on_scroll_wheel`
    notifies diagnostic dismissal (`test_noop_scroll_notifies_diagnostic_dismissal`,
    `test_cursor_layout_consumer_updates_after_selection`,
    `test_input_scroll_offset_notifies_only_on_change`,
    `test_input_does_not_invalidate_cached_parent_during_paint`).
- **1 folded**: `0069` (parallel-safe identity filtering and `overflow >= 1` in
  `attribution.rs`) is folded directly into rebased `0015`.
- **8 retired to Live Preview `editor_host` (S5f)**: the 4 pre-classified Live
  Preview anchor patches (`0043-raw-layout-scroll-anchor`, `0085`, `0104`,
  `0119`) plus 4 additional 100% projection-only patches verified to have zero
  non-projection behaviour (`0014` `projected_vertical_target`, `0122`
  `set_projected` container `prefix_hang`, `0123` `provider_adoption` /
  `prepaint_blocks` Find-return anchor, `0150` `FallbackAnchor` during pending
  Live Preview classification).

What changed against upstream v1.0.0's design in the rebased/extended diffs:

- **Native attribution (`0015` + `0069`).** Adds `input/attribution.rs`
  (re-exported in `gpui-component::input::attribution`), drops the retired
  `projection::SourceStamp` dependency in favour of `Identity::revision(u64)`
  keyed on v1.0.0 `document_revision`, and instruments `element.rs`
  (`layout_lines`, `editor_prepaint`, `editor_paint`, shape calls).
- **Initial highlighting pending status (`0032` input half).** Adds
  `InputHighlighter::is_pending()`, `TreeSitterInputHighlighter::pending` and
  `InputBaseState::{prepare_highlighting, highlighting_pending}` on top of
  v1.0.0's `HighlighterUpdate` (passing `input_edit: None`) and `parsed` flag.
- **Emoji font presentation (`0096` input half).** Adds `shape_input_runs` in
  `element.rs` (single-line, full-row and windowed-row shaping) and wires
  `font_presentation::font_runs` / `line_fragments` into
  `text_wrapper.rs::with_wrap_line` (`layout`, `styled` and inline-element
  fragments).
- **Batch folding wrapper (`0126`).** Upstream
  [#4028](https://github.com/longbridge/gpui-kit/pull/4028) (`6898b31c`) added
  `fold_all`, `unfold_all`, `fold_at_level`, `set_folded`, `fold_candidates`
  and `display_map.folded_ranges()`. Rebased `0126` shrinks to thin
  `InputBaseState::{set_all_folded, folded_ranges}` wrappers.
- **Line adornments (`0181`).** Upstream `LineDecoration` only paints fixed row
  bands and static SVG icons. Rebased `0181` adds
  `InputBaseState::{document_revision, set_line_adornments}` keyed on v1.0.0
  `document_revision` (replacing retired `SourceStamp`) and prepaints/paints
  revision-bound gutter overlays clipped to `input_bounds` in `element.rs`.
- **Top-line, zoom anchor, scroll-settled and clamped top anchor (`0073`, `0080`
  input half, `0134`, `0136`).** Rebased directly onto v1.0.0's `f64` scroll
  pipeline (`effective_scroll_y_f64`, `deferred_scroll_y_f64`,
  `resolve_vertical_scroll_f64`, `clamp_vertical_scroll_offset_f64`):
  `0073` adds `top_visible_line` and `scroll_line_to_top`; `0080` adds
  `InputBaseState::preserve_zoom_anchor` holding canonical source content-y
  across font-size changes; `0134` records `layout_scroll_y_f64` in prepaint
  and exposes `scroll_settled()`; `0136` adds `top_visible_line_offset` and
  in-frame clamped `scroll_line_to_offset`.
- **Keyboard page selection (`0169`).** Upstream v1.0.0 already scrolls on
  keyboard selection (`select_all_cursors_to_with_affinity` calls `scroll_to`)
  and resolves off-screen targets via `display_map.offset_to_display_row`.
  Rebased `0169` shrinks to `shift-pageup`/`shift-pagedown`
  (`SelectPageUp`/`SelectPageDown`), macOS `cmd-shift-home`/`cmd-shift-end`,
  and multi-cursor `select_page_up`/`select_page_down` handlers.

Verification (Kit `9c586e3a` + GPUI 0.3.0, Rust 1.100.0, Linux build slot,
`okilum-slot run --label kit-1.0-s5c --source-dir "$PWD" -- bash scripts/gpui-kit-1.0-read-check.sh --test`):

- all 104 diffs apply cumulatively on v1.0.0 `9c586e3a` (tree `c8d0cee9`);
- `cargo check --locked --tests -p gpui-base -p gpui-component` passes with
  default features and with `gpui-component/tree-sitter-languages` (zero warnings);
- all Read-side, S5a and S5b suites pass, plus all 15 S5c tests (5
  upstream-coverage probes + 10 new regression tests):
  - `input::attribution::tests::disabled_nested_and_overflow_controls` (`0015` + `0069`)
  - `prepare_highlighting_tracks_pending_state_across_sync_and_background_parse` (`0032`)
  - `scroll_line_to_top_moves_requested_line_to_viewport_top` (`0073`)
  - `editor_zoom_anchor_keeps_anchored_line_in_place_after_font_size_change` (`0080`)
  - `editor_emoji_presentation_uses_emoji_font_runs_for_shaping_and_wrapping` (`0096`)
  - `test_noop_scroll_notifies_diagnostic_dismissal`, `test_cursor_layout_consumer_updates_after_selection`, `test_input_scroll_offset_notifies_only_on_change`, `test_input_does_not_invalidate_cached_parent_during_paint` (`0124` upstream #2988)
  - `test_fold_all_and_fold_at_level` (`0126` upstream #4028)
  - `set_all_folded_and_folded_ranges_batch_fold_and_unfold_nested_candidates` (`0126`)
  - `scroll_settled_is_false_while_pending_or_unpainted_and_true_after_paint` (`0134`)
  - `clamped_top_anchor_preserves_subline_offset_and_clamps_after_fold` (`0136`)
  - `select_page_down_and_up_extend_selection_and_scroll_active_end_into_view` (`0169`)
  - `line_adornments_render_for_matching_revision_and_suppress_when_stale` (`0181`).

## Slice S5d: Source-mode RTL/BiDi and wrapping/frame-cost re-measurement (F4 + F9), 2026-12-16

S5d (#3955) resolved all 22 patches in F4 (`0036` input half, `0039` input half,
`0047`, `0051`, `0057`, `0065`, `0128`, `0147`, `0158`) and F9 (`0037`, `0045`,
`0054`, `0068`, `0127`, `0129`, `0135`, `0137`, `0139`, `0148`, `0156`, `0171`
input half, `0172`) on GPUI Kit v1.0.0 `9c586e3a` in strict numeric order.
The staged stack now holds **117 diffs** (82 Read + 8 S5a + 7 S5b + 7 S5c + 13
S5d):

- **13 new rebased diffs**:
  - **8 in F4**: `0036` (input half; `Cargo.toml` `unicode-bidi` already upstream
    [#4016](https://github.com/longbridge/gpui-kit/pull/4016) `b63a46f8`),
    `0039` (input half; `text_boundary.rs` already upstream
    [#4337](https://github.com/longbridge/gpui-kit/pull/4337) `9d3d707b`),
    `0047`, `0057` (reusing v1.0.0 #4016 `LineLayout::{align, row_x}` and
    incorporating `0171`'s `set_direction_exempt_lines -> bool` early return),
    `0065` (rebased onto v1.0.0 `reveal_row_f64_with_margins`), `0128`, `0147`,
    `0158`.
  - **5 in F9**: `0037` (opt-in `LayoutDiagnostics` without retired projection
    fields), `0045` (`logical_row_boundary` + `painted_row_boundary` for Home/End
    on wrapped BiDi rows), `0068` (`LastLayout::painted_cursor` +
    `InputBaseState::painted_cursor`), `0139` (streaming `LinesFrom` directly
    into `SumTree::from_iter`/`new_tree.extend` without staging `Vec<LineItem>`),
    `0156` (shrunk to one-pass `set_font_and_layout`/`set_layout`/`font_is` +
    `Relayout`/`last_relayout`).
  - Also refreshed `0106` context around `LastLayout::painted_cursor`.
- **7 dropped as upstream-covered in v1.0.0** (measured & verified on
  `okilum-build-nas`, slot 1):
  - `0127`, `0129`, `0135`, `0148`, `0171` (input half; popup half stays
    rebased), `0172` — covered upstream by
    [#4348](https://github.com/longbridge/gpui-kit/pull/4348) (`03d20784`):
    `LongLineCache` + `CellIndex` + `InputLine::Windowed` shapes and paints only
    the visible column window for monospace lines `>= 2048 B` (32× lower than
    the old 64 KiB threshold), reuses `CellIndex` across frames and edits via
    memcmp, and computes caret/hit-test lookups in O(1)/O(log N)
    (`long_monospace_lines_shape_only_their_visible_window`,
    `long_lines::tests::*`, `cell_index::tests::*`).
  - `0137` — covered upstream by
    [#2783](https://github.com/longbridge/gpui-kit/pull/2783) (`16274ece`):
    `LinesFrom` already streams lines from `Rope` chunks without per-row
    `slice_line` seeks (measured on `okilum-build-nas`: 160k-row load 119.09 ms,
    180k-row replace 137.17 ms).
- **2 retired to Live Preview `editor_host` (S5f)**:
  - `0051` — 100% Live Preview `projected_wrap_ranges`; probed on v1.0.0 that
    Source-mode `TextWrapper` already wraps RTL lines in strict ascending
    logical byte order (`[0..5, 5..10, …, 50..54]`).
  - `0054` — `pub(crate) RowMetrics` was variable-height groundwork for Live
    Preview (`0055-editor-tall-rows`, retired in S5f); Source mode has uniform
    `line_height` and v1.0.0 already provides `LastLayout::{row_extents, row_at,
    display_row_y}` on f64 scroll.

F9 same-host measurements on unpatched v1.0.0 + 104 staged diffs
(`okilum-build-nas`, slot 1, `kit-1.0-s5d-probe`):

- **`0139` (still fails budget on v1.0.0 → carried):** `size_of::<LineItem>() =
  48 B`; `update_lines` and `splice_row_ranges` still call
  `Vec::with_capacity(180_001)` = **8.24 MiB** (8,640,048 B, > 2 MiB budget).
  Rebased `0139` streams `LinesFrom` directly into `SumTree::from_iter` /
  `new_tree.extend`, removing the contiguous staging `Vec`.
- **`0156` (first-frame multi-wrap still fails on v1.0.0 → shrunk & carried):**
  On 20,000 soft-wrapped lines, v1.0.0 `prepaint` runs `ensure_text_prepared`
  (223.19 ms) + `set_font` (227.23 ms) + `on_layout_changed` (199.60 ms) =
  `version=3` (3 full wraps). Rebased `0156` collapses font + wrap width +
  wrapping indent into one `set_font_and_layout` call (`relayouts == 1`),
  dropping `SourceRows` (covered by #2783 `LinesFrom`) and `AsciiWrap` (covered
  by #3974 `514f243d`, #4572 `022aeaac`, #4573 `c64ed673` `MonospaceWidths`/
  `CharWidths` and #3691 `611b55e3` `WidthRange`/`WidthMeasurements`).

Verification (Kit `9c586e3a` + GPUI 0.3.0, Rust 1.100.0, Linux build slot,
`okilum-slot run --label kit-1.0-s5d --source-dir "$PWD" -- bash scripts/gpui-kit-1.0-read-check.sh --test`):

- all 117 diffs apply cumulatively on v1.0.0 `9c586e3a` (tree `1e140a97`);
- `cargo check --locked --tests -p gpui-base -p gpui-component` passes with
  default features and with `gpui-component/tree-sitter-languages`;
- all Read-side, S5a, S5b and S5c suites pass, plus all S5d upstream-coverage
  probes (`long_monospace_lines_shape_only_their_visible_window`,
  `long_lines::tests::*`, `cell_index::tests::*`,
  `a_paragraph_starts_at_the_edge_it_reads_from`,
  `text_wrapper::monospace::tests::*`, `text_wrapper::char_widths::tests::*`)
  and 17 new S5d regression tests:
  - `input::bidi_geometry::tests::*` (5 tests: `0036`, `0057`, `0158`)
  - `input::bidi_geometry::boundary_extension_tests::*` (2 tests: `0039`, `0047`)
  - `input::bidi_geometry::boundary_search_tests::*` (2 tests: `0147`)
  - `layout_diagnostics_counts_are_opt_in_and_track_layout_calls` (`0037`)
  - `logical_row_boundary_uses_logical_edges_on_bidi_rows` (`0045`)
  - `paragraph_direction_aligns_rtl_paragraphs_and_respects_exempt_lines` (`0057`)
  - `caret_margin_applies_only_in_the_direction_the_caret_moved` (`0065`)
  - `painted_cursor_tracks_last_painted_offset_until_next_paint` (`0068`)
  - `large_ascii_layout_does_not_allocate_full_bidi_levels` (`0128`)
  - `bulk_row_tree_streaming_preserves_geometry_for_crlf_unicode_and_splices` (`0139`)
  - `first_frame_combines_font_width_and_indent_into_one_relayout` (`0156`).

## Slice S5e: 6 deferred Read/mixed patches, 2026-12-16

S5e ([#3956](https://git.oklabs.uk/BeFeast/okilum/issues/3956)) resolved all 6
deferred patches (`0141`, `0142`, `0144`, `0145`, `0146`, `0159`) onto GPUI Kit
v1.0.0 `9c586e3a` in strict numeric order. The deferred count in `status.tsv` is
now **0**, and the staged stack holds **121 diffs** (82 Read + 8 S5a + 7 S5b +
7 S5c + 13 S5d + 4 S5e):

- **4 rebased / redesigned**:
  - **`0141-highlighter-background-retirement.diff`** — redesigned directly on
    top of upstream [#4431](https://github.com/longbridge/gpui-kit/pull/4431)
    (`276edd5d`) `drop_in_background` (the dedicated `"syntax-tree-drop"`
    thread) instead of carrying `RetiredSyntax` or spawning on GPUI's
    `BackgroundExecutor`. Upstream #4431 already sends rejected results and
    dropped `SyntaxHighlighter` instances to `drop_in_background`, but accepted
    publication in `apply_background_tree` still dropped the replaced `Tree`,
    `injection_layers`, `deferred_injections` and `combined_entries` on the UI
    thread. Rebased `0141` replaces them via `replace_injections` and offloads
    the replaced owners to `drop_in_background`.
  - **`0144-highlighter-abandoned-output-retirement.diff`** — redesigned on
    upstream's `pub(super) fn drop_in_background`. Wraps the background parse
    task's `(Tree, ComputedInjections, Vec<FoldRange>)` output in
    `BackgroundParseResult` so cancelling the foreground awaiter before `.await`
    polls retires the completed output off the UI thread without cloning a
    `BackgroundExecutor`.
  - **`0146-nonowning-focused-input.diff`** — rebased both halves together as
    one coherent patch: `WeakInputState` + `AnyInputState::downgrade` in
    `crates/component/src/input/{state.rs,mod.rs}`, non-owning
    `WindowState::focused_input: Option<WeakInputState>` in `root.rs`, lazy
    upgrade/cleanup in `window_ext.rs` and `menu/context_menu.rs`, and full
    4-input-kind release verification in `input/input.rs` (including modal
    dialog focus handoff).
  - **`0159-popup-ui-viewport-clamp.diff`** — rebased the Kit side in
    `crates/component/src/menu/popup_menu.rs`: defaults `scrollable: true` so
    menus with `<= 20` items still clamp in short or zoomed viewports, and
    clamps both the rem-scaled default and any explicit `max_height` against
    `(window.viewport_size().height - px(16.)).max(px(0.))`. `Root::add_overlay`
    is dropped because v1.0.0 supersedes it with
    `gpui_base::Root::register_plugin` (`RootPlugin`), which
    `okilum-shell-kit::ui_zoom` adopts in S5f (#3957). The `Window::set_ui_scale(1.5)`
    zoomed-viewport test variant (`oversized_menu_scrolls_inside_zoomed_viewport`)
    waits for S5f (#3957) once the approved GPUI 0.3.0 patch
    `docs/upstream/gpui-0.3.0-proposed-diffs/gpui/0003-window-ui-scale.diff` is
    wired in; the Kit staging check verifies viewport clamping on pristine GPUI
    0.3.0 with `oversized_menu_clamps_to_viewport_height_and_scrolls`.
- **2 dropped as upstream-covered in v1.0.0**:
  - **`0142-highlighter-post-debounce-snapshots.diff`** — covered upstream by
    [#4431](https://github.com/longbridge/gpui-kit/pull/4431) (`276edd5d`):
    `input_adapter.rs` already captures `(language, old_tree, injection_data)`
    after `PARSE_DEBOUNCE` (`large_file_rapid_edits_coalesce_and_match_fresh_parse_after_debounce`).
  - **`0145-highlighter-published-retirement.diff`** — covered upstream by
    [#4431](https://github.com/longbridge/gpui-kit/pull/4431) (`276edd5d`):
    `impl Drop for SyntaxHighlighter` already sends `tree`, `injection_layers`
    and `deferred_injections` to `drop_in_background`
    (`values_dropped_in_the_background_are_freed_on_another_thread`).

Verification (Kit `9c586e3a` + GPUI 0.3.0, Rust 1.100.0, Linux build slot,
`okilum-slot run --label kit-1.0-s5e --source-dir "$PWD" -- bash scripts/gpui-kit-1.0-read-check.sh --test`):

- all 121 diffs apply cumulatively on v1.0.0 `9c586e3a` (tree `7a8e2652`);
- `cargo check --locked --tests -p gpui-base -p gpui-component` passes with
  default features and with `gpui-component/tree-sitter-languages` (zero warnings);
- all Read-side, S5a, S5b, S5c and S5d suites pass, plus all S5e upstream-coverage
  and regression tests:
  - `large_file_rapid_edits_coalesce_and_match_fresh_parse_after_debounce` (`0142`, upstream #4431)
  - `values_dropped_in_the_background_are_freed_on_another_thread` (`0145`, upstream #4431)
  - `large2804_accepted_publication_retires_old_syntax_on_drop_thread` (`0141`, fail-before confirmed)
  - `large2804_cancelled_completed_output_retires_on_background` and `large2804_accepted_completed_output_keeps_publication_semantics` (`0144`, fail-before confirmed)
  - `focused_input_registry_tracks_focus_and_blur` and `focused_input_registry_ignores_input_removed_while_focused` (`0146`, fail-before confirmed)
  - `scrollable_menu_that_fits_has_nothing_to_scroll` and `oversized_menu_clamps_to_viewport_height_and_scrolls` (`0159`, fail-before confirmed).
