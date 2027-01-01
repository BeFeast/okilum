//! Note history entries and their presentation data (epic #3241).

use okilum_core::source_history::Version;
use std::{cmp::Reverse, path::Path};
use time::{Date, OffsetDateTime};

#[derive(Default)]
pub struct TimelineEntries {
    versions: Vec<Version>,
}

pub struct TimelineRowItem {
    pub age: String,
    pub details: String,
    pub protected: bool,
    pub selected: bool,
}

impl TimelineEntries {
    /// Keep the versions of the canonical note, newest first. For versions
    /// with the same timestamp, retain the order supplied by the caller.
    pub fn for_note(mut versions: Vec<Version>, note: &Path) -> Self {
        versions.retain(|version| version.note == note);
        versions.sort_by_key(|version| Reverse(version.created));
        Self { versions }
    }

    pub fn versions(&self) -> &[Version] {
        &self.versions
    }

    /// Consecutive versions from the same UTC calendar day, newest day first.
    /// Timestamps outside the supported calendar range share an unknown day.
    pub fn days(&self) -> impl Iterator<Item = (Option<Date>, &[Version])> {
        self.versions
            .chunk_by(|a, b| utc_day(a.created) == utc_day(b.created))
            .map(|versions| (utc_day(versions[0].created), versions))
    }

    pub fn rows(
        &self,
        selected: Option<usize>,
        current: Option<&str>,
        now: u64,
    ) -> Vec<TimelineRowItem> {
        self.days()
            .flat_map(|(_, versions)| versions)
            .enumerate()
            .map(|(index, version)| {
                let size = current.map_or_else(
                    || {
                        format!(
                            "{} B · {} L",
                            version.text.len(),
                            version.text.lines().count()
                        )
                    },
                    |current| delta(&version.text, current),
                );
                TimelineRowItem {
                    age: age_at(version.created, now),
                    details: format!(
                        "{} · {}{} · {size}",
                        date(version.created),
                        version.label,
                        if version.protected {
                            " · Protected"
                        } else {
                            ""
                        },
                    ),
                    protected: version.protected,
                    selected: selected == Some(index),
                }
            })
            .collect()
    }
}

fn utc_timestamp(created: u64) -> Option<OffsetDateTime> {
    OffsetDateTime::from_unix_timestamp((created / 1_000_000) as i64).ok()
}

fn utc_day(created: u64) -> Option<Date> {
    utc_timestamp(created).map(OffsetDateTime::date)
}

pub fn date(created: u64) -> String {
    utc_timestamp(created)
        .map(|d| format!("{} {:02}:{:02} UTC", d.date(), d.hour(), d.minute()))
        .unwrap_or_else(|| "Unknown date".into())
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn age(created: u64) -> String {
    age_at(created, now_secs())
}

pub fn age_at(created: u64, now: u64) -> String {
    let seconds = now.saturating_sub(created / 1_000_000);
    match seconds {
        0..60 => "Just now".into(),
        60..3600 => format!("{} min ago", seconds / 60),
        3600..86400 => format!("{} h ago", seconds / 3600),
        _ => format!("{} d ago", seconds / 86400),
    }
}

pub fn delta(old: &str, current: &str) -> String {
    format!(
        "{:+} B · {:+} L",
        old.len() as i64 - current.len() as i64,
        old.lines().count() as i64 - current.lines().count() as i64
    )
}

// A bounded, exact comparison: retain the common prefix/suffix and show the
// replaced span. No quadratic diff matrix for large source files.
pub fn changes(old: &str, current: &str) -> String {
    let identical_bytes = old == current;
    let old: Vec<_> = old.lines().collect();
    let current: Vec<_> = current.lines().collect();
    let prefix = old.iter().zip(&current).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(current[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let mut out = String::from("--- Current file\n+++ Selected version\n");
    if old == current {
        out.push_str(if identical_bytes {
            "No changes.\n"
        } else {
            "Only line endings or final newline differ. Source shows the exact retained text.\n"
        });
        return out;
    }
    out.push_str(&format!("@@ From line {} @@\n", prefix + 1));
    for line in &current[prefix..current.len() - suffix] {
        out.push_str(&format!("- {line}\n"));
    }
    for line in &old[prefix..old.len() - suffix] {
        out.push_str(&format!("+ {line}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn version(note: &str, created: u64, label: &str) -> Version {
        Version {
            note: note.into(),
            text: "a\nb\n".into(),
            raw: None,
            created,
            label: label.into(),
            protected: false,
            link_move: false,
        }
    }

    #[test]
    fn filters_by_full_note_path_and_orders_equal_timestamps_stably() {
        let entries = TimelineEntries::for_note(
            vec![
                version("a/note.md", 1, "older"),
                version("b/note.md", 4, "another note"),
                version("a/note.md", 2, "first source"),
                version("a/note.md", 2, "second source"),
            ],
            Path::new("a/note.md"),
        );
        let labels: Vec<_> = entries
            .versions()
            .iter()
            .map(|v| v.label.as_str())
            .collect();
        assert_eq!(labels, ["first source", "second source", "older"]);
        let missing = TimelineEntries::for_note(entries.versions, Path::new("missing.md"));
        assert!(missing.days().next().is_none());
        assert!(missing.rows(None, None, 0).is_empty());
    }

    #[test]
    fn groups_versions_across_utc_midnight_and_keeps_unknown_dates() {
        const MIDNIGHT: u64 = 86_400 * 1_000_000;
        let entries = TimelineEntries::for_note(
            vec![
                version("note.md", MIDNIGHT - 1, "before midnight"),
                version("note.md", MIDNIGHT, "at midnight"),
                version("note.md", MIDNIGHT + 1, "after midnight"),
                version("note.md", u64::MAX, "unknown"),
            ],
            Path::new("note.md"),
        );
        let days: Vec<_> = entries
            .days()
            .map(|(day, versions)| (day.map(|date| date.to_string()), versions.len()))
            .collect();
        assert_eq!(
            days,
            [
                (None, 1),
                (Some("1970-01-02".into()), 2),
                (Some("1970-01-01".into()), 1)
            ],
        );
        assert_eq!(date(u64::MAX), "Unknown date");
    }

    #[test]
    fn rows_keep_version_indices_and_describe_protection_and_size() {
        let mut protected = version("note.md", 0, "Saved");
        protected.protected = true;
        let entries = TimelineEntries::for_note(
            vec![protected, version("note.md", 86_400 * 1_000_000, "Sync")],
            Path::new("note.md"),
        );
        let rows = entries.rows(Some(1), Some("a\n"), 86_400);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].age, "Just now");
        assert!(!rows[0].selected);
        assert_eq!(rows[1].age, "1 d ago");
        assert!(rows[1].selected && rows[1].protected);
        assert_eq!(
            rows[1].details,
            "1970-01-01 00:00 UTC · Saved · Protected · +2 B · +1 L"
        );

        let rows = entries.rows(None, None, 86_400);
        assert_eq!(rows[0].details, "1970-01-02 00:00 UTC · Sync · 4 B · 2 L");
        assert!(rows.iter().all(|row| !row.selected));
    }

    #[test]
    fn age_is_relative_to_the_supplied_clock() {
        let created = 1_000_000_000 * 1_000_000;
        let at = |seconds_later: u64| age_at(created, 1_000_000_000 + seconds_later);
        assert_eq!(at(10), "Just now");
        assert_eq!(at(120), "2 min ago");
        assert_eq!(at(7_200), "2 h ago");
        assert_eq!(at(3 * 86_400), "3 d ago");
        // A clock behind the entry must not underflow.
        assert_eq!(age_at(created, 1), "Just now");
    }

    #[test]
    fn comparison_handles_insertions_deletions_and_empty_files() {
        assert_eq!(delta("a\nb\n", "a\n"), "+2 B · +1 L");
        assert!(changes("a\nb\nz", "a\nc\nz").contains("- c\n+ b\n"));
        assert!(changes("", "removed").contains("- removed"));
        assert!(changes("added", "").contains("+ added"));
        assert!(changes("same", "same").contains("No changes"));
    }
}
