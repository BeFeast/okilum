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
    /// The paste position was strictly inside a deleted range and the removed
    /// text was not pasted back. Nothing should be inserted.
    Deleted,
    /// Fall back to `Anchor::locate` (identical to `main`).
    Search,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CutText {
    text: String,
    offset: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Tracked {
    Exact {
        at: usize,
        typed: bool,
        cut: Option<CutText>,
    },
    Deleted(CutText),
    Search,
}

/// Pure edit-tracking state machine for a single pending background paste.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Tracker {
    number: u64,
    state: Tracked,
}

impl Tracker {
    pub(crate) fn new(number: u64, initial_at: Option<usize>) -> Self {
        let state = match initial_at {
            Some(at) => Tracked::Exact {
                at,
                typed: false,
                cut: None,
            },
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

    fn active_cut_len(&self) -> Option<usize> {
        match &self.state {
            Tracked::Exact { cut: Some(cut), .. } | Tracked::Deleted(cut) => Some(cut.text.len()),
            _ => None,
        }
    }

    fn needs_removed(&self, start: usize, end: usize, new: usize) -> bool {
        if start >= end || new != start {
            return false;
        }
        matches!(
            self.state,
            Tracked::Exact { at, .. } if start <= at && at <= end
        )
    }

    pub(crate) fn apply_edit(
        &mut self,
        start: usize,
        end: usize,
        new: usize,
        removed: &str,
        inserted: &str,
        written_paste: Option<u64>,
    ) {
        match &mut self.state {
            Tracked::Search => {}
            Tracked::Deleted(cut) => {
                if new > start && written_paste.is_none() {
                    if let Some(rel) = match_cut(cut, inserted) {
                        self.state = Tracked::Exact {
                            at: start + rel,
                            typed: false,
                            cut: None,
                        };
                    }
                }
            }
            Tracked::Exact { at, typed, cut } => {
                // If a previously cut multi-char span touching `at` is pasted
                // back verbatim (with or without edge newlines), follow it.
                if new > start && written_paste.is_none() {
                    if let Some(cut_text) = cut.as_ref() {
                        if let Some(rel) = match_cut(cut_text, inserted) {
                            *at = start + rel;
                            *typed = false;
                            *cut = None;
                            return;
                        }
                    }
                }

                let cur = *at;
                if start < end && new == start {
                    // Pure deletion.
                    if start < cur && cur < end {
                        self.state = Tracked::Deleted(CutText {
                            text: removed.to_string(),
                            offset: cur - start,
                        });
                    } else if end == cur || start == cur {
                        if end == cur {
                            *at = start;
                        }
                        if is_cut_candidate(removed) {
                            *cut = Some(CutText {
                                text: removed.to_string(),
                                offset: cur - start,
                            });
                        }
                    } else if end < cur {
                        *at = cur - (end - start);
                    }
                } else if start == end && new > start {
                    // Pure insertion.
                    if end < cur {
                        *at = cur + (new - start);
                    } else if end == cur {
                        match written_paste {
                            Some(earlier) if earlier < self.number => {
                                *at = new;
                            }
                            Some(_) => {}
                            None => {
                                *typed = true;
                            }
                        }
                    }
                } else if start < end && new > start {
                    // Replacement.
                    if start < cur && cur < end {
                        self.state = Tracked::Search;
                    } else if end <= cur {
                        *at = cur - end + new;
                    } else if start == cur {
                        *typed = true;
                    }
                }
            }
        }
    }

    pub(crate) fn resolve(&self, text: &str) -> Place {
        match &self.state {
            Tracked::Search => Place::Search,
            Tracked::Deleted(_) => Place::Deleted,
            Tracked::Exact { at, typed, .. } => {
                let at = *at;
                if at > text.len() || !text.is_char_boundary(at) {
                    return Place::Search;
                }
                if *typed && is_empty_line_prefix(text, at) {
                    Place::OwnLine(at)
                } else {
                    Place::Exact(at)
                }
            }
        }
    }
}

fn strip_edge_newlines(text: &str) -> (usize, &str) {
    let trimmed_start = text.trim_start_matches(['\r', '\n']);
    let lead = text.len() - trimmed_start.len();
    let core = trimmed_start.trim_end_matches(['\r', '\n']);
    (lead, core)
}

fn is_cut_candidate(text: &str) -> bool {
    let (_, core) = strip_edge_newlines(text);
    core.chars().count() >= 2 && !core.trim().is_empty()
}

fn match_cut(cut: &CutText, inserted: &str) -> Option<usize> {
    if !is_cut_candidate(&cut.text) {
        return None;
    }
    if inserted == cut.text {
        return Some(cut.offset.min(inserted.len()));
    }
    let (cut_lead, cut_core) = strip_edge_newlines(&cut.text);
    let (ins_lead, ins_core) = strip_edge_newlines(inserted);
    if cut_core != ins_core {
        return None;
    }
    let rel = cut.offset.saturating_sub(cut_lead).min(cut_core.len());
    let at = ins_lead + rel;
    inserted.is_char_boundary(at).then_some(at)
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
                let removed = if live.tracker.needs_removed(start, end, new) {
                    live.rope.slice(start..end).to_string()
                } else {
                    String::new()
                };
                let inserted = match live.tracker.active_cut_len() {
                    Some(cut_len) if new > start && (new - start) <= cut_len + 8 => {
                        after.slice(start..new).to_string()
                    }
                    _ => String::new(),
                };
                let written = sequence.inserted_number(live.revision);
                live.tracker
                    .apply_edit(start, end, new, &removed, &inserted, written);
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
    use crate::note_paste::anchor::Anchor;
    use crate::note_paste::context::fit;

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Outcome {
        Inserted(String),
        Deleted,
    }

    fn apply_string_edit(
        doc: &mut String,
        caret: &mut usize,
        tracker: &mut Tracker,
        start: usize,
        end: usize,
        insert: &str,
    ) {
        let removed = doc[start..end].to_string();
        doc.replace_range(start..end, insert);
        let new = start + insert.len();
        *caret = new;
        tracker.apply_edit(start, end, new, &removed, insert, None);
    }

    fn render_main(anchor: &Anchor, current: &str, caret: usize, link: &str) -> Outcome {
        let (at, moved) = match anchor.locate(current) {
            Some(at) => (at, false),
            None => (caret, true),
        };
        let block = !moved && anchor.typed_at(current, at);
        let fitted = fit(link, block, current, at..at);
        let mut out = current.to_string();
        out.insert_str(at, &fitted);
        Outcome::Inserted(out)
    }

    fn render_tracked(
        tracker: &Tracker,
        anchor: &Anchor,
        current: &str,
        caret: usize,
        link: &str,
    ) -> Outcome {
        let tracked = tracker.resolve(current);
        let located = match tracked {
            Place::Deleted => return Outcome::Deleted,
            Place::Exact(at) | Place::OwnLine(at) => Some(at),
            Place::Search => anchor.locate(current),
        };
        let (at, moved) = match located {
            Some(at) => (at, false),
            None => (caret, true),
        };
        let block = matches!(tracked, Place::OwnLine(_))
            || (!moved
                && anchor.typed_at(current, at)
                && (tracked == Place::Search || anchor.locate(current) == Some(at)));
        let fitted = fit(link, block, current, at..at);
        let mut out = current.to_string();
        out.insert_str(at, &fitted);
        Outcome::Inserted(out)
    }

    #[test]
    fn type_after_short_line_with_newline_lands_before_typed_text() {
        let mut doc = "Hi\nNext".to_string();
        let anchor = Anchor::at(&doc, 2);
        let mut tracker = Tracker::new(1, Some(2));
        let mut caret = 2;
        apply_string_edit(&mut doc, &mut caret, &mut tracker, 2, 2, "X");
        assert_eq!(
            render_main(&anchor, &doc, caret, "[[clip.txt]]"),
            Outcome::Inserted("HiX[[clip.txt]]\nNext".into())
        );
        assert_eq!(
            render_tracked(&tracker, &anchor, &doc, caret, "[[clip.txt]]"),
            Outcome::Inserted("Hi[[clip.txt]]X\nNext".into())
        );
    }

    #[test]
    fn backspace_then_type_on_duplicate_sentence_stays_at_paste_spot() {
        let mut doc = "Same sentence here.\nSame sentence here.".to_string();
        let anchor = Anchor::at(&doc, 19);
        let mut tracker = Tracker::new(1, Some(19));
        let mut caret = 19;
        // Backspace '.' then type 'X'
        apply_string_edit(&mut doc, &mut caret, &mut tracker, 18, 19, "");
        apply_string_edit(&mut doc, &mut caret, &mut tracker, 18, 18, "X");
        assert_eq!(
            render_tracked(&tracker, &anchor, &doc, caret, "[[clip.txt]]"),
            Outcome::Inserted("Same sentence here[[clip.txt]]X\nSame sentence here.".into())
        );
    }

    #[test]
    fn short_paragraph_cut_and_paste_follows_moved_paragraph() {
        let mut doc = "First\nHi\nLast".to_string();
        let anchor = Anchor::at(&doc, 8); // after "Hi"
        let mut tracker = Tracker::new(1, Some(8));
        let mut caret = 8;
        // Cut "Hi" (without newline)
        apply_string_edit(&mut doc, &mut caret, &mut tracker, 6, 8, "");
        // Remove empty line
        apply_string_edit(&mut doc, &mut caret, &mut tracker, 5, 6, "");
        // Move to end, add newline, paste "Hi"
        let end = doc.len();
        apply_string_edit(&mut doc, &mut caret, &mut tracker, end, end, "\n");
        let end = doc.len();
        apply_string_edit(&mut doc, &mut caret, &mut tracker, end, end, "Hi");
        // Move caret away to start before copy finishes
        caret = 0;
        assert_eq!(
            render_tracked(&tracker, &anchor, &doc, caret, "[[clip.txt]]"),
            Outcome::Inserted("First\nLast\nHi[[clip.txt]]".into())
        );
    }

    #[test]
    fn list_item_moved_one_line_down_follows_item() {
        let mut doc = "- item\n- other\n".to_string();
        let anchor = Anchor::at(&doc, 6); // end of "- item"
        let mut tracker = Tracker::new(1, Some(6));
        let mut caret = 6;
        // Cut "- item\n" (strictly across offset 6 -> Deleted with CutText)
        apply_string_edit(&mut doc, &mut caret, &mut tracker, 0, 7, "");
        assert_eq!(tracker.resolve(&doc), Place::Deleted);
        // Paste "- item\n" below "- other\n"
        let end = doc.len();
        apply_string_edit(&mut doc, &mut caret, &mut tracker, end, end, "- item\n");
        assert_eq!(
            render_tracked(&tracker, &anchor, &doc, caret, "[[clip.txt]]"),
            Outcome::Inserted("- other\n- item[[clip.txt]]\n".into())
        );
    }

    #[test]
    fn deleted_spot_without_repaste_reports_deleted() {
        let mut doc = "alpha\nbeta\ngamma".to_string();
        let anchor = Anchor::at(&doc, 8); // inside "be|ta"
        let mut tracker = Tracker::new(1, Some(8));
        let mut caret = 8;
        apply_string_edit(&mut doc, &mut caret, &mut tracker, 6, 11, "");
        assert_eq!(
            render_tracked(&tracker, &anchor, &doc, caret, "[[clip.txt]]"),
            Outcome::Deleted
        );
    }

    #[test]
    fn leading_spaces_before_typed_list_or_heading_keep_block_syntax() {
        for typed in ["- item", "## Trip", "- [ ] task", "> quote"] {
            // At EOF: matches `main` identically and never glues `[[L]]` in front of the starter.
            let mut doc = "  ".to_string();
            let anchor = Anchor::at(&doc, 2);
            let mut tracker = Tracker::new(1, Some(2));
            let mut caret = 2;
            apply_string_edit(&mut doc, &mut caret, &mut tracker, 2, 2, typed);
            let tracked_out = render_tracked(&tracker, &anchor, &doc, caret, "[[L]]");
            let main_out = render_main(&anchor, &doc, caret, "[[L]]");
            assert_eq!(tracked_out, main_out, "EOF typed={typed:?}");
            let Outcome::Inserted(rendered) = tracked_out else {
                panic!("expected insertion");
            };
            assert!(
                rendered.starts_with("  [[L]]\n") && rendered.ends_with(typed),
                "EOF typed={typed:?} got {rendered:?}"
            );

            // Followed by another line (where `main` misses the anchor and appends after typed text):
            // `Tracker` keeps the link on its own line before the typed block starter.
            let mut doc2 = "  \nNext".to_string();
            let anchor2 = Anchor::at(&doc2, 2);
            let mut tracker2 = Tracker::new(1, Some(2));
            let mut caret2 = 2;
            apply_string_edit(&mut doc2, &mut caret2, &mut tracker2, 2, 2, typed);
            let Outcome::Inserted(rendered2) =
                render_tracked(&tracker2, &anchor2, &doc2, caret2, "[[L]]")
            else {
                panic!("expected insertion");
            };
            assert!(
                rendered2.starts_with("  [[L]]\n") && rendered2.contains(&format!("{typed}\nNext")),
                "mid-doc typed={typed:?} got {rendered2:?}"
            );
        }
    }

    #[test]
    fn crlf_and_multibyte_cut_and_paste_preserve_char_boundaries() {
        let mut doc = "Заголовок\r\nПривет мир\r\nКонец".to_string();
        let at = "Заголовок\r\nПривет".len();
        let anchor = Anchor::at(&doc, at);
        let mut tracker = Tracker::new(1, Some(at));
        let mut caret = at;
        let line_start = "Заголовок\r\n".len();
        let line_end = "Заголовок\r\nПривет мир\r\n".len();
        apply_string_edit(&mut doc, &mut caret, &mut tracker, line_start, line_end, "");
        assert_eq!(tracker.resolve(&doc), Place::Deleted);
        let end = doc.len();
        apply_string_edit(&mut doc, &mut caret, &mut tracker, end, end, "\nПривет мир");
        assert_eq!(
            render_tracked(&tracker, &anchor, &doc, caret, "[[файл.txt]]"),
            Outcome::Inserted("Заголовок\r\nКонец\nПривет[[файл.txt]] мир".into())
        );
    }

    /// Comparative matrix against `main`: every scenario where `main` places
    /// the link at the right spot (or falls back after Undo/reload) must be
    /// preserved or strictly improved by `Tracker`, never worse than `main`.
    #[test]
    fn comparative_matrix_never_worse_than_main() {
        struct Case {
            name: &'static str,
            initial: &'static str,
            paste_at: usize,
            edits: Vec<(usize, usize, &'static str)>,
            final_caret: Option<usize>,
            drop_to_search: bool,
            expected: Outcome,
        }

        let cases = vec![
            Case {
                name: "unchanged note",
                initial: "alpha\nbeta\ngamma",
                paste_at: 10,
                edits: vec![],
                final_caret: None,
                drop_to_search: false,
                expected: Outcome::Inserted("alpha\nbeta[[L]]\ngamma".into()),
            },
            Case {
                name: "edit before paste shifts offset",
                initial: "alpha\nbeta\ngamma",
                paste_at: 10,
                edits: vec![(0, 0, "PREFIX ")],
                final_caret: Some(7),
                drop_to_search: false,
                expected: Outcome::Inserted("PREFIX alpha\nbeta[[L]]\ngamma".into()),
            },
            Case {
                name: "edit after paste keeps offset",
                initial: "alpha\nbeta\ngamma",
                paste_at: 10,
                edits: vec![(16, 16, " tail")],
                final_caret: Some(21),
                drop_to_search: false,
                expected: Outcome::Inserted("alpha\nbeta[[L]]\ngamma tail".into()),
            },
            Case {
                name: "type at EOF matches main own-line rule",
                initial: "Hi",
                paste_at: 2,
                edits: vec![(2, 2, "X")],
                final_caret: None,
                drop_to_search: false,
                expected: Outcome::Inserted("Hi\n[[L]]\nX".into()),
            },
            Case {
                name: "type on empty line before heading",
                initial: "Title\n\nBody",
                paste_at: 6,
                edits: vec![(6, 6, "## Trip")],
                final_caret: None,
                drop_to_search: false,
                expected: Outcome::Inserted("Title\n[[L]]\n## Trip\nBody".into()),
            },
            Case {
                name: "long paragraph cut and pasted elsewhere",
                initial: "Intro\nThis paragraph is well over forty-eight bytes long for main.\nOutro",
                paste_at: 66,
                edits: vec![
                    (6, 67, ""),
                    (11, 11, "\n"),
                    (12, 12, "This paragraph is well over forty-eight bytes long for main.\n"),
                ],
                final_caret: Some(0),
                drop_to_search: false,
                expected: Outcome::Inserted(
                    "Intro\nOutro\nThis paragraph is well over forty-eight bytes long for main.[[L]]\n"
                        .into(),
                ),
            },
            Case {
                name: "short paragraph cut and pasted elsewhere",
                initial: "Intro\nShort\nOutro",
                paste_at: 11,
                edits: vec![(6, 11, ""), (12, 12, "\n"), (13, 13, "Short")],
                final_caret: Some(18),
                drop_to_search: false,
                expected: Outcome::Inserted("Intro\n\nOutro\nShort[[L]]".into()),
            },
            Case {
                name: "backspace one char does not jump to duplicate paragraph",
                initial: "Repeated line.\nRepeated line.",
                paste_at: 14,
                edits: vec![(13, 14, "")],
                final_caret: Some(13),
                drop_to_search: false,
                expected: Outcome::Inserted("Repeated line[[L]]\nRepeated line.".into()),
            },
            Case {
                name: "after undo/reload fallback matches main identically",
                initial: "alpha\nbeta\ngamma",
                paste_at: 10,
                edits: vec![(0, 0, "X")],
                final_caret: Some(1),
                drop_to_search: true,
                expected: Outcome::Inserted("Xalpha\nbeta[[L]]\ngamma".into()),
            },
        ];

        for case in cases {
            let mut doc = case.initial.to_string();
            let anchor = Anchor::at(&doc, case.paste_at);
            let mut tracker = Tracker::new(1, Some(case.paste_at));
            let mut caret = case.paste_at;
            for (s, e, ins) in case.edits {
                apply_string_edit(&mut doc, &mut caret, &mut tracker, s, e, ins);
            }
            if case.drop_to_search {
                tracker.drop_to_search();
            }
            if let Some(c) = case.final_caret {
                caret = c;
            }
            let got = render_tracked(&tracker, &anchor, &doc, caret, "[[L]]");
            assert_eq!(got, case.expected, "case failed: {}", case.name);
            if case.drop_to_search {
                assert_eq!(
                    got,
                    render_main(&anchor, &doc, caret, "[[L]]"),
                    "fallback case must equal main: {}",
                    case.name
                );
            }
        }
    }
}
