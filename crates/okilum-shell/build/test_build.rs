//! What a build made outside main holds (#4182): `main 5fb49b5e + #3107 + card 32`.
//!
//! `build.rs` includes this file with `#[path]` and runs git; no I/O here.

/// Most repairs named one by one; the rest are counted. The mark is an
/// environment variable of rustc, so its length stays bounded.
const MAX_REPAIRS: usize = 50;

/// The repair a shared build took in, from the subject of its merge
/// (`Combine okilum#3107`, `Combine card:32`).
fn combined(subject: &str) -> Option<String> {
    let key = subject.strip_prefix("Combine ")?;
    let (name, number) = match key.strip_prefix("card:") {
        Some(number) => ("card ", number),
        None => ("#", key.split_once('#')?.1),
    };
    ((1..=9).contains(&number.len()) && number.bytes().all(|b| b.is_ascii_digit()))
        .then(|| format!("{name}{number}"))
}

/// The base of a shared build: the commit below its `Combine …` merges, which
/// is always a tip of main. `None` when the newest commit is not such a merge.
/// `log` is `git log --first-parent --format='%H %s'`, newest first.
pub fn combined_base(log: &str) -> Option<&str> {
    let mut lines = log.lines().filter_map(|line| line.split_once(' '));
    combined(lines.next()?.1)?;
    lines
        .find(|(_, subject)| combined(subject).is_none())
        .map(|(sha, _)| sha)
}

/// The mark for a build whose own commits, newest first, have these subjects.
pub fn summary(base: Option<&str>, subjects: &str) -> String {
    let mut parts = vec![match base {
        Some(sha) => format!("main {}", sha.get(..8).unwrap_or(sha)),
        None => "unknown base".into(),
    }];
    let mut others = 0;
    for subject in subjects.lines().rev() {
        match combined(subject) {
            Some(repair) if parts.len() <= MAX_REPAIRS => parts.push(repair),
            _ => others += 1,
        }
    }
    if others > 0 {
        let other = if parts.len() > 1 { "other " } else { "" };
        let plural = if others == 1 { "" } else { "s" };
        parts.push(format!("{others} {other}commit{plural}"));
    }
    parts.join(" + ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "5fb49b5e2221919641eaf5144fb7c084cf8bf5ee";

    #[test]
    fn a_shared_build_names_its_base_and_repairs_in_merge_order() {
        let subjects = "Combine okilum#4179\nCombine card:32\nCombine okilum#3107\n";
        assert_eq!(
            summary(Some(BASE), subjects),
            "main 5fb49b5e + #3107 + card 32 + #4179"
        );
        let log = format!("a Combine card:32\nb Combine okilum#3107\n{BASE} Merge pull request\n");
        assert_eq!(combined_base(&log), Some(BASE));
    }

    #[test]
    fn other_commits_are_counted_and_have_no_combined_base() {
        assert_eq!(summary(Some(BASE), "fix\n"), "main 5fb49b5e + 1 commit");
        assert_eq!(
            summary(Some(BASE), "Combine the panes\nCombine okilum#7\nfix\n"),
            "main 5fb49b5e + #7 + 2 other commits"
        );
        assert_eq!(
            combined_base(&format!("a Combine the panes\n{BASE} x\n")),
            None
        );
        assert_eq!(combined_base(""), None);
        assert_eq!(summary(None, ""), "unknown base");
    }

    #[test]
    fn the_mark_stays_short() {
        let long = format!("Combine card:{}", "1".repeat(200_000));
        assert_eq!(summary(Some(BASE), &long), "main 5fb49b5e + 1 commit");
        let many = "Combine okilum#123456789\n".repeat(5_000);
        let mark = summary(Some(BASE), &many);
        assert!(mark.ends_with(" + 4950 other commits") && mark.len() < 1_000);
    }
}
