//! Text of any script that wraps in the width it gets (#4446).
//!
//! GPUI breaks a line where its glyphs, in the order the shaper lists them, pass
//! the width. Right-to-left glyphs do not run from left to right, so text that
//! starts in Hebrew is not broken at all and leaves its box, and a click finds
//! another letter than the one under the pointer. Text without right-to-left
//! letters stays with GPUI, unchanged. Other text is broken into rows here, in
//! the order it is read, and each row is shaped alone, as GPUI Kit does for the
//! paragraphs of a note.
//!
//! No limit on the rows and no ellipsis: a caller cuts the text.
use crate::vendor_bidi_geometry::{paragraph_is_rtl, Geometry};
use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::button::Button;
use std::{
    cell::{Cell, RefCell, RefMut},
    ops::Range,
    rc::Rc,
};

type OnClick = Rc<dyn Fn(usize, &mut Window, &mut App)>;
type Tooltip = Rc<dyn Fn(usize, &mut Window, &mut App) -> AnyView>;

/// `text` as a label that wraps.
pub fn wrapped_label(id: impl Into<ElementId>, text: impl Into<SharedString>) -> WrappedLabel {
    WrappedLabel {
        id: id.into(),
        text: text.into(),
        highlights: Vec::new(),
        links: Vec::new(),
        on_click: None,
        tooltip: None,
    }
}

/// Installs the GPUI Kit overlay text renderer so notifications and tooltips
/// containing right-to-left text wrap through [`wrapped_label`], while all
/// other text stays on GPUI's default `SharedString` path unchanged (#4477).
pub fn install_overlay_text_renderer(cx: &mut App) {
    gpui_component::set_overlay_text_renderer(cx, |_role, id, text, _window, _cx| {
        if has_rtl_letters(&text) {
            wrapped_label(id, text).into_any_element()
        } else {
            text.into_any_element()
        }
    });
}

/// Kit's built-in button label forces a single line even on a wrapping button.
/// Keep its accessibility name when using custom content for right-to-left text.
pub fn wrapped_button_label(button: Button, text: String) -> Button {
    if !has_rtl_letters(&text) {
        return button.label(text);
    }
    let text = SharedString::from(text);
    button.accessibility_label(text.clone()).child(
        div()
            .min_w_0()
            .whitespace_normal()
            .child(wrapped_label("button-text", text)),
    )
}

#[derive(IntoElement)]
pub struct WrappedLabel {
    id: ElementId,
    text: SharedString,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    links: Vec<Range<usize>>,
    on_click: Option<OnClick>,
    tooltip: Option<Tooltip>,
}

impl WrappedLabel {
    /// Styles ranges of the text, in order and without overlap.
    pub fn highlights(mut self, highlights: Vec<(Range<usize>, HighlightStyle)>) -> Self {
        self.highlights = highlights;
        self
    }

    /// Calls `on_click` with the index of the range that is clicked.
    pub fn on_click(
        mut self,
        links: Vec<Range<usize>>,
        on_click: impl Fn(usize, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.links = links;
        self.on_click = Some(Rc::new(on_click));
        self
    }

    /// The tooltip of the range with this index, among those of `on_click`.
    pub fn tooltip(
        mut self,
        tooltip: impl Fn(usize, &mut Window, &mut App) -> AnyView + 'static,
    ) -> Self {
        self.tooltip = Some(Rc::new(tooltip));
        self
    }
}

impl RenderOnce for WrappedLabel {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        if has_rtl_letters(&self.text) {
            let kept = window.use_keyed_state(self.id.clone(), cx, |_, _| Kept::default());
            let kept = kept.read(cx).clone();
            kept.forget_pointer_on_change(&self);
            let tooltip = self.tooltip.clone();
            let hovered = kept.hovered.get().zip(tooltip);
            let label = BidiLabel {
                label: self,
                kept,
                shown: Rc::default(),
            };
            return match hovered {
                Some((ix, tooltip)) => div()
                    .id(("wrapped-label-tooltip", ix))
                    .tooltip(move |window, cx| tooltip(ix, window, cx))
                    .child(label)
                    .into_any_element(),
                None => label.into_any_element(),
            };
        }
        let text = StyledText::new(self.text).with_highlights(self.highlights);
        let Some(on_click) = self.on_click else {
            return text.into_any_element();
        };
        let links = self.links.clone();
        InteractiveText::new(self.id, text)
            .on_click(self.links, move |ix, window, cx| on_click(ix, window, cx))
            .when_some(self.tooltip, |text, tooltip| {
                text.tooltip(move |at, window, cx| {
                    let ix = links.iter().position(|link| link.contains(&at))?;
                    Some(tooltip(ix, window, cx))
                })
            })
            .into_any_element()
    }
}

/// Latin and Cyrillic text has no byte this high, so it is answered without
/// decoding.
fn has_rtl_letters(text: &str) -> bool {
    use unicode_bidi::BidiClass::{AL, R};
    text.bytes().any(|byte| byte >= 0xD6)
        && text
            .chars()
            .any(|c| matches!(unicode_bidi::bidi_class(c), R | AL))
}

struct BidiLabel {
    label: WrappedLabel,
    kept: Kept,
    /// The rows for the width it got.
    shown: Rc<Layout>,
}

/// The rows of a label, kept while it is on screen: breaking them on every
/// frame costs more than drawing them.
#[derive(Clone, Default)]
struct Kept {
    rows: Rc<RefCell<Rows>>,
    /// The text and links that `hovered` and `pressed` count in.
    links: Rc<RefCell<(SharedString, Vec<Range<usize>>)>>,
    /// The link under the pointer, for its tooltip.
    hovered: Rc<Cell<Option<usize>>>,
    /// The link that was pressed and not yet released.
    pressed: Rc<Cell<Option<usize>>>,
}

#[derive(Default)]
struct Rows {
    text: SharedString,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    style: Option<(TextStyle, Pixels)>,
    /// One for each width it was measured for.
    layouts: Vec<Rc<Layout>>,
}

impl Kept {
    /// Another text under the same id has other links: an index into the old
    /// ones must not reach its callbacks.
    fn forget_pointer_on_change(&self, label: &WrappedLabel) {
        let mut links = self.links.borrow_mut();
        if links.0 != label.text || links.1 != label.links {
            *links = (label.text.clone(), label.links.clone());
            self.hovered.set(None);
            self.pressed.set(None);
        }
    }

    /// The rows kept for this text and style, without those of another.
    fn rows(&self, label: &WrappedLabel, style: &TextStyle, rem_size: Pixels) -> RefMut<'_, Rows> {
        let mut kept = self.rows.borrow_mut();
        let same_style = kept
            .style
            .as_ref()
            .is_some_and(|(kept, rem)| kept == style && *rem == rem_size);
        if !same_style || kept.text != label.text || kept.highlights != label.highlights {
            *kept = Rows {
                text: label.text.clone(),
                highlights: label.highlights.clone(),
                style: Some((style.clone(), rem_size)),
                layouts: Vec::new(),
            };
        }
        kept
    }

    fn layout(
        &self,
        label: &WrappedLabel,
        style: &TextStyle,
        width: Option<Pixels>,
        window: &Window,
    ) -> Rc<Layout> {
        let mut kept = self.rows(label, style, window.rem_size());
        if let Some(layout) = kept.layouts.iter().find(|layout| layout.width == width) {
            return layout.clone();
        }
        // A panel that is being resized asks for a new width on every frame.
        if kept.layouts.len() == 4 {
            kept.layouts.remove(0);
        }
        let layout = Rc::new(lay_out(label, style, width, window));
        kept.layouts.push(layout.clone());
        layout
    }
}

/// The rows for one width, or without a limit.
#[derive(Default)]
struct Layout {
    width: Option<Pixels>,
    rows: Vec<Row>,
}

struct Row {
    /// Its bytes, without the space it is broken at.
    text: Range<usize>,
    line: ShapedLine,
    /// The length of the mark before the text in `line`.
    mark: usize,
    /// Whether its paragraph is read from the right.
    rtl: bool,
    geometry: Geometry,
}

impl Row {
    fn left(&self, bounds: Bounds<Pixels>) -> Pixels {
        match self.rtl {
            true => bounds.right() - self.line.width(),
            false => bounds.left(),
        }
    }

    /// Where the bytes `range` of the label are drawn, from the row's left end.
    fn spans(&self, range: &Range<usize>) -> Vec<Range<Pixels>> {
        let start = range.start.max(self.text.start);
        let end = range.end.min(self.text.end);
        if start >= end {
            return Vec::new();
        }
        let line = |at: usize| at - self.text.start + self.mark;
        self.geometry.selection(line(start)..line(end))
    }
}

/// `style`, with the highlights on the bytes `range`, as runs of the text there.
fn runs(
    style: &TextStyle,
    highlights: &[(Range<usize>, HighlightStyle)],
    range: Range<usize>,
) -> Vec<TextRun> {
    let mut runs = Vec::new();
    let mut at = range.start;
    let mut push = |style: TextStyle, to: usize, at: &mut usize| {
        if to > *at {
            let mut run = style.to_run(to - *at);
            // GPUI puts a background behind glyphs by their listed order.
            run.background_color = None;
            runs.push(run);
            *at = to;
        }
    };
    for (highlighted, highlight) in highlights {
        let clamp = |at: usize| at.clamp(range.start, range.end);
        push(style.clone(), clamp(highlighted.start), &mut at);
        let styled = style.clone().highlight(*highlight);
        push(styled, clamp(highlighted.end), &mut at);
    }
    push(style.clone(), range.end, &mut at);
    runs
}

fn shape(text: String, runs: &[TextRun], style: &TextStyle, window: &Window) -> ShapedLine {
    let size = style.font_size.to_pixels(window.rem_size());
    window
        .text_system()
        .shape_line(text.into(), size, runs, None)
}

/// The bytes of each row of the paragraph `text`, whose graphemes have `widths`.
fn break_rows(text: &str, widths: &[(usize, Pixels)], width: Pixels) -> Vec<Range<usize>> {
    let trimmed = |range: Range<usize>| {
        let shown = text[range.clone()].trim_end_matches(' ');
        range.start..range.start + shown.len()
    };
    let mut rows = Vec::new();
    let (mut start, mut used) = (0, px(0.));
    // The last place to break at, and the width up to it.
    let mut candidate: Option<(usize, Pixels)> = None;
    let breaks: Vec<usize> = unicode_linebreak::linebreaks(text)
        .map(|(at, _)| at)
        .collect();
    for &(at, advance) in widths {
        if at > start && breaks.binary_search(&at).is_ok() {
            candidate = Some((at, used));
        }
        let space = text[at..].starts_with(' ');
        // A space at the end of a row hangs out of it.
        if !space && at > start && used + advance > width + px(0.01) {
            let (end, before) = candidate.take().unwrap_or((at, used));
            rows.push(trimmed(start..end));
            start = end;
            used -= before;
        }
        used += advance;
    }
    rows.push(trimmed(start..text.len()));
    rows
}

fn lay_out(
    label: &WrappedLabel,
    style: &TextStyle,
    width: Option<Pixels>,
    window: &Window,
) -> Layout {
    let limit = width.filter(|_| style.white_space == WhiteSpace::Normal);
    let mut rows = Vec::new();
    let mut start = 0;
    for paragraph in label.text.split('\n') {
        let whole = start..start + paragraph.len();
        let rtl = paragraph_is_rtl(paragraph);
        let runs_of = |range: Range<usize>| runs(style, &label.highlights, range);
        let line = shape(paragraph.to_owned(), &runs_of(whole.clone()), style, window);
        let ranges = match limit {
            Some(width) if line.width() > width => {
                let mut widths: Vec<_> = Geometry::new(&line)
                    .cells
                    .iter()
                    .map(|cell| (cell.source.start, cell.right - cell.left))
                    .collect();
                widths.sort_by_key(|(at, _)| *at);
                break_rows(paragraph, &widths, width)
            }
            _ => std::iter::once(0..paragraph.len()).collect(),
        };
        for range in ranges {
            let shown = &paragraph[range.clone()];
            let text = whole.start + range.start..whole.start + range.end;
            // The shaper reads a row by its first letter. An invisible mark makes
            // that the direction of the paragraph.
            let mark = match (rtl, paragraph_is_rtl(shown)) {
                (true, false) => "\u{200f}",
                (false, true) => "\u{200e}",
                _ => "",
            };
            let mut runs = runs_of(text.clone());
            if let Some(first) = runs.first_mut() {
                first.len += mark.len();
            }
            let mark = if runs.is_empty() { "" } else { mark };
            let line = shape(format!("{mark}{shown}"), &runs, style, window);
            rows.push(Row {
                text,
                geometry: Geometry::new(&line),
                line,
                mark: mark.len(),
                rtl,
            });
        }
        start = whole.end + 1;
    }
    Layout { width, rows }
}

/// The link under the pointer.
fn link_at(
    layout: &Layout,
    links: &[Range<usize>],
    bounds: Bounds<Pixels>,
    line_height: Pixels,
    at: Point<Pixels>,
) -> Option<usize> {
    if !bounds.contains(&at) {
        return None;
    }
    let row = ((at.y - bounds.top()) / line_height) as usize;
    let row = layout.rows.get(row)?;
    let x = at.x - row.left(bounds);
    links
        .iter()
        .position(|link| row.spans(link).iter().any(|span| span.contains(&x)))
}

impl Element for BidiLabel {
    type RequestLayoutState = TextStyle;
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.label.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn a11y_role(&self) -> Option<Role> {
        Some(Role::Label)
    }

    fn write_a11y_info(&self, node: &mut accesskit::Node) {
        node.set_value(self.label.text.to_string());
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        _: &mut App,
    ) -> (LayoutId, TextStyle) {
        let style = window.text_style();
        let line_height = style.line_height_in_pixels(window.rem_size());
        let label = WrappedLabel {
            id: self.label.id.clone(),
            text: self.label.text.clone(),
            highlights: self.label.highlights.clone(),
            links: Vec::new(),
            on_click: None,
            tooltip: None,
        };
        let (kept, text_style) = (self.kept.clone(), style.clone());
        let id =
            window.request_measured_layout(Style::default(), move |known, available, window, _| {
                let width = known.width.or(match available.width {
                    AvailableSpace::Definite(width) => Some(width),
                    _ => None,
                });
                let layout = kept.layout(&label, &text_style, width, window);
                let widest = layout.rows.iter().map(|row| row.line.width());
                size(
                    widest.fold(px(0.), Pixels::max).ceil(),
                    line_height * layout.rows.len() as f32,
                )
            });
        (id, style)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        style: &mut TextStyle,
        window: &mut Window,
        _: &mut App,
    ) -> Hitbox {
        // It can be as narrow as its rows are, or get another width than measured.
        let width = bounds.size.width;
        let fits = |layout: &&Rc<Layout>| {
            layout.width.is_none_or(|measured| measured >= width)
                && layout.rows.iter().all(|row| row.line.width() <= width)
        };
        let kept = self.kept.rows(&self.label, style, window.rem_size());
        let measured = kept.layouts.last().filter(fits).cloned();
        drop(kept);
        self.shown =
            measured.unwrap_or_else(|| self.kept.layout(&self.label, style, Some(width), window));
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        style: &mut TextStyle,
        hitbox: &mut Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        let line_height = style.line_height_in_pixels(window.rem_size());
        let seen = window.content_mask().bounds;
        for (ix, row) in self.shown.rows.iter().enumerate() {
            let top = bounds.top() + line_height * ix as f32;
            if top + line_height < seen.top() || top > seen.bottom() {
                continue;
            }
            let origin = point(row.left(bounds), top);
            for (range, highlight) in &self.label.highlights {
                let Some(background) = highlight.background_color else {
                    continue;
                };
                for span in row.spans(range) {
                    let at = origin + point(span.start, px(0.));
                    let size = size(span.end - span.start, line_height);
                    window.paint_quad(fill(Bounds::new(at, size), background));
                }
            }
            // An empty row has no glyphs to paint.
            if !row.line.text.is_empty() {
                let _ = row
                    .line
                    .paint(origin, line_height, TextAlign::Left, None, window, cx);
            }
        }

        let Some(on_click) = self.label.on_click.clone() else {
            return;
        };
        let links = Rc::new(std::mem::take(&mut self.label.links));
        let (layout, area) = (self.shown.clone(), links.clone());
        let link = move |at| link_at(&layout, &area, bounds, line_height, at);
        if link(window.mouse_position()).is_some() {
            window.set_cursor_style(CursorStyle::PointingHand, hitbox);
        }
        let pressed = self.kept.pressed.clone();
        let link = Rc::new(link);
        if self.label.tooltip.is_some() {
            let (hitbox, link) = (hitbox.clone(), link.clone());
            let (hovered, view) = (self.kept.hovered.clone(), window.current_view());
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble {
                    let over = hitbox.is_hovered(window);
                    let now = over.then(|| link(event.position)).flatten();
                    if hovered.replace(now) != now {
                        cx.notify(view);
                    }
                }
            });
        }
        window.on_mouse_event({
            let (hitbox, link, pressed) = (hitbox.clone(), link.clone(), pressed.clone());
            move |event: &MouseDownEvent, phase, window, _| {
                let left = event.button == MouseButton::Left;
                if left && phase == DispatchPhase::Bubble && hitbox.is_hovered(window) {
                    pressed.set(link(event.position));
                }
            }
        });
        window.on_mouse_event({
            let hitbox = hitbox.clone();
            move |event: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                    let down = pressed.take();
                    if let Some(ix) = down.filter(|_| hitbox.is_hovered(window)) {
                        if link(event.position) == Some(ix) {
                            on_click(ix, window, cx);
                        }
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod overlay_tests;
#[cfg(test)]
mod tests;
