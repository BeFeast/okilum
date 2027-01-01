//! Vault-scoped session history for native Trash receipts.
use crate::{reader_trash_fs::Trashed, reader_trash_messages::same_vault};
use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
};

pub const OPERATION_PENDING: &str = "Another file operation is still running. Please wait";

#[derive(Debug, PartialEq, Eq)]
pub enum UndoBlocked {
    Unavailable(&'static str),
    ForeignVault,
}

pub struct UndoHistory<T> {
    items: Vec<(Trashed, T)>,
    /// Restored items, newest last, ready to go through the guarded move again.
    redo: Vec<(PathBuf, String)>,
    generation: u64,
    visible: Rc<Cell<bool>>,
}

impl<T> Default for UndoHistory<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            redo: Vec::new(),
            generation: 0,
            visible: Rc::default(),
        }
    }
}

impl<T> UndoHistory<T> {
    pub fn record_move(&mut self, item: Trashed, payload: T, redo: bool) {
        if !redo {
            self.redo.clear();
        }
        self.items.push((item, payload));
    }

    pub fn latest(&self) -> Option<&Trashed> {
        self.items.last().map(|(item, _)| item)
    }

    pub fn undo_candidate(
        &self,
        vault: &Path,
        pending: bool,
    ) -> Result<(usize, Trashed), UndoBlocked> {
        if pending {
            return Err(UndoBlocked::Unavailable(OPERATION_PENDING));
        }
        if self.items.is_empty() {
            return Err(UndoBlocked::Unavailable(
                "There is no move to Trash to undo in this session",
            ));
        }
        self.items
            .iter()
            .enumerate()
            .rfind(|(_, (item, _))| same_vault(&item.root, vault))
            .map(|(index, (item, _))| (index, item.clone()))
            .ok_or(UndoBlocked::ForeignVault)
    }

    /// Complete a successful restore while the candidate index is still held
    /// by the pending operation.
    pub fn record_restore(&mut self, index: usize) -> T {
        let (item, payload) = self.items.remove(index);
        self.redo
            .push((item.root, item.relative.to_string_lossy().into_owned()));
        payload
    }

    pub fn take_redo(&mut self, vault: &Path, pending: bool) -> Result<String, &'static str> {
        if pending {
            return Err(OPERATION_PENDING);
        }
        let Some(index) = self
            .redo
            .iter()
            .rposition(|(root, _)| same_vault(root, vault))
        else {
            return Err(if self.redo.is_empty() {
                "There is no move to Trash to redo in this session"
            } else {
                "Redo belongs to another vault. Open that vault to Redo"
            });
        };
        Ok(self.redo.remove(index).1)
    }

    pub fn invalidate_toast(&mut self) {
        self.visible.set(false);
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn begin_toast(&mut self) -> (u64, Rc<Cell<bool>>) {
        self.invalidate_toast();
        self.visible = Rc::new(Cell::new(true));
        (self.generation, self.visible.clone())
    }

    pub fn is_current_toast(&self, generation: u64) -> bool {
        self.generation == generation
    }

    pub fn dismiss_toast(&self) -> bool {
        self.visible.replace(false)
    }

    #[cfg(feature = "test-support")]
    pub fn push_fixture(&mut self, item: Trashed, payload: T) {
        self.items.push((item, payload));
    }

    #[cfg(feature = "test-support")]
    pub fn items(&self) -> Vec<Trashed> {
        self.items.iter().map(|(item, _)| item.clone()).collect()
    }

    #[cfg(feature = "test-support")]
    pub fn redo(&self) -> &[(PathBuf, String)] {
        &self.redo
    }

    #[cfg(feature = "test-support")]
    pub fn visible(&self) -> bool {
        self.visible.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn undo_and_redo_select_the_newest_item_in_the_open_vault() {
        let temp = tempfile::tempdir().unwrap();
        let a = temp.path().canonicalize().unwrap().join("a");
        let b = temp.path().join("b");
        let trash = temp.path().join("trash");
        let mut history = UndoHistory::default();
        for (root, name) in [(&a, "first.md"), (&a, "second.md"), (&b, "third.md")] {
            std::fs::create_dir_all(root).unwrap();
            std::fs::write(root.join(name), name).unwrap();
            history.record_move(
                Trashed::test_move(root, Path::new(name), &trash),
                name,
                false,
            );
        }
        assert_eq!(
            history.undo_candidate(temp.path(), false).unwrap_err(),
            UndoBlocked::ForeignVault
        );
        assert_eq!(
            history.undo_candidate(&a, true).unwrap_err(),
            UndoBlocked::Unavailable(OPERATION_PENDING)
        );
        let (index, item) = history.undo_candidate(&a.join("../a"), false).unwrap();
        assert_eq!(item.relative, Path::new("second.md"));
        assert_eq!(history.record_restore(index), "second.md");
        let (index, _) = history.undo_candidate(&b, false).unwrap();
        assert_eq!(history.record_restore(index), "third.md");
        assert!(history.take_redo(&a, true).is_err());
        assert_eq!(history.take_redo(&a, false).unwrap(), "second.md");
        history.record_move(item.clone(), "second.md", true);
        assert_eq!(history.take_redo(&b, false).unwrap(), "third.md");
        let (index, _) = history.undo_candidate(&a, false).unwrap();
        history.record_restore(index);
        history.record_move(item, "second.md", false);
        assert!(history.take_redo(&a, false).is_err());
        let (index, _) = history.undo_candidate(&a, false).unwrap();
        history.record_restore(index);
        let (_, first) = history.undo_candidate(&a, false).unwrap();
        assert_eq!(first.relative, Path::new("first.md"));
    }

    #[test]
    fn replaced_toast_cannot_dismiss_its_successor() {
        let mut history = UndoHistory::<()>::default();
        let (old_generation, old_visible) = history.begin_toast();
        let (generation, visible) = history.begin_toast();
        assert!(!old_visible.get());
        assert!(!history.is_current_toast(old_generation));
        assert!(history.is_current_toast(generation));
        assert!(visible.get());
        assert!(history.dismiss_toast());
        assert!(!visible.get());
        assert!(!history.dismiss_toast());
    }
}
