//! Tasks block widgets: the unsupported Dataview notice, the count badge, the
//! priority icon, the per-window results state and the Snooze calendar
//! (epic #3241). The app crate keeps the Reader-bound list and its edits.
use crate::prelude::*;
use crate::reader_tasks::{
    count_text, query_source_markdown, CalendarDay, Results, CALENDAR_CHECK_INTERVAL,
};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use okilum_core::tasks::Group;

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
