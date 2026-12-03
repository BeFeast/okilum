//! The project dashboard and its read-only T3 conversation view.
use super::manager::ManagerMatch;
use super::*;
use gpui::{Hsla, WeakEntity};
use gpui_component::StyledExt as _;
use okilum_core::agent_skills::{self, Snapshot};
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
    open_expanded: bool,
    chat: Option<Entity<Chat>>,
    reply: Option<Entity<Chat>>,
    question_notice: Option<String>,
    manager: Option<Entity<Chat>>,
    vault_sources: Option<Sources>,
    vault_blocks: Blocks,
    vault_load: Option<Task<()>>,
    folder: folder::Folder,
}

impl Dashboard {
    pub(super) fn update_local_identity(&self, identity: &okilum_t3::ServerIdentity, cx: &mut App) {
        for chat in [&self.chat, &self.reply, &self.manager]
            .into_iter()
            .flatten()
        {
            chat.update(cx, |chat, cx| chat.update_local_identity(identity, cx));
        }
    }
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
        directory
            .active_entry()
            .filter(|_| !directory.uses_local_manager())
            .and_then(|entry| match directory.manager_for(entry) {
                ManagerMatch::Found(thread) => Some(thread.clone()),
                _ => None,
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
        let state = host.session_directory().map(Path::to_path_buf).filter(|_| {
            host.navigation()
                .t3
                .active_entry()
                .is_some_and(|e| e.peer.is_none())
        });
        let chat = {
            let directory = &host.navigation().t3;
            cx.new(|cx| {
                let mut chat = new_chat(thread, directory, true, weak, cx);
                if let Some(state) = &state {
                    chat.enable_composer(state, cx);
                }
                chat
            })
        };
        host.navigation_mut().t3.dashboard.manager = Some(chat);
        host.set_backlinks_panel_open(true);
    } else {
        host.navigation_mut().t3.dashboard.manager = None;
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

pub fn render_t3_dashboard_manager<H: Host>(host: &H, cx: &mut Context<H>) -> Option<AnyElement> {
    let directory = &host.navigation().t3;
    if let Some(chat) = &directory.dashboard.manager {
        return Some(chat.clone().into_any_element());
    }
    if directory.active_id.is_some() && !directory.uses_local_manager() {
        return Some(render_t3_dashboard_manager_fallback(host, cx));
    }
    None
}

fn render_t3_dashboard_manager_fallback<H: Host>(host: &H, cx: &mut Context<H>) -> AnyElement {
    let directory = &host.navigation().t3;
    let palette = okilum_shell_kit::brand::palette(cx);
    let entry = directory.active_entry();
    if directory.loading || entry.is_some_and(|entry| directory.linked_project_loading(entry)) {
        return div()
            .p_4()
            .text_sm()
            .text_color(palette.text_muted)
            .child("Loading manager…")
            .into_any_element();
    }

    let mut show_retry = false;
    let mut show_settings = false;
    let mut show_open_in_t3 = false;

    let (title, detail) = if let Some(error) = &directory.error {
        show_retry = true;
        show_settings = true;
        let auth_related = error.contains("Sign in")
            || error.contains("T3 connection")
            || error.contains("Pair")
            || error.contains("expired")
            || error.contains("Expired");
        let title = if auth_related {
            "Connect to T3"
        } else {
            "T3 manager unavailable"
        };
        (title.to_owned(), error.clone())
    } else if let Some(error) = entry.and_then(|entry| directory.thread_error(entry)) {
        show_retry = true;
        show_open_in_t3 = true;
        ("T3 manager unavailable".to_owned(), error.to_owned())
    } else if directory.client.is_none() {
        show_retry = true;
        show_settings = true;
        show_open_in_t3 = entry.is_some();
        (
            "Connect to T3".to_owned(),
            "Pair Okilum with T3 to load the manager thread.".to_owned(),
        )
    } else if let Some(entry) = entry {
        show_open_in_t3 = true;
        match directory.manager_for(entry) {
            ManagerMatch::Unavailable(id) => (
                "Bound manager unavailable".to_owned(),
                format!("T3 did not list the bound thread {id}."),
            ),
            ManagerMatch::InvalidBinding(error) => {
                ("Invalid manager binding".to_owned(), error.to_owned())
            }
            ManagerMatch::Ambiguous => (
                "Multiple manager threads".to_owned(),
                format!(
                    "More than one open manager thread matches {}.",
                    entry.project.name
                ),
            ),
            ManagerMatch::None | ManagerMatch::Found(_) => (
                "No manager thread".to_owned(),
                format!(
                    "No open T3 manager thread found for {}.",
                    entry.project.name
                ),
            ),
        }
    } else {
        show_retry = true;
        show_settings = true;
        (
            "Manager unavailable".to_owned(),
            "This project is not currently available in T3.".to_owned(),
        )
    };

    v_flex()
        .id("t3-manager-fallback")
        .size_full()
        .p_4()
        .gap_3()
        .child(div().text_sm().font_semibold().child(title))
        .child(div().text_sm().text_color(palette.text_muted).child(detail))
        .child(
            h_flex()
                .gap_2()
                .flex_wrap()
                .when(show_retry, |row| {
                    row.child(
                        Button::new("t3-manager-fallback-retry")
                            .small()
                            .outline()
                            .label("Retry")
                            .on_click(cx.listener(|this: &mut H, _, _, cx| {
                                retry_t3_picker(this, cx);
                            })),
                    )
                })
                .when(show_open_in_t3, |row| {
                    row.child(
                        Button::new("t3-manager-fallback-open")
                            .small()
                            .outline()
                            .label("Open in T3 ↗")
                            .on_click(cx.listener(|this: &mut H, _, _, cx| {
                                open_t3_project_in_desktop(this, cx);
                            })),
                    )
                })
                .when(show_settings, |row| {
                    row.child(
                        Button::new("t3-manager-fallback-settings")
                            .small()
                            .ghost()
                            .label("T3 Settings")
                            .on_click(cx.listener(|this: &mut H, _, _, cx| {
                                this.open_t3_settings(cx);
                            })),
                    )
                }),
        )
        .into_any_element()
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
    } else if entry.is_some_and(|entry| directory.linked_project_loading(entry)) {
        div().p_6().child("Loading…").into_any_element()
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
    let palette = okilum_shell_kit::brand::palette(cx);
    let threads: Vec<_> = directory.threads_for(entry).collect();
    let manager = directory.manager_for(entry).thread_id();
    let now = chrono::Local::now();
    // The Manager's own question is answered in the Manager panel; the block
    // lists it under Running now, as in the mockup.
    // Only when the Manager panel can show the request form; otherwise
    // (linked machine, no session) the Manager stays in Waiting for you with
    // its Open in T3 action.
    let manager_answers_here = replies::can_reply(host, entry);
    let Buckets {
        waiting,
        failed,
        running,
        open,
    } = buckets(&threads, manager, manager_answers_here);
    let children = |id: &str| {
        threads
            .iter()
            .filter(|thread| thread.parent() == Some(id) && !thread.is_settled())
            .count()
    };
    let mut done: Vec<_> = threads
        .iter()
        .copied()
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
    let has_waiting = blocks.questions.is_some()
        || !waiting.is_empty()
        || !failed.is_empty()
        || !blocks.reviews.is_empty();

    let waiting_card = card("Waiting for you", "questions + waiting threads", cx)
        .when_some(blocks.questions.as_ref(), |card, questions| {
            card.children(questions.items.iter().enumerate().map(|(index, title)| {
                replies::question_row::<H>(index, title, &questions.path, cx)
            }))
        })
        .when_some(
            directory.dashboard.question_notice.clone(),
            |card, notice| card.child(div().text_sm().text_color(palette.text_muted).child(notice)),
        )
        .children(
            waiting
                .into_iter()
                .map(|thread| replies::waiting_row(host, entry, thread, now, cx)),
        )
        .children(
            failed
                .into_iter()
                .map(|thread| failed_row::<H>(thread, now, cx)),
        )
        .children(
            blocks
                .reviews
                .iter()
                .enumerate()
                .map(|(index, note)| review_row::<H>(index, &note.title, &note.path, cx)),
        )
        .when(!has_waiting, |card| {
            card.child(empty(
                "Nothing is waiting for you.",
                "Open questions from ops/oleg-questions.md and T3 threads that ask for your input appear here.",
                cx,
            ))
        });

    let running_card = card("Running now", "project threads in T3", cx)
        .children(running.iter().map(|(thread, child)| {
            let manager_row = Some(thread.id.as_str()) == manager;
            t3_thread_row::<H>(
                thread,
                RowKind::Running {
                    child: *child,
                    children: manager_row.then(|| children(&thread.id)),
                },
                now,
                cx,
            )
        }))
        .when(!open.is_empty(), |card| {
            let open_expanded = directory.dashboard.open_expanded;
            card.child(
                div()
                    .id("t3-open-threads")
                    .text_sm()
                    .text_color(palette.text_muted)
                    .cursor_pointer()
                    .hover(|row| row.text_color(palette.text))
                    .child(format!(
                        "Open threads ({}) {}",
                        open.len(),
                        if open_expanded { "▾" } else { "▸" }
                    ))
                    .on_click(cx.listener(|this: &mut H, _, _, cx| {
                        let dashboard = &mut this.navigation_mut().t3.dashboard;
                        dashboard.open_expanded = !dashboard.open_expanded;
                        cx.notify();
                    })),
            )
            .when(open_expanded, |card| {
                card.children(
                    open.iter()
                        .map(|thread| t3_thread_row::<H>(thread, RowKind::Open, now, cx)),
                )
            })
        })
        .when(!done.is_empty(), |card| {
            card.child(
                h_flex()
                    .id("t3-running-finished")
                    .gap_2()
                    .pt_1()
                    .text_sm()
                    .text_color(palette.text_muted)
                    .cursor_pointer()
                    .hover(|row| row.text_color(palette.text))
                    .child(dot(palette.border_subtle))
                    .child(format!(
                        "{} {} finished today ▸",
                        done.len(),
                        if done.len() == 1 { "thread" } else { "threads" }
                    ))
                    .on_click(cx.listener(|this: &mut H, _, _, cx| {
                        let dashboard = &mut this.navigation_mut().t3.dashboard;
                        dashboard.expanded = !dashboard.expanded;
                        cx.notify();
                    })),
            )
        })
        .when(
            running.is_empty() && open.is_empty() && done.is_empty(),
            |card| {
                card.child(empty(
                    "No threads are running.",
                    "Threads this project runs in T3 appear here with their PRs and checks.",
                    cx,
                ))
            },
        );

    let done_card = card("Done today", "settled threads + merged PRs", cx)
        .children(
            done.iter()
                .take(visible)
                .map(|thread| t3_thread_row::<H>(thread, RowKind::Done, now, cx)),
        )
        .when(remaining > 0, |card| {
            card.child(
                div()
                    .id("t3-done-more")
                    .text_sm()
                    .text_color(palette.text_muted)
                    .cursor_pointer()
                    .hover(|row| row.text_color(palette.text))
                    .child(if expanded {
                        "Show less".to_string()
                    } else {
                        format!("{remaining} more finished today ▸")
                    })
                    .on_click(cx.listener(|this: &mut H, _, _, cx| {
                        let dashboard = &mut this.navigation_mut().t3.dashboard;
                        dashboard.expanded = !dashboard.expanded;
                        cx.notify();
                    })),
            )
        })
        .when(done.is_empty(), |card| {
            card.child(empty(
                "Nothing finished today yet.",
                "Threads settled today and their merged PRs appear here.",
                cx,
            ))
        });

    let notes_card = if let Some(folder) = entry.vault_folder.as_deref() {
        let today = now.date_naive();
        card("Notes", "project folder + log", cx)
            .children(blocks.notes.iter().enumerate().map(|(index, note)| {
                let date = note.modified.map(|modified| {
                    let date = chrono::DateTime::<chrono::Local>::from(modified).date_naive();
                    if date == today {
                        "today".to_string()
                    } else if Some(date) == today.pred_opt() {
                        "yesterday".to_string()
                    } else {
                        date.format("%d.%m").to_string()
                    }
                });
                t3_dashboard_note_row::<H>(
                    format!("t3-recent-{index}"),
                    &note.title,
                    &note.path,
                    date,
                    cx,
                )
            }))
            .when(blocks.notes.is_empty(), |card| {
                card.child(empty(
                    "No notes yet.",
                    "Notes from the project's vault folder and its log appear here, newest first.",
                    cx,
                ))
            })
            .child(h_flex().child(t3_dashboard_files(
                host,
                "t3-project-all-notes",
                "All project notes → Files",
                folder,
                cx,
            )))
    } else {
        // A T3 project without a vault folder: say why the vault blocks are
        // missing and where to fix it, instead of an empty card.
        card("Notes", "project folder + log", cx)
            .child(empty(
                "No vault folder for this project.",
                "Notes, questions, the stage goal and builds come from the project's folder in the vault. Add that folder to the project's tracked folders in T3.",
                cx,
            ))
            .child(
                h_flex().pt_1().child(
                    Button::new("t3-notes-open-in-t3")
                        .small()
                        .outline()
                        .label("Open in T3 ↗")
                        .on_click(cx.listener(|this: &mut H, _, _, cx| {
                            open_t3_project_in_desktop(this, cx);
                        })),
                ),
            )
    };
    let rules_card = entry
        .vault_folder
        .as_ref()
        .and(blocks.rules.as_ref())
        .map(|rules| rules_card::<H>(rules, cx));
    let skills_card = entry
        .vault_folder
        .as_ref()
        .and(blocks.skills.as_ref())
        .map(|skills| skills_card::<H>(skills, cx));
    // Without T3 threads the thread blocks have no source: the error line
    // above explains it, so they are hidden instead of shown empty.
    let threads_available = directory.thread_error(entry).is_none();

    div()
        .id("t3-project-overview")
        .size_full()
        .overflow_y_scroll()
        .child(
            // The mockup fills the space left of the Manager pane; the cap only
            // keeps lines readable on very wide windows.
            v_flex()
                .w_full()
                .max_w(px(1600.))
                .px_6()
                .py_5()
                .gap_3()
                .child(t3_project_header(host, entry, cx))
                .children(folder::render_folder_offer(host, cx))
                .when_some(directory.thread_error(entry), |view, error| {
                    view.child(
                        div()
                            .text_sm()
                            .text_color(palette.text_muted)
                            .child(format!("Threads unavailable · {error}")),
                    )
                })
                .when_some(blocks.goal.as_ref(), |view, goal| {
                    view.child(
                        div()
                            .text_sm()
                            .text_color(palette.text_muted)
                            .text_ellipsis()
                            .child(format!("Stage goal (from @index.md): {goal}")),
                    )
                })
                .when(!blocks.builds.is_empty(), |view| {
                    view.child(builds_row(host, blocks, cx))
                })
                .child(
                    div()
                        .grid()
                        .grid_cols(2)
                        .gap_3()
                        .w_full()
                        .when(threads_available || has_waiting, |grid| {
                            grid.child(waiting_card)
                        })
                        .when(threads_available, |grid| {
                            grid.child(running_card).child(done_card)
                        })
                        .child(notes_card)
                        .when_some(rules_card, |grid, rules| {
                            grid.child(
                                v_flex()
                                    .min_w_0()
                                    .gap_3()
                                    .child(rules)
                                    .children(skills_card),
                            )
                        }),
                ),
        )
        .into_any_element()
}

/// The instruction stack an agent of this project loads (#3488), outermost
/// first, the same layers and totals as the Rules tab (#1590). Provider
/// candidates and repeated sources are left out; a row opens its file.
fn rules_card<H: Host>(
    rules: &okilum_core::agent_rules::RuleStack,
    cx: &mut Context<H>,
) -> gpui::Div {
    use okilum_core::agent_rules::Provenance;
    let palette = okilum_shell_kit::brand::palette(cx);
    let mut seen = BTreeSet::new();
    let layers: Vec<_> = rules
        .layers
        .iter()
        .filter(|layer| layer.provenance != Provenance::Alternative)
        .filter(|layer| seen.insert(layer.path.clone()))
        .collect();
    let source = format!(
        "≈{} tokens · {} {}",
        rules.approximate_tokens(),
        layers.len(),
        if layers.len() == 1 { "file" } else { "files" }
    );
    card("Rules", source, cx)
        .children(
            rules
                .agents_fallback_warnings()
                .into_iter()
                .map(|(_, warning)| div().text_sm().text_color(palette.warning).child(warning)),
        )
        .children(layers.iter().enumerate().map(|(index, layer)| {
            let path = okilum_core::vault::note_path(&layer.path);
            let size = if layer.source.is_some() {
                format!("≈{} tok", layer.approximate_tokens())
            } else {
                "unreadable".to_owned()
            };
            t3_dashboard_note_row::<H>(format!("t3-rules-{index}"), &path, &path, Some(size), cx)
        }))
        .when(layers.is_empty(), |card| {
            card.child(empty(
                "No agent instruction files.",
                "@AgentContract.md and every AGENTS.md from the vault root down to the project folder appear here, with what they cost an agent in tokens.",
                cx,
            ))
        })
}

fn skills_card<H: Host>(snapshot: &Snapshot, cx: &mut Context<H>) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    card("Skills", "", cx)
        .children(snapshot.diagnostics.iter().map(|diagnostic| {
            div()
                .text_sm()
                .text_color(palette.warning)
                .child(diagnostic.clone())
        }))
        .children(snapshot.skills.iter().enumerate().map(|(index, skill)| {
            let source = skill.source.clone();
            let tag = pill(skill.provider.folder(), Tone::Neutral, cx);
            let description = skill.description.lines().next().map(str::to_owned);
            item_row(Some(tag), skill.name.clone(), description, cx)
                .id(("t3-skill", index))
                .cursor_pointer()
                .hover(|row| row.text_color(palette.link))
                .on_click(cx.listener(move |host: &mut H, _, window, cx| {
                    match agent_skills::open_source(host.vault_root(), &source) {
                        Ok(path) => {
                            host.open_dashboard_note(
                                &okilum_core::vault::note_path(&path),
                                window,
                                cx,
                            );
                        }
                        Err(error) => {
                            host.set_link_notice(format!("Could not open skill: {error}"));
                            cx.notify();
                        }
                    }
                }))
        }))
        .when(
            snapshot.skills.is_empty() && snapshot.diagnostics.is_empty(),
            |card| {
                card.child(empty(
                    "No project skills found.",
                    "Skills in .agents/skills and .claude/skills appear here.",
                    cx,
                ))
            },
        )
}

/// A dashboard block with an uppercase title
/// and, on the right, where its rows come from.
fn card<H: Host>(
    title: &'static str,
    source: impl Into<SharedString>,
    cx: &mut Context<H>,
) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    v_flex()
        .min_w_0()
        .gap_1()
        .px(px(14.))
        .py(px(12.))
        .rounded(px(8.))
        .border_1()
        .border_color(palette.border_subtle)
        .bg(palette.surface)
        .child(
            h_flex()
                .mb_1()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.))
                        .font_semibold()
                        .text_color(palette.text_muted)
                        .child(title.to_uppercase()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(palette.text_muted)
                        .child(source.into()),
                ),
        )
}

/// A designed empty state: what is missing, then where it comes from.
fn empty<H: Host>(title: &'static str, detail: &'static str, cx: &mut Context<H>) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    v_flex()
        .gap_1()
        .py(px(5.))
        .child(div().text_sm().child(title))
        .child(
            div()
                .text_size(px(12.))
                .text_color(palette.text_muted)
                .child(detail),
        )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Tone {
    Neutral,
    Warning,
    Success,
    Danger,
}

/// A small rounded label: a tag, a PR or a build.
pub(super) fn pill<H: Host>(
    label: impl Into<SharedString>,
    tone: Tone,
    cx: &mut Context<H>,
) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    let color = match tone {
        Tone::Neutral => palette.text_muted,
        Tone::Warning => palette.warning,
        Tone::Success => palette.success,
        Tone::Danger => palette.danger,
    };
    div()
        .flex_none()
        .px(px(7.))
        .rounded(px(4.))
        .text_size(px(12.))
        .line_height(px(18.))
        .text_color(color)
        .bg(color.opacity(0.12))
        .child(label.into())
}

fn builds_row<H: Host>(host: &H, blocks: &Blocks, cx: &mut Context<H>) -> impl IntoElement {
    let palette = okilum_shell_kit::brand::palette(cx);
    let chip = || {
        h_flex()
            .flex_none()
            .gap_1()
            .px(px(10.))
            .py(px(3.))
            .rounded(px(6.))
            .border_1()
            .border_color(palette.border_subtle)
            .text_size(px(13.))
    };
    h_flex()
        .gap_2()
        .flex_wrap()
        .children(blocks.builds.iter().map(|build| {
            let (platform, number) = build.split_once(' ').unwrap_or((build.as_str(), ""));
            chip()
                .child(platform.to_owned())
                .child(div().font_semibold().child(number.to_owned()))
                .child("beta")
        }))
        .when_some(blocks.daily.as_ref(), |row, daily| {
            let path = daily.path.clone();
            let label = chrono::NaiveDate::parse_from_str(&daily.title, "%Y-%m-%d")
                .map(|date| format!("daily {} ↗", date.format("%d.%m")))
                .unwrap_or_else(|_| "daily ↗".into());
            let _ = host;
            row.child(
                chip()
                    .id("t3-project-daily")
                    .text_color(palette.text_muted)
                    .cursor_pointer()
                    .hover(|chip| chip.text_color(palette.text))
                    .child(label)
                    .on_click(cx.listener(move |this: &mut H, _, window, cx| {
                        this.open_dashboard_note(&path, window, cx);
                    })),
            )
        })
}

fn review_row<H: Host>(
    index: usize,
    title: &str,
    path: &str,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let path = path.to_owned();
    item_row(
        Some(pill("try", Tone::Success, cx)),
        title.to_owned(),
        Some("ready to review".into()),
        cx,
    )
    .child(
        Button::new(SharedString::from(format!("t3-review-open-{index}")))
            .small()
            .outline()
            .label("Open")
            .on_click(cx.listener(move |this: &mut H, _, window, cx| {
                this.open_dashboard_note(&path, window, cx);
            })),
    )
}

/// tag · title over a muted meta line · trailing action.
pub(super) fn item_row<H: Host>(
    tag: Option<gpui::Div>,
    title: String,
    meta: Option<String>,
    cx: &mut Context<H>,
) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    h_flex()
        .w_full()
        .min_w_0()
        .items_start()
        .gap_2()
        .py(px(5.))
        .children(tag.map(|tag| div().pt(px(1.)).child(tag)))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                // Two lines at most: a long question reads in full when answered.
                .child(div().min_w_0().line_clamp(2).child(title))
                .when_some(meta.filter(|meta| !meta.is_empty()), |row, meta| {
                    row.child(
                        div()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child(meta),
                    )
                }),
        )
}

fn t3_dashboard_note_row<H: Host>(
    id: String,
    title: &str,
    path: &str,
    date: Option<String>,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let path = path.to_owned();
    let palette = okilum_shell_kit::brand::palette(cx);
    h_flex()
        .id(SharedString::from(id))
        .w_full()
        .gap_2()
        .py(px(5.))
        .cursor_pointer()
        .hover(|row| row.text_color(palette.link))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_ellipsis()
                .child(title.to_owned()),
        )
        .children(date.map(|date| {
            div()
                .flex_none()
                .text_size(px(12.))
                .text_color(palette.text_muted)
                .child(date)
        }))
        .on_click(cx.listener(move |this: &mut H, _, window, cx| {
            this.open_dashboard_note(&path, window, cx);
        }))
}

fn t3_dashboard_files<H: Host>(
    host: &H,
    id: &'static str,
    label: impl Into<SharedString>,
    folder: &Path,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let folder = folder
        .strip_prefix(host.vault_root())
        .ok()
        .map(okilum_core::vault::note_path);
    let palette = okilum_shell_kit::brand::palette(cx);
    div()
        .id(id)
        .pt_1()
        .text_size(px(12.))
        .text_color(palette.text_muted)
        .cursor_pointer()
        .hover(|link| link.text_color(palette.link))
        .child(label.into())
        .on_click(cx.listener(move |this: &mut H, _, window, cx| {
            this.open_project_files(
                folder.as_deref().filter(|folder| !folder.is_empty()),
                window,
                cx,
            );
        }))
}

/// A header link: a small outlined pill.
fn link_pill<H: Host>(
    id: &'static str,
    label: impl Into<SharedString>,
    cx: &mut Context<H>,
) -> gpui::Stateful<gpui::Div> {
    let palette = okilum_shell_kit::brand::palette(cx);
    div()
        .id(id)
        .flex_none()
        .px(px(9.))
        .rounded_full()
        .border_1()
        .border_color(palette.border_subtle)
        .text_size(px(12.))
        .line_height(px(20.))
        .text_color(palette.text_muted)
        .cursor_pointer()
        .hover(|pill| pill.text_color(palette.text))
        .child(label.into())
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
    let relative = folder.map(|folder| {
        let path = folder
            .strip_prefix(host.vault_root())
            .map(okilum_core::vault::note_path)
            .unwrap_or_default();
        (
            if path.is_empty() {
                "vault".to_owned()
            } else {
                path.clone()
            },
            path,
        )
    });
    let repo_link = repo
        .and_then(|repo| repo.web_url.as_deref())
        .filter(|url| okilum_t3::is_http_link(url))
        .map(|url| {
            (
                repo.and_then(|repo| repo.display_name.clone())
                    .unwrap_or_else(|| "Repository".into()),
                url.to_owned(),
            )
        });
    h_flex()
        .gap_3()
        .flex_wrap()
        .child(okilum_shell_kit::projects_picker::t3_icon(
            &entry.project,
            40.,
            cx,
        ))
        .child(
            div()
                .text_2xl()
                .font_bold()
                .child(entry.project.name.clone()),
        )
        .child(div().flex_1())
        .child(
            h_flex()
                .gap_2()
                .flex_wrap()
                .when_some(repo_link, |bar, (label, url)| {
                    bar.child(
                        link_pill("t3-project-repo", format!("{label} ↗"), cx)
                            .on_click(move |_, _, cx| cx.open_url(&url)),
                    )
                })
                .when_some(relative, |bar, (label, path)| {
                    bar.child(
                        link_pill("t3-project-files", label, cx).on_click(cx.listener(
                            move |this: &mut H, _, window, cx| {
                                this.open_project_files(
                                    Some(path.as_str()).filter(|path| !path.is_empty()),
                                    window,
                                    cx,
                                );
                            },
                        )),
                    )
                })
                .when(folder.is_none(), |bar| {
                    let label = entry
                        .linked_vault_issue
                        .map_or("No vault", |issue| issue.label());
                    bar.child(pill(label, Tone::Neutral, cx))
                })
                .child(link_pill("t3-project-open", "Open in T3 ↗", cx).on_click(
                    cx.listener(|this: &mut H, _, _, cx| open_t3_project_in_desktop(this, cx)),
                )),
        )
}

/// «Open in T3» for the project: the T3 desktop app at the project's Manager,
/// or its most recent top-level thread, through the `t3code://` handler. The
/// web page is only the fallback when no thread or no desktop handler exists.
pub fn open_t3_project_in_desktop<H: Host>(host: &mut H, cx: &mut Context<H>) {
    let target =
        {
            let directory = &host.navigation().t3;
            let Some(entry) = directory.active_entry() else {
                return;
            };
            let threads: Vec<_> = directory.threads_for(entry).collect();
            let thread = directory
                .manager_for(entry)
                .thread_id()
                .map(str::to_owned)
                .or_else(|| {
                    threads
                        .iter()
                        .filter(|thread| thread.parent().is_none())
                        .max_by_key(|thread| thread.updated_at.as_deref().and_then(parse_date))
                        .map(|thread| thread.id.clone())
                });
            let identity = entry.peer.as_ref().or(directory.identity.as_ref()).cloned();
            let web = identity.as_ref().zip(directory.origin.as_deref()).and_then(
                |(identity, origin)| {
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
                },
            );
            (identity, thread, directory.origin.clone(), web)
        };
    // Without a desktop handler a thread link would go nowhere; the project's
    // web page is the better fallback then.
    let desktop = crate::project::desktop::handler_available(cx);
    match target {
        (Some(identity), Some(thread), origin, web) if desktop || web.is_none() => {
            let _ = web;
            if let Err(error) =
                crate::project::desktop::open_thread_at(&identity, &thread, origin.as_deref(), cx)
            {
                host.set_link_notice(format!("{error:#}"));
                cx.notify();
            }
        }
        (_, _, _, Some(web)) => cx.open_url(&web),
        _ => {}
    }
}

#[derive(Clone, Copy)]
pub(super) enum RowKind {
    Running {
        child: bool,
        /// The Manager row: how many of its children are still open.
        children: Option<usize>,
    },
    Waiting,
    /// An unsettled failed thread, listed under Waiting for you.
    Failed,
    /// An unsettled thread with no live run: idle, completed, interrupted.
    Open,
    Done,
}

pub(super) fn t3_thread_row<H: Host>(
    thread: &Thread,
    kind: RowKind,
    now: chrono::DateTime<chrono::Local>,
    cx: &mut Context<H>,
) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    let id = thread.id.clone();
    let status = thread.effective_status();
    let done = matches!(kind, RowKind::Done);
    let label = match kind {
        RowKind::Done => None,
        _ => Some(match status {
            "queued" => "queued",
            "preparing" => "preparing",
            "starting" => "starting",
            "waiting" => "waiting",
            _ if matches!(kind, RowKind::Failed) => "failed",
            _ if matches!(kind, RowKind::Open) => status,
            _ => "running",
        }),
    };
    let age = if done {
        None
    } else {
        thread
            .activity_run_started_at
            .as_deref()
            .or(thread.latest_run_started_at.as_deref())
            .or(thread.created_at.as_deref())
            .or(thread.updated_at.as_deref())
            .and_then(parse_date)
            .map(|date| relative_age(now.signed_duration_since(date).num_minutes()))
    };
    let model = thread
        .model_selection
        .as_ref()
        .map(|model| model.model.as_str())
        .or(thread.model.as_deref())
        .filter(|model| !model.trim().is_empty());
    let children = match kind {
        RowKind::Running {
            children: Some(count),
            ..
        } if count > 0 => Some(format!(
            "{count} {}",
            if count == 1 { "child" } else { "children" }
        )),
        _ => None,
    };
    let meta = match (label, &children) {
        (Some("waiting"), Some(children)) => {
            vec![format!("waiting for {children}")]
        }
        // Done rows are one line in the mockup: «title — merged» + PR pill.
        _ if done => Vec::new(),
        _ => label
            .map(str::to_owned)
            .into_iter()
            .chain(model.map(str::to_owned))
            .chain(age)
            .collect(),
    }
    .join(" · ");
    let mut seen = BTreeSet::new();
    let prs: Vec<_> = thread
        .pull_requests
        .iter()
        .flatten()
        .chain(thread.linked_pull_request.iter())
        .filter(|pr| seen.insert(&pr.url) && pr.source.as_deref() != Some("stack-dismissed"))
        .filter(|pr| !done || pr.state() == Some("merged"))
        .filter(|pr| okilum_t3::is_http_link(&pr.url))
        .collect();
    let merged = done && !prs.is_empty();
    let title = if merged {
        format!("{} — merged", thread.title)
    } else {
        thread.title.clone()
    };
    let manager_row = matches!(
        kind,
        RowKind::Running {
            children: Some(_),
            ..
        }
    );
    let dot_color = match kind {
        RowKind::Done | RowKind::Open => None,
        RowKind::Waiting => Some(palette.warning),
        RowKind::Failed => Some(palette.danger),
        _ if status == "waiting" => Some(palette.warning),
        _ => Some(palette.success),
    };
    let pills = if manager_row && prs.len() > 2 {
        vec![pill(format!("{} PR", prs.len()), Tone::Neutral, cx).into_any_element()]
    } else {
        prs.iter()
            .map(|pr| {
                let (text, tone) = if pr.failing() {
                    (format!("PR {} · checks failed", pr.number), Tone::Danger)
                } else {
                    match pr.state() {
                        Some("merged") => (format!("PR {}", pr.number), Tone::Success),
                        Some("closed") => (format!("PR {} · closed", pr.number), Tone::Neutral),
                        _ => (format!("PR {}", pr.number), Tone::Neutral),
                    }
                };
                let url = pr.url.clone();
                pill(text, tone, cx)
                    .id(SharedString::from(format!("t3-pr-{}-{url}", thread.id)))
                    .cursor_pointer()
                    .on_click(move |_, _, cx| cx.open_url(&url))
                    .into_any_element()
            })
            .collect()
    };
    h_flex()
        .w_full()
        .min_w_0()
        .items_start()
        .gap_2()
        .when(
            matches!(kind, RowKind::Running { child: true, .. }),
            |row| row.pl_4(),
        )
        .child(
            h_flex()
                .id(SharedString::from(format!("t3-dashboard-thread-{id}")))
                .flex_1()
                .min_w_0()
                .items_start()
                .gap_2()
                .py(px(5.))
                .cursor_pointer()
                .hover(|row| row.text_color(palette.link))
                .children(dot_color.map(|color| div().pt(px(7.)).child(dot(color))))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().min_w_0().line_clamp(2).child(title))
                        .when(!meta.is_empty(), |row| {
                            row.child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(palette.text_muted)
                                    .child(meta),
                            )
                        }),
                )
                .on_click(
                    cx.listener(move |this: &mut H, _, _, cx| open_dashboard_thread(this, &id, cx)),
                ),
        )
        .child(h_flex().flex_none().pt(px(6.)).gap_1().children(pills))
}

pub(super) fn open_dashboard_thread<H: Host>(host: &mut H, id: &str, cx: &mut Context<H>) {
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

fn dot(color: Hsla) -> gpui::Div {
    div().flex_shrink_0().size(px(7.)).rounded_full().bg(color)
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

/// Every unsettled thread lands in exactly one block, with the same
/// predicates as the picker's activity (`okilum_t3::projects::catalog`).
struct Buckets<'a> {
    waiting: Vec<&'a Thread>,
    failed: Vec<&'a Thread>,
    running: Vec<(&'a Thread, bool)>,
    /// Idle, completed or interrupted threads not yet settled, newest first.
    open: Vec<&'a Thread>,
}

fn buckets<'a>(
    threads: &[&'a Thread],
    manager: Option<&str>,
    manager_answers_here: bool,
) -> Buckets<'a> {
    let mut waiting = Vec::new();
    let mut failed = Vec::new();
    let mut active = Vec::new();
    let mut open = Vec::new();
    for &thread in threads.iter().filter(|thread| !thread.is_settled()) {
        let answered_in_manager = manager_answers_here && Some(thread.id.as_str()) == manager;
        if replies::waiting(thread) && !answered_in_manager {
            waiting.push(thread);
        } else if thread.is_failed() {
            failed.push(thread);
        } else if thread.is_active() {
            active.push(thread);
        } else {
            open.push(thread);
        }
    }
    let newest_first = |thread: &&Thread| {
        (
            std::cmp::Reverse(thread.updated_at.as_deref().and_then(parse_date)),
            thread.id.clone(),
        )
    };
    failed.sort_by_key(newest_first);
    open.sort_by_key(newest_first);
    Buckets {
        waiting,
        failed,
        running: running_threads(&active, manager),
        open,
    }
}

/// An unsettled failed thread: «failed — decide» with an Open action.
fn failed_row<H: Host>(
    thread: &Thread,
    now: chrono::DateTime<chrono::Local>,
    cx: &mut Context<H>,
) -> gpui::Div {
    let id = thread.id.clone();
    h_flex()
        .items_start()
        .gap_2()
        .child(
            div()
                .pt(px(6.))
                .child(pill("failed — decide", Tone::Danger, cx)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(t3_thread_row::<H>(thread, RowKind::Failed, now, cx)),
        )
        .child(
            Button::new(SharedString::from(format!("t3-failed-open-{id}")))
                .outline()
                .small()
                .label("Open")
                .on_click(
                    cx.listener(move |host: &mut H, _, _, cx| open_dashboard_thread(host, &id, cx)),
                ),
        )
}

fn running_threads<'a>(threads: &[&'a Thread], manager: Option<&str>) -> Vec<(&'a Thread, bool)> {
    let mut rows: Vec<_> = threads
        .iter()
        .copied()
        .filter(|thread| thread.is_active())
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

#[cfg(test)]
mod tests {
    use super::super::manager::find_named_manager;
    use super::{buckets, catalog, ManagerMatch, PathBuf, Project, T3Entry, Thread};

    fn entry(name: &str) -> T3Entry {
        T3Entry {
            id: "p1".into(),
            peer: None,
            group: catalog::Group::Brain,
            vault_folder: None,
            vault_root: None,
            vault_name: None,
            linked_vault_issue: None,
            workspace_root: None,
            repository: None,
            activity: Default::default(),
            threads: Vec::new(),
            project: Project {
                folder: PathBuf::new(),
                name: name.into(),
                kind: okilum_t3::projects::Kind::Knowledge,
                environment: None,
                manager_project: None,
                manager: okilum_t3::projects::Manager::NotStarted,
                appearance: Default::default(),
            },
        }
    }

    fn thread(id: &str, title: &str, settled: bool) -> Thread {
        Thread {
            id: id.into(),
            project_id: "p1".into(),
            title: title.into(),
            settled,
            ..Default::default()
        }
    }

    #[test]
    fn find_named_manager_matches_full_leaf_and_bare_manager_uniquely() {
        let health = entry("Brain · Health");
        let leaf_owner = thread("t1", "Health — Олег", false);
        assert_eq!(
            find_named_manager(&health, &[&leaf_owner]),
            ManagerMatch::Found(&leaf_owner)
        );

        let full_manager = thread("t2", "Brain · Health manager", false);
        assert_eq!(
            find_named_manager(&health, &[&leaf_owner, &full_manager]),
            ManagerMatch::Found(&full_manager)
        );

        let bare = thread("t3", "Manager", false);
        assert_eq!(
            find_named_manager(&health, &[&bare]),
            ManagerMatch::Found(&bare)
        );

        let settled = thread("t4", "Health — Олег", true);
        assert_eq!(find_named_manager(&health, &[&settled]), ManagerMatch::None);

        let dup = thread("t5", "Health manager", false);
        assert_eq!(
            find_named_manager(&health, &[&leaf_owner, &dup]),
            ManagerMatch::Ambiguous
        );
    }

    fn with_status(id: &str, status: &str, updated: &str) -> Thread {
        Thread {
            status: status.into(),
            updated_at: Some(updated.into()),
            ..thread(id, id, false)
        }
    }

    #[test]
    fn failed_and_idle_open_threads_reach_the_dashboard() {
        // SAP Engineering on 02.12: 2 failed + idle/completed/interrupted.
        let threads = [
            with_status("f1", "failed", "2026-12-01T10:00:00Z"),
            with_status("f2", "failed", "2026-12-02T10:00:00Z"),
            with_status("manager", "idle", "2026-12-02T09:00:00Z"),
            with_status("main", "completed", "2026-12-02T11:00:00Z"),
            with_status("review", "interrupted", "2026-11-30T08:00:00Z"),
            Thread {
                settled: true,
                ..with_status("gone", "completed", "2026-12-02T12:00:00Z")
            },
        ];
        let refs: Vec<_> = threads.iter().collect();
        let blocks = buckets(&refs, Some("manager"), true);
        let ids = |rows: &[&Thread]| rows.iter().map(|t| t.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&blocks.failed), ["f2", "f1"]);
        assert_eq!(ids(&blocks.open), ["main", "manager", "review"]);
        assert!(blocks.waiting.is_empty() && blocks.running.is_empty());

        let projection = catalog::Catalog {
            threads: threads.iter().map(|t| (t.id.clone(), t.clone())).collect(),
            ..Default::default()
        };
        let activity = projection.activity()["p1"].clone();
        assert_eq!(
            activity.headline(),
            Some((catalog::State::Failed, blocks.failed.len())),
            "picker «failed · N» matches the dashboard's failed rows"
        );
    }

    #[test]
    fn subagent_wait_is_running_and_user_input_is_waiting() {
        let manager = Thread {
            pending_background_tasks: vec![okilum_t3::stream::shell::BackgroundTask {
                kind: Some("subagent".into()),
                awaited: Some(true),
            }],
            ..with_status("manager", "running", "2026-12-02T10:00:00Z")
        };
        let child = Thread {
            parent_thread_id: Some("manager".into()),
            ..with_status("child", "running", "2026-12-02T10:00:00Z")
        };
        let asking = Thread {
            has_pending_user_input: true,
            ..with_status("asking", "waiting", "2026-12-02T10:00:00Z")
        };
        let refs = [&manager, &child, &asking];
        let blocks = buckets(&refs, Some("manager"), false);
        assert_eq!(
            blocks
                .waiting
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>(),
            ["asking"]
        );
        assert_eq!(blocks.running.len(), 2);
    }
}
