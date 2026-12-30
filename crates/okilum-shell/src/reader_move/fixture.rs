//! Fixture entry points for the rename/move integration harness
//! (`tests/reader.rs` (`reader_move`), #4047, epic #3241). Compiled only into the
//! `reader-test-support` library; `Reader` stays private to the app and is
//! reached through the narrow handle below.
use super::*;
use gpui::{TestAppContext, VisualTestContext};

pub fn test_init_and_bind_keys(cx: &mut App) {
    cx.set_reduce_motion(true);
    crate::reader_features::test_init(cx);
    crate::bind_keys(cx);
}

pub fn overlay(width: f32) -> bool {
    crate::reader_layout::overlay(width)
}

#[derive(Clone)]
pub struct MoveReader {
    entity: Entity<Reader>,
}

pub struct WeakMoveReader {
    entity: WeakEntity<Reader>,
}

impl WeakMoveReader {
    pub fn is_released(&self) -> bool {
        self.entity.upgrade().is_none()
    }
}

impl MoveReader {
    pub fn open(
        cx: &mut TestAppContext,
        vault: PathBuf,
        open_path: PathBuf,
        index_dir: PathBuf,
        session_directory: PathBuf,
    ) -> (Self, &mut VisualTestContext) {
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                let mut reader = Reader::new(
                    Opts {
                        vault: Some(vault),
                        open_path: Some(open_path),
                        index_dir: Some(index_dir),
                        session_directory: Some(session_directory),
                        ..Default::default()
                    },
                    window,
                    cx,
                );
                // Match `cfg(test)` default in `Reader::new` (#321).
                reader.panels = reader_layout::Panels::default();
                reader
            });
            entity = Some(view.clone());
            Root::new(view, window, cx)
        });
        (
            Self {
                entity: entity.expect("Reader view was created"),
            },
            visual,
        )
    }

    pub fn downgrade(&self) -> WeakMoveReader {
        WeakMoveReader {
            entity: self.entity.downgrade(),
        }
    }

    pub fn read_with<R>(&self, visual: &VisualTestContext, f: impl FnOnce(&MoveRef<'_>) -> R) -> R {
        self.entity
            .read_with(visual, |reader, cx| f(&MoveRef { reader, cx }))
    }

    pub fn update<R>(
        &self,
        visual: &mut VisualTestContext,
        f: impl FnOnce(&mut MoveMut<'_, '_, '_>) -> R,
    ) -> R {
        self.entity.update_in(visual, |reader, window, cx| {
            f(&mut MoveMut { reader, window, cx })
        })
    }
}

pub struct MoveRef<'a> {
    reader: &'a Reader,
    cx: &'a App,
}

impl MoveRef<'_> {
    pub fn renaming_value(&self) -> Option<String> {
        self.reader
            .renaming
            .as_ref()
            .map(|r| r.input.read(self.cx).value().to_string())
    }
    pub fn creation_value(&self) -> Option<String> {
        self.reader
            .creation
            .as_ref()
            .map(|c| c.input.read(self.cx).value().to_string())
    }
    pub fn is_renaming(&self) -> bool {
        self.reader.renaming.is_some()
    }
    pub fn renaming_in_header(&self) -> bool {
        self.reader.renaming.as_ref().is_some_and(|r| r.in_header)
    }
    pub fn renaming_directory(&self) -> bool {
        self.reader.renaming.as_ref().is_some_and(|r| r.directory)
    }
    pub fn renaming_error(&self) -> Option<&str> {
        self.reader
            .renaming
            .as_ref()
            .and_then(|r| r.error.as_deref())
    }
    pub fn note_move_pending(&self) -> bool {
        self.reader.note_move_pending
    }
    pub fn trash_pending(&self) -> bool {
        self.reader.trash_pending
    }
    pub fn current_rel(&self) -> &str {
        &self.reader.pane.current_rel
    }
    pub fn current_title(&self) -> &str {
        &self.reader.pane.current_title
    }
    pub fn note_source(&self) -> &str {
        &self.reader.pane.note_source
    }
    pub fn selected_file(&self) -> &str {
        self.reader.selected_file()
    }
    pub fn editing(&self) -> bool {
        self.reader.pane.editing.is_some()
    }
    pub fn has_file_preview(&self) -> bool {
        self.reader.pane.file_preview.is_some()
    }
    pub fn link_notice(&self) -> Option<&str> {
        self.reader.link_notice.as_deref()
    }
    pub fn loading_generation(&self) -> Option<u64> {
        self.reader.loading.as_ref().map(|l| l.generation)
    }
    pub fn has_vault_note(&self, path: &str) -> bool {
        self.reader.vault.notes.iter().any(|n| n.path == path)
    }
    pub fn tree_cursor(&self) -> Option<&str> {
        self.reader.tree.cursor.as_deref()
    }
    pub fn tree_row_expanded(&self, path: &str) -> Option<bool> {
        self.reader
            .tree
            .rows
            .iter()
            .find(|row| row.path == path)
            .map(|row| row.expanded)
    }
}

pub struct MoveMut<'a, 'b, 'c> {
    reader: &'a mut Reader,
    window: &'b mut Window,
    cx: &'a mut Context<'c, Reader>,
}

impl MoveMut<'_, '_, '_> {
    pub fn current_rel(&self) -> String {
        self.reader.pane.current_rel.clone()
    }
    pub fn is_renaming(&self) -> bool {
        self.reader.renaming.is_some()
    }
    pub fn renaming_error(&self) -> Option<String> {
        self.reader.renaming.as_ref().and_then(|r| r.error.clone())
    }
    pub fn note_move_pending(&self) -> bool {
        self.reader.note_move_pending
    }
    pub fn link_notice(&self) -> Option<String> {
        self.reader.link_notice.as_deref().map(str::to_owned)
    }
    pub fn clear_link_notice(&mut self) {
        self.reader.link_notice = None;
    }
    pub fn tree_cursor(&self) -> Option<String> {
        self.reader.tree.cursor.clone()
    }
    pub fn tree_focused(&self) -> bool {
        self.reader.tree_focus.is_focused(self.window)
    }
    pub fn content_focused(&self) -> bool {
        self.reader
            .pane
            .content
            .read(self.cx)
            .focus_handle()
            .is_focused(self.window)
    }
    pub fn notes_panel_visible(&self, width: f32) -> bool {
        self.reader
            .panels
            .visible(crate::reader_layout::Panel::Notes, width)
    }
    pub fn close_notes_panel(&mut self) {
        self.reader
            .close_panel(crate::reader_layout::Panel::Notes, self.window, self.cx);
    }
    pub fn focus_tree(&mut self) {
        self.reader.tree_focus.focus(self.window, self.cx);
    }
    pub fn begin_rename(&mut self, path: String) {
        self.reader.begin_rename(path, self.window, self.cx);
    }
    pub fn new_note(&mut self, folder: Option<&str>) {
        self.reader.new_note(folder, self.window, self.cx);
    }
    pub fn reveal_in_tree(&mut self, path: &str) {
        self.reader.reveal_in_tree(path, self.window, self.cx);
    }
    pub fn show_empty_vault(&mut self) {
        self.reader.show_empty_vault(self.window, self.cx);
    }
    pub fn rename_note_title(&mut self) {
        self.reader.rename_note_title(self.window, self.cx);
    }
    pub fn rename_note(&mut self) {
        self.reader.rename_note(self.window, self.cx);
    }
    pub fn set_rename_value(&mut self, value: &str) {
        let input = self
            .reader
            .renaming
            .as_ref()
            .expect("rename active")
            .input
            .clone();
        input.update(self.cx, |input, cx| input.set_value(value, self.window, cx));
    }
    pub fn rename_input_focused(&self) -> Option<bool> {
        self.reader.renaming.as_ref().map(|r| {
            r.input
                .read(self.cx)
                .focus_handle(self.cx)
                .is_focused(self.window)
        })
    }
    pub fn commit_rename(&mut self) {
        self.reader.commit_rename(self.window, self.cx);
    }
    pub fn cancel_rename(&mut self) {
        self.reader.cancel_rename(self.window, self.cx);
    }
    pub fn toggle_source(&mut self) {
        self.reader.toggle_source(self.window, self.cx);
    }
    pub fn save_source(&mut self) -> bool {
        self.reader.save_source(self.cx)
    }
    pub fn clear_move_index(&mut self) {
        self.reader.move_index = None;
    }
    pub fn set_tree_subtree(&mut self, path: &str, expanded: bool) {
        self.reader.tree.set_subtree(path, expanded);
        self.cx.notify();
    }
    pub fn focus_editing_input(&mut self) {
        let input = self
            .reader
            .pane
            .editing
            .as_ref()
            .expect("editing active")
            .test_input();
        input.update(self.cx, |input, cx| input.focus(self.window, cx));
    }
    pub fn preview_file(&mut self, path: &str) {
        self.reader.preview_file(path, self.window, self.cx);
    }
}
