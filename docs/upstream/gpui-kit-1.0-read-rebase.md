# Read-side Kit patches on GPUI Kit 1.0.0 (#3940)

Slice 4 of [#1814](https://git.oklabs.uk/BeFeast/okilum/issues/1814)
([#3940](https://git.oklabs.uk/BeFeast/okilum/issues/3940)), after the audit
in [`gpui-kit-1.0-migration.md`](gpui-kit-1.0-migration.md) (#3937) and the
Live Preview plan in
[`gpui-kit-1.0-live-preview-plan.md`](gpui-kit-1.0-live-preview-plan.md)
(#3939). It lives on the staging branch `vendor/gpui-kit-1.0-read-rebase`.
The build does not change: the pin stays `928c3eb7`, `scripts/patches/` and
the Cargo files are untouched, and `scripts/vendor-setup.sh --verify` stays
green. The rebased stack sits beside the current one in
`scripts/patches-kit-1.0/`, one diff per patch under its original name, with
`status.tsv` recording what happened to every Read-side patch.

"Read-side" means every `scripts/patches/*.diff` with a hunk outside
`input/`: 97 patches, 78 of them Read-only and 19 mixed. A mixed patch is
split by file. Its non-input half belongs here, and its input half stays for
#3941.

## Check

```sh
# apply check, check --tests (default features and tree-sitter-languages)
# and the carried regression tests, build slot only
okilum-slot run --label kit-1.0-read --source-dir "$PWD" -- \
  bash scripts/gpui-kit-1.0-read-check.sh --test
# status tables below
python3 scripts/gpui-kit-1.0-audit.py --write-doc docs/upstream/gpui-kit-1.0-migration.md \
  --read-doc docs/upstream/gpui-kit-1.0-read-rebase.md
```

The apply check works the same way as `scripts/vendor-setup.sh`. It uses a
disposable git index on pristine v1.0.0 `9c586e3a`, runs `git apply --cached`
for each diff in name order, and works in `mktemp -d` behind a `trap`.

## Method

Each Read-side patch became one commit on the pin, restricted to its
non-input files (`git apply --exclude '*/input/*'`). The commits were then
cherry-picked in stack order onto v1.0.0. Each conflict was resolved against
what upstream does now. Where Kit already does the same thing, our side was
deleted instead of being carried, and the patch is marked `drop` with the
upstream PR. Each diff in `scripts/patches-kit-1.0/` is that commit's change
on top of the previous ones.

## Verification, 2026-12-16 (first pass)

Kit `9c586e3a` + GPUI 0.3.0, Rust 1.100.0, Linux build slot, `--test`:

- all 16 diffs apply cumulatively (tree `d8ec0ea5`);
- `check --locked --tests -p gpui-base -p gpui-component` passes with
  default features and with `gpui-component/tree-sitter-languages`, the
  features Okilum uses. Kit 1.0.0 dropped tree-sitter from the defaults, so
  the first check alone would not compile the highlighter diffs;
- regression tests pass: 0095
  `cached_participant_keeps_copy_and_unmount_clears_a_still_live_handle` and
  `empty_clear_is_silent_but_a_real_local_selection_clears_once`, 0140
  `large2804_background_snapshot_publication_does_not_compare_the_document`,
  0076 `negotiated_decorations_choose_exactly_one_set_of_controls`. The 0095
  cached-paint test failed on the first rebase, which had dropped the lease
  without opting in to `with_rendered_element` (copy text empty after the
  cached frame). It passes once the test opts in;
- the stack needs nothing from the input/editor patches. Cross-dependencies
  are listed under the deferred patches.

The other carried patches have no Kit test. Their regression tests are in
Okilum and run after the switch (#3941).

## Slice S4a: links and Markdown/HTML parsing, 2026-12-16

The 69 open text view patches are rebased in slices. S4a took the link
patches and the Markdown/HTML parser patches: 19 rebased (0018, 0029, 0030,
0042, 0070, 0084, 0114, 0125, 0149, 0162, 0163, 0164, 0165, 0166, 0167, 0168,
0170, 0184, 0188). 0025 (external link markers) stays open: its marker is an
inline-flow slot with fragment selection mapping, and on v1.0.0 it has to
become an upstream inline object, so it goes with the inline-flow slice.

To tell a covered fix from a missing one, the pin's regression tests were
first run, adapted to the 1.0 node model, on unpatched v1.0.0 (a probe module,
not shipped). Upstream passed 9 of the 22: inline `<br>` line starts, `&nbsp;`,
ordered-list start numbers, trailing blank lines in fences, inline HTML tag
pairing in paragraphs, table cells and headings, `<pre>` as a code block and a
quoted `>` in a tag. Those parts were dropped from their patches, with the
upstream PR in `status.tsv`. The other 13, and the new Kit tests written for
0168 and 0170, fail on v1.0.0, and the carried code makes them pass.

What changed against upstream's design:

- **Links.** Upstream now has a link hook (`TextView::link`), a
  pointer-following `link_tooltip` builder (#3793) and a hover colour (#4160).
  `LinkPresentation` (0018) applies in `NodeContext::link`, after the hook, and
  its tooltip is the fallback when the view has no builder. `on_link_hover`
  (0029) is still the only entry/exit callback. Upstream `Inline` has no
  element id, so the press that a release must match (0114) is owned by the
  `InlineState` and hitbox. The inert-link selection preservation of 0018
  calls `TextSelection::preserve_on_pointer_down_when`, which 0019 adds; it
  moves to 0019's slice.
- **Chunked parsing (0149).** v1.0.0 turns `math_flow` on in every parse, and
  the pin's chunker refused math, so it would never have cut a document. `$$`
  fences are now tracked the way code fences are, and the chunks parse inside
  upstream's parser panic guard (#4013).
- **0166 against upstream tag pairing.** Upstream pairs inline tags
  (#3178, #4263) but drops an unclosed one. A browser applies an unclosed tag
  to the end of its container, and so does the rebased 0166. Upstream's
  `inline_html_formatting_tags_pair_across_siblings` asserted the old
  behaviour; the diff changes that one assertion (`<strong>unclosed` is
  bold).
- **0165** sets `spread` on every item of a loose list instead of adding a
  list-level field to 17 upstream struct literals. Upstream only adds an empty
  child for an item's spread, which draws nothing: from 17 December to 0243 a
  loose list looked like a tight one (#4509).
- **0243** draws the paragraph gap between the items of a loose list and gives
  `<br>`s on lines of their own one line each; as text, n breaks took n + 1
  lines and a gap (#4510). Its tests measure heights, not only the parsed tree.
- **0244** gives the code block of an HTML `<pre>` its text to copy. Upstream
  parses `<pre>` itself since v1.0.0, and 0027 filled that text only for
  Markdown code, so these blocks had no Copy button (#4518).
- **0245** counts the arrow of an external link (0025) in the width of a table
  column. The column was measured from its text alone, so the arrow of its
  longest link went to a second line (#4520). It also gives the arrow the
  baseline of its line: an object without text falls back to the middle of the
  line, which made every line with an external link about 6 px taller.
- **0167** checks a CSS text colour against the theme background
  (`theme.colors.background`), where the pin guessed the page from the text
  colour.
- **Parts left for later slices**: the `<mark>` highlight decoration slot of
  0166 waits for 0155; the bare-HTML-text gap of 0168 (`document.rs`,
  `node.rs` layout) waits for the layout slice; the external-marker half of
  0188 waits for 0025.

Verification (Kit `9c586e3a` + GPUI 0.3.0, Rust 1.100.0, Linux build slot,
`scripts/gpui-kit-1.0-read-check.sh --test`):

- all 35 diffs apply cumulatively (tree `fade9ef8`);
- `check --locked --tests -p gpui-base -p gpui-component` passes with default
  features and with `gpui-component/tree-sitter-languages`;
- the first-pass regression tests pass, and so do the whole `gpui-base`
  suites around this slice: `text::format::markdown` (115 tests),
  `text::format::html` (27), `text::render_model` (1), `text::text_view` (89),
  `text::inline` (10) and `text::link_pointer` (4). They include the carried
  and new regression tests: `link_release_requires_a_live_matching_press`
  (0114), `inline_parser_*` (0125), `chunked_parse_*` with
  `chunked_parse_keeps_math_blocks_whole` (0149),
  `html_guard_matches_the_original_ascii_lowercase_scan` (0184),
  `test_trailing_break_adds_no_empty_line` (0162), `test_code_span_*` (0164),
  `test_list_spread_is_loose_list` (0165), `test_inline_html_unbalanced_tags`
  and `test_html_formatting_aliases` (0166), `test_table_header_needs_th_or_thead`,
  `test_css_text_colours`, `test_readable_colour_keeps_contrast`,
  `test_html_table_with_blank_lines_is_one_table`, `test_only_open_tables_join_blocks`
  and `test_inline_span_and_font_colour` (0167),
  `test_indented_code_keeps_partial_tab_columns`,
  `test_indented_code_in_a_block_quote_is_one_block` and
  `test_nested_image_alt_is_plain_text` (0168),
  `test_block_level_inline_html_marks_across_blank_lines` and
  `test_html_table_with_blank_lines_renders_inner_markdown` (0170),
  `render_model_writes_blocks_and_marks` (0163).

The Reader's Markdown conformance ratchet (`reader_markdown_conformance_tests`,
641 CommonMark / 660 GFM) needs Okilum built on v1.0.0 and runs in the switch
(#3941).

## Slice S4b: tables, 2026-12-16

S4b rebased the 5 table patches onto v1.0.0 on top of the S4a stack: 0022,
0023 (table overflow), 0024 (table wrapping), 0072 and 0102. `scripts/patches-kit-1.0/`
now holds 40 diffs (36 rebased, 4 apply as is); 45 Read-side patches remain open.

What upstream v1.0.0 already covers, and what changed against upstream's design:

- **Frame caching (0072).** Upstream already caches `TableData` (#3261,
  `dca2c369`, tested by `cloned_table_keeps_cached_table_data`) and max-content
  column widths (#3318 `ec6b87f5`, refined for images/custom cells in #3787
  `137070d7`, tested by `table_columns_cache_*`). All 12 upstream `node::tests::table*`
  and 11 `text_view::tests::table*` tests already passed on unpatched v1.0.0.
  The rebased 0072 extends upstream's `TableDataCache` to cache both
  `overflows: false` and `overflows: true` snapshots, and extends
  `TableColumnWidths` to cache the min-content column widths from 0024 beside
  max widths (keeping `custom_cells` re-measurement outside the lock).
- **Content wrapping (0024).** `unicode-linebreak = "0.1.5"` is already in
  v1.0.0's `crates/base/Cargo.toml` (so `Cargo.toml` is untouched), and
  upstream `InlineFlow::prepaint` already sets `WhiteSpace::Nowrap` on text
  fragments. `table_line_ranges` now uses upstream's `FlowItems` and
  `shaped_spans`, so code insets, scripts, images and inline objects are
  measured with the same shaping path as `line_ranges`, and `table_wrap` is
  part of `FlowLayoutKey`.
- **Overflow affordances (0022, 0023).** Upstream's unified `render_table`
  renders `table_actions` below the frame for both scroll and wrap layouts.
  The rebased 0022/0023 keep actions below when `!overflows` (preserving
  upstream's `table_actions_render_below_the_table`) and move them above the
  frame with persistent shadows (`table-shadow-left`/`right`), stripped clipped
  borders and the `table-scroll-track`/`thumb` indicator when `overflows`.
- **Table secondary press (0102).** Captures `Table::source` from the Markdown
  source span and attaches `on_table_secondary_press` to both scroll and
  non-scroll table frames, forwarded through `gpui-component`'s compat layer.
- **Stack ordering.** Inserting 0022–0102 at their numeric positions refreshed
  context lines in three later S4a diffs (`0114`, `0125`, `0167`).

Verification (Kit `9c586e3a` + GPUI 0.3.0, Rust 1.100.0, Linux build slot,
`scripts/gpui-kit-1.0-read-check.sh --test`):

- all 40 diffs apply cumulatively (tree `71f43ffe`);
- `check --locked --tests -p gpui-base -p gpui-component` passes with default
  features and with `gpui-component/tree-sitter-languages`;
- all first-pass and S4a suites pass, plus the table suites:
  `text::table_wrap::tests` (3), `text::node::tests::table` (13, including
  0072's `table_frame_cache_keeps_min_widths_and_overflow_data`),
  `text::inline_flow::tests` (33), and `text::text_view::tests` (92, including
  `table_overflow_reports_overflows_in_table_data`,
  `table_content_wrapping_exposes_cell_selectors_and_keeps_long_word_whole`
  and `table_secondary_press_reports_table_data_and_exact_source`).

Next slices: decoration slots (0155, 0160, 0161, 0173-0177, 0179), then RTL
and selection (0019, 0036, 0039, 0064, 0066, 0077, 0111).

## Slice S4c: decoration slots, 2026-12-16

S4c rebased the 9 decoration-slot patches (`0155`, `0160`, `0161`, `0173`,
`0174`, `0175`, `0176`, `0177`, `0179`) and completed the deferred `0166`
highlight-slot part onto GPUI Kit v1.0.0 `9c586e3a` on top of the S4b stack.
`scripts/patches-kit-1.0/` now holds 49 diffs (45 rebased, 4 apply as is); 36
Read-side patches remain open. None of the decoration slots exist in upstream
v1.0.0, so all 9 patches (plus 0166's highlight slot) are carried.

What changed against upstream's design:

- **Inline decoration painting (0155, 0177).** Upstream v1.0.0 `Inline::paint`
  splits background and foreground painting (`paint_background` → selection →
  `paint_foreground`) and uses `gpui::TextLayout` directly (before the RTL
  `AlignedLayout` slice). `painted_rows` now takes `&TextLayout`, link markers
  and tag pills paint before `paint_background`, and bold gradient glyphs paint
  after `paint_foreground`. In GPUI 0.3.0 `ShapedGlyph` is `Clone` rather than
  `Copy`, so `painted_rows` and `paint_gradient_glyphs` clone glyphs. Component
  `TextViewStyle` adds `decorations` (with `crates/component/tests/integration/theme_compat.rs`
  updated to match).
- **Highlight and italic slots (0161, 0166).** `TextDecorations::italic` applies
  in `mark_highlight` for plain italic only. `TextDecorations::highlight`
  replaces `node::default_highlight()` (`0xfef08a`, shared with
  `html::default_mark_color()`) before `mark_text_color` computes contrast.
- **List, blockquote, HR and task slots (0160, 0173, 0174, 0176, 0179).**
  `list_marker` applies after upstream's `refine_style(style.list_style())`.
  `BlockquoteLeadMark` (0174, simplified to fixed `!!` quads in 0179) paints in
  v1.0.0's `0.9 * body_font_size` blockquote left padding clamped to
  `line_height`. `TaskBox` (0176) paints inside v1.0.0's checkbox container
  while preserving upstream's `task_toggle` click handler, and applies
  `checked_task_text` + strikethrough on checked task paragraphs without muting
  nested unchecked lists.
- **Inline `#tag` pills (0177).** `inline_tag_ranges` runs on `mapped_inline`
  in `markdown.rs` so upstream source segments stay intact. Tag byte ranges are
  cached in `ParagraphRender` and `FlowText` / `InlineFlowItem::Text` (all
  invalidated via `RenderStyle`'s `TextViewStyle` equality check, which covers
  `decorations` and `primary`).
- **Parts deferred to later slices:** RTL link-marker and tag-pill rects
  (`AlignedLayout` / `rtl_selection_rects`) wait for `0064`/`0066`; the
  input/Live Preview halves of `0155`, `0173`, `0174`, `0175`, `0176`, `0177`
  and `0179` stay for `#3941`.

Verification (Kit `9c586e3a` + GPUI 0.3.0, Rust 1.100.0, Linux build slot,
`scripts/gpui-kit-1.0-read-check.sh --test`):

- all 49 diffs apply cumulatively (tree `497de2fe`);
- `check --locked --tests -p gpui-base -p gpui-component` passes with default
  features and with `gpui-component/tree-sitter-languages`;
- all first-pass, S4a and S4b suites pass, plus the decoration-slot suites:
  `text::decorations::tests` (11), `text::inline::issue3154_bold_gradient` (5),
  `text::format::markdown::tests::test_inline_obsidian_tags` (in the 116-test
  markdown suite), `text::node::tests::italic_slot_colours_plain_italic_only`,
  `highlight_slot_colours_default_marks_only`,
  `blockquote_lead_mark_never_appears_in_copied_text` and
  `tag_slot_colours_and_italicises_tags`.

Next slices: RTL and selection (`0019`, `0036`, `0039`, `0064`, `0066`, `0077`,
`0111`), then inline objects (`0025` + `0188` marker half) and the remaining
text-view core patches.

## Slice S4d: RTL and selection, 2026-12-16

S4d resolved the 7 RTL and selection patches (`0019`, `0036`, `0039`, `0064`,
`0066`, `0077`, `0111`) plus the deferred parts from S4a and S4c (`0018`'s
inert-link selection preservation and `0155`/`0177`'s RTL rectangles for
`paint_link_markers` / `paint_tag_pills`) onto GPUI Kit v1.0.0 `9c586e3a` on
top of the S4c stack. 5 patches were rebased (`0019`, `0064`, `0066`, `0077`,
`0111`) and 2 Read-side halves were dropped as upstream-covered (`0036`,
`0039`). `scripts/patches-kit-1.0/` now holds 54 diffs (50 rebased, 4 apply as
is); 8 Read-side patches are dropped, 6 deferred, and 29 remain open. All 5
selection files are now resolved (30/52 non-input files resolved).

What upstream v1.0.0 already covers, and what changed against upstream's design:

- **Dropped Read-side halves (`0036`, `0039`).** `unicode-bidi = "0.3.18"` is
  already in v1.0.0's `crates/base/Cargo.toml` (upstream #4016, `b63a46f8`),
  which was the only non-input hunk in `0036`. Upstream #4337 (`9d3d707b`)
  already classifies Hebrew letters and niqqud as `Word` in
  `crates/base/src/text_boundary.rs` (probed with `0039`'s
  `hebrew_word_and_niqqud_preserve_byte_ranges` on unpatched v1.0.0: PASS).
  Both patches' `input/` halves stay for `#3941`.
- **Control retention and inert links (`0019` + `0018`).** Upstream #4054
  (`401fc33f`) already clears `mouse_down_prepared` via `cx.defer`, and
  upstream `TextSelection` already has `ElementExt::keep_text_selection`
  (#3951). Rebased `0019` keeps `TextSelection::preserve_on_pointer_down` /
  `preserve_on_pointer_down_when` using `RefCell` lists swapped in
  `finish_registrations` (matching upstream's zero-write-per-frame design,
  #3407/#4756), wires `0018`'s inert-link preservation predicate in
  `inline.rs`, adds `TextViewState::retain_selection_on_layout` (extending
  v1.0.0's width-only `preserve_width_selection` to height changes as well),
  and materializes the final drag range on capture-phase `MouseUpEvent` (taking
  `painted_selection_points` when `TextSelectionLayer`'s capture `MouseUp`
  (#4436) ran first while `TextViewState::is_selecting` is still true).
- **RTL paragraphs, hit-testing and decoration rects (`0064`, `0066`, `0155`,
  `0177`).** Upstream #4337 (`9d3d707b`) already covers Hebrew `CharType::Word`
  in `text/selection.rs` (probed on v1.0.0: PASS), #3799 (`44a83318`) already
  paints RTL/BiDi selection rects via `selection_paint::visit` + `glyph_boxes`
  + `range_boxes`, and #4423 (`6f1aca47`) already sweeps non-monotonic RTL
  glyphs in `project_selection_lines`. Rebased `0064` right-aligns RTL
  paragraphs and headings in `node.rs` using `unicode_bidi::get_base_direction`
  (no dependency on `input::bidi_geometry`), adds `align` / `align_width` to
  `SelectionLayout` / `project_selection_lines`, and shifts hit-testing,
  `text_line_bounds`, `selection_edges`, `range_carets` and `painted_rows` by
  `aligned_row_left`. Rebased `0066` uses upstream's `glyph_boxes` for RTL
  hit-testing (`aligned_index_for_position`, `aligned_position_for_index`) and
  exposes `aligned_range_rects`, which `0155` (`paint_link_markers`) and `0177`
  (`paint_tag_pills`) now call on RTL lines.
- **Cancellation order and copy snapshots (`0077`, `0111`).** `0077` checks
  `selection_adapter.selecting_points(cx).is_none()` in `state.rs`
  `on_prepaint` and adds `InlineState::clear_selection` (clearing `selection`
  and `selection_rows`). `0111` adds `TextViewState::selected_text_as`,
  `document_source` and the `parsed_error` guard in `selected_text_in_format`
  (`displayed_source_copy` joins when `0009` is rebased).
- **Stack ordering.** Context lines were refreshed in `0114`, `0155`, `0174`,
  `0176` and `0177` so all 54 diffs apply in strict numeric order.

Verification (Kit `9c586e3a` + GPUI 0.3.0, Rust 1.100.0, Linux build slot,
`scripts/gpui-kit-1.0-read-check.sh --test`):

- all 54 diffs apply cumulatively (tree `3224dff2`);
- `check --locked --tests -p gpui-base -p gpui-component` passes with default
  features and with `gpui-component/tree-sitter-languages`;
- all first-pass, S4a, S4b and S4c suites pass, plus the S4d suites:
  `text_boundary::tests` (4), `text::selection::tests` (2),
  `text_selection::tests::project_selection_lines_handles_non_monotonic_rtl_glyphs`
  (extended for `TextAlign::Right`), `text::text_view::control_retention_tests`
  (5: `retained_selection_materializes_release_before_draw_and_select_all`,
  `preserve_on_pointer_down_and_inert_link_keep_selection`,
  `rtl_paragraph_aligns_right_and_selects_at_drawn_edge`,
  `rtl_double_click_and_link_hit_drawn_visual_positions`,
  `retained_selection_cancellation_clears_selecting_points_synchronously`), and
  `explicit_copy_formats_preserve_preference_selection_and_source`.

Next slices: inline objects (`0025` + `0188` marker half), search/source/copy
(`0008`, `0009`, `0023-utf8-ranges-source-click`, `0034`, `0187`, `0190`,
`0191`), code blocks and layout (`0016`, `0020`, `0024-document-end-space`,
`0027`, `0028`, `0031`, `0033`, `0053`, `0063`, `0074`, `0080`, `0096`, `0097`,
`0110`, `0113`, `0151`, `0152`, `0153`, `0180`, `0182`, `0183`).

## Slice S4e: code blocks, copy and search, 2026-12-16

S4e rebased the 9 code-block, copy and search patches (`0008`, `0009`, `0027`,
`0028`, `0033`, `0034` Read half, `0152`, `0183`, `0187`) onto GPUI Kit v1.0.0
`9c586e3a` in strict numeric order on top of the S4d stack, and wired
`displayed_source_copy` into `0111`'s `document_source()`.
`scripts/patches-kit-1.0/` now holds 63 diffs (59 rebased, 4 apply as is); 8
Read-side patches are dropped, 6 deferred, and 20 remain open (31/52 non-input
files resolved, including `markdown_ext.rs`).

What upstream v1.0.0 already covers, and what changed against upstream's design:

- **Search highlights and matching mode (`0008`, `0034`).** Upstream's
  `TextView::prepaint` already pushes `text_view_state` unconditionally onto
  `GlobalState`, so `0008`'s `text_view.rs` hunk was dropped. Upstream's
  `range_highlight.rs` is Markdown-only and has no query matcher or custom-part
  support, so `0008` keeps `set_search_query` / `search_status` /
  `step_search_match`, `MarkdownNode::{markdown_part, html_part, plain_part,
  render_part}`, HTML+Markdown `search_matches` and horizontal/vertical scroll
  geometry, but layers match backgrounds onto v1.0.0's `Inline::range_backgrounds`
  / `InlineFlowItem::Text::backgrounds` (no reshaping on step, RTL-safe).
  `0034` adds `set_search_case_sensitive` and Unicode case-insensitive regex
  matching (`regex = "1"` is already in v1.0.0 `crates/base/Cargo.toml`); its
  `input/editor/search.rs` half stays for `#3941`.
- **Exact original source copy (`0009` + `0111`).** `set_text_with_source`,
  `displayed_source_copy` revision tracking, `exact_source_selection` and
  verbatim `Copy` (without `.trim()`) preserve upstream's `set_text` append
  shortcut when `source` is `None`. `0111`'s `document_source()` now returns
  `displayed_source_copy.unwrap_or_else(|| self.source())`.
- **Code copy, lazy/prepared language and controls (`0027`, `0028`, `0033`,
  `0152`, `0183`).** `0027` adds `CodeBlock::copy_code()` and
  `exact_code_content` in `markdown.rs` (omitting non-code math blocks). `0028`
  adds `CodeBlockLanguageFn`, `TextView::code_block_language` (base + compat),
  `CodeBlock::is_fenced`, viewport-lazy language caching, highlight caching
  keyed by resolved language, and removes full `window.refresh()` from the
  table-overflow callback. `0033` adds off-UI-thread `prepare_code_languages`.
  `0152` and `0183` place non-scrolling code-block controls in a flex row beside
  wrapping code (falling back to explicit fence `lang` before lazy resolution)
  while preserving upstream's pinned sibling actions for `Overflow::Scroll` code
  blocks (`scrolling_code_block_keeps_wheel_from_the_list`).
- **Blockquote source copy (`0187`).** Inserts a blank `>` line between
  paragraphs in `BlockNode::Blockquote` `SelectedSource` copy so pasted
  blockquotes round-trip as separate paragraphs.

Verification (Kit `9c586e3a` + GPUI 0.3.0, Rust 1.100.0, Linux build slot,
`scripts/gpui-kit-1.0-read-check.sh --test`):

- all 63 diffs apply cumulatively (tree `c8268075`);
- `check --locked --tests -p gpui-base -p gpui-component` passes with default
  features and with `gpui-component/tree-sitter-languages`;
- all first-pass and S4a–S4d suites pass (including `text::format::markdown`
  with `test_code_copy_content_preserves_exact_line_endings_and_omits_math`,
  `text::text_view::tests` with `exact_source_copy_action_preserves_clipboard_whitespace`,
  `code_block_language_resolves_lazily_without_mutating_source`,
  `code_block_controls_sit_beside_code_without_overlapping`,
  `scrolling_code_block_keeps_wheel_from_the_list`, and
  `blockquote_lead_mark_never_appears_in_copied_text`), plus the 10 new S4e
  `state::tests` (`search_*`, `exact_source_*`,
  `prepare_code_languages_populates_cache_off_ui_thread`).

Next slices: preparation, scroll and large documents (`0016`, `0020`, `0023-utf8-ranges-source-click`,
`0024-document-end-space`, `0031`, `0053`, `0074`, `0080`, `0097`, `0180`), and
inline objects, presses and misc (`0025` + `0188` marker half, `0063`, `0096`,
`0110`, `0113`, `0151`, `0153`, `0182`, `0190`, `0191`).

## Slice S4f: preparation, scroll and large documents, 2026-12-16

S4f resolved the 10 preparation, scroll and large-document patches (`0016`,
`0020`, `0023-utf8-ranges-source-click` Read half, `0024-document-end-space`,
`0031`, `0053`, `0074`, `0080` Read half, `0097`, `0180`) onto GPUI Kit v1.0.0
`9c586e3a` in strict numeric order on top of the S4e stack: 9 rebased and 1
dropped (`0016`). `scripts/patches-kit-1.0/` now holds 72 diffs (68 rebased, 4
apply as is); 9 Read-side patches are dropped, 6 deferred, and 10 remain open
(34/52 non-input files resolved).

What upstream v1.0.0 already covers, performance measurements, and changes
against upstream's design:

- **Dropped (`0016-text-inline-position-index`).** Upstream #3070 (`c8155857`)
  already replaced `Inline::text_line_bounds` with an $O(\text{rows})$ wrapped-line
  walk, and #4423 (`6f1aca47`) already replaced selection projection
  (`project_selection` / `project_selection_lines`) with an $O(\text{rows})$
  wrapped-row walk (probed on v1.0.0: `row_projection_matches_the_character_walk`
  passes). `InlineGeometry` was internal to `text/` with no Okilum callers.
- **Large-document measurement & idle shape-ahead (`0053`, `0074`).** Probed on
  unpatched v1.0.0 + S4e before carrying: opening a 600-block document with
  `WideMonoTextSystem` + `record_shaped_lines` shaped **600 / 600** distinct
  blocks on the first frame because upstream `TextViewState` still creates
  `ListState::new(...).measure_all()` unconditionally, and `document.rs` has no
  idle pre-shaper. Rebased `0053` switches >400-block documents to visible-only
  measurement with estimated block heights restored across width changes (shaping
  only the visible band on open, `< 200` of 600 blocks). Rebased `0074` adds
  `ShapeAhead` in `document.rs`, updated for v1.0.0's `BlockNode::Surface` and
  `BlockNode::Custom` variants and GPUI 0.3.0's blanket `impl<T: Element>
  IntoElement for T` (removing the redundant `impl IntoElement for ShapeAhead`).
- **Preparation status, restore & blocking wait (`0020`, `0031`, `0180`).**
  Upstream #4474 (`202d06f4`) added `TextViewState::is_parsing()`, but Okilum
  call sites need `preparation_status() -> Option<Result<(), String>>` (pending
  vs `Ok` vs `Err`), `TextView::prepare_state` (base + compat),
  `scroll_to_prepared_position` (`0031`), and `wait_for_preparation` (`0180`).
  Because v1.0.0 already extracted `commit_parsed_update`, `0180` simply stores
  a clone of `rx_result` (`parse_results`) and calls `commit_parsed_update`
  inside `wait_for_preparation`.
- **UTF-8 highlight boundaries (`0023-utf8-ranges-source-click` Read half).**
  Changes `text_runs` to accept `&str` with `debug_assert!` and UTF-8
  char-boundary flooring across `inline.rs`, `inline_flow.rs` and `node.rs`
  (and updates `0155`'s `issue3154_bold_gradient` test callers); the `input/`
  half stays for `#3941`.
- **Document end/opening space (`0024-document-end-space`, `0097`).** Adds
  `bottom_padding` and `top_padding` to `TextViewStyle` (base + component +
  compat + `theme_compat.rs`), applies `.pb()` on scrollable `gpui::list`,
  `.pt()` on non-scrollable `document` and block 0 of scrollable `gpui::list`,
  and skips `preserve_selection_for_reflow()` when only `bottom_padding`
  changes.
- **Zoom anchor (`0080` Read half).** Stores `(segment, source_offset,
  text_len, gpui::TextLayout, gpui::TextAlign)` in `zoom_geometry` using
  `pub(super) aligned_index_for_position` / `aligned_position_for_index` from
  `0064`/`0066` (no `inline_geometry::AlignedLayout`), and calls
  `begin_zoom_frame` / `finish_zoom_frame` around `TextView::prepaint`
  (upstream's `preserve_selection_for_reflow()` already invalidates measured
  heights on style changes); the `input/` half stays for `#3941`.
- **Stack ordering.** Only 3 existing diffs needed updating (`0125` and `0163`
  context around `prepare_state`; `0155` test callers of `text_runs`).

Verification (Kit `9c586e3a` + GPUI 0.3.0, Rust 1.100.0, Linux build slot,
`scripts/gpui-kit-1.0-read-check.sh --test`):

- all 72 diffs apply cumulatively (tree `4612a0a9`);
- `check --locked --tests -p gpui-base -p gpui-component` passes with default
  features and with `gpui-component/tree-sitter-languages`;
- all first-pass and S4a–S4e suites pass, plus the S4f tests:
  `text::inline::row_selection_tests::row_projection_matches_the_character_walk`
  (upstream 0016 coverage), `text_runs_rejects_mid_codepoint_utf8_range_in_debug`
  (0023), `preparation_status_tracks_sync_async_and_prepare_state` (0020),
  `bottom_padding_adds_scroll_space_without_invalidating_selection` (0024),
  `scroll_to_prepared_position_waits_for_preparation_and_clamps_offset` (0031),
  `large_documents_measure_visible_blocks_and_small_ones_measure_all`,
  `block_estimate_grows_with_text_per_block`,
  `large_document_keeps_estimated_extent_after_layout_and_resize` and
  `large_document_shapes_only_visible_band_on_open` (0053),
  `a_new_parse_is_not_the_one_the_warm_up_started_on` and
  `an_idle_large_document_is_shaped_ahead_and_then_does_nothing` (0074),
  `zoom_anchor_scrolls_to_keep_anchored_line_in_place_after_font_size_change`
  (0080), `top_padding_offsets_first_block_and_scrolls_with_it` (0097), and
  `wait_for_preparation_applies_pending_large_parse_synchronously` (0180).

Next slice (final Read-side slice S4g): inline objects, presses and misc
(`0025` + `0188` marker half, `0063`, `0096`, `0110`, `0113`, `0151`, `0153`,
`0182`, `0190`, `0191`).

## Slice S4g: inline objects, presses, emoji, density and spellcheck, 2026-12-16

S4g rebased the final 10 open Read-side patches (`0025`, `0063` Read half,
`0096` Read half, `0110`, `0113`, `0151`, `0153`, `0182`, `0190`, `0191`) plus
the deferred external-link-marker half of `0188` onto GPUI Kit v1.0.0
`9c586e3a` in strict numeric order on top of the S4f stack. None of these 10
features exist in upstream v1.0.0, so all 10 are carried.
`scripts/patches-kit-1.0/` now holds **82 diffs** (78 rebased, 4 apply as is);
9 Read-side patches are dropped, 6 are deferred to `#3941`, and **0 remain
open** (47/52 non-input files resolved, 5 deferred).

What changed against upstream's design:

- **External link markers (`0025` + `0188` marker half).** Upstream v1.0.0
  already provides `InlineObject` (`inline_object.rs`) and fragment selection
  mapping via `Inline::selection_source(source_state, range)`. Rebased `0025`
  converts each external-link marker into an `InlineFlowItem::Object` with
  empty `text` (making empty-text `InlineObject` non-selectable and omitted
  from copy projections), adds `source_offset` to `InlineFlowItem::Text` so
  split fragments map cleanly onto upstream `selection_source` and
  `search_source`, and preserves `node_cx.link_refs` on parse/append. `0188`
  now suppresses the fallback tooltip and wires `link_hover_handler` on the
  marker object as well.
- **Emoji font presentation (`0096` Read half).** `unicode-properties = "0.1.3"`
  is already present in Kit v1.0.0's `Cargo.lock` (wired into `gpui-base`'s
  dependencies so `--locked` passes offline). Applies `font_runs` in
  `text_runs` and `line_fragments` in `push_text_wrap_fragments`; tests updated
  for GPUI 0.3.0's `IndentAdjustment::SameIndent`, `From<&str>`, and
  `WideMonoTextSystem`'s `BOLD_MONO_ID`. Its `input/` half stays for `#3941`.
- **Press hooks (`0063` Read half, `0113`, `0151`, `0191`).** `on_table_cell_press`
  attaches once on v1.0.0's unified `render_table` cell loop (its `input/` half
  stays for `#3941`). `on_link_secondary_press`, `on_text_secondary_press` and
  `on_text_click` use `aligned_index_for_position` (RTL-safe), and
  `source_offset_at` traverses v1.0.0's `BlockNode::Surface` and
  `BlockNode::Custom { node, .. }` variants.
- **Style & reading density (`0110`, `0153`, `0182`).** Adds
  `root_list_indent`, per-level `heading_colors`, `prose_line_height` and
  `heading_spacing` across base `TextViewStyle`, component `TextViewStyle`,
  `compat.rs`, and `theme_compat.rs`; `0153` applies `heading_color` after
  v1.0.0's muted H6 default, and `0182` anchors scrollable lists via
  `preserve_zoom_anchor` when density settings change.
- **Read-side spellcheck underlines (`0190`).** Tracks `SourceRun` in
  `markdown.rs` across v1.0.0's `inline_groups` loop, layers wavy underlines
  via generic `NodeContext::spell_styles<H>` on `combine_highlights` (zero
  allocation when no marks hit a segment, keeping `FlowLayoutKey` pointer
  sharing intact), and handles `BlockNode::Surface` / `BlockNode::Custom`.

Verification (Kit `9c586e3a` + GPUI 0.3.0, Rust 1.100.0, Linux build slot,
`scripts/gpui-kit-1.0-read-check.sh --test`):

- all 82 diffs apply cumulatively (tree `db22e377`);
- `check --locked --tests -p gpui-base -p gpui-component` passes with default
  features and with `gpui-component/tree-sitter-languages`;
- all first-pass and S4a–S4f suites pass, plus all S4g regression tests:
  `external_link_marker_splits_text_into_non_selectable_inline_object` (0025),
  `table_cell_press_reports_row_and_column` (0063),
  `font_presentation::tests` (2) and `text::inline::font_presentation_regressions`
  (3) (0096), `root_list_indent_is_opt_in_and_part_of_style_equality` (0110),
  `link_and_code_block_secondary_press_report_targets` (0113),
  `text_secondary_press_reports_plain_text_and_skips_links` (0151),
  `heading_color_is_opt_in_and_part_of_the_fingerprint`,
  `heading_color_takes_the_level` and
  `component_heading_color_reaches_the_rendered_style` (0153),
  `reading_density_style_fields_affect_equality` (0182),
  `spell_marks_follow_source_offsets_through_markup`,
  `spell_marks_place_repeats_markup_escapes_and_unicode` and
  `spell_marks_wait_for_the_parse_of_their_source` (0190), and
  `source_offset_at_maps_repeated_paragraphs_and_skips_code` (0191).

Read-side rebase (#3940) is complete (0 open). Next: #3941 (input/editor rebase
+ dependency switch, a one-way door with cross-family review).

## Result

| | Patches |
|---|---|
| Read-side patches | 97 |
| rebased or applying on v1.0.0 | 82 (78 rebased, 4 apply as is; 19 in S4a, 5 in S4b, 9 in S4c, 5 in S4d, 9 in S4e, 9 in S4f, 10 in S4g) |
| dropped: same behaviour upstream | 9 (0004, 0006, 0021 merged; 0016, 0036, 0039, 0075, 0109, 0157 covered upstream) |
| deferred to #3941, with the reason | 6 (0141, 0142, 0144, 0145 highlighter retirement; 0146 needs its input half; 0159 needs GPUI `set_ui_scale`) |
| open | 0 |

The first pass covers the overlays, window chrome, menus, buttons, theme,
lists, highlighter identity and window selection. The text view core is not
rebased: `text/`, `format/`, `text_selection.rs` beyond 0095, and the
decoration slots. Measured against pristine v1.0.0, 92 of the 97 Read-side
patches conflict, with 658 conflict hunks between them. Upstream rewrote the
text view between the pin and 1.0.0: `node.rs` +6 120 lines, `text_view.rs`
+5 318, `inline_flow.rs` +4 181, `text_selection.rs` +4 986, and new modules
`range_highlight.rs`, `inline_object.rs` and `stream_fade.rs`. Several Okilum
features now exist upstream in a different form: search and range highlights
(0008 against `range_highlight.rs`), reveal and autoscroll (0004), and
cached-view selection registration (0095, opt-in upstream through
`with_rendered_element`). Each of the 69 patches needs the
same treatment as the ones above, where a conflict is resolved against
upstream's design and not by replaying lines. S4a did that for 19 of them, S4b for 5 table patches, S4c for 9 decoration-slot patches, S4d for 7 RTL/selection patches (5 rebased, 2 dropped), S4e for 9 code-block/copy/search patches, and S4f for 10 preparation/scroll/large-document patches (9 rebased, 1 dropped), and S4g for the final 10 inline-object/press/emoji/density/spellcheck patches (plus `0188`'s marker half); 0 remain open.

Findings from the part that is done:

- **Upstream already has five Okilum fixes in its own form.** Gesture
  cancellation when the compositor eats MouseUp (0075, upstream #3643). RGB
  hex rounding (0109, #3640 and #4224; alpha now rounds as well, so 0.5 gives
  `80` instead of `7F`). The context-menu `Rc` cycle (0157, #3224). The
  first-parse debounce skip (part of 0032). The message scroller
  `logical_scroll_top` / `scroll_to_offset` (part of 0107).
- **`Root` became a plugin host** (`gpui_base::Root::register_plugin`). The
  per-frame overlay reset of 0078 moves into `gpui_base::Root`.
  `Root::add_overlay` (0159), which `okilum-shell-kit::ui_zoom` calls,
  becomes a `RootPlugin` in the switch.
- **Highlighter retirement (0141, 0142, 0144, 0145) needs a redesign.** Kit
  #4431 sends a rejected background result, and a highlighter that is being
  dropped, to its own `drop_in_background` thread. An accepted publication
  still frees the replaced tree on the UI thread. Our `RetiredSyntax` batches
  should be rebuilt on that primitive and measured again
  (`docs/upstream/gpui-kit-highlighter-retirement.md`), not replayed.
- **Cross-dependencies on #3941 and #3938.** 0032's `is_pending` and 0146's
  `WeakInputState` live in their input halves. The 0159 regression test calls
  `Window::set_ui_scale`, which GPUI 0.3.0 lacks until the #3938 patch.

## Generated status

<!-- read-rebase:begin -->
Generated by `scripts/gpui-kit-1.0-audit.py --read-doc`: 155 Read-side patches (`scripts/patches/*.diff` with a non-input half), rebased stack `scripts/patches-kit-1.0/` on v1.0.0 `9c586e3a`.

Stack: 121 diffs, all 121 apply cumulatively. status.tsv and the diffs agree.

| Status | Patches |
|---|---|
| `rebased` | 117 |
| `applies` | 4 |
| `drop` | 34 |
| `deferred` | 0 |
| `open` | 0 |

Non-input files the stack changes: 52; 52 resolved, 0 deferred, 0 open. `resolved` = every Read-side patch touching the file is rebased, applies or dropped.

| File | Subsystem | 3-way | State |
|---|---|---|---|
| `.rustfmt.toml` | other | upstream-unchanged | resolved |
| `crates/base/Cargo.toml` | other | conflict | resolved |
| `crates/base/src/color_picker.rs` | other | conflict | resolved |
| `crates/base/src/font_presentation.rs` | other | local-only | resolved |
| `crates/base/src/global_state.rs` | other | conflict | resolved |
| `crates/base/src/lib.rs` | other | clean-merge | resolved |
| `crates/base/src/positioner.rs` | other | conflict | resolved |
| `crates/base/src/resizable/resize_handle.rs` | other | conflict | resolved |
| `crates/base/src/text/decorations.rs` | text view (Read) | local-only | resolved |
| `crates/base/src/text/document.rs` | text view (Read) | conflict | resolved |
| `crates/base/src/text/format/html.rs` | markdown parsing | conflict | resolved |
| `crates/base/src/text/format/html5minify/mod.rs` | markdown parsing | conflict | resolved |
| `crates/base/src/text/format/markdown.rs` | markdown parsing | conflict | resolved |
| `crates/base/src/text/inline.rs` | text view (Read) | conflict | resolved |
| `crates/base/src/text/inline_flow.rs` | text view (Read) | conflict | resolved |
| `crates/base/src/text/inline_geometry.rs` | text view (Read) | local-only | resolved |
| `crates/base/src/text/link_pointer.rs` | text view (Read) | local-only | resolved |
| `crates/base/src/text/markdown_ext.rs` | markdown parsing | conflict | resolved |
| `crates/base/src/text/mod.rs` | text view (Read) | conflict | resolved |
| `crates/base/src/text/node.rs` | text view (Read) | conflict | resolved |
| `crates/base/src/text/render_model.rs` | text view (Read) | local-only | resolved |
| `crates/base/src/text/selection.rs` | selection | conflict | resolved |
| `crates/base/src/text/selection_adapter.rs` | selection | conflict | resolved |
| `crates/base/src/text/state.rs` | text view (Read) | conflict | resolved |
| `crates/base/src/text/style.rs` | text view (Read) | conflict | resolved |
| `crates/base/src/text/table_wrap.rs` | text view (Read) | local-only | resolved |
| `crates/base/src/text/text_view.rs` | text view (Read) | conflict | resolved |
| `crates/base/src/text/utils.rs` | text view (Read) | conflict | resolved |
| `crates/base/src/text_boundary.rs` | selection | conflict | resolved |
| `crates/base/src/text_selection.rs` | selection | conflict | resolved |
| `crates/base/src/toast.rs` | overlays | clean-merge | resolved |
| `crates/base/src/tooltip.rs` | overlays | conflict | resolved |
| `crates/component/src/button/button.rs` | buttons | clean-merge | resolved |
| `crates/component/src/button/dropdown_button.rs` | buttons | conflict | resolved |
| `crates/component/src/dialog/dialog.rs` | window chrome | conflict | resolved |
| `crates/component/src/highlighter/highlighter.rs` | highlighter | conflict | resolved |
| `crates/component/src/highlighter/input_adapter.rs` | highlighter | conflict | resolved |
| `crates/component/src/highlighter/mod.rs` | highlighter | conflict | resolved |
| `crates/component/src/menu/context_menu.rs` | menus | conflict | resolved |
| `crates/component/src/menu/popup_menu.rs` | menus | conflict | resolved |
| `crates/component/src/message_scroller.rs` | lists/scrolling | conflict | resolved |
| `crates/component/src/notification.rs` | overlays | clean-merge | resolved |
| `crates/component/src/root.rs` | window chrome | conflict | resolved |
| `crates/component/src/sheet.rs` | window chrome | conflict | resolved |
| `crates/component/src/text/compat.rs` | text view (Read) | conflict | resolved |
| `crates/component/src/text/mod.rs` | text view (Read) | conflict | resolved |
| `crates/component/src/text/style.rs` | text view (Read) | conflict | resolved |
| `crates/component/src/text/window_selection.rs` | selection | conflict | resolved |
| `crates/component/src/theme/color.rs` | theme | conflict | resolved |
| `crates/component/src/title_bar.rs` | window chrome | conflict | resolved |
| `crates/component/src/window_border.rs` | window chrome | conflict | resolved |
| `crates/component/src/window_ext.rs` | window chrome | conflict | resolved |

| Patch | Status | Note |
|---|---|---|
| `0004-autoscroll-notify-participant.diff` | `drop` | merged upstream #2948 (d2304b9063) |
| `0006-inline-code-mono-font-family.diff` | `drop` | merged upstream #2949 (48336016a3) |
| `0007-input-crlf-cursor-boundaries.diff` | `drop` | S5b (#3953): merged upstream #2986 (d88fc052); CRLF cursor_boundary and non-macOS ctrl-home/end shortcuts (textarea_cursor_treats_crlf_as_one_newline) |
| `0008-text-view-search-highlights.diff` | `rebased` | adds TextViewState::{set_search_query, search_status, step_search_match}, MarkdownNode::{markdown_part, html_part, plain_part, render_part}, HTML+Markdown search_matches and scroll geometry on top of v1.0.0 range_backgrounds (no reshaping, RTL-safe); TextView::prepaint state-stack push is already upstream |
| `0009-text-view-original-source-copy.diff` | `rebased` | adds TextViewState::{set_text_with_source, exact_source_selection}, displayed_source_copy revision tracking and verbatim Copy action without .trim() (preserving upstream set_text append shortcut when source is None) |
| `0012-input-ime-geometry-refresh.diff` | `drop` | S5b (#3953): merged upstream #3827 (6309631a); element.rs tracks state.ime_anchor and calls invalidate_character_coordinates when focused caret/origin moves (a_focused_input_reports_a_moved_caret_to_the_platform) |
| `0013-input-exact-clipboard.diff` | `rebased` | S5a (#3952): adds input/clipboard.rs (ExactClipboardProvider, ClipboardPasteEvent, ClipboardReadError, ClipboardReadRequest, ClipboardSession), set_exact_clipboard_provider on EditorState, and ABA-guarded paste_exact over v1.0.0 PasteTarget + document_revision without retired projection (projection_clipboard_busy_preserves_first_and_aba_cancels, projection_exact_async_paste_preserves_text_and_rejects_aba) |
| `0014-input-target-active-vertical.diff` | `drop` | S5c (#3954): retired — 100% Live Preview projected_vertical_target / ProjectionProvider; moves to Okilum editor_host in S5f (#3957) |
| `0015-input-native-attribution.diff` | `rebased` | S5c (#3954): adds input/attribution.rs (re-exported in gpui-component::input::attribution, incorporating 0069 test isolation) with revision-keyed Identity (no retired SourceStamp) and instruments element.rs layout_lines, prepaint and paint (input::attribution::tests::disabled_nested_and_overflow_controls) |
| `0016-text-inline-position-index.diff` | `drop` | upstream #3070 (c8155857) walks wrapped rows in Inline::text_line_bounds and #4423 (6f1aca47) walks wrapped rows in project_selection_lines (row_projection_matches_the_character_walk passes on v1.0.0); InlineGeometry was internal to text/ with no Okilum callers |
| `0018-text-link-presentation.diff` | `rebased` | presentation applies in upstream NodeContext::link, after the TextView::link hook; with no link_tooltip builder (#3793) the presentation tooltip or title is the tooltip; inert-link selection preservation is wired in 0019 via preserve_on_pointer_down_when |
| `0019-text-selection-control-retention.diff` | `rebased` | adds TextSelection::preserve_on_pointer_down/when (and 0018 inert-link preservation), TextViewState::retain_selection_on_layout, height-change retention and capture-phase MouseUp materialization; mouse_down_prepared defer latch is already upstream #4054 (401fc33f) |
| `0020-text-preparation-status.diff` | `rebased` | adds prepared_revision, TextViewState::preparation_status (distinguishing pending/Ok/Err beside upstream is_parsing #4474) and TextView::prepare_state (base + compat) (preparation_status_tracks_sync_async_and_prepare_state) |
| `0021-table-header-column-count.diff` | `drop` | merged upstream #3365 (1269b7abc9) |
| `0022-table-overflow-affordances.diff` | `rebased` | adds TableData::overflows, scroll-table overflow probe and hover-revealed actions on top of upstream render_table; regression test table_overflow_reports_overflows_in_table_data |
| `0023-table-persistent-overflow.diff` | `rebased` | persistent edge shadows (table-shadow-left/right), clipped-edge border stripping, table-content-frame, scroll track/thumb and actions above overflowing tables (keeps actions below when not overflowing) |
| `0023-utf8-ranges-source-click.diff` | `rebased` | changes text_runs to take &str with UTF-8 char-boundary debug_assert and flooring across inline.rs, inline_flow.rs and node.rs (text_runs_rejects_mid_codepoint_utf8_range_in_debug); input/ half goes to #3941 |
| `0024-document-end-space.diff` | `rebased` | adds bottom_padding to TextViewStyle (base + component + compat + theme_compat), applies .pb() on scrollable gpui::list and skips preserve_selection_for_reflow when only bottom_padding changes (bottom_padding_adds_scroll_space_without_invalidating_selection) |
| `0024-table-content-wrapping.diff` | `rebased` | table_wrap::segments and strict segment-boundary table_line_ranges on upstream FlowItems/shaped_spans plus table-cell-{row}-{col} selectors; unicode-linebreak is already in v1.0.0 Cargo.toml and InlineFlow::prepaint already sets WhiteSpace::Nowrap |
| `0025-external-link-markers.diff` | `rebased` | adds LinkPresentation::external, turns external-link markers into non-selectable upstream InlineFlowItem::Object elements (empty text, InlineObject skips selection/copy for empty text), adds source_offset to InlineFlowItem::Text mapping onto upstream Inline::selection_source, and preserves node_cx.link_refs on parse/append (external_link_marker_splits_text_into_non_selectable_inline_object) |
| `0026-popup-suppresses-tooltips.diff` | `rebased` | keeps upstream enabled gate, adds deferred-context suppression |
| `0027-code-copy-content.diff` | `rebased` | adds CodeBlock::copy_code and exact_code_content in markdown.rs preserving terminal line endings and omitting non-code math blocks (test_code_copy_content_preserves_exact_line_endings_and_omits_math) |
| `0028-code-display-language.diff` | `rebased` | adds CodeBlockLanguageFn, TextView::code_block_language (base + compat), CodeBlock::is_fenced, lazy viewport language resolution and highlight cache keyed by resolved language, and removes full window.refresh() from table overflow callback (code_block_language_resolves_lazily_without_mutating_source) |
| `0029-link-hover-events.diff` | `rebased` | on_link_hover sits beside upstream link_tooltip (#3793, 7cace79d) and link hover colour (#4160, 4b00eb53), which have no entry/exit callback; linked images report through linked_image |
| `0030-missing-link-hover.diff` | `rebased` | context only |
| `0031-prepared-text-scroll-position.diff` | `rebased` | adds TextViewState::scroll_to_prepared_position gating on preparation_status and clamping out-of-range offsets (scroll_to_prepared_position_waits_for_preparation_and_clamps_offset) |
| `0032-editor-initial-highlighting.diff` | `rebased` | upstream skips first-parse debounce (parsed flag); keeps pub factory and repaint on failed parse; S5c (#3954) added input half: InputHighlighter::is_pending, TreeSitterInputHighlighter::pending, InputBaseState::{prepare_highlighting, highlighting_pending} (prepare_highlighting_tracks_pending_state_across_sync_and_background_parse) |
| `0033-prepared-code-languages.diff` | `rebased` | adds TextViewState::prepare_code_languages and CodeBlock::prepare_language for off-UI-thread language cache warming (prepare_code_languages_populates_cache_off_ui_thread) |
| `0034-find-matching-mode.diff` | `rebased` | adds TextViewState::set_search_case_sensitive and Unicode case-insensitive regex matching in search_matches (regex = "1" is already in v1.0.0 Cargo.toml; search_case_sensitivity_and_unicode_case_folding); S5a (#3952) rebased input/editor/search.rs onto regex::Regex while preserving upstream #4760 whole_word overlapping matching (unicode_case_insensitive_search_matches_non_ascii_and_whole_word) |
| `0036-editor-bidi-geometry.diff` | `rebased` | unicode-bidi = "0.3.18" is already in v1.0.0 crates/base/Cargo.toml (#4016, b63a46f8); S5d (#3955) rebased input half: adds input/bidi_geometry.rs (Affinity, Caret, Cell, Geometry::new/from_layout, position, hit, step, selection), InputLine::as_shaped, LineLayout bidi geometry, visual Left/Right & Shift+Left/Right stepping, disjoint bidi selection_rects in element.rs and IME bounds min/max X without retired projection (bidi_boundary_has_two_positions_without_changing_source_offset, hit_and_shift_movement_keep_crossed_hebrew_cell_ownership, mixed_selection_has_disjoint_spans_and_ascii_control_is_contiguous) |
| `0037-editor-layout-diagnostics.diff` | `rebased` | S5d (#3955): adds opt-in LayoutDiagnostics (re-exported in gpui-component::input), enable_layout_diagnostics, layout_diagnostics and record_layout_diagnostic on InputBaseState, instrumenting layout_calls and metric_changes in element.rs without retired projection fields (layout_diagnostics_counts_are_opt_in_and_track_layout_calls) |
| `0039-editor-bidi-selection-followup.diff` | `rebased` | upstream #4337 (9d3d707b) already classifies Hebrew letters and niqqud as Word in text_boundary.rs; S5d (#3955) rebased input half: Shift+Left/Right entry anchors selection_origin to crossed cluster at bidi run boundary, double-click word selection steps back on Affinity::After (shift_entry_anchors_to_the_crossed_cluster) |
| `0042-stable-mouse-release.diff` | `drop` | S5b (#3953): retired — 100% Live Preview projection_mouse_hold; moves to Okilum editor_host in S5f (#3957) |
| `0042-text-link-tooltip-details.diff` | `rebased` | detail lines of the fallback text tooltip |
| `0043-notification-timeout.diff` | `applies` | clean |
| `0043-raw-layout-scroll-anchor.diff` | `drop` | S5c (#3954): retired — 100% Live Preview raw-fallback scroll anchor; moves to Okilum editor_host in S5f (#3957) |
| `0045-editor-painted-row-boundaries.diff` | `rebased` | S5d (#3955): adds LineLayout::logical_row_boundary and InputBaseState::painted_row_boundary wired into home() and end() so Home/End land on logical start/end of wrapped bidi rows with correct wrap and bidi affinity (logical_row_boundary_uses_logical_edges_on_bidi_rows) |
| `0046-editor-document-newlines.diff` | `rebased` | S5b (#3953): adds input/document_newlines.rs, document_newlines(bool), insertion_newline and clipboard_newlines wired into enter (single, multi-cursor, bracket-split), insert_clipboard and paste_exact; also wired into 0081 apply_exact_paste (input::document_newlines::tests::*, document_newlines_preserves_crlf_on_enter_and_paste, exact_paste_normalizes_newlines_when_document_newlines_enabled) |
| `0047-editor-bidi-drag-anchor.diff` | `rebased` | S5d (#3955): adds covering, Geometry::{edge_carets, hit_extending}, LineLayout::{closest_caret_extending, edge_carets_at} and InputBaseState::{drag_anchors, mouse_edge_carets, resolve_drag_anchor, resolve_mouse_caret_hit} so mouse drag/Shift-click at a bidi run boundary keeps the cell on the anchor side (drag_end_at_a_run_boundary_keeps_the_cell_on_the_anchor_side) |
| `0051-editor-rtl-logical-wrap.diff` | `drop` | S5d (#3955): retired — 100% Live Preview projected_wrap_ranges; probed on v1.0.0 that Source-mode TextWrapper wraps RTL lines in strict ascending logical byte order; moves to Okilum editor_host in S5f (#3957) |
| `0052-editor-mouse-lease-release.diff` | `drop` | S5b (#3953): retired — 100% Live Preview projection_lease_release; moves to Okilum editor_host in S5f (#3957) |
| `0053-text-large-documents-measure-visible.diff` | `rebased` | unpatched v1.0.0 still uses .measure_all() and shapes all 600 blocks on open (probed: 600/600 blocks shaped); switches >400-block docs to visible-only with estimated block heights restored across width changes (large_documents_measure_visible_blocks_and_small_ones_measure_all, large_document_keeps_estimated_extent_after_layout_and_resize, large_document_shapes_only_visible_band_on_open) |
| `0054-editor-row-metrics.diff` | `drop` | S5d (#3955): retired — pub(crate) RowMetrics was variable-height groundwork for Live Preview (0055-editor-tall-rows); Source mode has uniform line_height and v1.0.0 already has LastLayout::{row_extents, row_at, display_row_y} on f64 scroll |
| `0057-editor-rtl-paragraphs.diff` | `rebased` | S5d (#3955): reuses v1.0.0 #4016 (b63a46f8) LineLayout::{align, row_x}; adds bidi_geometry::paragraph_is_rtl, InputBaseState::{paragraph_direction, set_direction_exempt_lines -> bool (incorporating 0171 early return), paragraph_rtl_at} and wires paragraph_rtl_at into element.rs line.align including for code_editor Markdown notes (paragraph_direction_follows_the_first_strong_character, paragraph_direction_aligns_rtl_paragraphs_and_respects_exempt_lines) |
| `0061-editor-leading-bom.diff` | `rebased` | S5b (#3953): adds keep_leading_bom(bool), exact_replacement and after_leading_bom guarding replace_text_in_range and replace_and_mark_text_in_range while keeping set_value/replace_all exact (edits_never_land_before_a_leading_bom) |
| `0062-editor-edit-history.diff` | `rebased` | S5b (#3953): adds EditHistory (re-exported in gpui-component), take_edit_history and restore_edit_history using v1.0.0 selected_range/is_selection_reversed/set_selected_range_with_direction (edit_history_round_trips_undo_redo_and_selection_only_for_matching_text) |
| `0063-editor-block-press.diff` | `rebased` | adds TableCellPress and TextView::on_table_cell_press across gpui-base and gpui-component compat on unified render_table cells (table_cell_press_reports_row_and_column); input/ half goes to #3941 |
| `0064-reader-rtl-paragraphs.diff` | `rebased` | right-aligns RTL paragraphs and headings in node.rs via unicode_bidi::get_base_direction, adds TextAlign/align_width to SelectionLayout/project_selection_lines, and aligns hit-testing, line bounds, selection edges and painted_rows in inline.rs |
| `0065-editor-caret-margin-direction.diff` | `rebased` | S5d (#3955): splits reveal_row_f64_with_margins in element.rs so cursor_surrounding_lines margin applies only in the caret movement direction (last_cursor vs cursor()) without pulling upper rows down on Enter near viewport top (#1096) (caret_margin_applies_only_in_the_direction_the_caret_moved) |
| `0066-reader-rtl-selection.diff` | `rebased` | upstream #4337 (9d3d707b) covers Hebrew CharType::Word, #3799 (44a83318) covers RTL selection painting and #4423 (6f1aca47) covers non-monotonic RTL drag projection; keeps glyph_boxes-based RTL hit-testing (links, multi-click) and aligned_range_rects for 0155/0177 without input::bidi_geometry |
| `0068-editor-painted-cursor.diff` | `rebased` | S5d (#3955): adds LastLayout::painted_cursor and InputBaseState::painted_cursor() (input_bounds() is already in v1.0.0) (painted_cursor_tracks_last_painted_offset_until_next_paint) |
| `0069-attribution-test-isolation.diff` | `drop` | S5c (#3954): folded into rebased 0015-input-native-attribution.diff (filters process-wide buffer by test identity and checks overflow >= 1) |
| `0070-text-link-click-after-selection.diff` | `rebased` | upstream still registers the link release only without a painted selection |
| `0072-table-frame-cache.diff` | `rebased` | upstream #3261 (dca2c369) already caches TableData and #3318 (ec6b87f5) / #3787 (137070d7) already cache max column widths; extends TableDataCache to both overflows states and TableColumnWidths to cache 0024 min_widths |
| `0073-editor-top-line.diff` | `rebased` | S5c (#3954): adds InputBaseState::{top_visible_line, scroll_line_to_top} and pending_top_line resolved onto v1.0.0 f64 scroll in prepaint (scroll_line_to_top_moves_requested_line_to_viewport_top) |
| `0074-text-shape-ahead-idle.diff` | `rebased` | adds ShapeAhead element in document.rs (updated for BlockNode::Surface and BlockNode::Custom, blanket IntoElement in GPUI 0.3.0) to pre-shape 10000 px ahead during idle frames after 200 ms settle (a_new_parse_is_not_the_one_the_warm_up_started_on, an_idle_large_document_is_shaped_ahead_and_then_does_nothing) |
| `0075-pointer-gesture-cancellation.diff` | `drop` | upstream #3643 (5bece8fc) ends gestures on capture MouseMove without button, MouseExit, window bounds/activation across text_selection, resize_handle, window_border and input (S5b #3953 verified input half: cancel_mouse_gesture, element.rs MouseExitEvent/MouseMoveEvent) |
| `0076-secondary-window-chrome.diff` | `rebased` | upstream took the title-bar move fix; keeps debug selectors and the negotiated-decorations helper + test |
| `0077-retained-selection-cancellation-order.diff` | `rebased` | checks selection_adapter.selecting_points(cx).is_none() in on_prepaint (synchronous cancellation before SelectionChanged) and adds InlineState::clear_selection clearing selection_rows |
| `0078-native-overlay-bounds.diff` | `rebased` | frame reset moves from component Root to gpui_base Root (Root became a plugin host); dialog records only while not closing, sheet records overlay only when shown plus its own surface |
| `0080-text-zoom-anchor.diff` | `rebased` | adds zoom_geometry (storing TextLayout + TextAlign via pub(super) aligned_index_for_position/aligned_position_for_index), rendered_source_at, rendered_position_for_source, preserve_zoom_anchor and begin/finish_zoom_frame in TextView::prepaint (upstream preserve_selection_for_reflow already remeasures heights on style changes; zoom_anchor_scrolls_to_keep_anchored_line_in_place_after_font_size_change); S5c (#3954) added input half: InputBaseState::preserve_zoom_anchor and zoom_anchor resolved onto v1.0.0 f64 scroll in element.rs prepaint (editor_zoom_anchor_keeps_anchored_line_in_place_after_font_size_change) |
| `0081-input-exact-paste-in-command.diff` | `rebased` | S5a (#3952) + S5b (#3953): adds ExactClipboardProvider::read_text_now in-command paste path, skips activation/focus invalidation (#1602), and wires 0046 clipboard_newlines into apply_exact_paste (exact_paste_in_command_lands_before_the_activation_is_recorded, exact_async_paste_survives_activation_and_cancels_on_deactivation, exact_paste_normalizes_newlines_when_document_newlines_enabled) |
| `0082-input-shift-insert-paste.diff` | `rebased` | S5a (#3952): binds shift-insert to Paste on non-macOS (shift_insert_pastes_on_non_macos) |
| `0083-input-paste-modes-and-context.diff` | `rebased` | S5a (#3952): adds PasteMode, PasteContext, ExactClipboardProvider::read_paste_now, InputBaseState::paste_with_mode and source_offset_for_point gated on first layout (paste_with_mode_passes_context_and_source_offset_for_point_gates_on_layout) |
| `0084-link-tooltip-wrapping.diff` | `rebased` | clean on the fallback text tooltip |
| `0085-editor-edit-anchor.diff` | `drop` | S5c (#3954): retired — 100% Live Preview projection edit anchor & LayoutFrame diagnostics; moves to Okilum editor_host in S5f (#3957) |
| `0086-editor-ime-settle.diff` | `rebased` | S5b (#3953): adds ime_committed_at, ime_settle, set_ime_settle, ime_composing, ime_settling wired into enter (single, multi-cursor, bracket-split), unmark_text, replace_text_in_range (single + multi-line) and indent.rs on_action_indent_inline (ime_settle_guards_enter_and_tab_until_window_elapses) |
| `0087-editor-grouped-source-edits.diff` | `rebased` | S5b (#3953): adds replace_source_edits (rebased onto v1.0.0 replace_text_in_ranges + UndoManager transactions, incorporating 0138 rope-boundary validation/clipping without flattening) and completion_active (replace_source_edits_groups_multi_range_undo_redo_and_validates_rope_boundaries) |
| `0088-editor-typed-text-hook.diff` | `rebased` | S5b (#3953): adds TypedText, TypedEdit, TypedTextHook (re-exported in gpui-component), set_typed_text_hook, revert_typed_autoformat (keyed on document_revision) and run_typed_text_hook suppressing built-in auto_close_target/skip_over_target while typed_hook_busy (typed_text_hook_autoformats_and_backspace_reverts_only_autoformat) |
| `0095-cached-text-selection-registration.diff` | `rebased` | upstream keeps cached-view registrations through the opt-in with_rendered_element (Kit participants opt in); the frame lease is dropped, the silent empty clear and both regression tests stay, the cached test opts in |
| `0096-emoji-font-presentation.diff` | `rebased` | adds font_presentation.rs (unicode-properties = "0.1.3" already in Kit v1.0.0 Cargo.lock, wired into gpui-base dependencies), applies font_runs in text_runs and line_fragments in push_text_wrap_fragments (5 regression tests updated for GPUI 0.3.0 IndentAdjustment::SameIndent and BOLD_MONO_ID); S5c (#3954) added input half: shape_input_runs in element.rs (single-line, full-row, windowed-row) and font_runs/line_fragments in text_wrapper.rs::with_wrap_line (editor_emoji_presentation_uses_emoji_font_runs_for_shaping_and_wrapping) |
| `0097-scrollable-document-opening-space.diff` | `rebased` | adds top_padding to TextViewStyle (base + component + compat + theme_compat) and applies .pt() to non-scrollable document and block 0 of scrollable gpui::list (top_padding_offsets_first_block_and_scrolls_with_it) |
| `0098-protect-generated-formatting.diff` | `applies` | clean |
| `0099-input-ctrl-insert-copy.diff` | `rebased` | S5a (#3952): binds ctrl-insert to Copy on non-macOS (ctrl_insert_copies_on_non_macos) |
| `0100-highlighter-semantic-spans.diff` | `rebased` | sits beside upstream capture_names (which reparses); semantic_spans reads the existing tree |
| `0102-read-table-copy-menu.diff` | `rebased` | captures Table::source in markdown.rs and adds TextView::on_table_secondary_press / TableSecondaryPress across gpui-base and gpui-component compat, with regression test table_secondary_press_reports_table_data_and_exact_source |
| `0104-editor-focus-typewriter.diff` | `drop` | S5c (#3954): retired — Live Preview typewriter/focus mode; moves to Okilum editor_host in S5f (#3957) |
| `0106-input-caret-visual-edge.diff` | `rebased` | S5b (#3953): adds LastLayout::document_revision and InputBaseState::is_caret_on_visual_edge over v1.0.0 display_map (textarea_visual_edges_follow_wrap_resize_affinity_and_selection) |
| `0107-message-scroller-anchors.diff` | `rebased` | upstream added logical_scroll_top and scroll_to_offset (GPUI 0.3.0 ListState::scroll_to stops following); only pause_follow remains |
| `0108-input-native-range-rope-index.diff` | `drop` | S5b (#3953): checked_native_range was projection-only; upstream RopeExt::offset_utf16_to_offset uses O(log n) utf16_to_byte_idx and #3887 (d739ad29) added chunk-local previous_grapheme_boundary/next_grapheme_boundary (test_cursor_moves_and_deletes_whole_graphemes) |
| `0109-color-picker-rgb-rounding.diff` | `drop` | upstream #3640 (90d8517a) and #4224 (6433ecde) round RGB channels; alpha now rounds too (0.5 -> 80, was 7F) |
| `0110-text-root-list-indent.diff` | `rebased` | adds root_list_indent to TextViewStyle (base + component + compat + theme_compat) and applies .pl() on depth-0 BlockNode::List (root_list_indent_is_opt_in_and_part_of_style_equality) |
| `0111-read-copy-snapshots.diff` | `rebased` | adds TextViewState::selected_text_as, document_source (wired to displayed_source_copy from 0009) and parsed_error guard in selected_text_in_format |
| `0113-read-object-presses.diff` | `rebased` | adds LinkSecondaryPress, TextView::on_link_secondary_press (via RTL-safe aligned_index_for_position) and on_code_block_secondary_press across gpui-base and gpui-component compat (link_and_code_block_secondary_press_report_targets) |
| `0114-reader-link-first-click.diff` | `rebased` | upstream Inline has no element id, so a press is owned by its InlineState and hitbox; keeps upstream footnote reveal on release |
| `0118-input-rope-revisions.diff` | `drop` | S5b (#3953): SourceText/SourceStamp move to okilum-shell-editor in S5f; upstream #3751 (73cbcf72) provides InputEditsEvent (edits -> &[(InputEdit, Rope)]) emitted before InputEvent::Change plus public text() -> &Rope (test_last_input_edits_*) |
| `0119-writing-mode-visible-anchor.diff` | `drop` | S5c (#3954): retired — Live Preview typewriter manual-scroll pause anchor; moves to Okilum editor_host in S5f (#3957) |
| `0120-dialog-selection-fixture.diff` | `applies` | clean |
| `0122-editor-narrow-container-gutters.diff` | `drop` | S5c (#3954): retired — 100% Live Preview projected container prefix_hang (set_projected / DeepIndentProvider); moves to Okilum editor_host in S5f (#3957) |
| `0123-editor-find-landing-anchor.diff` | `drop` | S5c (#3954): retired — 100% Live Preview provider_adoption / prepaint_blocks Find-return anchor; moves to Okilum editor_host in S5f (#3957) |
| `0124-input-stable-layout-notifications.diff` | `drop` | S5c (#3954): merged upstream #2988 (16a3051c); avoids notifying unchanged scroll/paint state (test_noop_scroll_notifies_diagnostic_dismissal, test_cursor_layout_consumer_updates_after_selection, test_input_scroll_offset_notifies_only_on_change, test_input_does_not_invalidate_cached_parent_during_paint) |
| `0125-markdown-inline-text-parsers.diff` | `rebased` | styled inline parsers run before upstream inline MarkdownPlugin nodes, which draw elements, not paragraph text |
| `0126-editor-batch-folding.diff` | `rebased` | S5c (#3954): upstream #4028 (6898b31c) added fold_all, unfold_all, fold_at_level, set_folded and display_map.folded_ranges (test_fold_all_and_fold_at_level); shrunk to InputBaseState::{set_all_folded, folded_ranges} thin wrapper (set_all_folded_and_folded_ranges_batch_fold_and_unfold_nested_candidates) |
| `0127-editor-retain-source-shapes.diff` | `drop` | S5d (#3955): covered upstream by #4348 (03d20784); LongLineCache + InputLine::Windowed shapes only the visible column window for lines >= 2048 B and reuses CellIndex across frames (long_monospace_lines_shape_only_their_visible_window, long_lines::tests::*) |
| `0128-editor-ascii-bidi-fast-path.diff` | `rebased` | S5d (#3955): adds needs_bidi_geometry (!text.is_ascii() && BidiInfo::new(text, None).has_rtl()) in text_wrapper.rs skipping full bidi allocation on ASCII rows (large_ascii_layout_does_not_allocate_full_bidi_levels) |
| `0129-editor-visible-ascii-paint.diff` | `drop` | S5d (#3955): covered upstream by #4348 (03d20784); InputLine::Windowed only shapes and paints the visible column window on long monospace lines (long_monospace_lines_shape_only_their_visible_window) |
| `0130-editor-external-search-presentation.diff` | `rebased` | S5a (#3952): upstream #2533 (fb26e617) added SearchSession::is_active() for layout_search_matches; keeps SearchSession::external_presentation, set_external_search_presentation, overlay.rs focus-preserving suppression when LSP mounts, and search-panel debug_selector (external_search_paints_real_match_paths_without_an_open_strip, external_search_keeps_its_session_and_host_focus_when_lsp_mounts) |
| `0131-worker-find-results.diff` | `rebased` | S5a (#3952): adds select_external_search_match and set_external_search_results on InputBaseState (worker_external_search_results_install_and_select_without_rescanning) |
| `0132-title-bar-forced-client-controls.diff` | `rebased` | context only (control group ids) |
| `0133-split-button-joined-halves.diff` | `rebased` | keeps upstream RTL row direction and imports; seam, shared height and menu width unchanged |
| `0134-editor-scroll-settled.diff` | `rebased` | S5c (#3954): adds layout_scroll_y_f64 recorded in element.rs prepaint and InputBaseState::scroll_settled over v1.0.0 f64 scroll (scroll_settled_is_false_while_pending_or_unpainted_and_true_after_paint) |
| `0135-editor-long-ascii-caret-bisect.diff` | `drop` | S5d (#3955): covered upstream by #4348 (03d20784); CellIndex provides O(1)/O(log N) caret and hit-test lookups on long lines (cell_index::tests::*) |
| `0136-editor-clamped-top-anchor.diff` | `rebased` | S5c (#3954): adds pending_top_anchor and InputBaseState::{top_visible_line_offset, scroll_line_to_offset} clamped in-frame via clamp_vertical_scroll_offset_f64 (clamped_top_anchor_preserves_subline_offset_and_clamps_after_fold) |
| `0137-editor-stream-unwrapped-bulk-rows.diff` | `drop` | S5d (#3955): covered upstream by #2783 (16274ece); LinesFrom already streams lines from Rope chunks without per-row slice_line seeks (measured on okilum-build-nas: 160k load 119 ms, 180k replace 137 ms) |
| `0138-editor-grouped-edit-rope-boundaries.diff` | `drop` | S5b (#3953): folded into rebased 0087-editor-grouped-source-edits.diff (replace_source_edits validates and clips directly on Rope without to_string()) |
| `0139-editor-stream-bulk-row-tree.diff` | `rebased` | S5d (#3955): measured on v1.0.0 (okilum-build-nas) that Vec::with_capacity(180_001) still stages 8.24 MiB (48 B * 180_001 > 2 MiB budget); streams LinesFrom directly into SumTree::from_iter / new_tree.extend in update_lines and splice_row_ranges without a contiguous Vec<LineItem> (bulk_row_tree_streaming_preserves_geometry_for_crlf_unicode_and_splices) |
| `0140-highlighter-snapshot-identity.diff` | `rebased` | identity check moves into update_edits and apply_background_tree; test passes ComputedInjections |
| `0141-highlighter-background-retirement.diff` | `rebased` | S5e (#3956): redesigned on upstream #4431 (276edd5d) drop_in_background; upstream already offloads rejected results and Drop, rebased 0141 offloads replaced tree/injection_layers/deferred_injections/combined_entries on accepted apply_background_tree (large2804_accepted_publication_retires_old_syntax_on_drop_thread) |
| `0142-highlighter-post-debounce-snapshots.diff` | `drop` | S5e (#3956): covered upstream by #4431 (276edd5d); input_adapter.rs already captures language/old_tree/injection_data after PARSE_DEBOUNCE (large_file_rapid_edits_coalesce_and_match_fresh_parse_after_debounce) |
| `0143-editor-full-row-string-copy.diff` | `rebased` | S5a (#3952): adds source_row_text in element.rs avoiding intermediate String allocation for full unwrapped rows via SharedString::new (large2803_row_full_conversion_keeps_only_shared_storage_allocation, large2803_row_full_actual_layout_avoids_intermediate_string, large2803_row_subranges_keep_bytes_styles_and_geometry) |
| `0144-highlighter-abandoned-output-retirement.diff` | `rebased` | S5e (#3956): redesigned on upstream #4431 (276edd5d) drop_in_background; wraps background parse output in BackgroundParseResult so cancelling the foreground awaiter before poll retires completed (Tree, ComputedInjections, Vec<FoldRange>) off-thread (large2804_cancelled_completed_output_retires_on_background, large2804_accepted_completed_output_keeps_publication_semantics) |
| `0145-highlighter-published-retirement.diff` | `drop` | S5e (#3956): covered upstream by #4431 (276edd5d); impl Drop for SyntaxHighlighter already sends tree, injection_layers and deferred_injections to drop_in_background (values_dropped_in_the_background_are_freed_on_another_thread) |
| `0146-nonowning-focused-input.diff` | `rebased` | S5e (#3956): rebased both halves together — WeakInputState in input/state.rs + input/mod.rs, WindowState.focused_input in root.rs, lazy upgrade/cleanup in window_ext.rs and context_menu.rs (focused_input_registry_tracks_focus_and_blur, focused_input_registry_ignores_input_removed_while_focused) |
| `0147-bidi-boundary-search.diff` | `rebased` | S5d (#3955): replaces O(N) per-cluster boundary filter in bidi_geometry.rs::from_layout with O(log N) partition_point (edit2803_boundary_search_preserves_full_filter_geometry, edit2803_boundary_search_work_is_logarithmic_per_cluster) |
| `0148-source-row-layout-reuse.diff` | `drop` | S5d (#3955): covered upstream by #4348 (03d20784); LongLineCache reuses cached CellIndex per line across frames and edits via memcmp without re-shaping unchanged long lines (long_lines::tests::*) |
| `0149-text-markdown-parse-long-documents-in-chunks.diff` | `rebased` | upstream turns math_flow on by default, which switched the chunker off; $$ fences are now tracked like code fences; chunks parse inside the #4013 (249a963c) panic guard |
| `0150-editor-fallback-frame-anchor.diff` | `drop` | S5c (#3954): retired — 100% Live Preview FallbackAnchor while pending classification draws raw frames; moves to Okilum editor_host in S5f (#3957) |
| `0151-text-secondary-press.diff` | `rebased` | adds TextSecondaryPress and TextView::on_text_secondary_press (via RTL-safe aligned_index_for_position, skipping links) across gpui-base and gpui-component compat (text_secondary_press_reports_plain_text_and_skips_links) |
| `0152-code-block-header-only-with-label.diff` | `rebased` | reserves code-block header padding only when a label exists and right padding for corner actions (superseded by 0183 flex controls) |
| `0153-text-heading-color.diff` | `rebased` | adds per-level heading_colors / heading_color / heading_level_color to TextViewStyle (base + component + compat + theme_compat) and applies it in BlockNode::Heading after muted H6 default (heading_color_is_opt_in_and_part_of_the_fingerprint, heading_color_takes_the_level, component_heading_color_reaches_the_rendered_style) |
| `0155-text-decoration-slots.diff` | `rebased` | adds decorations.rs, layout_counters, bold gradient, heading/hr/blockquote/link-marker slots and TextViewStyle::with_decorations on v1.0.0 TextLayout (ShapedGlyph cloned for GPUI 0.3.0, theme_compat literal updated); painted_rows aligns rows and paint_link_markers uses aligned_range_rects on RTL lines; input half goes to #3941 |
| `0156-editor-one-pass-source-wrap.diff` | `rebased` | S5d (#3955): measured on v1.0.0 (okilum-build-nas) that first frame still runs 3 full wraps on 20k lines (prep 223 ms + set_font 227 ms + set_width 200 ms, version=3); shrunk to DisplayMap/WrapMap/TextWrapper::{set_font_and_layout, set_layout, font_is}, Relayout, InputBaseState::last_relayout, LayoutDiagnostics::relayouts and one-pass prepaint in element.rs; SourceRows dropped (#2783 LinesFrom) and AsciiWrap dropped (#3974/#4572/#4573 MonospaceWidths/CharWidths + #3691 WidthRange) (first_frame_combines_font_width_and_indent_into_one_relayout) |
| `0157-context-menu-release-with-window.diff` | `drop` | upstream #3224 (21622a70) breaks the same Rc cycle; its test open_without_dismiss_releases_the_menu_entity covers the release |
| `0158-editor-borrowed-paragraph-direction.diff` | `rebased` | S5d (#3955): adds bidi_geometry::paragraph_is_rtl_chars(impl Iterator<Item = char>), switches paragraph_rtl_at to borrowed slice_line(line).chars() without to_string(), and tracks LayoutDiagnostics::{paragraph_direction_queries, paragraph_direction_source_bytes} (paragraph_direction_iterator_preserves_first_strong_semantics) |
| `0159-popup-ui-viewport-clamp.diff` | `rebased` | S5e (#3956): rebased popup_menu.rs (scrollable: true default + viewport_size().height - 16 px clamp over rem-scaled default and explicit max_height; oversized_menu_clamps_to_viewport_height_and_scrolls); Root::add_overlay dropped (superseded by gpui_base::Root::register_plugin for okilum-shell-kit::ui_zoom in S5f #3957); Window::set_ui_scale(1.5) zoomed-viewport test variant verified in S5f once approved gpui/0003-window-ui-scale.diff is applied |
| `0160-hr-ornament.diff` | `rebased` | adds HrOrnament and OrnamentGlyph vector path painting to HorizontalRule and BlockNode::HorizontalRule canvas branch |
| `0161-italic-colour-slot.diff` | `rebased` | adds TextDecorations::italic and applies it in mark_highlight for plain italic only (italic_slot_colours_plain_italic_only) |
| `0162-markdown-html-breaks.diff` | `rebased` | upstream #3569 (7f46cdf2) breaks the line at <br> and #4641 (4f81dc1f) folds the space after it; only "a trailing <br> adds no empty line" remains |
| `0163-text-render-model-html.diff` | `rebased` | on the 1.0 node model: a surface writes as a blockquote, a custom block as its text |
| `0164-markdown-ordered-start-code-spans.diff` | `rebased` | ordered list start is upstream #3204 (ce926713); code span line endings and the render-model <ol start> remain |
| `0165-markdown-loose-lists.diff` | `rebased` | no list-level field: every item of a loose list gets the item spread upstream already draws |
| `0166-markdown-inline-html-marks.diff` | `rebased` | upstream #3178 (3a4a2301) and #4263 (58eefcde) pair inline tags in Markdown; unclosed tags marking to container end, strike/ins/kbd/samp in HTML and the highlight decoration slot (TextDecorations::highlight, default_highlight, highlight_slot_colours_default_marks_only) remain |
| `0167-html-tables-pre-colour.diff` | `rebased` | <pre> as a code block is upstream #3899 (821f7d56), pre whitespace through the minifier #3570 (114c0d99) and #3581 (49fb39eb); CSS text colours (contrast checked against the theme background), header-less HTML tables and blank-line table joins remain |
| `0168-markdown-html-text-indented-code-alt.diff` | `rebased` | indented-code tab columns, block-quote code joins and nested image alt, with Kit tests that fail on v1.0.0; the bare-HTML-text gap (document.rs, node.rs) waits for the layout slice |
| `0169-editor-keyboard-selection-scroll.diff` | `rebased` | S5c (#3954): upstream v1.0.0 already scrolls on keyboard selection via select_all_cursors_to_with_affinity and resolves off-screen targets via display_map.offset_to_display_row; shrunk to shift-pageup/shift-pagedown (SelectPageUp/SelectPageDown) + macOS cmd-shift-home/cmd-shift-end and select_page_up/select_page_down handlers (select_page_down_and_up_extend_selection_and_scroll_active_end_into_view) |
| `0170-markdown-conformance-tail.diff` | `rebased` | a quoted > in a tag already parses upstream; block-level inline HTML marks across blank lines and Markdown inside HTML table cells remain |
| `0171-editor-frame-latency-and-windowed-ascii.diff` | `rebased` | popup half only (hover notifies only on a selection change); S5d (#3955) dropped input half (WindowedMonospaceAscii >= 64 KiB superseded by upstream #4348 03d20784 WINDOWED_LINE_MIN_BYTES=2048 + LongLineCache + CellIndex; set_direction_exempt_lines -> bool folded into 0057) |
| `0172-reuse-printable-ascii-rows-after-edits.diff` | `drop` | S5d (#3955): covered upstream by #4348 (03d20784); LongLineCache reuses cached CellIndex across edits when line text matches (long_lines::tests::*) |
| `0173-list-marker-slot.diff` | `rebased` | adds TextDecorations::list_marker and applies it to the list-item prefix after list_style refinement; input marker_paint half goes to #3941 |
| `0174-blockquote-lead-mark.diff` | `rebased` | adds BlockquoteLeadMark and NodeRenderOptions::{in_blockquote, quote_lead_mark} painted in v1.0.0's 0.9*body_font_size blockquote left padding (blockquote_lead_mark_never_appears_in_copied_text); input half goes to #3941 |
| `0175-formatting-mark-slot.diff` | `rebased` | adds TextDecorations::formatting_mark slot; input marker_paint and projection half goes to #3941 |
| `0176-task-box-slot.diff` | `rebased` | adds TaskBox, TextDecorations::task_box and NodeRenderOptions::checked_task_text on v1.0.0 task rows (preserving task_toggle click handler); input half goes to #3941 |
| `0177-tag-pill-slot.diff` | `rebased` | adds TagDecoration, TextDecorations::tag, inline_tag_ranges on mapped_inline in markdown.rs, TextMark::tag, TextViewStyle::primary and tag caching in ParagraphRender/FlowText/InlineFlowItem::Text (test_inline_obsidian_tags, tag_slot_colours_and_italicises_tags); paint_tag_pills uses aligned_range_rects on RTL lines; input half goes to #3941 |
| `0179-paint-fixed-quote-lead-mark.diff` | `rebased` | replaces text-shaped BlockquoteLeadMark with fixed !! quad painting clamped to line_height; input half goes to #3941 |
| `0180-text-view-wait-for-preparation.diff` | `rebased` | stores parse_results receiver clone and adds wait_for_preparation calling upstream commit_parsed_update directly (wait_for_preparation_applies_pending_large_parse_synchronously) |
| `0181-editor-line-adornments.diff` | `rebased` | S5c (#3954): adds InputBaseState::{document_revision, set_line_adornments} (keyed on v1.0.0 document_revision instead of retired SourceStamp) and prepaint/paint of revision-bound gutter overlays in element.rs (line_adornments_render_for_matching_revision_and_suppress_when_stale) |
| `0182-reading-density.diff` | `rebased` | adds prose_line_height and heading_spacing to TextViewStyle (base + component + compat + theme_compat), applies them in BlockNode::Paragraph/Heading, and anchors scrollable list via preserve_zoom_anchor on density changes (reading_density_style_fields_affect_equality) |
| `0183-code-block-controls.diff` | `rebased` | places non-scrolling code-block controls in a flex row beside wrapping code and falls back to explicit fence lang before lazy resolution while preserving upstream pinned actions for overflow-y scroll code blocks (code_block_controls_sit_beside_code_without_overlapping) |
| `0184-markdown-html-guard-without-lowercase-copy.diff` | `rebased` | clean on the reworked chunker |
| `0186-popup-element-item-shrink.diff` | `applies` | clean |
| `0187-blockquote-copy-paragraphs.diff` | `rebased` | inserts blank quoted line between paragraphs in BlockNode::Blockquote SelectedSource copy (blockquote_lead_mark_never_appears_in_copied_text) |
| `0188-text-link-tooltip-opt-out.diff` | `rebased` | suppresses the fallback text tooltip on both inline links and external-link marker objects, and wires link_hover_handler onto external-link markers |
| `0189-linux-csd-resize-zones.diff` | `rebased` | keeps upstream rounded corners, corner radii and frame shadow; Linux zones and logical viewport size on top |
| `0190-text-view-spell-underlines.diff` | `rebased` | adds SourceRun tracking in markdown.rs, aligned_pieces/spell_marks/spell_styles in node.rs (supporting BlockNode::Surface and BlockNode::Custom) and TextViewState::{set_spell_marks, spell_mark_ranges} (spell_marks_follow_source_offsets_through_markup, spell_marks_place_repeats_markup_escapes_and_unicode, spell_marks_wait_for_the_parse_of_their_source) |
| `0191-text-view-source-press.diff` | `rebased` | extends TextSecondaryPress with segment/segment_offset, adds TextView::on_text_click (via aligned_index_for_position) and TextViewState::source_offset_at across gpui-base and gpui-component compat (source_offset_at_maps_repeated_paragraphs_and_skips_code) |
<!-- read-rebase:end -->
