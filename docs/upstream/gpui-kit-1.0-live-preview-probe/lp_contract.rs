//! Live Preview contract probe for GPUI Kit v1.0.0 + GPUI 0.3.0 (#3939).
//!
//! Not part of Okilum's build. `run.sh` copies this file into a pristine Kit
//! v1.0.0 checkout as `crates/kit/tests/lp_contract.rs` and runs it in a build
//! slot. It is an outside consumer of the two mechanisms chosen on 2026-10-28:
//!
//! - `text::editor_host`: a host-owned Markdown source is projected per line
//!   into keyed `BlockNode` leaves. Markers are concealed away from the caret
//!   and revealed (as faded foreground ranges) around it. Typing arrives
//!   through the platform input handler; hit-testing, IME bounds and the
//!   selection backgrounds use `LeafGeometry` and `collect_leaf_geometry`.
//!   Copy, undo and redo are host code over the source.
//! - `input` inline tokens: an atomic token in `TextareaState` survives
//!   typing, Undo and Redo, and copies as its text.
//!
//! The fixture is ASCII, so the probe's UTF-16 offsets equal byte offsets.
#[path = "common/mod.rs"]
mod common;

use std::{cell::RefCell, collections::HashMap, ops::Range, rc::Rc};

use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, ClipboardItem, Context, Element, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, FocusHandle, GlobalElementId, Hsla,
    InspectorElementId, InteractiveElement as _, IntoElement, KeyBinding, LayoutId,
    MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement as _, Pixels, Point, Render,
    Styled as _, TestAppContext, UTF16Selection, Window, div, point, px, size,
    base::{
        input::{InlineToken, InputContent, Textarea, TextareaState},
        text::editor_host::{
            BlockNode, FlowPosition, InlineNode, LeafGeometry, Paragraph, RenderContext,
            TextMark, collect_leaf_geometry,
        },
    },
    test::TestWindowExt as _,
};

gpui_kit::actions!(lp_probe, [Undo, Redo, Copy, SelectLeft]);

type Geometries = Rc<RefCell<HashMap<u64, LeafGeometry>>>;

/// One projected line: its leaf, the source byte of every leaf byte
/// (`map.len() == leaf_len + 1`) and the leaf ranges of revealed markers.
struct Leaf {
    key: u64,
    block: BlockNode,
    map: Vec<usize>,
    markers: Vec<Range<usize>>,
}

/// Live Preview projection of `source` for a caret at `caret`: `# ` heading
/// markers and `**` pairs are hidden unless the caret is on that construct.
fn project(source: &str, caret: usize) -> Vec<Leaf> {
    let mut leaves = Vec::new();
    let mut line_start = 0;
    for (ix, line) in source.split('\n').enumerate() {
        let line_end = line_start + line.len();
        let on_line = (line_start..=line_end).contains(&caret);
        let heading = line.starts_with("# ");
        let body = if heading { 2 } else { 0 };
        let mut text = String::new();
        let mut map = Vec::new();
        let mut markers = Vec::new();
        let mut nodes: Vec<(Range<usize>, bool)> = Vec::new();
        let push = |text: &mut String, map: &mut Vec<usize>, from: usize, to: usize| {
            let start = text.len();
            text.push_str(&line[from..to]);
            map.extend((from..to).map(|b| line_start + b));
            start..text.len()
        };
        if heading && on_line {
            markers.push(push(&mut text, &mut map, 0, 2));
            nodes.push((markers[0].clone(), false));
        }
        let mut at = body;
        while at < line.len() {
            let open = line[at..].find("**").map(|i| at + i);
            let close = open.and_then(|o| line[o + 2..].find("**").map(|i| o + 2 + i));
            let (Some(open), Some(close)) = (open, close) else {
                let r = push(&mut text, &mut map, at, line.len());
                nodes.push((r, false));
                break;
            };
            if open > at {
                let r = push(&mut text, &mut map, at, open);
                nodes.push((r, false));
            }
            let reveal = (line_start + open..=line_start + close + 2).contains(&caret);
            if reveal {
                let r = push(&mut text, &mut map, open, open + 2);
                markers.push(r.clone());
                nodes.push((r, false));
            }
            let r = push(&mut text, &mut map, open + 2, close);
            nodes.push((r, true));
            if reveal {
                let r = push(&mut text, &mut map, close, close + 2);
                markers.push(r.clone());
                nodes.push((r, false));
            }
            at = close + 2;
        }
        // The caret after the last leaf byte stands at the end of the line,
        // after a concealed closing marker.
        map.push(line_end);
        let mut paragraph = Paragraph::default();
        for (range, bold) in nodes.into_iter().filter(|(r, _)| !r.is_empty()) {
            let run = text[range].to_string();
            let len = run.len();
            let node = InlineNode::new(run);
            paragraph.push(if bold {
                node.marks(vec![(0..len, TextMark::default().bold())])
            } else {
                node
            });
        }
        let key = ix as u64 + 1;
        let paragraph = paragraph.with_leaf_key(key);
        let block = if heading {
            BlockNode::Heading {
                level: 1,
                children: paragraph,
                span: None,
            }
        } else {
            BlockNode::Paragraph(paragraph)
        };
        leaves.push(Leaf {
            key,
            block,
            map,
            markers,
        });
        line_start = line_end + 1;
    }
    leaves
}

/// The host editor: owns the source, the selection and the history.
struct LivePreview {
    source: String,
    anchor: usize,
    head: usize,
    undo: Vec<(String, usize)>,
    redo: Vec<(String, usize)>,
    focus: FocusHandle,
    geometry: Geometries,
    maps: HashMap<u64, Vec<usize>>,
    marker_color: Hsla,
    selection_color: Hsla,
    /// Leaf length per key in the last render, for the test's assertions.
    leaf_lens: HashMap<u64, usize>,
}

impl LivePreview {
    fn new(source: &str, cx: &mut Context<Self>) -> Self {
        Self {
            source: source.into(),
            anchor: source.len(),
            head: source.len(),
            undo: Vec::new(),
            redo: Vec::new(),
            focus: cx.focus_handle(),
            geometry: Geometries::default(),
            maps: HashMap::new(),
            marker_color: gpui_kit::hsla(0., 0., 0.5, 0.5),
            selection_color: gpui_kit::hsla(0.6, 0.8, 0.5, 0.3),
            leaf_lens: HashMap::new(),
        }
    }

    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    /// Source byte under a window point, through the leaf geometry.
    fn source_at(&self, at: Point<Pixels>) -> Option<usize> {
        let geometry = self.geometry.borrow();
        let (key, leaf) = geometry.iter().min_by(|a, b| {
            let d = |g: &LeafGeometry| {
                let b = g.bounds();
                if at.y < b.top() {
                    b.top() - at.y
                } else if at.y > b.bottom() {
                    at.y - b.bottom()
                } else {
                    px(0.)
                }
            };
            d(a.1).partial_cmp(&d(b.1)).unwrap()
        })?;
        let index = leaf.index_for_position(at);
        Some(self.maps[key][index])
    }

    /// Leaf (key, byte) of a source offset: the first leaf byte at or after it.
    fn leaf_of(&self, source: usize) -> Option<(u64, usize)> {
        let mut keys: Vec<_> = self.maps.keys().copied().collect();
        keys.sort();
        keys.into_iter().find_map(|key| {
            let map = &self.maps[&key];
            (map[0] <= source && source <= *map.last().unwrap())
                .then(|| (key, map.iter().position(|&s| s >= source).unwrap()))
        })
    }

    fn edit(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        self.undo.push((self.source.clone(), self.head));
        self.redo.clear();
        self.source.replace_range(range.clone(), text);
        self.head = range.start + text.len();
        self.anchor = self.head;
        cx.notify();
    }

    fn restore(&mut self, from_undo: bool, cx: &mut Context<Self>) {
        let (stack, other) = if from_undo {
            (&mut self.undo, &mut self.redo)
        } else {
            (&mut self.redo, &mut self.undo)
        };
        if let Some((source, head)) = stack.pop() {
            other.push((std::mem::replace(&mut self.source, source), self.head));
            self.head = head;
            self.anchor = head;
            cx.notify();
        }
    }
}

impl Render for LivePreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let leaves = project(&self.source, self.head);
        let mut rcx = RenderContext::from_app(cx).with_body_font_size(px(16.));
        let selection = self.selection();
        let mut decorations = HashMap::new();
        self.maps.clear();
        self.leaf_lens.clear();
        for leaf in &leaves {
            if !leaf.markers.is_empty() {
                let ranges = leaf.markers.iter().map(|r| (r.clone(), self.marker_color));
                rcx = rcx.with_foreground_ranges(leaf.key, ranges.collect());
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
            self.leaf_lens.insert(leaf.key, leaf.map.len() - 1);
            self.maps.insert(leaf.key, leaf.map.clone());
        }
        let blocks: Vec<&BlockNode> = leaves.iter().map(|leaf| &leaf.block).collect();
        let children: Vec<AnyElement> = blocks
            .iter()
            .enumerate()
            .map(|(ix, block)| {
                let flow = FlowPosition::at(&blocks, ix, ix + 1 == blocks.len());
                block.render_with_id(("lp-block", ix), flow, &rcx, window, cx)
            })
            .collect();
        let root = div()
            .id("lp-root")
            .key_context("LivePreviewProbe")
            .track_focus(&self.focus)
            .w(px(480.))
            .on_action(cx.listener(|this, _: &Undo, _, cx| this.restore(true, cx)))
            .on_action(cx.listener(|this, _: &Redo, _, cx| this.restore(false, cx)))
            .on_action(cx.listener(|this, _: &SelectLeft, _, cx| {
                this.head = this.head.saturating_sub(1);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Copy, _, cx| {
                let text = this.source[this.selection()].to_string();
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    if let Some(at) = this.source_at(event.position) {
                        this.anchor = at;
                        this.head = at;
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    if let Some(at) = this.source_at(event.position) {
                        this.head = at;
                        cx.notify();
                    }
                }
            }))
            .children(children);
        HostRoot {
            child: Some(root.into_any_element()),
            decorations,
            out: self.geometry.clone(),
            view: cx.entity(),
            focus: self.focus.clone(),
        }
    }
}

/// Prepaints the blocks inside a `collect_leaf_geometry` scope and installs
/// the platform input handler, as an editor root element does.
struct HostRoot {
    child: Option<AnyElement>,
    decorations: HashMap<u64, Vec<(Range<usize>, Hsla)>>,
    out: Geometries,
    view: Entity<LivePreview>,
    focus: FocusHandle,
}

impl Element for HostRoot {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, AnyElement) {
        let mut child = self.child.take().unwrap();
        (child.request_layout(window, cx), child)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        child: &mut AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) {
        let decorations = std::mem::take(&mut self.decorations);
        let (_, geometry) = collect_leaf_geometry(decorations, || child.prepaint(window, cx));
        *self.out.borrow_mut() = geometry;
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        child: &mut AnyElement,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        child.paint(window, cx);
        window.handle_input(
            &self.focus,
            ElementInputHandler::new(bounds, self.view.clone()),
            cx,
        );
    }
}

impl EntityInputHandler for LivePreview {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = range.start.min(self.source.len())..range.end.min(self.source.len());
        *adjusted = Some(range.clone());
        Some(self.source[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.selection(),
            reversed: self.head < self.anchor,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        None
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {}

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range.unwrap_or_else(|| self.selection());
        self.edit(range, text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace_text_in_range(range, text, window, cx);
    }

    /// IME candidate bounds: the caret box of the range start, from the leaf
    /// geometry of the last frame.
    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (key, index) = self.leaf_of(range.start)?;
        let geometry = self.geometry.borrow();
        let leaf = geometry.get(&key)?;
        let origin = leaf.position_for_index(index);
        Some(Bounds::new(origin, size(px(1.), leaf.caret_height())))
    }

    fn character_index_for_point(
        &mut self,
        at: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        self.source_at(at)
    }
}

fn bind(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-z", Undo, Some("LivePreviewProbe")),
        KeyBinding::new("ctrl-shift-z", Redo, Some("LivePreviewProbe")),
        KeyBinding::new("ctrl-c", Copy, Some("LivePreviewProbe")),
        KeyBinding::new("shift-left", SelectLeft, Some("LivePreviewProbe")),
    ]);
}

fn caret_point(lp: &LivePreview, source: usize) -> Point<Pixels> {
    let (key, index) = lp.leaf_of(source).expect("source offset is laid out");
    let geometry = lp.geometry.borrow();
    let leaf = &geometry[&key];
    let p = leaf.position_for_index(index);
    point(p.x + px(0.5), p.y + leaf.line_height() / 2.)
}

const SOURCE: &str = "# Title\nSome **bold** text";

#[gpui_kit::test]
fn live_preview_typing_selection_copy_undo_on_editor_host(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(bind);
    let (handle, lp) = common::open_window(cx, Some(size(px(640.), px(360.))), |_, cx| {
        cx.new(|cx| LivePreview::new(SOURCE, cx))
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        // Caret at the end of the paragraph, outside the bold run: both
        // constructs conceal their markers.
        let read = |cx: &App| {
            let lp = lp.read(cx);
            (lp.source.clone(), lp.leaf_lens.clone(), lp.selection())
        };
        let (_, lens, _) = read(cx);
        assert_eq!(lens[&1], "Title".len(), "heading marker concealed");
        assert_eq!(lens[&2], "Some bold text".len(), "bold markers concealed");
        eprintln!("probe: concealed leaf lengths {lens:?}");

        // Click inside "Some" through the leaf geometry: caret at source 2.
        let at = caret_point(lp.read(cx), 8 + 2);
        window.drag(at, at, cx);
        window.render_frame(cx);
        assert_eq!(read(cx).2, 10..10, "click maps leaf geometry to source");

        // Typing goes through the platform input handler.
        window.input("X", cx);
        window.render_frame(cx);
        let (source, lens, _) = read(cx);
        assert_eq!(source, "# Title\nSoXme **bold** text");
        assert_eq!(lens[&2], "SoXme bold text".len());
        // IME bounds follow the edit.
        let ime = lp.update(cx, |lp, cx| lp.bounds_for_range(11..11, Bounds::default(), window, cx));
        let before = caret_point(lp.read(cx), 10);
        assert!(ime.expect("IME bounds").origin.x > before.x - px(0.5));

        // Caret into the bold run reveals its markers in the leaf.
        let inside_bold = 8 + "SoXme **bo".len();
        let at = caret_point(lp.read(cx), inside_bold);
        window.drag(at, at, cx);
        window.render_frame(cx);
        let (source, lens, sel) = read(cx);
        eprintln!("probe: reveal caret {sel:?}, leaf lengths {lens:?}");
        assert_eq!(lens[&2], source.len() - 8, "markers revealed around the caret");

        // Drag-select "Title" on the heading line (reveals "# ") and copy:
        // the clipboard holds the exact source bytes.
        let from = caret_point(lp.read(cx), 2);
        let to = caret_point(lp.read(cx), 7);
        window.drag(from, to, cx);
        window.render_frame(cx);
        let (_, lens, sel) = read(cx);
        eprintln!("probe: heading selection {sel:?}, leaf lengths {lens:?}");
        assert_eq!(lens[&1], "# Title".len(), "heading marker revealed on its line");
        window.press("ctrl-c", cx);
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some(&SOURCE[sel.clone()]));
        eprintln!("probe: copied {copied:?}");

        // Selection across a concealed construct copies its markers.
        let last = "# Title\nSoXme **bold** text".len();
        let from = caret_point(lp.read(cx), 8 + 3);
        let to = caret_point(lp.read(cx), last);
        window.drag(from, to, cx);
        window.render_frame(cx);
        window.press("ctrl-c", cx);
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        eprintln!("probe: copied across bold {copied:?}");
        assert!(copied.unwrap_or_default().contains("**bold**"));

        // Undo restores the source and the projection; Redo replays it.
        window.press("ctrl-z", cx);
        window.render_frame(cx);
        let (source, lens, _) = read(cx);
        assert_eq!(source, SOURCE);
        assert_eq!(lens[&2], "Some bold text".len());
        window.press("ctrl-shift-z", cx);
        window.render_frame(cx);
        assert_eq!(read(cx).0, "# Title\nSoXme **bold** text");
    })
    .unwrap();
}

struct Tokens {
    state: Entity<TextareaState>,
}

impl Render for Tokens {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().w(px(400.)).h(px(120.)).child(Textarea::new(&self.state))
    }
}

#[gpui_kit::test]
fn inline_tokens_survive_typing_undo_redo_and_copy(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (handle, view) = common::open_window(cx, Some(size(px(640.), px(360.))), |window, cx| {
        cx.new(|cx| Tokens {
            state: cx.new(|cx| TextareaState::new(window, cx)),
        })
    });
    cx.update_window(handle.into(), |_, window, cx| {
        let state = view.read(cx).state.clone();
        state.update(cx, |state, cx| {
            let content = InputContent::new("see #tag now")
                .with_token(4..8, InlineToken::new("tag:tag", "#tag"))
                .unwrap();
            state.set_value(content, window, cx);
            state.focus(window, cx);
        });
        window.render_frame(cx);
        let spans = |cx: &App| {
            let s = state.read(cx);
            (
                s.value().to_string(),
                s.tokens().iter().map(|t| t.range()).collect::<Vec<_>>(),
            )
        };
        assert_eq!(spans(cx), ("see #tag now".into(), vec![4..8]));
        window.press("end", cx);
        window.input("!", cx);
        window.render_frame(cx);
        assert_eq!(spans(cx), ("see #tag now!".into(), vec![4..8]));
        window.press("home", cx);
        window.input("I ", cx);
        window.render_frame(cx);
        assert_eq!(spans(cx), ("I see #tag now!".into(), vec![6..10]), "token shifts");
        window.press("ctrl-z", cx);
        window.render_frame(cx);
        let undone = spans(cx);
        eprintln!("probe: tokens after undo {undone:?}");
        assert_eq!(undone.1.len(), 1, "undo keeps the token");
        // Kit binds Redo to ctrl-y on Linux and Windows (cmd-shift-z on macOS).
        window.press("ctrl-y", cx);
        window.render_frame(cx);
        eprintln!("probe: tokens after redo {:?}", spans(cx));
        assert_eq!(spans(cx).1.len(), 1, "redo keeps the token");
        window.press("ctrl-a", cx);
        window.press("ctrl-c", cx);
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        eprintln!("probe: token copy {copied:?}");
        assert!(copied.unwrap_or_default().contains("#tag"));
    })
    .unwrap();
}
