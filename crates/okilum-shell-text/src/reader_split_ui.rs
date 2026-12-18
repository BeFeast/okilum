//! Split Reader layout: the two pane slots, the divider and the read-only
//! inactive pane (epic #3241). The app crate keeps the split state, the
//! divider drag handling and pane focus.
use crate::prelude::*;
use crate::reader_panes::PaneId;

pub const SPLIT_PANE_MIN_WIDTH: Pixels = px(240.);
pub const SPLIT_DIVIDER_WIDTH: Pixels = px(9.);

pub struct SplitDividerDrag(pub PaneId);

pub struct InactivePane<'a, F> {
    pub title: String,
    pub editing: bool,
    pub content: &'a Entity<TextViewState>,
    pub selection_format: SelectionFormat,
    pub style: TextViewStyle,
    pub gutter: Pixels,
    /// The first click only focuses the pane.
    pub on_focus: F,
}

/// The inactive pane: its note title and its rendered document, read-only.
/// A layer above it takes the first click and only focuses the pane, so a
/// click never acts on the active pane's state through this drawing.
pub fn inactive_pane<F>(pane: InactivePane<'_, F>, cx: &App) -> AnyElement
where
    F: Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
{
    let InactivePane {
        title,
        editing,
        content,
        selection_format,
        style,
        gutter,
        on_focus,
    } = pane;
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    v_flex()
        .id("reader-inactive-pane")
        .debug_selector(|| "reader-inactive-pane".into())
        .size_full()
        .min_w(px(0.))
        .overflow_hidden()
        .relative()
        .child(
            h_flex()
                .px_4()
                .py_2()
                .gap_2()
                .text_sm()
                .text_color(muted)
                .child(div().truncate().child(title))
                .when(editing, |row| row.child("· Editing")),
        )
        .child(
            div().flex_1().min_h_0().w_full().child(
                TextView::new(content)
                    .font_family(crate::reader_fonts::note(cx))
                    .scrollable(true)
                    .selectable(false)
                    .selection_format(selection_format)
                    .style(style)
                    .text_size(px(reader_ui_state::font_size(cx)))
                    .inline_code_style(crate::reader_text_zoom::inline_code_style(cx))
                    .pl(gutter)
                    .pr(px(READER_SIDE_PADDING))
                    .w_full()
                    .h_full(),
            ),
        )
        .child(
            div()
                .id("reader-inactive-pane-focus")
                .debug_selector(|| "reader-inactive-pane-focus".into())
                .absolute()
                .inset_0()
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, on_focus),
        )
        .into_any_element()
}

/// The left pane, the divider and the right pane, in their order. Both panes
/// start at their minimum. When space is tighter, their equal bases shrink
/// equally so neither pane clips the other away.
pub fn split_parts(
    active: AnyElement,
    inactive: AnyElement,
    active_left: bool,
    active_ratio: f32,
    inactive_ratio: f32,
    left_id: PaneId,
    cx: &App,
) -> (AnyElement, Stateful<Div>, AnyElement) {
    let border = cx.theme().border;
    let active = div()
        .id("reader-active-pane")
        .debug_selector(|| "reader-active-pane".into())
        .flex_basis(SPLIT_PANE_MIN_WIDTH)
        .flex_grow(active_ratio)
        .min_w(px(0.))
        .h_full()
        .child(active)
        .into_any_element();
    let inactive = div()
        .flex_basis(SPLIT_PANE_MIN_WIDTH)
        .flex_grow(inactive_ratio)
        .min_w(px(0.))
        .h_full()
        .child(inactive)
        .into_any_element();
    let divider = h_flex()
        .id("reader-split-divider")
        .flex_none()
        .w(SPLIT_DIVIDER_WIDTH)
        .h_full()
        .justify_center()
        .cursor_col_resize()
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            gpui_base::GlobalState::suppress_text_selection(cx);
        })
        .on_drag(SplitDividerDrag(left_id), |_, _, _, cx| {
            cx.new(|_| gpui::Empty)
        })
        .child(div().w(px(1.)).h_full().bg(border));
    if active_left {
        (active, divider, inactive)
    } else {
        (inactive, divider, active)
    }
}
