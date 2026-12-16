//! Live Preview host editor over GPUI Kit 1.0.0's `gpui_base::text::editor_host` (#3939, #3957).
//!
//! Renders the canonical Markdown source through `editor_host` (`BlockNode` leaves,
//! `collect_leaf_geometry`, `RenderContext::with_foreground_ranges`) while sharing
//! the backing `EditorState` (`Rope` + `selected_range`) so file save, outline,
//! find, spelling, recovery, and Edit↔Source mode switches stay exact.
use crate::editor_ext::EditorSourceExt as _;
use crate::projection::{
    ActiveSource, BlockPressSlot, BlockRenderer, ConcealBias, MarkerClick, ProjectedByte,
    ProjectionProvider, SourceByte, SourceClick, SourceProjection, WrapAffinity,
};
use gpui::{
    div, fill, hsla, point, px, size, AnyElement, App, Bounds, ClipboardItem, Context, Element,
    ElementId, ElementInputHandler, Entity, EntityInputHandler, EventEmitter, FocusHandle,
    Focusable, GlobalElementId, Hsla, InspectorElementId, InteractiveElement as _, IntoElement,
    LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _,
    Pixels, Point, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, UTF16Selection, Window,
};
use gpui_base::actions::{SelectDown, SelectLeft, SelectRight, SelectUp};
use gpui_base::input::{
    self, Backspace, Copy, Cut, Delete, EditorState, Enter, MoveDown, MoveEnd, MoveHome, MoveLeft,
    MoveRight, MoveToEnd, MoveToEndOfLine, MoveToNextWord, MoveToPreviousWord, MoveToStart,
    MoveToStartOfLine, MoveUp, Paste, Redo, RopeExt as _, SelectAll, SelectToEnd,
    SelectToEndOfLine, SelectToNextWordEnd, SelectToPreviousWordStart, SelectToStart,
    SelectToStartOfLine, Undo,
};
use gpui_base::text::editor_host::{
    collect_leaf_geometry, BlockNode, Caret, CaretAffinity, FlowPosition, InlineNode, LeafGeometry,
    Paragraph, RenderContext, TextMark,
};
use ropey::Rope;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

type Geometries = Rc<RefCell<HashMap<u64, LeafGeometry>>>;

const UNDO_GROUP_WINDOW: Duration = Duration::from_millis(350);
const MAX_UNDO_STEPS: usize = 512;

#[derive(Clone)]
struct UndoEntry {
    text: String,
    anchor: usize,
    head: usize,
    at: Instant,
    grouped_typing: bool,
}

struct ProjectedLeaf {
    key: u64,
    block: BlockNode,
    /// `map.len() == leaf_text_len + 1`: source byte for each leaf byte offset.
    map: Vec<usize>,
    markers: Vec<(Range<usize>, Hsla)>,
}

/// Host editor for Live Preview over `gpui_base::text::editor_host`.
pub struct LivePreviewHost {
    input: Entity<EditorState>,
    provider: Option<Arc<dyn ProjectionProvider>>,
    block_renderer: Option<BlockRenderer>,
    block_press: BlockPressSlot,
    presentation_epoch: u64,
    focus: FocusHandle,
    scroll: ScrollHandle,
    geometry: Geometries,
    leaf_maps: Vec<(u64, Vec<usize>)>,
    /// Held projection state across a pointer down → drag → up gesture (#3939).
    pointer_hold: Option<ActiveSource>,
    dragging: bool,
    caret_affinity: CaretAffinity,
    marked_range: Option<Range<usize>>,
    undo_stack: Vec<UndoEntry>,
    redo_stack: Vec<UndoEntry>,
    font_family: Option<SharedString>,
    font_size: Pixels,
    margins: (Pixels, Pixels),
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
        let obs = cx.observe(&input, |_, _, cx| cx.notify());
        Self {
            input,
            provider: None,
            block_renderer: None,
            block_press: BlockPressSlot::default(),
            presentation_epoch: 0,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            geometry: Geometries::default(),
            leaf_maps: Vec::new(),
            pointer_hold: None,
            dragging: false,
            caret_affinity: CaretAffinity::Downstream,
            marked_range: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            font_family: None,
            font_size: px(16.),
            margins: (px(0.), px(0.)),
            marker_color: hsla(0., 0., 0.5, 0.55),
            selection_color: hsla(0.6, 0.8, 0.5, 0.28),
            caret_color: hsla(0., 0., 0.1, 1.0),
            _input_obs: obs,
        }
    }

    pub fn input(&self) -> &Entity<EditorState> {
        &self.input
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

    pub fn set_projection_provider(
        &mut self,
        provider: Option<Arc<dyn ProjectionProvider>>,
        cx: &mut Context<Self>,
    ) {
        self.provider = provider;
        self.presentation_epoch = self.presentation_epoch.wrapping_add(1);
        cx.notify();
    }

    pub fn set_appearance(
        &mut self,
        font_family: Option<SharedString>,
        font_size: Pixels,
        margins: (Pixels, Pixels),
        marker_color: Hsla,
        selection_color: Hsla,
        caret_color: Hsla,
    ) {
        self.font_family = font_family;
        self.font_size = font_size;
        self.margins = margins;
        self.marker_color = marker_color;
        self.selection_color = selection_color;
        self.caret_color = caret_color;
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

    fn set_selection_endpoints(&mut self, anchor: usize, head: usize, cx: &mut Context<Self>) {
        let reversed = head < anchor;
        let range = anchor.min(head)..anchor.max(head);
        self.input.update(cx, |state, cx| {
            state.set_selected_range_with_direction(range, reversed, cx);
        });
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
        let (anchor, head) = self.selection_endpoints(cx);
        let prev_text = self.input.read(cx).value().to_string();
        let now = Instant::now();
        let can_coalesce = group_typing
            && range.is_empty()
            && self.undo_stack.last().is_some_and(|last| {
                last.grouped_typing && now.duration_since(last.at) <= UNDO_GROUP_WINDOW
            });
        if !can_coalesce {
            self.undo_stack.push(UndoEntry {
                text: prev_text,
                anchor,
                head,
                at: now,
                grouped_typing: group_typing,
            });
            if self.undo_stack.len() > MAX_UNDO_STEPS {
                self.undo_stack.remove(0);
            }
        } else if let Some(last) = self.undo_stack.last_mut() {
            last.at = now;
        }
        self.redo_stack.clear();

        let new_cursor = range.start + replacement.len();
        self.input.update(cx, |state, cx| {
            state.replace_source_edits(
                &[(range, replacement.to_owned())],
                new_cursor..new_cursor,
                window,
                cx,
            );
        });
        cx.notify();
    }

    fn perform_undo_redo(&mut self, is_undo: bool, window: &mut Window, cx: &mut Context<Self>) {
        let entry = if is_undo {
            self.undo_stack.pop()
        } else {
            self.redo_stack.pop()
        };
        let Some(target) = entry else {
            return;
        };
        let (cur_anchor, cur_head) = self.selection_endpoints(cx);
        let cur_text = self.input.read(cx).value().to_string();
        let opposite = UndoEntry {
            text: cur_text,
            anchor: cur_anchor,
            head: cur_head,
            at: Instant::now(),
            grouped_typing: false,
        };
        if is_undo {
            self.redo_stack.push(opposite);
        } else {
            self.undo_stack.push(opposite);
        }
        let target_len = target.text.len();
        let sel_start = target.anchor.min(target.head).min(target_len);
        let sel_end = target.anchor.max(target.head).min(target_len);
        let reversed = target.head < target.anchor;
        self.input.update(cx, |state, cx| {
            let full = 0..state.text().len();
            state.replace_source_edits(&[(full, target.text)], sel_start..sel_end, window, cx);
            state.set_selected_range_with_direction(sel_start..sel_end, reversed, cx);
        });
        cx.notify();
    }

    fn source_at(&self, at: Point<Pixels>) -> Option<usize> {
        let geometry = self.geometry.borrow();
        let (key, leaf) = geometry.iter().min_by(|a, b| {
            let dist = |g: &LeafGeometry| {
                let bounds = g.bounds();
                if at.y < bounds.top() {
                    bounds.top() - at.y
                } else if at.y > bounds.bottom() {
                    at.y - bounds.bottom()
                } else {
                    px(0.)
                }
            };
            dist(a.1)
                .partial_cmp(&dist(b.1))
                .unwrap_or(std::cmp::Ordering::Equal)
        })?;
        let index = leaf.index_for_position(at);
        let (_, map) = self.leaf_maps.iter().find(|(k, _)| k == key)?;
        map.get(index).or_else(|| map.last()).copied()
    }

    fn leaf_of(&self, source: usize) -> Option<(u64, usize)> {
        for (key, map) in &self.leaf_maps {
            if let (Some(&first), Some(&last)) = (map.first(), map.last()) {
                if first <= source && source <= last {
                    let pos = map
                        .iter()
                        .position(|&s| s >= source)
                        .unwrap_or(map.len().saturating_sub(1));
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

    fn move_vertical(&mut self, down: bool, select: bool, cx: &mut Context<Self>) {
        let (anchor, head) = self.selection_endpoints(cx);
        let next = self
            .leaf_of(head)
            .and_then(|(key, idx)| {
                let geom = self.geometry.borrow();
                let leaf = geom.get(&key)?;
                let pt = leaf.position_for_caret(Caret {
                    index: idx,
                    affinity: self.caret_affinity,
                });
                let lh = leaf.line_height().max(px(16.));
                let target_y = if down {
                    pt.y + lh * 1.1
                } else {
                    pt.y - lh * 0.6
                };
                drop(geom);
                self.source_at(point(pt.x, target_y))
            })
            .unwrap_or_else(|| {
                let rope = self.input.read(cx).text().clone();
                let pt = rope.offset_to_point(head);
                let target_row = if down {
                    (pt.row + 1).min(rope.lines_len().saturating_sub(1))
                } else {
                    pt.row.saturating_sub(1)
                };
                let start = rope.line_start_offset(target_row);
                let end = rope.line_end_offset(target_row);
                let col = head.saturating_sub(rope.line_start_offset(pt.row));
                let mut offset = (start + col).min(end);
                while offset > start && !rope.is_char_boundary(offset) {
                    offset -= 1;
                }
                offset
            });
        let new_anchor = if select { anchor } else { next };
        self.set_selection_endpoints(new_anchor, next, cx);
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
    // Skip non-word characters first, then word characters (standard editor Ctrl+Right).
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

fn build_projected_leaves(
    source_text: &str,
    projection: Option<&dyn SourceProjection>,
    marker_color: Hsla,
) -> Vec<ProjectedLeaf> {
    if let Some(proj) = projection {
        let display = proj.text();
        let styles = proj.styles();
        let mut leaves = Vec::new();
        let mut line_start = 0usize;
        for (ix, line) in display.split('\n').enumerate() {
            let line_end = line_start + line.len();
            let mut map = Vec::with_capacity(line.len() + 1);
            for b in 0..=line.len() {
                let src = proj
                    .to_source(ProjectedByte(line_start + b), ConcealBias::Left)
                    .map(|s| s.0)
                    .unwrap_or_else(|| (line_start + b).min(source_text.len()));
                map.push(src);
            }

            // Build inline nodes from overlapping projection styles.
            let mut paragraph = Paragraph::default();
            let mut markers = Vec::new();
            let mut pos = 0usize;
            for style in styles {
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
                    if let Some(color) = style.color {
                        markers.push((rel_start..rel_end, color));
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
            let key = ix as u64 + 1;
            let paragraph = paragraph.with_leaf_key(key);
            let _ = marker_color;
            leaves.push(ProjectedLeaf {
                key,
                block: BlockNode::Paragraph(paragraph),
                map,
                markers,
            });
            line_start = line_end + 1;
        }
        return leaves;
    }

    // Fallback: exact source lines (1:1 byte map) when no projection is active yet.
    let mut leaves = Vec::new();
    let mut line_start = 0usize;
    for (ix, line) in source_text.split('\n').enumerate() {
        let line_end = line_start + line.len();
        let map: Vec<usize> = (line_start..=line_end).collect();
        let key = ix as u64 + 1;
        let mut paragraph = Paragraph::default();
        paragraph.push(InlineNode::new(line.to_owned()));
        leaves.push(ProjectedLeaf {
            key,
            block: BlockNode::Paragraph(paragraph.with_leaf_key(key)),
            map,
            markers: Vec::new(),
        });
        line_start = line_end + 1;
    }
    leaves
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

struct HostCanvas {
    entity: Entity<LivePreviewHost>,
    focus: FocusHandle,
    child: AnyElement,
    decorations: HashMap<u64, Vec<(Range<usize>, Hsla)>>,
    geometry: Geometries,
    caret: Option<(u64, Caret)>,
    caret_color: Hsla,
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
        let ((), collected) = collect_leaf_geometry(self.decorations.clone(), || {
            self.child.prepaint(window, cx);
        });
        *self.geometry.borrow_mut() = collected;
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
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase != gpui::DispatchPhase::Capture
                || event.button != MouseButton::Left
                || !bounds.contains(&event.position)
            {
                return;
            }
            down_entity.update(cx, |this, cx| {
                this.focus.focus(window, cx);
                if this.pointer_hold.is_none() {
                    this.pointer_hold = Some(this.current_active(cx));
                }
                this.dragging = true;
                if let Some(at) = this.source_at(event.position) {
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
        self.child.paint(window, cx);
        if self.focus.is_focused(window) {
            if let Some((key, caret)) = self.caret {
                if let Some(leaf) = self.geometry.borrow().get(&key) {
                    let origin = leaf.position_for_caret(caret);
                    let height = leaf.caret_height().max(px(14.));
                    window.paint_quad(fill(
                        Bounds::new(origin, size(px(1.5), height)),
                        self.caret_color,
                    ));
                }
            }
        }
    }
}

impl Render for LivePreviewHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let snapshot = self.input.read(cx).source_snapshot();
        let active = self
            .pointer_hold
            .clone()
            .unwrap_or_else(|| self.current_active(cx));
        let projection = self
            .provider
            .as_ref()
            .and_then(|p| p.compose(&snapshot, &active));

        let leaves =
            build_projected_leaves(&snapshot.text, projection.as_deref(), self.marker_color);

        let mut rcx = RenderContext::from_app(cx).with_body_font_size(self.font_size);
        let (anchor, head) = self.selection_endpoints(cx);
        let selection = anchor.min(head)..anchor.max(head);
        let mut decorations = HashMap::new();
        self.leaf_maps.clear();

        for leaf in &leaves {
            if !leaf.markers.is_empty() {
                rcx = rcx.with_foreground_ranges(leaf.key, leaf.markers.clone());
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
            self.leaf_maps.push((leaf.key, leaf.map.clone()));
        }

        let caret = self.leaf_of(head).map(|(key, idx)| {
            (
                key,
                Caret {
                    index: idx,
                    affinity: self.caret_affinity,
                },
            )
        });

        let refs: Vec<&BlockNode> = leaves.iter().map(|l| &l.block).collect();
        let mut content = div().flex().flex_col().w_full();
        for (ix, leaf) in leaves.iter().enumerate() {
            let pos = FlowPosition::at(&refs, ix, ix + 1 == leaves.len());
            content = content.child(leaf.block.render_with_id(
                ElementId::Integer(leaf.key),
                pos,
                &rcx,
                window,
                cx,
            ));
        }

        let (left_margin, right_margin) = self.margins;
        let canvas = HostCanvas {
            entity: cx.entity(),
            focus: self.focus.clone(),
            child: content.into_any_element(),
            decorations,
            geometry: self.geometry.clone(),
            caret,
            caret_color: self.caret_color,
        };

        let mut root = div()
            .id("live-preview-editor-host")
            .key_context("Input")
            .track_focus(&self.focus)
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .pl(left_margin)
            .pr(right_margin)
            .text_size(self.font_size)
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.copy_selection(cx)))
            .on_action(cx.listener(|this, _: &Cut, window, cx| {
                this.copy_selection(cx);
                let sel = this.input.read(cx).selected_range();
                if !sel.is_empty() {
                    this.apply_edit(sel, "", false, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Paste, window, cx| {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    let sel = this.input.read(cx).selected_range();
                    this.apply_edit(sel, &text, false, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Undo, window, cx| {
                this.perform_undo_redo(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &Redo, window, cx| {
                this.perform_undo_redo(false, window, cx);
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
                let text = this.input.read(cx).value().to_string();
                let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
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
        let _ = input::InputEvent::Change;
        root
    }
}
