//! Settings → Vault rows for reminders (#724, epic #3241). The app crate
//! supplies the preference changes as callbacks.
use crate::prelude::*;
use crate::reader_reminder_settings::{step, time_label, Preferences};
use okilum_shell_kit::settings_row::setting_row;

pub type ReminderAction = Rc<dyn Fn(&mut App)>;

pub struct ReminderControlsProps {
    pub preferences: Preferences,
    /// App state storage is available, so changes can be saved.
    pub storage: bool,
    /// The reminders note is not a file in the vault.
    pub missing: bool,
    pub error: Option<String>,
    pub on_earlier: ReminderAction,
    pub on_later: ReminderAction,
    pub on_choose_note: ReminderAction,
}

pub fn controls(props: ReminderControlsProps, cx: &App) -> AnyElement {
    let ReminderControlsProps {
        preferences,
        storage,
        missing,
        error,
        on_earlier: earlier,
        on_later: later,
        on_choose_note: chooser,
    } = props;
    let name = Path::new(&preferences.note)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let at = preferences.notify_at;
    v_flex()
        .gap_2()
        .child(setting_row(
            "Reminder time",
            "Date-only reminders notify then, never between 21:00 and 09:00.",
            h_flex()
                .gap_2()
                .child(
                    Button::new("reminder-earlier")
                        .debug_selector(|| "reminder-earlier".into())
                        .ghost()
                        .icon(IconName::Minus)
                        .accessibility_label("Earlier")
                        .tooltip("Earlier")
                        .disabled(!storage || at == step(at, -1))
                        .on_click(move |_, _, cx| {
                            earlier(cx)
                        }),
                )
                .child(
                    div()
                        .debug_selector(|| "reminder-time".into())
                        .w(px(48.))
                        .text_center()
                        .child(time_label(at)),
                )
                .child(
                    Button::new("reminder-later")
                        .debug_selector(|| "reminder-later".into())
                        .ghost()
                        .icon(IconName::Plus)
                        .accessibility_label("Later")
                        .tooltip("Later")
                        .disabled(!storage || at == step(at, 1))
                        .on_click(move |_, _, cx| {
                            later(cx)
                        }),
                ),
            cx,
        ))
        .child(setting_row(
            "Reminders note",
            "Where “Remind me on…” adds tasks.",
            h_flex()
                .gap_2()
                .child(
                    div()
                        .max_w(px(160.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_sm()
                        .text_color(brand::palette(cx).text_muted)
                        .child(name),
                )
                .child(
                    Button::new("reminder-note")
                        .debug_selector(|| "reminder-note".into())
                        .ghost()
                        .icon(IconName::FolderOpen)
                        .accessibility_label("Change reminders note")
                        .tooltip("Change reminders note")
                        .disabled(!storage)
                        .on_click(move |_, _, cx| {
                            chooser(cx)
                        }),
                ),
            cx,
        ))
        .when(missing, |view| {
            view.child(
                div()
                    .debug_selector(|| "reminder-note-missing".into())
                    .text_sm()
                    .text_color(brand::palette(cx).text_muted)
                    .child(format!(
                        "{} is not in this vault. \u{201c}Remind me on\u{2026}\u{201d} will create it there.",
                        preferences.note
                    )),
            )
        })
        .children(error.as_ref().map(|error| {
            div()
                .text_sm()
                .text_color(brand::palette(cx).danger)
                .child(error.clone())
        }))
        .into_any_element()
}
