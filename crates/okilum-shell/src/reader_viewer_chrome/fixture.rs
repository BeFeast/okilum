//! Fixture entry points for the file viewer integration harnesses
//! (`tests/reader.rs` (`reader_viewer_chrome`), `tests/reader.rs` (`reader_file_outline`) and
//! `tests/reader.rs` (`reader_code_file`), #3976, #3987, epic #3241). Compiled only into
//! the `reader-test-support` library; `Reader` stays private to the app and is
//! reached through borrowed views that expose what those tests assert.
use super::*;
use gpui_component::input::EditorState;

/// Installs the app's test globals and key bindings, as the app's own unit
/// tests do.
pub fn test_init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    crate::reader_features::test_init(cx);
    crate::bind_keys(cx);
}

/// Installs the UI state store under `directory` with the Reader registry,
/// as `reader_ui_state::install` does for the app's unit tests.
pub fn install_ui_state(directory: &Path, cx: &mut App) {
    crate::reader_ui_state::install(directory, cx);
}

/// Default JSON view for file-panel regressions moved from unit tests.
pub fn set_json_code_view_formatted(cx: &mut App) {
    crate::reader_ui_state::set_code_view("json", crate::reader_code_file::View::Formatted, cx);
}

/// Whether `OpenIntent::validate` accepts `path` with no explicit vault root.
pub fn validate_open_intent(path: &Path) -> bool {
    crate::reader_open::OpenIntent::validate(path, None, None).is_ok()
}

pub fn measured_bounds(
    visual: &mut VisualTestContext,
    selector: &'static str,
) -> Option<Bounds<Pixels>> {
    visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    visual.debug_bounds(selector)
}

/// How many times the cached header slots of `reader` were rendered.
pub fn header_renders(reader: EntityId) -> usize {
    super::header_renders(reader)
}

/// The commands of the header's «Open with» menu.
pub fn open_commands() -> Vec<(&'static str, reader_files::FileAction, Box<dyn Action>)> {
    super::open_commands()
}

/// The last «Open with» popup built, with the labels it was built with.
pub fn open_with_record() -> Option<(WeakEntity<PopupMenu>, Vec<SharedString>)> {
    OPEN_WITH_ITEMS.with(|record| record.borrow().clone())
}

/// The Reader text zoom (`tests/reader.rs` (`reader_viewer_tests`), #3988).
pub fn text_zoom(cx: &App) -> f32 {
    crate::reader_ui_state::text_zoom(cx)
}

/// Sets the Reader text zoom (`tests/reader.rs` (`reader_viewer_tests`), #3988).
pub fn set_text_zoom(zoom: f32, cx: &mut App) {
    crate::reader_ui_state::set_text_zoom(zoom, cx);
}

/// Forgets the recorded «Open with» popup.
pub fn clear_open_with_record() {
    OPEN_WITH_ITEMS.with(|record| record.borrow_mut().take());
}

/// Side panels drawn through their cache, as in the app, while it lives.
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
    pub single_file: bool,
    pub index_dir: Option<PathBuf>,
    pub session_directory: Option<PathBuf>,
    pub panel_settings_override: Option<PathBuf>,
    /// Opens the right panel («On this page» / Contents) after construction.
    pub backlinks_panel: bool,
}

impl Launch {
    fn opts(mut self) -> Opts {
        // The app's unit tests leave the session directory unset when a test
        // gives none (`cfg(test)` in `Reader::new`); this library would fall
        // back to the process-wide isolated state directory instead, shared
        // by every test of the binary. A fresh empty directory keeps each
        // Reader's session state its own.
        self.session_directory = self.session_directory.or_else(|| {
            let directory = std::env::temp_dir()
                .join("file-viewer-sessions")
                .join(uuid::Uuid::new_v4().to_string());
            std::fs::create_dir_all(&directory).expect("session directory");
            Some(directory)
        });
        self.into_opts()
    }

    fn into_opts(self) -> Opts {
        Opts {
            vault: self.vault,
            note: self.note,
            open_path: self.open_path,
            single_file: self.single_file,
            index_dir: self.index_dir,
            session_directory: self.session_directory,
            panel_settings_override: self.panel_settings_override,
            ..Opts::default()
        }
    }
}

/// Opens a Reader window.
pub fn open(cx: &mut TestAppContext, launch: Launch) -> (FileReader, &mut VisualTestContext) {
    let backlinks = launch.backlinks_panel;
    open_with_opts(cx, launch.opts(), backlinks)
}

fn open_with_opts(
    cx: &mut TestAppContext,
    opts: Opts,
    backlinks: bool,
) -> (FileReader, &mut VisualTestContext) {
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = cx.new(|cx| {
            let mut reader = Reader::new(opts, window, cx);
            // The app's unit tests start with both side panels closed (#321,
            // `cfg!(not(test))` in the Reader's construction). This library is
            // built without cfg(test), so apply the same default here.
            reader.panels = reader_layout::Panels::default();
            if backlinks {
                reader.panels.open(reader_layout::Panel::Backlinks);
            }
            reader
        });
        entity = Some(reader.clone());
        Root::new(reader, window, cx)
    });
    let entity = entity.expect("Reader view was created");
    (FileReader { entity }, visual)
}

/// The presentation key of a Reader's cached viewer header.
pub struct HeaderKeyProbe(HeaderKey);

impl HeaderKeyProbe {
    /// Forgets which viewer entities own the header's callbacks.
    pub fn clear_viewers(&mut self) {
        self.0.viewers.clear();
    }
}

impl PartialEq for HeaderKeyProbe {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

/// A Reader window opened by [`open`].
#[derive(Clone)]
pub struct FileReader {
    entity: Entity<Reader>,
}

impl FileReader {
    pub fn entity_id(&self) -> EntityId {
        self.entity.entity_id()
    }

    pub fn read_with<R>(
        &self,
        visual: &VisualTestContext,
        f: impl FnOnce(&ReaderRef<'_>) -> R,
    ) -> R {
        self.entity
            .read_with(visual, |reader, cx| f(&ReaderRef { reader, cx }))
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

    /// The header's presentation key, built as the header cache builds it.
    pub fn header_key(&self, visual: &mut VisualTestContext) -> HeaderKeyProbe {
        let entity = self.entity.clone();
        visual.update(|_, cx| HeaderKeyProbe(entity.read(cx).viewer_header_key(cx)))
    }

    /// Calls `notified(i)` whenever side panel `i` notifies, while the
    /// returned subscriptions live.
    pub fn notify_side_panels(&self, visual: &mut VisualTestContext) {
        self.entity.update(visual, |reader, cx| {
            for panel in reader.side_panels.iter().flatten() {
                panel.update(cx, |_, cx| cx.notify());
            }
        });
    }

    pub fn observe_side_panels(
        &self,
        visual: &mut VisualTestContext,
        notified: impl Fn(usize) + Clone + 'static,
    ) -> Vec<Subscription> {
        let panels = self
            .entity
            .read_with(visual, |reader, _| reader.side_panels.clone());
        visual.update(|_, cx| {
            panels
                .into_iter()
                .enumerate()
                .map(|(index, panel)| {
                    let notified = notified.clone();
                    cx.observe(&panel.expect("side panel"), move |_, _| notified(index))
                })
                .collect()
        })
    }
}

/// Read access to the Reader state the tests assert. The same accessors are
/// available on [`ReaderMut`].
pub struct ReaderRef<'a> {
    reader: &'a Reader,
    cx: &'a App,
}

/// Mutable access to a Reader inside its window, for test actions.
pub struct ReaderMut<'a, 'w> {
    reader: &'a mut Reader,
    window: &'a mut Window,
    cx: &'a mut Context<'w, Reader>,
}

macro_rules! read_accessors {
    ($($ty:ty),+) => {$(
        impl $ty {
            pub fn cx(&self) -> &App {
                &*self.cx
            }
            pub fn selected_file(&self) -> &str {
                self.reader.selected_file()
            }
            pub fn single_file(&self) -> bool {
                self.reader.single_file
            }
            pub fn code_view_input(&self) -> Option<Entity<EditorState>> {
                self.reader.code_view_input(&*self.cx)
            }
            pub fn vault_root(&self) -> &Path {
                &self.reader.vault_root
            }
            pub fn inventory_complete(&self) -> bool {
                self.reader.vault.inventory_complete
            }
            pub fn backlinks(&self) -> &[Backlink] {
                &self.reader.pane.backlinks
            }
            /// The open file's path on disk.
            pub fn preview_path(&self) -> Option<PathBuf> {
                Some(self.reader.pane.file_preview.as_ref()?.path.clone())
            }
            pub fn code(&self) -> Option<Entity<reader_code_file::CodePreview>> {
                self.reader.pane.file_preview.as_ref()?.code.clone()
            }
            pub fn pdf(&self) -> Option<Entity<reader_pdf::PdfViewer>> {
                self.reader.pane.file_preview.as_ref()?.pdf.clone()
            }
            pub fn archive(&self) -> Option<Entity<reader_archive::ArchivePreview>> {
                self.reader.pane.file_preview.as_ref()?.archive.clone()
            }
            pub fn audio(&self) -> Option<Entity<reader_audio::AudioView>> {
                self.reader.pane.file_preview.as_ref()?.audio.clone()
            }
            pub fn canvas(&self) -> Option<Entity<reader_canvas::CanvasView>> {
                self.reader.pane.file_preview.as_ref()?.canvas.clone()
            }
            /// Whether the published inventory lists note `rel`.
            pub fn has_note(&self, rel: &str) -> bool {
                self.reader.vault.notes.iter().any(|note| note.path == rel)
            }
            pub fn focus_handle(&self) -> FocusHandle {
                self.reader.focus_handle.clone()
            }
            /// The Source editor, when one is open.
            pub fn editing_input(&self) -> Option<Entity<EditorState>> {
                Some(self.reader.pane.editing.as_ref()?.input().clone())
            }
            pub fn source_input(&self) -> Option<Entity<EditorState>> {
                self.reader.source_input()
            }
            /// Contents in the right side panel.
            pub fn file_outline(
                &self,
            ) -> Option<Entity<okilum_shell_viewers::reader_file_outline::View>> {
                self.reader.side_panels[1]
                    .as_ref()?
                    .read(&*self.cx)
                    .file_outline
                    .clone()
            }
            pub fn viewer_chrome(&self) -> ViewerChrome {
                self.reader.viewer_chrome(&*self.cx)
            }
            pub fn copy_content_available(&self) -> bool {
                copy_content_available(&*self.reader)
            }
            pub fn code_file_editable(&self) -> bool {
                self.reader.code_file_editable(&*self.cx)
            }
            pub fn source_indicator_dirty(&self) -> bool {
                self.reader.source_indicator_dirty(&*self.cx)
            }
            /// The cached viewer header's entity.
            pub fn viewer_header(&self) -> Option<EntityId> {
                let header = self.reader.viewer_header.borrow();
                header.as_ref().map(|header| header.entity_id())
            }
            /// Whether the cached header was built for an editable file.
            pub fn header_editable(&self) -> Option<bool> {
                let header = self.reader.viewer_header.borrow();
                Some(header.as_ref()?.read(&*self.cx).key.editable)
            }
            /// The active flags of the cached header's view switch.
            pub fn header_views(&self) -> Option<Vec<bool>> {
                let header = self.reader.viewer_header.borrow();
                Some(header.as_ref()?.read(&*self.cx).key.views.clone())
            }
            /// The open file is shown in a source viewer (#2994).
            pub fn file_is_source(&self) -> bool {
                self.reader.file_is_source()
            }
            /// The notice shown for the last refused link or Edit.
            pub fn link_notice(&self) -> Option<String> {
                self.reader.link_notice.as_ref().map(|notice| notice.to_string())
            }
            pub fn session_directory(&self) -> Option<PathBuf> {
                self.reader.session_directory.clone()
            }
        }
    )+};
}

read_accessors!(ReaderRef<'_>, ReaderMut<'_, '_>);

impl ReaderMut<'_, '_> {
    pub fn window(&mut self) -> &mut Window {
        self.window
    }
    pub fn app(&mut self) -> &mut App {
        self.cx
    }
    /// The window and the app together, for entity updates that need both.
    pub fn window_and_app(&mut self) -> (&mut Window, &mut App) {
        (&mut *self.window, &mut **self.cx)
    }
    pub fn notify(&mut self) {
        self.cx.notify();
    }
    pub fn open_panel(&mut self, panel: reader_layout::Panel) {
        self.reader.panels.open(panel);
    }
    pub fn close_panel(&mut self, panel: reader_layout::Panel) {
        self.reader.panels.close(panel);
    }
    pub fn open_note(&mut self, rel: &str) {
        self.reader.open_note(rel, None, self.window, self.cx);
    }
    pub fn preview_file(&mut self, rel: &str) {
        self.reader.preview_file(rel, self.window, self.cx);
    }
    pub fn maximize_note(&mut self) {
        self.reader.maximize_note(self.window, self.cx);
    }
    pub fn toggle_source(&mut self) {
        self.reader.toggle_source(self.window, self.cx);
    }
    pub fn record_usable_document(&mut self) {
        self.reader.record_usable_document(self.cx);
    }
    /// Replaces the Source editor's text.
    pub fn set_editing_value(&mut self, text: &str) {
        let editing = self.reader.pane.editing.as_ref().expect("Source editor");
        editing.set_value(text, self.window, self.cx);
    }
    pub fn resolve_source(&mut self, reload: bool) {
        self.reader.resolve_source(reload, self.window, self.cx);
    }
    pub fn open_find(&mut self) {
        self.reader.open_find(self.window, self.cx);
    }
    pub fn focus(&mut self) {
        self.reader.focus_handle.focus(self.window, self.cx);
    }
    /// The Reader's own focus handle holds focus.
    pub fn focused(&self) -> bool {
        self.reader.focus_handle.is_focused(self.window)
    }
    pub fn set_session_directory(&mut self, directory: PathBuf) {
        self.reader.session_directory = Some(directory);
    }
    /// Saves the Source editor; false when the save is refused.
    pub fn save_source(&mut self) -> bool {
        self.reader.save_source(self.cx)
    }
    /// Moves the tree cursor to `rel` and focuses the tree.
    pub fn focus_tree_at(&mut self, rel: &str) {
        self.reader.tree.cursor = Some(rel.into());
        self.reader.tree_focus.focus(self.window, self.cx);
    }
    pub fn open_in_default_editor(&mut self) {
        self.reader.open_in_default_editor(self.window, self.cx);
    }
    pub fn header_layout(&self, chrome: &ViewerChrome, width: f32) -> HeaderLayout {
        self.reader
            .header_layout(chrome, width, &*self.window, &*self.cx)
    }
    /// Replaces the open PDF's viewer entity.
    pub fn set_pdf(&mut self, pdf: Entity<reader_pdf::PdfViewer>) {
        self.reader
            .pane
            .file_preview
            .as_mut()
            .expect("open file")
            .pdf = Some(pdf);
    }
}

/// Open with the same session and panel defaults as the inline Reader tests.
pub fn open_with_test_defaults(
    cx: &mut TestAppContext,
    launch: Launch,
) -> (FileReader, &mut VisualTestContext) {
    cx.update(|cx| cx.set_global(crate::reader_window_state::UnitTestDefaults));
    let backlinks = launch.backlinks_panel;
    open_with_opts(cx, launch.into_opts(), backlinks)
}

pub struct PreviewMetadata {
    pub image: bool,
    pub details: String,
}

impl PreviewMetadata {
    pub fn load(root: &Path, rel: &str) -> anyhow::Result<Self> {
        let preview = reader_files::FilePreview::load(root, rel)?;
        Ok(Self {
            image: preview.image,
            details: preview.details,
        })
    }
}

impl FileReader {
    pub fn show_row_menu(&self, row: &'static str, visual: &mut VisualTestContext) {
        let popup = visual.update(|window, cx| {
            let reader = self.entity.clone();
            PopupMenu::build(window, cx, move |menu, window, cx| {
                crate::reader_sidebar_view::reader_item_menu(menu, &reader, row.into(), window, cx)
            })
        });
        self.entity.update_in(visual, |r, window, cx| {
            popup.focus_handle(cx).focus(window, cx);
            r.file_menu = Some((popup.clone(), point(px(40.), px(40.))));
            cx.notify();
        });
    }
}

impl ReaderMut<'_, '_> {
    pub fn dismiss_row_menu(&mut self) {
        self.reader.file_menu = None;
        self.window.focus(&self.reader.focus_handle, self.cx);
    }

    pub fn toggle_live_preview(&mut self) {
        self.reader.toggle_live_preview(self.window, self.cx);
    }
    pub fn source_live_preview(&self) -> bool {
        self.reader.source_live_preview()
    }
    pub fn file_editor_find_target(&self) -> Option<crate::reader_find_field::Target> {
        self.reader.file_editor_find_target(self.cx)
    }
    pub fn drop_editing(&mut self) {
        self.reader.pane.editing = None;
    }
    pub fn file_action(&mut self, action: reader_files::FileAction) {
        self.reader.file_action(action, self.window, self.cx);
    }
    pub fn copy_document_link(&mut self) {
        self.reader.copy_document_link(self.window, self.cx);
    }
    pub fn selected_title(&self) -> String {
        self.reader.selected_title()
    }
    pub fn note_label(&self, path: &str) -> String {
        self.reader.note_label(path)
    }
    pub fn last_history_entry(&self) -> &str {
        self.reader.pane.navigation.history.paths().last().unwrap()
    }
    pub fn preview_image(&self) -> bool {
        self.reader.pane.file_preview.as_ref().unwrap().image
    }
    pub fn preview_has_text(&self) -> bool {
        self.reader
            .pane
            .file_preview
            .as_ref()
            .unwrap()
            .text
            .is_some()
    }
    pub fn preview_has_log(&self) -> bool {
        self.reader
            .pane
            .file_preview
            .as_ref()
            .unwrap()
            .log
            .is_some()
    }
}
