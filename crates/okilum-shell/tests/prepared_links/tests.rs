use gpui::{
    div, point, px, size, AppContext as _, Context, Entity, IntoElement, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, PlatformInput, Point,
    Render, Styled as _, TestAppContext, VisualTestContext, Window,
};
use gpui_component::{
    text::{SelectionFormat, TextView, TextViewState},
    Root,
};
use okilum_core::document_links::{
    self,
    prepared::{LinkState, LinkStatus},
};
use okilum_shell::prepared_links_fixture::{
    markdown_plugins, test_init, test_init_and_bind_keys, PreparedLinksReader,
};
use okilum_shell_text::prepared_links::{
    decorate_snippet, external_tooltip, presentation, snippet_links,
};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(unix)]
#[gpui::test]
fn unsaved_editor_exit_keeps_missing_paint_through_overlapping_save_watcher_refresh(
    cx: &mut TestAppContext,
) {
    cx.update(test_init_and_bind_keys);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n\n[[target|Control]]").unwrap();
    std::fs::write(root.join("target.md"), "# Target").unwrap();
    let (reader, visual) = PreparedLinksReader::open(
        cx,
        root.clone(),
        "start.md",
        Some(temp.path().join("cache")),
        Some(temp.path().join("state")),
    );
    visual.run_until_parked();
    okilum_shell_text::prepared_links::start_painted_links_trace();
    let (first_send, first_hold) = async_channel::bounded(1);
    reader.set_incremental_hold(first_hold, visual);
    reader.toggle_source(visual);
    reader.set_editing_value(
        "# Start\n\n[[target|Control]]\n\n[[missing|Missing]]",
        visual,
    );
    // No explicit save. Cmd+E's lifecycle save races the watcher.
    reader.toggle_source(visual);
    visual.run_until_parked();
    assert!(!reader.is_editing(visual) && reader.incremental_active(visual));
    let url = reader.link_url_for_target("missing", visual).unwrap();
    let drawn = || {
        okilum_shell_text::prepared_links::painted_links_snapshot()
            .into_iter()
            .filter(|(u, _, _)| u == &url)
            .map(|(_, inert, wavy)| (inert, wavy))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        drawn().last(),
        Some(&(true, true)),
        "positive control: actual renderer sees the initial missing style"
    );
    okilum_shell_text::prepared_links::clear_painted_links_trace();
    let (second_send, second_hold) = async_channel::bounded(1);
    reader.set_incremental_hold(second_hold, visual);
    reader.apply_vault_changes(
        okilum_core::Changes {
            changed: std::collections::BTreeSet::from(["start.md".into()]),
            ..Default::default()
        },
        visual,
    );
    first_send.try_send(()).unwrap();
    visual.run_until_parked();
    assert!(reader.incremental_active(visual));
    assert!(
        reader.prepared_links_empty(visual),
        "action evidence remains pending"
    );
    assert_eq!(
        reader.link_presentation_status(&url, visual),
        Some(LinkStatus::MissingDocument)
    );
    reader.handle_link(&url, visual);
    assert_eq!(reader.current_rel(visual), "start.md");
    assert_eq!(
        reader.link_click_notice(visual).as_deref(),
        Some(LinkState::unknown().reason.as_str())
    );
    assert!(!drawn().is_empty(), "watcher refresh must paint a frame");
    assert!(
        drawn().iter().all(|state| *state == (true, true)),
        "missing link must not become ordinary while its same-source refresh is pending: {:?}",
        drawn()
    );
    second_send.try_send(()).unwrap();
    visual.run_until_parked();
    assert_eq!(drawn().last(), Some(&(true, true)));
    // A previous-source worker must never refill a newly accepted note.
    reader.refresh_link_preparation(visual);
    reader.open_note("target.md", visual);
    visual.run_until_parked();
    assert_eq!(reader.current_rel(visual), "target.md");
    assert!(reader.prepared_links_empty(visual) && reader.link_presentations_empty(visual));
    okilum_shell_text::prepared_links::stop_painted_links_trace();
}

#[test]
fn external_tooltip_decodes_display_once_without_form_or_control_injection() {
    let raw = "https://ru.wikipedia.org/wiki/%D0%9C%D0%B5%D1%82%D1%80%D0%BE?x=a+b%20c#%D0%A1%D0%B5%D1%82%D1%8C";
    let shown = external_tooltip(raw).unwrap();
    assert_eq!(
        shown,
        "ru.wikipedia.org\nhttps://ru.wikipedia.org/wiki/Метро?x=a+b c#Сеть"
    );
    assert_eq!(
        external_tooltip("https://example.com/%25D0%259C").unwrap(),
        "example.com\nhttps://example.com/%D0%9C"
    );
    assert_eq!(
        external_tooltip("https://example.com/%FF").unwrap(),
        "example.com\nhttps://example.com/%FF"
    );
    let controls = external_tooltip("https://example.com/%0A%0D%09%00").unwrap();
    assert_eq!(controls.lines().count(), 2);
    assert!(controls.ends_with("/%0A%0D%09%00"));
    assert!(
        matches!(document_links::destination(raw, false), document_links::Destination::External(target) if target == raw)
    );
}

#[test]
fn external_tooltip_keeps_bidi_and_invisible_formatting_escaped() {
    for escaped in [
        "%D8%9C",                                        // Arabic letter mark
        "%E2%80%8E%E2%80%8F",                            // directional marks
        "%E2%80%AA%E2%80%AB%E2%80%AC%E2%80%AD%E2%80%AE", // embeddings/overrides
        "%E2%81%A6%E2%81%A7%E2%81%A8%E2%81%A9",          // directional isolates
        "%E2%80%8B%E2%80%8C%E2%80%8D%EF%BB%BF",          // zero-width formats/BOM
        "%E2%80%A8%E2%80%A9",                            // line/paragraph separators
    ] {
        let raw = format!("https://example.com/safe{escaped}txt.exe");
        assert_eq!(
            external_tooltip(&raw).unwrap(),
            format!("example.com\n{raw}")
        );
    }
    assert_eq!(
        external_tooltip("https://example.com/%D7%A9%D7%9C%D7%95%D7%9D").unwrap(),
        "example.com\nhttps://example.com/שלום",
        "ordinary RTL letters remain readable"
    );
}

#[gpui::test]
fn long_cyrillic_link_tooltip_wraps_inside_background_and_keeps_raw_action(
    cx: &mut TestAppContext,
) {
    struct Fixture {
        text: Entity<TextViewState>,
        calls: Arc<Mutex<Vec<String>>>,
    }
    impl Render for Fixture {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let calls = self.calls.clone();
            div().w_full().whitespace_nowrap().child(
                TextView::new(&self.text)
                    .link_presentation(|url| presentation(url, &BTreeMap::new()))
                    .on_link_click(move |url, _, _, _| calls.lock().unwrap().push(url.to_string())),
            )
        }
    }
    cx.update(test_init);
    let readable = format!(
        "https://ru.wikipedia.org/wiki/{}",
        "ОченьДлинноеНазваниеМетрополитена".repeat(12)
    );
    let raw = url::Url::parse(&readable).unwrap().to_string();
    assert!(raw.contains("%D0"), "encoded URL positive control");
    assert_eq!(
        external_tooltip(&raw).unwrap().split_once('\n').unwrap().1,
        readable
    );
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (_, visual) = cx.add_window_view(|window, cx| {
        let text = cx.new(|cx| TextViewState::markdown(&format!("[Metro]({raw})"), cx));
        let view = cx.new(|_| Fixture {
            text,
            calls: calls.clone(),
        });
        Root::new(view, window, cx)
    });
    for width in [960., 320.] {
        visual.simulate_resize(size(px(width), px(900.)));
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let marker = visual
            .debug_bounds("external-link-marker")
            .expect("link must actually render");
        visual.simulate_mouse_move(marker.center(), None, Modifiers::default());
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        // The marker uses GPUI's delayed tooltip, whose timer does not
        // advance just by draining runnable tasks in the test executor.
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(600));
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let background = visual
            .debug_bounds("text-link-tooltip-background")
            .expect("hover must produce the real tooltip");
        let heading = visual.debug_bounds("text-link-tooltip-heading").unwrap();
        let detail = visual.debug_bounds("text-link-tooltip-detail-0").unwrap();
        assert!(background.size.width <= px(420.) && background.size.width < px(width));
        for bounds in [heading, detail] {
            assert!(bounds.left() >= background.left() - px(0.5));
            assert!(bounds.right() <= background.right() + px(0.5));
            assert!(bounds.top() >= background.top() - px(0.5));
            assert!(
                bounds.bottom() <= background.bottom() + px(0.5),
                "content {bounds:?} escapes background {background:?}"
            );
        }
        let rows = visual.update(|window, _| {
            let style = window.text_style();
            window
                .text_system()
                .shape_text(
                    readable.clone().into(),
                    px(12.),
                    &[style.to_run(readable.len())],
                    Some(detail.size.width),
                    None,
                )
                .unwrap()
                .iter()
                .map(|line| line.wrap_boundaries().len() + 1)
                .sum::<usize>()
        });
        assert!(
            rows >= 3,
            "long unbroken Cyrillic target must actually wrap"
        );
        assert!(
            detail.size.height + px(0.5) >= px(rows as f32 * 12.),
            "all wrapped rows must contribute height: {rows} rows in {detail:?}"
        );
        visual.simulate_click(marker.center(), Modifiers::default());
        assert_eq!(
            calls.lock().unwrap().last(),
            Some(&raw),
            "display decoding must not change the action"
        );
    }
}

#[test]
fn external_links_and_snippet_offsets_are_source_bound() {
    for url in [
        "https://example.com/path",
        "HTTP://example.com",
        "mailto:hello@example.com",
        "tel:+123",
    ] {
        assert!(presentation(url, &BTreeMap::new()).external);
        assert!(matches!(
            document_links::destination(url, false),
            document_links::Destination::External(_)
        ));
    }
    for url in [
        "okilum://note/a",
        "file:///tmp/a",
        "a.md",
        "#Heading",
        "javascript:alert(1)",
    ] {
        assert!(!presentation(url, &BTreeMap::new()).external);
    }
    let source =
        "[[Target]] and [**Сайт**](https://example.com) then [Сайт](https://other.example)";
    let (plain, target) =
        okilum_core::render::strip_inline_markdown_tracking(source, Some("Target"));
    let ranges = snippet_links(source, &plain);
    assert_eq!(ranges.len(), 2);
    assert_eq!(&plain[ranges[0].0.clone()], "Сайт");
    let (shown, target, ranges) = decorate_snippet(plain, target, ranges);
    assert_eq!(&shown[target.unwrap()], "Target");
    assert_eq!(&shown[ranges[0].0.clone()], "Сайт ↗");
    assert_eq!(ranges[1].1, "https://other.example");
    let source = "[A](https://a.example) [[Target]] [B](https://b.example)";
    let (plain, target) =
        okilum_core::render::strip_inline_markdown_tracking(source, Some("Target"));
    let links = snippet_links(source, &plain);
    let (shown, target, links) = decorate_snippet(plain, target, links);
    assert_eq!(&shown[target.unwrap()], "Target");
    assert_eq!(links.len(), 2);
    assert_eq!(&shown[links[1].0.clone()], "B ↗");
    let cut = "Target and С…";
    assert!(snippet_links(source, cut).is_empty());
    assert!(snippet_links(
        "`[code](https://example.com)`",
        "`[code](https://example.com)`"
    )
    .is_empty());
}

#[gpui::test]
fn external_marker_preserves_copy_and_reference_link_action(cx: &mut TestAppContext) {
    struct Fixture {
        text: Entity<TextViewState>,
        calls: Arc<Mutex<Vec<String>>>,
    }
    impl Render for Fixture {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let calls = self.calls.clone();
            div().w(px(450.)).child(
                TextView::new(&self.text)
                    .selectable(true)
                    .selection_format(SelectionFormat::Plain)
                    .link_presentation(|url| presentation(url, &BTreeMap::new()))
                    .on_link_click(move |url, _, _, _| calls.lock().unwrap().push(url.to_string())),
            )
        }
    }
    cx.update(test_init);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut text = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            TextViewState::markdown(
                "Before [**Site** label][web] after.\n\n[web]: https://example.com/path",
                cx,
            )
            .selectable(true)
            .retain_selection_on_layout(true)
        });
        text = Some(state.clone());
        let view = cx.new(|_| Fixture {
            text: state,
            calls: calls.clone(),
        });
        Root::new(view, window, cx)
    });
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let marker = visual
        .debug_bounds("external-link-marker")
        .expect("reference link has a marker");
    visual.simulate_click(marker.center(), Modifiers::default());
    assert_eq!(*calls.lock().unwrap(), ["https://example.com/path"]);
    let text = text.unwrap();
    // Drag through the split inline fragments, not only Select All.
    let y = marker.center().y;
    visual.simulate_mouse_down(point(px(1.), y), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(point(px(440.), y), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(point(px(440.), y), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        text.read_with(visual, |v, _| v.selected_text()).trim(),
        "Before Site label after."
    );
    text.update(visual, |v, cx| v.set_search_query("after", cx));
    visual.run_until_parked();
    assert_eq!(text.read_with(visual, |v, _| v.search_status().1), 1);
    assert_eq!(
        text.read_with(visual, |v, _| v.selected_text()).trim(),
        "Before Site label after."
    );
    text.update(visual, |v, cx| v.set_search_query("↗", cx));
    visual.run_until_parked();
    assert_eq!(text.read_with(visual, |v, _| v.search_status().1), 0);
    text.update(visual, |v, cx| v.select_all(cx));
    visual.run_until_parked();
    assert_eq!(
        text.read_with(visual, |v, _| v.selected_text()),
        "Before Site label after.\n"
    );
    text.update(visual, |v, cx| {
        v.set_text("[Internal](okilum://note/a)", cx)
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("external-link-marker").is_none(),
        "internal link has no external cue"
    );
}

struct LinkFixture {
    calls: Arc<Mutex<Vec<String>>>,
    presentations: Arc<Mutex<Vec<(String, bool)>>>,
}
impl Render for LinkFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let calls = self.calls.clone();
        let seen = self.presentations.clone();
        let state = LinkState {
            status: LinkStatus::MissingHeading,
            reason: "Heading not found: Landing".into(),
            target_revision: Some("exact".into()),
            action_url: None,
            file_bytes: None,
        };
        let states = BTreeMap::from([("okilum://missing".into(), state)]);
        div().size_full().child(
            markdown_plugins(
                TextView::markdown(
                    "prepared-fixture",
                    "[Resolved control](okilum://control)\n\n> [!note] Nested\n> [Missing heading](okilum://missing)\n\n[Missing heading](okilum://missing)",
                )
                .selectable(true),
                Arc::new(move |url, _, _, _| calls.lock().unwrap().push(url.into())),
                Arc::new(|_| None),
                SelectionFormat::Plain,
            )
            .link_presentation(move |url| {
                let result = presentation(url, &states);
                seen.lock().unwrap().push((url.into(), result.inert));
                result
            }),
        )
    }
}

#[gpui::test]
fn actual_shared_plugin_keeps_nested_missing_links_inert_with_positive_control(
    cx: &mut TestAppContext,
) {
    cx.update(test_init);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let presentations = Arc::new(Mutex::new(Vec::new()));
    let (_, cx) = cx.add_window_view(|_, _| LinkFixture {
        calls: calls.clone(),
        presentations: presentations.clone(),
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.simulate_click(point(px(30.), px(10.)), Modifiers::default());
    cx.run_until_parked();
    assert!(
        calls
            .lock()
            .unwrap()
            .iter()
            .any(|u| u == "okilum://control"),
        "actual callback/hit-test positive control"
    );
    // Cover the same nested area as the existing recursive plugin regression.
    for y in (44..200).step_by(4) {
        cx.simulate_mouse_move(point(px(40.), px(y as f32)), None, Modifiers::default());
        cx.simulate_click(point(px(40.), px(y as f32)), Modifiers::default());
    }
    cx.run_until_parked();
    let seen = presentations.lock().unwrap();
    assert!(
        seen.iter()
            .filter(|(url, inert)| url == "okilum://missing" && *inert)
            .count()
            >= 2,
        "both top-level and nested link runs received presentation"
    );
    assert!(!calls
        .lock()
        .unwrap()
        .iter()
        .any(|u| u == "okilum://missing"));
    let missing = LinkState {
        status: LinkStatus::MissingDocument,
        reason: "Document not found: absent.md".into(),
        target_revision: None,
        action_url: None,
        file_bytes: None,
    };
    let p = presentation("u", &BTreeMap::from([("u".into(), missing)]));
    assert!(p.inert && p.style.color.is_some() && p.style.underline.is_some());
    assert_eq!(p.tooltip.as_deref(), Some("Document not found: absent.md"));
}

#[gpui::test]
fn root_missing_pointer_preserves_preexisting_selection_and_reader_state(cx: &mut TestAppContext) {
    cx.update(test_init_and_bind_keys);
    let root =
        std::env::temp_dir().join(format!("okilum-inert-selection-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let source =
        "[Target control](target.md)\n\nUnique selectable paragraph for the pointer regression.\n";
    std::fs::write(root.join("start.md"), source).unwrap();
    std::fs::write(root.join("target.md"), "# Target").unwrap();
    let (reader, visual) = PreparedLinksReader::open(cx, root.clone(), "start.md", None, None);
    visual.run_until_parked();
    let link = reader.paragraph_origin(0, visual) + point(px(25.), px(10.));
    visual.simulate_click(link, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        reader.current_rel(visual),
        "target.md",
        "same-position pointer navigation positive control"
    );
    reader.history_move(-1, visual);
    visual.run_until_parked();
    std::fs::remove_file(root.join("target.md")).unwrap();
    let mut changes = okilum_core::Changes::default();
    changes.changed.insert("target.md".into());
    reader.apply_vault_changes(changes, visual);
    visual.run_until_parked();
    assert!(reader.has_missing_document_prepared_link(visual));
    reader.set_link_notice(Some("Retained notice".into()), visual);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.run_until_parked();
    let bounds = reader.content_bounds(visual);
    let link = reader.paragraph_origin(0, visual) + point(px(25.), px(10.));
    let start = reader.paragraph_origin(1, visual) + point(px(5.), px(10.));
    let end = start + point(px(90.), px(0.));
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let (hist, hist_ix) = reader.navigation_history(visual);
    let before = (
        reader.selected_text(visual),
        reader.content_entity_id(visual),
        reader.current_rel(visual),
        hist,
        hist_ix,
        reader.link_notice(visual),
        reader.scroll_top(visual),
        reader.note_source(visual),
    );
    assert!(
        !before.0.is_empty() && before.0.len() < 55,
        "real partial-selection positive control: {:?}",
        before.0
    );
    assert_eq!(
        source.matches(before.0.trim()).count(),
        1,
        "selected text identifies a unique source range"
    );
    for down in [true, false] {
        if down {
            visual.simulate_mouse_down(link, MouseButton::Left, Modifiers::default());
        } else {
            visual.simulate_mouse_up(link, MouseButton::Left, Modifiers::default());
        }
        visual.run_until_parked();
        assert_eq!(
            reader.selected_text(visual),
            before.0,
            "down={down}, bounds={bounds:?}, link={link:?}"
        );
        assert_eq!(reader.content_entity_id(visual), before.1);
        assert_eq!(reader.current_rel(visual), before.2);
        let (h, h_ix) = reader.navigation_history(visual);
        assert_eq!(h, before.3);
        assert_eq!(h_ix, before.4);
        assert_eq!(reader.link_notice(visual), before.5);
        let scroll = reader.scroll_top(visual);
        assert_eq!(scroll.item_ix, before.6.item_ix);
        assert_eq!(scroll.offset_in_item, before.6.offset_in_item);
        assert_eq!(reader.note_source(visual), before.7);
    }
    // Multi-click on the same inert link still performs ordinary word selection.
    visual.simulate_event(MouseDownEvent {
        position: link,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    visual.simulate_event(MouseUpEvent {
        position: link,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 2,
    });
    visual.run_until_parked();
    assert_eq!(reader.selected_text(visual).trim(), "Target");
    assert_eq!(reader.current_rel(visual), "start.md");
    assert_eq!(reader.link_notice(visual), before.5);
    // A lost release on an exempt link cannot exempt the next ordinary press.
    visual.simulate_mouse_down(link, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_click(start, Modifiers::default());
    visual.run_until_parked();
    assert!(
        reader.selected_text(visual).is_empty(),
        "ordinary text click still clears selection"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("start.md")).unwrap(),
        source
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn the_first_click_on_a_link_opens_it_after_a_word_selection(cx: &mut TestAppContext) {
    // #1234: double-click a word, Escape, double-click another word, Escape, then one click on
    // a link: the note stayed and only a second click opened the target.
    cx.update(test_init_and_bind_keys);
    let root = std::env::temp_dir().join(format!(
        "okilum-link-after-selection-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let source = "[Target control](target.md)\n\nAlpha beta gamma delta epsilon.\n";
    std::fs::write(root.join("start.md"), source).unwrap();
    std::fs::write(root.join("target.md"), "# Target").unwrap();
    let (reader, visual) = PreparedLinksReader::open(cx, root.clone(), "start.md", None, None);
    visual.run_until_parked();
    let link_origin = reader.paragraph_origin(0, visual);
    let word_origin = reader.paragraph_origin(1, visual);
    let link = link_origin + point(px(25.), px(10.));
    // A real double-click: the first press and release, then the second with click_count 2.
    let double_click = |visual: &mut VisualTestContext, at: Point<Pixels>| {
        for click_count in [1, 2] {
            visual.simulate_event(MouseDownEvent {
                position: at,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count,
                first_mouse: false,
            });
            visual.simulate_event(MouseUpEvent {
                position: at,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count,
            });
        }
        visual.run_until_parked();
    };
    // Target the actual second paragraph, independently of opening space.
    let word = |dx: f32| word_origin + point(px(dx), px(10.));
    double_click(visual, word(10.));
    let first = reader.selected_text(visual);
    assert!(
        !first.trim().is_empty() && first.trim().len() < 12,
        "positive control: a word is selected: {first:?}"
    );
    visual.simulate_keystrokes("escape");
    double_click(visual, word(70.));
    let second = reader.selected_text(visual);
    assert!(
        !second.trim().is_empty() && second != first,
        "positive control: another word is selected: {second:?}"
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    // A real click: the pointer arrives, then the press and the release in one go, with no
    // frame drawn in between (xdotool, a quick tap, or a slow frame). The link handler of the
    // frame that showed the selection must still be there for the release.
    visual.update(|window, cx| {
        for event in [
            PlatformInput::MouseMove(MouseMoveEvent {
                position: link,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            PlatformInput::MouseDown(MouseDownEvent {
                position: link,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            PlatformInput::MouseUp(MouseUpEvent {
                position: link,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
        ] {
            window.dispatch_event(event, cx);
        }
    });
    visual.run_until_parked();
    assert_eq!(
        reader.current_rel(visual),
        "target.md",
        "the first click opens the link"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn a_drag_selection_that_ends_over_a_link_does_not_open_it(cx: &mut TestAppContext) {
    // #1234 review: the link handler is registered on every frame now, so the event-time
    // selection check alone keeps a drag that ends on a link from navigating. Both with a
    // frame between the events and without one.
    cx.update(test_init_and_bind_keys);
    let root = std::env::temp_dir().join(format!("okilum-drag-over-link-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let source = "[Target control](target.md)\n\nUnique selectable paragraph for the drag.\n";
    std::fs::write(root.join("start.md"), source).unwrap();
    std::fs::write(root.join("target.md"), "# Target").unwrap();
    for frames_between in [true, false] {
        let (reader, visual) = PreparedLinksReader::open(cx, root.clone(), "start.md", None, None);
        visual.run_until_parked();
        let link_origin = reader.paragraph_origin(0, visual);
        let word_origin = reader.paragraph_origin(1, visual);
        let link = link_origin + point(px(25.), px(10.));
        let start = word_origin + point(px(5.), px(10.));
        let events = [
            PlatformInput::MouseMove(MouseMoveEvent {
                position: start,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            PlatformInput::MouseDown(MouseDownEvent {
                position: start,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            }),
            PlatformInput::MouseMove(MouseMoveEvent {
                position: link,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            }),
            PlatformInput::MouseUp(MouseUpEvent {
                position: link,
                button: MouseButton::Left,
                modifiers: Modifiers::default(),
                click_count: 1,
            }),
        ];
        if frames_between {
            for event in events {
                visual.update(|window, cx| {
                    window.dispatch_event(event, cx);
                });
                visual.run_until_parked();
            }
        } else {
            visual.update(|window, cx| {
                for event in events {
                    window.dispatch_event(event, cx);
                }
            });
            visual.run_until_parked();
        }
        let selected = reader.selected_text(visual);
        assert!(
            !selected.trim().is_empty(),
            "frames_between={frames_between}: positive control, the drag selected text"
        );
        assert_eq!(
            reader.current_rel(visual),
            "start.md",
            "frames_between={frames_between}: a drag ending on a link must not open it"
        );
        visual.update(|window, _| window.remove_window());
        visual.run_until_parked();
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn reader_refresh_updates_status_without_replacing_document_or_history(cx: &mut TestAppContext) {
    cx.update(test_init_and_bind_keys);
    let root =
        std::env::temp_dir().join(format!("okilum-prepared-reader-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    okilum_shell_text::prepared_links::start_painted_links_trace();
    let source =
        "# Start\n\n[Absent](target.md#Landing)\n\n> [!note]\n> [[target#Landing|Nested]]\n";
    std::fs::write(root.as_path().join("start.md"), source).unwrap();
    let (reader, visual) = PreparedLinksReader::open(cx, root.clone(), "start.md", None, None);
    visual.run_until_parked();
    let url = "okilum://unresolved/target.md%23Landing";
    let urls = reader.link_identity_urls(visual);
    assert_eq!(
        urls.len(),
        2,
        "positive control: document and nested callout links"
    );
    let assert_paint = |missing: bool| {
        let trace = okilum_shell_text::prepared_links::painted_links_snapshot();
        for url in &urls {
            assert_eq!(
                trace
                    .iter()
                    .rfind(|(u, _, _)| u == url)
                    .map(|(_, inert, wavy)| (*inert, *wavy)),
                Some((missing, missing)),
                "actual paint for {url}"
            );
        }
    };
    assert_paint(true);
    assert_eq!(
        reader.prepared_link_status(url, visual),
        Some(LinkStatus::MissingDocument)
    );
    reader.select_all(visual);
    reader.set_link_notice(Some("Retain notice".into()), visual);
    let content = reader.content_entity_id(visual);
    let selection = reader.selected_text(visual);
    assert!(
        !selection.is_empty(),
        "positive control: selected document text"
    );
    reader.handle_link(url, visual);
    assert_eq!(reader.current_rel(visual), "start.md");
    assert_eq!(
        reader.navigation_history(visual),
        (vec!["start.md".to_string()], 0)
    );
    assert_eq!(reader.link_notice(visual).as_deref(), Some("Retain notice"));
    for (text, expected) in [
        (Some("# Other"), LinkStatus::MissingHeading),
        (Some("# Landing"), LinkStatus::Resolved),
        (None, LinkStatus::MissingDocument),
    ] {
        if let Some(text) = text {
            std::fs::write(root.as_path().join("target.md"), text).unwrap();
        } else {
            std::fs::rename(
                root.as_path().join("target.md"),
                root.as_path().join("renamed.md"),
            )
            .unwrap();
        }
        okilum_shell_text::prepared_links::clear_painted_links_trace();
        let mut changes = okilum_core::Changes::default();
        changes.changed.insert("target.md".into());
        reader.apply_vault_changes(changes, visual);
        assert!(
            reader.prepared_links_empty(visual),
            "refresh immediately exposes pending evidence"
        );
        visual.run_until_parked();
        assert_eq!(reader.prepared_link_status(url, visual), Some(expected));
        assert_eq!(reader.selected_text(visual), selection);
        assert_eq!(reader.content_entity_id(visual), content);
        assert_eq!(reader.navigation_history(visual).0, ["start.md"]);
        assert_paint(expected.is_missing());
    }
    // Force a late previous-source completion through the actual async seam.
    reader.refresh_link_preparation(visual);
    reader.invalidate_links(visual);
    visual.run_until_parked();
    assert!(reader.prepared_links_empty(visual));
    assert_eq!(
        std::fs::read_to_string(root.join("start.md")).unwrap(),
        source
    );
    okilum_shell_text::prepared_links::stop_painted_links_trace();
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn highlighted_heading_preparation_agrees_with_reader_navigation_and_back(cx: &mut TestAppContext) {
    cx.update(test_init_and_bind_keys);
    let root =
        std::env::temp_dir().join(format!("okilum-highlight-heading-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n\n[Go](target.md#Landing)").unwrap();
    std::fs::write(root.join("target.md"), "# ==Landing==\n\n[Self](#Landing)").unwrap();
    let (reader, visual) = PreparedLinksReader::open(cx, root.clone(), "start.md", None, None);
    visual.run_until_parked();
    let url = reader.link_identity_urls(visual)[0].clone();
    assert_eq!(
        reader.prepared_link_status(&url, visual),
        Some(LinkStatus::Resolved)
    );
    reader.handle_link(&url, visual);
    visual.run_until_parked();
    assert_eq!(reader.current_rel(visual), "target.md");
    assert!(reader.link_notice(visual).is_none());
    let self_url = reader.link_identity_urls(visual)[0].clone();
    assert_eq!(
        reader.prepared_link_status(&self_url, visual),
        Some(LinkStatus::Resolved),
        "self and cross-note heading states agree"
    );
    assert!(okilum_core::document_links::heading(&reader.note_source(visual), "Landing").is_ok());
    reader.history_move(-1, visual);
    visual.run_until_parked();
    assert_eq!(reader.current_rel(visual), "start.md");
    // Read failure remains unknown, never a fabricated missing heading.
    // Not FF FE: since #3759 that is an empty UTF-16 note, which reads.
    std::fs::write(root.join("target.md"), [0xff, 0xff]).unwrap();
    reader.refresh_link_preparation(visual);
    visual.run_until_parked();
    // Progressive first-source URLs may be unresolved until inventory;
    // Back prepares a new emitted identity against the full inventory.
    let back_url = reader.link_identity_urls(visual)[0].clone();
    assert_eq!(
        reader.prepared_link_status(&back_url, visual),
        Some(LinkStatus::Unknown)
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn adjacent_embed_setext_preparation_agrees_with_navigation_and_self(cx: &mut TestAppContext) {
    cx.update(test_init_and_bind_keys);
    let root =
        std::env::temp_dir().join(format!("okilum-highlight-heading-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n\n[Go](target.md#Landing)").unwrap();
    std::fs::write(
        root.join("target.md"),
        "![[child]]\nLanding\n=======\n\n[Self](#Landing)",
    )
    .unwrap();
    std::fs::write(root.join("child.md"), "Child body").unwrap();
    let (reader, visual) = PreparedLinksReader::open(cx, root.clone(), "start.md", None, None);
    visual.run_until_parked();
    let url = reader.link_identity_urls(visual)[0].clone();
    assert_eq!(
        reader.prepared_link_status(&url, visual),
        Some(LinkStatus::Resolved)
    );
    reader.handle_link(&url, visual);
    visual.run_until_parked();
    assert_eq!(reader.current_rel(visual), "target.md");
    assert!(reader.link_notice(visual).is_none());
    let self_url = reader.link_identity_urls(visual)[0].clone();
    assert_eq!(
        reader.prepared_link_status(&self_url, visual),
        Some(LinkStatus::Resolved),
        "self and cross-note heading states agree"
    );
    assert!(okilum_core::document_links::heading(&reader.note_source(visual), "Landing").is_ok());
    reader.history_move(-1, visual);
    visual.run_until_parked();
    assert_eq!(reader.current_rel(visual), "start.md");
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn unresolved_embed_setext_preparation_agrees_with_navigation_and_self(cx: &mut TestAppContext) {
    cx.update(test_init_and_bind_keys);
    let root =
        std::env::temp_dir().join(format!("okilum-highlight-heading-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n\n[Go](target.md#Landing)").unwrap();
    std::fs::write(
        root.join("target.md"),
        "![[child]]\nLanding\n=======\n\n[Self](#Landing)",
    )
    .unwrap();
    let (reader, visual) = PreparedLinksReader::open(cx, root.clone(), "start.md", None, None);
    visual.run_until_parked();
    let url = reader.link_identity_urls(visual)[0].clone();
    assert_eq!(
        reader.prepared_link_status(&url, visual),
        Some(LinkStatus::Resolved)
    );
    reader.handle_link(&url, visual);
    visual.run_until_parked();
    assert_eq!(reader.current_rel(visual), "target.md");
    assert!(reader.link_notice(visual).is_none());
    let self_url = reader.link_identity_urls(visual)[0].clone();
    assert_eq!(
        reader.prepared_link_status(&self_url, visual),
        Some(LinkStatus::Resolved),
        "self and cross-note heading states agree"
    );
    assert!(okilum_core::document_links::heading(&reader.note_source(visual), "Landing").is_ok());
    reader.history_move(-1, visual);
    visual.run_until_parked();
    assert_eq!(reader.current_rel(visual), "start.md");
    std::fs::remove_dir_all(root).unwrap();
}
