//! Pure prepared-link navigation copy helpers below the okilum app crate (#315, epic #3241).

/// The chooser's question: files are files, not documents (#315).
pub fn ambiguous_notice(candidates: &[String]) -> &'static str {
    if !candidates.is_empty()
        && candidates
            .iter()
            .all(|path| !path.to_lowercase().ends_with(".md"))
    {
        "This link matches several files. Choose one."
    } else {
        "This document link is ambiguous. Choose its destination."
    }
}

#[cfg(test)]
mod ambiguous_notice_tests {
    use super::*;

    #[test]
    fn ambiguous_files_are_called_files() {
        let files = ["a/shared.csv".to_owned(), "b/shared.csv".to_owned()];
        assert_eq!(
            ambiguous_notice(&files),
            "This link matches several files. Choose one."
        );
        // Positive control: notes keep the document wording.
        let notes = ["a/n.md".to_owned(), "b/N.MD".to_owned()];
        assert_eq!(
            ambiguous_notice(&notes),
            "This document link is ambiguous. Choose its destination."
        );
        assert_eq!(
            ambiguous_notice(&[]),
            "This document link is ambiguous. Choose its destination."
        );
    }
}
