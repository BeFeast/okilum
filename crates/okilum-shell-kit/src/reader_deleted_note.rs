//! State and decisions for an open note deleted outside Okilum (#1986).

use std::path::{Path, PathBuf};

/// What is on disk at the note's own place now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disk {
    /// Nothing: the contents are only in this window.
    Missing,
    /// A file is back, with other contents than the window shows.
    Different,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryAction {
    Restore,
    Reload,
}

impl RecoveryAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Restore => "Restore",
            Self::Reload => "Reload from disk",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Notice {
    pub message: String,
    pub recovery: RecoveryAction,
}

pub const SAVE_AS_LABEL: &str = "Save As…";

impl Disk {
    pub fn recovery_action(self) -> RecoveryAction {
        match self {
            Self::Missing => RecoveryAction::Restore,
            Self::Different => RecoveryAction::Reload,
        }
    }

    pub fn notice(self, title: &str) -> Notice {
        let message = match self {
            Self::Missing => format!(
                "«{title}» was deleted from disk. Its contents are only in Okilum for now."
            ),
            Self::Different => format!(
                "«{title}» is back on disk with different contents. This window still shows the earlier version."
            ),
        };
        Notice {
            message,
            recovery: self.recovery_action(),
        }
    }

    pub fn leave_message(self, title: &str) -> String {
        match self {
            Self::Missing => format!(
                "«{title}» was deleted from disk. Its contents are only in Okilum now and will be lost if you leave without saving."
            ),
            Self::Different => format!(
                "«{title}» came back on disk with different contents. The version on screen is only in Okilum now and will be lost if you leave without saving."
            ),
        }
    }
}

pub struct DeletedNote {
    root: PathBuf,
    rel: String,
    /// The source shown when the file went away, used when no editor is open.
    contents: String,
    pub disk: Disk,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Observation {
    Unchanged,
    Held,
    Returned,
}

impl DeletedNote {
    pub fn is_current(&self, root: &Path, rel: &str, has_preview: bool) -> bool {
        self.root == root && self.rel == rel && !has_preview
    }

    pub fn notice_key(&self) -> (String, Disk) {
        (self.rel.clone(), self.disk)
    }

    pub fn contents<'a>(&'a self, editor: Option<&'a str>) -> &'a str {
        editor.unwrap_or(&self.contents)
    }

    pub fn leaving_for(&self, target: Option<&str>) -> bool {
        target != Some(self.rel.as_str())
    }

    /// Reconcile a checked disk observation. Only an exact match releases
    /// the retained copy. The editor buffer takes precedence over the snapshot.
    pub fn observe(
        state: &mut Option<Self>,
        root: &Path,
        rel: &str,
        on_disk: Option<&str>,
        editor: Option<&str>,
        reader_source: &str,
    ) -> Observation {
        match (on_disk, state.as_mut()) {
            (None, Some(note)) => note.disk = Disk::Missing,
            (None, None) => {
                *state = Some(Self {
                    root: root.to_owned(),
                    rel: rel.to_owned(),
                    contents: editor.unwrap_or(reader_source).to_owned(),
                    disk: Disk::Missing,
                });
            }
            (Some(text), Some(note)) if text == note.contents(editor) => {
                *state = None;
                return Observation::Returned;
            }
            (Some(_), Some(note)) => note.disk = Disk::Different,
            (Some(_), None) => return Observation::Unchanged,
        }
        Observation::Held
    }
}

/// A close answer or continuation only applies to the document it came from.
pub struct NavigationGuard {
    pub root: PathBuf,
    pub rel: String,
    generation: u64,
}

impl NavigationGuard {
    pub fn new(root: &Path, rel: &str, generation: u64) -> Self {
        Self {
            root: root.to_owned(),
            rel: rel.to_owned(),
            generation,
        }
    }

    pub fn matches(&self, root: &Path, rel: &str, generation: u64) -> bool {
        self.root == root && self.rel == rel && self.generation == generation
    }

    pub fn resolve_leave(
        &self,
        root: &Path,
        rel: &str,
        generation: u64,
        answer: Leave,
        has_deleted_note: bool,
    ) -> Option<Leave> {
        self.matches(root, rel, generation)
            .then_some(match (answer, has_deleted_note) {
                (Leave::SaveAs, false) => Leave::Cancel,
                _ => answer,
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leave {
    SaveAs,
    DontSave,
    Cancel,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_note_is_held_until_the_same_reader_source_returns() {
        let root = Path::new("vault");
        let rel = "note.md";
        let mut state = None;
        let mut observe =
            |on_disk| DeletedNote::observe(&mut state, root, rel, on_disk, None, "original");

        assert_eq!(observe(Some("original")), Observation::Unchanged);
        assert_eq!(observe(None), Observation::Held);
        assert_eq!(observe(Some("other")), Observation::Held);
        assert_eq!(observe(None), Observation::Held);
        assert_eq!(observe(Some("original")), Observation::Returned);
        assert!(state.is_none());
    }

    #[test]
    fn returned_file_is_compared_to_the_live_editor_buffer() {
        let root = Path::new("vault");
        let rel = "note.md";
        let mut state = None;
        DeletedNote::observe(&mut state, root, rel, None, Some("draft"), "original");
        assert_eq!(state.as_ref().unwrap().contents(None), "draft");

        assert_eq!(
            DeletedNote::observe(&mut state, root, rel, Some("draft"), Some("new edit"), ""),
            Observation::Held
        );
        let held = state.as_ref().unwrap();
        assert_eq!(held.disk, Disk::Different);
        assert_eq!(held.contents(Some("new edit")), "new edit");

        assert_eq!(
            DeletedNote::observe(
                &mut state,
                root,
                rel,
                Some("new edit"),
                Some("new edit"),
                ""
            ),
            Observation::Returned
        );
        assert!(state.is_none());
    }

    #[test]
    fn retained_note_only_guards_its_own_document_when_leaving() {
        let root = Path::new("vault");
        let rel = "note.md";
        let mut state = None;
        DeletedNote::observe(&mut state, root, rel, None, None, "source");
        let note = state.unwrap();

        assert!(note.is_current(root, rel, false));
        assert!(!note.is_current(root, rel, true));
        assert!(!note.is_current(root, "other.md", false));
        assert!(!note.is_current(Path::new("other-vault"), rel, false));
        assert!(!note.leaving_for(Some(rel)));
        assert!(note.leaving_for(Some("other.md")));
        assert!(note.leaving_for(None));
    }

    #[test]
    fn close_answer_is_bound_to_vault_note_and_generation() {
        let root = Path::new("vault");
        let guard = NavigationGuard::new(root, "note.md", 3);
        assert!(guard.matches(root, "note.md", 3));
        assert!(!guard.matches(root, "note.md", 4));
        assert!(!guard.matches(root, "other.md", 3));
        assert!(!guard.matches(Path::new("other-vault"), "note.md", 3));

        assert_eq!(
            guard.resolve_leave(root, "note.md", 4, Leave::DontSave, true),
            None
        );
        assert_eq!(
            guard.resolve_leave(root, "note.md", 3, Leave::SaveAs, true),
            Some(Leave::SaveAs)
        );
        assert_eq!(
            guard.resolve_leave(root, "note.md", 3, Leave::SaveAs, false),
            Some(Leave::Cancel)
        );
        assert_eq!(
            guard.resolve_leave(root, "note.md", 3, Leave::DontSave, false),
            Some(Leave::DontSave)
        );
        assert_eq!(
            guard.resolve_leave(root, "note.md", 3, Leave::Cancel, true),
            Some(Leave::Cancel)
        );
    }

    #[test]
    fn notice_and_leave_prompt_describe_the_disk_state() {
        let missing = Disk::Missing.notice("Example");
        assert!(missing.message.contains("«Example» was deleted from disk"));
        assert_eq!(missing.recovery, RecoveryAction::Restore);
        assert_eq!(missing.recovery.label(), "Restore");

        let different = Disk::Different.notice("Example");
        assert!(different
            .message
            .contains("This window still shows the earlier version."));
        assert_eq!(different.recovery, RecoveryAction::Reload);
        assert_eq!(different.recovery.label(), "Reload from disk");

        assert!(Disk::Missing
            .leave_message("Example")
            .contains("Its contents"));
        assert!(Disk::Different
            .leave_message("Example")
            .contains("The version on screen"));
    }
}
