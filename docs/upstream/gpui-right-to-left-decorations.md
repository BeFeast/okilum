# Underlines and strikethroughs of right-to-left text (#4407)

Approved by the project owner on 2026-12-26 (one core GPUI patch, for exactly
this fault). Not submitted upstream; that needs a separate approval.

## Problem

In Read the underline of a link in a Hebrew paragraph started at the first
letter of the link and ran to the right, under other words.

`paint_line` (`gpui/src/text_system/line.rs`) walks the glyphs of a line in the
order the shaper lists them. It starts a decoration at the x of the first glyph
of its run and ends it at the x of the first glyph after the run, or at the end
of the line. That holds only where the listed order, the text order and the
order on screen are the same. In a right-to-left line cosmic-text (Linux) lists
the glyphs from the right end, so the end is left of the start. CoreText and
DirectWrite list them from the left, so the text order runs backwards and the
run of a link in the middle is skipped.

## The patch

`scripts/patches/gpui/0004-right-to-left-decoration-ends.diff`, one file:

- `paint_line` gets the text of the line. If the line has an underline or a
  strikethrough and right-to-left letters, it notes where each glyph is placed
  and starts no decoration while it walks the glyphs.
- After the glyphs, `strokes_over_glyphs` puts them in screen order and joins
  neighbors of one decoration run. The left end of a stroke is its leftmost
  glyph, the right end is where the next glyph on the right starts, or the end
  of the line. A run whose glyphs are not side by side gets one stroke for each
  stretch.
- Every other line takes the old path unchanged.
- One unit test covers both glyph orders, an underline and a strikethrough.

`LineLayout::paint` gets a layout without its text, so it keeps the old path.
Neither GPUI Kit nor Okilum calls it.

Not changed, because the approval covers only the ends of these lines: the color
of the glyphs and the background of a run (`paint_line_background`). The next
patch does that, see
[gpui-right-to-left-colors.md](gpui-right-to-left-colors.md).

## Alternatives

1. Draw link underlines in the kit for right-to-left text: no core patch, but a
   second way to draw underlines, and strikethroughs stay wrong.
2. Swap the two ends when the end is left of the start: smaller, but it repairs
   only the order cosmic-text uses, and not a Hebrew link among other Hebrew
   words in a Latin paragraph.
3. Leave the fault.

## Verification

- `scripts/patches/0229-rtl-underline-tests.diff` adds tests only, to GPUI Kit's
  `TextView`, which draws Read. They use the platform's fonts and compare the
  painted lines with the painted glyphs of the link. `scripts/ci/vendor-tests.sh`
  runs them in CI when the patch stack changes.
- `acceptance/edit-hebrew-wrap.yaml`, the steps `read-link-underline`,
  `read-link-underline-second-row` and `read-beside-link`.
- `test_strokes_cover_right_to_left_glyphs` in the vendored crate has the glyph
  order of CoreText and DirectWrite, which a Linux run does not produce.

## Upkeep

The patch touches one file. On each GPUI upgrade check whether upstream places
decorations of right-to-left text itself; if so, drop the patch and keep the
kit tests and the scenario. Otherwise rebase it and run them: they fail
without it. `scripts/gpui-0.3.0/manifest.json` pins the patch and the patched
tree, so `scripts/vendor-setup.sh --verify` fails when the patch is missing.

## Upstream plan

**Not submitted, needs separate approval.** The code owner is
[zed-industries/gpui](https://github.com/zed-industries/gpui), crate `gpui`,
file `crates/gpui/src/text_system/line.rs`. The change is general and adds no
public API, so it fits a small PR with its unit test. The color and background
of right-to-left runs have the same cause and would belong in the same upstream
discussion.
