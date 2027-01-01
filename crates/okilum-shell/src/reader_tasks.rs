//! Native Tasks blocks. Rows are a projection; checking or rescheduling a task is an
//! explicit, revision-checked source edit with Undo (#636). Index ownership stays
//! with Reader snapshots.
use super::*;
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
        let landing = self.pane.navigation.landing.generation();
        cx.spawn(async move |reader, cx| {
            for _ in 0..100 {
                cx.background_executor().timer(Duration::from_millis(50)).await;
                let done = reader.update(cx, |this, cx| {
                    if !this.pane.holds_navigation(ticket) || this.pane.navigation.landing.generation() != landing { return true; }
                    if this.link_notice.is_some() { return true; }
                    if this.pane.navigation.landing.position().is_some() { return false; }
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
