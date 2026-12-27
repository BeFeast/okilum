//! Shared inline completion in the note editor (#1921, #1638). Notes, headings,
//! emoji, fence languages and slash blocks reuse one popup and ranker.
//! Typing `[[` and the start of
//! a name opens a list of matching notes under the caret; Up and Down move
//! through it, Enter or Tab writes the link, Escape closes it for this link,
//! and a click chooses a row. Typing on without choosing keeps the text as
//! typed: a link to a note that does not exist yet stays possible.
//!
//! The written target is the shortest name that resolves to the chosen note
//! and no other (`[[Plan]]`, or `[[Work/Plan]]` when two notes are called
//! Plan): Okilum never writes a link it would itself report as ambiguous. An
//! alias or heading already typed after the name (`|…`, `#…`) is kept; a
//! closing `]]` is added only when the link has none. The completion is one
//! source edit and one Undo step. Nothing opens in a fenced code block, the
//! front matter or an inline code span, while an input method composes, or
//! in a code or text file.
//!
//! A fence's language list opens as its name is typed after ```` ``` ````. With
//! nothing typed yet it opens only on request (Ctrl+Space, and Option+Esc on
//! macOS, where Ctrl+Space usually switches the input source), with every
//! language (#2340); the same key reopens a list Escape closed.
use super::ime_guard::Trigger;
use super::*;
use gpui_component::input::{Enter, Escape, IndentInline, MoveDown, MoveUp, RopeExt as _};
use okilum_shell_editor::projection::SourceStamp;
use okilum_shell_editor::reader_editor::inline_complete as providers;
use okilum_shell_text::inline_completion::{
    apply_metadata, catalog, completion, enrich_bound, is_complete_language, line_query,
    link_query, load_metadata, publish, Enriched, HeadingSource, Index, LinkQuery, MetadataPage,
    MetadataRevision, Open, PreferredRow, RowIntent,
};
use okilum_shell_text::inline_completion_ui as completion_ui;
use providers::Kind;
use std::ops::Range;

gpui::actions!(okilum, [ShowCodeLanguages]);

/// Entry points for the inline completion integration harness (#4079, epic #3241).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;

/// The trigger before the caret, from at most 1 KiB of its line.
fn caret_query(input: &EditorState) -> Option<LinkQuery> {
    let selection = input.selected_range();
    let row = input.cursor_position().line as usize;
    let start = input.text().line_start_offset(row);
    // Only the bounded lookbehind is copied, even beyond column 1024.
    // Move a byte cut to a UTF-8 boundary; the worker owns full context.
    let mut window_start = selection.start.saturating_sub(1024).max(start);
    while !input.text().is_char_boundary(window_start) {
        window_start += 1;
    }
    let line = input
        .text()
        .slice(window_start..selection.start)
        .to_string();
    line_query(&line, window_start, selection.start)
}

#[cfg(any(test, feature = "reader-test-support"))]
type HeadingHold = (
    futures::channel::oneshot::Sender<()>,
    futures::channel::oneshot::Receiver<()>,
);
#[cfg(any(test, feature = "reader-test-support"))]
thread_local! {
    static NOTE_READ_HOLD: std::cell::RefCell<Option<HeadingHold>> = const { std::cell::RefCell::new(None) };
    static HEADING_READ_HOLD: std::cell::RefCell<Option<HeadingHold>> = const { std::cell::RefCell::new(None) };
    static HEADING_ACCEPT_HOLD: std::cell::RefCell<Option<HeadingHold>> = const { std::cell::RefCell::new(None) };
}

/// Per editor: what the list shows, and what it was computed for.
#[derive(Default)]
pub(super) struct State {
    seen: Option<(
        okilum_shell_editor::projection::SourceStamp,
        Range<usize>,
        bool,
    )>,
    pub open: Option<Open>,
    pending: Option<LinkQuery>,
    accept_pending: Option<Trigger>,
    pasted: Option<SourceStamp>,
    /// The `[[` whose list Escape closed (or a choice completed); it stays
    /// closed until the caret leaves that link.
    dismissed: Option<usize>,
    /// The fence whose language list was asked for, which then opens with
    /// nothing typed (#2340); cleared when the caret leaves that info string.
    requested: Option<usize>,
    index: Option<Arc<Index>>,
    task: Option<Task<()>>,
    heading_source: Option<HeadingSource>,
    heading_accepting: bool,
    metadata_task: Option<Task<()>>,
    metadata_page: Option<MetadataPage>,
    metadata_cache: Arc<std::sync::Mutex<providers::MetadataCache<MetadataRevision>>>,
    from: String,
    composing: bool,
    editable: bool,
    markdown: bool,
    preferred: Option<PreferredRow>,
}

#[cfg(any(test, feature = "reader-test-support"))]
thread_local! {
    static REFRESH_TIMES: std::cell::RefCell<Vec<f64>> = const { std::cell::RefCell::new(Vec::new()) };
    // Once per thread: on Windows the clock calibrates with a 100 ms spin,
    // which every drawn frame of a test paid (#4357).
    static REFRESH_CLOCK: okilum_shell_platform::running_clock::RunningClock =
        okilum_shell_platform::running_clock::RunningClock::thread();
}
#[cfg(any(test, feature = "reader-test-support"))]
struct RefreshTiming {
    start_ms: f64,
}
#[cfg(any(test, feature = "reader-test-support"))]
impl RefreshTiming {
    fn start() -> Self {
        Self {
            start_ms: REFRESH_CLOCK.with(|clock| clock.now_ms()),
        }
    }
}
#[cfg(any(test, feature = "reader-test-support"))]
impl Drop for RefreshTiming {
    fn drop(&mut self) {
        let elapsed = REFRESH_CLOCK.with(|clock| clock.now_ms()) - self.start_ms;
        REFRESH_TIMES.with(|samples| samples.borrow_mut().push(elapsed));
    }
}

impl Reader {
    pub(super) fn suppress_pasted_completion(&mut self, cx: &mut Context<Self>) {
        if let Some(editing) = self.pane.editing.as_mut() {
            let stamp = editing.input.read(cx).source_stamp();
            let state = &mut editing.link_complete;
            state.pasted = Some(stamp);
            state.pending = None;
            state.accept_pending = None;
            state.open = None;
            state.task = None;
            cx.notify();
        }
    }

    /// Recompute the list after the text or the caret changed.
    pub(crate) fn refresh_link_complete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(any(test, feature = "reader-test-support"))]
        let _timing = RefreshTiming::start();
        let emoji = reader_ui_state::emoji_completion(cx);
        let show_hidden = self.sidebar.show_hidden;
        let vault = self.vault.clone();
        let from = self.pane.current_rel.clone();
        let Some(editing) = self.pane.editing.as_mut() else {
            return;
        };
        let input = editing.input.read(cx);
        let seen = (input.source_stamp(), input.selected_range(), emoji);
        if editing.link_complete.seen.as_ref() == Some(&seen)
            && editing.link_complete.composing == input.ime_composing()
            && editing.link_complete.editable == input.is_editable()
            && editing.link_complete.markdown == editing.markdown
            && editing.link_complete.from == from
            && editing
                .link_complete
                .index
                .as_ref()
                .is_some_and(|index| index.current(&vault, show_hidden))
        {
            return;
        }
        let was_open = editing.link_complete.open.is_some();
        // A different document, vault snapshot or visibility policy starts a
        // new completion session even if the source stamp/query looks equal.
        if editing.link_complete.from != from
            || !editing
                .link_complete
                .index
                .as_ref()
                .is_some_and(|index| index.current(&vault, show_hidden))
        {
            editing.link_complete.open = None;
            editing.link_complete.preferred = None;
            editing.link_complete.dismissed = None;
            // A fence request belongs to the document, not to the index: the
            // first request in an editor arrives before any index exists.
            if editing.link_complete.from != from {
                editing.link_complete.requested = None;
            }
            editing.link_complete.metadata_page = None;
            editing.link_complete.metadata_cache = Default::default();
        }
        let selection = seen.1.clone();
        let expected_seen = seen.clone();
        editing.link_complete.seen = Some(seen);
        editing.link_complete.composing = input.ime_composing();
        editing.link_complete.editable = input.is_editable();
        editing.link_complete.markdown = editing.markdown;
        editing.link_complete.from = from.clone();
        let requested = editing.link_complete.requested;
        let query = (editing.markdown
            && selection.is_empty()
            && input.is_editable()
            && !input.ime_composing()
            && editing.link_complete.pasted != Some(input.source_stamp()))
        .then(|| caret_query(input))
        .flatten()
        .filter(|query| emoji || !matches!(query.kind, Kind::Emoji))
        // An empty or already-complete fence language opens only on request
        // (Ctrl+Space): Enter after ``` still enters the block, and Up/Down
        // still leave an existing fence line like ```cpp (#2340, #3695).
        .filter(|query| {
            !(matches!(query.kind, Kind::Language)
                && (query.query.is_empty() || is_complete_language(&query.query)))
                || requested == Some(query.start)
        });
        let source = input.text().clone();
        let input_entity = editing.input.clone();
        let state = &mut editing.link_complete;
        state.task = None;
        state.pending = None;
        state.accept_pending = None;
        state.heading_source = None;
        state.heading_accepting = false;
        if state.requested.is_some_and(|start| {
            query
                .as_ref()
                .is_none_or(|query| query.start != start || !matches!(query.kind, Kind::Language))
        }) {
            state.requested = None;
        }
        let Some(query) = query else {
            state.dismissed = None;
            state.preferred = None;
            state.open = None;
            if was_open {
                cx.notify();
            }
            return;
        };
        if state.dismissed.is_some_and(|start| start != query.start) {
            state.dismissed = None;
        }
        if state.dismissed.is_some() {
            state.open = None;
            if was_open {
                cx.notify();
            }
            return;
        }
        if !state
            .index
            .as_ref()
            .is_some_and(|index| index.current(&vault, show_hidden))
        {
            state.index = Some(Arc::new(Index::new(vault, show_hidden)));
        }
        state.pending = Some(query.clone());
        publish(
            &mut state.open,
            &mut state.preferred,
            query.clone(),
            Vec::new(),
        );
        {
            let expected_vault = self.vault.clone();
            let expected_publication = self.source_publication_epoch;
            let vault = expected_vault.clone();
            let from_expected = from.clone();
            let index = state.index.as_ref().unwrap().clone();
            #[cfg(any(test, feature = "reader-test-support"))]
            let hold = if matches!(query.kind, Kind::Heading(_)) {
                HEADING_READ_HOLD.with(|hold| hold.borrow_mut().take())
            } else {
                NOTE_READ_HOLD.with(|hold| hold.borrow_mut().take())
            };
            state.task = Some(cx.spawn_in(window, async move |this, cx| {
                let worker_query = query.clone();
                let enriched = cx
                    .background_executor()
                    .spawn(async move {
                        let source = source.to_string();
                        if link_query(&source, worker_query.caret).as_ref() != Some(&worker_query) {
                            return Enriched::default();
                        }
                        let items = match worker_query.kind {
                            Kind::Note => index.search(&worker_query.query, &from),
                            Kind::Heading(_) => Vec::new(),
                            _ => catalog(&worker_query),
                        };
                        let mut enriched =
                            enrich_bound(&vault, &from, Some(&source), &worker_query, items);
                        #[cfg(any(test, feature = "reader-test-support"))]
                        if let Some((ready, held)) = hold {
                            let _ = ready.send(());
                            let _ = held.await;
                        }
                        if enriched
                            .heading
                            .as_ref()
                            .is_some_and(|source| !source.current())
                        {
                            enriched = enrich_bound(
                                &vault,
                                &from,
                                Some(&source),
                                &worker_query,
                                Vec::new(),
                            );
                        }
                        enriched
                    })
                    .await;
                let _ = this.update_in_own_window(cx, |this, window, cx| {
                    if !Arc::ptr_eq(&this.vault, &expected_vault)
                        || this.source_publication_epoch != expected_publication
                        || this.pane.current_rel != from_expected
                    {
                        return;
                    }
                    let Some(editing) = this.pane.editing.as_mut() else {
                        return;
                    };
                    if editing.input != input_entity {
                        return;
                    }
                    let input = editing.input.read(cx);
                    let current = (
                        input.source_stamp(),
                        input.selected_range(),
                        reader_ui_state::emoji_completion(cx),
                    );
                    if current != expected_seen
                        || editing.link_complete.seen.as_ref() != Some(&expected_seen)
                        || this.sidebar.show_hidden != show_hidden
                        || !editing.markdown
                        || input.ime_composing()
                        || !input.is_editable()
                        || editing.link_complete.dismissed == Some(query.start)
                    {
                        return;
                    }
                    editing.link_complete.pending = None;
                    let accept = std::mem::take(&mut editing.link_complete.accept_pending);
                    editing.link_complete.heading_source = enriched.heading;
                    let state = &mut editing.link_complete;
                    publish(&mut state.open, &mut state.preferred, query, enriched.rows);
                    if let Some(trigger) = accept {
                        if this
                            .pane
                            .editing
                            .as_ref()
                            .is_some_and(|editing| editing.link_complete.open.is_some())
                        {
                            this.link_complete_accept(None, trigger, window, cx);
                        } else if this.ime_allows(trigger, cx)
                            && input_entity.read(cx).focus_handle(cx).is_focused(window)
                        {
                            // An empty result (including code context) must not
                            // eat the user's ordinary Enter or Tab.
                            match trigger {
                                Trigger::Enter => window.dispatch_action(
                                    Box::new(Enter {
                                        secondary: false,
                                        shift: false,
                                    }),
                                    cx,
                                ),
                                Trigger::Tab => window.dispatch_action(Box::new(IndentInline), cx),
                                _ => {}
                            }
                        }
                    }
                    this.refresh_link_complete_metadata(cx);
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    /// Ctrl+Space (#2340): the caret's fence language list, with every language
    /// while nothing is typed, or reopened after Escape. Anywhere else the key
    /// goes on as before.
    fn show_code_languages(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_link_complete(window, cx);
        let Some(editing) = self.pane.editing.as_mut() else {
            cx.propagate();
            return;
        };
        let input = editing.input.read(cx);
        let query = (editing.markdown
            && input.selected_range().is_empty()
            && input.is_editable()
            && !input.ime_composing()
            && input.focus_handle(cx).is_focused(window))
        .then(|| caret_query(input))
        .flatten()
        .filter(|query| matches!(query.kind, Kind::Language));
        let Some(query) = query else {
            cx.propagate();
            return;
        };
        let state = &mut editing.link_complete;
        state.requested = Some(query.start);
        state.pasted = None;
        if state.dismissed == Some(query.start) {
            state.dismissed = None;
        }
        // Recompute even though the source and caret did not move.
        state.seen = None;
        self.refresh_link_complete(window, cx);
    }

    /// Internal hook for initial rows and keyboard paging; slot32's editor
    /// observer/actions/overlay hooks remain unchanged.
    fn refresh_link_complete_metadata(&mut self, cx: &mut Context<Self>) {
        let Some(editing) = self.pane.editing.as_mut() else {
            return;
        };
        let Some(open) = editing.link_complete.open.as_ref() else {
            return;
        };
        if !matches!(open.query.kind, Kind::Note) || editing.link_complete.metadata_task.is_some() {
            return;
        }
        let input = editing.input.read(cx);
        let seen = (
            input.source_stamp(),
            input.selected_range(),
            reader_ui_state::emoji_completion(cx),
        );
        if editing.link_complete.seen.as_ref() != Some(&seen)
            || !editing.markdown
            || !input.is_editable()
            || input.ime_composing()
            || !seen.1.is_empty()
        {
            return;
        }
        let page = MetadataPage {
            seen,
            query: open.query.clone(),
            root: self.vault.root.clone(),
            from: self.pane.current_rel.clone(),
            show_hidden: self.sidebar.show_hidden,
            rows: MetadataPage::rows(open),
        };
        if editing.link_complete.metadata_page.as_ref() == Some(&page) {
            return;
        }
        editing.link_complete.metadata_page = Some(page.clone());
        let input_entity = editing.input.clone();
        let expected_vault = self.vault.clone();
        let expected_publication = self.source_publication_epoch;
        let cache = editing.link_complete.metadata_cache.clone();
        editing.link_complete.metadata_task = Some(cx.spawn(async move |this, cx| {
            let request = page.clone();
            let updates = cx
                .background_executor()
                .spawn(async move { load_metadata(&request, &cache) })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(editing) = this.pane.editing.as_mut() else {
                    return;
                };
                if editing.input != input_entity {
                    return;
                }
                editing.link_complete.metadata_task = None;
                let input = editing.input.read(cx);
                let current = (
                    input.source_stamp(),
                    input.selected_range(),
                    reader_ui_state::emoji_completion(cx),
                );
                if Arc::ptr_eq(&this.vault, &expected_vault)
                    && this.source_publication_epoch == expected_publication
                    && this.pane.current_rel == page.from
                    && this.sidebar.show_hidden == page.show_hidden
                    && current == page.seen
                    && editing.link_complete.seen.as_ref() == Some(&page.seen)
                    && editing.markdown
                    && input.is_editable()
                    && !input.ime_composing()
                    && editing.link_complete.dismissed != Some(page.query.start)
                {
                    if let Some(open) = editing.link_complete.open.as_mut() {
                        if apply_metadata(open, &page, &current, updates) {
                            cx.notify();
                        }
                    }
                }
                // Coalesce rapid navigation/source edits to the latest visible
                // page after this worker finishes; never overlap page workers.
                this.refresh_link_complete_metadata(cx);
            });
        }));
    }

    /// The editor while its link list is open and may take keys.
    fn link_complete_input(&self, window: &Window, cx: &App) -> Option<Entity<EditorState>> {
        let editing = self.pane.editing.as_ref()?;
        if editing.link_complete.open.is_none()
            && !editing
                .link_complete
                .pending
                .as_ref()
                .is_some_and(|query| matches!(query.kind, Kind::Note))
        {
            return None;
        }
        let input = editing.input.read(cx);
        let current = (
            input.source_stamp(),
            input.selected_range(),
            reader_ui_state::emoji_completion(cx),
        );
        if !editing.markdown
            || editing.link_complete.seen.as_ref() != Some(&current)
            || editing.link_complete.from != self.pane.current_rel
            || !editing
                .link_complete
                .index
                .as_ref()
                .is_some_and(|index| index.current(&self.vault, self.sidebar.show_hidden))
        {
            return None;
        }
        if editing
            .link_complete
            .open
            .as_ref()
            .is_some_and(|open| matches!(open.query.kind, Kind::Emoji))
            && !reader_ui_state::emoji_completion(cx)
        {
            return None;
        }
        (input.focus_handle(cx).is_focused(window)
            && input.is_editable()
            && input.selected_range().is_empty()
            && !input.ime_composing())
        .then(|| editing.input.clone())
    }

    fn link_complete_step(&mut self, delta: isize, window: &Window, cx: &mut Context<Self>) {
        if self.link_complete_input(window, cx).is_none() {
            return;
        }
        let Some(open) = self
            .pane
            .editing
            .as_mut()
            .and_then(|editing| editing.link_complete.open.as_mut())
        else {
            return;
        };
        let count = open.items.len() as isize;
        if count == 0 {
            return;
        }
        open.selected = (open.selected as isize + delta).rem_euclid(count) as usize;
        self.refresh_link_complete_metadata(cx);
        cx.stop_propagation();
        cx.notify();
    }

    fn link_complete_dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_link_complete(window, cx);
        if let Some(editing) = self
            .pane
            .editing
            .as_mut()
            .filter(|editing| editing.link_complete.heading_accepting)
        {
            editing.link_complete.task = None;
            editing.link_complete.heading_accepting = false;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.link_complete_input(window, cx).is_none() {
            return;
        }
        if let Some(editing) = self.pane.editing.as_mut() {
            let state = &mut editing.link_complete;
            state.dismissed = state
                .open
                .take()
                .map(|open| open.query.start)
                .or_else(|| state.pending.take().map(|query| query.start));
            state.pending = None;
            state.accept_pending = None;
            state.task = None;
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn link_complete_accept_row(
        &mut self,
        intent: &RowIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(choice) = self.pane.editing.as_ref().and_then(|editing| {
            intent.choice(
                editing.link_complete.open.as_ref()?,
                editing.input.read(cx).source_stamp(),
            )
        }) else {
            return;
        };
        self.link_complete_accept(Some(choice), Trigger::Text, window, cx);
    }

    /// Write the chosen note's link: row `choice`, or the highlighted one.
    pub(super) fn link_complete_accept(
        &mut self,
        choice: Option<usize>,
        trigger: Trigger,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ime_allows(trigger, cx) {
            return;
        }
        self.refresh_link_complete(window, cx);
        let Some(input) = self.link_complete_input(window, cx) else {
            return;
        };
        let Some(editing) = self.pane.editing.as_mut() else {
            return;
        };
        let Some(open) = editing.link_complete.open.take() else {
            if choice.is_none()
                && editing
                    .link_complete
                    .pending
                    .as_ref()
                    .is_some_and(|query| matches!(query.kind, Kind::Note))
            {
                editing.link_complete.accept_pending = Some(trigger);
                cx.stop_propagation();
            }
            return;
        };
        let Some(item) = open.items.get(choice.unwrap_or(open.selected)) else {
            return;
        };
        editing.link_complete.dismissed = Some(open.query.start);
        cx.stop_propagation();
        let text = input.read(cx).value();
        // The list was computed for this text and caret; anything else is stale.
        if link_query(&text, input.read(cx).selected_range().start).as_ref() != Some(&open.query) {
            cx.notify();
            return;
        }
        if let Some(source) = editing.link_complete.heading_source.take() {
            let expected = editing.link_complete.seen.clone().unwrap();
            let query = open.query.clone();
            let target = item.target.clone();
            let vault = self.vault.clone();
            let expected_publication = self.source_publication_epoch;
            let from = self.pane.current_rel.clone();
            let show_hidden = self.sidebar.show_hidden;
            let input_entity = input.clone();
            #[cfg(any(test, feature = "reader-test-support"))]
            let hold = HEADING_ACCEPT_HOLD.with(|hold| hold.borrow_mut().take());
            editing.link_complete.heading_accepting = true;
            editing.link_complete.task = Some(cx.spawn_in(window, async move |this, cx| {
                let valid = cx
                    .background_executor()
                    .spawn(async move {
                        #[cfg(any(test, feature = "reader-test-support"))]
                        if let Some((ready, held)) = hold {
                            let _ = ready.send(());
                            let _ = held.await;
                        }
                        source.current()
                    })
                    .await;
                let _ = this.update_in_own_window(cx, |reader, window, cx| {
                    if !Arc::ptr_eq(&reader.vault, &vault)
                        || reader.source_publication_epoch != expected_publication
                        || reader.pane.current_rel != from
                        || reader.sidebar.show_hidden != show_hidden
                    {
                        return;
                    }
                    let Some(editing) = reader.pane.editing.as_mut() else {
                        return;
                    };
                    if editing.input != input_entity || !editing.link_complete.heading_accepting {
                        return;
                    }
                    editing.link_complete.heading_accepting = false;
                    let state = input_entity.read(cx);
                    let current = (
                        state.source_stamp(),
                        state.selected_range(),
                        reader_ui_state::emoji_completion(cx),
                    );
                    if current != expected
                        || !editing.markdown
                        || !state.is_editable()
                        || state.ime_composing()
                        || !state.focus_handle(cx).is_focused(window)
                        || link_query(&state.value(), state.selected_range().start).as_ref()
                            != Some(&query)
                    {
                        return;
                    }
                    if !valid {
                        // The chosen target changed while the popup was open.
                        // Keep the draft and recompute this same query once.
                        editing.link_complete.dismissed = None;
                        editing.link_complete.seen = None;
                        reader.refresh_link_complete(window, cx);
                        cx.notify();
                        return;
                    }
                    let (edits, caret) = completion(&state.value(), &query, &target);
                    let applied = input_entity.update(cx, |state, cx| {
                        state.replace_source_edits(&edits, caret..caret, window, cx)
                    });
                    if let Some(editing) = reader.pane.editing.as_ref().filter(|_| applied) {
                        editing.reveal_caret(cx);
                    }
                    cx.notify();
                });
            }));
            cx.notify();
            return;
        }
        let (edits, caret) = completion(&text, &open.query, &item.target);
        let applied = input.update(cx, |state, cx| {
            state.replace_source_edits(&edits, caret..caret, window, cx)
        });
        if let Some(editing) = self.pane.editing.as_ref().filter(|_| applied) {
            editing.reveal_caret(cx);
        }
        cx.notify();
    }

    /// Up, Down, Enter, Tab and Escape go to the list while it is open,
    /// before the list keys, code comforts and the input see them.
    pub(super) fn link_complete_actions(&self, column: Div, cx: &mut Context<Self>) -> Div {
        column
            .capture_action(
                cx.listener(|this, _: &MoveUp, window, cx| this.link_complete_step(-1, window, cx)),
            )
            .capture_action(
                cx.listener(|this, _: &MoveDown, window, cx| {
                    this.link_complete_step(1, window, cx)
                }),
            )
            .capture_action(cx.listener(|this, action: &Enter, window, cx| {
                if !action.secondary && !action.shift {
                    this.link_complete_accept(None, Trigger::Enter, window, cx)
                }
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                this.link_complete_accept(None, Trigger::Tab, window, cx)
            }))
            .capture_action(
                cx.listener(|this, _: &Escape, window, cx| this.link_complete_dismiss(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ShowCodeLanguages, window, cx| {
                this.show_code_languages(window, cx)
            }))
    }

    /// The list under the caret, while the editor has focus.
    pub(super) fn render_link_complete(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let input = self.link_complete_input(window, cx)?;
        let open = self.pane.editing.as_ref()?.link_complete.open.as_ref()?;
        let state = input.read(cx);
        // The painted editor: the Live Preview host or the native input.
        let caret = self
            .pane
            .editing
            .as_ref()?
            .range_to_bounds(&(open.query.caret..open.query.caret), cx)?;
        Some(completion_ui::render_link_complete(
            open,
            state.source_stamp(),
            caret,
            Rc::new(cx.listener(|this, intent: &RowIntent, window, cx| {
                this.link_complete_accept_row(intent, window, cx);
            })),
            cx,
        ))
    }
}
