//! Draft questions in the manager conversation selected by Project View.
use super::*;
use gpui_component::menu::{DropdownMenu, PopupMenuItem};

const NOTICES: crate::project::DashboardDraftNotices = crate::project::DashboardDraftNotices {
    unavailable: "Connect or choose this project's Manager to add the note to a draft.",
    busy: "The Manager has an unsent draft. Send or clear it before adding the note.",
    copy: "Note context added. Copy the question to send it in T3.",
    review: "Note context added. Write your question, then press Send.",
};

pub fn inbox_manager_button<H: Host>(
    path: &str,
    still_open: impl Fn(&H) -> bool + Clone + 'static,
    cx: &mut Context<H>,
) -> AnyElement {
    let reader = cx.weak_entity();
    let path = path.to_owned();
    Button::new("ask-inbox-manager")
        .ghost()
        .small()
        .label("Ask manager")
        .dropdown_menu(move |mut menu, _, cx| {
            let Some(host) = reader.upgrade() else {
                return menu;
            };
            let projects = {
                let host = host.read(cx);
                host.navigation()
                    .t3
                    .picker_entries()
                    .into_iter()
                    .filter(|entry| {
                        !portfolio::is_folder_entry(&entry.id)
                            && !entry.archived
                            && entry
                                .vault_root
                                .as_deref()
                                .is_none_or(|root| root == host.vault_root())
                    })
                    .collect::<Vec<_>>()
            };
            if projects.is_empty() {
                return menu.item(PopupMenuItem::new("Open Projects to connect T3").on_click({
                    let reader = reader.clone();
                    move |_, window, cx| {
                        let _ = reader.update(cx, |host, cx| {
                            show_app_section(host, Section::Projects, window, cx)
                        });
                    }
                }));
            }
            let root = host.read(cx).vault_root().to_owned();
            for project in projects {
                let reader = reader.clone();
                let root = root.clone();
                let path = path.clone();
                let still_open = still_open.clone();
                let name = format!("{} · {}", project.project.name, project.group_label());
                menu = menu.item(PopupMenuItem::new(name).on_click(move |_, window, cx| {
                    let _ = reader.update(cx, |host, cx| {
                        if host.vault_root() != root || !still_open(host) {
                            return;
                        }
                        if host.navigation().t3.active_id.as_ref() != Some(&project.id) {
                            enter_t3_project(host, &project.id, window, cx);
                        } else {
                            let nav = host.navigation_mut();
                            nav.section = Section::Reader;
                            nav.dashboard_visible = true;
                        }
                        if host.navigation().t3.active_id.as_ref() != Some(&project.id) {
                            return;
                        }
                        let source = root.file_name().and_then(|name| name.to_str()).map(|name| {
                            okilum_core::deep_link::build(name, &path, &Default::default())
                        });
                        let link = source.map_or_else(String::new, |source| format!("\n{source}"));
                        let draft = format!("Note context: {path}{link}\n\nMy question:\n");
                        host.navigation_mut().t3.dashboard.inbox_question = Some(draft);
                        prepare_draft(host, window, cx);
                    });
                }));
            }
            menu
        })
        .into_any_element()
}

fn prepare_draft<H: Host>(host: &mut H, window: &mut Window, cx: &mut Context<H>) {
    let Some(draft) = host.navigation().t3.dashboard.inbox_question.clone() else {
        return;
    };
    let notice = replies::draft_in_manager(host, draft, &NOTICES, window, cx);
    let dashboard = &mut host.navigation_mut().t3.dashboard;
    if notice == NOTICES.review || notice == NOTICES.copy {
        dashboard.inbox_question = None;
    }
    dashboard.inbox_question_notice = Some(notice);
    cx.notify();
}

pub(super) fn draft_row<H: Host>(host: &H, cx: &mut Context<H>) -> Option<AnyElement> {
    let dashboard = &host.navigation().t3.dashboard;
    Some(
        h_flex()
            .px_4()
            .py_2()
            .gap_2()
            .child(div().text_sm().child(dashboard.inbox_question_notice?))
            .when(dashboard.inbox_question.is_some(), |row| {
                row.child(
                    Button::new("draft-inbox-question")
                        .ghost()
                        .small()
                        .label("Add note to draft")
                        .on_click(cx.listener(|host: &mut H, _, window, cx| {
                            prepare_draft(host, window, cx)
                        })),
                )
            })
            .into_any_element(),
    )
}
