//! Fixture entry points for the Reader log integration harness
//! (`tests/reader.rs` (`reader_log`), epic #3241). Compiled only into the
//! `reader-test-support` library; `Reader` stays private to the app and is
//! reached through borrowed views that expose what the log tests assert.
use super::*;
use okilum_core::vault::EntryKind;
use okilum_core::{Changes, VaultWatcher};
use okilum_shell_viewers::reader_viewer_chrome::ViewerChrome;
use std::cell::Cell;

pub use crate::reader_viewer_chrome::RenderedAction;
pub use okilum_shell_logs::reader_log::virtual_sources::Panel as VirtualLogPanel;

/// Installs the app's test globals, as the app's own unit tests do. HOME and
/// the XDG state directory already point at the private root that
/// write-authority test isolation made; like the unit tests, the harness
/// leaves OKILUM_STATE_DIR unset, so per-test state stays per test.
pub fn init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    crate::reader_features::test_init(cx);
}

/// Installs the UI state store under `directory` with the Reader registry,
/// as `reader_ui_state::install` does for the app's unit tests.
pub fn install_ui_state(directory: &Path, cx: &mut App) {
    crate::reader_ui_state::install(directory, cx);
}

/// The app's key bindings.
pub fn bind_keys(cx: &mut App) {
    crate::bind_keys(cx);
}

/// Header slot renders of a Reader, counted by the header builder.
pub fn header_renders(reader: EntityId) -> usize {
    crate::reader_viewer_chrome::header_renders(reader)
}

/// The values last handed to a Reader's header slot builders.
pub fn rendered_actions(reader: EntityId) -> Vec<RenderedAction> {
    crate::reader_viewer_chrome::rendered_actions(reader)
}

/// Draws the side panels through the cache, as in the app, while alive.
pub struct CachedPanels(());

impl CachedPanels {
    pub fn on() -> Self {
        okilum_shell_kit::reader_side_panel::set_cache_in_tests(true);
        Self(())
    }
}

impl Drop for CachedPanels {
    fn drop(&mut self) {
        okilum_shell_kit::reader_side_panel::set_cache_in_tests(false);
    }
}

/// Launch options of a Reader window; unset fields keep the app default.
#[derive(Default)]
pub struct Launch {
    pub vault: Option<PathBuf>,
    pub note: Option<String>,
    pub open_path: Option<PathBuf>,
    pub extra_logs: Vec<PathBuf>,
    pub reusable_roots: Vec<PathBuf>,
    pub index_dir: Option<PathBuf>,
    pub session_directory: Option<PathBuf>,
    pub panel_settings_override: Option<PathBuf>,
}

impl Launch {
    fn opts(self) -> Opts {
        Opts {
            vault: self.vault,
            note: self.note,
            open_path: self.open_path,
            extra_logs: self.extra_logs,
            reusable_roots: self.reusable_roots,
            index_dir: self.index_dir,
            session_directory: self.session_directory,
            panel_settings_override: self.panel_settings_override,
            ..Opts::default()
        }
    }
}

/// Opens a Reader window.
pub fn open(cx: &mut TestAppContext, launch: Launch) -> (LogReader, &mut VisualTestContext) {
    open_with(cx, launch, |_| {})
}

/// Opens a Reader window and lets `created` see it before its first frame.
pub fn open_with(
    cx: &mut TestAppContext,
    launch: Launch,
    created: impl FnOnce(&mut CreatedReader<'_>),
) -> (LogReader, &mut VisualTestContext) {
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = cx.new(|cx| {
            let mut reader = Reader::new(launch.opts(), window, cx);
            // The app's unit tests start with both side panels closed (#321,
            // `cfg!(not(test))` in `Reader::new`). This library is built
            // without cfg(test), so apply the same default here; a saved
            // layout restored later still wins, as it does there.
            reader.panels = reader_layout::Panels::default();
            reader
        });
        reader.update(cx, |reader, _| created(&mut CreatedReader { reader }));
        entity = Some(reader.clone());
        Root::new(reader, window, cx)
    });
    (
        LogReader {
            entity: entity.expect("Reader view was created"),
        },
        visual,
    )
}

/// A Reader that was just created, before its first frame.
pub struct CreatedReader<'a> {
    reader: &'a mut Reader,
}

impl CreatedReader<'_> {
    pub fn loading_published(&self) -> Option<bool> {
        self.reader
            .loading
            .as_ref()
            .map(|loading| loading.published)
    }
    pub fn has_file_preview(&self) -> bool {
        self.reader.pane.file_preview.is_some()
    }
    pub fn queue_open_note(&mut self, rel: &str) {
        self.reader.pane.queued_open_note = Some(rel.into());
    }
}

/// Watches notifications of the mounted side panels.
pub struct PanelObserver {
    _subscriptions: Vec<Subscription>,
}

/// A Reader window opened by [`open`].
#[derive(Clone)]
pub struct LogReader {
    entity: Entity<Reader>,
}

impl LogReader {
    pub fn entity_id(&self) -> EntityId {
        self.entity.entity_id()
    }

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

    /// The quick viewer's log view.
    pub fn log_view(&self, visual: &VisualTestContext) -> Entity<LogView> {
        self.read(visual, |reader| {
            reader
                .file_preview()
                .expect("a file preview")
                .log()
                .expect("a log view")
        })
    }

    /// Mounted side panels.
    pub fn side_panel_count(&self, visual: &VisualTestContext) -> usize {
        self.read(visual, |r| r.reader.side_panels.iter().flatten().count())
    }

    /// Counts notifications of each mounted side panel ([left, right]) into
    /// `notifications` while the returned observer lives.
    pub fn observe_side_panels(
        &self,
        visual: &mut VisualTestContext,
        notifications: Rc<Cell<[usize; 2]>>,
    ) -> Entity<PanelObserver> {
        let panels = self.read(visual, |r| r.reader.side_panels.clone());
        visual.update(|_, cx| {
            cx.new(|cx: &mut Context<PanelObserver>| PanelObserver {
                _subscriptions: panels
                    .iter()
                    .enumerate()
                    .filter_map(|(i, panel)| Some((i, panel.clone()?)))
                    .map(|(i, panel)| {
                        let notifications = notifications.clone();
                        cx.observe(&panel, move |_, _, _| {
                            let mut counts = notifications.get();
                            counts[i] += 1;
                            notifications.set(counts);
                        })
                    })
                    .collect(),
            })
        })
    }

    /// Sends a real notification from each mounted side panel.
    pub fn notify_side_panels(&self, visual: &mut VisualTestContext) {
        let panels = self.read(visual, |r| r.reader.side_panels.clone());
        visual.update(|_, cx| {
            for panel in panels.into_iter().flatten() {
                panel.update(cx, |_, cx| cx.notify());
            }
        });
    }
}

/// A file preview of the Reader.
pub struct PreviewRef<'a> {
    preview: &'a reader_files::FilePreview,
}

impl PreviewRef<'_> {
    pub fn log(&self) -> Option<Entity<LogView>> {
        self.preview.log.clone()
    }
    pub fn virtual_log(&self) -> Option<Entity<VirtualLogPanel>> {
        self.preview.virtual_log.clone()
    }
    pub fn has_text(&self) -> bool {
        self.preview.text.is_some()
    }
    pub fn has_code(&self) -> bool {
        self.preview.code.is_some()
    }
}

/// Read access to the Reader state the log tests assert.
pub struct ReaderRef<'a> {
    reader: &'a Reader,
    cx: &'a App,
}

impl<'a> ReaderRef<'a> {
    pub fn cx(&self) -> &'a App {
        self.cx
    }
    pub fn file_preview(&self) -> Option<PreviewRef<'a>> {
        let preview = self.reader.pane.file_preview.as_ref()?;
        Some(PreviewRef { preview })
    }
    pub fn editing(&self) -> bool {
        self.reader.pane.editing.is_some()
    }
    pub fn selected_file(&self) -> &'a str {
        self.reader.selected_file()
    }
    pub fn current_rel(&self) -> &'a str {
        &self.reader.pane.current_rel
    }
    pub fn single_file(&self) -> bool {
        self.reader.single_file
    }
    pub fn has_searcher(&self) -> bool {
        self.reader.searcher.is_some()
    }
    pub fn history(&self) -> &'a [String] {
        self.reader.pane.navigation.history.paths()
    }
    pub fn queued_open_note(&self) -> Option<&'a str> {
        self.reader.pane.queued_open_note.as_deref()
    }
    pub fn vault_has_entry(&self, path: &str) -> bool {
        self.reader.vault.entries.iter().any(|e| e.path == path)
    }
    pub fn document_ready(&self) -> bool {
        self.reader.document_ready()
    }
    /// Whether loading runs, and its phase text.
    pub fn loading(&self) -> Option<(bool, &'a str)> {
        let loading = self.reader.loading.as_ref()?;
        Some((loading.active, &loading.phase))
    }
    pub fn vault_root(&self) -> &'a Path {
        &self.reader.vault_root
    }
    pub fn focus_handle(&self) -> FocusHandle {
        self.reader.focus_handle.clone()
    }
    pub fn viewer_chrome(&self) -> ViewerChrome {
        self.reader.viewer_chrome(self.cx)
    }
    /// The cached viewer header's entity.
    pub fn viewer_header(&self) -> Option<EntityId> {
        let header = self.reader.viewer_header.borrow();
        header.as_ref().map(|header| header.entity_id())
    }
    pub fn tree_row_kind(&self, path: &str) -> Option<EntryKind> {
        let row = self.reader.tree.rows.iter().find(|row| row.path == path)?;
        Some(row.kind)
    }
}

/// Mutable access to a Reader inside its window, for log test actions.
pub struct ReaderMut<'a, 'w> {
    reader: &'a mut Reader,
    window: &'a mut Window,
    cx: &'a mut Context<'w, Reader>,
}

impl ReaderMut<'_, '_> {
    pub fn view(&self) -> ReaderRef<'_> {
        ReaderRef {
            reader: &*self.reader,
            cx: self.cx,
        }
    }
    pub fn notify(&mut self) {
        self.cx.notify();
    }
    pub fn open_note(&mut self, rel: &str) {
        self.reader.open_note(rel, None, self.window, self.cx);
    }
    pub fn preview_file(&mut self, rel: &str) {
        self.reader.preview_file(rel, self.window, self.cx);
    }
    pub fn toggle_source(&mut self) {
        self.reader.toggle_source(self.window, self.cx);
    }
    pub fn open_find(&mut self) {
        self.reader.open_find(self.window, self.cx);
    }
    pub fn open_panel(&mut self, panel: reader_layout::Panel) {
        self.reader.panels.open(panel);
    }
    /// Activates the tree row of `path`, as a click does.
    pub fn activate_tree_row(&mut self, path: &str) {
        let row = self.reader.tree.rows.iter().find(|row| row.path == path);
        let row = row.expect("a tree row").clone();
        self.reader.activate_tree_row(&row, self.window, self.cx);
    }
    /// Marks the open file preview unavailable, as a deleted original does.
    pub fn set_preview_unavailable(&mut self, reason: &str) {
        let preview = self.reader.pane.file_preview.as_mut();
        preview.expect("a file preview").unavailable = Some(reason.into());
    }
    pub fn take_watcher(&mut self) -> Option<VaultWatcher> {
        self.reader.watcher.take()
    }
    pub fn set_watcher(&mut self, watcher: VaultWatcher) {
        self.reader.watcher = Some(watcher);
    }
    pub fn apply_vault_changes(&mut self, changes: Changes) {
        self.reader
            .apply_vault_changes(changes, self.window, self.cx);
    }
}
