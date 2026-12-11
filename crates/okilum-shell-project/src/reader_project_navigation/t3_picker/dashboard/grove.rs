//! The vault-root dashboard joins the active T3 snapshots with the item fold.
//! Projects counts and priority come exclusively from the overseer's rollup.
use super::*;
use okilum_core::control_plane::{Rollup, RollupOutcome};

#[derive(Default)]
struct Group {
    waiting: Vec<AnyElement>,
    running: Vec<AnyElement>,
    done: Vec<AnyElement>,
    oldest_blocker: Option<chrono::DateTime<chrono::FixedOffset>>,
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

pub(super) fn cards<H: Host>(
    host: &H,
    root_entry: &T3Entry,
    cx: &mut Context<H>,
) -> Vec<gpui::Div> {
    let directory = &host.navigation().t3;
    let blocks = &directory.dashboard.vault_blocks;
    let now = chrono::Local::now();
    let fold = topic::fold(host);
    let rollup = directory.dashboard.rollup.as_ref();
    let mut entries: Vec<_> = directory.all_entries().collect();
    // Prefer the local T3 entry when the same project is linked twice.
    entries.sort_by_key(|entry| entry.peer.is_some());
    let mut by_slug = BTreeMap::new();
    let mut by_id = BTreeMap::new();
    for entry in entries {
        let slug = folder_slug(entry, host.vault_root())
            .unwrap_or_else(|| title_slug(&entry.project.name));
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
    let group_key = |slug: &str| {
        by_slug.get(slug).map_or_else(
            || (slug.to_owned(), String::new()),
            |entry| (entry.project.name.clone(), entry.id.clone()),
        )
    };
    let mut groups: BTreeMap<_, Group> = BTreeMap::new();
    let mut urgent = 0;
    if let Some(fold) = fold {
        for row in view::waiting_topics(fold) {
            let group = groups
                .entry(group_key(&row.latest.item.project))
                .or_default();
            if row.blocking > 0 {
                urgent += 1;
                let first_blocking = row
                    .topic
                    .items
                    .iter()
                    .find(|item| item.item.blocking && view::is_waiting(item))
                    .and_then(|item| view::parse_at(&item.item.at));
                group.oldest_blocker = group.oldest_blocker.into_iter().chain(first_blocking).min();
            }
            group.waiting.push(
                topic::topic_row::<H>(
                    format!("grove-waiting-{}", row.topic.id),
                    if row.blocking > 0 {
                        pill("срочно", Tone::Danger, cx)
                    } else {
                        pill("ждёт", Tone::Warning, cx)
                    },
                    view::topic_title(row.topic).to_owned(),
                    row.latest.item.title.clone(),
                    &row.topic.id,
                    cx,
                )
                .into_any_element(),
            );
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
            .entry((entry.project.name.clone(), entry.id.clone()))
            .or_default();
        let other = (!is_root).then(|| entry.id.clone());
        group
            .waiting
            .extend(buckets.waiting.into_iter().map(|thread| {
                if is_root {
                    replies::waiting_row(host, entry, thread, now, cx).into_any_element()
                } else {
                    thread_row::<H>(thread, RowKind::Waiting, now, other.clone(), cx)
                        .into_any_element()
                }
            }));
        group
            .waiting
            .extend(buckets.failed.into_iter().map(|thread| {
                thread_row::<H>(thread, RowKind::Failed, now, other.clone(), cx).into_any_element()
            }));
        group
            .running
            .extend(buckets.running.into_iter().map(|(thread, child)| {
                thread_row::<H>(
                    thread,
                    RowKind::Running {
                        child,
                        children: None,
                    },
                    now,
                    other.clone(),
                    cx,
                )
                .into_any_element()
            }));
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
    let projects = match rollup {
        Some(RollupOutcome::Ready { rollup }) => projects_card::<H>(rollup, &by_slug, cx),
        Some(RollupOutcome::Invalid { error }) => {
            card("Проекты", "", cx).child(format!("Не удалось прочитать сводку: {error}"))
        }
        Some(RollupOutcome::Absent) if fold.is_none() => {
            recent_notes_card(host, root_entry, now, cx)
        }
        Some(RollupOutcome::Absent) => card("Проекты", "", cx).child("Сводка ещё не появилась."),
        None => card("Проекты", "", cx).child("Загрузка сводки…"),
    };
    vec![
        activity_card::<H>(
            "Ждёт тебя",
            if to_answer == 0 {
                String::new()
            } else {
                format!("{urgent} срочно · {to_answer} к ответу")
            },
            waiting,
            "Нет открытых вопросов.",
            cx,
        ),
        activity_card::<H>(
            "Работают сейчас",
            String::new(),
            running,
            "Нет активных задач.",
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

fn projects_card<H: Host>(
    rollup: &Rollup,
    entries: &BTreeMap<String, &T3Entry>,
    cx: &mut Context<H>,
) -> gpui::Div {
    let (rows, quiet) = view::rollup_projects(rollup);
    let palette = okilum_shell_kit::brand::palette(cx);
    card(
        "Проекты",
        format!("{} срочно · {} открыто", rollup.blocking, rollup.open),
        cx,
    )
    .children(rows.into_iter().map(|(slug, project)| {
        let entry = entries.get(slug).copied();
        let row = item_row::<H>(
            None,
            entry.map_or_else(|| slug.to_owned(), |entry| entry.project.name.clone()),
            Some(format!(
                "{} срочно · {} открыто",
                project.blocking, project.open
            )),
            cx,
        );
        div()
            .id(SharedString::from(format!("grove-project-{slug}")))
            .child(row)
            .when_some(entry, |row, entry| {
                let id = entry.id.clone();
                row.cursor_pointer()
                    .hover(|row| row.text_color(palette.link))
                    .on_click(cx.listener(move |host: &mut H, _, window, cx| {
                        super::super::enter_t3_project(host, &id, window, cx);
                    }))
            })
    }))
    .when(quiet > 0, |card| {
        card.child(
            div()
                .text_sm()
                .text_color(palette.text_muted)
                .child(format!("{quiet} проектов без новостей")),
        )
    })
}
