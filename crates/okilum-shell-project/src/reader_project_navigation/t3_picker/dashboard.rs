//! The project dashboard and its read-only T3 conversation view.
use super::*;
use gpui::{Hsla, WeakEntity};
use gpui_component::StyledExt as _;
use okilum_core::projects::dashboard::{Blocks, Sources};
use okilum_t3::stream::shell::Thread;
use std::collections::BTreeSet;

mod chat;
mod folder;
mod replies;
use chat::Chat;

const DONE_PREVIEW: usize = 4;

#[derive(Default)]
pub(super) struct Dashboard {
    expanded: bool,
    chat: Option<Entity<Chat>>,
    reply: Option<Entity<Chat>>,
    question_notice: Option<String>,
    manager: Option<Entity<Chat>>,
    vault_sources: Option<Sources>,
    vault_blocks: Blocks,
    vault_load: Option<Task<()>>,
    folder: folder::Folder,
}

fn new_chat<H: Host>(
    thread: Thread,
    directory: &Directory,
    manager: bool,
    host: WeakEntity<H>,
    cx: &mut Context<Chat>,
) -> Chat {
    let back_host = host.clone();
    let on_back: chat::OnBackFn = Rc::new(move |cx| {
        let _ = back_host.update(cx, |host, cx| {
            host.navigation_mut().t3.dashboard.chat = None;
            cx.notify();
        });
    });
    let on_link_error: chat::OnLinkErrorFn = Rc::new(move |notice, cx| {
        let _ = host.update(cx, |host, cx| {
            host.set_link_notice(notice);
            cx.notify();
        });
    });
    Chat::new(thread, directory, manager, on_back, on_link_error, cx)
}

pub fn reset_t3_dashboard<H: Host>(host: &mut H) {
    host.navigation_mut().t3.dashboard = Dashboard::default();
}

pub fn close_t3_dashboard_chat<H: Host>(host: &mut H) {
    host.navigation_mut().t3.dashboard.chat = None;
}

pub fn sync_t3_dashboard_manager<H: Host>(host: &mut H, cx: &mut Context<H>) {
    sync_t3_dashboard_vault(host, None, cx);
    replies::prune(host, cx);
    let candidate = {
        let directory = &host.navigation().t3;
        // A vault Manager keeps its existing binding, credentials and draft.
        // A project without a vault can still show its named Manager as chat.
        directory
            .active_entry()
            .filter(|_| !directory.uses_local_manager())
            .and_then(|entry| {
                let threads: Vec<_> = directory.threads_for(entry).collect();
                let manager = named_manager(entry, &threads)?;
                threads
                    .into_iter()
                    .find(|thread| thread.id == manager)
                    .cloned()
            })
    };
    if let Some(thread) = candidate {
        if host
            .navigation()
            .t3
            .dashboard
            .manager
            .as_ref()
            .is_some_and(|chat| chat.read(cx).thread_id == thread.id)
        {
            return;
        }
        let weak = cx.entity().downgrade();
        let chat = {
            let directory = &host.navigation().t3;
            cx.new(|cx| new_chat(thread, directory, true, weak, cx))
        };
        host.navigation_mut().t3.dashboard.manager = Some(chat);
        host.set_backlinks_panel_open(true);
    } else if host.navigation_mut().t3.dashboard.manager.take().is_some() {
        host.set_backlinks_panel_open(false);
    }
}

pub fn sync_t3_dashboard_vault<H: Host>(
    host: &mut H,
    changes: Option<&okilum_core::Changes>,
    cx: &mut Context<H>,
) {
    folder::sync_folder(host, changes.is_some(), cx);
    let root = host.vault_root().to_path_buf();
    let directory = &mut host.navigation_mut().t3;
    let sources = directory
        .active_entry()
        .and_then(|entry| entry.vault_folder.as_deref())
        .and_then(|folder| Sources::new(&root, folder));
    let dashboard = &mut directory.dashboard;
    if dashboard.vault_sources != sources {
        dashboard.vault_sources = sources.clone();
        dashboard.vault_load.take();
        dashboard.vault_blocks = Blocks::default();
    } else if !changes.is_some_and(|changes| {
        sources
            .as_ref()
            .is_some_and(|sources| sources.changed(changes))
    }) {
        return;
    }
    let Some(sources) = sources else {
        return;
    };
    dashboard.vault_load = Some(cx.spawn(async move |this, cx| {
        let result = cx
            .background_executor()
            .spawn(async move { sources.load(&root) })
            .await;
        let _ = this.update(cx, |this, cx| {
            this.navigation_mut().t3.dashboard.vault_blocks = result;
            cx.notify();
        });
    }));
}

pub fn render_t3_dashboard_manager<H: Host>(host: &H) -> Option<AnyElement> {
    host.navigation()
        .t3
        .dashboard
        .manager
        .as_ref()
        .map(|chat| chat.clone().into_any_element())
}

pub fn has_t3_dashboard_manager<H: Host>(host: &H) -> bool {
    host.navigation().t3.dashboard.manager.is_some()
}

pub fn viewing_t3_dashboard<H: Host>(host: &H) -> bool {
    let nav = host.navigation();
    nav.section == Section::Reader && nav.dashboard_visible && nav.t3.active_id.is_some()
}

pub fn render_t3_dashboard<H: Host>(host: &H, cx: &mut Context<H>) -> AnyElement {
    let nav = host.navigation();
    let directory = &nav.t3;
    if directory.active_id.is_none() {
        return div().into_any_element();
    }
    let entry = directory.active_entry();
    let content = if let Some(chat) = &directory.dashboard.chat {
        chat.clone().into_any_element()
    } else if let Some(entry) = entry {
        render_t3_overview(host, entry, cx)
    } else {
        div().p_6().child("Project unavailable").into_any_element()
    };
    v_flex()
        .size_full()
        .min_w_0()
        .min_h_0()
        .child(div().flex_1().min_h_0().child(content))
        .into_any_element()
}

fn render_t3_overview<H: Host>(host: &H, entry: &T3Entry, cx: &mut Context<H>) -> AnyElement {
    let directory = &host.navigation().t3;
    let blocks = &directory.dashboard.vault_blocks;
    let threads: Vec<_> = directory.threads_for(entry).collect();
    let bound_manager = host.project_view().and_then(|view| {
        let binding = view.read(cx).binding.as_ref()?;
        (binding.manager.project_id.as_deref() == Some(entry.id.as_str()))
            .then_some(binding.manager.thread_id.as_deref())
            .flatten()
    });
    let manager = bound_manager.or_else(|| named_manager(entry, &threads));
    let now = chrono::Local::now();
    let (waiting, active): (Vec<_>, Vec<_>) = threads
        .iter()
        .copied()
        .partition(|thread| replies::waiting(thread));
    let running = running_threads(&active, manager);
    let mut done: Vec<_> = threads
        .into_iter()
        .filter(|thread| {
            thread.is_settled()
                && thread
                    .settled_at
                    .as_deref()
                    .and_then(parse_date)
                    .is_some_and(|settled| {
                        settled.with_timezone(&chrono::Local).date_naive() == now.date_naive()
                    })
        })
        .collect();
    done.sort_by_key(|thread| std::cmp::Reverse(thread.settled_at.as_deref().and_then(parse_date)));

    let expanded = directory.dashboard.expanded;
    let remaining = done.len().saturating_sub(DONE_PREVIEW);
    let visible = if expanded { done.len() } else { DONE_PREVIEW };
    div()
        .id("t3-project-overview")
        .size_full()
        .overflow_y_scroll()
        .child(
            v_flex()
                .max_w(px(900.))
                .mx_auto()
                .px_6()
                .py_5()
                .gap_6()
                .child(t3_project_header(host, entry, cx))
                .when_some(directory.thread_error(entry), |view, error| {
                    view.child(
                        div()
                            .text_sm()
                            .text_color(okilum_shell_kit::brand::palette(cx).text_muted)
                            .child(format!("Threads unavailable · {error}")),
                    )
                })
                .when_some(blocks.goal.as_ref(), |view, goal| {
                    view.child(
                        section("Stage goal").child(div().text_ellipsis().child(goal.clone())),
                    )
                })
                .when(!blocks.builds.is_empty(), |view| {
                    view.child(
                        section("Beta builds").child(h_flex().gap_4().flex_wrap().children(
                            blocks.builds.iter().map(|build| div().child(build.clone())),
                        )),
                    )
                })
                .when(
                    blocks.questions.is_some() || !waiting.is_empty() || !blocks.reviews.is_empty(),
                    |view| {
                        view.child(
                            section("Waiting for you")
                                .when_some(blocks.questions.as_ref(), |section, questions| {
                                    section.children(questions.items.iter().enumerate().map(
                                        |(index, title)| {
                                            replies::question_row::<H>(
                                                index,
                                                title,
                                                &questions.path,
                                                cx,
                                            )
                                        },
                                    ))
                                })
                                .when_some(
                                    directory.dashboard.question_notice.clone(),
                                    |section, notice| {
                                        section.child(div().px_2().text_sm().child(notice))
                                    },
                                )
                                .children(waiting.into_iter().map(|thread| {
                                    replies::waiting_row(host, entry, thread, now, cx)
                                }))
                                .children(blocks.reviews.iter().enumerate().map(
                                    |(index, note)| {
                                        t3_dashboard_note_row::<H>(
                                            format!("t3-review-{index}"),
                                            &note.title,
                                            &note.path,
                                            cx,
                                        )
                                    },
                                )),
                        )
                    },
                )
                .when(!running.is_empty(), |view| {
                    view.child(section("Running now").children(
                        running.into_iter().map(|(thread, child)| {
                            t3_thread_row::<H>(thread, child, false, now, cx)
                        }),
                    ))
                })
                .when(!done.is_empty(), |view| {
                    view.child(
                        section("Done today")
                            .children(
                                done.into_iter()
                                    .take(visible)
                                    .map(|thread| t3_thread_row::<H>(thread, false, true, now, cx)),
                            )
                            .when(remaining > 0, |section| {
                                section.child(
                                    Button::new("t3-done-more")
                                        .ghost()
                                        .small()
                                        .label(if expanded {
                                            "Show less".to_string()
                                        } else {
                                            format!("{remaining} more")
                                        })
                                        .on_click(cx.listener(|this: &mut H, _, _, cx| {
                                            let dashboard = &mut this.navigation_mut().t3.dashboard;
                                            dashboard.expanded = !dashboard.expanded;
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                })
                .when(!blocks.notes.is_empty(), |view| {
                    view.child(
                        section("Notes")
                            .children(blocks.notes.iter().enumerate().map(|(index, note)| {
                                t3_dashboard_note_row::<H>(
                                    format!("t3-recent-{index}"),
                                    &note.title,
                                    &note.path,
                                    cx,
                                )
                            }))
                            .when_some(entry.vault_folder.as_deref(), |section, folder| {
                                section.child(h_flex().child(t3_dashboard_files(
                                    host,
                                    "t3-project-all-notes",
                                    "All notes",
                                    folder,
                                    cx,
                                )))
                            }),
                    )
                }),
        )
        .into_any_element()
}

fn t3_dashboard_note_row<H: Host>(
    id: String,
    title: &str,
    path: &str,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let path = path.to_owned();
    let palette = okilum_shell_kit::brand::palette(cx);
    div()
        .id(SharedString::from(id))
        .w_full()
        .px_2()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .hover(|row| row.bg(palette.surface_raised))
        .child(div().min_w_0().text_ellipsis().child(title.to_owned()))
        .on_click(cx.listener(move |this: &mut H, _, window, cx| {
            this.open_dashboard_note(&path, window, cx);
        }))
}

fn t3_dashboard_files<H: Host>(
    host: &H,
    id: &'static str,
    label: &'static str,
    folder: &Path,
    cx: &mut Context<H>,
) -> Button {
    let folder = folder
        .strip_prefix(host.vault_root())
        .ok()
        .map(okilum_core::vault::note_path);
    Button::new(id)
        .ghost()
        .small()
        .label(label)
        .on_click(cx.listener(move |this: &mut H, _, window, cx| {
            this.open_project_files(
                folder.as_deref().filter(|folder| !folder.is_empty()),
                window,
                cx,
            );
        }))
}

fn t3_project_header<H: Host>(host: &H, entry: &T3Entry, cx: &mut Context<H>) -> impl IntoElement {
    let directory = &host.navigation().t3;
    let repo = directory
        .project_for(entry)
        .and_then(|project| project.repository_identity.as_ref());
    let folder = entry
        .vault_folder
        .as_deref()
        .filter(|path| path.starts_with(host.vault_root()));
    let project_url = entry
        .peer
        .as_ref()
        .or(directory.identity.as_ref())
        .zip(directory.origin.as_deref())
        .and_then(|(identity, origin)| {
            let mut url = url::Url::parse(origin).ok()?;
            url.path_segments_mut()
                .ok()?
                .push("projects")
                .push(&format!(
                    "{}:{}",
                    identity.environment_id,
                    linked::raw_project_id(entry)
                ));
            Some(url.to_string())
        });
    v_flex()
        .gap_2()
        .child(
            h_flex()
                .gap_2()
                .flex_wrap()
                .child(okilum_shell_kit::projects_picker::t3_icon(
                    &entry.project,
                    26.,
                    cx,
                ))
                .child(
                    div()
                        .text_xl()
                        .font_semibold()
                        .child(entry.project.name.clone()),
                )
                .when(folder.is_none(), |view| {
                    view.child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child("No vault"),
                    )
                }),
        )
        .when(folder.is_none(), |view| {
            view.children(folder::render_folder_offer(host, cx))
        })
        .child(
            h_flex()
                .gap_1()
                .flex_wrap()
                .when_some(
                    repo.and_then(|repo| repo.web_url.as_deref())
                        .filter(|url| okilum_t3::is_http_link(url)),
                    |bar, url| {
                        bar.child(web_link(
                            "t3-project-repo",
                            repo.and_then(|repo| repo.display_name.clone())
                                .unwrap_or_else(|| "Repository".into()),
                            url.to_owned(),
                        ))
                    },
                )
                .when_some(folder, |bar, folder| {
                    bar.child(t3_dashboard_files(
                        host,
                        "t3-project-files",
                        "Files",
                        folder,
                        cx,
                    ))
                })
                .when_some(project_url, |bar, url| {
                    bar.child(web_link("t3-project-open", "Open in T3", url))
                }),
        )
}

fn t3_thread_row<H: Host>(
    thread: &Thread,
    child: bool,
    done: bool,
    now: chrono::DateTime<chrono::Local>,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let palette = okilum_shell_kit::brand::palette(cx);
    let id = thread.id.clone();
    let status = thread.effective_status();
    let label = (!done).then_some(match status {
        "queued" => "Queued",
        "preparing" => "Preparing",
        "starting" => "Starting",
        "waiting" => "Waiting",
        _ => "Running",
    });
    let age = if done {
        thread.settled_at.as_deref()
    } else {
        thread
            .activity_run_started_at
            .as_deref()
            .or(thread.latest_run_started_at.as_deref())
            .or(thread.created_at.as_deref())
            .or(thread.updated_at.as_deref())
    }
    .and_then(parse_date)
    .map(|date| relative_age(now.signed_duration_since(date).num_minutes()));
    let model = thread
        .model_selection
        .as_ref()
        .map(|model| model.model.as_str())
        .or(thread.model.as_deref());
    let summary = label
        .into_iter()
        .chain(model.filter(|model| !model.trim().is_empty()))
        .chain(age.as_deref())
        .collect::<Vec<_>>()
        .join(" · ");
    let mut seen = BTreeSet::new();
    let prs = thread
        .pull_requests
        .iter()
        .flatten()
        .chain(thread.linked_pull_request.iter())
        .filter(|pr| seen.insert(&pr.url) && pr.source.as_deref() != Some("stack-dismissed"))
        .filter(|pr| !done || pr.state() == Some("merged"))
        .filter(|pr| okilum_t3::is_http_link(&pr.url));
    v_flex()
        .when(child, |row| row.pl_4())
        .child(
            div()
                .id(SharedString::from(format!("t3-dashboard-thread-{id}")))
                .w_full()
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .hover(|row| row.bg(palette.surface_raised))
                .child(
                    h_flex()
                        .gap_2()
                        .min_w_0()
                        .child(dot(if done {
                            palette.success
                        } else if status == "waiting" {
                            palette.warning
                        } else {
                            palette.accent
                        }))
                        .child(div().min_w_0().text_ellipsis().child(thread.title.clone())),
                )
                .when(!summary.is_empty(), |row| {
                    row.child(
                        div()
                            .ml_4()
                            .text_sm()
                            .text_color(palette.text_muted)
                            .child(summary),
                    )
                })
                .on_click(
                    cx.listener(move |this: &mut H, _, _, cx| open_dashboard_thread(this, &id, cx)),
                ),
        )
        .child(h_flex().ml_5().gap_1().flex_wrap().children(prs.map(|pr| {
            let state = match pr.state() {
                Some("open") => " · Open",
                Some("merged") => " · Merged",
                Some("closed") => " · Closed",
                _ => "",
            };
            let checks = if pr.failing() {
                " · Checks failed"
            } else {
                ""
            };
            let url = pr.url.clone();
            Button::new(SharedString::from(format!("t3-pr-{}-{url}", thread.id)))
                .ghost()
                .small()
                .label(format!("#{}{state}{checks}", pr.number))
                .when(pr.failing(), |button| button.danger())
                .on_click(move |_, _, cx| cx.open_url(&url))
        })))
}

fn open_dashboard_thread<H: Host>(host: &mut H, id: &str, cx: &mut Context<H>) {
    let thread = {
        let directory = &host.navigation().t3;
        directory
            .active_entry()
            .and_then(|entry| directory.threads_for(entry).find(|thread| thread.id == id))
            .cloned()
    };
    let Some(thread) = thread else {
        return;
    };
    let weak = cx.entity().downgrade();
    let chat = {
        let directory = &host.navigation().t3;
        cx.new(|cx| new_chat(thread, directory, false, weak, cx))
    };
    host.navigation_mut().t3.dashboard.chat = Some(chat);
    cx.notify();
}

fn section(title: &'static str) -> gpui::Div {
    v_flex()
        .gap_1()
        .child(div().mb_1().text_base().font_semibold().child(title))
}

fn dot(color: Hsla) -> gpui::Div {
    div().flex_shrink_0().size(px(7.)).rounded_full().bg(color)
}

fn web_link(id: &'static str, label: impl Into<SharedString>, url: String) -> Button {
    Button::new(id)
        .small()
        .ghost()
        .label(label)
        .on_click(move |_, _, cx| cx.open_url(&url))
}

fn parse_date(value: &str) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    chrono::DateTime::parse_from_rfc3339(value).ok()
}

fn relative_age(minutes: i64) -> String {
    match minutes {
        ..=0 => "Just now".into(),
        1..=59 => format!("{minutes} min ago"),
        60..=1439 => format!("{} h ago", minutes / 60),
        _ => format!("{} d ago", minutes / 1440),
    }
}

fn named_manager<'a>(entry: &T3Entry, threads: &[&'a Thread]) -> Option<&'a str> {
    let owner = format!("{} — Олег", entry.project.name);
    let manager = format!("{} manager", entry.project.name);
    let mut candidates = threads.iter().filter(|thread| {
        !thread.is_settled()
            && (thread.title == owner || thread.title.eq_ignore_ascii_case(&manager))
    });
    let first = candidates.next()?;
    candidates.next().is_none().then_some(first.id.as_str())
}

fn running_threads<'a>(threads: &[&'a Thread], manager: Option<&str>) -> Vec<(&'a Thread, bool)> {
    let active = |thread: &Thread| {
        !thread.is_settled()
            && matches!(
                thread.effective_status(),
                "queued" | "preparing" | "starting" | "running" | "waiting"
            )
    };
    let mut rows: Vec<_> = threads
        .iter()
        .copied()
        .filter(|thread| active(thread))
        .collect();
    rows.sort_by_key(|thread| {
        (
            thread.id.as_str() != manager.unwrap_or_default(),
            std::cmp::Reverse(thread.updated_at.as_deref().and_then(parse_date)),
            thread.id.as_str(),
        )
    });
    let mut result = Vec::with_capacity(rows.len());
    let mut seen = BTreeSet::new();
    if let Some(manager) = manager {
        if let Some(thread) = rows.iter().find(|thread| thread.id == manager) {
            seen.insert(thread.id.as_str());
            result.push((*thread, false));
        }
        for thread in rows
            .iter()
            .filter(|thread| thread.parent() == Some(manager))
        {
            if seen.insert(thread.id.as_str()) {
                result.push((*thread, true));
            }
        }
    }
    for thread in rows {
        if seen.insert(thread.id.as_str()) {
            result.push((thread, false));
        }
    }
    result
}
