//! Contextual Projects instructions, available before any project exists.
use crate::prelude::*;
use gpui_component::{text::TextView, WindowExt};

const GUIDE: &str = include_str!("../../../docs/help/projects/setup.md");
const TITLE: &str = "Projects help";

pub fn entry() -> Button {
    Button::new("projects-help")
        .debug_selector(|| "projects-help".into())
        .label("Help")
        .tooltip(TITLE)
        .accessibility_label(TITLE)
        .ghost()
        .small()
        .on_click(|_, window, cx| {
            window.open_sheet(cx, |sheet, _, _| {
                sheet.title(TITLE).size(px(560.)).resizable(false).child(
                    v_flex()
                        .id("projects-help-content")
                        .debug_selector(|| "projects-help-content".into())
                        .size_full()
                        .gap_4()
                        .overflow_y_scroll()
                        .child(
                            TextView::markdown("projects-help-written-guide", GUIDE)
                                .selectable(true)
                                .w_full(),
                        )
                        .child(
                            Button::new("projects-help-copy")
                                .label("Copy written guide")
                                .ghost()
                                .on_click(|_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        GUIDE.to_owned(),
                                    ));
                                }),
                        ),
                )
            });
        })
}
