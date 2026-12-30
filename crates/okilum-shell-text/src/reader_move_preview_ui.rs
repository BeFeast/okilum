//! Rename/move link-update confirmation sheet below the okilum app crate
//! (epic #3241). The app crate keeps the pending move and applies the answer.
use crate::prelude::*;
use crate::reader_move::{display_name, link_review_names};
use gpui_component::WindowExt as _;
use okilum_core::link_rewrite::Preview;
use std::rc::Rc;

/// Opens the confirmation sheet. The receiver gets `Some(true)` to update the
/// links and move, `None` when the sheet was cancelled or closed.
pub fn show(
    display: Preview,
    window: &mut Window,
    cx: &mut App,
) -> async_channel::Receiver<Option<bool>> {
    let (send, receive) = async_channel::bounded(1);
    let expanded = Rc::new(std::cell::Cell::new(false));
    let unchanged_expanded = Rc::new(std::cell::Cell::new(false));
    window.open_dialog(cx, move |dialog, _, _| {
        let cancel = send.clone();
        let update = send.clone();
        let close = send.clone();
        let enter = send.clone();
        let paths: std::collections::BTreeSet<_> =
            display.changes.iter().map(|c| c.path.clone()).collect();
        let names: Vec<_> = paths.iter().map(|path| display_name(path)).collect();
        let skipped = link_review_names(&display, false);
        let show_unchanged = unchanged_expanded.get();
        let toggle_unchanged = unchanged_expanded.clone();
        let show_all = expanded.get();
        let toggle = expanded.clone();
        let moving = Path::new(&display.from).parent() != Path::new(&display.to).parent();
        let action = if moving { "Move" } else { "Rename" };
        dialog
            .title(format!("{action} {}?", display_name(&display.to)))
            .width(px(440.))
            .overlay_closable(false)
            .on_ok(move |_, _, _| {
                let _ = enter.try_send(Some(true));
                true
            })
            .on_close(move |_, _, _| {
                let _ = close.try_send(None);
            })
            .child(
                v_flex()
                    .id("move-sheet-notes")
                    .max_h(px(300.))
                    .overflow_y_scroll()
                    .gap_2()
                    .when(display.link.is_some(), |d| {
                        d.child("This moves the symbolic link. Its target stays in place.")
                    })
                    .when(!names.is_empty(), |d| {
                        d.child(if paths.len() == 1 {
                            "Links will be updated in 1 note".to_string()
                        } else {
                            format!("Links will be updated in {} notes", paths.len())
                        })
                    })
                    .children(
                        names
                            .iter()
                            .take(if show_all { usize::MAX } else { 5 })
                            .map(|name| div().text_size(px(14.)).child(name.clone())),
                    )
                    .when(names.len() > 5, |d| {
                        d.child(
                            Button::new("move-more-notes")
                                .ghost()
                                .small()
                                .label(if show_all {
                                    "Show less".into()
                                } else {
                                    format!("+{} more", names.len() - 5)
                                })
                                .on_click(move |_, window, _| {
                                    toggle.set(!toggle.get());
                                    window.refresh();
                                }),
                        )
                    })
                    .when(!skipped.is_empty(), |d| {
                        d.child(
                            Button::new("move-unchanged-details")
                                .ghost()
                                .small()
                                .icon(if show_unchanged {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .label("Links not updated")
                                .on_click(move |_, window, _| {
                                    toggle_unchanged.set(!toggle_unchanged.get());
                                    window.refresh();
                                }),
                        )
                    })
                    .children(
                        skipped
                            .iter()
                            .take(if show_unchanged { usize::MAX } else { 0 })
                            .map(|name| div().text_size(px(14.)).child(name.clone())),
                    ),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("move-cancel").label("Cancel").on_click(
                        move |_, window, cx| {
                            let _ = cancel.try_send(None);
                            window.close_dialog(cx);
                        },
                    ))
                    .child(
                        Button::new("move-update")
                            .debug_selector(|| "move-update".into())
                            .primary()
                            .label(action)
                            .on_click(move |_, window, cx| {
                                let _ = update.try_send(Some(true));
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
    receive
}
