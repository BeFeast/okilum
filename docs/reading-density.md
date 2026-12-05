# Markdown reading density

Proposal for approval. Add an app-wide **Reading density** row to **Settings →
Appearance**, immediately after **Text size**. Use the existing single-selection
button-group pattern. Offer **Compact / Comfortable / Spacious**
(«Плотно / Удобно / Свободно»). Switch the open Reader in place and remember the
selection across launches.

## Proposed values

| Mode | Prose line-height | Paragraph gap | Extra space above H2–H6 | Space below H1–H6 |
| --- | ---: | ---: | ---: | ---: |
| Compact | 1.618034 | 0.75 rem | 0 rem | 0.30 rem |
| Comfortable (default) | 1.65 | 0.90 rem | 0.65 rem | 0.50 rem |
| Spacious | 1.80 | 1.10 rem | 0.90 rem | 0.65 rem |

Line-height multiplies the rendered font size. The other values use the GPUI
window rem so they follow UI zoom and match existing block spacing units. Add the
heading top space to the preceding block's own spacing. After a regular body
paragraph, the space before H2 is 0.75, 1.55, and 2.00 rem respectively, excluding
the line boxes. H1 keeps the existing zero top inset. Tight lists retain their
existing item spacing rules and inherit the prose line-height for wrapped text.

At the 15.5 px default body size, GPUI rounds the three line heights to 25,
26, and 28 px. The new default improves section grouping primarily through
vertical space around headings, with a smaller increase in leading and
paragraph separation. Spacious makes those differences more apparent. Compact
preserves the current typography.

The reader column continues to use **Normal note width** (740 px by default,
560–1200 px in 10 px steps), the existing full-width toggle, and the existing
zoom behavior. The setting changes the rendered Markdown Reader. Source editing,
Live Preview, file viewers and app chrome keep their own layout policies.

## Baseline and integration

Baseline `6a86f3305`, with the pinned GPUI-kit checkout and the repository patch
stack applied.

- [Reader TextView](../crates/okilum-shell/src/reader_window_view.rs#L831) sets
  document family and size and inherits GPUI line-height. The default is
  [15.5 px Noto Sans](../crates/okilum-shell-kit/src/brand.rs#L17) with the
  [GPUI TextStyle default](https://docs.rs/crate/gpui-pre/0.3.3/source/src/style.rs#494)
  `phi()` ([1.618034](https://docs.rs/crate/gpui-pre/0.3.3/source/src/geometry.rs#3710)).
- [Markdown style](../crates/okilum-shell-text/src/markdown_style.rs#L35)
  overrides the generic paragraph gap to 0.75 rem. In the generated
  `vendor/gpui-component/crates/base/src/text/node.rs:3139` and `:3168`,
  nonfinal paragraphs outside tight lists get this bottom padding. At
  `:3217` the heading gets 0.30 rem bottom padding and zero explicit top
  padding. The previous block may contribute its own spacing.
- [Appearance](../crates/okilum-shell/src/reader_settings.rs#L1615) uses
  `setting_row`, with [reading controls](../crates/okilum-shell/src/reader_settings.rs#L1679)
  in a shared group. That group has
  [Text size and Normal note width](../crates/okilum-shell/src/reader_reading_controls.rs#L6).
  The [width default](../crates/okilum-shell-kit/src/reader_layout.rs#L318)
  and [column resolver](../crates/okilum-shell-kit/src/reader_ui_state.rs#L2108)
  already handle fixed and full-width modes.

Persist `reading_density` in
[`reader_ui_state::Saved`](../crates/okilum-shell-kit/src/reader_ui_state.rs#L184)
as `compact`, `comfortable` or `spacious`. Missing or unknown values resolve
to `comfortable`. Add independent dirty-state tracking for merge-on-save so
an unrelated preference write from a sibling process preserves the selected
density. Reuse scheduled save and window refresh from the reading controls.

Resolve one set of metrics at the main Reader's
[`document_style` call](../crates/okilum-shell/src/reader_window_view.rs#L737).
Pass relative line-height to the main TextView and use its existing
`paragraph_gap` style field. Expose heading padding as an opt-in TextViewStyle
value through the existing GPUI-kit compatibility adapter and a small vendored
diff. Keep the vendored defaults (0 top / 0.30 rem bottom) for other callers.
Preserve heading size, weight and color, list indentation, and fenced-code
typography. Include the metrics in the style equality and remeasurement path
so already-measured blocks reflow when the choice changes. Reuse the current
visible block as the scroll anchor so toggling does not send a reader to the
top of a long note.

## Native acceptance sketch

1. Add a synthetic note with a two-line paragraph containing unique,
   OCR-stable words at the start of each line (an explicit Markdown hard
   break), consecutive prose paragraphs, H1 and H2, a tight list with a
   naturally wrapped item, a link and collapsed frontmatter. Use fixed
   740 px normal width, 15.5 px body size, 100% text and UI zoom and a
   1366 × 768 light-theme rig.
2. Capture a fresh profile, then select Compact, Comfortable, and Spacious
   through Settings → Appearance with the note open. Reuse the same region
   and `layout:` word pairs. Measure the two lines of prose, the last line of
   one paragraph to the next paragraph, the last line before H2 to H2, and H2
   to its following paragraph. Use `more_than` for paragraph gap versus the
   prose-line control and `less_than` for the gap after H2 versus the gap
   before it. Calibrate OCR bounds from the actual frames.
3. The rig compares `more_than` and `less_than` pairs inside one frame.
   Compare the across-mode gap values in `result.json` for the same pairs:
   Compact < Comfortable < Spacious. The fresh profile must match
   Comfortable, and Compact must match the pre-change baseline within OCR
   rounding tolerance. Use identical line-start markers on each side of a
   horizontal gap assertion or assert a stable soft-wrap boundary across
   modes. Add a 24 px body-size check if the default size's one-pixel
   Compact-to-Comfortable line delta is too close to OCR rounding.
4. Relaunch the same profile with Spacious selected and check both the
   selected control and geometry. Confirm the width and text-size choices
   persist independently, switching also updates a second open Reader,
   and a selection or link still works after reflow. Repeat the agreed
   visual check on macOS with the same real note.
