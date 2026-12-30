//! Background preparation and the results dialog for Check note.
use gpui::{
    div, list, px, App, AppContext as _, IntoElement, ListAlignment, ListState, ParentElement as _,
    Styled, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants},
    input::{Editor, EditorState},
    WindowExt,
};
use okilum_core::{
    document_links::{
        prepared::{LinkPreparation, TargetSnapshot},
        HeadingInventory,
    },
    note_check::{self, Finding},
    render, Vault,
};
use std::{rc::Rc, sync::Arc};

pub const LABEL: &str = "Check note";

/// Run on a worker, including all reads needed to resolve local targets.
pub fn check(source: &str, vault: &Vault, from: &str) -> Vec<Finding> {
    let mut preparation = LinkPreparation::new(vault, from, |target: &str| {
        let loaded;
        let raw = if target == from {
            source
        } else {
            loaded = crate::prepared_links::read_heading_source(vault, target)
                .map_err(|_| "Document source is unavailable.".to_owned())?;
            &loaded
        };
        let heading_source = render::reader_heading_source(vault, target, raw);
        Ok(TargetSnapshot {
            revision: String::new(),
            headings: HeadingInventory::new(&heading_source),
            supports_setext: true,
            managed: None,
        })
    })
    .with_local_files();
    note_check::check(source, |target, wiki| preparation.link(target, wiki))
}

pub fn show(
    findings: Vec<Finding>,
    paths_complete: bool,
    window: &mut Window,
    cx: &mut App,
    jump: impl Fn(&Finding, &mut Window, &mut App) + 'static,
) {
    let findings: Arc<[Finding]> = findings.into();
    let rows = ListState::new(findings.len(), ListAlignment::Top, px(160.));
    let jump = Rc::new(jump);
    window.open_dialog(cx, move |dialog, _, _| {
        let dialog = dialog.title(LABEL).width(px(620.));
        let dialog = if paths_complete {
            dialog
        } else {
            dialog.child("Some local destinations could not be checked while the vault is loading.")
        };
        if findings.is_empty() {
            return dialog.child("No issues found.");
        }
        let results = findings.clone();
        let jump = jump.clone();
        let height = px((findings.len() as f32 * 44.).min(360.));
        dialog.child(
            list(rows.clone(), move |index, _, _| {
                let finding = results[index].clone();
                let mut detail = finding
                    .message
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if detail.len() > 240 {
                    detail.truncate(detail.floor_char_boundary(240));
                    detail.push('…');
                }
                let label = format!("Line {} · {detail}", finding.line);
                let jump = jump.clone();
                div()
                    .p_1()
                    .child(
                        Button::new(("note-check-finding", index))
                            .ghost()
                            .w_full()
                            .label(label)
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                jump(&finding, window, cx);
                            }),
                    )
                    .into_any_element()
            })
            .h(height),
        )
    });
}

/// A Reader finding can be on a line that has no rendered content, such
/// as invalid frontmatter or a fence. Show that exact source without an edit lock.
pub fn show_source(source: &str, finding: &Finding, window: &mut Window, cx: &mut App) {
    let offset = finding.range.start;
    let before = source.ceil_char_boundary(offset.saturating_sub(160));
    let start = source[before..offset]
        .rfind(['\r', '\n'])
        .map_or(before, |i| before + i + 1);
    let limit = source.floor_char_boundary(source.len().min(offset.saturating_add(4096)));
    let selection_end = finding.range.end.min(limit);
    let end = source[selection_end..limit]
        .find(['\r', '\n'])
        .map_or(limit, |i| selection_end + i);
    let input = cx.new(|cx| {
        let mut input = EditorState::new(window, cx)
            .document_newlines(true)
            .soft_wrap(true);
        input.set_readonly(true, cx);
        input.set_value(source[start..end].to_owned(), window, cx);
        input.set_selected_range(offset - start..selection_end - start, cx);
        input
    });
    let title = format!("Line {}", finding.line);
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .title(title.clone())
            .width(px(720.))
            .child(Editor::new(&input).readonly(true).h(px(140.)))
    });
}
