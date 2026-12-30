//! Fixture entry points for the #2957 focus integration harnesses
//! (`tests/reader.rs` (`issue2957_focus_kept_tests`) #3987, `tests/reader.rs` (`issue2957_tests`) #3999,
//! epic #3241). Compiled only into the `reader-test-support` library;
//! `Reader` stays private to the app and is reached through the narrow handle
//! below.
use super::*;
use gpui::{TestAppContext, VisualTestContext};

pub use okilum_shell_kit::reader_actions::{
    MaximizeNote, BACKLINKS_KEY, MAXIMIZE_NOTE_KEY, NOTE_WIDTH_KEY,
};
pub use okilum_shell_kit::reader_layout::Panel;

/// Installs the app's test globals and key bindings and the UI state store
/// under `state`, with JSON files opening in the Formatted view.
pub fn init(state: &Path, cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    crate::reader_features::test_init(cx);
    crate::bind_keys(cx);
    reader_ui_state::install(state, cx);
    reader_ui_state::set_code_view("json", reader_code_file::View::Formatted, cx);
}

/// The UI state's «full note width» setting.
pub fn full_note_width(cx: &App) -> bool {
    reader_ui_state::full_note_width(cx)
}

#[derive(Clone)]
pub struct FocusReader {
    entity: Entity<Reader>,
}

impl FocusReader {
    pub fn open<'a>(
        cx: &'a mut TestAppContext,
        vault: PathBuf,
        note: &str,
        session_directory: PathBuf,
        index_dir: PathBuf,
    ) -> (Self, &'a mut VisualTestContext) {
        Self::open_with_note(
            cx,
            vault,
            Some(note.to_owned()),
            session_directory,
            index_dir,
        )
    }

    pub fn open_empty(
        cx: &mut TestAppContext,
        vault: PathBuf,
        session_directory: PathBuf,
        index_dir: PathBuf,
    ) -> (Self, &mut VisualTestContext) {
        Self::open_with_note(cx, vault, None, session_directory, index_dir)
    }

    fn open_with_note(
        cx: &mut TestAppContext,
        vault: PathBuf,
        note: Option<String>,
        session_directory: PathBuf,
        index_dir: PathBuf,
    ) -> (Self, &mut VisualTestContext) {
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                let mut reader = Reader::new(
                    Opts {
                        vault: Some(vault),
                        note,
                        session_directory: Some(session_directory),
                        index_dir: Some(index_dir),
                        ..Default::default()
                    },
                    window,
                    cx,
                );
                // The app's unit tests start with both side panels closed (#321,
                // `cfg!(not(test))` in the Reader's construction). This library is
                // built without cfg(test), so apply the same default here.
                reader.panels = reader_layout::Panels::default();
                reader
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        (
            Self {
                entity: reader.expect("Reader view was created"),
            },
            visual,
        )
    }

    pub fn open_panel(&self, panel: Panel, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            r.panels.open(panel);
            cx.notify();
        });
    }

    pub fn close_panel(&self, panel: Panel, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            r.panels.close(panel);
            cx.notify();
        });
    }

    pub fn is_overlay_layout(&self, cx: &App) -> bool {
        reader_layout::overlay(f32::from(self.entity.read(cx).body_bounds.size.width))
    }

    /// `panel` is drawn at the current body width.
    pub fn visible(&self, panel: Panel, cx: &App) -> bool {
        let r = self.entity.read(cx);
        r.panels.visible(panel, f32::from(r.body_bounds.size.width))
    }

    pub fn maximized(&self, cx: &App) -> bool {
        self.entity.read(cx).panels.maximized()
    }

    /// The query field of the header Find (the viewer's or the file editor's).
    pub fn viewer_find_input(&self, cx: &App) -> Option<Entity<InputState>> {
        Some(self.entity.read(cx).viewer_find_target(cx)?.input)
    }

    /// The note's own Find field.
    pub fn note_find_input(&self, cx: &App) -> Entity<InputState> {
        self.entity.read(cx).pane.find_input.clone()
    }

    /// The vault-relative path of the open file preview, if one is open.
    pub fn preview_rel(&self, cx: &App) -> Option<String> {
        Some(self.entity.read(cx).pane.file_preview.as_ref()?.rel.clone())
    }

    /// The open file preview is shown in the code viewer.
    pub fn preview_is_code(&self, cx: &App) -> bool {
        self.entity
            .read(cx)
            .pane
            .file_preview
            .as_ref()
            .is_some_and(|preview| preview.code.is_some())
    }

    /// The Source (Edit) editor is open.
    pub fn editing(&self, cx: &App) -> bool {
        self.entity.read(cx).pane.editing.is_some()
    }

    pub fn begin_rename(&self, path: &str, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.begin_rename(path.into(), window, cx));
    }

    /// The inline rename field, while a rename runs.
    pub fn rename_input(&self, cx: &App) -> Option<Entity<InputState>> {
        Some(self.entity.read(cx).renaming.as_ref()?.input.clone())
    }

    /// The note's rendered content holds focus.
    pub fn content_focused(&self, window: &Window, cx: &App) -> bool {
        self.entity
            .read(cx)
            .pane
            .content
            .read(cx)
            .focus_handle()
            .is_focused(window)
    }

    /// Drops the rename and focuses the note's rendered content.
    pub fn end_rename_and_focus_content(&self, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            r.renaming = None;
            let focus = r.pane.content.read(cx).focus_handle().clone();
            focus.focus(window, cx);
            cx.notify();
        });
    }

    /// Asserts that a Formatted code viewer preview is open with loaded content
    /// and not in Edit mode.
    pub fn assert_formatted_code_loaded(&self, cx: &App) {
        let r = self.entity.read(cx);
        let preview = r
            .pane
            .file_preview
            .as_ref()
            .expect("JSON opens as a file preview");
        let code = preview
            .code
            .as_ref()
            .expect("JSON opens in the code viewer");
        assert_eq!(
            code.read(cx).active_view(),
            reader_code_file::View::Formatted
        );
        assert!(code.read(cx).input().is_some(), "content loaded");
        assert!(r.pane.editing.is_none(), "read-only view, not Edit");
    }

    pub fn code_contains_focus(&self, window: &Window, cx: &App) -> bool {
        let code = self
            .entity
            .read(cx)
            .pane
            .file_preview
            .as_ref()
            .unwrap()
            .code
            .as_ref()
            .unwrap();
        code.read(cx).contains_focus(window, cx)
    }

    pub fn edit_input_focused(&self, window: &Window, cx: &App) -> bool {
        self.entity
            .read(cx)
            .pane
            .editing
            .as_ref()
            .unwrap()
            .input()
            .focus_handle(cx)
            .is_focused(window)
    }

    pub fn selected_file_is_empty(&self, cx: &App) -> bool {
        self.entity.read(cx).selected_file().is_empty()
    }

    pub fn current_rel(&self, cx: &App) -> String {
        self.entity.read(cx).selected_file().to_owned()
    }

    pub fn showing_now_feed(&self, cx: &App) -> bool {
        self.entity.read(cx).showing_now_feed()
    }

    pub fn set_now_enabled(&self, enabled: bool, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.set_now_enabled(enabled, window, cx));
    }

    pub fn refresh_now_feed(&self, cx: &mut App) {
        self.entity.update(cx, |r, cx| r.refresh_now_feed(cx));
    }

    pub fn toggle_left_mode(&self, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.toggle_left_mode(window, cx));
    }

    pub fn focus_reader(&self, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            r.focus_handle.focus(window, cx);
            cx.notify();
        });
    }
}
