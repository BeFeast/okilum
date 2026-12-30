use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::text::{TextView, TextViewState};
use okilum_core::document_links::prepared::LinkStatus;
use okilum_shell::reader_open_fixture::{bind_keys, test_init, OpenReader, Opts};
use okilum_shell_text::reader_sidebar_actions::SideItem;
use okilum_shell_text::{
    prepared_links,
    reader_hover::{link_presentation, missing_note_target, resolved_target, Target},
};
use std::time::Duration;
use std::{path::PathBuf, sync::Arc};

#[gpui::test]
#[cfg(any(unix, windows))]
fn missing_hover_creates_inline_with_default_template_and_resolves_without_watcher(
    cx: &mut gpui::TestAppContext,
) {
    // Exercise keyboard routing with a stable sidebar, not its opening animation.
    cx.update(|cx| cx.set_reduce_motion(true));
    let (reader, visual, root) = fixture(cx);
    let root = root.canonicalize().unwrap();
    std::fs::create_dir_all(root.join("@Schema/Templates")).unwrap();
    std::fs::write(
        root.join("@Schema/Templates/Note.md"),
        "# {{title}}\nDefault body",
    )
    .unwrap();
    std::fs::create_dir(root.join("Life")).unwrap();
    let source = "[[Новая 🧠|Alias]]\n";
    std::fs::write(root.join("Life/Start.md"), source).unwrap();
    let state = tempfile::tempdir().unwrap();
    reader.update_visual(visual, |r| {
        r.prepare_hover_document(state.path(), "Life/Start.md", true);
    });
    visual.run_until_parked();
    let url = reader.read_with(visual, |r, _| r.link_identities()[0].url.clone());
    reader.read_with(visual, |r, _| {
        assert_eq!(r.prepared_links()[&url].status, LinkStatus::MissingDocument);
        let plain = prepared_links::presentation(&url, r.prepared_links());
        assert!(
            plain.tooltip.is_some(),
            "tooltip positive control without a card"
        );
        assert!(missing_note_target(&url, r.prepared_links(), r.link_identities()).is_some());
        let cards = std::collections::BTreeSet::from([url.clone()]);
        let card = link_presentation(&url, r.prepared_links(), &cards);
        assert!(
            card.tooltip.is_none(),
            "Create note card owns the explanation"
        );
        assert!(card.inert && card.style.underline.is_some());
        assert!(
            link_presentation(&url, r.prepared_links(), &Default::default())
                .tooltip
                .is_some()
        );
        assert!(
            link_presentation("https://example.org", r.prepared_links(), &cards)
                .tooltip
                .is_none(),
            "external links use the custom hover card"
        );
    });
    let origin = reader.read_with(visual, |r, _| r.paragraph_origin(0));
    visual.simulate_mouse_move(origin + point(px(25.), px(10.)), None, Modifiers::default());
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(350));
    visual.run_until_parked();
    let button = visual
        .debug_bounds("create-hover-note")
        .expect("missing hover offers create");
    let card = visual.debug_bounds("note-hover-preview").unwrap();
    let title = visual.debug_bounds("note-hover-title").unwrap();
    let message = visual.debug_bounds("note-hover-message").unwrap();
    assert!(title.top() > card.top() && title.bottom() < card.bottom());
    assert!(message.top() >= title.bottom() && message.bottom() <= card.bottom());
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |r, cx| {
        let creation = r.creation().expect("inline creation");
        assert_eq!(creation.input.read(cx).value().as_ref(), "Новая 🧠.md");
        assert_eq!(creation.folder, "Life");
        let rows = r.sidebar_items();
        let folder = rows
            .iter()
            .position(|row| matches!(row, SideItem::Tree(r) if r.path == "Life"))
            .unwrap();
        assert!(matches!(&rows[folder + 1], SideItem::Create(_, 1, ..)));
        assert_eq!(creation.selected_template, Some("Note.md"));
    });
    assert!(!visual.did_prompt_for_new_path());
    assert!(
        visual.debug_bounds("inline-create-row").is_some(),
        "inline row visible"
    );
    reader.update_visual(visual, |r| {
        assert!(r.creation_focused(), "inline input focused");
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert!(
            root.join("Life/Новая 🧠.md").exists(),
            "creation exists={}, current={}, error={:?}, notice={:?}",
            r.creation().is_some(),
            r.current_rel(),
            r.creation().and_then(|c| c.error),
            r.link_notice()
        );
    });
    assert_eq!(
        std::fs::read_to_string(root.join("Life/Новая 🧠.md")).unwrap(),
        "# Новая 🧠\nDefault body"
    );
    reader.update_visual(visual, |r| {
        assert_eq!(r.view().current_rel(), "Life/Новая 🧠.md");
        // Resolver has the created identity even before watcher delivery.
        assert!(matches!(
            r.view().vault().resolve_from("Новая 🧠", "Life/Start.md"),
            okilum_core::vault::Resolution::Resolved { .. }
        ));
        r.open_note("Life/Start.md");
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert!(r
            .prepared_links()
            .values()
            .any(|s| s.status == LinkStatus::Resolved));
        assert!(r.missing_note_path(&url).is_none());
    });
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
#[cfg(any(unix, windows))]
fn missing_create_cancel_collision_and_nonmissing_exclusions(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (reader, visual, root) = fixture(cx);
    let state = tempfile::tempdir().unwrap();
    std::fs::write(root.join("Start.md"), "[[Missing]]\n").unwrap();
    reader.update_visual(visual, |r| {
        r.prepare_hover_document(state.path(), "Start.md", false);
    });
    visual.run_until_parked();
    let url = reader.read_with(visual, |r, _| r.link_identities()[0].url.clone());
    reader.update_visual(visual, |r| r.create_missing_note(&url));
    visual.run_until_parked();
    visual.simulate_keystrokes("escape");
    reader.read_with(visual, |r, _| assert!(r.creation().is_none()));
    assert!(!root.join("Missing.md").exists());
    reader.update_visual(visual, |r| r.create_missing_note(&url));
    visual.run_until_parked();
    // Another writer wins after the preview, before Enter.
    std::fs::write(root.join("Missing.md"), "External writer").unwrap();
    visual.simulate_keystrokes("enter");
    reader.read_with(visual, |r, _| {
        assert!(r.creation().unwrap().error.is_some());
        assert!(!r
            .sidebar_items()
            .iter()
            .any(|row| matches!(row, SideItem::CreateError(..))));
    });
    visual.update(|window, cx| {
        use gpui_component::WindowExt;
        assert!(
            !window.notifications(cx).is_empty(),
            "collision is visible in the overlay"
        );
    });
    assert_eq!(
        std::fs::read_to_string(root.join("Missing.md")).unwrap(),
        "External writer"
    );
    reader.update_visual(visual, |r| {
        for status in [
            LinkStatus::Resolved,
            LinkStatus::Ambiguous,
            LinkStatus::MissingHeading,
        ] {
            r.set_link_status(&url, status);
            assert!(r.view().missing_note_path(&url).is_none());
        }
    });
    std::fs::remove_dir_all(root).unwrap();
}

fn fixture(cx: &mut gpui::TestAppContext) -> (OpenReader, &mut gpui::VisualTestContext, PathBuf) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let root = std::env::temp_dir().join(format!("okilum-hover-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(
        root.join("Start.md"),
        "# Start\n\n[[sub/Target#Landing|Preview target]]\n\n[External](https://example.com)\n",
    )
    .unwrap();
    std::fs::write(root.join("sub/Target.md"), format!("# Target\n\n{}\n\n## Landing\n\n> [!note]\n> Nested **body**\n\n| A | B |\n| - | - |\n| 1 | 2 |\n\n[[Start]]\n", "Paragraph.\n\n".repeat(40))).unwrap();
    let (reader, visual) = OpenReader::mount(
        cx,
        Opts {
            vault: Some(root.clone()),
            note: Some("Start.md".into()),
            ..Default::default()
        },
    );
    visual.simulate_resize(size(px(1400.), px(900.)));
    visual.run_until_parked();
    (reader, visual, root)
}

#[gpui::test]
fn linked_from_previews_only_from_the_title_beside_the_panel_and_scrolling_wins(
    cx: &mut gpui::TestAppContext,
) {
    let (reader, visual, root) = fixture(cx);
    reader.update_visual(visual, |v| {
        v.show_backlinks();
    });
    visual.run_until_parked();
    let visible = |visual: &mut gpui::VisualTestContext| {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.debug_bounds("recent-hover-card").is_some()
    };
    let settle = |visual: &mut gpui::VisualTestContext, ms: u64| {
        visual.executor().advance_clock(Duration::from_millis(ms));
        visual.run_until_parked();
    };
    let place = visual
        .debug_bounds("backlink-place-0-0")
        .expect("positive control: Start.md has a place in sub/Target.md");
    let title = visual.debug_bounds("backlink-title-0").unwrap();
    let list = visual.debug_bounds("backlinks-list").unwrap();
    let away = point(px(300.), px(300.));

    let wheel = |visual: &mut gpui::VisualTestContext| {
        visual.simulate_event(gpui::ScrollEvent {
            position: place.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-24.))),
            ..Default::default()
        });
        visual.run_until_parked();
    };

    // The context line never previews.
    visual.simulate_mouse_move(place.center(), None, gpui::Modifiers::default());
    settle(visual, 1000);
    assert!(!visible(visual), "a place line opened a preview");

    // The title does, after the usual delay, beside the panel.
    visual.simulate_mouse_move(title.center(), None, gpui::Modifiers::default());
    settle(visual, 200);
    assert!(!visible(visual), "not before the link-hover delay");
    settle(visual, 400);
    assert!(visible(visual), "title previews");
    let preview = visual.debug_bounds("recent-hover-card").unwrap();
    assert!(
        preview.right() <= list.left(),
        "preview {preview:?} covers the list {list:?}"
    );

    // A scroll over the list closes it; resting again right away does
    // not reopen it until scrolling has been quiet.
    wheel(visual);
    visual.run_until_parked();
    assert!(!visible(visual), "scroll closes the preview");
    visual.simulate_mouse_move(away, None, gpui::Modifiers::default());
    visual.simulate_mouse_move(title.center(), None, gpui::Modifiers::default());
    settle(visual, 400);
    assert!(!visible(visual), "no preview straight after a scroll");
    settle(visual, 400);
    assert!(
        visible(visual),
        "the title previews again once scrolling stopped"
    );

    // Drive the scroll clock separately from the hover timer. A later
    // wheel event cancels the first pending preview, even past its deadline.
    wheel(visual);
    settle(visual, 100);
    visual.simulate_mouse_move(away, None, gpui::Modifiers::default());
    visual.simulate_mouse_move(title.center(), None, gpui::Modifiers::default());
    settle(visual, 200);
    assert!(!visible(visual), "the first quiet-period wait is pending");
    wheel(visual);
    visual.run_until_parked();
    visual.simulate_mouse_move(away, None, gpui::Modifiers::default());
    visual.simulate_mouse_move(title.center(), None, gpui::Modifiers::default());
    settle(visual, 400);
    assert!(
        !visible(visual),
        "a stale hover deadline cannot win over another scroll"
    );
    settle(visual, 200);
    assert!(
        visible(visual),
        "the replacement timer opens after the new quiet period"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn delayed_preview_lands_without_navigating_and_closes(cx: &mut gpui::TestAppContext) {
    let (reader, visual, root) = fixture(cx);
    let original = reader.read_with(visual, |v, _| {
        (v.current_rel(), v.navigation_history().len())
    });
    reader.update_visual(visual, |v| {
        let url = v
            .view()
            .link_identities()
            .iter()
            .find(|link| {
                resolved_target(
                    &link.url,
                    v.view().prepared_links(),
                    &v.view().current_rel(),
                )
                .is_some()
            })
            .expect("resolved internal positive control")
            .url
            .clone();
        assert!(
            resolved_target(&url, v.view().prepared_links(), &v.view().current_rel()).is_some(),
            "url={url}, states={:?}",
            v.view().prepared_links()
        );
        v.hover_link(&url, true, point(px(650.), px(250.)));
    });
    visual.run_until_parked();
    reader.read_with(visual, |v, _| assert!(!v.preview().visible));
    visual.executor().advance_clock(Duration::from_millis(350));
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(60));
    visual.run_until_parked();
    reader.read_with(visual, |v, cx| {
        assert!(v.preview().visible);
        assert!(v.preview().message.is_none(), "{:?}", v.preview().message);
        let text = v
            .preview()
            .content
            .as_ref()
            .expect("rendered positive control")
            .read(cx);
        assert!(
            text.list_state().logical_scroll_top().item_ix > 20,
            "heading landing"
        );
        assert_eq!((v.current_rel(), v.navigation_history().len()), original);
    });
    assert!(visual.debug_bounds("note-hover-preview").is_some());
    reader.update_visual(visual, |v| {
        v.enter_preview();
    });
    visual.executor().advance_clock(Duration::from_millis(250));
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert!(v.preview().visible, "moving into preview keeps it")
    });
    reader.update_visual(visual, |v| v.dismiss());
    visual.run_until_parked();
    assert!(visual.debug_bounds("note-hover-preview").is_none());
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn stale_delay_and_missing_heading_never_show_wrong_note(cx: &mut gpui::TestAppContext) {
    let (reader, visual, root) = fixture(cx);
    reader.update_visual(visual, |v| {
        v.hover_note(
            "old".into(),
            Target {
                path: "Start.md".into(),
                heading: None,
            },
            point(px(600.), px(200.)),
        );
        v.hover_note(
            "new".into(),
            Target {
                path: "sub/Target.md".into(),
                heading: Some("Missing".into()),
            },
            point(px(600.), px(200.)),
        );
    });
    visual.executor().advance_clock(Duration::from_millis(400));
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert_eq!(v.preview().source, Some("new"));
        assert!(v.preview().content.is_none());
        assert!(v.preview().message.is_some());
    });
    reader.update_visual(visual, |v| {
        v.clear_hover();
    });
    visual.run_until_parked();
    std::fs::remove_dir_all(root).unwrap();
}
/// #773: a delayed preview started for one pane never opens, loads or
/// lands in another. The pane identity is checked before any mutation.
#[gpui::test]
fn pane773_delayed_preview_for_another_pane_changes_nothing(cx: &mut gpui::TestAppContext) {
    for reopen in [false, true] {
        let (reader, visual, root) = fixture(cx);
        reader.update_visual(visual, |v| {
            v.hover_note(
                "link".into(),
                Target {
                    path: "sub/Target.md".into(),
                    heading: Some("Landing".into()),
                },
                point(px(600.), px(200.)),
            );
            if reopen {
                v.reopen_as_new_pane();
            }
        });
        visual.executor().advance_clock(Duration::from_millis(400));
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            let h = v.preview();
            if reopen {
                assert!(!h.visible && !h.loading, "nothing opened in the other pane");
                assert!(h.content.is_none() && h.message.is_none());
            } else {
                assert!(h.visible, "positive control: the same pane shows it");
                assert!(h.content.is_some());
            }
        });
        reader.update_visual(visual, |v| v.clear_hover());
        visual.run_until_parked();
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[gpui::test]
fn inline_hover_uses_exact_geometry_and_reports_leave(cx: &mut gpui::TestAppContext) {
    struct Harness {
        text: Entity<TextViewState>,
        calls: Arc<std::sync::Mutex<Vec<bool>>>,
    }
    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let calls = self.calls.clone();
            div()
                .size_full()
                .child(TextView::new(&self.text).w_full().on_link_hover(
                    move |url, active, _, _, _| {
                        assert_eq!(url.as_ref(), "okilum://open/Target.md");
                        calls.lock().unwrap().push(active);
                    },
                ))
        }
    }
    cx.update(test_init);
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let observed = calls.clone();
    let (_, visual) = cx.add_window_view(|_, cx| Harness {
        text: cx.new(|cx| TextViewState::markdown("[Preview](okilum://open/Target.md)", cx)),
        calls,
    });
    visual.run_until_parked();
    visual.simulate_mouse_move(point(px(12.), px(12.)), None, gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(
        observed.lock().unwrap().contains(&true),
        "internal link positive control"
    );
    visual.simulate_mouse_move(point(px(500.), px(12.)), None, gpui::Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        observed.lock().unwrap().last(),
        Some(&false),
        "blank line area is not a link"
    );
}

/// #4296: the click that opens a link's file menu beats the 150 ms hover delay.
/// The card used to appear over the menu, and the closed menu kept the focus,
/// so Find did not answer its key.
#[gpui::test]
fn outside_file_menu_stops_the_link_card_and_gives_the_focus_back(cx: &mut gpui::TestAppContext) {
    let (reader, visual, root) = fixture(cx);
    let outside = tempfile::tempdir().unwrap();
    let file = outside.path().canonicalize().unwrap().join("map.md");
    std::fs::write(&file, "# Map\n").unwrap();
    let url = url::Url::from_file_path(&file).unwrap();
    std::fs::write(root.join("Links.md"), format!("[Map of files]({url})\n")).unwrap();
    let state = tempfile::tempdir().unwrap();
    reader.update_visual(visual, |r| {
        r.prepare_hover_document(state.path(), "Links.md", true);
    });
    visual.run_until_parked();
    let link = reader.read_with(visual, |r, _| r.paragraph_origin(0)) + point(px(25.), px(10.));

    visual.simulate_mouse_move(link, None, Modifiers::default());
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert!(r.link_card_active(), "control: the hover started a card")
    });
    visual.simulate_click(link, Modifiers::default());
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(500));
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert!(r.file_menu_open(), "the click opened the file menu");
        assert!(!r.link_card_active(), "no card may cover the menu");
    });

    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    reader.read_with(visual, |r, _| assert!(!r.file_menu_open()));
    visual.simulate_keystrokes("secondary-f");
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert!(
            r.note_find_open(),
            "Find answers its key after the menu closed"
        )
    });
    std::fs::remove_dir_all(root).unwrap();
}
