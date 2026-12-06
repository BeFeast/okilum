//! Paint-only CommonMark separator hints for the note editor.

use gpui::{
    div, px, AnyElement, App, Context, InteractiveElement, IntoElement, ParentElement, Pixels,
    StatefulInteractiveElement, Styled,
};
use gpui_component::{
    input::{projection::SourceSnapshot, EditorState, RopeExt as _},
    tooltip::Tooltip,
};
use okilum_core::render::{extra_blank_lines, BlankLineHints};
use okilum_shell_kit::brand;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

pub fn install(cx: &mut Context<EditorState>) {
    let pending = Rc::new(Cell::new(false));
    let classified = Rc::new(RefCell::new(None::<(SourceSnapshot, BlankLineHints)>));
    cx.observe_self(move |editor, cx| {
        {
            let mut classified = classified.borrow_mut();
            if let Some((previous, hints)) = classified.as_mut() {
                if previous.stamp == editor.source_stamp() {
                    return;
                }
                let snapshot = editor.source_snapshot();
                if rebase_code_body(previous, &snapshot, hints).is_some() {
                    *previous = snapshot;
                    editor.set_line_adornments(previous.stamp, hints.lines.clone(), marker, cx);
                    return;
                }
            }
        }
        if pending.replace(true) {
            return;
        }
        let pending = pending.clone();
        let classified = classified.clone();
        cx.spawn(async move |editor, cx| {
            // Coalesce edits and capture the latest revision after the debounce.
            let background = cx.background_executor().clone();
            background.timer(Duration::from_millis(120)).await;
            let Ok(snapshot) = editor.read_with(cx, |editor, _| editor.source_snapshot()) else {
                return;
            };
            let source = snapshot.text.clone();
            let hints = background
                .spawn(async move { extra_blank_lines(&source) })
                .await;
            pending.set(false);
            let _ = editor.update(cx, |editor, cx| {
                if editor.source_stamp() == snapshot.stamp {
                    editor.set_line_adornments(snapshot.stamp, hints.lines.clone(), marker, cx);
                    classified.replace(Some((snapshot, hints)));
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
    cx.notify();
}

/// A body-only edit cannot change a top-level separator unless the changed
/// lines can close the fence. Rebase known rows while the caret is in code.
fn rebase_code_body(
    previous: &SourceSnapshot,
    current: &SourceSnapshot,
    hints: &mut BlankLineHints,
) -> Option<()> {
    if hints.lines.is_empty() {
        return None;
    }
    let edit = current.text.edit_since(previous.text.id())?;
    let old = previous.text.rope();
    let new = current.text.rope();
    let first = old.offset_to_point(edit.old.start).row;
    let old_last = old.offset_to_point(edit.old.end).row;
    let index = hints
        .fence_bodies
        .partition_point(|fence| fence.end <= first);
    let fence = hints.fence_bodies.get(index)?;
    if first < fence.start || old_last >= fence.end {
        return None;
    }
    let new_last = new.offset_to_point(edit.new_end()).row;
    let first_byte = new.line_start_offset(first);
    let last_byte = new.line_start_offset(new_last + 1);
    if last_byte - first_byte > 4096
        || new
            .slice(first_byte..last_byte)
            .to_string()
            .lines()
            .any(|line| {
                let start = line.trim_start();
                line.contains('\r') || start.starts_with("```") || start.starts_with("~~~")
            })
    {
        return None;
    }
    if new_last != old_last {
        for line in hints.lines.iter_mut().filter(|line| **line > old_last) {
            *line = *line - old_last + new_last;
        }
        hints.fence_bodies[index].end = fence.end - old_last + new_last;
        for fence in &mut hints.fence_bodies[index + 1..] {
            fence.start = fence.start - old_last + new_last;
            fence.end = fence.end - old_last + new_last;
        }
    }
    Some(())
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
