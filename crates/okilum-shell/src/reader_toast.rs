//! Reader feedback shares one bottom overlay and explicit lifetimes.
//! Core toast overlay and saved-attachment receipt live in
//! `okilum_shell_platform::reader_toast` (epic #3241).
use super::*;
use gpui_component::{notification::Notification, WindowExt};
pub(super) use okilum_shell_platform::reader_toast::{
    dismiss, duckdb_error, error, missing_file, push, remove, transient, Notice, ToastKey,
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

pub(super) const SEARCH_NOTICE: &str = "Updating search data…";
pub(super) const WATCHER_NOTICE: &str = "Automatic folder updates unavailable: ";
pub(super) const NOTE_WATCHER_NOTICE: &str = "Automatic note updates unavailable: ";
pub(super) const FOLDER_NOTICE: &str = "Cannot list folder: ";
/// How the notices about the window begin, whichever pane was active when they
/// came. They are shown without the name of a pane.
const WINDOW_NOTICES: [&str; 4] = [
    SEARCH_NOTICE,
    WATCHER_NOTICE,
    NOTE_WATCHER_NOTICE,
    FOLDER_NOTICE,
];

/// What the window shows: the active pane's notice, then the other pane's.
pub(super) fn notice_text([own, other]: &[Option<Notice>; 2]) -> Option<String> {
    let other = other
        .as_deref()
        .filter(|text| own.as_deref() != Some(*text))
        .map(|text| {
            if WINDOW_NOTICES.iter().any(|start| text.starts_with(start)) {
                text.to_owned()
            } else {
                format!("In the other pane: {text}")
            }
        });
    match (own.as_deref().map(str::to_owned), other) {
        (Some(own), Some(other)) => Some(format!("{own}\n\n{other}")),
        (own, other) => own.or(other),
    }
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
        self.displayed_link_click_notice = None;
        self.displayed_choices.clear();
        self.link_click_generation = self.link_click_generation.wrapping_add(1);
        window.remove_notification::<LinkClickNotice>(cx);
        cx.notify();
    }

    fn sync_recovery_toast(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let recovery = (self.pane.recovery_offer
            && !self.pane.recovery_dismissed
            && self.pane.editing.is_none())
        .then(|| {
            (
                self.selected_file().to_owned(),
                self.pane.navigation.preparation_generation,
            )
        });
        if recovery != self.displayed_recovery {
            self.displayed_recovery = recovery.clone();
            // Editing with the restored draft (or another note) makes the
            // offer moot: it must not outlive «Unsaved changes restored».
            if let Some(key) = self.recovery_toast.take() {
                remove(key, window, cx);
            }
            self.recovery_toast_generation = self.recovery_toast_generation.wrapping_add(1);
            let queued = self.recovery_toast_generation;
            if let Some((path, generation)) = recovery {
                let reader = cx.weak_entity();
                let message = if self.pane.recovery_startup {
                    "Unsaved edits from your previous session are available."
                } else {
                    "Unsaved edits are available."
                };
                let current = reader.clone();
                let offered = (path.clone(), generation);
                window.defer(cx, move |window, cx| {
                    // Startup can enter editing between this render and the
                    // deferred push; only show the offer if it still applies.
                    let still_offered = current
                        .read_with(cx, |this, _| {
                            this.recovery_toast_generation == queued
                                && this.displayed_recovery.as_ref() == Some(&offered)
                                && this.pane.editing.is_none()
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
                    let _ = current.update(cx, |this, _| this.recovery_toast = Some(key));
                });
            }
        }
        #[cfg(any(unix, windows))]
        let history = self
            .active_timeline()
            .and_then(|t| t.message.clone().map(|m| (t.id, t.selection, m)));
        #[cfg(not(any(unix, windows)))]
        let history: Option<(uuid::Uuid, uuid::Uuid, String)> = None;
        if history != self.displayed_history_notice {
            self.displayed_history_notice = history.clone();
            self.history_notice_generation = self.history_notice_generation.wrapping_add(1);
            let generation = self.history_notice_generation;
            let reader = cx.weak_entity();
            window.defer(cx, move |window, cx| {
                let _ = reader.update(cx, |this, cx| {
                    if this.history_notice_generation != generation {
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
                                        if this.history_notice_generation != generation {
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
                                        this.displayed_history_notice = None;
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
        let mut cleared = false;
        let other = self.split.as_mut().map(|split| &mut split.other.notice);
        for notice in std::iter::once(&mut self.link_notice).chain(other) {
            if notice.as_ref().is_some_and(&is) {
                *notice = None;
                cleared = true;
            }
        }
        cleared
    }

    fn sync_link_click_toast(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let notice = self.link_click_notice.clone();
        let choices = self.pane.link_choices.clone();
        if notice == self.displayed_link_click_notice && choices == self.displayed_choices {
            return;
        }
        self.displayed_link_click_notice = notice.clone();
        self.displayed_choices = choices.clone();
        self.link_click_generation = self.link_click_generation.wrapping_add(1);
        let generation = self.link_click_generation;
        let reader = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            let _ = reader.update(cx, |this, cx| {
                if this.link_click_generation != generation {
                    return;
                }
                window.remove_notification::<LinkClickNotice>(cx);
                if let Some(message) = notice.as_deref().map(|n| n.to_owned()) {
                    let dismissed = notice.clone();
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
                                                        if this.link_click_generation == generation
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
                                    if this.link_click_generation != generation {
                                        return;
                                    }
                                    if this.link_click_notice == dismissed {
                                        this.link_click_notice = None;
                                        this.pane.link_choices.clear();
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
        let notice = [own, other];
        if notice == self.displayed_notice {
            self.sync_link_click_toast(window, cx);
            return;
        }
        self.displayed_notice = notice.clone();
        self.notice_generation = self.notice_generation.wrapping_add(1);
        let generation = self.notice_generation;
        let reader = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            let _ = reader.update(cx, |this, cx| {
                if this.notice_generation != generation {
                    return;
                }
                window.remove_notification::<LinkNotice>(cx);
                if let Some(message) = notice_text(&notice) {
                    let reader = cx.weak_entity();
                    let dismissed = notice.clone();
                    window.push_notification(
                        Notification::new()
                            .id::<LinkNotice>()
                            .message(message)
                            .placement(Anchor::BottomRight)
                            .py_2()
                            .autohide(false)
                            .on_close(move |_, cx| {
                                let _ = reader.update(cx, |this, cx| {
                                    if this.notice_generation != generation {
                                        return;
                                    }
                                    let [own, other] = &dismissed;
                                    if own.is_some() && this.link_notice == *own {
                                        this.link_notice = None;
                                        cx.notify();
                                    }
                                    if let Some(split) = this.split.as_mut() {
                                        if other.is_some() && split.other.notice == *other {
                                            split.other.notice = None;
                                            cx.notify();
                                        }
                                    }
                                });
                            }),
                        cx,
                    );
                }
            });
        });
        self.sync_link_click_toast(window, cx);
    }
}

#[cfg(all(feature = "reader-test-support", not(test)))]
mod fixture;
