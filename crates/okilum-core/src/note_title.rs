//! Display titles shared by reader labels and prepared embedded blocks.
use comrak::{nodes::NodeValue, parse_document, Arena, Options};

pub fn from_bytes(source: &[u8]) -> Option<String> {
    let (text, _) = crate::text_encoding::decode(source).ok()?;
    from_text(&text)
}

pub fn from_prefix(source: &[u8]) -> Option<String> {
    let (text, _) = crate::text_encoding::decode_prefix(source, true).ok()?;
    from_text(&text)
}

fn from_text(text: &str) -> Option<String> {
    let body = crate::render::without_frontmatter(text);
    // Fast path for the common cases: an unambiguous leading ATX `# Heading` or
    // a body that cannot contain any top-level H1 (ATX or Setext). Any inline
    // syntax, BOM, standalone CR, or later heading falls back to Comrak.
    if !body.starts_with('\u{feff}') {
        if let Some(title) = fast_leading_atx_h1(body) {
            return Some(title);
        }
        if !may_contain_h1(body) {
            return frontmatter_title(text);
        }
    }
    comrak_h1(body).or_else(|| frontmatter_title(text))
}

fn comrak_h1(body: &str) -> Option<String> {
    let arena = Arena::new();
    let document = parse_document(&arena, body, &Options::default());
    for node in document.children() {
        if !matches!(&node.data.borrow().value, NodeValue::Heading(h) if h.level == 1) {
            continue;
        }
        let mut title = String::new();
        for part in node.descendants() {
            match &part.data.borrow().value {
                NodeValue::Text(text) => title.push_str(text),
                NodeValue::Code(code) => title.push_str(&code.literal),
                NodeValue::SoftBreak | NodeValue::LineBreak => title.push(' '),
                _ => {}
            }
        }
        let title = collapse_whitespace(&title);
        if !title.is_empty() {
            return Some(title);
        }
    }
    None
}

fn frontmatter_title(text: &str) -> Option<String> {
    let yaml = crate::properties::frontmatter_block(text)?;
    let metadata: serde_yaml::Value = serde_yaml::from_str(yaml).ok()?;
    let title = metadata.get("title")?.as_str()?;
    let title = collapse_whitespace(title);
    (!title.is_empty()).then_some(title)
}

fn collapse_whitespace(text: &str) -> String {
    let bytes = text.as_bytes();
    let already_clean = !bytes.is_empty()
        && bytes[0] != b' '
        && bytes[bytes.len() - 1] != b' '
        && !bytes.windows(2).any(|w| w == b"  ")
        && text.chars().all(|c| c == ' ' || !c.is_whitespace());
    if already_clean {
        text.to_owned()
    } else {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

/// Extract the first non-blank line as a plain ATX H1 when CommonMark guarantees
/// no inline markup, escapes, entities, closing `#` sequence, or line-ending quirks.
fn fast_leading_atx_h1(body: &str) -> Option<String> {
    for raw_line in body.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.bytes().any(|b| b == b'\r') {
            return None;
        }
        if line.bytes().all(|b| b == b' ' || b == b'\t') {
            continue;
        }
        let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
        if leading_spaces > 3 {
            return None;
        }
        let rest = &line[leading_spaces..];
        let after_hash = rest
            .strip_prefix("# ")
            .or_else(|| rest.strip_prefix("#\t"))?;
        let trimmed = after_hash.trim_matches(|c| c == ' ' || c == '\t');
        if trimmed.is_empty()
            || trimmed.bytes().any(|b| {
                matches!(
                    b,
                    b'\\' | b'`' | b'*' | b'_' | b'[' | b']' | b'!' | b'<' | b'>' | b'&' | b'#' | 0
                )
            })
        {
            return None;
        }
        let title = collapse_whitespace(trimmed);
        return (!title.is_empty()).then_some(title);
    }
    None
}

/// Conservative scan: returns `false` only when no line in `body` can form a
/// top-level CommonMark ATX H1 (`# ...`) or Setext H1 underline (`===`).
fn may_contain_h1(body: &str) -> bool {
    for raw_line in body.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.bytes().any(|b| b == b'\r') {
            return true;
        }
        let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
        if leading_spaces > 3 {
            continue;
        }
        let rest = &line[leading_spaces..];
        if rest == "#" || rest.starts_with("# ") || rest.starts_with("#\t") {
            return true;
        }
        if rest.starts_with('=') {
            let after_eq = rest.trim_start_matches('=');
            if after_eq.bytes().all(|b| b == b' ' || b == b'\t') {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference_from_bytes(source: &[u8]) -> Option<String> {
        let (text, _) = crate::text_encoding::decode(source).ok()?;
        let body = crate::render::without_frontmatter(&text);
        comrak_h1(body).or_else(|| frontmatter_title(&text))
    }

    #[test]
    fn first_body_h1_precedes_frontmatter_and_skips_code_and_quotes() {
        let source = b"---\ntitle: Legacy\n---\n~~~md\n# Not a title\n~~~\n> # Quoted\n\n## Section\n\n# **First** [title](target) &amp; `code` ##\n# Later\n";
        assert_eq!(from_bytes(source).as_deref(), Some("First title & code"));
        assert_eq!(
            from_bytes(b"Setext title\n===\n").as_deref(),
            Some("Setext title")
        );
    }

    #[test]
    fn frontmatter_title_is_a_scalar_string_and_plain_notes_fall_back() {
        for source in [
            "---\ntitle: 'Legacy: title'\n---\nBody",
            "\u{feff}---\r\ntitle: \"Legacy: title\"\r\n---\r\nBody",
        ] {
            assert_eq!(
                from_bytes(source.as_bytes()).as_deref(),
                Some("Legacy: title")
            );
        }
        for source in [
            "Body",
            "---\ntitle: 123\n---\nBody",
            "---\ntitle: []\n---\nBody",
            "---\ntitle: ''\n---\nBody",
        ] {
            assert_eq!(from_bytes(source.as_bytes()), None);
        }
        assert_eq!(
            from_bytes(b"---\ntitle: [broken\n---\n# Valid body\n").as_deref(),
            Some("Valid body")
        );
    }

    #[test]
    fn large_note_titles_match_the_comrak_reference() {
        let padding = "## Section\n\nOrdinary prose.\n\n".repeat(900);
        for (raw, expected) in [
            (padding.clone(), None),
            (
                format!("---\ntitle: Metadata\n---\n{padding}"),
                Some("Metadata"),
            ),
            (
                format!("\u{feff}# BOM heading\n\n{padding}"),
                Some("BOM heading"),
            ),
            (format!("{padding}\r# CR heading\r"), Some("CR heading")),
            (
                format!("{padding}Setext heading\n===\n"),
                Some("Setext heading"),
            ),
            (format!("{padding}# Late heading\n"), Some("Late heading")),
        ] {
            let original = reference_from_bytes(raw.as_bytes());
            assert_eq!(original.as_deref(), expected);
            assert_eq!(from_bytes(raw.as_bytes()), original);
        }
    }

    #[test]
    fn fast_paths_match_comrak_reference_across_markdown_edge_cases() {
        let cases: &[&[u8]] = &[
            b"",
            b"   \n\t\n",
            b"# Simple title\nBody\n",
            b"\n  \n   # Indented 3 spaces   \r\nNext\r\n",
            b"    # Indented 4 spaces is code\n",
            b"\t# Tab indented is code\n",
            b"#\tTab after hash\n",
            b"#   \n# Second heading\n",
            b"# \xc2\xa0\n# After NBSP empty heading\n",
            b"# Multi   space\t title \xc2\xa0 end\n",
            b"# Trailing hash ##\n",
            b"# Issue #123 in heading\n",
            b"# Escaped \\*stars\\*\n",
            b"# Entity &amp; &copy;\n",
            b"# Inline `code` and **bold** and _em_\n",
            b"# Link [text][ref]\n\n[ref]: https://example.com\n",
            b"# Raw <em>html</em>\n",
            b"# Nul \0 byte\n",
            b"\xef\xbb\xbf# BOM before heading\n",
            b"# Classic Mac\rSecond line\r",
            b"Intro paragraph\n\n# Later ATX heading\n",
            b"Setext\n   ===  \n",
            b"Not setext\n    ===\n",
            b"---\ntitle: Frontmatter only\n---\n## Subtitle\n\nParagraph\n",
            b"---\ntitle: Frontmatter wins over code\n---\n```\n# Inside fence\n```\n",
            b"---\ntitle: Frontmatter loses to H1\n---\n# Heading wins\n",
            b"---\ntitle: Frontmatter loses to setext\n---\nHeading\n===\n",
            b"---\ntitle:   Spaced   title  \n---\nBody without h1\n",
            b"# Cyrillic \xd0\x97\xd0\xb0\xd0\xb3\xd0\xbe\xd0\xbb\xd0\xbe\xd0\xb2\xd0\xbe\xd0\xba 42\n",
            b"# Invalid utf8 \xff byte\n",
            b"<h1>HTML not heading</h1>\n",
            b"> # Quoted\n\n- # Listed\n",
        ];
        for &case in cases {
            assert_eq!(
                from_bytes(case),
                reference_from_bytes(case),
                "mismatch for {:?}",
                String::from_utf8_lossy(case)
            );
        }
        // Positive controls: verify the fast paths actually fire on representative inputs.
        assert_eq!(
            fast_leading_atx_h1("# Note 42\nBody").as_deref(),
            Some("Note 42")
        );
        assert!(!may_contain_h1("## Section\n\nPlain paragraph.\n"));
        assert!(may_contain_h1("Title\n===\n"));
        assert!(may_contain_h1("Intro\n# Later\n"));
    }
}
