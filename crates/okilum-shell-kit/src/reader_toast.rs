//! Pure toast notification state, deduplication, generation guards, and
//! persistent notice formatting below the okilum app crate (epic #3241).
//! Contains no GPUI types and never depends on `Reader`.
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TOAST: AtomicU64 = AtomicU64::new(1);
static NEXT_NOTICE: AtomicU64 = AtomicU64::new(1);

pub type ToastKey = (&'static str, u64);

pub fn next_toast_key(prefix: &'static str) -> ToastKey {
    (prefix, NEXT_TOAST.fetch_add(1, Ordering::Relaxed))
}

/// One occurrence of a persistent reader notice.
///
/// Every producer assignment mints a fresh occurrence, so two notices with the
/// same text published by different operations stay distinguishable. Equality
/// includes the occurrence: closing an older toast never clears a newer
/// occurrence of the same message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub text: String,
    occurrence: u64,
}

impl Notice {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            occurrence: NEXT_NOTICE.fetch_add(1, Ordering::Relaxed),
        }
    }
}

impl std::ops::Deref for Notice {
    type Target = str;
    fn deref(&self) -> &str {
        &self.text
    }
}

impl std::fmt::Display for Notice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl From<String> for Notice {
    fn from(text: String) -> Self {
        Self::new(text)
    }
}

impl From<&str> for Notice {
    fn from(text: &str) -> Self {
        Self::new(text)
    }
}

pub const SEARCH_NOTICE: &str = "Updating search data…";
pub const WATCHER_NOTICE: &str = "Automatic folder updates unavailable: ";
pub const NOTE_WATCHER_NOTICE: &str = "Automatic note updates unavailable: ";
pub const FOLDER_NOTICE: &str = "Cannot list folder: ";

/// How the notices about the window begin, whichever pane was active when they
/// came. They are shown without the name of a pane.
const WINDOW_NOTICES: [&str; 4] = [
    SEARCH_NOTICE,
    WATCHER_NOTICE,
    NOTE_WATCHER_NOTICE,
    FOLDER_NOTICE,
];

/// What the window shows: the active pane's notice, then the other pane's.
pub fn notice_text([own, other]: &[Option<Notice>; 2]) -> Option<String> {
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

/// Clears a notice about the window from whichever pane has it.
pub fn clear_window_notice(
    own: &mut Option<Notice>,
    other: Option<&mut Option<Notice>>,
    is: impl Fn(&Notice) -> bool,
) -> bool {
    let mut cleared = false;
    for notice in std::iter::once(own).chain(other) {
        if notice.as_ref().is_some_and(&is) {
            *notice = None;
            cleared = true;
        }
    }
    cleared
}

pub fn recovery_offer_key(
    recovery_offer: bool,
    recovery_dismissed: bool,
    is_editing: bool,
    selected_file: &str,
    preparation_generation: u64,
) -> Option<(String, u64)> {
    (recovery_offer && !recovery_dismissed && !is_editing)
        .then(|| (selected_file.to_owned(), preparation_generation))
}

pub fn recovery_message(recovery_startup: bool) -> &'static str {
    if recovery_startup {
        "Unsaved edits from your previous session are available."
    } else {
        "Unsaved edits are available."
    }
}

/// Pending persistent-notice transition produced by [`ToastState::sync_notice`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoticeSync {
    pub generation: u64,
    pub message: Option<String>,
    pub dismissed: [Option<Notice>; 2],
}

/// Pending link-click toast transition produced by [`ToastState::sync_link_click`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkClickSync {
    pub generation: u64,
    pub message: Option<String>,
    pub dismissed: Option<Notice>,
    pub choices: Vec<(String, Option<String>)>,
}

/// Pending recovery-offer toast transition produced by [`ToastState::sync_recovery`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoverySync {
    pub remove_key: Option<ToastKey>,
    pub generation: u64,
    pub offer: Option<(String, u64)>,
}

/// Pending timeline/history notice transition produced by [`ToastState::sync_history`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistorySync {
    pub generation: u64,
    pub notice: Option<(uuid::Uuid, uuid::Uuid, String)>,
}

/// Pure synchronization state for the Reader's managed toast slots:
/// persistent pane notices, link-click notices with choices, recovery offers,
/// and timeline history notices.
#[derive(Default, Debug)]
pub struct ToastState {
    /// The active pane's notice and the other pane's, as last shown.
    displayed_notice: [Option<Notice>; 2],
    notice_generation: u64,
    displayed_link_click_notice: Option<Notice>,
    displayed_choices: Vec<(String, Option<String>)>,
    link_click_generation: u64,
    displayed_recovery: Option<(String, u64)>,
    /// The «Restore unsaved edits» notice on screen, removed as soon as the
    /// offer no longer applies (#930).
    recovery_toast: Option<ToastKey>,
    /// Bumped on every offer change; a deferred push only shows the offer it
    /// was queued for (A → B → A cannot push A twice).
    recovery_toast_generation: u64,
    displayed_history_notice: Option<(uuid::Uuid, uuid::Uuid, String)>,
    history_notice_generation: u64,
}

impl ToastState {
    pub fn has_displayed_notice(&self) -> bool {
        self.displayed_notice != [None, None]
    }

    pub fn has_recovery_toast(&self) -> bool {
        self.recovery_toast.is_some()
    }

    pub fn set_recovery_toast(&mut self, key: ToastKey) {
        self.recovery_toast = Some(key);
    }

    pub fn sync_notice(&mut self, next: [Option<Notice>; 2]) -> Option<NoticeSync> {
        if next == self.displayed_notice {
            return None;
        }
        self.displayed_notice = next.clone();
        self.notice_generation = self.notice_generation.wrapping_add(1);
        Some(NoticeSync {
            generation: self.notice_generation,
            message: notice_text(&next),
            dismissed: next,
        })
    }

    pub fn is_current_notice(&self, generation: u64) -> bool {
        self.notice_generation == generation
    }

    pub fn apply_notice_close(
        &self,
        generation: u64,
        dismissed: &[Option<Notice>; 2],
        own: &mut Option<Notice>,
        other: Option<&mut Option<Notice>>,
    ) -> bool {
        if self.notice_generation != generation {
            return false;
        }
        let mut changed = false;
        let [dismissed_own, dismissed_other] = dismissed;
        if dismissed_own.is_some() && own == dismissed_own {
            *own = None;
            changed = true;
        }
        if let Some(other) = other {
            if dismissed_other.is_some() && other == dismissed_other {
                *other = None;
                changed = true;
            }
        }
        changed
    }

    pub fn sync_link_click(
        &mut self,
        notice: Option<Notice>,
        choices: Vec<(String, Option<String>)>,
    ) -> Option<LinkClickSync> {
        if notice == self.displayed_link_click_notice && choices == self.displayed_choices {
            return None;
        }
        self.displayed_link_click_notice = notice.clone();
        self.displayed_choices = choices.clone();
        self.link_click_generation = self.link_click_generation.wrapping_add(1);
        Some(LinkClickSync {
            generation: self.link_click_generation,
            message: notice.as_deref().map(str::to_owned),
            dismissed: notice,
            choices,
        })
    }

    pub fn dismiss_link_click(&mut self) {
        self.displayed_link_click_notice = None;
        self.displayed_choices.clear();
        self.link_click_generation = self.link_click_generation.wrapping_add(1);
    }

    pub fn is_current_link_click(&self, generation: u64) -> bool {
        self.link_click_generation == generation
    }

    pub fn apply_link_click_close(
        &self,
        generation: u64,
        dismissed: &Option<Notice>,
        current: &mut Option<Notice>,
        choices: &mut Vec<(String, Option<String>)>,
    ) -> bool {
        if self.link_click_generation != generation {
            return false;
        }
        if current == dismissed {
            *current = None;
            choices.clear();
            return true;
        }
        false
    }

    pub fn sync_recovery(&mut self, next: Option<(String, u64)>) -> Option<RecoverySync> {
        if next == self.displayed_recovery {
            return None;
        }
        self.displayed_recovery = next.clone();
        let remove_key = self.recovery_toast.take();
        self.recovery_toast_generation = self.recovery_toast_generation.wrapping_add(1);
        Some(RecoverySync {
            remove_key,
            generation: self.recovery_toast_generation,
            offer: next,
        })
    }

    pub fn should_show_recovery(
        &self,
        generation: u64,
        offered: &(String, u64),
        is_editing: bool,
    ) -> bool {
        self.recovery_toast_generation == generation
            && self.displayed_recovery.as_ref() == Some(offered)
            && !is_editing
    }

    pub fn sync_history(
        &mut self,
        next: Option<(uuid::Uuid, uuid::Uuid, String)>,
    ) -> Option<HistorySync> {
        if next == self.displayed_history_notice {
            return None;
        }
        self.displayed_history_notice = next.clone();
        self.history_notice_generation = self.history_notice_generation.wrapping_add(1);
        Some(HistorySync {
            generation: self.history_notice_generation,
            notice: next,
        })
    }

    pub fn is_current_history(&self, generation: u64) -> bool {
        self.history_notice_generation == generation
    }

    pub fn clear_displayed_history(&mut self, generation: u64) -> bool {
        if self.history_notice_generation != generation {
            return false;
        }
        self.displayed_history_notice = None;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notice_occurrences_are_distinct_for_equal_text() {
        let a = Notice::new("Save failed");
        let b = Notice::new("Save failed");
        assert_eq!(&*a, "Save failed");
        assert_eq!(a, a.clone());
        assert_ne!(a, b);
    }

    #[test]
    fn notice_text_deduplicates_and_prefixes_other_pane() {
        let own = Some(Notice::new("Disk full"));
        let same = Some(Notice::new("Disk full"));
        assert_eq!(
            notice_text(&[own.clone(), same]).as_deref(),
            Some("Disk full")
        );

        let other = Some(Notice::new("Save failed"));
        assert_eq!(
            notice_text(&[own, other]).as_deref(),
            Some("Disk full\n\nIn the other pane: Save failed")
        );

        let window_notice = Some(Notice::new(SEARCH_NOTICE));
        assert_eq!(
            notice_text(&[None, window_notice]).as_deref(),
            Some(SEARCH_NOTICE)
        );
    }

    #[test]
    fn clear_window_notice_clears_matching_panes() {
        let mut own = Some(Notice::new(SEARCH_NOTICE));
        let mut other = Some(Notice::new("Other error"));
        assert!(clear_window_notice(&mut own, Some(&mut other), |n| n.text == SEARCH_NOTICE));
        assert!(own.is_none());
        assert!(other.is_some());
    }

    #[test]
    fn sync_notice_deduplicates_and_guards_stale_close() {
        let mut state = ToastState::default();
        let n1 = Notice::new("Save failed");
        let sync1 = state
            .sync_notice([Some(n1.clone()), None])
            .expect("initial sync");
        assert!(state.has_displayed_notice());
        assert!(state.sync_notice([Some(n1.clone()), None]).is_none());

        let n2 = Notice::new("Save failed");
        let sync2 = state
            .sync_notice([Some(n2.clone()), None])
            .expect("new occurrence triggers sync");
        assert_ne!(sync1.generation, sync2.generation);

        let mut own = Some(n2.clone());
        assert!(!state.apply_notice_close(sync1.generation, &sync1.dismissed, &mut own, None));
        assert_eq!(own, Some(n2));

        assert!(state.apply_notice_close(sync2.generation, &sync2.dismissed, &mut own, None));
        assert!(own.is_none());
    }

    #[test]
    fn sync_link_click_and_dismiss_bump_generation() {
        let mut state = ToastState::default();
        let notice = Notice::new("Choose note");
        let choices = vec![("a.md".to_owned(), None)];
        let sync = state
            .sync_link_click(Some(notice.clone()), choices.clone())
            .expect("first sync");
        assert!(state
            .sync_link_click(Some(notice.clone()), choices.clone())
            .is_none());

        state.dismiss_link_click();
        assert!(!state.is_current_link_click(sync.generation));

        let mut current = Some(notice);
        let mut current_choices = choices;
        assert!(!state.apply_link_click_close(
            sync.generation,
            &sync.dismissed,
            &mut current,
            &mut current_choices,
        ));
        assert!(current.is_some());
    }

    #[test]
    fn sync_recovery_tracks_key_and_stale_generation() {
        let mut state = ToastState::default();
        let offer = recovery_offer_key(true, false, false, "a.md", 3).expect("offer");
        let sync1 = state.sync_recovery(Some(offer.clone())).expect("sync1");
        assert!(sync1.remove_key.is_none());
        assert!(state.should_show_recovery(sync1.generation, &offer, false));
        assert!(!state.should_show_recovery(sync1.generation, &offer, true));

        let key = next_toast_key("reader-toast");
        state.set_recovery_toast(key);
        assert!(state.has_recovery_toast());

        let sync2 = state.sync_recovery(None).expect("sync2");
        assert_eq!(sync2.remove_key, Some(key));
        assert!(!state.has_recovery_toast());
        assert!(!state.should_show_recovery(sync1.generation, &offer, false));
    }

    #[test]
    fn sync_history_deduplicates_and_clears_only_current_generation() {
        let mut state = ToastState::default();
        let entry = (uuid::Uuid::nil(), uuid::Uuid::nil(), "Restored".to_owned());
        let sync = state.sync_history(Some(entry.clone())).expect("sync");
        assert!(state.sync_history(Some(entry)).is_none());
        assert!(!state.clear_displayed_history(sync.generation.wrapping_add(1)));
        assert!(state.clear_displayed_history(sync.generation));
    }
}
