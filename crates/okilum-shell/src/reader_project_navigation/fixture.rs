//! Fixture entry points for the Project workspace integration harness
//! (`tests/reader.rs` (`reader_project_navigation`), #3983, epic #3241). Compiled only
//! into the `reader-test-support` library; `Reader` stays private to the app
//! and is reached through the accessors below. The icon save and local
//! Reader without T3 tests use them too (#4008).
use super::*;
use gpui::{TestAppContext, VisualTestContext};
use okilum_shell_kit::projects_picker::{picker::Row, ProjectsPicker};
use okilum_shell_kit::quick_open::{PaletteItem, PaletteSection};
use okilum_shell_project::reader_project_navigation::{merge_icon_links, save_project_icon};
use okilum_t3::projects::icon::{Counterpart, ProjectIcon};
use std::collections::{BTreeMap, BTreeSet};

pub use okilum_shell_kit::reader_actions::ToggleNotes;
pub use okilum_shell_kit::reader_layout::{Panel, Panels, Widths};
pub use okilum_shell_kit::reader_sidebar::LeftMode;
pub use okilum_shell_project::reader_project_navigation::Section;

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

/// Writes the UI state store to disk now.
pub fn flush_ui_state(cx: &mut App) {
    crate::reader_ui_state::flush(cx);
}

/// Installs the open-Reader registry that the vault opener uses.
pub fn install_reader_registry(cx: &mut App) {
    crate::reader_open::install(cx);
}

/// Sets where a newly opened vault goes («new» window, …).
pub fn set_vault_open(value: &str, cx: &mut App) {
    crate::reader_ui_state::set_vault_open(value, cx);
}

/// The vault roots of every registered Reader.
pub fn open_vault_roots(cx: &mut App) -> Vec<PathBuf> {
    crate::reader_open::readers(cx)
        .into_iter()
        .map(|reader| reader.read(cx).vault_root.clone())
        .collect()
}

/// Turns an app module on or off as Settings does, without a restart.
pub fn set_feature_enabled(
    feature: okilum_shell_kit::reader_features::Feature,
    enabled: bool,
    cx: &mut App,
) {
    crate::reader_features::set_enabled(feature, enabled, cx);
}

/// Launch options of a Reader window; unset fields keep the app default.
#[derive(Default)]
pub struct Launch {
    pub vault: Option<PathBuf>,
    pub note: Option<String>,
    pub open_path: Option<PathBuf>,
    pub restore_workspace: bool,
    pub index_dir: Option<PathBuf>,
    pub session_directory: Option<PathBuf>,
    pub panel_settings_override: Option<PathBuf>,
    /// Registers the Reader with the open-Reader registry for its vault.
    pub register: bool,
}

/// A Reader window opened by [`WorkspaceReader::open`].
pub struct WorkspaceReader {
    entity: Entity<Reader>,
}

impl WorkspaceReader {
    pub fn open(cx: &mut TestAppContext, launch: Launch) -> (Self, &mut VisualTestContext) {
        let register = launch.register.then(|| launch.vault.clone()).flatten();
        let opts = Opts {
            vault: launch.vault,
            note: launch.note,
            open_path: launch.open_path,
            restore_workspace: launch.restore_workspace,
            index_dir: launch.index_dir,
            session_directory: launch.session_directory,
            panel_settings_override: launch.panel_settings_override,
            ..Opts::default()
        };
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                let mut reader = Reader::new(opts, window, cx);
                // The app's unit tests start with both side panels closed (#321,
                // `cfg!(not(test))` in `Reader::new`); this library is built
                // without cfg(test), so apply the same default here.
                reader.panels = reader_layout::Panels::default();
                reader
            });
            if let Some(root) = register {
                crate::reader_open::register(reader.downgrade(), root, cx);
            }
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

    pub fn read_with<R>(
        &self,
        visual: &VisualTestContext,
        f: impl FnOnce(&WorkspaceRef<'_>) -> R,
    ) -> R {
        self.entity
            .read_with(visual, |reader, _| f(&WorkspaceRef { reader }))
    }

    pub fn update<R>(
        &self,
        visual: &mut VisualTestContext,
        f: impl FnOnce(&mut WorkspaceMut<'_, '_>) -> R,
    ) -> R {
        self.entity.update_in(visual, |reader, window, cx| {
            f(&mut WorkspaceMut { reader, window, cx })
        })
    }
}

/// Read access to the Reader state the workspace tests assert. The same
/// accessors are available on [`WorkspaceMut`].
pub struct WorkspaceRef<'a> {
    reader: &'a Reader,
}

/// Mutable access to a Reader inside its window, for test actions.
pub struct WorkspaceMut<'a, 'w> {
    reader: &'a mut Reader,
    window: &'a mut Window,
    cx: &'a mut Context<'w, Reader>,
}

macro_rules! read_accessors {
    ($($ty:ty),+) => {$(
        impl $ty {
            pub fn tree_rows(&self) -> Vec<String> {
                self.reader.tree.rows.iter().map(|row| row.path.clone()).collect()
            }
            pub fn expanded_paths(&self) -> &BTreeSet<String> {
                self.reader.tree.expanded_paths()
            }
            pub fn tree_cursor(&self) -> Option<String> {
                self.reader.tree.cursor.clone()
            }
            pub fn tree_offset(&self) -> Point<Pixels> {
                self.reader.tree_scroll.0.borrow().base_handle.offset()
            }
            pub fn panels(&self) -> Panels {
                self.reader.panels.clone()
            }
            pub fn workspace_panels(&self) -> Panels {
                self.reader.workspace_panels()
            }
            pub fn panel_widths(&self) -> Widths {
                self.reader.panel_widths.clone()
            }
            pub fn left_mode(&self) -> LeftMode {
                self.reader.sidebar.left_mode
            }
            pub fn active_project_folder(&self) -> Option<PathBuf> {
                Some(self.reader.project_navigation.active.as_ref()?.folder.clone())
            }
            pub fn discovery_errors(&self) -> &[(PathBuf, String)] {
                &self.reader.project_navigation.discovery.errors
            }
            pub fn project_generation(&self) -> u64 {
                self.reader.project_navigation.generation
            }
            pub fn restoring_workspace(&self) -> bool {
                self.reader.ui_state.restoring_workspace
            }
            pub fn current_rel(&self) -> &str {
                &self.reader.pane.current_rel
            }
            /// The vault's Пульт is on screen (#3582).
            pub fn viewing_vault_dashboard(&self) -> bool {
                self.reader.project_navigation.t3.viewing_vault_dashboard()
            }
            /// The Пульт name read from `.okilum/vault.json` (#3582).
            pub fn start_dashboard(&self) -> Option<&str> {
                self.reader.project_navigation.t3.start_dashboard.as_deref()
            }
            /// The folder of the open «New …» field, if any.
            pub fn creation_folder(&self) -> Option<&str> {
                Some(self.reader.creation.as_ref()?.folder.as_str())
            }
            pub fn t3_gateways_empty(&self) -> bool {
                self.reader.project_navigation.t3_gateways.is_empty()
            }
            pub fn t3_statuses_empty(&self) -> bool {
                self.reader.project_navigation.statuses.is_empty()
            }
            pub fn dashboard_visible(&self) -> bool {
                self.reader.project_navigation.dashboard_visible
            }
            pub fn t3_entries_empty(&self) -> bool {
                self.reader.project_navigation.t3.entries.is_empty()
            }
            pub fn discovered(&self) -> bool {
                self.reader.project_navigation.discovered
            }
            pub fn discovered_projects(&self) -> usize {
                self.reader.project_navigation.discovery.projects.len()
            }
            /// The Projects page picker, once the page was opened.
            pub fn projects_picker(&self) -> Option<Entity<ProjectsPicker>> {
                self.reader.project_navigation.picker.clone()
            }
            pub fn project_switcher_open(&self) -> bool {
                self.reader.project_navigation.switcher.is_some()
            }
            pub fn project_open(&self) -> bool {
                self.reader.project_open
            }
            pub fn palette_projects(&self, query: &str, limit: usize) -> Vec<Row> {
                self.reader.palette_projects(query, limit)
            }
            pub fn has_searcher(&self) -> bool {
                self.reader.searcher.is_some()
            }
            pub fn quick_open_is_open(&self) -> bool {
                self.reader.quick_open.open
            }
            pub fn quick_open_rows(&self) -> Vec<String> {
                self.reader.quick_open.model.rows.iter().map(|hit| hit.path.clone()).collect()
            }
            pub fn palette_items(&self) -> Vec<(PaletteSection, PaletteItem)> {
                self.reader.palette_items()
            }
            pub fn recent_paths(&self) -> Vec<String> {
                self.reader.sidebar.recent.iter().map(|(path, _)| path.clone()).collect()
            }
            /// The file preview on screen: its path and whether the log viewer reads it.
            pub fn file_preview(&self) -> Option<(String, bool)> {
                let preview = self.reader.pane.file_preview.as_ref()?;
                Some((preview.rel.clone(), preview.log.is_some()))
            }
            /// What Waiting for me shows (#2346).
            pub fn waiting_view(&self) -> okilum_t3::projects::waiting::View {
                self.reader.waiting.view()
            }
        }
    )+};
}

read_accessors!(WorkspaceRef<'_>, WorkspaceMut<'_, '_>);

impl WorkspaceMut<'_, '_> {
    pub fn notify(&mut self) {
        self.cx.notify();
    }
    /// The app, for globals the tests read or seed.
    pub fn app(&mut self) -> &mut App {
        self.cx
    }
    pub fn refresh_service_metadata(&mut self) {
        self.reader.refresh_service_metadata(self.window, self.cx);
    }
    pub fn set_t3_gateways(&mut self, gateways: Gateways) {
        self.reader.project_navigation.t3_gateways = gateways;
    }
    pub fn merge_icon_links(
        &mut self,
        folders: Vec<PathBuf>,
        links: BTreeMap<PathBuf, Counterpart>,
    ) {
        merge_icon_links(self.reader, folders, links, self.cx);
    }
    pub fn save_project_icon(&mut self, project: Project, icon: Option<ProjectIcon>) {
        save_project_icon(self.reader, project, icon, self.window, self.cx);
    }
    pub fn open_quick_open(&mut self, full_text: bool) {
        self.reader.open_quick_open(full_text, self.window, self.cx);
    }
    pub fn set_quick_open_query(&mut self, text: &str) {
        let text = text.to_owned();
        self.reader
            .quick_open
            .input
            .update(self.cx, |input, cx| input.set_value(text, self.window, cx));
    }
    pub fn refresh_quick_open(&mut self) {
        self.reader.refresh_quick_open(self.cx);
    }
    pub fn close_quick_open(&mut self) {
        self.reader.close_quick_open(self.window, self.cx);
    }
    pub fn open_palette_item(&mut self, ix: usize) {
        self.reader.open_palette_item(ix, self.window, self.cx);
    }
    pub fn toggle_pin(&mut self, path: &str) {
        self.reader.toggle_pin(path, self.cx);
    }
    /// Sets the app section without its side effects, as a section row does.
    pub fn set_section(&mut self, section: Section) {
        self.reader.project_navigation.section = section;
    }
    pub fn preview_file(&mut self, rel: &str) {
        self.reader.preview_file(rel, self.window, self.cx);
    }
    pub fn set_now_enabled(&mut self, enabled: bool) {
        self.reader.set_now_enabled(enabled, self.window, self.cx);
    }
    pub fn refresh_waiting(&mut self) {
        Reader::refresh_waiting(self.reader, self.window, self.cx);
    }
    pub fn sync_tree(&mut self) {
        self.reader.sync_tree();
    }
    pub fn set_left_mode(&mut self, mode: LeftMode) {
        self.reader.sidebar.left_mode = mode;
    }
    pub fn set_subtree(&mut self, path: &str, expand: bool) {
        self.reader.tree.set_subtree(path, expand);
    }
    pub fn set_tree_cursor(&mut self, cursor: Option<String>) {
        self.reader.tree.cursor = cursor;
    }
    pub fn set_tree_offset(&mut self, offset: Point<Pixels>) {
        self.reader
            .tree_scroll
            .0
            .borrow()
            .base_handle
            .set_offset(offset);
    }
    pub fn open_panel(&mut self, panel: Panel) {
        self.reader.panels.open(panel);
    }
    pub fn close_panel(&mut self, panel: Panel) {
        self.reader.panels.close(panel);
    }
    pub fn set_notes_width(&mut self, width: f32) {
        self.reader.panel_widths.notes = width;
    }
    pub fn set_backlinks_width(&mut self, width: f32) {
        self.reader.panel_widths.backlinks = width;
    }
    pub fn set_restoring_workspace(&mut self, restoring: bool) {
        self.reader.ui_state.restoring_workspace = restoring;
    }
    pub fn finish_enter_vault_project(&mut self, project: Project) {
        self.reader
            .finish_enter_vault_project(project, self.window, self.cx);
    }
    pub fn enter_project_folder(&mut self, folder: PathBuf) {
        self.reader
            .enter_project_folder(folder, self.window, self.cx);
    }
    pub fn leave_vault_project(&mut self) {
        Reader::leave_vault_project(self.reader, self.window, self.cx);
    }
    pub fn show_vault_files(&mut self) {
        self.reader.show_vault_files(self.window, self.cx);
    }
    /// The title-bar «Пульт» button, OpenVaultDashboard and `okilum://dashboard`.
    pub fn open_vault_dashboard(&mut self) {
        self.reader.open_vault_dashboard(self.window, self.cx);
    }
    pub fn show_app_section(&mut self, section: Section) {
        self.reader.show_app_section(section, self.window, self.cx);
    }
    /// Opens `root` as the Projects list does for a project of another vault.
    pub fn open_project_vault(&mut self, root: PathBuf) {
        Host::open_project_vault(self.reader, root, self.window, self.cx);
    }
    pub fn open_note(&mut self, rel: &str) {
        self.reader.open_note(rel, None, self.window, self.cx);
    }
    pub fn open_link(&mut self, rel: &str, position: okilum_core::deep_link::Position) {
        self.reader.open_link(rel, position, self.window, self.cx);
    }
    pub fn record_ui_state(&mut self, active: bool) {
        self.reader.record_ui_state(active, self.cx);
    }
    pub fn flush_ui_state(&mut self) {
        crate::reader_ui_state::flush(self.cx);
    }
    pub fn remove_window(&mut self) {
        self.window.remove_window();
    }
    /// Opens the «New folder» field under the tree cursor.
    pub fn new_folder(&mut self) {
        self.reader.new_folder(None, self.window, self.cx);
    }
    pub fn set_creation_input(&mut self, value: &str) {
        let creation = self
            .reader
            .creation
            .as_ref()
            .expect("global file action is available");
        creation
            .input
            .update(self.cx, |input, cx| input.set_value(value, self.window, cx));
    }
}
