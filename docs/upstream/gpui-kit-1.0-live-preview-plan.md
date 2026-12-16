# Live Preview on GPUI Kit 1.0.0: contract check and rebase plan (#1814)

Slice 3 of [#1814](https://git.oklabs.uk/BeFeast/okilum/issues/1814)
([#3939](https://git.oklabs.uk/BeFeast/okilum/issues/3939)). It follows the
audit in [`gpui-kit-1.0-migration.md`](gpui-kit-1.0-migration.md) (#3937).
Nothing in the build changes here: `Cargo.toml`, `Cargo.lock` and
`scripts/patches/` are untouched, and `scripts/vendor-setup.sh --verify` stays
green on `928c3eb7`.

The contract comes from Oleg's decision of 2026-10-28 on #1814: at the Kit bump,
Live Preview leaves Okilum's projection patches and moves to the upstream
mechanisms, **`editor_host`** for rendering and **inline tokens** for atomic
inline objects. The option "projection only behind the main caret" was
rejected.

## Result

| Question | Answer |
|---|---|
| Does Kit 1.0.0 have the mechanisms? | Yes. `gpui_base::text::editor_host` ([#3580](https://github.com/longbridge/gpui-kit/pull/3580), with [#3754](https://github.com/longbridge/gpui-kit/pull/3754) foreground ranges, [#3842](https://github.com/longbridge/gpui-kit/pull/3842) caret affinity at soft wraps) and `InlineToken` / `InputContent` ([#3113](https://github.com/longbridge/gpui-kit/pull/3113)). |
| Do they cover Live Preview as is? | No. `editor_host` is a rendering boundary: Kit lays out a `BlockNode` tree and returns per-leaf geometry. The host owns the text, selection, caret painting, IME, undo, clipboard, scrolling and virtualization. Inline tokens exist only on `InputState` and `TextareaState`; `EditorState`, which Live Preview and Source mode use today, has no token API. |
| Does the contract hold for typing, selection, copy and undo/redo? | Yes, at the API level: the [probe](#probe-live-preview-on-editor_host), a host editor of about 300 lines on the public 1.0.0 API, passes in the build pool. It also shows that revealing markers on a press reflows the line under the pointer, so the host must hold its projection for a whole pointer gesture (today patches 0042, 0052, 0075). |
| Can today's Okilum build on Kit 1.0.0 + GPUI 0.3.0? | No. Four blockers, listed in [Throwaway build](#throwaway-build-of-okilum-on-kit-100--gpui-030). The last one is the patch stack itself: `okilum-shell-kit`, the crate every shell crate depends on, fails on missing patched Kit items, and Okilum's crates import about 80 such items in all, so a full Live Preview scenario on the real app cannot run before #3941. |
| What does #3941 rebase? | Of the 109 Kit patches that touch `input/`, 1 is upstream, 45 retire with the move to `editor_host` (41 in F1–F3 plus 4 Live Preview anchors in F8; their logic moves to Okilum code), and the other 63 are carried for `EditorState` (Source mode, Brain, logs, JSON, drafts) after a re-measurement on 1.0.0. See [Patch map](#input-and-editor-patch-map). |

## What Kit 1.0.0 gives Live Preview

### `text::editor_host`

The host hands Kit a `BlockNode` tree, the tree `TextView` renders. Text leaves
carry a host key (`Paragraph::with_leaf_key`, `CodeBlock::with_leaf_key`). Around
child prepaint the host calls `collect_leaf_geometry(decorations, f)` and gets
one `LeafGeometry` per key:

- `position_for_index`, `index_for_position`, `caret_for_position` /
  `position_for_caret` with `CaretAffinity` at soft wraps, `atom_at`,
  `bounds`, `line_height`, `caret_height`;
- indices are byte offsets into the leaf's text, each inline atom is one
  `U+FFFC`;
- `decorations` paints host ranges behind leaf text (selection, find matches);
- `RenderContext::with_foreground_ranges(key, ranges)` recolours text ranges
  (revealed Markdown markers) without changing layout;
- `RenderContext::with_image_source`, `on_link_click`,
  `with_code_block_highlighter`, `with_markdown_extensions` are per context,
  without globals. Task checkbox clicks (`on_task_toggle`, #3811) exist only
  on `TextView`; an `editor_host` host handles them from its own pointer
  events;
- `parse_markdown` is the Reader's parser.

Rendering goes through the Reader's renderer, so Live Preview and Read mode
draw the same blocks. That is the point of the decision. It also means Live
Preview inherits whatever the Read-side patch stack carries; #3940 is a
prerequisite of the switch, not a parallel track.

Kit leaves to the host, by design (`docs/ARCHITECTURE.md`, "Text Rendering
for External Components"): document identity and revisions, editing commands,
history, selection, focus, accessibility, native input and scrolling policy.
There is no visual-caret navigation API; Up/Down use
`position_for_caret` plus `index_for_position` at the next line. Only
prepainted leaves report geometry, so a virtualized block outside the viewport
has none.

### Inline tokens

`InputContent::with_token(range, InlineToken::new(id, text))` attaches atomic
spans to `InputState` / `TextareaState`. Edits keep them atomic, Undo/Redo
replay them, `Textarea::token(renderer)` draws them, `on_token_click` /
`on_token_hover` report them. The token API is generated only for
`InputMode` and `TextareaMode`. `EditorState` (code editor mode) has none,
and `install_tokens` drops tokens when `M::CODE_EDITOR` is set.

So tokens fit the small inputs: the Brain composer, search and command fields
with note or tag references. They do not make `EditorState` a Live Preview
surface. In Live Preview the atomic objects (tag pills, wiki links, task
boxes, images) are `BlockNode` inline atoms rendered by `editor_host`, with
`LeafGeometry::atom_at` for hits.

### What Live Preview needs and where it lives after the move

| Live Preview behaviour | Today (patched Kit) | Kit 1.0.0 | After the move |
|---|---|---|---|
| Concealed / revealed Markdown markers | `ProjectionProvider` in `EditorState` (0010, 0040, 0041, 0092) | none in input; leaf text is whatever the host projects | Okilum projects source → `BlockNode`, keeps the source ↔ leaf byte map; markers near the caret go into the leaf with `with_foreground_ranges` |
| Rendered blocks (tables, code, images, tasks, quotes) | projection blocks (0055, 0058, 0063) | `BlockNode::render_with_id` | rendered by Kit; block press via host mouse handlers + `atom_at` |
| Typing, IME | `EditorState` input handler (0012, 0086, 0088) | host `EntityInputHandler`; `bounds_for_range` from `LeafGeometry` | Okilum host editor |
| Selection paint | projected selection (0011, 0036, 0039) | `collect_leaf_geometry` decorations; bidi rows paint disjoint spans | host ranges per leaf |
| Copy exact source | exact clipboard (0013, 0081, 0083, 0143) | host | host copies source bytes of the selection |
| Undo/redo, grouped edits | `EditorState` history (0062, 0087, 0138) | host | Okilum history over `SourceText` revisions |
| Source revision identity | `projection::SourceText` / `SourceStamp` in Kit (0118) | none | moves into an Okilum crate (`okilum-shell-editor`) |
| RTL paragraphs, bidi caret | `bidi_geometry.rs` (0036 … 0158) | global `LayoutDirection` only; per-paragraph RTL is Read patch 0064 | Read patches 0064/0066 rebased in #3940; host caret uses leaf geometry |
| 1 MiB notes | windowed rows, projected cache (0115, 0116, 0171) | host virtualization; only prepainted leaves report | host renders the visible blocks only |
| Tag pill, task box, quote lead mark, HR ornament | decoration slots (0155, 0173 … 0179) | none | Read-side slot patches rebased in #3940, so `editor_host` draws them |

## Probe: Live Preview on `editor_host`

[`gpui-kit-1.0-live-preview-probe/lp_contract.rs`](gpui-kit-1.0-live-preview-probe/lp_contract.rs)
is an outside consumer of pristine Kit 1.0.0 + GPUI 0.3.0, run by
[`run.sh`](gpui-kit-1.0-live-preview-probe/run.sh) as a Kit integration test
in a build slot:

```sh
okilum-slot run --label lp-probe --source-dir "$PWD" -- \
  bash docs/upstream/gpui-kit-1.0-live-preview-probe/run.sh
```

`live_preview_typing_selection_copy_undo_on_editor_host` owns the source
`# Title\nSome **bold** text`, projects each line to a keyed leaf with the
heading hash and `**` pairs hidden away from the caret, and installs its own
`EntityInputHandler` at paint:

1. both constructs conceal while the caret is elsewhere (leaf lengths 5 and 14);
2. a click maps `LeafGeometry::index_for_position` through the leaf map to
   source byte 10;
3. `X` typed through the platform input handler lands at that byte, and the
   IME bounds of the next byte move right;
4. a click inside the bold run reveals its markers (leaf = whole line);
5. a drag on the heading reveals `# ` and Ctrl+C copies the exact source bytes;
6. a selection across the concealed bold copies `**bold**`;
7. Undo restores the source and the concealed projection, Redo replays it.

`inline_tokens_survive_typing_undo_redo_and_copy` puts `#tag` as a token into a
`TextareaState`, types after and before it (the token shifts 4..8 → 6..10),
then checks that Undo, Redo and Select All + Copy keep it.

**Result, 2026-12-16, Kit `9c586e3a` + GPUI 0.3.0, Rust 1.100.0, Linux build
slot: both tests PASS** (`test result: ok. 2 passed; 0 failed`; build and run
287 s on a cold target). Probe output:

```text
probe: concealed leaf lengths {1: 5, 2: 14}
probe: reveal caret 16..18, leaf lengths {1: 5, 2: 19}
probe: heading selection 2..5, leaf lengths {1: 7, 2: 15}
probe: copied Some("Tit")
probe: copied across bold Some("me **bold** ")
probe: tokens after undo ("see #tag now!", [4..8])
probe: tokens after redo ("I see #tag now!", [6..10])
probe: token copy Some("I see #tag now!")
```

So the public 1.0.0 API carries typing through the platform input handler,
hit-testing, IME bounds, selection decorations, marker reveal by foreground
ranges, exact-source copy and host Undo/Redo, without any Okilum patch. The
output also shows the first thing the host editor must solve. A press that
moves the caret into a construct reveals its markers in the same gesture, so
the leaf reflows under a pointer that has not been released: the click inside
`**bold**` became the selection 16..18, and the drags ended a few bytes short
of their targets (2..5 instead of 2..7, and before `text`). Today patches
0042, 0052 and 0075 keep the presentation still for the length of a pointer
gesture. On `editor_host` that is host code: hold the projection (reveal
state) from mouse down to mouse up and hit-test against the geometry of the
frame the press landed on. The probe asserts only the source-level outcome
(the copied bytes equal the selected source), so it passes with this
behaviour. The host editor in #3941 needs a scenario for it; see
`live-preview-select-across-markers.yaml` below and the pointer note after it.

Tokens: one Undo removed only the last typed run (`I `), Redo replayed it, and
the token kept its identity and moved with the text. Select All + Copy gives
the token's text in place.

## Throwaway build of Okilum on Kit 1.0.0 + GPUI 0.3.0

A throwaway copy in a build slot pointed `vendor/gpui-component` at
`9c586e3a`, removed the `gpui-pre*` `[patch.crates-io]` entries and set
`gpui = "=0.3.0"` and `gpui_platform = "=0.3.0"` (default features off;
`font-kit`, `x11`, `wayland`, `runtime_shaders`). It then ran
`cargo check --keep-going` over the shell crates. Each blocker was worked
around in the copy to reach the next one:

| # | Blocker | Exact error | Fix in #3941 |
|---|---|---|---|
| B1 | `tree-sitter` version | `failed to select a version for tree-sitter`: Kit 1.0.0 needs `^0.27.2`, Okilum crates (`okilum-shell`, `-shell-text`, `-shell-viewers`, `okilum-t3`) ask for `0.26`; one `links` crate | bump the four manifests to `0.27` in the switch PR (the current pin needs 0.26, so not earlier) |
| B2 | `tree-sitter-mermaid` | `tree-sitter-mermaid =0.2.0` pins `tree-sitter-language =0.1.7`; tree-sitter 0.27.2 needs `^0.1.9` | `=0.3.1` or later (0.3.0 pins `=0.1.8`). New grammar: re-run `scripts/check-mermaid-highlight-native.py` and the Mermaid scenarios. Can be tried on the current pin first, since tree-sitter 0.26 accepts language 0.1.9 |
| B3 | `#[path]` includes into the Kit tree | `couldn't find file …/vendor/gpui-component/crates/base/src/input/bidi_geometry.rs` in `okilum-shell-kit` | Okilum compiles four patched Kit files by path: `input/bidi_geometry.rs` (shell-kit, shell-platform, 3 examples), `input/document_newlines.rs` and `text_boundary.rs` (okilum-shell), `text/table_wrap.rs` (viewers tests). Move them into Okilum crates before the switch; they are Okilum code |
| B4 | the patch stack | `okilum-shell-kit`: `unresolved import gpui_component::input::projection`; `gpui_base::text::{BlockquoteDecoration, BlockquoteLeadMark, Gradient, GradientBar, HorizontalRule, HrOrnament, LinkMarker, OrnamentGlyph, TagDecoration, TaskBox}`; `TextDecorations`; `gpui_base::text::layout_counters` | the rebase itself. Every shell crate depends on `okilum-shell-kit`, so rustc stops there. The static count below is the rest of the surface |

Not blockers: with B1–B3 worked around, dependency resolution succeeds and
GPUI 0.3.0, `gpui_platform` 0.3.0 and Kit 1.0.0 check cleanly; non-shell crates
(`okilum-pdf`, `okilum-sync`, `okilum-t3`, `okilum-paste`,
`okilum-shell-editor`, …) check without errors. GPUI 0.3.0 still pulls the
`gpui-pre-{scheduler,sum-tree,util,shared-string,http-client,wgpu}` 0.3.16
helper crates, so the `[profile.dev.package]` opt-level entries need the new
names (`gpui`, `gpui_platform`) beside `gpui-pre-sum-tree`. The Rust pin
(`1.100.0`) builds GPUI 0.3.0. Kit 1.0.0 has no `rust-toolchain.toml`, so a
Kit checkout outside this repository builds with the host default; on the pool
that default lacks the stabilised `trim_prefix_suffix` that `gpui-macros 0.3.0`
uses. `run.sh` therefore sets `RUSTUP_TOOLCHAIN` from our pin.

Static surface beyond the first failing crate (every `use gpui_component::…` /
`gpui_base::…` in `crates/`, checked by name against Kit 1.0.0 public items):
88 of 290 imported paths are absent, about 80 after removing names my scan
misses (trait methods, `IconName` variants, `Default`):

- `input::projection` — 36 items (`SourceText`, `SourceStamp`,
  `SourceSnapshot`, `SourceByte`, `ProjectionProvider`, `ConcealBias`, …) in
  okilum-shell, -shell-brain, -shell-text, -shell-viewers;
- `input::clipboard` — 6 (`ExactClipboardProvider`, `ClipboardReadRequest`,
  `PasteMode`, …); `input::attribution`; `TypedText`, `TypedTextHook`,
  `TypedEdit`, `EditHistory`, `FocusMode`, `wrap_ascii_line`;
- `text` — 22 (the decoration slot types above, `CodeBlockLanguageFn`,
  `LinkPresentation`, `TextSecondaryPress`, `TableCellPress`,
  `TableSecondaryPress`, `LinkSecondaryPress`, `merge_touching`,
  `gradient_run_color`), all Read-side (#3940);
- `GlobalState::{record_native_overlay, native_overlays,
  begin_native_overlays}` (0078), `TextSelection::preserve_on_pointer_down`,
  `Root::render_dialog_layer`.

`EditorState` methods added by the stack: 48. Kit 1.0.0 has one of them
(`folded_ranges`). The most used are `source_stamp` (191 call sites),
`replace_source_range` (54), `source_snapshot` (40), `layout_diagnostics` (37),
`set_projection_provider` (36), `presentation_epoch` (34), `top_visible_line`
(31), `ime_composing` (24), `take_layout_frames` (21).

## Input and editor patch map

109 of the 187 Kit patches touch `crates/*/src/input/`. Families, with what
Kit 1.0.0 already has and what happens in #3941. "Retire" means the patch is
not rebased: its behaviour moves into the Okilum host editor over
`editor_host`, and the patch is deleted in the switch PR. "Carry" means it is
rebased for `EditorState`, which stays for Source mode, Brain source input,
JSON / code drafts, logs and table cells.

| Family | Patches | Kit 1.0.0 has | #3941 |
|---|---|---|---|
| F1 Projection core and projected wrapping (local `projection.rs`, `projection_layout.rs`, `projected_cache.rs`) | 0010 0011 0017 0023 0038 0044 0048 0050 0089 0090 0091 0092 0094 0103 0115 0116 0117 0185 (18) | nothing; `editor_host` renders host blocks instead | retire. The source ↔ presentation logic is already Okilum's (`okilum-shell-text::source_presentation`, about 11 k lines) and moves from `ProjectionProvider` to a `BlockNode` builder with a byte map |
| F2 Marker policy, marker paint, decoration slots (`marker_paint.rs`) | 0035 0040 0041 0049 0056 0059 0112 0154 0155 0173 0174 0175 0176 0177 0179 (15) | `with_foreground_ranges`; no slot types | retire the input side. The `text/` halves of 0155 and 0173–0179 are Read-side and rebase in #3940, so `editor_host` paints the same slots |
| F3 Rendered blocks, block press, tall rows, task release | 0055 0058 0060 0063 0067 0071 0105 0121 (8) | `BlockNode` rendering, `atom_at` (task toggle only on `TextView`) | retire; the host maps a click on a task marker to a source edit |
| F4 Bidi geometry (`bidi_geometry.rs`, RTL wrap and paragraphs) | 0036 0039 0047 0051 0057 0065 0066 0128 0147 0158 (10) | global `LayoutDirection`, `line_is_rtl_at` under a global RTL layout, bidi-aware selection paint in `text/` | carry for Source mode RTL (0036 0039 0047 0051 0057 0065 0128 0158) after `bidi_geometry.rs` moves to an Okilum crate (B3); 0066 is Read-side (#3940); 0147 is local-only |
| F5 Source text, revisions, history, newlines | 0007 0046 0061 0062 0087 0108 0118 0138 (8) | CRLF boundaries (0007 = #2986, drop); undo transactions with multi-cursor batches, `undo_group_interval`; ropey 2 | 0007 drop. Carry 0046 0061 (byte-exact save), 0062 (history hand-off on mode switch), 0087 0138 rebased onto 1.0.0 `UndoManager` transactions (`begin_transaction` is `pub(crate)`: a small public wrapper is an upstream candidate), 0108 (upstream candidate). 0118's `SourceText` / `SourceStamp` move to Okilum; `EditorState` keeps one hook that reports edits |
| F6 Clipboard and paste | 0013 0081 0082 0083 0099 0143 (6) | `Copy` / `Cut` / `Paste` actions, `paste_target` | carry; 0082 and 0099 apply to 1.0.0 as is |
| F7 IME, typed-text hook, pointer gestures, focus | 0012 0042 0052 0075 0086 0088 0106 0146 (8) | composition handling, `is_composing` | carry; 0146 is an upstream candidate |
| F8 Scroll and view anchors, find landing, typewriter / focus mode | 0014 0043 0073 0080 0085 0104 0119 0123 0124 0134 0136 0150 0169 (13) | f64 scroll (`set_scroll_y_f64`, `scroll_y_f64`), `visible_row_range`, `cursor_surrounding_lines`, `hit_test`, `range_to_bounds` | carry 0014 0073 0080 0123 0124 0134 0136 0150 0169 for Source mode, rebased onto f64 scroll; 0043 0085 0104 0119 are Live Preview anchors and retire (the host keeps its own anchor) |
| F9 Wrapping and frame cost for long lines and large notes | 0037 0045 0054 0068 0127 0129 0135 0137 0139 0148 0156 0171 0172 (13) | rewritten `text_wrapper/` (`char_widths`, `monospace`, `wrap_width`, `measurements`), `long_lines.rs` | re-measure first. Carry only the patches whose budgets fail on 1.0.0 (`json-edit-entry-4mib`, `json-no-space-typing`, `scripts/benchmarks`); 0137 / 0139 are upstream candidates |
| F10 Search | 0034 0130 0131 (3) | `SearchMatcher`, `SearchSession` | carry 0034; 0130 0131 are upstream candidates, re-check against 1.0.0 search |
| F11 Highlighting, folding, gutters, adornments, attribution, emoji | 0015 0032 0069 0096 0122 0126 0181 (7) | `fold_all`, `set_folded`, `folded_ranges`; `LineDecoration` (row band + gutter icon) | carry 0015 0069 (attribution, local), 0032, 0096 (emoji, rides with the bump per 2026-10-28), 0122; 0126 shrinks to `fold_all`; 0181 needs a renderer `LineDecoration` lacks, so carry |

Totals: 1 drop, 45 retire (F1 18 + F2 15 + F3 8, and 4 in F8), 63 carry or
are re-measured. Retiring F1–F3 removes most of the 52 + 85 conflict
hunks in `element.rs` and `state.rs` from the rebase.

## Ordered plan

Each step leaves `main` releasable. Steps 1–3 work on the current pin.

1. **Move Okilum code out of the Kit tree (B3).** `bidi_geometry.rs`,
   `document_newlines.rs`, `text_boundary.rs` and `table_wrap.rs` become
   modules of Okilum crates; the `#[path]` includes go. Proof: unchanged
   behaviour, `cargo test` for the affected crates in the pool,
   `scripts/check-bidi-native.py`, `check-rtl-selection-native.py`,
   `scripts/verify live-preview-wide-table`.
2. **Own the source identity in Okilum.** `SourceText`, `SourceStamp`,
   `SourceSnapshot`, `SourceByte`, `EditDelta`, `SourceMutation` and
   `SourceMutationReason` move into `okilum-shell-editor`, and the Kit
   projection module re-exports or converts them. The Brain, text and viewer
   crates stop importing `gpui_component::input::projection` (about 200
   sites). Proof: Brain source tests, `verify` scenarios that save
   (`spelling-edit`, `editor-list-fence-extraction`).
3. **Try `tree-sitter-mermaid ≥ 0.3.1` on the current pin (B2).** If the
   grammar works with tree-sitter 0.26, land it alone; otherwise it moves into
   step 6. Proof: `scripts/check-mermaid-highlight-native.py`, Mermaid
   scenarios.
4. **#3938 approved.** GPUI 0.3.0 core and platform patches (UI scale,
   external drops, Wayland keymap guard, …) are prerequisites of any switch.
5. **#3940: Read-side patches on Kit 1.0.0.** Includes the decoration slots
   (0155, 0160, 0161, 0173–0179 `text/` halves), RTL paragraphs (0064, 0066)
   and link presentation, because `editor_host` renders through the same
   code. Done in a branch on 1.0.0; reviewed there.
6. **#3941 branch: switch and host editor.** On the #3940 branch:
   1. `Cargo.toml` → Kit 1.0.0 + GPUI 0.3.0, tree-sitter 0.27 (B1),
      `[profile.dev.package]` names;
   2. rebase the carried families in this order, because later ones build on
      earlier: F5 (history, newlines) → F6 (clipboard) → F7 (IME) → F11
      (highlighting, folding, emoji) → F8 (anchors, on f64 scroll) → F4
      (Source-mode RTL) → F10 → F9 (only what the budgets still need);
   3. write the Live Preview host editor in `okilum-shell-editor` /
      `okilum-shell`: `BlockNode` builder from `source_presentation`, the
      source ↔ leaf byte map, `EntityInputHandler`, selection decorations,
      caret paint from `position_for_caret`, Up/Down from geometry, copy of
      exact source, history over `SourceText`, block virtualization. The
      probe is its skeleton;
   4. delete F1–F3 and the retired F8 patches;
   5. run the acceptance set below, the full agent checks and the speed
      budget (#3942) before the PR; Oleg's word for the dependency switch.

Interim carry of the projection patches (switch first, move Live Preview
later) would rebase 41 patches and most conflict hunks only to delete them.
This plan does not do that. If the host editor slips, the fallback is to keep
the switch branch rebased on `main`, not to carry F1–F3.

## Acceptance scenarios

Live Preview is Edit mode (Ctrl+Shift+E from Read). Existing scenarios that
must pass unchanged on the switch branch:

| Behaviour | Scenario |
|---|---|
| typing in Live Preview, typed text visible | `acceptance/spelling-edit.yaml` (`type-mistake`), `acceptance/editor-list-fence-extraction.yaml` |
| undo in Live Preview | `acceptance/spelling-edit.yaml` (`undo-restores-mistake`) |
| keyboard selection and scroll | `acceptance/edit-keyboard-selection.yaml` |
| marker reveal at the caret | `acceptance/obsidianite-lp-marks.yaml` |
| rendered blocks | `acceptance/live-preview-wide-table.yaml`, `acceptance/editor-breaks.yaml`, `acceptance/code-badge-geometry.yaml`, `acceptance/blockquote-fixed-ornament.yaml` |
| inline atoms | `acceptance/obsidianite-tag-pill.yaml`, `acceptance/tag-theme-geometry.yaml`, `acceptance/obsidianite-task-box.yaml` (click toggles and saves) |
| fences and blank lines | `acceptance/fenced-code-edit-arrows.yaml`, `acceptance/fenced-code-edit-stability.yaml`, `acceptance/editor-extra-blank-lines.yaml` |
| paste | `acceptance/jira-copy-paste.yaml` |
| large documents | `acceptance/json-edit-entry-4mib.yaml`, `acceptance/json-no-space-typing.yaml` |

Native checks that cover Live Preview geometry and stay in the set:
`check-lp-markers-before-adoption-native.py`, `check-lp-reveal-anchor-native.py`,
`check-lp-rtl-wrap-native.py`, `check-lp-scroll-native.py`,
`check-ime-native.py`, `check-bidi-native.py`, `check-rtl-selection-native.py`,
`check-task-checkbox-native.py`, `check-smart-paste-native.py`,
`check-reader-undo-native.py`.

Missing today: copy of exact source from Live Preview, redo, undo of a
selection-replacing edit, and a selection across concealed markers. New
scenarios, to be added in #3941 before the host editor is written and run red
there first. They use only keys the runner has today (`keys`, `mods`, `type`,
`click_word`, `text`, `text_absent`, `vault_text`). The rig has no clipboard
assertion, so copy is proved by pasting and saving; `vault_text` compares the
saved file byte for byte. Redo is Ctrl+Y on Linux (Kit and Okilum key maps).

`acceptance/live-preview-copy-source.yaml`:

```yaml
# #3941: copy in Live Preview puts the exact Markdown source on the clipboard,
# including markers hidden at the time of the copy. Select the rendered line
# with the caret outside the bold run, copy, paste on a new line, save; the
# file holds the source line twice.
appearance: light
preferences:
  note_open_mode: read
note: |
  # Copy source

  Alpha **bold** omega
ready_text: Alpha bold omega
steps:
  - id: enter-edit
    keys: [e]
    mods: [ctrl, shift]
    text: Copy source
  - id: caret-on-line
    click_word: omega
  - id: line-start
    keys: [Home]
  - id: select-line
    keys: [End]
    mods: [shift]
  - id: copy
    keys: [c]
    mods: [ctrl]
  - id: new-line
    keys: [End, Return]
  - id: paste
    keys: [v]
    mods: [ctrl]
    text: Alpha bold omega
  - id: save
    keys: [s]
    mods: [ctrl]
    wait: 1.5
    vault_text:
      scenario.md: |
        # Copy source

        Alpha **bold** omega
        Alpha **bold** omega
```

`acceptance/live-preview-undo-redo.yaml`:

```yaml
# #3941: typing, a selection-replacing edit, Undo twice and Redo once in Live
# Preview. Each state is visible, and the saved file holds the redone text.
appearance: light
preferences:
  note_open_mode: read
note: |
  # Undo redo

  Kilo **lima** mike
ready_text: Kilo lima mike
steps:
  - id: enter-edit
    keys: [e]
    mods: [ctrl, shift]
    text: Undo redo
  - id: go-to-end
    keys: [End]
    mods: [ctrl]
  - id: type
    type: ' november'
    text: Kilo lima mike november
  - id: select-word
    keys: [Left]
    mods: [ctrl, shift]
  - id: replace-selection
    type: oscar
    text: Kilo lima mike oscar
    text_absent: november
  - id: undo-replace
    keys: [z]
    mods: [ctrl]
    text: Kilo lima mike november
  - id: undo-type
    keys: [z]
    mods: [ctrl]
    text: Kilo lima mike
    text_absent: november
  - id: redo
    keys: [y]
    mods: [ctrl]
    text: Kilo lima mike november
  - id: save
    keys: [s]
    mods: [ctrl]
    wait: 1.5
    vault_text:
      scenario.md: |
        # Undo redo

        Kilo **lima** mike november
```

`acceptance/live-preview-select-across-markers.yaml`:

```yaml
# #3941: word selection across a concealed bold run takes its markers along,
# and typing replaces the whole selection, markers included.
appearance: light
preferences:
  note_open_mode: read
note: |
  # Across

  Papa quebec **romeo** sierra tango
ready_text: Papa quebec romeo sierra tango
steps:
  - id: enter-edit
    keys: [e]
    mods: [ctrl, shift]
    text: Across
  - id: caret-in-quebec
    click_word: quebec
  - id: word-start
    keys: [Left]
    mods: [ctrl]
  - id: select-three-words
    keys: [Right, Right, Right]
    mods: [ctrl, shift]
  - id: replace
    type: X
    text: Papa X tango
    text_absent: romeo
  - id: save
    keys: [s]
    mods: [ctrl]
    wait: 1.5
    vault_text:
      scenario.md: |
        # Across

        Papa X tango
```

Pointer gestures need native proof too, because of the reflow the probe
showed. Today `drag` takes fixed coordinates, so a drag from one rendered word
into a concealed bold run needs a runner step that drags between two OCR
words. Add it to `scripts/verify.py` with its own check in the same PR, then a
scenario: click inside `**romeo**` (caret only, no selection), and drag from
`quebec` to `sierra` (selection `quebec **romeo** sierra`, checked by typing
over it and `vault_text`).

## Open points for #3941

- The host editor owns accessibility (AccessKit text) for Live Preview;
  `EditorState` provided it. It needs its own check.
- `editor_host` geometry is per frame and per prepainted leaf. Scroll anchors,
  find landing and zoom anchors for Live Preview are host code keyed to source
  bytes, not Kit rows.
- Source mode stays on `EditorState`, so switching modes hands the history and
  the selection from the host editor to `EditorState` and back (0062 today).
- Inline tokens are for the small inputs. Using them in the Brain composer
  (`#tag`, `[[note]]`) is a separate change after the switch.
