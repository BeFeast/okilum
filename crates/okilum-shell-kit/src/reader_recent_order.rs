//! Order of the Recent (all vaults) gallery (#3752).

use crate::quick_open::NavEntry;
use crate::reader_sidebar::{age_label, now};
use std::cmp::Reverse;
use std::collections::hash_map::{Entry, HashMap};
use std::path::{Path, PathBuf};

/// Rows the Recent gallery shows at most.
pub const RECENT_GALLERY_LIMIT: usize = 40;

/// Merge current-vault and outside rows into one Recent list.
///
/// Unsaved drafts stay on top in their listed order. Every saved file
/// follows newest first, whichever vault or standalone folder it lives in;
/// rows without a time (or the placeholder time 0) go last. Equal times keep
/// the listed order, so the caller lists the current vault first to break
/// ties in its favour. A file listed twice shows its newest time; when one of
/// its rows opens it inside a vault (a relative current-vault path or a
/// `vault_root`), that row is kept with the newer time. Relative paths belong
/// to `root`. Only row metadata is reordered: nothing here reads a file.
/// `limit` applies after sorting and deduplication.
pub fn merge(root: &Path, rows: impl IntoIterator<Item = NavEntry>, limit: usize) -> Vec<NavEntry> {
    let mut rows: Vec<_> = rows.into_iter().collect();
    let time = |row: &NavEntry| row.at.filter(|at| *at > 0 && !row.unsaved);
    rows.sort_by_key(|row| (!row.unsaved, Reverse(time(row))));
    let in_vault = |row: &NavEntry| row.vault_root.is_some() || Path::new(&row.path).is_relative();
    let mut kept: Vec<NavEntry> = Vec::with_capacity(rows.len());
    let mut index = HashMap::new();
    for row in rows {
        match index.entry(root.join(&row.path)) {
            Entry::Vacant(slot) => {
                slot.insert(kept.len());
                kept.push(row);
            }
            Entry::Occupied(slot) => {
                let first = &mut kept[*slot.get()];
                if !in_vault(first) && in_vault(&row) {
                    let (at, age) = (first.at, first.age.take());
                    *first = NavEntry { at, age, ..row };
                }
            }
        }
    }
    kept.truncate(limit);
    kept
}

/// A Recent card for a file outside the vault inventory, by absolute path.
pub fn outside_row(
    path: &str,
    at: Option<u64>,
    unsaved: bool,
    label: Option<String>,
    location: Option<String>,
    vault_root: Option<PathBuf>,
) -> NavEntry {
    let file = Path::new(path);
    let name = |path: Option<&Path>| {
        path.and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
    };
    let at = at.filter(|at| *at > 0);
    NavEntry {
        path: path.to_owned(),
        vault_root,
        label: label
            .or_else(|| name(Some(file)))
            .unwrap_or_else(|| path.to_owned()),
        location: location.or_else(|| (!unsaved).then(|| name(file.parent())).flatten()),
        age: at.map(|at| age_label(at, now())),
        at,
        folder: false,
        unsaved,
    }
}

/// Bounded first-heading title for a cross-vault Markdown note; falls back to stem.
pub fn note_title(root: &Path, relative: &str) -> Option<String> {
    let file = Path::new(relative);
    if !file.extension()?.eq_ignore_ascii_case("md") {
        return None;
    }
    okilum_core::vault::read_note_source_prefix(root, &root.join(file), 4096)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|text| {
            text.lines()
                .filter_map(|line| line.trim().strip_prefix('#'))
                .map(|heading| heading.trim_start_matches('#').trim())
                .find(|heading| !heading.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| Some(file.file_stem()?.to_string_lossy().into_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn a_file_listed_twice_shows_its_newest_time_once() {
        // The current-vault row wins over its newer standalone record, with
        // that record's time.
        let rows = [
            row("note.md", Some(NOW - DAY)),
            row("/vaults/current/note.md", Some(NOW)),
            other_vault("x.md", NOW - 2 * DAY),
            other_vault("x.md", NOW - 3 * DAY),
        ];
        let merged = merge(root(), rows, 40);
        assert_eq!(paths(&merged), ["note.md", "/vaults/other/x.md"]);
        assert_eq!(merged[0].at, Some(NOW));
        assert_eq!(merged[1].at, Some(NOW - 2 * DAY));
    }

    #[test]
    fn a_vault_note_also_read_standalone_keeps_its_vault_and_newest_time() {
        // History lists the older vault record before the newer standalone one.
        let vault = other_vault("notes/plan.md", NOW - 3 * DAY);
        let standalone = row("/vaults/other/notes/plan.md", Some(NOW - MINUTE));
        let merged = merge(
            root(),
            [vault, standalone, row("x.md", Some(NOW - DAY))],
            40,
        );
        assert_eq!(paths(&merged), ["/vaults/other/notes/plan.md", "x.md"]);
        assert_eq!(
            merged[0].vault_root.as_deref(),
            Some(Path::new("/vaults/other"))
        );
        assert_eq!(merged[0].at, Some(NOW - MINUTE));
    }

    #[test]
    fn a_zero_time_is_unknown_everywhere() {
        let rows = [
            row("zero.md", Some(0)),
            row("none.md", None),
            row("old.md", Some(1)),
        ];
        assert_eq!(
            paths(&merge(root(), rows, 40)),
            ["old.md", "zero.md", "none.md"]
        );
        let outside = outside_row("/x/a.md", Some(0), false, None, None, None);
        assert_eq!((outside.at, outside.age), (None, None));
    }
}
