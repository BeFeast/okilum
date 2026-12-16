//! User insertion policy only. Never apply to loading, IME or history replay.
use std::borrow::Cow;

/// First LF determines the document style. A standalone CR remains ordinary data.
/// Empty/single-line documents default to LF; mixed files are not rewritten.
pub(super) fn delimiter(bytes: impl IntoIterator<Item = u8>) -> &'static str {
    let mut previous = None;
    for byte in bytes {
        if byte == b'\n' {
            return if previous == Some(b'\r') {
                "\r\n"
            } else {
                "\n"
            };
        }
        previous = Some(byte);
    }
    "\n"
}

pub(super) fn normalize<'a>(text: &'a str, newline: &str) -> Cow<'a, str> {
    let bytes = text.as_bytes();
    let mismatched = bytes
        .iter()
        .enumerate()
        .any(|(i, b)| *b == b'\n' && (i > 0 && bytes[i - 1] == b'\r') != (newline == "\r\n"));
    if !mismatched {
        return Cow::Borrowed(text);
    }
    let mut result = String::with_capacity(text.len());
    let mut start = 0;
    for (i, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            let end = if i > start && bytes[i - 1] == b'\r' {
                i - 1
            } else {
                i
            };
            result.push_str(&text[start..end]);
            result.push_str(newline);
            start = i + 1;
        }
    }
    result.push_str(&text[start..]);
    Cow::Owned(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detects_document_style_without_rewriting_mixed_input() {
        for (source, expected) in [
            ("", "\n"),
            ("שלום", "\n"),
            ("a\r\nb\n", "\r\n"),
            ("a\nb\r\n", "\n"),
            ("a\rb", "\n"),
        ] {
            assert_eq!(delimiter(source.bytes()), expected);
        }
    }
    #[test]
    fn paste_normalizes_only_line_terminators() {
        let input = "שלום\r\n😀\nЖ\rdata\r\n\n";
        assert_eq!(normalize(input, "\r\n"), "שלום\r\n😀\r\nЖ\rdata\r\n\r\n");
        assert_eq!(normalize(input, "\n"), "שלום\n😀\nЖ\rdata\n\n");
    }
    #[test]
    fn matching_and_single_line_paste_borrow() {
        for (input, newline) in [("abc", "\r\n"), ("a\r\nb", "\r\n"), ("a\nb", "\n")] {
            assert!(matches!(normalize(input, newline), Cow::Borrowed(_)));
        }
    }
    #[test]
    fn replacement_preserves_surrounding_bytes_and_undo() {
        let original = "# title\r\nשלום\r\nlast\r\n";
        let range = 9..17;
        assert_eq!(&original[range.clone()], "שלום");
        let insertion = normalize("a\nb", delimiter(original.bytes()));
        let mut edited = original.to_owned();
        edited.replace_range(range.clone(), &insertion);
        assert_eq!(edited, "# title\r\na\r\nb\r\nlast\r\n");
        edited.replace_range(range.start..range.start + insertion.len(), &original[range]);
        assert_eq!(edited.as_bytes(), original.as_bytes());
    }
}
