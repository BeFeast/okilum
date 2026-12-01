//! Reader-coupled glue and integration tests for `okilum_shell_project::reader_project_create`
//! (#3401, epic #3241).
use super::*;
pub(super) use okilum_shell_project::reader_project_create::MAKE_PROJECT;

#[cfg(test)]
use crate::reader_project_navigation::Gateways;
#[cfg(test)]
use okilum_shell_kit::new_project_dialog::NewProjectDialog;
#[cfg(test)]
use okilum_shell_project::reader_project_create::{verified_local_owner_choices, LocalOwnerChoice};
#[cfg(test)]
use okilum_t3::projects::{create::Draft, local_binding::Binding, Project};

impl Reader {
    /// «+ New project…» starts with the folder selected in the tree, else
    /// the open note's folder, else the tree's root.
    pub(super) fn default_new_project_folder(&self) -> String {
        self.tree
            .selected_creation_folder()
            .filter(|folder| !folder.is_empty())
            .or_else(|| {
                self.pane
                    .current_rel
                    .rsplit_once('/')
                    .map(|(folder, _)| folder.to_owned())
            })
            .unwrap_or_else(|| self.tree.scope().to_owned())
    }

    pub(super) fn can_make_project(&self, relative: &str) -> bool {
        okilum_shell_project::reader_project_create::can_make_project(self, relative)
    }

    pub(super) fn open_new_project_dialog(
        &mut self,
        folder: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        okilum_shell_project::reader_project_create::open_new_project_dialog(
            self, folder, window, cx,
        );
    }

    #[cfg(test)]
    pub(super) fn local_binding_target_current(&self, expected: &Project) -> bool {
        okilum_shell_project::reader_project_create::local_binding_target_current(self, expected)
    }

    #[cfg(test)]
    pub(super) fn create_project(
        &mut self,
        dialog: WeakEntity<NewProjectDialog>,
        folder: PathBuf,
        draft: Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        okilum_shell_project::reader_project_create::create_project(
            self, dialog, folder, draft, window, cx,
        );
    }

    #[cfg(test)]
    fn show_new_project(&mut self, project: Project, cx: &mut Context<Self>) {
        okilum_shell_project::reader_project_create::show_new_project(self, project, cx);
    }

    #[cfg(test)]
    fn show_local_owner_picker(
        &mut self,
        project: Project,
        binding: Binding,
        choices: Vec<LocalOwnerChoice>,
        errors: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        okilum_shell_project::reader_project_create::show_local_owner_picker(
            self, project, binding, choices, errors, window, cx,
        );
    }
}

#[cfg(test)]
mod tests;
