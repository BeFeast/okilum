//! Fixture entry points for the progressive loading integration harness
//! (`tests/reader.rs` (`reader_loading`), epic #3241). Compiled only into the
//! `reader-test-support` library. The preparation workers and their `Event`
//! stream are reached directly; `Reader` stays private to the app and is
//! reached through the `Reader` handle, whose `ReaderRef`/`ReaderMut` views
//! name each field the former in-app tests read or set.
//!
//! The launch options are `reader_open::fixture::Opts`, and `test_init`
//! installs the same `cfg(test)` Reader defaults as that harness.
use super::QuickFolderRefresh;
pub use super::{Cancellation, Event};
use crate::reader_open::fixture as open_fixture;
use anyhow::Result;
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, TestAppContext, UniformListScrollHandle,
    VisualTestContext, Window,
};
use gpui_component::input::{EditorState, InputState};
use gpui_component::text::{TextView, TextViewState};
use gpui_component::Root;
use okilum_core::{Searcher, Vault, VaultWatcher};
use okilum_shell_platform::reader_cache;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use crate::prepared_links::fixture::markdown_plugins;
#[cfg(any(unix, windows))]
pub use crate::reader_external_changes::open_first_session;
pub use open_fixture::{bind_keys, test_init, FirstDocumentRead, IndexBuildHook, Opts};

/// The worker's in-memory search budget (`MAX_MEMORY_SEARCH_BYTES`).
pub const MAX_MEMORY_SEARCH_BYTES: usize = super::MAX_MEMORY_SEARCH_BYTES;

fn opts(opts: &Opts) -> crate::Opts {
    opts.clone().into()
}

pub fn prepare_first(opts: &Opts, cancel: &Cancellation) -> Result<Event> {
    super::prepare_first(&self::opts(opts), cancel)
}

pub fn prepare_first_with_last_document(
    opts: &Opts,
    cancel: &Cancellation,
    last_document: impl FnOnce(&Path) -> Result<Option<String>>,
) -> Result<Event> {
    super::prepare_first_with_last_document(&self::opts(opts), cancel, last_document)
}

pub fn prepare_rest(
    root: &Path,
    opts: &Opts,
    cancel: &Cancellation,
    send: &async_channel::Sender<Event>,
) -> Result<Event> {
    super::prepare_rest(root, &self::opts(opts), cancel, send)
}

pub fn prepare_rest_with_reader(
    root: &Path,
    opts: &Opts,
    cancel: &Cancellation,
    send: &async_channel::Sender<Event>,
    read: &mut impl FnMut(&Path) -> std::io::Result<Vec<u8>>,
) -> Result<Event> {
    super::prepare_rest_with_reader(root, &self::opts(opts), cancel, send, read)
}

pub fn prepare_rest_with_io(
    root: &Path,
    opts: &Opts,
    cancel: &Cancellation,
    send: &async_channel::Sender<Event>,
    read: &mut impl FnMut(&Path) -> std::io::Result<Vec<u8>>,
    watch: impl FnOnce(&Path) -> Result<VaultWatcher>,
    memory_search_budget: usize,
) -> Result<Event> {
    super::prepare_rest_with_io(
        root,
        &self::opts(opts),
        cancel,
        send,
        read,
        watch,
        memory_search_budget,
    )
}

pub fn prepare_rest_with_snapshot(
    root: &Path,
    opts: &Opts,
    cancel: &Cancellation,
    send: &async_channel::Sender<Event>,
    previous: Option<okilum_core::vault::warm::Snapshot>,
) -> Result<Event> {
    prepare_rest_with_early_now(root, opts, cancel, send, previous, &|_| {})
}

/// `prepare_rest_with_snapshot`, giving `early_now` each snapshot that Now's
/// early rows are built from.
pub fn prepare_rest_with_early_now(
    root: &Path,
    opts: &Opts,
    cancel: &Cancellation,
    send: &async_channel::Sender<Event>,
    previous: Option<okilum_core::vault::warm::Snapshot>,
    early_now: &dyn Fn(&okilum_core::vault::warm::Snapshot),
) -> Result<Event> {
    super::prepare_rest_with_snapshot(root, &self::opts(opts), cancel, send, previous, early_now)
}

pub fn load_source_bank(root: &Path, opts: &Opts) -> Option<okilum_core::vault::warm::Snapshot> {
    super::load_source_bank(root, &self::opts(opts))
}

#[allow(clippy::too_many_arguments)] // Mirrors the worker's own signature.
pub fn prepare_search_generation(
    vault: &Vault,
    snapshot: Option<&okilum_core::vault::warm::Snapshot>,
    documents: &mut Option<Vec<okilum_core::search::SearchDocument>>,
    base: &Path,
    destination: &Path,
    opts: &Opts,
    cancel: &Cancellation,
    send: &async_channel::Sender<Event>,
) -> Result<Searcher> {
    super::prepare_search_generation(
        vault,
        snapshot,
        documents,
        base,
        destination,
        &self::opts(opts),
        cancel,
        send,
    )
}

pub fn prepare_search_batch(
    vault: &Vault,
    documents: &[okilum_core::search::SearchDocument],
    removed: &[String],
    base: &Path,
    prior: &Path,
    cancel: &Cancellation,
) -> Result<Option<(Searcher, String, reader_cache::GenerationPin)>> {
    super::prepare_search_batch(vault, documents, removed, base, prior, cancel)
}

pub fn open_completed_generation(destination: &Path) -> Option<Searcher> {
    super::open_completed_generation(destination)
}

pub use super::loading_ui::{warm_phase_needs_progress, warm_publish_needs_progress};

/// The quick viewer's shallow listing of `folder` (`quick_folder`).
pub fn quick_folder(
    root: &Path,
    folder: &str,
    previous: &[okilum_core::vault::VaultEntry],
    cancel: &Cancellation,
) -> Result<Vault> {
    super::quick_folder(root, folder, previous, cancel)
}

pub fn quick_vault(root: &Path, entries: Vec<okilum_core::vault::VaultEntry>) -> Vault {
    super::quick_vault(root, entries)
}

pub mod reader_open {
    use super::Opts;
    pub fn cache_path_for(
        root: &std::path::Path,
        opts: &Opts,
    ) -> anyhow::Result<std::path::PathBuf> {
        crate::reader_open::cache_path_for(root, &super::opts(opts))
    }
    pub fn install(cx: &mut gpui::App) {
        crate::reader_open::install(cx);
    }
}

// The shell's `reader_sync_conflicts` module is Linux-only (lib.rs).
#[cfg(target_os = "linux")]
pub mod reader_sync_conflicts {
    pub fn recover_before_open(opts: &super::Opts) -> Vec<String> {
        crate::reader_sync_conflicts::recover_before_open(&super::opts(opts))
    }
}

pub mod reader_open_windows {
    pub use okilum_shell_kit::reader_open_windows::load_session_windows;
    pub fn install(directory: std::path::PathBuf, cx: &mut gpui::App) {
        crate::reader_open_windows::install(directory, cx);
    }
}

pub mod reader_ui_state {
    pub use okilum_shell_kit::reader_ui_state::{Layout, NoteOpenMode};
    pub fn install(directory: &std::path::Path, cx: &mut gpui::App) {
        crate::reader_ui_state::install(directory, cx);
    }
    pub fn record(root: &std::path::Path, layout: Layout, active: bool, cx: &mut gpui::App) {
        crate::reader_ui_state::record(root, layout, active, cx);
    }
    pub fn set_note_open_mode(mode: NoteOpenMode, cx: &mut gpui::App) {
        crate::reader_ui_state::set_note_open_mode(mode, cx);
    }
    pub fn flush(cx: &mut gpui::App) {
        crate::reader_ui_state::flush(cx);
    }
}

pub mod reader_update_restart {
    use std::path::PathBuf;
    /// One window an update restart reopens (`reader_update_restart::Window`).
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Window {
        Vault { root: PathBuf, note: Option<String> },
        File { path: PathBuf },
        Quick { root: PathBuf, note: Option<String> },
    }
    /// The windows an update restart would reopen.
    pub fn capture(cx: &gpui::App) -> Vec<Window> {
        use crate::reader_update_restart::Window as W;
        crate::reader_update_restart::capture(cx)
            .into_iter()
            .map(|window| match window {
                W::Vault { root, note } => Window::Vault { root, note },
                W::File { path } => Window::File { path },
                W::Quick { root, note } => Window::Quick { root, note },
            })
            .collect()
    }
    /// Run the Linux update-restart preparation boundary (`reader_update_restart::prepare`).
    #[cfg(target_os = "linux")]
    pub fn prepare(cx: &mut gpui::App) -> anyhow::Result<Vec<std::ffi::OsString>> {
        crate::reader_update_restart::prepare(cx)
    }
}

/// The deferred Source-open probe (`source_open_probe`, #3073).
pub mod source_open_probe {
    pub fn reset() {
        crate::reader_loading::source_open_probe::reset();
    }
    pub fn held() -> u32 {
        crate::reader_loading::source_open_probe::held()
    }
    pub fn shown_before_preview() -> bool {
        crate::reader_loading::source_open_probe::shown_before_preview()
    }
    pub fn ui_ms() -> f64 {
        crate::reader_loading::source_open_probe::ui_ms()
    }
}

/// A Reader built directly, as a window's `Reader::new` does.
pub fn new_reader(opts: Opts, window: &mut Window, cx: &mut App) -> Reader {
    Reader(cx.new(|cx| crate::Reader::new(opts.into(), window, cx)))
}

/// `Root` over a Reader view, for `add_window_view`.
pub fn root_view(reader: &Reader, window: &mut Window, cx: &mut Context<Root>) -> Root {
    Root::new(reader.0.clone(), window, cx)
}

/// Opens a Reader window over `opts` without registering any app globals.
pub fn open_reader(cx: &mut TestAppContext, opts: Opts) -> (Reader, &mut VisualTestContext) {
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = new_reader(opts, window, cx);
        reader = Some(view.clone());
        root_view(&view, window, cx)
    });
    (reader.unwrap(), visual)
}

/// One Reader view.
#[derive(Clone, PartialEq)]
pub struct Reader(Entity<crate::Reader>);

impl std::fmt::Debug for Reader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Reader").field(&self.0.entity_id()).finish()
    }
}

impl Reader {
    pub fn show_settings(&self, cx: &mut App) {
        crate::reader_settings::show(Some(self.0.downgrade()), cx);
    }

    pub fn entity_id(&self) -> EntityId {
        self.0.entity_id()
    }
    pub fn read<'a>(&self, cx: &'a App) -> ReaderRef<'a> {
        ReaderRef(self.0.read(cx))
    }
    pub fn read_with<R>(
        &self,
        cx: &VisualTestContext,
        f: impl FnOnce(&ReaderRef<'_>, &App) -> R,
    ) -> R {
        self.0.read_with(cx, |reader, cx| f(&ReaderRef(reader), cx))
    }
    pub fn update<R>(
        &self,
        cx: &mut VisualTestContext,
        f: impl FnOnce(&mut ReaderMut<'_>, &mut ReaderCx<'_, '_>) -> R,
    ) -> R {
        self.0.update(cx, |reader, cx| {
            f(&mut ReaderMut(reader), &mut ReaderCx(cx))
        })
    }
    pub fn update_in<R>(
        &self,
        cx: &mut VisualTestContext,
        f: impl FnOnce(&mut ReaderMut<'_>, &mut Window, &mut ReaderCx<'_, '_>) -> R,
    ) -> R {
        self.0.update_in(cx, |reader, window, cx| {
            f(&mut ReaderMut(reader), window, &mut ReaderCx(cx))
        })
    }
}

/// The Reader's `Context`, as an `App`.
pub struct ReaderCx<'a, 'b>(&'a mut Context<'b, crate::Reader>);

impl ReaderCx<'_, '_> {
    pub fn app(&mut self) -> &mut App {
        self.0
    }
    pub fn notify(&mut self) {
        self.0.notify();
    }
}

impl std::ops::Deref for ReaderCx<'_, '_> {
    type Target = App;
    fn deref(&self) -> &App {
        self.0
    }
}

impl std::ops::DerefMut for ReaderCx<'_, '_> {
    fn deref_mut(&mut self) -> &mut App {
        self.0
    }
}

/// Read access to one Reader's state.
pub struct ReaderRef<'a>(&'a crate::Reader);

impl ReaderRef<'_> {
    pub fn reader_window(&self) -> gpui::AnyWindowHandle {
        self.0.reader_window
    }

    pub fn quick_open_inventory(&self) -> &Option<Arc<Vec<okilum_core::vault::Note>>> {
        &self.0.quick_open.inventory
    }
}

/// One Reader inside its entity's update.
pub struct ReaderMut<'a>(&'a mut crate::Reader);

/// The Reader's active or last preparation (`Loading`).
pub struct LoadingRef<'a>(&'a super::Loading);

impl LoadingRef<'_> {
    pub fn generation(&self) -> &u64 {
        &self.0.generation
    }
    pub fn phase(&self) -> &String {
        &self.0.phase
    }
    pub fn active(&self) -> &bool {
        &self.0.active
    }
    pub fn published(&self) -> &bool {
        &self.0.published
    }
    pub fn warm(&self) -> &bool {
        &self.0.warm
    }
    pub fn show_progress(&self) -> &bool {
        &self.0.show_progress
    }
    pub fn network(&self) -> &bool {
        &self.0.network
    }
    pub fn network_waiting(&self) -> &bool {
        &self.0.network_waiting
    }
    pub fn replaced_root(&self) -> &Option<PathBuf> {
        &self.0.replaced_root
    }
    /// The preparation's launch options; an unchanged copy retries exactly.
    pub fn opts(&self) -> Opts {
        self.0.opts.clone().into()
    }
}

/// The accessors shared by `ReaderRef` and `ReaderMut`, each named after the
/// field it returns.
macro_rules! reader_fields {
    () => {
        pub fn view(&self) -> ReaderRef<'_> {
            ReaderRef(&*self.0)
        }
        pub fn vault_root(&self) -> &PathBuf {
            &self.0.vault_root
        }
        pub fn single_file(&self) -> &bool {
            &self.0.single_file
        }
        pub fn searcher(&self) -> &Option<Arc<Searcher>> {
            &self.0.searcher
        }
        pub fn vault(&self) -> &Arc<Vault> {
            &self.0.vault
        }
        pub fn watcher(&self) -> &Option<VaultWatcher> {
            &self.0.watcher
        }
        pub fn index_dir(&self) -> &Option<PathBuf> {
            &self.0.index_dir
        }
        pub fn cache_lease(&self) -> &Option<Arc<reader_cache::Lease>> {
            &self.0.cache_lease
        }
        pub fn watcher_generation(&self) -> &u64 {
            &self.0.watcher_generation
        }
        pub fn quick_folders(&self) -> &std::collections::BTreeSet<String> {
            &self.0.quick_folders
        }
        pub fn incremental_state(&self) -> &Option<okilum_core::vault::warm::incremental::State> {
            &self.0.incremental_state
        }
        pub fn panel_settings(&self) -> &Option<PathBuf> {
            &self.0.panel_settings
        }
        pub fn panel_widths(&self) -> &okilum_shell_kit::reader_layout::Widths {
            &self.0.panel_widths
        }
        pub fn panel_preferences_ready(&self) -> &bool {
            &self.0.panel_preferences_ready
        }
        pub fn tree(&self) -> &okilum_shell_kit::reader_tree::Tree {
            &self.0.tree
        }
        pub fn tree_scroll(&self) -> &UniformListScrollHandle {
            &self.0.tree_scroll
        }
        pub fn note_encoding(&self) -> &okilum_core::text_encoding::TextEncoding {
            &self.0.note_encoding
        }
        pub fn quick_open_rows(&self) -> &Vec<okilum_core::SearchHit> {
            &self.0.quick_open.model.rows
        }
        pub fn link_notice(&self) -> Option<&str> {
            self.0.link_notice.as_deref()
        }
        pub fn loading(&self) -> LoadingRef<'_> {
            LoadingRef(self.0.loading.as_ref().unwrap())
        }
        pub fn loading_opt(&self) -> Option<LoadingRef<'_>> {
            self.0.loading.as_ref().map(LoadingRef)
        }
        /// The status line and its tooltip, as rendered.
        pub fn loading_line(&self) -> Option<(String, String)> {
            let phase = self.0.loading_phase()?;
            Some((phase.line().to_owned(), phase.tooltip().to_owned()))
        }
        pub fn document_ready(&self) -> bool {
            self.0.document_ready()
        }
        pub fn selected_file(&self) -> &str {
            self.0.selected_file()
        }
        pub fn deleted_current(&self) -> bool {
            self.0.deleted_current().is_some()
        }
        pub fn source_text(&self, cx: &App) -> Option<String> {
            self.0.source_text(cx)
        }
        /// The shared session watches natively (`reader_session::has_native_watcher`).
        pub fn has_native_watcher(&self) -> bool {
            self.0
                .shared_session
                .as_ref()
                .is_some_and(crate::reader_session::has_native_watcher)
        }
        pub fn shared_session_is_none(&self) -> bool {
            self.0.shared_session.is_none()
        }
        pub fn backlink_titles_is_empty(&self) -> bool {
            self.0.backlink_titles.is_empty()
        }
        pub fn inbox_is_empty(&self) -> bool {
            self.0.inbox.is_empty()
        }
        pub fn inbox_source_is_some(&self) -> bool {
            self.0.inbox_source.is_some()
        }
        /// The palette offers «Switch to single file mode».
        pub fn palette_offers_switch_window_mode(&self) -> bool {
            self.0.palette_items().iter().any(|(_, item)| {
                matches!(
                    item,
                    okilum_shell_kit::quick_open::PaletteItem::SwitchWindowMode
                )
            })
        }
        // The open document's pane.
        pub fn current_rel(&self) -> &String {
            &self.0.pane.current_rel
        }
        pub fn note_source(&self) -> &String {
            &self.0.pane.note_source
        }
        pub fn note_canonical_source(&self) -> &Option<Arc<str>> {
            &self.0.pane.note_canonical_source
        }
        pub fn outside_link(&self) -> &bool {
            &self.0.pane.outside_link
        }
        pub fn content(&self) -> &Entity<TextViewState> {
            &self.0.pane.content
        }
        pub fn find_input(&self) -> &Entity<InputState> {
            &self.0.pane.find_input
        }
        pub fn navigation_history(&self) -> &[String] {
            self.0.pane.navigation.history.paths()
        }
        pub fn outline(&self) -> &Vec<okilum_core::document_links::HeadingEntry> {
            &self.0.pane.outline
        }
        pub fn properties(&self) -> &Result<Vec<okilum_core::properties::Property>, String> {
            &self.0.pane.properties
        }
        pub fn link_identities(
            &self,
        ) -> &Arc<Vec<okilum_core::document_links::prepared::LinkIdentity>> {
            &self.0.pane.link_identities
        }
        pub fn link_original_source(&self) -> &Option<Arc<str>> {
            &self.0.pane.link_original_source
        }
        pub fn deleted_note_is_none(&self) -> bool {
            self.0.pane.deleted_note.is_none()
        }
        pub fn backlinks_is_empty(&self) -> bool {
            self.0.pane.backlinks.is_empty()
        }
        pub fn backlink_groups_is_empty(&self) -> bool {
            self.0.pane.backlink_groups.is_empty()
        }
        /// The Source/Live Preview editor's input, while one is open.
        pub fn editing(&self) -> Option<Entity<EditorState>> {
            self.0
                .pane
                .editing
                .as_ref()
                .map(|editing| editing.test_input())
        }
        /// The typed file viewer's text, log and code entities.
        pub fn file_preview_ids(&self) -> (Option<EntityId>, Option<EntityId>, Option<EntityId>) {
            let preview = self
                .0
                .pane
                .file_preview
                .as_ref()
                .expect("typed file is displayed");
            (
                preview.text.as_ref().map(Entity::entity_id),
                preview.log.as_ref().map(Entity::entity_id),
                preview.code.as_ref().map(Entity::entity_id),
            )
        }
        /// The typed file viewer shows a delimited table.
        pub fn file_preview_has_table(&self, cx: &App) -> bool {
            self.0
                .pane
                .file_preview
                .as_ref()
                .unwrap()
                .code
                .as_ref()
                .unwrap()
                .read(cx)
                .table_view()
                .is_some()
        }
    };
}

impl ReaderRef<'_> {
    reader_fields!();
}

impl ReaderMut<'_> {
    reader_fields!();

    pub fn vault_mut(&mut self) -> &mut Arc<Vault> {
        &mut self.0.vault
    }
    pub fn tree_mut(&mut self) -> &mut okilum_shell_kit::reader_tree::Tree {
        &mut self.0.tree
    }
    pub fn panels_mut(&mut self) -> &mut okilum_shell_kit::reader_layout::Panels {
        &mut self.0.panels
    }
    pub fn set_watcher_poll_hold(&mut self, hold: async_channel::Receiver<()>) {
        self.0.watcher_poll_hold = Some(hold);
    }
    pub fn bump_watcher_generation(&mut self) {
        self.0.watcher_generation = self.0.watcher_generation.wrapping_add(1);
    }
    pub fn set_network(&mut self, network: bool) {
        self.0.loading.as_mut().unwrap().network = network;
    }
    pub fn set_limited_external_refresh(&mut self, limited: bool) {
        self.0.loading.as_mut().unwrap().limited_external_refresh = limited;
    }
    pub fn set_editing_value(&mut self, value: &str, window: &mut Window, cx: &mut ReaderCx) {
        self.0
            .pane
            .editing
            .as_ref()
            .unwrap()
            .set_value(value, window, cx.0);
    }
    pub fn set_panel_width(&mut self, panel: okilum_shell_kit::reader_layout::Panel, width: f32) {
        self.0.set_panel_width(panel, width);
    }
    pub fn persist_panel_width(&mut self, panel: okilum_shell_kit::reader_layout::Panel) {
        self.0.persist_panel_width(panel);
    }
    pub fn sync_tree(&mut self) {
        self.0.sync_tree();
    }
    /// The Reader's own Markdown configuration of its document view
    /// (`reader_plugins`), as its preparation applies it.
    pub fn reader_plugins(&mut self, cx: &mut ReaderCx) -> TextView {
        let reader = &*self.0;
        crate::reader_markdown::reader_plugins(
            reader.vault_root.clone(),
            TextView::new(&reader.pane.content),
            cx.0.entity().downgrade(),
            reader.sel_format,
            reader.pane.prepared_links.clone(),
            &reader.pane.link_identities,
            reader.agent_document_enabled(cx.0),
        )
    }
    pub fn start_loading(&mut self, opts: Opts, window: &mut Window, cx: &mut ReaderCx) {
        self.0.start_loading(opts.into(), window, cx.0);
    }
    pub fn start_preparation(
        &mut self,
        opts: Opts,
        refresh: Option<okilum_core::Changes>,
        window: &mut Window,
        cx: &mut ReaderCx,
    ) {
        self.0.start_preparation(opts.into(), refresh, window, cx.0);
    }
    pub fn apply_preparation_event(
        &mut self,
        generation: u64,
        event: Event,
        window: &mut Window,
        cx: &mut ReaderCx,
    ) {
        self.0
            .apply_preparation_event(generation, event, window, cx.0);
    }
    pub fn cancel_loading(&mut self, cx: &mut ReaderCx) {
        self.0.cancel_loading(cx.0);
    }
    pub fn retry_loading(&mut self, window: &mut Window, cx: &mut ReaderCx) {
        self.0.retry_loading(window, cx.0);
    }
    pub fn refresh_inventory(
        &mut self,
        changes: okilum_core::Changes,
        window: &mut Window,
        cx: &mut ReaderCx,
    ) {
        self.0.refresh_inventory(changes, window, cx.0);
    }
    pub fn refresh_inventory_unshared(
        &mut self,
        changes: okilum_core::Changes,
        force_source_read: bool,
        window: &mut Window,
        cx: &mut ReaderCx,
    ) {
        self.0
            .refresh_inventory_unshared(changes, force_source_read, window, cx.0);
    }
    pub fn reconcile_inventory_document(
        &mut self,
        sources: &std::collections::HashMap<String, String>,
        window: &mut Window,
        cx: &mut ReaderCx,
    ) {
        self.0.reconcile_inventory_document(sources, window, cx.0);
    }
    pub fn reconcile_published_document(&mut self, window: &mut Window, cx: &mut ReaderCx) {
        self.0.reconcile_published_document(window, cx.0);
    }
    pub fn close_note(&mut self, window: &mut Window, cx: &mut ReaderCx) {
        self.0.close_note(window, cx.0);
    }
    pub fn open_note(
        &mut self,
        rel: &str,
        jump: Option<&str>,
        window: &mut Window,
        cx: &mut ReaderCx,
    ) {
        self.0.open_note(rel, jump, window, cx.0);
    }
    pub fn open_selected_note(
        &mut self,
        rel: &str,
        jump: Option<&str>,
        heading: Option<&str>,
        window: &mut Window,
        cx: &mut ReaderCx,
    ) {
        self.0.open_selected_note(rel, jump, heading, window, cx.0);
    }
    pub fn toggle_source(&mut self, window: &mut Window, cx: &mut ReaderCx) {
        self.0.toggle_source(window, cx.0);
    }
    pub fn open_live_preview(&mut self, window: &mut Window, cx: &mut ReaderCx) {
        self.0.open_live_preview(window, cx.0);
    }
    pub fn save_source(&mut self, cx: &mut ReaderCx) -> bool {
        self.0.save_source(cx.0)
    }
    pub fn resolve_source(&mut self, overwrite: bool, window: &mut Window, cx: &mut ReaderCx) {
        self.0.resolve_source(overwrite, window, cx.0);
    }
    pub fn switch_window_mode(&mut self, window: &mut Window, cx: &mut ReaderCx) {
        self.0.switch_window_mode(window, cx.0);
    }
    pub fn show_unreadable_items(&mut self, window: &mut Window, cx: &mut ReaderCx) {
        self.0.show_unreadable_items(window, cx.0);
    }
    pub fn open_find(&mut self, window: &mut Window, cx: &mut ReaderCx) {
        self.0.open_find(window, cx.0);
    }
    pub fn run_find(&mut self, window: &mut Window, cx: &mut ReaderCx) {
        self.0.run_find(window, cx.0);
    }
    pub fn dismiss(&mut self, window: &mut Window, cx: &mut ReaderCx) {
        self.0.dismiss(window, cx.0);
    }
    pub fn poll_vault(&mut self, window: &mut Window, cx: &mut ReaderCx) {
        self.0.poll_vault(window, cx.0);
    }
    pub fn open_quick_open(&mut self, all: bool, window: &mut Window, cx: &mut ReaderCx) {
        self.0.open_quick_open(all, window, cx.0);
    }
    /// Types `query` into the open Quick Open field.
    pub fn set_quick_open_input(&mut self, query: &str, window: &mut Window, cx: &mut ReaderCx) {
        self.0
            .quick_open
            .input
            .update(cx.0, |input, cx| input.set_value(query, window, cx));
    }
    pub fn refresh_quick_open(&mut self, cx: &mut ReaderCx) {
        self.0.refresh_quick_open(cx.0);
    }
    pub fn set_link_notice(&mut self, notice: &str) {
        self.0.link_notice = Some(notice.into());
    }
    pub fn load_quick_folder(&mut self, folder: String, cx: &mut ReaderCx) {
        self.0.load_quick_folder(folder, cx.0);
    }
    pub fn sync_sidebar(&mut self, cx: &mut ReaderCx) {
        self.0.sync_sidebar(cx.0);
    }
    /// Starts a shallow listing request of `folder` (`QuickFolderRefresh::begin`).
    pub fn begin_quick_folder_refresh(&mut self, folder: String) -> QuickFolderRequest {
        QuickFolderRequest(QuickFolderRefresh::begin(self.0, folder))
    }
    pub fn publish_quick_folder_refresh(
        &mut self,
        refresh: QuickFolderRequest,
        result: Result<Vault>,
        cx: &mut ReaderCx,
    ) {
        self.0.publish_quick_folder_refresh(refresh.0, result, cx.0);
    }
}

/// One shallow listing request's identity (`QuickFolderRefresh`).
pub struct QuickFolderRequest(QuickFolderRefresh);

pub use okilum_shell_kit::reader_file_selection::Selection;
pub use okilum_shell_platform::reader_file_watch::read_selected_source;

impl ReaderMut<'_> {
    pub fn folder_selection(&self) -> Selection {
        self.0.folder_selection()
    }

    pub fn selection_is_current(&self, selected: &Selection) -> bool {
        self.0.folder_selection_is_current(selected)
    }

    pub fn publish_single_folder_document(
        &mut self,
        selected: Selection,
        source: Option<String>,
        window: &mut Window,
        cx: &mut ReaderCx,
    ) {
        self.0
            .publish_single_folder_document(selected, source, window, cx.0);
    }
}

/// Match the Trash tests that initialize components without installing app hooks.
#[cfg(unix)]
pub fn init_components(cx: &mut App) {
    gpui_component::init(cx);
    cx.set_global(crate::reader_window_state::UnitTestDefaults);
}

#[cfg(unix)]
impl ReaderRef<'_> {
    pub fn trash_items(&self) -> Vec<crate::reader_trash_fs::Trashed> {
        self.0.trash_undo.items()
    }
    pub fn trash_redo(&self) -> &[(PathBuf, String)] {
        self.0.trash_undo.redo()
    }
    pub fn trash_visible(&self) -> bool {
        self.0.trash_undo.visible()
    }
    pub fn trash_pending(&self) -> bool {
        self.0.trash_pending
    }
}

#[cfg(unix)]
impl ReaderMut<'_> {
    pub fn trash_pending(&self) -> bool {
        self.0.trash_pending
    }
    pub fn push_trashed(&mut self, item: crate::reader_trash_fs::Trashed) {
        self.0.trash_undo.push_fixture(item, Vec::new());
    }
    pub fn push_trash_progress(&self, window: &mut Window, cx: &mut ReaderCx) {
        self.0.fixture_push_trash_progress(window, cx.0);
    }
    pub fn show_trash_toast(&mut self, window: &mut Window, cx: &mut ReaderCx) {
        self.0.fixture_show_trash_toast(window, cx.0);
    }
    pub fn dismiss_trash_toast(&mut self, window: &mut Window, cx: &mut ReaderCx) {
        self.0.dismiss_trash_toast(window, cx.0);
    }
    pub fn undo_last_trash(&mut self, window: &mut Window, cx: &mut ReaderCx) {
        self.0.undo_last_trash(window, cx.0);
    }
    pub fn redo_last_trash(&mut self, window: &mut Window, cx: &mut ReaderCx) {
        self.0.redo_last_trash(window, cx.0);
    }
    pub fn delete_path(&mut self, path: String, window: &mut Window, cx: &mut ReaderCx) {
        self.0.delete_path(path, window, cx.0);
    }
    pub fn track_deleted_note(&mut self, cx: &mut ReaderCx) -> bool {
        self.0.track_deleted_note(&Default::default(), cx.0)
    }
    pub fn reveal_in_tree(&mut self, path: &str, window: &mut Window, cx: &mut ReaderCx) {
        self.0.reveal_in_tree(path, window, cx.0);
    }
}

impl crate::Reader {
    /// The folder's listing is answered: refused, or in order. Only a window
    /// opened on one file lists folders this way.
    pub(crate) fn answer_root_listing(&mut self, refused: bool, cx: &mut gpui::Context<Self>) {
        let single_file = std::mem::replace(&mut self.single_file, true);
        let request = QuickFolderRefresh::begin(self, String::new());
        let result = if refused {
            Err(anyhow::anyhow!("Permission denied"))
        } else {
            super::quick_folder(&self.vault_root, "", &[], &Cancellation::default())
        };
        self.publish_quick_folder_refresh(request, result, cx);
        self.single_file = single_file;
    }
}
