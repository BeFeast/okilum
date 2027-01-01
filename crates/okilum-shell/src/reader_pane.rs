//! State owned by one visible document surface (#773, decomposition stage 1).
//!
//! Everything here belongs to the note shown in one pane and moves with it,
//! never shared with a sibling pane. Window-level state (vault, watcher, sidebar, panels,
//! toasts, Quick Open) stays on `Reader`. Groups move here one at a time;
//! see `specs/773-note-panes.md` §Reader decomposition.
//!
//! `Reader` keeps the active pane's surface inline in `Reader::pane`, so call
//! sites use plain field paths (`self.pane.find_open`) and keep disjoint
//! borrows. The second pane's host stores the inactive surface beside it and
//! swaps on focus, so these call sites do not change again.
use super::*;
use reader_panes::PaneId;

mod restore;
pub(super) use restore::SplitRestore;

/// What background work for a surface captures (#773, stage 2): the pane it
/// was started for and the generation current then. A completion publishes
/// only while both still match, so a late result can never land in a pane
/// that was replaced, closed or reused for another note.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Ticket {
    pane: PaneId,
    generation: u64,
}

impl Ticket {
    pub fn pane(&self) -> PaneId {
        self.pane
    }
}

#[cfg(any(test, feature = "reader-test-support"))]
thread_local! {
    /// Test-only: panes whose completions arrived after the pane was closed
    /// and were dropped at the routing boundary, before any ticket check.
    pub(super) static DROPPED_FOR_CLOSED_PANE: std::cell::RefCell<Vec<PaneId>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// A completion kept for a pane that was not active when it finished.
pub(super) type Deferred = Box<dyn FnOnce(&mut Reader, &mut Window, &mut Context<Reader>)>;

pub(super) struct Surface {
    /// Stable for this surface's lifetime; a replacement surface gets a new one.
    id: PaneId,

    // The rendered document and this note's history, positions and pending
    // landing.
    pub content: Entity<TextViewState>,
    pub _content_sub: Subscription,
    /// Window bounds of this pane's `reader-scroll-surface`, recorded during
    /// prepaint so wheel events over the other split pane never cancel this
    /// pane's pending landing (#4582).
    pub document_bounds: std::rc::Rc<std::cell::Cell<Bounds<Pixels>>>,
    /// Content entity whose parse has lasted long enough to show the
    /// "Loading note…" indicator (#4582). Bound to the `TextViewState` entity
    /// so opening another note starts a fresh timer and small notes never flash.
    pub loading_indicator_for: Option<EntityId>,
    pub _loading_indicator_task: Option<Task<()>>,
    pub landing_poll_task: Option<Task<()>>,
    pub navigation: reader_navigation::State,

    // Which note this surface shows and its source.
    pub current_rel: String,
    pub current_title: String,
    pub draft_title: Option<String>,
    /// Source of the open note as rendered, before any find marks. Kept so
    /// the find bar can re-mark it on every keystroke and restore it on Esc.
    pub note_source: String,
    pub note_canonical_source: Option<Arc<str>>,
    pub outside_link: bool,
    pub built_in_document: bool,

    // Find.
    pub find_input: Entity<InputState>,
    pub find_open: bool,

    // Link preparation for the displayed source.
    pub link_choices: Vec<(String, Option<String>)>,
    /// This pane's notice while it is not the active one. The active pane's is
    /// `Reader::link_notice`; `swap_panes` exchanges them.
    pub notice: Option<reader_toast::Notice>,
    pub link_click_notice: Option<reader_toast::Notice>,
    pub prepared_links: prepared_links::States,
    /// Last verified appearance for this exact displayed source. Pending action
    /// evidence is cleared separately during same-document verification.
    pub link_presentations: prepared_links::States,
    pub link_preparation_generation: u64,
    pub note_check_task: Option<Task<()>>,
    pub link_original_source: Option<Arc<str>>,
    pub link_rendered_source: Option<Arc<str>>,
    pub link_identities: Arc<Vec<okilum_core::document_links::prepared::LinkIdentity>>,

    // Rendered document: what the right panel and the document chrome show
    // for this note.
    pub use_html: bool,
    /// Top-level headings of the open document (docs/design/reader.md §Right
    /// panel, #337). Prepared with the document; never reparsed on scroll.
    pub outline: Vec<okilum_core::document_links::HeadingEntry>,
    /// Read-only properties of the open note (#386); `Err` carries a YAML
    /// error to show instead of silently hiding the block.
    pub properties: Result<Vec<okilum_core::properties::Property>, String>,
    /// Inline properties expanded above the document (right panel closed).
    pub properties_open: bool,
    pub show_hidden_properties: bool,
    pub backlinks: Vec<Backlink>,
    /// `backlinks` is grouped by source note: one range per card of the «Linked from» list.
    /// Kept with `Reader::backlinks_list`, which counts exactly these cards (#1135).
    pub backlink_groups: Vec<std::ops::Range<usize>>,
    /// Linking notes whose places are all shown (#394, «Show N more»).
    pub backlinks_expanded: std::collections::HashSet<String>,
    /// A wide table shown at window width over the document (#368).
    pub table_overlay: Option<Entity<TextViewState>>,
    pub timeline: Option<reader_timeline::Timeline>,
    pub file_preview: Option<reader_files::FilePreview>,
    pub typed_navigation: reader_typed_view::Navigation,
    pub query_navigation: reader_view_query::Navigation,
    pub hover_preview: reader_hover::HoverPreview,
    pub link_card: okilum_shell_text::reader_link_card::Hover,

    // Editor and recovery for this document. The handle is pane-owned; which
    // pane may edit a note is decided window-wide (stage 3, #773).
    pub editing: Option<reader_editor::Editing>,
    /// What this pane draws of its editor while another pane has the focus.
    pub typed: okilum_shell_text::typed_preview::TypedPreview,
    #[cfg(any(unix, windows))]
    pub agent_edit_queue: okilum_core::agent_edit_queue::DocumentQueue,
    #[cfg(any(unix, windows))]
    pub agent_edit_queue_open: bool,
    pub recovery_offer: bool,
    pub recovery_checked: bool,
    pub recovery_error: bool,
    pub recovery_dismissed: bool,
    pub recovery_startup: bool,

    // Load pipeline: the document being published into this surface and
    // what it has recorded as usable. The vault's own preparation
    // (`Reader::loading`) stays window-level.
    pub pending_open_document: Option<reader_loading::PendingDocument>,
    pub queued_open_note: Option<String>,
    /// Where an external link queued with `queued_open_note` lands (#1049).
    pub queued_landing: Option<okilum_core::deep_link::Position>,
    pub usable_document: bool,
    pub last_recorded_document: Option<(PathBuf, String, u64)>,
    /// Completions that finished while this pane was inactive, in arrival
    /// order; `resume_active_pane` replays them. Each one rechecks its own
    /// ticket, so a result that went stale meanwhile still changes nothing.
    pub deferred: Vec<Deferred>,

    /// This pane's note was deleted outside Okilum (#1986): its contents now
    /// exist only here. Per pane, so a deleted note in the inactive pane
    /// keeps its record and its Save As / Don't Save choice (#773).
    pub deleted_note: Option<reader_deleted_note::DeletedNote>,
    /// The person chose Don't Save / Save As for exactly this document and
    /// navigation generation; leaving it no longer asks.
    pub deleted_note_leaving: Option<reader_deleted_note::NavigationGuard>,

    /// The Find field's subscription for a surface made after startup; the
    /// first surface's lives with the Reader's own subscriptions.
    pub _find_sub: Option<Subscription>,

    /// Test-only: holds the next document preparation before it publishes.
    #[cfg(any(test, feature = "reader-test-support"))]
    pub preparation_hold: Option<async_channel::Receiver<()>>,
    /// Test-only: treats the current `TextViewState` as still preparing (#4582).
    #[cfg(any(test, feature = "reader-test-support"))]
    pub force_pending_for_test: bool,
    /// Test-only: completions this surface observed and refused as stale.
    #[cfg(any(test, feature = "reader-test-support"))]
    pub refused: Vec<Ticket>,
}

impl Surface {
    pub(super) fn new(
        content: Entity<TextViewState>,
        content_sub: Subscription,
        find_input: Entity<InputState>,
        use_html: bool,
        recovery_startup: bool,
    ) -> Self {
        Self {
            id: PaneId::next(),
            content,
            _content_sub: content_sub,
            document_bounds: std::rc::Rc::new(std::cell::Cell::new(Bounds::default())),
            loading_indicator_for: None,
            _loading_indicator_task: None,
            landing_poll_task: None,
            navigation: Default::default(),
            current_rel: String::new(),
            current_title: String::new(),
            draft_title: None,
            note_source: String::new(),
            note_canonical_source: None,
            outside_link: false,
            built_in_document: false,
            find_input,
            find_open: false,
            link_choices: Vec::new(),
            notice: None,
            link_click_notice: None,
            prepared_links: Arc::default(),
            link_presentations: Arc::default(),
            link_preparation_generation: 0,
            note_check_task: None,
            link_original_source: None,
            link_rendered_source: None,
            link_identities: Arc::default(),
            use_html,
            outline: Vec::new(),
            properties: Ok(Vec::new()),
            properties_open: false,
            show_hidden_properties: false,
            backlinks: Vec::new(),
            backlink_groups: Vec::new(),
            backlinks_expanded: std::collections::HashSet::new(),
            table_overlay: None,
            timeline: None,
            file_preview: None,
            typed_navigation: Default::default(),
            query_navigation: Default::default(),
            hover_preview: Default::default(),
            link_card: Default::default(),
            editing: None,
            typed: Default::default(),
            #[cfg(any(unix, windows))]
            agent_edit_queue: Default::default(),
            #[cfg(any(unix, windows))]
            agent_edit_queue_open: false,
            recovery_offer: false,
            recovery_checked: false,
            recovery_error: false,
            recovery_dismissed: false,
            recovery_startup,
            pending_open_document: None,
            queued_open_note: None,
            queued_landing: None,
            usable_document: false,
            last_recorded_document: None,
            deferred: Vec::new(),
            deleted_note: None,
            deleted_note_leaving: None,
            _find_sub: None,
            #[cfg(any(test, feature = "reader-test-support"))]
            preparation_hold: None,
            #[cfg(any(test, feature = "reader-test-support"))]
            force_pending_for_test: false,
            #[cfg(any(test, feature = "reader-test-support"))]
            refused: Vec::new(),
        }
    }

    /// The place being read, on the topic page if the note is shown as one.
    pub(super) fn place(&self, cx: &App) -> reader_ui_state::Position {
        self.query_navigation.place(&self.content, cx)
    }

    /// True while this surface's `TextViewState` is still parsing in the background.
    pub(super) fn content_is_preparing(&self, cx: &App) -> bool {
        #[cfg(any(test, feature = "reader-test-support"))]
        if self.force_pending_for_test {
            return true;
        }
        self.content.read(cx).preparation_status().is_none()
    }

    pub(super) fn id(&self) -> PaneId {
        self.id
    }

    /// The file this surface's editor owns, while it is editing.
    pub(super) fn edited_path(&self) -> Option<&Path> {
        self.editing.as_ref().map(reader_editor::Editing::path)
    }

    /// For work that must not outlive the document's navigation generation.
    pub(super) fn navigation_ticket(&self) -> Ticket {
        Ticket {
            pane: self.id,
            generation: self.navigation.generation,
        }
    }

    /// For a document preparation request (`open_note` and its variants).
    pub(super) fn preparation_ticket(&self) -> Ticket {
        Ticket {
            pane: self.id,
            generation: self.navigation.preparation_generation,
        }
    }

    /// Whether work stamped with `ticket` was started for this surface. Check
    /// it before touching any state, so work for another pane changes nothing.
    pub(super) fn owns(&self, ticket: Ticket) -> bool {
        ticket.pane == self.id
    }

    pub(super) fn holds_navigation(&mut self, ticket: Ticket) -> bool {
        self.holds(ticket, self.navigation.generation)
    }

    pub(super) fn holds_preparation(&mut self, ticket: Ticket) -> bool {
        self.holds(ticket, self.navigation.preparation_generation)
    }

    fn holds(&mut self, ticket: Ticket, generation: u64) -> bool {
        let current = ticket.pane == self.id && ticket.generation == generation;
        #[cfg(any(test, feature = "reader-test-support"))]
        if !current {
            self.refused.push(ticket);
        }
        current
    }

    /// Test-only: this surface is closed and a fresh one takes its place with
    /// the same generations, so only the pane identity tells them apart.
    #[cfg(any(test, feature = "reader-test-support"))]
    #[cfg_attr(test, allow(dead_code, reason = "called only by integration fixtures"))]
    pub(super) fn reopen_as_new_pane(&mut self) {
        self.id = PaneId::next();
    }
}

/// Routing of background work to the pane it was started for (#773). One
/// pane today: the inline `Reader::pane`. The second pane's host extends
/// these three, and its focus switch calls `resume_active_pane`.
impl Reader {
    /// The surface with this id, active or not; `None` once it was closed.
    pub(super) fn surface_mut(&mut self, pane: PaneId) -> Option<&mut Surface> {
        if self.pane.id == pane {
            return Some(&mut self.pane);
        }
        self.split
            .as_mut()
            .map(|split| &mut split.other)
            .filter(|other| other.id == pane)
    }

    pub(super) fn is_active_pane(&self, pane: PaneId) -> bool {
        self.pane.id == pane
    }

    /// Runs a completion for `pane` now when it is the active pane. A
    /// completion for an inactive pane is kept with that pane and replayed by
    /// `resume_active_pane`; one for a closed pane is dropped with it. Either
    /// way it never touches the pane that happens to be active.
    pub(super) fn run_for_pane(
        &mut self,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        #[cfg(any(test, feature = "reader-test-support"))]
        if !self.is_active_pane(pane) && self.surface_mut(pane).is_none() {
            DROPPED_FOR_CLOSED_PANE.with(|dropped| dropped.borrow_mut().push(pane));
        }
        if self.is_active_pane(pane) {
            work(self, window, cx);
        } else if let Some(surface) = self.surface_mut(pane) {
            surface.deferred.push(Box::new(work));
        }
    }

    /// `run_for_pane` for completions that run without a window.
    pub(super) fn run_for_pane_without_window(
        &mut self,
        pane: PaneId,
        cx: &mut Context<Self>,
        work: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        #[cfg(any(test, feature = "reader-test-support"))]
        if !self.is_active_pane(pane) && self.surface_mut(pane).is_none() {
            DROPPED_FOR_CLOSED_PANE.with(|dropped| dropped.borrow_mut().push(pane));
        }
        if self.is_active_pane(pane) {
            work(self, cx);
        } else if let Some(surface) = self.surface_mut(pane) {
            surface
                .deferred
                .push(Box::new(move |this, _, cx| work(this, cx)));
        }
    }

    /// Runs `f` for every pane of this window, each as the active surface
    /// for that call, and returns every result: it never stops early, so Quit
    /// and window close protect every pane even after one fails. One pane
    /// today; the second pane's host swaps each inactive surface in for its
    /// call, the same swap it makes on focus.
    pub(super) fn for_each_pane<R>(
        &mut self,
        cx: &mut Context<Self>,
        mut f: impl FnMut(&mut Self, &mut Context<Self>) -> R,
    ) -> Vec<R> {
        let mut results = vec![f(self, cx)];
        if self.split.is_some() {
            self.swap_panes();
            results.push(f(self, cx));
            self.swap_panes();
        }
        results
    }

    /// Replays what the now-active pane finished while it was inactive, then
    /// publishes its pending first document.
    pub(super) fn resume_active_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for work in std::mem::take(&mut self.pane.deferred) {
            work(self, window, cx);
        }
        self.publish_pending_document(window, cx);
    }
}

/// Shown when Edit is refused because another pane of this window edits the file.
pub const EDITED_ELSEWHERE: &str =
    "This note is being edited in the other pane. Its saved text is shown here.";

/// Why a pane could not be closed, unsplit or have its document replaced.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PaneExit {
    /// No pane with this id in the window.
    Missing,
    /// Closing or unsplitting would leave the window without a document.
    LastPane,
    /// The existing save/protect/conflict lifecycle refused; the pane, its
    /// editor and its draft stay as they were.
    Refused,
}

/// Window-level editor ownership (#773, stage 3). The owner registry is
/// derived from each surface's editor handle, so there is no second map to
/// keep in step with the many places that open or drop an editor.
impl Reader {
    /// Every document surface of this window: one until the second pane exists.
    pub(super) fn surfaces(&self) -> impl Iterator<Item = &Surface> {
        std::iter::once(&self.pane).chain(self.split.as_ref().map(|split| &split.other))
    }

    /// The pane whose editor owns `path`, if any.
    pub(super) fn editor_owner(&self, path: &Path) -> Option<PaneId> {
        self.surfaces()
            .find(|surface| surface.edited_path() == Some(path))
            .map(Surface::id)
    }

    /// Ok when `pane` may open an editor for `path`; otherwise the owning pane.
    /// The other pane keeps showing the saved source; nothing is cloned or
    /// transferred.
    pub(super) fn claim_editor(&self, pane: PaneId, path: &Path) -> Result<(), PaneId> {
        match self.editor_owner(path) {
            Some(owner) if owner != pane => Err(owner),
            _ => Ok(()),
        }
    }

    /// Leaving `pane`'s document (navigation, replace, close, unsplit) runs the
    /// existing save/protect/conflict lifecycle. On refusal everything stays.
    pub(super) fn guard_pane_exit(
        &mut self,
        pane: PaneId,
        cx: &mut Context<Self>,
    ) -> Result<(), PaneExit> {
        if pane == self.pane.id() {
            return if self.leave_source(cx) {
                Ok(())
            } else {
                Err(PaneExit::Refused)
            };
        }
        if self
            .split
            .as_ref()
            .is_none_or(|split| split.other.id != pane)
        {
            return Err(PaneExit::Missing);
        }
        // The guard runs on the active surface: swap the inactive pane in for
        // the call only, then put it back whatever the outcome. Leaving an
        // editor also writes window-level presentation (the remembered Live
        // Preview choice, the «On this page» rows); none of that may come
        // from a pane that is not the active one.
        let live_preview = self.ui_state.live_preview;
        self.swap_panes();
        let left = self.leave_source(cx);
        self.swap_panes();
        self.ui_state.live_preview = live_preview;
        self.restore_active_outline();
        if left {
            Ok(())
        } else {
            Err(PaneExit::Refused)
        }
    }

    /// Closes `pane` after its exit guard. The last pane is refused before the
    /// guard runs, so its editor and draft are never touched.
    pub(super) fn close_pane(
        &mut self,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), PaneExit> {
        if !self.surfaces().any(|surface| surface.id() == pane) {
            return Err(PaneExit::Missing);
        }
        if self.surfaces().count() == 1 {
            return Err(PaneExit::LastPane);
        }
        self.guard_pane_exit(pane, cx)?;
        self.finish_close_pane(pane, window, cx);
        Ok(())
    }

    pub(super) fn restore_active_outline(&mut self) {
        self.outline_list
            .reset_with_uniform_height(self.pane.outline.len(), px(OUTLINE_ROW_HEIGHT));
    }

    fn finish_close_pane(&mut self, pane: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        if pane == self.pane.id() {
            self.swap_panes();
            self.split = None;
            self.pane_activated(window, cx);
        } else {
            self.split = None;
        }
        cx.notify();
    }

    /// Keeps the active pane and closes the other one through `close_pane`.
    #[cfg(all(feature = "reader-test-support", not(test)))]
    pub(super) fn unsplit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), PaneExit> {
        let active = self.pane.id();
        let Some(other) = self.surfaces().map(Surface::id).find(|id| *id != active) else {
            return Err(PaneExit::LastPane);
        };
        self.close_pane(other, window, cx)
    }
}

/// The second pane (#773, stage 4): the inactive surface beside the active
/// one. `Reader::pane` always holds the active surface, so every call site
/// keeps working on "the" document; focus swaps the two.
pub(super) struct Split {
    pub other: Surface,
    /// The active pane is drawn on the left.
    pub active_left: bool,
    /// Left pane's share of the width available above both minimums.
    left_ratio: f32,
}

use okilum_shell_text::reader_split_ui::{
    self as split_ui, SplitDividerDrag, SPLIT_DIVIDER_WIDTH, SPLIT_PANE_MIN_WIDTH,
};

/// Where a modified click on a resolved local note opens it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Destination {
    /// The pane the link is in: an ordinary click.
    Here,
    /// The other pane, creating it when the window has one: Cmd/Ctrl+click.
    Beside,
    /// A new window through the existing New Window path: Cmd/Ctrl+Shift+click.
    NewWindow,
}

impl Destination {
    pub fn of_click(modifiers: gpui::Modifiers) -> Self {
        let secondary = if cfg!(target_os = "macos") {
            modifiers.platform
        } else {
            modifiers.control
        };
        match (secondary, modifiers.shift) {
            (true, true) => Self::NewWindow,
            (true, false) => Self::Beside,
            _ => Self::Here,
        }
    }
}

/// The second pane's host: create, focus, swap and draw (#773, stage 4).
impl Reader {
    /// A fresh document surface with its own TextView state and Find field,
    /// configured like the first one.
    pub(super) fn new_surface(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Surface {
        let use_html = self.pane.use_html;
        let sel_format = self.sel_format;
        let find_input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in note…"));
        let content = cx.new(|cx| {
            if use_html {
                TextViewState::html("", cx)
                    .retain_selection_on_layout(true)
                    .scrollable(true)
                    .selectable(true)
            } else {
                TextViewState::markdown("", cx)
                    .retain_selection_on_layout(true)
                    .scrollable(true)
                    .selectable(true)
                    .selection_format(sel_format)
            }
        });
        let content_sub = cx.observe(&content, |this, _, cx| this.content_changed(cx));
        let mut surface = Surface::new(content, content_sub, find_input.clone(), use_html, false);
        surface.properties_open = self.pane.properties_open;
        surface.show_hidden_properties = self.pane.show_hidden_properties;
        surface._find_sub = Some(cx.subscribe_in(
            &find_input,
            window,
            |this: &mut Reader, _, e: &InputEvent, window, cx| match e {
                InputEvent::Change => this.run_find(window, cx),
                InputEvent::PressEnter { shift: true, .. } => this.find_step(-1, cx),
                InputEvent::PressEnter { .. } => this.find_step(1, cx),
                _ => {}
            },
        ));
        surface
    }

    /// Runs `f` with the pane whose editor owns `input` as the active surface,
    /// swapping it in for the call when it is the inactive one. Nothing runs
    /// when no pane edits with that input any more.
    pub(super) fn with_pane_of_input(
        &mut self,
        input: EntityId,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Self, &mut Context<Self>),
    ) {
        let owns = |surface: &Surface| {
            surface
                .editing
                .as_ref()
                .is_some_and(|editing| editing.input().entity_id() == input)
        };
        if owns(&self.pane) {
            f(self, cx);
        } else if self.split.as_ref().is_some_and(|split| owns(&split.other)) {
            self.swap_panes();
            f(self, cx);
            self.swap_panes();
        }
    }

    /// Exchanges the active and inactive surfaces without any other effect.
    /// Every caller restores the order or follows with `pane_activated`.
    pub(super) fn swap_panes(&mut self) {
        if let Some(split) = &mut self.split {
            std::mem::swap(&mut self.pane, &mut split.other);
            split.other.notice = self.link_notice.take();
            self.link_notice = self.pane.notice.take();
            split.other.link_click_notice = self.link_click_notice.take();
            self.link_click_notice = self.pane.link_click_notice.take();
            split.active_left = !split.active_left;
        }
    }

    /// Makes `pane` the active pane. Focus alone never saves, drops an editor
    /// or resets history, caret or scroll; the pane that loses focus keeps
    /// everything, including an editor and its draft.
    pub(super) fn focus_pane(&mut self, pane: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_active_pane(pane)
            || self
                .split
                .as_ref()
                .is_none_or(|split| split.other.id != pane)
        {
            return;
        }
        self.show_typed_text(cx);
        self.swap_panes();
        self.pane_activated(window, cx);
    }

    /// The pane swapped in has no focus, or is about to lose it: it then draws the
    /// text of its editor, not the document from before the edit (#4514). When a move
    /// took the editor away, the text is the saved one.
    pub(super) fn show_typed_text(&mut self, cx: &mut Context<Self>) {
        use okilum_shell_text::typed_preview::{land, prepare};
        let earlier = std::mem::take(&mut self.pane.typed);
        let editing = self.pane.editing.as_ref();
        let text = editing.map(|editing| editing.input().read(cx).value());
        if self.pane.file_preview.is_some()
            || self.pane.use_html
            || text.is_none() && !earlier.is_used()
            || text.is_some() && self.pane.note_canonical_source.as_deref() == text.as_deref()
        {
            return;
        }
        let line = editing.and_then(|editing| editing.top_visible_line(cx));
        let top = earlier.top(cx);
        let (vault, rel) = (self.vault.clone(), self.pane.current_rel.clone());
        let pane = self.pane.id;
        self.pane.typed = earlier.replaced_by(cx.spawn(async move |this, cx| {
            let target = rel.clone();
            let work = async move { prepare(&vault, &target, text.as_deref(), line) };
            let Some((document, block)) = cx.background_executor().spawn(work).await else {
                return;
            };
            let staged = this.update(cx, |this, cx| {
                this.swap_panes(); // Staged for its own pane, still without the focus.
                let content = this.stage_document_content(&rel, &document, cx);
                this.swap_panes();
                content
            });
            let Ok(content) = staged else { return };
            land(&content, block.or(top), cx).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(surface) = this.surface_mut(pane) {
                    surface.typed.document = Some((content, Arc::new(document.identities)));
                    cx.notify();
                }
            });
        }));
    }

    pub(super) fn focus_other_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(other) = self.split.as_ref().map(|split| split.other.id) {
            self.focus_pane(other, window, cx);
        }
    }

    pub(super) fn focus_pane_side(
        &mut self,
        left: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .split
            .as_ref()
            .is_some_and(|split| split.active_left != left)
        {
            self.focus_other_pane(window, cx);
        }
    }

    /// The window-level views that follow the active pane: Contents and
    /// Linked from, the window title, the session record and the document
    /// itself, re-read in case the source changed while the pane was inactive.
    pub(super) fn pane_activated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pane.typed = Default::default();
        // A recent-notes gesture and its deferred Control release belong to the
        // pane that started them, never to the newly active one.
        self.recent_switcher.cancel();
        self.outline_list
            .reset_with_uniform_height(self.pane.outline.len(), px(OUTLINE_ROW_HEIGHT));
        if !self.pane.current_rel.is_empty() {
            let rel = self.pane.current_rel.clone();
            self.set_backlinks(self.vault.backlinks(&rel), true);
            self.show_window_title(Some(self.pane.current_title.clone()), window, cx);
        }
        self.resume_active_pane(window, cx);
        if !self.content_is_preparing(cx) {
            self.pane.loading_indicator_for = None;
            self.pane._loading_indicator_task = None;
        }
        self.resume_pending_landing(cx);
        if self.document_ready() && self.pane.file_preview.is_none() {
            self.remember_recent_document(cx);
        }
        // The deleted-note notice describes the active pane's note.
        self.sync_deleted_notice(window, cx);
        self.record_usable_document(cx);
        if self.pane.usable_document && !self.pane.current_rel.is_empty() {
            self.reconcile_published_document(window, cx);
        }
        let focus = match &self.pane.editing {
            Some(editing) => editing.input().focus_handle(cx),
            None => self.pane.content.read(cx).focus_handle().clone(),
        };
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Cmd/Ctrl+\: split the window, showing the current note in a new pane
    /// on the right (Read mode; only one pane may edit a note), or unsplit,
    /// keeping the active pane after the other one's exit guard succeeds.
    pub(super) fn toggle_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(split) = &self.split {
            let pane = split.other.id();
            self.request_pane_exit(pane, window, cx, move |this, window, cx| {
                this.finish_close_pane(pane, window, cx);
            });
            return;
        }
        let rel = self.pane.current_rel.clone();
        self.open_beside(&rel, None, window, cx);
    }

    /// Opens a note in the other pane, creating it when the window has one,
    /// and makes that pane active. The pane the link was in keeps its note,
    /// editor, history and scroll.
    pub(super) fn open_beside(
        &mut self,
        rel: &str,
        heading: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_or_create_other_pane(window, cx);
        if !rel.is_empty() {
            self.open_note_at(rel, None, heading, window, cx);
        }
    }

    pub(super) fn open_selected_beside(
        &mut self,
        rel: &str,
        heading: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_or_create_other_pane(window, cx);
        self.open_selected_note(rel, None, heading, window, cx);
    }

    fn focus_or_create_other_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.split.is_none() {
            let other = self.new_surface(window, cx);
            self.split = Some(Split {
                other,
                active_left: true,
                left_ratio: 0.5,
            });
        }
        self.focus_other_pane(window, cx);
    }

    /// The document of the pane without the focus, laid out as in the active one.
    #[inline(never)]
    fn render_inactive_document(
        &self,
        other: &Surface,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use reader_view_query::Page;
        let view = match reader_typed_view::inactive_page(self, other, window, cx) {
            Page::Loading => return reader_view_query::loading(other, cx),
            Page::Ready(page) => {
                let view = reader_view_query::page_view(self, other, &page, window, cx);
                view.selectable(false).into_any_element()
            }
            Page::Note => v_flex()
                .h_full()
                .w_full()
                .max_w(px(reader_ui_state::note_column_width(cx)))
                .children(self.render_properties_strip(other, cx))
                .child(
                    v_flex()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(
                            self.note_view(other, window, cx)
                                .selectable(false)
                                .flex_1()
                                .min_h_0(),
                        )
                        .children(self.render_note_loading(other, window, cx)),
                )
                .into_any_element(),
        };
        h_flex()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .justify_center()
            .child(view)
            .into_any_element()
    }

    /// The inactive pane: its note title and its rendered document, read-only.
    /// A layer above it takes the first click and only focuses the pane, so a
    /// click never acts on the active pane's state through this drawing.
    fn render_inactive_pane(
        &self,
        split: &Split,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let other = &split.other;
        let pane = other.id;
        let title = if other.current_title.is_empty() {
            other.current_rel.clone()
        } else {
            other.current_title.clone()
        };
        let document = if other.current_rel.is_empty() && other.file_preview.is_none() {
            self.render_empty_vault(cx)
        } else {
            self.render_inactive_document(other, window, cx)
        };
        split_ui::inactive_pane(
            split_ui::InactivePane {
                title,
                editing: other.editing.is_some(),
                document,
                on_focus: cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.focus_pane(pane, window, cx);
                }),
            },
            cx,
        )
    }

    /// The active pane's surface beside the inactive one, in their order.
    pub(super) fn render_split(
        &self,
        active: AnyElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(split) = self.split.as_ref() else {
            return active;
        };
        let inactive = self.render_inactive_pane(split, window, cx);
        let (left_id, active_ratio, inactive_ratio) = if split.active_left {
            (self.pane.id(), split.left_ratio, 1. - split.left_ratio)
        } else {
            (split.other.id(), 1. - split.left_ratio, split.left_ratio)
        };
        let (left, divider, right) = split_ui::split_parts(
            active,
            inactive,
            split.active_left,
            active_ratio,
            inactive_ratio,
            left_id,
            cx,
        );
        h_flex()
            .id("reader-split")
            .size_full()
            .on_drag_move(cx.listener(
                move |this, event: &gpui::DragMoveEvent<SplitDividerDrag>, _, cx| {
                    if event.drag(cx).0 != left_id {
                        return;
                    }
                    let adjustable_width = f32::from(
                        event.bounds.size.width - SPLIT_DIVIDER_WIDTH - SPLIT_PANE_MIN_WIDTH * 2.,
                    );
                    if adjustable_width <= 0. {
                        return;
                    }
                    let left_extra = event.event.position.x
                        - event.bounds.left()
                        - SPLIT_DIVIDER_WIDTH / 2.
                        - SPLIT_PANE_MIN_WIDTH;
                    let ratio = (f32::from(left_extra) / adjustable_width).clamp(0., 1.);
                    let Some(split) = this.split.as_mut() else {
                        return;
                    };
                    if split.left_ratio != ratio {
                        split.left_ratio = ratio;
                        cx.notify();
                    }
                },
            ))
            .child(left)
            .child(divider)
            .child(right)
            .into_any_element()
    }
}

#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;
