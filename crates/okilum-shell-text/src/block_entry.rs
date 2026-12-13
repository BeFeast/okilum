//! Pure adjacency and caret-placement rules for opening/closing rendered Live
//! Preview blocks from the keyboard (#1642, epic #3241).
use gpui_component::input::projection::{SourceSnapshot, SourceStamp};
use std::ops::Range;

/// A rendered block the keyboard returned to: Enter or F2 opens it while the
/// caret stays at `caret` in the same source revision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockFocus {
    pub stamp: SourceStamp,
    pub block: Range<usize>,
    pub caret: usize,
}

/// A block opened from the keyboard, and where the caret was: Esc returns it
/// there while the source is unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenedBlock {
    pub stamp: SourceStamp,
    pub block: Range<usize>,
    pub caret: usize,
}

/// The rendered block next to a collapsed caret at `caret`: one that does
/// not touch it, with only whitespace between them. The nearer one wins; at
/// an equal distance, the one below.
pub fn block_next_to(text: &str, blocks: &[Range<usize>], caret: usize) -> Option<Range<usize>> {
    block_next_to_where(blocks, caret, |range| {
        text.get(range)
            .is_some_and(|gap| gap.chars().all(char::is_whitespace))
    })
}

pub fn block_next_to_source(
    source: &SourceSnapshot,
    blocks: &[Range<usize>],
    caret: usize,
) -> Option<Range<usize>> {
    block_next_to_where(blocks, caret, |range| {
        source.text.is_char_boundary(range.start)
            && source.text.is_char_boundary(range.end)
            && source
                .text
                .rope()
                .slice(range)
                .chars()
                .all(char::is_whitespace)
    })
}

fn block_next_to_where(
    blocks: &[Range<usize>],
    caret: usize,
    blank: impl Fn(Range<usize>) -> bool,
) -> Option<Range<usize>> {
    // Check whitespace only for the nearest candidate on either side. A farther
    // candidate has the same gap as a prefix/suffix, so cannot rescue a failed
    // check. In particular, a long blank gap is never rescanned per block.
    let below = blocks
        .iter()
        .filter(|block| block.start > caret)
        .min_by_key(|block| block.start)
        .filter(|block| blank(caret..block.start));
    let above = blocks
        .iter()
        .filter(|block| block.end < caret)
        .max_by_key(|block| block.end)
        .filter(|block| blank(block.end..caret));
    match (above, below) {
        (Some(above), Some(below)) if caret - above.end < below.start - caret => Some(above),
        (_, Some(below)) => Some(below),
        (above, None) => above,
    }
    .cloned()
}

/// Where Esc leaves the caret so that `block` is drawn rendered: the start of
/// the line after it, else the end of the line before it. None when the block
/// is the whole note.
pub fn caret_outside(text: &str, block: &Range<usize>) -> Option<usize> {
    if let Some(newline) = text.get(block.end..).and_then(|rest| rest.find('\n')) {
        return Some(block.end + newline + 1);
    }
    let before = text.get(..block.start)?;
    let end = before.strip_suffix('\n')?;
    Some(end.strip_suffix('\r').unwrap_or(end).len())
}

/// Current-source return caret without flattening the note. Only the next
/// line break and the at most two bytes before the block are inspected.
pub fn caret_outside_source(source: &SourceSnapshot, block: &Range<usize>) -> Option<usize> {
    if !source.text.is_char_boundary(block.start) || !source.text.is_char_boundary(block.end) {
        return None;
    }
    let rope = source.text.rope();
    if let Some(newline) = rope.slice(block.end..).bytes().position(|b| b == b'\n') {
        return Some(block.end + newline + 1);
    }
    let before = block.start.checked_sub(1)?;
    if rope.get_byte(before) != Some(b'\n') {
        return None;
    }
    Some(
        before - usize::from(before.checked_sub(1).and_then(|at| rope.get_byte(at)) == Some(b'\r')),
    )
}

/// The rendered block whose source holds all of `selection`.
pub fn block_holding(blocks: &[Range<usize>], selection: &Range<usize>) -> Option<Range<usize>> {
    blocks
        .iter()
        .find(|block| block.start <= selection.start && selection.end <= block.end)
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn the_block_next_to_the_caret_is_across_blank_space_only() {
        let text = "para\n\n| a |\n|---|\n\nmiddle\n\n![[x.png]]\n\nend";
        let table = text.find('|').unwrap()..text.find("|---|").unwrap() + 5;
        let image = text.find("![[").unwrap()..text.find("]]").unwrap() + 2;
        let blocks = [table.clone(), image.clone()];
        let at = |needle: &str| text.find(needle).unwrap();
        // End of the paragraph above, the blank line, the line after.
        assert_eq!(block_next_to(text, &blocks, 4), Some(table.clone()));
        assert_eq!(block_next_to(text, &blocks, 5), Some(table.clone()));
        assert_eq!(
            block_next_to(text, &blocks, table.end + 1),
            Some(table.clone())
        );
        // Text between the caret and a block: not next to it.
        assert_eq!(block_next_to(text, &blocks, 2), None);
        assert_eq!(block_next_to(text, &blocks, at("middle") + 3), None);
        // At the start of `middle` the table is above across a blank line.
        assert_eq!(
            block_next_to(text, &blocks, at("middle")),
            Some(table.clone())
        );
        assert_eq!(
            block_next_to(text, &blocks, at("middle") + 6),
            Some(image.clone())
        );
        assert_eq!(block_next_to(text, &blocks, at("end")), Some(image.clone()));
        // A caret on a block's edge already shows its source.
        assert_eq!(block_next_to(text, &blocks, table.start), None);
        assert_eq!(block_next_to(text, &blocks, image.end), None);
        // Equal distance: the block below.
        let both = "| a |\n\n![[x.png]]";
        let blocks = [0..5, 7..both.len()];
        assert_eq!(block_next_to(both, &blocks, 6), Some(7..both.len()));
    }

    #[test]
    fn adjacency_keeps_unicode_boundaries_ties_and_unsorted_ranges() {
        let text = "α\r\n\u{2003}\n| a |\n\n![[x.png]]\n";
        let table = text.find('|').unwrap()..text.find('|').unwrap() + 5;
        let image = text.find('!').unwrap()..text.len() - 1;
        let blocks = [image.clone(), table.clone()];
        assert_eq!(block_next_to(text, &blocks, "α".len()), Some(table.clone()));
        assert_eq!(block_next_to(text, &blocks, 1), None);
        assert_eq!(block_next_to(text, &blocks, table.end + 1), Some(image));
        assert_eq!(block_next_to(text, &blocks, usize::MAX), None);
    }

    #[test]
    fn esc_leaves_the_caret_just_outside_the_block() {
        let text = "a\r\n| a |\r\n|---|\r\nb";
        let block = 3..text.find("|---|").unwrap() + 5;
        assert_eq!(caret_outside(text, &block), Some(text.len() - 1));
        // The block ends the note: the end of the line before it.
        let last = "top\r\n![[x.png]]";
        assert_eq!(caret_outside(last, &(5..last.len())), Some(3));
        assert_eq!(caret_outside("![[x.png]]", &(0..10)), None);
        let blocks = [3..9, 12..20];
        assert_eq!(block_holding(&blocks, &(3..9)), Some(3..9));
        assert_eq!(block_holding(&blocks, &(9..9)), Some(3..9));
        assert_eq!(block_holding(&blocks, &(8..12)), None);
        assert_eq!(block_holding(&blocks, &(10..10)), None);
    }
}
