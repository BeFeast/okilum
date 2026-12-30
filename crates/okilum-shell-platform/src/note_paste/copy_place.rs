use crate::prelude::*;
use gpui_component::input::{EditorState, InputEditsEvent};
use std::cell::Cell;

/// Shared only by file and image copies started in one editor.
#[derive(Default)]
pub struct PasteOrder {
    next: Cell<u64>,
    inserted: Cell<(u64, u64)>, // document revision and paste number
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Exact(usize),
    Deleted,
    Search,
}

/// Subscriptions live exactly as long as the background job. No text or
/// history entries are created while a copy is pending.
pub struct CopyPlace {
    order: Rc<PasteOrder>,
    number: u64,
    position: Rc<Cell<(u64, Place)>>,
    _watch: [Subscription; 2],
}

impl CopyPlace {
    pub fn start(
        input: &Entity<EditorState>,
        order: Rc<PasteOrder>,
        cx: &mut App,
    ) -> Option<Rc<Self>> {
        let state = input.read(cx);
        if state.is_composition_active(cx) {
            return None;
        }
        let at = state.last_exact_paste_active_range()?.start;
        let number = order.next.get() + 1;
        order.next.set(number);
        let position = Rc::new(Cell::new((state.document_revision(), Place::Exact(at))));
        let pos = position.clone();
        let sequence = order.clone();
        let edits = cx.subscribe(input, move |input, event: &InputEditsEvent, cx| {
            let (mut revision, mut place) = pos.get();
            if event.is_history_replay()
                || event.edits().is_empty()
                || input.read(cx).is_composition_active(cx)
            {
                place = Place::Search;
            }
            for (edit, _) in event.edits() {
                revision = revision.wrapping_add(1);
                let Place::Exact(at) = place else { continue };
                let (start, end, new) = (edit.start_byte, edit.old_end_byte, edit.new_end_byte);
                let (written, earlier) = sequence.inserted.get();
                if start < at && at < end {
                    place = if new == start {
                        Place::Deleted
                    } else {
                        Place::Search
                    };
                } else if end < at
                    || (end == at && (start < end || (written == revision && earlier < number)))
                {
                    place = Place::Exact(at - end + new);
                }
            }
            pos.set((revision, place));
        });
        let pos = position.clone();
        let marked = cx.observe(input, move |input, cx| {
            if input.read(cx).is_composition_active(cx) {
                pos.set((pos.get().0, Place::Search));
            }
        });
        Some(Rc::new(Self {
            order,
            number,
            position,
            _watch: [edits, marked],
        }))
    }

    pub fn resolve(&self, state: &EditorState, cx: &App) -> Place {
        // Silent replacements (reload, IME preedit) advance the revision
        // without a corresponding receipt. That gap never closes.
        let (revision, place) = self.position.get();
        if revision == state.document_revision() && !state.is_composition_active(cx) {
            place
        } else {
            Place::Search
        }
    }

    pub fn inserted(&self, state: &EditorState) {
        self.order
            .inserted
            .set((state.document_revision(), self.number));
    }
}
