//! Recent document state and the persisted sources used by the Recent gallery.

use crate::reader_untitled;
use okilum_core::vault::{Note, Vault};
use okilum_shell_kit::{
    quick_open::NavEntry,
    reader_history,
    reader_recent_order::{
        draft_row, merge, note_title, outside_history_rows, outside_row, with_history_times,
        RECENT_GALLERY_LIMIT,
    },
    vault_name,
};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
};

const MRU_LIMIT: usize = 100;

#[derive(Clone)]
pub struct RecentDocument {
    pub root: PathBuf,
    pub path: String,
    pub title: String,
    pub draft_name: Option<String>,
    pub single_file: bool,
}

impl RecentDocument {
    pub fn same_file(&self, other: &Self) -> bool {
        self.matches(&other.root, &other.path)
    }

    fn matches(&self, root: &Path, path: &str) -> bool {
        self.root == root && self.path == path
    }

    fn location(&self, active_root: &Path) -> String {
        let folder = Path::new(&self.path).parent().unwrap_or(Path::new(""));
        if self.single_file || self.root != active_root {
            return self.root.join(folder).display().to_string();
        }
        if folder.as_os_str().is_empty() {
            return vault_name::folder_name(&self.root);
        }
        folder.display().to_string()
    }
}

#[derive(Default)]
pub struct SwitcherState {
    history: Vec<RecentDocument>,
    candidates: Vec<RecentDocument>,
    selected: usize,
}

impl SwitcherState {
    pub fn remember(&mut self, document: RecentDocument) {
        self.history.retain(|entry| !entry.same_file(&document));
        self.history.insert(0, document);
        self.history.truncate(MRU_LIMIT);
    }

    pub fn has_history(&self, root: &Path) -> bool {
        self.history.iter().any(|entry| entry.root == root)
    }

    pub fn clear_history(&mut self, root: &Path) -> Vec<RecentDocument> {
        let (removed, kept) = std::mem::take(&mut self.history)
            .into_iter()
            .partition(|entry| entry.root == root);
        self.history = kept;
        removed
    }

    pub fn restore_history(&mut self, mut cleared: Vec<RecentDocument>) {
        cleared.retain(|entry| !self.history.iter().any(|newer| newer.same_file(entry)));
        self.history.extend(cleared);
        self.history.truncate(MRU_LIMIT);
    }

    pub fn remap(&mut self, root: &Path, mut target: impl FnMut(&str) -> Option<String>) {
        for entry in self.history.iter_mut().filter(|entry| entry.root == root) {
            if let Some(target) = target(&entry.path) {
                entry.path = target;
                entry.title = Vault::title_of(&entry.path);
            }
        }
    }

    pub fn refresh_existing(&mut self, document: RecentDocument) {
        if let Some(entry) = self
            .history
            .iter_mut()
            .find(|entry| entry.same_file(&document))
        {
            *entry = document;
        }
    }

    pub fn candidates_for(
        &self,
        root: &Path,
        single_file: bool,
        split: bool,
        inventory: Option<&[Note]>,
        draft_switchable: impl Fn(&Path) -> bool,
    ) -> Vec<RecentDocument> {
        self.history
            .iter()
            .filter(|entry| {
                if split && (entry.root != root || entry.single_file != single_file) {
                    return false;
                }
                if entry.draft_name.is_some() {
                    return draft_switchable(&entry.root);
                }
                entry.root != root
                    || entry.single_file
                    || inventory
                        .is_none_or(|notes| notes.iter().any(|note| note.path == entry.path))
            })
            .cloned()
            .collect()
    }

    pub fn begin(
        &mut self,
        candidates: Vec<RecentDocument>,
        current: Option<(&Path, &str)>,
        delta: isize,
    ) -> bool {
        if candidates.is_empty()
            || (candidates.len() == 1
                && current.is_some_and(|(root, path)| candidates[0].matches(root, path)))
        {
            return false;
        }
        self.candidates = candidates;
        self.selected = current
            .and_then(|(root, path)| {
                self.candidates
                    .iter()
                    .position(|entry| entry.matches(root, path))
            })
            .unwrap_or(if delta > 0 {
                self.candidates.len() - 1
            } else {
                0
            });
        true
    }

    pub fn candidates(&self) -> &[RecentDocument] {
        &self.candidates
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn step(&mut self, delta: isize) -> Option<usize> {
        if self.candidates.is_empty() {
            return None;
        }
        self.selected =
            (self.selected as isize + delta).rem_euclid(self.candidates.len() as isize) as usize;
        Some(self.selected)
    }

    pub fn take(&mut self) -> Option<RecentDocument> {
        let result = self.candidates.get(self.selected).cloned();
        self.cancel();
        result
    }

    pub fn cancel(&mut self) {
        self.candidates.clear();
    }

    pub fn location(&self, entry: &RecentDocument, active_root: &Path) -> Option<String> {
        if let Some(draft_name) = &entry.draft_name {
            self.candidates
                .iter()
                .any(|other| !entry.same_file(other) && entry.title == other.title)
                .then(|| draft_name.clone())
        } else {
            Some(entry.location(active_root))
        }
    }
}

pub fn same_inventory<T>(left: Option<&Arc<T>>, right: Option<&Arc<T>>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => Arc::ptr_eq(left, right),
        (None, None) => true,
        _ => false,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepted_inventory_identity_includes_same_path_source_updates() {
        let first = Arc::new(vec!["a.md"]);
        let retained = first.clone();
        let accepted = Arc::new(vec!["a.md"]);
        assert!(same_inventory(Some(&first), Some(&retained)));
        assert!(!same_inventory(Some(&first), Some(&accepted)));
        assert!(!same_inventory(Some(&first), None));
        assert!(same_inventory::<Vec<&str>>(None, None));
    }
}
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
    entries: Vec<NavEntry>,
    current_times: HashMap<String, u64>,
    pub archived: Vec<reader_untitled::Listed>,
}

impl External {
    pub fn discard(&mut self, file: &Path) {
        self.entries.retain(|entry| Path::new(&entry.path) != file);
    }

    /// Unsaved drafts first, then files from the selected history scope.
    pub fn gallery_entries(
        &self,
        root: &Path,
        current_rel: &str,
        single_file: bool,
        vault_only: bool,
        vault_rows: impl FnOnce() -> Vec<NavEntry>,
    ) -> Vec<NavEntry> {
        let mut entries: Vec<_> = self
            .entries
            .iter()
            .filter(|entry| !vault_only || entry.unsaved)
            .cloned()
            .collect();
        if single_file {
            // The file on screen leads even before history records it; a
            // draft on screen is already listed with the drafts.
            let current = root.join(current_rel);
            let current = current.to_string_lossy().into_owned();
            if !current_rel.is_empty() && !entries.iter().any(|entry| entry.path == current) {
                let position = entries.iter().take_while(|entry| entry.unsaved).count();
                let now = Some(u64::MAX); // Reads "now" and stays equal across refreshes.
                entries.insert(
                    position,
                    outside_row(&current, now, false, None, None, None),
                );
            }
            entries.truncate(RECENT_GALLERY_LIMIT);
            return entries;
        }
        // Newest first across vaults, capped only after the merge; the current
        // vault leads equal times (#3752).
        let vault = with_history_times(vault_rows(), &self.current_times);
        merge(root, vault.chain(entries), RECENT_GALLERY_LIMIT)
    }
}

pub fn vault_entries(
    rows: impl IntoIterator<Item = NavEntry>,
    inventory: &[Note],
    moved_uncertain: &BTreeSet<String>,
    vault_only: bool,
) -> Vec<NavEntry> {
    rows.into_iter()
        .filter(|entry| {
            let absolute = Path::new(&entry.path).is_absolute();
            !entry.folder
                && !(vault_only && absolute)
                && (moved_uncertain.contains(&entry.path)
                    || absolute
                    || inventory.iter().any(|file| file.path == entry.path))
        })
        .collect()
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
    // Drafts first, then newest first; the gallery caps after its own merge.
    let entries = merge(current_vault_root, entries, usize::MAX);
    let archived = reader_untitled::archive::list_archived(session);
    External {
        entries,
        current_times: outside.current_times,
        archived,
    }
}

pub fn is_recent_document(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(".md") && !okilum_core::excalidraw::is_drawing(path)
}
