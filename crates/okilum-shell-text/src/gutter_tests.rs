//! #1641: measure native Live Preview geometry and the actual painted quote bars.
use crate::prelude::*;
use crate::source_presentation::CachedProvider;
use ::core::prelude::v1::test;
use gpui_component::input::{EditorState, WrappingIndent};
use okilum_shell_editor::editor_ext::EditorSourceExt as _;
use okilum_shell_editor::live_preview_host::LivePreviewHost;

// Kit 1.0 (#4007): the projection is painted by the Live Preview host over
// the shared `EditorState`, so the geometry is measured there.
struct Surface(Entity<LivePreviewHost>);
impl Render for Surface {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.0.clone())
    }
}

fn frame(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
}

fn editor<'a>(
    cx: &'a mut TestAppContext,
    text: &str,
) -> (
    Entity<EditorState>,
    Entity<LivePreviewHost>,
    &'a mut VisualTestContext,
) {
    cx.update(crate::test_init);
    let mut handles = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .line_number(false)
                .folding(false)
                .searchable(false)
                .wrapping_indent(WrappingIndent::None);
            state.set_value(text.to_owned(), window, cx);
            state.focus_handle(cx).focus(window, cx);
            state
        });
        let host = cx.new(|cx| {
            let mut host = LivePreviewHost::new(state.clone(), cx);
            let provider = CachedProvider::classify(state.read(cx).source_snapshot());
            host.set_projection_provider(Some(Arc::new(provider)), cx);
            host
        });
        handles = Some((state, host.clone()));
        Root::new(cx.new(|_| Surface(host)), window, cx)
    });
    let (input, host) = handles.unwrap();
    (input, host, visual)
}

// Sample every source character, including row ends: an overflow assertion must
// measure the right edge too, rather than only testing the beginning of each row.
fn positions(
    input: &LivePreviewHost,
    cx: &App,
    range: std::ops::Range<usize>,
) -> Vec<Point<Pixels>> {
    let text = input.input().read(cx).value();
    text[range.clone()]
        .char_indices()
        .map(|(at, _)| {
            let at = range.start + at;
            input
                .range_to_bounds(&(at..at))
                .expect("painted source byte")
                .origin
        })
        .collect()
}

fn assert_rows(
    input: &LivePreviewHost,
    cx: &App,
    body: std::ops::Range<usize>,
) -> Vec<Point<Pixels>> {
    let positions = positions(input, cx, body);
    let first = positions[0];
    let mut rows = std::collections::BTreeMap::<u32, Pixels>::new();
    for position in &positions {
        assert!(
            position.x <= input.input_bounds().right() + px(1.),
            "body {position:?} overflows editor {:?}",
            input.input_bounds()
        );
        rows.entry(f32::from(position.y).to_bits())
            .and_modify(|left| *left = (*left).min(position.x))
            .or_insert(position.x);
    }
    assert!(
        rows.len() >= 3,
        "positive control: item actually wraps: {rows:?}"
    );
    for left in rows.values() {
        assert!(
            (*left - first.x).abs() <= px(1.),
            "continuation {left:?} must align under item text {first:?}; rows {:?}",
            rows.iter()
                .map(|(y, x)| (f32::from_bits(*y), *x))
                .collect::<Vec<_>>()
        );
    }
    positions
}

#[gpui::test]
fn gutter_narrow_deep_items_stay_inside_and_align(cx: &mut TestAppContext) {
    for depth in [0, 4, 10, 20] {
        let parents = (0..depth)
            .map(|d| format!("{}- parent\n", "  ".repeat(d)))
            .collect::<String>();
        for marker in ["- ", "10. ", "- [ ] "] {
            let prefix = format!("{}{marker}", "  ".repeat(depth));
            let words = "Anchor words with **bold** and Unicode café 🧠 ".repeat(15);
            let text = format!("Outside\n\n{parents}{prefix}{words}\n\nTail\n");
            let start = text.find("Anchor").unwrap();
            let (input, host, visual) = editor(cx, &text);
            for width in [240., 360., 600.] {
                visual.simulate_resize(size(px(width), px(2200.)));
                input.update(visual, |i, cx| i.set_selected_range(0..0, cx));
                frame(visual);
                host.read_with(visual, |h, cx| {
                    assert_rows(h, cx, start..start + words.len());
                    let value = h.input().read(cx).value();
                    assert_eq!(value.as_ref(), text, "wrap never edits source");
                });
            }
        }
    }
}

#[gpui::test]
fn gutter_quote_bars_are_painted_on_every_wrapped_row(cx: &mut TestAppContext) {
    for depth in [1, 3, 10] {
        let words = "Anchor quoted words and more words ".repeat(15);
        let text = format!("Outside\n\n{}{words}\n\nTail\n", "> ".repeat(depth));
        let start = text.find("Anchor").unwrap();
        let (_, host, visual) = editor(cx, &text);
        visual.simulate_resize(size(px(240.), px(2200.)));
        frame(visual);
        let row_starts = |points: Vec<Point<Pixels>>| {
            let mut rows = Vec::new();
            for p in points {
                if rows.last().is_none_or(|last: &Point<Pixels>| last.y != p.y) {
                    rows.push(p);
                }
            }
            rows
        };
        let (rows, body_rows) = host.read_with(visual, |i, cx| {
            // The first source row owns the marker even if a broken wrapper
            // puts the entire body on another row. Detect that first bar
            // independently, rather than mistaking this bug for a dead probe.
            let quote_start = start - depth * 2;
            (
                row_starts(positions(i, cx, quote_start..start + words.len())),
                row_starts(positions(i, cx, start..start + words.len())),
            )
        });
        assert!(rows.len() >= 3, "positive control: quote really wraps");
        let row_height = rows[1].y - rows[0].y;
        visual.update(|window, _| {
            let scale = window.scale_factor();
            let bars = window
                .painted_quads()
                .into_iter()
                .filter(|q| {
                    (px(q.bounds.size.width.as_f32() / scale) - px(2.)).abs() < px(0.1)
                        && px(q.bounds.size.height.as_f32() / scale) >= row_height - px(1.)
                })
                .collect::<Vec<_>>();
            let bar_columns = |p: Point<Pixels>| {
                let mut columns = bars
                    .iter()
                    .filter(|q| {
                        (px(q.bounds.top().as_f32() / scale) - p.y).abs() < px(1.)
                            && q.bounds.intersect(&q.content_mask.bounds).size.width
                                > gpui::ScaledPixels(0.)
                    })
                    .map(|q| px(q.bounds.left().as_f32() / scale))
                    .collect::<Vec<_>>();
                columns.sort_by(|a, b| f32::from(*a).total_cmp(&f32::from(*b)));
                columns
            };
            let first = bar_columns(rows[0]);
            assert!(
                !first.is_empty(),
                "positive control: first quote bar painted"
            );
            for row in &rows[1..] {
                let columns = bar_columns(*row);
                assert_eq!(
                    columns.len(),
                    first.len(),
                    "every continuation row paints the same quote bars: {row:?}"
                );
                for (actual, expected) in columns.iter().zip(&first) {
                    assert!(
                        (*actual - *expected).abs() <= px(1.),
                        "quote bar stays vertical: {actual:?} vs {expected:?}"
                    );
                }
            }
            for body in &body_rows {
                for q in bars.iter().filter(|q| {
                    (px(q.bounds.top().as_f32() / scale) - body.y).abs() < px(1.)
                        && q.bounds.intersect(&q.content_mask.bounds).size.width
                            > gpui::ScaledPixels(0.)
                }) {
                    assert!(
                        px(q.bounds.right().as_f32() / scale) <= body.x + px(1.),
                        "quote bars remain in the gutter, left of body glyphs"
                    );
                }
            }
            diagnostic_error!(
                "GUTTER_PAINT depth={depth} rows={} visible_bars={}",
                rows.len(),
                first.len()
            );
        });
    }
}
