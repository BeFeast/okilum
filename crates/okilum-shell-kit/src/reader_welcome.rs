//! List filtering and display helpers for the start screen.
use gpui::{black, FontWeight, Pixels, TextRun, Window};
use std::{
    ops::Range,
    path::{Component, Path},
};

/// Unsaved drafts listed above the vaults before Show all.
const DRAFTS_LISTED: usize = 3;

/// How many drafts and vaults are listed, and how many wait behind Show
/// all: at most `LIMIT` rows, at most three of them drafts (#3208).
pub fn compose(drafts: usize, vaults: usize, show_all: bool) -> (usize, usize, usize) {
    if show_all {
        return (drafts, vaults, 0);
    }
    let limit = super::reader_recent_vaults::LIMIT;
    let shown_drafts = drafts.min(DRAFTS_LISTED).min(limit);
    let shown_vaults = vaults.min(limit - shown_drafts);
    (
        shown_drafts,
        shown_vaults,
        drafts + vaults - shown_drafts - shown_vaults,
    )
}

/// Where a filter query matches a row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hit {
    /// In the name.
    Name,
    /// In the path.
    Path,
    /// The letters in order, not together.
    Loose,
}

/// Case-insensitive substring search; the byte range of the first match.
pub fn find_ci(haystack: &str, needle: &str) -> Option<Range<usize>> {
    let needle: Vec<char> = needle.chars().collect();
    if needle.is_empty() {
        return None;
    }
    haystack.char_indices().find_map(|(start, _)| {
        let mut chars = haystack[start..].char_indices();
        let mut end = start;
        for wanted in &needle {
            let (at, found) = chars.next()?;
            if !found.to_lowercase().eq(wanted.to_lowercase()) {
                return None;
            }
            end = start + at + found.len_utf8();
        }
        Some(start..end)
    })
}

fn subsequence(haystack: &str, needle: &str) -> bool {
    let mut haystack = haystack.chars().flat_map(char::to_lowercase);
    needle
        .chars()
        .flat_map(char::to_lowercase)
        .all(|wanted| haystack.any(|found| found == wanted))
}

/// Substring of the name, else of the path, else the name's letters in
/// order. A path's scattered letters match almost anything, so they never do.
pub fn hit(query: &str, name: &str, path: &str) -> Option<Hit> {
    let query = query.trim();
    if query.is_empty() {
        return None;
    }
    if find_ci(name, query).is_some() {
        return Some(Hit::Name);
    }
    if find_ci(path, query).is_some() {
        return Some(Hit::Path);
    }
    subsequence(name, query).then_some(Hit::Loose)
}

/// The matches to list: substring matches when there are any; the loose
/// letters-in-order matches only as a fallback when there are none (#3208).
pub fn keep_hits<T>(hits: Vec<(T, Hit)>) -> Vec<T> {
    let exact = hits.iter().any(|(_, hit)| *hit != Hit::Loose);
    hits.into_iter()
        .filter(|(_, hit)| !exact || *hit != Hit::Loose)
        .map(|(item, _)| item)
        .collect()
}

/// A path as the start screen shows it: an anchor that always stays (`~`,
/// `/Volumes/<name>`, `C:\`, `\\server\share`, `smb://server/share`) and the
/// folders below it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShownPath {
    anchor: String,
    segments: Vec<String>,
    separator: char,
}

impl ShownPath {
    pub fn of(root: &Path, home: Option<&Path>) -> Self {
        let plain = okilum_core::vault::plain_path(root);
        let separator = std::path::MAIN_SEPARATOR;
        let names = |path: &Path| -> Vec<String> {
            path.components()
                .filter_map(|part| match part {
                    Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect()
        };
        if let Some((mount, _, uri)) = super::reader_recent_vaults::gvfs_share(&plain) {
            return Self {
                anchor: format!("{uri}/"),
                segments: plain.strip_prefix(&mount).map(names).unwrap_or_default(),
                separator: '/',
            };
        }
        if !cfg!(windows) {
            if let Some(rest) = home.and_then(|home| plain.strip_prefix(home).ok()) {
                let segments = names(rest);
                return Self {
                    anchor: if segments.is_empty() {
                        "~".into()
                    } else {
                        format!("~{separator}")
                    },
                    segments,
                    separator,
                };
            }
            let parts = names(&plain);
            if plain.has_root() && parts.len() >= 2 && parts[0] == "Volumes" {
                return Self {
                    anchor: format!("/Volumes/{}/", parts[1]),
                    segments: parts[2..].to_vec(),
                    separator,
                };
            }
        }
        let mut anchor = String::new();
        for part in plain.components() {
            match part {
                Component::Prefix(prefix) => anchor.push_str(&prefix.as_os_str().to_string_lossy()),
                Component::RootDir => anchor.push(separator),
                _ => {}
            }
        }
        Self {
            anchor,
            segments: names(&plain),
            separator,
        }
    }

    fn join(&self, keep: impl Fn(usize) -> bool) -> String {
        let mut text = self.anchor.clone();
        let mut parts: Vec<&str> = Vec::new();
        let mut dropping = false;
        for (index, segment) in self.segments.iter().enumerate() {
            if keep(index) {
                parts.push(segment);
                dropping = false;
            } else if !dropping {
                parts.push("…");
                dropping = true;
            }
        }
        text.push_str(&parts.join(&self.separator.to_string()));
        text
    }

    pub fn full(&self) -> String {
        self.join(|_| true)
    }

    /// The segment that holds `query`, kept while filtering.
    pub fn segment_with(&self, query: &str) -> Option<usize> {
        let query = query.trim();
        if query.is_empty() {
            return None;
        }
        self.segments
            .iter()
            .position(|segment| find_ci(segment, query).is_some())
    }

    /// The longest spelling that fits: whole middle segments are dropped
    /// starting next to the anchor, so the deepest folders stay longest; the
    /// last segment and `keep` always stay. When even anchor + … + last does
    /// not fit, that is returned and the element middle-ellipsizes it.
    pub fn shortened(&self, keep: Option<usize>, fits: impl Fn(&str) -> bool) -> String {
        let full = self.full();
        let count = self.segments.len();
        if count <= 1 || fits(&full) {
            return full;
        }
        let last = count - 1;
        let mut text = full;
        for dropped in 1..count {
            text = self.join(|index| index >= dropped || index == last || Some(index) == keep);
            if fits(&text) {
                break;
            }
        }
        text
    }
}

/// «Today», «Yesterday», a weekday within a week, «Nov 8» this year, else
/// the date (#3208).
pub fn relative_time(seconds: u64, now: chrono::DateTime<chrono::Local>) -> String {
    use chrono::Datelike;
    let Some(then) = i64::try_from(seconds)
        .ok()
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
    else {
        return String::new();
    };
    let then = then.with_timezone(&chrono::Local);
    let days = (now.date_naive() - then.date_naive()).num_days();
    match days {
        ..=0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=6 => then.format("%A").to_string(),
        _ if then.year() == now.year() => then.format("%b %-d").to_string(),
        _ => then.format("%Y-%m-%d").to_string(),
    }
}

pub fn text_width(text: &str, size: Pixels, weight: FontWeight, window: &Window) -> f32 {
    let mut font = window.text_style().font();
    font.weight = weight;
    let run = TextRun {
        len: text.len(),
        font,
        color: black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    f32::from(
        window
            .text_system()
            .shape_line(text.to_owned().into(), size, &[run], None)
            .width(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn issue3208_compose_lists_three_drafts_and_ten_rows() {
        assert_eq!(compose(0, 4, false), (0, 4, 0));
        assert_eq!(compose(0, 12, false), (0, 10, 2));
        assert_eq!(compose(5, 12, false), (3, 7, 7));
        assert_eq!(compose(1, 3, false), (1, 3, 0));
        assert_eq!(compose(5, 12, true), (5, 12, 0));
    }

    #[test]
    fn issue3208_filter_matches_name_then_path_then_letters() {
        assert_eq!(hit("work", "Work Notes", "~/x"), Some(Hit::Name));
        assert_eq!(hit("WORK", "My work", "~/x"), Some(Hit::Name));
        assert_eq!(hit("work", "Brain", "~/work/brain"), Some(Hit::Path));
        assert_eq!(hit("wnt", "Work Notes", "~/x"), Some(Hit::Loose));
        assert_eq!(hit("zzz", "Work Notes", "~/x"), None);
        // A path's scattered letters never match: w…o…r…k is everywhere.
        assert_eq!(
            hit(
                "work",
                "okilum-log-samples",
                "~/welcome-demo/Developer/okilum"
            ),
            None
        );
        // Loose matches only when nothing matches as a substring.
        assert_eq!(
            keep_hits(vec![(1, Hit::Loose), (2, Hit::Path), (3, Hit::Name)]),
            vec![2, 3]
        );
        assert_eq!(
            keep_hits(vec![(1, Hit::Loose), (2, Hit::Loose)]),
            vec![1, 2]
        );
        assert_eq!(hit("  ", "Work Notes", "~/x"), None);
        // Non-ASCII: byte ranges stay on character boundaries.
        assert_eq!(find_ci("Заметки Работа", "работа"), Some(15..27));
        assert_eq!(find_ci("Ünïcode", "ÜNÏ"), Some(0..5));
    }

    #[test]
    fn issue3208_paths_shorten_by_whole_segments_from_the_anchor() {
        let path = ShownPath {
            anchor: "/Volumes/Maestro/".into(),
            segments: ["src", "_DropBox", "okilum", "theme-showcase"]
                .map(String::from)
                .to_vec(),
            separator: '/',
        };
        assert_eq!(
            path.full(),
            "/Volumes/Maestro/src/_DropBox/okilum/theme-showcase"
        );
        let fits = |limit: usize| move |text: &str| text.chars().count() <= limit;
        assert_eq!(path.shortened(None, fits(100)), path.full());
        assert_eq!(
            path.shortened(None, fits(42)),
            "/Volumes/Maestro/…/okilum/theme-showcase"
        );
        assert_eq!(
            path.shortened(None, fits(35)),
            "/Volumes/Maestro/…/theme-showcase"
        );
        // Nothing fits: anchor + … + last, for the element to ellipsize.
        assert_eq!(
            path.shortened(None, fits(5)),
            "/Volumes/Maestro/…/theme-showcase"
        );
        // While filtering, the matching segment stays.
        let home = ShownPath {
            anchor: "~/".into(),
            segments: ["Developer", "work", "runs", "2026-11-10", "oncall-kt"]
                .map(String::from)
                .to_vec(),
            separator: '/',
        };
        let keep = home.segment_with("work");
        assert_eq!(keep, Some(1));
        assert_eq!(home.shortened(keep, fits(20)), "~/…/work/…/oncall-kt");
    }

    #[cfg(unix)]
    #[test]
    fn issue3208_path_anchors() {
        let home = Path::new("/Users/o");
        let shown = |path: &str| ShownPath::of(Path::new(path), Some(home)).full();
        assert_eq!(shown("/Users/o/vaults/brain"), "~/vaults/brain");
        assert_eq!(shown("/Users/o"), "~");
        assert_eq!(shown("/Volumes/Maestro/src/x"), "/Volumes/Maestro/src/x");
        assert_eq!(
            ShownPath::of(Path::new("/Volumes/Maestro/src/x"), Some(home)).anchor,
            "/Volumes/Maestro/"
        );
        assert_eq!(shown("/srv/notes"), "/srv/notes");
        assert_eq!(
            shown("/run/user/1000/gvfs/smb-share:server=nas,share=notes/Work"),
            "smb://nas/notes/Work"
        );
    }

    #[cfg(windows)]
    #[test]
    fn issue3208_windows_paths_are_plain_without_tilde() {
        let home = Path::new(r"C:\Users\o");
        let shown = |path: &str| ShownPath::of(Path::new(path), Some(home)).full();
        assert_eq!(shown(r"\\?\C:\Users\o\Notes"), r"C:\Users\o\Notes");
        assert_eq!(shown(r"\\nas\notes\Work"), r"\\nas\notes\Work");
    }

    #[test]
    fn issue3208_relative_times() {
        use chrono::TimeZone;
        let now = chrono::Local
            .with_ymd_and_hms(2026, 11, 21, 15, 0, 0)
            .unwrap();
        let at = |y, m, d| {
            u64::try_from(
                chrono::Local
                    .with_ymd_and_hms(y, m, d, 9, 0, 0)
                    .unwrap()
                    .timestamp(),
            )
            .unwrap()
        };
        assert_eq!(relative_time(at(2026, 11, 21), now), "Today");
        assert_eq!(relative_time(at(2026, 11, 20), now), "Yesterday");
        assert_eq!(relative_time(at(2026, 11, 17), now), "Tuesday");
        assert_eq!(relative_time(at(2026, 11, 8), now), "Nov 8");
        assert_eq!(relative_time(at(2025, 3, 2), now), "2025-03-02");
    }
}
