//! Native Tasks blocks. Rows are a projection; checking or rescheduling a task is an
//! explicit, revision-checked source edit with Undo (#636). Index ownership stays
//! with Reader snapshots.
use super::*;
#[cfg(test)]
use okilum_core::tasks::Query;
use okilum_shell_text::reader_tasks::{following_tasks, preceding_heading};
pub(super) use okilum_shell_text::reader_tasks::{from_snapshot, today};
use okilum_shell_text::reader_tasks_ui::UnsupportedQuery;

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
            cfg!(not(any(test, feature = "reader-test-support"))),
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
        let state = reader.read(cx);
        let index = state.tasks_index.clone();
        let loading = state.incremental_initializing
            || state.loading.as_ref().is_some_and(|load| load.active);
        let root = state.vault_root.clone();
        let open_root = root.clone();
        let open_reader = self.reader.clone();
        let change_root = root.clone();
        let change_reader = self.reader.clone();
        let snooze_reader = self.reader.clone();
        let preview_root = root;
        okilum_shell_text::reader_tasks_ui::render_tasks_list(
            okilum_shell_text::reader_tasks_ui::TasksListProps {
                index,
                loading,
                native: self.native,
                search: self.search,
                case_sensitive: self.case_sensitive,
                title: self.title,
                layout: self.layout,
                has_heading: self.has_heading,
                query: self.query,
                offset: self.offset,
                watch_calendar: cfg!(not(any(test, feature = "reader-test-support"))),
                on_open: std::rc::Rc::new(move |target, window, cx| {
                    let _ = open_reader.update(cx, |this, cx| {
                        if this.vault_root == open_root {
                            this.prepare_task_document(&target, window, cx);
                        }
                    });
                }),
                on_change: std::rc::Rc::new(move |index, task, change, window, cx| {
                    let _ = change_reader.update(cx, |this, cx| {
                        if this.vault_root == change_root {
                            this.apply_task_change(index, task, change, window, cx);
                        }
                    });
                }),
                snooze_submenu: std::rc::Rc::new(
                    move |menu, index, task, date_menu, writable, window, cx| {
                        let action = snooze_reader.upgrade().and_then(|reader| {
                            reader_task_actions::TaskAction::capture(reader.read(cx), index, task)
                        });
                        snooze_calendar(
                            menu,
                            action,
                            snooze_reader.clone(),
                            date_menu,
                            writable,
                            window,
                            cx,
                        )
                    },
                ),
                decorate_row: std::rc::Rc::new(move |row, task, ix| {
                    let preview =
                        reader_title_nav::Entry::file(&task.path, Vault::title_of(&task.path));
                    reader_recent::list_hover(row, &preview_root, preview)
                        .segment(ix)
                        .into_any_element()
                }),
            },
            window,
            cx,
        )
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
    #[cfg(all(feature = "reader-test-support", not(test), unix))]
    fixture::record_calendar(cx, &_calendar);
    menu
}

/// Entry points for the Snooze calendar integration harness (#3983, epic #3241).
#[cfg(all(feature = "reader-test-support", not(test), unix))]
pub mod fixture;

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
