//! Reproduction and regression tests for Hebrew text in GPUI Kit
//! `Notification` and `Tooltip` on Linux (#4477).
#![cfg(target_os = "linux")]

use super::install_overlay_text_renderer;
use gpui::{
    div, px, App, AppContext as _, Bounds, Context, IntoElement, ParentElement as _, Pixels,
    Render, Styled as _, TestAppContext, TestDispatcher, Window,
};
use gpui_component::{
    notification::{Notification, NotificationList},
    tooltip::Tooltip,
    Theme,
};
use std::{cell::RefCell, rc::Rc};

/// Long Hebrew filename that needs >= 4 rows at 350 px, distinguishing real
/// wrapping from GPUI's broken Linux RTL wrap (which caps at 2 rows and clips).
const HEBREW_FILE_WORDS: &str = "\u{5e0}\u{5de}\u{5dc} \u{5e7}\u{5d8}\u{5df} \u{5e2}\u{5dc} \u{5d4}\u{5d7}\u{5d5}\u{5e3} \u{5d5}\u{5de}\u{5d2}\u{5d3}\u{5dc}\u{5d5}\u{5e8} \u{5d2}\u{5d1}\u{5d5}\u{5d4} \u{5d1}\u{5e7}\u{5e6}\u{5d4} \u{5d4}\u{5e8}\u{5e6}\u{5d9}\u{5e3} \u{5d4}\u{5e6}\u{5e4}\u{5d5}\u{5e0}\u{5d9} \u{5e9}\u{5dc} \u{5d4}\u{5e2}\u{5d9}\u{5e8} \u{5d4}\u{5e2}\u{5ea}\u{5d9}\u{5e7}\u{5d4} \u{5e2}\u{5dd} \u{5e1}\u{5d9}\u{5e8}\u{5d5}\u{5ea} \u{5d3}\u{5d9}\u{5d2} \u{5e7}\u{5d8}\u{5e0}\u{5d5}\u{5ea} \u{5e9}\u{5de}\u{5d0}\u{5d9}\u{5e8} \u{5d0}\u{5ea} \u{5d4}\u{5d9}\u{5dd} \u{5d1}\u{5dc}\u{5d9}\u{5dc}\u{5d4} \u{5dc}\u{5db}\u{5dc} \u{5d4}\u{5e1}\u{5e4}\u{5d9}\u{5e0}\u{5d5}\u{5ea} \u{5d4}\u{5d7}\u{5d5}\u{5d6}\u{5e8}\u{5d5}\u{5ea} \u{5d4}\u{5d1}\u{5d9}\u{5ea}\u{5d4} \u{5d0}\u{5d7}\u{5e8}\u{5d9} \u{5de}\u{5e1}\u{5e2} \u{5d0}\u{5e8}\u{5d5}\u{5da} \u{5de}\u{5d0}\u{5d5}\u{5d3} \u{5d1}\u{5d9}\u{5df} \u{5d4}\u{5d0}\u{5d9}\u{5d9}\u{5dd} \u{5d4}\u{5e8}\u{5d7}\u{5d5}\u{5e7}\u{5d9}\u{5dd}.md";

const HEBREW_SHORT: &str = "\u{5e9}\u{5dc}\u{5d5}\u{5dd}.md";

const ENGLISH_LONG: &str = "A small harbor on the northern coast with a tall lighthouse at the end of the stone pier and small fishing boats in the bay.md";

fn linux_cx(with_renderer: bool) -> TestAppContext {
    let cx = TestAppContext::build_with_text_system(
        TestDispatcher::new(0),
        None,
        std::sync::Arc::new(gpui_wgpu::CosmicTextSystem::new("DejaVu Sans")),
    );
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Theme::default());
        if with_renderer {
            install_overlay_text_renderer(cx);
        }
    });
    cx
}

type ChildBuilder = Box<dyn Fn(&mut Window, &mut App) -> gpui::AnyElement>;

struct MeasuredBox {
    child: ChildBuilder,
    width: Option<Pixels>,
    bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
}

impl Render for MeasuredBox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bounds = self.bounds.clone();
        let inner = (self.child)(window, cx);
        let measured = div()
            .on_children_prepainted(move |children, _, _| {
                if let Some(first) = children.first() {
                    *bounds.borrow_mut() = Some(*first);
                }
            })
            .child(inner);
        match self.width {
            Some(w) => div().w(w).child(measured),
            // Flex row so an unconstrained child (Tooltip) keeps its natural width.
            None => div().flex().child(measured),
        }
    }
}

fn measure_notification(
    cx: &mut TestAppContext,
    title: &'static str,
    message: &'static str,
) -> Bounds<Pixels> {
    let bounds: Rc<RefCell<Option<Bounds<Pixels>>>> = Rc::new(RefCell::new(None));
    let capture = bounds.clone();
    let (_, vcx) = cx.add_window_view(move |_, cx| {
        let note = cx.new(|_| {
            Notification::new()
                .title(title)
                .message(message)
                .autohide(false)
        });
        MeasuredBox {
            width: Some(px(382.)),
            bounds: capture,
            child: Box::new(move |_, _| note.clone().into_any_element()),
        }
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| window.draw(cx).clear(cx));
    let result = bounds.borrow().expect("notification bounds measured");
    result
}

fn measure_tooltip(
    cx: &mut TestAppContext,
    text: &'static str,
    max_w: Option<Pixels>,
    container_w: Option<Pixels>,
) -> Bounds<Pixels> {
    let bounds: Rc<RefCell<Option<Bounds<Pixels>>>> = Rc::new(RefCell::new(None));
    let capture = bounds.clone();
    let (_, vcx) = cx.add_window_view(move |window, cx| {
        let mut tip = Tooltip::new(text);
        if let Some(w) = max_w {
            tip = tip.max_w(w);
        }
        let view = tip.build(window, cx);
        MeasuredBox {
            width: container_w,
            bounds: capture,
            child: Box::new(move |_, _| view.clone().into_any_element()),
        }
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| window.draw(cx).clear(cx));
    let result = bounds.borrow().expect("tooltip bounds measured");
    result
}

#[test]
fn hebrew_notification_wraps_at_real_width() {
    let mut cx = linux_cx(true);
    let hebrew_short = measure_notification(&mut cx, HEBREW_SHORT, HEBREW_SHORT);
    let hebrew_long = measure_notification(&mut cx, HEBREW_FILE_WORDS, HEBREW_FILE_WORDS);
    let english_long = measure_notification(&mut cx, ENGLISH_LONG, ENGLISH_LONG);
    println!(
        "DIAG|notification_hebrew_short|w={:.1}|h={:.1}",
        f32::from(hebrew_short.size.width),
        f32::from(hebrew_short.size.height)
    );
    println!(
        "DIAG|notification_hebrew_long|w={:.1}|h={:.1}",
        f32::from(hebrew_long.size.width),
        f32::from(hebrew_long.size.height)
    );
    println!(
        "DIAG|notification_english_long|w={:.1}|h={:.1}",
        f32::from(english_long.size.width),
        f32::from(english_long.size.height)
    );

    // Both title and message must wrap past GPUI's broken 2-row cap (>= 3 rows each: +80 px).
    assert!(
        hebrew_long.size.height >= hebrew_short.size.height + px(75.),
        "Hebrew notification did not wrap at 382px: long={hebrew_long:?}, short={hebrew_short:?}"
    );
    cx.executor().forbid_parking();
    cx.quit();

    // English notification geometry is identical with or without the renderer.
    let mut cx_plain = linux_cx(false);
    let english_plain = measure_notification(&mut cx_plain, ENGLISH_LONG, ENGLISH_LONG);
    assert_eq!(english_long.size, english_plain.size);
    cx_plain.executor().forbid_parking();
    cx_plain.quit();
}

#[test]
fn hebrew_long_tooltip_wraps_and_short_stays_one_line() {
    let mut cx = linux_cx(true);
    let eng_long = measure_tooltip(&mut cx, ENGLISH_LONG, Some(px(360.)), None);
    let heb_long = measure_tooltip(&mut cx, HEBREW_FILE_WORDS, Some(px(360.)), None);
    let eng_short = measure_tooltip(&mut cx, "Short tip", Some(px(360.)), None);
    let heb_short = measure_tooltip(&mut cx, HEBREW_SHORT, Some(px(360.)), None);

    println!(
        "DIAG|tooltip_eng_long|w={:.1}|h={:.1}",
        f32::from(eng_long.size.width),
        f32::from(eng_long.size.height)
    );
    println!(
        "DIAG|tooltip_heb_long|w={:.1}|h={:.1}",
        f32::from(heb_long.size.width),
        f32::from(heb_long.size.height)
    );
    println!(
        "DIAG|tooltip_eng_short|w={:.1}|h={:.1}",
        f32::from(eng_short.size.width),
        f32::from(eng_short.size.height)
    );
    println!(
        "DIAG|tooltip_heb_short|w={:.1}|h={:.1}",
        f32::from(heb_short.size.width),
        f32::from(heb_short.size.height)
    );

    // Must wrap past GPUI's broken 2-row cap (>= 3 rows).
    assert!(
        heb_long.size.height >= heb_short.size.height + px(38.),
        "Long Hebrew tooltip did not wrap: heb_long={heb_long:?}, heb_short={heb_short:?}"
    );
    assert!(
        (f32::from(heb_short.size.height) - f32::from(eng_short.size.height)).abs() <= 1.0,
        "Short Hebrew tooltip must stay on one line: heb_short={heb_short:?}, eng_short={eng_short:?}"
    );
    assert!(
        heb_short.size.width < px(160.),
        "Short Hebrew tooltip must stay compact: {heb_short:?}"
    );
    cx.executor().forbid_parking();
    cx.quit();

    // English tooltips have identical geometry with or without the renderer.
    let mut cx_plain = linux_cx(false);
    let eng_long_plain = measure_tooltip(&mut cx_plain, ENGLISH_LONG, Some(px(360.)), None);
    let eng_short_plain = measure_tooltip(&mut cx_plain, "Short tip", Some(px(360.)), None);
    assert_eq!(eng_long.size, eng_long_plain.size);
    assert_eq!(eng_short.size, eng_short_plain.size);
    cx_plain.executor().forbid_parking();
    cx_plain.quit();
}

#[test]
fn replaced_hebrew_notification_under_same_id_shows_new_text() {
    struct SharedKind;

    let mut cx = linux_cx(true);
    let (list, vcx) = cx.add_window_view(NotificationList::new);

    list.update_in(vcx, |list, window, cx| {
        list.push(
            Notification::new()
                .id::<SharedKind>()
                .message(HEBREW_SHORT)
                .autohide(false),
            window,
            cx,
        );
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| window.draw(cx).clear(cx));
    let first_entity = list.read_with(vcx, |list, _| list.notifications()[0].clone());

    list.update_in(vcx, |list, window, cx| {
        list.push(
            Notification::new()
                .id::<SharedKind>()
                .message(HEBREW_FILE_WORDS)
                .autohide(false),
            window,
            cx,
        );
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| window.draw(cx).clear(cx));

    let notes = list.read_with(vcx, |list, _| list.notifications());
    assert_eq!(notes.len(), 1);
    assert_ne!(notes[0].entity_id(), first_entity.entity_id());

    let first_bounds: Rc<RefCell<Option<Bounds<Pixels>>>> = Rc::new(RefCell::new(None));
    {
        let capture = first_bounds.clone();
        let first = first_entity.clone();
        let (_, vcx1) = cx.add_window_view(move |_, _| MeasuredBox {
            width: Some(px(382.)),
            bounds: capture,
            child: Box::new(move |_, _| first.clone().into_any_element()),
        });
        vcx1.run_until_parked();
        vcx1.update(|window, cx| window.draw(cx).clear(cx));
    }
    let before = first_bounds.borrow().expect("first bounds measured");

    let bounds: Rc<RefCell<Option<Bounds<Pixels>>>> = Rc::new(RefCell::new(None));
    let capture = bounds.clone();
    let replaced = notes[0].clone();
    let (_, vcx2) = cx.add_window_view(move |_, _| MeasuredBox {
        width: Some(px(382.)),
        bounds: capture,
        child: Box::new(move |_, _| replaced.clone().into_any_element()),
    });
    vcx2.run_until_parked();
    vcx2.update(|window, cx| window.draw(cx).clear(cx));
    let after = bounds.borrow().expect("replaced bounds measured");
    println!(
        "DIAG|notification_replaced|before_h={:.1}|after_h={:.1}",
        f32::from(before.size.height),
        f32::from(after.size.height)
    );
    assert!(
        after.size.height >= before.size.height + px(35.),
        "Replaced Hebrew notification must wrap the new text: before={before:?}, after={after:?}"
    );
    cx.executor().forbid_parking();
    cx.quit();
}
