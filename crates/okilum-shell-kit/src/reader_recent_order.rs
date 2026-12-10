//! Order of the Recent (all vaults) gallery (#3752).

use crate::quick_open::NavEntry;
use std::cmp::Reverse;
use std::collections::HashSet;
use std::path::Path;

/// Rows the Recent gallery shows at most.
pub const RECENT_GALLERY_LIMIT: usize = 40;

/// Merge current-vault and outside rows into one Recent list.
///
/// Unsaved drafts stay on top in their listed order. Every saved file
/// follows newest first, whichever vault or standalone folder it lives in;
/// rows without a time go last. Equal times keep the listed order, so the
/// caller lists the current vault first to break ties in its favour. A file
/// listed twice keeps its newest row. Relative paths belong to `root`.
/// Only row metadata is reordered: nothing here reads a file.
pub fn merge(root: &Path, rows: impl IntoIterator<Item = NavEntry>, limit: usize) -> Vec<NavEntry> {
    let mut rows: Vec<_> = rows.into_iter().collect();
    rows.sort_by_key(|row| (!row.unsaved, Reverse(row.at.filter(|_| !row.unsaved))));
    let mut seen = HashSet::new();
    rows.retain(|row| seen.insert(root.join(&row.path)));
    rows.truncate(limit);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const NOW: u64 = 1_000_000;
    const MINUTE: u64 = 60;
    const DAY: u64 = 86_400;

    fn row(path: &str, at: Option<u64>) -> NavEntry {
        NavEntry {
            path: path.into(),
            label: path.into(),
            at,
            ..NavEntry::default()
        }
    }

    fn other_vault(path: &str, at: u64) -> NavEntry {
        NavEntry {
            vault_root: Some(PathBuf::from("/vaults/other")),
            ..row(&format!("/vaults/other/{path}"), Some(at))
        }
    }

    fn draft(path: &str, at: u64) -> NavEntry {
        NavEntry {
            unsaved: true,
            ..row(path, Some(at))
        }
    }

    fn paths(rows: &[NavEntry]) -> Vec<&str> {
        rows.iter().map(|row| row.path.as_str()).collect()
    }

    fn root() -> &'static Path {
        Path::new("/vaults/current")
    }

    #[test]
    fn a_fresh_current_vault_note_leads_older_outside_files() {
        let current = [
            row("fresh.md", Some(NOW - MINUTE)),
            row("old.md", Some(NOW - 5 * DAY)),
        ];
        let outside = [
            other_vault("two-days.md", NOW - 2 * DAY),
            row("/home/standalone/three-days.md", Some(NOW - 3 * DAY)),
            other_vault("seconds.md", NOW - 10),
        ];
        let merged = merge(root(), current.into_iter().chain(outside), 40);
        assert_eq!(
            paths(&merged),
            [
                "/vaults/other/seconds.md",
                "fresh.md",
                "/vaults/other/two-days.md",
                "/home/standalone/three-days.md",
                "old.md",
            ]
        );
    }

    #[test]
    fn unsaved_drafts_stay_above_newer_saved_files_in_their_order() {
        let rows = [
            row("now.md", Some(NOW)),
            draft("/session/b/Untitled.md", NOW - 3 * DAY),
            other_vault("now.md", NOW),
            draft("/session/a/Untitled.md", NOW - DAY),
        ];
        let merged = merge(root(), rows, 40);
        assert_eq!(
            paths(&merged),
            [
                "/session/b/Untitled.md",
                "/session/a/Untitled.md",
                "now.md",
                "/vaults/other/now.md",
            ]
        );
    }

    #[test]
    fn equal_times_keep_the_listed_order_and_untimed_rows_go_last() {
        let rows = [
            row("/home/standalone/untimed.md", None),
            row("b.md", Some(NOW)),
            row("a.md", Some(NOW)),
            other_vault("a.md", NOW),
        ];
        let merged = merge(root(), rows, 40);
        assert_eq!(
            paths(&merged),
            [
                "b.md",
                "a.md",
                "/vaults/other/a.md",
                "/home/standalone/untimed.md"
            ]
        );
    }

    #[test]
    fn forty_older_outside_files_do_not_push_out_a_fresh_vault_note() {
        let drafts = (0..3).map(|n| draft(&format!("/session/{n}/Untitled.md"), NOW - DAY));
        let outside = (0..40).map(|n| other_vault(&format!("{n}.md"), NOW - DAY - n));
        let current = [row("fresh.md", Some(NOW - MINUTE))];
        let rows = drafts.chain(outside).chain(current);
        let merged = merge(root(), rows, RECENT_GALLERY_LIMIT);
        assert_eq!(merged.len(), RECENT_GALLERY_LIMIT);
        assert!(merged[..3].iter().all(|row| row.unsaved));
        assert_eq!(merged[3].path, "fresh.md");
        assert_eq!(merged[39].path, "/vaults/other/35.md");
    }

    #[test]
    fn a_file_listed_twice_keeps_its_newest_row() {
        let rows = [
            row("note.md", Some(NOW - DAY)),
            row("/vaults/current/note.md", Some(NOW)),
            other_vault("x.md", NOW - 2 * DAY),
            other_vault("x.md", NOW - 3 * DAY),
        ];
        let merged = merge(root(), rows, 40);
        assert_eq!(
            paths(&merged),
            ["/vaults/current/note.md", "/vaults/other/x.md"]
        );
        assert_eq!(merged[1].at, Some(NOW - 2 * DAY));
    }
}
