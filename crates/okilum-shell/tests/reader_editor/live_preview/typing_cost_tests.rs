//! What one typed letter costs in the editor (#3564).
use super::tests::viewport;
use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::input::EditorState;
use okilum_core::open_diagnostics::{capture, Report};
use okilum_shell::reader_editor_live_preview_fixture::{self as harness, LivePreviewReader, Opts};
use okilum_shell_editor::live_preview_host::{LivePreviewHost, SourceHit};
use std::time::Instant;

/// One line of each kind Live Preview decorates, about 110 bytes each.
const LINES: [&str; 8] = [
    "## Passage about the harbor and the boats that return with the evening tide from the outer islands",
    "The **careful record** keeps *small details* beside `field notes`, and Mara reads the ledger once more today.",
    "- Observe the **river** before noon, then compare it with the [travel notes](Other.md) from the last crossing.",
    "- [ ] Record the next crossing with *exact* times, the `route` that was taken and the weather over the bay",
    "- [x] Fold the letter, return the **lantern** to the window and close the ledger for the day #harbor",
    "> The harbor keeps a different rhythm after sunset, and *nobody* in the village seems to mind the change.",
    "1. Follow the narrow path past the ~~old~~ stone bridge toward the [[Harbor journal]] and the weathered roofs.",
    "Every journey left a different **story** in the ledger, though the *road* itself seemed unchanged at noon.",
];

/// `lines` formatted lines, each its own block.
pub(super) fn formatted_note(lines: usize) -> String {
    let mut note = String::new();
    for line in 0..lines {
        note.push_str(LINES[line % LINES.len()]);
        note.push_str(if line % LINES.len() < 7 { "\n" } else { "\n\n" });
    }
    note
}

pub(super) struct Note<'a> {
    pub reader: LivePreviewReader,
    pub visual: &'a mut VisualTestContext,
    _files: tempfile::TempDir,
}

/// `text` open for editing in a 1366 x 768 window, classified and drawn.
pub(super) fn open_note<'a>(text: &str, live: bool, cx: &'a mut TestAppContext) -> Note<'a> {
    let files = tempfile::tempdir().unwrap();
    let vault = files.path().join("notes");
    std::fs::create_dir(&vault).unwrap();
    std::fs::write(vault.join("Note.md"), text).unwrap();
    std::fs::write(vault.join("Other.md"), "# Other\n").unwrap();
    cx.update(|cx| {
        harness::test_init(cx);
        harness::bind_keys(cx);
        harness::install_ui_state(&files.path().join("state"), cx);
        harness::set_test_session_directory(files.path().join("history"), cx);
    });
    let (reader, visual) = LivePreviewReader::open(
        Opts {
            vault: Some(vault),
            note: Some("Note.md".into()),
            index_dir: Some(files.path().join("index")),
            ..Default::default()
        },
        cx,
    );
    visual.simulate_resize(size(px(1366.), px(768.)));
    visual.run_until_parked();
    reader.update_in(visual, |reader, window| {
        reader.toggle_source(window);
        reader.set_live_preview(live, window);
    });
    for _ in 0..3 {
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
    }
    reader.read_with(visual, |reader, _| {
        assert_eq!(reader.live_preview_enabled(), live);
        assert_eq!(reader.live_preview_accepted().is_some(), live);
    });
    Note {
        reader,
        visual,
        _files: files,
    }
}

impl Note<'_> {
    pub fn text(&self) -> String {
        self.reader.read_with(self.visual, |reader, cx| {
            reader.editing_input().read(cx).value().to_string()
        })
    }

    pub fn place_caret(&mut self, at: usize) {
        let input = self
            .reader
            .read_with(self.visual, |reader, _| reader.editing_input());
        self.visual.update(|_, cx| {
            input.update(cx, |input, cx| {
                input.set_selected_range_with_direction(at..at, false, cx)
            })
        });
        self.visual.run_until_parked();
    }
}

pub(super) fn spread(samples: &mut [f64]) -> String {
    samples.sort_by(f64::total_cmp);
    let at = |q: f64| samples[((samples.len() - 1) as f64 * q).round() as usize];
    format!("{:7.3} [{:.3}..{:.3}]", at(0.5), at(0.1), at(0.9))
}

/// The cost of a letter by phase, printed for `cargo test --release`:
/// `-- --ignored --nocapture --test-threads=1 typing_cost_profile`.
/// `key` is the key press up to the drawn frame; `settle` is everything the
/// key leaves behind, the background classification and its frame included.
/// Text is shaped by the platform's own text system. Nothing is asserted
/// about time: only two builds on one host in one job compare.
#[test]
#[ignore = "a measurement, not a check"]
fn typing_cost_profile() {
    let keys: usize = std::env::var("OKILUM_TYPING_KEYS")
        .ok()
        .and_then(|keys| keys.parse().ok())
        .unwrap_or(60);
    let label = std::env::var("OKILUM_TYPING_LABEL").unwrap_or_default();
    for (name, lines) in [("3KB", 27), ("22KB", 200)] {
        let text = formatted_note(lines);
        for live in [false, true] {
            for (place, at) in [("start", 0), ("middle", text.len() / 2)] {
                // A list or heading marker is not prose: type inside a word.
                let at = at + text[at..].find("the ").unwrap() + 2;
                let mut cx = real_text_context();
                {
                    let mut note = open_note(&text, live, &mut cx);
                    note.place_caret(at);
                    measure(&mut note, keys, &format!("{label} {name} {live} {place}"));
                    if live {
                        // The first letter scrolled to the caret.
                        let caret = viewport::range_to_bounds(&note.reader, note.visual, &(at..at));
                        assert!(caret.is_some(), "the caret is in view");
                    }
                    assert_eq!(note.text().len(), text.len() + keys + WARM_UP);
                }
                cx.executor().forbid_parking();
                cx.quit();
            }
        }
    }
}

const WARM_UP: usize = 10;

/// A test app that shapes text with the platform's fonts.
pub(super) fn real_text_context() -> TestAppContext {
    TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        okilum_shell_platform::platform::text_platform::shaper(
            gpui_platform::current_platform(true).text_system(),
        ),
    )
}

fn measure(note: &mut Note, keys: usize, name: &str) {
    let mut rows: std::collections::BTreeMap<String, Vec<f64>> = Default::default();
    let key = Keystroke::parse("x").unwrap();
    for round in 0..WARM_UP + keys {
        let started = Instant::now();
        let mut edit = 0.;
        let ((), frame) = capture(|| {
            note.visual.update(|window, cx| {
                window.dispatch_keystroke(key.clone(), cx);
                edit = started.elapsed().as_secs_f64() * 1000.;
            })
        });
        let total = started.elapsed().as_secs_f64() * 1000.;
        let settling = Instant::now();
        let ((), settle) = capture(|| note.visual.run_until_parked());
        let settled = settling.elapsed().as_secs_f64() * 1000.;
        if round < WARM_UP {
            continue;
        }
        let mut add = |phase: String, ms: f64| rows.entry(phase).or_default().push(ms);
        let phases = |report: &Report| {
            report
                .phases
                .iter()
                .filter(|(phase, _)| phase.starts_with("live_"))
                .map(|(phase, m)| (*phase, m.duration_ms))
                .collect::<Vec<_>>()
        };
        let host: f64 = phases(&frame).iter().map(|(_, ms)| ms).sum();
        add("key total".into(), total);
        add("key edit".into(), edit);
        add("key other".into(), total - edit - host);
        for (phase, ms) in phases(&frame) {
            add(format!("key {phase}"), ms);
        }
        let frames = |report: &Report| {
            report
                .phases
                .get("live_paint")
                .map_or(0., |paint| paint.calls as f64)
        };
        add("key frame count".into(), frames(&frame));
        add("settle frame count".into(), frames(&settle));
        add("settle total".into(), settled);
        add(
            "settle frames".into(),
            phases(&settle).iter().map(|(_, ms)| ms).sum(),
        );
    }
    for (phase, samples) in &mut rows {
        println!("TYPING {name:28} {phase:26} {}", spread(samples));
    }
}

const VIEW: Size<Pixels> = size(px(1366.), px(768.));
#[cfg(target_os = "macos")]
const UNDO: &str = "cmd-z";
#[cfg(not(target_os = "macos"))]
const UNDO: &str = "ctrl-z";

impl Note<'_> {
    fn draw(&mut self) {
        for _ in 0..2 {
            self.draw_once();
        }
    }

    fn draw_once(&mut self) {
        self.visual.run_until_parked();
        self.visual.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }

    /// Where every seventh byte is drawn at the top, in the middle and at
    /// the end of the note.
    fn picture(&mut self) -> Vec<(usize, Bounds<Pixels>)> {
        let kept = viewport::scroll_offset(&self.reader, self.visual);
        let mut drawn = Vec::new();
        for y in [0., -900., -1_000_000.] {
            viewport::set_scroll_offset(&self.reader, self.visual, point(px(0.), px(y)));
            self.draw_once();
            drawn.extend(self.view());
        }
        viewport::set_scroll_offset(&self.reader, self.visual, kept);
        drawn
    }

    /// Where every seventh byte in view is drawn.
    fn view(&mut self) -> Vec<(usize, Bounds<Pixels>)> {
        let text = self.text();
        // Only the lines around the ones in view: a long note has many more.
        let rows = viewport::visible_row_range(&self.reader, self.visual).expect("rows in view");
        let ends = text.match_indices('\n').map(|(at, _)| at + 1);
        let starts: Vec<_> = [0].into_iter().chain(ends).collect();
        let from = starts[rows.start.saturating_sub(6)];
        let to = starts.get(rows.end + 6).copied().unwrap_or(text.len());
        (0..to)
            .step_by(7)
            .filter(|at| *at >= from)
            .filter(|at| text.is_char_boundary(*at))
            .filter_map(|at| {
                viewport::range_to_bounds(&self.reader, self.visual, &(at..at))
                    .map(|bounds| (at, bounds))
            })
            .collect()
    }

    /// The note is drawn as if every row had just been laid out: a resized
    /// window drops all kept heights.
    fn assert_drawn_as_anew(&mut self, edit: &str) {
        self.draw();
        let drawn = self.picture();
        assert!(drawn.len() > 60, "{edit}: {} places drawn", drawn.len());
        self.visual.simulate_resize(VIEW + size(px(0.), px(1.)));
        self.draw();
        self.visual.simulate_resize(VIEW);
        self.draw();
        assert_eq!(drawn, self.picture(), "{edit}");
    }
}

/// Every kind of line and block, with a line of 3,000 bytes, twice, so
/// both an edited and an untouched copy are far from each other.
fn mixed_note() -> String {
    let long = "A long line keeps **one** paragraph going over the bay. ".repeat(54);
    let part = format!(
        "{}\n{long}\n\n```text\nroute: river\npace: steady\n```\n\n\
         | Place | State |\n| --- | --- |\n| Harbor | Quiet |\n\n\
         - outer item\n  - inner item that is long enough to wrap: {}\n\n",
        formatted_note(40),
        "words and more words ".repeat(12),
    );
    format!("# First\n\n{part}# Second\n\n{part}The last line")
}

fn edits_draw_as_anew(cx: &mut TestAppContext) {
    let original = mixed_note();
    let mut note = open_note(&original, true, cx);
    note.assert_drawn_as_anew("opened");
    let second = original.find("# Second").unwrap();
    let find = |text: &str| second + original[second..].find(text).unwrap();
    for (name, at) in [
        ("start", 0),
        ("heading", 4),
        ("middle", find("Every journey") + 8),
        ("list", find("inner item") + 5),
        ("quote", find("> The harbor") + 6),
        ("task", find("- [ ] Record") + 9),
        ("fence", find("route: river") + 5),
        ("fence mark", find("```text") + 3),
        ("table", find("Harbor | Quiet") + 3),
        ("long line", find("A long line") + 1500),
        ("end", original.len()),
    ] {
        note.place_caret(at);
        for (key, typed) in [("x", "x"), ("enter", "\n")] {
            note.visual.simulate_keystrokes(key);
            let text = note.text();
            assert!(text.len() > original.len(), "{name}: {key} edits");
            if typed == "x" {
                assert_eq!(
                    text,
                    format!("{}x{}", &original[..at], &original[at..]),
                    "{name}"
                );
            }
            note.assert_drawn_as_anew(&format!("{name}: {key}"));
            for _ in 0..3 {
                if note.text() != original {
                    note.visual.simulate_keystrokes(UNDO);
                    note.visual.run_until_parked();
                }
            }
            assert_eq!(note.text(), original, "{name}: undo of {key}");
            note.assert_drawn_as_anew(&format!("{name}: undo of {key}"));
            note.place_caret(at);
        }
    }
}

#[gpui::test]
fn an_edit_draws_every_row_as_a_new_layout_does(cx: &mut TestAppContext) {
    edits_draw_as_anew(cx);
}

/// The same with real glyph widths, wrapping and fallback fonts.
#[cfg(target_os = "linux")]
#[test]
fn an_edit_draws_every_row_as_a_new_layout_does_with_real_text() {
    let mut cx = real_text_context();
    edits_draw_as_anew(&mut cx);
    cx.quit();
}

#[gpui::test]
fn a_composition_draws_every_row_as_a_new_layout_does(cx: &mut TestAppContext) {
    let original = mixed_note();
    let mut note = open_note(&original, true, cx);
    let at = original.rfind("Every journey").unwrap() + 6;
    note.place_caret(at);
    let host = note
        .reader
        .read_with(note.visual, |reader, _| reader.editing_live_host());
    for composing in ["k", "か", "かわ"] {
        host.update_in(note.visual, |host, window, cx| {
            host.replace_and_mark_text_in_range(None, composing, None, window, cx);
            assert!(host.marked_text_range(window, cx).is_some());
        });
        let expected = format!("{}{composing}{}", &original[..at], &original[at..]);
        assert_eq!(note.text(), expected);
        note.assert_drawn_as_anew(composing);
    }
    host.update_in(note.visual, |host, window, cx| {
        host.replace_text_in_range(None, "川", window, cx);
        assert!(host.marked_text_range(window, cx).is_none());
    });
    let expected = format!("{}川{}", &original[..at], &original[at..]);
    assert_eq!(note.text(), expected);
    note.assert_drawn_as_anew("committed");
}

/// Rows built by one letter: in its frame, and in all that follows it.
fn rows_built(lines: usize, cx: &mut TestAppContext) -> (u64, u64, u64) {
    let text = formatted_note(lines);
    let mut note = open_note(&text, true, cx);
    note.place_caret(text[text.len() / 2..].find("the ").unwrap() + text.len() / 2 + 2);
    note.visual.simulate_keystrokes("x");
    note.draw();
    let rows = |report: &Report| report.phases.get("live_row").map_or(0, |row| row.calls);
    let maps = |report: &Report| {
        report
            .phases
            .get("live_leaf_map")
            .map_or(0, |map| map.calls)
    };
    let ((), frame) = capture(|| {
        note.visual.update(|window, cx| {
            window.dispatch_keystroke(Keystroke::parse("x").unwrap(), cx);
        })
    });
    let ((), settle) = capture(|| note.visual.run_until_parked());
    let frames = settle.phases["live_paint"].calls;
    assert_eq!(frame.phases["live_paint"].calls, 1, "one frame per letter");
    assert!(frames > 0, "the classified note is drawn");
    (
        rows(&frame),
        rows(&settle) / frames,
        maps(&frame) + maps(&settle),
    )
}

/// A line out of view is neither built nor shaped nor mapped again by a
/// letter typed elsewhere, however long the note is.
#[gpui::test]
fn a_letter_builds_only_the_rows_in_view(cx: &mut TestAppContext) {
    let (frame, settled, maps) = rows_built(200, cx);
    assert!(frame > 0, "positive control: the edited row is counted");
    // 768 px hold at most 33 rows; the overscan adds 9 on each side.
    assert!(frame <= 52, "{frame} rows for the letter");
    assert!(settled <= 52, "{settled} rows for the classified note");
    assert!(maps <= 24, "{maps} source maps");
}

#[gpui::test]
fn the_rows_a_letter_builds_do_not_grow_with_the_note(cx: &mut TestAppContext) {
    let (frame, settled, _) = rows_built(800, cx);
    assert!(frame <= 52 && settled <= 52, "{frame}, {settled} rows");
}

/// Opening a side panel changes the width of the note without a new window
/// size: no row keeps the height of the old width.
#[gpui::test]
fn a_new_width_lays_out_every_row(cx: &mut TestAppContext) {
    let mut note = open_note(&mixed_note(), true, cx);
    note.assert_drawn_as_anew("opened");
    // Narrow enough for the panel to take room from the text itself.
    let narrow = size(px(1000.), VIEW.height);
    for (window, panel) in [
        (narrow, false),
        (narrow, true),
        (narrow, false),
        (VIEW, true),
        (VIEW, false),
    ] {
        note.visual.simulate_resize(window);
        note.draw();
        let before = viewport::input_bounds(&note.reader, note.visual).size.width;
        note.reader
            .update(note.visual, |reader| reader.set_notes_panel(panel));
        // One frame: the kept heights are of the other width.
        note.visual.run_until_parked();
        let first = note.view();
        note.draw();
        assert_eq!(first, note.view(), "panel {panel} in {window:?}");
        if panel {
            let after = viewport::input_bounds(&note.reader, note.visual).size.width;
            assert!(after < before, "positive control: the panel takes room");
        }
    }
    note.assert_drawn_as_anew("resized");
}

/// The host alone in a column whose width and text wrapping its own view
/// sets: the host learns of neither before the frame is laid out.
struct Column {
    host: Entity<LivePreviewHost>,
    width: Pixels,
    nowrap: bool,
}
impl Render for Column {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let column = div().w(self.width).h(px(600.));
        let column = if self.nowrap {
            column.whitespace_nowrap()
        } else {
            column
        };
        column.child(self.host.clone())
    }
}

pub(super) struct InColumn<'a> {
    column: Entity<Column>,
    pub visual: &'a mut VisualTestContext,
    text: String,
}

const WIDE: f32 = 900.;
const LINES_IN_COLUMN: usize = 120;

/// 120 paragraphs that wrap, more in a narrower column, drawn at [`WIDE`].
pub(super) fn in_column(cx: &mut TestAppContext) -> InColumn<'_> {
    cx.update(harness::test_init);
    let words = "words that wrap in a column of any width, more in a narrow one, ".repeat(4);
    let text: String = (0..LINES_IN_COLUMN)
        .map(|line| format!("{line} {words}\n"))
        .collect();
    let (column, visual) = cx.add_window_view(|window, cx| {
        let input = cx.new(|cx| EditorState::new(window, cx).default_value(text.clone()));
        let host = cx.new(|cx| LivePreviewHost::new(input.clone(), cx));
        Column {
            host,
            width: px(WIDE),
            nowrap: false,
        }
    });
    let mut note = InColumn {
        column,
        visual,
        text,
    };
    note.settle();
    let ((), again) = capture(|| note.draw());
    let built = again.phases["live_row"].calls;
    assert!(
        built < 60,
        "positive control: heights are kept, {built} rows"
    );
    note
}

impl InColumn<'_> {
    fn draw(&mut self) {
        self.visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }
    pub fn settle(&mut self) {
        for _ in 0..3 {
            self.visual
                .update(|window, cx| window.simulate_next_frame(cx));
            self.draw();
        }
    }
    pub fn host<R>(
        &mut self,
        f: impl FnOnce(&mut LivePreviewHost, &mut Context<LivePreviewHost>) -> R,
    ) -> R {
        let host = self
            .column
            .read_with(self.visual, |column, _| column.host.clone());
        host.update(self.visual, f)
    }
    pub fn bounds(&mut self, at: usize) -> Option<Bounds<Pixels>> {
        self.host(|host, _| host.range_to_bounds(&(at..at)))
    }
    pub fn start_of(&self, line: usize) -> usize {
        self.text.match_indices('\n').nth(line - 1).unwrap().0 + 1
    }
    fn view(&mut self) -> Vec<(usize, Bounds<Pixels>)> {
        let at = (0..self.text.len()).step_by(7);
        self.host(|host, _| {
            at.filter_map(|at| host.range_to_bounds(&(at..at)).map(|bounds| (at, bounds)))
                .collect()
        })
    }
    /// Rows in view follow each other, and a press on any of them lands on
    /// the byte drawn there.
    fn assert_rows_are_apart_and_take_presses(&mut self) {
        let view = self.view();
        assert!(view.len() > 20, "{} places", view.len());
        let mut last = view[0].1;
        for (at, bounds) in view {
            assert!(
                bounds.top() == last.top() || bounds.top() >= last.bottom() - px(0.5),
                "{at}: {bounds:?} over {last:?}"
            );
            last = bounds;
            let press = point(bounds.left() + px(1.), bounds.center().y);
            if self.host(|host, _| host.input_bounds().contains(&press)) {
                let hit = self.host(|host, cx| host.drop_target(press, cx));
                let Some(SourceHit::Text(hit)) = hit else {
                    panic!("{at}: no text under {press:?}")
                };
                // A narrow glyph's right half belongs to the next byte.
                assert!(hit.abs_diff(at) <= 1, "{at}: the press landed on {hit}");
            }
        }
    }
}

/// The host cannot know a new width before its frame is laid out. That very
/// frame must already draw no row over another.
#[gpui::test]
fn the_first_frame_of_a_new_width_draws_every_row_at_its_height(cx: &mut TestAppContext) {
    let mut note = in_column(cx);
    let wide = note.view();
    for width in [300., WIDE] {
        note.column
            .update(note.visual, |column, _| column.width = px(width));
        note.draw();
        note.assert_rows_are_apart_and_take_presses();
        let first = note.view();
        note.settle();
        assert_eq!(first, note.view(), "{width}");
    }
    assert_eq!(wide, note.view());
}

/// The host lays the flow out twice in the first frame of a new width; a
/// press in that very frame still reaches the rows it painted (#4260).
#[gpui::test]
fn the_first_frame_of_a_new_width_takes_a_press(cx: &mut TestAppContext) {
    let mut note = in_column(cx);
    let input = note.host(|host, _| host.input().clone());
    for width in [300., WIDE] {
        // Before the frame: a caret move after it would draw another one.
        input.update(note.visual, |input, cx| input.set_selected_range(0..0, cx));
        note.settle();
        note.column
            .update(note.visual, |column, _| column.width = px(width));
        note.draw();
        let view = note.view();
        let (at, bounds) = view[view.len() / 2];
        assert!(at > 0);
        let press = point(bounds.left() + px(1.), bounds.center().y);
        note.visual.simulate_click(press, Modifiers::default());
        let caret = input.read_with(note.visual, |input, _| input.selected_range());
        assert!(
            caret.is_empty() && caret.start.abs_diff(at) <= 1,
            "{width}: a press at {at} put the caret at {caret:?}"
        );
    }
}

/// A side panel opened and closed twice: the paragraph at the top of the
/// view stays there, in the first frame and after, wherever the note is
/// scrolled. Near its end the narrow column needs more scroll than the wide
/// one had.
#[gpui::test]
fn a_new_width_keeps_the_reading_position(cx: &mut TestAppContext) {
    let mut note = in_column(cx);
    for line in [10, 60, 95, 108] {
        note.host(|host, cx| host.scroll_line_to_top(line, cx));
        note.settle();
        let at = note.start_of(line);
        let top = note.bounds(at).expect("the line is at the top").top();
        for width in [400., WIDE, 300., WIDE] {
            note.column
                .update(note.visual, |column, _| column.width = px(width));
            note.draw();
            let first = note.bounds(at).map(|bounds| bounds.top());
            assert_eq!(first, Some(top), "line {line}, {width}: first frame");
            note.settle();
            let settled = note.bounds(at).map(|bounds| bounds.top());
            assert_eq!(settled, Some(top), "line {line}, {width}: settled");
        }
    }
}

#[gpui::test]
fn a_narrower_column_keeps_the_first_line_at_the_very_end(cx: &mut TestAppContext) {
    let mut note = in_column(cx);
    note.host(|host, cx| host.set_scroll_offset(point(px(0.), px(-1e6)), cx));
    note.settle();
    let top_line = |note: &mut InColumn| note.host(|host, cx| host.top_visible_line(cx));
    let line = top_line(&mut note);
    assert!(
        line > Some(100),
        "positive control: {line:?} is near the end"
    );
    for width in [700., 500., 300.] {
        note.column
            .update(note.visual, |column, _| column.width = px(width));
        note.draw();
        assert_eq!(top_line(&mut note), line, "{width}: first frame");
        note.settle();
        assert_eq!(top_line(&mut note), line, "{width}: settled");
    }
}

/// Text that measures otherwise under the same font settings, as when a font
/// file arrives: the frame that finds out lays the rows out again.
#[gpui::test]
fn rows_that_measure_otherwise_are_never_drawn_over_each_other(cx: &mut TestAppContext) {
    let mut note = in_column(cx);
    note.host(|host, cx| host.scroll_line_to_top(50, cx));
    note.settle();
    let at = note.start_of(50);
    let top = note.bounds(at).unwrap().top();
    let wrapped = note.bounds(note.start_of(51)).unwrap().top();
    for nowrap in [true, false, true, false] {
        note.column
            .update(note.visual, |column, _| column.nowrap = nowrap);
        note.draw();
        note.assert_rows_are_apart_and_take_presses();
        let first = note.view();
        let next = note.bounds(note.start_of(51)).unwrap().top();
        assert_eq!(next == wrapped, !nowrap, "positive control: heights change");
        note.settle();
        assert_eq!(first, note.view(), "nowrap {nowrap}");
        assert_eq!(note.bounds(at).unwrap().top(), top, "nowrap {nowrap}");
        // Heights are kept again: the recovery ends.
        let ((), again) = capture(|| note.draw());
        let built = again.phases["live_row"].calls;
        assert!(built < 120, "nowrap {nowrap}: {built} rows");
        assert_eq!(again.phases["live_paint"].calls, 1);
    }
}

/// The app's own side panel beside a note read near its end.
#[gpui::test]
fn a_side_panel_keeps_the_reading_position(cx: &mut TestAppContext) {
    let mut note = open_note(&mixed_note(), true, cx);
    note.visual.simulate_resize(size(px(1000.), VIEW.height));
    note.draw();
    for y in [-900., -1_000_000.] {
        viewport::set_scroll_offset(&note.reader, note.visual, point(px(0.), px(y)));
        note.draw();
        let line = viewport::visible_row_range(&note.reader, note.visual).map(|rows| rows.start);
        for _ in 0..2 {
            note.reader
                .update(note.visual, |reader| reader.set_notes_panel(true));
            note.draw();
            let opened = viewport::visible_row_range(&note.reader, note.visual);
            assert_eq!(opened.map(|rows| rows.start), line, "{y}: opened");
            note.reader
                .update(note.visual, |reader| reader.set_notes_panel(false));
            note.draw();
        }
    }
}

struct LayoutRecorder {
    inner: std::sync::Arc<dyn PlatformTextSystem>,
    lines: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl PlatformTextSystem for LayoutRecorder {
    fn add_fonts(&self, fonts: Vec<std::borrow::Cow<'static, [u8]>>) -> anyhow::Result<()> {
        self.inner.add_fonts(fonts)
    }
    fn all_font_names(&self) -> Vec<String> {
        self.inner.all_font_names()
    }
    fn font_id(&self, descriptor: &Font) -> anyhow::Result<FontId> {
        self.inner.font_id(descriptor)
    }
    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        self.inner.font_metrics(font_id)
    }
    fn typographic_bounds(
        &self,
        font_id: FontId,
        glyph_id: GlyphId,
    ) -> anyhow::Result<Bounds<f32>> {
        self.inner.typographic_bounds(font_id, glyph_id)
    }
    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> anyhow::Result<Size<f32>> {
        self.inner.advance(font_id, glyph_id)
    }
    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        self.inner.glyph_for_char(font_id, ch)
    }
    fn glyph_raster_bounds(
        &self,
        params: &RenderGlyphParams,
    ) -> anyhow::Result<Bounds<DevicePixels>> {
        self.inner.glyph_raster_bounds(params)
    }
    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> anyhow::Result<(Size<DevicePixels>, Vec<u8>)> {
        self.inner.rasterize_glyph(params, raster_bounds)
    }
    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        self.lines.lock().unwrap().push(text.to_owned());
        self.inner.layout_line(text, font_size, runs)
    }
    fn recommended_rendering_mode(&self, font_id: FontId, font_size: Pixels) -> TextRenderingMode {
        self.inner.recommended_rendering_mode(font_id, font_size)
    }
}

/// The first edit flips the save indicator from clean to dirty. Rendering the
/// dirty dot as a GPUI circle (instead of U+25CF "●") must avoid shaping the
/// missing glyph and triggering system font fallback on key 0 (#3564).
#[test]
fn first_key_save_status_avoids_font_lookup_fallback() {
    let text = formatted_note(27);
    let at = text.find("the ").unwrap() + 2;
    let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let shaper = std::sync::Arc::new(LayoutRecorder {
        inner: okilum_shell_platform::platform::text_platform::shaper(
            gpui_platform::current_platform(true).text_system(),
        ),
        lines: lines.clone(),
    });
    let mut cx = TestAppContext::build_with_text_system(TestDispatcher::new(0), None, shaper);
    {
        let mut note = open_note(&text, false, &mut cx);
        note.place_caret(at);
        #[cfg(debug_assertions)]
        assert!(
            note.visual.debug_bounds("source-save-status").is_none(),
            "source-save-status must stay unmounted while the note is clean"
        );
        lines.lock().unwrap().clear();
        let key = Keystroke::parse("x").unwrap();
        note.visual.update(|window, cx| {
            window.dispatch_keystroke(key, cx);
        });
        #[cfg(debug_assertions)]
        assert!(
            note.visual.debug_bounds("source-save-status").is_some(),
            "source-save-status must be mounted after the first edit"
        );
        let shaped = lines.lock().unwrap().clone();
        assert!(
            !shaped.iter().any(|line| line.contains('●')),
            "first keystroke must not shape U+25CF (●) fallback glyph: {shaped:?}"
        );
        assert_eq!(note.text().len(), text.len() + 1);
    }
    cx.executor().forbid_parking();
    cx.quit();
}

/// Paired measurement of key 0 vs steady-state keys 1..9 and cold open (#3564).
#[test]
#[ignore = "a measurement, not a check"]
fn first_key_vs_steady_profile() {
    let trials: usize = std::env::var("OKILUM_FIRST_KEY_TRIALS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10);
    let label = std::env::var("OKILUM_FIRST_KEY_LABEL").unwrap_or_else(|_| "run".into());
    let text = formatted_note(27);
    let at = text.find("the ").unwrap() + 2;
    let mut open_ms = Vec::with_capacity(trials);
    let mut k0_total = Vec::with_capacity(trials);
    let mut k0_edit = Vec::with_capacity(trials);
    let mut k0_frame = Vec::with_capacity(trials);
    let mut k0_shape = Vec::with_capacity(trials);
    let mut ss_total = Vec::new();
    let mut ss_edit = Vec::new();
    let mut ss_frame = Vec::new();
    let key = Keystroke::parse("x").unwrap();
    for _ in 0..trials {
        let mut cx = real_text_context();
        {
            let t_open = Instant::now();
            let mut note = open_note(&text, false, &mut cx);
            note.place_caret(at);
            open_ms.push(t_open.elapsed().as_secs_f64() * 1000.0);
            for k in 0..10 {
                let probe = okilum_shell_platform::platform::text_diagnostics::Probe::start();
                let t0 = Instant::now();
                let mut edit = 0.0;
                note.visual.update(|window, cx| {
                    window.dispatch_keystroke(key.clone(), cx);
                    edit = t0.elapsed().as_secs_f64() * 1000.0;
                });
                let total = t0.elapsed().as_secs_f64() * 1000.0;
                let frame = total - edit;
                let rep = probe.report();
                if k == 0 {
                    k0_total.push(total);
                    k0_edit.push(edit);
                    k0_frame.push(frame);
                    k0_shape.push(
                        rep["work"]["platform_shape"]["duration_ms"]
                            .as_f64()
                            .unwrap_or(0.0),
                    );
                } else {
                    ss_total.push(total);
                    ss_edit.push(edit);
                    ss_frame.push(frame);
                }
            }
        }
        cx.executor().forbid_parking();
        cx.quit();
    }
    println!(
        "FIRST_KEY {label:8} open={} | k0_total={} k0_edit={} k0_frame={} k0_shape={} | ss_total={} ss_edit={} ss_frame={}",
        spread(&mut open_ms),
        spread(&mut k0_total),
        spread(&mut k0_edit),
        spread(&mut k0_frame),
        spread(&mut k0_shape),
        spread(&mut ss_total),
        spread(&mut ss_edit),
        spread(&mut ss_frame),
    );
}
