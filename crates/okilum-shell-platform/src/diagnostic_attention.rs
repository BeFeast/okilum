//! "Items needing attention": unreadable notes and preparation warnings with
//! their technical details (moved from the app crate's `reader_diagnostics`,
//! #3241). The caller supplies the items and what Retry does.
use crate::diagnostic_trace::log_path;
use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex, v_flex, ActiveTheme as _, IconName, Sizable as _, WindowExt,
};
use okilum_core::vault::UnreadableEntry;
use okilum_shell_kit::reader_diagnostics::item_summary;
use std::path::Path;
use std::rc::Rc;

#[derive(Default)]
struct DiagnosticDisclosure {
    expanded: bool,
    copied: bool,
}

/// Opens the dialog for `items` (not empty) of the vault at `root`; `state`
/// is the session's diagnostic directory. Retry closes the dialog first.
pub fn show_unreadable_items(
    items: &[&UnreadableEntry],
    root: &Path,
    state: Option<&Path>,
    retry: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let rows: Vec<_> = items
        .iter()
        .map(|item| {
            let (title, summary) = if item.operation.contains("search") {
                ("Search".to_string(), item_summary(item).unwrap())
            } else if item.operation.starts_with("watch vault") {
                ("Vault updates".to_string(), item_summary(item).unwrap())
            } else {
                let name = item
                    .path
                    .file_name()
                    .unwrap_or(item.path.as_os_str())
                    .to_string_lossy();
                let title = if item
                    .path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                {
                    item.path
                        .file_stem()
                        .unwrap_or(item.path.as_os_str())
                        .to_string_lossy()
                        .into_owned()
                } else {
                    name.into_owned()
                };
                (title, item_summary(item).unwrap())
            };
            let location = item
                .path
                .strip_prefix(root)
                .ok()
                .and_then(Path::parent)
                .map(|parent| {
                    parent
                        .components()
                        .map(|part| part.as_os_str().to_string_lossy())
                        .collect::<Vec<_>>()
                        .join(" › ")
                })
                .filter(|location| !location.is_empty());
            (title, summary, location)
        })
        .collect();
    // Keep complete paths and original errors in the optional report and
    // clipboard, where they are needed to diagnose duplicate file names.
    let reports: Vec<_> = items
        .iter()
        .map(|item| {
            format!(
                "{}\n{}: {}",
                okilum_core::vault::display_path(&item.path),
                item.operation,
                okilum_core::vault::display_error(&item.error),
            )
        })
        .collect();
    let mut details = format!(
        "Vault: {}\n\n{}",
        okilum_core::vault::display_path(root),
        reports.join("\n\n")
    );
    if let Ok(path) = log_path(state) {
        details.push_str(&format!(
            "\n\nDiagnostic log: {}",
            okilum_core::vault::display_path(&path)
        ));
    }
    let disclosure = cx.new(|_| DiagnosticDisclosure::default());
    let retry = Rc::new(retry);
    window.open_dialog(cx, move |dialog, window, cx| {
        let expanded = disclosure.read(cx).expanded;
        let copied = disclosure.read(cx).copied;
        let toggle = disclosure.clone();
        let copy_state = disclosure.clone();
        let copy_details = details.clone();
        let retry = retry.clone();
        let muted = cx.theme().muted_foreground;
        dialog
            .title("Items needing attention")
            .width(px(560.).min((window.viewport_size().width - px(80.)).max(px(280.))))
            .max_h((window.viewport_size().height - px(80.)).max(px(240.)))
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .child("You can keep reading your other notes."),
                    )
                    .child(
                        div()
                            .id("unreadable-items")
                            .debug_selector(|| "reader-attention-items".into())
                            .max_h(px(280.))
                            .overflow_y_scroll()
                            .child(v_flex().gap_3().children(rows.iter().map(
                                |(title, summary, location)| {
                                    v_flex()
                                        .gap_1()
                                        .child(
                                            div()
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(title.clone()),
                                        )
                                        .when_some(location.as_ref(), |view, location| {
                                            view.child(
                                                div()
                                                    .text_sm()
                                                    .text_color(muted)
                                                    .child(location.clone()),
                                            )
                                        })
                                        .child(div().text_sm().text_color(muted).child(*summary))
                                },
                            ))),
                    )
                    .child(
                        h_flex()
                            .justify_end()
                            .gap_1()
                            .child(
                                Button::new("unreadable-details")
                                    .ghost()
                                    .small()
                                    .icon(if expanded {
                                        IconName::ChevronUp
                                    } else {
                                        IconName::Info
                                    })
                                    .tooltip(if expanded {
                                        "Hide technical details"
                                    } else {
                                        "Show technical details"
                                    })
                                    .on_click(move |_, window, cx| {
                                        toggle.update(cx, |state, _| {
                                            state.expanded = !state.expanded
                                        });
                                        window.refresh();
                                    }),
                            )
                            .child(
                                Button::new("copy-unreadable-paths")
                                    .ghost()
                                    .small()
                                    .icon(if copied {
                                        IconName::Check
                                    } else {
                                        IconName::Copy
                                    })
                                    .tooltip(if copied { "Copied" } else { "Copy details" })
                                    .on_click(move |_, window, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copy_details.clone(),
                                        ));
                                        copy_state.update(cx, |state, _| state.copied = true);
                                        window.refresh();
                                    }),
                            )
                            .child(
                                Button::new("retry-unreadable-paths")
                                    .ghost()
                                    .small()
                                    .icon(IconName::RotateCw)
                                    .tooltip("Retry")
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        retry(window, cx);
                                    }),
                            ),
                    )
                    .when(expanded, |view| {
                        view.child(
                            div()
                                .id("unreadable-technical-details")
                                .max_h(px(180.))
                                .overflow_y_scroll()
                                .text_sm()
                                .text_color(muted)
                                .child(details.clone()),
                        )
                    }),
            )
    });
}
