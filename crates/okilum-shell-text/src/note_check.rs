//! Background preparation and the results dialog for Check note.
use gpui::{
    div, list, px, App, AppContext as _, Global, IntoElement, ListAlignment, ListState,
    ParentElement as _, Styled, Window, WindowId,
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
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
    sync::Arc,
};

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

type Jump = Rc<dyn Fn(&Finding, &mut Window, &mut App)>;

#[derive(Clone)]
struct Results {
    findings: Arc<[Finding]>,
    paths_complete: bool,
    rows: ListState,
    jump: Jump,
}

/// The results on screen, one entry per window. Only the dialog owns them, so
/// a closed dialog leaves nothing to update.
#[derive(Default)]
struct OpenResults(Vec<(WindowId, Weak<RefCell<Results>>)>);

impl Global for OpenResults {}

/// Show the results. A dialog that is still open gets the new ones.
pub fn show(
    findings: Vec<Finding>,
    paths_complete: bool,
    window: &mut Window,
    cx: &mut App,
    jump: impl Fn(&Finding, &mut Window, &mut App) + 'static,
) {
    let results = Results {
        rows: ListState::new(findings.len(), ListAlignment::Top, px(160.)),
        findings: findings.into(),
        paths_complete,
        jump: Rc::new(jump),
    };
    let id = window.window_handle().window_id();
    let open = &mut cx.default_global::<OpenResults>().0;
    open.retain(|(_, shown)| shown.strong_count() > 0);
    if let Some(shown) = open
        .iter()
        .find(|(window, _)| *window == id)
        .and_then(|(_, shown)| shown.upgrade())
    {
        *shown.borrow_mut() = results;
        window.refresh();
        return;
    }
    let shown = Rc::new(RefCell::new(results));
    open.push((id, Rc::downgrade(&shown)));
    window.open_dialog(cx, move |dialog, _, _| {
        // Elements outlive a closed dialog by a frame: give them a copy, not `shown`.
        let Results {
            findings,
            paths_complete,
            rows,
            jump,
        } = shown.borrow().clone();
        let dialog = dialog.title(LABEL).width(px(620.));
        let dialog = if paths_complete {
            dialog
        } else {
            dialog.child("Some local destinations could not be checked while the vault is loading.")
        };
        if findings.is_empty() {
            return dialog.child("No issues found.");
        }
        let height = px((findings.len() as f32 * 44.).min(360.));
        dialog.child(
            list(rows, move |index, _, _| {
                let finding = findings[index].clone();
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

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Render, TestAppContext};
    use gpui_component::Root;

    struct Host;
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
        }
    }

    /// #4583: a second check while the results are open replaces them, also
    /// under another dialog, which stays.
    #[gpui::test]
    fn a_second_check_replaces_the_open_results(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            gpui_component::init(cx);
        });
        let (_, visual) = cx.add_window_view(|window, cx| {
            let host = cx.new(|_| Host);
            Root::new(host, window, cx)
        });
        let finding = |line| Finding {
            range: 0..0,
            line,
            message: "Document not found".into(),
        };
        visual.update(|window, cx| {
            show(vec![finding(1), finding(2)], true, window, cx, |_, _, _| {})
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.open_dialog(cx, |dialog, _, _| dialog.title("Another dialog"));
            show(vec![finding(7)], false, window, cx, |_, _, _| {});
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            let open = cx.global::<OpenResults>().0.clone();
            assert_eq!(open.len(), 1);
            let shown = open[0].1.upgrade().expect("the results are open");
            let shown = shown.borrow();
            assert_eq!(shown.findings[..], [finding(7)]);
            assert_eq!(shown.rows.item_count(), 1);
            assert!(!shown.paths_complete);
            window.close_dialog(cx);
            assert!(window.has_active_dialog(cx), "the results are below");
            window.close_dialog(cx);
            assert!(!window.has_active_dialog(cx), "there is no older list");
        });
        visual.run_until_parked();
        // Nothing is left of a closed dialog: the next check opens a new one.
        visual.update(|window, cx| {
            show(vec![], true, window, cx, |_, _, _| {});
            assert!(window.has_active_dialog(cx));
        });
    }
}
