//! The disk side of an editor conflict (#4377).
//!
//! "Keep my version" may replace one text only: the one Compare shows. So the
//! Compare view itself holds the reviewed text. A background read never swaps
//! it under the person; it only marks it as outdated, and the next Compare or
//! Keep my version shows the new text and asks again.
use gpui::{App, Entity, Window};
use gpui_component::input::EditorState;
use std::time::{Duration, Instant};

/// A text must be on screen this long before it counts as seen, so that the
/// second click of a double-click cannot approve what the first one opened.
pub const SEEN_AFTER: Duration = Duration::from_millis(500);

pub struct ConflictCompare {
    /// The read-only view, and the only copy of the reviewed text.
    view: Entity<EditorState>,
    /// Since when Compare shows the text of `view`; `None` while it is closed.
    shown: Option<Instant>,
    /// The latest version read from disk, not necessarily shown.
    disk: Option<String>,
    outdated: bool,
    /// The notice on screen is about the version in `disk`.
    noticed: bool,
}

impl ConflictCompare {
    pub fn new(view: Entity<EditorState>) -> Self {
        Self {
            view,
            shown: None,
            disk: None,
            outdated: false,
            noticed: false,
        }
    }

    pub fn view(&self) -> &Entity<EditorState> {
        &self.view
    }

    pub fn disk(&self) -> Option<&str> {
        self.disk.as_deref()
    }

    pub fn is_open(&self) -> bool {
        self.shown.is_some()
    }

    /// The file changed again after Compare showed it.
    pub fn is_outdated(&self) -> bool {
        self.outdated
    }

    /// The line above the two versions.
    pub fn heading(&self) -> &'static str {
        if self.outdated {
            "The file changed again. Choose Compare versions to see the current one · Your version (below)"
        } else {
            "File on disk (above) · Your version (below)"
        }
    }

    /// Records what is on disk now. A failed read (`None`) says nothing new.
    pub fn found(&mut self, disk: Option<String>, cx: &App) {
        let Some(disk) = disk else {
            return;
        };
        self.outdated = self.is_open() && self.view.read(cx).value().as_ref() != disk;
        self.noticed &= self.disk.as_deref() == Some(disk.as_str());
        self.disk = Some(disk);
    }

    /// A notice about the version read last is on screen now.
    pub fn noticed(&mut self) {
        self.noticed = true;
    }

    /// The last notice was about this very version.
    pub fn is_noticed(&self, disk: &str) -> bool {
        self.noticed && self.disk() == Some(disk)
    }

    /// The conflict is over.
    pub fn clear(&mut self) {
        self.shown = None;
        self.disk = None;
        self.outdated = false;
        self.noticed = false;
    }

    /// Shows the latest version. A text already on screen stays untouched, with
    /// its scroll position and selection; a new one keeps the scroll position.
    pub fn show(&mut self, window: &mut Window, cx: &mut App) {
        let Some(disk) = &self.disk else {
            return;
        };
        let open = self.is_open();
        if open && !self.outdated {
            return;
        }
        self.view.update(cx, |view, cx| {
            if view.value().as_ref() != disk {
                let offset = view.scroll_offset();
                view.set_value(disk.clone(), window, cx);
                if open {
                    view.set_scroll_offset(offset, cx);
                }
            }
        });
        self.outdated = false;
        self.shown = Some(cx.background_executor().now());
    }

    /// Compare versions: opens, brings an outdated view up to date, or closes.
    pub fn toggle(&mut self, window: &mut Window, cx: &mut App) {
        if self.is_open() && !self.outdated {
            self.shown = None;
        } else {
            self.show(window, cx);
        }
    }

    /// The text the person has seen, and so may choose to replace.
    pub fn reviewed(&self, cx: &App) -> Option<String> {
        let now = cx.background_executor().now();
        self.shown
            .filter(|since| now.saturating_duration_since(*since) >= SEEN_AFTER)
            .map(|_| self.view.read(cx).value().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[gpui::test]
    fn only_a_text_that_was_shown_can_be_reviewed(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (view, cx) = cx.add_window_view(EditorState::new);
        let mut compare = ConflictCompare::new(view.clone());
        let wait = |cx: &mut gpui::VisualTestContext| cx.executor().advance_clock(SEEN_AFTER);

        // Mixed line endings and a BOM: the reviewed text is compared with the file.
        let b = "\u{feff}B one\r\ntwo\nthree\r\n";
        cx.update(|window, cx| {
            compare.show(window, cx);
            assert!(!compare.is_open(), "nothing was read yet");
            compare.found(Some(b.into()), cx);
            assert_eq!(compare.reviewed(cx), None, "a read is not a review");
            compare.toggle(window, cx);
            assert!(compare.is_open());
            assert_eq!(compare.reviewed(cx), None, "a double-click is not a review");
        });
        wait(cx);
        cx.update(|window, cx| {
            assert_eq!(compare.reviewed(cx).as_deref(), Some(b));
            view.update(cx, |view, cx| view.set_selected_range(3..6, cx));
            compare.found(Some("C".into()), cx);
            compare.found(None, cx);
            compare.found(Some("D".into()), cx);
            assert!(compare.is_outdated());
            assert_eq!(compare.reviewed(cx).as_deref(), Some(b), "still on screen");
            assert_eq!(view.read(cx).selected_range(), 3..6);
            compare.found(Some(b.into()), cx);
            assert!(!compare.is_outdated(), "the shown version is back on disk");
            compare.show(window, cx);
            assert_eq!(view.read(cx).selected_range(), 3..6);

            compare.found(Some("D".into()), cx);
            compare.toggle(window, cx);
            assert!(compare.is_open() && !compare.is_outdated());
            assert_eq!(compare.reviewed(cx), None, "the new text was just opened");
        });
        wait(cx);
        cx.update(|window, cx| {
            assert_eq!(compare.reviewed(cx).as_deref(), Some("D"));
            compare.toggle(window, cx);
            assert_eq!(compare.reviewed(cx), None, "closed: nothing is shown");
            compare.clear();
            assert_eq!(compare.disk(), None);
        });
    }
}
