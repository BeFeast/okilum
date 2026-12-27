//! Pure rename/move message, confirmation, and unresolved-link review helpers
//! below the okilum app crate (epic #3241).
use okilum_core::link_rewrite::Preview;
use std::path::{Path, PathBuf};

pub fn display_name(path: &str) -> String {
    let path = Path::new(path);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    name.strip_suffix(".md").unwrap_or(&name).to_owned()
}

pub fn move_message(from: &str, to: &str, links: Option<&Preview>) -> String {
    let mut message = if Path::new(from).parent() == Path::new(to).parent() {
        format!(
            "Renamed to {}",
            if links.is_some_and(|p| p.directory.is_some()) {
                Path::new(to)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            } else {
                display_name(to)
            }
        )
    } else {
        let parent = Path::new(to).parent().unwrap_or(Path::new(""));
        let folder = if parent.as_os_str().is_empty() {
            "Home".into()
        } else {
            parent
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        };
        let notes = links
            .filter(|preview| preview.directory.is_some())
            .map(|preview| {
                preview
                    .editor_paths()
                    .iter()
                    .filter(|path| {
                        Path::new(path).starts_with(from)
                            && Path::new(path)
                                .extension()
                                .is_some_and(|e| e.eq_ignore_ascii_case("md"))
                    })
                    .count()
            })
            .unwrap_or(0);
        if notes > 0 {
            format!(
                "Moved {notes} {}",
                if notes == 1 { "note" } else { "notes" }
            )
        } else {
            format!("Moved to {folder}")
        }
    };
    if let Some(links) = links.filter(|p| !p.changes.is_empty()) {
        message.push_str(&format!(
            " · updated {} {}",
            links.changes.len(),
            if links.changes.len() == 1 {
                "link"
            } else {
                "links"
            }
        ));
    }
    message
}

/// Notes whose links stayed unchanged, listed once each with folder context.
/// Repeated unresolved occurrences in one note collapse into one line.
/// `moved` names notes at their post-move paths, for feedback shown after the
/// move applied; the pre-move review keeps the source paths.
pub fn link_review_names(preview: &Preview, moved: bool) -> Vec<String> {
    let paths: std::collections::BTreeSet<_> = preview
        .skipped
        .iter()
        .map(|s| &s.path)
        .chain(preview.skipped_files.iter().map(|s| &s.path))
        .map(|path| {
            if moved {
                okilum_core::link_rewrite::moved_path(path, &preview.from, &preview.to)
            } else {
                path.clone()
            }
        })
        .collect();
    paths
        .iter()
        .map(|path| {
            Path::new(path)
                .with_extension("")
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" › ")
        })
        .collect()
}

/// Result-toast disclosure, shown only after the move applied.
pub fn move_link_review(preview: &Preview) -> Option<String> {
    let names = link_review_names(preview, true);
    (!names.is_empty()).then(|| {
        format!(
            "Some links could not be updated. Review these notes:\n{}",
            names.join("\n")
        )
    })
}

pub fn undo_message(from: &str, to: &str) -> &'static str {
    if Path::new(from).parent() == Path::new(to).parent() {
        "Rename undone"
    } else {
        "Move undone"
    }
}

pub fn needs_move_confirmation(preview: &Preview) -> bool {
    // Unresolved links are information, not writes to approve (#722): note
    // renames and folder moves apply at once with the journal and Undo. Only a
    // large rewrite of other notes' links keeps its explicit review.
    preview.link.is_some() || (preview.directory.is_none() && preview.affected_paths().len() > 20)
}

pub fn folder_label(path: &str) -> String {
    if path.is_empty() {
        "Vault root".into()
    } else {
        path.replace('/', " › ")
    }
}

pub fn valid_destination(from: &str, folder: &str) -> bool {
    !from.is_empty()
        && !Path::new(folder).starts_with(from)
        && Path::new(from).parent().unwrap_or(Path::new("")) != Path::new(folder)
}

/// The same folder, also under another name.
pub fn same_move_root(a: &Path, b: &Path) -> bool {
    a == b
        || a.canonicalize()
            .ok()
            .zip(b.canonicalize().ok())
            .is_some_and(|(a, b)| a == b)
}

/// `rel` is one of `paths` or is in one of them.
pub fn touches(paths: &[String], rel: &str) -> bool {
    paths.iter().any(|path| {
        rel.strip_prefix(path.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

const UNSAVED_EDITS: &str = " has unsaved edits in ";

/// Why a move, its undo or a restore was refused; `place` is where the note is
/// edited (#4440).
pub fn unsaved_edits(note: &str, place: &str) -> String {
    format!("“{note}”{UNSAVED_EDITS}{place}. Save or discard them first.")
}

/// The refusal names the note, so it is shown as it is.
fn names_unsaved_note(message: &str) -> bool {
    message.contains(UNSAVED_EDITS)
}

/// Where a new name typed for `from` puts it; a note keeps its `.md`.
pub fn rename_destination(from: &str, value: &str, directory: bool) -> PathBuf {
    let mut destination = if value.contains('/') {
        PathBuf::from(value)
    } else {
        Path::new(from)
            .parent()
            .unwrap_or(Path::new(""))
            .join(value)
    };
    let markdown = destination
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"));
    if !directory && !markdown {
        let name = destination
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        destination.set_file_name(format!("{name}.md"));
    }
    destination
}

/// What the person reads when a rename or a move was refused.
pub fn refusal(message: &str, renaming: bool) -> String {
    let either =
        |rename: &'static str, moving: &'static str| if renaming { rename } else { moving };
    if names_unsaved_note(message) {
        return message.to_owned();
    }
    let has = |words: &[&str]| words.iter().any(|word| message.contains(word));
    if let Some(notice) = okilum_shell_kit::reader_diagnostics::cloud_file_operation_notice(message)
    {
        notice
    } else if has(&["exist", "already occupied"]) {
        "This name is already in use."
    } else if has(&["Restore and save"]) {
        "Restore and save the draft first."
    } else if has(&["Open it from Inbox again"]) {
        "The note changed. Open it from Inbox again."
    } else if has(&["stale", "changed"]) {
        either(
            "Files changed. Try renaming again.",
            "Files changed. Try moving again.",
        )
    } else if has(&["unsaved"]) {
        "Save or discard unsaved edits first."
    } else if has(&["inside", "relative", "component"]) {
        either(
            "Choose a name inside this vault.",
            "Choose a destination inside this vault.",
        )
    } else {
        either(
            "Could not rename. Check recovery.",
            "Could not move. Check recovery.",
        )
    }
    .to_owned()
}

pub fn move_error(error: &anyhow::Error) -> gpui::SharedString {
    let text = format!("{error:#}");
    if names_unsaved_note(&text) {
        return text.into();
    }
    if let Some(message) = okilum_shell_kit::reader_diagnostics::cloud_file_operation_notice(&text)
    {
        return message.into();
    }
    if text.contains("exist") || text.contains("occupied") {
        "This folder already contains that name."
    } else if text.contains("read-only") {
        "This vault is read-only."
    } else if text.contains("unsaved") || text.contains("draft") {
        "Save or recover unsaved edits first."
    } else if text.contains("operation") {
        "Finish the current operation first."
    } else {
        "Cannot move this item here. Choose another folder or try again."
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn issue4440_a_refusal_names_the_unsaved_note_whatever_it_is_called() {
        let text = unsaved_edits("exist/changed.md", "the other pane");
        assert_eq!(refusal(&text, true), text);
        assert_eq!(refusal(&text, false), text);
        assert_eq!(move_error(&anyhow::anyhow!(text.clone())), text);
        assert_eq!(
            refusal("b.md changed", true),
            "Files changed. Try renaming again."
        );
    }

    #[test]
    fn issue4440_a_path_touches_what_is_in_it_and_nothing_beside_it() {
        let paths = ["A.md".to_owned(), "F".to_owned()];
        for (rel, hit) in [
            ("A.md", true),
            ("F", true),
            ("F/B.md", true),
            ("A.md2", false),
            ("F2/B.md", false),
            ("", false),
        ] {
            assert_eq!(touches(&paths, rel), hit, "{rel}");
        }
    }

    #[test]
    fn move_feedback_omits_empty_counts_and_keeps_real_updates() {
        assert_eq!(undo_message("Source", "Target/Source"), "Move undone");
        assert_eq!(
            undo_message("Folder/Old.md", "Folder/New.md"),
            "Rename undone"
        );
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("Folder")).unwrap();
        std::fs::write(root.path().join("Start.md"), "Body").unwrap();
        let empty = Preview::prepare(root.path(), "Start.md", "Folder/Next.md").unwrap();
        assert!(!needs_move_confirmation(&empty));
        let rename = Preview::prepare(root.path(), "Start.md", "Next.md").unwrap();
        assert!(!needs_move_confirmation(&rename));
        assert_eq!(
            move_message("Start.md", "Folder/Next.md", Some(&empty)),
            "Moved to Folder"
        );
        assert_eq!(
            move_message("Folder/Start.md", "Next.md", None),
            "Moved to Home"
        );
        assert_eq!(move_message("Start.md", "Next.md", None), "Renamed to Next");
        assert_eq!(
            move_message("Nested/Start.md", "Nested/Next.md", None),
            "Renamed to Next"
        );
        std::fs::write(root.path().join("Ref.md"), "[[Start]]").unwrap();
        let linked = Preview::prepare(root.path(), "Start.md", "Folder/Next.md").unwrap();
        assert!(!needs_move_confirmation(&linked));
        assert_eq!(
            move_message("Start.md", "Folder/Next.md", Some(&linked)),
            "Moved to Folder · updated 1 link"
        );
    }

    #[test]
    fn confirmation_is_reserved_for_large_actual_changes() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("Start.md"), "# Heading").unwrap();
        for index in 0..19 {
            std::fs::write(root.path().join(format!("Ref {index}.md")), "[[Start]]").unwrap();
        }
        let small = Preview::prepare(root.path(), "Start.md", "Next.md").unwrap();
        assert_eq!(small.affected_paths().len(), 20);
        assert!(!needs_move_confirmation(&small));
        std::fs::write(root.path().join("Another.md"), "[[Start]]").unwrap();
        let large = Preview::prepare(root.path(), "Start.md", "Next.md").unwrap();
        assert_eq!(large.affected_paths().len(), 21);
        assert!(needs_move_confirmation(&large));
        for index in 0..19 {
            std::fs::remove_file(root.path().join(format!("Ref {index}.md"))).unwrap();
        }
        std::fs::write(root.path().join("Another.md"), "[[No such note]]").unwrap();
        let unresolved = Preview::prepare(root.path(), "Start.md", "Next.md").unwrap();
        assert!(!unresolved.skipped.is_empty());
        assert!(!needs_move_confirmation(&unresolved));
        assert_eq!(
            move_link_review(&unresolved).unwrap(),
            "Some links could not be updated. Review these notes:\nAnother"
        );
        // Repeated unresolved occurrences are one human note name, not nine rows.
        std::fs::write(root.path().join("Start.md"), "[[Missing]]\n".repeat(9)).unwrap();
        let repeated = Preview::prepare(root.path(), "Start.md", "Next.md").unwrap();
        assert_eq!(
            repeated
                .skipped
                .iter()
                .filter(|s| s.path == "Start.md")
                .count(),
            9
        );
        assert!(!needs_move_confirmation(&repeated));
        let review = move_link_review(&repeated).unwrap();
        // The toast follows the applied rename; the pre-move review names the source.
        assert_eq!(review.lines().filter(|line| *line == "Next").count(), 1);
        assert!(!review.lines().any(|line| line == "Start"), "{review}");
        assert_eq!(
            link_review_names(&repeated, false)
                .iter()
                .filter(|name| *name == "Start")
                .count(),
            1
        );
        assert!(!review.contains("link unchanged"));
    }

    #[test]
    fn folder_move_with_unresolved_index_links_applies_with_one_review_line_per_note() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("Target")).unwrap();
        for index in 0..23 {
            let folder = root.path().join(format!("Folder/Section {index}"));
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(
                folder.join("_index.md"),
                "[[Missing note]]\n[[Missing note]]",
            )
            .unwrap();
        }
        let preview = Preview::prepare(root.path(), "Folder", "Target/Folder").unwrap();
        assert!(preview.directory.is_some());
        assert!(!preview.skipped.is_empty());
        assert!(!needs_move_confirmation(&preview));
        assert_eq!(
            move_message("Folder", "Target/Folder", Some(&preview)),
            "Moved 23 notes"
        );
        let review = move_link_review(&preview).unwrap();
        assert!(!review.contains("link unchanged"));
        let lines: Vec<_> = review.lines().skip(1).collect();
        assert_eq!(lines.len(), 23, "{review}");
        assert!(
            lines.contains(&"Target › Folder › Section 0 › _index"),
            "toast names notes where they are now: {review}"
        );
        assert!(
            !lines.iter().any(|line| line.starts_with("Folder ›")),
            "{review}"
        );
        let source = link_review_names(&preview, false);
        assert!(source.contains(&"Folder › Section 0 › _index".to_owned()));
        let unique: std::collections::BTreeSet<_> = lines.iter().collect();
        assert_eq!(unique.len(), lines.len());
    }

    #[test]
    fn destinations_exclude_self_descendants_and_current_parent() {
        assert!(!valid_destination("Source", "Source"));
        assert!(!valid_destination("Source", "Source/Child"));
        assert!(!valid_destination("Source/Note.md", "Source"));
        assert!(!valid_destination("Note.md", ""));
        assert!(valid_destination("Source", "Source archive"));
        assert!(valid_destination("Source/Note.md", ""));
    }
}
