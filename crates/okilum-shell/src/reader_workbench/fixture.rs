//! Fixture entry points for the Now workbench integration harness
//! (`tests/reader.rs` (`reader_workbench`), epic #3241). Compiled only into the
//! `reader-test-support` library; `Reader` stays private to the app and is
//! reached through the narrow `WorkbenchReader` handle below.
//!
//! `WorkbenchReader::open` installs `UnitTestDefaults` so the Reader starts
//! with the same `cfg(test)` defaults as the former in-app suite.
use super::*;
use gpui::{TestAppContext, VisualTestContext};
use okilum_t3::projects::waiting;

pub use okilum_shell_kit::reader_actions::ToggleLeftMode;
pub use okilum_shell_kit::reader_sidebar::{self, LeftMode};

/// Snapshot of the Notes tree: `(path, expanded)` per row, the cursor and the
/// scroll offset.
pub type TreeState = (Vec<(String, bool)>, Option<String>, Point<Pixels>);

/// Enables the test-only modules (T3 projects) for the current app.
pub fn enable_test_modules(cx: &mut App) {
    reader_features::enable_test_modules(cx);
}

#[derive(Clone)]
pub struct WorkbenchReader {
    entity: Entity<Reader>,
}

/// Mutable handle to a `Reader` inside `WorkbenchReader::update`.
pub struct WorkbenchMut<'a, 'b> {
    reader: &'a mut Reader,
    cx: &'a mut Context<'b, Reader>,
}

impl WorkbenchReader {
    /// A Reader on `<temp>/vault` with 150 notes under `Dev/Projects/App`,
    /// Now enabled and shown in the pane, the Notes panel open and the tree
    /// scrolled to note 080 with the cursor on note 090, in a 1400×800 window.
    pub fn open(cx: &mut TestAppContext) -> (Self, &mut VisualTestContext, tempfile::TempDir) {
        assert!(
            okilum_write_authority::test_isolation::active(),
            "the harness runs only inside write-authority test isolation"
        );
        let temp = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            crate::reader_features::test_init(cx);
            cx.set_global(crate::reader_window_state::UnitTestDefaults);
            crate::bind_keys(cx);
        });
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        defer_loading: true,
                        vault: Some(temp.path().join("vault")),
                        session_directory: Some(temp.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader.update(cx, |reader, cx| {
                reader.loading = None;
                reader.vault_root = temp.path().join("vault");
                reader.sidebar = reader_sidebar::State::default();
                reader.sidebar.initialize_now();
                reader.sidebar.set_now_enabled(true);
                reader.ui_state.now_page = true;
                reader.sidebar_path = Some(reader_sidebar::State::path(
                    &temp.path().join("state"),
                    &reader.vault_root,
                ));
                reader.vault = Arc::new(Vault::from_note_paths(
                    (0..150).map(|i| format!("Dev/Projects/App/Note {i:03}.md")),
                ));
                reader.panels.open(reader_layout::Panel::Notes);
                reader.sync_tree();
                reader.tree.reveal("Dev/Projects/App/Note 090.md");
                reader.tree.cursor = Some("Dev/Projects/App/Note 090.md".into());
                reader
                    .tree_scroll
                    .scroll_to_item_strict(80, ScrollStrategy::Top);
                cx.notify();
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        visual.simulate_resize(size(px(1400.), px(800.)));
        visual.run_until_parked();
        (
            Self {
                entity: entity.unwrap(),
            },
            visual,
            temp,
        )
    }

    /// A Reader that loads the vault `opts` names, as a start of the app does.
    pub fn load(
        cx: &mut TestAppContext,
        opts: reader_open::fixture::Opts,
    ) -> (Self, &mut VisualTestContext) {
        cx.update(|cx| {
            reader_open::fixture::test_init(cx);
            crate::bind_keys(cx);
        });
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| Reader::new(opts.into(), window, cx));
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        visual.simulate_resize(size(px(1400.), px(800.)));
        let entity = entity.unwrap();
        (Self { entity }, visual)
    }

    pub fn now_refresh(&self, visual: &VisualTestContext) -> ui::Refresh {
        self.entity.read_with(visual, |r, _| r.now_refresh())
    }

    pub fn update<R>(
        &self,
        visual: &mut VisualTestContext,
        f: impl FnOnce(&mut WorkbenchMut<'_, '_>) -> R,
    ) -> R {
        self.entity
            .update(visual, |reader, cx| f(&mut WorkbenchMut { reader, cx }))
    }

    pub fn update_in<R>(
        &self,
        visual: &mut VisualTestContext,
        f: impl FnOnce(&mut WorkbenchMut<'_, '_>, &mut Window) -> R,
    ) -> R {
        self.entity.update_in(visual, |reader, window, cx| {
            f(&mut WorkbenchMut { reader, cx }, window)
        })
    }

    pub fn showing_now_feed(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, _| r.showing_now_feed())
    }

    pub fn now_enabled(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |r, _| r.sidebar.now_enabled())
    }

    pub fn left_mode(&self, visual: &VisualTestContext) -> LeftMode {
        self.entity.read_with(visual, |r, _| r.sidebar.left_mode)
    }

    pub fn tree_state(&self, visual: &VisualTestContext) -> TreeState {
        self.entity.read_with(visual, |r, _| {
            (
                r.tree
                    .rows
                    .iter()
                    .map(|row| (row.path.clone(), row.expanded))
                    .collect(),
                r.tree.cursor.clone(),
                r.tree_scroll.0.borrow().base_handle.offset(),
            )
        })
    }

    pub fn workbench_ready(&self, visual: &VisualTestContext) -> Option<Arc<Index>> {
        self.entity
            .read_with(visual, |r, _| r.workbench_ready.clone())
    }
}

impl WorkbenchMut<'_, '_> {
    pub fn notify(&mut self) {
        self.cx.notify();
    }

    pub fn vault_root(&self) -> PathBuf {
        self.reader.vault_root.clone()
    }

    pub fn set_vault_root(&mut self, root: PathBuf) {
        self.reader.vault_root = root;
    }

    pub fn set_vault_notes(&mut self, notes: impl IntoIterator<Item = String>) {
        self.reader.vault = Arc::new(Vault::from_note_paths(notes));
    }

    /// A vault whose descriptor was read and whose inventory has these notes.
    pub fn set_layout_vault(&mut self, notes: impl IntoIterator<Item = String>) {
        self.reader.vault = Arc::new(Vault::before_inventory(&self.reader.vault_root, notes));
    }

    /// Publishes areas as an accepted source index does.
    pub fn publish_areas(&mut self, areas: okilum_core::records::areas::Areas) {
        self.reader.publish_areas(Some(&Arc::new(areas)), self.cx);
    }

    /// Whether the areas read before the first index, or their load, are kept.
    pub fn has_first_areas(&self) -> bool {
        self.reader.areas_first.is_some()
    }

    pub fn current_rel(&self) -> String {
        self.reader.pane.current_rel.clone()
    }

    pub fn set_current_rel(&mut self, rel: &str) {
        self.reader.pane.current_rel = rel.into();
    }

    pub fn set_now_page(&mut self, now_page: bool) {
        self.reader.ui_state.now_page = now_page;
    }

    pub fn sidebar(&self) -> &reader_sidebar::State {
        &self.reader.sidebar
    }

    pub fn sidebar_mut(&mut self) -> &mut reader_sidebar::State {
        &mut self.reader.sidebar
    }

    pub fn set_sidebar(&mut self, sidebar: reader_sidebar::State) {
        self.reader.sidebar = sidebar;
    }

    pub fn sync_tree(&mut self) {
        self.reader.sync_tree();
    }

    /// Installs `index` as the accepted workbench, as a finished publication
    /// at `now` does.
    pub fn set_workbench(&mut self, index: Index, now: u64) {
        self.reader.workbench = Arc::new(index);
        self.reader.workbench_ready = Some(self.reader.workbench.clone());
        self.reader.workbench_current = true;
        self.reader.workbench_clock_minute = now / 60;
    }

    /// Installs `index` as the accepted workbench without touching the clock.
    pub fn set_workbench_ready(&mut self, index: Index) {
        self.reader.workbench = Arc::new(index);
        self.reader.workbench_ready = Some(self.reader.workbench.clone());
        self.reader.workbench_current = true;
    }

    pub fn publish_workbench(&mut self, index: Arc<Index>) {
        self.reader.publish_workbench(index, self.cx);
    }

    /// The index later batches continue from.
    pub fn accepted_workbench(&self) -> Arc<Index> {
        self.reader.workbench.clone()
    }

    pub fn scroll_projects(&mut self, y: f32) {
        self.reader
            .workbench_scroll
            .set_offset(point(px(0.), px(y)));
        self.cx.notify();
    }

    pub fn rescan(&mut self, window: &mut Window) {
        self.reader
            .refresh_inventory(Default::default(), window, self.cx);
    }

    /// Activates a row; its opening waits until `hold` receives.
    pub fn open_row(
        &mut self,
        path: &str,
        hold: Option<async_channel::Receiver<()>>,
        window: &mut Window,
    ) {
        self.reader.pane.preparation_hold = hold;
        self.reader.open_note(path, None, window, self.cx);
    }

    /// Chooses another view, as its control does.
    pub fn choose_view(&mut self, view: &str, window: &mut Window) {
        let (r, cx) = (&mut *self.reader, &mut *self.cx);
        match view {
            "tree" => r.set_left_mode(LeftMode::Tree, window, cx),
            "all-areas" => r.sidebar.choose_all_files(false),
            "search" => r.open_quick_open(false, window, cx),
            _ => panic!("unknown view {view}"),
        }
        cx.notify();
    }

    /// What is on screen, and the last notice.
    pub fn view(&self) -> (String, Option<String>) {
        let r = &self.reader;
        let (left, areas) = (r.sidebar.left_mode, !r.sidebar.all_files());
        let (now, search, note) = (r.ui_state.now_page, r.quick_open.open, &r.pane.current_rel);
        (
            format!("now={now} search={search} left={left:?} areas={areas} note={note:?}"),
            r.link_notice.as_deref().map(str::to_owned),
        )
    }

    pub fn retry(&mut self, window: &mut Window) {
        self.reader.retry_loading(window, self.cx);
    }

    pub fn bump_watcher_generation(&mut self) {
        self.reader.watcher_generation += 1;
    }

    pub fn set_now_enabled(&mut self, enabled: bool, window: &mut Window) {
        self.reader.set_now_enabled(enabled, window, self.cx);
    }

    pub fn waiting_begin(
        &mut self,
        root: &Path,
        titles: std::collections::BTreeMap<PathBuf, String>,
    ) -> (u64, okilum_t3::NetworkAccess) {
        self.reader.waiting.begin(root, titles)
    }

    pub fn waiting_checking(&self) -> bool {
        self.reader.waiting.checking()
    }

    pub fn waiting_view(&self) -> waiting::View {
        self.reader.waiting.view()
    }

    pub fn accept_waiting(
        &mut self,
        root: &Path,
        generation: u64,
        reads: std::collections::BTreeMap<PathBuf, waiting::Read>,
        now: u64,
        time: String,
    ) -> bool {
        self.reader
            .accept_waiting(root, generation, reads, now, time, self.cx)
    }

    pub fn waiting_question_lines(&self, row: &waiting::Row) -> (String, String) {
        self.reader.waiting_question_lines(row)
    }

    pub fn ordered_waiting(&self) -> waiting::View {
        self.reader.ordered_waiting()
    }

    pub fn open_waiting(
        &mut self,
        source: &waiting::Source,
        request: Option<&str>,
        window: &mut Window,
    ) -> bool {
        self.reader.open_waiting(source, request, window, self.cx)
    }

    pub fn project_activity_mut(&mut self) -> &mut std::collections::BTreeMap<PathBuf, u64> {
        &mut self.reader.project_navigation.activity
    }

    pub fn project_generation(&self) -> u64 {
        self.reader.project_navigation.generation
    }

    pub fn t3_projects_mut(&mut self) -> &mut Vec<okilum_t3::projects::Project> {
        &mut self.reader.project_navigation.discovery.projects
    }
}
