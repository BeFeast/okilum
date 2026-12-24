//! Fixture entry points for the open/launch integration harness
//! (`tests/reader.rs` (`reader_open`), epic #3241). Compiled only into the
//! `reader-test-support` library; `Reader`, `Opts` and the open globals stay
//! private to the app and are reached through the narrow handles below.
//!
//! `init` installs the app's unit-test defaults (`UnitTestDefaults`): Readers
//! start with both side panels closed (#321), take the `TestSessionDirectory`
//! when no state directory is given, and keep the asynchronous first
//! publication, exactly as the former in-app tests ran under `cfg(test)`.
use crate::{reader_open as open, Reader};
use anyhow::Result;
use gpui::{
    AnyView, AnyWindowHandle, App, AppContext as _, Context, Entity, EntityId, WeakEntity, Window,
};
use gpui_component::Root;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use okilum_shell_kit::open_prompts::{
    create_vault_folder, destination_order, fitted_height, picker_path, picker_prompt, Destination,
    OpenError, DESTINATION_MIN_WIDTH, DESTINATION_PADDING, DESTINATION_WIDTH, FRAME_BORDER,
};
pub use okilum_shell_viewers::reader_open_intent::OpenIntent;
pub const VAULT_URL_PREFIX: &str = open::VAULT_URL_PREFIX;
pub const SINGLE_FILE_URL_PREFIX: &str = open::SINGLE_FILE_URL_PREFIX;

/// The launch options the tests set or read; every other `Opts` field keeps
/// its default. The loading hooks (holds, build/read hooks, in-place search
/// publication) are the ones the in-app loading tests set under `cfg(test)`.
#[derive(Default, Clone)]
pub struct Opts {
    pub vault: Option<PathBuf>,
    pub note: Option<String>,
    pub open_path: Option<PathBuf>,
    pub single_file: bool,
    pub read_only: bool,
    pub defer_loading: bool,
    pub session_directory: Option<PathBuf>,
    pub index_dir: Option<PathBuf>,
    pub cache_base_override: Option<PathBuf>,
    pub extra_logs: Vec<PathBuf>,
    pub no_history: bool,
    pub link: Option<String>,
    pub query: Option<String>,
    pub jump: bool,
    pub copy_source: bool,
    pub managed_workspace: bool,
    pub brain_endpoint: Option<std::net::SocketAddr>,
    pub exact_restore: bool,
    pub force_source_read: bool,
    pub diagnostics: Option<okilum_shell_platform::diagnostic_trace::Trace>,
    pub cache_lease: Option<Arc<okilum_shell_platform::reader_cache::Lease>>,
    pub panel_settings_override: Option<PathBuf>,
    pub preparation_hold: Option<async_channel::Receiver<()>>,
    pub validation_hold: Option<async_channel::Receiver<()>>,
    pub panel_preferences_hold: Option<async_channel::Receiver<()>>,
    pub rest_snapshot_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    pub index_build_hook: Option<IndexBuildHook>,
    pub first_document_read: Option<FirstDocumentRead>,
    pub search_publish_in_place: bool,
    /// The app's own options this mirror was read from, if any: converting
    /// back keeps every field the mirror does not carry (an exact retry).
    pub launch: Option<Launch>,
}

/// Called at each search index build checkpoint with the staging directory.
pub type IndexBuildHook = Arc<dyn Fn(&Path) + Send + Sync>;
/// Replaces the first document's read in candidate publication.
pub type FirstDocumentRead = Arc<dyn Fn(&Path) -> std::io::Result<Vec<u8>> + Send + Sync>;

/// A Reader's complete launch options, opaque to the harness.
#[derive(Clone)]
pub struct Launch(Box<crate::Opts>);

impl Opts {
    /// `base` with every field of this mirror applied; the fields the mirror
    /// does not carry keep `base`'s values (an exact retry of a Reader's own
    /// launch options).
    pub(crate) fn over(self, base: crate::Opts) -> crate::Opts {
        crate::Opts {
            vault: self.vault,
            note: self.note,
            open_path: self.open_path,
            single_file: self.single_file,
            read_only: self.read_only,
            defer_loading: self.defer_loading,
            session_directory: self.session_directory,
            index_dir: self.index_dir,
            cache_base_override: self.cache_base_override,
            extra_logs: self.extra_logs,
            no_history: self.no_history,
            link: self.link,
            query: self.query,
            jump: self.jump,
            copy_source: self.copy_source,
            managed_workspace: self.managed_workspace,
            brain_endpoint: self.brain_endpoint,
            exact_restore: self.exact_restore,
            force_source_read: self.force_source_read,
            diagnostics: self.diagnostics,
            cache_lease: self.cache_lease,
            panel_settings_override: self.panel_settings_override,
            preparation_hold: self.preparation_hold,
            validation_hold: self.validation_hold,
            panel_preferences_hold: self.panel_preferences_hold,
            rest_snapshot_hook: self.rest_snapshot_hook,
            index_build_hook: self.index_build_hook,
            first_document_read: self.first_document_read,
            search_publish_in_place: self.search_publish_in_place,
            ..base
        }
    }
}

impl From<Opts> for crate::Opts {
    fn from(mut opts: Opts) -> Self {
        let base = opts.launch.take().map(|launch| *launch.0);
        opts.over(base.unwrap_or_default())
    }
}

impl From<crate::Opts> for Opts {
    fn from(opts: crate::Opts) -> Self {
        let launch = Some(Launch(Box::new(opts.clone())));
        Opts {
            launch,
            vault: opts.vault,
            note: opts.note,
            open_path: opts.open_path,
            single_file: opts.single_file,
            read_only: opts.read_only,
            defer_loading: opts.defer_loading,
            session_directory: opts.session_directory,
            index_dir: opts.index_dir,
            cache_base_override: opts.cache_base_override,
            extra_logs: opts.extra_logs,
            no_history: opts.no_history,
            link: opts.link,
            query: opts.query,
            jump: opts.jump,
            copy_source: opts.copy_source,
            managed_workspace: opts.managed_workspace,
            brain_endpoint: opts.brain_endpoint,
            exact_restore: opts.exact_restore,
            force_source_read: opts.force_source_read,
            diagnostics: opts.diagnostics,
            cache_lease: opts.cache_lease,
            panel_settings_override: opts.panel_settings_override,
            preparation_hold: opts.preparation_hold,
            validation_hold: opts.validation_hold,
            panel_preferences_hold: opts.panel_preferences_hold,
            rest_snapshot_hook: opts.rest_snapshot_hook,
            index_build_hook: opts.index_build_hook,
            first_document_read: opts.first_document_read,
            search_publish_in_place: opts.search_publish_in_place,
        }
    }
}

/// What the command line asks for.
pub enum Command {
    Help,
    Launch(Box<Opts>),
    UninstallData { assume_yes: bool },
    BuildInfo,
}

pub fn parse_args(
    args: impl IntoIterator<Item = std::ffi::OsString>,
    defaults: Opts,
) -> Result<Command> {
    Ok(match open::parse_args(args, defaults.into())? {
        open::Command::Help => Command::Help,
        open::Command::Launch(opts) => Command::Launch(Box::new((*opts).into())),
        open::Command::UninstallData { assume_yes } => Command::UninstallData { assume_yes },
        open::Command::BuildInfo => Command::BuildInfo,
    })
}

/// The app's unit-test globals and the open handlers, with the `cfg(test)`
/// Reader defaults described in the module documentation.
pub fn test_init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    crate::reader_features::test_init(cx);
    cx.set_global(crate::reader_window_state::UnitTestDefaults);
}

pub fn bind_keys(cx: &mut App) {
    crate::bind_keys(cx);
}

pub fn install(cx: &mut App) {
    open::install(cx);
}

pub fn cache_base_with(isolated_state: Option<PathBuf>) -> Result<PathBuf> {
    open::cache_base_with(isolated_state)
}

pub fn open_error_text(error: &anyhow::Error) -> String {
    open::open_error_text(error)
}

pub fn file_url_path(value: &str) -> Result<PathBuf> {
    open::file_url_path(value)
}

pub fn finish_open(resolved: Result<Opts>, cx: &mut App) {
    open::finish_open(resolved.map(Into::into), cx);
}

pub fn finish_open_from(resolved: Result<Opts>, source: Option<WeakReader>, cx: &mut App) {
    open::finish_open_from(resolved.map(Into::into), source.map(|s| s.0), cx);
}

pub fn open_window(opts: Opts, cx: &mut App) -> Result<()> {
    open::open_window(opts.into(), cx)
}

/// A new window with no shared session and default window options.
pub fn create_window(opts: Opts, cx: &mut App) -> Result<()> {
    open::create_window(opts.into(), None, None, cx)
}

pub fn resolve(opts: Opts, cx: &mut App) -> gpui::Task<Result<Opts>> {
    let task = open::resolve(opts.into(), cx);
    cx.background_executor()
        .spawn(async move { task.await.map(Into::into) })
}

pub fn replace_vault(source: WeakReader, opts: Opts, cx: &mut App) {
    open::replace_vault(source.0, opts.into(), cx);
}

pub fn open_from_prompt(root: &Path, opts: Opts, window: &mut Window, cx: &mut App) {
    open::open_from_prompt(root, opts.into(), window, cx);
}

pub fn focused(reader: WeakReader, cx: &mut App) {
    open::focused(reader.0, cx);
}

pub fn dispatch_urls(urls: Vec<String>, cx: &mut App) {
    open::dispatch_urls(urls, cx);
}

pub fn dispatch_vault(root: &Path, cx: &mut App) {
    open::dispatch_vault(root, cx);
}

pub fn dispatch_path(path: &Path, cx: &mut App) {
    open::dispatch_path(path, cx);
}

pub fn new_window(cx: &mut App) {
    open::new_window(cx);
}

/// Dispatches «Create a new vault…» as the File menu does.
pub fn dispatch_new_vault(cx: &mut App) {
    cx.dispatch_action(&open::NewVault);
}

pub fn duplicate_window(
    source: WeakReader,
    note: Option<String>,
    cx: &mut App,
) -> gpui::Task<bool> {
    open::duplicate_window(source.0, note, cx)
}

/// An explicit note open that reuses or opens a vault window (a note link).
pub fn open_vault_note_reusing_window(root: PathBuf, note: Option<String>, cx: &mut App) {
    open::open_vault_note_reusing_window(root, note, None, cx);
}

pub fn open_deep_link(link: &str, cx: &mut App) {
    open::open_deep_link(link, cx);
}

pub fn open_deep_link_among(link: &str, known: &[PathBuf], cx: &mut App) {
    open::open_deep_link_among(link, known, cx);
}

pub fn open_outside_file_read_only(path: &Path, cx: &mut App) {
    open::open_outside_file_read_only(path, cx);
}

pub fn receive_events(receiver: async_channel::Receiver<Vec<String>>, cx: &mut App) {
    open::receive_events(receiver, cx);
}

pub fn known_roots_from(directory: Option<&Path>, cx: &App) -> Vec<PathBuf> {
    open::known_roots_from(directory, cx)
}

pub fn reusable_roots(cx: &App) -> Vec<PathBuf> {
    open::reusable_roots(cx)
}

/// Every live Reader, in registration order.
pub fn readers(cx: &App) -> Vec<OpenReader> {
    open::readers(cx).into_iter().map(OpenReader).collect()
}

/// The registry itself (`Readers`), dropped Readers included.
pub fn registered(cx: &App) -> Vec<(WeakReader, PathBuf)> {
    cx.global::<open::Readers>()
        .0
        .iter()
        .map(|(reader, root)| (WeakReader(reader.clone()), root.clone()))
        .collect()
}

pub fn reader_of(root: &Path, cx: &App) -> Option<WeakReader> {
    open::reader_of(root, cx).map(WeakReader)
}

/// Pending «Open this vault?» link prompts by folder (`LinkPrompts`).
pub fn link_prompts(cx: &App) -> BTreeMap<PathBuf, (AnyWindowHandle, Opts)> {
    cx.global::<open::LinkPrompts>()
        .0
        .iter()
        .map(|(root, (handle, opts))| (root.clone(), (*handle, opts.clone().into())))
        .collect()
}

/// The same-name vault chooser window (`LinkChooser`), if shown.
pub fn link_chooser(cx: &App) -> Option<AnyWindowHandle> {
    cx.global::<open::LinkChooser>().0
}

pub fn clear_link_chooser(cx: &mut App) {
    cx.default_global::<open::LinkChooser>().0 = None;
}

/// The chooser's vaults, each with whether the linked note is there.
pub fn link_choices(chooser: AnyWindowHandle, cx: &mut App) -> Vec<(PathBuf, bool)> {
    chooser
        .downcast::<Root>()
        .unwrap()
        .update(cx, |root, _, cx| {
            root.view()
                .clone()
                .downcast::<open::LinkVaultChoice>()
                .ok()
                .unwrap()
                .read(cx)
                .choices
                .iter()
                .map(|(root, opts)| (root.clone(), opts.is_some()))
                .collect()
        })
        .unwrap()
}

/// The vault destination prompt (Current / New / Cancel) inside its window's update.
pub struct DestinationPrompt<'a, 'b> {
    this: &'a mut open::VaultDestination,
    window: &'a mut Window,
    cx: &'a mut Context<'b, open::VaultDestination>,
}

impl DestinationPrompt<'_, '_> {
    /// Ticks «Remember my choice».
    pub fn remember(&mut self) {
        self.this.remember = true;
    }
    pub fn source_is_open(&mut self) -> bool {
        self.this.source_is_open(self.cx)
    }
    /// `current` replaces the source window's vault; otherwise a new window.
    pub fn answer(&mut self, current: bool) {
        self.this.answer(current, self.window, self.cx);
    }
    pub fn app(&mut self) -> &mut App {
        self.cx
    }
}

/// Runs `f` on the destination prompt shown in `prompt`.
pub fn with_destination<R>(
    prompt: AnyWindowHandle,
    cx: &mut App,
    f: impl FnOnce(&mut DestinationPrompt<'_, '_>) -> R,
) -> R {
    prompt
        .downcast::<Root>()
        .unwrap()
        .update(cx, |root, window, cx| {
            let view = root
                .view()
                .clone()
                .downcast::<open::VaultDestination>()
                .ok()
                .unwrap();
            view.update(cx, |this, cx| {
                f(&mut DestinationPrompt { this, window, cx })
            })
        })
        .unwrap()
}

/// A destination prompt whose source window is already gone.
pub fn dropped_source_destination(opts: Opts, cx: &mut App) -> AnyView {
    cx.new(|cx| open::VaultDestination::new(WeakEntity::new_invalid(), opts.into(), cx))
        .into()
}

/// A Reader built directly, as `Reader::new` does for a window.
pub fn new_reader(opts: Opts, window: &mut Window, cx: &mut App) -> OpenReader {
    OpenReader(cx.new(|cx| Reader::new(opts.into(), window, cx)))
}

/// A deferred Reader on `root` showing `note`, registered like an opened one.
pub fn new_loaded_reader(
    opts: Opts,
    root: &Path,
    note: &str,
    window: &mut Window,
    cx: &mut App,
) -> OpenReader {
    let view = cx.new(|cx| Reader::new(opts.into(), window, cx));
    view.update(cx, |view, cx| {
        view.loading = None;
        view.vault_root = root.to_path_buf();
        view.vault = Arc::new(okilum_core::Vault::scan(root).unwrap());
        view.open_note(note, None, window, cx);
        cx.notify();
    });
    open::register(view.downgrade(), root.to_path_buf(), cx);
    OpenReader(view)
}

/// `Root` over a Reader view, for `add_window_view`.
pub fn root_view(reader: &OpenReader, window: &mut Window, cx: &mut Context<Root>) -> Root {
    Root::new(reader.0.clone(), window, cx)
}

/// The Reader's shared vault session (`reader_session::Shared`).
#[derive(Clone)]
pub struct SharedSession(crate::reader_session::Shared);

impl SharedSession {
    pub fn ptr_eq(a: &Self, b: &Self) -> bool {
        Arc::ptr_eq(&a.0, &b.0)
    }
    /// The next worker poll waits for `hold` before it runs.
    pub fn hold(&self, hold: async_channel::Receiver<()>) {
        self.0.lock().unwrap().hold = Some(hold);
    }
    pub fn with_worker_baseline_detached(&self, f: impl FnOnce()) {
        crate::reader_session::with_worker_baseline_detached(&self.0, f);
    }
}

/// The Reader's vault search index.
#[derive(Clone)]
pub struct Searcher(Arc<okilum_core::Searcher>);

impl Searcher {
    pub fn ptr_eq(a: &Self, b: &Self) -> bool {
        Arc::ptr_eq(&a.0, &b.0)
    }
}

#[derive(Clone, PartialEq)]
pub struct OpenReader(Entity<Reader>);

impl std::fmt::Debug for OpenReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("OpenReader")
            .field(&self.0.entity_id())
            .finish()
    }
}

#[derive(Clone)]
pub struct WeakReader(WeakEntity<Reader>);

impl WeakReader {
    pub fn upgrade(&self) -> Option<OpenReader> {
        self.0.upgrade().map(OpenReader)
    }
    pub fn set_incremental_initializing(&self, value: bool, cx: &mut App) -> Result<()> {
        self.0
            .update(cx, |reader, _| reader.incremental_initializing = value)
    }
}

impl OpenReader {
    /// Mount a Reader in a GPUI test window with the caller's launch options.
    pub fn mount(
        cx: &mut gpui::TestAppContext,
        opts: Opts,
    ) -> (Self, &mut gpui::VisualTestContext) {
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = new_reader(opts, window, cx);
            let root = root_view(&view, window, cx);
            reader = Some(view);
            root
        });
        (reader.unwrap(), visual)
    }

    pub fn read_with<R>(
        &self,
        visual: &gpui::VisualTestContext,
        f: impl FnOnce(ReaderView<'_>, &App) -> R,
    ) -> R {
        self.0
            .read_with(visual, |reader, cx| f(ReaderView { reader, cx }, cx))
    }

    pub fn update_visual<R>(
        &self,
        visual: &mut gpui::VisualTestContext,
        f: impl FnOnce(&mut ReaderMut<'_, '_>) -> R,
    ) -> R {
        self.0.update_in(visual, |reader, window, cx| {
            f(&mut ReaderMut { reader, window, cx })
        })
    }

    pub fn read<'a>(&self, cx: &'a App) -> ReaderView<'a> {
        ReaderView {
            reader: self.0.read(cx),
            cx,
        }
    }
    pub fn downgrade(&self) -> WeakReader {
        WeakReader(self.0.downgrade())
    }
    pub fn entity_id(&self) -> EntityId {
        self.0.entity_id()
    }
    /// Runs `f` on the Reader inside `window`'s update.
    pub fn update_in<R>(
        &self,
        window: &mut Window,
        cx: &mut App,
        f: impl FnOnce(&mut ReaderMut<'_, '_>) -> R,
    ) -> R {
        self.0
            .update(cx, |reader, cx| f(&mut ReaderMut { reader, window, cx }))
    }
    pub fn set_incremental_initializing(&self, value: bool, cx: &mut App) {
        self.0
            .update(cx, |reader, _| reader.incremental_initializing = value);
    }
    pub fn set_properties_open_and_recent_expanded(&self, cx: &mut App) {
        self.0.update(cx, |reader, _| {
            reader.pane.properties_open = true;
            reader.recent_expanded = true;
        });
    }
    /// Records the current note again, as a window switch does.
    pub fn rerecord_usable_document(&self, cx: &mut App) {
        self.0.update(cx, |reader, cx| {
            reader.pane.last_recorded_document = None;
            reader.record_usable_document(cx);
        });
    }
    pub fn record_ui_state(&self, active: bool, cx: &mut App) {
        self.0
            .update(cx, |reader, cx| reader.record_ui_state(active, cx));
    }
}

/// Read access to one Reader's state.
pub struct ReaderView<'a> {
    pub(crate) reader: &'a Reader,
    pub(crate) cx: &'a App,
}

impl<'a> ReaderView<'a> {
    pub fn reader_window(&self) -> AnyWindowHandle {
        self.reader.reader_window
    }
    pub fn vault_root(&self) -> PathBuf {
        self.reader.vault_root.clone()
    }
    pub fn current_rel(&self) -> String {
        self.reader.pane.current_rel.clone()
    }
    pub fn selected_file(&self) -> &'a str {
        self.reader.selected_file()
    }
    pub fn single_file(&self) -> bool {
        self.reader.single_file
    }
    pub fn vault_single_file(&self) -> bool {
        self.reader.vault.single_file
    }
    pub fn read_only(&self) -> bool {
        self.reader.read_only
    }
    pub fn document_ready(&self) -> bool {
        self.reader.document_ready()
    }
    pub fn document_painted(&self) -> bool {
        self.reader.document_painted
    }
    /// The open note's preparation finished without an error.
    pub fn prepared(&self) -> bool {
        matches!(
            self.reader.pane.content.read(self.cx).preparation_status(),
            Some(Ok(()))
        )
    }
    /// The link notice's text, if one is shown.
    pub fn link_notice(&self) -> Option<String> {
        self.reader
            .link_notice
            .as_ref()
            .map(|notice| format!("{notice:?}"))
    }
    pub fn shared_session(&self) -> Option<SharedSession> {
        self.reader.shared_session.clone().map(SharedSession)
    }
    pub fn searcher(&self) -> Option<Searcher> {
        self.reader.searcher.clone().map(Searcher)
    }
    pub fn index_dir(&self) -> Option<PathBuf> {
        self.reader.index_dir.clone()
    }
    /// The vault's listing has an entry at `path`.
    pub fn lists(&self, path: &str) -> bool {
        self.reader
            .vault
            .entries
            .iter()
            .any(|entry| entry.path == path)
    }
    pub fn window_mode_label(&self) -> &'static str {
        self.reader.window_mode_label()
    }
    pub fn navigation_history(&self) -> Vec<String> {
        self.reader.pane.navigation.history.clone()
    }
    pub fn properties_open(&self) -> bool {
        self.reader.pane.properties_open
    }
    pub fn recent_expanded(&self) -> bool {
        self.reader.recent_expanded
    }
    pub fn note_source(&self) -> &'a str {
        &self.reader.pane.note_source
    }
    pub fn editing(&self) -> bool {
        self.reader.pane.editing.is_some()
    }
    /// The block of the outline heading `text`.
    pub fn outline_block(&self, text: &str) -> Option<usize> {
        self.reader
            .pane
            .outline
            .iter()
            .find(|h| h.text == text)
            .map(|h| h.target.block)
    }
    /// The item at the top of the note's scroll position.
    pub fn scroll_top_item(&self) -> usize {
        self.reader
            .pane
            .content
            .read(self.cx)
            .list_state()
            .logical_scroll_top()
            .item_ix
    }
}

/// One Reader inside its window's update.
pub struct ReaderMut<'a, 'b> {
    pub(crate) reader: &'a mut Reader,
    pub(crate) window: &'a mut Window,
    pub(crate) cx: &'a mut Context<'b, Reader>,
}

impl ReaderMut<'_, '_> {
    pub fn view(&self) -> ReaderView<'_> {
        ReaderView {
            reader: self.reader,
            cx: self.cx,
        }
    }

    pub fn open_note(&mut self, rel: &str) {
        self.reader.open_note(rel, None, self.window, self.cx);
    }
    pub fn switch_window_mode(&mut self) {
        self.reader.switch_window_mode(self.window, self.cx);
    }
    pub fn toggle_source(&mut self) {
        self.reader.toggle_source(self.window, self.cx);
    }
    pub fn open_live_preview(&mut self) {
        self.reader.open_live_preview(self.window, self.cx);
    }
    pub fn editing(&self) -> bool {
        self.reader.pane.editing.is_some()
    }
    pub fn save_source_explicit(&mut self) -> bool {
        self.reader.save_source_explicit(self.cx)
    }
    pub fn save_source_for_close(&mut self) -> bool {
        self.reader.save_source_for_close(self.cx)
    }
    pub fn single_file(&self) -> bool {
        self.reader.single_file
    }
    pub fn read_only(&self) -> bool {
        self.reader.read_only
    }
    pub fn new_note(&mut self) {
        self.reader.new_note(None, self.window, self.cx);
    }
    pub fn new_folder(&mut self) {
        self.reader.new_folder(None, self.window, self.cx);
    }
    pub fn creation(&self) -> bool {
        self.reader.creation.is_some()
    }
    pub fn rename_note(&mut self) {
        self.reader.rename_note(self.window, self.cx);
    }
    pub fn renaming(&self) -> bool {
        self.reader.renaming.is_some()
    }
    pub fn delete_note(&mut self) {
        self.reader.delete_note(self.window, self.cx);
    }
    pub fn trash_pending(&self) -> bool {
        self.reader.trash_pending
    }
    pub fn move_to_folder(&mut self, root: &Path, rel: &str, folder: &str) -> Result<()> {
        self.reader
            .move_to_folder(root, rel, folder, None, self.window, self.cx)
            .map(|_| ())
    }
    pub fn note_move_pending(&self) -> bool {
        self.reader.note_move_pending
    }
    pub fn source_history(&mut self, compare: bool) {
        self.reader.source_history(compare, self.window, self.cx);
    }
    pub fn active_timeline(&self) -> bool {
        self.reader.active_timeline().is_some()
    }
    pub fn restore_source_version(&mut self, expected: &str, text: &str) -> Result<()> {
        self.reader
            .restore_source_version(expected, text, self.window, self.cx)
            .map(|_| ())
    }
    pub fn restore_source_bytes(&mut self, expected: &[u8], bytes: &[u8]) -> Result<()> {
        self.reader
            .restore_source_bytes(expected, bytes, self.window, self.cx)
            .map(|_| ())
    }
    pub fn open_daily_note(&mut self) {
        self.reader.open_daily_note(self.window, self.cx);
    }
    pub fn session_directory(&self) -> bool {
        self.reader.session_directory.is_some()
    }
    pub fn selected_file(&self) -> String {
        self.reader.selected_file().to_owned()
    }
    pub fn copy_document_link(&mut self) {
        self.reader.copy_document_link(self.window, self.cx);
    }
    pub fn copy_heading_link(&mut self, heading: String) {
        self.reader.copy_heading_link(heading, self.window, self.cx);
    }
    pub fn clipboard_text(&mut self) -> String {
        self.cx.read_from_clipboard().unwrap().text().unwrap()
    }
    pub fn searcher(&self) -> bool {
        self.reader.searcher.is_some()
    }
    pub fn index_dir(&self) -> Option<PathBuf> {
        self.reader.index_dir.clone()
    }
    pub fn apply_vault_changes(&mut self, changes: okilum_core::Changes) {
        self.reader
            .apply_vault_changes(changes, self.window, self.cx);
    }
    pub fn poll_shared_session(&mut self) {
        self.reader.poll_shared_session(self.window, self.cx);
    }
}

/// The app's UI state store; `install` registers the Reader hooks too.
pub mod reader_ui_state {
    pub use okilum_shell_kit::reader_ui_state::*;
    pub fn install(directory: &std::path::Path, cx: &mut gpui::App) {
        crate::reader_ui_state::install(directory, cx);
    }
}

pub mod reader_open_windows {
    use gpui::App;
    pub use okilum_shell_kit::reader_open_windows::{load_session_windows, Window};
    use std::path::{Path, PathBuf};
    pub fn install(directory: PathBuf, cx: &mut App) {
        crate::reader_open_windows::install(directory, cx);
    }
    pub fn quit(cx: &mut App) {
        crate::reader_open_windows::quit(cx);
    }
    pub fn load(directory: &Path) -> Vec<PathBuf> {
        crate::reader_open_windows::load(directory)
    }
    pub fn load_windows(directory: &Path) -> Vec<Window> {
        crate::reader_open_windows::load_windows(directory)
    }
}

pub mod reader_startup {
    use super::Opts;
    use gpui::App;
    pub use okilum_shell_viewers::reader_startup_data::recent_label;
    pub fn launch(opts: Opts, cx: &mut App) {
        crate::reader_startup::launch(opts.into(), cx);
    }
    pub fn reopen(cx: &mut App) {
        crate::reader_startup::reopen(cx);
    }
    /// What a macOS reopen starts from (`ReopenBase`).
    pub fn set_reopen_base(opts: Opts, cx: &mut App) {
        cx.set_global(crate::reader_startup::ReopenBase(opts.into()));
    }
    /// A fresh launch state, as the next process starts with.
    pub fn reset(cx: &mut App) {
        cx.set_global(crate::reader_startup::Startup::default());
    }
    pub fn restore_windows(
        windows: Vec<super::reader_open_windows::Window>,
        base: Opts,
        cx: &mut App,
    ) -> gpui::Task<bool> {
        crate::reader_startup::restore_windows(windows, base.into(), cx)
    }
}

pub mod vault_name {
    pub use okilum_shell_kit::vault_name::{shown, Names, DIRECTORY};
    /// Renames the vault and retitles its windows.
    pub fn set(root: &std::path::Path, name: &str, cx: &mut gpui::App) {
        crate::vault_name::set(root, name, cx);
    }
}

pub mod reader_update_restart {
    /// How many windows an update restart would reopen.
    pub fn capture_count(cx: &gpui::App) -> usize {
        crate::reader_update_restart::capture(cx).len()
    }
}

pub mod brand {
    pub use okilum_shell_kit::brand::apply_theme;
}

mod daily_notes;
#[cfg(any(unix, windows))]
mod notifications;
#[cfg(any(unix, windows))]
pub use notifications::{install_notifications, set_notification_time};

mod deep_link;
mod recent;
pub use crate::reader_recent::fixture::{Switcher, HOLD_DELAY};
