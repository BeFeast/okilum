# Colors of right-to-left text (#4442)

Approved by the project owner on 2026-12-27 (one core GPUI patch, for exactly
this fault). Not submitted upstream; that needs a separate approval.

## Problem

In a line that mixes Hebrew and English a link or a tag could be drawn in the
color of plain text, and the box behind a `==highlight==` was missing or behind
other letters.

`paint_line` (`gpui/src/text_system/line.rs`) walks the glyphs of a line in the
order the shaper lists them, and its style runs forwards only. Beside
right-to-left letters a glyph can stand earlier in the text than the one before
it. Its run is then behind, and it got the color of a later run.
`paint_line_background` has the same walk, and takes the ends of a box from the
glyphs where a run starts and stops in that order.

- cosmic-text (Linux) lists a line from the side it is read from. Two words of
  the other direction come out in reverse, so the first of them is affected.
- CoreText and DirectWrite list a line from the left of the screen. By the code
  every line with Hebrew is affected there, also one without any English.

## The patch

`scripts/patches/gpui/0005-right-to-left-colors.diff`, one file, on top of
`0004-right-to-left-decoration-ends.diff`:

- **Colors.** When a glyph is earlier in the text than the start of the current
  run, `paint_line` looks its run up again from the first one. In text without
  right-to-left letters no glyph goes back, so the new branch is never taken.
- **Boxes.** `paint_line_background` gets the text of the line. If it has
  right-to-left letters, the boxes are placed after the walk by
  `strokes_over_glyphs`, which places underlines since 0004. A run whose glyphs
  are not side by side gets one box for each stretch. Every other line takes the
  old path unchanged.
- One unit test covers the boxes in both glyph orders, and a Latin control.

`LineLayout::paint_background` gets a layout without its text, so it keeps the
old path. Neither GPUI Kit nor Okilum calls it.

## Alternatives

1. Put the glyphs in text order in Okilum's text system. That repairs the
   colors on Linux without a core patch, but not the boxes, and GPUI wraps text
   by the listed order: a wrapped label then stood 6 px out of its box at 1 of
   33 widths.
2. Wait for the next GPUI, see below. The boxes may stay wrong on Linux.
3. Leave the fault.

## Verification

- `scripts/patches/0238-rtl-color-tests.diff` adds tests only, to GPUI Kit's
  `TextView`, which draws Read. They use the platform's fonts and read the color
  of each letter and the boxes from the painted scene: links, tags, inline code,
  bold and highlights, at the start, in the middle and at the end of a row, in
  paragraphs of both directions. Each case also runs with the glyphs listed from
  the left, as on macOS and Windows. `scripts/ci/vendor-tests.sh` runs them in
  CI when the patch stack changes.
- `acceptance/rtl-tag-color.yaml` checks a tag, a link and a highlight on screen.
- `test_backgrounds_cover_right_to_left_glyphs` in the vendored crate.

## Upkeep

The patch touches one file. The two halves end at different times:

- **Colors:** upstream `87398e7bc` (zed-industries/gpui#519, 2026-12-14, after
  0.3.0) finds the run of each glyph by its place in the text. Drop this half
  with the first release that has it.
- **Boxes:** the same commit still takes the ends of a box from the glyphs as
  they are listed. Run the kit tests on the new version without this half before
  dropping it.

`scripts/gpui-0.3.0/manifest.json` pins the patch and the patched tree, so
`scripts/vendor-setup.sh --verify` fails when the patch is missing.

## Upstream plan

**Not submitted, needs separate approval.** The code owner is
[zed-industries/gpui](https://github.com/zed-industries/gpui), crate `gpui`,
file `crates/gpui/src/text_system/line.rs`. The colors need nothing more there.
The boxes would be a small PR with the unit test, written anew for the rows that
`87398e7bc` introduced, together with the strokes of 0004.
