//! Readable title extraction for scratch drafts and edited notes (#3647).
//!
//! A line that contains only whitespace or Markdown punctuation (empty code
//! spans like `` `` ``, code fences, empty headings, list bullets, blockquotes,
//! horizontal rules) never becomes a title; callers fall back to the next
//! meaningful line or to the draft's file-name label (`Untitled`, etc.).

use crate::draft_types::{by_extension, STEM};
use std::path::Path;

const MAX_LABEL_CHARS: usize = 60;
const SCAN_LIMIT: usize = 256;

/// Extract a readable title from the first meaningful line of `text`.
pub fn label(text: &str) -> Option<String> {
    text.lines().find_map(|line| label_from_line(line.chars()))
}

/// Extract a readable title from a single line, bounded in memory for long lines.
pub fn label_from_line(line: impl Iterator<Item = char>) -> Option<String> {
    let mut chars = line.skip_while(|c| c.is_whitespace());
    let raw: String = chars.by_ref().take(SCAN_LIMIT).collect();
    let hit_limit = raw.chars().count() == SCAN_LIMIT;
    let cleaned = strip_markdown_syntax(&raw);
    if !cleaned.chars().any(char::is_alphanumeric) {
        return None;
    }
    let mut cleaned_chars = cleaned.chars();
    let mut out: String = cleaned_chars.by_ref().take(MAX_LABEL_CHARS).collect();
    let truncated_in_cleaned = cleaned_chars.any(|c| !c.is_whitespace());
    let truncated_past_limit =
        hit_limit && !truncated_in_cleaned && chars.any(|c| !c.is_whitespace());
    out.truncate(out.trim_end().len());
    if truncated_in_cleaned || truncated_past_limit {
        out.push('…');
    }
    Some(out)
}

/// Whether `name` is a draft document's name: `Untitled.md` or
/// `Untitled.<extension>` of a type a draft can have.
pub fn is_document_name(name: &str) -> bool {
    name.strip_prefix(STEM)
        .and_then(|rest| rest.strip_prefix('.'))
        .is_some_and(|extension| by_extension(extension).is_some())
}

/// Stable name for numbered drafts and legacy drafts identified by their folder.
pub fn fallback_label(folder: &Path, number: Option<u64>) -> String {
    match number {
        Some(1) => "Untitled".into(),
        Some(number) => format!("Untitled {number}"),
        None => format!(
            "Untitled ({})",
            folder.file_name().unwrap_or_default().to_string_lossy()
        ),
    }
}

/// A file name for Save: the label without characters no system accepts,
/// with the draft type's extension. Code and data drafts start with code, not
/// a title, so they propose the draft's own name.
pub fn suggested_name(text: &str, fallback: &str, extension: &str) -> String {
    let titled = matches!(extension, "md" | "txt");
    let stem: String = titled
        .then(|| label(text))
        .flatten()
        .unwrap_or_default()
        .trim_end_matches('…')
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
                '-'
            } else {
                c
            }
        })
        .collect();
    let stem = stem.trim().trim_matches('.').trim();
    format!(
        "{}.{extension}",
        if stem.is_empty() { fallback } else { stem }
    )
}

fn strip_markdown_syntax(mut s: &str) -> &str {
    s = s.trim();
    if s.is_empty() {
        return "";
    }
    // Fenced code block opener/closer (e.g. ```, ```rust, ~~~).
    if s.starts_with("```") || s.starts_with("~~~") {
        return "";
    }
    // Strip leading block-level Markdown markers in a loop so nested markers
    // like "> - [ ] Title" or "> ## Title" are all stripped.
    loop {
        let before = s;
        s = s.trim_start();
        if let Some(rest) = s.strip_prefix('>') {
            s = rest.trim_start();
            continue;
        }
        if s.starts_with('#') {
            let after_hashes = s.trim_start_matches('#');
            if after_hashes.is_empty() || after_hashes.starts_with(char::is_whitespace) {
                s = after_hashes.trim_start();
                continue;
            }
        }
        if let Some(rest) = s
            .strip_prefix('-')
            .or_else(|| s.strip_prefix('*'))
            .or_else(|| s.strip_prefix('+'))
        {
            if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                s = rest.trim_start();
                continue;
            }
        }
        if let Some(rest) = strip_task_checkbox(s) {
            s = rest.trim_start();
            continue;
        }
        if let Some(rest) = strip_ordered_list_marker(s) {
            s = rest.trim_start();
            continue;
        }
        if s == before {
            break;
        }
    }
    // Strip closing ATX heading hashes (e.g. "## Title ##" -> "Title").
    let trimmed_hashes = s.trim_end_matches('#');
    if trimmed_hashes.len() < s.len()
        && (trimmed_hashes.is_empty() || trimmed_hashes.ends_with(char::is_whitespace))
    {
        s = trimmed_hashes.trim_end();
    }
    // Unwrap matching inline formatting wrappers (**, __, ~~, *, _, `).
    loop {
        let before = s;
        s = s.trim();
        for delim in ["**", "__", "~~", "*", "_", "`"] {
            if let Some(inner) = s.strip_prefix(delim).and_then(|r| r.strip_suffix(delim)) {
                if !inner.contains(delim) {
                    s = inner.trim();
                    break;
                }
            }
        }
        if s == before {
            break;
        }
    }
    s
}

fn strip_task_checkbox(s: &str) -> Option<&str> {
    let rest = s
        .strip_prefix("[ ]")
        .or_else(|| s.strip_prefix("[x]"))
        .or_else(|| s.strip_prefix("[X]"))?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then_some(rest)
}

fn strip_ordered_list_marker(s: &str) -> Option<&str> {
    let digits_end = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_end == 0 {
        return None;
    }
    let after_digits = &s[digits_end..];
    let rest = after_digits
        .strip_prefix('.')
        .or_else(|| after_digits.strip_prefix(')'))?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then_some(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_and_markdown_punctuation_fall_back_to_file_name() {
        for raw in [
            "",
            "   \n\t\n",
            "``",
            "` `",
            "```",
            "```rust",
            "~~~python",
            "# ",
            "###   ",
            "# ``",
            "# **``**",
            "- ",
            "* ",
            "+ ",
            "- [ ] ",
            "- [x] ",
            "> ",
            "> > ",
            "---",
            "***",
            "___",
            "1. ",
            "2) ",
            "...",
            "| --- | --- |",
            "[]()",
            "**",
        ] {
            assert_eq!(label(raw), None, "expected None for {raw:?}");
        }
    }

    #[test]
    fn skips_punctuation_only_lines_and_extracts_readable_heading_or_text() {
        assert_eq!(label("\n\n## Plan: Q4 \nrest").as_deref(), Some("Plan: Q4"));
        assert_eq!(label("## Plan: Q4 ##").as_deref(), Some("Plan: Q4"));
        assert_eq!(label("``\nReal title").as_deref(), Some("Real title"));
        assert_eq!(
            label("```\nLantern Report\n```\n").as_deref(),
            Some("Lantern Report")
        );
        assert_eq!(
            label("# ``\n- \n> \nActual note").as_deref(),
            Some("Actual note")
        );
        assert_eq!(label("- Buy milk").as_deref(), Some("Buy milk"));
        assert_eq!(label("- [ ] Ship fix").as_deref(), Some("Ship fix"));
        assert_eq!(label("> Quoted note").as_deref(), Some("Quoted note"));
        assert_eq!(label("1. First step").as_deref(), Some("First step"));
        assert_eq!(label("**Bold heading**").as_deref(), Some("Bold heading"));
        assert_eq!(label("`inline code`").as_deref(), Some("inline code"));
        assert_eq!(label("_italic text_").as_deref(), Some("italic text"));
        assert_eq!(label("~~old title~~").as_deref(), Some("old title"));
        assert_eq!(
            label("**foo** and **bar**").as_deref(),
            Some("**foo** and **bar**")
        );
        assert_eq!(label("2026.12.06").as_deref(), Some("2026.12.06"));
        assert_eq!(label("Привет мир").as_deref(), Some("Привет мир"));
        assert_eq!(label("日本語のメモ").as_deref(), Some("日本語のメモ"));
    }

    #[test]
    fn truncates_long_lines_at_sixty_characters() {
        let exact = "x".repeat(60);
        assert_eq!(
            label(&format!("{exact}   ")).as_deref(),
            Some(exact.as_str())
        );
        let long = "x".repeat(100);
        assert_eq!(label(&long).as_deref(), Some(format!("{exact}…").as_str()));
    }
}
