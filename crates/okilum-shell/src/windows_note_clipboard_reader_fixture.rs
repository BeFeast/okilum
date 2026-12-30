//! Fixture entry points for `tests/reader.rs` (`windows_note_clipboard_reader_tests`) (#3988,
//! epic #3241). Compiled only into the `reader-test-support` library; `Reader`
//! stays private to the app and is reached through `ClipboardReader`.
use crate::{note_paste::PasteOutbox, reader_features, reader_layout, Opts, Reader};
use gpui::{App, AppContext, Entity, TestAppContext, VisualTestContext, Window};
use gpui_component::input::EditorState;
use gpui_component::Root;
use std::path::PathBuf;

/// Installs the app's test globals and key bindings.
pub fn init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    reader_features::test_init(cx);
    crate::bind_keys(cx);
}

/// Handle around a private `Reader` entity for the clipboard paste tests.
pub struct ClipboardReader {
    entity: Entity<Reader>,
}

impl ClipboardReader {
    /// Opens a Reader window over `vault` at the absolute `open_path`.
    pub fn open(
        vault: PathBuf,
        open_path: PathBuf,
        index_dir: PathBuf,
        session_directory: PathBuf,
        cx: &mut TestAppContext,
    ) -> (Self, &mut VisualTestContext) {
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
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
                // Side panels start closed, as in the app's unit tests (#321).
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

    pub fn toggle_source(&self, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |r, cx| r.toggle_source(window, cx));
    }

    pub fn toggle_live_preview(&self, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.toggle_live_preview(window, cx));
    }

    pub fn live_preview_shown(&self, cx: &App) -> bool {
        self.entity.read(cx).live_preview_shown()
    }

    pub fn source_input(&self, cx: &App) -> Option<Entity<EditorState>> {
        self.entity.read(cx).source_input()
    }

    pub fn source_paste_outbox(&self, cx: &App) -> PasteOutbox {
        self.entity.read(cx).source_paste_outbox()
    }

    pub fn save_source(&self, cx: &mut App) -> bool {
        self.entity.update(cx, |r, cx| r.save_source(cx))
    }

    pub fn live_host(
        &self,
        cx: &App,
    ) -> Option<Entity<okilum_shell_editor::live_preview_host::LivePreviewHost>> {
        self.entity
            .read(cx)
            .pane
            .editing
            .as_ref()
            .map(|e| e.live_host.clone())
    }

    pub fn open_note(&self, rel: &str, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.open_note(rel, None, window, cx));
    }
}
