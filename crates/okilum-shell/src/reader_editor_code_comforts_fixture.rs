//! Fixture entry points for `tests/reader.rs` (`reader_editor::code_comforts`) (#4086, epic #3241).
//! Compiled only into the `reader-test-support` library; `Reader` stays private
//! to the app and is reached through `CodeComfortsNote`.
//!
//! `open` installs `UnitTestDefaults` so Readers start with the same
//! `cfg(test)` defaults as the former in-app suite.
use crate::{bind_keys, reader_window_state, Opts, Reader};
use gpui::{Action, App, AppContext as _, Entity, TestAppContext, VisualTestContext, Window};
use gpui_component::input::EditorState;
use gpui_component::Root;
use std::time::Duration;

pub const IME_SETTLE: Duration = Reader::CODE_COMFORTS_IME_SETTLE;

pub fn toggle_code_comment_action() -> Box<dyn Action> {
    Reader::toggle_code_comment_action()
}

pub struct CodeComfortsNote {
    reader: Entity<Reader>,
    pub input: Entity<EditorState>,
    _directory: tempfile::TempDir,
}

impl CodeComfortsNote {
    pub fn open(cx: &mut TestAppContext) -> (Self, &mut VisualTestContext) {
        cx.update(|cx| {
            assert!(
                okilum_write_authority::test_isolation::active(),
                "the harness runs only inside write-authority test isolation"
            );
            cx.set_global(reader_window_state::UnitTestDefaults);
            gpui_component::init(cx);
            bind_keys(cx);
        });
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("note.md"), "\n").unwrap();
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        open_path: Some(root.join("note.md")),
                        index_dir: Some(directory.path().join("index")),
                        session_directory: Some(directory.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| r.toggle_source(window, cx));
        visual.run_until_parked();
        let input = reader.read_with(visual, |r, _| r.source_input().unwrap());
        (
            Self {
                reader,
                input,
                _directory: directory,
            },
            visual,
        )
    }

    pub fn clear_code_indentation(&self, cx: &mut App) {
        self.reader
            .update(cx, |reader, _| reader.clear_code_indentation());
    }

    pub fn set_live_preview(&self, enabled: bool, window: &mut Window, cx: &mut App) {
        self.reader
            .update(cx, |r, cx| r.set_live_preview(enabled, window, cx));
    }

    pub fn live_preview_enabled(&self, cx: &App) -> bool {
        self.reader.read(cx).source_live_preview()
    }

    pub fn shortcut_sheet_open(&self, cx: &App) -> bool {
        self.reader.read(cx).shortcut_sheet.open
    }
}
