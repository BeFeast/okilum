//! The quick viewer's shallow folder listing as a vault, and the entries that
//! report what could not be read (epic #3241).
use okilum_core::vault::Vault;
use std::path::Path;

pub fn quick_vault(root: &Path, mut entries: Vec<okilum_core::vault::VaultEntry>) -> Vault {
    use okilum_core::vault::EntryKind;
    entries.retain(|entry| !okilum_core::vault::service_path(Path::new(&entry.path)));
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    let mut vault = Vault::from_note_paths(
        entries
            .iter()
            .filter(|e| e.kind == EntryKind::Markdown)
            .map(|e| e.path.clone()),
    );
    vault.root = root.to_owned();
    vault.entries = entries;
    // Complete within the explicitly browsed folders, never a vault-wide graph.
    vault.inventory_complete = true;
    vault.inventory_scanned = true;
    vault.single_file = true;
    vault
}

pub fn preparation_warning(
    path: &Path,
    operation: &'static str,
    error: &anyhow::Error,
) -> okilum_core::vault::UnreadableEntry {
    okilum_core::vault::UnreadableEntry {
        path: path.to_path_buf(),
        operation,
        error: okilum_core::vault::display_error(&format!("{error:#}")),
    }
}
