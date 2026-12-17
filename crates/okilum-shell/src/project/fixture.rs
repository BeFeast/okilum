//! Fixture entry points for the Project integration harness (`tests/project.rs`,
//! #3981, epic #3241). Compiled only into the `reader-test-support` library;
//! `Reader` stays private to the app and is reached through `ProjectReader`.
use crate::{reader_features, reader_layout, reader_project_navigation, Opts, Reader};
use gpui::{App, AppContext, Context, Entity, EntityId, TestAppContext, VisualTestContext, Window};
use gpui_component::Root;
use okilum_shell_kit::projects_picker::ProjectsPicker;
use okilum_shell_project::project::ProjectView;
use std::path::{Path, PathBuf};

/// Installs the app's test globals, as the Project unit tests did.
pub fn test_init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    reader_features::test_init(cx);
}

/// Installs the app's key bindings.
pub fn bind_keys(cx: &mut App) {
    crate::bind_keys(cx);
}

/// Minimum side-panel width used by the mounted Manager header test.
pub const PANEL_MIN_WIDTH: f32 = reader_layout::PANEL_MIN_WIDTH;

/// Opaque snapshot of the Reader's side-panel state.
#[derive(Clone, PartialEq, Debug)]
pub struct PanelsSnapshot(reader_layout::Panels);

/// Handle around a private `Reader` entity for Project integration tests.
pub struct ProjectReader {
    entity: Entity<Reader>,
}

impl ProjectReader {
    /// Opens a Reader window over `vault` with both side panels closed (#321).
    pub fn open<'a>(
        vault: PathBuf,
        note: &str,
        index_dir: PathBuf,
        session_directory: PathBuf,
        panel_settings_override: Option<PathBuf>,
        cx: &'a mut TestAppContext,
    ) -> (Self, &'a mut VisualTestContext) {
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                let mut reader = Reader::new(
                    Opts {
                        vault: Some(vault),
                        note: Some(note.into()),
                        index_dir: Some(index_dir),
                        session_directory: Some(session_directory),
                        panel_settings_override,
                        ..Opts::default()
                    },
                    window,
                    cx,
                );
                reader.panels = reader_layout::Panels::default();
                reader
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        (
            Self {
                entity: reader.unwrap(),
            },
            visual,
        )
    }

    /// Builds a Reader entity inside an existing `add_window_view` callback,
    /// pre-populating `project_views` with cached `ProjectView` entries.
    pub fn build_with_cached_views(
        vault: PathBuf,
        note: &str,
        index_dir: PathBuf,
        session_directory: PathBuf,
        cached: Vec<((PathBuf, String), Entity<ProjectView>)>,
        window: &mut Window,
        cx: &mut Context<Root>,
    ) -> (Self, Root) {
        let reader = cx.new(|cx| {
            let mut reader = Reader::new(
                Opts {
                    vault: Some(vault),
                    note: Some(note.into()),
                    index_dir: Some(index_dir),
                    session_directory: Some(session_directory),
                    ..Opts::default()
                },
                window,
                cx,
            );
            reader.panels = reader_layout::Panels::default();
            for (key, view) in cached {
                reader.project_views.insert(key, view);
            }
            reader
        });
        let root = Root::new(reader.clone(), window, cx);
        (Self { entity: reader }, root)
    }

    pub fn show_projects_section(&self, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |view, window, cx| {
            view.show_app_section(reader_project_navigation::Section::Projects, window, cx)
        });
    }

    pub fn discovery_project_count(&self, visual: &VisualTestContext) -> usize {
        self.entity.read_with(visual, |view, _| {
            view.project_navigation.discovery.projects.len()
        })
    }

    pub fn discovery_project_names(&self, visual: &VisualTestContext) -> Vec<String> {
        self.entity.read_with(visual, |view, _| {
            view.project_navigation
                .discovery
                .projects
                .iter()
                .map(|p| p.name.clone())
                .collect()
        })
    }

    pub fn discovery_project_manager(
        &self,
        index: usize,
        visual: &VisualTestContext,
    ) -> okilum_t3::projects::Manager {
        self.entity.read_with(visual, |view, _| {
            view.project_navigation.discovery.projects[index]
                .manager
                .clone()
        })
    }

    pub fn discovery_errors(&self, visual: &VisualTestContext) -> Vec<(PathBuf, String)> {
        self.entity.read_with(visual, |view, _| {
            view.project_navigation
                .discovery
                .errors
                .iter()
                .map(|(path, err)| (path.clone(), err.to_string()))
                .collect()
        })
    }

    pub fn picker(&self, visual: &VisualTestContext) -> Entity<ProjectsPicker> {
        self.entity.read_with(visual, |view, _| {
            view.project_navigation.picker.clone().unwrap()
        })
    }

    pub fn active_project_folder(&self, visual: &VisualTestContext) -> Option<PathBuf> {
        self.entity.read_with(visual, |view, _| {
            view.project_navigation
                .active
                .as_ref()
                .map(|project| project.folder.clone())
        })
    }

    pub fn recent_t3_projects(&self, visual: &VisualTestContext) -> Vec<String> {
        self.entity
            .read_with(visual, |view, _| view.sidebar.recent_t3_projects.clone())
    }

    pub fn fixture_t3_projects(&self, projects: &[(&str, &str)], visual: &mut VisualTestContext) {
        self.entity
            .update(visual, |view, cx| view.fixture_t3_projects(projects, cx));
    }

    pub fn enter_t3_project(&self, id: &str, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |view, window, cx| {
            view.enter_t3_project(id, window, cx)
        });
    }

    pub fn viewing_t3_dashboard(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |view, _| view.viewing_t3_dashboard())
    }

    pub fn leave_vault_project(&self, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |view, window, cx| {
            view.leave_vault_project(window, cx)
        });
    }

    pub fn project_open(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |view, _| view.project_open)
    }

    /// Syncs the tree, expands `subtree`, moves the cursor to `cursor`, and
    /// returns `(rows, panels, content_id)`.
    pub fn prepare_tree_snapshot(
        &self,
        subtree: &str,
        cursor: &str,
        visual: &mut VisualTestContext,
    ) -> (Vec<String>, PanelsSnapshot, EntityId) {
        self.entity.update(visual, |view, cx| {
            view.sync_tree();
            view.tree.set_subtree(subtree, true);
            view.tree.cursor = Some(cursor.into());
            cx.notify();
            (
                view.tree.rows.iter().map(|r| r.path.clone()).collect(),
                PanelsSnapshot(view.panels.clone()),
                view.pane.content.entity_id(),
            )
        })
    }

    pub fn tree_scope(&self, visual: &VisualTestContext) -> String {
        self.entity
            .read_with(visual, |view, _| view.tree.scope().to_owned())
    }

    pub fn tree_rows(&self, visual: &VisualTestContext) -> Vec<String> {
        self.entity.read_with(visual, |view, _| {
            view.tree.rows.iter().map(|r| r.path.clone()).collect()
        })
    }

    pub fn tree_cursor(&self, visual: &VisualTestContext) -> Option<String> {
        self.entity
            .read_with(visual, |view, _| view.tree.cursor.clone())
    }

    pub fn panels_snapshot(&self, visual: &VisualTestContext) -> PanelsSnapshot {
        self.entity
            .read_with(visual, |view, _| PanelsSnapshot(view.panels.clone()))
    }

    pub fn current_rel(&self, visual: &VisualTestContext) -> String {
        self.entity
            .read_with(visual, |view, _| view.pane.current_rel.clone())
    }

    pub fn content_entity_id(&self, visual: &VisualTestContext) -> EntityId {
        self.entity
            .read_with(visual, |view, _| view.pane.content.entity_id())
    }

    pub fn toggle_project(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.toggle_project(window, cx));
    }

    pub fn close_project(&self, visual: &mut VisualTestContext) {
        self.entity
            .update_in(visual, |r, window, cx| r.close_project(window, cx));
    }

    pub fn active_project_view(&self, visual: &VisualTestContext) -> Option<Entity<ProjectView>> {
        self.entity.read_with(visual, |r, _| r.project.clone())
    }

    /// Mounts a synthetic `ProjectView` in the right panel at `width` px with
    /// Notes closed and Backlinks open.
    #[cfg(not(target_os = "macos"))]
    pub fn mount_backlinks_project(
        &self,
        vault: &Path,
        project: Entity<ProjectView>,
        width: f32,
        visual: &mut VisualTestContext,
    ) {
        self.entity.update_in(visual, |reader, _window, cx| {
            reader.project_navigation.active =
                Some(okilum_t3::projects::Project::read(vault).unwrap());
            reader.project = Some(project);
            reader.project_open = true;
            reader.panels.close(reader_layout::Panel::Notes);
            reader.panels.open(reader_layout::Panel::Backlinks);
            reader.panel_widths.backlinks = width;
            cx.notify();
        });
    }

    #[cfg(not(target_os = "macos"))]
    pub fn set_backlinks_width(&self, width: f32, visual: &mut VisualTestContext) {
        self.entity.update(visual, |reader, cx| {
            reader.panel_widths.backlinks = width;
            cx.notify();
        });
    }
}
