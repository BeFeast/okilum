//! #4446: a label that starts in Hebrew wraps in its box and can be clicked.
//! Shaped with the system's fonts: the test shaper has no visual order.
use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_open_fixture::{bind_keys, test_init, OpenReader, Opts};
use std::path::Path;

/// "a small harbor on the coast and a tall lighthouse" in Hebrew.
const HEBREW: &str = "\u{5e0}\u{5de}\u{5dc} \u{5e7}\u{5d8}\u{5df} \u{5e2}\u{5dc} \u{5d4}\u{5d7}\u{5d5}\u{5e3} \u{5d5}\u{5de}\u{5d2}\u{5d3}\u{5dc}\u{5d5}\u{5e8} \u{5d2}\u{5d1}\u{5d5}\u{5d4}";
const ENGLISH: &str = "Boats at the old harbor and a tall lighthouse on the coast";

fn with_context(check: impl FnOnce(&mut TestAppContext)) {
    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        okilum_shell_platform::platform::text_platform::shaper(
            gpui_platform::current_platform(true).text_system(),
        ),
    );
    check(&mut cx);
    cx.executor().forbid_parking();
    cx.quit();
}

/// Opens `Start.md` with the notes `sources` that link to it.
fn with_panel(
    sources: &[(String, String)],
    check: impl FnOnce(&OpenReader, &mut VisualTestContext, &Path),
) {
    with_context(|cx| {
        cx.update(|cx| {
            test_init(cx);
            bind_keys(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap();
        std::fs::write(path.join("Start.md"), "# Start\n\nLast words\n").unwrap();
        for (name, text) in sources {
            std::fs::write(path.join(name), text).unwrap();
        }
        let (reader, visual) = OpenReader::mount(
            cx,
            Opts {
                vault: Some(path.clone()),
                note: Some("Start.md".into()),
                ..Default::default()
            },
        );
        visual.simulate_resize(size(px(1400.), px(900.)));
        visual.run_until_parked();
        reader.update_visual(visual, |v| v.show_backlinks());
        draw(visual);
        check(&reader, visual, &path);
    });
}

fn draw(visual: &mut VisualTestContext) {
    for _ in 0..2 {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
}

/// The rows of text in `area`, which has 4 px above and under them.
fn rows(area: Bounds<Pixels>, line_height: f32) -> usize {
    ((area.size.height - px(8.)) / px(line_height)).round() as usize
}

#[test]
fn a_hebrew_excerpt_has_the_rows_it_needs() {
    for (start, times) in [(HEBREW, 2), (ENGLISH, 1)] {
        let start = [start; 2].join(" ").repeat(times);
        let source = format!("{start} [[Start]]\n");
        with_panel(&[("Source.md".into(), source)], |_, visual, _| {
            let place = visual.debug_bounds("backlink-place-0-0").unwrap();
            // About 115 letters, 35 to 40 on a row. GPUI breaks Hebrew once.
            let rows = rows(place, 18.);
            assert!((3..=5).contains(&rows), "{start:?} is on {rows} rows");
        });
    }
}

#[test]
fn a_link_and_the_text_of_a_hebrew_excerpt_can_be_clicked() {
    for (start, rtl) in [(HEBREW, true), (ENGLISH, false)] {
        let source = format!("[{start}](https://example.com/tower) {start} [[Start]]\n");
        with_panel(&[("Source.md".into(), source)], |reader, visual, _| {
            let place = visual.debug_bounds("backlink-place-0-0").unwrap();
            let x = |inset: f32| match rtl {
                true => place.right() - px(inset),
                false => place.left() + px(inset),
            };
            // The first letters of the excerpt are the link.
            visual.simulate_click(point(x(20.), place.top() + px(13.)), Modifiers::default());
            assert_eq!(
                visual.opened_url().as_deref(),
                Some("https://example.com/tower"),
                "{start:?}"
            );
            assert!(reader.read_with(visual, |r, _| r.selected_file().ends_with("Start.md")));
            // The last row holds the name of this note: it opens the source there.
            visual.simulate_click(
                point(x(12.), place.bottom() - px(13.)),
                Modifiers::default(),
            );
            visual.run_until_parked();
            assert!(reader.read_with(visual, |r, _| r.selected_file().ends_with("Source.md")));
        });
    }
}

struct Switcher(String);

impl Render for Switcher {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let row = okilum_shell_kit::recent_switcher_ui::row(0, true, self.0.clone(), None, cx);
        let row = div().debug_selector(|| "switcher-row".into()).child(row);
        div().pl(px(400.)).child(div().w(px(544.)).child(row))
    }
}

#[test]
fn a_long_hebrew_title_wraps_in_the_switcher_of_recent_notes() {
    for start in [HEBREW, ENGLISH] {
        with_context(|cx| {
            cx.update(test_init);
            let title = [start; 8].join(" ").chars().take(230).collect::<String>();
            let (_, visual) = cx.add_window_view(|_, _| Switcher(title));
            draw(visual);
            let row = visual.debug_bounds("switcher-row").unwrap();
            // 60 to 100 letters on a row, about 22 px high.
            assert!((3..=4).contains(&rows(row, 22.)), "{start:?}: {row:?}");
        });
    }
}

/// Prints the time to draw the window with a panel of many excerpts. Run by hand.
#[test]
#[ignore]
fn time_of_a_panel_with_many_excerpts() {
    for (name, start) in [("english", ENGLISH), ("hebrew", HEBREW)] {
        let place = format!("{start} [[Start]] {start} [out](https://example.com) {start}\n\n");
        let sources: Vec<_> = (0..200)
            .map(|n| (format!("Source {n:03}.md"), place.repeat(3)))
            .collect();
        with_panel(&sources, |_, visual, _| {
            let mut frames = Vec::new();
            for turn in 0..60 {
                visual.update(|window, cx| {
                    window.refresh();
                    let started = std::time::Instant::now();
                    window.draw(cx).clear(cx);
                    if turn >= 10 {
                        frames.push(started.elapsed().as_secs_f64() * 1e3);
                    }
                });
            }
            frames.sort_by(f64::total_cmp);
            println!(
                "PANEL|{name}|{:.2}|{:.2}|{:.2}",
                frames[25], frames[5], frames[44]
            );
        });
    }
}
