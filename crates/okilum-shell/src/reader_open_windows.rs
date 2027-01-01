//! Reader adapter for the open-window session registry.
use gpui::{AnyWindowHandle, App};
use std::path::PathBuf;

#[cfg(all(feature = "reader-test-support", not(test)))]
pub(crate) use okilum_shell_platform::reader_open_windows::quit;
use okilum_shell_platform::reader_open_windows::{self, opened, OpenWindow};
pub(crate) use okilum_shell_platform::reader_open_windows::{
    focused, forget, hold, is_kept, keep, kept, load_session_windows, not_restored, paths,
    read_recorded_windows, record_soon, replace, restarting, restoring, standing, stands_for,
    unrestored_paths, Recorded, Window,
};

pub(crate) fn install(directory: PathBuf, cx: &mut App) {
    reader_open_windows::install(directory, reader_windows, cx);
}

impl super::Reader {
    /// This window's first opening ended, and with it its one chance to stand
    /// for a saved window: on `note`, empty for a folder view, or on `None`
    /// when it failed, was cancelled or was replaced. Later calls do nothing.
    /// A window that startup opened for a saved one stands for it on any note
    /// once its folder is up, also after Retry (#4346).
    pub(crate) fn window_opened(&self, note: Option<&str>, cx: &mut App) {
        // A window that joined a session opens its note afterwards. If that
        // failed, the first note it does show is not how it opened.
        let asked = (self.shared_session.is_some())
            .then(|| self.loading.as_ref()?.opts.note.as_deref())
            .flatten();
        // Read-only windows are not in the list, so they replace nothing in it.
        let shown = note.filter(|note| !self.read_only && asked.is_none_or(|a| a == *note));
        let recorded = shown.map(|note| {
            let note = Some(note.to_owned()).filter(|note| !note.is_empty());
            ((self.vault_root.clone(), note), self.single_file)
        });
        if opened(self.reader_window, recorded, self.is_up(), cx) {
            super::reader_startup::unopened::has_opened(self.reader_window, cx);
        }
    }

    pub(crate) fn is_up(&self) -> bool {
        self.shared_session.is_some() || self.loading.as_ref().is_some_and(|l| l.published)
    }
}

pub(crate) fn open_windows(cx: &App) -> Vec<OpenWindow> {
    reader_open_windows::open_windows(cx, reader_windows)
}

fn reader_windows(cx: &App, windows: &[AnyWindowHandle]) -> Vec<OpenWindow> {
    super::reader_open::readers(cx)
        .into_iter()
        .filter_map(|reader| {
            let reader = reader.read(cx);
            // Checkout rules are reopened from their dashboard.
            if reader.read_only || !windows.contains(&reader.reader_window) {
                return None;
            }
            let note = Some(reader.selected_file().to_owned()).filter(|note| !note.is_empty());
            Some((
                reader.reader_window,
                ((reader.vault_root.clone(), note), reader.single_file),
            ))
        })
        .collect()
}
