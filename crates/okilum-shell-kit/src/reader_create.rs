//! Destination planning for the Reader's create-only actions.
use anyhow::Result;
use okilum_core::{note_files, note_templates::Catalog, vault::note_path};
use std::path::{Path, PathBuf};

pub fn initial_folder(
    vault: &Path,
    explicit_folder: Option<&str>,
    source_note: Option<&str>,
    project_folder: Option<&str>,
    selected_folder: impl FnOnce() -> Option<String>,
    tree_scope: &str,
    templates: Option<&Catalog>,
) -> String {
    let fallback = project_folder.unwrap_or(tree_scope);
    let folder = explicit_folder
        .map(str::to_owned)
        .or_else(|| source_note.and_then(|note| Path::new(note).parent().map(note_path)))
        .or_else(|| project_folder.map(str::to_owned))
        .or_else(selected_folder);
    let folder = folder.as_deref().unwrap_or(fallback);
    let folder = if templates.is_some_and(|catalog| catalog.contains_target(Path::new(folder))) {
        fallback
    } else {
        folder
    };
    existing_creation_folder(vault, folder)
}

pub fn picked_folder(vault: &Path, folder: &str, templates: Option<&Catalog>) -> Option<String> {
    let folder = existing_creation_folder(vault, folder);
    (!templates.is_some_and(|catalog| catalog.contains_target(Path::new(&folder))))
        .then_some(folder)
}

pub fn missing_note_name(path: &str, folder: &str) -> String {
    let path = Path::new(path);
    path.strip_prefix(folder)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

pub fn plan_creation(vault: &Path, folder: &str, name: &str, directory: bool) -> Result<PathBuf> {
    let folder = existing_creation_folder(vault, folder);
    note_files::typed_path(Path::new(&folder), name, directory)
}

/// Fall back only for missing paths. Existing unsafe or inaccessible entries
/// stay subject to create-only validation and its visible error.
fn existing_creation_folder(root: &Path, folder: &str) -> String {
    let mut path = Path::new(folder);
    while !path.as_os_str().is_empty()
        && std::fs::symlink_metadata(root.join(path))
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        path = path.parent().unwrap_or(Path::new(""));
    }
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn initial_folder_prefers_explicit_then_source_then_project_then_selection_then_scope() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for folder in ["Explicit", "Source", "Project", "Selected", "Scope"] {
            fs::create_dir(root.join(folder)).unwrap();
        }
        let choose = |explicit, source, project, selected: Option<&str>| {
            initial_folder(
                root,
                explicit,
                source,
                project,
                || selected.map(str::to_owned),
                "Scope",
                None,
            )
        };
        let source = Some("Source/Note.md");
        let project = Some("Project");
        let selected = Some("Selected");
        assert_eq!(
            choose(Some("Explicit"), source, project, selected),
            "Explicit"
        );
        assert_eq!(choose(None, source, project, selected), "Source");
        assert_eq!(choose(None, None, project, selected), "Project");
        assert_eq!(choose(None, None, None, selected), "Selected");
        assert_eq!(choose(None, None, None, None), "Scope");
        assert_eq!(choose(Some(""), source, project, selected), "");
    }

    #[test]
    fn template_destinations_are_redirected_or_refused_without_losing_the_authored_path() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir(root.join("Templates")).unwrap();
        let templates = Catalog::load_with_folder(root, Some("Templates")).unwrap();
        let folder = initial_folder(
            root,
            None,
            Some("Templates/Example.md"),
            None,
            || None,
            "",
            Some(&templates),
        );
        assert_eq!(folder, "");
        assert_eq!(
            picked_folder(root, "Templates/Missing", Some(&templates)),
            None
        );
        assert_eq!(
            missing_note_name("Templates/New.md", &folder),
            "Templates/New.md"
        );
        assert_eq!(
            missing_note_name("Notes/Nested/New.md", "Notes"),
            "Nested/New.md"
        );
        assert_eq!(missing_note_name("Notes/New.md", "Other"), "Notes/New.md");
    }

    #[test]
    fn planning_rechecks_missing_folders_and_normalizes_typed_paths_without_writing() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir_all(root.join("Parent/Removed")).unwrap();
        let folder = picked_folder(root, "Parent/Removed", None).unwrap();
        fs::remove_dir(root.join(&folder)).unwrap();

        let note = plan_creation(root, &folder, "Nested/Новая", false).unwrap();
        assert_eq!(note, Path::new("Parent/Nested/Новая.md"));
        assert_eq!(
            plan_creation(root, "Parent", "Note.MD", false).unwrap(),
            Path::new("Parent/Note.MD")
        );
        assert_eq!(
            plan_creation(root, "Parent", "Note.txt", false).unwrap(),
            Path::new("Parent/Note.txt.md")
        );
        assert_eq!(
            plan_creation(root, "Parent", "Note.txt", true).unwrap(),
            Path::new("Parent/Note.txt")
        );
        assert_eq!(
            plan_creation(root, "Parent", "Nested/Folder", true).unwrap(),
            Path::new("Parent/Nested/Folder")
        );
        assert_eq!(fs::read_dir(root.join("Parent")).unwrap().count(), 0);
    }

    #[test]
    fn planning_rejects_invalid_names_and_preserves_existing_blockers() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for name in [
            "",
            "../Note",
            "/Note",
            "Nested//Note",
            " Name",
            "Name\\Note",
            "Name\n",
        ] {
            for directory in [false, true] {
                assert!(
                    plan_creation(root, "", name, directory).is_err(),
                    "{name:?}"
                );
            }
        }
        assert!(plan_creation(root, "..", "Note", false).is_err());
        fs::write(root.join("Blocker"), "keep").unwrap();
        assert_eq!(
            picked_folder(root, "Blocker", None).as_deref(),
            Some("Blocker")
        );
        assert_eq!(fs::read_to_string(root.join("Blocker")).unwrap(), "keep");
    }

    #[test]
    fn planning_keeps_the_requested_name_on_collision() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::write(root.join("Note.md"), "keep").unwrap();
        fs::create_dir(root.join("Folder")).unwrap();
        assert_eq!(
            plan_creation(root, "", "Note", false).unwrap(),
            Path::new("Note.md")
        );
        assert_eq!(
            plan_creation(root, "", "Folder", true).unwrap(),
            Path::new("Folder")
        );
        assert_eq!(fs::read_to_string(root.join("Note.md")).unwrap(), "keep");
    }
}
