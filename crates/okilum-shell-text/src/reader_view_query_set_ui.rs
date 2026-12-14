//! Declarative-view `set` controls (`status`, `owner`, `due`) on note rows
//! (epic #3241). The app crate supplies the revision-bound write as `apply`.
use crate::prelude::*;
use crate::reader_view_query_set::{SetAction, SetField};
use gpui_component::{
    calendar::{Calendar, CalendarEvent, CalendarState, Date as CalendarDate},
    menu::{DropdownMenu as _, PopupMenuItem},
    popover::{Popover, PopoverState},
};

/// Writes `value` into the row's `field`; the app checks the vault and revision.
pub type ApplySet = Rc<dyn Fn(SetField, String, &mut Window, &mut App)>;

pub fn render_control(
    action: &SetAction,
    nonce: &str,
    block_ix: usize,
    row_ix: usize,
    apply: ApplySet,
) -> AnyElement {
    match action.field {
        SetField::Status => render_status(action, nonce, block_ix, row_ix, apply),
        SetField::Due => render_due(action, nonce, block_ix, row_ix, apply),
        SetField::Owner => render_owner(action, nonce, block_ix, row_ix, apply),
    }
}

fn render_status(
    action: &SetAction,
    nonce: &str,
    block_ix: usize,
    row_ix: usize,
    apply: ApplySet,
) -> AnyElement {
    let label = action
        .current
        .clone()
        .unwrap_or_else(|| "Set status".to_owned());
    let options = action.options.clone();
    let current = action.current.clone();

    Button::new(SharedString::from(format!(
        "view-set-status-{nonce}-{block_ix}-{row_ix}"
    )))
    .small()
    .ghost()
    .flex_shrink_0()
    .label(label)
    .tooltip("Set status")
    .debug_selector(move || format!("view-action-set-status-{block_ix}-{row_ix}"))
    .dropdown_menu(move |mut menu, _, _| {
        for option in &options {
            let opt = option.clone();
            let opt_selector = opt.clone();
            let opt_label = opt.clone();
            let is_current = current.as_deref() == Some(opt.as_str());
            let apply = apply.clone();
            menu = menu.item(
                PopupMenuItem::element(move |_, _| {
                    let opt_selector = opt_selector.clone();
                    div()
                        .debug_selector(move || {
                            format!("view-action-set-status-opt-{block_ix}-{row_ix}-{opt_selector}")
                        })
                        .child(opt_label.clone())
                })
                .checked(is_current)
                .on_click(move |_, window, cx| {
                    apply(SetField::Status, opt.clone(), window, cx);
                }),
            );
        }
        menu
    })
    .into_any_element()
}

fn render_due(
    action: &SetAction,
    nonce: &str,
    block_ix: usize,
    row_ix: usize,
    apply: ApplySet,
) -> AnyElement {
    let label = action
        .current
        .clone()
        .unwrap_or_else(|| "Set due".to_owned());
    let initial_date = action.current.as_deref().and_then(parse_iso_date);
    let schema = Arc::clone(&action.schema);

    Button::new(SharedString::from(format!(
        "view-set-due-{nonce}-{block_ix}-{row_ix}"
    )))
    .small()
    .ghost()
    .flex_shrink_0()
    .icon(IconName::Calendar)
    .label(label)
    .tooltip("Set due date")
    .debug_selector(move || format!("view-action-set-due-{block_ix}-{row_ix}"))
    .dropdown_menu(move |mut menu, window, cx| {
        let today = schema.today_now();
        let tomorrow = today.next_day().unwrap_or(today);
        for (item_label, date, tag) in [
            ("Due today", today, "today"),
            ("Due tomorrow", tomorrow, "tomorrow"),
        ] {
            let formatted = format_iso_date(date);
            let apply = apply.clone();
            menu = menu.item(
                PopupMenuItem::element(move |_, _| {
                    div()
                        .debug_selector(move || {
                            format!("view-action-set-due-opt-{block_ix}-{row_ix}-{tag}")
                        })
                        .child(item_label)
                })
                .on_click(move |_, window, cx| {
                    apply(SetField::Due, formatted.clone(), window, cx);
                }),
            );
        }

        let calendar = cx.new(|cx| {
            let mut state = CalendarState::new(window, cx);
            let seed = initial_date.unwrap_or(today);
            if let Some(date) = chrono::NaiveDate::from_ymd_opt(
                seed.year(),
                u8::from(seed.month()) as u32,
                seed.day() as u32,
            ) {
                state.set_date(date, window, cx);
            }
            state
        });
        let cal_apply = apply.clone();
        cx.subscribe_in(&calendar, window, move |_, _, event, window, cx| {
            let CalendarEvent::Selected(CalendarDate::Single(Some(date))) = event else {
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
            let formatted = format_iso_date(date);
            cal_apply(SetField::Due, formatted.clone(), window, cx);
            cx.emit(gpui::DismissEvent);
        })
        .detach();

        menu.separator()
            .label("Choose due date")
            .item(PopupMenuItem::element(move |_, _| {
                div()
                    .id(SharedString::from(format!(
                        "view-set-due-calendar-{block_ix}-{row_ix}"
                    )))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(Calendar::new(&calendar).border_0())
            }))
    })
    .into_any_element()
}

struct OwnerEditorState {
    input: Entity<InputState>,
    _enter: gpui::Subscription,
}

fn render_owner(
    action: &SetAction,
    nonce: &str,
    block_ix: usize,
    row_ix: usize,
    apply: ApplySet,
) -> AnyElement {
    let label = action
        .current
        .clone()
        .unwrap_or_else(|| "Set owner".to_owned());
    let current = action.current.clone().unwrap_or_default();
    let state_key = SharedString::from(format!("view-set-owner-state-{nonce}-{block_ix}-{row_ix}"));

    Popover::new(SharedString::from(format!(
        "view-set-owner-popover-{nonce}-{block_ix}-{row_ix}"
    )))
    .trigger(
        Button::new(SharedString::from(format!(
            "view-set-owner-{nonce}-{block_ix}-{row_ix}"
        )))
        .small()
        .ghost()
        .flex_shrink_0()
        .label(label)
        .tooltip("Set owner")
        .debug_selector(move || format!("view-action-set-owner-{block_ix}-{row_ix}")),
    )
    .content(move |_popover_state: &mut PopoverState, window, cx| {
        let popover = cx.entity().downgrade();
        let initial = current.clone();
        let enter_apply = apply.clone();
        let enter_popover = popover.clone();
        let editor_state = window.use_keyed_state(state_key.clone(), cx, |window, cx| {
            let input = cx.new(|cx| {
                let mut state = InputState::new(window, cx).placeholder("owner-slug");
                if !initial.is_empty() {
                    state.set_value(initial.clone(), window, cx);
                }
                state
            });
            let _enter = cx.subscribe_in(&input, window, move |_, input, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let value = input.read(cx).value().trim().to_owned();
                    enter_apply(SetField::Owner, value.clone(), window, cx);
                    let _ = enter_popover.update(cx, |state, cx| state.dismiss(window, cx));
                }
            });
            OwnerEditorState { input, _enter }
        });
        let input = editor_state.read(cx).input.clone();
        let submit_input = input.clone();
        let submit_apply = apply.clone();
        h_flex()
            .w(px(240.))
            .p_2()
            .gap_2()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(move || {
                        format!("view-action-set-owner-input-{block_ix}-{row_ix}")
                    })
                    .child(Input::new(&input).small()),
            )
            .child(
                Button::new(SharedString::from(format!(
                    "view-set-owner-apply-{block_ix}-{row_ix}"
                )))
                .small()
                .primary()
                .label("Set")
                .debug_selector(move || format!("view-action-set-owner-apply-{block_ix}-{row_ix}"))
                .on_click(move |_, window, cx| {
                    let value = submit_input.read(cx).value().trim().to_owned();
                    submit_apply(SetField::Owner, value.clone(), window, cx);
                    let _ = popover.update(cx, |state, cx| state.dismiss(window, cx));
                }),
            )
    })
    .into_any_element()
}

pub fn parse_iso_date(text: &str) -> Option<time::Date> {
    if text.len() != 10 {
        return None;
    }
    time::Date::parse(
        text,
        &time::macros::format_description!("[year]-[month]-[day]"),
    )
    .ok()
}

pub fn format_iso_date(date: time::Date) -> String {
    format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    )
}
