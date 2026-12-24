//! Fixture entry points for `tests/reader.rs` (`reader_read_menu`) (#3985, epic #3241).
//! Compiled only into the `reader-test-support` library; `Reader` stays private
//! to the app and is reached through a narrow handle.
use crate::{bind_keys as shell_bind_keys, Opts, Reader};
use gpui::{
    App, AppContext, Bounds, Entity, Pixels, SharedString, TestAppContext, VisualTestContext,
    Window,
};
use gpui_component::input::EditorState;
use gpui_component::text::SelectionFormat;
use gpui_component::Root;
use std::path::PathBuf;

pub const BODY_FONT_SIZE: f32 = crate::BODY_FONT_SIZE;
pub const COPY_WITH_FORMATTING_KEY: &str = crate::COPY_WITH_FORMATTING_KEY;

pub fn bind_keys(cx: &mut App) {
    shell_bind_keys(cx);
}

#[derive(Clone)]
pub struct ReadMenuReader {
    entity: Entity<Reader>,
}

impl ReadMenuReader {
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
                Reader::new(
                    Opts {
                        vault: Some(vault),
                        note: Some(note),
                        session_directory: Some(session_directory),
                        index_dir: Some(index_dir),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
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

    pub fn focus_text(&self, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            let focus = r.pane.content.read(cx).focus_handle().clone();
            focus.focus(window, cx);
        });
    }

    pub fn quick_open_open(&self, cx: &App) -> bool {
        self.entity.read(cx).quick_open.open
    }

    pub fn select_all(&self, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            r.pane
                .content
                .update(cx, |content, cx| content.select_all(cx));
        });
    }

    pub fn clear_selection(&self, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            r.pane
                .content
                .update(cx, |content, cx| content.clear_selection(cx));
        });
    }

    pub fn selected_text(&self, cx: &App) -> String {
        self.entity.read(cx).pane.content.read(cx).selected_text()
    }

    pub fn selected_text_as(&self, format: SelectionFormat, cx: &App) -> String {
        self.entity
            .read(cx)
            .pane
            .content
            .read(cx)
            .selected_text_as(format)
    }

    pub fn content_item_bounds(&self, index: usize, cx: &App) -> Option<Bounds<Pixels>> {
        self.entity
            .read(cx)
            .pane
            .content
            .read(cx)
            .list_state()
            .bounds_for_item(index)
    }

    pub fn pointer_link_contains(&self, needle: &str, cx: &App) -> bool {
        self.entity
            .read(cx)
            .pointer_link
            .as_ref()
            .is_some_and(|(url, _)| url.contains(needle))
    }

    pub fn enter_source_with_live_preview(&self, live: bool, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |reader, cx| {
            if reader.pane.editing.is_none() {
                reader.toggle_source(window, cx);
            }
            reader.set_live_preview(live, window, cx);
        });
    }

    /// Window bounds of the painted editor: the Live Preview host in Live
    /// Preview, where the native input is not laid out (#4007).
    pub fn editing_bounds(&self, cx: &App) -> Option<gpui::Bounds<gpui::Pixels>> {
        let editing = self.entity.read(cx).pane.editing.as_ref()?;
        Some(editing.input_bounds(cx))
    }

    pub fn editing_input(&self, cx: &App) -> Option<Entity<EditorState>> {
        self.entity
            .read(cx)
            .pane
            .editing
            .as_ref()
            .map(|e| e.input().clone())
    }

    pub fn focus_reader_and_copy_read_markdown(&self, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |reader, cx| {
            reader.focus_handle.focus(window, cx);
            reader.copy_read_markdown(window, cx);
        });
    }

    pub fn open_timeline(&self, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |r, cx| r.open_timeline(window, cx));
    }

    pub fn active_timeline_has_no_selection(&self, cx: &App) -> bool {
        self.entity
            .read(cx)
            .active_timeline()
            .is_some_and(|timeline| timeline.selected.is_none())
    }

    pub fn read_copy_available(&self, cx: &App) -> bool {
        self.entity.read(cx).read_copy_available()
    }

    pub fn file_menu_is_some(&self, cx: &App) -> bool {
        self.entity.read(cx).file_menu.is_some()
    }

    pub fn set_content_text_with_source(
        &self,
        text: &str,
        source: Option<SharedString>,
        cx: &mut App,
    ) {
        self.entity.update(cx, |r, cx| {
            r.pane.content.update(cx, |content, cx| {
                content.set_text_with_source(text, source, cx);
            });
        });
    }
}
