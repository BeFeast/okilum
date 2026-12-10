//! Read-only source encoding notice for the Markdown reader.
use crate::prelude::*;
use okilum_core::text_encoding::TextEncoding;

pub fn render(
    encoding: TextEncoding,
    repairing: bool,
    move_applying: bool,
    repair: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    h_flex()
        .debug_selector(|| "note-encoding-notice".into())
        .px_4()
        .py_1()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .gap_2()
        .child(div().flex_1().min_w_0().child(encoding.notice()))
        .when(encoding == TextEncoding::Unsupported, |row| {
            row.child(
                Button::new("note-encoding-repair")
                    .debug_selector(|| "note-encoding-repair".into())
                    .small()
                    .label(if repairing { "Repairing…" } else { "Repair" })
                    .disabled(repairing || move_applying)
                    .on_click(repair),
            )
        })
        .into_any_element()
}
