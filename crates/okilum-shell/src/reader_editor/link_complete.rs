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
use gpui_component::input::projection::SourceStamp;
use gpui_component::input::{Enter, Escape, IndentInline, MoveDown, MoveUp, RopeExt as _};
use okilum_shell_editor::reader_editor::inline_complete as providers;
use okilum_shell_text::inline_completion::{
    apply_metadata, catalog, completion, enrich_bound, is_complete_language, line_query,
    link_query, load_metadata, publish, Enriched, HeadingSource, Index, LinkQuery, MetadataPage,
    MetadataRevision, Open, PreferredRow, RowIntent, MAX_ROWS,
};
use providers::Kind;
use std::ops::Range;

gpui::actions!(okilum, [ShowCodeLanguages]);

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

#[cfg(test)]
type HeadingHold = (
    futures::channel::oneshot::Sender<()>,
    futures::channel::oneshot::Receiver<()>,
);
#[cfg(test)]
thread_local! {
    static NOTE_READ_HOLD: std::cell::RefCell<Option<HeadingHold>> = const { std::cell::RefCell::new(None) };
    static HEADING_READ_HOLD: std::cell::RefCell<Option<HeadingHold>> = const { std::cell::RefCell::new(None) };
    static HEADING_ACCEPT_HOLD: std::cell::RefCell<Option<HeadingHold>> = const { std::cell::RefCell::new(None) };
}

/// Per editor: what the list shows, and what it was computed for.
#[derive(Default)]
pub(super) struct State {
    seen: Option<(
        gpui_component::input::projection::SourceStamp,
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

#[cfg(test)]
thread_local! {
    static REFRESH_TIMES: std::cell::RefCell<Vec<f64>> = const { std::cell::RefCell::new(Vec::new()) };
}
#[cfg(test)]
struct RefreshTiming(std::time::Instant);
#[cfg(test)]
impl Drop for RefreshTiming {
    fn drop(&mut self) {
        REFRESH_TIMES.with(|samples| {
            samples
                .borrow_mut()
                .push(self.0.elapsed().as_secs_f64() * 1000.0)
        });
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
        #[cfg(test)]
        let _timing = RefreshTiming(std::time::Instant::now());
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
            #[cfg(test)]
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
                        #[cfg(test)]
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
            #[cfg(test)]
            let hold = HEADING_ACCEPT_HOLD.with(|hold| hold.borrow_mut().take());
            editing.link_complete.heading_accepting = true;
            editing.link_complete.task = Some(cx.spawn_in(window, async move |this, cx| {
                let valid = cx
                    .background_executor()
                    .spawn(async move {
                        #[cfg(test)]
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
                    input_entity.update(cx, |state, cx| {
                        state.replace_source_edits(&edits, caret..caret, window, cx);
                    });
                    cx.notify();
                });
            }));
            cx.notify();
            return;
        }
        let (edits, caret) = completion(&text, &open.query, &item.target);
        input.update(cx, |state, cx| {
            state.replace_source_edits(&edits, caret..caret, window, cx)
        });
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
        let caret = state.range_to_bounds(&(open.query.caret..open.query.caret))?;
        let p = brand::palette(cx);
        let visible = providers::visible_rows(open.items.len(), open.selected, MAX_ROWS);
        let rows = open
            .items
            .iter()
            .enumerate()
            .skip(visible.start)
            .take(visible.len())
            .map(|(i, item)| {
                let selected = i == open.selected;
                let intent = RowIntent {
                    query: open.query.clone(),
                    source: state.source_stamp(),
                    path: item.path.clone(),
                    target: item.target.clone(),
                };
                h_flex()
                    .id(("link-complete-row", i))
                    .debug_selector(move || format!("link-complete-{i}"))
                    .h(px(28.))
                    .px_2()
                    .gap_2()
                    .rounded_md()
                    .cursor_pointer()
                    .when(selected, |row| row.bg(p.selected))
                    .hover(move |row| row.bg(p.selected))
                    .child(
                        Icon::new(IconName::FileText)
                            .small()
                            .text_color(p.text_muted),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .max_w(px(220.))
                            .text_ellipsis()
                            .child(item.title.clone()),
                    )
                    .when(!item.folder.is_empty(), |row| {
                        row.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_ellipsis()
                                .text_color(p.text_muted)
                                .child(item.folder.replace('/', " › ")),
                        )
                    })
                    .children(item.badge.as_ref().map(|kind| {
                        let tones = [p.info, p.success, p.warning, p.accent];
                        let tone =
                            tones[kind.bytes().fold(0usize, |n, b| n.wrapping_add(b as usize))
                                % tones.len()];
                        div()
                            .px_1()
                            .rounded_sm()
                            .text_xs()
                            .bg(tone.opacity(0.10))
                            .text_color(tone)
                            .child(kind.clone())
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.link_complete_accept_row(&intent, window, cx);
                        }),
                    )
            });
        Some(
            deferred(
                anchored()
                    .position(point(caret.left(), caret.bottom() + px(4.)))
                    .snap_to_window_with_margin(px(12.))
                    .child(
                        v_flex()
                            .id("link-complete")
                            .debug_selector(|| "link-complete".into())
                            .occlude()
                            .on_prepaint(gpui_base::GlobalState::record_native_overlay)
                            .w(px(360.))
                            .p_1()
                            .rounded_lg()
                            .shadow_lg()
                            .bg(p.surface)
                            .text_color(p.text)
                            .text_size(px(13.))
                            .children(rows),
                    ),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use gpui_component::input::Undo;
    use okilum_shell_text::inline_completion::target_for;

    /// `|` is the caret.
    fn at(text: &str) -> (String, usize) {
        let caret = text.find('|').unwrap();
        (text.replacen('|', "", 1), caret)
    }

    struct Note {
        reader: Entity<Reader>,
        input: Entity<EditorState>,
        _directory: tempfile::TempDir,
    }

    fn open(cx: &mut TestAppContext) -> (Note, &mut VisualTestContext) {
        open_fixture(cx, &[], "\n")
    }

    fn open_fixture<'a>(
        cx: &'a mut TestAppContext,
        corpus: &[String],
        source: &str,
    ) -> (Note, &'a mut VisualTestContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            bind_keys(cx);
        });
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("vault");
        for folder in ["Projects", "Archive"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        std::fs::write(root.join("note.md"), source).unwrap();
        let defaults =
            ["Recipes.md", "Projects/Roadmap.md", "Archive/Roadmap.md"].map(String::from);
        for note in if corpus.is_empty() {
            &defaults[..]
        } else {
            corpus
        } {
            let path = root.join(note);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "# x\n").unwrap();
        }
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        open_path: Some(root.join("note.md")),
                        index_dir: Some(directory.path().join("index")),
                        session_directory: Some(directory.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| r.toggle_source(window, cx));
        visual.run_until_parked();
        let input = reader.read_with(visual, |r, _| {
            r.pane.editing.as_ref().unwrap().input.clone()
        });
        (
            Note {
                reader,
                input,
                _directory: directory,
            },
            visual,
        )
    }

    fn set(note: &Note, visual: &mut VisualTestContext, text: &str) {
        let (text, caret) = at(text);
        note.input
            .update_in(visual, |i, window, cx| i.set_value(text, window, cx));
        note.input
            .update(visual, |i, cx| i.set_selected_range(caret..caret, cx));
        visual.run_until_parked();
    }

    fn shown(note: &Note, visual: &mut VisualTestContext) -> String {
        note.input.read_with(visual, |i, _| {
            let mut text = i.value().to_string();
            text.insert(i.selected_range().start, '|');
            text
        })
    }

    fn typed(visual: &mut VisualTestContext, text: &str) {
        for ch in text.chars() {
            visual.simulate_input(&ch.to_string());
            visual.run_until_parked();
        }
    }

    fn keys(visual: &mut VisualTestContext, keys: &str) {
        visual.simulate_keystrokes(keys);
        visual.run_until_parked();
    }

    /// The rows on offer, by path; `None` while the list is closed.
    fn offered(note: &Note, visual: &mut VisualTestContext) -> Option<Vec<String>> {
        note.reader.read_with(visual, |r, _| {
            let open = r.pane.editing.as_ref()?.link_complete.open.as_ref()?;
            Some(open.items.iter().map(|c| c.path.clone()).collect())
        })
    }

    fn undo(visual: &mut VisualTestContext) {
        visual.dispatch_action(Undo);
        visual.run_until_parked();
    }

    fn hold_heading(
        accept: bool,
    ) -> (
        futures::channel::oneshot::Receiver<()>,
        futures::channel::oneshot::Sender<()>,
    ) {
        let (ready, reached) = futures::channel::oneshot::channel();
        let (release, held) = futures::channel::oneshot::channel();
        let hold = if accept {
            &HEADING_ACCEPT_HOLD
        } else {
            &HEADING_READ_HOLD
        };
        hold.with(|slot| {
            assert!(slot.borrow().is_none());
            *slot.borrow_mut() = Some((ready, held));
        });
        (reached, release)
    }

    fn heading_targets(note: &Note, visual: &mut VisualTestContext) -> Vec<String> {
        note.reader.read_with(visual, |reader, _| {
            reader
                .pane
                .editing
                .as_ref()
                .unwrap()
                .link_complete
                .open
                .as_ref()
                .map(|open| open.items.iter().map(|row| row.target.clone()).collect())
                .unwrap_or_default()
        })
    }

    fn named_path(note: &Note) -> PathBuf {
        note._directory.path().join("vault/Recipes.md")
    }

    #[gpui::test]
    fn named_heading_read_recomputes_a_target_changed_before_publication(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        std::fs::write(named_path(&note), "# Before\n").unwrap();
        let (mut reached, release) = hold_heading(false);
        set(&note, visual, "[[Recipes#|");
        assert_eq!(
            reached.try_recv(),
            Ok(Some(())),
            "actual named-source worker reached hold"
        );
        assert!(
            offered(&note, visual).is_none(),
            "no unvalidated rows published"
        );
        std::fs::write(named_path(&note), "# After\n").unwrap();
        release.send(()).unwrap();
        visual.run_until_parked();
        assert_eq!(heading_targets(&note, visual), ["Recipes#After"]);
        keys(visual, "tab");
        assert_eq!(shown(&note, visual), "[[Recipes#After]]|");
        undo(visual);
        assert_eq!(
            shown(&note, visual),
            "[[Recipes#|",
            "one acceptance, one Undo"
        );
    }

    #[gpui::test]
    fn named_heading_accept_rejects_changed_or_deleted_target_and_keeps_draft(
        cx: &mut TestAppContext,
    ) {
        let (note, visual) = open(cx);
        std::fs::write(named_path(&note), "# Before\n").unwrap();
        set(&note, visual, "[[Recipes#|");
        assert_eq!(
            heading_targets(&note, visual),
            ["Recipes#Before"],
            "positive control"
        );
        std::fs::write(named_path(&note), "# After\n").unwrap();
        keys(visual, "tab");
        assert_eq!(
            shown(&note, visual),
            "[[Recipes#|",
            "stale row does not edit the draft"
        );
        assert_eq!(
            heading_targets(&note, visual),
            ["Recipes#After"],
            "fresh target recomputed"
        );
        keys(visual, "tab");
        assert_eq!(shown(&note, visual), "[[Recipes#After]]|");
        undo(visual);
        assert_eq!(shown(&note, visual), "[[Recipes#|");
        // A new input session offers the current target again before deletion.
        set(&note, visual, "next [[Recipes#|");
        assert_eq!(heading_targets(&note, visual), ["Recipes#After"]);
        std::fs::remove_file(named_path(&note)).unwrap();
        keys(visual, "enter");
        assert_eq!(shown(&note, visual), "next [[Recipes#|");
        assert!(offered(&note, visual).is_none());
    }

    #[gpui::test]
    fn named_heading_click_and_unsaved_heading_share_undo_in_live_preview(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        note.reader.update_in(visual, |reader, window, cx| {
            reader.set_live_preview(true, window, cx)
        });
        visual.run_until_parked();
        std::fs::write(named_path(&note), "# Goals\r\n").unwrap();
        set(&note, visual, "See [[Recipes#Go|");
        assert_eq!(heading_targets(&note, visual), ["Recipes#Goals"]);
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let row = visual
            .debug_bounds("link-complete-0")
            .expect("named heading row is painted");
        visual.simulate_click(row.center(), Modifiers::none());
        visual.run_until_parked();
        assert_eq!(shown(&note, visual), "See [[Recipes#Goals]]|");
        undo(visual);
        assert_eq!(shown(&note, visual), "See [[Recipes#Go|");
        set(&note, visual, "# Unsaved\n\n[[#Un|");
        assert_eq!(heading_targets(&note, visual), ["#Unsaved"]);
        keys(visual, "tab");
        assert_eq!(shown(&note, visual), "# Unsaved\n\n[[#Unsaved]]|");
        undo(visual);
        assert_eq!(shown(&note, visual), "# Unsaved\n\n[[#Un|");
        assert!(note.reader.read_with(visual, |reader, _| {
            reader.pane.editing.as_ref().unwrap().live_preview.enabled
        }));
    }

    #[gpui::test]
    fn named_heading_pending_acceptance_cannot_outlive_escape_source_or_caret(
        cx: &mut TestAppContext,
    ) {
        let (note, visual) = open(cx);
        std::fs::write(named_path(&note), "# Goals\n").unwrap();
        for action in ["escape", "source", "caret"] {
            let original = format!("{action} [[Recipes#|");
            set(&note, visual, &original);
            assert_eq!(
                heading_targets(&note, visual),
                ["Recipes#Goals"],
                "{action} positive control"
            );
            let (mut reached, release) = hold_heading(true);
            keys(visual, "tab");
            assert_eq!(
                reached.try_recv(),
                Ok(Some(())),
                "accept validation actually started: {action}"
            );
            assert_eq!(shown(&note, visual), original, "no premature edit");
            match action {
                "escape" => keys(visual, "escape"),
                "source" => set(&note, visual, "replacement draft|"),
                "caret" => keys(visual, "left"),
                _ => unreachable!(),
            }
            let retained = shown(&note, visual);
            // Cancellation may already have dropped the receiver; either outcome
            // must leave this exact draft and caret unchanged after worker wake.
            let _ = release.send(());
            visual.run_until_parked();
            assert_eq!(
                shown(&note, visual),
                retained,
                "late {action} result must not edit"
            );
        }
        set(&note, visual, "healthy [[Recipes#|");
        keys(visual, "enter");
        assert_eq!(
            shown(&note, visual),
            "healthy [[Recipes#Goals]]|",
            "uncancelled control"
        );
        undo(visual);
        assert_eq!(shown(&note, visual), "healthy [[Recipes#|");
    }

    #[gpui::test]
    fn source_changes_with_the_same_query_cannot_accept_old_headings(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        set(&note, visual, "# Old goals\n\n[[#|");
        assert!(
            offered(&note, visual).is_some(),
            "positive control: headings loaded"
        );
        note.input.update_in(visual, |input, window, cx| {
            let text = "# New goals\n\n[[#";
            input.set_value(text, window, cx);
            input.set_selected_range(text.len()..text.len(), cx);
        });
        // Before queued refresh/worker publication, the query and caret are
        // unchanged but the candidate belongs to a different source revision.
        note.reader.update_in(visual, |reader, window, cx| {
            assert!(reader.link_complete_input(window, cx).is_none());
            reader.link_complete_accept(None, Trigger::Tab, window, cx);
        });
        assert_eq!(shown(&note, visual), "# New goals\n\n[[#|");
        visual.run_until_parked();
        keys(visual, "tab");
        assert_eq!(shown(&note, visual), "# New goals\n\n[[#New goals]]|");
    }

    #[gpui::test]
    fn keyboard_reaches_catalog_tail_in_the_same_popup(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        for source in [":|", "```r|", "/|"] {
            set(&note, visual, source);
            let target = note.reader.read_with(visual, |reader, _| {
                let open = reader
                    .pane
                    .editing
                    .as_ref()
                    .unwrap()
                    .link_complete
                    .open
                    .as_ref()
                    .unwrap();
                open.items.last().unwrap().target.clone()
            });
            keys(visual, "up");
            visual.update(|window, cx| window.draw(cx).clear(cx));
            let last = note.reader.read_with(visual, |reader, _| {
                let open = reader
                    .pane
                    .editing
                    .as_ref()
                    .unwrap()
                    .link_complete
                    .open
                    .as_ref()
                    .unwrap();
                assert_eq!(open.selected, open.items.len() - 1);
                open.selected
            });
            assert!(visual
                .debug_bounds(format!("link-complete-{last}").leak())
                .is_some());
            keys(visual, "tab");
            assert!(shown(&note, visual).contains(&target));
            undo(visual);
            assert_eq!(shown(&note, visual), source);
        }
    }

    fn hold_notes() -> (
        futures::channel::oneshot::Receiver<()>,
        futures::channel::oneshot::Sender<()>,
    ) {
        let (ready, reached) = futures::channel::oneshot::channel();
        let (release, held) = futures::channel::oneshot::channel();
        NOTE_READ_HOLD.with(|slot| *slot.borrow_mut() = Some((ready, held)));
        (reached, release)
    }

    #[gpui::test]
    fn enter_while_changed_note_query_is_pending_accepts_fresh_best_once(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        set(&note, visual, "[[rec|");
        assert_eq!(
            offered(&note, visual).unwrap()[0],
            "Recipes.md",
            "positive control: previous best"
        );
        let (mut reached, release) = hold_notes();
        set(&note, visual, "[[road|");
        assert_eq!(reached.try_recv(), Ok(Some(())), "actual note worker held");
        keys(visual, "enter");
        assert_eq!(
            shown(&note, visual),
            "[[road|",
            "Enter waits without a newline"
        );
        assert!(note.reader.read_with(visual, |r, _| r
            .pane
            .editing
            .as_ref()
            .unwrap()
            .link_complete
            .accept_pending
            .is_some()));
        release.send(()).unwrap();
        visual.run_until_parked();
        assert_eq!(shown(&note, visual), "[[Archive/Roadmap]]|");
        undo(visual);
        assert_eq!(shown(&note, visual), "[[road|", "one-step Undo");
    }

    #[gpui::test]
    fn pending_enter_with_no_match_returns_to_the_editor(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        let (mut reached, release) = hold_notes();
        set(&note, visual, "[[zzzz|");
        assert_eq!(
            reached.try_recv(),
            Ok(Some(())),
            "positive control: empty search actually ran"
        );
        keys(visual, "enter");
        assert_eq!(shown(&note, visual), "[[zzzz|");
        release.send(()).unwrap();
        visual.run_until_parked();
        assert!(
            shown(&note, visual).contains('\n'),
            "no match leaves ordinary Enter available"
        );
        assert!(offered(&note, visual).is_none());
    }

    #[gpui::test]
    fn pending_enter_cannot_outlive_escape_caret_source_or_ime(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        for cancel in ["escape", "caret", "source", "ime"] {
            set(&note, visual, "plain|");
            let (mut reached, release) = hold_notes();
            set(&note, visual, "[[road|");
            assert_eq!(
                reached.try_recv(),
                Ok(Some(())),
                "positive control: {cancel} worker held"
            );
            keys(visual, "enter");
            match cancel {
                "escape" => keys(visual, "escape"),
                "caret" => {
                    note.input
                        .update(visual, |i, cx| i.set_selected_range(0..0, cx));
                    visual.run_until_parked();
                }
                "source" => set(&note, visual, "plain|"),
                "ime" => {
                    use gpui::EntityInputHandler as _;
                    visual.update(|window, cx| {
                        note.input.update(cx, |i, cx| {
                            i.replace_and_mark_text_in_range(None, "に", Some(1..1), window, cx)
                        })
                    });
                    visual.run_until_parked();
                }
                _ => unreachable!(),
            }
            let draft = shown(&note, visual);
            let _ = release.send(());
            visual.run_until_parked();
            assert_eq!(
                shown(&note, visual),
                draft,
                "{cancel} cancels queued acceptance"
            );
            if cancel == "escape" {
                assert!(offered(&note, visual).is_none());
            }
        }
    }

    #[gpui::test]
    fn popup_waits_during_preedit_and_commit_enter_settle(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        set(&note, visual, "|");
        visual.update(|window, cx| {
            note.input.update(cx, |i, cx| {
                i.replace_and_mark_text_in_range(None, "[[rec", None, window, cx);
            })
        });
        visual.run_until_parked();
        assert!(
            note.input.read_with(visual, |i, _| i.ime_composing()),
            "positive control: preedit is active"
        );
        assert!(offered(&note, visual).is_none());
        visual.update(|window, cx| {
            note.input.update(cx, |i, cx| {
                let marked = i.marked_text_range(window, cx);
                assert!(marked.is_some());
                i.replace_text_in_range(marked, "[[rec", window, cx);
            })
        });
        visual.run_until_parked();
        assert!(
            offered(&note, visual).is_some(),
            "committed trigger is typing"
        );
        note.reader.update_in(visual, |r, window, cx| {
            r.link_complete_accept(None, Trigger::Enter, window, cx)
        });
        assert_eq!(
            shown(&note, visual),
            "[[rec|",
            "commit Enter does not accept"
        );
        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(600));
        visual.run_until_parked();
        keys(visual, "enter");
        assert_eq!(
            shown(&note, visual),
            "[[Recipes]]|",
            "positive control: settled Enter accepts"
        );
        undo(visual);
        assert_eq!(shown(&note, visual), "[[rec|", "one acceptance Undo");
    }

    #[gpui::test]
    fn paste_ending_in_a_trigger_stays_closed_but_typing_resumes(cx: &mut TestAppContext) {
        use gpui_component::input::{
            clipboard::{ClipboardReadError, ClipboardReadRequest, ExactClipboardProvider},
            Paste,
        };
        struct Exact(String);
        impl ExactClipboardProvider for Exact {
            fn read_text_now(&self, _: &App) -> Option<Result<Option<String>, ClipboardReadError>> {
                Some(Ok(Some(self.0.clone())))
            }
            fn read_text(
                &self,
                _: ClipboardReadRequest,
                _: &App,
            ) -> Task<Result<Option<String>, ClipboardReadError>> {
                Task::ready(Ok(Some(self.0.clone())))
            }
        }
        let (note, visual) = open(cx);
        for text in ["[[", "[[rec", "/", ":smi", "```ru"] {
            set(&note, visual, "|");
            note.input.update_in(visual, |input, window, cx| {
                input.set_exact_clipboard_provider(Some(Arc::new(Exact(text.into()))), cx);
                input.focus_handle(cx).focus(window, cx);
                window.activate_window();
            });
            visual.dispatch_action(Paste);
            visual.run_until_parked();
            assert_eq!(
                shown(&note, visual),
                format!("{text}|"),
                "actual paste inserted"
            );
            assert!(
                offered(&note, visual).is_none(),
                "paste {text} must not open popup"
            );
        }
        typed(visual, "s");
        assert!(
            offered(&note, visual).is_some(),
            "positive control: typing after pasted trigger opens popup"
        );
        set(&note, visual, "|");
        typed(visual, "[[rec");
        assert!(
            offered(&note, visual).is_some(),
            "positive control: typing opens popup"
        );
    }

    #[gpui::test]
    fn actual_popup_suppresses_code_and_reopens_in_prose(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        for source in [
            "`[[rec|`",
            "``[[rec|``",
            "``line\n[[rec|``",
            "```rust\n[[rec|\n```",
            "~~~\n[[rec|\n~~~",
            "    [[rec|",
            "\t[[rec|",
        ] {
            set(&note, visual, source);
            assert!(offered(&note, visual).is_none(), "code: {source}");
        }
        set(&note, visual, "```rust\n[[rec\n````\n[[rec|");
        assert_eq!(
            offered(&note, visual).unwrap()[0],
            "Recipes.md",
            "positive control: after code"
        );
    }

    /// Exercise the real popup, worker, resolver and Undo with an on-disk
    /// synthetic inventory. Rank is measured for named intents, not inferred
    /// from a scorer-only fixture or claimed for every possible note title.
    #[gpui::test]
    fn intended_notes_in_5576_are_selectable_with_three_or_four_characters(
        cx: &mut TestAppContext,
    ) {
        let intents = [
            ("rec", "Kitchen/Recipes.md"),
            ("road", "Projects/Roadmap.md"),
            ("road", "Archive/Roadmap.md"),
            ("mac", "Hardware/Macbook.md"),
            ("quan", "Science/Quantum.md"),
            ("éla", "Writing/Élan.md"),
            ("slee", "Health/Sleep.md"),
            ("w/no", "Work/Notes.md"),
            ("guit", "Music/Guitar.md"),
            ("rus", "Code/Rust.md"),
            ("tok", "Travel/Tokyo.md"),
            ("budg", "Finance/Budget.md"),
        ];
        let mut corpus: Vec<String> = intents.iter().map(|(_, path)| (*path).into()).collect();
        let topics = [
            "biology",
            "calculus",
            "history",
            "design",
            "gardening",
            "photography",
        ];
        while corpus.len() < 5575 {
            let n = corpus.len();
            corpus.push(format!(
                "Library/Group {}/Observation {n:04} about {}.md",
                n % 73,
                topics[n % topics.len()]
            ));
        }
        let (note, visual) = open_fixture(cx, &corpus, "\n");
        assert_eq!(
            note.reader.read_with(visual, |r, _| r.vault.notes.len()),
            5576
        );
        let mut measurements = Vec::new();
        REFRESH_TIMES.with(|times| times.borrow_mut().clear());
        for (query, path) in intents {
            set(&note, visual, "See [[|");
            let start = std::time::Instant::now();
            typed(visual, query);
            let offered = offered(&note, visual).expect("actual worker published candidates");
            let rank = offered
                .iter()
                .position(|p| p == path)
                .expect("intended note found");
            assert!(rank < MAX_ROWS, "{query}: intended {path} at rank {rank}");
            for _ in 0..rank {
                keys(visual, "down");
            }
            visual.update(|window, cx| window.draw(cx).clear(cx));
            assert!(
                visual
                    .debug_bounds(
                        [
                            "link-complete-0",
                            "link-complete-1",
                            "link-complete-2",
                            "link-complete-3",
                            "link-complete-4",
                            "link-complete-5",
                            "link-complete-6",
                            "link-complete-7"
                        ][rank]
                    )
                    .is_some(),
                "intended row painted"
            );
            let elapsed = start.elapsed().as_secs_f64() * 1000.0;
            let target = note
                .reader
                .read_with(visual, |r, _| target_for(&r.vault, path, "note.md"));
            keys(visual, "enter");
            assert_eq!(shown(&note, visual), format!("See [[{target}]]|"));
            undo(visual);
            assert_eq!(
                shown(&note, visual),
                format!("See [[{query}|"),
                "single acceptance Undo"
            );
            measurements.push(serde_json::json!({"query": query, "characters": query.chars().count(),
                "intended": path, "rank_one_based": rank + 1, "candidates": offered.len(), "query_to_draw_ms": elapsed}));
        }
        let mut refresh_ms = REFRESH_TIMES.with(|times| times.borrow().clone());
        assert!(
            refresh_ms.len() >= intents.len() * 3,
            "positive control: actual UI refresh callbacks sampled"
        );
        refresh_ms.sort_by(f64::total_cmp);
        let max_ms = *refresh_ms.last().unwrap();
        assert!(
            max_ms < 16.0,
            "UI completion refresh exceeds one 60 Hz frame: {max_ms} ms"
        );
        diagnostic_println!(
            "COMPLETION_UI_REFRESH {}",
            serde_json::json!({"notes": 5576, "samples": refresh_ms.len(),
                "p50_ms": refresh_ms[refresh_ms.len()/2], "p95_ms": refresh_ms[refresh_ms.len()*95/100],
                "max_ms": max_ms, "budget_ms": 16,
                "boundary": "synchronous refresh_link_complete; ranking/context validation on background executor"})
        );
        diagnostic_println!(
            "COMPLETION_5576 {}",
            serde_json::json!({"corpus": "synthetic-topic-and-folder-inventory",
            "notes": 5576, "boundary": "GPUI-test-worker-to-popup-draw", "measurements": measurements})
        );
    }

    #[gpui::test]
    fn large_source_pending_worker_keeps_ui_refresh_bounded(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        let mut source = "paragraph\n\n".repeat(((1 << 20) - 8192 - 6) / 11);
        source.push_str(&"x".repeat((1 << 20) - 8192 - 6 - source.len()));
        source.push_str(&"🙂".repeat(2048));
        source.push_str(" [[rec|");
        assert_eq!(source.len() - 1, 1 << 20);
        // The 1 KiB lookbehind starts inside an emoji, far past column 1024.
        assert!(!source.is_char_boundary((1 << 20) - 1024));
        let (mut reached, release) = hold_notes();
        REFRESH_TIMES.with(|times| times.borrow_mut().clear());
        set(&note, visual, &source);
        assert_eq!(
            reached.try_recv(),
            Ok(Some(())),
            "positive control: 1 MiB source worker reached hold"
        );
        let samples = REFRESH_TIMES.with(|times| times.borrow().clone());
        assert!(!samples.is_empty());
        let max = samples.iter().copied().fold(0.0, f64::max);
        assert!(max < 16.0, "bounded UI query: {max} ms");
        release.send(()).unwrap();
        visual.run_until_parked();
        assert_eq!(
            offered(&note, visual).unwrap()[0],
            "Recipes.md",
            "positive control: query actually published"
        );
        diagnostic_println!(
            "COMPLETION_LARGE_SOURCE_UI {}",
            serde_json::json!({"bytes": source.len()-1, "max_refresh_ms": max, "samples": samples.len(), "boundary": "completion refresh only; Source mode"})
        );
    }

    /// The languages on offer, as written; `None` while the list is closed.
    fn languages(note: &Note, visual: &mut VisualTestContext) -> Option<Vec<String>> {
        note.reader.read_with(visual, |r, _| {
            let open = r.pane.editing.as_ref()?.link_complete.open.as_ref()?;
            assert!(matches!(open.query.kind, Kind::Language));
            Some(open.items.iter().map(|c| c.target.clone()).collect())
        })
    }

    /// The highlighted row's language.
    fn chosen(note: &Note, visual: &mut VisualTestContext) -> String {
        note.reader.read_with(visual, |r, _| {
            let open = r
                .pane
                .editing
                .as_ref()
                .unwrap()
                .link_complete
                .open
                .as_ref()
                .unwrap();
            open.items[open.selected].target.clone()
        })
    }

    fn every_language(typed: &str) -> Vec<String> {
        catalog(&LinkQuery {
            start: 3,
            caret: 3 + typed.len(),
            query: typed.into(),
            kind: Kind::Language,
        })
        .into_iter()
        .map(|c| c.target)
        .collect()
    }

    #[gpui::test]
    fn issue2340_ctrl_space_lists_every_fence_language_and_narrows_like_typing(
        cx: &mut TestAppContext,
    ) {
        let (note, visual) = open(cx);
        let all = every_language("");
        assert!(all.len() > MAX_ROWS, "the full list pages within the popup");
        set(&note, visual, "```|\n```");
        assert_eq!(
            languages(&note, visual),
            None,
            "nothing opens by itself after ```"
        );
        keys(visual, "ctrl-space");
        assert_eq!(
            languages(&note, visual),
            Some(all.clone()),
            "every language"
        );
        assert_eq!(shown(&note, visual), "```|\n```", "the key types nothing");
        typed(visual, "p");
        assert_eq!(languages(&note, visual), Some(every_language("p")));
        typed(visual, "y");
        let narrowed = every_language("py");
        assert!(narrowed.len() < every_language("p").len());
        assert_eq!(languages(&note, visual), Some(narrowed));
        let python = chosen(&note, visual);
        keys(visual, "enter");
        assert_eq!(
            shown(&note, visual),
            format!("```{python}\n|\n```"),
            "the caret goes to the block's first line"
        );
        assert_eq!(languages(&note, visual), None);
        undo(visual);
        assert_eq!(shown(&note, visual), "```py|\n```", "one Undo step");

        // Arrow keys and Tab work on the full list as on a typed one.
        set(&note, visual, "```|\n```");
        keys(visual, "ctrl-space");
        keys(visual, "down");
        assert_eq!(chosen(&note, visual), all[1]);
        keys(visual, "tab");
        assert_eq!(shown(&note, visual), format!("```{}\n|\n```", all[1]));

        // Escape closes it and leaves Enter to enter the block.
        set(&note, visual, "```|\n```");
        keys(visual, "ctrl-space");
        keys(visual, "escape");
        assert_eq!(languages(&note, visual), None);
        keys(visual, "enter");
        assert_eq!(shown(&note, visual), "```\n|\n```");
        // Without the key, Enter enters the block as before.
        set(&note, visual, "```|\n```");
        keys(visual, "enter");
        assert_eq!(shown(&note, visual), "```\n|\n```");
    }

    #[gpui::test]
    fn issue2340_ctrl_space_reopens_a_typed_language_filtered(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        set(&note, visual, "```ru|\n```");
        assert_eq!(languages(&note, visual), Some(every_language("ru")));
        keys(visual, "escape");
        assert_eq!(languages(&note, visual), None);
        keys(visual, "ctrl-space");
        assert_eq!(
            languages(&note, visual),
            Some(every_language("ru")),
            "filtered, not the full list"
        );
        #[cfg(target_os = "macos")]
        {
            set(&note, visual, "```|\n```");
            keys(visual, "alt-escape");
            assert_eq!(languages(&note, visual), Some(every_language("")));
        }
    }

    #[gpui::test]
    fn issue2340_ctrl_space_elsewhere_opens_no_language_list(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        for source in [
            "Hello|",
            "a ```|",
            " ```|",
            "~~~|",
            "```rust\ncode|\n```",
            "```rust\ncode\n```|",
            "```rust\n```|\n```",
            "```rust {|\n```",
            "Hello\n```|",
        ] {
            set(&note, visual, source);
            keys(visual, "ctrl-space");
            if source == "Hello\n```|" {
                // Positive control: an opening fence after prose.
                assert_eq!(languages(&note, visual), Some(every_language("")));
                continue;
            }
            assert_eq!(languages(&note, visual), None, "{source}");
            assert_eq!(shown(&note, visual), source, "{source}");
        }
    }

    #[gpui::test]
    fn issue3695_arrows_leave_complete_fence_language_unless_requested(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        set(&note, visual, "BeforeFence\n```cpp|\nFirstCodeLine\n```");
        assert_eq!(
            languages(&note, visual),
            None,
            "a complete fence language does not open the popup unrequested"
        );
        keys(visual, "up");
        assert_eq!(
            shown(&note, visual),
            "Before|Fence\n```cpp\nFirstCodeLine\n```",
            "Up leaves the opening fence line"
        );
        keys(visual, "down");
        assert_eq!(
            shown(&note, visual),
            "BeforeFence\n```cpp|\nFirstCodeLine\n```"
        );
        keys(visual, "down");
        assert_eq!(
            shown(&note, visual),
            "BeforeFence\n```cpp\nFirstC|odeLine\n```",
            "Down leaves the opening fence line"
        );
        keys(visual, "up");
        assert_eq!(
            shown(&note, visual),
            "BeforeFence\n```cpp|\nFirstCodeLine\n```"
        );
        keys(visual, "ctrl-space");
        assert_eq!(
            languages(&note, visual),
            Some(every_language("cpp")),
            "Ctrl+Space still opens the filtered language list"
        );
    }

    #[gpui::test]
    fn providers_share_keyboard_acceptance_and_one_step_undo(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        for (source, expected) in [
            ("Hello :smi|", "Hello 😄|"),
            // #2340: a fence language puts the caret on the block's first line.
            ("```rus|\n\n```", "```rust\n|\n```"),
            ("/tas|", "- [ ] |"),
            ("# Goals\n\n[[#Go|", "# Goals\n\n[[#Goals]]|"),
        ] {
            set(&note, visual, source);
            assert!(offered(&note, visual).is_some(), "{source}");
            keys(visual, "tab");
            assert_eq!(shown(&note, visual), expected);
            undo(visual);
            assert_eq!(shown(&note, visual), source, "one Undo step");
        }
        set(&note, visual, "/tas|");
        keys(visual, "escape");
        assert!(offered(&note, visual).is_none());
        typed(visual, "k");
        assert!(
            offered(&note, visual).is_none(),
            "dismissed until leaving this command"
        );
    }

    #[gpui::test]
    fn typing_a_link_name_offers_notes_and_enter_writes_the_link(cx: &mut TestAppContext) {
        let (note, visual) = open(cx);
        set(&note, visual, "See |");
        assert_eq!(
            offered(&note, visual),
            None,
            "positive control: no `[[` yet"
        );
        typed(visual, "[[");
        // Nothing typed yet: every other note is offered, not this one.
        let all = offered(&note, visual).expect("`[[` opens the list");
        assert_eq!(all.len(), 3);
        assert!(!all.contains(&"note.md".to_owned()));
        typed(visual, "rec");
        assert_eq!(
            offered(&note, visual),
            Some(vec!["Recipes.md".into(), "Projects/Roadmap.md".into()]),
            // The shared fuzzy ranker also matches r/e/c in Projects; the
            // direct title match remains first and is the accepted row.
            "title prefix ranks before a fuzzy folder match"
        );
        // The list is painted under the caret.
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let list = visual
            .debug_bounds("link-complete")
            .expect("the list is painted");
        let caret = note.input.read_with(visual, |i, _| {
            let c = i.cursor();
            i.range_to_bounds(&(c..c)).unwrap()
        });
        assert!(list.top() >= caret.bottom(), "{list:?} below {caret:?}");
        keys(visual, "enter");
        // Brackets may have closed themselves; either way one `]]` closes it.
        assert_eq!(shown(&note, visual), "See [[Recipes]]|");
        assert_eq!(offered(&note, visual), None);
        undo(visual);
        let undone = shown(&note, visual);
        assert!(undone.starts_with("See [[rec|"), "one Undo step: {undone}");

        // Namesakes: the folder tells them apart and is written into the link.
        set(&note, visual, "|");
        typed(visual, "[[road");
        assert_eq!(
            offered(&note, visual),
            Some(vec![
                "Archive/Roadmap.md".into(),
                "Projects/Roadmap.md".into()
            ])
        );
        keys(visual, "down");
        assert_eq!(
            shown(&note, visual).matches('|').count(),
            1,
            "the caret stays"
        );
        keys(visual, "tab");
        assert_eq!(shown(&note, visual), "[[Projects/Roadmap]]|");

        // A click on a row writes that row's link.
        set(&note, visual, "|");
        typed(visual, "[[road");
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let row = visual
            .debug_bounds("link-complete-1")
            .expect("the second row is painted");
        visual.simulate_click(row.center(), Modifiers::none());
        visual.run_until_parked();
        assert_eq!(shown(&note, visual), "[[Projects/Roadmap]]|");

        // Escape closes the list for this link: Enter is a new line again.
        set(&note, visual, "|");
        typed(visual, "[[rec");
        assert!(offered(&note, visual).is_some());
        keys(visual, "escape");
        assert_eq!(offered(&note, visual), None);
        typed(visual, "i");
        assert_eq!(offered(&note, visual), None, "stays closed for this link");
        keys(visual, "enter");
        assert!(
            shown(&note, visual).contains("\n"),
            "Enter typed a new line"
        );

        // No match: nothing opens, and typing a new name stays plain.
        set(&note, visual, "|");
        typed(visual, "[[Brand new");
        assert_eq!(offered(&note, visual), None);

        // Up and Down outside the list still move the caret (positive control).
        set(&note, visual, "one\ntw|o");
        keys(visual, "up");
        assert_eq!(shown(&note, visual), "on|e\ntwo");
        assert!(std::fs::read_to_string(note._directory.path().join("vault/note.md")).is_ok());
    }
}
