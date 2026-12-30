//! The start screen (#3208): view, actions, and rendering live in
//! `okilum_shell_platform::reader_welcome` (epic #3241). This module wires the
//! app crate's `Entry` entity to `WelcomeEntry`.
use super::platform::labels::Os;
use super::reader_recent_vaults::{Status, Unavailable};
use super::reader_startup::{Entry, Row, Startup};
use super::{reader_files, reader_open, reader_toast};
use gpui::*;
use gpui_component::{button::Button, notification::Notification};
#[cfg(feature = "welcome-ui-harness")]
pub(crate) use okilum_shell_platform::reader_welcome::apply_harness;
#[cfg(all(feature = "reader-test-support", not(test)))]
pub(crate) use okilum_shell_platform::reader_welcome::compose;
pub(crate) use okilum_shell_platform::reader_welcome::{
    install, visible_rows, EntryEscape, EntryFirst, EntryFocusNext, EntryFocusPrevious, EntryLast,
    EntryNewFile, EntryNext, EntryOpen, EntryPageDown, EntryPageUp, EntryPrevious, EntryRemove,
    Launch, OpenRecent, View, WelcomeEntry,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn launch_shortcut(action: Launch, cx: &App) -> Option<String> {
    match action {
        Launch::OpenFolder => super::reader_shortcuts::shortcut(&reader_open::OpenFolder, cx)
            .or_else(|| Some(Os::CURRENT.shortcut("secondary-shift-o"))),
        Launch::OpenFile => super::reader_shortcuts::shortcut(&reader_open::OpenFile, cx)
            .or_else(|| Some(Os::CURRENT.shortcut("secondary-o"))),
        Launch::NewFile => {
            let entry = super::reader_shortcuts::shortcut(&EntryNewFile, cx)
                .unwrap_or_else(|| Os::CURRENT.shortcut("secondary-n"));
            match super::reader_shortcuts::shortcut(&super::NewUntitled, cx) {
                Some(global) if global != entry => Some(format!("{entry} / {global}")),
                _ => Some(entry),
            }
        }
        _ => None,
    }
}

impl WelcomeEntry for Entry {
    fn view(&self) -> &View {
        &self.view
    }

    fn view_mut(&mut self) -> &mut View {
        &mut self.view
    }

    fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    fn drafts(&self) -> &[super::reader_untitled::Listed] {
        &self.state.listing.drafts
    }

    fn archived_drafts(&self) -> &[super::reader_untitled::Listed] {
        &self.state.listing.archived_drafts
    }

    fn last_opened(&self, root: &Path) -> Option<u64> {
        self.state.listing.last_opened.get(root).copied()
    }

    fn default_root(&self) -> Option<&Path> {
        self.state.listing.default_root.as_deref()
    }

    fn status(&self, root: &Path) -> Option<&Status> {
        self.state.status.get(root)
    }

    fn unavailable(&self, root: &Path) -> Option<&Unavailable> {
        self.state.unavailable(root)
    }

    fn notice_text(&self) -> Option<&str> {
        self.state
            .notice
            .as_ref()
            .map(|notice| notice.text.as_str())
    }

    fn directory(&self) -> Option<&Path> {
        self.state.directory.as_deref()
    }

    fn first_launch(&self) -> bool {
        Entry::first_launch(self)
    }

    fn entry_window(cx: &App) -> Option<AnyWindowHandle> {
        cx.global::<Startup>().entry_window()
    }

    fn version_line() -> String {
        format!(
            "Version {} · {}{}",
            env!("OKILUM_RELEASE_VERSION"),
            crate::updater::channel(),
            crate::version_info::test_build_part()
        )
    }

    fn header_height() -> f32 {
        super::READER_HEADER_HEIGHT
    }

    fn launch_shortcut(action: Launch, cx: &App) -> Option<String> {
        launch_shortcut(action, cx)
    }

    fn run_launch(action: Launch, window: &mut Window, cx: &mut App) {
        match action {
            Launch::OpenFolder => window.dispatch_action(Box::new(reader_open::OpenFolder), cx),
            Launch::OpenFile => window.dispatch_action(Box::new(reader_open::OpenFile), cx),
            Launch::NewFile => super::reader_startup::new_file(cx),
            Launch::NewVault => window.dispatch_action(Box::new(reader_open::NewVault), cx),
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            Launch::Sync => super::reader_settings::show_sync_pairing(window, cx),
        }
    }

    fn dispatch_new_untitled(window: &mut Window, cx: &mut App) {
        window.dispatch_action(Box::new(super::NewUntitled), cx);
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    fn show_sync_pairing(window: &mut Window, cx: &mut App) {
        super::reader_settings::show_sync_pairing(window, cx);
    }

    fn push_toast(
        notification: Notification,
        duration: Option<Duration>,
        window: &mut Window,
        cx: &mut App,
    ) {
        reader_toast::push(notification, duration, window, cx);
    }

    fn reveal_path(path: &Path, window: &mut Window, cx: &mut App) {
        reader_files::reveal(path, window, cx);
    }

    fn confirm_discard_from_start_screen(
        session: PathBuf,
        file: PathBuf,
        window: &mut Window,
        cx: &mut App,
    ) {
        super::reader_untitled::discard::confirm_from_start_screen(session, file, window, cx);
    }

    fn archived_drafts_menu(
        button: Button,
        session: PathBuf,
        archived: &[super::reader_untitled::Listed],
    ) -> AnyElement {
        super::reader_untitled::archive::menu(button, session, archived).into_any_element()
    }

    fn rows(&self, cx: &App) -> Vec<Row> {
        Entry::rows(self, cx)
    }

    fn open_row(&mut self, row: Row, cx: &mut Context<Self>) {
        Entry::open_row(self, row, cx);
    }

    fn try_again(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        Entry::try_again(self, root, cx);
    }

    fn locate(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        Entry::locate(self, root, cx);
    }

    fn remove(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        Entry::remove(self, root, cx);
    }

    fn undo_remove(&mut self, root: PathBuf, index: usize, cx: &mut Context<Self>) {
        Entry::undo_remove(self, root, index, cx);
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        Entry::clear(self, cx);
    }
}

impl Entry {
    #[cfg(all(feature = "reader-test-support", not(test)))]
    pub(crate) fn set_query(&mut self, query: String, cx: &mut Context<Self>) {
        okilum_shell_platform::reader_welcome::set_query(self, query, cx);
    }

    #[cfg(all(feature = "reader-test-support", not(test)))]
    pub(crate) fn open_nth(&mut self, number: usize, window: &mut Window, cx: &mut Context<Self>) {
        okilum_shell_platform::reader_welcome::open_nth(self, number, window, cx);
    }

    #[cfg(all(feature = "reader-test-support", not(test)))]
    pub(crate) fn confirm_discard(
        &mut self,
        file: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        okilum_shell_platform::reader_welcome::confirm_discard(self, file, window, cx);
    }
}

impl Render for Entry {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        okilum_shell_platform::reader_welcome::render_entry(self, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui::*` brings its own `test`, which `#[gpui::test]` expands into.
    use ::core::prelude::v1::test;

    #[gpui::test]
    fn issue3458_start_screen_shows_new_scratch_shortcut(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            crate::reader_open::install(cx);
        });
        let shown = cx.read(|cx| launch_shortcut(Launch::NewFile, cx));
        let expected = format!(
            "{} / {}",
            Os::CURRENT.shortcut("secondary-n"),
            Os::CURRENT.shortcut(reader_open::NEW_SCRATCH_KEY)
        );
        assert_eq!(shown.as_deref(), Some(expected.as_str()));
    }
}
