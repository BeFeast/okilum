//! Per-vault reminder preferences (#724): pure storage, validation, and
//! time-stepping live in `okilum_shell_text::reader_reminder_settings` (#3241).
use super::*;
#[cfg(any(unix, windows))]
pub(super) use okilum_shell_text::reader_reminder_settings::note_in_vault;
#[cfg(test)]
pub(super) use okilum_shell_text::reader_reminder_settings::DEFAULT_NOTE;
pub(super) use okilum_shell_text::reader_reminder_settings::{
    load, save, step, time_label, valid_note, Preferences,
};

#[cfg(any(unix, windows))]
impl Reader {
    /// Apply and persist new preferences. A different note is re-imported
    /// silently, so choosing a note full of old tasks never sounds like news.
    pub(super) fn set_reminder_prefs(&mut self, preferences: Preferences, cx: &mut Context<Self>) {
        if preferences == self.reminder_prefs {
            // Choosing what is already set resolves an earlier complaint too.
            if self.reminder_prefs_error.take().is_some() {
                cx.notify();
            }
            return;
        }
        let Some(state) = self.session_directory.clone() else {
            self.reminder_prefs_error = Some("No preference storage is available.".into());
            cx.notify();
            return;
        };
        if let Err(error) = save(&state, &self.vault_root, &preferences) {
            self.reminder_prefs_error = Some(format!("Could not save: {error}"));
            cx.notify();
            return;
        }
        self.reminder_prefs_error = None;
        if preferences.note != self.reminder_prefs.note {
            self.reminder_notifier.note_changed();
        }
        self.reminder_prefs = preferences;
        self.reminder_tick(cx);
        cx.notify();
    }

    /// A move or rename inside this vault takes the reminders note along
    /// (#954), the way links follow it. The rename re-imports its tasks
    /// silently (their ids include the path), so nothing pending is
    /// announced again.
    pub(super) fn follow_moved_reminder_note(
        &mut self,
        from: &str,
        to: &str,
        cx: &mut Context<Self>,
    ) {
        let note = okilum_core::link_rewrite::moved_path(&self.reminder_prefs.note, from, to);
        if note == self.reminder_prefs.note || !valid_note(&note) {
            return;
        }
        let mut preferences = self.reminder_prefs.clone();
        preferences.note = note;
        self.set_reminder_prefs(preferences, cx);
    }

    fn change_reminder_time(&mut self, direction: i32, cx: &mut Context<Self>) {
        let mut preferences = self.reminder_prefs.clone();
        preferences.notify_at = step(preferences.notify_at, direction);
        self.set_reminder_prefs(preferences, cx);
    }

    fn choose_reminder_note(&mut self, cx: &mut Context<Self>) {
        let root = self.vault_root.clone();
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose a note in this vault for reminders".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picker.await else {
                return;
            };
            let Some(chosen) = paths.into_iter().next() else {
                return;
            };
            let note = note_in_vault(&root, &chosen);
            let _ = this.update(cx, |this, cx| {
                if this.vault_root != root {
                    return;
                }
                match note {
                    Some(note) => {
                        let mut preferences = this.reminder_prefs.clone();
                        preferences.note = note;
                        this.set_reminder_prefs(preferences, cx);
                    }
                    None => {
                        this.reminder_prefs_error =
                            Some("Choose a Markdown note inside this vault.".into());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }
}

/// Settings rows for reminders. Calls straight into the reader: the preferences
/// belong to the vault window, not to the Settings view.
#[cfg(any(unix, windows))]
pub(super) fn controls(reader: &Entity<Reader>, cx: &App) -> AnyElement {
    use reader_settings::setting_row;
    let state = reader.read(cx);
    let preferences = state.reminder_prefs.clone();
    let storage = state.session_directory.is_some();
    let name = Path::new(&preferences.note)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Moved or deleted outside Okilum, or not written yet: say so (#954).
    let missing = !state.vault_root.join(&preferences.note).is_file();
    let at = preferences.notify_at;
    let (earlier, later) = (reader.clone(), reader.clone());
    let chooser = reader.clone();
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
                            earlier.update(cx, |reader, cx| reader.change_reminder_time(-1, cx))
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
                            later.update(cx, |reader, cx| reader.change_reminder_time(1, cx))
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
                            chooser.update(cx, |reader, cx| reader.choose_reminder_note(cx))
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
        .children(state.reminder_prefs_error.as_ref().map(|error| {
            div()
                .text_sm()
                .text_color(brand::palette(cx).danger)
                .child(error.clone())
        }))
        .into_any_element()
}
