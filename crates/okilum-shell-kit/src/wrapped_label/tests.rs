//! Shaped with the system's fonts: the test shaper has no visual order.
#![cfg(target_os = "linux")]
use super::*;
use ::core::prelude::v1::test;

/// "a small harbor on the coast and a tall lighthouse" in Hebrew.
const HEBREW: &str = "\u{5e0}\u{5de}\u{5dc} \u{5e7}\u{5d8}\u{5df} \u{5e2}\u{5dc} \u{5d4}\u{5d7}\u{5d5}\u{5e3} \u{5d5}\u{5de}\u{5d2}\u{5d3}\u{5dc}\u{5d5}\u{5e8} \u{5d2}\u{5d1}\u{5d5}\u{5d4}";
const WIDTH: f32 = 210.;
const ROW: f32 = 18.;
const LEFT: f32 = 300.;
const MARK: Hsla = Hsla {
    h: 0.15,
    s: 1.,
    l: 0.5,
    a: 1.,
};

struct Page {
    text: String,
    links: Vec<Range<usize>>,
    /// What is styled, when it is not the links: bold letters move the others.
    styled: Option<Vec<Range<usize>>>,
    clicked: Rc<RefCell<Vec<usize>>>,
    tipped: Rc<RefCell<Vec<usize>>>,
}

struct Tip;

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "tip"
    }
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (clicked, tipped) = (self.clicked.clone(), self.tipped.clone());
        let style = HighlightStyle {
            background_color: Some(MARK),
            font_weight: Some(FontWeight::SEMIBOLD),
            // GPUI draws these at the glyphs: where the link is, not asked here.
            underline: Some(UnderlineStyle {
                thickness: px(1.),
                ..Default::default()
            }),
            ..Default::default()
        };
        let styled = self.styled.as_ref().unwrap_or(&self.links);
        let highlights = styled.iter().map(|link| (link.clone(), style));
        div().pl(px(LEFT)).pt(px(40.)).child(
            div()
                .w(px(WIDTH))
                .text_size(px(12.5))
                .line_height(px(ROW))
                .child(
                    wrapped_label("label", self.text.clone())
                        .highlights(highlights.collect())
                        .on_click(self.links.clone(), move |ix, _, _| {
                            clicked.borrow_mut().push(ix)
                        })
                        .tooltip(move |ix, _, cx| {
                            tipped.borrow_mut().push(ix);
                            cx.new(|_| Tip).into()
                        }),
                ),
        )
    }
}

fn logical(bounds: Bounds<ScaledPixels>, scale: f32) -> Bounds<Pixels> {
    bounds.map(|value| px(value.0 / scale))
}

struct Drawn {
    /// The width of the text on one row.
    width: Pixels,
    marks: Vec<Bounds<Pixels>>,
    underlines: Vec<Bounds<Pixels>>,
}

/// Draws `text` with `links` in it and gives what is painted.
fn with_label(
    text: &str,
    links: &[&str],
    check: impl FnOnce(&Drawn, &mut VisualTestContext, &Rc<RefCell<Vec<usize>>>),
) {
    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        std::sync::Arc::new(gpui_wgpu::CosmicTextSystem::new("DejaVu Sans")),
    );
    let clicked = Rc::new(RefCell::new(Vec::new()));
    {
        let links = links.iter().map(|link| {
            let start = text.find(link).expect("the link is in the text");
            start..start + link.len()
        });
        let page = Page {
            text: text.into(),
            links: links.collect(),
            styled: None,
            clicked: clicked.clone(),
            tipped: Rc::default(),
        };
        let (_, cx) = cx.add_window_view(|_, _| page);
        cx.run_until_parked();
        let drawn = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let scale = window.scale_factor();
            let quads = window.painted_quads();
            let run = window.text_style().to_run(text.len());
            let run = TextRun {
                font: Font {
                    weight: FontWeight::SEMIBOLD,
                    ..run.font.clone()
                },
                ..run
            };
            let line = text.replace('\n', " ");
            let line = window
                .text_system()
                .shape_line(line.into(), px(12.5), &[run], None);
            Drawn {
                width: line.width(),
                marks: quads
                    .iter()
                    .filter(|quad| quad.background == MARK.into())
                    .map(|quad| logical(quad.bounds, scale))
                    .collect(),
                underlines: window
                    .painted_underlines()
                    .iter()
                    .map(|line| logical(line.bounds, scale))
                    .collect(),
            }
        });
        check(&drawn, cx, &clicked);
    }
    cx.executor().forbid_parking();
    cx.quit();
}

fn row_of(at: Pixels) -> usize {
    ((at - px(40.)) / px(ROW)) as usize
}

fn texts() -> [(String, bool); 5] {
    let two = format!("{HEBREW} {HEBREW}");
    [
        (two.clone(), true),
        (format!("{HEBREW} harbor light {HEBREW} 2026"), true),
        (format!("2026 {two}"), true),
        (format!("Boats at the harbor {two} and home"), false),
        (format!("{HEBREW}\nBoats at {two}"), true),
    ]
}

#[test]
fn every_letter_is_inside_and_rows_start_on_the_side_they_are_read_from() {
    for (text, rtl) in texts() {
        // The whole text is the link, so its underline shows where the text is.
        with_label(&text, &[&text], |drawn, _, _| {
            let mut rows: Vec<(Pixels, Pixels)> = Vec::new();
            let mut covered = px(0.);
            for line in &drawn.underlines {
                assert!(
                    line.left() >= px(LEFT - 1.) && line.right() <= px(LEFT + WIDTH + 1.),
                    "{text:?}: {line:?}"
                );
                covered += line.size.width;
                let row = row_of(line.center().y);
                rows.resize(rows.len().max(row + 1), (px(f32::MAX), px(0.)));
                rows[row].0 = rows[row].0.min(line.left());
                rows[row].1 = rows[row].1.max(line.right());
            }
            assert!(rows.len() >= 2, "{text:?} wraps");
            // Only the spaces the rows are broken at are missing.
            let missing = drawn.width - covered;
            assert!(
                missing > px(-3.) && missing < px(6. * rows.len() as f32),
                "{text:?}: {covered:?} of {:?}",
                drawn.width
            );
            let same_side = if text.contains('\n') { 1 } else { rows.len() };
            for (left, right) in &rows[..same_side] {
                match rtl {
                    true => assert!(px(LEFT + WIDTH) - *right < px(1.5), "{text:?}: {right:?}"),
                    false => assert!(*left - px(LEFT) < px(1.5), "{text:?}: {left:?}"),
                }
            }
        });
    }
}

/// Rows of the text are its words in order, as many on each as fit.
#[test]
fn rows_take_the_words_in_the_order_they_are_read() {
    let text = "aa bbb cccc d";
    let widths: Vec<_> = text.char_indices().map(|(at, _)| (at, px(10.))).collect();
    let rows = |width: f32| -> Vec<&str> {
        break_rows(text, &widths, px(width))
            .into_iter()
            .map(|row| &text[row])
            .collect()
    };
    assert_eq!(rows(200.), ["aa bbb cccc d"]);
    assert_eq!(rows(60.), ["aa bbb", "cccc d"]);
    assert_eq!(rows(59.), ["aa", "bbb", "cccc", "d"]);
    // A word longer than a row is broken between its letters.
    assert_eq!(rows(30.), ["aa", "bbb", "ccc", "c d"]);
}

/// The mark is behind the link and a click anywhere on it, and only there,
/// opens it.
#[test]
fn a_link_is_marked_and_clicked_where_it_is_drawn() {
    let word = "\u{5d5}\u{5de}\u{5d2}\u{5d3}\u{5dc}\u{5d5}\u{5e8}";
    let long = "\u{5e2}\u{5dc} \u{5d4}\u{5d7}\u{5d5}\u{5e3} \u{5d5}\u{5de}\u{5d2}\u{5d3}\u{5dc}\u{5d5}\u{5e8} \u{5d2}\u{5d1}\u{5d5}\u{5d4}";
    for (text, _) in texts() {
        let mut links = vec![word, long];
        links.extend(
            ["harbor light", "at the harbor"]
                .into_iter()
                .filter(|link| text.contains(link)),
        );
        for link in links {
            with_label(&text, &[link], |drawn, cx, clicked| {
                let on = |boxes: &[Bounds<Pixels>], row: usize, x: Pixels| {
                    boxes.iter().any(|at| {
                        // An underline is in the lower part of its row.
                        row_of(at.center().y) == row && at.left() <= x && x < at.right()
                    })
                };
                assert!(!drawn.underlines.is_empty(), "{link:?} in {text:?}");
                let rows = (f32::from(drawn.width) / WIDTH) as usize + 2;
                let mut hits = 0;
                for row in 0..=rows {
                    for step in 0..(WIDTH / 3.) as usize {
                        let x = px(LEFT + 1. + 3. * step as f32);
                        let near = [px(-1.), px(1.)].map(|by| on(&drawn.underlines, row, x + by));
                        if near[0] != near[1] {
                            continue; // At an end of the link.
                        }
                        assert_eq!(
                            on(&drawn.marks, row, x),
                            near[0],
                            "mark of {link:?} in {text:?}: row {row}, {x:?}"
                        );
                        let at = point(x, px(40. + ROW * (row as f32 + 0.5)));
                        cx.simulate_click(at, Modifiers::default());
                        let opened = !std::mem::take(&mut *clicked.borrow_mut()).is_empty();
                        assert_eq!(
                            opened, near[0],
                            "click on {link:?} in {text:?}: row {row}, {x:?}"
                        );
                        hits += usize::from(opened);
                    }
                }
                assert!(hits > 3, "{link:?} in {text:?}: {hits}");
            });
        }
    }
}

/// Control: English text is laid out by GPUI and behaves as it did.
#[test]
fn text_without_right_to_left_letters_stays_with_gpui() {
    let text = "Boats at the old harbor and a tall lighthouse on the coast";
    for plain in [
        text,
        "\u{43c}\u{430}\u{43b}\u{44b}\u{439} \u{43c}\u{430}\u{44f}\u{43a}",
        "",
        "2026 ??",
    ] {
        assert!(!has_rtl_letters(plain));
    }
    assert!(has_rtl_letters("a \u{5d0}") && has_rtl_letters("\u{645}"));
    with_label(text, &["tall lighthouse"], |drawn, cx, clicked| {
        let line = drawn.underlines[0];
        let at = point(line.center().x, line.center().y - px(5.));
        cx.simulate_click(at, Modifiers::default());
        assert_eq!(*clicked.borrow(), [0]);
        cx.simulate_click(point(px(LEFT + 4.), px(45.)), Modifiers::default());
        assert_eq!(*clicked.borrow(), [0]);
    });
}

#[test]
fn the_tooltip_belongs_to_the_link_under_the_pointer() {
    for (text, link) in [
        (format!("{HEBREW} harbor light {HEBREW}"), "harbor light"),
        (
            "Boats at the old harbor light and home".into(),
            "harbor light",
        ),
    ] {
        let tipped = Rc::new(RefCell::new(Vec::new()));
        let mut cx = TestAppContext::build_with_text_system(
            TestDispatcher::new(0),
            None,
            std::sync::Arc::new(gpui_wgpu::CosmicTextSystem::new("DejaVu Sans")),
        );
        {
            let start = text.find(link).unwrap();
            let page = Page {
                text: text.clone(),
                links: std::iter::once(start..start + link.len()).collect(),
                styled: None,
                clicked: Rc::default(),
                tipped: tipped.clone(),
            };
            let (_, cx) = cx.add_window_view(|_, _| page);
            cx.run_until_parked();
            let line = cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                logical(window.painted_underlines()[0].bounds, window.scale_factor())
            });
            let mut rest = |at: Point<Pixels>| {
                for by in [0., 1.] {
                    cx.simulate_mouse_move(at + point(px(by), px(0.)), None, Modifiers::default());
                    cx.run_until_parked();
                }
                cx.executor()
                    .advance_clock(std::time::Duration::from_secs(2));
                cx.run_until_parked();
                std::mem::take(&mut *tipped.borrow_mut())
            };
            let on = point(line.center().x, line.center().y - px(5.));
            assert!(rest(point(on.x, on.y + px(ROW))).is_empty(), "{text:?}");
            assert!(rest(on).contains(&0), "{text:?}");
            assert!(rest(point(on.x, on.y + px(ROW))).is_empty(), "{text:?}");
        }
        cx.executor().forbid_parking();
        cx.quit();
    }
}

/// A record of the log viewer can give its place to another one while the
/// pointer rests: the new text has fewer links.
#[test]
fn the_tooltip_never_gets_a_link_of_the_text_shown_before() {
    let (first, second) = ("harbor light", "old lighthouse");
    let text = format!("{HEBREW} {first} {HEBREW} {second}");
    let range = |link: &str| {
        let start = text.find(link).unwrap();
        start..start + link.len()
    };
    let tipped = Rc::new(RefCell::new(Vec::new()));
    let mut cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        std::sync::Arc::new(gpui_wgpu::CosmicTextSystem::new("DejaVu Sans")),
    );
    {
        let page = Page {
            text: text.clone(),
            links: vec![range(first), range(second)],
            styled: Some(vec![range(second)]),
            clicked: Rc::default(),
            tipped: tipped.clone(),
        };
        let (page, cx) = cx.add_window_view(|_, _| page);
        cx.run_until_parked();
        let line = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            logical(window.painted_underlines()[0].bounds, window.scale_factor())
        });
        let on = point(line.center().x, line.center().y - px(5.));
        // One move: the link is known as hovered, its tooltip is not yet asked for.
        cx.simulate_mouse_move(on, None, Modifiers::default());
        cx.run_until_parked();
        assert!(tipped.borrow().is_empty());
        page.update(cx, |page, cx| {
            page.links = vec![range(second)];
            cx.notify();
        });
        cx.run_until_parked();
        for by in [1., 0.] {
            cx.simulate_mouse_move(on + point(px(by), px(0.)), None, Modifiers::default());
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(2));
            cx.run_until_parked();
        }
        let tipped = tipped.borrow();
        assert!(
            !tipped.is_empty() && tipped.iter().all(|ix| *ix == 0),
            "{tipped:?}"
        );
    }
    cx.executor().forbid_parking();
    cx.quit();
}

#[test]
fn only_the_left_button_opens_a_link() {
    let text = format!("{HEBREW} harbor light {HEBREW}");
    with_label(&text, &["harbor light"], |drawn, cx, clicked| {
        let line = drawn.underlines[0];
        let at = point(line.center().x, line.center().y - px(5.));
        for button in [MouseButton::Right, MouseButton::Middle] {
            cx.simulate_mouse_down(at, button, Modifiers::default());
            cx.simulate_mouse_up(at, button, Modifiers::default());
            assert!(clicked.borrow().is_empty(), "{button:?}");
        }
        cx.simulate_click(at, Modifiers::default());
        assert_eq!(*clicked.borrow(), [0]);
    });
}

#[test]
fn a_click_is_kept_when_the_tooltip_starts_between_press_and_release() {
    let text = format!("{HEBREW} harbor light {HEBREW}");
    with_label(&text, &["harbor light"], |drawn, cx, clicked| {
        let line = drawn.underlines[0];
        let at = point(line.center().x, line.center().y - px(5.));
        // No move before the press: the pointer counts as over the link, and the
        // tooltip is added, only at the move after it.
        cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
        let moved = at + point(px(1.), px(0.));
        cx.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        cx.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
        assert_eq!(*clicked.borrow(), [0]);
    });
}

/// Prints the time to break a long value into rows. Run by hand.
#[test]
#[ignore]
fn time_of_a_long_value() {
    let text = format!("{HEBREW} ").repeat(290);
    let started = std::time::Instant::now();
    with_label(&text, &[], |_, cx, _| {
        println!("LONG|first|{:.1}", started.elapsed().as_secs_f64() * 1e3);
        let started = std::time::Instant::now();
        for _ in 0..20 {
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
        }
        println!("LONG|next|{:.2}", started.elapsed().as_secs_f64() * 50.);
    });
}
