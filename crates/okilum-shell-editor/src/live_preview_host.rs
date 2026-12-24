//! Live Preview host editor over GPUI Kit 1.0.0's `gpui_base::text::editor_host` (#3939, #3957).
//!
//! Renders the canonical Markdown source through `editor_host` (`BlockNode` leaves,
//! `collect_leaf_geometry`, `RenderContext::with_foreground_ranges`) while sharing
//! the backing `EditorState` (`Rope` + `selected_range`) so file save, outline,
//! find, spelling, recovery, and Edit↔Source mode switches stay exact.
use crate::editor_ext::EditorSourceExt as _;
use crate::line_hits::LineHits;
use crate::projection::{
    line_hang, line_indent, line_scale, ActiveSource, BlockPressSlot, BlockRenderer, ConcealBias,
    MarkerClick, MarkerKind, ProjectedByte, ProjectionBlock, ProjectionDecorations,
    ProjectionProvider, SourceByte, SourceClick, SourceProjection, SourceSnapshot, SourceStamp,
    SourceText, WrapAffinity,
};
use gpui::{
    div, fill, hsla, point, px, quad, size, AnyElement, App, BorderStyle, Bounds, ClipboardItem,
    Context, Edges, Element, ElementId, ElementInputHandler, Entity, EntityInputHandler,
    EventEmitter, FocusHandle, Focusable, GlobalElementId, Hsla, InspectorElementId,
    InteractiveElement as _, IntoElement, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement as _, PathBuilder, Pixels, Point, Render, ScrollEvent,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    UTF16Selection, Window,
};
use gpui_base::actions::{
    SelectDown, SelectLeft, SelectPageDown, SelectPageUp, SelectRight, SelectUp,
};
use gpui_base::input::{
    self, Backspace, Copy, Cut, Delete, EditorState, Enter, MoveDown, MoveEnd, MoveHome, MoveLeft,
    MovePageDown, MovePageUp, MoveRight, MoveToEnd, MoveToEndOfLine, MoveToNextWord,
    MoveToPreviousWord, MoveToStart, MoveToStartOfLine, MoveUp, Paste, Redo, RopeExt as _,
    SelectAll, SelectToEnd, SelectToEndOfLine, SelectToNextWordEnd, SelectToPreviousWordStart,
    SelectToStart, SelectToStartOfLine, Undo,
};
use gpui_base::text::editor_host::{
    collect_leaf_geometry, BlockNode, Caret, CaretAffinity, FlowPosition, InlineNode, LeafGeometry,
    Paragraph, RenderContext, TextMark,
};
use ropey::Rope;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

type Geometries = Rc<RefCell<HashMap<u64, LeafGeometry>>>;
/// Window bounds of every rendered block in the last prepaint, with the
/// source bytes it draws (#4007): bytes a block renderer draws have no text
/// leaf, so geometry queries answer with the whole block.
type BlockGeometries = Rc<RefCell<Vec<(Range<usize>, Bounds<Pixels>)>>>;
type TaskHitboxes = Rc<RefCell<Vec<(Bounds<Pixels>, Range<SourceByte>, MarkerKind)>>>;
type ContextMenuHandler = Rc<dyn Fn(Point<Pixels>, &mut Window, &mut App)>;
/// Draws the open hover popover of the shared input (#4007): the host owns
/// the pointer in Live Preview, the application owns the popover's look.
pub type HoverRenderer = Rc<dyn Fn(&input::HoverPopoverState, &mut Window, &mut App) -> AnyElement>;

/// The pointer rests this long on a word before its hover is requested, as
/// the native input waits.
const HOVER_DELAY: std::time::Duration = std::time::Duration::from_millis(150);

const LINE_HEIGHT_RATIO: f32 = 1.5;
const VERTICAL_PADDING: Pixels = px(8.);

#[derive(Clone)]
struct OverlayMarker {
    leaf_key: u64,
    leaf_range: Range<usize>,
    source_range: Range<SourceByte>,
    kind: MarkerKind,
    is_first_quote_line: bool,
    /// The key of the leaf with the line's text: its wrapped rows get bars.
    body_key: u64,
}

#[derive(Clone)]
struct LeafRangePaint {
    leaf_key: u64,
    leaf_range: Range<usize>,
}

struct ProjectedLeaf {
    key: u64,
    block: BlockNode,
    /// `map.len() == leaf_text_len + 1`: source byte for each leaf byte offset.
    map: Vec<usize>,
    /// The same with concealed source on the right: a glyph that follows
    /// hidden markup maps to its own source byte, not to the markup (#4007).
    place: Vec<usize>,
    markers: Vec<(Range<usize>, Hsla)>,
    scale: f32,
    hang_bytes: usize,
    hang_prefix: String,
    overlay_markers: Vec<OverlayMarker>,
    tag_ranges: Vec<Range<usize>>,
    link_ranges: Vec<Range<usize>>,
    spelling_ranges: Vec<Range<usize>>,
    heading_rule: bool,
    /// The hanging prefix of this line (list marker, quote bars), laid out
    /// in its own column left of this leaf's text.
    prefix: Option<Box<ProjectedLeaf>>,
    /// A prefix leaf's text, measured for its column width.
    column_text: Option<String>,
}

/// The unwrapped width of a hanging prefix in the host's font, with a pixel
/// to spare so the prefix never wraps inside its own column.
fn column_width(
    text: &str,
    family: Option<&SharedString>,
    font_size: Pixels,
    window: &mut Window,
) -> Pixels {
    let mut font = window.text_style().font();
    if let Some(family) = family {
        font.family = family.clone();
    }
    let run = gpui::TextRun {
        len: text.len(),
        font,
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .layout_line(text, font_size, &[run], None)
        .width
        + px(1.)
}

/// Width of a quote bar, as the native editor painted it.
const QUOTE_BAR_WIDTH: Pixels = px(2.);

/// Key bit of a line's hanging prefix leaf; the text leaf keeps the line key.
const PREFIX_LEAF: u64 = 1 << 62;

enum DisplayItem {
    Leaf(Box<ProjectedLeaf>),
    RenderedBlock {
        key: u64,
        source: Range<usize>,
        element: AnyElement,
    },
}

/// Host editor for Live Preview over `gpui_base::text::editor_host`.
pub struct LivePreviewHost {
    input: Entity<EditorState>,
    provider: Option<Arc<dyn ProjectionProvider>>,
    block_renderer: Option<BlockRenderer>,
    block_press: BlockPressSlot,
    context_menu: Option<ContextMenuHandler>,
    /// A right press waiting for its release, which opens the context menu,
    /// as the native input does: handlers of the same press (focus on mouse
    /// down) can no longer take focus back from the menu (#4007).
    pending_context_menu: Option<Point<Pixels>>,
    hover_renderer: Option<HoverRenderer>,
    /// The source offset whose hover is being requested, and the request.
    hover_request: Option<usize>,
    _hover_task: gpui::Task<()>,
    presentation_epoch: u64,
    /// The last rendered source revision. A repaint of the same revision
    /// reuses it, so its flattened text is not copied from the rope again.
    snapshot: Option<SourceSnapshot>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    scroll_caret_into_view: Rc<Cell<bool>>,
    pending_top_line: Rc<Cell<Option<usize>>>,
    /// The first visible row of the last frame, held in place by the next
    /// frame of the same source revision (#4007).
    view_anchor: Rc<Cell<Option<ViewAnchor>>>,
    geometry: Geometries,
    block_geometry: BlockGeometries,
    typewriter: Rc<RefCell<Typewriter>>,
    task_hitboxes: TaskHitboxes,
    leaf_maps: Vec<(u64, Vec<usize>)>,
    /// Right-biased leaf maps, by leaf key, for placing a source byte.
    leaf_places: Vec<(u64, Vec<usize>)>,
    /// Held projection state across a pointer down → drag → up gesture (#3939).
    pointer_hold: Option<ActiveSource>,
    dragging: bool,
    caret_affinity: CaretAffinity,
    caret_visible: bool,
    caret_blink_epoch: usize,
    _caret_blink_task: gpui::Task<()>,
    marked_range: Option<Range<usize>>,
    spelling_ranges: Vec<Range<usize>>,
    spelling_color: Hsla,
    font_family: Option<SharedString>,
    font_size: Pixels,
    inline_code_style: Option<gpui::StyleRefinement>,
    margins: (Pixels, Pixels),
    background_color: Hsla,
    marker_color: Hsla,
    selection_color: Hsla,
    caret_color: Hsla,
    _input_obs: Subscription,
}

impl EventEmitter<SourceClick> for LivePreviewHost {}
impl EventEmitter<MarkerClick> for LivePreviewHost {}

impl Focusable for LivePreviewHost {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl LivePreviewHost {
    pub fn new(input: Entity<EditorState>, cx: &mut Context<Self>) -> Self {
        crate::editor_ext::track_source_lineage(&input, cx);
        let obs = cx.observe(&input, |_, _, cx| cx.notify());
        let focus = input.read(cx).focus_handle(cx);
        Self {
            input,
            provider: None,
            block_renderer: None,
            block_press: BlockPressSlot::default(),
            context_menu: None,
            pending_context_menu: None,
            hover_renderer: None,
            hover_request: None,
            _hover_task: gpui::Task::ready(()),
            presentation_epoch: 0,
            snapshot: None,
            // One focus target for both editors of the note: only the painted
            // one is in the dispatch tree, so code that focuses the native
            // input in Live Preview lands on the host (Kit 1.0, #4007).
            focus,
            scroll: ScrollHandle::new(),
            scroll_caret_into_view: Rc::new(Cell::new(false)),
            pending_top_line: Rc::new(Cell::new(None)),
            view_anchor: Rc::new(Cell::new(None)),
            geometry: Geometries::default(),
            block_geometry: BlockGeometries::default(),
            typewriter: Rc::default(),
            task_hitboxes: TaskHitboxes::default(),
            leaf_maps: Vec::new(),
            leaf_places: Vec::new(),
            pointer_hold: None,
            dragging: false,
            caret_affinity: CaretAffinity::Downstream,
            caret_visible: true,
            caret_blink_epoch: 0,
            _caret_blink_task: gpui::Task::ready(()),
            marked_range: None,
            spelling_ranges: Vec::new(),
            spelling_color: hsla(0., 0.85, 0.5, 1.0),
            font_family: None,
            font_size: px(15.),
            inline_code_style: None,
            margins: (px(0.), px(0.)),
            background_color: hsla(0., 0., 1., 1.0),
            marker_color: hsla(0., 0., 0.5, 0.55),
            selection_color: hsla(0.6, 0.8, 0.5, 0.28),
            caret_color: hsla(0., 0., 0.1, 1.0),
            _input_obs: obs,
        }
    }

    pub fn input(&self) -> &Entity<EditorState> {
        &self.input
    }

    /// Wraps the Source-mode editor so its presses reach this host's
    /// [`SourceClick`] subscribers, as Live Preview presses do. Kit 1.0
    /// inputs emit no click event of their own (#4007), so the press is
    /// resolved here, in the capture phase, against the editor's last layout.
    pub fn source_click_capture(this: &Entity<Self>, editor: AnyElement) -> AnyElement {
        let host = this.clone();
        div()
            .size_full()
            .capture_any_mouse_down(move |event, _, cx| {
                let input = host.read(cx).input.read(cx);
                let Some(at) = input.source_offset_for_point(event.position) else {
                    return;
                };
                let click = SourceClick {
                    stamp: input.source_stamp(),
                    offset: SourceByte(at),
                    event: event.clone(),
                };
                host.update(cx, |_, cx| cx.emit(click));
            })
            .child(editor)
            .into_any_element()
    }

    pub fn presentation_epoch(&self) -> u64 {
        self.presentation_epoch
    }

    pub fn block_press_slot(&self) -> BlockPressSlot {
        self.block_press.clone()
    }

    pub fn set_block_renderer(&mut self, renderer: Option<BlockRenderer>) {
        self.block_renderer = renderer;
    }

    pub fn set_context_menu(&mut self, handler: Option<ContextMenuHandler>) {
        self.context_menu = handler;
    }

    /// Live Preview hover (#2953, #4007): while the shared input has a
    /// hover provider, resting the pointer on a word asks it, as the native
    /// input does, and `renderer` draws the answer under the word.
    pub fn set_hover_renderer(&mut self, renderer: Option<HoverRenderer>) {
        self.hover_renderer = renderer;
    }

    /// The source byte under `at` when it is on painted text: unlike
    /// [`Self::source_at`], a point beside every leaf is no text.
    fn text_at(&self, at: Point<Pixels>) -> Option<usize> {
        let geometry = self.geometry.borrow();
        let (key, leaf) = geometry
            .iter()
            .find(|(_, leaf)| leaf.bounds().contains(&at))?;
        let index = leaf.index_for_position(at);
        let (_, map) = self.leaf_maps.iter().find(|(k, _)| k == key)?;
        map.get(index).or_else(|| map.last()).copied()
    }

    fn clear_hover(&mut self, cx: &mut Context<Self>) {
        self.hover_request = None;
        self._hover_task = gpui::Task::ready(());
        self.input.update(cx, |state, cx| {
            if state.hover_popover().is_some() {
                state.clear_hover_state(cx);
            }
        });
    }

    /// Ask the input's hover provider about the word under the pointer,
    /// after the native delay, and present its answer on the input, so the
    /// open popover, its dismissal on edit and the Source hover share one
    /// state. An answer for a source revision that is gone is dropped.
    fn hover_at(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button.is_some() || self.dragging {
            return;
        }
        let state = self.input.read(cx);
        let Some(provider) = state.lsp().hover_provider.clone() else {
            return;
        };
        let Some(offset) = self.text_at(event.position) else {
            self.clear_hover(cx);
            return;
        };
        if state
            .hover_popover()
            .is_some_and(|open| open.symbol_range.contains(&offset))
            || self.hover_request == Some(offset)
        {
            return;
        }
        let text = state.text().clone();
        let stamp = state.source_stamp();
        let symbol_range = text.word_range(offset).unwrap_or(offset..offset);
        let delay = state.hover_popover().is_none();
        let input = self.input.clone();
        self.hover_request = Some(offset);
        self._hover_task = cx.spawn_in(window, async move |this, cx| {
            if delay {
                cx.background_executor().timer(HOVER_DELAY).await;
            }
            let Ok(task) = this.update_in(cx, |_, window, cx| {
                provider.hover(&text, offset, window, cx)
            }) else {
                return;
            };
            let result = task.await.ok().flatten();
            _ = this.update(cx, |this, cx| {
                this.hover_request = None;
                input.update(cx, |state, cx| {
                    if state.source_stamp() != stamp {
                        return;
                    }
                    match result {
                        Some(hover) => {
                            let range = hover
                                .range
                                .map(|range| {
                                    state.text().position_to_offset(&range.start)
                                        ..state.text().position_to_offset(&range.end)
                                })
                                .unwrap_or(symbol_range);
                            state.present_hover(range, hover, cx);
                        }
                        None => state.clear_hover_state(cx),
                    }
                });
            });
        });
    }

    pub fn set_spelling_underlines(
        &mut self,
        ranges: Vec<Range<usize>>,
        color: Hsla,
        cx: &mut Context<Self>,
    ) {
        self.spelling_ranges = ranges;
        self.spelling_color = color;
        cx.notify();
    }

    pub fn caret_bounds(&self, cx: &App) -> Option<Bounds<Pixels>> {
        let (_, head) = self.selection_endpoints(cx);
        let (key, idx) = self.leaf_of(head)?;
        let geom = self.geometry.borrow();
        let leaf = geom.get(&key)?;
        let origin = leaf.position_for_caret(Caret {
            index: idx,
            affinity: self.caret_affinity,
        });
        let height = leaf.caret_height().max(px(14.));
        Some(Bounds::new(origin, size(px(2.), height)))
    }

    /// Match [`gpui_base::input::EditorState::input_bounds`]: the host viewport.
    pub fn input_bounds(&self) -> Bounds<Pixels> {
        self.scroll.bounds()
    }

    /// Match [`gpui_base::input::EditorState::scroll_offset`].
    pub fn scroll_offset(&self) -> Point<Pixels> {
        self.scroll.offset()
    }

    /// Match [`gpui_base::input::EditorState::set_scroll_offset`].
    pub fn set_scroll_offset(&mut self, offset: Point<Pixels>, cx: &mut Context<Self>) {
        let max_y = self.scroll.max_offset().y.max(px(0.));
        let y = offset.y.min(px(0.)).max(-max_y);
        self.scroll.set_offset(point(offset.x.min(px(0.)), y));
        self.typewriter.borrow_mut().paused = true;
        cx.notify();
    }

    /// Match [`gpui_base::input::EditorState::scroll_line_to_top`].
    pub fn scroll_line_to_top(&mut self, line: usize, cx: &mut Context<Self>) {
        self.pending_top_line.set(Some(line));
        self.typewriter.borrow_mut().paused = true;
        cx.notify();
    }

    /// Typewriter mode, as [`gpui_base::input::EditorState::set_typewriter`]:
    /// every caret move and every edit puts the caret row at the middle of
    /// the viewport, in the frame that shows it. A wheel scroll or a
    /// requested scroll pauses it until the caret or the source changes.
    pub fn set_typewriter(&mut self, on: bool, cx: &mut Context<Self>) {
        let mut typewriter = self.typewriter.borrow_mut();
        if typewriter.on == on {
            return;
        }
        *typewriter = Typewriter {
            on,
            ..Typewriter::default()
        };
        drop(typewriter);
        cx.notify();
    }

    pub fn is_typewriter(&self) -> bool {
        self.typewriter.borrow().on
    }

    /// The next caret or selection change keeps the view where it is, as
    /// `set_selected_range_preserving_view` does for the native input: a
    /// rendered block opened or closed from the keyboard is presentation,
    /// not a caret move, so typewriter holds until the next real one.
    pub fn hold_view(&mut self) {
        self.typewriter.borrow_mut().hold = true;
    }

    /// Match [`gpui_base::input::EditorState::top_visible_line`]: the source
    /// line at the top of the host viewport in the last prepaint. Leaf
    /// geometry is in window coordinates, so it already carries the scroll.
    pub fn top_visible_line(&self, cx: &App) -> Option<usize> {
        self.visible_row_range(cx).map(|rows| rows.start)
    }

    /// Match [`gpui_base::input::EditorState::visible_row_range`]: source
    /// rows from the top to the bottom of the host viewport, as last
    /// prepainted (rows inside a rendered block count as visible).
    pub fn visible_row_range(&self, cx: &App) -> Option<Range<usize>> {
        let geom = self.geometry.borrow();
        let viewport = self.scroll.bounds();
        if viewport.size.height <= px(0.) {
            return None;
        }
        let (top, bottom) = (viewport.top() + px(1.), viewport.bottom() - px(1.));
        // (edge y, leaf key, index) of the highest and the lowest visible leaf.
        let mut first: Option<(Pixels, u64, usize)> = None;
        let mut last: Option<(Pixels, u64, usize)> = None;
        for (key, leaf) in geom.iter() {
            let bounds = leaf.bounds();
            if bounds.bottom() <= top || bounds.top() >= bottom {
                continue;
            }
            if first.is_none_or(|(y, _, _)| bounds.top() < y) {
                let index = if bounds.top() >= top {
                    0
                } else {
                    leaf.index_for_position(point(bounds.left(), top))
                };
                first = Some((bounds.top(), *key, index));
            }
            if last.is_none_or(|(y, _, _)| bounds.bottom() > y) {
                let index = if bounds.bottom() <= bottom {
                    usize::MAX
                } else {
                    leaf.index_for_position(point(bounds.right(), bottom))
                };
                last = Some((bounds.bottom(), *key, index));
            }
        }
        let rope = self.input.read(cx).text();
        let row = |(_, key, index): (Pixels, u64, usize)| {
            let (_, map) = self.leaf_maps.iter().find(|(k, _)| *k == key)?;
            let byte = map.get(index).or_else(|| map.last()).copied()?;
            Some(rope.offset_to_point(byte).row)
        };
        let start = row(first?)?;
        let end = row(last?)?.max(start);
        Some(start..end + 1)
    }

    /// Match [`gpui_base::input::EditorState::cursor_layout`]: the caret in
    /// content coordinates (the window position minus the vertical scroll).
    pub fn cursor_layout(&self, cx: &App) -> Option<(Bounds<Pixels>, Pixels)> {
        let (_, head) = self.selection_endpoints(cx);
        let (key, _) = self.leaf_of(head)?;
        let line_height = self.geometry.borrow().get(&key)?.line_height();
        let mut bounds = self.caret_bounds(cx)?;
        bounds.origin.y -= self.scroll.offset().y;
        Some((bounds, line_height))
    }

    /// Match [`gpui_base::input::EditorState::range_to_bounds`]: window
    /// bounds of a source byte range as last prepainted, `None` before the
    /// first prepaint, when an end is not in a painted text leaf (concealed
    /// markup, a rendered block) or when the range is outside the viewport.
    /// A byte drawn by a rendered block (a code fence, a table, an embed)
    /// answers with that block's bounds: its top-left for the start of a
    /// range and its bottom-right for the end (#4007).
    pub fn range_to_bounds(&self, range: &Range<usize>) -> Option<Bounds<Pixels>> {
        // A range starts on the row after a soft wrap and ends on the row
        // before it; an empty range sits where a caret before that byte
        // is drawn, at the start of the next row (#4007).
        let start = self.painted_corner(range.start, false, CaretAffinity::Downstream)?;
        let end_affinity = if range.is_empty() {
            CaretAffinity::Downstream
        } else {
            CaretAffinity::Upstream
        };
        let end = self.painted_corner(range.end, true, end_affinity)?;
        let view = self.scroll.bounds();
        if end.y <= view.top() || start.y >= view.bottom() {
            return None;
        }
        Some(Bounds::from_corners(start, end))
    }

    /// The top-left (or, with `end`, the bottom-right of the row) of where
    /// source byte `at` was painted in the last prepaint, on the row
    /// `affinity` names at a soft wrap.
    fn painted_corner(
        &self,
        at: usize,
        end: bool,
        affinity: CaretAffinity,
    ) -> Option<Point<Pixels>> {
        if let Some((key, index)) = self.leaf_of(at) {
            let geom = self.geometry.borrow();
            let leaf = geom.get(&key)?;
            let mut origin = leaf.position_for_caret(Caret { index, affinity });
            // Inline code is laid out in its own padded piece, a few pixels
            // below its row: report the row's top, as for the text around
            // it (#4007). Rows of a leaf share its line height.
            let line = leaf.line_height();
            if line > px(0.) {
                let top = leaf.bounds().top();
                let row = top + line * ((origin.y - top) / line).round();
                if (origin.y - row).abs() <= line / 4. {
                    origin.y = row;
                }
                // A byte that starts a row inside that padding (inline code
                // after a soft wrap) reports the row's left edge, where its
                // box starts, like the rows of plain text around it.
                let starts_row = index == 0
                    || leaf
                        .position_for_caret(Caret {
                            index,
                            affinity: CaretAffinity::Upstream,
                        })
                        .y
                        < origin.y - line / 2.;
                let inset = origin.x - leaf.bounds().left();
                if affinity == CaretAffinity::Downstream
                    && starts_row
                    && inset > px(0.)
                    && inset <= line / 4.
                {
                    origin.x = leaf.bounds().left();
                }
            }
            return Some(if end {
                origin + point(px(0.), line)
            } else {
                origin
            });
        }
        let bounds = block_at(&self.block_geometry.borrow(), at)?;
        Some(if end {
            bounds.bottom_right()
        } else {
            bounds.origin
        })
    }

    pub fn set_projection_provider(
        &mut self,
        provider: Option<Arc<dyn ProjectionProvider>>,
        cx: &mut Context<Self>,
    ) {
        self.provider = provider;
        self.presentation_epoch = self.presentation_epoch.wrapping_add(1);
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_appearance(
        &mut self,
        font_family: Option<SharedString>,
        font_size: Pixels,
        margins: (Pixels, Pixels),
        background_color: Hsla,
        marker_color: Hsla,
        selection_color: Hsla,
        caret_color: Hsla,
    ) {
        self.font_family = font_family;
        self.font_size = font_size;
        self.margins = margins;
        self.background_color = background_color;
        self.marker_color = marker_color;
        self.selection_color = selection_color;
        self.caret_color = caret_color;
    }

    /// Refines inline code over the themed text style, e.g. its padding
    /// scaled with the document text (Kit pads inline code by a fixed amount).
    pub fn set_inline_code_style(&mut self, style: Option<gpui::StyleRefinement>) {
        self.inline_code_style = style;
    }

    fn selection_endpoints(&self, cx: &App) -> (usize, usize) {
        let state = self.input.read(cx);
        let range = state.selected_range();
        if state.is_selection_reversed() {
            (range.end, range.start)
        } else {
            (range.start, range.end)
        }
    }

    fn reset_caret_blink(&mut self, cx: &mut Context<Self>) {
        self.caret_visible = true;
        self.caret_blink_epoch = self.caret_blink_epoch.wrapping_add(1);
        let epoch = self.caret_blink_epoch;
        self._caret_blink_task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(500))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.caret_blink_epoch == epoch {
                    this.caret_visible = !this.caret_visible;
                    cx.notify();
                    this.schedule_caret_blink(epoch, cx);
                }
            });
        });
    }

    fn schedule_caret_blink(&mut self, epoch: usize, cx: &mut Context<Self>) {
        self._caret_blink_task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(500))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.caret_blink_epoch == epoch {
                    this.caret_visible = !this.caret_visible;
                    cx.notify();
                    this.schedule_caret_blink(epoch, cx);
                }
            });
        });
    }

    fn set_selection_endpoints(&mut self, anchor: usize, head: usize, cx: &mut Context<Self>) {
        let reversed = head < anchor;
        let range = anchor.min(head)..anchor.max(head);
        self.input.update(cx, |state, cx| {
            state.set_selected_range_with_direction(range, reversed, cx);
        });
        self.scroll_caret_into_view.set(true);
        self.reset_caret_blink(cx);
        cx.notify();
    }

    fn current_active(&self, cx: &App) -> ActiveSource {
        let (anchor, head) = self.selection_endpoints(cx);
        let composition = self
            .marked_range
            .as_ref()
            .map(|r| SourceByte(r.start)..SourceByte(r.end));
        ActiveSource {
            anchor: SourceByte(anchor),
            head: SourceByte(head),
            composition,
            replacement: None,
            affinity: match self.caret_affinity {
                CaretAffinity::Upstream => WrapAffinity::End,
                CaretAffinity::Downstream => WrapAffinity::Start,
            },
        }
    }

    fn apply_edit(
        &mut self,
        range: Range<usize>,
        replacement: &str,
        group_typing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.input.update(cx, |state, cx| {
            if group_typing && replacement.chars().count() == 1 && range == state.selected_range() {
                EntityInputHandler::replace_text_in_range(state, None, replacement, window, cx);
            } else {
                state.replace_text_grouped(range, replacement, group_typing, window, cx);
            }
        });
        self.scroll_caret_into_view.set(true);
        cx.notify();
    }

    /// Resolve a drop only while the painted offsets belong to this revision.
    pub fn drop_target(&self, at: Point<Pixels>, cx: &App) -> Option<SourceHit> {
        if self.snapshot.as_ref()?.stamp != self.input.read(cx).source_stamp() {
            return None;
        }
        self.source_hit(at)
    }

    /// The word (double click) or source line (triple click) around `at`.
    fn multi_click_range(&self, at: usize, count: usize, cx: &App) -> Option<Range<usize>> {
        let text = self.input.read(cx).text();
        if count >= 3 {
            let row = text.offset_to_point(at.min(text.len())).row;
            return Some(text.line_start_offset(row)..text.line_end_offset(row));
        }
        text.word_range(at).filter(|range| !range.is_empty())
    }

    fn source_at(&self, at: Point<Pixels>) -> Option<usize> {
        match self.source_hit(at)? {
            SourceHit::Text(offset) | SourceHit::Block(offset) => Some(offset),
        }
    }

    fn source_hit(&self, at: Point<Pixels>) -> Option<SourceHit> {
        // A collapsed block owns its whole row. The nearest text leaf may
        // otherwise belong to front matter above it or a paragraph below.
        if let Some((range, _)) = self
            .block_geometry
            .borrow()
            .iter()
            .find(|(_, bounds)| bounds.contains(&at))
        {
            return Some(SourceHit::Block(range.start));
        }
        let geometry = self.geometry.borrow();
        // A hanging prefix leaf and its text leaf share the first row's y
        // range, so the horizontal distance breaks the tie; without it the
        // HashMap order decided which leaf took a click (#4007). An exact
        // tie (a point between the prefix column and the text) goes to the
        // text leaf, then to the lower key, never to iteration order.
        let gap = |at: Pixels, lo: Pixels, hi: Pixels| {
            if at < lo {
                lo - at
            } else if at > hi {
                at - hi
            } else {
                px(0.)
            }
        };
        let dist = |g: &LeafGeometry| {
            let bounds = g.bounds();
            (
                gap(at.y, bounds.top(), bounds.bottom()),
                gap(at.x, bounds.left(), bounds.right()),
            )
        };
        let (key, leaf) = geometry.iter().min_by(|a, b| {
            dist(a.1)
                .partial_cmp(&dist(b.1))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| (a.0 & PREFIX_LEAF).cmp(&(b.0 & PREFIX_LEAF)))
                .then_with(|| a.0.cmp(b.0))
        })?;
        let index = leaf.index_for_position(at);
        let (_, map) = self.leaf_maps.iter().find(|(k, _)| k == key)?;
        map.get(index)
            .or_else(|| map.last())
            .copied()
            .map(SourceHit::Text)
    }

    /// The leaf and leaf index where source byte `source` is painted. Bytes
    /// of concealed markup share the position of the glyph after them, so
    /// both ends of a hidden `**` meet at one point (#4007).
    fn leaf_of(&self, source: usize) -> Option<(u64, usize)> {
        for ((key, map), (_, place)) in self.leaf_maps.iter().zip(&self.leaf_places) {
            if let (Some(&first), Some(&last)) = (map.first(), map.last()) {
                // The byte where a hanging prefix ends starts the line's text.
                let prefix_end = key & PREFIX_LEAF != 0 && source == last;
                if first <= source && source <= last && !prefix_end {
                    let pos = place
                        .iter()
                        .position(|&s| s >= source)
                        .unwrap_or(place.len().saturating_sub(1));
                    return Some((*key, pos));
                }
            }
        }
        None
    }

    fn move_horizontal(&mut self, forward: bool, select: bool, cx: &mut Context<Self>) {
        let (anchor, head) = self.selection_endpoints(cx);
        let rope = self.input.read(cx).text().clone();
        let next = if !select && anchor != head {
            if forward {
                anchor.max(head)
            } else {
                anchor.min(head)
            }
        } else if forward {
            next_grapheme(&rope, head)
        } else {
            prev_grapheme(&rope, head)
        };
        let new_anchor = if select { anchor } else { next };
        self.set_selection_endpoints(new_anchor, next, cx);
    }

    fn move_word(&mut self, forward: bool, select: bool, cx: &mut Context<Self>) {
        let (anchor, head) = self.selection_endpoints(cx);
        let text = self.input.read(cx).value().to_string();
        let next = if forward {
            next_word_boundary(&text, head)
        } else {
            prev_word_boundary(&text, head)
        };
        let new_anchor = if select { anchor } else { next };
        self.set_selection_endpoints(new_anchor, next, cx);
    }

    fn move_line_edge(&mut self, to_end: bool, select: bool, cx: &mut Context<Self>) {
        let (anchor, head) = self.selection_endpoints(cx);
        let rope = self.input.read(cx).text().clone();
        let row = rope.offset_to_point(head).row;
        let next = if to_end {
            rope.line_end_offset(row)
        } else {
            rope.line_start_offset(row)
        };
        let new_anchor = if select { anchor } else { next };
        self.set_selection_endpoints(new_anchor, next, cx);
    }

    fn move_document_edge(&mut self, to_end: bool, select: bool, cx: &mut Context<Self>) {
        let (anchor, _) = self.selection_endpoints(cx);
        let next = if to_end {
            self.input.read(cx).text().len()
        } else {
            0
        };
        let new_anchor = if select { anchor } else { next };
        self.set_selection_endpoints(new_anchor, next, cx);
    }

    fn move_by_rows(&mut self, delta_rows: isize, select: bool, cx: &mut Context<Self>) {
        let (anchor, head) = self.selection_endpoints(cx);
        let rope = self.input.read(cx).text().clone();
        let pt = rope.offset_to_point(head);
        let max_row = rope.lines_len().saturating_sub(1);
        let target_row = (pt.row as isize + delta_rows).clamp(0, max_row as isize) as usize;
        let start = rope.line_start_offset(target_row);
        let end = rope.line_end_offset(target_row);
        let col = head.saturating_sub(rope.line_start_offset(pt.row));
        let mut offset = (start + col).min(end);
        while offset > start && !rope.is_char_boundary(offset) {
            offset -= 1;
        }
        let new_anchor = if select { anchor } else { offset };
        self.set_selection_endpoints(new_anchor, offset, cx);
    }

    fn move_page(&mut self, down: bool, select: bool, cx: &mut Context<Self>) {
        let viewport_h = f32::from(self.scroll.bounds().size.height).max(200.);
        let row_h = (f32::from(self.font_size) * LINE_HEIGHT_RATIO).max(16.);
        let page_rows = ((viewport_h / row_h).floor() as isize).max(1);
        self.move_by_rows(if down { page_rows } else { -page_rows }, select, cx);
    }

    fn move_vertical(&mut self, down: bool, select: bool, cx: &mut Context<Self>) {
        let (anchor, head) = self.selection_endpoints(cx);
        let next = self.leaf_of(head).and_then(|(key, idx)| {
            let geom = self.geometry.borrow();
            let leaf = geom.get(&key)?;
            let pt = leaf.position_for_caret(Caret {
                index: idx,
                affinity: self.caret_affinity,
            });
            let bounds = leaf.bounds();
            let lh = leaf.line_height().max(px(16.));
            // If soft-wrapped within the same leaf, step to the next/prev visual row inside it.
            let within_leaf = if down {
                pt.y + lh + px(2.) < bounds.bottom()
            } else {
                pt.y - lh >= bounds.top() - px(1.)
            };
            if within_leaf {
                let target_y = if down {
                    pt.y + lh + px(2.)
                } else {
                    pt.y - lh * 0.5
                };
                let index = leaf.index_for_position(point(pt.x, target_y));
                let (_, map) = self.leaf_maps.iter().find(|(k, _)| *k == key)?;
                return map.get(index).or_else(|| map.last()).copied();
            }
            // Otherwise step to the adjacent projected leaf so tall headings never skip blank lines.
            // Step between lines by their text leaves, never into a hanging
            // prefix column of the same or the next line.
            let key = key & !PREFIX_LEAF;
            let lines = self.leaf_maps.iter().filter(|(k, _)| k & PREFIX_LEAF == 0);
            let pos = lines.clone().position(|(k, _)| *k == key)?;
            let next_pos = if down { pos + 1 } else { pos.checked_sub(1)? };
            let (next_key, next_map) = lines.clone().nth(next_pos)?;
            if let Some(next_leaf) = geom.get(next_key) {
                let nb = next_leaf.bounds();
                let target_y = if down {
                    nb.top() + px(2.)
                } else {
                    (nb.bottom() - px(2.)).max(nb.top())
                };
                let index = next_leaf.index_for_position(point(pt.x, target_y));
                return next_map.get(index).or_else(|| next_map.last()).copied();
            }
            next_map.first().copied()
        });
        if let Some(next) = next {
            let new_anchor = if select { anchor } else { next };
            self.set_selection_endpoints(new_anchor, next, cx);
        } else {
            self.move_by_rows(if down { 1 } else { -1 }, select, cx);
        }
    }

    fn copy_selection(&self, cx: &mut Context<Self>) {
        let (anchor, head) = self.selection_endpoints(cx);
        let range = anchor.min(head)..anchor.max(head);
        if range.is_empty() {
            return;
        }
        let exact = self.input.read(cx).text().slice(range).to_string();
        cx.write_to_clipboard(ClipboardItem::new_string(exact));
    }
}

fn next_grapheme(rope: &Rope, offset: usize) -> usize {
    use unicode_segmentation::UnicodeSegmentation as _;
    let len = rope.len();
    if offset >= len {
        return len;
    }
    let end = (offset + 64).min(len);
    let mut slice_end = end;
    while slice_end < len && !rope.is_char_boundary(slice_end) {
        slice_end += 1;
    }
    let chunk = rope.slice(offset..slice_end).to_string();
    if let Some(g) = chunk.graphemes(true).next() {
        offset + g.len()
    } else {
        len
    }
}

fn prev_grapheme(rope: &Rope, offset: usize) -> usize {
    use unicode_segmentation::UnicodeSegmentation as _;
    if offset == 0 {
        return 0;
    }
    let mut slice_start = offset.saturating_sub(64);
    while slice_start > 0 && !rope.is_char_boundary(slice_start) {
        slice_start -= 1;
    }
    let chunk = rope.slice(slice_start..offset).to_string();
    if let Some((idx, _)) = chunk.grapheme_indices(true).next_back() {
        slice_start + idx
    } else {
        0
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn next_word_boundary(text: &str, offset: usize) -> usize {
    let mut idx = offset.min(text.len());
    while idx < text.len() && !text.is_char_boundary(idx) {
        idx += 1;
    }
    let mut chars = text[idx..].char_indices().peekable();
    while let Some(&(_, c)) = chars.peek() {
        if is_word_char(c) {
            break;
        }
        chars.next();
    }
    while let Some(&(rel, c)) = chars.peek() {
        if !is_word_char(c) {
            return idx + rel;
        }
        chars.next();
    }
    text.len()
}

fn prev_word_boundary(text: &str, offset: usize) -> usize {
    let mut idx = offset.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    let mut chars = text[..idx].char_indices().rev().peekable();
    while let Some(&(_, c)) = chars.peek() {
        if is_word_char(c) {
            break;
        }
        chars.next();
    }
    let mut boundary = 0;
    while let Some(&(pos, c)) = chars.peek() {
        if !is_word_char(c) {
            return boundary;
        }
        boundary = pos;
        chars.next();
    }
    boundary
}

/// Whether the text of `chunks` holds a CRLF, also one split between chunks.
/// Reads the note in place: Enter must not copy it (#3564).
fn has_crlf<'a>(chunks: impl IntoIterator<Item = &'a str>) -> bool {
    let mut after_cr = false;
    chunks.into_iter().any(|chunk| {
        let split = after_cr && chunk.starts_with('\n');
        if !chunk.is_empty() {
            after_cr = chunk.ends_with('\r');
        }
        split || chunk.contains("\r\n")
    })
}

fn clip_to_line(range: &Range<usize>, line_start: usize, line_end: usize) -> Option<Range<usize>> {
    let s = range.start.max(line_start);
    let e = range.end.min(line_end);
    (s < e).then(|| (s - line_start)..(e - line_start))
}

fn opaque_over(bg: Hsla, fg: Hsla) -> Hsla {
    if fg.a >= 0.999 {
        fg
    } else {
        bg.blend(fg)
    }
}

/// Foreground colours for a run the projection marked with
/// [`gpui_base::text::gradient_run_color`] (#4160): one range per letter in
/// its step of the theme's bold gradient, as the Reader paints it. The colour
/// is a paint-time override, so the bold font run and its shaping stay one.
/// Without a gradient slot the run keeps the ordinary text colour: the
/// sentinel is transparent and must never reach the canvas.
fn push_gradient_letters(
    markers: &mut Vec<(Range<usize>, Hsla)>,
    run: &str,
    rel_start: usize,
    line_start: usize,
    gradient: Option<gpui_base::text::Gradient>,
    letters: &gpui_base::text::LetterGradient,
    background_color: Hsla,
) {
    let Some(gradient) = gradient else {
        return;
    };
    for (offset, ch) in run.char_indices() {
        let start = rel_start + offset;
        let t = letters.t_at(line_start + start).unwrap_or(0.);
        markers.push((
            start..start + ch.len_utf8(),
            opaque_over(background_color, gradient.color_at(t)),
        ));
    }
}

/// The display lines of `projection`, read from its persistent Rope when it
/// has one: a projection keeps its predecessor's nodes across an edit, and
/// `text()` would copy the whole display into one string on every repaint.
fn display_lines(projection: &dyn SourceProjection) -> Vec<String> {
    let Some(rope) = projection.display_rope() else {
        return projection.text().split('\n').map(str::to_owned).collect();
    };
    let mut lines = vec![String::new()];
    for chunk in rope.chunks() {
        let mut parts = chunk.split('\n');
        if let (Some(line), Some(first)) = (lines.last_mut(), parts.next()) {
            line.push_str(first);
        }
        lines.extend(parts.map(str::to_owned));
    }
    lines
}

#[allow(clippy::too_many_arguments)]
fn build_display_items(
    source_text: &Rope,
    projection: Option<&dyn SourceProjection>,
    block_renderer: Option<&BlockRenderer>,
    text_width: Pixels,
    background_color: Hsla,
    spelling_ranges: &[Range<usize>],
    window: &mut Window,
    cx: &mut App,
) -> Vec<DisplayItem> {
    if let Some(proj) = projection {
        let lines = display_lines(proj);
        let styles = proj.styles();
        let scales = proj.line_scales();
        let proj_markers = proj.markers();
        let blocks: &[ProjectionBlock] = if block_renderer.is_some() {
            proj.blocks()
        } else {
            &[]
        };
        let decorations = proj.decorations();
        // Bold gradient (#3154, #4160): the projection gives eligible bold the
        // transparent `gradient_run_color`, so the host colours those letters
        // itself; blended over the canvas they would vanish.
        let bold_spans: Vec<Range<usize>> = decorations
            .map(|deco| deco.bold.iter().map(|r| r.start.0..r.end.0).collect())
            .unwrap_or_default();
        let bold_gradient = decorations.and_then(|deco| deco.slots.bold);
        let projected_text;
        let bold_letters = match proj.display_rope() {
            Some(rope) => gpui_base::text::LetterGradient::from_rope(rope, &bold_spans),
            None => {
                projected_text = if bold_spans.is_empty() {
                    String::new()
                } else {
                    proj.text().to_owned()
                };
                gpui_base::text::LetterGradient::new(&projected_text, &bold_spans)
            }
        };

        // Pre-map projection markers to projected byte ranges.
        let mut formatting_marks: Vec<(Range<usize>, Hsla)> = Vec::new();
        let mut overlay_defs: Vec<(Range<usize>, Range<SourceByte>, MarkerKind)> = Vec::new();
        for m in proj_markers {
            let Some(p_start) = proj.to_projected(m.range.start, ConcealBias::Left) else {
                continue;
            };
            let Some(p_end) = proj.to_projected(m.range.end, ConcealBias::Right) else {
                continue;
            };
            if p_start.0 >= p_end.0 {
                continue;
            }
            match &m.kind {
                MarkerKind::FormattingMark { color } => {
                    formatting_marks.push((p_start.0..p_end.0, *color));
                }
                MarkerKind::Task { .. }
                | MarkerKind::Quote { .. }
                | MarkerKind::Bullet { .. }
                | MarkerKind::Rule => {
                    if !proj.marker_scope_is_raw(&m.scope) {
                        overlay_defs.push((p_start.0..p_end.0, m.range.clone(), m.kind.clone()));
                    }
                }
                MarkerKind::CodeBlock => {}
            }
        }

        // Pre-map spelling source ranges to projected byte ranges.
        let mut projected_spelling: Vec<Range<usize>> = Vec::new();
        for sr in spelling_ranges {
            if let (Some(ps), Some(pe)) = (
                proj.to_projected(SourceByte(sr.start), ConcealBias::Left),
                proj.to_projected(SourceByte(sr.end), ConcealBias::Right),
            ) {
                if ps.0 < pe.0 {
                    projected_spelling.push(ps.0..pe.0);
                }
            }
        }

        // Each line looks only at the ranges that touch it (#3564).
        let mut next_start = 0usize;
        let line_starts: Vec<usize> = lines
            .iter()
            .map(|line| {
                let start = next_start;
                next_start += line.len() + 1;
                start
            })
            .collect();
        let projected = |ranges: &[Range<ProjectedByte>]| {
            LineHits::new(&line_starts, ranges.iter().map(|r| r.start.0..r.end.0))
        };
        let style_hits = LineHits::new(
            &line_starts,
            styles.iter().map(|s| s.range.start.0..s.range.end.0),
        );
        let mark_hits = LineHits::new(&line_starts, formatting_marks.iter().map(|m| m.0.clone()));
        let overlay_hits = LineHits::new(&line_starts, overlay_defs.iter().map(|o| o.0.clone()));
        let spelling_hits = LineHits::new(&line_starts, projected_spelling.iter().cloned());
        let decoration_hits = decorations.map(|deco| {
            (
                projected(&deco.tags),
                projected(&deco.links),
                projected(&deco.checked_tasks),
            )
        });

        let mut items = Vec::new();
        let mut line_start = 0usize;
        let mut block_idx = 0usize;
        let mut prev_was_quote = false;

        for (ix, line) in lines.iter().enumerate() {
            let line = line.as_str();
            let line_end = line_start + line.len();

            while block_idx < blocks.len() && blocks[block_idx].lines.end <= ix {
                block_idx += 1;
            }
            if let Some(block) = blocks.get(block_idx) {
                if block.lines.contains(&ix) {
                    if ix == block.lines.start {
                        if let Some(renderer) = block_renderer {
                            let src_start = block.source.start.0.min(source_text.len());
                            let src_end = block.source.end.0.min(source_text.len());
                            // Only the block's own bytes are copied out of the Rope.
                            let block_src = if src_start <= src_end
                                && source_text.is_char_boundary(src_start)
                                && source_text.is_char_boundary(src_end)
                            {
                                source_text.slice(src_start..src_end).to_string()
                            } else {
                                String::new()
                            };
                            let element = renderer(block, &block_src, text_width, window, cx);
                            items.push(DisplayItem::RenderedBlock {
                                key: block.key,
                                source: src_start..src_end,
                                element,
                            });
                        }
                    }
                    prev_was_quote = false;
                    line_start = line_end + 1;
                    continue;
                }
            }

            // A line whose wrapped rows hang under its text (a list item, a
            // quote) lays its prefix out in its own column, so every wrapped
            // row of the text starts at the same x (#1641, #4007).
            let full_line = line;
            let full_start = line_start;
            let prefix = line_indent(proj.line_indents(), ix);
            let parts: Vec<(usize, usize)> =
                if prefix > 0 && prefix < line.len() && line.is_char_boundary(prefix) {
                    vec![(0, prefix), (prefix, line.len())]
                } else {
                    vec![(0, line.len())]
                };
            let row_key = ix as u64 + 1;
            let mut last_part_quote = false;
            let mut prefix_leaf: Option<Box<ProjectedLeaf>> = None;
            for (lo, hi) in parts {
                let line = &full_line[lo..hi];
                let line_start = full_start + lo;
                let line_end = line_start + line.len();
                let key = if hi < full_line.len() {
                    row_key | PREFIX_LEAF
                } else {
                    row_key
                };

                // A projected byte inside a multi-byte glyph has no source byte: it
                // takes the source of the byte before it, never its own projected
                // offset, which would stretch this leaf over unrelated source.
                let source_map = |bias| {
                    let mut last = None;
                    (0..=line.len())
                        .map(|b| {
                            let source = proj
                                .to_source(ProjectedByte(line_start + b), bias)
                                .map(|s| s.0)
                                .or(last)
                                .unwrap_or_else(|| {
                                    proj.to_source(ProjectedByte(line_start), ConcealBias::Left)
                                        .map_or(0, |s| s.0)
                                });
                            last = Some(source);
                            source
                        })
                        .collect::<Vec<usize>>()
                };
                let map = source_map(ConcealBias::Left);
                let place = source_map(ConcealBias::Right);

                let mut paragraph = Paragraph::default();
                let mut markers = Vec::new();
                let mut pos = 0usize;
                for style in style_hits.on(ix).map(|at| &styles[at]) {
                    let s_start = style.range.start.0.max(line_start);
                    let s_end = style.range.end.0.min(line_end);
                    if s_start >= s_end {
                        continue;
                    }
                    let rel_start = s_start - line_start;
                    let rel_end = s_end - line_start;
                    if rel_start > pos {
                        paragraph.push(InlineNode::new(line[pos..rel_start].to_owned()));
                    }
                    if rel_end > rel_start {
                        let run = line[rel_start..rel_end].to_owned();
                        let run_len = run.len();
                        let mut mark = TextMark::default();
                        if style.bold {
                            mark = mark.bold();
                        }
                        if style.italic {
                            mark = mark.italic();
                        }
                        if style.strikethrough {
                            mark = mark.strikethrough();
                        }
                        if style.font_family.is_some() {
                            mark = mark.code();
                        }
                        match style.color {
                            Some(color) if color == gpui_base::text::gradient_run_color() => {
                                push_gradient_letters(
                                    &mut markers,
                                    &run,
                                    rel_start,
                                    line_start,
                                    bold_gradient,
                                    &bold_letters,
                                    background_color,
                                );
                            }
                            Some(color) => {
                                markers.push((
                                    rel_start..rel_end,
                                    opaque_over(background_color, color),
                                ));
                            }
                            None => {}
                        }
                        paragraph.push(InlineNode::new(run).marks(vec![(0..run_len, mark)]));
                        pos = rel_end;
                    }
                }
                if pos < line.len() {
                    paragraph.push(InlineNode::new(line[pos..].to_owned()));
                }
                if line.is_empty() {
                    paragraph.push(InlineNode::new(String::new()));
                }

                // Apply FormattingMark colors after style colors so syntax marks win.
                for (range, color) in mark_hits.on(ix).map(|at| &formatting_marks[at]) {
                    if let Some(rel) = clip_to_line(range, line_start, line_end) {
                        markers.push((rel, opaque_over(background_color, *color)));
                    }
                }

                let mut line_overlays = Vec::new();
                let mut has_quote = false;
                for (range, src_range, kind) in overlay_hits.on(ix).map(|at| &overlay_defs[at]) {
                    if let Some(rel) = clip_to_line(range, line_start, line_end) {
                        let is_quote = matches!(kind, MarkerKind::Quote { .. });
                        if is_quote {
                            has_quote = true;
                        }
                        // Hide raw marker glyphs behind painted widget/ornament using opaque background.
                        markers.push((rel.clone(), background_color));
                        line_overlays.push(OverlayMarker {
                            leaf_key: key,
                            leaf_range: rel,
                            source_range: src_range.clone(),
                            kind: kind.clone(),
                            is_first_quote_line: is_quote && !prev_was_quote,
                            body_key: row_key,
                        });
                    }
                }
                last_part_quote |= has_quote;

                let mut tag_ranges = Vec::new();
                let mut link_ranges = Vec::new();
                let mut heading_rule = false;
                if let (Some(deco), Some((tags, links, checked))) = (decorations, &decoration_hits)
                {
                    for r in tags.on(ix).map(|at| &deco.tags[at]) {
                        if let Some(rel) = clip_to_line(&(r.start.0..r.end.0), line_start, line_end)
                        {
                            tag_ranges.push(rel);
                        }
                    }
                    for r in links.on(ix).map(|at| &deco.links[at]) {
                        if let Some(rel) = clip_to_line(&(r.start.0..r.end.0), line_start, line_end)
                        {
                            link_ranges.push(rel);
                        }
                    }
                    if let Some(task_box) = deco.slots.task_box {
                        for r in checked.on(ix).map(|at| &deco.checked_tasks[at]) {
                            if let Some(rel) =
                                clip_to_line(&(r.start.0..r.end.0), line_start, line_end)
                            {
                                markers.push((rel, task_box.checked_text));
                            }
                        }
                    }
                    heading_rule =
                        hi == full_line.len() && deco.heading_rule_lines.binary_search(&ix).is_ok();
                }

                let mut line_spelling = Vec::new();
                for r in spelling_hits.on(ix).map(|at| &projected_spelling[at]) {
                    if let Some(rel) = clip_to_line(r, line_start, line_end) {
                        line_spelling.push(rel);
                    }
                }

                let scale = line_scale(scales, ix);
                let hang_bytes = if lo == 0 {
                    line_hang(scales, ix).min(line.len())
                } else {
                    0
                };
                let hang_prefix = if hang_bytes > 0 && line.is_char_boundary(hang_bytes) {
                    line[..hang_bytes].to_owned()
                } else {
                    String::new()
                };

                let leaf = Box::new(ProjectedLeaf {
                    key,
                    block: BlockNode::Paragraph(paragraph.with_leaf_key(key)),
                    map,
                    place,
                    markers,
                    scale,
                    hang_bytes,
                    hang_prefix,
                    overlay_markers: line_overlays,
                    tag_ranges,
                    link_ranges,
                    spelling_ranges: line_spelling,
                    heading_rule,
                    prefix: prefix_leaf.take(),
                    column_text: (key & PREFIX_LEAF != 0).then(|| line.to_owned()),
                });
                if key & PREFIX_LEAF != 0 {
                    prefix_leaf = Some(leaf);
                } else {
                    items.push(DisplayItem::Leaf(leaf));
                }
            }
            prev_was_quote = last_part_quote;
            line_start = full_start + full_line.len() + 1;
        }
        return items;
    }

    // Fallback: exact source lines (1:1 byte map) when no projection is active yet.
    let mut items = Vec::new();
    let mut line_start = 0usize;
    let source_text = source_text.to_string();
    for (ix, line) in source_text.split('\n').enumerate() {
        let line_end = line_start + line.len();
        let map: Vec<usize> = (line_start..=line_end).collect();
        let key = ix as u64 + 1;
        let mut paragraph = Paragraph::default();
        paragraph.push(InlineNode::new(line.to_owned()));
        let mut line_spelling = Vec::new();
        for r in spelling_ranges {
            if let Some(rel) = clip_to_line(r, line_start, line_end) {
                line_spelling.push(rel);
            }
        }
        items.push(DisplayItem::Leaf(Box::new(ProjectedLeaf {
            key,
            block: BlockNode::Paragraph(paragraph.with_leaf_key(key)),
            place: map.clone(),
            map,
            markers: Vec::new(),
            scale: 1.,
            hang_bytes: 0,
            hang_prefix: String::new(),
            overlay_markers: Vec::new(),
            tag_ranges: Vec::new(),
            link_ranges: Vec::new(),
            spelling_ranges: line_spelling,
            heading_rule: false,
            prefix: None,
            column_text: None,
        })));
        line_start = line_end + 1;
    }
    items
}

impl EntityInputHandler for LivePreviewHost {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let rope = self.input.read(cx).text().clone();
        let start = rope.offset_utf16_to_offset(range_utf16.start);
        let end = rope.offset_utf16_to_offset(range_utf16.end);
        *adjusted_range =
            Some(rope.offset_to_offset_utf16(start)..rope.offset_to_offset_utf16(end));
        Some(rope.slice(start..end).to_string())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let state = self.input.read(cx);
        let range = state.selected_range();
        let rope = state.text();
        Some(UTF16Selection {
            range: rope.offset_to_offset_utf16(range.start)..rope.offset_to_offset_utf16(range.end),
            reversed: state.is_selection_reversed(),
        })
    }

    fn marked_text_range(&self, _: &mut Window, cx: &mut Context<Self>) -> Option<Range<usize>> {
        let range = self.marked_range.as_ref()?;
        let rope = self.input.read(cx).text();
        Some(rope.offset_to_offset_utf16(range.start)..rope.offset_to_offset_utf16(range.end))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = match range_utf16 {
            Some(r) => {
                let rope = self.input.read(cx).text();
                rope.offset_utf16_to_offset(r.start)..rope.offset_utf16_to_offset(r.end)
            }
            None => self
                .marked_range
                .take()
                .unwrap_or_else(|| self.input.read(cx).selected_range()),
        };
        self.marked_range = None;
        let is_single_typing = new_text.chars().count() == 1;
        self.apply_edit(range, new_text, is_single_typing, window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = match range_utf16 {
            Some(r) => {
                let rope = self.input.read(cx).text();
                rope.offset_utf16_to_offset(r.start)..rope.offset_utf16_to_offset(r.end)
            }
            None => self
                .marked_range
                .clone()
                .unwrap_or_else(|| self.input.read(cx).selected_range()),
        };
        let mark_start = range.start;
        self.apply_edit(range, new_text, false, window, cx);
        let mark_end = mark_start + new_text.len();
        self.marked_range = if new_text.is_empty() {
            None
        } else {
            Some(mark_start..mark_end)
        };
        if let Some(sel) = new_selected_range_utf16 {
            let rope = self.input.read(cx).text().clone();
            let base = rope.offset_to_offset_utf16(mark_start);
            let s = rope.offset_utf16_to_offset(base + sel.start);
            let e = rope.offset_utf16_to_offset(base + sel.end);
            self.set_selection_endpoints(s, e, cx);
        }
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let source = self
            .input
            .read(cx)
            .text()
            .offset_utf16_to_offset(range_utf16.start);
        let (key, index) = self.leaf_of(source)?;
        let geom = self.geometry.borrow();
        let leaf = geom.get(&key)?;
        Some(Bounds::new(
            leaf.position_for_index(index),
            size(px(2.), leaf.line_height()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        let source = self.source_at(point)?;
        Some(self.input.read(cx).text().offset_to_offset_utf16(source))
    }
}

/// A painted text insertion point or the start of a collapsed block.
pub enum SourceHit {
    Text(usize),
    Block(usize),
}

/// Typewriter mode in Live Preview (#1643, #4007).
#[derive(Default)]
struct Typewriter {
    on: bool,
    /// A wheel or requested scroll owns the view until the caret or the
    /// source changes.
    paused: bool,
    /// The next prepaint adopts the current caret without moving the view.
    hold: bool,
    /// The source revision and caret the last prepaint followed.
    last: Option<(SourceStamp, usize)>,
    /// The caret's offset below the top of its row in the last prepaint, by
    /// leaf key and caret index: the estimate for a caret inside a wrapped
    /// paragraph before this frame's text is laid out.
    caret_dy: Option<(u64, usize, Pixels)>,
}

/// The first visible row of a frame: the source byte that starts it, where
/// it was drawn (below the viewport top) and the scroll it was drawn at.
/// The next frame of the same source revision, unscrolled since, draws that
/// byte at the same place, so rows above the view that change height (a
/// projection adopted after a raw frame, a rewrap) never move the view, as
/// the native input's scroll anchor did (#4007).
#[derive(Clone, Copy)]
struct ViewAnchor {
    stamp: SourceStamp,
    source: usize,
    top: Pixels,
    scroll_y: Pixels,
}

/// This frame's row holding the anchor's byte, laid out before prepaint.
struct AnchorRow {
    anchor: ViewAnchor,
    layout: Rc<Cell<Option<LayoutId>>>,
}

/// The caret's row in this frame, for typewriter centring before the rows
/// are prepainted.
#[derive(Clone)]
struct CaretRow {
    layout: Rc<Cell<Option<LayoutId>>>,
    /// The caret's text leaf and index; `None` in a rendered block.
    leaf: Option<(u64, usize)>,
    line_height: Pixels,
    key: (SourceStamp, usize),
}

/// Whether `next` keeps every byte of `previous` before `at`: the edit
/// between them starts at or after `at`, or, without a recorded edit (a
/// reset), the two prefixes are equal.
fn unchanged_before(previous: &SourceText, next: &SourceText, at: usize) -> bool {
    if let Some(edit) = next.edit_since(previous.id()) {
        return edit.old.start >= at;
    }
    let (old, new) = (previous.rope(), next.rope());
    at <= old.len()
        && at <= new.len()
        && old.is_char_boundary(at)
        && new.is_char_boundary(at)
        && old.slice(..at) == new.slice(..at)
}

/// The rendered block drawing source byte `at`, if any.
fn block_at(blocks: &[(Range<usize>, Bounds<Pixels>)], at: usize) -> Option<Bounds<Pixels>> {
    blocks
        .iter()
        .find(|(source, _)| source.start <= at && at < source.end)
        .or_else(|| blocks.iter().find(|(source, _)| source.end == at))
        .map(|(_, bounds)| *bounds)
}

/// A row of the host's flow that reports its layout: the caret's row
/// (its layout id, read before prepaint) or a rendered block (its bounds
/// and source, recorded in prepaint).
struct RowProbe {
    child: AnyElement,
    layout: Option<Rc<Cell<Option<LayoutId>>>>,
    block: Option<(Range<usize>, BlockGeometries)>,
}

impl Element for RowProbe {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let id = self.child.request_layout(window, cx);
        if let Some(layout) = &self.layout {
            layout.set(Some(id));
        }
        (id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some((source, blocks)) = &self.block {
            blocks.borrow_mut().push((source.clone(), bounds));
        }
        self.child.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
    }
}

struct HostCanvas {
    entity: Entity<LivePreviewHost>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    scroll_caret_into_view: Rc<Cell<bool>>,
    pending_top_line: Rc<Cell<Option<usize>>>,
    view_anchor: Rc<Cell<Option<ViewAnchor>>>,
    anchor_row: Option<AnchorRow>,
    child: AnyElement,
    decorations: HashMap<u64, Vec<(Range<usize>, Hsla)>>,
    geometry: Geometries,
    block_geometry: BlockGeometries,
    typewriter: Rc<RefCell<Typewriter>>,
    caret_row: Option<CaretRow>,
    task_hitboxes: TaskHitboxes,
    caret: Option<(u64, Caret)>,
    caret_color: Hsla,
    marker_color: Hsla,
    overlay_markers: Vec<OverlayMarker>,
    tag_paints: Vec<LeafRangePaint>,
    link_paints: Vec<LeafRangePaint>,
    spelling_paints: Vec<LeafRangePaint>,
    spelling_color: Hsla,
    heading_rule_keys: Vec<u64>,
    theme_decorations: Option<ProjectionDecorations>,
}

impl HostCanvas {
    /// Whether typewriter centres the caret this frame; its row when so.
    fn typewriter_follows(&self) -> Option<CaretRow> {
        let row = self.caret_row.as_ref()?;
        let mut typewriter = self.typewriter.borrow_mut();
        if !typewriter.on {
            return None;
        }
        if std::mem::take(&mut typewriter.hold) {
            typewriter.paused = true;
            return None;
        }
        if typewriter.last != Some(row.key) {
            typewriter.paused = false;
        }
        (!typewriter.paused).then(|| row.clone())
    }

    /// Set the scroll that puts the caret row's middle at the viewport's,
    /// estimated from this frame's row layout. Returns the extra offset for
    /// this frame's prepaint and the row top it was measured at.
    fn centre_caret_row(&self, row: &CaretRow, window: &mut Window) -> (Pixels, Option<Pixels>) {
        let Some(layout) = row.layout.get() else {
            return (px(0.), None);
        };
        let row_top = window.layout_bounds(layout).top();
        let dy = match (row.leaf, self.typewriter.borrow().caret_dy) {
            (Some((key, index)), Some((dy_key, dy_index, dy)))
                if (key, index) == (dy_key, dy_index) =>
            {
                dy
            }
            (Some((key, index)), _) => self.geometry.borrow().get(&key).map_or(px(0.), |leaf| {
                leaf.position_for_caret(Caret {
                    index,
                    affinity: CaretAffinity::Downstream,
                })
                .y - leaf.bounds().top()
            }),
            (None, _) => px(0.),
        };
        let delta = self.scroll.bounds().center().y - (row_top + dy + row.line_height / 2.);
        (self.scroll_by(delta), Some(row_top))
    }

    /// Correct the estimate with the prepainted caret; a remaining error
    /// (a rewrap moved the caret inside its paragraph) is fixed next frame.
    fn settle_typewriter(&self, row: &CaretRow, row_top: Pixels, window: &mut Window) {
        let caret = match row.leaf {
            Some((key, index)) => {
                let geom = self.geometry.borrow();
                let Some(leaf) = geom.get(&key) else {
                    return;
                };
                let top = leaf
                    .position_for_caret(Caret {
                        index,
                        affinity: CaretAffinity::Downstream,
                    })
                    .y;
                self.typewriter.borrow_mut().caret_dy = Some((key, index, top - row_top));
                top + leaf.line_height() / 2.
            }
            None => row_top + row.line_height / 2.,
        };
        if self.scroll_by(self.scroll.bounds().center().y - caret) != px(0.) {
            window.refresh();
        }
    }

    /// Hold the last frame's first visible row: scroll so its row starts
    /// where it did, estimated from this frame's row layout. Returns the
    /// extra offset for this frame's prepaint, or `None` when this frame
    /// does not anchor (an edit, a scroll, a requested top line).
    fn hold_anchor(&self, window: &mut Window) -> Option<(ViewAnchor, Pixels)> {
        let row = self.anchor_row.as_ref()?;
        if self.pending_top_line.get().is_some()
            || (self.scroll.offset().y - row.anchor.scroll_y).abs() > px(0.5)
        {
            return None;
        }
        let top = window.layout_bounds(row.layout.get()?).top() - self.scroll.bounds().top();
        Some((row.anchor, self.scroll_by(row.anchor.top - top)))
    }

    /// Where source byte `source` is drawn in this frame's prepaint, below
    /// the viewport top.
    fn drawn_top(&self, source: usize, cx: &App) -> Option<Pixels> {
        let (key, index) = self.entity.read(cx).leaf_of(source)?;
        let top = self
            .geometry
            .borrow()
            .get(&key)?
            .position_for_index(index)
            .y;
        Some(top - self.scroll.bounds().top())
    }

    /// The first visible text row after this frame's prepaint, drawn while
    /// the scroll was `drawn_at`: the anchor the next frame holds.
    fn first_visible(&self, drawn_at: Pixels, cx: &App) -> Option<ViewAnchor> {
        let shift = self.scroll.offset().y - drawn_at;
        let view_top = self.scroll.bounds().top();
        let geom = self.geometry.borrow();
        let (key, leaf) = geom
            .iter()
            .filter(|(key, leaf)| {
                *key & PREFIX_LEAF == 0 && leaf.bounds().bottom() + shift > view_top
            })
            .min_by(|a, b| {
                a.1.bounds()
                    .top()
                    .partial_cmp(&b.1.bounds().top())
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.0.cmp(b.0))
            })?;
        let host = self.entity.read(cx);
        let (_, map) = host.leaf_maps.iter().find(|(k, _)| k == key)?;
        Some(ViewAnchor {
            stamp: host.input.read(cx).source_stamp(),
            source: *map.first()?,
            top: leaf.position_for_index(0).y + shift - view_top,
            scroll_y: self.scroll.offset().y,
        })
    }

    /// Scroll the content down by `delta` within the extent; the applied
    /// change, zero under half a pixel.
    fn scroll_by(&self, delta: Pixels) -> Pixels {
        let offset = self.scroll.offset();
        let max_y = self.scroll.max_offset().y.max(px(0.));
        let new_y = (offset.y + delta).min(px(0.)).max(-max_y);
        if (new_y - offset.y).abs() <= px(0.5) {
            return px(0.);
        }
        self.scroll.set_offset(point(offset.x, new_y));
        new_y - offset.y
    }
}

fn paint_checkmark(bounds: Bounds<Pixels>, color: Hsla, window: &mut Window) {
    let w = bounds.size.width;
    let h = bounds.size.height;
    let mut path = PathBuilder::stroke(px(2.));
    path.move_to(point(bounds.left() + w * 0.22, bounds.top() + h * 0.52));
    path.line_to(point(bounds.left() + w * 0.42, bounds.top() + h * 0.72));
    path.line_to(point(bounds.left() + w * 0.78, bounds.top() + h * 0.30));
    if let Ok(built) = path.build() {
        window.paint_path(built, color);
    }
}

impl Element for HostCanvas {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let follow = self.typewriter_follows();
        // Typewriter: move the view before the rows are prepainted, so the
        // frame that shows an edit or a caret move already has it centred.
        let (mut extra, row_top) = match &follow {
            Some(row) => self.centre_caret_row(row, window),
            None => (px(0.), None),
        };
        let held = if follow.is_none() {
            self.hold_anchor(window)
        } else {
            None
        };
        if let Some((_, by)) = held {
            extra = by;
        }
        self.block_geometry.borrow_mut().clear();
        let ((), collected) = collect_leaf_geometry(self.decorations.clone(), || {
            window.with_element_offset(point(px(0.), extra), |window| {
                self.child.prepaint(window, cx);
            });
        });
        *self.geometry.borrow_mut() = collected;
        let drawn_at = self.scroll.offset().y;
        if let (Some(row), Some(row_top)) = (&follow, row_top) {
            self.settle_typewriter(row, row_top + extra, window);
        }
        if let Some((anchor, _)) = held {
            // Correct the estimate with the prepainted row: the byte may
            // start a row of a longer leaf this frame.
            if let Some(top) = self.drawn_top(anchor.source, cx) {
                if self.scroll_by(anchor.top - top) != px(0.) {
                    window.refresh();
                }
            }
        }
        if let Some(row) = &self.caret_row {
            self.typewriter.borrow_mut().last = Some(row.key);
        }
        let geom = self.geometry.borrow();
        if follow.is_some() {
            // Typewriter replaces the requested top line and caret-follow.
            self.pending_top_line.take();
            self.scroll_caret_into_view.set(false);
        }
        if let Some(line) = self.pending_top_line.take() {
            // As in Source mode: the line's first row at the viewport top.
            let host = self.entity.read(cx);
            let rope = host.input.read(cx).text();
            let line = line.min(rope.lines_len().saturating_sub(1));
            let origin = host
                .leaf_of(rope.line_start_offset(line))
                .and_then(|(key, idx)| Some(geom.get(&key)?.position_for_index(idx)));
            if let Some(origin) = origin {
                let offset = self.scroll.offset();
                let max_y = self.scroll.max_offset().y.max(px(0.));
                let top = self.scroll.bounds().top();
                // The first rows sit inside the top padding: keep it visible.
                let new_y = if origin.y - offset.y - top <= VERTICAL_PADDING {
                    px(0.)
                } else {
                    (offset.y + top - origin.y).min(px(0.)).max(-max_y)
                };
                if (new_y - offset.y).abs() > px(0.5) {
                    self.scroll.set_offset(point(offset.x, new_y));
                    window.refresh();
                }
            }
        }
        if self.scroll_caret_into_view.replace(false) {
            if let Some((key, caret)) = self.caret {
                if let Some(leaf) = geom.get(&key) {
                    // Reveal the caret's whole row, as the native input does:
                    // a caret-high reveal scrolls by part of a row (#4007).
                    let origin = leaf.position_for_caret(caret);
                    let height = leaf.line_height().max(leaf.caret_height());
                    let viewport = self.scroll.bounds();
                    if viewport.size.height > px(0.) {
                        let margin = px(8.);
                        let delta_y = if origin.y + height > viewport.bottom() - margin {
                            (viewport.bottom() - margin) - (origin.y + height)
                        } else if origin.y < viewport.top() + margin {
                            (viewport.top() + margin) - origin.y
                        } else {
                            px(0.)
                        };
                        if delta_y != px(0.) {
                            let offset = self.scroll.offset();
                            let max_y = self.scroll.max_offset().y.max(px(0.));
                            let new_y = (offset.y + delta_y).min(px(0.)).max(-max_y);
                            if (new_y - offset.y).abs() > px(0.5) {
                                self.scroll.set_offset(point(offset.x, new_y));
                                window.refresh();
                            }
                        }
                    }
                }
            }
        }
        drop(geom);
        self.view_anchor.set(self.first_visible(drawn_at, cx));
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.handle_input(
            &self.focus,
            ElementInputHandler::new(bounds, self.entity.clone()),
            cx,
        );

        let down_entity = self.entity.clone();
        let hitboxes_for_click = self.task_hitboxes.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase != gpui::DispatchPhase::Bubble || !bounds.contains(&event.position) {
                return;
            }
            if event.button != MouseButton::Left {
                return;
            }
            // Plain click on a painted task checkbox emits MarkerClick without moving the caret.
            if event.click_count == 1
                && !event.modifiers.shift
                && !event.modifiers.control
                && !event.modifiers.platform
                && !event.modifiers.alt
            {
                let hit = hitboxes_for_click
                    .borrow()
                    .iter()
                    .find(|(rect, _, _)| rect.contains(&event.position))
                    .cloned();
                if let Some((_, range, kind)) = hit {
                    down_entity.update(cx, |this, cx| {
                        let stamp = this.input.read(cx).source_stamp();
                        cx.emit(MarkerClick { stamp, range, kind });
                    });
                    return;
                }
            }
            down_entity.update(cx, |this, cx| {
                this.focus.focus(window, cx);
                let block_press_offset = this.block_press.lock().ok().and_then(|mut slot| {
                    let press = (*slot)?;
                    if press.position == event.position {
                        *slot = None;
                        Some(press.offset.0)
                    } else {
                        None
                    }
                });
                if this.pointer_hold.is_none() {
                    this.pointer_hold = Some(this.current_active(cx));
                }
                // Double click selects the word, triple click the source line,
                // as the Source editor did before LivePreviewHost (#4162).
                // Block presses (table cells, collapsed blocks) keep their
                // exact-offset contract.
                if event.click_count >= 2 && !event.modifiers.shift && block_press_offset.is_none()
                {
                    if let Some(SourceHit::Text(at)) = this.source_hit(event.position) {
                        let stamp = this.input.read(cx).source_stamp();
                        cx.emit(SourceClick {
                            stamp,
                            offset: SourceByte(at),
                            event: event.clone(),
                        });
                        if let Some(range) = this.multi_click_range(at, event.click_count, cx) {
                            this.dragging = false;
                            this.set_selection_endpoints(range.start, range.end, cx);
                            return;
                        }
                    }
                }
                this.dragging = true;
                if let Some(at) = block_press_offset.or_else(|| this.source_at(event.position)) {
                    let stamp = this.input.read(cx).source_stamp();
                    cx.emit(SourceClick {
                        stamp,
                        offset: SourceByte(at),
                        event: event.clone(),
                    });
                    let anchor = if event.modifiers.shift {
                        this.selection_endpoints(cx).0
                    } else {
                        at
                    };
                    this.set_selection_endpoints(anchor, at, cx);
                }
            });
        });

        let move_entity = self.entity.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
            if phase != gpui::DispatchPhase::Capture
                || event.pressed_button != Some(MouseButton::Left)
            {
                return;
            }
            move_entity.update(cx, |this, cx| {
                if this.dragging {
                    if let Some(at) = this.source_at(event.position) {
                        let anchor = this.selection_endpoints(cx).0;
                        this.set_selection_endpoints(anchor, at, cx);
                    }
                }
            });
        });

        let up_entity = self.entity.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
            if phase != gpui::DispatchPhase::Capture || event.button != MouseButton::Left {
                return;
            }
            up_entity.update(cx, |this, cx| {
                if this.dragging || this.pointer_hold.is_some() {
                    this.dragging = false;
                    this.pointer_hold = None;
                    cx.notify();
                }
            });
        });

        // Paint background decorations (tag pills, link bands) behind text.
        {
            let geom = self.geometry.borrow();
            if let Some(deco) = &self.theme_decorations {
                if let Some(tag) = &deco.slots.tag {
                    for paint in &self.tag_paints {
                        if let Some(leaf) = geom.get(&paint.leaf_key) {
                            let start_pt = leaf.position_for_index(paint.leaf_range.start);
                            let end_pt = leaf.position_for_index(paint.leaf_range.end);
                            tag.paint(start_pt.x, end_pt.x, start_pt.y, leaf.line_height(), window);
                        }
                    }
                }
                if let Some(link_marker) = &deco.slots.link_marker {
                    for paint in &self.link_paints {
                        if let Some(leaf) = geom.get(&paint.leaf_key) {
                            let start_pt = leaf.position_for_index(paint.leaf_range.start);
                            let end_pt = leaf.position_for_index(paint.leaf_range.end);
                            link_marker.paint(
                                start_pt.x,
                                end_pt.x,
                                start_pt.y,
                                leaf.line_height(),
                                window,
                            );
                        }
                    }
                }
            }
        }

        self.child.paint(window, cx);

        // Paint foreground overlays: task checkboxes, quote bars/ornaments, bullets, rules,
        // heading rules, and spelling underlines.
        {
            let geom = self.geometry.borrow();
            let slots = self.theme_decorations.as_ref().map(|d| &d.slots);
            let mut hitboxes = self.task_hitboxes.borrow_mut();
            hitboxes.clear();

            for overlay in &self.overlay_markers {
                let Some(leaf) = geom.get(&overlay.leaf_key) else {
                    continue;
                };
                let start_pt = leaf.position_for_index(overlay.leaf_range.start);
                let end_pt = leaf.position_for_index(overlay.leaf_range.end);
                let lh = leaf.line_height().max(px(16.));
                let span_bounds = Bounds::from_corners(
                    point(start_pt.x, start_pt.y),
                    point(end_pt.x.max(start_pt.x + px(14.)), start_pt.y + lh),
                );
                match overlay.kind {
                    MarkerKind::Task { checked } => {
                        let task_box = slots.and_then(|s| s.task_box);
                        let box_size = task_box.map(|t| t.size).unwrap_or(px(15.)).min(lh);
                        let bx = span_bounds.left()
                            + ((span_bounds.size.width - box_size) / 2.).max(px(2.));
                        let by = span_bounds.top() + (lh - box_size) / 2.;
                        let rect = Bounds::new(point(bx, by), size(box_size, box_size));
                        if let Some(tb) = task_box {
                            let half = box_size / 2.;
                            window.paint_quad(quad(
                                rect,
                                tb.radius.min(half),
                                if checked {
                                    tb.checked_fill
                                } else {
                                    gpui::transparent_black()
                                },
                                Edges::all(if checked {
                                    px(0.)
                                } else {
                                    tb.border_width.min(half)
                                }),
                                tb.border,
                                BorderStyle::default(),
                            ));
                            if checked {
                                let check_color = hsla(0., 0., 0.08, 1.0);
                                paint_checkmark(rect, check_color, window);
                            }
                        } else {
                            let fill_color = if checked {
                                self.caret_color
                            } else {
                                gpui::transparent_black()
                            };
                            window.paint_quad(quad(
                                rect,
                                px(3.),
                                fill_color,
                                Edges::all(if checked { px(0.) } else { px(1.5) }),
                                self.marker_color,
                                BorderStyle::default(),
                            ));
                            if checked {
                                paint_checkmark(rect, hsla(0., 0., 1., 1.), window);
                            }
                        }
                        hitboxes.push((rect, overlay.source_range.clone(), overlay.kind.clone()));
                    }
                    MarkerKind::Quote { depth } => {
                        let quote_deco = slots.and_then(|s| s.blockquote);
                        let bar_color = quote_deco
                            .and_then(|q| q.border)
                            .unwrap_or(self.marker_color);
                        // One bar per row the quoted text takes, so a wrapped
                        // quote keeps its bars on every row (#1641, #4007).
                        let (top, rows, row_h) = match geom.get(&overlay.body_key) {
                            Some(body) => {
                                let row_h = body.line_height().max(px(1.));
                                let rows = (body.bounds().size.height / row_h).round().max(1.);
                                (body.bounds().top(), rows as usize, row_h)
                            }
                            None => (span_bounds.top(), 1, lh),
                        };
                        for row in 0..rows {
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(span_bounds.left(), top + row_h * row as f32),
                                    size(QUOTE_BAR_WIDTH, row_h),
                                ),
                                bar_color,
                            ));
                        }
                        if overlay.is_first_quote_line && depth == 1 {
                            if let Some(lead_mark) = quote_deco.and_then(|q| q.lead_mark) {
                                let mark_bounds = Bounds::new(
                                    point(span_bounds.left() + px(4.), span_bounds.top()),
                                    size((span_bounds.size.width - px(4.)).max(px(10.)), lh),
                                );
                                lead_mark.paint(mark_bounds, window);
                            }
                        }
                    }
                    MarkerKind::Bullet { .. } => {
                        let color = slots
                            .and_then(|s| s.list_marker)
                            .unwrap_or(self.marker_color);
                        let dot_size = px(5.);
                        let cx = span_bounds.left() + (span_bounds.size.width - dot_size) / 2.;
                        let cy = span_bounds.top() + (lh - dot_size) / 2.;
                        window.paint_quad(quad(
                            Bounds::new(point(cx, cy), size(dot_size, dot_size)),
                            dot_size / 2.,
                            color,
                            Edges::all(px(0.)),
                            gpui::transparent_black(),
                            BorderStyle::default(),
                        ));
                    }
                    MarkerKind::Rule => {
                        let lb = leaf.bounds();
                        if let Some(hr) = slots.and_then(|s| s.horizontal_rule) {
                            hr.paint(point(lb.left(), lb.top() + lh / 2.), lb.size.width, window);
                        } else {
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(lb.left(), lb.top() + lh / 2.),
                                    size(lb.size.width, px(1.)),
                                ),
                                self.marker_color,
                            ));
                        }
                    }
                    MarkerKind::FormattingMark { .. } | MarkerKind::CodeBlock => {}
                }
            }

            if let Some(rule) = slots.and_then(|s| s.heading_rule) {
                for &key in &self.heading_rule_keys {
                    if let Some(leaf) = geom.get(&key) {
                        let lb = leaf.bounds();
                        rule.paint(point(lb.left(), lb.bottom()), lb.size.width, window);
                    }
                }
            }

            for sp in &self.spelling_paints {
                if let Some(leaf) = geom.get(&sp.leaf_key) {
                    let start_pt = leaf.position_for_index(sp.leaf_range.start);
                    let end_pt = leaf.position_for_index(sp.leaf_range.end);
                    let width = (end_pt.x - start_pt.x).max(px(4.));
                    let y = start_pt.y + leaf.line_height() - px(2.5);
                    window.paint_quad(fill(
                        Bounds::new(point(start_pt.x, y), size(width, px(2.))),
                        self.spelling_color,
                    ));
                }
            }
        }

        if self.focus.is_focused(window) {
            if let Some((key, caret)) = self.caret {
                if let Some(leaf) = self.geometry.borrow().get(&key) {
                    let origin = leaf.position_for_caret(caret);
                    let height = leaf.caret_height().max(px(14.));
                    window.paint_quad(fill(
                        Bounds::new(origin, size(px(1.), height)),
                        self.caret_color,
                    ));
                }
            }
        }
    }
}

impl Render for LivePreviewHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let input = self.input.read(cx);
        let stamp = input.source_stamp();
        // The revision the last frames drew, for an anchor taken on it.
        let previous = self.snapshot.clone();
        let snapshot = match &self.snapshot {
            Some(snapshot) if snapshot.stamp == stamp => snapshot.clone(),
            _ => {
                let snapshot = input.source_snapshot();
                self.snapshot = Some(snapshot.clone());
                snapshot
            }
        };
        let active = self
            .pointer_hold
            .clone()
            .unwrap_or_else(|| self.current_active(cx));
        let projection = self
            .provider
            .as_ref()
            .and_then(|p| p.compose(&snapshot, &active));

        let (left_margin, right_margin) = self.margins;
        let text_width =
            (self.scroll.bounds().size.width - left_margin - right_margin).max(px(200.));
        let theme_decorations = projection.as_deref().and_then(|p| p.decorations()).cloned();

        let items = build_display_items(
            snapshot.text.rope(),
            projection.as_deref(),
            self.block_renderer.as_ref(),
            text_width,
            self.background_color,
            &self.spelling_ranges,
            window,
            cx,
        );

        let mut base_rcx = RenderContext::from_app(cx).with_body_font_size(self.font_size);
        if let Some(refinement) = &self.inline_code_style {
            let mut inline_code = base_rcx.style().inline_code_style().clone();
            gpui::Refineable::refine(&mut inline_code, refinement);
            let style = base_rcx.style().clone().with_inline_code_style(inline_code);
            base_rcx = base_rcx.with_style(style);
        }
        let (anchor, head) = self.selection_endpoints(cx);
        let selection = anchor.min(head)..anchor.max(head);
        let mut decorations = HashMap::new();
        let mut overlay_markers = Vec::new();
        let mut tag_paints = Vec::new();
        let mut link_paints = Vec::new();
        let mut spelling_paints = Vec::new();
        let mut heading_rule_keys = Vec::new();
        self.leaf_maps.clear();
        self.leaf_places.clear();

        let leaves = items.iter().flat_map(|item| match item {
            DisplayItem::Leaf(leaf) => {
                let leaf = &**leaf;
                leaf.prefix.as_deref().into_iter().chain(Some(leaf))
            }
            DisplayItem::RenderedBlock { .. } => None.into_iter().chain(None),
        });
        for leaf in leaves {
            {
                if !leaf.markers.is_empty() {
                    base_rcx = base_rcx.with_foreground_ranges(leaf.key, leaf.markers.clone());
                }
                if !selection.is_empty() {
                    let start = leaf.map.iter().position(|&s| s >= selection.start);
                    let end = leaf.map.iter().rposition(|&s| s <= selection.end);
                    if let (Some(start), Some(end)) = (start, end) {
                        if start < end {
                            decorations.insert(leaf.key, vec![(start..end, self.selection_color)]);
                        }
                    }
                }
                overlay_markers.extend(leaf.overlay_markers.iter().cloned());
                for r in &leaf.tag_ranges {
                    tag_paints.push(LeafRangePaint {
                        leaf_key: leaf.key,
                        leaf_range: r.clone(),
                    });
                }
                for r in &leaf.link_ranges {
                    link_paints.push(LeafRangePaint {
                        leaf_key: leaf.key,
                        leaf_range: r.clone(),
                    });
                }
                for r in &leaf.spelling_ranges {
                    spelling_paints.push(LeafRangePaint {
                        leaf_key: leaf.key,
                        leaf_range: r.clone(),
                    });
                }
                if leaf.heading_rule {
                    heading_rule_keys.push(leaf.key);
                }
                self.leaf_maps.push((leaf.key, leaf.map.clone()));
                self.leaf_places.push((leaf.key, leaf.place.clone()));
            }
        }

        let caret = if self.caret_visible {
            self.leaf_of(head).map(|(key, idx)| {
                (
                    key,
                    Caret {
                        index: idx,
                        affinity: self.caret_affinity,
                    },
                )
            })
        } else {
            None
        };

        let base_line_height = self.font_size * LINE_HEIGHT_RATIO;
        // Typewriter: the caret's row, a text leaf or the rendered block
        // drawing it, and room below the last line to bring it to the middle.
        let typewriter = self.typewriter.borrow().on;
        let caret_leaf = self.leaf_of(head);
        let caret_layout = Rc::new(Cell::new(None));
        let mut caret_row = None;
        // The last frame's first visible row, held by a frame of the same
        // source revision, or of a new revision that changed nothing before
        // it (#4016: a clean reload's first frame is drawn before the new
        // revision is classified); typewriter places the view itself.
        let anchor = self.view_anchor.get().filter(|anchor| {
            !typewriter
                && (anchor.stamp == stamp
                    || previous.as_ref().is_some_and(|previous| {
                        previous.stamp == anchor.stamp
                            && unchanged_before(&previous.text, &snapshot.text, anchor.source)
                    }))
        });
        let anchor_leaf = anchor.and_then(|anchor| self.leaf_of(anchor.source));
        let anchor_layout = Rc::new(Cell::new(None));
        let mut anchor_row = None;
        let bottom_room = if typewriter {
            self.scroll.bounds().size.height / 2.
        } else {
            px(0.)
        };
        let mut content = div()
            .flex()
            .flex_col()
            .w_full()
            .pt(VERTICAL_PADDING)
            .pb(VERTICAL_PADDING + bottom_room);

        for item in items {
            match item {
                DisplayItem::Leaf(leaf) => {
                    let scaled_size = self.font_size * leaf.scale;
                    let scaled_lh = base_line_height * leaf.scale;
                    let leaf_rcx = if (leaf.scale - 1.).abs() > 0.01 {
                        base_rcx.clone().with_body_font_size(scaled_size)
                    } else {
                        base_rcx.clone()
                    };
                    // The prefix keeps its natural width up to half the text width;
                    // deeper nesting hangs left of the text column, as the native
                    // editor did (#1641).
                    let natural = leaf.prefix.as_deref().map(|prefix| {
                        column_width(
                            prefix.column_text.as_deref().unwrap_or_default(),
                            self.font_family.as_ref(),
                            scaled_size,
                            window,
                        )
                    });
                    let mut render_leaf = |leaf: &ProjectedLeaf| {
                        let single = [&leaf.block];
                        let pos = FlowPosition::at(&single, 0, true);
                        leaf.block.render_with_id(
                            ElementId::Integer(leaf.key),
                            pos,
                            &leaf_rcx,
                            window,
                            cx,
                        )
                    };
                    let rendered =
                        match (leaf.prefix.as_deref(), natural) {
                            (Some(prefix), Some(natural)) => {
                                let column = natural.min(text_width / 2.);
                                let prefix_el = render_leaf(prefix);
                                let body_el = render_leaf(&leaf);
                                div()
                                    .flex()
                                    .w_full()
                                    .child(div().flex_none().w(column).child(
                                        div().w(natural).ml(column - natural).child(prefix_el),
                                    ))
                                    .child(div().flex_1().min_w_0().child(body_el))
                                    .into_any_element()
                            }
                            _ => render_leaf(&leaf),
                        };
                    let mut row = div()
                        .w_full()
                        .min_h(scaled_lh)
                        .text_size(scaled_size)
                        .line_height(scaled_lh);
                    if leaf.hang_bytes > 0 && !leaf.hang_prefix.is_empty() {
                        // Shift hanging heading markers (# ) into the left margin so heading text
                        // stays aligned with body text.
                        let hang_w = scaled_size * (leaf.hang_prefix.chars().count() as f32 * 0.56);
                        row = row.ml(-hang_w);
                    }
                    let row = row.child(rendered);
                    match caret_leaf {
                        Some((key, index)) if typewriter && key & !PREFIX_LEAF == leaf.key => {
                            caret_row = Some(CaretRow {
                                layout: caret_layout.clone(),
                                leaf: Some((key, index)),
                                line_height: scaled_lh,
                                key: (stamp, head),
                            });
                            content = content.child(RowProbe {
                                child: row.into_any_element(),
                                layout: Some(caret_layout.clone()),
                                block: None,
                            });
                        }
                        _ => match (anchor, anchor_leaf) {
                            (Some(anchor), Some((key, _)))
                                if anchor_row.is_none() && key & !PREFIX_LEAF == leaf.key =>
                            {
                                anchor_row = Some(AnchorRow {
                                    anchor,
                                    layout: anchor_layout.clone(),
                                });
                                content = content.child(RowProbe {
                                    child: row.into_any_element(),
                                    layout: Some(anchor_layout.clone()),
                                    block: None,
                                });
                            }
                            _ => content = content.child(row),
                        },
                    }
                }
                DisplayItem::RenderedBlock {
                    key,
                    source,
                    element,
                } => {
                    let host_entity = cx.entity();
                    let block_start = source.start;
                    let block_press = self.block_press.clone();
                    let holds_caret = typewriter
                        && caret_leaf.is_none()
                        && caret_row.is_none()
                        && source.start <= head
                        && head <= source.end;
                    if holds_caret {
                        caret_row = Some(CaretRow {
                            layout: caret_layout.clone(),
                            leaf: None,
                            line_height: base_line_height,
                            key: (stamp, head),
                        });
                    }
                    content = content.child(RowProbe {
                        layout: holds_caret.then(|| caret_layout.clone()),
                        block: Some((source.clone(), self.block_geometry.clone())),
                        child: div()
                            .id(ElementId::Name(
                                format!("lp-block-{key}-{block_start}").into(),
                            ))
                            .w_full()
                            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                                let target = block_press
                                    .lock()
                                    .ok()
                                    .and_then(|mut slot| {
                                        let press = (*slot)?;
                                        if press.position == event.position {
                                            *slot = None;
                                            Some(press.offset.0)
                                        } else {
                                            None
                                        }
                                    })
                                    .unwrap_or(block_start);
                                host_entity.update(cx, |this, cx| {
                                    this.focus.focus(window, cx);
                                    let stamp = this.input.read(cx).source_stamp();
                                    cx.emit(SourceClick {
                                        stamp,
                                        offset: SourceByte(target),
                                        event: event.clone(),
                                    });
                                    this.set_selection_endpoints(target, target, cx);
                                });
                                cx.stop_propagation();
                            })
                            .child(element)
                            .into_any_element(),
                    });
                }
            }
        }

        let canvas = HostCanvas {
            entity: cx.entity(),
            focus: self.focus.clone(),
            scroll: self.scroll.clone(),
            scroll_caret_into_view: self.scroll_caret_into_view.clone(),
            pending_top_line: self.pending_top_line.clone(),
            view_anchor: self.view_anchor.clone(),
            anchor_row,
            child: content.into_any_element(),
            decorations,
            geometry: self.geometry.clone(),
            block_geometry: self.block_geometry.clone(),
            typewriter: self.typewriter.clone(),
            caret_row,
            task_hitboxes: self.task_hitboxes.clone(),
            caret,
            caret_color: self.caret_color,
            marker_color: self.marker_color,
            overlay_markers,
            tag_paints,
            link_paints,
            spelling_paints,
            spelling_color: self.spelling_color,
            heading_rule_keys,
            theme_decorations,
        };

        let mut root = div()
            .id("live-preview-editor-host")
            .key_context("Input")
            .track_focus(&self.focus)
            // The whole editor area, margins included, takes a right press,
            // as the native input does; the menu opens on release (#4007).
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    if let Some(at) = this.source_at(event.position) {
                        let sel = this.input.read(cx).selected_range();
                        if sel.is_empty() || at < sel.start || at > sel.end {
                            this.set_selection_endpoints(at, at, cx);
                        }
                    }
                    if this.context_menu.is_some() {
                        this.pending_context_menu = Some(event.position);
                    }
                }),
            )
            .on_mouse_up(MouseButton::Right, {
                let host = cx.entity().downgrade();
                move |_: &MouseUpEvent, window, cx| {
                    let pending = host.update(cx, |this, _| {
                        let position = this.pending_context_menu.take()?;
                        Some((position, this.context_menu.clone()?))
                    });
                    if let Ok(Some((position, handler))) = pending {
                        handler(position, window, cx);
                    }
                }
            })
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                this.hover_at(event, window, cx)
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered {
                    this.clear_hover(cx);
                }
            }))
            .on_scroll(cx.listener(|this, _: &ScrollEvent, _, _| {
                // Scrolling by hand is free until the caret moves again.
                this.typewriter.borrow_mut().paused = true;
            }))
            .pl(left_margin)
            .pr(right_margin)
            .text_size(self.font_size)
            .line_height(base_line_height)
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.copy_selection(cx)))
            .on_action(cx.listener(|this, _: &Cut, window, cx| {
                this.copy_selection(cx);
                let sel = this.input.read(cx).selected_range();
                if !sel.is_empty() {
                    this.apply_edit(sel, "", false, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Paste, window, cx| {
                this.input
                    .update(cx, |state, cx| state.trigger_paste(window, cx));
                this.scroll_caret_into_view.set(true);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Undo, window, cx| {
                this.input
                    .update(cx, |state, cx| state.trigger_undo(window, cx));
                this.scroll_caret_into_view.set(true);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Redo, window, cx| {
                this.input
                    .update(cx, |state, cx| state.trigger_redo(window, cx));
                this.scroll_caret_into_view.set(true);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                let len = this.input.read(cx).text().len();
                this.set_selection_endpoints(0, len, cx);
            }))
            .on_action(cx.listener(|this, _: &Backspace, window, cx| {
                let sel = this.input.read(cx).selected_range();
                let range = if !sel.is_empty() {
                    sel
                } else {
                    let prev = prev_grapheme(this.input.read(cx).text(), sel.start);
                    prev..sel.start
                };
                if !range.is_empty() {
                    this.apply_edit(range, "", false, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Delete, window, cx| {
                let sel = this.input.read(cx).selected_range();
                let range = if !sel.is_empty() {
                    sel
                } else {
                    let next = next_grapheme(this.input.read(cx).text(), sel.end);
                    sel.end..next
                };
                if !range.is_empty() {
                    this.apply_edit(range, "", false, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Enter, window, cx| {
                let sel = this.input.read(cx).selected_range();
                let crlf = has_crlf(this.input.read(cx).text().chunks());
                let nl = if crlf { "\r\n" } else { "\n" };
                this.apply_edit(sel, nl, false, window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &MoveLeft, _, cx| this.move_horizontal(false, false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &MoveRight, _, cx| this.move_horizontal(true, false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SelectLeft, _, cx| this.move_horizontal(false, true, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SelectRight, _, cx| this.move_horizontal(true, true, cx)),
            )
            .on_action(cx.listener(|this, _: &MoveUp, _, cx| this.move_vertical(false, false, cx)))
            .on_action(cx.listener(|this, _: &MoveDown, _, cx| this.move_vertical(true, false, cx)))
            .on_action(cx.listener(|this, _: &SelectUp, _, cx| this.move_vertical(false, true, cx)))
            .on_action(
                cx.listener(|this, _: &SelectDown, _, cx| this.move_vertical(true, true, cx)),
            )
            .on_action(cx.listener(|this, _: &MovePageUp, _, cx| this.move_page(false, false, cx)))
            .on_action(cx.listener(|this, _: &MovePageDown, _, cx| this.move_page(true, false, cx)))
            .on_action(cx.listener(|this, _: &SelectPageUp, _, cx| this.move_page(false, true, cx)))
            .on_action(
                cx.listener(|this, _: &SelectPageDown, _, cx| this.move_page(true, true, cx)),
            )
            .on_action(
                cx.listener(|this, _: &MoveToPreviousWord, _, cx| this.move_word(false, false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &MoveToNextWord, _, cx| this.move_word(true, false, cx)),
            )
            .on_action(cx.listener(|this, _: &SelectToPreviousWordStart, _, cx| {
                this.move_word(false, true, cx)
            }))
            .on_action(
                cx.listener(|this, _: &SelectToNextWordEnd, _, cx| this.move_word(true, true, cx)),
            )
            .on_action(
                cx.listener(|this, _: &MoveHome, _, cx| this.move_line_edge(false, false, cx)),
            )
            .on_action(cx.listener(|this, _: &MoveEnd, _, cx| this.move_line_edge(true, false, cx)))
            .on_action(cx.listener(|this, _: &MoveToStartOfLine, _, cx| {
                this.move_line_edge(false, false, cx)
            }))
            .on_action(
                cx.listener(|this, _: &MoveToEndOfLine, _, cx| {
                    this.move_line_edge(true, false, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &SelectToStartOfLine, _, cx| {
                this.move_line_edge(false, true, cx)
            }))
            .on_action(
                cx.listener(|this, _: &SelectToEndOfLine, _, cx| {
                    this.move_line_edge(true, true, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &MoveToStart, _, cx| {
                    this.move_document_edge(false, false, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &MoveToEnd, _, cx| this.move_document_edge(true, false, cx)),
            )
            .on_action(cx.listener(|this, _: &SelectToStart, _, cx| {
                this.move_document_edge(false, true, cx)
            }))
            .on_action(
                cx.listener(|this, _: &SelectToEnd, _, cx| this.move_document_edge(true, true, cx)),
            )
            .child(canvas);

        if let Some(font) = &self.font_family {
            root = root.font_family(font.clone());
        }
        let hover = self
            .hover_renderer
            .clone()
            .zip(self.input.read(cx).hover_popover().cloned());
        if let Some((renderer, popover)) = hover {
            if let Some(word) = self.range_to_bounds(&popover.symbol_range) {
                let popover = renderer(&popover, window, cx);
                root = root.child(gpui::deferred(
                    gpui::anchored()
                        .position(point(word.left(), word.bottom()))
                        .snap_to_window_with_margin(px(8.))
                        .child(popover),
                ));
            }
        }
        let _ = input::InputEvent::Change;
        root
    }
}

#[cfg(test)]
mod bold_gradient_tests {
    use super::*;
    use gpui_base::text::{Gradient, LetterGradient};

    /// #4160: letters marked with the transparent gradient sentinel get the
    /// theme's gradient colours, never the canvas colour.
    #[test]
    fn gradient_letters_take_the_gradient_not_the_canvas() {
        let canvas: Hsla = gpui::rgb(0x13111a).into();
        let from: Hsla = gpui::rgb(0x87c2fd).into();
        let to: Hsla = gpui::rgb(0xdcb9fc).into();
        let gradient = Gradient::horizontal(from, to);
        let line = "- Quokka bold tail";
        let span = 2..13;
        let spans = [span.clone()];
        let letters = LetterGradient::new(line, &spans);

        // Control: the sentinel blended over the canvas is the canvas colour,
        // which is how the bold letters disappeared.
        assert_eq!(
            opaque_over(canvas, gpui_base::text::gradient_run_color()),
            canvas
        );

        let mut markers = Vec::new();
        let run = &line[span.clone()];
        push_gradient_letters(
            &mut markers,
            run,
            span.start,
            0,
            Some(gradient),
            &letters,
            canvas,
        );
        assert_eq!(markers.len(), run.chars().count());
        assert_eq!(markers.first().map(|m| m.1), Some(from));
        assert_eq!(markers.last().map(|m| m.1), Some(gradient.color_at(1.)));
        assert!(markers.iter().all(|(_, color)| *color != canvas));
        assert_eq!(markers.first().map(|m| m.0.clone()), Some(2..3));

        // No gradient slot: no override, so the run keeps the text colour.
        let mut plain = Vec::new();
        push_gradient_letters(&mut plain, run, span.start, 0, None, &letters, canvas);
        assert!(plain.is_empty());
    }
}

#[cfg(test)]
#[path = "live_preview_host/display_item_tests.rs"]
mod display_item_tests;
