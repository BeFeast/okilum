//! Fixture entry points for `tests/reader.rs` (`reader_split`) (#3988, epic #3241).
//! Compiled only into the `reader-test-support` library; `Reader` stays private
//! to the app and is reached through a narrow handle.
use crate::{reader_features, reader_layout, Opts, Reader};
use gpui::{App, AppContext, Bounds, Entity, Pixels, TestAppContext, VisualTestContext, Window};
use gpui_component::text::TextViewState;
use gpui_component::Root;
use std::path::PathBuf;

/// Installs the app's test globals, as the app's unit tests did.
pub fn test_init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    reader_features::test_init(cx);
}

/// Installs the app's key bindings.
pub fn bind_keys(cx: &mut App) {
    crate::bind_keys(cx);
}

/// Handle around a private `Reader` entity for the pointer gesture tests.
#[derive(Clone)]
pub struct GestureReader {
    entity: Entity<Reader>,
}

impl GestureReader {
    /// Opens a Reader window over `vault` at `note`, with both side panels
    /// closed as in the app's unit tests (#321).
    pub fn open<'a>(
        vault: PathBuf,
        note: &str,
        session_directory: PathBuf,
        index_dir: PathBuf,
        cx: &'a mut TestAppContext,
    ) -> (Self, &'a mut VisualTestContext) {
        let note = note.to_owned();
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                let mut reader = Reader::new(
                    Opts {
                        vault: Some(vault),
                        note: Some(note),
                        session_directory: Some(session_directory),
                        index_dir: Some(index_dir),
                        ..Default::default()
                    },
                    window,
                    cx,
                );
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

    /// The Read document's text view.
    pub fn content(&self, cx: &App) -> Entity<TextViewState> {
        self.entity.read(cx).pane.content.clone()
    }

    /// Opens the Notes side panel when it is closed.
    pub fn show_notes_panel(&self, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |reader, cx| {
            if !reader.panels.notes {
                reader.toggle_panel(reader_layout::Panel::Notes, window, cx);
            }
        });
    }

    pub fn notes_panel_shown(&self, cx: &App) -> bool {
        self.entity.read(cx).panels.notes
    }

    pub fn notes_width(&self, cx: &App) -> f32 {
        self.entity.read(cx).panel_widths.notes
    }

    /// Sets the Notes panel width directly and notifies the Reader.
    pub fn set_notes_width(&self, width: f32, cx: &mut App) {
        self.entity.update(cx, |reader, cx| {
            reader.set_panel_width(reader_layout::Panel::Notes, width);
            cx.notify();
        });
    }

    pub fn body_bounds(&self, cx: &App) -> Bounds<Pixels> {
        self.entity.read(cx).body_bounds
    }

    pub fn resizing_panel(&self, cx: &App) -> bool {
        self.entity.read(cx).resizing_panel.is_some()
    }
}
