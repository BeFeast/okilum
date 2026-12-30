//! Pure timeline date, relative-age, delta, and diff formatting helpers
//! extracted from `okilum-shell::reader_timeline` (epic #3241).

pub fn date(created: u64) -> String {
    time::OffsetDateTime::from_unix_timestamp((created / 1_000_000) as i64)
        .map(|d| format!("{} {:02}:{:02} UTC", d.date(), d.hour(), d.minute()))
        .unwrap_or_else(|_| "Unknown date".into())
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
