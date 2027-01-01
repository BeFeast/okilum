//! Reads the persisted sources used by the Recent gallery.

use crate::reader_untitled;
use okilum_shell_kit::{
    reader_history,
    reader_recent::ExternalEntries,
    reader_recent_order::{draft_row, note_title, outside_history_rows},
    vault_name,
};
use std::path::{Path, PathBuf};

fn external_vault_location(root: &Path, relative: &str) -> String {
    let vault = okilum_core::vault_descriptor::read(root)
        .and_then(|value| {
            value
                .get("name")
                .and_then(serde_json::Value::as_str)
                .and_then(vault_name::clean)
        })
        .unwrap_or_else(|| vault_name::folder_name(root));
    match relative.rsplit_once('/') {
        Some((parent, _)) if !parent.is_empty() => format!("{vault} · {parent}"),
        _ => vault,
    }
}

#[derive(Default, PartialEq)]
pub struct External {
    pub files: ExternalEntries,
    pub archived: Vec<reader_untitled::Listed>,
}

/// Reads existing draft and history files. Run on a background worker.
pub fn load_external(
    session: &Path,
    single_file: bool,
    current_vault_root: &Path,
    current: Option<PathBuf>,
) -> External {
    let drafts = reader_untitled::list(session).into_iter();
    let mut entries: Vec<_> = drafts
        .map(|draft| draft_row(&draft.file.to_string_lossy(), draft.modified, draft.label))
        .collect();
    // Keep the current draft accessible even when the bounded listing omits it.
    if let Some((root, file)) = current.and_then(|root| {
        let folder = reader_untitled::draft_folder(session, &root)?;
        Some((root, reader_untitled::document(&folder)?))
    }) {
        let path = file.to_string_lossy().into_owned();
        if !entries.iter().any(|entry| entry.path == path) {
            // u64::MAX reads "now"; see the single-file row above.
            let label = reader_untitled::default_label(&root);
            entries.insert(0, draft_row(&path, u64::MAX, label));
        }
    }
    let mut opened = reader_history::ReadingHistory::recent_documents(session).unwrap_or_default();
    if single_file {
        let files = reader_history::ReadingHistory::quick_files(session).unwrap_or_default();
        let files = files.into_iter().filter(|(file, _)| file.is_file());
        opened.extend(files.filter_map(|(file, at)| {
            Some(reader_history::RecentDocument {
                root: file.parent()?.to_owned(),
                path: file.file_name()?.to_string_lossy().into_owned(),
                at,
                single_file: true,
            })
        }));
    }
    // Records of one file collapse onto their owning vault before any
    // title is read (#3752); drafts are listed above, saved or not.
    let draft = |file: &Path| {
        reader_untitled::draft_folder(session, file.parent().unwrap_or(file)).is_some()
    };
    let current = (!single_file).then_some(current_vault_root);
    let location = external_vault_location;
    let outside = outside_history_rows(opened, current, draft, note_title, location);
    entries.extend(outside.rows);
    let archived = reader_untitled::archive::list_archived(session);
    External {
        files: ExternalEntries::new(current_vault_root, entries, outside.current_times),
        archived,
    }
}
