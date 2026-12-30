//! The non-modal "Missed reminders" banner (#724, epic #3241). The app crate
//! decides when it shows and what Show and Dismiss do.
use crate::prelude::*;
use gpui_component::notification::Notification;
use okilum_core::reminder_schedule::Reminder;

/// Opens the reminders view in the owning window.
pub type ShowReminders = Rc<dyn Fn(&mut Window, &mut App)>;

/// `overdue` is sorted by due date and not empty.
pub fn missed_banner(
    overdue: &[Reminder],
    on_show: ShowReminders,
    on_dismiss: Rc<dyn Fn(&mut App)>,
    cx: &App,
) -> AnyElement {
    let count = overdue.len();
    let first = &overdue[0];
    let summary = if count == 1 {
        format!("Missed reminders (1): {} ({})", first.text, first.due)
    } else {
        format!(
            "Missed reminders ({count}): {} ({}) and {} more",
            first.text,
            first.due,
            count - 1
        )
    };
    h_flex()
        .debug_selector(|| "missed-reminders-banner".into())
        .px_4()
        .py_1p5()
        .gap_2()
        .items_center()
        .border_b_1()
        .border_color(brand::palette(cx).border_subtle)
        .bg(cx.theme().secondary)
        .text_sm()
        .text_color(cx.theme().foreground)
        .child(div().flex_1().min_w_0().child(summary))
        .child(
            Button::new("missed-reminders-banner-show")
                .debug_selector(|| "missed-reminders-banner-show".into())
                .small()
                .label("Show")
                .on_click(move |_, window, cx| on_show(window, cx)),
        )
        .child(
            Button::new("missed-reminders-banner-dismiss")
                .debug_selector(|| "missed-reminders-banner-dismiss".into())
                .ghost()
                .xsmall()
                .icon(IconName::Close)
                .tooltip("Dismiss")
                .on_click(move |_, _, cx| on_dismiss(cx)),
        )
        .into_any_element()
}

/// The in-app toast for reminders that were missed, for when the system
/// notification is denied or went by unseen.
pub fn missed_toast(missed: usize, on_show: ShowReminders) -> Notification {
    let message = if missed == 1 {
        "1 missed reminder".to_owned()
    } else {
        format!("{missed} missed reminders")
    };
    Notification::new().message(message).action(move |_, _, _| {
        let on_show = on_show.clone();
        Button::new("missed-reminders-show")
            .debug_selector(|| "missed-reminders-show".into())
            .ghost()
            .small()
            .label("Show")
            .on_click(move |_, window, cx| on_show(window, cx))
    })
}
