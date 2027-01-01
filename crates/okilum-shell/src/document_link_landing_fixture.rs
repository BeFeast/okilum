//! Fixture entry points for the document link landing integration harness
//! (`tests/reader.rs` (`document_link_landing_tests`), #3972), also used by
//! `tests/reader.rs` (`reader_navigation`), `tests/reader.rs` (`reader_scroll_geometry_tests`),
//! `tests/reader.rs` (`brand_reader_style_tests`) and `tests/reader.rs` (`reader_editor::context_menu`)
//! (#4001, epic #3241). Compiled only into the `reader-test-support` library;
//! `Reader` stays private to the app and is reached through borrowed views
//! that expose what those tests assert.
use super::*;
use gpui_component::input::EditorState;
pub use okilum_core::document_links::prepared::LinkIdentity;
use okilum_core::document_links::HeadingEntry;
use okilum_core::properties::Property;

/// Installs the app's test globals, as the app's own unit tests do.
pub fn test_init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    crate::reader_features::test_init(cx);
}

/// The app's key bindings.
pub fn bind_keys(cx: &mut App) {
    crate::bind_keys(cx);
}

/// Installs the UI state store under `directory` with the Reader registry,
/// as `reader_ui_state::install` does for the app's unit tests.
pub fn install_ui_state(directory: &Path, cx: &mut App) {
    crate::reader_ui_state::install(directory, cx);
}

/// Launch options of a Reader window; unset fields keep the app default.
#[derive(Default)]
pub struct Launch {
    pub vault: Option<PathBuf>,
    pub note: Option<String>,
    pub open_path: Option<PathBuf>,
    pub index_dir: Option<PathBuf>,
    pub session_directory: Option<PathBuf>,
    pub panel_settings_override: Option<PathBuf>,
    /// Opens `open_path` on its own, without its vault (`--single-file`).
    pub single_file: bool,
}

impl Launch {
    fn opts(self) -> Opts {
        // The app's unit tests leave the session directory unset when a test
        // gives none (`cfg(test)` in `Reader::new`); this library would fall
        // back to the process-wide isolated state directory instead, shared
        // by every test of the binary. A fresh empty directory keeps each
        // Reader's session state its own, as there.
        let session_directory = self.session_directory.or_else(|| {
            let directory = std::env::temp_dir()
                .join("document-link-landing-sessions")
                .join(uuid::Uuid::new_v4().to_string());
            std::fs::create_dir_all(&directory).expect("session directory");
            Some(directory)
        });
        Opts {
            vault: self.vault,
            note: self.note,
            open_path: self.open_path,
            index_dir: self.index_dir,
            session_directory,
            panel_settings_override: self.panel_settings_override,
            single_file: self.single_file,
            ..Opts::default()
        }
    }
}

fn new_reader(launch: Launch, window: &mut Window, cx: &mut App) -> Entity<Reader> {
    cx.new(|cx| {
        let mut reader = Reader::new(launch.opts(), window, cx);
        // The app's unit tests start with both side panels closed (#321,
        // `cfg!(not(test))` in the Reader's construction). This library is
        // built without cfg(test), so apply the same default here; a saved
        // layout restored later still wins, as it does there.
        reader.panels = reader_layout::Panels::default();
        reader
    })
}

/// Opens a Reader window.
pub fn open(cx: &mut TestAppContext, launch: Launch) -> (DocReader, &mut VisualTestContext) {
    open_wrapped(cx, launch, |reader, _, _| reader)
}

/// Opens a Reader window whose root view `wrap` builds around the Reader.
pub fn open_wrapped(
    cx: &mut TestAppContext,
    launch: Launch,
    wrap: impl FnOnce(AnyView, &mut Window, &mut App) -> AnyView,
) -> (DocReader, &mut VisualTestContext) {
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(launch, window, cx);
        entity = Some(reader.clone());
        let view = wrap(reader.into(), window, cx);
        Root::new(view, window, cx)
    });
    let entity = entity.expect("Reader view was created");
    (DocReader { entity }, visual)
}

/// Opens a Reader window with its own test context, so several windows can
/// be driven side by side.
pub fn open_window(cx: &mut TestAppContext, launch: Launch) -> (DocReader, VisualTestContext) {
    let mut entity = None;
    let window = cx.add_window(|window, cx| {
        let reader = new_reader(launch, window, cx);
        entity = Some(reader.clone());
        Root::new(reader, window, cx)
    });
    let visual = VisualTestContext::from_window(window.into(), cx);
    let entity = entity.expect("Reader view was created");
    (DocReader { entity }, visual)
}

/// A Reader window opened by [`open`].
#[derive(Clone)]
pub struct DocReader {
    entity: Entity<Reader>,
}

impl DocReader {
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

    /// Follows `url` as a click on a rendered link does.
    pub fn handle_link(&self, visual: &mut VisualTestContext, url: &str) {
        let entity = self.entity.downgrade();
        visual.update(|window, cx| reader_link_navigation::handle_link(&entity, url, window, cx));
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
            pub fn current_rel(&self) -> &str {
                &self.reader.pane.current_rel
            }
            /// The Source or Live Preview editor is open.
            pub fn editing(&self) -> bool {
                self.reader.pane.editing.is_some()
            }
            /// The rendered document.
            pub fn content(&self) -> Entity<TextViewState> {
                self.reader.pane.content.clone()
            }
            pub fn content_id(&self) -> EntityId {
                self.reader.pane.content.entity_id()
            }
            pub fn list_state(&self) -> ListState {
                self.reader.pane.content.read(self.cx()).list_state().clone()
            }
            pub fn selected_text(&self) -> String {
                self.reader.pane.content.read(self.cx()).selected_text()
            }
            pub fn note_source(&self) -> &str {
                &self.reader.pane.note_source
            }
            pub fn navigation_history(&self) -> &[String] {
                self.reader.pane.navigation.history.paths()
            }
            /// The editor's input, while Source or Live Preview is open.
            pub fn editing_input(&self) -> Option<Entity<EditorState>> {
                self.reader.pane.editing.as_ref().map(|e| e.input().clone())
            }
            /// Window bounds of the painted editor: the Live Preview host in
            /// Live Preview, where the native input is not laid out (#4007).
            pub fn editing_bounds(&self) -> Option<gpui::Bounds<gpui::Pixels>> {
                let cx = self.cx();
                self.reader.pane.editing.as_ref().map(|e| e.input_bounds(cx))
            }
            /// Window bounds of a source range in the painted editor, as
            /// last prepainted: the Live Preview host in Live Preview (#4007).
            pub fn editing_range_to_bounds(
                &self,
                range: std::ops::Range<usize>,
            ) -> Option<gpui::Bounds<gpui::Pixels>> {
                let cx = self.cx();
                self.reader
                    .pane
                    .editing
                    .as_ref()
                    .and_then(|e| e.range_to_bounds(&range, cx))
            }
            /// The open editor shows Live Preview.
            pub fn live_preview(&self) -> Option<bool> {
                self.reader
                    .pane
                    .editing
                    .as_ref()
                    .map(|e| e.live_preview_enabled())
            }
            /// A link landing's block highlight is showing.
            pub fn navigation_flash(&self) -> bool {
                self.reader.pane.navigation.flash.is_some()
            }
            pub fn table_overlay_open(&self) -> bool {
                self.reader.pane.table_overlay.is_some()
            }
            pub fn outline(&self) -> &[HeadingEntry] {
                &self.reader.pane.outline
            }
            pub fn outline_rows(&self) -> usize {
                self.reader.outline_list.item_count()
            }
            pub fn properties(&self) -> &Result<Vec<Property>, String> {
                &self.reader.pane.properties
            }
            pub fn link_identities(&self) -> &[LinkIdentity] {
                &self.reader.pane.link_identities
            }
            pub fn prepared_links(&self) -> &prepared_links::States {
                &self.reader.pane.prepared_links
            }
            pub fn link_presentations(&self) -> &prepared_links::States {
                &self.reader.pane.link_presentations
            }
            pub fn backlinks(&self) -> &[Backlink] {
                &self.reader.pane.backlinks
            }
            pub fn backlink_groups(&self) -> &[std::ops::Range<usize>] {
                &self.reader.pane.backlink_groups
            }
            pub fn backlink_cards(&self) -> usize {
                self.reader.backlinks_list.item_count()
            }
            pub fn find_open(&self) -> bool {
                self.reader.pane.find_open
            }
            pub fn find_input(&self) -> Entity<InputState> {
                self.reader.pane.find_input.clone()
            }
            pub fn link_notice_shown(&self) -> bool {
                self.reader.link_notice.is_some()
            }
            pub fn link_click_notice_shown(&self) -> bool {
                self.reader.link_click_notice.is_some()
            }
            pub fn link_choice_count(&self) -> usize {
                self.reader.pane.link_choices.len()
            }
            pub fn link_notice(&self) -> Option<&str> {
                self.reader.link_notice.as_deref()
            }
            pub fn document_bounds(&self) -> gpui::Bounds<gpui::Pixels> {
                self.reader.pane.document_bounds.get()
            }
            pub fn has_pending_landing(&self) -> bool {
                self.reader.pane.navigation.landing.position().is_some()
            }
            pub fn live_preview_accepted(&self) -> bool {
                self.reader
                    .pane
                    .editing
                    .as_ref()
                    .is_some_and(|e| e.live_preview_accepted())
            }
            pub fn vault_index_path(&self) -> Option<String> {
                self.reader.vault_index_path()
            }
            pub fn backlink_title(&self, rel: &str) -> String {
                self.reader.backlink_title(rel).0
            }
            pub fn recent_nav_entry_paths(&self, now: u64) -> Vec<String> {
                self.reader
                    .nav_entries(reader_title_nav::Menu::Recent, now)
                    .into_iter()
                    .map(|entry| entry.path)
                    .collect()
            }
            pub fn pinned_nav_entry_paths(&self, now: u64) -> Vec<String> {
                self.reader
                    .nav_entries(reader_title_nav::Menu::Pinned, now)
                    .into_iter()
                    .map(|entry| entry.path)
                    .collect()
            }
            pub fn vault(&self) -> &Arc<Vault> {
                &self.reader.vault
            }
            pub fn vault_root(&self) -> &Path {
                &self.reader.vault_root
            }
            pub fn single_file(&self) -> bool {
                self.reader.single_file
            }
            pub fn panels(&self) -> &reader_layout::Panels {
                &self.reader.panels
            }
            pub fn workspace_panels(&self) -> reader_layout::Panels {
                self.reader.workspace_panels()
            }
            pub fn panel_widths(&self) -> &reader_layout::Widths {
                &self.reader.panel_widths
            }
            pub fn resizing_panel(&self) -> Option<reader_layout::Panel> {
                self.reader.resizing_panel
            }
            pub fn body_bounds(&self) -> Bounds<Pixels> {
                self.reader.body_bounds
            }
            pub fn split_open(&self) -> bool {
                self.reader.split.is_some()
            }
            pub fn current_section(&self) -> Option<usize> {
                self.reader.current_section(self.cx())
            }
            pub fn sidebar(&self) -> &reader_sidebar::State {
                &self.reader.sidebar
            }
            pub fn sidebar_items(&self) -> Vec<SideItem> {
                let vault = vault_name::folder_name(&self.reader.vault_root);
                self.reader.sidebar_items_named(&vault)
            }
            pub fn sidebar_name_menu(&self) -> Vec<SidebarNameItem> {
                self.reader.sidebar_name_menu()
            }
            pub fn inbox(&self) -> &[reader_sidebar::InboxItem] {
                &self.reader.inbox
            }
            pub fn projects(&self) -> &okilum_core::projects::Index {
                &self.reader.projects
            }
            pub fn tree(&self) -> &reader_tree::Tree {
                &self.reader.tree
            }
            pub fn tree_current(&self) -> String {
                self.reader.tree_current()
            }
            /// Vertical scroll offset of the sidebar tree.
            pub fn tree_scroll_y(&self) -> Pixels {
                self.reader.tree_scroll.0.borrow().base_handle.offset().y
            }
            pub fn quick_open_shown(&self) -> bool {
                self.reader.quick_open.open
            }
            pub fn quick_open_input(&self) -> Entity<InputState> {
                self.reader.quick_open.input.clone()
            }
        }
    )+};
}

read_accessors!(ReaderRef<'_>, ReaderMut<'_, '_>);

impl ReaderMut<'_, '_> {
    pub fn window(&mut self) -> &mut Window {
        self.window
    }
    pub fn notify(&mut self) {
        self.cx.notify();
    }
    /// Whether `focus` holds keyboard focus in this window.
    pub fn is_focused(&self, focus: &FocusHandle) -> bool {
        focus.is_focused(self.window)
    }
    pub fn focused(&mut self) -> Option<FocusHandle> {
        self.window.focused(self.cx)
    }
    pub fn content_focused(&self) -> bool {
        let content = self.reader.pane.content.read(self.cx());
        content.focus_handle().is_focused(self.window)
    }
    pub fn focus_content(&mut self) {
        let focus = self
            .reader
            .pane
            .content
            .read(self.cx())
            .focus_handle()
            .clone();
        focus.focus(self.window, self.cx);
    }
    pub fn tree_focused(&self) -> bool {
        self.reader.tree_focus.is_focused(self.window)
    }
    pub fn focus_tree(&mut self) {
        self.reader.tree_focus.focus(self.window, self.cx);
    }
    pub fn sidebar_search_focused(&self) -> bool {
        self.reader.sidebar_search_focus.is_focused(self.window)
    }
    pub fn quick_open_focused(&self) -> bool {
        let input = self.reader.quick_open.input.read(self.cx());
        input.focus_handle(self.cx()).is_focused(self.window)
    }
    pub fn find_focused(&self) -> bool {
        let input = self.reader.pane.find_input.read(self.cx());
        input.focus_handle(self.cx()).is_focused(self.window)
    }
    pub fn set_quick_open_query(&mut self, query: &str) {
        let window = &mut *self.window;
        self.reader
            .quick_open
            .input
            .update(self.cx, |input, cx| input.set_value(query, window, cx));
    }
    pub fn set_find_query(&mut self, query: &str) {
        let window = &mut *self.window;
        self.reader
            .pane
            .find_input
            .update(self.cx, |input, cx| input.set_value(query, window, cx));
    }
    pub fn remove_window(&mut self) {
        self.window.remove_window();
    }
    pub fn stop_active_drag(&mut self) {
        self.cx.stop_active_drag(self.window);
    }

    pub fn panels_mut(&mut self) -> &mut reader_layout::Panels {
        &mut self.reader.panels
    }
    pub fn panel_widths_mut(&mut self) -> &mut reader_layout::Widths {
        &mut self.reader.panel_widths
    }
    pub fn set_panel_settings(&mut self, path: Option<PathBuf>) {
        self.reader.panel_settings = path;
    }
    pub fn sidebar_mut(&mut self) -> &mut reader_sidebar::State {
        &mut self.reader.sidebar
    }
    pub fn tree_mut(&mut self) -> &mut reader_tree::Tree {
        &mut self.reader.tree
    }
    pub fn tree_scroll_to(&mut self, ix: usize, strategy: ScrollStrategy) {
        self.reader.tree_scroll.scroll_to_item_strict(ix, strategy);
    }
    /// Ends the vault preparation, as the tests that set a vault by hand do.
    pub fn clear_loading(&mut self) {
        self.reader.loading = None;
    }
    pub fn set_vault(&mut self, vault: Arc<Vault>) {
        self.reader.vault = vault;
    }
    pub fn set_vault_root(&mut self, root: PathBuf) {
        self.reader.vault_root = root;
    }
    pub fn set_current_rel(&mut self, rel: String) {
        self.reader.pane.current_rel = rel;
    }
    pub fn set_active_project(&mut self, project: Option<okilum_t3::projects::Project>) {
        self.reader.project_navigation.active = project;
    }
    pub fn set_backlink_groups(&mut self, groups: Vec<std::ops::Range<usize>>) {
        self.reader.pane.backlink_groups = groups;
    }
    pub fn backlinks_list(&mut self) -> &mut ListState {
        &mut self.reader.backlinks_list
    }
    pub fn outline_list(&mut self) -> &mut ListState {
        &mut self.reader.outline_list
    }
    pub fn set_backlinks(&mut self, backlinks: Vec<Backlink>, new_note: bool) {
        self.reader.set_backlinks(backlinks, new_note);
    }

    pub fn toggle_source(&mut self) {
        self.reader.toggle_source(self.window, self.cx);
    }
    pub fn open_note(&mut self, rel: &str, jump: Option<&str>) {
        self.reader.open_note(rel, jump, self.window, self.cx);
    }
    pub fn open_note_at(&mut self, rel: &str, jump: Option<&str>, heading: Option<&str>) {
        self.reader
            .open_note_at(rel, jump, heading, self.window, self.cx);
    }
    pub fn set_live_preview(&mut self, enabled: bool) {
        self.reader.set_live_preview(enabled, self.window, self.cx);
    }
    pub fn toggle_live_preview(&mut self) {
        self.reader.toggle_live_preview(self.window, self.cx);
    }
    pub fn scroll_reader_key(&mut self, delta: f32, page: bool) {
        self.reader
            .scroll_reader_key(delta, page, self.window, self.cx);
    }
    pub fn insert_backlink_title(&mut self, rel: String, title: String) {
        Arc::make_mut(&mut self.reader.backlink_titles).insert(rel, title);
    }
    /// Back (`-1`) or Forward (`1`) through the note history.
    pub fn history_move(&mut self, delta: isize) {
        self.reader.history_move(delta, self.window, self.cx);
    }
    /// Opens `rel` as an `okilum://` deep link to `position` does.
    pub fn open_link(&mut self, rel: &str, position: okilum_core::deep_link::Position) {
        self.reader.open_link(rel, position, self.window, self.cx);
    }
    pub fn scroll_to_block(&mut self, block: usize) {
        self.reader.scroll_to_block(block, self.cx);
    }
    pub fn land_task_text(&mut self, text: &str) {
        self.reader.land_task_text(text.into(), self.cx);
    }
    /// Hold the current `TextViewState` as still preparing and arm the 250 ms
    /// loading indicator timer, as a slow note parse does (#4582).
    pub fn hold_content_pending(&mut self) {
        self.reader.pane.force_pending_for_test = true;
        self.reader.arm_loading_indicator(self.cx);
        self.cx.notify();
    }
    /// Release the simulated pending parse created by [`hold_content_pending`].
    pub fn finish_held_content(&mut self) {
        self.reader.pane.force_pending_for_test = false;
        self.reader.content_changed(self.cx);
        self.cx.notify();
    }
    /// Release the simulated pending parse on the inactive split pane without
    /// activating it (#4582).
    pub fn finish_inactive_held_content(&mut self) {
        if let Some(split) = &mut self.reader.split {
            split.other.force_pending_for_test = false;
        }
        self.cx.notify();
    }
    pub fn open_beside(&mut self, rel: &str, heading: Option<&str>) {
        self.reader.open_beside(rel, heading, self.window, self.cx);
    }
    pub fn focus_other_pane(&mut self) {
        self.reader.focus_other_pane(self.window, self.cx);
    }
    /// Mark that the current document just arrived while a scroll gesture was
    /// in flight, so immediate momentum events are classified as `left_over`.
    pub fn mark_note_arrived_while_scrolling(&mut self) {
        let now = self.cx.background_executor().now();
        self.reader.pane.navigation.scrolling.arrive(now);
    }
    pub fn open_table_overlay(&mut self, markdown: &str) {
        self.reader
            .open_table_overlay(markdown, self.window, self.cx);
    }
    pub fn close_table_overlay(&mut self) {
        self.reader.close_table_overlay(self.window, self.cx);
    }
    pub fn dismiss(&mut self) {
        self.reader.dismiss(self.window, self.cx);
    }
    pub fn open_property_link(&mut self, target: &str) {
        self.reader.open_property_link(target, self.window, self.cx);
    }
    pub fn activate_link_choice(&mut self, index: usize) {
        let (path, heading) = self.reader.pane.link_choices[index].clone();
        self.reader
            .open_note_at(&path, None, heading.as_deref(), self.window, self.cx);
    }
    pub fn toggle_panel(&mut self, panel: reader_layout::Panel) {
        self.reader.toggle_panel(panel, self.window, self.cx);
    }
    pub fn close_panel(&mut self, panel: reader_layout::Panel) {
        self.reader.close_panel(panel, self.window, self.cx);
    }
    pub fn show_empty_vault(&mut self) {
        self.reader.show_empty_vault(self.window, self.cx);
    }
    pub fn sync_tree(&mut self) {
        self.reader.sync_tree();
    }
    pub fn set_folder_subtree(&mut self, path: &str, expand: bool) {
        self.reader
            .set_folder_subtree(path, expand, self.window, self.cx);
    }
    pub fn collapse_folders(&mut self) {
        self.reader.collapse_folders(self.cx);
    }
    pub fn focus_current_folder(&mut self) {
        self.reader.focus_current_folder(self.window, self.cx);
    }
    pub fn toggle_pin(&mut self, path: &str) {
        self.reader.toggle_pin(path, self.cx);
    }
    pub fn toggle_section(&mut self, section: reader_sidebar::Section) {
        self.reader.toggle_section(section, self.cx);
    }
    pub fn load_quick_folder(&mut self, folder: String) {
        self.reader.load_quick_folder(folder, self.cx);
    }
    pub fn activate_tree_row(&mut self, row: &reader_tree::Row) {
        self.reader.activate_tree_row(row, self.window, self.cx);
    }
    pub fn focus_sidebar_search(&mut self) {
        self.reader.focus_sidebar_search(self.window, self.cx);
    }
    pub fn select_panel_note(
        &mut self,
        panel: reader_layout::Panel,
        rel: &str,
        jump: Option<&str>,
    ) {
        self.reader
            .select_panel_note(panel, rel, jump, self.window, self.cx);
    }
    pub fn reveal_in_tree(&mut self, path: &str) {
        self.reader.reveal_in_tree(path, self.window, self.cx);
    }
    pub fn close_quick_open(&mut self) {
        self.reader.close_quick_open(self.window, self.cx);
    }
    pub fn open_find(&mut self) {
        self.reader.open_find(self.window, self.cx);
    }
    pub fn run_find(&mut self) {
        self.reader.run_find(self.window, self.cx);
    }
    pub fn close_find(&mut self) {
        self.reader.close_find(self.window, self.cx);
    }
}
