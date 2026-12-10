//! Typed fence assistance over the existing exact-source/Undo hook (#1893).
use super::run_before;
use crate::reader_editor::lists::{self, Edit, ListEdit};
use okilum_core::source_fences;
use std::ops::Range;

/// What typing a fence character does, in the shape of the editor's typed
/// text hook result (`gpui_base::input::TypedEdit`), which the app converts.
#[derive(Debug, PartialEq, Eq)]
pub struct TypedEdit {
    /// Insert the character as typed first, as its own Undo step; `edits`
    /// and `selection` then refer to the text after it.
    pub insert_typed: bool,
    /// Exact source edits, sorted and not overlapping, applied as one step.
    pub edits: Vec<Edit>,
    /// The selection after the edits.
    pub selection: Range<usize>,
}

fn newline(text: &str) -> &'static str {
    match text.find('\n') {
        Some(at) if at > 0 && text.as_bytes()[at - 1] == b'\r' => "\r\n",
        _ => "\n",
    }
}
fn next_line(text: &str, end: usize) -> Option<(usize, &str)> {
    let start = end + text[end..].find('\n')? + 1;
    let end = lists::line_end(text, start);
    Some((start, &text[start..end]))
}

/// Insert the actual key first, then one separately undoable assistance edit.
pub fn typed(text: &str, selection: Range<usize>, ch: char) -> Option<TypedEdit> {
    if !selection.is_empty() || !matches!(ch, '`' | '~') {
        return None;
    }
    let at = selection.start;
    let run = run_before(text, at, ch as u8);
    if run < 2 {
        return None;
    }
    let end = lists::line_end(text, lists::line_start(text, at));
    if !text[at..end].trim().is_empty() {
        return None;
    }
    // Prove the proposed opener without parsing unrelated content below it.
    let candidate = format!("{}{ch}{}", &text[..at], &text[at..end]);
    let opening = source_fences::opening_line(&candidate)?;
    if opening.character != ch || opening.length != run + 1 {
        return None;
    }
    let marker = ch.to_string().repeat(run + 1);
    let closing = format!("{}{marker}", opening.continuation);
    let edit = if run == 2 {
        if next_line(text, end).is_some_and(|(_, line)| line == closing) {
            return None;
        }
        (end + 1..end + 1, format!("{}{closing}", newline(text)))
    } else {
        // Extend only an adjacent empty matching block, never a code body.
        let (start, line) = next_line(text, end)?;
        if line != format!("{}{}", opening.continuation, ch.to_string().repeat(run)) {
            return None;
        }
        let start = start + opening.continuation.len() + 1;
        (start..start + run, marker)
    };
    Some(TypedEdit {
        insert_typed: true,
        edits: vec![edit],
        selection: at + 1..at + 1,
    })
}

/// Enter at an empty block's opener continues its container, not a new item.
pub fn enter(text: &str, selection: Range<usize>) -> Option<ListEdit> {
    if !selection.is_empty() {
        return None;
    }
    let at = selection.start;
    let end = lists::line_end(text, lists::line_start(text, at));
    if at != end {
        return None;
    }
    let line = &text[lists::line_start(text, at)..end];
    if !line.contains("```") && !line.contains("~~~") {
        return None;
    }
    let opening = source_fences::opening_line(&text[..at])?;
    let (_, closing) = next_line(text, end)?;
    if closing
        != format!(
            "{}{}",
            opening.continuation,
            opening.character.to_string().repeat(opening.length)
        )
    {
        return None;
    }
    let insert = format!("{}{}", newline(text), opening.continuation);
    let caret = at + insert.len();
    Some(ListEdit {
        edits: vec![(at..at, insert)],
        selection: caret..caret,
        revert: None,
    })
}

/// Zero-flatten [`typed`] over a persistent [`okilum_core::source_projection::revision::Text`] rope.
pub fn typed_text(
    text: &okilum_core::source_projection::revision::Text,
    selection: Range<usize>,
    ch: char,
) -> Option<TypedEdit> {
    use crate::reader_editor::rope_text;
    if !selection.is_empty() || !matches!(ch, '`' | '~') {
        return None;
    }
    let at = selection.start;
    let run = rope_text::run_before(text, at, ch as u8);
    if run < 2 {
        return None;
    }
    let lstart = rope_text::line_start(text, at);
    let end = rope_text::line_end(text, lstart);
    let safe_at = at.min(end);
    let after = text.slice(safe_at..end);
    if !after.trim().is_empty() {
        return None;
    }
    // Fast bounded path: a plain top-level fence line (0..=1 spaces + fence
    // chars only) cannot belong to a blockquote, list item, footnote, or
    // indented code block, so when `can_open_top_level_fence` rules out open
    // frontmatter, HTML blocks, and open top-level fences, the opener depends
    // solely on the current line (avoiding copying a multi-megabyte prefix).
    let line_prefix = text.slice(lstart..safe_at);
    let trimmed_prefix = line_prefix.trim_start_matches(' ');
    let plain_top_level = line_prefix.len() - trimmed_prefix.len() <= 1
        && trimmed_prefix.bytes().all(|b| b == ch as u8);
    let opening = if plain_top_level && rope_text::can_open_top_level_fence(text, lstart) {
        let mut line_candidate = String::with_capacity((end - lstart) + 1);
        line_candidate.push_str(&line_prefix);
        line_candidate.push(ch);
        line_candidate.push_str(&after);
        source_fences::opening_line(&line_candidate)?
    } else {
        let mut candidate = String::with_capacity(end + 1);
        for chunk in text.rope().slice(0..safe_at).chunks() {
            candidate.push_str(chunk);
        }
        candidate.push(ch);
        candidate.push_str(&after);
        source_fences::opening_line(&candidate)?
    };
    if opening.character != ch || opening.length != run + 1 {
        return None;
    }
    let marker = ch.to_string().repeat(run + 1);
    let closing = format!("{}{marker}", opening.continuation);
    let edit = if run == 2 {
        if rope_text::next_line(text, end).is_some_and(|r| text.slice(r) == closing) {
            return None;
        }
        (
            end + 1..end + 1,
            format!("{}{closing}", rope_text::newline(text)),
        )
    } else {
        let next = rope_text::next_line(text, end)?;
        if text.slice(next.clone())
            != format!("{}{}", opening.continuation, ch.to_string().repeat(run))
        {
            return None;
        }
        let start = next.start + opening.continuation.len() + 1;
        (start..start + run, marker)
    };
    Some(TypedEdit {
        insert_typed: true,
        edits: vec![edit],
        selection: at + 1..at + 1,
    })
}

/// Zero-flatten [`enter`] over a persistent [`okilum_core::source_projection::revision::Text`] rope.
pub fn enter_text(
    text: &okilum_core::source_projection::revision::Text,
    selection: Range<usize>,
) -> Option<ListEdit> {
    use crate::reader_editor::rope_text;
    if !selection.is_empty() {
        return None;
    }
    let at = selection.start;
    let lstart = rope_text::line_start(text, at);
    let end = rope_text::line_end(text, lstart);
    if at != end {
        return None;
    }
    let line = text.slice(lstart..end);
    if !line.contains("```") && !line.contains("~~~") {
        return None;
    }
    let next = rope_text::next_line(text, end)?;
    let next_slice = text.slice(next);
    if !next_slice.contains("```") && !next_slice.contains("~~~") {
        return None;
    }
    let mut prefix = String::with_capacity(at);
    for chunk in text.rope().slice(0..at).chunks() {
        prefix.push_str(chunk);
    }
    let opening = source_fences::opening_line(&prefix)?;
    if next_slice
        != format!(
            "{}{}",
            opening.continuation,
            opening.character.to_string().repeat(opening.length)
        )
    {
        return None;
    }
    let insert = format!("{}{}", rope_text::newline(text), opening.continuation);
    let caret = at + insert.len();
    Some(ListEdit {
        edits: vec![(at..at, insert)],
        selection: caret..caret,
        revert: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn type_at(marked: &str, ch: char) -> Option<String> {
        let at = marked.find('|').unwrap();
        let mut text = marked.replacen('|', "", 1);
        let edit = typed(&text, at..at, ch)?;
        assert!(
            edit.insert_typed,
            "native typing stays its own Undo transaction"
        );
        text.insert(at, ch);
        text = lists::apply(&text, &edit.edits);
        text.insert(edit.selection.start, '|');
        Some(text)
    }

    #[test]
    fn typed_openers_close_with_exact_nested_prefixes_and_line_endings() {
        for (before, ch, after) in [
            ("``|", '`', "```|\n```"),
            ("~~|", '~', "~~~|\n~~~"),
            ("  ``|", '`', "  ```|\n  ```"),
            ("> ``|", '`', "> ```|\n> ```"),
            ("- ``|", '`', "- ```|\n  ```"),
            ("1. ``|", '`', "1. ```|\n   ```"),
            ("- [ ] Task\n  ``|", '`', "- [ ] Task\n  ```|\n  ```"),
            ("> - ``|", '`', "> - ```|\n>   ```"),
            ("- > ``|", '`', "- > ```|\n  > ```"),
            ("- [ ] Task\n  > ``|", '`', "- [ ] Task\n  > ```|\n  > ```"),
            (
                "> - [x] Task\n>   ``|",
                '`',
                "> - [x] Task\n>   ```|\n>   ```",
            ),
            ("\u{feff}``|\r\nrest", '`', "\u{feff}```|\r\n```\r\nrest"),
            (
                "before\r\n~~|\r\nrest",
                '~',
                "before\r\n~~~|\r\n~~~\r\nrest",
            ),
        ] {
            assert_eq!(type_at(before, ch).as_deref(), Some(after), "{before:?}");
        }
    }

    #[test]
    fn long_fences_extend_only_the_adjacent_empty_matching_closer() {
        assert_eq!(type_at("```|\n```", '`').as_deref(), Some("````|\n````"));
        assert_eq!(
            type_at("> ~~~|\n> ~~~", '~').as_deref(),
            Some("> ~~~~|\n> ~~~~")
        );
        for marked in ["```|\nbody\n```", "```|\n~~~", "```|\n> ```"] {
            assert_eq!(type_at(marked, '`'), None, "{marked}");
        }
    }

    #[test]
    fn closing_fences_code_body_inline_text_and_existing_closers_are_untouched() {
        for marked in [
            "```\n``|",
            "````\n``|",
            "> ```\n> ``|",
            "- ```\n  ``|",
            "text ``|",
            "``|more",
            "``|\n```",
            "---\n``|",
            "    ``|",
            "- [ ] ``|",
            "> - [x] ``|",
            "- [ ] > ``|",
        ] {
            assert_eq!(type_at(marked, '`'), None, "{marked:?}");
        }
    }

    #[test]
    fn enter_keeps_the_new_empty_block_inside_its_container() {
        for (before, after) in [
            ("```rust|\n```", "```rust\n|\n```"),
            ("- ```|\n  ```", "- ```\n  |\n  ```"),
            ("> - ~~~|\n>   ~~~", "> - ~~~\n>   |\n>   ~~~"),
            ("- > ```|\n  > ```", "- > ```\n  > |\n  > ```"),
            ("- [ ] Task\n  ```|\n  ```", "- [ ] Task\n  ```\n  |\n  ```"),
        ] {
            let at = before.find('|').unwrap();
            let text = before.replacen('|', "", 1);
            let edit = enter(&text, at..at).unwrap();
            let mut actual = lists::apply(&text, &edit.edits);
            actual.insert(edit.selection.start, '|');
            assert_eq!(actual, after);
        }
    }

    #[test]
    fn typed_text_matches_str_typed_across_containers_and_blocks() {
        for (marked, ch) in [
            ("``|", '`'),
            (" ``|", '`'),
            ("  ``|", '`'),
            ("    ``|", '`'),
            ("> ```\n> ``|", '`'),
            ("- ```\n  ``|", '`'),
            ("- item\n    ``|", '`'),
            ("```foo`bar\n```\n``|", '`'),
            ("<!--\n``|", '`'),
            ("+++\ntitle = 'x'\n```\n+++\n``|", '`'),
            ("+++\n``|", '`'),
            ("---\n``|", '`'),
            ("---\na: 1\n---\n``|", '`'),
            ("```\ncode\n```\n``|", '`'),
            ("~~~\ncode\n~~~\n~~|", '~'),
            ("```\n``|", '`'),
            ("> - ``|", '`'),
            ("- [ ] Task\n  ``|", '`'),
        ] {
            let at = marked.find('|').unwrap();
            let src = marked.replacen('|', "", 1);
            let rope = okilum_core::source_projection::revision::Text::from("").replace(0..0, &src);
            assert_eq!(
                typed_text(&rope, at..at, ch),
                typed(&src, at..at, ch),
                "mismatch for {marked:?}"
            );
        }
    }
}
