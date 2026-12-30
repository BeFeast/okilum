//! Controls and observations for the More menu, the vault name menu, Tree
//! titles, batches and the project service storage view (epic #3241).
use super::*;
use gpui::{AnyElement, IntoElement as _};
use okilum_shell_kit::reader_service_storage::Storage;
use okilum_shell_kit::reader_sidebar::LeftMode;
use okilum_shell_kit::reader_tree::Tree;
use okilum_shell_text::reader_batch_ui::Step;

/// The Settings window handlers, as the app installs them.
pub fn install_settings(cx: &mut App) {
    crate::reader_settings::install(cx);
}

pub fn show_about(window: &mut Window, cx: &mut App) {
    crate::about::show_about(window, cx);
}

/// Opens a row of the Known vaults menu of `source`.
pub fn open_known_vault(source: &WeakReader, root: &Path, cx: &mut App) {
    crate::reader_vaults::open(&source.0, root, cx);
}

pub fn open_vault_in_new_window(root: PathBuf, state: PathBuf, cx: &mut App) {
    open::open_vault_in_new_window(root, state, cx);
}

impl OpenReader {
    /// This Reader's More button with its menu, without a vault.
    pub fn more_menu(&self, cx: &App) -> AnyElement {
        crate::reader_window_view::reader_more_menu(
            PathBuf::new(),
            String::new(),
            false,
            Some(self.0.read(cx).window_mode_label()),
            self.0.downgrade(),
            cx,
        )
        .into_any_element()
    }

    pub fn service_storage(
        &self,
        root: PathBuf,
        relative: String,
        state: Option<PathBuf>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Storage> {
        let owner = self.0.downgrade();
        cx.new(|cx| {
            crate::reader_service_storage::new_storage(root, relative, state, owner, window, cx)
        })
    }
}

impl<'a> ReaderView<'a> {
    pub fn backlink_title(&self, path: &str) -> Option<&'a str> {
        self.reader.backlink_titles.get(path).map(String::as_str)
    }
    pub fn tree(&self) -> &Tree {
        &self.reader.tree
    }
    pub fn note_label(&self, path: &str) -> String {
        self.reader.note_label(path)
    }
    pub fn batch_running(&self) -> bool {
        self.reader.batch.running
    }
    pub fn note_move_pending(&self) -> bool {
        self.reader.note_move_pending
    }
    pub fn trash_pending(&self) -> bool {
        self.reader.trash_pending
    }
}

impl ReaderMut<'_, '_> {
    pub fn open_notes_panel(&mut self) {
        self.reader.panels.open(crate::reader_layout::Panel::Notes);
        self.cx.notify();
    }
    pub fn show_tree(&mut self) {
        self.reader.sidebar.left_mode = LeftMode::Tree;
        self.open_notes_panel();
    }
    pub fn run_batch(&mut self, root: PathBuf, steps: Vec<Step>) -> Result<()> {
        self.reader.run_batch(root, steps, self.window, self.cx)
    }
    pub fn undo_last_trash(&mut self) {
        self.reader.undo_last_trash(self.window, self.cx);
    }
}
