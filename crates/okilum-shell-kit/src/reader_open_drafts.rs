//! The Open / Drafts working set and its sidebar rows. The caller supplies
//! editor identities, live entries from the current session, and pane state.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use okilum_core::source_projection::revision::Text;

use crate::{draft_storage::Listed, draft_title};

pub struct OpenDraftsState<Editor> {
    scratch: Vec<Listed>,
    live_scratch: Option<LiveScratch<Editor>>,
    vault: Vec<VaultNote>,
    minute: u64,
}

impl<Editor> Default for OpenDraftsState<Editor> {
    fn default() -> Self {
        Self {
            scratch: Vec::new(),
            live_scratch: None,
            vault: Vec::new(),
            minute: 0,
        }
    }
}

pub struct LiveScratch<Editor> {
    pub editor: Editor,
    pub file: PathBuf,
    pub label: Option<String>,
    pub modified: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct VaultNote {
    path: String,
    label: String,
    modified: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Scratch(PathBuf),
    Note(String),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Row {
    pub item: Item,
    pub label: String,
    pub suffix: Option<String>,
    pub modified: u64,
    pub dirty: bool,
}

impl<Editor> OpenDraftsState<Editor> {
    /// Replace the session scan and report whether its contents changed.
    pub fn replace_scratch(&mut self, drafts: Vec<Listed>) -> bool {
        if self.scratch == drafts {
            return false;
        }
        self.scratch = drafts;
        true
    }

    pub fn discard_scratch(&mut self, file: &Path) {
        self.scratch.retain(|entry| entry.file != file);
    }

    pub fn has_scratch(&self) -> bool {
        !self.scratch.is_empty()
    }

    pub fn live_scratch(&self) -> Option<&LiveScratch<Editor>> {
        self.live_scratch.as_ref()
    }

    /// Always keep the exact timestamp. The row needs refreshing only when
    /// its visible fields or the editor supplying it change.
    pub fn record_scratch_edit(&mut self, edit: LiveScratch<Editor>) -> bool
    where
        Editor: PartialEq,
    {
        let changed = self.live_scratch.as_ref().is_none_or(|previous| {
            previous.editor != edit.editor
                || previous.file != edit.file
                || previous.label != edit.label
                || previous.modified / 60 != edit.modified / 60
        });
        self.live_scratch = Some(edit);
        changed
    }

    pub fn has_vault_notes(&self) -> bool {
        !self.vault.is_empty()
    }

    pub fn clear_vault_notes(&mut self) {
        self.vault.clear();
    }

    pub fn remap_vault_notes(&mut self, remap: impl Fn(&mut String)) {
        for note in &mut self.vault {
            remap(&mut note.path);
        }
        let mut paths = HashSet::new();
        self.vault.retain(|note| paths.insert(note.path.clone()));
    }

    pub fn take_vault_notes(
        &mut self,
        mut remove: impl FnMut(&str) -> bool,
    ) -> Vec<(usize, VaultNote)> {
        let mut taken = Vec::new();
        let mut kept = Vec::with_capacity(self.vault.len());
        for (index, note) in self.vault.drain(..).enumerate() {
            if remove(&note.path) {
                taken.push((index, note));
            } else {
                kept.push(note);
            }
        }
        self.vault = kept;
        taken
    }

    pub fn restore_vault_notes(&mut self, notes: Vec<(usize, VaultNote)>) {
        for (index, note) in notes {
            if !self.vault.iter().any(|current| current.path == note.path) {
                let at = index.min(self.vault.len());
                self.vault.insert(at, note);
            }
        }
    }

    pub fn dismiss_vault_note(&mut self, path: &str) {
        self.vault.retain(|note| note.path != path);
    }

    /// Dirty notes enter the working set. Clean revisions update only notes
    /// that already have an entry.
    pub fn should_record_vault_edit(&self, path: &str, dirty: bool) -> bool {
        dirty || self.vault.iter().any(|note| note.path == path)
    }

    /// Update an eligible note and move it to the front. The return value
    /// indicates whether the sidebar row needs refreshing.
    pub fn record_vault_edit(&mut self, path: &str, label: String, modified: u64) -> bool {
        if let Some(first) = self.vault.first_mut().filter(|note| note.path == path) {
            let changed = first.label != label || first.modified / 60 != modified / 60;
            first.label = label;
            first.modified = modified;
            return changed;
        }
        self.dismiss_vault_note(path);
        self.vault.insert(
            0,
            VaultNote {
                path: path.to_owned(),
                label,
                modified,
            },
        );
        true
    }

    pub fn minute(&self) -> u64 {
        self.minute
    }

    pub fn update_clock(&mut self, now: u64) -> bool {
        let minute = now / 60;
        std::mem::replace(&mut self.minute, minute) != minute
    }

    /// Live entries override scan metadata in input order, with the last live
    /// entry for a file winning. Vault notes precede scratch drafts.
    pub fn rows<'a>(
        &self,
        live: impl IntoIterator<Item = &'a LiveScratch<Editor>>,
        mut pending_discard: impl FnMut(&Path) -> bool,
        mut vault_note_dirty: impl FnMut(&str) -> bool,
    ) -> Vec<Row>
    where
        Editor: 'a,
    {
        let mut rows: Vec<_> = self
            .vault
            .iter()
            .map(|note| Row {
                item: Item::Note(note.path.clone()),
                label: note.label.clone(),
                suffix: None,
                modified: note.modified,
                dirty: vault_note_dirty(&note.path),
            })
            .collect();
        let live: HashMap<_, _> = live
            .into_iter()
            .map(|draft| (draft.file.as_path(), draft))
            .collect();
        rows.extend(
            self.scratch
                .iter()
                .filter(|draft| !pending_discard(&draft.file))
                .map(|draft| {
                    let (label, modified) = live.get(draft.file.as_path()).map_or(
                        (&draft.label, draft.modified),
                        |live| {
                            (
                                live.label.as_ref().unwrap_or(&draft.default_label),
                                live.modified,
                            )
                        },
                    );
                    Row {
                        item: Item::Scratch(draft.file.clone()),
                        label: label.clone(),
                        suffix: None,
                        modified,
                        dirty: true,
                    }
                }),
        );
        // Keep labels distinct even if two buffers start with the same line.
        let mut used = HashSet::new();
        for row in &mut rows {
            if !used.insert(row.label.clone()) {
                for number in 2.. {
                    if used.insert(format!("{} ({number})", row.label)) {
                        row.suffix = Some(format!("({number})"));
                        break;
                    }
                }
            }
        }
        rows
    }
}

pub fn edit_label(text: &Text) -> Option<String> {
    let mut at = 0;
    loop {
        let line = text.rope().chars_at(at).take_while(|&c| c != '\n');
        if let Some(label) = draft_title::label_from_line(line) {
            return Some(label);
        }
        let end = text.line_bounds(at).end;
        if end == text.len() {
            return None;
        }
        at = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(file: &str, label: &str) -> Listed {
        Listed {
            file: file.into(),
            label: label.into(),
            default_label: "Untitled".into(),
            modified: 60,
        }
    }

    fn paths(state: &OpenDraftsState<()>) -> Vec<&str> {
        state.vault.iter().map(|note| note.path.as_str()).collect()
    }

    #[test]
    fn vault_edits_promote_notes_and_refresh_on_label_or_minute_change() {
        let mut state = OpenDraftsState::<()>::default();
        assert!(!state.should_record_vault_edit("a.md", false));
        assert!(state.should_record_vault_edit("a.md", true));
        assert!(state.record_vault_edit("a.md", "A".into(), 60));
        assert!(state.should_record_vault_edit("a.md", false));
        assert!(!state.record_vault_edit("a.md", "A".into(), 62));
        assert_eq!(state.vault[0].modified, 62);
        assert!(state.record_vault_edit("a.md", "Renamed A".into(), 63));
        assert!(state.record_vault_edit("a.md", "Renamed A".into(), 120));
        assert!(state.record_vault_edit("b.md", "B".into(), 121));
        assert_eq!(paths(&state), ["b.md", "a.md"]);
        assert!(state.record_vault_edit("a.md", "Renamed A".into(), 122));
        assert_eq!(paths(&state), ["a.md", "b.md"]);
        state.dismiss_vault_note("a.md");
        assert!(!state.should_record_vault_edit("a.md", false));
        assert_eq!(paths(&state), ["b.md"]);
        state.clear_vault_notes();
        assert!(!state.has_vault_notes());
    }

    #[test]
    fn remapping_keeps_the_first_note_when_paths_collide() {
        let mut state = OpenDraftsState::<()>::default();
        state.record_vault_edit("old.md", "Old".into(), 1);
        state.record_vault_edit("new.md", "New".into(), 2);
        state.remap_vault_notes(|path| {
            if path == "old.md" {
                *path = "new.md".into();
            }
        });
        assert_eq!(paths(&state), ["new.md"]);
        assert_eq!(state.vault[0].label, "New");
        assert_eq!(state.vault[0].modified, 2);
    }

    #[test]
    fn restoring_trashed_notes_uses_original_positions_and_keeps_reopened_notes() {
        let mut state = OpenDraftsState::<()>::default();
        for path in ["d.md", "c.md", "b.md", "a.md"] {
            state.record_vault_edit(path, path.into(), 60);
        }
        let taken = state.take_vault_notes(|path| matches!(path, "b.md" | "d.md"));
        assert_eq!(paths(&state), ["a.md", "c.md"]);
        assert_eq!(
            taken.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
            [1, 3]
        );
        state.restore_vault_notes(taken);
        assert_eq!(paths(&state), ["a.md", "b.md", "c.md", "d.md"]);

        let taken = state.take_vault_notes(|path| matches!(path, "b.md" | "d.md"));
        state.clear_vault_notes();
        state.record_vault_edit("b.md", "Reopened".into(), 120);
        state.restore_vault_notes(taken);
        assert_eq!(paths(&state), ["b.md", "d.md"]);
        assert_eq!(state.vault[0].label, "Reopened");
    }

    #[test]
    fn scratch_scan_discard_and_clock_report_changes() {
        let mut state = OpenDraftsState::<()>::default();
        let draft = listed("draft.md", "Saved title");
        assert!(!state.has_scratch());
        assert!(state.replace_scratch(vec![draft.clone()]));
        assert!(state.has_scratch());
        assert!(!state.replace_scratch(vec![draft]));
        state.discard_scratch(Path::new("different.md"));
        assert!(state.has_scratch());
        state.discard_scratch(Path::new("draft.md"));
        assert!(!state.has_scratch());

        assert!(!state.update_clock(59));
        assert!(state.update_clock(60));
        assert_eq!(state.minute(), 1);
        assert!(!state.update_clock(119));
        assert!(state.update_clock(120));
    }

    #[test]
    fn live_scratch_edits_keep_exact_time_and_compare_visible_changes() {
        let mut state = OpenDraftsState::default();
        let edit = |editor, file: &str, label: &str, modified| LiveScratch {
            editor,
            file: file.into(),
            label: Some(label.into()),
            modified,
        };
        assert!(state.record_scratch_edit(edit(1, "draft.md", "Title", 60)));
        assert!(!state.record_scratch_edit(edit(1, "draft.md", "Title", 61)));
        assert_eq!(state.live_scratch().unwrap().modified, 61);
        assert!(state.record_scratch_edit(edit(2, "draft.md", "Title", 61)));
        assert!(state.record_scratch_edit(edit(2, "other.md", "Title", 61)));
        assert!(state.record_scratch_edit(edit(2, "other.md", "New title", 61)));
        assert!(state.record_scratch_edit(edit(2, "other.md", "New title", 120)));
    }

    #[test]
    fn rows_overlay_live_titles_hide_pending_discards_and_disambiguate_labels() {
        let mut state = OpenDraftsState::default();
        state.record_vault_edit("reserved.md", "Untitled (2)".into(), 60);
        state.record_vault_edit("note.md", "Untitled".into(), 60);
        state.replace_scratch(vec![
            listed("draft.md", "On disk"),
            listed("hidden.md", "Pending discard"),
            listed("closed.md", "Closed draft"),
            listed("edited.md", "Older title"),
        ]);
        let draft = |file: &str, label: Option<&str>, modified| LiveScratch {
            editor: (),
            file: file.into(),
            label: label.map(str::to_owned),
            modified,
        };
        let live = [
            draft("draft.md", Some("Other window"), 120),
            draft("draft.md", None, 180),
            draft("edited.md", Some("Typed title"), 240),
        ];
        let rows = state.rows(
            &live,
            |file| file == Path::new("hidden.md"),
            |path| path == "note.md",
        );
        let summary: Vec<_> = rows
            .into_iter()
            .map(|row| (row.item, row.label, row.suffix, row.modified, row.dirty))
            .collect();
        assert_eq!(
            summary,
            [
                (
                    Item::Note("note.md".into()),
                    "Untitled".into(),
                    None,
                    60,
                    true
                ),
                (
                    Item::Note("reserved.md".into()),
                    "Untitled (2)".into(),
                    None,
                    60,
                    false
                ),
                (
                    Item::Scratch("draft.md".into()),
                    "Untitled".into(),
                    Some("(3)".into()),
                    180,
                    true
                ),
                (
                    Item::Scratch("closed.md".into()),
                    "Closed draft".into(),
                    None,
                    60,
                    true
                ),
                (
                    Item::Scratch("edited.md".into()),
                    "Typed title".into(),
                    None,
                    240,
                    true
                ),
            ]
        );
    }

    #[test]
    fn edit_label_uses_the_first_meaningful_rope_line() {
        assert_eq!(
            edit_label(&Text::from("# \n---\n## Café\nLater")).as_deref(),
            Some("Café")
        );
        assert_eq!(edit_label(&Text::from("# \n---\n")), None);
    }
}
