//! Recent gallery rows and frozen MRU switcher state.

use crate::{
    draft_title,
    quick_open::NavEntry,
    reader_recent_order::{merge, outside_row, with_history_times, RECENT_GALLERY_LIMIT},
    vault_name,
};
use okilum_core::vault::{Note, Vault};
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

#[derive(Default, PartialEq)]
pub struct ExternalEntries {
    entries: Vec<NavEntry>,
    current_times: HashMap<String, u64>,
}

impl ExternalEntries {
    pub fn new(root: &Path, entries: Vec<NavEntry>, current_times: HashMap<String, u64>) -> Self {
        // Drafts first, then newest first; the gallery caps after its own merge.
        Self {
            entries: merge(root, entries, usize::MAX),
            current_times,
        }
    }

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

pub fn is_recent_document(path: &str, built_in: bool) -> bool {
    !built_in
        && path.to_ascii_lowercase().ends_with(".md")
        && !okilum_core::excalidraw::is_drawing(path)
}

pub fn recent_draft_title(default: &str, edited: Option<&str>, canonical: Option<&str>) -> String {
    edited
        .or(canonical)
        .and_then(draft_title::label)
        .unwrap_or_else(|| default.to_owned())
}

#[cfg(test)]
mod tests;
