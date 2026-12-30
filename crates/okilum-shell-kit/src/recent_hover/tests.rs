use super::*;
use ::core::prelude::v1::test;
use gpui::{point, Modifiers, TestAppContext, VisualTestContext};
use gpui_component::{menu::PopupMenu, Root};
use std::cell::RefCell;

const LONG: &str = "Quarterly harvest planning overview with orchard maintenance \
                    schedule and irrigation notes for the whole north slope";

struct Host(Entity<PopupMenu>);
impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .p_4()
            .child(div().w(px(300.)).child(self.0.clone()))
    }
}

fn entry(path: &str, label: &str) -> NavEntry {
    NavEntry {
        path: path.into(),
        label: label.into(),
        location: path.rsplit_once('/').map(|(folder, _)| folder.into()),
        age: Some("3d".into()),
        ..Default::default()
    }
}

/// A Recent menu: a readable note, an unreadable one, and one still loading.
fn mount(cx: &mut TestAppContext, opened: Rc<RefCell<Vec<String>>>) -> &mut VisualTestContext {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        gpui_component::init(cx);
    });
    let (_, visual) = cx.add_window_view(|window, cx| {
        let body: Body = Rc::new(|path, _, _| match path {
            "reference/harvest.md" => Preview::Ready(
                div()
                    .debug_selector(|| "test-preview-harvest".into())
                    .child("Apples ripen beside the quiet meadow")
                    .into_any_element(),
                None,
            ),
            "linked/outside.md" => Preview::Unavailable("Linked from outside".into()),
            _ => Preview::Loading,
        });
        let menu = PopupMenu::build(window, cx, |mut menu, _, cx| {
            let hovered = cx.new(|_| Hovered::default());
            let rows = [
                entry("reference/harvest.md", LONG),
                entry("linked/outside.md", "Outside"),
                entry("meadow.md", "Meadow"),
            ];
            for row in rows {
                let path = row.path.clone();
                let opened = opened.clone();
                let item = item(row, "OrchardVault".into(), hovered.clone(), body.clone());
                menu =
                    menu.item(item.on_click(move |_, _, _| opened.borrow_mut().push(path.clone())));
            }
            menu.min_w(px(300.)).max_w(px(300.))
        });
        let host = cx.new(|_| Host(menu));
        Root::new(host, window, cx)
    });
    visual.run_until_parked();
    visual
}

fn hover(visual: &mut VisualTestContext, selector: &'static str) {
    let row = visual.debug_bounds(selector).expect("row rendered");
    visual.simulate_mouse_move(row.center(), None, Modifiers::default());
    visual.run_until_parked();
    visual.executor().advance_clock(SHOW_DELAY);
    visual.run_until_parked();
}

#[gpui::test]
fn hovering_a_recent_row_shows_its_full_title_and_preview_near_the_pointer(
    cx: &mut TestAppContext,
) {
    let opened = Rc::new(RefCell::new(Vec::new()));
    let visual = mount(cx, opened.clone());
    assert!(
        visual.debug_bounds("recent-hover-card").is_none(),
        "no card before a hover"
    );
    hover(visual, "recent-row-reference/harvest.md");
    let row = visual
        .debug_bounds("recent-row-reference/harvest.md")
        .unwrap();
    let card = visual
        .debug_bounds("recent-hover-card")
        .expect("hovering a Recent row shows its card");
    assert_eq!(card.left(), (row.center().x + px(GAP)).round());
    assert!(card.top() >= row.bottom());
    assert_eq!(card.size.width, px(CARD_WIDTH));
    let title = visual.debug_bounds("recent-hover-title").unwrap();
    assert!(
        title.size.height > px(30.),
        "the long title wraps inside the card instead of truncating: {title:?}"
    );
    assert!(
        title.right() <= card.right(),
        "the title stays inside the card"
    );
    let preview = visual.debug_bounds("test-preview-harvest").unwrap();
    assert!(preview.bottom() <= title.top());

    // Another row replaces the card; its unreadable preview is not painted.
    hover(visual, "recent-row-linked/outside.md");
    assert!(visual.debug_bounds("test-preview-harvest").is_none());
    assert!(visual.debug_bounds("recent-hover-unavailable").is_some());
    hover(visual, "recent-row-meadow.md");
    assert!(visual.debug_bounds("recent-hover-loading").is_some());
    assert!(visual.debug_bounds("recent-hover-unavailable").is_none());
    hover(visual, "recent-row-linked/outside.md");
    let card = visual.debug_bounds("recent-hover-card").unwrap();
    let outside = visual.debug_bounds("recent-row-linked/outside.md").unwrap();
    assert!(card.top() >= outside.bottom());

    // Leaving the menu dismisses the card.
    visual.simulate_mouse_move(point(px(900.), px(700.)), None, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("recent-hover-card").is_none());

    // Clicking a row still opens that note.
    hover(visual, "recent-row-reference/harvest.md");
    let row = visual
        .debug_bounds("recent-row-reference/harvest.md")
        .unwrap();
    visual.simulate_click(row.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(*opened.borrow(), ["reference/harvest.md"]);
}

#[test]
fn meta_names_the_folder_or_vault_and_the_age() {
    assert_eq!(
        meta("a/b/note.md", "Vault", Some("3d")),
        "Vault · a/b · opened 3d ago"
    );
    assert_eq!(meta("note.md", "Vault", Some("now")), "Vault · opened now");
    assert_eq!(
        meta("x/n.md", "Vault", Some("yesterday")),
        "Vault · x · opened yesterday"
    );
    assert_eq!(meta("note.md", "Vault", None), "Vault");
}

#[test]
fn position_flips_left_and_above_at_the_window_edges() {
    let viewport = size(px(800.), px(600.));
    let card = size(px(340.), px(240.));
    let row = Bounds::new(point(px(20.), px(534.)), size(px(760.), px(32.)));
    let cursor = point(px(770.), px(550.));
    let at = origin(cursor, row, card, viewport, px(MARGIN));
    assert_eq!(at, point(px(420.), px(284.)));
    let bounds = Bounds::new(at, card);
    assert!(bounds.bottom() <= row.top());
    assert!(bounds.right() < cursor.x);
}

#[test]
fn source_url_comes_from_a_declared_web_property() {
    assert_eq!(
        source_url("source: https://example.org/report\nurl: https://example.org/other").as_deref(),
        Some("https://example.org/report")
    );
    assert_eq!(source_url("source: notes/report.md"), None);
}
