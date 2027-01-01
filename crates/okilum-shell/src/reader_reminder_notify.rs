//! Desktop notifications for reminders (#724). The reminders note stays the
//! source of truth; this only decides when to tell the user, through the pure
//! policy in `okilum_core::reminder_schedule`, and records what it already
//! delivered in a ledger outside the vault and outside the disposable index.
//!
//! One window per vault acts (the owner); other windows of the same vault stay
//! quiet, so a duplicate window never doubles a notification. The scheduler
//! reads the already-published task index: no second vault scan or watcher.
use super::*;
use gpui_component::{notification::Notification, WindowExt as _};
use okilum_core::reminder_schedule as schedule;
use okilum_shell_kit::reader_reminder_notify::{self as notifier, Plan};
use std::collections::HashMap;

/// Identifies a vault's reminder notification to gpui-component, which owns the
/// delivery: a repeat for the same vault replaces the earlier one.
struct ReminderNotice;

/// Vault root to the window that delivers its notifications.
#[derive(Default)]
struct Owners(HashMap<PathBuf, WeakEntity<Reader>>);
impl gpui::Global for Owners {}

#[cfg(any(test, feature = "reader-test-support"))]
thread_local! {
    pub(super) static TEST_NOW: std::cell::Cell<Option<time::PrimitiveDateTime>> =
        const { std::cell::Cell::new(None) };
}

fn local_now() -> time::PrimitiveDateTime {
    #[cfg(any(test, feature = "reader-test-support"))]
    if let Some(now) = TEST_NOW.with(|now| now.get()) {
        return now;
    }
    let now = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    time::PrimitiveDateTime::new(now.date(), now.time())
}

pub(super) fn key(root: &Path) -> String {
    okilum_shell_text::reader_reminder_settings::vault_key(root)
}

use okilum_shell_text::reader_reminder_settings::{ledger_path, load_ledger as load};

pub(super) fn store(path: &Path, json: &str) -> std::io::Result<()> {
    okilum_shell_text::reader_reminder_settings::atomic_store(path, json)
}

/// Name the app to the notification centre. Platforms drop notifications until
/// the identity is set (Windows AppUserModelID, the name shown to the user), so
/// it is set here, once, before any window posts one.
///
/// This registers no response handler, on purpose: gpui keeps a single one and
/// gpui-component owns it, so a handler installed here before
/// `gpui_component::init` is silently replaced and a click does nothing (#961).
/// The click is routed by the notification itself, see `deliver`.
pub(super) fn install(cx: &mut App) {
    let identifier = if crate::linux_sprint::enabled() {
        crate::linux_sprint::app_id()
    } else {
        "com.befeast.okilum"
    };
    cx.set_app_identity(identifier, crate::linux_sprint::name());
}

#[cfg(any(unix, windows))]
impl Reader {
    /// Evaluate reminders now and arm the next evaluation. Cheap when nothing
    /// changed; safe to call whenever the task index is published.
    pub(super) fn reminder_tick(&mut self, cx: &mut Context<Self>) {
        if self.single_file || self.incremental_initializing {
            return;
        }
        if self.reminder_notifier.defer_if_busy() {
            return;
        }
        // Without a published index an empty note would be indistinguishable
        // from a note not read yet, and the first import must see the real one.
        let (Some(state), Some(index)) = (self.session_directory.clone(), self.tasks_index.clone())
        else {
            return;
        };
        if !self.claim_reminders(cx) {
            self.arm_reminder_wake(None, local_now(), cx);
            return;
        }
        let path = ledger_path(&state, &self.vault_root);
        let now = local_now();
        let (next, notice, wake) = match self.reminder_notifier.plan(
            &index,
            &self.reminder_prefs.note,
            self.reminder_prefs.notify_at,
            now,
        ) {
            Plan::LoadLedger => {
                let loaded = cx.background_executor().spawn(async move { load(&path) });
                cx.spawn(async move |this, cx| {
                    let ledger = loaded.await;
                    let _ = this.update(cx, |this, cx| {
                        this.reminder_notifier.finish_load(ledger);
                        this.reminder_tick(cx);
                    });
                })
                .detach();
                return;
            }
            Plan::Wake(wake) => {
                self.arm_reminder_wake(wake, now, cx);
                return;
            }
            Plan::Save {
                ledger,
                notice,
                wake,
            } => (ledger, notice, wake),
        };
        // The ledger is made durable before anything is shown: a notification
        // that cannot be recorded would repeat after every restart.
        let json = next.to_json();
        let written = cx
            .background_executor()
            .spawn(async move { store(&path, &json) });
        let missed = notice.as_ref().map_or(0, |notice| notice.overdue.len());
        let notification = notice.map(|notice| {
            (
                SharedString::from(key(&self.vault_root)),
                SharedString::from(notice.title()),
                SharedString::from(notice.body()),
            )
        });
        cx.spawn(async move |this, cx| {
            let result = written.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        this.reminder_notifier.finish_save(Some(next));
                        if let Some((key, title, body)) = notification {
                            this.deliver(key, title, body, cx);
                        }
                        // The same news inside the app, for when the system
                        // notification is denied or went by unseen.
                        if missed > 0 {
                            this.announce_missed_reminders(missed, cx);
                        }
                        this.arm_reminder_wake(wake, now, cx);
                        if this.reminder_notifier.take_again() {
                            this.reminder_tick(cx);
                        }
                    }
                    Err(error) => {
                        this.reminder_notifier.finish_save(None);
                        diagnostic_error!(
                            "Reminder ledger not saved, nothing was shown: {error:#}"
                        );
                        this.arm_reminder_wake(None, now, cx);
                    }
                }
            });
        })
        .detach();
    }

    /// Post the reminder to the system notification centre through the window
    /// that owns the vault's reminders. Clicking it brings that window forward
    /// and opens the reminders note (#961); gpui-component dispatches the click
    /// back to this window, so the click needs no handler of ours. Only the owner
    /// window gets here: `reminder_tick` returns before delivering unless
    /// `claim_reminders` made this window the owner.
    fn deliver(
        &self,
        key: SharedString,
        title: SharedString,
        body: SharedString,
        cx: &mut Context<Self>,
    ) {
        let reader = cx.weak_entity();
        let notification = Notification::new()
            .id1::<ReminderNotice>(key)
            .title(title)
            .message(body)
            .system()
            .on_click(move |_, window, cx| {
                let _ = reader.update(cx, |reader, cx| reader.show_reminders_view(window, cx));
            });
        let _ = self.reader_window.update(cx, |_, window, cx| {
            window.push_notification(notification, cx)
        });
    }

    /// The reminders note seen through the existing native Tasks view (#919),
    /// opened on its Overdue chip. Navigating to another note ends it.
    pub(super) fn show_reminders_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let note = self.reminder_prefs.note.clone();
        if self.pane.current_rel != note || self.pane.file_preview.is_some() {
            self.open_note(&note, None, window, cx);
        }
        self.reminders_view = true;
        cx.notify();
    }

    /// The Tasks source for the view above, while it is active for the open note.
    pub(super) fn reminders_lens(&self) -> Option<Arc<str>> {
        if !self.reminders_view || self.pane.current_rel != self.reminder_prefs.note {
            return None;
        }
        schedule::reminders_dashboard(&self.reminder_prefs.note)
            .map(|source| Arc::from(source.as_str()))
    }

    /// Overdue unchecked reminders in the configured reminders note, sorted by due date.
    pub(super) fn overdue_reminders(&self) -> Vec<schedule::Reminder> {
        if self.single_file {
            return Vec::new();
        }
        let Some(index) = self.tasks_index.as_ref() else {
            return Vec::new();
        };
        notifier::overdue_reminders(index, &self.reminder_prefs.note, local_now().date())
    }

    /// Non-modal "Missed reminders" banner surfaced on launch / vault open when
    /// overdue unchecked reminders exist in `Reminders.md` (#724).
    #[inline(never)]
    pub(super) fn render_missed_reminders_banner(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.reminders_view {
            return None;
        }
        let overdue = self.overdue_reminders();
        let ids = self.reminder_notifier.banner_ids(&overdue)?;
        let show = cx.weak_entity();
        let dismiss = cx.weak_entity();
        Some(okilum_shell_text::reader_reminder_notify_ui::missed_banner(
            &overdue,
            Rc::new(move |window, cx| {
                let _ = show.update(cx, |this, cx| this.show_reminders_view(window, cx));
            }),
            Rc::new(move |cx| {
                let _ = dismiss.update(cx, |this, cx| {
                    this.reminder_notifier.dismiss_banner(ids.clone());
                    cx.notify();
                });
            }),
            cx,
        ))
    }

    fn announce_missed_reminders(&mut self, missed: usize, cx: &mut Context<Self>) {
        let reader = cx.weak_entity();
        let window = self.reader_window;
        let _ = window.update(cx, |_, window, cx| {
            reader_toast::push(
                okilum_shell_text::reader_reminder_notify_ui::missed_toast(
                    missed,
                    Rc::new(move |window, cx| {
                        let _ = reader.update(cx, |this, cx| this.show_reminders_view(window, cx));
                    }),
                ),
                Some(Duration::from_secs(8)),
                window,
                cx,
            );
        });
    }

    /// The first window of a vault to ask becomes its owner; a closed owner is
    /// replaced by the next window that evaluates.
    fn claim_reminders(&self, cx: &mut Context<Self>) -> bool {
        let me = cx.weak_entity();
        let owners = cx.default_global::<Owners>();
        match owners
            .0
            .get(&self.vault_root)
            .and_then(|owner| owner.upgrade())
        {
            Some(owner) if owner.entity_id() != me.entity_id() => false,
            _ => {
                owners.0.insert(self.vault_root.clone(), me);
                true
            }
        }
    }

    fn arm_reminder_wake(
        &mut self,
        wake: Option<time::PrimitiveDateTime>,
        now: time::PrimitiveDateTime,
        cx: &mut Context<Self>,
    ) {
        let (generation, delay) = self.reminder_notifier.arm_wake(wake, now);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                if this.reminder_notifier.wake_is_current(generation) {
                    this.reminder_tick(cx);
                }
            });
        })
        .detach();
    }
}

/// Reminders exist only where the guarded writer does.
#[cfg(not(any(unix, windows)))]
impl Reader {
    pub(super) fn reminders_lens(&self) -> Option<Arc<str>> {
        None
    }
}
