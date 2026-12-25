//! A scroll the host settles while it draws is on screen without any other
//! event, in one more frame, and nothing is drawn when nothing moved (#4276).
use super::tests::viewport;
use super::typing_cost_tests::{formatted_note, in_column, open_note, InColumn};
use ::core::prelude::v1::test;
use gpui::*;
use okilum_core::open_diagnostics::capture;
use okilum_shell::reader_editor_live_preview_fixture as harness;
use okilum_shell_editor::projection::{
    ActiveSource, ConcealBias, ProjectedByte, ProjectionProvider, ProjectionStyle, SourceByte,
    SourceProjection, SourceSnapshot,
};
use std::sync::Arc;

/// Frames the host drew in `f`.
fn frames(f: impl FnOnce()) -> u64 {
    let ((), report) = capture(f);
    report
        .phases
        .get("live_prepaint")
        .map_or(0, |phase| phase.calls)
}

/// The host alone, with the caret at the start and the keyboard on it.
fn focused(cx: &mut TestAppContext) -> InColumn<'_> {
    cx.update(harness::bind_keys);
    let mut note = in_column(cx);
    let focus = note.host(|host, cx| host.focus_handle(cx));
    note.visual.update(|window, cx| focus.focus(window, cx));
    note.settle();
    note.visual.run_until_parked();
    note
}

/// Where the caret's row is drawn, and the viewport.
fn caret(note: &mut InColumn) -> (Bounds<Pixels>, Bounds<Pixels>) {
    note.host(|host, cx| {
        let at = host.input().read(cx).cursor();
        let row = host.range_to_bounds(&(at..at)).expect("the caret's row");
        (row, host.input_bounds())
    })
}

#[gpui::test]
fn a_caret_moved_out_of_view_is_revealed(cx: &mut TestAppContext) {
    let mut note = focused(cx);
    // The first key press draws once more, whatever it does.
    note.visual.simulate_keystrokes("right");
    let moved: Vec<_> = (0..3)
        .map(|_| frames(|| note.visual.simulate_keystrokes("pagedown")))
        .collect();
    let (row, view) = caret(&mut note);
    assert!(
        row.top() >= view.top() && row.bottom() <= view.bottom(),
        "the caret's row {row:?} is drawn in {view:?}"
    );
    assert_eq!(moved, [2, 2, 2], "one more frame for each move");
    let idle = frames(|| note.visual.run_until_parked());
    assert_eq!(idle, 0, "nothing moved");
    // The caret moves inside the view: one frame shows it.
    let inside = frames(|| note.visual.simulate_keystrokes("up"));
    assert_eq!(inside, 1, "the view did not move");
}

#[gpui::test]
fn typewriter_centres_a_caret_that_a_paste_wrapped(cx: &mut TestAppContext) {
    let mut note = focused(cx);
    let at = note.start_of(50);
    let input = note.host(|host, _| host.input().clone());
    input.update(note.visual, |input, cx| {
        input.set_selected_range(at..at, cx)
    });
    note.host(|host, cx| host.set_typewriter(true, cx));
    note.settle();
    let off = |note: &mut InColumn| {
        let (row, view) = caret(note);
        f32::from(row.center().y - view.center().y).abs()
    };
    assert!(off(&mut note) <= 1., "positive control: centred");
    let words = "pasted words that wrap over several rows of the column ".repeat(12);
    let drawn = frames(|| {
        note.visual.update(|window, cx| {
            input.update(cx, |input, cx| {
                input.replace_text_grouped(at..at, &words, false, window, cx)
            })
        });
        note.visual.run_until_parked();
    });
    let left = off(&mut note);
    assert!(left <= 1., "the caret is drawn {left} px off the middle");
    assert!(drawn <= 3, "{drawn} frames");
    let idle = frames(|| note.visual.run_until_parked());
    assert_eq!(idle, 0, "nothing moved");
}

/// The source with one line joined to the line before it.
struct Joined {
    source: SourceSnapshot,
    text: String,
}
impl SourceProjection for Joined {
    fn source(&self) -> &SourceSnapshot {
        &self.source
    }
    fn text(&self) -> &str {
        &self.text
    }
    fn styles(&self) -> &[ProjectionStyle] {
        &[]
    }
    fn to_projected(&self, at: SourceByte, _: ConcealBias) -> Option<ProjectedByte> {
        Some(ProjectedByte(at.0))
    }
    fn to_source(&self, at: ProjectedByte, _: ConcealBias) -> Option<SourceByte> {
        Some(SourceByte(at.0))
    }
}

/// Joins the line that starts at this byte.
struct Join(usize);
impl ProjectionProvider for Join {
    fn compose(
        &self,
        source: &SourceSnapshot,
        _: &ActiveSource,
    ) -> Option<Arc<dyn SourceProjection>> {
        let mut text = source.text.to_string();
        text.replace_range(self.0 - 1..self.0, " ");
        Some(Arc::new(Joined {
            source: source.clone(),
            text,
        }))
    }
}

/// An adopted projection joins the first line in view to the one before it:
/// its text now starts inside a longer paragraph and still keeps its place.
#[gpui::test]
fn a_first_line_joined_to_the_one_before_keeps_its_place(cx: &mut TestAppContext) {
    let mut note = focused(cx);
    let at = note.start_of(50);
    note.host(|host, cx| host.scroll_line_to_top(50, cx));
    note.settle();
    let before = note.bounds(at).expect("the line is in view").top();
    let drawn = frames(|| {
        note.host(|host, cx| host.set_projection_provider(Some(Arc::new(Join(at))), cx));
        note.visual.run_until_parked();
    });
    // The paragraph's first row is out of view; its text around `at` is not.
    let after = note.bounds(at).expect("the text is in view").top();
    let line = f32::from(before - note.host(|host, _| host.input_bounds()).top());
    assert!(line.abs() < 30., "positive control: at the top, {line}");
    let row = note.bounds(at).unwrap().size.height;
    assert!(
        (after - before).abs() < row / 2.,
        "the text moved from {before:?} to {after:?}"
    );
    assert_eq!(drawn, 2, "one more frame");
    let idle = frames(|| {
        note.visual.update(|window, _| window.refresh());
        note.visual.run_until_parked();
    });
    assert_eq!(idle, 1, "nothing moved");
}

/// Lines lower and higher than a plain row: typewriter settles on each and
/// then draws nothing more.
#[gpui::test]
fn typewriter_settles_on_every_kind_of_line(cx: &mut TestAppContext) {
    let code = "```rust\nfn first() {}\n\nfn second() {}\n```\n\n";
    let text = format!("{}{code}{}", formatted_note(80), formatted_note(80));
    let mut note = open_note(&text, true, cx);
    note.visual
        .update(|_, cx| harness::set_typewriter_mode(true, cx));
    let first = text.find("fn first").unwrap();
    let after = first + text[first..].find("## ").unwrap();
    let lines = text[after..].match_indices('\n').take(8);
    let places: Vec<_> = [first, text.find("fn second").unwrap(), after]
        .into_iter()
        .chain(lines.map(|(at, _)| after + at + 1))
        .collect();
    for at in places {
        note.place_caret(at);
        let still = frames(|| {
            note.visual.update(|window, _| window.refresh());
            note.visual.run_until_parked();
        });
        assert_eq!(still, 1, "nothing moved: {:?}", &text[at..at + 12]);
        let row = viewport::range_to_bounds(&note.reader, note.visual, &(at..at)).unwrap();
        let view = viewport::input_bounds(&note.reader, note.visual);
        let off = f32::from(row.top() - view.center().y).abs();
        assert!(
            off < 30.,
            "{off} px off the middle: {:?}",
            &text[at..at + 12]
        );
    }
}

/// Every kind of line at the top of the view: a frame that moves nothing asks
/// for no other.
#[gpui::test]
fn a_still_view_is_drawn_once(cx: &mut TestAppContext) {
    let note = open_note(&formatted_note(200), true, cx);
    for line in 80..90 {
        viewport::scroll_line_to_top(&note.reader, note.visual, line);
        note.visual.run_until_parked();
        let still = frames(|| {
            note.visual.update(|window, _| window.refresh());
            note.visual.run_until_parked();
        });
        assert_eq!(still, 1, "line {line}");
    }
}
