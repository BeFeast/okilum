//! Paint-only CommonMark separator hints for the note editor.

use gpui::{
    div, px, AnyElement, App, Context, InteractiveElement, IntoElement, ParentElement, Pixels,
    StatefulInteractiveElement, Styled,
};
use gpui_component::{input::EditorState, tooltip::Tooltip};
use okilum_core::render::extra_blank_lines;
use okilum_shell_editor::editor_ext::EditorSourceExt as _;
use okilum_shell_kit::brand;
use std::{cell::Cell, rc::Rc, time::Duration};

pub fn install(cx: &mut Context<EditorState>) {
    let pending = Rc::new(Cell::new(false));
    let classified = Rc::new(Cell::new(None));
    cx.observe_self(move |editor, cx| {
        if pending.get() || classified.get() == Some(editor.source_stamp()) {
            return;
        }
        pending.set(true);
        let pending = pending.clone();
        let classified = classified.clone();
        cx.spawn(async move |editor, cx| {
            // Coalesce edits and capture the latest revision after the debounce.
            let background = cx.background_executor().clone();
            background.timer(Duration::from_millis(120)).await;
            let Ok(snapshot) = editor.read_with(cx, |editor, _| editor.source_snapshot()) else {
                return;
            };
            let stamp = snapshot.stamp;
            let lines = background
                .spawn(async move { extra_blank_lines(&snapshot.text) })
                .await;
            pending.set(false);
            let _ = editor.update(cx, |editor, cx| {
                if editor.source_stamp() == stamp {
                    classified.set(Some(stamp));
                    let rev = editor.document_revision();
                    editor.set_line_adornments(rev, lines, marker, cx);
                } else {
                    // Another edit arrived during parsing. Start again from the
                    // current revision; the old result never reaches the paint.
                    cx.notify();
                }
            });
        })
        .detach();
    })
    .detach();
    let entity = cx.entity();
    cx.defer(move |cx| {
        entity.update(cx, |_, cx| cx.notify());
    });
}

fn marker(line: usize, width: Pixels, height: Pixels, cx: &mut App) -> AnyElement {
    div()
        .id(("extra-blank-line", line))
        .w(width)
        .h(height)
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .size(px(4.))
                .rounded_full()
                .bg(brand::reader_palette(cx).text_faint),
        )
        .tooltip(|window, cx| {
            Tooltip::new("Extra blank line — no effect in Read mode. Use <br> for visible space.")
                .build(window, cx)
        })
        .into_any_element()
}
