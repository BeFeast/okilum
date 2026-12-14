//! Native Tasks blocks. Rows are a projection; checking or rescheduling a task is an
//! explicit, revision-checked source edit with Undo (#636). Index ownership stays
//! with Reader snapshots.
use super::*;
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::{checkbox::Checkbox, Disableable};
use okilum_core::tasks::Group;
#[cfg(test)]
use okilum_core::tasks::{Query, Task};
use okilum_shell_text::reader_tasks::{
    following_tasks, group_key, group_label, preceding_heading, source_label, task_label,
};
pub(super) use okilum_shell_text::reader_tasks::{from_snapshot, today};
use okilum_shell_text::reader_tasks_ui::{priority_icon, UnsupportedQuery};

/// Truncated labels clip to their line box; inside buttons it collapses to
/// 1.0 em, which cuts descenders (#912). `text_sm` with its Tailwind line.
const TASK_LABEL_LINE: Rems = Rems(1.25);

#[derive(Clone)]
struct TasksBlock {
    query: String,
    offset: usize,
    has_heading: bool,
}

#[derive(Clone)]
struct TasksHeading {
    query: String,
    offset: usize,
}

pub(super) fn plugins(view: TextView, reader: WeakEntity<Reader>) -> TextView {
    let counts_reader = reader.clone();
    view.markdown_block_parser(|node, cx| {
        let source = cx.node_source(node).unwrap_or("");
        if let markdown_ast::Node::Heading(_) = node {
            let position = node.position()?;
            if preceding_heading(&cx.source()[..position.end.offset]) != Some(position.start.offset)
            {
                return None;
            }
            let query = following_tasks(cx.source(), position.end.offset)?;
            return Some(
                MarkdownNode::new(
                    "tasks-heading",
                    TasksHeading {
                        query: query.clone(),
                        offset: position.start.offset + cx.offset(),
                    },
                )
                .markdown_part(format!("heading:{query}"), source.to_owned())
                .text(source.to_owned())
                .markdown(source.to_owned()),
            );
        }
        let markdown_ast::Node::Code(code) = node else {
            return None;
        };
        if matches!(code.lang.as_deref(), Some("dataview" | "dataviewjs")) {
            return Some(
                MarkdownNode::new(
                    "unsupported-dataview",
                    UnsupportedQuery {
                        source: code.value.clone(),
                        offset: node.position().map_or(0, |p| p.start.offset) + cx.offset(),
                    },
                )
                .markdown(source.to_owned()),
            );
        }
        if code.lang.as_deref() != Some("tasks") {
            return None;
        }
        let start = node.position().map_or(0, |p| p.start.offset);
        let has_heading = preceding_heading(&cx.source()[..start]).is_some();
        Some(
            MarkdownNode::new(
                "tasks-query",
                TasksBlock {
                    query: code.value.clone(),
                    offset: start + cx.offset(),
                    has_heading,
                },
            )
            .text(source.to_owned())
            .markdown(source.to_owned()),
        )
    })
    .markdown_block_renderer("tasks-heading", move |node, window, cx| {
        let heading = node.data::<TasksHeading>().unwrap();
        let query = heading.query.clone();
        h_flex()
            .id(("tasks-heading", heading.offset))
            .gap_3()
            .flex_wrap()
            .items_center()
            .child(
                div()
                    .debug_selector(|| "tasks-section-heading".into())
                    .child(node.render_part(
                        &format!("heading:{query}"),
                        |style| style,
                        window,
                        cx,
                    )),
            )
            .child(TaskCounts {
                query,
                reader: counts_reader.clone(),
            })
            .into_any_element()
    })
    .markdown_block_renderer("unsupported-dataview", |node, _, _| {
        let block = node.data::<UnsupportedQuery>().unwrap();
        div()
            .id(("dataview-block", block.offset))
            .child(block.clone())
            .into_any_element()
    })
    .markdown_block_renderer("tasks-query", move |node, _, _cx| {
        let Some(block) = node.data::<TasksBlock>() else {
            return div().into_any_element();
        };
        div()
            .id(("tasks-block", block.offset))
            .child(TasksList {
                query: block.query.clone(),
                offset: block.offset,
                reader: reader.clone(),
                has_heading: block.has_heading,
                layout: Default::default(),
                title: None,
                native: false,
                search: String::new(),
                case_sensitive: false,
            })
            .into_any_element()
    })
}

#[derive(IntoElement)]
struct TaskCounts {
    query: String,
    reader: WeakEntity<Reader>,
}
impl RenderOnce for TaskCounts {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let index = self
            .reader
            .upgrade()
            .and_then(|r| r.read(cx).tasks_index.clone());
        okilum_shell_text::reader_tasks_ui::task_counts(
            index,
            &self.query,
            cfg!(not(test)),
            window,
            cx,
        )
    }
}
#[derive(IntoElement)]
struct TasksList {
    native: bool,
    search: String,
    case_sensitive: bool,
    title: Option<String>,
    layout: okilum_core::typed_view::layout::Defaults,
    has_heading: bool,
    query: String,
    offset: usize,
    reader: WeakEntity<Reader>,
}
impl RenderOnce for TasksList {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Some(reader) = self.reader.upgrade() else {
            return div().into_any_element();
        };
        let Some(index) = reader.read(cx).tasks_index.clone() else {
            let loading = reader.read(cx).incremental_initializing
                || reader
                    .read(cx)
                    .loading
                    .as_ref()
                    .is_some_and(|load| load.active);
            return div()
                .text_sm()
                .debug_selector(move || {
                    if loading {
                        "tasks-indexing"
                    } else {
                        "tasks-unavailable"
                    }
                    .into()
                })
                .child(if loading {
                    "Indexing tasks…"
                } else {
                    "Tasks unavailable: vault indexing did not complete. Reopen the vault to retry."
                })
                .into_any_element();
        };
        let offset = self.offset;
        let now = today();
        let state = okilum_shell_text::reader_tasks_ui::results_state(window, cx, cfg!(not(test)));
        state.update(cx, |s, _| {
            s.refresh_filtered(
                index,
                now,
                &self.query,
                self.layout.grouping,
                &self.search,
                self.case_sensitive,
            )
        });
        let results = state.read(cx);
        let muted = cx.theme().muted_foreground;
        let mut list = match okilum_shell_text::reader_tasks_ui::list_head(
            results,
            self.native,
            self.title.clone(),
            self.has_heading,
            cx,
        ) {
            Ok(list) => list,
            Err(done) => return done,
        };
        let rows = &results.rows;
        let mut visible = Vec::new();
        for row in rows.iter().take(results.shown) {
            let first = row[0];
            visible.push((first, row.len(), false));
            if results
                .expanded
                .contains(&(results.tasks[first].path.clone(), results.tasks[first].line))
            {
                visible.extend(row.iter().skip(1).map(|&ix| (ix, 1, true)));
            }
        }
        let mut previous_group = None;
        for (ix, copies, is_copy) in visible {
            let task = &results.tasks[ix];
            let key = group_key(task, &results.groups);
            let grouped_by_note = results
                .groups
                .iter()
                .any(|g| matches!(g, Group::Filename | Group::Path));

            if !is_copy && !results.groups.is_empty() && previous_group.as_ref() != Some(&key) {
                let label = results
                    .groups
                    .iter()
                    .map(|g| group_label(*g, task))
                    .collect::<Vec<_>>()
                    .join(" · ");
                let target = task.clone();
                let source_reader = self.reader.clone();
                let root = reader.read(cx).vault_root.clone();
                let heading = if grouped_by_note {
                    Button::new(("task-group", ix))
                        .small()
                        .w_full()
                        .px_0()
                        .h_5()
                        .ghost()
                        .text_sm()
                        .text_color(muted)
                        .accessibility_label(label.clone())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .line_height(TASK_LABEL_LINE)
                                .truncate()
                                .debug_selector(move || format!("task-group-label-{offset}-{ix}"))
                                .child(label),
                        )
                        .tooltip(format!("Open {} at line {}", task.path, task.line))
                        .debug_selector(move || format!("task-group-{offset}-{ix}"))
                        .on_click(move |_, window, cx| {
                            let _ = source_reader.update(cx, |this, cx| {
                                if this.vault_root == root {
                                    this.prepare_task_document(&target, window, cx);
                                }
                            });
                        })
                        .into_any_element()
                } else {
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(label)
                        .into_any_element()
                };
                list = list.child(div().pl_6().mt_1().child(heading));
                previous_group = Some(key);
            }
            let target = task.clone();
            let root = reader.read(cx).vault_root.clone();
            let reader = self.reader.clone();
            let text = task_label(task);
            let expansion_state = state.clone();
            let task_key = (task.path.clone(), task.line);
            let expanded = results.expanded.contains(&task_key);
            let overdue = !task.checked && task.due.is_some_and(|d| d < now);
            let due_color = if overdue { cx.theme().danger } else { muted };
            let writable = self.native && (copies == 1 || expanded);
            let displayed_index = results.index.clone();
            let displayed_task = task.clone();
            let action_root = root.clone();
            let date_root = root.clone();
            let preview_root = root.clone();
            let action_reader = self.reader.clone();
            let date_reader = self.reader.clone();
            let date_index = results.index.clone();
            let date_task = task.clone();
            let preview = reader_title_nav::Entry::file(&task.path, Vault::title_of(&task.path));
            list = list.child(
                h_flex()
                    .id(("task-preview", ix))
                    .w_full()
                    .min_h(px(
                        if self.layout.density
                            == okilum_core::typed_view::layout::Density::Comfortable
                        {
                            36.
                        } else {
                            28.
                        },
                    ))
                    .when(is_copy, |row| row.pl_6())
                    .gap_2()
                    .child(
                        Checkbox::new(("task-check", ix))
                            .checked(task.checked)
                            .disabled(!writable)
                            .accessibility_label(text.clone())
                            .tooltip(if self.native && copies > 1 && !expanded {
                                "Expand notes to change one occurrence"
                            } else {
                                "Change task status"
                            })
                            .on_click(move |checked, window, cx| {
                                if !writable {
                                    return;
                                }
                                let _ = action_reader.update(cx, |this, cx| {
                                    if this.vault_root != action_root {
                                        return;
                                    }
                                    this.apply_task_change(
                                        displayed_index.clone(),
                                        displayed_task.clone(),
                                        okilum_core::task_edit::Change::Checked(*checked),
                                        window,
                                        cx,
                                    );
                                });
                            }),
                    )
                    .child(
                        Button::new(("task-title", ix))
                            .small()
                            .ghost()
                            .justify_start()
                            .px_0()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .on_click({
                                let target = target.clone();
                                let root = root.clone();
                                let reader = reader.clone();
                                move |_, window, cx| {
                                    let _ = reader.update(cx, |this, cx| {
                                        if this.vault_root == root {
                                            this.prepare_task_document(&target, window, cx);
                                        }
                                    });
                                }
                            })
                            .debug_selector(move || format!("task-title-{offset}-{ix}"))
                            .accessibility_label(text.clone())
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .line_height(TASK_LABEL_LINE)
                                    .truncate()
                                    .debug_selector(move || format!("task-text-{offset}-{ix}"))
                                    .child(text),
                            ),
                    )
                    .when(self.native, |row| {
                        row.child(
                            Button::new(("task-date", ix))
                                .small()
                                .ghost()
                                .icon(IconName::Calendar)
                                .disabled(!writable)
                                .tooltip("Reschedule task")
                                .debug_selector(move || format!("task-date-{offset}-{ix}"))
                                .dropdown_menu(move |mut menu, window, cx| {
                                    use okilum_core::task_edit::Change;
                                    let tomorrow = today().next_day().unwrap_or(today());
                                    for (label, change) in [
                                        ("Due today", Change::Due(today())),
                                        ("Due tomorrow", Change::Due(tomorrow)),
                                        ("Snooze until tomorrow", Change::Scheduled(tomorrow)),
                                    ] {
                                        let reader = date_reader.clone();
                                        let expected_root = date_root.clone();
                                        let index = date_index.clone();
                                        let task = date_task.clone();
                                        menu = menu.item(PopupMenuItem::new(label).on_click(
                                            move |_, window, cx| {
                                                if !writable {
                                                    return;
                                                }
                                                let _ = reader.update(cx, |this, cx| {
                                                    if this.vault_root != expected_root {
                                                        return;
                                                    }
                                                    this.apply_task_change(
                                                        index.clone(),
                                                        task.clone(),
                                                        change,
                                                        window,
                                                        cx,
                                                    )
                                                });
                                            },
                                        ));
                                    }
                                    let snooze_reader = date_reader.clone();
                                    let snooze_index = date_index.clone();
                                    let snooze_task = date_task.clone();
                                    let date_menu = cx.entity().downgrade();
                                    menu = menu.submenu(
                                        "Snooze until…",
                                        window,
                                        cx,
                                        move |menu, window, cx| {
                                            let action =
                                                snooze_reader.upgrade().and_then(|reader| {
                                                    reader_task_actions::TaskAction::capture(
                                                        reader.read(cx),
                                                        snooze_index.clone(),
                                                        snooze_task.clone(),
                                                    )
                                                });
                                            snooze_calendar(
                                                menu,
                                                action,
                                                snooze_reader.clone(),
                                                date_menu.clone(),
                                                writable,
                                                window,
                                                cx,
                                            )
                                        },
                                    );
                                    let reader = date_reader.clone();
                                    let expected_root = date_root.clone();
                                    let index = date_index.clone();
                                    let task = date_task.clone();
                                    okilum_shell_text::reader_tasks_ui::due_calendar(
                                        menu,
                                        date_task.due.unwrap_or_else(today),
                                        writable,
                                        move |date, window, cx| {
                                            let _ = reader.update(cx, |this, cx| {
                                                if this.vault_root == expected_root {
                                                    this.apply_task_change(
                                                        index.clone(),
                                                        task.clone(),
                                                        Change::Due(date),
                                                        window,
                                                        cx,
                                                    );
                                                }
                                            });
                                        },
                                        window,
                                        cx,
                                    )
                                }),
                        )
                    })
                    .when(task.priority != 3, |row| {
                        row.child(priority_icon(task.priority, muted))
                    })
                    .when(!grouped_by_note || is_copy, |row| {
                        row.child(
                            Button::new(("task-source", ix))
                                .small()
                                .text_sm()
                                .ghost()
                                .max_w(px(240.))
                                .flex_shrink_0()
                                .accessibility_label(source_label(task))
                                .child(
                                    div()
                                        .text_sm()
                                        .line_height(TASK_LABEL_LINE)
                                        .truncate()
                                        .child(source_label(task)),
                                )
                                .text_color(muted)
                                .tooltip(format!("Open {} at line {}", task.path, task.line))
                                .debug_selector(move || format!("task-source-{offset}-{ix}"))
                                .on_click(move |_, window, cx| {
                                    let _ = reader.update(cx, |this, cx| {
                                        if this.vault_root == root {
                                            this.prepare_task_document(&target, window, cx);
                                        }
                                    });
                                }),
                        )
                    })
                    .when(copies > 1, |row| {
                        row.child(
                            Button::new(("task-copies", ix))
                                .small()
                                .text_sm()
                                .ghost()
                                .label(format!(
                                    "{} ×{} notes",
                                    if expanded { "▾" } else { "▸" },
                                    copies
                                ))
                                .tooltip("Show every source of this identical task")
                                .on_click(move |_, _, cx| {
                                    expansion_state.update(cx, |s, cx| {
                                        if !s.expanded.remove(&task_key) {
                                            s.expanded.insert(task_key.clone());
                                        }
                                        cx.notify();
                                    });
                                }),
                        )
                    })
                    .when_some(task.scheduled, |row, scheduled| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .px_2()
                                .py_0p5()
                                .rounded_md()
                                .text_xs()
                                .text_color(muted)
                                .bg(muted.opacity(0.08))
                                .debug_selector(move || format!("task-scheduled-{offset}-{ix}"))
                                .child(format!(
                                    "Snoozed until {}",
                                    scheduled
                                        .format(&time::macros::format_description!(
                                            "[day padding:none] [month repr:short] [year]"
                                        ))
                                        .unwrap_or_default()
                                )),
                        )
                    })
                    .when_some(task.due, |row, due| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .px_2()
                                .py_0p5()
                                .rounded_md()
                                .text_xs()
                                .text_color(due_color)
                                .bg(due_color.opacity(0.10))
                                .child(if due == now {
                                    "Today".to_owned()
                                } else if Some(due) == now.next_day() {
                                    "Tomorrow".to_owned()
                                } else {
                                    due.format(&time::macros::format_description!(
                                        "[day padding:none] [month repr:short] [year]"
                                    ))
                                    .unwrap_or_default()
                                }),
                        )
                    })
                    .map(|row| reader_recent::list_hover(row, &preview_root, preview).segment(ix)),
            );
        }
        if rows.len() > results.shown {
            list = list.child(
                Button::new("tasks-more")
                    .small()
                    .ghost()
                    .label(format!(
                        "Show {} more",
                        (rows.len() - results.shown).min(20)
                    ))
                    .on_click(move |_, _, cx| {
                        state.update(cx, |s, cx| {
                            s.shown += 20;
                            cx.notify();
                        });
                    }),
            );
        }
        list.into_any_element()
    }
}

/// Snooze edits scheduled metadata only; due remains independent.
fn snooze_calendar(
    menu: gpui_component::menu::PopupMenu,
    action: Option<reader_task_actions::TaskAction>,
    reader: WeakEntity<Reader>,
    date_menu: WeakEntity<gpui_component::menu::PopupMenu>,
    writable: bool,
    window: &mut Window,
    cx: &mut Context<gpui_component::menu::PopupMenu>,
) -> gpui_component::menu::PopupMenu {
    let initial = action
        .as_ref()
        .map(|action| action.scheduled_date())
        .unwrap_or_else(today);
    let on_select = move |date: time::Date, window: &mut Window, cx: &mut App| {
        if writable {
            if let Some(action) = &action {
                let _ = reader.update(cx, |reader, cx| {
                    action.apply(
                        reader,
                        okilum_core::task_edit::Change::Scheduled(date),
                        window,
                        cx,
                    )
                });
            } else {
                reader_toast::error(
                    "Task view changed. Reopen its date menu before editing.",
                    window,
                    cx,
                );
            }
        }
    };
    let (menu, _calendar) = okilum_shell_text::reader_tasks_ui::snooze_calendar(
        menu, initial, date_menu, on_select, window, cx,
    );
    #[cfg(all(test, unix))]
    snooze_tests::record_calendar(cx, &_calendar);
    menu
}

#[cfg(all(test, unix))]
#[path = "reader_tasks_snooze_tests.rs"]
mod snooze_tests;

impl Reader {
    /// Let block landing finish, then reveal the exact matching text geometry.
    /// Duplicate/unsupported display text stays at its source-bound list, with
    /// an explicit notice instead of selecting another task's first match.
    pub(super) fn land_task_text(&mut self, text: String, cx: &mut Context<Self>) {
        let ticket = self.pane.navigation_ticket();
        let landing = self.pane.navigation.landing_generation;
        cx.spawn(async move |reader, cx| {
            for _ in 0..100 {
                cx.background_executor().timer(Duration::from_millis(50)).await;
                let done = reader.update(cx, |this, cx| {
                    if !this.pane.holds_navigation(ticket) || this.pane.navigation.landing_generation != landing { return true; }
                    if this.link_notice.is_some() { return true; }
                    if this.pane.navigation.pending_landing.is_some() { return false; }
                    let unique = this.pane.content.update(cx, |state, cx| {
                        state.set_search_query(text.clone(), cx);
                        if state.search_status().1 == 1 { true }
                        else { state.set_search_query("", cx); false }
                    });
                    if !unique {
                        this.link_notice = Some("Opened the task's list. Its text is repeated or cannot be located precisely in the rendered note.".into());
                    }
                    cx.notify();
                    true
                }).unwrap_or(true);
                if done { break; }
            }
        }).detach();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    /// #912: task titles and note headings keep descenders (g p q y j) and
    /// Hebrew inside their own line box; a truncated label clips to it.
    #[gpui::test]
    fn task_labels_fit_descenders(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(
            root.join("Dashboard.md"),
            "# Tasks\n\n```tasks\nnot done\n```\n",
        )
        .unwrap();
        std::fs::write(
            root.join("Weekly yoga plan.md"),
            "- [ ] Jumpy query: buy grapes שלום\n",
        )
        .unwrap();
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("Dashboard.md".into()),
                        index_dir: Some(temp.path().join("cache")),
                        session_directory: Some(temp.path().join("state")),
                        panel_settings_override: Some(temp.path().join("panels.json")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            Root::new(reader, window, cx)
        });
        visual.run_until_parked();
        let font = visual.update(|window, _| window.rem_size()) * 0.875;
        let mut measured = 0;
        for id in ["task-text-9-0", "task-group-label-9-0"] {
            let Some(bounds) = visual.debug_bounds(id) else {
                continue;
            };
            measured += 1;
            assert!(
                bounds.size.height >= font * 1.3,
                "{id}: line box {:?} clips glyphs of a {font:?} font",
                bounds.size.height
            );
        }
        assert_eq!(
            measured, 2,
            "positive control: title and note heading rendered"
        );
    }

    #[gpui::test]
    fn native_queries_refresh_incrementally_and_open_source_without_writes(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let dashboard = "# Tasks\n\n```tasks\nnot done\n```\n\n```tasks\ndone\n```\n\n```tasks\nunknown filter\n```\n\n```dataview\nTABLE file.name\n```\n";
        let task_source =
            "# Work\n\n- [ ] First task 🔼 📅 2026-10-06\n- [ ] \n- [ ] 🔼 📅2026-10-06\n";
        std::fs::write(root.join("Dashboard.md"), dashboard).unwrap();
        std::fs::write(root.join("Work.md"), task_source).unwrap();
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("Dashboard.md".into()),
                        index_dir: Some(temp.path().join("cache")),
                        session_directory: Some(temp.path().join("state")),
                        panel_settings_override: Some(temp.path().join("panels.json")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        let open_source = "task-title-9-0";
        let done_source = "task-title-32-0";
        visual.run_until_parked();
        assert!(
            visual.debug_bounds(open_source).is_some(),
            "positive control: a real query result rendered"
        );
        assert!(visual.debug_bounds("tasks-count-1").is_some());
        assert!(visual.debug_bounds("tasks-count-0").is_none());
        assert!(visual.debug_bounds("tasks-unsupported").is_some());
        let heading = visual.debug_bounds("tasks-section-heading").unwrap();
        let badge = visual.debug_bounds("tasks-count-1").unwrap();
        assert!(badge.origin.x >= heading.origin.x + heading.size.width);
        assert!((badge.center().y - heading.center().y).abs() < px(12.));
        assert!(
            visual.debug_bounds("task-source-9-0").is_none(),
            "grouped source is not repeated"
        );
        assert!(visual.debug_bounds("task-group-9-0").is_some());
        let group_label = visual.debug_bounds("task-group-label-9-0").unwrap();
        let task_title = visual.debug_bounds(open_source).unwrap();
        let priority = visual.debug_bounds("task-priority").unwrap();
        assert!(
            priority.size.height >= group_label.size.height * 0.8,
            "priority is comparable to backlink text"
        );
        assert!(
            (group_label.origin.x - task_title.origin.x).abs() <= px(2.),
            "group label aligns with the task column"
        );
        assert!(
            task_title.origin.y - (group_label.origin.y + group_label.size.height) <= px(8.),
            "group stays close to its tasks"
        );
        let toggle = visual.debug_bounds("dataview-toggle").unwrap();
        assert!(visual.debug_bounds("dataview-source").is_none());
        visual.simulate_click(toggle.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("dataview-source").is_some(),
            "positive control: source expands"
        );
        visual.simulate_click(toggle.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds("dataview-source").is_none());
        let button = visual.debug_bounds(open_source).unwrap();
        visual.simulate_click(button.center(), Modifiers::default());
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(300));
        visual.run_until_parked();
        reader.update(visual, |r, cx| {
            assert_eq!(r.pane.current_rel, "Work.md");
            assert_eq!(r.pane.content.read(cx).search_status().1, 1);
            assert!(r.pane.editing.is_none(), "read-only navigation");
        });
        assert_eq!(
            std::fs::read_to_string(root.join("Work.md")).unwrap(),
            task_source
        );
        reader.update_in(visual, |r, window, cx| {
            r.open_note("Dashboard.md", None, window, cx)
        });
        visual.run_until_parked();
        // A prose edit leaves query rows identical but must publish fresh
        // revision evidence. An action retained from the old render must fail.
        let shown_index = reader.update(visual, |r, _| r.tasks_index.clone().unwrap());
        let shown_rows = shown_index.query(&Query::parse("not done", today()));
        let prose_changed = format!("{task_source}\nNew prose\n");
        std::fs::write(root.join("Work.md"), &prose_changed).unwrap();
        reader.update_in(visual, |r, window, cx| {
            r.start_incremental(
                okilum_core::Changes {
                    changed: ["Work.md".into()].into_iter().collect(),
                    ..Default::default()
                },
                window,
                cx,
            );
        });
        visual.run_until_parked();
        reader.update(visual, |r, _| {
            let fresh_index = r.tasks_index.as_ref().unwrap();
            assert!(!Arc::ptr_eq(&shown_index, fresh_index));
            assert_eq!(
                fresh_index.query(&Query::parse("not done", today())),
                shown_rows
            );
            assert!(shown_index
                .edit_target(&shown_rows[0], &prose_changed)
                .is_err());
            assert!(fresh_index
                .edit_target(&shown_rows[0], &prose_changed)
                .is_ok());
        });
        std::fs::write(
            root.join("Work.md"),
            "# Work\n\n- [x] Finished ✅ 2026-10-06\n",
        )
        .unwrap();
        reader.update_in(visual, |r, window, cx| {
            let changes = okilum_core::Changes {
                changed: ["Work.md".into()].into_iter().collect(),
                ..Default::default()
            };
            r.start_incremental(changes, window, cx);
        });
        visual.run_until_parked();
        reader.update(visual, |r, _| {
            let index = r.tasks_index.as_ref().unwrap();
            assert!(index.query(&Query::parse("not done", today())).is_empty());
            assert_eq!(index.query(&Query::parse("done", today())).len(), 1);
        });
        assert!(
            visual.debug_bounds(done_source).is_some(),
            "completed query now renders its result"
        );
        // Changing only the query must refresh its adjacent badge even though
        // the heading's own Markdown and the projected task index are unchanged.
        std::fs::write(
            root.join("Dashboard.md"),
            dashboard.replace("not done", "done    "),
        )
        .unwrap();
        reader.update_in(visual, |r, window, cx| {
            r.start_incremental(
                okilum_core::Changes {
                    changed: ["Dashboard.md".into()].into_iter().collect(),
                    ..Default::default()
                },
                window,
                cx,
            );
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds(open_source).is_some());
        assert!(
            visual.debug_bounds("tasks-count-0").is_none(),
            "heading badge follows query-only edits"
        );
        let refreshed_badge = visual.debug_bounds("tasks-section-count-1").unwrap();
        let refreshed_heading = visual.debug_bounds("tasks-section-heading").unwrap();
        assert!(
            (refreshed_badge.center().y - refreshed_heading.center().y).abs() < px(12.),
            "query-only edits restore the nonzero badge beside the heading"
        );
        std::fs::write(root.join("Dashboard.md"), dashboard).unwrap();
        reader.update_in(visual, |r, window, cx| {
            r.start_incremental(
                okilum_core::Changes {
                    changed: ["Dashboard.md".into()].into_iter().collect(),
                    ..Default::default()
                },
                window,
                cx,
            );
        });
        visual.run_until_parked();
        std::fs::remove_file(root.join("Work.md")).unwrap();
        reader.update_in(visual, |r, window, cx| {
            r.start_incremental(
                okilum_core::Changes {
                    removed: ["Work.md".into()].into_iter().collect(),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        visual.run_until_parked();
        assert!(
            visual.debug_bounds(done_source).is_none(),
            "removal invalidates visible results"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("Dashboard.md")).unwrap(),
            dashboard
        );
        reader.update(visual, |r, cx| {
            r.tasks_index = None;
            assert!(!r.loading.as_ref().unwrap().active && !r.incremental_initializing);
            r.link_notice =
                Some("The document did not finish rendering at the requested position.".into());
            r.land_task_text("missing".into(), cx);
            cx.notify();
        });
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(300));
        visual.run_until_parked();
        assert!(visual.debug_bounds("tasks-unavailable").is_some());
        assert!(visual.debug_bounds("tasks-indexing").is_none());
        reader.update(visual, |r, _| {
            assert_eq!(
                r.link_notice.as_deref(),
                Some("The document did not finish rendering at the requested position.")
            )
        });
    }
}

pub(super) fn dashboard_section(
    title: Option<String>,
    query: String,
    offset: usize,
    layout: okilum_core::typed_view::layout::Defaults,
    search: String,
    case_sensitive: bool,
    reader: WeakEntity<Reader>,
) -> impl IntoElement {
    div().id(("native-tasks-section", offset)).child(TasksList {
        native: true,
        query,
        offset,
        search,
        case_sensitive,
        layout,
        reader,
        title,
        has_heading: false,
    })
}
