//! What a build made outside main holds (#4182): `main 5fb49b5e + #3107 + card 32`.
//!
//! `build.rs` includes this file with `#[path]` and runs git; no I/O here.

/// The repair a shared build took in, from the subject of its merge
/// (`Combine okilum#3107`, `Combine card:32`).
fn combined(subject: &str) -> Option<String> {
    let key = subject.strip_prefix("Combine ")?;
    let (name, number) = match key.strip_prefix("card:") {
        Some(number) => ("card ", number),
        None => ("#", key.split_once('#')?.1),
    };
    (!number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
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
            Some(repair) => parts.push(repair),
            None => others += 1,
        }
    }
    if others > 0 {
        let other = if parts.len() > 1 { "other " } else { "" };
        let plural = if others == 1 { "" } else { "s" };
        parts.push(format!("{others} {other}commit{plural}"));
    }
    parts.join(" + ")
}
