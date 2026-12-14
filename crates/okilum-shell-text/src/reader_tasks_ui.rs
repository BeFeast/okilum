//! Tasks block widgets: the unsupported Dataview notice, the count badge, the
//! priority icon, the per-window results state and the Snooze calendar
//! (epic #3241). The app crate keeps the Reader-bound list and its edits.
#![allow(clippy::type_complexity)]
use crate::prelude::*;
use crate::reader_tasks::{
    count_text, group_key, group_label, query_source_markdown, source_label, task_label, today,
    CalendarDay, Results, CALENDAR_CHECK_INTERVAL,
};
use gpui_component::{
    checkbox::Checkbox,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    Disableable as _,
};
use okilum_core::tasks::{Group, Index as TasksIndex, Task as TaskItem};
use std::rc::Rc;

const TASK_LABEL_LINE: Rems = Rems(1.25);

#[derive(Clone, IntoElement)]
pub struct UnsupportedQuery {
    pub source: String,
    pub offset: usize,
}
impl RenderOnce for UnsupportedQuery {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state("dataview-source", cx, |_, cx| {
            (
                self.source.clone(),
                false,
                cx.new(|cx| TextViewState::markdown(&query_source_markdown(&self.source), cx)),
            )
        });
        if state.read(cx).0 != self.source {
            state.update(cx, |s, cx| {
                s.0 = self.source.clone();
                s.1 = false;
                s.2.update(cx, |view, cx| {
                    view.set_text(&query_source_markdown(&self.source), cx)
                });
            });
        }
        let expanded = state.read(cx).1;
        let source = state.read(cx).2.clone();
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child("Dataview query — not supported yet"),
                    )
                    .child(
                        Button::new("dataview-toggle")
                            .small()
                            .ghost()
                            .label(if expanded {
                                "Hide source"
                            } else {
                                "Show source"
                            })
                            .debug_selector(|| "dataview-toggle".into())
                            .on_click(move |_, _, cx| {
                                state.update(cx, |s, cx| {
                                    s.1 = !s.1;
                                    cx.notify();
                                });
                            }),
                    ),
            )
            .when(expanded, |view| {
                view.child(
                    div()
                        .debug_selector(|| "dataview-source".into())
                        .child(TextView::new(&source)),
                )
            })
    }
}

pub fn count_badge(results: &Results, cx: &App) -> impl IntoElement {
    let count = results.rows.len();
    if count == 0 {
        return div().into_any_element();
    }
    div()
        .text_sm()
        .font_weight(FontWeight::NORMAL)
        .text_color(cx.theme().muted_foreground)
        .px_2()
        .py_0p5()
        .rounded_md()
        .bg(cx.theme().muted_foreground.opacity(0.08))
        .debug_selector(move || format!("tasks-count-{count}"))
        .child(count_text(count, &results.tasks))
        .into_any_element()
}

// SVG strokes fill a predictable secondary-text-sized box; font arrow glyphs
// have much smaller ink bounds than the adjacent backlink text.
pub fn priority_icon(priority: u8, color: Hsla) -> impl IntoElement {
    let down = priority >= 4;
    div()
        .relative()
        .size(rems(1.))
        .flex_shrink_0()
        .text_color(color)
        .debug_selector(|| "task-priority".into())
        .when(matches!(priority, 0 | 5), |el| {
            let chevron = if down {
                IconName::ChevronDown
            } else {
                IconName::ChevronUp
            };
            el.child(
                Icon::new(chevron.clone())
                    .size(rems(0.75))
                    .absolute()
                    .top_0()
                    .left_0(),
            )
            .child(
                Icon::new(chevron)
                    .size(rems(0.75))
                    .absolute()
                    .top(rems(0.25))
                    .left_0(),
            )
        })
        .when(!matches!(priority, 0 | 5), |el| {
            el.child(
                Icon::new(if down {
                    IconName::ArrowDown
                } else {
                    IconName::ArrowUp
                })
                .size(rems(1.)),
            )
        })
}
/// `watch_calendar`: re-render when the calendar day changes (off in app tests).
pub fn results_state(window: &mut Window, cx: &mut App, watch_calendar: bool) -> Entity<Results> {
    let calendar = CalendarDay::now();
    let now = calendar.date;
    window.use_keyed_state("tasks-results", cx, |_, _cx| {
        if watch_calendar {
            _cx.spawn(async move |state, cx| {
                let mut observed = calendar;
                loop {
                    cx.background_executor()
                        .timer(CALENDAR_CHECK_INTERVAL)
                        .await;
                    let changed = observed.update(CalendarDay::now());
                    if state
                        .update(cx, |_, cx| {
                            if changed {
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        Results {
            search: String::new(),
            case_sensitive: false,
            index: Arc::default(),
            today: now,
            query: String::new(),
            tasks: Vec::new(),
            rows: Vec::new(),
            unsupported: Vec::new(),
            groups: vec![Group::Filename],
            explicit_groups: false,
            grouping: Default::default(),
            expanded: Default::default(),
            shown: 20,
        }
    })
}

/// Existing CalendarState selection semantics, bound to one immutable task
/// occurrence. `on_select` receives the chosen day; the root date menu is
/// dismissed afterwards. Returns the calendar so app tests can drive it.
pub fn snooze_calendar(
    menu: PopupMenu,
    initial: time::Date,
    date_menu: WeakEntity<PopupMenu>,
    on_select: impl Fn(time::Date, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> (PopupMenu, Entity<gpui_component::calendar::CalendarState>) {
    use gpui_component::calendar::{Calendar, CalendarEvent, CalendarState, Date};
    let calendar = cx.new(|cx| {
        let mut state = CalendarState::new(window, cx);
        state.set_date(
            chrono::NaiveDate::from_ymd_opt(
                initial.year(),
                initial.month() as u32,
                initial.day() as u32,
            )
            .expect("valid task date"),
            window,
            cx,
        );
        state
    });
    cx.subscribe_in(&calendar, window, move |_, _, event, window, cx| {
        let CalendarEvent::Selected(Date::Single(Some(selected))) = event else {
            return;
        };
        use chrono::Datelike;
        let Ok(date) = time::Date::from_calendar_date(
            selected.year(),
            (selected.month() as u8).try_into().expect("calendar month"),
            selected.day() as u8,
        ) else {
            return;
        };
        on_select(date, window, cx);
        // The dropdown listens to its ROOT menu, not this submenu. Emitting
        // only here leaves the parent popover open over subsequent actions.
        let _ = date_menu.update(cx, |_, cx| cx.emit(gpui::DismissEvent));
    })
    .detach();
    let shown = calendar.clone();
    (
        menu.label("Choose snooze date")
            .item(PopupMenuItem::element(move |_, _| {
                div()
                    .id("task-snooze-calendar")
                    .debug_selector(|| "task-snooze-calendar".into())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(Calendar::new(&shown).border_0())
            })),
        calendar,
    )
}

/// The task date menu's "Choose due date" calendar. A read-only row keeps the
/// menu open and changes nothing.
pub fn due_calendar(
    menu: PopupMenu,
    initial: time::Date,
    writable: bool,
    on_select: impl Fn(time::Date, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    use gpui_component::calendar::{Calendar, CalendarEvent, CalendarState, Date};
    let calendar = cx.new(|cx| {
        let mut state = CalendarState::new(window, cx);
        let date = chrono::NaiveDate::from_ymd_opt(
            initial.year(),
            initial.month() as u32,
            initial.day() as u32,
        )
        .expect("valid task date");
        state.set_date(date, window, cx);
        state
    });
    cx.subscribe_in(&calendar, window, move |_, _, event, window, cx| {
        let CalendarEvent::Selected(Date::Single(Some(date))) = event else {
            return;
        };
        use chrono::Datelike;
        let Ok(date) = time::Date::from_calendar_date(
            date.year(),
            (date.month() as u8).try_into().expect("calendar month"),
            date.day() as u8,
        ) else {
            return;
        };
        if !writable {
            return;
        }
        on_select(date, window, cx);
        cx.emit(gpui::DismissEvent);
    })
    .detach();
    menu.separator()
        .label("Choose due date")
        .item(PopupMenuItem::element(move |_, _| {
            div()
                .id("task-due-calendar")
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(Calendar::new(&calendar).border_0())
        }))
}

/// A heading's task count; nothing while the index is not published, the
/// query is unsupported, or nothing matches.
pub fn task_counts(
    index: Option<Arc<okilum_core::tasks::Index>>,
    query: &str,
    watch_calendar: bool,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let Some(index) = index else {
        return div().into_any_element();
    };
    let state = results_state(window, cx, watch_calendar);
    state.update(cx, |s, _| {
        s.refresh(index, crate::reader_tasks::today(), query)
    });
    let results = state.read(cx);
    if !results.unsupported.is_empty() || results.rows.is_empty() {
        return div().into_any_element();
    }
    let count = results.rows.len();
    div()
        .debug_selector(move || format!("tasks-section-count-{count}"))
        .child(count_badge(results, cx))
        .into_any_element()
}

/// The start of a Tasks list: `Err` is the whole block when the query is
/// unsupported or matches nothing; `Ok` is the list with its title row unless
/// a note heading already names it.
pub fn list_head(
    results: &Results,
    native: bool,
    title: Option<String>,
    has_heading: bool,
    cx: &App,
) -> Result<Div, AnyElement> {
    let muted = cx.theme().muted_foreground;
    let mut list = v_flex().gap_0().py_1().w_full();
    if !results.unsupported.is_empty() {
        for line in &results.unsupported {
            list = list.child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .debug_selector(|| "tasks-unsupported".into())
                    .child(format!("Unsupported: {line}")),
            );
        }
        return Err(list.into_any_element());
    }
    if results.rows.is_empty() {
        return Err(div()
            .when(native, |empty| {
                empty
                    .text_sm()
                    .text_color(muted)
                    .debug_selector(|| "tasks-empty".into())
                    .child(title.clone().unwrap_or_else(|| "Tasks".into()))
                    .child(": No tasks match this section.")
            })
            .into_any_element());
    }
    if !has_heading {
        list = list.child(
            h_flex()
                .gap_2()
                .text_sm()
                .text_color(muted)
                .child(
                    div()
                        .when(title.is_some(), |title| {
                            title
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().foreground)
                        })
                        .child(title.clone().unwrap_or_else(|| "Tasks".into())),
                )
                .child(count_badge(results, cx)),
        );
    }
    Ok(list)
}

pub type TaskOpenCallback = Rc<dyn Fn(TaskItem, &mut Window, &mut App)>;
pub type TaskChangeCallback =
    Rc<dyn Fn(Arc<TasksIndex>, TaskItem, okilum_core::task_edit::Change, &mut Window, &mut App)>;
pub type TaskSnoozeSubmenuCallback = Rc<
    dyn Fn(
        PopupMenu,
        Arc<TasksIndex>,
        TaskItem,
        WeakEntity<PopupMenu>,
        bool,
        &mut Window,
        &mut Context<PopupMenu>,
    ) -> PopupMenu,
>;
pub type TaskRowDecorator = Rc<dyn Fn(Stateful<Div>, &TaskItem, usize) -> AnyElement>;

pub struct TasksListProps {
    pub index: Option<Arc<TasksIndex>>,
    pub loading: bool,
    pub native: bool,
    pub search: String,
    pub case_sensitive: bool,
    pub title: Option<String>,
    pub layout: okilum_core::typed_view::layout::Defaults,
    pub has_heading: bool,
    pub query: String,
    pub offset: usize,
    pub watch_calendar: bool,
    pub on_open: TaskOpenCallback,
    pub on_change: TaskChangeCallback,
    pub snooze_submenu: TaskSnoozeSubmenuCallback,
    pub decorate_row: TaskRowDecorator,
}

pub fn render_tasks_list(props: TasksListProps, window: &mut Window, cx: &mut App) -> AnyElement {
    let Some(index) = props.index else {
        let loading = props.loading;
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
    let offset = props.offset;
    let now = today();
    let state = results_state(window, cx, props.watch_calendar);
    state.update(cx, |s, _| {
        s.refresh_filtered(
            index,
            now,
            &props.query,
            props.layout.grouping,
            &props.search,
            props.case_sensitive,
        )
    });
    let results = state.read(cx);
    let muted = cx.theme().muted_foreground;
    let mut list = match list_head(
        results,
        props.native,
        props.title.clone(),
        props.has_heading,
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
            let on_open = props.on_open.clone();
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
                    .on_click(move |_, window, cx| on_open(target.clone(), window, cx))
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
        let text = task_label(task);
        let expansion_state = state.clone();
        let task_key = (task.path.clone(), task.line);
        let expanded = results.expanded.contains(&task_key);
        let overdue = !task.checked && task.due.is_some_and(|d| d < now);
        let due_color = if overdue { cx.theme().danger } else { muted };
        let writable = props.native && (copies == 1 || expanded);
        let displayed_index = results.index.clone();
        let displayed_task = task.clone();
        let on_change = props.on_change.clone();
        let on_change_date = props.on_change.clone();
        let snooze_submenu = props.snooze_submenu.clone();
        let on_open_title = props.on_open.clone();
        let on_open_source = props.on_open.clone();
        let date_index = results.index.clone();
        let date_task = task.clone();
        let row = h_flex()
            .id(("task-preview", ix))
            .w_full()
            .min_h(px(
                if props.layout.density == okilum_core::typed_view::layout::Density::Comfortable {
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
                    .tooltip(if props.native && copies > 1 && !expanded {
                        "Expand notes to change one occurrence"
                    } else {
                        "Change task status"
                    })
                    .on_click(move |checked, window, cx| {
                        if !writable {
                            return;
                        }
                        on_change(
                            displayed_index.clone(),
                            displayed_task.clone(),
                            okilum_core::task_edit::Change::Checked(*checked),
                            window,
                            cx,
                        );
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
                        move |_, window, cx| on_open_title(target.clone(), window, cx)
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
            .when(props.native, |row| {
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
                                let on_change = on_change_date.clone();
                                let index = date_index.clone();
                                let task = date_task.clone();
                                menu = menu.item(PopupMenuItem::new(label).on_click(
                                    move |_, window, cx| {
                                        if !writable {
                                            return;
                                        }
                                        on_change(index.clone(), task.clone(), change, window, cx);
                                    },
                                ));
                            }
                            let snooze_submenu = snooze_submenu.clone();
                            let snooze_index = date_index.clone();
                            let snooze_task = date_task.clone();
                            let date_menu = cx.entity().downgrade();
                            menu = menu.submenu(
                                "Snooze until…",
                                window,
                                cx,
                                move |menu, window, cx| {
                                    snooze_submenu(
                                        menu,
                                        snooze_index.clone(),
                                        snooze_task.clone(),
                                        date_menu.clone(),
                                        writable,
                                        window,
                                        cx,
                                    )
                                },
                            );
                            let on_change = on_change_date.clone();
                            let index = date_index.clone();
                            let task = date_task.clone();
                            due_calendar(
                                menu,
                                date_task.due.unwrap_or_else(today),
                                writable,
                                move |date, window, cx| {
                                    on_change(
                                        index.clone(),
                                        task.clone(),
                                        Change::Due(date),
                                        window,
                                        cx,
                                    );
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
                        .on_click(move |_, window, cx| on_open_source(target.clone(), window, cx)),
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
            });
        list = list.child((props.decorate_row)(row, task, ix));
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
