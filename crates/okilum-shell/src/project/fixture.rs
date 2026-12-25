//! Fixture entry points for the Project integration harness (`tests/reader.rs` (`project`),
//! #3981, epic #3241). Compiled only into the `reader-test-support` library;
//! `Reader` stays private to the app and is reached through `ProjectReader`.
use crate::{reader_features, reader_layout, reader_project_navigation, Opts, Reader};
use gpui::{
    point, px, App, AppContext, Context, Entity, EntityId, Pixels, Point, TestAppContext,
    VisualTestContext, Window,
};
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

/// Enables test feature modules (Projects, etc.).
pub fn enable_test_modules(cx: &mut App) {
    reader_features::enable_test_modules(cx);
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

    pub fn note_source(&self, visual: &VisualTestContext) -> String {
        self.entity
            .read_with(visual, |view, _| view.pane.note_source.to_string())
    }

    /// Makes `manager` the active Manager of `project` with its file links bound.
    #[cfg(native_manager)]
    pub fn connect_manager_links(
        &self,
        project: okilum_t3::projects::Project,
        manager: Entity<ProjectView>,
        visual: &mut VisualTestContext,
    ) {
        self.entity.update_in(visual, |reader, window, cx| {
            reader.project_navigation.active = Some(project);
            reader.project = Some(manager.clone());
            reader.connect_manager_links(&manager, window, cx);
        });
    }

    pub fn content_entity_id(&self, visual: &VisualTestContext) -> EntityId {
        self.entity
            .read_with(visual, |view, _| view.pane.content.entity_id())
    }

    /// Toggles the right (Backlinks) side panel as the Reader's command does.
    pub fn toggle_backlinks(&self, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |r, window, cx| {
            r.toggle_panel(reader_layout::Panel::Backlinks, window, cx)
        });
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

    pub fn set_backlinks_width(&self, width: f32, visual: &mut VisualTestContext) {
        self.entity.update(visual, |reader, cx| {
            reader.panel_widths.backlinks = width;
            cx.notify();
        });
    }

    /// Mounts a deferred `Reader` and a `ProjectView` bound to `root/p` on the
    /// Skills section for `project::agent_skills::tests` (#3985).
    pub fn mount_skills<'a>(
        state: &Path,
        root: PathBuf,
        vault: std::sync::Arc<okilum_core::Vault>,
        cx: &'a mut TestAppContext,
    ) -> (Self, Entity<ProjectView>, &'a mut VisualTestContext) {
        let mut entities = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                let mut reader = Reader::new(
                    Opts {
                        defer_loading: true,
                        session_directory: Some(state.join("state")),
                        panel_settings_override: Some(state.join("panels.json")),
                        ..Default::default()
                    },
                    window,
                    cx,
                );
                reader.vault_root = root.clone();
                reader.vault = vault.clone();
                reader
            });
            let project = cx.new(|cx| {
                let mut view = ProjectView::empty(Some(state.join("state")), window, cx);
                view.area = Some(root.join("p"));
                crate::project::bind_reader_resources(
                    &mut view,
                    &reader,
                    root.clone(),
                    reader.read(cx).vault.clone(),
                    reader.read(cx).source_publication_epoch,
                    cx,
                );
                view.select_section(okilum_shell_project::project::ProjectSection::Skills, cx);
                view
            });
            entities = Some((reader, project.clone()));
            Root::new(project, window, cx)
        });
        let (reader, project) = entities.unwrap();
        (Self { entity: reader }, project, visual)
    }

    pub fn bind_reader_resources(
        &self,
        view: &mut ProjectView,
        root: PathBuf,
        cx: &mut Context<ProjectView>,
    ) {
        let vault = self.entity.read(cx).vault.clone();
        let epoch = self.entity.read(cx).source_publication_epoch;
        crate::project::bind_reader_resources(view, &self.entity, root, vault, epoch, cx);
    }

    pub fn publish_content_only(
        &self,
        next: std::sync::Arc<okilum_core::Vault>,
        visual: &mut VisualTestContext,
    ) {
        self.entity.update_in(visual, |reader, _, _| {
            assert_eq!(
                reader.vault.link_inventory_revision(),
                next.link_inventory_revision()
            );
            let original = reader.vault.clone();
            assert!(reader.vault.publish_semantics(&next));
            reader.source_publication_epoch = reader.source_publication_epoch.wrapping_add(1);
            assert!(
                std::sync::Arc::ptr_eq(&reader.vault, &original),
                "content-only publication keeps inventory ownership"
            );
        });
    }

    pub fn publish_vault(
        &self,
        next: std::sync::Arc<okilum_core::Vault>,
        bump_epoch: bool,
        visual: &mut VisualTestContext,
    ) {
        self.entity.update_in(visual, |reader, _, cx| {
            reader.vault = next;
            if bump_epoch {
                reader.source_publication_epoch = reader.source_publication_epoch.wrapping_add(1);
            }
            cx.notify();
        });
    }

    /// Synthetic Manager on the right panel for performance regressions (#4000).
    #[cfg(target_os = "linux")]
    pub fn mount_reference_performance(
        &self,
        fixture_dir: PathBuf,
        vault: &Path,
        visual: &mut VisualTestContext,
    ) -> Entity<ProjectView> {
        use okilum_shell_project::project::{fixture as native_fixture, performance::populate};
        self.entity.update_in(visual, |reader, window, cx| {
            let project = cx.new(|cx| {
                native_fixture::view(
                    fixture_dir,
                    std::sync::Arc::new(native_fixture::Fake::default()),
                    window,
                    cx,
                )
            });
            populate(&project, cx);
            reader.project_navigation.active =
                Some(okilum_t3::projects::Project::read(vault).unwrap());
            reader.project = Some(project.clone());
            reader.project_open = true;
            reader.panels.close(reader_layout::Panel::Notes);
            reader.panels.open(reader_layout::Panel::Backlinks);
            reader.panel_widths.backlinks = 560.;
            cx.notify();
            project
        })
    }

    #[cfg(target_os = "linux")]
    pub fn header_render_calls(&self, visual: &VisualTestContext) -> usize {
        self.entity.read_with(visual, |reader, _| {
            reader
                .header_cache
                .read_with(visual, |header, _| header.render_calls.get())
        })
    }

    #[cfg(target_os = "linux")]
    pub fn set_header_render_calls(&self, visual: &VisualTestContext, count: usize) {
        self.entity.read_with(visual, |reader, _| {
            reader
                .header_cache
                .read_with(visual, |header, _| header.render_calls.set(count));
        });
    }

    pub fn splitter_anchor(&self, visual: &VisualTestContext) -> Point<Pixels> {
        self.entity.read_with(visual, |reader, _| {
            point(
                reader.body_bounds.right() - px(560.) + px(2.),
                reader.body_bounds.top() + px(100.),
            )
        })
    }

    pub fn resizing_panel_active(&self, visual: &VisualTestContext) -> bool {
        self.entity
            .read_with(visual, |reader, _| reader.resizing_panel.is_some())
    }

    pub fn backlinks_open_notes_closed(&self, visual: &VisualTestContext) -> (bool, bool) {
        self.entity.read_with(visual, |reader, _| {
            (reader.panels.backlinks, reader.panels.notes)
        })
    }

    pub fn notify(&self, visual: &mut VisualTestContext) {
        self.entity.update(visual, |_, cx| cx.notify());
    }
}
