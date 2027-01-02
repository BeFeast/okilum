//! #3073: opening a 10 MiB note in Source froze the UI thread. The editor's
//! first frame wrapped every row of the note twice (once for the wrap width,
//! once for the wrapping indent), each time through gpui's decoded-char
//! wrapper and a rope lookup per row. It now wraps once, ASCII rows through a
//! byte-table copy of the same wrapper, and walks the rows in one pass. These
//! tests pin the single re-wrap and that the result is unchanged.
//!
//! Since GPUI Kit 1.0 the editor paints a tab up to the next tab stop and
//! wraps by that painted width (#4007). gpui's wrapper gives a tab its glyph
//! width instead, so the reference here is gpui's wrapping rule with tab-stop
//! widths: it equals gpui's wrapper on every line without a tab, and on lines
//! with tabs it gives the rows the editor paints.
use core::prelude::v1::test;
use gpui::*;
use gpui_component::{
    input::{DisplayMap, Editor, EditorState, Rope, TabSize, WrappingIndent},
    Root,
};
use unicode_segmentation::UnicodeSegmentation as _;

const FONT_SIZE: Pixels = px(13.);

fn source_font() -> Font {
    font("Okilum Test Mono")
}

/// A small deterministic generator: the same lines on every run.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self, below: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 33) as usize) % below
    }
}

/// ASCII lines that exercise every branch of the wrapper: words and spaces,
/// punctuation that is and is not a word character, leading indentation, runs
/// of spaces, words longer than the width, tabs and a CR.
fn ascii_lines() -> Vec<String> {
    const WORDS: &[&str] = &[
        "a",
        "notes",
        "field",
        "-",
        "x_y",
        "3.14",
        "I'm",
        "@who",
        "#tag",
        "100%",
        "a/b",
        "foo?b=2",
        "(see)",
        "[x]",
        "{y}",
        "plz!",
        "\"q\"",
        "<tag>",
        "a+b",
        "c*d",
        "e&f",
        "|",
        "\\",
        "`code`",
        "~",
        "^",
        ",",
        ";",
        ":",
        "=",
        "\t",
        "\r",
        "averyveryveryverylongwordwithoutanybreaks",
    ];
    let mut rng = Lcg(3073);
    let mut lines = vec![
        String::new(),
        " ".into(),
        "    ".into(),
        "x".into(),
        "\r".into(),
        "a".repeat(400),
    ];
    for _ in 0..600 {
        let mut line = " ".repeat(rng.next(4) * rng.next(3));
        for _ in 0..rng.next(40) {
            line.push_str(WORDS[rng.next(WORDS.len())]);
            line.push_str(&" ".repeat(rng.next(3)));
        }
        lines.push(line);
    }
    lines
}

/// gpui's wrapping rule over rows as wide as the editor paints them.
///
/// The editor shapes a row and moves everything after a tab so the tab ends
/// on the next multiple of `tab_size` spaces, counted from the start of that
/// row: a soft-wrapped row starts its own stops. This reference measures each
/// row that way, independently of the editor's wrapper, and picks breaks by
/// the steps of `gpui::LineWrapper::wrap_line` (text fragments,
/// `IndentAdjustment::SameIndent`): the same break opportunities and grapheme
/// boundaries, a row ends before the grapheme that overflows it, at the last
/// break opportunity when the carried text fits a row, and the first wrap fixes
/// the continuation indent at the leading spaces.
struct TabStopWrapper {
    text_system: WindowTextSystem,
    font: Font,
    stop: f64,
}

impl TabStopWrapper {
    /// A tab that starts within this distance below a stop counts as on it:
    /// glyph positions are `f32` sums and can fall a hair short of a stop.
    const ON_STOP: f64 = 0.01;

    fn new(font: &Font, tab_size: usize, cx: &App) -> Self {
        let font_id = cx.text_system().resolve_font(font);
        let space = cx.text_system().layout_width(font_id, FONT_SIZE, ' ');
        Self {
            text_system: WindowTextSystem::new(cx.text_system().clone()),
            font: font.clone(),
            stop: f64::from(f32::from(space * tab_size as f32)),
        }
    }

    /// The painted width of `text` drawn as one row.
    fn row_width(&self, text: &str) -> Pixels {
        let run = TextRun {
            len: text.len(),
            font: self.font.clone(),
            color: black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let layout = self.text_system.layout_line(text, FONT_SIZE, &[run], None);
        let x_at = |index: usize| {
            layout
                .runs
                .iter()
                .flat_map(|run| &run.glyphs)
                .find(|glyph| glyph.index >= index)
                .map_or(layout.width, |glyph| glyph.position.x)
        };
        let mut shift = 0_f64;
        for (ix, _) in text.match_indices('\t') {
            let start = f64::from(f32::from(x_at(ix))) + shift;
            let end = f64::from(f32::from(x_at(ix + 1)));
            let next = self.stop * (((start + Self::ON_STOP) / self.stop).floor() + 1.);
            shift = next - end;
        }
        layout.width + px(shift as f32)
    }

    /// `(boundary, next_indent)` pairs, as `LineWrapper::wrap_line` returns them
    /// for `adjustment` (`SameIndent` or `NoIndent`).
    fn wrap(
        &self,
        line: &str,
        wrap_width: Pixels,
        adjustment: gpui::IndentAdjustment,
    ) -> Vec<(usize, u32)> {
        let same = match adjustment {
            gpui::IndentAdjustment::SameIndent => true,
            gpui::IndentAdjustment::NoIndent => false,
            gpui::IndentAdjustment::ExtraColumns(_) => unimplemented!("not a Source mode"),
        };
        let breaks: Vec<usize> =
            icu_segmenter::LineSegmenter::new_for_non_complex_scripts(Default::default())
                .segment_str(line)
                .collect();
        let ends: Vec<usize> = line
            .grapheme_indices(true)
            .map(|(ix, grapheme)| ix + grapheme.len())
            .collect();
        let first_non_space = line.find(|c| c != ' ');
        let mut result = Vec::new();
        let mut indent: Option<u32> = None;
        let mut start = 0;
        loop {
            // A continuation row starts where its indent spaces end.
            let indent_width = self.row_width(&" ".repeat(indent.unwrap_or(0) as usize));
            let available = wrap_width - indent_width;
            let first = ends.partition_point(|&end| end <= start);
            if first == ends.len() {
                break;
            }
            // Graphemes of the row that fit: widths grow with every grapheme.
            let rest = &ends[first..];
            let fit = rest.partition_point(|&end| self.row_width(&line[start..end]) <= available);
            if fit == rest.len() {
                break;
            }
            // The grapheme that overflows the row; the first one always stays.
            let over = fit.max(1);
            if over == rest.len() {
                break;
            }
            let (overflow, carried_end) = (rest[over - 1], rest[over]);
            let candidate = breaks[..breaks.partition_point(|&ix| ix <= overflow)]
                .iter()
                .rev()
                .copied()
                .find(|&ix| ends.binary_search(&ix).is_ok())
                .filter(|&ix| ix > start && first_non_space.is_some_and(|nw| nw < ix));
            let wrap_at = match candidate {
                Some(ix) if self.row_width(&line[ix..carried_end]) <= wrap_width => ix,
                _ => overflow,
            };
            if !same {
                indent = Some(0);
            } else if indent.is_none() {
                indent = first_non_space
                    .filter(|&nw| nw < carried_end)
                    .map(|nw| LineWrapper::MAX_INDENT.min(nw.saturating_sub(start) as u32));
            }
            result.push((wrap_at, indent.unwrap_or(0)));
            start = wrap_at;
        }
        result
    }
}

/// The widths of the test text system, per column of the wrap width.
fn source_em(cx: &App) -> Pixels {
    let font = source_font();
    cx.text_system()
        .layout_width(cx.text_system().resolve_font(&font), FONT_SIZE, 'm')
}

/// The reference wrapper gives exactly the boundaries and indents of
/// `gpui::LineWrapper::wrap_line` for the same font, size and width on every
/// line without a tab (CR included), and differs on lines with tabs, where it
/// follows the editor's tab stops. A change to gpui's wrapping rules after an
/// upgrade makes this fail.
#[gpui::test]
fn issue3073_ascii_wrap_matches_the_line_wrapper(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let font = source_font();
        let mut wrapper = cx.text_system().line_wrapper(font.clone(), FONT_SIZE);
        let tabs = TabStopWrapper::new(&font, TabSize::default().tab_size, cx);
        let em = source_em(cx);
        assert!(em > px(0.), "positive control: the test font has widths");
        let (mut wrapped, mut several, mut indented, mut with_cr) = (0, 0, 0, 0);
        let mut tab_lines_differ = 0;
        for line in ascii_lines() {
            // Half columns: gpui's wrapper sums widths by subtracting earlier
            // rows, so at a width that a row fills exactly f32 rounding
            // decides the fit, differently from row to row.
            for columns in [1.5, 3.5, 8.5, 20.5, 41.5, 80.5, 200.5] {
                let width = em * columns;
                let expected: Vec<(usize, u32)> = wrapper
                    .wrap_line(
                        &[LineFragment::text(&line)],
                        width,
                        gpui::IndentAdjustment::default(),
                    )
                    .map(|b| (b.ix, b.next_indent))
                    .collect();
                let actual = tabs.wrap(&line, width, gpui::IndentAdjustment::SameIndent);
                if line.contains('\t') {
                    tab_lines_differ += usize::from(actual != expected);
                    continue;
                }
                assert_eq!(actual, expected, "line {line:?} at {columns} columns");
                wrapped += usize::from(!expected.is_empty());
                several += usize::from(expected.len() > 2);
                indented += usize::from(expected.iter().any(|(_, indent)| *indent > 0));
                with_cr += usize::from(line.contains('\r') && !expected.is_empty());
            }
        }
        assert!(
            wrapped > 500 && several > 250 && indented > 50 && with_cr > 50,
            "positive control: {wrapped} wrapped, {several} with 3+ boundaries, \
             {indented} indented, {with_cr} with a CR"
        );
        assert!(
            tab_lines_differ > 100,
            "positive control: tab stops change {tab_lines_differ} wraps"
        );
    });
}

/// Start offsets of the rows a buffer line takes, with `wrap(text, adjustment)`
/// as the line wrapper. `Same` keeps the leading spaces as the continuation
/// indent (`IndentAdjustment::SameIndent`). `None` wraps as the editor does:
/// the first row as is, then the rest of the line as text of its own, flush
/// left at the full width (`IndentAdjustment::NoIndent`), as
/// `WrappingIndent::None` documents. (Before, the rest got gpui's default
/// `SameIndent`, an indent of its leading spaces the editor never draws, #4007.)
fn expected_row_starts(
    mut wrap: impl FnMut(&str, gpui::IndentAdjustment) -> Vec<usize>,
    line: &str,
    indent: WrappingIndent,
) -> Vec<usize> {
    let boundaries = match indent {
        WrappingIndent::Same => wrap(line, gpui::IndentAdjustment::SameIndent),
        WrappingIndent::None => match wrap(line, gpui::IndentAdjustment::NoIndent)
            .first()
            .copied()
        {
            Some(first) => std::iter::once(first)
                .chain(
                    wrap(&line[first..], gpui::IndentAdjustment::NoIndent)
                        .into_iter()
                        .map(|ix| first + ix),
                )
                .collect(),
            None => Vec::new(),
        },
    };
    let last = boundaries.last().copied().unwrap_or(0);
    let mut starts = vec![0];
    starts.extend(boundaries);
    if !(last < line.len() || last == 0) {
        starts.pop();
    }
    starts
}

/// Rows of a note at or above which the editor lays rows out on several
/// threads (`PARALLEL_ROWS` in vendor patch 0156).
const PARALLEL_ROWS: usize = 16 * 1024;

/// An emoji row: the editor shapes it with emoji runs on the calling thread.
const EMOJI_ROW: &str = "brain 🧠 coder 👩\u{200d}💻 flag 🇮🇱 and a few more words to wrap";

/// A note long enough to be laid out on several threads, whose rows span
/// rope chunks, end in CR, are empty, are not ASCII (no emoji, so gpui wraps
/// them as one text fragment), carry emoji, and that ends with a LF.
fn mixed_note() -> String {
    let mut rng = Lcg(653);
    let mut lines = Vec::new();
    for _ in 0..28 {
        lines.extend(ascii_lines());
        lines.push(EMOJI_ROW.repeat(3));
    }
    lines.push("Шла Саша по шоссе и сосала сушку ".repeat(30));
    lines.push("שלום עולם ".repeat(40));
    lines.push("crlf row\r".into());
    lines.push(String::new());
    for _ in 0..40 {
        let len = 2_000 + rng.next(6_000);
        lines.push("word ".repeat(len / 5));
    }
    let mut note = lines.join("\n");
    note.push('\n');
    note
}

/// Laid out through the editor's display map, every row starts exactly where
/// the reference wrapper starts it, in both indent modes: gpui's wrapper on
/// lines without a tab, gpui's rule with the editor's tab stops on lines with
/// one. One layout change for width and indent re-wraps the note once.
///
/// Control: the same reference with a tab stop one space wider disagrees with
/// the map, so the tab lines check the stops the editor paints.
#[gpui::test]
fn issue3073_display_map_rows_match_the_line_wrapper(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let note = mixed_note();
        let lines: Vec<&str> = note.split('\n').collect();
        assert!(
            lines.iter().any(|line| line.len() > 4_096),
            "positive control: rows span rope chunks"
        );
        assert!(
            lines.len() > PARALLEL_ROWS,
            "positive control: {} rows take the parallel layout",
            lines.len()
        );
        let font = source_font();
        let em = source_em(cx);
        let mut wrapper = cx.text_system().line_wrapper(font.clone(), FONT_SIZE);
        // A display map wraps with the editor's default tab size.
        let tab_size = TabSize::default().tab_size;
        let tabs = TabStopWrapper::new(&font, tab_size, cx);
        let wider_tabs = TabStopWrapper::new(&font, tab_size + 1, cx);
        let mut line_starts = Vec::with_capacity(lines.len());
        let mut offset = 0;
        for line in &lines {
            line_starts.push(offset);
            offset += line.len() + 1;
        }
        let (mut tab_lines, mut tab_lines_wrapped, mut wider_tabs_differ) = (0, 0, 0);
        for indent in [WrappingIndent::None, WrappingIndent::Same] {
            for columns in [9., 33., 96.] {
                let width = em * columns;
                let mut map = DisplayMap::new(font.clone(), FONT_SIZE, None);
                map.set_text(&Rope::from(note.as_str()), cx);
                assert!(
                    map.set_layout(Some(width), indent, cx),
                    "a new layout re-wraps"
                );
                assert!(
                    !map.set_layout(Some(width), indent, cx),
                    "the same layout does not re-wrap again"
                );
                assert_eq!(
                    map.buffer_line_count(),
                    lines.len(),
                    "one buffer line per row"
                );
                let mut total = 0;
                let mut multi = 0;
                // An emoji row, laid out alone (one thread), is the reference
                // for the emoji rows the threads hand back.
                let emoji_rows = {
                    let mut alone = DisplayMap::new(font.clone(), FONT_SIZE, None);
                    alone.set_text(&Rope::from(EMOJI_ROW.repeat(3)), cx);
                    alone.set_layout(Some(width), indent, cx);
                    alone.display_row_count()
                };
                let reference = |tabs: &TabStopWrapper, line: &str| {
                    expected_row_starts(
                        |text, adjustment| {
                            tabs.wrap(text, width, adjustment)
                                .into_iter()
                                .map(|b| b.0)
                                .collect()
                        },
                        line,
                        indent,
                    )
                };
                for (ix, line) in lines.iter().enumerate() {
                    let display_rows = map
                        .buffer_line_to_display_row_range(ix)
                        .expect("every line is shown");
                    let rows = display_rows.len();
                    total += rows;
                    multi += usize::from(rows > 1);
                    if line.contains('🧠') {
                        assert_eq!(rows, emoji_rows, "emoji line {ix}, {indent:?}, {columns}");
                        continue;
                    }
                    let expected = reference(&tabs, line);
                    if !line.contains('\t') {
                        let gpui_rows = expected_row_starts(
                            |text, adjustment| {
                                wrapper
                                    .wrap_line(&[LineFragment::text(text)], width, adjustment)
                                    .map(|b| b.ix)
                                    .collect()
                            },
                            line,
                            indent,
                        );
                        assert_eq!(
                            expected, gpui_rows,
                            "the reference is gpui's wrapper without tabs: line {ix}"
                        );
                    } else {
                        tab_lines += 1;
                        tab_lines_wrapped += usize::from(expected.len() > 1);
                        wider_tabs_differ += usize::from(reference(&wider_tabs, line) != expected);
                    }
                    let starts: Vec<usize> = display_rows
                        .map(|row| map.display_row_column_to_offset(row, 0) - line_starts[ix])
                        .collect();
                    assert_eq!(
                        starts, expected,
                        "row starts of line {ix} ({line:?}), {indent:?}, {columns} columns"
                    );
                    assert_eq!(
                        rows,
                        expected.len(),
                        "line {ix} ({} bytes), {indent:?}, {columns} columns",
                        line.len()
                    );
                }
                assert_eq!(map.display_row_count(), total);
                assert!(
                    multi > 100,
                    "positive control: {multi} lines wrap at {columns} columns"
                );
            }
        }
        assert!(
            tab_lines > 1_000 && tab_lines_wrapped > 1_000,
            "positive control: {tab_lines} tab lines, {tab_lines_wrapped} wrapped"
        );
        assert!(
            wider_tabs_differ > 500,
            "control: a wider tab stop changes {wider_tabs_differ} tab lines' rows"
        );
    });
}

struct Surface(Entity<EditorState>);
impl Render for Surface {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(Editor::new(&self.0).size_full())
    }
}

/// The first frame of a Source editor (soft wrap, no wrapping indent) wraps
/// the note once and records that re-wrap; before #3073 it wrapped it twice.
#[gpui::test]
fn issue3073_first_source_frame_wraps_the_note_once(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let note: String = (0..20_000)
        .map(|i| format!("Row {i} of a long note, with words that wrap at a narrow width.\n"))
        .collect();
    let mut input = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .line_number(false)
                .folding(false)
                .searchable(true)
                .soft_wrap(true)
                .wrapping_indent(WrappingIndent::None);
            state.enable_layout_diagnostics();
            state.set_value(note.clone(), window, cx);
            state
        });
        input = Some(state.clone());
        Root::new(cx.new(|_| Surface(state)), window, cx)
    });
    let input = input.unwrap();
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    input.read_with(visual, |state, _| {
        let diagnostics = state.layout_diagnostics().unwrap();
        assert!(
            diagnostics.layout_calls > 0,
            "positive control: the editor was laid out"
        );
        // The first layout sets the font size, the wrap width and the
        // wrapping indent.
        assert_eq!(
            diagnostics.relayouts, 1,
            "the first frame wraps the note once"
        );
        let relayout = state
            .last_relayout()
            .expect("the first frame records its re-wrap");
        assert!(
            relayout.rows > 0 && relayout.rows < 2_000,
            "large Source note defers off-screen wrapping on first frame (#4675), wrapped {} rows",
            relayout.rows
        );
    });
    // The same size again: no re-wrap. A new width: one more.
    visual.update(|window, cx| window.draw(cx).clear(cx));
    input.read_with(visual, |state, _| {
        assert_eq!(
            state.layout_diagnostics().unwrap().relayouts,
            1,
            "an unchanged layout"
        );
    });
    visual.simulate_resize(size(px(500.), px(300.)));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    input.read_with(visual, |state, _| {
        assert_eq!(
            state.layout_diagnostics().unwrap().relayouts,
            2,
            "a new width wraps once"
        );
    });
}

/// #4675: Jumping to EOF (`MoveToEnd`) in a large lazily-wrapped Source note
/// must keep the final buffer line visible in the viewport even when overscan
/// wrapping adds wrapped rows above the viewport top.
#[gpui::test]
fn issue4675_ctrl_end_keeps_eof_line_visible_with_lazy_wrap(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let mut note: String = (0..10_000)
        .map(|i| {
            format!(
                "Row {i:05} of a long note with enough words to soft-wrap across multiple visual rows in a narrow viewport.\n"
            )
        })
        .collect();
    note.push_str("```text\nroute: river -> harbor\npace: steady\n```\n");
    let last_row = note.lines().count();
    let fence_row = last_row - 1;
    let mut input = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .line_number(false)
                .folding(false)
                .searchable(true)
                .soft_wrap(true)
                .wrapping_indent(WrappingIndent::None);
            state.set_value(note.clone(), window, cx);
            state
        });
        input = Some(state.clone());
        Root::new(cx.new(|_| Surface(state)), window, cx)
    });
    let input = input.unwrap();
    visual.simulate_resize(size(px(480.), px(320.)));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));

    // Jump to EOF (Ctrl+End / MoveToEnd) and draw frames so overscan wraps above viewport.
    input.update_in(visual, |state, window, cx| {
        state.focus(window, cx);
    });
    visual.dispatch_action(gpui_component::input::MoveToEnd);
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));

    input.read_with(visual, |state, _| {
        assert_eq!(state.cursor(), note.len(), "caret moved to exact EOF");
        let visible = state.visible_row_range().expect("visible row range");
        assert!(
            visible.contains(&fence_row),
            "final fence row {fence_row} must remain visible after MoveToEnd, got visible_row_range={visible:?}"
        );
    });

    // Resize at EOF must keep the final fence visible.
    visual.simulate_resize(size(px(380.), px(320.)));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    input.read_with(visual, |state, _| {
        let visible = state.visible_row_range().expect("visible row range after resize");
        assert!(
            visible.contains(&fence_row),
            "final fence row {fence_row} must remain visible after resize at EOF, got visible_row_range={visible:?}"
        );
    });

    // Typing at EOF must retain the edit and keep the final line visible.
    input.update_in(visual, |state, window, cx| {
        state.insert("EOF_OK", window, cx);
    });
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    input.read_with(visual, |state, _| {
        assert!(state.value().ends_with("EOF_OK"), "edit retained at EOF");
        let visible = state
            .visible_row_range()
            .expect("visible row range after edit");
        assert!(
            visible.contains(&last_row),
            "edited EOF line {last_row} must remain visible, got visible_row_range={visible:?}"
        );
    });
}
