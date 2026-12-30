//! Build a Google Web Search URL from selected text across Read, Live Preview,
//! and Source views (#4555).
use std::ops::Range;

use okilum_core::{
    source_classifier::{self, decorations, Classification},
    source_projection::{self, Active, Snapshot},
};
use okilum_shell_editor::projection::SourceSnapshot;
use unicode_segmentation::UnicodeSegmentation as _;
use url::Url;

pub const LABEL: &str = "Search the Web";
pub const MAX_QUERY_CHARS: usize = 1000;
/// Windows and some browsers refuse longer addresses, and one Cyrillic letter
/// takes six characters of it.
const MAX_URL_BYTES: usize = 2000;
const SEARCH_BASE: &str = "https://www.google.com/search";
/// The menu is built on the UI thread: classify only this much of a long note.
const CLASSIFY_BYTES: usize = 64 * 1024;
/// Otherwise only the paragraphs from the start of the selection, up to this
/// much and the end of the paragraph there: far more than a query holds.
const WINDOW_BYTES: usize = 8 * 1024;

/// Normalize selected text and build `https://www.google.com/search?q=<text>`.
///
/// Collapses line breaks, tabs, and runs of spaces into one space, trims both
/// ends, treats whitespace-only input as empty (`None`), truncates to at most
/// 1000 Unicode scalar values and a 2000-byte address without splitting a
/// grapheme cluster, and UTF-8 percent-encodes the query parameter.
pub fn search_url(selected: &str) -> Option<String> {
    let mut normalized = String::new();
    let mut space = false;
    for ch in selected.trim_start().chars() {
        // Encoding never shortens text, so twice the address limit is enough
        // and a selection of several megabytes is not read to its end.
        if normalized.len() >= 2 * MAX_URL_BYTES {
            break;
        }
        if ch.is_whitespace() {
            space = true;
            continue;
        }
        if std::mem::take(&mut space) {
            normalized.push(' ');
        }
        normalized.push(ch);
    }
    if normalized.is_empty() {
        return None;
    }

    let mut truncated = String::with_capacity(normalized.len().min(MAX_QUERY_CHARS * 4));
    let mut chars = 0usize;
    let mut url_bytes = SEARCH_BASE.len() + "?q=".len();
    for grapheme in normalized.graphemes(true) {
        let count = grapheme.chars().count();
        let encoded: usize = url::form_urlencoded::byte_serialize(grapheme.as_bytes())
            .map(str::len)
            .sum();
        if chars + count > MAX_QUERY_CHARS || url_bytes + encoded > MAX_URL_BYTES {
            break;
        }
        truncated.push_str(grapheme);
        chars += count;
        url_bytes += encoded;
    }
    let query = truncated.trim_end();
    if query.is_empty() {
        return None;
    }

    Url::parse_with_params(SEARCH_BASE, &[("q", query)])
        .ok()
        .map(String::from)
}

/// Build the search URL for an editor selection in either Live Preview
/// (visible text without Markdown syntax) or Source (exact selected source).
pub fn editor_search_url(
    source: &SourceSnapshot,
    range: Range<usize>,
    live_preview: bool,
) -> Option<String> {
    let text: &str = &source.text;
    let range = clamp_char_range(text, range)?;
    if !live_preview {
        return search_url(&text[range]);
    }
    search_url(&visible_markdown_selection(text, range))
}

/// Extract the visible text of `range` in a Markdown document by projecting
/// with no active reveal (all Markdown markers concealed).
pub fn visible_markdown_selection(source: &str, range: Range<usize>) -> String {
    let Some(range) = clamp_char_range(source, range) else {
        return String::new();
    };
    let visible = |window: &str, range: Range<usize>| {
        let snapshot = Snapshot::new("web-search", 0, window);
        visible_slice_from_classification(&source_classifier::classify(&snapshot), range)
    };
    if source.len() <= CLASSIFY_BYTES {
        if let Some(text) = visible(source, range.clone()) {
            return text;
        }
    }
    // Blank lines must not use up the window.
    let blank = source[range.clone()].len() - source[range.clone()].trim_start().len();
    let start = range.start + blank;
    let wanted = range.end.min(start + WINDOW_BYTES);
    if start >= range.end {
        return String::new();
    }
    // Whole paragraphs only: a link cut in two shows its hidden address. When
    // that is too much to parse, nothing is searched, never the raw source.
    let Some(window) = paragraphs_around(source, start, floor_char_boundary(source, wanted)) else {
        return String::new();
    };
    let end = range.end.min(window.end);
    let local = start - window.start..end - window.start;
    visible(&source[window], local).unwrap_or_default()
}

/// The paragraphs that hold `start..end`, from blank line to blank line, or
/// `None` when they are longer than [`CLASSIFY_BYTES`].
fn paragraphs_around(source: &str, start: usize, end: usize) -> Option<Range<usize>> {
    let mut first = source[..start].rfind('\n').map_or(0, |i| i + 1);
    while first > 0 {
        let previous = source[..first - 1].rfind('\n').map_or(0, |i| i + 1);
        if source[previous..first].trim().is_empty() {
            break;
        }
        first = previous;
        if end - first > CLASSIFY_BYTES {
            return None;
        }
    }
    let mut last = end;
    for line in source[end..].split_inclusive('\n') {
        // The rest of the line that holds `end` belongs to the window.
        if last > end && line.trim().is_empty() {
            break;
        }
        last += line.len();
        if last - first > CLASSIFY_BYTES {
            return None;
        }
    }
    (last - first <= CLASSIFY_BYTES).then_some(first..last)
}

pub(crate) fn visible_slice_from_classification(
    classification: &Classification,
    range: Range<usize>,
) -> Option<String> {
    let projection = source_projection::project(
        classification.snapshot(),
        classification.plan(),
        &Active::default(),
    )
    .ok()?;
    let snapshot = projection.snapshot();
    let d_start = projection.source_to_display(snapshot, range.start).ok()?;
    let d_end = projection.source_to_display(snapshot, range.end).ok()?;
    if d_start >= d_end {
        return Some(String::new());
    }
    let display = projection.display();
    let mut hidden: Vec<Range<usize>> = classification
        .decorations_for(snapshot)
        .ok()
        .into_iter()
        .flatten()
        .filter(|marker| {
            matches!(
                marker.kind,
                decorations::Kind::Unordered { .. }
                    | decorations::Kind::Quote { .. }
                    | decorations::Kind::Task { .. }
            )
        })
        .filter_map(|marker| {
            let s = projection
                .source_to_display(snapshot, marker.range.start)
                .ok()?;
            let e = projection
                .source_to_display(snapshot, marker.range.end)
                .ok()?;
            let clamped = s.max(d_start)..e.min(d_end);
            (clamped.start < clamped.end).then_some(clamped)
        })
        .collect();
    if hidden.is_empty() {
        return display.get(d_start..d_end).map(str::to_owned);
    }
    hidden.sort_by_key(|r| (r.start, r.end));
    let mut out = String::with_capacity(d_end - d_start);
    let mut cursor = d_start;
    for skip in hidden {
        if skip.start > cursor {
            if let Some(chunk) = display.get(cursor..skip.start) {
                out.push_str(chunk);
            }
        }
        cursor = cursor.max(skip.end);
    }
    if cursor < d_end {
        if let Some(chunk) = display.get(cursor..d_end) {
            out.push_str(chunk);
        }
    }
    Some(out)
}

fn clamp_char_range(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    let start = floor_char_boundary(text, range.start.min(text.len()));
    let end = floor_char_boundary(text, range.end.min(text.len()));
    (start < end).then_some(start..end)
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoded_query(url: &str) -> String {
        let parsed = Url::parse(url).expect("valid search URL");
        assert_eq!(parsed.scheme(), "https");
        assert_eq!(parsed.host_str(), Some("www.google.com"));
        assert_eq!(parsed.path(), "/search");
        let pairs: Vec<(String, String)> = parsed
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].0, "q");
        pairs[0].1.clone()
    }

    #[test]
    fn empty_and_whitespace_only_return_none() {
        assert_eq!(search_url(""), None);
        assert_eq!(search_url("   "), None);
        assert_eq!(search_url("\t\n\r\n   \u{00A0}\t"), None);
    }

    #[test]
    fn collapses_whitespace_and_trims_ends() {
        let url = search_url("  hello\t\tworld\n\r\n  from   okilum \n").unwrap();
        assert_eq!(
            url,
            "https://www.google.com/search?q=hello+world+from+okilum"
        );
        assert_eq!(decoded_query(&url), "hello world from okilum");
    }

    #[test]
    fn percent_encodes_reserved_and_special_ascii_characters() {
        let input = r#"a&b#c+d%e "quoted" 'single'"#;
        let url = search_url(input).unwrap();
        assert!(url.contains("%26"), "& must be percent-encoded: {url}");
        assert!(url.contains("%23"), "# must be percent-encoded: {url}");
        assert!(url.contains("%2B"), "+ must be percent-encoded: {url}");
        assert!(url.contains("%25"), "% must be percent-encoded: {url}");
        assert!(url.contains("%22"), "double quote must be encoded: {url}");
        assert!(url.contains("%27"), "single quote must be encoded: {url}");
        assert_eq!(decoded_query(&url), input);
    }

    #[test]
    fn percent_encodes_cyrillic_hebrew_and_emoji_as_utf8() {
        let input = "Привет שלום 🦀👨‍👩‍👧‍👦";
        let url = search_url(input).unwrap();
        assert!(url.is_ascii(), "URL must be ASCII percent-encoded: {url}");
        assert_eq!(decoded_query(&url), input);
    }

    #[test]
    fn truncates_long_text_to_1000_chars() {
        let input = "a".repeat(1500);
        let url = search_url(&input).unwrap();
        assert_eq!(decoded_query(&url).chars().count(), MAX_QUERY_CHARS);
        assert_eq!(decoded_query(&url), "a".repeat(MAX_QUERY_CHARS));
    }

    #[test]
    fn long_non_latin_text_keeps_the_address_within_the_limit() {
        for letter in ["ж", "ש", "🦀"] {
            let url = search_url(&letter.repeat(1500)).unwrap();
            assert!(url.len() <= MAX_URL_BYTES, "{}", url.len());
            assert!(url.len() > MAX_URL_BYTES - 12, "{}", url.len());
            let query = decoded_query(&url);
            assert_eq!(query, letter.repeat(query.chars().count()));
        }
    }

    #[test]
    fn long_note_is_searched_from_the_selected_lines() {
        let filler = "Filler line with **bold** text\n".repeat(5000);
        assert!(filler.len() > CLASSIFY_BYTES);
        let doc = format!("{filler}Alpha **bravo** delta\n{filler}");
        let start = filler.len();
        let end = start + "Alpha **bravo** delta".len();
        assert_eq!(
            visible_markdown_selection(&doc, start..end),
            "Alpha bravo delta"
        );
        // Selecting everything still gives a query from the beginning.
        let all = visible_markdown_selection(&doc, 0..doc.len());
        assert!(all.starts_with("Filler line with bold text"));

        // So does a note small enough to classify whole but too dense for it.
        let dense = "**a** b\n\n".repeat(6000);
        assert!(dense.len() <= CLASSIFY_BYTES);
        let all = visible_markdown_selection(&dense, 0..dense.len());
        assert!(
            all.starts_with("a b\n\na b"),
            "{:?}",
            &all[..all.len().min(40)]
        );
    }

    #[test]
    fn hidden_address_of_a_link_is_never_searched() {
        let long = "p".repeat(3 * WINDOW_BYTES);
        let pad = "Some words here.\n".repeat(CLASSIFY_BYTES / 8);
        for (label, address) in [
            ("label", "https://private.example/secret".to_owned()),
            ("label", format!("https://private.example/{long}")),
            ("two\nlines", format!("https://private.example/{long}")),
        ] {
            let link = format!("[{label}]({address}) tail");
            for before in [
                String::new(),
                "x ".repeat(3000),
                "x ".repeat(CLASSIFY_BYTES),
            ] {
                let doc = format!("{pad}\n{before}{link}\n\n{pad}");
                let from = pad.len() + 1;
                let at = from + before.len();
                let end = at + link.len();
                // From the paragraph, the link, inside the label and inside the
                // address; to the end of the link and of the note.
                for start in [from, at, at + 2, at + 7, at + 40] {
                    for stop in [end, doc.len()] {
                        let text = visible_markdown_selection(&doc, start..stop);
                        assert!(
                            !text.contains("private") && !text.contains("ppp"),
                            "{label:?} {} {}: {:?}",
                            before.len(),
                            start - from,
                            &text[..text.len().min(80)]
                        );
                    }
                }
            }
            // The usual size is still found.
            let doc = format!("{pad}\nSee {link}\n\n{pad}");
            let at = pad.len() + 1;
            let text = visible_markdown_selection(&doc, at..at + 4 + link.len());
            assert_eq!(text, format!("See {label} tail"));
        }
    }

    #[test]
    fn blank_lines_before_the_text_do_not_hide_it() {
        let doc = format!("{}First **words**\nmore", "\n".repeat(2 * CLASSIFY_BYTES));
        assert_eq!(
            visible_markdown_selection(&doc, 0..doc.len()),
            "First words\nmore"
        );
    }

    #[test]
    fn huge_selection_gives_the_same_query_as_its_beginning() {
        for unit in ["word ", "слово ", "нет\n\n", "x"] {
            let huge = unit.repeat(1_000_000);
            let short = unit.repeat(2_000);
            assert_eq!(search_url(&huge), search_url(&short), "{unit:?}");
        }
    }

    #[test]
    fn truncation_never_splits_grapheme_cluster() {
        // 998 ASCII 'a' + 7-char ZWJ family emoji ("👨‍👩‍👧‍👦"): 998 + 7 = 1005 > 1000.
        // Must stop before the emoji rather than splitting inside it.
        let family = "👨\u{200D}👩\u{200D}👧\u{200D}👦";
        assert_eq!(family.chars().count(), 7);
        let input = format!("{}{family}tail", "a".repeat(998));
        let url = search_url(&input).unwrap();
        let q = decoded_query(&url);
        assert_eq!(q, "a".repeat(998));
        assert!(q.chars().count() <= MAX_QUERY_CHARS);

        // Combining mark at the boundary: 999 'a' + "e\u{0301}" (2 chars -> 1001 > 1000).
        let combining = format!("{}e\u{0301}", "a".repeat(999));
        let url = search_url(&combining).unwrap();
        let q = decoded_query(&url);
        assert_eq!(q, "a".repeat(999));

        // Exactly 1000 chars ending in a complete grapheme fits whole.
        let exact = format!("{}{family}", "a".repeat(993));
        assert_eq!(exact.chars().count(), 1000);
        let url = search_url(&exact).unwrap();
        assert_eq!(decoded_query(&url), exact);
    }

    #[test]
    fn truncation_trims_trailing_space_before_cut() {
        let input = format!("{} word", "a".repeat(999));
        let url = search_url(&input).unwrap();
        assert_eq!(decoded_query(&url), "a".repeat(999));
    }

    #[test]
    fn live_preview_strips_markdown_markers_while_source_keeps_them() {
        let doc = "Alpha **bravo** *charlie* [delta](https://example.com) [[Note|Echo]] `fox`";
        let snapshot = SourceSnapshot {
            stamp: okilum_shell_editor::projection::SourceStamp {
                document: 0,
                generation: 0,
            },
            text: doc.into(),
        };
        let live_url = editor_search_url(&snapshot, 0..doc.len(), true).unwrap();
        assert_eq!(
            decoded_query(&live_url),
            "Alpha bravo charlie delta Echo fox"
        );

        let source_url = editor_search_url(&snapshot, 0..doc.len(), false).unwrap();
        assert_eq!(decoded_query(&source_url), doc);
    }

    #[test]
    fn live_preview_strips_list_and_quote_prefixes() {
        let doc = "# Heading\n\n- **item** one\n> *quoted* text\n- [x] done";
        let visible = visible_markdown_selection(doc, 0..doc.len());
        assert!(
            !visible.contains(['#', '*', '>', '-', '[']),
            "unexpected markdown marks in visible text: {visible:?}"
        );
        let snapshot = SourceSnapshot {
            stamp: okilum_shell_editor::projection::SourceStamp {
                document: 0,
                generation: 0,
            },
            text: doc.into(),
        };
        let url = editor_search_url(&snapshot, 0..doc.len(), true).unwrap();
        assert_eq!(decoded_query(&url), "Heading item one quoted text done");
    }

    #[test]
    fn live_preview_selecting_only_markdown_markers_returns_none() {
        let doc = "Hello **bold** world";
        let snapshot = SourceSnapshot {
            stamp: okilum_shell_editor::projection::SourceStamp {
                document: 0,
                generation: 0,
            },
            text: doc.into(),
        };
        // Bytes 6..8 are the opening `**`.
        assert_eq!(editor_search_url(&snapshot, 6..8, true), None);
        // In Source mode, `**` is searched literally.
        assert_eq!(
            decoded_query(&editor_search_url(&snapshot, 6..8, false).unwrap()),
            "**"
        );
    }
}
