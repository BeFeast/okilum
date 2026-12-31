//! Declarative view-query state, navigation landing, and background evaluation
//! extracted from `reader_view_query/mod.rs` (epic #3241).
use gpui::{
    px, App, Bounds, Entity, EntityId, ListOffset, Pixels, Point, ScrollDelta, ScrollEvent, Task,
    TouchPhase,
};
use gpui_component::text::{SelectionFormat, TextViewState};
use okilum_core::agent_edit_queue;
use okilum_core::document_links::HeadingEntry;
use okilum_core::records::{
    area_home,
    origin::{self, PageMap},
};
use okilum_core::search::Searcher;
use okilum_core::tasks::Index as TasksIndex;
use okilum_core::vault::Vault;
use okilum_core::view;
use okilum_shell_kit::reader_ui_state::{GeneratedPlace, Position};
use std::collections::BTreeMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::reader_view_query_index::Index;
use crate::reader_view_query_markdown::unavailable;
use crate::reader_view_query_ui::{render_document, Blocks, Expansion};

/// Momentum comes once per frame, so a longer silence is the end of it. The
/// Kit's bounce uses the same limit.
const MOMENTUM_GAP: Duration = Duration::from_millis(250);

/// Fingers that never pause look like momentum on Wayland, so what is left over
/// also ends some time after the arrival. The fastest fling GPUI knows, 8000
/// pixels per second, takes 3.3 s to stop at the rate of `UIScrollView`.
const LONGEST_MOMENTUM: Duration = Duration::from_millis(3400);

/// Tells scrolling that began on this document from what is left of a gesture
/// made on the one before it (#4262).
///
/// GPUI does not mark momentum: on macOS it comes as `Moved` after `Ended`, and
/// Wayland sends `Moved` for all of a gesture. So a precise `Moved` continues
/// the events before it until they pause. A wheel with notches sends lines and
/// has no momentum.
#[derive(Default)]
pub struct Scrolling {
    last: Option<Instant>,
    /// When the document was shown, until a scroll begins on it.
    arrived: Option<Instant>,
}

impl Scrolling {
    /// Another document is shown: the gesture under way was not made on it.
    pub fn arrive(&mut self, now: Instant) {
        self.arrived = Some(now);
    }

    /// Whether `event` belongs to a gesture from before the last arrival.
    pub fn left_over(&mut self, event: &ScrollEvent, now: Instant) -> bool {
        let since = |at: Option<Instant>, limit| {
            at.is_none_or(|at| now.saturating_duration_since(at) >= limit)
        };
        let over = since(self.last, MOMENTUM_GAP) || since(self.arrived, LONGEST_MOMENTUM);
        let notched = matches!(event.delta, ScrollDelta::Lines(_));
        if over || notched || event.touch_phase == TouchPhase::Started {
            self.arrived = None;
        }
        self.last = Some(now);
        self.arrived.is_some()
    }
}

/// Whether a scroll event should cancel the active pane's pending landing (#4582):
/// only a fresh scroll aimed at the waiting document itself, never leftover
/// trackpad momentum, another split pane, a side panel, or an overlay backdrop.
pub fn should_cancel_pending_landing(
    left_over: bool,
    note_shown: bool,
    has_pending_landing: bool,
    backdrop_open: bool,
    document_bounds: Bounds<Pixels>,
    position: Point<Pixels>,
) -> bool {
    !left_over
        && !note_shown
        && has_pending_landing
        && !backdrop_open
        && document_bounds.contains(&position)
}

#[derive(Default)]
pub struct Navigation {
    pub active: std::cell::RefCell<Option<Content>>,
    pub pending: std::cell::Cell<bool>,
    /// The page of this document while something else is drawn in its place.
    pub hidden: std::cell::RefCell<Option<Content>>,
    wish: std::cell::Cell<Option<Wish>>,
    /// Where the last frame left the note that stands in for its page.
    stand_in: Rc<std::cell::Cell<Option<Seen>>>,
}

/// A place that was asked for before the vault's index was ready. The page did
/// not have all its blocks then, so it is asked for again on the next version,
/// unless the view was scrolled since.
#[derive(Clone, Copy)]
struct Wish {
    place: Position,
    seen: Seen,
}

/// The place that a view was at.
#[derive(Clone, Copy)]
struct Seen {
    view: EntityId,
    top: ListOffset,
}

impl Seen {
    fn now(text: &Entity<TextViewState>, cx: &App) -> Self {
        Self {
            view: text.entity_id(),
            top: text.read(cx).list_state().logical_scroll_top(),
        }
    }

    /// Nothing but the layout moved the view: it pulls a list back that would
    /// end above the bottom of the window.
    fn waits(&self, text: &Entity<TextViewState>, cx: &App) -> bool {
        let list = text.read(cx).list_state();
        let top = list.logical_scroll_top();
        let key = |at: ListOffset| (at.item_ix, at.offset_in_item);
        let fits = || {
            let height = list.viewport_bounds().size.height;
            height > px(0.) && list.max_offset_for_scrollbar().y <= px(0.)
        };
        text.entity_id() == self.view
            && (key(top) == key(self.top)
                || key(top) < key(self.top) && (list.is_scrolled_to_end() == Some(true) || fits()))
    }
}

impl Navigation {
    /// A new frame: what it draws makes itself active.
    pub fn begin_frame(&self) {
        self.pending.set(false);
        if let Some(content) = self.active.borrow_mut().take() {
            *self.hidden.borrow_mut() = Some(content);
        }
    }

    /// The document is replaced, by itself if it is the `same`.
    pub fn replace_document(&mut self, same: bool) {
        self.begin_frame();
        if !same {
            *self = Self::default();
        }
    }

    /// A page that is drawn again continues where it was.
    pub fn cache(&self) -> Cache {
        let hidden = self.hidden.borrow();
        Cache {
            content: hidden.clone().filter(|page| page.home_links.is_some()),
            ..Default::default()
        }
    }

    /// The place being read, to be saved. `note` is the note as written.
    pub fn place(&self, note: &Entity<TextViewState>, cx: &App) -> Position {
        let (active, hidden) = (self.active.borrow(), self.hidden.borrow());
        let page = active.as_ref().or(hidden.as_ref());
        let shown = page.map_or(note, |page| &page.text);
        if let Some(wish) = self.wish(page, shown, cx) {
            return wish.place;
        }
        let top = |text: &Entity<TextViewState>| text.read(cx).list_state().logical_scroll_top();
        page.and_then(|page| page.place(top(&page.text)))
            .unwrap_or_else(|| top(note).into())
    }

    fn wish(
        &self,
        page: Option<&Content>,
        shown: &Entity<TextViewState>,
        cx: &App,
    ) -> Option<Wish> {
        self.wish
            .get()
            .filter(|wish| page.is_none_or(|page| !page.indexed) && wish.seen.waits(shown, cx))
    }

    /// The place asked for in `shown`, if the next version should go there.
    pub fn wished(
        &self,
        page: Option<&Content>,
        shown: &Entity<TextViewState>,
        cx: &App,
    ) -> Option<Position> {
        self.wish(page, shown, cx).map(|wish| wish.place)
    }

    /// `text` of a home page was just scrolled to `place`, or near it.
    pub fn landed(&self, place: Position, text: &Entity<TextViewState>, cx: &App) {
        self.wish.set(Some(Wish {
            place,
            seen: Seen::now(text, cx),
        }));
    }

    /// This frame draws `note` in place of its page, which is not ready.
    ///
    /// The place is taken once the frame is drawn. A frame moves the note by
    /// itself (the layout, a search that goes to its match), so only what moves
    /// it between two frames is the user.
    pub fn stands_in(&self, note: &Entity<TextViewState>, cx: &mut App) {
        self.pending.set(true);
        self.excuse(note, cx);
    }

    /// What moves `note` until the running update ends is not the user. A note
    /// that was scrolled before stays so.
    pub fn excuse(&self, note: &Entity<TextViewState>, cx: &mut App) {
        if !self.scrolled(note, cx) {
            let (stand_in, note) = (self.stand_in.clone(), note.clone());
            cx.defer(move |cx| stand_in.set(Some(Seen::now(&note, cx))));
        }
    }

    /// Whether the user scrolled `note` while it stood in for its page. It
    /// stays so until [`Self::forget_stand_in`].
    pub fn scrolled(&self, note: &Entity<TextViewState>, cx: &App) -> bool {
        self.stand_in
            .get()
            .is_some_and(|seen| seen.view == note.entity_id() && !seen.waits(note, cx))
    }

    /// Whether a note is on screen in place of its page.
    pub fn note_shown(&self) -> bool {
        self.pending.get() && self.stand_in.get().is_some()
    }

    pub fn forget_stand_in(&self) {
        self.stand_in.take();
    }
}

#[derive(Clone)]
pub struct Content {
    pub text: Entity<TextViewState>,
    /// The Markdown of a home page, its blocks, and the blocks of its note as
    /// written. Empty for a view; a map is absent when origins are not exact.
    pub markdown: Arc<str>,
    pub map: Option<Arc<PageMap>>,
    pub note: Option<Arc<PageMap>>,
    pub headings: Arc<[HeadingEntry]>,
    pub heading_labels: Arc<BTreeMap<String, String>>,
    pub actions: Arc<Blocks>,
    pub tree_expansion: Expansion,
    pub home_links: Option<Arc<[okilum_core::document_links::prepared::LinkIdentity]>>,
    /// Whether the page was made with the vault's index.
    pub indexed: bool,
}

impl Content {
    pub fn heading_label<'a>(&'a self, source: &'a str) -> &'a str {
        self.heading_labels
            .get(source)
            .map_or(source, String::as_str)
    }

    /// The bytes of the note `source` selected on this page, and their text.
    pub fn selected_in_note(
        &self,
        source: &str,
        cx: &App,
    ) -> Result<(Range<usize>, String), &'static str> {
        let text = self.text.read(cx);
        let quote = text.selected_text_as(SelectionFormat::Source);
        if quote.is_empty() {
            return Err(agent_edit_queue::NO_SELECTION);
        }
        if self.home_links.is_none() {
            // The results of a query view.
            return Err(agent_edit_queue::GENERATED_SELECTION);
        }
        let map = self.map.as_deref();
        let map = map.ok_or(agent_edit_queue::UNPLACED_SELECTION)?;
        let selected = text.selected_source_range();
        agent_edit_queue::locate_page_selection(&self.markdown, map, source, selected, &quote)
            .map(|range| (range, quote))
    }

    /// The saved form of a place on this page: the place in the note as written,
    /// and the generated block if one is being read. `None` without exact maps.
    fn place(&self, top: ListOffset) -> Option<Position> {
        let (note, page) = self.note.as_deref().zip(self.map.as_deref())?;
        if top.item_ix == 0 && top.offset_in_item == px(0.) {
            return Some(Position::default());
        }
        let written = page.carry(note, top.item_ix, top.offset_in_item);
        let (item, offset) = written.unwrap_or_default();
        Some(Position {
            item,
            offset: offset.into(),
            generated: page.generated(top.item_ix).map(|block| GeneratedPlace {
                block,
                offset: top.offset_in_item.into(),
            }),
        })
    }

    /// Source offsets still belong to the canonical note. Resolve its heading
    /// against the generated document before scrolling the visible list.
    pub fn landing(
        &self,
        source: &[HeadingEntry],
        place: Position,
    ) -> Result<ListOffset, &'static str> {
        let generated = place.generated.zip(self.map.as_deref());
        if let Some((item, offset)) =
            generated.and_then(|(at, map)| Some((map.find_generated(at.block)?, at.offset)))
        {
            return Ok(Position {
                item,
                offset,
                generated: None,
            }
            .list());
        }
        let position = place.list();
        if position.item_ix == 0 {
            return Ok(position);
        }
        let heading = source.iter().find(|h| h.target.block == position.item_ix);
        if let Some((note, page)) = self.note.as_deref().zip(self.map.as_deref()) {
            // A link to a heading that is not on the page must say so.
            if heading.is_none() || note.survives(page, position.item_ix) {
                if let Some((item_ix, offset_in_item)) =
                    note.carry(page, position.item_ix, position.offset_in_item)
                {
                    return Ok(ListOffset {
                        item_ix,
                        offset_in_item,
                    });
                }
            }
        }
        let Some(heading) = heading else {
            return Err("This source position has no heading in the query view.");
        };
        let label = self.heading_label(&heading.text);
        let mut matches = self
            .headings
            .iter()
            .filter(|entry| entry.text == label && entry.level == heading.level);
        let first = matches.next();
        match (first, matches.next()) {
            (Some(target), None) => Ok(ListOffset {
                item_ix: target.target.block,
                ..position
            }),
            _ => Err("This heading has no unique match in the query view."),
        }
    }
}

#[derive(Clone)]
pub struct Request {
    pub epoch: u64,
    pub source: Arc<str>,
    pub tasks: Option<Arc<TasksIndex>>,
    pub home_day: Option<time::Date>,
    /// A home note as the Reader shows it before its page is ready.
    pub note: Option<Arc<str>>,
    /// Whether the vault's index is ready.
    pub indexed: bool,
}

impl PartialEq for Request {
    fn eq(&self, other: &Self) -> bool {
        self.epoch == other.epoch
            && self.source == other.source
            && self.home_day == other.home_day
            && self.note == other.note
            && self.indexed == other.indexed
            && match (&self.tasks, &other.tasks) {
                (Some(left), Some(right)) => Arc::ptr_eq(left, right),
                (None, None) => true,
                _ => false,
            }
    }
}

impl Eq for Request {}

#[derive(Default)]
pub struct Cache {
    pub request: Option<Request>,
    pub fallback: bool,
    pub content: Option<Content>,
    /// The next version of a home page, prepared apart from the shown one.
    pub next: Option<Next>,
    pub task: Option<Task<()>>,
}

impl Cache {
    /// Whether `request` needs a new evaluation, which then replaces the one
    /// under way. A page made with the index stays while the index is rebuilt.
    pub fn begin(&mut self, request: &Request) -> bool {
        if let Some(previous) = &self.request {
            let same_source = previous.source == request.source;
            if previous == request || same_source && previous.indexed && !request.indexed {
                return false;
            }
            if !same_source {
                self.content = None;
                self.fallback = false;
            }
        }
        self.next = None;
        self.request = Some(request.clone());
        true
    }
}

/// A page that replaces the shown one in a single step once it is parsed.
pub struct Next {
    pub content: Content,
    /// Asks for a frame once the page is parsed.
    pub parsed: Option<gpui::Subscription>,
    /// Runs while the page waits for a selection in the shown one to go.
    pub waiting: Option<Task<()>>,
}

pub struct Evaluated {
    pub markdown: String,
    pub labels: BTreeMap<String, String>,
    pub blocks: Blocks,
    pub home: Option<area_home::Presentation>,
    pub map: Option<PageMap>,
    pub note: Option<PageMap>,
}

pub fn evaluate(
    path: &str,
    request: &Request,
    index: Option<&Index>,
    vault: &Vault,
    searcher: Option<&Searcher>,
) -> Result<Evaluated, String> {
    if let Some(scope) = vault
        .folders()
        .layout()
        .and_then(|layout| area_home::Scope::for_path(layout, path))
    {
        let mut home = area_home::document(
            vault,
            path,
            &scope,
            &request.source,
            index.map(|index| index.home_projection()),
        );
        let map = home
            .origins
            .take()
            .map(|origins| PageMap::new(&home.markdown, origins));
        let note = request.note.as_deref().and_then(|rendered| {
            let origins = origin::note_origins(vault, path, &request.source, rendered)?;
            Some(PageMap::new(rendered, origins))
        });
        return Ok(Evaluated {
            markdown: String::new(),
            labels: std::mem::take(&mut home.heading_labels),
            blocks: Blocks::new(),
            home: Some(home),
            map,
            note,
        });
    }
    let doc = view::parse(path, &request.source).map_err(|findings| {
        findings
            .into_iter()
            .map(|f| f.message)
            .collect::<Vec<_>>()
            .join(" ")
    })?;
    let Some(index) = index else {
        return Err("The view index is not ready.".into());
    };
    let projection = match &index.projection {
        Ok(projection) => projection,
        Err(error) => {
            return Ok(Evaluated {
                markdown: unavailable(error),
                labels: BTreeMap::new(),
                blocks: Blocks::new(),
                home: None,
                map: None,
                note: None,
            })
        }
    };
    let mut run = view::RunContext::new(projection, vault, chrono::Local::now().fixed_offset())
        .with_vault_snapshots();
    run.generation = request.epoch;
    run.searcher = searcher;
    let result = view::run(&doc, &run);
    let (markdown, blocks) = render_document(&result, projection, vault, request.tasks.as_ref());
    Ok(Evaluated {
        markdown,
        labels: result.heading_labels,
        blocks,
        home: None,
        map: None,
        note: None,
    })
}
