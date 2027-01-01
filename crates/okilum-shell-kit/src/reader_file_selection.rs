//! Identity of a selected file while a background read is in flight.
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct Selection {
    pub root: PathBuf,
    pub rel: String,
    pub watcher: u64,
    pub navigation: u64,
    pub refresh: u64,
}

impl Selection {
    pub fn matches(
        &self,
        root: &Path,
        rel: &str,
        watcher: u64,
        navigation: u64,
        refresh: u64,
    ) -> bool {
        self.root == root
            && self.rel == rel
            && self.watcher == watcher
            && self.navigation == navigation
            && self.refresh == refresh
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_selection_change_invalidates_a_pending_read() {
        let root = Path::new("/notes");
        let selected = Selection {
            root: root.to_owned(),
            rel: "selected.md".into(),
            watcher: 1,
            navigation: 2,
            refresh: 3,
        };
        assert!(selected.matches(root, "selected.md", 1, 2, 3));
        assert!(!selected.matches(Path::new("/other"), "selected.md", 1, 2, 3));
        assert!(!selected.matches(root, "other.md", 1, 2, 3));
        assert!(!selected.matches(root, "selected.md", 0, 2, 3));
        assert!(!selected.matches(root, "selected.md", 1, 0, 3));
        assert!(!selected.matches(root, "selected.md", 1, 2, 0));
    }
}
