//! Fixture entry points for the note text zoom integration harness
//! (`tests/reader.rs` (`reader_text_zoom`), #4008, epic #3241). Compiled only into the
//! `reader-test-support` library; `Reader` stays private to the app and is
//! reached through the narrow handle below.
use super::*;
use gpui::{TestAppContext, VisualTestContext};
use gpui_component::input::EditorState;
use gpui_component::text::TextViewState;
use okilum_shell_viewers::reader_pdf::PdfViewer;

/// Installs the app's test globals, as the app's own unit tests do.
pub fn test_init(cx: &mut App) {
    crate::reader_features::test_init(cx);
}

/// The app's key bindings.
pub fn bind_keys(cx: &mut App) {
    crate::bind_keys(cx);
}

/// Installs the UI state store under `directory` with the Reader registry,
/// as the application startup does.
pub fn install_ui_state(directory: &Path, cx: &mut App) {
    reader_ui_state::install(directory, cx);
}

/// The app's View menu.
pub fn view_menu(cx: &App) -> gpui::Menu {
    crate::view_menu(cx)
}

/// Starts recording the code block font size of every document style built.
pub fn record_code_styles() {
    CODE_STYLES.with(|styles| *styles.borrow_mut() = Some(Vec::new()));
}

/// The code block font sizes recorded since [`record_code_styles`]; stops
/// recording.
pub fn take_code_styles() -> Vec<Option<AbsoluteLength>> {
    CODE_STYLES.with(|styles| {
        styles
            .borrow_mut()
            .take()
            .expect("record_code_styles was called")
    })
}

/// A Reader window opened by [`ZoomReader::open`].
#[derive(Clone)]
pub struct ZoomReader {
    entity: Entity<Reader>,
}

impl ZoomReader {
    /// Opens `note` of `vault` with `state` as the session directory.
    pub fn open<'a>(
        cx: &'a mut TestAppContext,
        vault: PathBuf,
        note: &str,
        state: PathBuf,
        index: PathBuf,
    ) -> (Self, &'a mut VisualTestContext) {
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                let mut reader = Reader::new(
                    Opts {
                        vault: Some(vault),
                        note: Some(note.into()),
                        session_directory: Some(state),
                        index_dir: Some(index),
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

    pub fn read_with<R>(&self, visual: &VisualTestContext, f: impl FnOnce(&ZoomRef<'_>) -> R) -> R {
        self.entity
            .read_with(visual, |reader, cx| f(&ZoomRef { reader, cx }))
    }

    pub fn update<R>(
        &self,
        visual: &mut VisualTestContext,
        f: impl FnOnce(&mut ZoomMut<'_, '_>) -> R,
    ) -> R {
        self.entity.update_in(visual, |reader, window, cx| {
            f(&mut ZoomMut { reader, window, cx })
        })
    }
}

/// Read access to the Reader state the zoom tests assert.
pub struct ZoomRef<'a> {
    reader: &'a Reader,
    cx: &'a App,
}

impl ZoomRef<'_> {
    /// The app, to read the entities returned below.
    pub fn app(&self) -> &App {
        self.cx
    }
    /// The rendered Markdown document.
    pub fn content(&self) -> Entity<TextViewState> {
        self.reader.pane.content.clone()
    }
    /// The Source/Live Preview editor, while one is open.
    pub fn editor(&self) -> Option<Entity<EditorState>> {
        Some(self.reader.pane.editing.as_ref()?.input().clone())
    }
    /// The Live Preview host's presentation epoch, while editing.
    pub fn presentation_epoch(&self) -> Option<u64> {
        let editing = self.reader.pane.editing.as_ref()?;
        Some(editing.live_host.read(self.cx).presentation_epoch())
    }
    pub fn source_live_preview(&self) -> bool {
        self.reader.source_live_preview()
    }
    /// The source line at the top of the painted Live Preview (the host
    /// draws Live Preview, not the native editor), while editing.
    pub fn live_top_visible_line(&self) -> Option<usize> {
        let editing = self.reader.pane.editing.as_ref()?;
        editing.live_host.read(self.cx).top_visible_line(self.cx)
    }
    /// Window bounds where Live Preview painted a source byte range.
    pub fn live_range_to_bounds(&self, range: &std::ops::Range<usize>) -> Option<Bounds<Pixels>> {
        let editing = self.reader.pane.editing.as_ref()?;
        editing.live_host.read(self.cx).range_to_bounds(range)
    }
    /// The painted Live Preview viewport: visible source rows and scroll.
    pub fn live_viewport(&self) -> Option<(Option<std::ops::Range<usize>>, Point<Pixels>)> {
        let editing = self.reader.pane.editing.as_ref()?;
        let host = editing.live_host.read(self.cx);
        Some((host.visible_row_range(self.cx), host.scroll_offset()))
    }
    /// The PDF preview on screen, if any.
    pub fn pdf(&self) -> Option<Entity<PdfViewer>> {
        self.reader.pane.file_preview.as_ref()?.pdf.clone()
    }
    pub fn focus_handle(&self) -> FocusHandle {
        self.reader.focus_handle.clone()
    }
    /// The zoom overlay is shown.
    pub fn hud_visible(&self) -> bool {
        self.reader.zoom_hud.visible
    }
    /// The overlay's exact percentage input, while it is open.
    pub fn exact_input(&self) -> Option<Entity<InputState>> {
        Some(self.reader.zoom_hud.exact.as_ref()?.input.clone())
    }
}

/// Mutable access to a Reader inside its window, for test actions.
pub struct ZoomMut<'a, 'w> {
    reader: &'a mut Reader,
    window: &'a mut Window,
    cx: &'a mut Context<'w, Reader>,
}

impl ZoomMut<'_, '_> {
    pub fn view(&self) -> ZoomRef<'_> {
        ZoomRef {
            reader: &*self.reader,
            cx: self.cx,
        }
    }
    pub fn notify(&mut self) {
        self.cx.notify();
    }
    pub fn focus(&mut self) {
        self.reader.focus_handle.focus(self.window, self.cx);
    }
    pub fn is_focused(&self) -> bool {
        self.reader.focus_handle.is_focused(self.window)
    }
    pub fn toggle_source(&mut self) {
        self.reader.toggle_source(self.window, self.cx);
    }
    pub fn set_live_preview(&mut self, enabled: bool) {
        self.reader.set_live_preview(enabled, self.window, self.cx);
    }
    pub fn open_live_preview(&mut self) {
        self.reader.open_live_preview(self.window, self.cx);
    }
    pub fn preview_file(&mut self, rel: &str) {
        self.reader.preview_file(rel, self.window, self.cx);
    }
    pub fn close_file_preview(&mut self) {
        self.reader.pane.file_preview = None;
    }
    /// Updates the Source/Live Preview editor inside the Reader's update.
    pub fn update_editor<R>(
        &mut self,
        f: impl FnOnce(&mut EditorState, &mut Window, &mut Context<EditorState>) -> R,
    ) -> R {
        let input = self
            .reader
            .pane
            .editing
            .as_ref()
            .expect("the note is being edited")
            .input()
            .clone();
        let window = &mut *self.window;
        input.update(self.cx, |state, cx| f(state, window, cx))
    }
    /// Scrolls the painted Live Preview so a source line is at the top.
    pub fn live_scroll_line_to_top(&mut self, line: usize) {
        let host = self
            .reader
            .pane
            .editing
            .as_ref()
            .expect("the note is being edited")
            .live_host
            .clone();
        host.update(self.cx, |host, cx| host.scroll_line_to_top(line, cx));
    }
    pub fn note_text_margins(&mut self) -> (Pixels, Pixels) {
        self.reader.note_text_margins(self.window, self.cx)
    }
    /// Sets the document zoom as a zoom gesture does (`change`).
    pub fn change_zoom(&mut self, zoom: f32) {
        change(self.reader, zoom, None, self.window, self.cx);
    }
}
