use ::core::prelude::v1::test;
use gpui::{
    point, px, size, ClipboardItem, Focusable as _, Modifiers, MouseButton, Pixels, Point,
    TestAppContext, VisualTestContext,
};
use gpui_component::text::SelectionFormat;
use okilum_shell::reader_read_menu_fixture::{
    self as harness, ReadMenuReader, BODY_FONT_SIZE, COPY_WITH_FORMATTING_KEY,
};
use okilum_shell_platform::platform::rich_clipboard::{self, Payload};
use std::{cell::RefCell, path::PathBuf, rc::Rc};

const NOTE: &str = "# Title\r\n\r\nA **café 雪** and *italic* with [Example](https://example.test).\r\n\r\n```rs\r\n    let a = \"<&>\";\r\n```\r\n\r\nAfter.\r\n\r\n- First\r\n- Second\r\n";

struct Fixture<'a> {
    reader: ReadMenuReader,
    visual: &'a mut VisualTestContext,
    seen: Rc<RefCell<Vec<Payload>>>,
    root: PathBuf,
    _dir: tempfile::TempDir,
}

fn open(cx: &mut TestAppContext) -> Fixture<'_> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("note.md"), NOTE).unwrap();
    let seen = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        gpui_component::init(cx);
        harness::bind_keys(cx);
        cx.set_reduce_motion(true);
        let capture = seen.clone();
        rich_clipboard::test_sink(
            move |payload| {
                capture.borrow_mut().push(payload.clone());
                Ok(())
            },
            cx,
        );
    });
    let (reader, visual) = ReadMenuReader::open(
        root.clone(),
        "note.md",
        dir.path().join("state"),
        dir.path().join("index"),
        cx,
    );
    visual.simulate_resize(size(px(1400.), px(960.)));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    Fixture {
        reader,
        visual,
        seen,
        root,
        _dir: dir,
    }
}

impl Fixture<'_> {
    fn seed_clipboard(&mut self) {
        self.visual
            .update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("sentinel".into())));
    }
    fn focus_text(&mut self) {
        self.visual
            .update(|window, cx| self.reader.focus_text(window, cx));
    }
    fn palette_copy(&mut self, formatted: bool) {
        self.focus_text();
        self.visual.simulate_keystrokes("secondary-k");
        self.visual.simulate_input(if formatted {
            "copy as rich text"
        } else {
            "copy as markdown"
        });
        self.visual.run_until_parked();
        self.seed_clipboard();
        self.visual.simulate_keystrokes("secondary-shift-c");
        self.visual.run_until_parked();
        assert_eq!(
            self.clipboard(),
            "sentinel",
            "Read shortcut excludes palette input"
        );
        self.visual.update(|window, cx| window.draw(cx).clear(cx));
        self.pick(if formatted {
            "palette-copy-formatted"
        } else {
            "palette-copy-markdown"
        });
        assert!(!self.visual.update(|_, cx| self.reader.quick_open_open(cx)));
    }
    fn background(&mut self) -> Point<Pixels> {
        let bounds = self
            .visual
            .debug_bounds("reader-column")
            .expect("Read column mounted");
        point(bounds.center().x, bounds.bottom() - px(20.))
    }
    fn right_click(&mut self, at: Point<Pixels>) {
        self.visual
            .simulate_mouse_move(at, None, Modifiers::default());
        self.visual.run_until_parked();
        self.visual
            .simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
        self.visual
            .simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
        self.visual.run_until_parked();
        self.visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    fn pick(&mut self, selector: &'static str) {
        let bounds = self.visual.debug_bounds(selector).expect(selector);
        self.visual
            .simulate_click(bounds.center(), Modifiers::default());
        self.visual.run_until_parked();
    }
    fn select_all(&mut self) -> String {
        // Keyboard and palette copy can retain selection. Start each independent
        // menu scenario on the background, which offers Select all.
        self.visual.update(|_, cx| self.reader.clear_selection(cx));
        self.visual.run_until_parked();
        let at = self.background();
        self.right_click(at);
        self.pick("read-menu-Select all");
        self.visual
            .update(|_, cx| self.reader.selected_text_as(SelectionFormat::Plain, cx))
    }
    fn clipboard(&mut self) -> String {
        self.visual
            .update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap())
    }
    fn link(&mut self) -> Point<Pixels> {
        let paragraph = self
            .visual
            .update(|_, cx| self.reader.content_item_bounds(1, cx).unwrap());
        let y = paragraph.top() + px(BODY_FONT_SIZE * 0.8);
        (0..140)
            .map(|i| point(paragraph.left() + px(i as f32 * 6.), y))
            .find(|at| {
                self.visual
                    .simulate_mouse_move(*at, None, Modifiers::default());
                self.visual.run_until_parked();
                self.visual
                    .update(|_, cx| self.reader.pointer_link_contains("example.test", cx))
            })
            .expect("positive control: rendered link hit detected")
    }
}

#[gpui::test]
fn markdown_copy_uses_a_partial_rendered_selection_instead_of_the_document(
    cx: &mut TestAppContext,
) {
    let mut f = open(cx);
    let paragraph = f
        .visual
        .update(|_, cx| f.reader.content_item_bounds(1, cx).unwrap());
    let start = point(
        paragraph.left() + px(2.),
        paragraph.top() + px(BODY_FONT_SIZE * 0.8),
    );
    let end = point(paragraph.right() - px(2.), start.y);
    let select = |f: &mut Fixture<'_>| {
        f.visual
            .simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        f.visual
            .simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
        f.visual
            .simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        f.visual.run_until_parked();
    };
    select(&mut f);
    let (plain, markdown) = f.visual.update(|_, cx| {
        (
            f.reader.selected_text_as(SelectionFormat::Plain, cx),
            f.reader.selected_text_as(SelectionFormat::Source, cx),
        )
    });
    assert!(
        plain.contains("café 雪") && !plain.contains("Title") && !plain.contains("After"),
        "positive control: paragraph-only selection: {plain:?}"
    );
    assert!(markdown.contains("**café 雪**") && markdown.contains("https://example.test"));
    assert_ne!(markdown, NOTE);
    let at = f.background();
    f.right_click(at);
    f.pick("read-menu-Copy as Markdown");
    assert_eq!(f.clipboard(), markdown);
    select(&mut f);
    f.visual.simulate_keystrokes("secondary-c");
    f.visual.run_until_parked();
    let plain_copy = f.clipboard();
    // The existing keyboard Copy trims the renderer's final block separator;
    // the explicit context-menu snapshot intentionally keeps it.
    assert_eq!(plain_copy, plain.trim_end_matches('\n'));
    f.seed_clipboard();
    f.visual.simulate_keystrokes("secondary-shift-c");
    f.visual.run_until_parked();
    assert_eq!(f.clipboard(), markdown);
    f.visual.simulate_keystrokes("secondary-c");
    f.visual.run_until_parked();
    assert_eq!(f.clipboard(), plain_copy);
    select(&mut f);
    f.palette_copy(false);
    assert_eq!(f.clipboard(), markdown);
}

#[gpui::test]
fn markdown_shortcut_and_palette_match_menu_and_plain_copy_stays_plain(cx: &mut TestAppContext) {
    let mut f = open(cx);
    let plain = f.select_all();
    assert!(plain.contains("Title") && plain.contains("First") && !plain.contains("**"));
    let at = f.background();
    f.right_click(at);
    f.pick("read-menu-Copy as Markdown");
    let markdown = f.clipboard();
    assert_eq!(markdown, NOTE);

    f.select_all();
    f.focus_text();
    f.visual.simulate_keystrokes("secondary-c");
    f.visual.run_until_parked();
    let plain_copy = f.clipboard();
    assert_eq!(plain_copy, plain.trim_end_matches('\n'));
    f.seed_clipboard();
    f.visual.simulate_keystrokes("secondary-shift-c");
    f.visual.run_until_parked();
    assert_eq!(f.clipboard(), markdown);
    f.visual.simulate_keystrokes("secondary-c");
    f.visual.run_until_parked();
    assert_eq!(f.clipboard(), plain_copy);

    f.select_all();
    f.seed_clipboard();
    f.palette_copy(false);
    assert_eq!(f.clipboard(), markdown);
    f.select_all();
    f.palette_copy(true);
    assert_eq!(f.clipboard(), plain);
    assert_eq!(
        f.seen.borrow().len(),
        1,
        "formatted palette command reaches the native writer boundary"
    );
    assert_eq!(
        std::fs::read(f.root.join("note.md")).unwrap(),
        NOTE.as_bytes()
    );
}

#[gpui::test]
fn source_and_live_markdown_shortcuts_copy_the_exact_selected_source(cx: &mut TestAppContext) {
    let mut f = open(cx);
    for live in [false, true] {
        f.visual
            .update(|window, cx| f.reader.enter_source_with_live_preview(live, window, cx));
        f.visual.run_until_parked();
        let input = f.visual.update(|_, cx| f.reader.editing_input(cx).unwrap());
        input.update(f.visual, |input, cx| {
            input.set_selected_range(0..NOTE.len(), cx)
        });
        f.visual
            .update(|window, cx| input.read(cx).focus_handle(cx).focus(window, cx));
        f.seed_clipboard();
        f.visual.simulate_keystrokes("secondary-shift-c");
        f.visual.run_until_parked();
        assert_eq!(f.clipboard().as_bytes(), NOTE.as_bytes(), "live={live}");
        assert!(
            f.seen.borrow().is_empty(),
            "Markdown copy never writes rich text"
        );
        f.seed_clipboard();
        // The painted editor: in Live Preview the host, not the native input.
        let at = f
            .visual
            .update(|_, cx| f.reader.editing_bounds(cx).unwrap().origin)
            + point(px(20.), px(12.));
        f.right_click(at);
        // Native-menu fallback starts unselected: Cut, Copy, Copy as Markdown.
        f.visual.simulate_keystrokes("down down down enter");
        f.visual.run_until_parked();
        assert_eq!(
            f.clipboard().as_bytes(),
            NOTE.as_bytes(),
            "context menu, live={live}"
        );
        assert_eq!(
            std::fs::read(f.root.join("note.md")).unwrap(),
            NOTE.as_bytes()
        );
        f.seed_clipboard();
        f.visual.update(|window, cx| {
            f.reader.focus_reader_and_copy_read_markdown(window, cx);
        });
        assert_eq!(
            f.clipboard(),
            "sentinel",
            "an inactive editor cannot supply a stale selection"
        );
    }
}

#[gpui::test]
fn read_rich_text_shortcut_reaches_the_real_multiformat_boundary(cx: &mut TestAppContext) {
    let mut f = open(cx);
    let plain = f.select_all();
    f.focus_text();
    f.seed_clipboard();
    f.visual.simulate_keystrokes(COPY_WITH_FORMATTING_KEY);
    f.visual.run_until_parked();
    assert_eq!(f.clipboard(), plain);
    let seen = f.seen.borrow();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].plain, plain);
    assert!(seen[0].html.contains("<strong>café 雪</strong>"));
}

#[gpui::test]
fn markdown_shortcut_and_palette_without_selection_match_document_menu(cx: &mut TestAppContext) {
    let mut f = open(cx);
    let at = f.background();
    f.right_click(at);
    f.pick("read-menu-Copy entire document as Markdown");
    let markdown = f.clipboard();
    assert_eq!(markdown, NOTE);
    f.focus_text();
    f.seed_clipboard();
    f.visual.simulate_keystrokes("secondary-shift-c");
    f.visual.run_until_parked();
    assert_eq!(f.clipboard(), markdown);
    f.seed_clipboard();
    f.palette_copy(false);
    assert_eq!(f.clipboard(), markdown);
    assert!(f
        .visual
        .update(|_, cx| f.reader.selected_text(cx).is_empty()));

    // History can be open beside the current Read document without a version
    // preview. Its keyboard context must retain the Read copy shortcut.
    f.visual
        .update(|window, cx| f.reader.open_timeline(window, cx));
    f.visual.run_until_parked();
    f.visual.update(|_, cx| {
        assert!(f.reader.active_timeline_has_no_selection(cx));
        assert!(f.reader.read_copy_available(cx));
    });
    assert!(
        f.visual.debug_bounds("reader-column").is_some(),
        "current Read document remains visible"
    );
    f.focus_text();
    f.seed_clipboard();
    f.visual.simulate_keystrokes("secondary-shift-c");
    f.visual.run_until_parked();
    assert_eq!(f.clipboard(), markdown);
}

#[gpui::test]
fn rich_read_menu_publishes_html_and_plain_without_changing_other_copy_formats(
    cx: &mut TestAppContext,
) {
    let mut f = open(cx);
    let plain = f.select_all();
    assert!(plain.contains("café 雪") && !plain.contains("**"));
    let at = f.background();
    f.right_click(at);
    assert_eq!(
        f.visual
            .update(|_, cx| f.reader.selected_text_as(SelectionFormat::Plain, cx)),
        plain,
        "menu snapshot leaves the selection intact"
    );
    f.pick("read-menu-Copy as Rich Text");
    assert_eq!(f.clipboard(), plain);
    let seen = f.seen.borrow();
    assert_eq!(
        seen.len(),
        1,
        "real hook reaches the native multi-format boundary"
    );
    assert_eq!(seen[0].plain, plain);
    assert!(
        seen[0].html.contains("<strong>café 雪</strong>")
            && seen[0].html.contains("<em>italic</em>")
    );
    assert!(seen[0].html.contains("    let a = ") && seen[0].html.contains("&lt;&amp;&gt;"));
    drop(seen);
    // Choosing a menu item with the mouse has the existing selection-clear
    // behavior. Select again for each independent copy-format action.
    f.select_all();
    f.right_click(at);
    f.pick("read-menu-Copy");
    assert_eq!(f.clipboard(), plain);
    f.select_all();
    f.right_click(at);
    f.pick("read-menu-Copy as Markdown");
    assert_eq!(f.clipboard().as_bytes(), NOTE.as_bytes());
    assert_eq!(
        f.seen.borrow().len(),
        1,
        "plain/Markdown actions stay plain"
    );
    assert_eq!(
        std::fs::read(f.root.join("note.md")).unwrap(),
        NOTE.as_bytes()
    );
}

#[gpui::test]
fn rich_link_group_uses_captured_selection_after_the_displayed_revision_changes(
    cx: &mut TestAppContext,
) {
    let mut f = open(cx);
    let plain = f.select_all();
    let link = f.link();
    f.right_click(link);
    assert!(
        f.visual.update(|_, cx| f.reader.file_menu_is_some(cx)),
        "one link popup owns the press"
    );
    let rich = f
        .visual
        .debug_bounds("read-menu-Copy as Rich Text")
        .expect("rich selection action joins link group");
    // A later accepted render cannot replace the clipboard payload already
    // captured for this menu. The source file itself remains read-only.
    f.visual.update(|_, cx| {
        f.reader.set_content_text_with_source(
            "Later **revision**",
            Some("Later **revision**".into()),
            cx,
        );
    });
    f.visual.run_until_parked();
    f.visual.simulate_click(rich.center(), Modifiers::default());
    f.visual.run_until_parked();
    assert_eq!(f.clipboard(), plain);
    assert_eq!(f.seen.borrow().len(), 1);
    let seen = f.seen.borrow();
    assert!(
        seen[0].html.contains("<strong>café 雪</strong>")
            && seen[0].html.contains("href=\"https://example.test\"")
    );
    assert!(!seen[0].html.contains("Later"));
    assert_eq!(
        std::fs::read(f.root.join("note.md")).unwrap(),
        NOTE.as_bytes()
    );
}

#[gpui::test]
fn clicking_read_context_menu_item_keeps_selection_and_ctrl_c_copies_it(cx: &mut TestAppContext) {
    let mut f = open(cx);
    let paragraph = f
        .visual
        .update(|_, cx| f.reader.content_item_bounds(1, cx).unwrap());
    let start = point(
        paragraph.left() + px(2.),
        paragraph.top() + px(BODY_FONT_SIZE * 0.8),
    );
    let end = point(paragraph.right() - px(2.), start.y);
    f.visual
        .simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    f.visual
        .simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    f.visual
        .simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    f.visual.run_until_parked();

    let (plain, markdown) = f.visual.update(|_, cx| {
        (
            f.reader.selected_text_as(SelectionFormat::Plain, cx),
            f.reader.selected_text_as(SelectionFormat::Source, cx),
        )
    });
    assert!(
        plain.contains("café 雪") && !plain.contains("Title") && !plain.contains("After"),
        "positive control: partial selection in Read: {plain:?}"
    );
    let expected_ctrl_c = plain.trim_end_matches('\n');
    let menu_at = f.background();

    // Control: choosing Copy with the keyboard keeps the selection.
    f.seed_clipboard();
    f.right_click(menu_at);
    // Items with selection: Copy for agent (0), Copy (1).
    f.visual.simulate_keystrokes("down down enter");
    f.visual.run_until_parked();
    assert_eq!(f.clipboard(), plain, "keyboard Copy copies the selection");
    assert_eq!(
        f.visual
            .update(|_, cx| f.reader.selected_text_as(SelectionFormat::Plain, cx)),
        plain,
        "control: keyboard menu confirmation keeps the selection"
    );
    f.seed_clipboard();
    f.visual.simulate_keystrokes("secondary-c");
    f.visual.run_until_parked();
    assert_eq!(
        f.clipboard(),
        expected_ctrl_c,
        "control: Ctrl+C copies the retained selection after keyboard Copy"
    );

    // Bug case 1: clicking Copy with the mouse must also keep the selection.
    f.seed_clipboard();
    f.right_click(menu_at);
    f.pick("read-menu-Copy");
    assert_eq!(f.clipboard(), plain, "mouse Copy copies the selection");
    assert_eq!(
        f.visual
            .update(|_, cx| f.reader.selected_text_as(SelectionFormat::Plain, cx)),
        plain,
        "clicking Copy in the Read context menu keeps the selection"
    );
    f.seed_clipboard();
    f.visual.simulate_keystrokes("secondary-c");
    f.visual.run_until_parked();
    assert_eq!(
        f.clipboard(),
        expected_ctrl_c,
        "Ctrl+C still copies the selection after mouse Copy"
    );

    // Bug case 2: clicking Copy as Markdown with the mouse keeps the selection.
    f.seed_clipboard();
    f.right_click(menu_at);
    f.pick("read-menu-Copy as Markdown");
    assert_eq!(
        f.clipboard(),
        markdown,
        "mouse Copy as Markdown copies Markdown"
    );
    assert_eq!(
        f.visual
            .update(|_, cx| f.reader.selected_text_as(SelectionFormat::Plain, cx)),
        plain,
        "clicking Copy as Markdown keeps the selection"
    );
    f.seed_clipboard();
    f.visual.simulate_keystrokes("secondary-c");
    f.visual.run_until_parked();
    assert_eq!(
        f.clipboard(),
        expected_ctrl_c,
        "Ctrl+C still copies the selection after mouse Copy as Markdown"
    );

    // Search the Web, the row under the last copy command, keeps it as well.
    f.seed_clipboard();
    f.right_click(menu_at);
    let row = |label: &str, f: &mut Fixture| {
        f.visual
            .debug_bounds(Box::leak(format!("read-menu-{label}").into_boxed_str()))
            .expect("copy command in the menu")
    };
    let (first, second) = (row("Copy", &mut f), row("Copy as Markdown", &mut f));
    let last = [
        "Copy",
        "Copy as Markdown",
        "Copy as Rich Text",
        "Copy as Jira",
    ]
    .map(|label| row(label, &mut f))
    .into_iter()
    .max_by(|a, b| a.top().partial_cmp(&b.top()).unwrap())
    .unwrap();
    let pitch = second.top() - first.top();
    assert!(
        pitch > px(0.) && pitch < px(60.),
        "adjacent rows: {pitch:?}"
    );
    assert_eq!(f.visual.opened_url(), None);
    let search_at = point(last.center().x, last.center().y + pitch);
    f.visual.simulate_click(search_at, Modifiers::default());
    f.visual.run_until_parked();
    assert!(
        f.visual
            .opened_url()
            .is_some_and(|url| url.contains("search")),
        "positive control: the click hit Search the Web"
    );
    assert_eq!(f.clipboard(), "sentinel", "the search copies nothing");
    f.visual.simulate_keystrokes("secondary-c");
    f.visual.run_until_parked();
    assert_eq!(
        f.clipboard(),
        expected_ctrl_c,
        "Ctrl+C still copies the selection after Search the Web"
    );

    // Escape closes the menu and keeps the selection.
    f.right_click(menu_at);
    f.visual.simulate_keystrokes("escape");
    f.visual.run_until_parked();
    assert_eq!(
        f.visual
            .update(|_, cx| f.reader.selected_text_as(SelectionFormat::Plain, cx)),
        plain,
        "Escape closes the menu without clearing the selection"
    );

    // Clicking in the text still clears the selection.
    f.visual.simulate_click(start, Modifiers::default());
    f.visual.run_until_parked();
    assert!(
        f.visual
            .update(|_, cx| f.reader.selected_text(cx).is_empty()),
        "clicking in the text removes the selection"
    );

    // Clicking Select all in the context menu still selects the whole note.
    f.right_click(menu_at);
    f.pick("read-menu-Select all");
    let all = f
        .visual
        .update(|_, cx| f.reader.selected_text_as(SelectionFormat::Plain, cx));
    assert!(
        all.contains("Title") && all.contains("Second"),
        "Select all selects the whole note: {all:?}"
    );

    // Clicking outside an open context menu dismisses it and clears selection.
    f.right_click(menu_at);
    f.visual.simulate_click(start, Modifiers::default());
    f.visual.run_until_parked();
    assert!(
        f.visual
            .update(|_, cx| f.reader.selected_text(cx).is_empty()),
        "clicking outside the open menu clears the selection"
    );
}
