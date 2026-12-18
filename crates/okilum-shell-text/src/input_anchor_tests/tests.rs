use super::{assert_held, draw};
use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::{
    input::{EditorState, WrappingIndent},
    Root,
};
use okilum_shell_editor::live_preview_host::LivePreviewHost;
use okilum_shell_editor::projection::{
    ActiveSource, ConcealBias, LineScale, ProjectedByte, ProjectionProvider, ProjectionStyle,
    SourceByte, SourceProjection, SourceSnapshot,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

const HEADINGS: usize = 12;

/// An identity projection whose first lines are headings at twice the size;
/// while `raw` is set it has no projection, so the editor lays the note out
/// as source, as Live Preview does until a background classification comes.
struct Headings {
    raw: AtomicBool,
}
struct HeadingProjection {
    source: SourceSnapshot,
    scales: Vec<LineScale>,
}
impl ProjectionProvider for Headings {
    fn compose(
        &self,
        source: &SourceSnapshot,
        _: &ActiveSource,
    ) -> Option<Arc<dyn SourceProjection>> {
        if self.raw.load(Ordering::SeqCst) {
            return None;
        }
        Some(Arc::new(HeadingProjection {
            source: source.clone(),
            scales: (0..HEADINGS)
                .map(|line| LineScale {
                    line,
                    scale: 2.,
                    hang: 0,
                })
                .collect(),
        }))
    }
}
impl SourceProjection for HeadingProjection {
    fn line_scales(&self) -> &[LineScale] {
        &self.scales
    }
    fn source(&self) -> &SourceSnapshot {
        &self.source
    }
    fn text(&self) -> &str {
        &self.source.text
    }
    fn styles(&self) -> &[ProjectionStyle] {
        &[]
    }
    /// Like Live Preview, an offset inside a CRLF is not a boundary.
    fn to_projected(&self, source: SourceByte, _: ConcealBias) -> Option<ProjectedByte> {
        let text = self.source.text.as_bytes();
        let inside_crlf = source.0 > 0
            && text.get(source.0 - 1) == Some(&b'\r')
            && text.get(source.0) == Some(&b'\n');
        (source.0 <= text.len() && !inside_crlf).then_some(ProjectedByte(source.0))
    }
    fn to_source(&self, projected: ProjectedByte, _: ConcealBias) -> Option<SourceByte> {
        (projected.0 <= self.source.text.len()).then_some(SourceByte(projected.0))
    }
}

// Kit 1.0 (#4007): the projection is painted by the Live Preview host over
// the shared `EditorState`; the host is the mounted editor under test.
struct Surface(Entity<LivePreviewHost>);
impl Render for Surface {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.0.clone())
    }
}

type Mounted<'a> = (
    Entity<EditorState>,
    Entity<LivePreviewHost>,
    &'a mut VisualTestContext,
);

/// An editor at the top of the note with the caret at `caret`.
fn editor_at<'a>(
    cx: &'a mut TestAppContext,
    text: &str,
    provider: Arc<dyn ProjectionProvider>,
    caret: usize,
) -> Mounted<'a> {
    cx.update(crate::test_init);
    let mut handles = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .line_number(false)
                .folding(false)
                .searchable(false)
                .soft_wrap(true)
                .wrapping_indent(WrappingIndent::None);
            state.set_value(text.to_owned(), window, cx);
            state
        });
        let host = cx.new(|cx| {
            let mut host = LivePreviewHost::new(state.clone(), cx);
            host.set_projection_provider(Some(provider), cx);
            host
        });
        host.read(cx).focus_handle(cx).focus(window, cx);
        handles = Some((state, host.clone()));
        let view = cx.new(|_| Surface(host));
        Root::new(view, window, cx)
    });
    visual.simulate_resize(size(px(800.), px(400.)));
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    let (input, host) = handles.unwrap();
    input.update(visual, |state, cx| {
        state.set_selected_range(caret..caret, cx)
    });
    visual.run_until_parked();
    (input, host, visual)
}

/// A scrolled editor with the caret on the last line, in view.
fn scrolled_editor<'a>(
    cx: &'a mut TestAppContext,
    text: &str,
    provider: Arc<dyn ProjectionProvider>,
) -> Mounted<'a> {
    let (input, host, visual) = editor_at(cx, text, provider, text.len());
    let bounds = host.read_with(visual, |host, _| host.input_bounds());
    visual.simulate_event(ScrollEvent {
        position: bounds.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-100_000.))),
        ..Default::default()
    });
    visual.run_until_parked();
    (input, host, visual)
}

/// Enter on the last line with rows above that lose height while the edit
/// is laid out as source and regain it at adoption. Without an anchor on
/// that frame the rows above moved by their height change on every Enter.
#[gpui::test]
fn rows_changing_height_above_an_edit_never_move_the_view(cx: &mut TestAppContext) {
    let headings: String = (0..HEADINGS).map(|i| format!("Heading {i}\n")).collect();
    let body: String = (0..60).map(|i| format!("body line {i}\n")).collect();
    let text = format!("{headings}{body}");
    let provider = Arc::new(Headings {
        raw: AtomicBool::new(false),
    });
    let (input, host, visual) = scrolled_editor(cx, &text, provider.clone());
    let provider_ref = provider.clone() as Arc<dyn ProjectionProvider>;
    // The start of the last body line, right above the caret.
    let reference = text.len() - "body line 59\n".len();
    draw(&host, reference, visual);
    let mut before = draw(&host, reference, visual);
    host.read_with(visual, |state, _| {
        assert!(
            state.scroll_offset().y < px(-200.),
            "positive control: the editor is scrolled"
        )
    });
    assert!(before.caret.is_some() && before.reference.is_some());
    for key in 1..=10 {
        provider.raw.store(true, Ordering::SeqCst);
        visual.update(|window, cx| {
            window.dispatch_keystroke(Keystroke::parse("enter").unwrap(), cx);
        });
        let edit = draw(&host, reference, visual);
        input.read_with(visual, |state, _| {
            assert_eq!(
                state.value().len(),
                text.len() + key,
                "Enter {key} reached the editor"
            )
        });
        assert_held(&before, &edit, &format!("Enter {key}, drawn as source"));
        provider.raw.store(false, Ordering::SeqCst);
        let _ = &provider_ref;
        let adopted = draw(&host, reference, visual);
        assert_held(&edit, &adopted, &format!("Enter {key}, projection adopted"));
        before = adopted;
    }
}

// #1621 diagnostics: one frame record per laid-out keystroke.
/// Each laid-out keystroke leaves one frame record: the raw edit frame held by
/// the row it starts on, then the adoption held by the caret.
#[gpui::test]
fn layout_frames_name_the_raw_edit_frame_and_its_anchor(cx: &mut TestAppContext) {
    let headings: String = (0..HEADINGS).map(|i| format!("Heading {i}\n")).collect();
    let body: String = (0..60).map(|i| format!("body line {i}\n")).collect();
    let text = format!("{headings}{body}");
    let provider = Arc::new(Headings {
        raw: AtomicBool::new(false),
    });
    let (_input, host, visual) = scrolled_editor(cx, &text, provider.clone());
    let provider_ref = provider.clone() as Arc<dyn ProjectionProvider>;
    let _ = &provider_ref;
    draw(&host, 0, visual);
    provider.raw.store(true, Ordering::SeqCst);
    visual.update(|window, cx| {
        window.dispatch_keystroke(Keystroke::parse("enter").unwrap(), cx);
    });
    draw(&host, 0, visual);
    provider.raw.store(false, Ordering::SeqCst);
    draw(&host, 0, visual);
}

fn scroll_y(host: &Entity<LivePreviewHost>, visual: &mut VisualTestContext) -> f32 {
    f32::from(host.read_with(visual, |host, _| host.scroll_offset().y))
}

/// Draw the edit as source, then adopt the classification again, and check
/// that the view at the top of the note is where it was before the edit.
/// `edit` makes the change while the provider has no projection.
fn assert_top_held_across_a_raw_frame(
    cx: &mut TestAppContext,
    edit: impl FnOnce(&Entity<EditorState>, &mut VisualTestContext),
    setup: impl FnOnce(&Entity<EditorState>, &Entity<LivePreviewHost>, &mut VisualTestContext),
    what: &str,
) {
    let headings: String = (0..HEADINGS).map(|i| format!("Heading {i}\n")).collect();
    let body: String = (0..60).map(|i| format!("body line {i}\n")).collect();
    let text = format!("{headings}{body}");
    let provider = Arc::new(Headings {
        raw: AtomicBool::new(false),
    });
    let heading = text.find("Heading 5").unwrap();
    let (input, host, visual) = editor_at(cx, &text, provider.clone(), heading + "Heading 5".len());
    let provider_ref = provider.clone() as Arc<dyn ProjectionProvider>;
    setup(&input, &host, visual);
    draw(&host, heading, visual);
    let before = draw(&host, heading, visual);
    let top = before.reference.expect("the heading is in view");
    assert!(
        scroll_y(&host, visual).abs() < 0.5,
        "{what}: control, the note is at its top"
    );

    provider.raw.store(true, Ordering::SeqCst);
    edit(&input, visual);
    let raw = draw(&host, heading, visual);
    // Positive control: this frame is drawn raw, the five headings above lose
    // half their height, and the anchor's scroll down is clamped at the top.
    let line = raw.line;
    let raw_top = raw.reference.expect("the heading stays in view");
    let rows_up = f32::from(top - raw_top) / f32::from(line);
    assert!(
        (rows_up - 5.).abs() < 0.05,
        "{what}: control, the raw frame moved the heading {rows_up} rows"
    );
    assert!(
        scroll_y(&host, visual).abs() < 0.5,
        "{what}: control, clamped at the top"
    );

    provider.raw.store(false, Ordering::SeqCst);
    let _ = &provider_ref;
    for frame in ["adopted", "settled"] {
        let after = draw(&host, heading, visual);
        let scroll = scroll_y(&host, visual);
        assert!(
            scroll.abs() < 0.5,
            "{what}, {frame}: the note scrolled by {scroll} px (one row is {line:?})"
        );
        let moved = f32::from(after.reference.expect("the heading is in view") - top);
        assert!(
            moved.abs() < 0.5,
            "{what}, {frame}: the heading moved by {moved} px from before the edit"
        );
    }
}

/// #1304 (#1266): typing at the top of a note while the edit falls back to a
/// raw frame. The clamp at the top kept none of that frame's correction, and
/// the full reverse correction from the raw rows scrolled the note down by the
/// height the rows above lost.
#[gpui::test]
fn typing_at_the_top_through_a_raw_frame_keeps_the_view(cx: &mut TestAppContext) {
    assert_top_held_across_a_raw_frame(
        cx,
        |_, visual| visual.simulate_input("x"),
        |_, _, _| {},
        "typing",
    );
}

/// #1304 (#1266): Undo at the top of a note while the edit falls back to a
/// raw frame. Anchored from the raw layout, the next frame scrolled the note.
#[gpui::test]
fn undo_at_the_top_through_a_raw_frame_keeps_the_view(cx: &mut TestAppContext) {
    assert_top_held_across_a_raw_frame(
        cx,
        |input, visual| {
            let typed = input.read_with(visual, |state, _| state.value().len());
            visual.update(|window, cx| {
                window.dispatch_action(Box::new(gpui_component::input::Undo), cx)
            });
            input.read_with(visual, |state, _| {
                assert_eq!(state.value().len(), typed - 1, "Undo reached the editor")
            });
        },
        |input, host, visual| {
            visual.simulate_input("x");
            draw(host, 0, visual);
            input.read_with(visual, |state, _| {
                assert!(state.value().contains("Heading 5x"), "the typed character")
            });
        },
        "Undo",
    );
}

/// #1304: the classified frame before the raw ones showed a lone `\r`; its
/// `\n` was typed while the note drew raw. The edit since that frame starts
/// inside the CRLF, which the projection does not map: the adoption must not
/// anchor there (it panicked in `project_offset`, #1320's outline test).
#[gpui::test]
fn a_reference_edit_start_inside_a_crlf_is_not_an_anchor(cx: &mut TestAppContext) {
    let headings: String = (0..HEADINGS).map(|i| format!("Heading {i}\n")).collect();
    let body: String = (0..60).map(|i| format!("body line {i}\n")).collect();
    let text = format!("{headings}{body}");
    let provider = Arc::new(Headings {
        raw: AtomicBool::new(false),
    });
    // Typed at a line start, the `\r` stays alone until its `\n` comes.
    let at = text.find("Heading 5").unwrap();
    let heading = text.find("Heading 4").unwrap();
    let (input, host, visual) = editor_at(cx, &text, provider.clone(), at);
    let provider_ref = provider.clone() as Arc<dyn ProjectionProvider>;
    visual.simulate_input("\r");
    draw(&host, heading, visual);
    draw(&host, heading, visual);
    provider.raw.store(true, Ordering::SeqCst);
    visual.simulate_input("\n");
    draw(&host, heading, visual);
    input.read_with(visual, |state, _| {
        assert_eq!(
            &state.value()[at..at + 3],
            "\r\nH",
            "control: the CRLF was completed in the raw frame"
        )
    });
    provider.raw.store(false, Ordering::SeqCst);
    let _ = &provider_ref;
    let adopted = draw(&host, heading, visual);
    assert!(adopted.reference.is_some(), "the heading stays in view");
}
