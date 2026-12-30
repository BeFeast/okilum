//! Source line numbers in the left margin of the note editor (#4383).
//!
//! Live Preview and Source draw them the same way, over the margin both keep
//! beside the note's text: the text column, clicks and the caret do not know
//! about them. A number stands at the first row of its source line, so a
//! wrapped line has one and lines that are not drawn have none.
use gpui::{
    canvas, point, px, App, Entity, Hsla, IntoElement, Pixels, SharedString, Styled as _,
    TextAlign, TextRun, Window,
};
use gpui_base::input::{EditorState, RopeExt as _};

/// Between a number and the text: Source marks extra blank lines there.
const TEXT_GAP: Pixels = px(16.);
/// Between a number and what a row hangs into the margin (`## `).
const HANG_GAP: Pixels = px(6.);
/// Between the widest number and the pane's edge.
const EDGE_GAP: Pixels = px(4.);
/// The margin has room for this many digits from the start, so the text does
/// not move when typing adds a digit.
const DIGITS: usize = 5;

/// How the numbers look; the application owns the fonts and colours.
#[derive(Clone, Debug, PartialEq)]
pub struct LineNumbers {
    pub font: SharedString,
    pub size: Pixels,
    pub color: Hsla,
    /// The number of the caret's line.
    pub active_color: Hsla,
    /// The note's own font, whose baseline the numbers share.
    pub text_font: SharedString,
    pub text_size: Pixels,
}

/// Where one number is drawn, in window coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NumberedRow {
    /// Zero-based source line.
    pub line: usize,
    pub top: Pixels,
    pub line_height: Pixels,
    /// The number ends here.
    pub right: Pixels,
    /// Size of the row's text over the note's: headings are larger.
    pub scale: f32,
}

/// Where the number of a row ends whose content starts at `row_left` in a
/// text column that starts at `text_left`.
pub(crate) fn number_right(text_left: Pixels, row_left: Pixels) -> Pixels {
    if row_left < text_left {
        (row_left - HANG_GAP).min(text_left - TEXT_GAP)
    } else {
        text_left - TEXT_GAP
    }
}

impl LineNumbers {
    /// The left margin the numbers of a file of `lines` lines need.
    pub fn margin(&self, lines: usize, window: &Window) -> Pixels {
        let digits = (lines.max(1).ilog10() as usize + 1).max(DIGITS);
        let mut font = window.text_style().font();
        font.family = self.font.clone();
        let system = window.text_system();
        let digit = system.layout_width(system.resolve_font(&font), self.size, '0');
        EDGE_GAP + digit * digits + TEXT_GAP
    }

    /// Draws the numbers of `rows`. A number that does not fit right of
    /// `left` is left out.
    pub(crate) fn paint(
        &self,
        rows: &[NumberedRow],
        active: usize,
        left: Pixels,
        window: &mut Window,
        cx: &mut App,
    ) {
        let mut font = window.text_style().font();
        font.family = self.text_font.clone();
        let text_font = font.clone();
        font.family = self.font.clone();
        for row in rows {
            let text = SharedString::from((row.line + 1).to_string());
            let run = TextRun {
                len: text.len(),
                font: font.clone(),
                color: if row.line == active {
                    self.active_color
                } else {
                    self.color
                },
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let system = window.text_system();
            let number = system.shape_line(text, self.size, &[run], None);
            let x = row.right - number.width;
            if x < left {
                continue;
            }
            // Text is centred in its row by its own metrics.
            let baseline = |font: &gpui::Font, size: Pixels| {
                let id = system.resolve_font(font);
                (system.ascent(id, size) - system.descent(id, size).abs()) / 2.
            };
            let drop =
                baseline(&text_font, self.text_size * row.scale) - baseline(&font, self.size);
            let _ = number.paint(
                point(x, row.top + drop),
                row.line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
    }
}

/// The numbered rows of the Source editor's last layout, whose text starts
/// `margin` right of the editor's edge.
pub fn source_rows(input: &EditorState, margin: Pixels) -> Vec<NumberedRow> {
    let right = number_right(
        input.input_bounds().left() + margin,
        input.input_bounds().left() + margin,
    );
    let mut line_height = None;
    input
        .visible_row_range()
        .unwrap_or_default()
        .filter_map(|line| {
            let bounds = input.row_bounds(line)?;
            let line_height = match line_height {
                Some(height) => height,
                None => {
                    let start = input.text().line_start_offset(line);
                    let height = input.range_to_bounds(&(start..start))?.size.height;
                    *line_height.insert(height)
                }
            };
            Some(NumberedRow {
                line,
                top: bounds.top(),
                line_height,
                right,
                scale: 1.,
            })
        })
        .collect()
}

/// Draws the numbers over the margin of the Source editor `input`. It goes
/// after the editor in a parent both fill, and takes no pointer events.
pub fn source_overlay(
    numbers: LineNumbers,
    input: Entity<EditorState>,
    margin: Pixels,
) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let state = input.read(cx);
            let rows = source_rows(state, margin);
            let active = state.text().offset_to_point(state.cursor()).row;
            window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                numbers.paint(&rows, active, bounds.left(), window, cx)
            });
        },
    )
    .absolute()
    .inset_0()
}
