//! Pure parsing and bounding of the build-time change history (#3698).
//!
//! `build.rs` includes this file with `#[path]` and does the I/O (environment,
//! `git log`); the shell's unit tests include the same file, so the parser is
//! tested without running a build script. No I/O and no dependencies here.

/// Most commits read from `git log` for one build.
pub const MAX_COMMITS: usize = 100;

/// Longest embedded title, in characters, including the trailing ellipsis.
/// PR titles on main reach ~220 characters at the 99th percentile, and Forgejo
/// itself cuts merge subjects near 255, so real titles pass unchanged; only
/// hand-written or runaway subjects are shortened.
pub const MAX_TITLE_CHARS: usize = 240;

/// Largest embedded history, in bytes, including the overflow marker line.
/// 100 typical titles (~100 bytes each) take about 10 KiB, so an ordinary
/// range fits whole; the cap only stops a pathological range from bloating
/// the binary and the What's New sheet.
pub const MAX_TOTAL_BYTES: usize = 16 * 1024;

/// The line appended when older titles were dropped by `MAX_TOTAL_BYTES`.
pub const OVERFLOW_MARKER: &str = "…";

const MERGE_PREFIX: &str = "Merge pull request '";
const MERGE_TITLE_END: &str = "' (#";

/// A full 40-character hexadecimal commit id.
pub fn valid_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The `git log` revision range for `source`, or `None` when the source commit
/// is missing or not a full SHA. An invalid previous source falls back to the
/// source alone, as if there were none.
pub fn git_range(source: Option<&str>, previous: Option<&str>) -> Option<String> {
    let source = source.filter(|sha| valid_sha(sha))?;
    Some(match previous.filter(|sha| valid_sha(sha)) {
        Some(previous) => format!("{previous}..{source}"),
        None => source.to_owned(),
    })
}

/// The PR title of a Forgejo/GitHub merge subject
/// (`Merge pull request 'Title' (#N) from branch into main`).
pub fn merge_title(subject: &str) -> Option<&str> {
    subject
        .strip_prefix(MERGE_PREFIX)
        .and_then(|merge| merge.rsplit_once(MERGE_TITLE_END))
        .map(|(title, _)| title)
}

/// Titles from `git log --first-parent --format=%s` output, newest first, one
/// per line. Merge subjects become their PR titles. Without a previous source
/// the range is unbounded, so the list stops at the first merge that follows
/// any title: the newest merge and the direct commits below it, or only the
/// direct commits above it. Blank subjects are skipped.
pub fn titles(subjects: &str, has_previous: bool) -> Vec<&str> {
    let mut titles = Vec::new();
    for subject in subjects.lines() {
        if subject.trim().is_empty() {
            continue;
        }
        if let Some(title) = merge_title(subject) {
            if !has_previous && !titles.is_empty() {
                break;
            }
            titles.push(title);
        } else {
            titles.push(subject);
        }
    }
    titles
}

/// Shortens one title to `MAX_TITLE_CHARS` characters, ending with `…`.
pub fn cap_title(title: &str) -> String {
    if title.chars().count() <= MAX_TITLE_CHARS {
        return title.to_owned();
    }
    let mut out: String = title.chars().take(MAX_TITLE_CHARS - 1).collect();
    out.truncate(out.trim_end().len());
    out.push('…');
    out
}

/// Joins titles newest first, each capped, within `MAX_TOTAL_BYTES`. When an
/// older title does not fit, it and every older one are dropped and the
/// `OVERFLOW_MARKER` line ends the history.
pub fn bound<'a>(titles: impl IntoIterator<Item = &'a str>) -> String {
    let titles: Vec<String> = titles
        .into_iter()
        .filter(|title| !title.trim().is_empty())
        .map(cap_title)
        .collect();
    let all = titles.join("\n");
    if all.len() <= MAX_TOTAL_BYTES {
        return all;
    }
    // Truncation is needed: keep the newest titles that fit with "\n…".
    let reserve = 1 + OVERFLOW_MARKER.len();
    let mut out = String::new();
    for title in &titles {
        let separator = usize::from(!out.is_empty());
        if out.len() + separator + title.len() + reserve > MAX_TOTAL_BYTES {
            break;
        }
        if separator == 1 {
            out.push('\n');
        }
        out.push_str(title);
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(OVERFLOW_MARKER);
    out
}

/// The history to embed from `git log` stdout; `None` means git was missing,
/// failed (for example a shallow clone without the range) or was not run.
pub fn from_git(stdout: Option<&[u8]>, has_previous: bool) -> String {
    let Some(stdout) = stdout else {
        return String::new();
    };
    let subjects = String::from_utf8_lossy(stdout);
    bound(titles(&subjects, has_previous))
}

/// An explicit history (`OKILUM_CHANGE_HISTORY`) gets the same bounds.
pub fn from_override(history: &str) -> String {
    bound(history.lines())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "0123456789abcdef0123456789abcdef01234567";
    const PREVIOUS: &str = "fedcba9876543210fedcba9876543210fedcba98";

    fn git(stdout: &str, has_previous: bool) -> String {
        from_git(Some(stdout.as_bytes()), has_previous)
    }

    #[test]
    fn ordinary_subjects_are_kept_in_order() {
        let out = git("Fix scroll jump\nAdd tab bar\nBump toolchain\n", true);
        assert_eq!(out, "Fix scroll jump\nAdd tab bar\nBump toolchain");
    }

    #[test]
    fn forgejo_and_github_merges_become_pr_titles() {
        let subjects = "Merge pull request 'Show change history' (#3702) from t3/notes into main\n\
                        Merge pull request #3700 from BeFeast/fix-scroll\n\
                        Merge pull request 'Fix scroll' (#12) from user/fix\n";
        assert_eq!(
            git(subjects, true),
            "Show change history\nMerge pull request #3700 from BeFeast/fix-scroll\nFix scroll"
        );
        assert_eq!(merge_title("Merge pull request 'A' (#1) from b"), Some("A"));
        assert_eq!(merge_title("Merge branch 'main' into x"), None);
    }

    #[test]
    fn titles_keep_quotes_and_non_ascii() {
        let subjects = "Merge pull request 'Keep 'quoted' (#9) text' (#3700) from a into main\n\
                        Исправить «кавычки» и 日本語 ✓\n\
                        Merge pull request 'Emoji 🎉 & \"double\"' (#3701) from b into main\n";
        assert_eq!(
            git(subjects, true),
            "Keep 'quoted' (#9) text\nИсправить «кавычки» и 日本語 ✓\nEmoji 🎉 & \"double\""
        );
    }

    #[test]
    fn without_previous_source_the_list_stops_at_the_next_merge() {
        let subjects = "Direct fix\n\
                        Merge pull request 'Newest' (#3) from a into main\n\
                        Older direct commit\n\
                        Merge pull request 'Older' (#2) from b into main\n";
        // Unbounded range: stop at the first merge after any title, as before.
        assert_eq!(git(subjects, false), "Direct fix");
        assert_eq!(
            git(&subjects["Direct fix\n".len()..], false),
            "Newest\nOlder direct commit"
        );
        assert_eq!(
            git(subjects, true),
            "Direct fix\nNewest\nOlder direct commit\nOlder"
        );
    }

    #[test]
    fn long_titles_end_with_an_ellipsis_on_a_char_boundary() {
        let exact = "a".repeat(MAX_TITLE_CHARS);
        assert_eq!(cap_title(&exact), exact);
        let long = "ж".repeat(MAX_TITLE_CHARS + 50);
        let capped = cap_title(&long);
        assert_eq!(capped.chars().count(), MAX_TITLE_CHARS);
        assert!(capped.ends_with('…'));
        assert!(capped.starts_with(&"ж".repeat(MAX_TITLE_CHARS - 1)));
        // A cut that lands on a space does not leave "word …".
        let spaced = format!("{} {}", "a".repeat(MAX_TITLE_CHARS - 2), "b".repeat(50));
        let merge = format!("Merge pull request '{spaced}' (#1) from a into main");
        let out = git(&merge, true);
        assert_eq!(out, format!("{}…", "a".repeat(MAX_TITLE_CHARS - 2)));
    }

    #[test]
    fn total_size_is_capped_and_drops_the_oldest_titles() {
        let title = "t".repeat(200);
        let subjects = vec![title.as_str(); MAX_COMMITS].join("\n");
        let out = git(&subjects, true);
        assert!(out.len() <= MAX_TOTAL_BYTES, "{}", out.len());
        assert!(out.ends_with(&format!("\n{OVERFLOW_MARKER}")));
        let kept = out.lines().filter(|line| *line == title).count();
        assert_eq!(kept, (MAX_TOTAL_BYTES - 1 - OVERFLOW_MARKER.len()) / 201);
        // Multibyte titles at the cap also stay within the budget.
        let wide = "日".repeat(MAX_TITLE_CHARS * 2);
        let wide = vec![wide.as_str(); MAX_COMMITS].join("\n");
        let out = git(&wide, true);
        assert!(out.len() <= MAX_TOTAL_BYTES, "{}", out.len());
        assert!(out.ends_with(OVERFLOW_MARKER));
    }

    #[test]
    fn a_history_that_fits_exactly_has_no_marker() {
        let line = "x".repeat(99);
        let mut subjects = vec![line.as_str(); MAX_TOTAL_BYTES / 100].join("\n");
        let rest = MAX_TOTAL_BYTES - subjects.len() - 1;
        assert!(rest > 0 && rest <= MAX_TITLE_CHARS);
        subjects.push('\n');
        subjects.push_str(&"y".repeat(rest));
        assert_eq!(git(&subjects, true), subjects);
        assert_eq!(subjects.len(), MAX_TOTAL_BYTES);
        subjects.push('y');
        let out = git(&subjects, true);
        assert!(out.len() <= MAX_TOTAL_BYTES);
        assert!(out.ends_with(&format!("\n{OVERFLOW_MARKER}")));
    }

    #[test]
    fn full_length_titles_that_fill_the_cap_exactly_are_all_kept() {
        // Review case: 67 titles of 240 ASCII characters, then 235 and 1:
        // 67 * 240 + 235 + 1 + 68 newlines = 16,384 bytes.
        let full = "f".repeat(MAX_TITLE_CHARS);
        let mut titles = vec![full.as_str(); 67];
        let tail = "g".repeat(235);
        titles.push(&tail);
        titles.push("h");
        let subjects = titles.join("\n");
        assert_eq!(subjects.len(), MAX_TOTAL_BYTES);
        let out = git(&subjects, true);
        assert_eq!(out, subjects);
        assert!(!out.ends_with(OVERFLOW_MARKER));
        // One byte over the cap: the oldest titles go and the marker ends it.
        let over = format!("{subjects}h");
        assert_eq!(over.len(), MAX_TOTAL_BYTES + 1);
        let out = git(&over, true);
        assert!(out.len() <= MAX_TOTAL_BYTES, "{}", out.len());
        assert_eq!(
            out,
            format!("{}\n{OVERFLOW_MARKER}", vec![full.as_str(); 67].join("\n"))
        );
    }

    #[test]
    fn typical_hundred_commit_history_is_unchanged() {
        let subjects: Vec<String> = (0..MAX_COMMITS)
            .map(|n| format!("Merge pull request 'Change number {n} with a typical title length of about one hundred bytes in total' (#{n}) from b into main"))
            .collect();
        let out = git(&subjects.join("\n"), true);
        assert!(!out.contains(OVERFLOW_MARKER));
        assert_eq!(out.lines().count(), MAX_COMMITS);
    }

    #[test]
    fn empty_or_missing_git_output_embeds_nothing() {
        assert_eq!(from_git(None, true), "");
        assert_eq!(from_git(None, false), "");
        assert_eq!(git("", true), "");
        assert_eq!(git("\n\n  \n", false), "");
        assert_eq!(from_git(Some(&[0xff, b'\n'][..]), true), "\u{fffd}");
    }

    #[test]
    fn missing_or_invalid_shas_give_no_range() {
        assert_eq!(git_range(None, Some(PREVIOUS)), None);
        assert_eq!(git_range(Some("unknown (development)"), None), None);
        assert_eq!(git_range(Some(&SOURCE[..12]), None), None);
        assert_eq!(git_range(Some(SOURCE), None).as_deref(), Some(SOURCE));
        assert_eq!(
            git_range(Some(SOURCE), Some("not-a-sha")).as_deref(),
            Some(SOURCE)
        );
        assert_eq!(
            git_range(Some(SOURCE), Some(PREVIOUS)),
            Some(format!("{PREVIOUS}..{SOURCE}"))
        );
    }

    #[test]
    fn shallow_clone_without_the_range_embeds_nothing() {
        // `git log A..B` in a shallow clone that lacks A exits non-zero; the
        // build script passes no stdout, so nothing is embedded.
        assert_eq!(from_git(None, true), "");
        // A depth-1 clone without a previous source sees one commit only.
        assert_eq!(
            git(
                "Merge pull request 'Only one' (#5) from a into main\n",
                false
            ),
            "Only one"
        );
    }

    #[test]
    fn override_history_gets_the_same_bounds() {
        assert_eq!(
            from_override("Fix keyboard navigation in code blocks"),
            "Fix keyboard navigation in code blocks"
        );
        assert_eq!(from_override(""), "");
        let long = "z".repeat(MAX_TITLE_CHARS + 1);
        assert_eq!(from_override(&long).chars().count(), MAX_TITLE_CHARS);
    }
}
