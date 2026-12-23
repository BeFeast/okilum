//! Source-identity and source-edit helpers on Kit's `EditorState` (#3957).
//!
//! Replaces the retired `0118` Kit patch using GPUI Kit 1.0.0's public
//! `EditorState::document_revision()`, `text()`, and `replace_source_edits()`.
use crate::projection::{SourceSnapshot, SourceStamp, SourceText};
use gpui::{App, Context, Entity, Window};
use gpui_base::input::{EditorState, InputEdit, InputEditsEvent};
use ropey::Rope;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;

/// The current revision of each tracked editor, with its edit ancestry.
///
/// Kit 1.0 keeps only a `Rope` and a revision counter, so a snapshot built
/// from them is a new revision without ancestry on every call. Providers then
/// cannot remap an accepted projection across a keystroke, and two reads of
/// the same text look like different notes (#4007). The lineage is rebuilt
/// from Kit's edit receipts, each carrying the edit and the Rope right after
/// it, as the retired `0118` patch did inside the state. Rope identity is
/// checked in O(1) with `ropes_are_instances`; note bytes are never compared.
struct Lineage {
    /// `document_revision()` of `text`, when known.
    generation: Option<u64>,
    text: Option<SourceText>,
}

thread_local! {
    static LINEAGES: RefCell<HashMap<u64, Lineage>> = RefCell::new(HashMap::new());
}

fn same_rope(a: &Rope, b: &Rope) -> bool {
    ropey::extra::esoterica::ropes_are_instances(a, b)
}

/// `text` extended by the receipts it does not contain yet. `None` when the
/// receipts do not continue `text`.
fn replay(text: &SourceText, edits: &[(InputEdit, Rope)]) -> Option<SourceText> {
    let start = edits
        .iter()
        .rposition(|(_, after)| same_rope(after, text.rope()))
        .map_or(0, |at| at + 1);
    let mut text = text.clone();
    for (edit, after) in &edits[start..] {
        let old = edit.start_byte..edit.old_end_byte;
        let inserted = edit.new_end_byte.checked_sub(edit.start_byte)?;
        if old.start > old.end
            || old.end > text.len()
            || text.len() - old.len() + inserted != after.len()
        {
            return None;
        }
        text = text.edited(after.clone(), old, inserted);
    }
    Some(text)
}

/// Keep one `SourceText` per revision of `input`, with edit ancestry.
///
/// Idempotent per editor. The entry is dropped with the editor.
pub fn track_source_lineage(input: &Entity<EditorState>, cx: &mut App) {
    let document = editor_document_id(input.read(cx));
    let fresh = LINEAGES.with(|lineages| {
        let mut lineages = lineages.borrow_mut();
        if lineages.contains_key(&document) {
            return false;
        }
        lineages.insert(
            document,
            Lineage {
                generation: None,
                text: None,
            },
        );
        true
    });
    if !fresh {
        return;
    }
    // Changes that no snapshot read in between still extend the lineage when
    // their events arrive, in order.
    cx.subscribe(input, move |input, event: &InputEditsEvent, cx| {
        let state = input.read(cx);
        let Some((_, last)) = event.edits().last() else {
            return;
        };
        LINEAGES.with(|lineages| {
            let mut lineages = lineages.borrow_mut();
            let Some(lineage) = lineages.get_mut(&document) else {
                return;
            };
            let text = lineage
                .text
                .as_ref()
                .and_then(|text| replay(text, event.edits()))
                .unwrap_or_else(|| SourceText::from_rope(last.clone()));
            lineage.generation =
                same_rope(text.rope(), state.text()).then(|| state.document_revision());
            lineage.text = Some(text);
        });
    })
    .detach();
    cx.observe_release(input, move |_, _| {
        LINEAGES.with(|lineages| lineages.borrow_mut().remove(&document));
    })
    .detach();
}

/// Document identity of an `EditorState`, never reused within the process.
///
/// Not the state's address: an editor opened after another one is released can
/// get the same memory, and its stamps would match the old note's (#4178).
pub fn editor_document_id(editor: &EditorState) -> u64 {
    editor.document_id()
}

pub const fn host_os() -> gpui::OperatingSystem {
    if cfg!(target_os = "macos") {
        gpui::OperatingSystem::Mac
    } else if cfg!(target_os = "windows") {
        gpui::OperatingSystem::Windows
    } else {
        gpui::OperatingSystem::Linux
    }
}

pub trait EditorSourceExt {
    fn source_stamp(&self) -> SourceStamp;
    fn source_snapshot(&self) -> SourceSnapshot;
    fn replace_source_range(
        &mut self,
        range: Range<usize>,
        replacement: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool
    where
        Self: Sized;
    fn set_selected_range_preserving_view(
        &mut self,
        range: Range<usize>,
        anchor: usize,
        cx: &mut Context<Self>,
    ) where
        Self: Sized;
}

impl EditorSourceExt for EditorState {
    fn source_stamp(&self) -> SourceStamp {
        SourceStamp {
            document: editor_document_id(self),
            generation: self.document_revision(),
        }
    }

    fn source_snapshot(&self) -> SourceSnapshot {
        let stamp = self.source_stamp();
        let current = self.text();
        let text = LINEAGES.with(|lineages| {
            let mut lineages = lineages.borrow_mut();
            let Some(lineage) = lineages.get_mut(&stamp.document) else {
                return SourceText::from_rope(current.clone());
            };
            if let Some(text) = &lineage.text {
                if lineage.generation == Some(stamp.generation) && same_rope(text.rope(), current) {
                    return text.clone();
                }
            }
            // A read right after an edit, before its event is delivered,
            // continues the lineage from the change's own receipts. Receipts
            // that start before `text` must account for every revision since.
            let edits = self.last_input_edits();
            let continued = lineage.text.as_ref().and_then(|text| {
                let contains = edits.iter().any(|(_, after)| same_rope(after, text.rope()));
                let revisions = lineage
                    .generation
                    .map(|generation| stamp.generation.wrapping_sub(generation));
                (contains || revisions == Some(edits.len() as u64))
                    .then(|| replay(text, edits))
                    .flatten()
                    .filter(|text| same_rope(text.rope(), current))
            });
            let text = continued.unwrap_or_else(|| SourceText::from_rope(current.clone()));
            lineage.generation = Some(stamp.generation);
            lineage.text = Some(text.clone());
            text
        });
        SourceSnapshot { stamp, text }
    }

    fn replace_source_range(
        &mut self,
        range: Range<usize>,
        replacement: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let end = range.start + replacement.len();
        self.replace_source_edits(&[(range, replacement.to_owned())], end..end, window, cx)
    }

    fn set_selected_range_preserving_view(
        &mut self,
        range: Range<usize>,
        _anchor: usize,
        cx: &mut Context<Self>,
    ) {
        let offset = self.scroll_offset();
        let reversed = range.end < range.start;
        let ordered = range.start.min(range.end)..range.start.max(range.end);
        self.set_selected_range_with_direction(ordered, reversed, cx);
        self.set_scroll_offset(offset, cx);
    }
}
