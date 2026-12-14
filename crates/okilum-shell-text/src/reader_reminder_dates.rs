//! Bounded date lookup around a hit or caret for "Remind me on…" (#724,
//! epic #3241): only a date span containing the actual hit, never a nearby one.
use okilum_core::reminder_dates;

/// A selection longer than this cannot be a date, so it is never read out of
/// the document.
pub const MAX_DATE_BYTES: usize = 96;

/// Resolve only a date span containing the actual UTF-8 hit, never a nearby date.
/// Bound the work to this line and at most three words (the date grammar).
pub fn date_at(
    text: &str,
    offset: usize,
    now: time::Date,
) -> Option<(std::ops::Range<usize>, time::Date)> {
    if !text.is_char_boundary(offset) || offset >= text.len() {
        return None;
    }
    let mut start = offset.saturating_sub(MAX_DATE_BYTES);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let mut end = text.len().min(offset.saturating_add(MAX_DATE_BYTES));
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    start = text[start..offset]
        .rfind('\n')
        .map_or(start, |at| start + at + 1);
    end = text[offset..end].find('\n').map_or(end, |at| offset + at);
    let mut words = Vec::new();
    let mut clipped = Vec::new();
    let mut at = start;
    for word in text[start..end].split_inclusive(char::is_whitespace) {
        let trimmed = word.trim_matches(|c: char| !c.is_alphanumeric());
        // The bounded window must not turn part of a longer token into a date.
        let continues_left = at == start
            && start > 0
            && text[..start]
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_whitespace());
        let continues_right = at + word.len() == end
            && end < text.len()
            && text[end..]
                .chars()
                .next()
                .is_some_and(|c| !c.is_whitespace());
        if !trimmed.is_empty() {
            let left = at + word.find(trimmed)?;
            // Ignore distant words without copying the document or scanning candidates there.
            if left <= offset.saturating_add(MAX_DATE_BYTES)
                && left + trimmed.len() + MAX_DATE_BYTES >= offset
            {
                let range = left..left + trimmed.len();
                if continues_left || continues_right {
                    clipped.push(range.clone());
                }
                words.push(range);
            }
        }
        at += word.len();
    }
    let hit = words.iter().position(|word| word.contains(&offset))?;
    let mut found = None;
    for first in hit.saturating_sub(2)..=hit {
        for last in hit..words.len().min(first + 3) {
            let range = words[first].start..words[last].end;
            if range.len() > MAX_DATE_BYTES
                || clipped
                    .iter()
                    .any(|part| range.start < part.end && part.start < range.end)
            {
                continue;
            }
            // A numeric year belongs to the date, even when it is invalid.
            // Do not silently reinterpret "1 November 20277" as next November.
            if words
                .get(last + 1)
                .is_some_and(|next| text[next.clone()].chars().all(|c| c.is_ascii_digit()))
            {
                continue;
            }
            if let Some(date) = reminder_dates::parse(&text[range.clone()], now) {
                if found
                    .as_ref()
                    .is_some_and(|(_, old_date)| *old_date != date)
                {
                    // A hit shared by different dates has no unambiguous intent.
                    return None;
                }
                if found
                    .as_ref()
                    .is_none_or(|(old, _): &(std::ops::Range<usize>, time::Date)| {
                        range.len() > old.len()
                    })
                {
                    found = Some((range, date));
                }
            }
        }
    }
    found
}

/// The caret's date in the editor source, read from a bounded window of the
/// Rope around the caret: the document is never flattened for this.
pub fn date_at_caret(
    text: &gpui_component::input::projection::SourceText,
    caret: usize,
    now: time::Date,
) -> Option<(String, time::Date)> {
    if !text.is_char_boundary(caret) {
        return None;
    }
    // Wider than `date_at`'s own bound, so its token-clipping checks see the
    // characters just outside it.
    let reach = 2 * MAX_DATE_BYTES;
    let mut start = caret.saturating_sub(reach);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let mut end = text.len().min(caret.saturating_add(reach));
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let window = text.rope().slice(start..end).to_string();
    let (range, date) = date_at(&window, caret - start, now)?;
    Some((window[range].to_owned(), date))
}
