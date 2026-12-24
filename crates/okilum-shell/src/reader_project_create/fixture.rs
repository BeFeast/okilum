//! Fixture entry points for `tests/reader.rs` (`reader_project_create`) (#3985, epic #3241).
//! Compiled only into the `reader-test-support` library; `Reader` stays private
//! to the app and is reached through `ProjectCreateReader`.
use crate::reader_project_navigation::Gateways;
use crate::{bind_keys, reader_features, Opts, Reader};
use gpui::{App, AppContext, Entity, TestAppContext, VisualTestContext, Window};
use gpui_component::Root;
use okilum_shell_kit::new_project_dialog::NewProjectDialog;
use okilum_shell_project::reader_project_create::LocalOwnerChoice;
use okilum_t3::projects::{create::Draft, local_binding::Binding, Project};
use std::path::PathBuf;
use std::sync::Arc;

pub fn test_init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    cx.set_reduce_motion(true);
    reader_features::test_init(cx);
    bind_keys(cx);
}

pub fn enable_test_modules(cx: &mut App) {
    reader_features::enable_test_modules(cx);
}

#[derive(Clone)]
pub struct ProjectCreateReader {
    entity: Entity<Reader>,
}

impl ProjectCreateReader {
    pub fn open(
        vault: PathBuf,
        open_path: PathBuf,
        index_dir: PathBuf,
        session_directory: PathBuf,
        cx: &mut TestAppContext,
    ) -> (Self, &mut VisualTestContext) {
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(vault),
                        open_path: Some(open_path),
                        index_dir: Some(index_dir),
                        session_directory: Some(session_directory),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(view.clone());
            Root::new(view, window, cx)
        });
        (
            Self {
                entity: entity.expect("Reader view was created"),
            },
            visual,
        )
    }

    pub fn set_t3_gateway(
        &self,
        alias: &str,
        gateway: Arc<dyn okilum_t3::ManagerGateway>,
        cx: &mut App,
    ) {
        self.entity.update(cx, |reader, _| {
            reader.project_navigation.t3_gateways = Gateways::from([(alias.to_owned(), gateway)]);
        });
    }

    pub fn insert_t3_gateway(
        &self,
        alias: String,
        gateway: Arc<dyn okilum_t3::ManagerGateway>,
        cx: &mut App,
    ) {
        self.entity.update(cx, |reader, _| {
            reader.project_navigation.t3_gateways.insert(alias, gateway);
        });
    }

    pub fn t3_gateway(&self, alias: &str, cx: &App) -> Option<Arc<dyn okilum_t3::ManagerGateway>> {
        self.entity
            .read(cx)
            .project_navigation
            .t3_gateways
            .get(alias)
            .cloned()
    }

    pub fn can_make_project(&self, relative: &str, cx: &App) -> bool {
        self.entity.read(cx).can_make_project(relative)
    }

    pub fn push_discovered_project(&self, project: Project, cx: &mut App) {
        self.entity.update(cx, |r, _| {
            r.project_navigation.discovery.projects.push(project);
        });
    }

    pub fn discovered_projects(&self, cx: &App) -> Vec<Project> {
        self.entity
            .read(cx)
            .project_navigation
            .discovery
            .projects
            .clone()
    }

    pub fn open_new_project_dialog(
        &self,
        folder: Option<String>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.entity
            .update(cx, |r, cx| r.open_new_project_dialog(folder, window, cx));
    }

    pub fn set_tree_cursor(&self, cursor: Option<String>, cx: &mut App) {
        self.entity.update(cx, |r, _| {
            r.tree.cursor = cursor;
        });
    }

    pub fn default_new_project_folder(&self, cx: &App) -> String {
        self.entity.read(cx).default_new_project_folder()
    }

    pub fn create_project_with_dialog(
        &self,
        dialog_folder: &str,
        folder: PathBuf,
        draft: Draft,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.entity.update(cx, |r, cx| {
            let vault = r.vault_root.clone();
            let dialog =
                cx.new(|cx| NewProjectDialog::new(&vault, dialog_folder, true, window, cx));
            okilum_shell_project::reader_project_create::create_project(
                r,
                dialog.downgrade(),
                folder,
                draft,
                window,
                cx,
            );
        });
    }

    pub fn show_new_project(&self, project: Project, cx: &mut App) {
        self.entity.update(cx, |reader, cx| {
            okilum_shell_project::reader_project_create::show_new_project(reader, project, cx);
        });
    }

    pub fn show_local_owner_picker(
        &self,
        project: Project,
        binding: Binding,
        choices: Vec<LocalOwnerChoice>,
        errors: Vec<String>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.entity.update(cx, |reader, cx| {
            okilum_shell_project::reader_project_create::show_local_owner_picker(
                reader, project, binding, choices, errors, window, cx,
            );
        });
    }

    pub fn local_binding_target_current(&self, expected: &Project, cx: &App) -> bool {
        let reader = self.entity.read(cx);
        okilum_shell_project::reader_project_create::local_binding_target_current(reader, expected)
    }

    pub fn project_is_none(&self, cx: &App) -> bool {
        self.entity.read(cx).project.is_none()
    }
}
