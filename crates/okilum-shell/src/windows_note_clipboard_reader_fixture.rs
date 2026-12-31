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

    /// Start a tracked pending paste backed by the real `paste_jobs::Target`
    /// and `Editing::paste_order`, so tests call the real `insert_at_anchor`.
    pub fn begin_pending_paste(
        &self,
        input: Entity<EditorState>,
        track: bool,
        cx: &mut App,
    ) -> PendingPaste {
        let anchor = {
            let state = input.read(cx);
            crate::note_paste::anchor::Anchor::at(state.value().as_ref(), state.cursor())
        };
        let target = self.entity.update(cx, |reader, cx| {
            let mut target = reader.paste_target(input.clone(), cx);
            if let Some(editing) = reader.pane.editing.as_ref().filter(|e| e.input() == &input) {
                let order = editing.paste_order.clone();
                target.place = Some(crate::note_paste::copy_place::CopyPlace::start(
                    &input, order, track, cx,
                ));
            }
            target
        });
        PendingPaste {
            input,
            target,
            anchor,
        }
    }
}

/// Real pending background paste handle for integration tests; delegates
/// insertion directly to `reader_editor::paste_jobs::insert_at_anchor`.
pub struct PendingPaste {
    input: Entity<EditorState>,
    target: crate::reader_editor::paste_jobs::Target,
    anchor: crate::note_paste::anchor::Anchor,
}

impl PendingPaste {
    /// Insert via the real production `paste_jobs::insert_at_anchor`.
    pub fn insert(
        &self,
        text: &str,
        block: bool,
        markdown: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        crate::reader_editor::paste_jobs::insert_at_anchor(
            &self.target,
            &self.anchor,
            text,
            block,
            markdown,
            window,
            cx,
        )
        .is_ok()
    }

    /// Insert via the real `paste_jobs::insert_at_anchor` with `place = None`
    /// (exact `main` baseline behavior).
    pub fn insert_as_main(
        &self,
        text: &str,
        block: bool,
        markdown: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let mut baseline = self.target.clone();
        baseline.place = None;
        crate::reader_editor::paste_jobs::insert_at_anchor(
            &baseline,
            &self.anchor,
            text,
            block,
            markdown,
            window,
            cx,
        )
        .is_ok()
    }

    pub fn resolved_place(&self, cx: &App) -> crate::note_paste::copy_place::Place {
        let state = self.input.read(cx);
        let text = state.value().to_string();
        self.target
            .place
            .as_ref()
            .map_or(crate::note_paste::copy_place::Place::Search, |p| {
                p.resolve(state, &text, cx)
            })
    }

    pub fn tracked_revision(&self) -> Option<u64> {
        self.target.place.as_ref().map(|p| p.tracked_revision())
    }
}
