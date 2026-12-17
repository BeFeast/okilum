//! The vault-root dashboard joins the active T3 snapshots with the item fold.
//! Projects counts and priority come exclusively from the overseer's rollup.
use super::*;
use okilum_core::control_plane::{Fold, Item, Reply, Rollup, RollupOutcome, RollupProject};

const CARD_NEEDS_ME: &str = "Нужно от меня";
const EMPTY_NEEDS_ME: &str = "От тебя ничего не нужно";
const CARD_IN_PROGRESS: &str = "В работе";
const EMPTY_IN_PROGRESS: &str = "Нет задач в работе.";

#[derive(Default)]
struct Group {
    waiting: Vec<AnyElement>,
    running: Vec<AnyElement>,
    done: Vec<AnyElement>,
    oldest_blocker: Option<chrono::DateTime<chrono::FixedOffset>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WorkLineSpec {
    status: &'static str,
    tone: Tone,
    task: String,
    summary: String,
}

fn primary_pr_number(thread: &Thread) -> Option<u64> {
    thread
        .pull_requests
        .iter()
        .flatten()
        .chain(thread.linked_pull_request.iter())
        .find(|pr| {
            pr.source.as_deref() != Some("stack-dismissed") && okilum_t3::is_http_link(&pr.url)
        })
        .map(|pr| pr.number)
}

fn work_line_for_thread(thread: &Thread, session_ended: bool) -> WorkLineSpec {
    let pr = primary_pr_number(thread);
    if session_ended {
        let deliverable = pr
            .map(|n| format!("PR #{n}"))
            .unwrap_or_else(|| "закрыть".to_owned());
        return WorkLineSpec {
            status: "открыта",
            tone: Tone::Warning,
            task: thread.title.clone(),
            summary: format!("сессия завершена · {deliverable}"),
        };
    }
    let eff = thread.effective_status();
    let (status, tone, next_step) = match eff {
        "waiting" => ("ждёт", Tone::Warning, "агенты"),
        "queued" | "preparing" | "starting" => ("очередь", Tone::Neutral, "запуск"),
        _ => ("идёт", Tone::Success, "агент"),
    };
    let deliverable = pr
        .map(|n| format!("PR #{n}"))
        .unwrap_or_else(|| "тред".to_owned());
    WorkLineSpec {
        status,
        tone,
        task: thread.title.clone(),
        summary: format!("{next_step} · {deliverable}"),
    }
}

fn work_line_for_item(topic_title: &str, item: &Item) -> WorkLineSpec {
    let raw = item.title.trim();
    if let Some(deliverable) = raw.strip_prefix("PROOF не выполнен к сроку:") {
        let deliverable = deliverable.trim();
        let task = if topic_title.contains('/') || topic_title.is_empty() {
            deliverable.to_owned()
        } else {
            topic_title.to_owned()
        };
        return WorkLineSpec {
            status: "просрочено",
            tone: Tone::Danger,
            task,
            summary: format!("агент · {deliverable}"),
        };
    }
    if raw.starts_with("Thread стоит") {
        return WorkLineSpec {
            status: "стоит",
            tone: Tone::Warning,
            task: view::clean_display_title(raw).to_owned(),
            summary: "проверить · закрыть".to_owned(),
        };
    }
    WorkLineSpec {
        status: "в работе",
        tone: Tone::Neutral,
        task: view::clean_display_title(raw).to_owned(),
        summary: "агент · открыта".to_owned(),
    }
}

fn item_thread_id(item: &Item) -> Option<&str> {
    item.source
        .thread_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
        .or_else(|| match item.reply.as_ref()? {
            Reply::T3Thread { thread_id, .. } | Reply::T3PendingRequest { thread_id, .. }
                if !thread_id.trim().is_empty() =>
            {
                Some(thread_id.as_str())
            }
            _ => None,
        })
}

fn truncate_excerpt(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let mut chars = trimmed.chars();
    let excerpt: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{excerpt}…")
    } else {
        excerpt
    }
}

fn folder_slug(entry: &T3Entry, root: &Path) -> Option<String> {
    let folder = entry.vault_folder.as_deref()?.strip_prefix(root).ok()?;
    Some(folder.file_name()?.to_str()?.to_owned())
}

fn title_slug(title: &str) -> String {
    title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .to_lowercase()
}

/// The computer a T3 entry runs on: a linked peer by its label, this
/// computer by its OS (and its T3 label when it has one).
fn machine_label(entry: &T3Entry, local: Option<&okilum_t3::ServerIdentity>) -> String {
    if let Some(peer) = &entry.peer {
        return peer.label.clone();
    }
    let os = match std::env::consts::OS {
        "macos" => "macOS",
        "linux" => "Linux",
        "windows" => "Windows",
        other => other,
    };
    match local.map(|identity| identity.label.trim()) {
        Some(label) if !label.is_empty() => format!("{os} · {label}"),
        _ => format!("{os} · этот компьютер"),
    }
}

/// Display names: a project that T3 has on more than one computer (OK
/// Player on the Mac and on a linked server) names its computer, so the two
/// are never shown as one.
fn display_names<'a>(
    entries: &[&'a T3Entry],
    local: Option<&okilum_t3::ServerIdentity>,
) -> BTreeMap<&'a str, String> {
    let machine = |entry: &T3Entry| entry.peer.as_ref().map(|peer| peer.environment_id.clone());
    let mut machines: BTreeMap<String, BTreeSet<Option<String>>> = BTreeMap::new();
    for entry in entries {
        machines
            .entry(title_slug(&entry.project.name))
            .or_default()
            .insert(machine(entry));
    }
    entries
        .iter()
        .map(|entry| {
            let shared = machines
                .get(&title_slug(&entry.project.name))
                .is_some_and(|set| set.len() > 1);
            let name = if shared {
                format!("{} ({})", entry.project.name, machine_label(entry, local))
            } else {
                entry.project.name.clone()
            };
            (entry.id.as_str(), name)
        })
        .collect()
}

/// Which entry a rollup key names when several do: one bound to a vault
/// folder, then one whose manager runs, then the local one.
fn entry_rank(directory: &Directory, entry: &T3Entry, root: &Path) -> (bool, bool, bool) {
    (
        folder_slug(entry, root).is_none(),
        directory.manager_for(entry).thread_id().is_none(),
        entry.peer.is_some(),
    )
}

/// The T3 entry of a rollup project: the one bound to its vault folder,
/// otherwise the one named by its key or folder name.
fn rollup_entry<'a>(
    directory: &Directory,
    root: &Path,
    key: &str,
    project: &RollupProject,
    entries: &[&'a T3Entry],
    by_slug: &BTreeMap<String, &'a T3Entry>,
) -> Option<&'a T3Entry> {
    let folder = project
        .folder
        .as_deref()
        .filter(|folder| !folder.trim().is_empty())
        .map(|folder| root.join(folder));
    folder
        .and_then(|folder| {
            entries
                .iter()
                .copied()
                .filter(|entry| entry.vault_folder.as_deref() == Some(folder.as_path()))
                .min_by_key(|entry| entry_rank(directory, entry, root))
        })
        .or_else(|| by_slug.get(key).copied())
        .or_else(|| {
            project
                .slug
                .as_deref()
                .and_then(|slug| by_slug.get(slug).copied())
        })
}

pub(super) fn cards<H: Host>(
    host: &H,
    root_entry: &T3Entry,
    cx: &mut Context<H>,
) -> Vec<gpui::Div> {
    let directory = &host.navigation().t3;
    let root = host.vault_root();
    let blocks = &directory.dashboard.vault_blocks;
    let now = chrono::Local::now();
    let fold = topic::fold(host);
    let rollup = match directory.dashboard.rollup.as_ref() {
        Some(RollupOutcome::Ready { rollup }) => Some(rollup),
        _ => None,
    };
    let mut entries: Vec<_> = directory.all_entries().collect();
    entries.sort_by_cached_key(|entry| entry_rank(directory, entry, root));
    let names = display_names(&entries, directory.identity.as_ref());
    let name_of = |entry: &T3Entry| {
        names
            .get(entry.id.as_str())
            .cloned()
            .unwrap_or_else(|| entry.project.name.clone())
    };
    let mut by_slug = BTreeMap::new();
    let mut by_id = BTreeMap::new();
    for &entry in &entries {
        let slug = folder_slug(entry, root).unwrap_or_else(|| title_slug(&entry.project.name));
        for alias in [
            slug.clone(),
            title_slug(&entry.project.name),
            linked::raw_project_id(entry).to_owned(),
        ] {
            by_slug.entry(alias).or_insert(entry);
        }
        by_id.insert(entry.id.as_str(), entry);
    }
    if let Some(fold) = fold {
        // The overseer sometimes uses a different key from the folder name.
        for item in fold.items() {
            if let Some(alias) = Path::new(&item.path)
                .parent()
                .and_then(Path::parent)
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .and_then(|name| name.to_str())
            {
                if let Some(&entry) = by_slug.get(alias) {
                    by_slug.entry(item.item.project.clone()).or_insert(entry);
                }
            }
        }
    }
    let by_rollup: BTreeMap<&str, (String, Option<&T3Entry>)> = rollup
        .map(|rollup| {
            rollup
                .projects
                .iter()
                .map(|(key, project)| {
                    let entry = rollup_entry(directory, root, key, project, &entries, &by_slug);
                    // The rollup's title, unless the entry names its computer.
                    let name = entry
                        .map(name_of)
                        .filter(|name| entry.is_some_and(|entry| *name != entry.project.name))
                        .unwrap_or_else(|| project.display_title(key).to_owned());
                    (key.as_str(), (name, entry))
                })
                .collect()
        })
        .unwrap_or_default();
    let group_key = |slug: &str| {
        if let Some((name, entry)) = by_rollup.get(slug) {
            return (
                name.clone(),
                entry.map_or_else(String::new, |entry| entry.id.clone()),
            );
        }
        by_slug.get(slug).map_or_else(
            || (slug.to_owned(), String::new()),
            |entry| (name_of(entry), entry.id.clone()),
        )
    };
    let expanded_details = &directory.dashboard.expanded_details;
    let mut groups: BTreeMap<_, Group> = BTreeMap::new();
    let mut urgent = 0;
    if let Some(fold) = fold {
        for row in view::actionable_waiting_topics(fold) {
            let group = groups
                .entry(group_key(&row.latest.item.project))
                .or_default();
            if row.blocking > 0 {
                urgent += 1;
                let first_blocking = row
                    .topic
                    .items
                    .iter()
                    .find(|item| item.item.blocking && view::is_actionable_for_user(item))
                    .and_then(|item| view::parse_at(&item.item.at));
                group.oldest_blocker = group.oldest_blocker.into_iter().chain(first_blocking).min();
            }
            group
                .waiting
                .push(actionable_topic_row::<H>(&row, expanded_details, cx).into_any_element());
        }
        for row in view::overview_done_today(fold, now.date_naive(), &chrono::Local) {
            groups
                .entry(group_key(&row.latest.item.project))
                .or_default()
                .done
                .push(
                    topic::topic_row::<H>(
                        format!("grove-done-{}", row.topic.id),
                        pill("итог", Tone::Success, cx),
                        view::topic_title(row.topic).to_owned(),
                        row.latest.item.title.clone(),
                        &row.topic.id,
                        cx,
                    )
                    .into_any_element(),
                );
        }
    }

    let mut seen_work_threads: BTreeSet<&str> = BTreeSet::new();
    for (id, threads) in directory.dashboard_threads() {
        let Some(&entry) = by_id.get(id) else {
            continue;
        };
        let is_root = entry.id == root_entry.id;
        let manager = directory.manager_for(entry).thread_id();
        let buckets = buckets(
            &threads,
            manager,
            is_root && replies::can_reply(host, entry),
        );
        let group = groups
            .entry((name_of(entry), entry.id.clone()))
            .or_default();
        let other = (!is_root).then(|| entry.id.clone());
        group
            .waiting
            .extend(buckets.waiting.into_iter().map(|thread| {
                if is_root {
                    replies::waiting_row(host, entry, thread, now, cx).into_any_element()
                } else {
                    actionable_thread_row::<H>(thread, false, other.clone(), cx).into_any_element()
                }
            }));
        group
            .waiting
            .extend(buckets.failed.into_iter().map(|thread| {
                actionable_thread_row::<H>(thread, true, other.clone(), cx).into_any_element()
            }));
        for (thread, _) in buckets.running {
            seen_work_threads.insert(thread.id.as_str());
            let spec = work_line_for_thread(thread, false);
            group.running.push(
                work_thread_row::<H>(thread.id.clone(), spec, other.clone(), cx).into_any_element(),
            );
        }
        for thread in buckets
            .open
            .into_iter()
            .filter(|thread| Some(thread.id.as_str()) != manager)
        {
            seen_work_threads.insert(thread.id.as_str());
            let spec = work_line_for_thread(thread, true);
            group.running.push(
                work_thread_row::<H>(thread.id.clone(), spec, other.clone(), cx).into_any_element(),
            );
        }
        group.done.extend(
            threads
                .iter()
                .copied()
                .filter(|thread| {
                    thread.is_settled()
                        && thread
                            .settled_at
                            .as_deref()
                            .and_then(parse_date)
                            .is_some_and(|at| {
                                at.with_timezone(&chrono::Local).date_naive() == now.date_naive()
                            })
                })
                .map(|thread| {
                    thread_row::<H>(thread, RowKind::Done, now, other.clone(), cx)
                        .into_any_element()
                }),
        );
    }

    if let Some(fold) = fold {
        for row in view::in_progress_topics(fold) {
            if item_thread_id(&row.latest.item).is_some_and(|id| seen_work_threads.contains(id)) {
                continue;
            }
            let spec = work_line_for_item(view::topic_title(row.topic), &row.latest.item);
            groups
                .entry(group_key(&row.latest.item.project))
                .or_default()
                .running
                .push(work_topic_row::<H>(&row.topic.id, spec, cx).into_any_element());
        }
    }

    // The previous root dashboard still owns its manually filed questions and reviews.
    if blocks.questions.is_some() || !blocks.reviews.is_empty() {
        let group = groups
            .entry((root_entry.project.name.clone(), root_entry.id.clone()))
            .or_default();
        if let Some(questions) = &blocks.questions {
            group
                .waiting
                .extend(questions.items.iter().enumerate().map(|(index, title)| {
                    replies::question_row::<H>(index, title, &questions.path, cx).into_any_element()
                }));
        }
        group
            .waiting
            .extend(blocks.reviews.iter().enumerate().map(|(index, note)| {
                review_row(host, index, &note.title, &note.path, cx).into_any_element()
            }));
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by_key(|(_, group)| (group.oldest_blocker.is_none(), group.oldest_blocker));
    let mut waiting = Vec::new();
    let mut running = Vec::new();
    let mut done = Vec::new();
    let to_answer: usize = groups.iter().map(|(_, group)| group.waiting.len()).sum();
    for ((name, _), group) in groups {
        if !group.waiting.is_empty() {
            waiting.push(project_group::<H>(&name, group.waiting, cx));
        }
        if !group.running.is_empty() {
            running.push(project_group::<H>(&name, group.running, cx));
        }
        if !group.done.is_empty() {
            done.push(project_group::<H>(&name, group.done, cx));
        }
    }
    let projects = match directory.dashboard.rollup.as_ref() {
        Some(RollupOutcome::Ready { rollup }) => projects_card::<H>(rollup, &by_rollup, fold, cx),
        Some(RollupOutcome::Invalid { error }) => {
            card("Проекты", "", cx).child(format!("Не удалось прочитать сводку: {error}"))
        }
        Some(RollupOutcome::Absent) if fold.is_none() => {
            recent_notes_card(host, root_entry, now, cx)
        }
        Some(RollupOutcome::Absent) => card("Проекты", "", cx).child("Сводка ещё не появилась."),
        None => card("Проекты", "", cx).child("Загрузка сводки…"),
    };
    let waiting_counts = if to_answer == 0 {
        String::new()
    } else if urgent > 0 {
        format!("{urgent} срочно · {to_answer} к ответу")
    } else {
        format!("{to_answer} к ответу")
    };
    vec![
        activity_card::<H>(CARD_NEEDS_ME, waiting_counts, waiting, EMPTY_NEEDS_ME, cx),
        activity_card::<H>(
            CARD_IN_PROGRESS,
            String::new(),
            running,
            EMPTY_IN_PROGRESS,
            cx,
        ),
        activity_card::<H>(
            "Сделано сегодня",
            String::new(),
            done,
            "Пока нет результатов.",
            cx,
        ),
        projects,
    ]
    .into_iter()
    .chain(super::ideas::render(directory.dashboard.ideas.as_ref(), cx))
    .collect()
}

fn actionable_topic_row<H: Host>(
    row: &view::WaitingTopic<'_>,
    expanded_details: &BTreeSet<String>,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let palette = okilum_shell_kit::brand::palette(cx);
    let item = &row.latest.item;
    let topic_id = row.topic.id.clone();
    let detail_key = format!("grove-waiting-{}", row.topic.id);
    let details_open = expanded_details.contains(&detail_key);
    let tag = if row.blocking > 0 {
        pill("срочно", Tone::Danger, cx)
    } else {
        pill("нужно", Tone::Warning, cx)
    };
    let title = view::clean_display_title(&item.title).to_owned();
    let context = row
        .topic
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty() && *t != title)
        .map(str::to_owned);
    let primary_label = if replies::topic::can_answer(row.latest) {
        "Ответить"
    } else {
        "Открыть"
    };
    let open_topic = topic_id.clone();
    let toggle_key = detail_key.clone();
    let body_excerpt =
        (!item.body_md.trim().is_empty()).then(|| truncate_excerpt(&item.body_md, 280));
    v_flex()
        .w_full()
        .min_w_0()
        .gap_1()
        .py(px(5.))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_start()
                .gap_2()
                .child(div().pt(px(1.)).child(tag))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().min_w_0().line_clamp(2).child(title))
                        .when_some(context, |col, ctx| {
                            col.child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(palette.text_muted)
                                    .child(ctx),
                            )
                        }),
                ),
        )
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    Button::new(SharedString::from(format!("grove-action-{}", row.topic.id)))
                        .outline()
                        .small()
                        .label(primary_label)
                        .on_click(cx.listener(move |this: &mut H, _, _, cx| {
                            this.navigation_mut().t3.dashboard.topic = Some(open_topic.clone());
                            cx.notify();
                        })),
                )
                .child(
                    Button::new(SharedString::from(format!(
                        "grove-details-{}",
                        row.topic.id
                    )))
                    .ghost()
                    .small()
                    .label(if details_open {
                        "Скрыть"
                    } else {
                        "Подробности"
                    })
                    .on_click(cx.listener(move |this: &mut H, _, _, cx| {
                        this.navigation_mut()
                            .t3
                            .dashboard
                            .toggle_details(&toggle_key);
                        cx.notify();
                    })),
                ),
        )
        .when(details_open, |container| {
            container.child(
                v_flex()
                    .ml_4()
                    .pl_3()
                    .pb_1()
                    .gap_1()
                    .border_l_2()
                    .border_color(palette.border_subtle)
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child(format!(
                                "Тема: {} · {} · ID: {}",
                                topic_id,
                                topic::when(&item.at),
                                item.id
                            )),
                    )
                    .when_some(body_excerpt, |details, excerpt| {
                        details.child(
                            div()
                                .text_size(px(12.))
                                .text_color(palette.text_muted)
                                .child(excerpt),
                        )
                    })
                    .children(item.links.iter().enumerate().map(|(index, link)| {
                        let url = link.url.clone();
                        h_flex()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "grove-detail-link-{}-{index}",
                                        item.id
                                    )))
                                    .flex_none()
                                    .text_size(px(12.))
                                    .text_color(palette.link)
                                    .cursor_pointer()
                                    .child(link.label.clone())
                                    .on_click(cx.listener(move |this: &mut H, _, window, cx| {
                                        topic::open_item_link(this, &url, window, cx);
                                    })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_ellipsis()
                                    .text_size(px(12.))
                                    .text_color(palette.text_muted)
                                    .child(link.url.clone()),
                            )
                    })),
            )
        })
}

fn actionable_thread_row<H: Host>(
    thread: &Thread,
    failed: bool,
    project: Option<String>,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let id = thread.id.clone();
    let tag = if failed {
        pill("сбой", Tone::Danger, cx)
    } else {
        pill("нужно", Tone::Warning, cx)
    };
    let button_label = if failed {
        "Открыть"
    } else {
        "Ответить"
    };
    h_flex()
        .w_full()
        .min_w_0()
        .items_start()
        .gap_2()
        .py(px(5.))
        .child(div().pt(px(1.)).child(tag))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .line_clamp(2)
                .child(thread.title.clone()),
        )
        .child(
            Button::new(SharedString::from(format!("grove-thread-action-{id}")))
                .outline()
                .small()
                .label(button_label)
                .on_click(cx.listener(move |this: &mut H, _, window, cx| {
                    if let Some(project) = project.as_deref() {
                        super::super::enter_t3_project_thread(this, project, &id, window, cx);
                    } else {
                        open_dashboard_thread(this, &id, cx);
                    }
                })),
        )
}

fn work_line_inner<H: Host>(spec: WorkLineSpec, cx: &mut Context<H>) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .gap_2()
        .py(px(4.))
        .child(pill(spec.status, spec.tone, cx))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(format!("{} · {}", spec.task, spec.summary))
                .text_color(palette.text),
        )
}

fn work_thread_row<H: Host>(
    thread_id: String,
    spec: WorkLineSpec,
    project: Option<String>,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let palette = okilum_shell_kit::brand::palette(cx);
    div()
        .id(SharedString::from(format!("grove-work-thread-{thread_id}")))
        .w_full()
        .cursor_pointer()
        .hover(move |row| row.text_color(palette.link))
        .child(work_line_inner::<H>(spec, cx))
        .on_click(cx.listener(move |this: &mut H, _, window, cx| {
            if let Some(project) = project.as_deref() {
                super::super::enter_t3_project_thread(this, project, &thread_id, window, cx);
            } else {
                open_dashboard_thread(this, &thread_id, cx);
            }
        }))
}

fn work_topic_row<H: Host>(
    topic_id: &str,
    spec: WorkLineSpec,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let palette = okilum_shell_kit::brand::palette(cx);
    let open_topic = topic_id.to_owned();
    div()
        .id(SharedString::from(format!("grove-work-topic-{topic_id}")))
        .w_full()
        .cursor_pointer()
        .hover(move |row| row.text_color(palette.link))
        .child(work_line_inner::<H>(spec, cx))
        .on_click(cx.listener(move |this: &mut H, _, _, cx| {
            this.navigation_mut().t3.dashboard.topic = Some(open_topic.clone());
            cx.notify();
        }))
}

fn project_group<H: Host>(name: &str, rows: Vec<AnyElement>, cx: &Context<H>) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    v_flex()
        .min_w_0()
        .gap_1()
        .child(
            div()
                .text_size(px(12.))
                .font_semibold()
                .text_color(palette.text_muted)
                .child(name.to_owned()),
        )
        .children(rows)
}

fn activity_card<H: Host>(
    title: &'static str,
    counts: String,
    groups: Vec<gpui::Div>,
    empty_label: &'static str,
    cx: &mut Context<H>,
) -> gpui::Div {
    let empty = groups.is_empty();
    card(title, counts, cx)
        .when(!empty, |card| {
            card.child(
                v_flex()
                    .id(SharedString::from(title))
                    .max_h(px(230.))
                    .overflow_y_scroll()
                    .children(groups),
            )
        })
        .when(empty, |card| card.child(div().text_sm().child(empty_label)))
}

/// What a project row opens: its T3 project, else its latest topic in this
/// Пульт, else its index note or folder in the vault.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ProjectTarget {
    T3(String),
    Topic(String),
    Folder(String),
}

fn project_target(
    key: &str,
    project: &RollupProject,
    entry: Option<&T3Entry>,
    fold: Option<&Fold>,
) -> Option<ProjectTarget> {
    if let Some(entry) = entry {
        return Some(ProjectTarget::T3(entry.id.clone()));
    }
    let topic = fold.and_then(|fold| {
        fold.projects
            .iter()
            .filter(|folded| folded.project == key)
            .flat_map(|folded| folded.topics.iter())
            .max_by_key(|topic| view::parse_at(&topic.last_at))
            .map(|topic| topic.id.clone())
    });
    topic.map(ProjectTarget::Topic).or_else(|| {
        project
            .folder
            .as_deref()
            .map(|folder| folder.trim().trim_matches('/'))
            .filter(|folder| {
                !folder.is_empty()
                    && Path::new(folder)
                        .components()
                        .all(|part| matches!(part, std::path::Component::Normal(_)))
            })
            .map(|folder| ProjectTarget::Folder(folder.to_owned()))
    })
}

fn open_project_target<H: Host>(
    host: &mut H,
    target: &ProjectTarget,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    match target {
        ProjectTarget::T3(id) => super::super::enter_t3_project(host, id, window, cx),
        ProjectTarget::Topic(topic) => {
            host.navigation_mut().t3.dashboard.topic = Some(topic.clone());
            cx.notify();
        }
        ProjectTarget::Folder(folder) => {
            let index = format!("{folder}/@index.md");
            let has_index = host
                .vault()
                .markdown_entries()
                .any(|entry| entry.path == index);
            if has_index {
                host.open_dashboard_note(&index, window, cx);
            } else {
                host.open_project_files(Some(folder), window, cx);
            }
        }
    }
}

fn project_row<H: Host>(
    key: &str,
    name: String,
    meta: String,
    target: Option<ProjectTarget>,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let palette = okilum_shell_kit::brand::palette(cx);
    let row = item_row::<H>(None, name, Some(meta), cx);
    div()
        .id(SharedString::from(format!("grove-project-{key}")))
        .child(row)
        .when_some(target, |row, target| {
            row.cursor_pointer()
                .hover(|row| row.text_color(palette.link))
                .on_click(cx.listener(move |host: &mut H, _, window, cx| {
                    open_project_target(host, &target, window, cx);
                }))
        })
}

fn projects_card<H: Host>(
    rollup: &Rollup,
    resolved: &BTreeMap<&str, (String, Option<&T3Entry>)>,
    fold: Option<&Fold>,
    cx: &mut Context<H>,
) -> gpui::Div {
    let rows = view::rollup_projects(rollup);
    let palette = okilum_shell_kit::brand::palette(cx);
    let resolve = |key: &str, project: &RollupProject| {
        resolved
            .get(key)
            .cloned()
            .unwrap_or_else(|| (project.display_title(key).to_owned(), None))
    };
    let mut active = Vec::new();
    for (key, project) in rows.active {
        let (name, entry) = resolve(key, project);
        active.push(project_row::<H>(
            key,
            name,
            format!("{} срочно · {} открыто", project.blocking, project.open),
            project_target(key, project, entry, fold),
            cx,
        ));
    }
    let mut idle = Vec::new();
    for (key, project) in rows.idle {
        let (name, entry) = resolve(key, project);
        idle.push(project_row::<H>(
            key,
            name,
            "простой · нет открытых".to_owned(),
            project_target(key, project, entry, fold),
            cx,
        ));
    }
    let idle_count = idle.len();
    card(
        "Проекты",
        format!("{} срочно · {} открыто", rollup.blocking, rollup.open),
        cx,
    )
    .children(active)
    .when(idle_count > 0, |card| {
        card.child(
            div()
                .pt_2()
                .text_size(px(12.))
                .font_semibold()
                .text_color(palette.text_muted)
                .child(format!("Простой · {idle_count}")),
        )
        .children(idle)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use okilum_t3::ServerIdentity;

    fn entry(id: &str, name: &str, peer: Option<&str>, folder: Option<&Path>) -> T3Entry {
        T3Entry {
            id: id.into(),
            peer: peer.map(|label| ServerIdentity {
                environment_id: format!("env-{label}"),
                label: label.into(),
            }),
            group: catalog::Group::Brain,
            vault_folder: folder.map(Path::to_path_buf),
            vault_root: None,
            vault_name: None,
            linked_vault_issue: None,
            workspace_root: None,
            local_workspace: None,
            sort_name: None,
            cadence: None,
            archived: false,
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

    fn project(value: serde_json::Value) -> RollupProject {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn grove3582_same_project_on_two_computers_names_each_computer() {
        let mac = entry("local-ok", "OK Player", None, None);
        let server = entry("linked-ok", "OK Player", Some("server"), None);
        let other = entry("local-k", "Karaoke", None, None);
        let local = ServerIdentity {
            environment_id: "env-local".into(),
            label: "local-manager".into(),
        };
        let names = display_names(&[&mac, &server, &other], Some(&local));
        let os = machine_label(&mac, Some(&local));
        assert!(os.ends_with("· local-manager"), "{os}");
        assert_eq!(names["local-ok"], format!("OK Player ({os})"));
        assert_eq!(names["linked-ok"], "OK Player (server)");
        // A project on one computer keeps its plain name.
        assert_eq!(names["local-k"], "Karaoke");
        assert_ne!(names["local-ok"], names["linked-ok"]);
        assert!(machine_label(&mac, None).ends_with("· этот компьютер"));
    }

    #[test]
    fn grove3582_every_rollup_project_row_has_a_target() {
        let karaoke = project(serde_json::json!({
            "open": 1, "blocking": 0, "title": "Sonereli (Karaoke)", "folder": "state/dev/karaoke"
        }));
        let bound = entry("t3-k", "Karaoke", None, None);
        assert_eq!(
            project_target("karaoke", &karaoke, Some(&bound), None),
            Some(ProjectTarget::T3("t3-k".into()))
        );
        // No T3 entry (no .okilum/project.toml): the vault folder still opens.
        assert_eq!(
            project_target("karaoke", &karaoke, None, None),
            Some(ProjectTarget::Folder("state/dev/karaoke".into()))
        );
        let escaping = project(serde_json::json!({
            "open": 0, "blocking": 0, "folder": "../outside"
        }));
        assert_eq!(project_target("x", &escaping, None, None), None);
    }

    #[test]
    fn grove3991_empty_state_and_details_toggle_defaults_collapsed() {
        assert_eq!(CARD_NEEDS_ME, "Нужно от меня");
        assert_eq!(EMPTY_NEEDS_ME, "От тебя ничего не нужно");
        assert_eq!(CARD_IN_PROGRESS, "В работе");

        let mut dashboard = Dashboard::default();
        assert!(!dashboard
            .expanded_details
            .contains("grove-waiting-homelab/t-1"));
        dashboard.toggle_details("grove-waiting-homelab/t-1");
        assert!(dashboard
            .expanded_details
            .contains("grove-waiting-homelab/t-1"));
        dashboard.toggle_details("grove-waiting-homelab/t-1");
        assert!(!dashboard
            .expanded_details
            .contains("grove-waiting-homelab/t-1"));
    }

    #[test]
    fn grove3991_in_progress_lines_persist_past_session_end() {
        let running = Thread {
            id: "t-live".into(),
            project_id: "p1".into(),
            title: "Build dashboard".into(),
            status: "running".into(),
            ..Default::default()
        };
        let live_spec = work_line_for_thread(&running, false);
        assert_eq!(live_spec.status, "идёт");
        assert_eq!(live_spec.task, "Build dashboard");
        assert!(live_spec.summary.contains("агент"));
        assert!(live_spec.summary.contains("тред"));

        let ended = Thread {
            id: "t-ended".into(),
            project_id: "p1".into(),
            title: "Unclosed task".into(),
            status: "completed".into(),
            settled: false,
            ..Default::default()
        };
        let ended_spec = work_line_for_thread(&ended, true);
        assert_eq!(ended_spec.status, "открыта");
        assert_eq!(ended_spec.task, "Unclosed task");
        assert!(ended_spec.summary.contains("сессия завершена"));

        let overdue_item: Item = serde_json::from_value(serde_json::json!({
            "schema": "control-plane-items/v1",
            "id": "01M90DWJ0000000000000000P1",
            "rev": 1,
            "at": "2026-12-17T10:00:00Z",
            "project": "ok-player",
            "topic": {"id": "ok-player/t-proof", "title": "Release check"},
            "kind": "incident",
            "status": "open",
            "blocking": false,
            "title": "PROOF не выполнен к сроку: pr-merged demo/repo#42",
            "reply": {"kind": "t3_thread", "env": "local", "thread_id": "t-gone"}
        }))
        .unwrap();
        let item_spec = work_line_for_item("Release check", &overdue_item);
        assert_eq!(item_spec.status, "просрочено");
        assert_eq!(item_spec.task, "Release check");
        assert!(item_spec.summary.contains("pr-merged demo/repo#42"));
        assert_eq!(item_thread_id(&overdue_item), Some("t-gone"));
    }
}
