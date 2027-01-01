//! Reader feedback shares one bottom overlay and explicit lifetimes.
//! Pure toast state, deduplication, and notice formatting live in
//! `okilum_shell_kit::reader_toast`; core toast overlay and saved-attachment
//! receipt live in `okilum_shell_platform::reader_toast` (epic #3241).
use super::*;
use gpui_component::{notification::Notification, WindowExt};
#[cfg(any(test, feature = "reader-test-support"))]
pub(super) use okilum_shell_kit::reader_toast::notice_text;
pub(super) use okilum_shell_kit::reader_toast::{
    clear_window_notice, recovery_message, recovery_offer_key, Notice, ToastKey, ToastState,
    FOLDER_NOTICE, NOTE_WATCHER_NOTICE, SEARCH_NOTICE, WATCHER_NOTICE,
};
pub(super) use okilum_shell_platform::reader_toast::{
    dismiss, duckdb_error, error, missing_file, push, remove, transient,
};

struct LinkNotice;
struct LinkClickNotice;
struct HistoryNotice;

pub(super) fn saved_attachments(root: &Path, paths: &[PathBuf], window: &mut Window, cx: &mut App) {
    okilum_shell_platform::reader_toast::saved_attachments(
        root,
        paths,
        |root, relative, window, cx| {
            reader_files::run(reader_files::FileAction::Reveal, root, relative, window, cx)
        },
        window,
        cx,
    );
}

/// A viewer's status line sits on the Reader's dock strip (#3636), so the
/// toast stack clears both.
pub(super) fn init(cx: &mut App) {
    okilum_shell_platform::reader_toast::init(
        reader_status_line::HEIGHT + px(okilum_shell_kit::reader_chrome::DOCK_STRIP_HEIGHT),
        cx,
    );
}

pub(super) fn bottom_space(window: &mut Window, cx: &mut App) -> Pixels {
    okilum_shell_platform::reader_toast::bottom_space(
        reader_bottom_space(window.viewport_size().height),
        window,
        cx,
    )
}

impl Reader {
    pub(super) fn set_link_click_notice(&mut self, text: impl Into<String>) {
        self.link_click_notice = Some(text.into().into());
        self.pane.link_choices.clear();
    }

    pub(super) fn dismiss_link_click_notices(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut cleared = self.link_click_notice.take().is_some();
        if let Some(split) = self.split.as_mut() {
            cleared |= split.other.link_click_notice.take().is_some();
            split.other.link_choices.clear();
        }
        if !cleared {
            return;
        }
        self.pane.link_choices.clear();
        self.toasts.dismiss_link_click();
        window.remove_notification::<LinkClickNotice>(cx);
        cx.notify();
    }

    fn sync_recovery_toast(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let recovery = recovery_offer_key(
            self.pane.recovery_offer,
            self.pane.recovery_dismissed,
            self.pane.editing.is_some(),
            self.selected_file(),
            self.pane.navigation.preparation_generation,
        );
        if let Some(sync) = self.toasts.sync_recovery(recovery) {
            // Editing with the restored draft (or another note) makes the
            // offer moot: it must not outlive «Unsaved changes restored».
            if let Some(key) = sync.remove_key {
                remove(key, window, cx);
            }
            if let Some((path, generation)) = sync.offer {
                let queued = sync.generation;
                let reader = cx.weak_entity();
                let message = recovery_message(self.pane.recovery_startup);
                let current = reader.clone();
                let offered = (path.clone(), generation);
                window.defer(cx, move |window, cx| {
                    // Startup can enter editing between this render and the
                    // deferred push; only show the offer if it still applies.
                    let still_offered = current
                        .read_with(cx, |this, _| {
                            this.toasts.should_show_recovery(
                                queued,
                                &offered,
                                this.pane.editing.is_some(),
                            )
                        })
                        .unwrap_or(false);
                    if !still_offered {
                        return;
                    }
                    let key = push(
                        Notification::new()
                            .message(message)
                            .content(move |_, _, _| {
                                let reader = reader.clone();
                                let path = path.clone();
                                Button::new("restore-unsaved-edits")
                                    .debug_selector(|| "restore-unsaved-edits".into())
                                    .small()
                                    .label("Restore unsaved edits")
                                    .on_click(move |_, window, cx| {
                                        let _ = reader.update(cx, |this, cx| {
                                            if this.selected_file() == path
                                                && this.pane.navigation.preparation_generation
                                                    == generation
                                                && this.pane.recovery_offer
                                                && this.pane.editing.is_none()
                                            {
                                                this.toggle_source(window, cx);
                                            }
                                        });
                                    })
                                    .into_any_element()
                            }),
                        Some(Duration::from_secs(4)),
                        window,
                        cx,
                    );
                    let _ = current.update(cx, |this, _| this.toasts.set_recovery_toast(key));
                });
            }
        }
        #[cfg(any(unix, windows))]
        let history = self
            .active_timeline()
            .and_then(|t| t.message.clone().map(|m| (t.id, t.selection, m)));
        #[cfg(not(any(unix, windows)))]
        let history: Option<(uuid::Uuid, uuid::Uuid, String)> = None;
        if let Some(sync) = self.toasts.sync_history(history) {
            let generation = sync.generation;
            let history = sync.notice;
            let reader = cx.weak_entity();
            window.defer(cx, move |window, cx| {
                let _ = reader.update(cx, |this, cx| {
                    if !this.toasts.is_current_history(generation) {
                        return;
                    }
                    window.remove_notification::<HistoryNotice>(cx);
                    if let Some((id, selection, message)) = history {
                        let reader = cx.weak_entity();
                        window.push_notification(
                            Notification::new()
                                .id::<HistoryNotice>()
                                .message(message.clone())
                                .placement(Anchor::BottomRight)
                                .py_2()
                                .autohide(false)
                                .on_close(move |_, cx| {
                                    let _ = reader.update(cx, |this, cx| {
                                        if !this.toasts.clear_displayed_history(generation) {
                                            return;
                                        }
                                        #[cfg(any(unix, windows))]
                                        if let Some(t) = this.pane.timeline.as_mut().filter(|t| {
                                            t.id == id
                                                && t.selection == selection
                                                && t.message.as_ref() == Some(&message)
                                        }) {
                                            t.message = None;
                                        }
                                        #[cfg(not(any(unix, windows)))]
                                        let _ = (id, selection, &message);
                                        cx.notify();
                                    });
                                }),
                            cx,
                        );
                    }
                });
            });
        }
    }

    /// Clears a notice about the window from whichever pane has it.
    pub(super) fn clear_window_notice(&mut self, is: impl Fn(&Notice) -> bool) -> bool {
        let other = self.split.as_mut().map(|split| &mut split.other.notice);
        clear_window_notice(&mut self.link_notice, other, is)
    }

    fn sync_link_click_toast(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sync) = self.toasts.sync_link_click(
            self.link_click_notice.clone(),
            self.pane.link_choices.clone(),
        ) else {
            return;
        };
        let generation = sync.generation;
        let reader = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            let _ = reader.update(cx, |this, cx| {
                if !this.toasts.is_current_link_click(generation) {
                    return;
                }
                window.remove_notification::<LinkClickNotice>(cx);
                if let Some(message) = sync.message {
                    let dismissed = sync.dismissed;
                    let choices = sync.choices;
                    let actions_reader = reader.clone();
                    let close_reader = reader.clone();
                    window.push_notification(
                        Notification::new()
                            .id::<LinkClickNotice>()
                            .content(move |_, _, _| {
                                let reader = actions_reader.clone();
                                v_flex()
                                    .debug_selector(|| "reader-link-click-toast".into())
                                    .child(div().text_sm().child(message.clone()))
                                    .gap_1()
                                    .children(choices.iter().enumerate().map(
                                        |(i, (path, heading))| {
                                            let reader = reader.clone();
                                            let path = path.clone();
                                            let heading = heading.clone();
                                            Button::new(("reader-link-choice", i))
                                                .small()
                                                .label(path.clone())
                                                .on_click(move |_, window, cx| {
                                                    let _ = reader.update(cx, |this, cx| {
                                                        if this
                                                            .toasts
                                                            .is_current_link_click(generation)
                                                        {
                                                            this.open_note_at(
                                                                &path,
                                                                None,
                                                                heading.as_deref(),
                                                                window,
                                                                cx,
                                                            );
                                                        }
                                                    });
                                                })
                                        },
                                    ))
                                    .into_any_element()
                            })
                            .placement(Anchor::BottomRight)
                            .py_2()
                            .timeout(Duration::from_secs(8))
                            .autohide(true)
                            .on_close(move |_, cx| {
                                let _ = close_reader.update(cx, |this, cx| {
                                    if this.toasts.apply_link_click_close(
                                        generation,
                                        &dismissed,
                                        &mut this.link_click_notice,
                                        &mut this.pane.link_choices,
                                    ) {
                                        cx.notify();
                                    }
                                });
                            }),
                        cx,
                    );
                }
            });
        });
    }

    /// Existing error producers retain their state; presentation never takes a layout row.
    pub(super) fn sync_notice_toast(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.end_left_compositions(window, cx);
        crate::updater::ready_notice(window, cx);
        self.sync_recovery_toast(window, cx);
        self.sync_deleted_notice(window, cx);
        // File conflicts already have actions in the bottom line. A second,
        // persistent toast can cover Close, keeping draft in a narrow pane.
        let own = self
            .link_notice
            .clone()
            .filter(|notice| !self.file_conflict_in_status(notice));
        // Each notice belongs to its pane (#4430); this one is not active.
        let other = self
            .split
            .as_ref()
            .and_then(|split| split.other.notice.clone());
        if let Some(sync) = self.toasts.sync_notice([own, other]) {
            let generation = sync.generation;
            let reader = cx.weak_entity();
            window.defer(cx, move |window, cx| {
                let _ = reader.update(cx, |this, cx| {
                    if !this.toasts.is_current_notice(generation) {
                        return;
                    }
                    window.remove_notification::<LinkNotice>(cx);
                    if let Some(message) = sync.message {
                        let reader = cx.weak_entity();
                        let dismissed = sync.dismissed;
                        window.push_notification(
                            Notification::new()
                                .id::<LinkNotice>()
                                .message(message)
                                .placement(Anchor::BottomRight)
                                .py_2()
                                .autohide(false)
                                .on_close(move |_, cx| {
                                    let _ = reader.update(cx, |this, cx| {
                                        let other = this
                                            .split
                                            .as_mut()
                                            .map(|split| &mut split.other.notice);
                                        if this.toasts.apply_notice_close(
                                            generation,
                                            &dismissed,
                                            &mut this.link_notice,
                                            other,
                                        ) {
                                            cx.notify();
                                        }
                                    });
                                }),
                            cx,
                        );
                    }
                });
            });
        }
        self.sync_link_click_toast(window, cx);
    }
}

#[cfg(all(feature = "reader-test-support", not(test)))]
mod fixture;
