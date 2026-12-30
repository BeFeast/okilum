//! Fixture entry points for the untitled draft integration harness
//! (`tests/reader.rs` (`reader_untitled`), #4008, epic #3241). Compiled only into the
//! `reader-test-support` library; `Reader` stays private to the app and is
//! reached through the narrow handle below.
use super::*;
use gpui::{TestAppContext, VisualTestContext};
use okilum_shell_kit::quick_open::NavEntry;

/// The primary New scratch shortcut (#3458).
pub const NEW_SCRATCH_KEY: &str = crate::reader_open::NEW_SCRATCH_KEY;

/// Installs the app's test globals and key bindings, as the app's own unit
/// tests do.
pub fn test_init_and_bind_keys(cx: &mut App) {
    crate::reader_features::test_init(cx);
    crate::bind_keys(cx);
}

/// Installs the open-Reader registry that the vault opener uses.
pub fn install_reader_registry(cx: &mut App) {
    crate::reader_open::install(cx);
}

/// The sidebar's clock (Unix seconds).
pub fn sidebar_now() -> u64 {
    reader_sidebar::now()
}

/// The vault-relative path of today's note with the default settings.
pub fn todays_note() -> PathBuf {
    okilum_core::daily_notes::Settings::default()
        .relative_path(crate::reader_daily_notes::now())
        .unwrap()
}

/// A Reader window opened by [`UntitledReader::open`].
#[derive(Clone)]
pub struct UntitledReader {
    entity: Entity<Reader>,
}

impl UntitledReader {
    /// Opens `file` on its own with `session` as the app state directory.
    pub fn open<'a>(
        cx: &'a mut TestAppContext,
        file: &Path,
        session: &Path,
    ) -> (Self, &'a mut VisualTestContext) {
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                let mut reader = Reader::new(
                    Opts {
                        open_path: Some(file.to_path_buf()),
                        session_directory: Some(session.to_path_buf()),
                        ..Default::default()
                    },
                    window,
                    cx,
                );
                // The app's unit tests start with both side panels closed (#321,
                // `cfg!(not(test))` in `Reader::new`); this library is built
                // without cfg(test), so apply the same default here.
                reader.panels = reader_layout::Panels::default();
                reader
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        (
            Self {
                entity: entity.expect("Reader view was created"),
            },
            visual,
        )
    }

    pub fn read_with<R>(
        &self,
        visual: &VisualTestContext,
        f: impl FnOnce(&UntitledRef<'_>) -> R,
    ) -> R {
        self.entity
            .read_with(visual, |reader, cx| f(&UntitledRef { reader, cx }))
    }

    pub fn update<R>(
        &self,
        visual: &mut VisualTestContext,
        f: impl FnOnce(&mut UntitledMut<'_, '_>) -> R,
    ) -> R {
        self.entity.update_in(visual, |reader, window, cx| {
            f(&mut UntitledMut { reader, window, cx })
        })
    }
}

/// Read access to the Reader state the untitled draft tests assert.
pub struct UntitledRef<'a> {
    reader: &'a Reader,
    cx: &'a App,
}

impl UntitledRef<'_> {
    pub fn current_draft(&self) -> Option<PathBuf> {
        self.reader.current_draft()
    }
    pub fn editing(&self) -> bool {
        self.reader.pane.editing.is_some()
    }
    pub fn source_text(&self) -> Option<String> {
        self.reader.source_text(self.cx)
    }
    pub fn vault_root(&self) -> &Path {
        &self.reader.vault_root
    }
    pub fn current_rel(&self) -> &str {
        &self.reader.pane.current_rel
    }
    pub fn selected_file(&self) -> &str {
        self.reader.selected_file()
    }
    pub fn note_source(&self) -> &str {
        &self.reader.pane.note_source
    }
    pub fn single_file(&self) -> bool {
        self.reader.single_file
    }
    /// Whether a load is running, if one was started.
    pub fn loading_active(&self) -> Option<bool> {
        self.reader.loading.as_ref().map(|loading| loading.active)
    }
    pub fn link_notice(&self) -> Option<&str> {
        self.reader.link_notice.as_deref()
    }
    pub fn recent_gallery_entries(&self) -> Vec<NavEntry> {
        self.reader.recent_gallery_entries()
    }
    pub fn gallery_selection(&self) -> Option<String> {
        self.reader.recent_switcher.gallery_selection(self.cx)
    }
    pub fn has_deleted_note(&self) -> bool {
        self.reader.pane.deleted_note.is_some()
    }
    pub fn left_deleted_note(&self) -> bool {
        self.reader.left_deleted_note()
    }
    pub fn watcher_generation(&self) -> u64 {
        self.reader.watcher_generation
    }
    pub fn preparation_generation(&self) -> u64 {
        self.reader.pane.navigation.preparation_generation
    }
    pub fn type_picker(&self) -> Option<Entity<types::TypePicker>> {
        self.reader.open_drafts.type_picker.clone()
    }
    /// The folder of the open «New …» field, if any.
    pub fn creation_folder(&self) -> Option<&str> {
        Some(self.reader.creation.as_ref()?.folder.as_str())
    }
    pub fn selected_creation_folder(&self) -> Option<String> {
        self.reader.tree.selected_creation_folder()
    }
}

/// Mutable access to a Reader inside its window, for test actions.
pub struct UntitledMut<'a, 'w> {
    reader: &'a mut Reader,
    window: &'a mut Window,
    cx: &'a mut Context<'w, Reader>,
}

impl UntitledMut<'_, '_> {
    pub fn view(&self) -> UntitledRef<'_> {
        UntitledRef {
            reader: &*self.reader,
            cx: self.cx,
        }
    }
    pub fn new_untitled(&mut self) {
        self.reader.new_untitled(self.window, self.cx);
    }
    pub fn open_daily_note(&mut self) {
        self.reader.open_daily_note(self.window, self.cx);
    }
    pub fn remove_window(&mut self) {
        self.window.remove_window();
    }
    pub fn toggle_recent_gallery(&mut self) {
        self.reader.toggle_recent_gallery(self.window, self.cx);
    }
    pub fn focus(&mut self) {
        self.reader.focus_handle.focus(self.window, self.cx);
    }
    pub fn change_draft_type(&mut self, kind: &'static types::DraftType) {
        self.reader.change_draft_type(kind, self.window, self.cx);
    }
    pub fn choose_draft_type(&mut self) {
        self.reader.choose_draft_type(self.window, self.cx);
    }
    pub fn save_draft_as(&mut self) {
        self.reader.save_draft_as(self.window, self.cx);
    }
    pub fn release_draft_editor(&mut self, file: &Path) -> bool {
        self.reader.release_draft_editor(file, self.cx)
    }
    /// Starts loading `file` on its own, as Recent does.
    pub fn open_single_file(&mut self, file: PathBuf) {
        self.reader.start_loading(
            Opts {
                open_path: Some(file),
                single_file: true,
                ..Default::default()
            },
            self.window,
            self.cx,
        );
    }
    /// Checks the note on screen against the disk with no unsaved sources.
    pub fn track_deleted_note(&mut self) -> bool {
        self.reader.track_deleted_note(&Default::default(), self.cx)
    }
    pub fn load_quick_folder(&mut self, folder: &str) {
        self.reader.load_quick_folder(folder.into(), self.cx);
    }
    pub fn open_note(&mut self, rel: &str) {
        self.reader.open_note(rel, None, self.window, self.cx);
    }
    pub fn set_tree_cursor(&mut self, cursor: Option<String>) {
        self.reader.tree.cursor = cursor;
    }
    pub fn new_note(&mut self, folder: Option<&str>) {
        self.reader.new_note(folder, self.window, self.cx);
    }
    pub fn new_folder(&mut self) {
        self.reader.new_folder(None, self.window, self.cx);
    }
    pub fn cancel_creation(&mut self) {
        self.reader.cancel_creation(self.window, self.cx);
    }
    pub fn set_creation_input(&mut self, value: &str) {
        let input = self
            .reader
            .creation
            .as_ref()
            .expect("the «New …» field is open")
            .input
            .clone();
        input.update(self.cx, |input, cx| input.set_value(value, self.window, cx));
    }
}
