use crate::prelude::*;
use gpui_component::input::{EditorState, InputEditsEvent};
use gpui_component::Rope;
use std::cell::{Cell, RefCell};

/// Shared by background pastes started in one editor so concurrent jobs at the
/// same spot keep the order in which Paste was pressed.
#[derive(Default)]
pub struct PasteOrder {
    next: Cell<u64>,
    /// Recent `(document_revision, paste_number)` receipts written by
    /// background pastes in this editor.
    inserted: RefCell<Vec<(u64, u64)>>,
}

impl PasteOrder {
    fn next_number(&self) -> u64 {
        let number = self.next.get() + 1;
        self.next.set(number);
        number
    }

    fn record_inserted(&self, revision: u64, number: u64) {
        let mut inserted = self.inserted.borrow_mut();
        if inserted.len() >= 32 {
            inserted.drain(..16);
        }
        inserted.push((revision, number));
    }

    fn inserted_number(&self, revision: u64) -> Option<u64> {
        self.inserted
            .borrow()
            .iter()
            .rev()
            .find_map(|&(rev, number)| (rev == revision).then_some(number))
    }
}

/// Resolved placement of a pending background file/image paste.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Exact byte offset in the current document.
    Exact(usize),
    /// Exact byte offset where typed text on an otherwise empty line prefix
    /// requires the link to sit on its own line (e.g. before a heading or list).
    OwnLine(usize),
    /// Fall back to `Anchor::locate` (identical to `main`).
    Search,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tracked {
    Exact { at: usize, typed: bool },
    Search,
}

/// Pure edit-tracking state machine for a single pending background paste.
///
/// Tracks an exact byte offset only across unambiguous edits:
/// - insertions anywhere,
/// - deletions and replacements that do not touch the offset,
/// - deleting a single character adjacent to the offset,
/// - an earlier paste from the same [`PasteOrder`].
///
/// Everything else (deleting >= 2 characters touching the offset, any
/// replacement touching or spanning the offset, Undo/Redo, IME, reload)
/// permanently hands off to [`Place::Search`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Tracker {
    number: u64,
    state: Tracked,
}

impl Tracker {
    pub(crate) fn new(number: u64, initial_at: Option<usize>) -> Self {
        let state = match initial_at {
            Some(at) => Tracked::Exact { at, typed: false },
            None => Tracked::Search,
        };
        Self { number, state }
    }

    pub(crate) fn is_search(&self) -> bool {
        matches!(self.state, Tracked::Search)
    }

    pub(crate) fn drop_to_search(&mut self) {
        self.state = Tracked::Search;
    }

    fn touches_adjacent_deletion(&self, start: usize, end: usize, new: usize) -> bool {
        start < end
            && new == start
            && matches!(self.state, Tracked::Exact { at, .. } if end == at || start == at)
    }

    pub(crate) fn apply_edit(
        &mut self,
        start: usize,
        end: usize,
        new: usize,
        removed_chars: usize,
        written_paste: Option<u64>,
    ) {
        let Tracked::Exact { at, typed } = &mut self.state else {
            return;
        };
        let cur = *at;
        if start == end && new > start {
            // Pure insertion anywhere.
            if end < cur {
                *at = cur + (new - start);
            } else if end == cur {
                match written_paste {
                    Some(earlier) if earlier < self.number => *at = new,
                    Some(_) => {}
                    None => *typed = true,
                }
            }
        } else if start < end && new == start {
            // Pure deletion.
            if end < cur {
                *at = cur - (end - start);
            } else if start > cur {
                // Strictly after `cur`.
            } else if (end == cur || start == cur) && removed_chars == 1 {
                // Single-character deletion adjacent to `cur`.
                if end == cur {
                    *at = start;
                }
            } else {
                // Deleting >= 2 characters touching `cur` or spanning `cur`.
                self.state = Tracked::Search;
            }
        } else if start < end && new > start {
            // Replacement.
            if end < cur {
                *at = cur - end + new;
            } else if start > cur {
                // Strictly after `cur`.
            } else {
                // Replacement touching or spanning `cur`.
                self.state = Tracked::Search;
            }
        }
    }

    pub(crate) fn resolve(&self, text: &str) -> Place {
        match self.state {
            Tracked::Search => Place::Search,
            Tracked::Exact { at, typed } => {
                if at > text.len() || !text.is_char_boundary(at) {
                    return Place::Search;
                }
                if typed && is_empty_line_prefix(text, at) {
                    Place::OwnLine(at)
                } else {
                    Place::Exact(at)
                }
            }
        }
    }
}

fn is_empty_line_prefix(text: &str, at: usize) -> bool {
    let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    text[line_start..at]
        .trim_start_matches([' ', '\t', '>'])
        .trim()
        .is_empty()
}

struct LiveState {
    revision: u64,
    rope: Rope,
    tracker: Tracker,
}

/// Subscriptions live exactly as long as the background job. No text or
/// history entries are created while a copy is pending.
pub struct CopyPlace {
    order: Rc<PasteOrder>,
    number: u64,
    live: Rc<RefCell<LiveState>>,
    _watch: [Subscription; 2],
}

impl CopyPlace {
    pub fn start(
        input: &Entity<EditorState>,
        order: Rc<PasteOrder>,
        track: bool,
        cx: &mut App,
    ) -> Rc<Self> {
        let state = input.read(cx);
        let initial_at = state
            .last_exact_paste_active_range()
            .filter(|_| track && !state.is_composition_active(cx))
            .map(|range| range.start);
        let number = order.next_number();
        let live = Rc::new(RefCell::new(LiveState {
            revision: state.document_revision(),
            rope: state.text().clone(),
            tracker: Tracker::new(number, initial_at),
        }));

        let live_edits = live.clone();
        let sequence = order.clone();
        let edits = cx.subscribe(input, move |input, event: &InputEditsEvent, cx| {
            let mut live = live_edits.borrow_mut();
            if event.is_history_replay()
                || event.edits().is_empty()
                || input.read(cx).is_composition_active(cx)
            {
                live.tracker.drop_to_search();
                for (_, after) in event.edits() {
                    live.revision = live.revision.wrapping_add(1);
                    live.rope = after.clone();
                }
                return;
            }
            for (edit, after) in event.edits() {
                live.revision = live.revision.wrapping_add(1);
                if live.tracker.is_search() {
                    live.rope = after.clone();
                    continue;
                }
                let (start, end, new) = (edit.start_byte, edit.old_end_byte, edit.new_end_byte);
                let bounds_ok = start <= end
                    && end <= live.rope.len()
                    && start <= new
                    && new <= after.len()
                    && live.rope.is_char_boundary(start)
                    && live.rope.is_char_boundary(end)
                    && after.is_char_boundary(start)
                    && after.is_char_boundary(new);
                if !bounds_ok {
                    live.tracker.drop_to_search();
                    live.rope = after.clone();
                    continue;
                }
                let removed_chars = if live.tracker.touches_adjacent_deletion(start, end, new) {
                    live.rope.slice(start..end).chars().count()
                } else {
                    0
                };
                let written = sequence.inserted_number(live.revision);
                live.tracker
                    .apply_edit(start, end, new, removed_chars, written);
                live.rope = after.clone();
            }
        });

        let live_marked = live.clone();
        let marked = cx.observe(input, move |input, cx| {
            if input.read(cx).is_composition_active(cx) {
                live_marked.borrow_mut().tracker.drop_to_search();
            }
        });

        Rc::new(Self {
            order,
            number,
            live,
            _watch: [edits, marked],
        })
    }

    pub fn resolve(&self, state: &EditorState, text: &str, cx: &App) -> Place {
        // Silent replacements (reload, IME preedit) advance the revision
        // without a corresponding receipt. That gap never closes.
        let live = self.live.borrow();
        if live.revision != state.document_revision() || state.is_composition_active(cx) {
            return Place::Search;
        }
        live.tracker.resolve(text)
    }

    /// Last document revision accounted for by this tracker.
    pub fn tracked_revision(&self) -> u64 {
        self.live.borrow().revision
    }

    /// Record the revision produced when this job inserted its result into the
    /// editor. GPUI delivers `InputEditsEvent` after the window update, so
    /// sibling jobs can identify this insertion by its resulting revision.
    pub fn inserted(&self, state: &EditorState) {
        self.order
            .record_inserted(state.document_revision(), self.number);
    }
}

#[cfg(test)]
mod tests {
    use super::{Place, Tracker};

    fn apply(doc: &mut String, tracker: &mut Tracker, start: usize, end: usize, insert: &str) {
        let removed_chars = doc[start..end].chars().count();
        doc.replace_range(start..end, insert);
        tracker.apply_edit(start, end, start + insert.len(), removed_chars, None);
    }

    #[test]
    fn unambiguous_edits_track_exact_offset() {
        let mut doc = "Hi\nNext".to_string();
        let mut tracker = Tracker::new(1, Some(2));
        // Insert before offset
        apply(&mut doc, &mut tracker, 0, 0, "PRE ");
        assert_eq!(tracker.resolve(&doc), Place::Exact(6));
        // Type at offset
        apply(&mut doc, &mut tracker, 6, 6, "X");
        assert_eq!(tracker.resolve(&doc), Place::Exact(6));
        // Replace strictly after offset
        let tail = doc.len();
        apply(&mut doc, &mut tracker, tail - 4, tail, "After");
        assert_eq!(tracker.resolve(&doc), Place::Exact(6));
        // Single-char Backspace adjacent to offset
        apply(&mut doc, &mut tracker, 5, 6, "");
        assert_eq!(tracker.resolve(&doc), Place::Exact(5));
        // Single-char Forward-Delete adjacent to offset
        apply(&mut doc, &mut tracker, 5, 6, "");
        assert_eq!(tracker.resolve(&doc), Place::Exact(5));
    }

    #[test]
    fn multi_char_deletion_or_replacement_touching_offset_hands_off_to_search() {
        // Deleting a whole word (>= 2 chars) adjacent to offset -> Search
        let mut doc = "Hello world\nOther".to_string();
        let mut t1 = Tracker::new(1, Some(11));
        apply(&mut doc, &mut t1, 6, 11, "");
        assert_eq!(t1.resolve(&doc), Place::Search);
        // Later pasting the same word elsewhere stays Search (never jumps)
        let end = doc.len();
        apply(&mut doc, &mut t1, end, end, "world");
        assert_eq!(t1.resolve(&doc), Place::Search);

        // Deletion spanning offset -> Search
        let mut doc2 = "alpha\nbeta\ngamma".to_string();
        let mut t2 = Tracker::new(1, Some(8));
        apply(&mut doc2, &mut t2, 6, 11, "");
        assert_eq!(t2.resolve(&doc2), Place::Search);

        // Replacement touching offset -> Search
        let mut doc3 = "alpha beta".to_string();
        let mut t3 = Tracker::new(1, Some(5));
        apply(&mut doc3, &mut t3, 3, 5, "HA");
        assert_eq!(t3.resolve(&doc3), Place::Search);

        // Replacement spanning offset -> Search
        let mut doc4 = "alpha beta".to_string();
        let mut t4 = Tracker::new(1, Some(5));
        apply(&mut doc4, &mut t4, 4, 7, "XYZ");
        assert_eq!(t4.resolve(&doc4), Place::Search);
    }

    #[test]
    fn empty_or_indented_line_prefix_with_typed_text_returns_own_line() {
        for prefix in ["", "  ", "\t", "> ", "> > "] {
            let mut doc = format!("{prefix}\nNext");
            let at = prefix.len();
            let mut tracker = Tracker::new(1, Some(at));
            apply(&mut doc, &mut tracker, at, at, "## Trip");
            assert_eq!(
                tracker.resolve(&doc),
                Place::OwnLine(at),
                "prefix={prefix:?}"
            );
        }
    }
}
