//! Open / Drafts sidebar section UI below the app crate (epic #3241).
use crate::prelude::*;
use crate::reader_chrome::{reader_icon_button, READER_ICON_BUTTON_SIZE};
use gpui_component::{Icon, IconName};

/// Header row height (`Button::small()` is `h_6`, 1.5 rem; set explicitly below).
const HEADER_HEIGHT_REMS: f32 = 1.5;
/// One draft row: the row's close button height, set explicitly on the row.
const ROW_HEIGHT: Pixels = READER_ICON_BUTTON_SIZE;
/// The rows scroll past this height.
const ROWS_MAX_HEIGHT: Pixels = px(192.);
/// The section's bottom divider (`border_b_1`).
const BORDER_HEIGHT: Pixels = px(1.);

/// Height of [`render_open_drafts`] for `visible_rows` (`None`: not rendered,
/// `Some(0)`: collapsed). A cached view reserves this box (#3564), so it must
/// follow the layout below; `section_height_matches_layout` measures it.
pub fn open_drafts_height(visible_rows: Option<usize>, rem_size: Pixels) -> Pixels {
    let Some(rows) = visible_rows else {
        return px(0.);
    };
    let rows_height = (ROW_HEIGHT * rows).min(ROWS_MAX_HEIGHT);
    rems(HEADER_HEIGHT_REMS).to_pixels(rem_size) + rows_height + BORDER_HEIGHT
}

pub type DraftHoverWrapper = Box<dyn FnOnce(Stateful<Div>) -> AnyElement>;
pub type DraftWindowAction = Rc<dyn Fn(&mut Window, &mut App)>;
pub type DraftAppAction = Rc<dyn Fn(&mut App)>;

pub struct OpenDraftRowView {
    pub key: SharedString,
    /// The file's type glyph.
    pub glyph: Icon,
    pub label: String,
    pub suffix: Option<String>,
    pub dirty: bool,
    pub age: String,
    pub wrap_hover: DraftHoverWrapper,
    pub on_open: DraftWindowAction,
    pub on_close: DraftWindowAction,
}

pub fn render_open_drafts(
    rows: Option<Vec<OpenDraftRowView>>,
    on_toggle_collapse: DraftAppAction,
    cx: &App,
) -> AnyElement {
    let collapsed = rows.is_none();
    let muted = cx.theme().muted_foreground;
    let accent = cx.theme().accent;
    let primary = cx.theme().primary;
    let border = cx.theme().border;
    v_flex()
        .flex_shrink_0()
        .border_b_1()
        .border_color(border)
        .child(
            Button::new("open-drafts-collapse")
                .small()
                .ghost()
                .w_full()
                .h(rems(HEADER_HEIGHT_REMS))
                .icon(if collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .label("Open / Drafts")
                .on_click(move |_, _, cx| on_toggle_collapse(cx)),
        )
        .when_some(rows, |section, rows| {
            section.child(
                v_flex()
                    .id("open-drafts-rows")
                    .max_h(ROWS_MAX_HEIGHT)
                    .overflow_y_scroll()
                    .children(rows.into_iter().map(|row| {
                        let on_open = row.on_open;
                        let on_close = row.on_close;
                        let item_el = div()
                            .id("open")
                            .flex_1()
                            .min_w_0()
                            .h(px(24.))
                            .flex()
                            .items_center()
                            .gap_1()
                            .pl_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .hover(move |style| style.bg(accent))
                            .on_click(move |_, window, cx| on_open(window, cx))
                            .child(div().w(px(8.)).flex_shrink_0().when(row.dirty, |marker| {
                                marker.child(div().size(px(5.)).rounded_full().bg(primary))
                            }))
                            .child(row.glyph.xsmall().text_color(muted))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .truncate()
                                    .child(row.label),
                            )
                            .children(
                                row.suffix
                                    .map(|suffix| div().flex_shrink_0().text_sm().child(suffix)),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(row.age),
                            );
                        h_flex()
                            .id(row.key)
                            .w_full()
                            .h(ROW_HEIGHT)
                            .flex_shrink_0()
                            .px_1()
                            .child((row.wrap_hover)(item_el))
                            .child(
                                reader_icon_button("close", IconName::Close, "Close", cx)
                                    .on_click(move |_, window, cx| on_close(window, cx)),
                            )
                    })),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use gpui::{Context, Render, TestAppContext};
    use gpui_component::Root;

    struct Section {
        rows: Option<usize>,
    }

    impl Render for Section {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let rows = self.rows.map(|count| {
                (0..count)
                    .map(|index| OpenDraftRowView {
                        key: format!("draft-{index}").into(),
                        glyph: crate::file_glyph::for_path("draft.md"),
                        label: format!("Draft {index}"),
                        suffix: None,
                        dirty: index % 2 == 0,
                        age: "1m".into(),
                        wrap_hover: Box::new(|el| el.into_any_element()),
                        on_open: Rc::new(|_, _| {}),
                        on_close: Rc::new(|_, _| {}),
                    })
                    .collect()
            });
            v_flex().size_full().child(
                div()
                    .debug_selector(|| "open-drafts-section".into())
                    .child(render_open_drafts(rows, Rc::new(|_| {}), cx)),
            )
        }
    }

    /// The cached Open drafts view reserves `open_drafts_height` (#3564): the
    /// rendered section must be exactly that tall, collapsed, below and above
    /// the scroll cap, and at a non-default rem size.
    #[gpui::test]
    fn section_height_matches_layout(cx: &mut TestAppContext) {
        cx.update(crate::test_init);
        for rem_size in [px(16.), px(20.)] {
            for rows in [Some(0), Some(1), Some(3), Some(6), Some(7), Some(12)] {
                // `Root` sets the window rem size from the theme font size.
                cx.update(|cx| gpui_component::Theme::global_mut(cx).font_size = rem_size);
                let (_, visual) = cx.add_window_view(|window, cx| {
                    let view = cx.new(|_| Section { rows });
                    Root::new(view, window, cx)
                });
                visual.run_until_parked();
                visual.update(|window, cx| window.draw(cx).clear(cx));
                let bounds = visual.debug_bounds("open-drafts-section").unwrap();
                assert_eq!(visual.update(|window, _| window.rem_size()), rem_size);
                assert_eq!(
                    bounds.size.height,
                    open_drafts_height(rows, rem_size),
                    "rows {rows:?}, rem {rem_size:?}"
                );
            }
        }
        // Positive control: the cap is reached, so the scroll case is exercised.
        assert_eq!(
            open_drafts_height(Some(12), px(16.)),
            open_drafts_height(Some(7), px(16.))
        );
        assert!(open_drafts_height(Some(6), px(16.)) < open_drafts_height(Some(7), px(16.)));
    }
}
