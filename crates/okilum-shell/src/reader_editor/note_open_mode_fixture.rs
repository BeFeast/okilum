//! Fixture entry points for the note open mode integration harness
//! (`tests/reader_editor_note_open_mode.rs`, #3981, epic #3241). Compiled only
//! into the `reader-test-support` library; `Reader` stays private to the app
//! and is reached through `NoteOpenModeReader`.
use crate::{reader_features, reader_layout, reader_ui_state, Opts, Reader};
use gpui::{App, AppContext, Entity, EntityInputHandler, TestAppContext, VisualTestContext};
use gpui_component::{input::EditorState, Root};
use std::ops::Range;
use std::path::{Path, PathBuf};

pub use okilum_shell_kit::reader_ui_state::NoteOpenMode;

/// Snapshot of the active source editor's ownership and save state.
#[derive(Debug)]
pub struct EditingSnapshot {
    pub path: PathBuf,
    pub value: String,
    pub owns_lock: bool,
    pub dirty: bool,
    pub has_pending_revision: bool,
    pub save_pending: bool,
    pub autosaving: bool,
    pub recovery_pending: bool,
    pub save_failed: bool,
}

/// Handle around a private `Reader` entity for note open mode tests.
pub struct NoteOpenModeReader {
    entity: Entity<Reader>,
}

/// Installs test globals, key bindings, UI state and optional default open mode.
pub fn init(state: &Path, mode: Option<NoteOpenMode>, cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    reader_features::test_init(cx);
    crate::bind_keys(cx);
    reader_ui_state::install(state, cx);
    if let Some(mode) = mode {
        reader_ui_state::set_note_open_mode(mode, cx);
        reader_ui_state::flush(cx);
    }
}

/// Current default note open mode.
pub fn note_open_mode(cx: &App) -> NoteOpenMode {
    reader_ui_state::note_open_mode(cx)
}

/// Changes the default note open mode.
pub fn set_note_open_mode(mode: NoteOpenMode, cx: &mut App) {
    reader_ui_state::set_note_open_mode(mode, cx);
}

/// Saved `(note, source)` from the persisted layout for `root`.
pub fn saved_layout(root: &Path, cx: &App) -> (String, bool) {
    let (layout, _) = reader_ui_state::layout(root, cx).unwrap();
    (layout.note, layout.source)
}

impl NoteOpenModeReader {
    /// Opens a Reader window over `vault`, optionally naming `note`, with both
    /// side panels closed as in unit tests (#321).
    pub fn open<'a>(
        vault: PathBuf,
        note: Option<&str>,
        index_dir: PathBuf,
        session_directory: PathBuf,
        cx: &'a mut TestAppContext,
    ) -> (Self, &'a mut VisualTestContext) {
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                let mut reader = Reader::new(
                    Opts {
                        vault: Some(vault),
                        note: note.map(Into::into),
                        index_dir: Some(index_dir),
                        session_directory: Some(session_directory),
                        ..Default::default()
                    },
                    window,
                    cx,
                );
                reader.panels = reader_layout::Panels::default();
                reader
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        visual.run_until_parked();
        (
            Self {
                entity: reader.unwrap(),
            },
            visual,
        )
    }

    pub fn open_note(&self, rel: &str, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.open_note(rel, None, window, cx));
        visual.run_until_parked();
    }

    pub fn toggle_source(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.toggle_source(window, cx));
    }

    pub fn set_live_preview(&self, on: bool, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.set_live_preview(on, window, cx));
    }

    pub fn source_live_preview(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |r, _| r.source_live_preview())
    }

    pub fn new_note(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.new_note(None, window, cx));
    }

    pub fn selected_file(&self, visual: &VisualTestContext) -> String {
        self.entity
            .read_with(visual, |r, _| r.selected_file().to_owned())
    }

    pub fn current_rel(&self, visual: &VisualTestContext) -> String {
        self.entity
            .read_with(visual, |r, _| r.pane.current_rel.clone())
    }

    pub fn vault_root(&self, visual: &VisualTestContext) -> PathBuf {
        self.entity.read_with(visual, |r, _| r.vault_root.clone())
    }

    pub fn has_file_preview(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |r, _| r.pane.file_preview.is_some())
    }

    pub fn link_notice(&self, visual: &VisualTestContext) -> Option<String> {
        self.entity
            .read_with(visual, |r, _| r.link_notice.as_ref().map(|n| n.to_string()))
    }

    pub fn note_source_contains(&self, needle: &str, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |r, _| r.pane.note_source.contains(needle))
    }

    pub fn editing_snapshot(&self, visual: &VisualTestContext) -> Option<EditingSnapshot> {
        self.entity.read_with(visual, |r, cx| {
            r.pane.editing.as_ref().map(|editing| EditingSnapshot {
                path: editing.store.path().to_owned(),
                value: editing.input.read(cx).value().to_string(),
                owns_lock: editing.store.owns_lock(),
                dirty: editing.store.dirty(),
                has_pending_revision: editing.store.has_pending_revision(),
                save_pending: editing.save_pending,
                autosaving: editing.autosaving.is_some(),
                recovery_pending: editing.recovery_pending.is_some(),
                save_failed: editing.save_failed,
            })
        })
    }

    pub fn editing_input(&self, visual: &VisualTestContext) -> Option<Entity<EditorState>> {
        self.entity.read_with(visual, |r, _| {
            r.pane.editing.as_ref().map(|e| e.input.clone())
        })
    }

    /// Inserts `text` at 0..0 and immediately blurs + saves in the same UI turn.
    pub fn type_then_blur(&self, text: &str, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |r, window, cx| {
            let input = r.pane.editing.as_ref().unwrap().input.clone();
            input.update(cx, |input, cx| {
                input.replace_text_in_range(Some(0..0), text, window, cx)
            });
            r.tree_focus.focus(window, cx);
            r.save_source_in_background(window, cx);
        });
        visual.run_until_parked();
    }

    /// Inserts `text` at 0..0 and immediately triggers a watcher refresh in the
    /// same UI turn.
    pub fn type_then_watcher_refresh(&self, text: &str, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |r, window, cx| {
            let input = r.pane.editing.as_ref().unwrap().input.clone();
            input.update(cx, |input, cx| {
                input.replace_text_in_range(Some(0..0), text, window, cx)
            });
            r.refresh_source_in_background(window, cx);
        });
        visual.run_until_parked();
    }

    pub fn save_source_in_background(&self, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |r, window, cx| {
            r.save_source_in_background(window, cx)
        });
    }

    pub fn replace_clean_source(&self, text: String, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |r, window, cx| {
            r.pane
                .editing
                .as_mut()
                .unwrap()
                .replace_clean_source(text, window, cx);
        });
    }

    pub fn replace_text_and_save(
        &self,
        range: Range<usize>,
        text: &str,
        visual: &mut VisualTestContext,
    ) {
        self.entity.update_in(visual, |r, window, cx| {
            let input = r.pane.editing.as_ref().unwrap().input.clone();
            input.update(cx, |i, cx| {
                i.replace_text_in_range(Some(range), text, window, cx)
            });
            r.save_source_in_background(window, cx);
        });
    }

    pub fn read_scroll_block(&self, visual: &VisualTestContext) -> usize {
        self.entity.read_with(visual, |r, cx| {
            r.pane
                .navigation
                .pending_landing
                .unwrap_or_else(|| r.pane.content.read(cx).list_state().logical_scroll_top())
                .item_ix
        })
    }
}
