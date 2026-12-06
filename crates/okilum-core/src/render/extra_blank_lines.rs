//! Source lines that can be omitted from a top-level block separator.

use super::{comrak_options, without_frontmatter};
use comrak::{nodes::NodeValue, parse_document, Arena};
use std::ops::Range;

#[derive(Default)]
pub struct BlankLineHints {
    pub lines: Vec<usize>,
    /// Zero-based body rows of top-level fences, excluding their delimiters.
    pub fence_bodies: Vec<Range<usize>>,
}

/// Zero-based source line numbers. Keep the first blank in each separator.
/// Require two known top-level block boundaries and a wholly blank gap between
/// them. In particular, don't infer gaps at the edges of containers or HTML.
pub fn extra_blank_lines(source: &str) -> BlankLineHints {
    let body = without_frontmatter(source);
    let mut has_pair = false;
    let mut previous_blank = false;
    for line in body.lines() {
        // Comrak accepts bare CR as a newline, but these offsets are LF/CRLF.
        if line.contains('\r') {
            return BlankLineHints::default();
        }
        let blank = is_blank(line);
        has_pair |= previous_blank && blank;
        previous_blank = blank;
    }
    if !has_pair {
        return BlankLineHints::default();
    }

    let prefix_lines = source[..source.len() - body.len()].lines().count();
    let lines: Vec<_> = body.lines().collect();
    let arena = Arena::new();
    let mut options = comrak_options();
    // The envelope has already been split, including the YAML `...` closer.
    options.extension.front_matter_delimiter = None;
    options.extension.math_dollars = true;
    let document = parse_document(&arena, body, &options);
    let mut hints = BlankLineHints::default();
    let mut previous_end = None;
    for block in document.children() {
        let data = block.data.borrow();
        let known_boundary = match &data.value {
            NodeValue::Paragraph
            | NodeValue::Heading(_)
            | NodeValue::Table(_)
            | NodeValue::ThematicBreak => true,
            NodeValue::CodeBlock(code) if code.fenced => {
                let start = data.sourcepos.start.line;
                let end = data.sourcepos.end.line.saturating_sub(1);
                if start < end {
                    hints
                        .fence_bodies
                        .push(start + prefix_lines..end + prefix_lines);
                }
                true
            }
            _ => false,
        };
        if let Some(end) = previous_end.filter(|_| known_boundary) {
            let start = data.sourcepos.start.line.saturating_sub(1);
            if let Some(gap) = lines.get(end..start) {
                if gap.len() > 1 && gap.iter().all(|line| is_blank(line)) {
                    hints
                        .lines
                        .extend((end + 1..start).map(|line| line + prefix_lines));
                }
            }
        }
        previous_end = known_boundary.then_some(data.sourcepos.end.line);
    }
    hints
}

fn is_blank(line: &str) -> bool {
    line.trim_matches([' ', '\t']).is_empty()
}

#[cfg(test)]
mod tests {
    fn extra_blank_lines(source: &str) -> Vec<usize> {
        super::extra_blank_lines(source).lines
    }

    #[test]
    fn keeps_the_first_separator_and_marks_the_rest_in_lf_and_crlf() {
        let source = "# Heading\n\nFirst\n\n \t\n| A |\n| - |\n| B |\n\n\n\nLast\n\n";
        for source in [source.to_owned(), source.replace('\n', "\r\n")] {
            assert_eq!(extra_blank_lines(&source), [4, 9, 10]);
        }
    }

    #[test]
    fn excludes_fenced_and_indented_code_and_html_content() {
        let source = "Intro\n\n\n```\ncode\n\n\nmore\n```\n\n\nAfter\n\n<script>\ncode\n\n\nmore\n</script>\n\n    code\n\n\n    more\n\nTail\n";
        assert_eq!(extra_blank_lines(source), [2, 10]);
        assert!(extra_blank_lines("Intro\n\n~~~\ncode\n\n\nmore\n").is_empty());
    }

    #[test]
    fn excludes_list_looseness_quote_boundaries_and_hidden_definitions() {
        for source in [
            "- first\n\n\n- second\n",
            "- first\n\n\n  second paragraph\n",
            "> first\n\n\n> second\n",
            "First\n\n[hidden]: /destination\n\n\nLast\n",
        ] {
            assert!(extra_blank_lines(source).is_empty(), "{source:?}");
        }
    }

    #[test]
    fn frontmatter_is_not_prose_but_its_lines_count() {
        let source = "\u{feff}---\r\nsummary: |\r\n  one\r\n\r\n\r\n  two\r\n...\r\nFirst\r\n\r\n\r\nLast\r\n";
        assert_eq!(extra_blank_lines(source), [9]);
    }
}
