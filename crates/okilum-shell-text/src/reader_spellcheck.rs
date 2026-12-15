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
use gpui::{Context, Entity, EntityId, Hsla, SharedString, Subscription, Task, WeakEntity};
use gpui_component::text::TextViewState;
use okilum_core::spellcheck::{languagetool::Checked, Mode};
use okilum_shell_kit::spellcheck_service::{NoteChecks, SettingsRevision};
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What the reader shows while Read highlighting is on.
#[derive(Clone)]
pub struct Shown {
    pub path: String,
    /// The text sent to LanguageTool: the note body as stored.
    pub checked: Arc<str>,
    /// The Markdown the reader was given (links prepared).
    pub shown: Arc<str>,
    pub content: Entity<TextViewState>,
    pub color: Hsla,
}

/// One check: the note, its text and the settings it was sent with.
#[derive(Clone)]
struct Request {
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
    color: Hsla,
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
    error: Option<String>,
    applied: Option<(Applied, WeakEntity<TextViewState>)>,
    settings: Option<Subscription>,
    /// Requests sent, for tests.
    pub sent: usize,
}

impl ReadSpelling {
    /// The last check's error, as one status line.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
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
            state.request = Some(request.clone());
            if let Some(task) = state
                .checks
                .request(Mode::Read, request.checked.to_string(), cx)
            {
                state.sent += 1;
                state.task = Some(cx.spawn(async move |view, cx| {
                    let result = task.await;
                    view.update(cx, |view, cx| {
                        let state = this(view);
                        let current = state.request.as_ref().is_some_and(|sent| {
                            sent.path == request.path
                                && sent.settings == request.settings
                                && Arc::ptr_eq(&sent.checked, &request.checked)
                        });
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
        let ranges = state
            .result
            .as_ref()
            .map(|result| {
                project(
                    &shown.checked,
                    &shown.shown,
                    result.matches.iter().map(|found| found.range.clone()),
                )
            })
            .unwrap_or_default();
        state.applied = Some((applied, shown.content.downgrade()));
        let text = SharedString::from(shown.shown.to_string());
        shown.content.update(cx, |content, cx| {
            content.set_spell_marks(text, Arc::new(ranges), Some(shown.color), cx)
        });
    }

    fn stop(&mut self) {
        self.checks.cancel();
        self.task = None;
        self.request = None;
        self.result = None;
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
    let valid = |range: &Range<usize>| {
        range.start < range.end
            && range.end <= checked.len()
            && checked.is_char_boundary(range.start)
            && checked.is_char_boundary(range.end)
    };
    if checked == shown {
        return ranges.into_iter().filter(valid).collect();
    }
    let pieces = shared_pieces(checked, shown);
    ranges
        .into_iter()
        .filter(valid)
        .filter_map(|range| {
            let at = pieces.partition_point(|&(old, _, len)| old + len <= range.start);
            let &(old, new, len) = pieces.get(at)?;
            (old <= range.start && range.end <= old + len)
                .then(|| new + range.start - old..new + range.end - old)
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
            color: gpui::red(),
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
}
