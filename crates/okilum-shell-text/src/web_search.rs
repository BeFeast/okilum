//! Build a Google Web Search URL from selected text across Read, Live Preview,
//! and Source views (#4555).
use std::ops::Range;

use okilum_core::{
    source_classifier::{self, decorations, Classification},
    source_projection::Projection,
};
use okilum_shell_editor::projection::SourceSnapshot;
use unicode_segmentation::UnicodeSegmentation as _;
use url::Url;

use crate::source_presentation::CachedProvider;

pub const LABEL: &str = "Search the Web";
pub const MAX_QUERY_CHARS: usize = 1000;
/// Windows and some browsers refuse longer addresses, and one Cyrillic letter
/// takes six characters of it.
const MAX_URL_BYTES: usize = 2000;
const SEARCH_BASE: &str = "https://www.google.com/search";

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

/// Build the search URL for an editor selection. `live` is `None` in Source,
/// which searches for the selected source, and in Live Preview the parse that
/// draws the note, if there is one.
///
/// Live Preview never parses here, on the UI thread, and never guesses: a part
/// of a note parsed alone can show the hidden address of a link. Without a parse
/// of exactly this text there is no search. A note beyond the parse limits is
/// drawn as source, so its visible text is the source.
pub fn editor_search_url(
    source: &SourceSnapshot,
    range: Range<usize>,
    live: Option<Option<&CachedProvider>>,
) -> Option<String> {
    let text: &str = &source.text;
    let range = clamp_char_range(text, range)?;
    let Some(parsed) = live.filter(|_| text.len() <= source_classifier::MAX_BYTES) else {
        return search_url(&text[range]);
    };
    let parsed = parsed.filter(|parsed| parsed.source().stamp == source.stamp)?;
    search_url(&parsed.visible_text(range)?)
}

/// The text of `range` with every Markdown marker concealed, from the complete
/// projection of the same revision.
pub(crate) fn visible_slice(
    classification: &Classification,
    projection: &Projection,
    range: Range<usize>,
) -> Option<String> {
    let snapshot = projection.snapshot();
    let markers = classification.decorations_for(snapshot).ok()?;
    let d_start = projection.source_to_display(snapshot, range.start).ok()?;
    let d_end = projection.source_to_display(snapshot, range.end).ok()?;
    if d_start >= d_end {
        return Some(String::new());
    }
    let display = projection.display();
    let mut hidden: Vec<Range<usize>> = markers
        .iter()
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

    fn snapshot(doc: &str) -> SourceSnapshot {
        SourceSnapshot {
            stamp: okilum_shell_editor::projection::SourceStamp {
                document: 0,
                generation: 0,
            },
            text: doc.into(),
        }
    }

    fn live_query(doc: &str, range: Range<usize>) -> Option<String> {
        let source = snapshot(doc);
        let parsed = CachedProvider::classify(source.clone());
        editor_search_url(&source, range, Some(Some(&parsed))).map(|url| decoded_query(&url))
    }

    #[test]
    fn live_preview_strips_markdown_markers_while_source_keeps_them() {
        let doc = "Alpha **bravo** *charlie* [delta](https://example.com) [[Note|Echo]] `fox`";
        assert_eq!(
            live_query(doc, 0..doc.len()).as_deref(),
            Some("Alpha bravo charlie delta Echo fox")
        );
        let source_url = editor_search_url(&snapshot(doc), 0..doc.len(), None).unwrap();
        assert_eq!(decoded_query(&source_url), doc);
    }

    #[test]
    fn live_preview_strips_list_and_quote_prefixes() {
        let doc = "# Heading\n\n- **item** one\n> *quoted* text\n- [x] done";
        assert_eq!(
            live_query(doc, 0..doc.len()).as_deref(),
            Some("Heading item one quoted text done")
        );
    }

    #[test]
    fn live_preview_selecting_only_markdown_markers_returns_none() {
        let doc = "Hello **bold** world";
        // Bytes 6..8 are the opening `**`.
        assert_eq!(live_query(doc, 6..8), None);
        // In Source mode, `**` is searched literally.
        let url = editor_search_url(&snapshot(doc), 6..8, None).unwrap();
        assert_eq!(decoded_query(&url), "**");
    }

    #[test]
    fn live_preview_without_a_parse_of_this_text_has_no_search() {
        let source = snapshot("See [label](https://private.example/secret)");
        let all = 0..source.text.len();
        assert_eq!(editor_search_url(&source, all.clone(), Some(None)), None);
        let mut older = source.clone();
        older.stamp.generation = 7;
        let parsed = CachedProvider::classify(older);
        assert_eq!(editor_search_url(&source, all, Some(Some(&parsed))), None);
    }

    #[test]
    fn hidden_address_of_a_link_is_never_searched() {
        let long = "p".repeat(24 * 1024);
        let pad = format!("{}\n", "Some words here. ".repeat(8 * 1024));
        let label = "label";
        for address in ["https://private.example/secret".to_owned(), long.clone()] {
            let link = format!("[{label}]({address}) tail");
            for before in [String::new(), "x ".repeat(64 * 1024)] {
                let doc = format!("{pad}\n{before}{link}\n\n{pad}");
                let source = snapshot(&doc);
                let parsed = CachedProvider::classify(source.clone());
                assert!(!parsed.limited());
                let query = |range: Range<usize>| {
                    editor_search_url(&source, range, Some(Some(&parsed)))
                        .map(|url| decoded_query(&url))
                };
                let at = pad.len() + 1 + before.len();
                let end = at + link.len();
                let shown = format!("{label} tail");
                assert_eq!(query(at..end), Some(shown.clone()));
                assert_eq!(query(at + 3..end), Some(shown[2..].to_owned()));
                // From inside the address, and to the end of the note.
                assert_eq!(query(at + 40..end).as_deref(), Some("tail"));
                let rest = query(at..doc.len()).unwrap();
                assert!(rest.starts_with(&format!("{shown} Some words here.")));
            }
        }
    }

    #[test]
    fn literal_link_in_a_code_block_is_searched_as_shown() {
        let doc = "```\nfirst\n\n[label](https://example.org)\n```\n";
        let at = doc.find('[').unwrap();
        let end = doc.rfind("\n```").unwrap();
        assert_eq!(
            live_query(doc, at..end).as_deref(),
            Some("[label](https://example.org)")
        );
    }

    #[test]
    fn note_beyond_the_parse_limits_is_searched_as_the_source_it_shows() {
        let doc = "**a** b\n".repeat(6000);
        let source = snapshot(&doc);
        assert!(CachedProvider::classify(source).limited());
        assert_eq!(live_query(&doc, 0..15).as_deref(), Some("**a** b **a** b"));
        // Too large for the editor to parse at all.
        let huge = "**a** b\n".repeat(source_classifier::MAX_BYTES / 8 + 1);
        let url = editor_search_url(&snapshot(&huge), 0..7, Some(None)).unwrap();
        assert_eq!(decoded_query(&url), "**a** b");
    }
}
