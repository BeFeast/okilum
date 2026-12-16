//! Read mode LanguageTool highlights (#3919, slice #3928).
//!
//! While Settings → Spelling has the service on and Read → *Highlight
//! mistakes* on, the note body is sent once per note revision and settings
//! change, and what comes back is drawn as wavy underlines in the reader.
//!
//! LanguageTool reports byte ranges of the text it was sent (the note body as
//! stored). The reader shows that body after link preparation, so each range
//! is carried over to the shown Markdown through the bytes both texts share
//! ([`project`]); the reader then places it on the rendered word through the
//! parser's source positions (`TextViewState::set_spell_marks`). A range whose
//! bytes the reader does not show unchanged is dropped, never moved.
//!
//! [`ReadSpelling::sync`] may run on every render: it sends a request or
//! touches the reader only when the note, its text, the settings or the
//! result changed, and a result is used only for the request still current.
use gpui::{
    div, App, Context, Entity, EntityId, Hsla, InteractiveElement, ParentElement, SharedString,
    Subscription, Task, WeakEntity, Window,
};
use gpui_component::input::{EditorState, RopeExt as _};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use gpui_component::text::TextViewState;
use okilum_core::spellcheck::{languagetool::Checked, Mode};
use okilum_shell_editor::editor_ext::EditorSourceExt as _;
use okilum_shell_kit::spellcheck_service::{NoteChecks, SettingsRevision};
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What the reader shows while Read spellchecking is active (Highlight and/or
/// Offer corrections). `color` is `Some` only while Highlight mistakes is on.
#[derive(Clone)]
pub struct Shown {
    pub path: String,
    /// The text sent to LanguageTool: the note body as stored.
    pub checked: Arc<str>,
    /// The Markdown the reader was given (links prepared).
    pub shown: Arc<str>,
    pub content: Entity<TextViewState>,
    pub color: Option<Hsla>,
}

/// One replacement chosen in Read (#3930).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadCorrection {
    pub rel: String,
    pub source: Arc<str>,
    pub range: Range<usize>,
    pub word: String,
    pub replacement: String,
}

/// Ignore one rule on one word for the session (#3947).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadIgnore {
    pub rule_id: String,
    pub word: String,
}

/// What the Read menu offers for a clicked mistake (#3930): LanguageTool's
/// category and message, the replacements, and Ignore (#3947).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadOffer {
    /// `rule.category.name`; empty when the server sent none.
    pub category: String,
    pub message: String,
    pub corrections: Vec<ReadCorrection>,
    pub ignore: ReadIgnore,
}

/// Toast when a Read correction no longer fits the note (#3930).
pub const STALE_TOAST: &str = "The note changed. Nothing was replaced.";

/// Why a Read correction was not applied (#3930).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Already editing: corrections there come from Edit's own menu.
    Editing,
    WrongNote,
    /// The Reader's source is no longer the one the correction is for.
    Stale,
    /// The range does not hold the word in that source.
    Mismatch,
    /// The note could not be opened for editing (its own notice says why).
    NotEditable,
    /// The editor opened on text other than the Reader's source.
    EditorDiffers,
}

fn label_item(selector: &'static str, label: impl Into<SharedString>) -> PopupMenuItem {
    let label = label.into();
    PopupMenuItem::element(move |_, _| {
        div()
            .debug_selector(move || selector.into())
            .child(label.clone())
    })
    .disabled(true)
}

/// Append a Read spelling offer to `menu`: the category, the message, one
/// item per replacement, then Ignore.
pub fn add_offer_items<F, I>(
    menu: PopupMenu,
    offer: ReadOffer,
    on_pick: F,
    on_ignore: I,
) -> PopupMenu
where
    F: Fn(ReadCorrection, &mut Window, &mut App) + Clone + 'static,
    I: Fn(ReadIgnore, &mut Window, &mut App) + 'static,
{
    let menu = if offer.category.is_empty() {
        menu
    } else {
        menu.item(label_item("read-menu-spelling-category", offer.category))
    };
    let menu = menu.item(label_item("read-menu-spelling-message", offer.message));
    let menu = if offer.corrections.is_empty() {
        menu.item(label_item("read-menu-spelling-none", "No suggestions"))
    } else {
        offer
            .corrections
            .into_iter()
            .fold(menu, |menu, correction| {
                let on_pick = on_pick.clone();
                let label: SharedString = correction.replacement.clone().into();
                menu.item(
                    PopupMenuItem::element(move |_, _| {
                        let selector = format!("read-menu-fix-{label}");
                        div()
                            .debug_selector(move || selector.clone())
                            .child(label.clone())
                    })
                    .on_click(move |_, window, cx| on_pick(correction.clone(), window, cx)),
                )
            })
    };
    let ignore = offer.ignore;
    menu.separator().item(
        PopupMenuItem::element(|_, _| {
            div()
                .debug_selector(|| "read-menu-spelling-ignore".into())
                .child("Ignore")
        })
        .on_click(move |_, window, cx| on_ignore(ignore.clone(), window, cx)),
    )
}

/// Build a standalone Read spelling popup menu for `offer`, firing `on_pick`
/// when a replacement is chosen and `on_dismiss` when closed.
pub fn build_offer_popup<V: 'static, F, I, D>(
    offer: ReadOffer,
    on_pick: F,
    on_ignore: I,
    on_dismiss: D,
    window: &mut Window,
    cx: &mut Context<V>,
) -> Entity<PopupMenu>
where
    F: Fn(ReadCorrection, &mut Window, &mut App) + Clone + 'static,
    I: Fn(ReadIgnore, &mut Window, &mut App) + 'static,
    D: Fn(&mut V, &mut Context<V>) + 'static,
{
    use gpui::{DismissEvent, Focusable as _};
    let popup = PopupMenu::build(window, cx, move |menu, _, _| {
        add_offer_items(menu, offer, on_pick, on_ignore)
    });
    cx.subscribe(&popup, move |view, _, _: &DismissEvent, cx| {
        on_dismiss(view, cx);
    })
    .detach();
    popup.focus_handle(cx).focus(window, cx);
    popup
}

/// Verify Read-side preconditions before switching the note to Edit.
pub fn validate_pre_edit(
    correction: &ReadCorrection,
    is_editing: bool,
    current_rel: &str,
    canonical: Option<&str>,
) -> Result<(), Refused> {
    if is_editing {
        return Err(Refused::Editing);
    }
    if current_rel != correction.rel {
        return Err(Refused::WrongNote);
    }
    if canonical != Some(&*correction.source) {
        return Err(Refused::Stale);
    }
    if correction.source.get(correction.range.clone()) != Some(correction.word.as_str()) {
        return Err(Refused::Mismatch);
    }
    Ok(())
}

/// Apply `correction` inside an already-opened Markdown editor as one undoable
/// edit, refusing if the editor's text does not match `correction.source`.
pub fn apply_in_editor(
    correction: &ReadCorrection,
    state: &mut EditorState,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) -> Result<(), Refused> {
    if *state.text().to_string() != *correction.source {
        return Err(Refused::EditorDiffers);
    }
    let range = correction.range.clone();
    state.set_selected_range(range.end..range.end, cx);
    if !state.replace_source_range(range.clone(), &correction.replacement, window, cx) {
        return Err(Refused::NotEditable);
    }
    let line = state.text().offset_to_position(range.start).line as usize;
    state.scroll_line_to_top(line.saturating_sub(3), cx);
    Ok(())
}

/// One check: the note, its text and the settings it was sent with.
#[derive(Clone)]
struct Request {
    id: u64,
    path: String,
    checked: Arc<str>,
    settings: u64,
}

impl Request {
    /// Whether `self` is the check for `other`. Equal text under a new
    /// allocation (a reload) counts, and `self` adopts it so the next
    /// comparison is a pointer comparison again.
    fn adopt(&mut self, other: &Request) -> bool {
        if self.path != other.path || self.settings != other.settings {
            return false;
        }
        if Arc::ptr_eq(&self.checked, &other.checked) {
            return true;
        }
        if *self.checked == *other.checked {
            self.checked = other.checked.clone();
            return true;
        }
        false
    }
}

/// What was handed to the reader last. Holding the texts themselves keeps
/// a pointer comparison from matching a new text at a reused address.
#[derive(Clone)]
struct Applied {
    content: EntityId,
    shown: Arc<str>,
    result: Option<Arc<Checked>>,
    color: Option<Hsla>,
}

impl PartialEq for Applied {
    fn eq(&self, other: &Self) -> bool {
        self.content == other.content
            && Arc::ptr_eq(&self.shown, &other.shown)
            && match (&self.result, &other.result) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
            && self.color == other.color
    }
}

#[derive(Default)]
pub struct ReadSpelling {
    checks: NoteChecks,
    /// The check sent last; its result once it arrived.
    request: Option<Request>,
    task: Option<Task<()>>,
    result: Option<Arc<Checked>>,
    /// Projected `(shown_range, match_index)` for the current `applied` result.
    projected: Vec<(Range<usize>, usize)>,
    error: Option<String>,
    applied: Option<(Applied, WeakEntity<TextViewState>)>,
    settings: Option<Subscription>,
    /// Requests sent, for tests.
    pub sent: usize,
    next_id: u64,
}

impl ReadSpelling {
    /// The last check's error, as one status line.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Whether the current Read check has any projected matches.
    pub fn has_matches(&self) -> bool {
        !self.projected.is_empty()
    }

    /// Drop what was ignored this session from the current result (#3947);
    /// the next [`Self::sync`] repaints without it. Sends nothing. Returns
    /// whether a match was dropped.
    pub fn drop_ignored(&mut self, cx: &App) -> bool {
        let (Some(request), Some(result)) = (&self.request, &self.result) else {
            return false;
        };
        let mut kept = Checked::clone(result);
        if !okilum_shell_kit::spellcheck_service::ignored(cx).retain(&mut kept, &request.checked) {
            return false;
        }
        self.result = Some(Arc::new(kept));
        true
    }

    /// Inject a completed check result for tests, keeping `request` intact.
    pub fn set_result_for_test(&mut self, checked: Checked) {
        self.task = None;
        self.result = Some(Arc::new(checked));
    }

    /// Lazily resolve a press in inline `(segment, segment_offset)` against
    /// `content` and return the Read offer, doing zero AST work when Read
    /// corrections are off or the note has no projected matches (#3930).
    pub fn offer_for_press(
        &self,
        rel: &str,
        canonical: Option<&Arc<str>>,
        content: &Entity<TextViewState>,
        segment: usize,
        segment_offset: usize,
        cx: &App,
    ) -> Option<ReadOffer> {
        if !self.has_matches()
            || !okilum_shell_kit::reader_ui_state::spellcheck(cx)
                .active(Mode::Read, okilum_core::spellcheck::Action::Correct)
        {
            return None;
        }
        let canonical = canonical?;
        let (source, source_offset) = content.read(cx).source_offset_at(segment, segment_offset)?;
        self.offer_at(rel, canonical, source.as_str(), source_offset)
    }

    /// The Read correction offer for a click at byte `shown_offset` in the
    /// parsed Markdown `shown_source` of note `rel` (whose full editable file
    /// text is `canonical`). Returns `None` when no exact, current match can
    /// be proven.
    pub fn offer_at(
        &self,
        rel: &str,
        canonical: &Arc<str>,
        shown_source: &str,
        shown_offset: usize,
    ) -> Option<ReadOffer> {
        let request = self.request.as_ref()?;
        if request.path != rel {
            return None;
        }
        let result = self.result.as_ref()?;
        let (applied, _) = self.applied.as_ref()?;
        if applied.shown.as_ref() != shown_source {
            return None;
        }
        if !canonical.ends_with(request.checked.as_ref()) {
            return None;
        }
        let body_offset = canonical.len() - request.checked.len();
        let &(_, match_index) = self
            .projected
            .iter()
            .find(|(range, _)| range.start <= shown_offset && shown_offset < range.end)
            .or_else(|| {
                self.projected
                    .iter()
                    .find(|(range, _)| shown_offset == range.end)
            })?;
        let found = result.matches.get(match_index)?;
        let canonical_range = body_offset + found.range.start..body_offset + found.range.end;
        let checked_word = request.checked.get(found.range.clone())?;
        let word = canonical.get(canonical_range.clone())?;
        if word != checked_word {
            return None;
        }
        let corrections = found
            .replacements
            .iter()
            .map(|replacement| ReadCorrection {
                rel: rel.to_owned(),
                source: canonical.clone(),
                range: canonical_range.clone(),
                word: word.to_owned(),
                replacement: replacement.clone(),
            })
            .collect();
        Some(ReadOffer {
            category: found.category.clone(),
            message: found.text().to_owned(),
            corrections,
            ignore: ReadIgnore {
                rule_id: found.rule_id.clone(),
                word: word.to_owned(),
            },
        })
    }

    /// Follow `shown` (`None` while Read highlighting is off or the note is
    /// not a Markdown reader). `this` reaches the [`ReadSpelling`] of `V`.
    pub fn sync<V: 'static>(
        view: &mut V,
        this: fn(&mut V) -> &mut ReadSpelling,
        shown: Option<Shown>,
        cx: &mut Context<V>,
    ) {
        let settings = cx
            .try_global::<SettingsRevision>()
            .map_or(0, |revision| revision.0);
        let state = this(view);
        if state.settings.is_none() {
            // A switch in Settings → Spelling repaints the reader to follow it.
            state.settings = Some(cx.observe_global::<SettingsRevision>(|_, cx| cx.notify()));
        }
        let Some(shown) = shown else {
            state.stop();
            if let Some(content) = state.applied.take().and_then(|(_, weak)| weak.upgrade()) {
                content.update(cx, |content, cx| {
                    content.set_spell_marks(SharedString::default(), Arc::default(), None, cx)
                });
            }
            return;
        };
        let request = Request {
            id: 0,
            path: shown.path.clone(),
            checked: shown.checked.clone(),
            settings,
        };
        if !state
            .request
            .as_mut()
            .is_some_and(|sent| sent.adopt(&request))
        {
            state.stop();
            state.next_id += 1;
            let request_id = state.next_id;
            state.request = Some(Request {
                id: request_id,
                ..request.clone()
            });
            if let Some(task) = state
                .checks
                .request(Mode::Read, request.checked.to_string(), cx)
            {
                state.sent += 1;
                state.task = Some(cx.spawn(async move |view, cx| {
                    let result = task.await;
                    view.update(cx, |view, cx| {
                        let state = this(view);
                        let current = state
                            .request
                            .as_ref()
                            .is_some_and(|sent| sent.id == request_id);
                        if !current {
                            return;
                        }
                        state.task = None;
                        match result {
                            Ok(Some(checked)) => state.result = Some(Arc::new(checked)),
                            // Replaced by a newer check, which owns the result.
                            Ok(None) => {}
                            Err(error) => state.error = Some(error.status_text()),
                        }
                        cx.notify();
                    })
                    .ok();
                }));
            }
        }
        let state = this(view);
        let applied = Applied {
            content: shown.content.entity_id(),
            shown: shown.shown.clone(),
            result: state.result.clone(),
            color: shown.color,
        };
        if state
            .applied
            .as_ref()
            .is_some_and(|(last, _)| *last == applied)
        {
            return;
        }
        let projected = state
            .result
            .as_ref()
            .map(|result| {
                project_indexed(
                    &shown.checked,
                    &shown.shown,
                    result
                        .matches
                        .iter()
                        .enumerate()
                        .map(|(index, found)| (found.range.clone(), index)),
                )
            })
            .unwrap_or_default();
        let ranges: Vec<Range<usize>> = if shown.color.is_some() {
            projected.iter().map(|(range, _)| range.clone()).collect()
        } else {
            Vec::new()
        };
        state.projected = projected;
        state.applied = Some((applied, shown.content.downgrade()));
        let text = if shown.color.is_some() {
            SharedString::from(shown.shown.to_string())
        } else {
            SharedString::default()
        };
        shown.content.update(cx, |content, cx| {
            content.set_spell_marks(text, Arc::new(ranges), shown.color, cx)
        });
    }

    fn stop(&mut self) {
        self.checks.cancel();
        self.task = None;
        self.request = None;
        self.result = None;
        self.projected.clear();
        self.error = None;
    }
}

/// Longest a projection may diff before it keeps only what it has.
const DIFF_DEADLINE: Duration = Duration::from_millis(30);
/// A changed stretch longer than this keeps only its common ends.
const MAX_CHAR_DIFF: usize = 4096;

/// Carry byte `ranges` of `checked` over to `shown`: a range moves only when
/// its bytes appear unchanged in `shown`, at the place the two texts share.
pub fn project(
    checked: &str,
    shown: &str,
    ranges: impl IntoIterator<Item = Range<usize>>,
) -> Vec<Range<usize>> {
    project_indexed(checked, shown, ranges.into_iter().map(|r| (r, ())))
        .into_iter()
        .map(|(r, ())| r)
        .collect()
}

/// Like [`project`], preserving a payload `T` (such as a match index) per range.
pub fn project_indexed<T>(
    checked: &str,
    shown: &str,
    ranges: impl IntoIterator<Item = (Range<usize>, T)>,
) -> Vec<(Range<usize>, T)> {
    let valid = |range: &Range<usize>| {
        range.start < range.end
            && range.end <= checked.len()
            && checked.is_char_boundary(range.start)
            && checked.is_char_boundary(range.end)
    };
    if checked == shown {
        return ranges.into_iter().filter(|(r, _)| valid(r)).collect();
    }
    let pieces = shared_pieces(checked, shown);
    ranges
        .into_iter()
        .filter(|(r, _)| valid(r))
        .filter_map(|(range, tag)| {
            let at = pieces.partition_point(|&(old, _, len)| old + len <= range.start);
            let &(old, new, len) = pieces.get(at)?;
            (old <= range.start && range.end <= old + len)
                .then(|| (new + range.start - old..new + range.end - old, tag))
        })
        .collect()
}

/// Identical stretches of `a` and `b` as `(offset in a, offset in b, len)`,
/// in order: equal lines, then equal characters inside changed lines.
fn shared_pieces(a: &str, b: &str) -> Vec<(usize, usize, usize)> {
    let deadline = Some(Instant::now() + DIFF_DEADLINE);
    let lines_a: Vec<&str> = a.split_inclusive('\n').collect();
    let lines_b: Vec<&str> = b.split_inclusive('\n').collect();
    let mut pieces = Vec::new();
    let (mut at_a, mut at_b) = (0, 0);
    for op in similar::capture_diff_slices_deadline(
        similar::Algorithm::Myers,
        &lines_a,
        &lines_b,
        deadline,
    ) {
        let len_a: usize = lines_a[op.old_range()].iter().map(|line| line.len()).sum();
        let len_b: usize = lines_b[op.new_range()].iter().map(|line| line.len()).sum();
        if op.tag() == similar::DiffTag::Equal {
            push_piece(&mut pieces, at_a, at_b, len_a);
        } else {
            changed_pieces(
                &a[at_a..at_a + len_a],
                &b[at_b..at_b + len_b],
                at_a,
                at_b,
                deadline,
                &mut pieces,
            );
        }
        at_a += len_a;
        at_b += len_b;
    }
    pieces
}

fn push_piece(pieces: &mut Vec<(usize, usize, usize)>, a: usize, b: usize, len: usize) {
    if len == 0 {
        return;
    }
    match pieces.last_mut() {
        Some((last_a, last_b, last_len))
            if *last_a + *last_len == a && *last_b + *last_len == b =>
        {
            *last_len += len
        }
        _ => pieces.push((a, b, len)),
    }
}

fn changed_pieces(
    a: &str,
    b: &str,
    base_a: usize,
    base_b: usize,
    deadline: Option<Instant>,
    pieces: &mut Vec<(usize, usize, usize)>,
) {
    if a.is_empty() || b.is_empty() {
        return;
    }
    let chars_a: Vec<(usize, char)> = a.char_indices().collect();
    let chars_b: Vec<(usize, char)> = b.char_indices().collect();
    if chars_a.len() > MAX_CHAR_DIFF || chars_b.len() > MAX_CHAR_DIFF {
        let prefix = a
            .chars()
            .zip(b.chars())
            .take_while(|(x, y)| x == y)
            .map(|(x, _)| x.len_utf8())
            .sum::<usize>();
        push_piece(pieces, base_a, base_b, prefix);
        let suffix = a[prefix..]
            .chars()
            .rev()
            .zip(b[prefix..].chars().rev())
            .take_while(|(x, y)| x == y)
            .map(|(x, _)| x.len_utf8())
            .sum::<usize>();
        push_piece(
            pieces,
            base_a + a.len() - suffix,
            base_b + b.len() - suffix,
            suffix,
        );
        return;
    }
    let only_a: Vec<char> = chars_a.iter().map(|&(_, c)| c).collect();
    let only_b: Vec<char> = chars_b.iter().map(|&(_, c)| c).collect();
    let end = |chars: &[(usize, char)], text: &str, at: usize| {
        chars.get(at).map_or(text.len(), |&(offset, _)| offset)
    };
    for op in
        similar::capture_diff_slices_deadline(similar::Algorithm::Myers, &only_a, &only_b, deadline)
    {
        if op.tag() != similar::DiffTag::Equal {
            continue;
        }
        let (old, new) = (op.old_range(), op.new_range());
        let start_a = end(&chars_a, a, old.start);
        let start_b = end(&chars_b, b, new.start);
        push_piece(
            pieces,
            base_a + start_a,
            base_b + start_b,
            end(&chars_a, a, old.end) - start_a,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::AppContext as _;

    fn at<'a>(text: &'a str, ranges: &[Range<usize>]) -> Vec<&'a str> {
        ranges.iter().map(|range| &text[range.clone()]).collect()
    }

    fn every(text: &str, word: &str) -> Vec<Range<usize>> {
        text.match_indices(word)
            .map(|(at, word)| at..at + word.len())
            .collect()
    }

    #[test]
    fn identical_text_keeps_ranges_and_drops_invalid_ones() {
        let text = "Ünï speling.\n";
        let start = text.find("speling").unwrap();
        let ranges = project(text, text, [start..start + 7, 1..2, 5..99, 3..3]);
        assert_eq!(at(text, &ranges), vec!["speling"]);
    }

    /// Repeats keep their own place: the second typo is not drawn on the
    /// first (review R1 of #3934, `rendered.find`).
    #[test]
    fn rewritten_links_keep_repeats_in_place() {
        let checked =
            "A speling [[Target]] then speling and [[Other|teh]] speling.\nNext speling\n";
        let shown = "A speling [Target](okilum://note/Target) then speling and [teh](okilum://note/Other) speling.\nNext speling\n";
        let ranges = every(checked, "speling");
        let projected = project(checked, shown, ranges);
        assert_eq!(projected, every(shown, "speling"));
    }

    #[test]
    fn a_range_over_rewritten_bytes_is_dropped() {
        let checked = "See [[Target]] here.\n";
        let shown = "See [Target](okilum://note/Target) here.\n";
        let start = checked.find("[[Target]]").unwrap();
        assert!(project(checked, shown, std::iter::once(start..start + 10)).is_empty());
        let word = checked.find("Target").unwrap();
        let projected = project(checked, shown, std::iter::once(word..word + 6));
        assert_eq!(at(shown, &projected), vec!["Target"]);
    }

    #[test]
    fn a_body_without_its_bom_keeps_unicode_offsets() {
        let checked = "\u{feff}# Заметка\n\nОшибка: speling, 猫 speling.\n";
        let shown = &checked['\u{feff}'.len_utf8()..];
        let projected = project(checked, shown, every(checked, "speling"));
        assert_eq!(projected, every(shown, "speling"));
    }

    #[derive(Default)]
    struct Host {
        spelling: ReadSpelling,
    }

    fn spelling(host: &mut Host) -> &mut ReadSpelling {
        &mut host.spelling
    }

    fn settings(language: &str) -> okilum_core::spellcheck::Settings {
        let mut settings = okilum_core::spellcheck::Settings {
            enabled: true,
            // Nothing listens here: a request that leaves the test fails fast.
            endpoint: "http://127.0.0.1:9/v2/check".into(),
            language: language.into(),
            ..Default::default()
        };
        settings.read.show = true;
        settings
    }

    /// Sync from every render sends one check per note text and settings,
    /// hands the reader each result once, and drops what it no longer shows
    /// (review R1 of #3934: repaint loop, stale results).
    #[gpui::test]
    fn sync_sends_once_and_applies_each_result_once(cx: &mut gpui::TestAppContext) {
        use okilum_core::spellcheck::languagetool::Match;
        use okilum_shell_kit::reader_ui_state;
        let temp = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            reader_ui_state::install(temp.path(), cx);
            reader_ui_state::set_spellcheck(settings("auto"), cx);
        });
        let body = "# Spelling read\n\nThis note has a speling mistake.\n";
        let checked: Arc<str> = format!("---\ntitle: x\n---\n{body}").into();
        let shown_text: Arc<str> = body.into();
        let content = cx.update(|cx| cx.new(|cx| TextViewState::markdown(body, cx)));
        let host = cx.update(|cx| cx.new(|_| Host::default()));
        let notified = std::rc::Rc::new(std::cell::Cell::new(0));
        cx.update(|cx| {
            let notified = notified.clone();
            cx.observe(&content, move |_, _| notified.set(notified.get() + 1))
                .detach()
        });
        let shown = |path: &str, checked: &Arc<str>| Shown {
            path: path.into(),
            checked: checked.clone(),
            shown: shown_text.clone(),
            content: content.clone(),
            color: Some(gpui::red()),
        };
        let sync = |cx: &mut gpui::TestAppContext, shown: Option<Shown>| {
            host.update(cx, |host, cx| ReadSpelling::sync(host, spelling, shown, cx));
            cx.run_until_parked();
        };
        let sent = |cx: &mut gpui::TestAppContext| host.read_with(cx, |host, _| host.spelling.sent);
        let marks =
            |cx: &mut gpui::TestAppContext| content.read_with(cx, |c, _| c.spell_mark_ranges());

        for _ in 0..5 {
            sync(cx, Some(shown("a.md", &checked)));
        }
        assert_eq!(sent(cx), 1, "one check however often render syncs");
        let reloaded: Arc<str> = checked.to_string().into();
        sync(cx, Some(shown("a.md", &reloaded)));
        assert_eq!(
            sent(cx),
            1,
            "the same text after a reload is not sent again"
        );
        let before = notified.get();

        let typo = checked.find("speling").unwrap();
        host.update(cx, |host, _| {
            host.spelling.result = Some(Arc::new(Checked {
                matches: vec![Match {
                    range: typo..typo + "speling".len(),
                    message: String::new(),
                    short_message: String::new(),
                    replacements: Vec::new(),
                    rule_id: String::new(),
                    issue_type: "misspelling".into(),
                    category: "Possible Typo".into(),
                }],
                ..Checked::default()
            }))
        });
        for _ in 0..5 {
            sync(cx, Some(shown("a.md", &reloaded)));
        }
        assert_eq!(
            marks(cx),
            vec![(1, 16..23)],
            "the word itself, past frontmatter and heading"
        );
        assert_eq!(notified.get(), before + 1, "the reader is told once");

        cx.update(|cx| reader_ui_state::set_spellcheck(settings("en-US"), cx));
        sync(cx, Some(shown("a.md", &reloaded)));
        assert_eq!(sent(cx), 2, "a settings change checks again");
        assert!(
            marks(cx).is_empty(),
            "the old result is not shown for new settings"
        );

        sync(cx, Some(shown("b.md", &reloaded)));
        assert_eq!(sent(cx), 3, "another note checks again");
        sync(cx, None);
        assert!(host.read_with(cx, |host, _| host.spelling.request.is_none()));
        assert!(marks(cx).is_empty());
    }

    #[gpui::test]
    fn offer_at_distinguishes_misleading_link_and_repeated_words_with_highlight_on_and_off(
        cx: &mut gpui::TestAppContext,
    ) {
        use okilum_core::spellcheck::languagetool::Match;
        use okilum_shell_kit::reader_ui_state;
        let temp = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            reader_ui_state::install(temp.path(), cx);
            let mut s = settings("auto");
            s.read.show = false;
            s.read.correct = true;
            reader_ui_state::set_spellcheck(s, cx);
        });
        let frontmatter = "---\ntags: [spelling]\n---\n";
        let body = "# Read correction\n\nA [label](dest) speling slip.\n\nA label speling slip.\n";
        let canonical: Arc<str> = format!("{frontmatter}{body}").into();
        let checked: Arc<str> = body.into();
        let shown_text: Arc<str> = body.into();
        let content = cx.update(|cx| cx.new(|cx| TextViewState::markdown(body, cx)));
        let host = cx.update(|cx| cx.new(|_| Host::default()));
        let sync = |cx: &mut gpui::TestAppContext, color: Option<Hsla>| {
            let s = Shown {
                path: "note.md".into(),
                checked: checked.clone(),
                shown: shown_text.clone(),
                content: content.clone(),
                color,
            };
            host.update(cx, |host, cx| {
                ReadSpelling::sync(host, spelling, Some(s), cx)
            });
            cx.run_until_parked();
        };

        // Highlight OFF, Offer corrections ON.
        sync(cx, None);
        let first_body = body.find("speling").unwrap();
        let second_body = body.rfind("speling").unwrap();
        assert_ne!(first_body, second_body);
        let make_match = |start: usize| Match {
            range: start..start + "speling".len(),
            message: "Possible spelling mistake found.".into(),
            short_message: "Spelling mistake".into(),
            replacements: vec!["spelling".into()],
            rule_id: "MORFOLOGIK_RULE_EN_US".into(),
            issue_type: "misspelling".into(),
            category: "Possible Typo".into(),
        };
        host.update(cx, |host, _| {
            host.spelling.set_result_for_test(Checked {
                matches: vec![make_match(first_body), make_match(second_body)],
                ..Checked::default()
            });
        });
        sync(cx, None);
        assert!(
            content
                .read_with(cx, |c, _| c.spell_mark_ranges())
                .is_empty(),
            "no underlines while Highlight is off"
        );

        let offer_first = host.read_with(cx, |host, _| {
            host.spelling
                .offer_at("note.md", &canonical, &shown_text, first_body + 2)
                .expect("first occurrence offered")
        });
        let offer_second = host.read_with(cx, |host, _| {
            host.spelling
                .offer_at("note.md", &canonical, &shown_text, second_body + 2)
                .expect("second occurrence offered")
        });
        let first_canonical = frontmatter.len() + first_body;
        let second_canonical = frontmatter.len() + second_body;
        assert_eq!(
            offer_first.corrections[0].range,
            first_canonical..first_canonical + 7
        );
        assert_eq!(
            offer_second.corrections[0].range,
            second_canonical..second_canonical + 7
        );
        assert_eq!(
            &canonical[offer_first.corrections[0].range.clone()],
            "speling"
        );
        assert_eq!(
            &canonical[offer_second.corrections[0].range.clone()],
            "speling"
        );
        // Clean word and stale guards return None.
        host.read_with(cx, |host, _| {
            assert!(host
                .spelling
                .offer_at("note.md", &canonical, &shown_text, 2)
                .is_none());
            assert!(host
                .spelling
                .offer_at("other.md", &canonical, &shown_text, first_body + 2)
                .is_none());
            let stale_canonical: Arc<str> = canonical.replace("slip", "typo").into();
            assert!(host
                .spelling
                .offer_at("note.md", &stale_canonical, &shown_text, first_body + 2)
                .is_none());
            assert!(host
                .spelling
                .offer_at("note.md", &canonical, "different shown", first_body + 2)
                .is_none());
        });

        // Toggle Highlight ON: underlines appear without re-sending the check,
        // and both occurrences still resolve accurately.
        let sent_before = host.read_with(cx, |host, _| host.spelling.sent);
        sync(cx, Some(gpui::red()));
        assert_eq!(
            host.read_with(cx, |host, _| host.spelling.sent),
            sent_before
        );
        assert_eq!(
            content.read_with(cx, |c, _| c.spell_mark_ranges()).len(),
            2,
            "both occurrences underlined"
        );
        host.read_with(cx, |host, _| {
            assert_eq!(
                host.spelling
                    .offer_at("note.md", &canonical, &shown_text, first_body + 2)
                    .unwrap()
                    .corrections[0]
                    .range,
                first_canonical..first_canonical + 7
            );
        });

        // The offer carries LanguageTool's category and message, and
        // Ignore names the rule and the word (#3947).
        assert_eq!(offer_first.category, "Possible Typo");
        assert_eq!(offer_first.message, "Possible spelling mistake found.");
        assert_eq!(
            offer_first.ignore,
            ReadIgnore {
                rule_id: "MORFOLOGIK_RULE_EN_US".into(),
                word: "speling".into(),
            }
        );
        // Ignore drops both occurrences without sending anything.
        cx.update(|cx| {
            okilum_shell_kit::spellcheck_service::ignore(
                &offer_first.ignore.rule_id,
                &offer_first.ignore.word,
                cx,
            )
        });
        assert!(host.update(cx, |host, cx| host.spelling.drop_ignored(cx)));
        sync(cx, Some(gpui::red()));
        assert_eq!(
            host.read_with(cx, |host, _| host.spelling.sent),
            sent_before
        );
        assert!(content
            .read_with(cx, |c, _| c.spell_mark_ranges())
            .is_empty());
        host.read_with(cx, |host, _| {
            assert!(host
                .spelling
                .offer_at("note.md", &canonical, &shown_text, second_body + 2)
                .is_none());
        });
        assert!(!host.update(cx, |host, cx| host.spelling.drop_ignored(cx)));
    }

    #[test]
    fn validate_pre_edit_refuses_editing_wrong_note_stale_and_mismatch() {
        let source: Arc<str> = "A [label](dest) speling slip.\n".into();
        let start = source.find("speling").unwrap();
        let good = ReadCorrection {
            rel: "note.md".into(),
            source: source.clone(),
            range: start..start + 7,
            word: "speling".into(),
            replacement: "spelling".into(),
        };
        assert_eq!(
            validate_pre_edit(&good, false, "note.md", Some(&source)),
            Ok(())
        );
        assert_eq!(
            validate_pre_edit(&good, true, "note.md", Some(&source)),
            Err(Refused::Editing)
        );
        assert_eq!(
            validate_pre_edit(&good, false, "other.md", Some(&source)),
            Err(Refused::WrongNote)
        );
        assert_eq!(
            validate_pre_edit(&good, false, "note.md", Some("changed")),
            Err(Refused::Stale)
        );
        assert_eq!(
            validate_pre_edit(&good, false, "note.md", None),
            Err(Refused::Stale)
        );
        let shifted = ReadCorrection {
            range: start + 1..start + 8,
            ..good
        };
        assert_eq!(
            validate_pre_edit(&shifted, false, "note.md", Some(&source)),
            Err(Refused::Mismatch)
        );
    }

    #[gpui::test]
    fn apply_in_editor_replaces_exact_occurrence_supports_undo_and_refuses_drift(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{Focusable as _, Render};
        use gpui_component::input::{Editor, Undo};
        struct EditorHost(Entity<EditorState>);
        impl Render for EditorHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
                Editor::new(&self.0)
            }
        }
        cx.update(crate::test_init);
        let source: Arc<str> = "---\ntags: [notes]\n---\n# Read\n\nA [label](dest) speling slip.\n\nA label speling slip.\n".into();
        let first = source.find("speling").unwrap();
        let second = source.rfind("speling").unwrap();
        let mut input_entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let input = cx.new(|cx| {
                let mut state = EditorState::new(window, cx);
                state.set_value(source.to_string(), window, cx);
                state
            });
            input.read(cx).focus_handle(cx).focus(window, cx);
            input_entity = Some(input.clone());
            let host = cx.new(|_| EditorHost(input));
            gpui_component::Root::new(host, window, cx)
        });
        let input = input_entity.unwrap();
        visual.run_until_parked();

        // Replace only the first occurrence and undo it.
        let fix_first = ReadCorrection {
            rel: "note.md".into(),
            source: source.clone(),
            range: first..first + 7,
            word: "speling".into(),
            replacement: "spelling".into(),
        };
        let res = input.update_in(visual, |state, window, cx| {
            apply_in_editor(&fix_first, state, window, cx)
        });
        visual.run_until_parked();
        assert_eq!(res, Ok(()));
        assert_eq!(
            input.read_with(visual, |s, _| s.text().to_string()),
            source.replacen("speling", "spelling", 1)
        );
        visual.dispatch_action(Undo);
        visual.run_until_parked();
        assert_eq!(
            input.read_with(visual, |s, _| s.text().to_string()),
            source.as_ref()
        );

        // Replace only the second occurrence and undo it.
        let fix_second = ReadCorrection {
            rel: "note.md".into(),
            source: source.clone(),
            range: second..second + 7,
            word: "speling".into(),
            replacement: "spelling".into(),
        };
        let res = input.update_in(visual, |state, window, cx| {
            apply_in_editor(&fix_second, state, window, cx)
        });
        visual.run_until_parked();
        assert_eq!(res, Ok(()));
        let mut expected_second = source.to_string();
        expected_second.replace_range(second..second + 7, "spelling");
        assert_eq!(
            input.read_with(visual, |s, _| s.text().to_string()),
            expected_second
        );
        visual.dispatch_action(Undo);
        visual.run_until_parked();
        assert_eq!(
            input.read_with(visual, |s, _| s.text().to_string()),
            source.as_ref()
        );

        // Editor text drifted from correction.source: refused without mutation.
        let drifted = ReadCorrection {
            source: Arc::from(source.replace("slip", "typo")),
            ..fix_first
        };
        let res = input.update_in(visual, |state, window, cx| {
            apply_in_editor(&drifted, state, window, cx)
        });
        assert_eq!(res, Err(Refused::EditorDiffers));
        assert_eq!(
            input.read_with(visual, |s, _| s.text().to_string()),
            source.as_ref()
        );
    }
}
