//! Fixture entry points for the Reader outline integration harness
//! (`tests/reader.rs` (`reader_outline`), #3517). Compiled only into the
//! `reader-test-support` library; `Reader` stays private to the app and is
//! reached through borrowed views that expose what the outline tests assert.
use super::*;
use gpui_component::input::EditorState;

/// Shown when a painted outline row no longer matches the draft.
pub const STALE_HEADING: &str = super::STALE_HEADING;

/// Installs the app's test globals and key bindings. The process state and
/// presentation config go to the private root that write-authority test
/// isolation created, never to the user's own directories.
pub fn init(cx: &mut TestAppContext, reduce_motion: bool) {
    static ISOLATED: std::sync::Once = std::sync::Once::new();
    ISOLATED.call_once(|| {
        assert!(
            okilum_write_authority::test_isolation::active(),
            "the harness runs only inside write-authority test isolation"
        );
        // Edition 2021: set before any app code runs on this process.
        std::env::set_var("OKILUM_STATE_DIR", std::env::temp_dir().join("state"));
    });
    cx.update(|cx| {
        crate::reader_features::test_init(cx);
        bind_keys(cx);
        if reduce_motion {
            cx.set_reduce_motion(true);
        }
    });
}

/// Opens `note` of `vault` in a new Reader window.
pub fn open<'a>(
    cx: &'a mut TestAppContext,
    vault: PathBuf,
    note: &str,
    session_directory: PathBuf,
    index_dir: Option<PathBuf>,
) -> (OutlineReader, &'a mut VisualTestContext) {
    let note = note.to_owned();
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            Reader::new(
                Opts {
                    vault: Some(vault),
                    note: Some(note),
                    session_directory: Some(session_directory),
                    index_dir,
                    ..Opts::default()
                },
                window,
                cx,
            )
        });
        reader = Some(view.clone());
        Root::new(view, window, cx)
    });
    (
        OutlineReader {
            entity: reader.expect("Reader view was created"),
        },
        visual,
    )
}

/// Holds the next outline publication of exactly `source`. Returns the signal
/// that the parser reached it and the sender that releases it.
pub fn hold_publication(
    source: &str,
) -> (
    futures::channel::oneshot::Receiver<()>,
    futures::channel::oneshot::Sender<()>,
) {
    let (reached, waiting) = futures::channel::oneshot::channel();
    let (release, held) = futures::channel::oneshot::channel();
    OUTLINE_PUBLICATION_HOLD.with(|slot| {
        assert!(slot.borrow().is_none(), "independent publication hold");
        *slot.borrow_mut() = Some((source.to_owned(), reached, held));
    });
    (waiting, release)
}

/// A Reader window opened by [`open`].
#[derive(Clone)]
pub struct OutlineReader {
    entity: Entity<Reader>,
}

impl OutlineReader {
    pub fn read<R>(&self, visual: &VisualTestContext, f: impl FnOnce(ReaderRef<'_>) -> R) -> R {
        self.entity
            .read_with(visual, |reader, cx| f(ReaderRef { reader, cx }))
    }

    pub fn update<R>(
        &self,
        visual: &mut VisualTestContext,
        f: impl FnOnce(&mut ReaderMut<'_, '_>) -> R,
    ) -> R {
        self.entity.update_in(visual, |reader, window, cx| {
            f(&mut ReaderMut { reader, window, cx })
        })
    }
}

/// Read access to the Reader state the outline tests assert.
pub struct ReaderRef<'a> {
    pub(crate) reader: &'a Reader,
    pub(crate) cx: &'a App,
}

impl<'a> ReaderRef<'a> {
    pub fn cx(&self) -> &'a App {
        self.cx
    }
    pub fn current_rel(&self) -> &'a str {
        &self.reader.pane.current_rel
    }
    /// The Source or Live Preview editor, when one is open.
    pub fn input(&self) -> Option<Entity<EditorState>> {
        let editing = self.reader.pane.editing.as_ref()?;
        Some(editing.input().clone())
    }
    pub fn note_source(&self) -> &'a str {
        &self.reader.pane.note_source
    }
    pub fn note_canonical_source(&self) -> Option<&'a str> {
        self.reader.pane.note_canonical_source.as_deref()
    }
    /// Whether the note's properties parsed, with the parse result for messages.
    pub fn properties(&self) -> (bool, String) {
        let properties = &self.reader.pane.properties;
        (properties.is_ok(), format!("{properties:?}"))
    }
    /// The first rendered block of the hidden or visible saved Reader.
    pub fn content_scroll_item(&self) -> usize {
        self.reader
            .pane
            .content
            .read(self.cx)
            .list_state()
            .logical_scroll_top()
            .item_ix
    }
    /// Heading texts of the saved note, with their Reader block.
    pub fn saved_outline(&self) -> Vec<(String, usize)> {
        let outline = self.reader.pane.outline.iter();
        outline.map(|h| (h.text.clone(), h.target.block)).collect()
    }
    /// Heading texts of the outline as shown (the draft's while editing).
    pub fn visible_outline(&self) -> Vec<String> {
        let outline = self.reader.visible_outline().iter();
        outline.map(|h| h.text.clone()).collect()
    }
    pub fn outline_rows(&self) -> usize {
        self.reader.outline_list.item_count()
    }
    pub fn draft_source(&self) -> &'a str {
        self.reader.draft_outline.snapshot.source()
    }
    pub fn draft_pending(&self) -> bool {
        self.reader.draft_outline.snapshot.is_pending()
    }
    pub fn draft_worker_running(&self) -> bool {
        self.reader.draft_outline.worker.is_some()
    }
    pub fn link_notice(&self) -> Option<&'a str> {
        self.reader.link_notice.as_deref()
    }
    pub fn live_preview_shown(&self) -> bool {
        self.reader.live_preview_shown()
    }
    pub fn current_section(&self) -> Option<usize> {
        self.reader.current_section(self.cx)
    }
    pub fn right_panel_revealed(&self) -> bool {
        self.reader.panels.revealed_right.is_some()
    }
    /// The source line at the top of the painted editor: the Live Preview
    /// host in Live Preview, the native input in Source.
    pub fn editor_top_visible_line(&self) -> Option<usize> {
        self.reader.pane.editing.as_ref()?.top_visible_line(self.cx)
    }
    /// The painted editor's scroll offset (non-positive while scrolled down).
    pub fn editor_scroll_offset(&self) -> Option<gpui::Point<gpui::Pixels>> {
        Some(self.reader.pane.editing.as_ref()?.scroll_offset(self.cx))
    }
}

/// Mutable access to a Reader inside its window, for outline test actions.
pub struct ReaderMut<'a, 'w> {
    pub(crate) reader: &'a mut Reader,
    pub(crate) window: &'a mut Window,
    pub(crate) cx: &'a mut Context<'w, Reader>,
}

impl ReaderMut<'_, '_> {
    pub fn view(&self) -> ReaderRef<'_> {
        ReaderRef {
            reader: &*self.reader,
            cx: self.cx,
        }
    }
    pub fn window(&self) -> &Window {
        self.window
    }
    pub fn window_and_cx(&mut self) -> (&mut Window, &mut App) {
        (&mut *self.window, &mut **self.cx)
    }
    pub fn notify(&mut self) {
        self.cx.notify();
    }
    pub fn open_note(&mut self, rel: &str) {
        self.reader.open_note(rel, None, self.window, self.cx);
    }
    pub fn toggle_source(&mut self) {
        self.reader.toggle_source(self.window, self.cx);
    }
    pub fn open_live_preview(&mut self) {
        self.reader.open_live_preview(self.window, self.cx);
    }
    pub fn open_backlinks(&mut self) {
        self.reader.panels.open(reader_layout::Panel::Backlinks);
    }
    /// Reveals the right outline panel while auto-hide is enabled (`backlinks == false`).
    pub fn reveal_auto_hidden_outline(&mut self, ui_state: &Path) {
        if !reader_ui_state::installed(self.cx) {
            reader_ui_state::install(ui_state, self.cx);
        }
        reader_ui_state::set_panel_auto_hide(reader_layout::DockPanelId::OnThisPage, true, self.cx);
        self.reader.panels.backlinks = false;
        self.reader
            .panels
            .set_edge_auto_hide(reader_layout::DockEdge::Right, true);
        self.reader
            .panels
            .open_tool(reader_layout::DockPanelId::OnThisPage, true);
    }
    /// Counts notifications on the cached right side panel (`side_panels[1]`).
    pub fn observe_right_panel_notifies(
        &mut self,
        count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) -> Subscription {
        let panel = self.reader.side_panels[1]
            .clone()
            .expect("right side panel");
        self.cx.observe(&panel, move |_, _, _| {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        })
    }
    /// Replaces the open editor's text, as typing would.
    pub fn set_draft(&mut self, value: &str) {
        let editing = self.reader.pane.editing.as_ref().expect("an open editor");
        editing.set_value(value, self.window, self.cx);
    }
    pub fn save_source(&mut self) -> bool {
        self.reader.save_source(self.cx)
    }
    /// Puts the caret at the start of `line` and that line at the top of the
    /// painted editor, as a user's caret move and scroll would.
    pub fn place_caret(&mut self, line: u32) {
        let editing = self.reader.pane.editing.as_ref().expect("an open editor");
        let window = &mut *self.window;
        editing.input().update(self.cx, |input, cx| {
            input.set_cursor_position(
                gpui_component::input::Position { line, character: 0 },
                window,
                cx,
            )
        });
        editing.scroll_line_to_top(line as usize, self.cx);
    }
    /// Opens the heading at `index` of the visible outline.
    pub fn open_outline_heading(&mut self, index: usize) {
        let heading = self.reader.visible_outline()[index].clone();
        self.reader
            .open_outline_heading(heading, self.window, self.cx);
    }
}
