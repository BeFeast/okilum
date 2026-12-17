//! Reader-coupled glue for `okilum_shell_project::reader_project_create`
//! (#3401, epic #3241).
use super::*;
pub(super) use okilum_shell_project::reader_project_create::MAKE_PROJECT;

#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;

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
}
