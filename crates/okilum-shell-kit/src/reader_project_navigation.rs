//! Workspace entry and presentation rules shared by the project navigation UI.
use crate::reader_layout::{Panel, Panels, ViewLayout, Widths};
use crate::reader_tree::Tree;
use gpui::{Pixels, Point};
use okilum_t3::projects::{Discovery, Manager, Project, Status};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Section {
    #[default]
    Reader,
    Projects,
    Inbox,
    Logs,
}

pub struct Saved {
    pub tree: Tree,
    pub panels: Panels,
    pub widths: Widths,
    pub tree_offset: Point<Pixels>,
}

pub fn relative_folder(vault: &Path, folder: &Path) -> Option<String> {
    folder
        .strip_prefix(vault)
        .ok()
        .map(okilum_core::vault::note_path)
}

pub struct EntryRoute {
    pub dashboard_visible: bool,
    pub in_vault: bool,
}

impl EntryRoute {
    pub fn resolve(vault: &Path, folder: &Path, has_t3_selection: bool) -> Option<Self> {
        let in_vault = folder.starts_with(vault);
        (in_vault || has_t3_selection).then_some(Self {
            dashboard_visible: has_t3_selection,
            in_vault,
        })
    }
}

pub fn apply_manager_status(
    project: &mut Project,
    checked_manager: Option<&Manager>,
    status: Option<&Status>,
) {
    if checked_manager == Some(&project.manager) && status.is_some_and(Status::restartable) {
        project.manager = Manager::NotStarted;
    }
}

pub fn record_entry_failure(discovery: &mut Discovery, folder: PathBuf, error: String) {
    discovery
        .projects
        .retain(|project| project.folder != folder);
    discovery.errors.retain(|(path, _)| path != &folder);
    discovery.errors.push((folder, error));
}

pub fn record_recent_t3_project(recent: &mut Vec<String>, id: String) {
    recent.retain(|entry| entry != &id);
    recent.insert(0, id);
    recent.truncate(32);
}

pub fn workspace_panels(panels: &Panels, project: bool, hide_manager: bool) -> Panels {
    let mut panels = panels.workspace(project);
    // The Grove root dashboard without a bound Manager hides only its derived pane.
    if project && hide_manager {
        panels.backlinks = false;
        if panels.active == Panel::Backlinks {
            panels.active = Panel::Closed;
        }
    }
    panels
}

pub fn restore_project_layout(
    layout: Option<&ViewLayout>,
    panels: &mut Panels,
    widths: &mut Widths,
) {
    if let Some(layout) = layout {
        (*panels, *widths) = layout.restore();
    } else {
        // Preserve the original first-entry default for profiles without a Project layout.
        widths.backlinks = widths.backlinks.max(560.);
        panels.close(Panel::Notes);
        panels.open(Panel::Backlinks);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_keep_vault_root_and_remote_dashboard_distinct() {
        let vault = Path::new("vault");
        let outside = Path::new("vault-other");
        assert_eq!(relative_folder(vault, vault).as_deref(), Some(""));
        assert_eq!(
            relative_folder(vault, &vault.join("area").join("project")).as_deref(),
            Some("area/project")
        );
        assert_eq!(relative_folder(vault, outside), None);
        assert!(EntryRoute::resolve(vault, outside, false).is_none());

        let local = EntryRoute::resolve(vault, vault, false).unwrap();
        assert!(!local.dashboard_visible);
        assert!(local.in_vault);

        let bound = EntryRoute::resolve(vault, vault, true).unwrap();
        assert!(bound.dashboard_visible);
        assert!(bound.in_vault);

        let remote = EntryRoute::resolve(vault, outside, true).unwrap();
        assert!(remote.dashboard_visible);
        assert!(!remote.in_vault);
    }

    #[test]
    fn project_layout_restores_saved_width_and_hides_manager_only_in_derived_view() {
        let mut panels = Panels::default();
        let mut widths = Widths::default();
        restore_project_layout(None, &mut panels, &mut widths);
        assert_eq!(widths.backlinks, 560.);
        assert!(panels.backlinks);
        assert!(!panels.notes);

        let hidden = workspace_panels(&panels, true, true);
        assert!(!hidden.backlinks);
        assert_eq!(hidden.active, Panel::Closed);
        assert!(panels.backlinks);
        assert_eq!(panels.active, Panel::Backlinks);

        widths.backlinks = 400.;
        let layout = ViewLayout::capture(&panels, &widths);
        restore_project_layout(Some(&layout), &mut panels, &mut widths);
        assert_eq!(widths.backlinks, 400.);
        assert!(panels.backlinks);
    }

    #[test]
    fn a_restartable_status_applies_only_to_the_manager_that_was_checked() {
        let old_manager = Manager::Thread("old".into());
        let mut project = Project {
            folder: "project".into(),
            name: "Project".into(),
            kind: okilum_t3::projects::Kind::Code,
            environment: None,
            manager_project: None,
            manager: Manager::Thread("current".into()),
            appearance: Default::default(),
        };
        apply_manager_status(&mut project, Some(&old_manager), Some(&Status::Missing));
        let checked = project.manager.clone();
        assert_eq!(checked, Manager::Thread("current".into()));
        apply_manager_status(&mut project, Some(&checked), Some(&Status::Missing));
        assert_eq!(project.manager, Manager::NotStarted);
    }

    #[test]
    fn recent_t3_projects_move_to_front_without_duplicates_and_keep_the_limit() {
        let mut recent: Vec<_> = (0..32).map(|index| index.to_string()).collect();
        record_recent_t3_project(&mut recent, "5".into());
        assert_eq!(&recent[..3], ["5", "0", "1"]);
        assert_eq!(recent.len(), 32);
        assert_eq!(recent.last().unwrap(), "31");
        assert_eq!(recent.iter().filter(|id| *id == "5").count(), 1);

        record_recent_t3_project(&mut recent, "new".into());
        assert_eq!(recent.len(), 32);
        assert_eq!(recent.last().unwrap(), "30");
    }
}
