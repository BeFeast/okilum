//! Map LanguageTool match byte ranges in note source to rendered Reader text (#3928).
use std::ops::Range;

/// Map checked-source byte ranges onto the rendered markdown shown in Read mode.
///
/// When `original` and `rendered` are identical, ranges pass through. Otherwise
/// each matched slice is located in `rendered` at the same offset when that
/// still matches, or at the next occurrence of the same bytes.
pub fn map_ranges_to_rendered(
    original: &str,
    rendered: &str,
    ranges: impl IntoIterator<Item = Range<usize>>,
) -> Vec<Range<usize>> {
    if original == rendered {
        return ranges
            .into_iter()
            .filter(|range| is_valid_range(original, range))
            .collect();
    }
    ranges
        .into_iter()
        .filter_map(|range| map_one(original, rendered, range))
        .collect()
}

fn is_valid_range(text: &str, range: &Range<usize>) -> bool {
    range.start < range.end && range.end <= text.len()
}

fn map_one(original: &str, rendered: &str, range: Range<usize>) -> Option<Range<usize>> {
    if !is_valid_range(original, &range) {
        return None;
    }
    let piece = original.get(range.clone())?;
    if piece.is_empty() {
        return None;
    }
    if rendered.get(range.clone()) == Some(piece) {
        return Some(range);
    }
    let start = rendered.find(piece)?;
    Some(start..start + piece.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_source_passes_ranges_through() {
        let text = "This note has a speling mistake.\n";
        let start = text.find("speling").unwrap();
        let end = start + "speling".len();
        let range = start..end;
        let mapped = map_ranges_to_rendered(text, text, std::iter::once(range.clone()));
        assert_eq!(mapped, vec![range]);
    }

    #[test]
    fn heading_in_original_maps_by_word_piece() {
        let original = "# Spelling read\n\nThis note has a speling mistake.\n";
        let rendered = "Spelling read\n\nThis note has a speling mistake.\n";
        let start = original.find("speling").unwrap();
        let range = start..start + 6;
        let mapped = map_ranges_to_rendered(original, rendered, std::iter::once(range));
        assert_eq!(rendered.get(mapped[0].clone()), Some("speling"));
    }

    #[test]
    fn highlight_rewrite_finds_the_same_word() {
        let original = "==speling==\n";
        let rendered = "<mark>speling</mark>\n";
        let start = original.find("speling").unwrap();
        let range = start..start + 7;
        let mapped = map_ranges_to_rendered(original, rendered, std::iter::once(range));
        assert_eq!(rendered.get(mapped[0].clone()), Some("speling"));
    }
}
