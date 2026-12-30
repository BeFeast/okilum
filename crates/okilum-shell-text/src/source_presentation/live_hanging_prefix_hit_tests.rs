//! Hit testing on a Live line with a hanging prefix (#4007 review fix).
//! The prefix leaf and the text leaf share the first row's y range, so a
//! hit must pick the leaf by its horizontal distance as well; otherwise the
//! host's HashMap order decided which leaf took the click.
use super::*;
use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::RopeExt as _;
use gpui_component::{
    input::{EditorState, WrappingIndent},
    Root,
};
use okilum_shell_editor::editor_ext::EditorSourceExt as _;
use okilum_shell_editor::live_preview_host::LivePreviewHost;

struct Surface(Entity<LivePreviewHost>);
impl Render for Surface {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.0.clone())
    }
}

const NOTE: &str = "Intro\n\n- hello world\n\n> hello world\n\nTail\n";

/// Each round mounts a fresh host, so every round lays its leaves out in a
/// freshly seeded HashMap. Without the horizontal tie-break each hit below
/// lands in the wrong leaf in about half of the rounds.
const ROUNDS: usize = 24;

fn mount(
    cx: &mut TestAppContext,
) -> (
    Entity<EditorState>,
    Entity<LivePreviewHost>,
    AnyWindowHandle,
) {
    let mut handles = None;
    let window = cx.add_window(|window, cx| {
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .soft_wrap(true)
                .searchable(false)
                .wrapping_indent(WrappingIndent::None)
                .line_number(false)
                .folding(false);
            state.set_value(NOTE, window, cx);
            // The caret stays on the last line, so both prefixed lines render.
            state.set_selected_range(NOTE.len()..NOTE.len(), cx);
            state
        });
        let host = cx.new(|cx| {
            let mut host = LivePreviewHost::new(state.clone(), cx);
            let provider = CachedProvider::classify(SourceSnapshot {
                stamp: state.read(cx).source_stamp(),
                text: okilum_shell_editor::projection::SourceText::from(NOTE),
            });
            host.set_projection_provider(Some(Arc::new(provider)), cx);
            host
        });
        host.read(cx).focus_handle(cx).focus(window, cx);
        window.activate_window();
        handles = Some((state, host.clone()));
        Root::new(cx.new(|_| Surface(host)), window, cx)
    });
    let (state, host) = handles.unwrap();
    (state, host, window.into())
}

fn draw(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.run_until_parked();
}

/// Source byte the host maps `at` to, through the input handler that a
/// press and a drag start use.
fn hit(
    visual: &mut VisualTestContext,
    host: &Entity<LivePreviewHost>,
    input: &Entity<EditorState>,
    at: Point<Pixels>,
) -> Option<usize> {
    visual.update(|window, cx| {
        let utf16 = host.update(cx, |host, cx| {
            EntityInputHandler::character_index_for_point(host, at, window, cx)
        })?;
        Some(input.read(cx).text().offset_utf16_to_offset(utf16))
    })
}

#[gpui::test]
fn live_hanging_prefix_hits_pick_the_leaf_under_the_pointer(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        gpui_component::init(cx);
    });
    for round in 0..ROUNDS {
        let (input, host, window) = mount(cx);
        let visual = &mut VisualTestContext::from_window(window, cx);
        visual.simulate_resize(size(px(900.), px(450.)));
        draw(visual);
        for marker in ["- ", "> "] {
            let line = NOTE.find(&format!("{marker}hello")).unwrap();
            let text = line + marker.len();
            let word = text..text + "hello".len();
            let (prefix_at, word_at) = host.read_with(visual, |host, _| {
                let prefix = host
                    .range_to_bounds(&(line..line))
                    .expect("the prefix is painted");
                let inside = host
                    .range_to_bounds(&(word.start + 2..word.start + 2))
                    .expect("the word is painted");
                let start = host
                    .range_to_bounds(&(text..text))
                    .expect("the text start is painted");
                // Control: the prefix hangs in its own column on the word's
                // row, so both leaves cover the y of the hits below.
                assert_eq!(
                    prefix.origin.y, inside.origin.y,
                    "{marker:?}: prefix and word share the first row"
                );
                assert!(
                    prefix.origin.x < start.origin.x && start.origin.x < inside.origin.x,
                    "{marker:?}: prefix column left of the text: {prefix:?} {start:?} {inside:?}"
                );
                let mid_y = prefix.origin.y + prefix.size.height / 2.;
                (
                    point(prefix.origin.x + px(1.), mid_y),
                    point(inside.origin.x + px(1.), mid_y),
                )
            });

            let on_word = hit(visual, &host, &input, word_at);
            assert!(
                matches!(on_word, Some(at) if word.start < at && at < word.end),
                "round {round}, {marker:?}: a hit on the word maps inside {word:?}, got {on_word:?}"
            );
            let on_prefix = hit(visual, &host, &input, prefix_at);
            assert_eq!(
                on_prefix,
                Some(line),
                "round {round}, {marker:?}: a hit on the prefix's first glyph maps to the line start"
            );

            // The real press takes the same path.
            visual.simulate_click(word_at, Modifiers::none());
            draw(visual);
            let caret = input.read_with(visual, |state, _| state.selected_range());
            assert!(
                caret.is_empty() && word.start < caret.start && caret.start < word.end,
                "round {round}, {marker:?}: a click on the word puts the caret inside {word:?}, got {caret:?}"
            );
            // Park the caret on the last line again so the next line renders.
            input.update(visual, |state, cx| {
                state.set_selected_range(NOTE.len()..NOTE.len(), cx)
            });
            draw(visual);
        }
    }
}
