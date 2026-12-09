use super::*;
use ::core::prelude::v1::test;

fn current() -> Build {
    Build {
        build: 15053,
        source: "a".repeat(40),
    }
}
fn offline_view(cx: &mut App) -> Entity<NotesView> {
    cx.new(|_| NotesView {
        current: current(),
        since: Some(15001),
        notes: Some(Range {
            unavailable: Some(model::Unavailable::FetchFailed),
            ..Range::default()
        }),
        history: "",
        _task: None,
    })
}
struct Surface {
    focus: FocusHandle,
}
impl Render for Surface {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .track_focus(&self.focus)
            .size_full()
            .child("Document")
            .children(Root::render_sheet_layer(window, cx))
            .children(Root::render_notification_layer(window, cx))
    }
}

#[gpui::test]
fn update_toast_does_not_steal_focus_and_expires(cx: &mut TestAppContext) {
    cx.update(|cx| {
        crate::test_init(cx);
        cx.set_reduce_motion(true);
    });
    let (_, visual) = cx.add_window_view(|window, cx| {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let view = cx.new(|_| Surface { focus });
        Root::new(view, window, cx)
    });
    visual.run_until_parked();
    let before = visual.update(|window, cx| window.focused(cx));
    visual.update(|window, cx| announce(current(), 15001, window, cx));
    visual.run_until_parked();
    visual.update(|window, cx| {
        assert_eq!(
            window.notifications(cx).len(),
            1,
            "positive control: visible toast"
        );
        assert_eq!(window.focused(cx), before);
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("updated-whats-new").is_some());
    visual.executor().advance_clock(Duration::from_secs(5));
    visual.run_until_parked();
    visual.update(|window, cx| {
        assert_eq!(window.notifications(cx).len(), 1);
        assert_eq!(window.focused(cx), before);
    });
    visual.executor().advance_clock(Duration::from_secs(5));
    visual.run_until_parked();
    visual.update(|window, cx| {
        assert!(window.notifications(cx).is_empty());
        assert_eq!(window.focused(cx), before);
    });
}

#[gpui::test]
fn actual_reader_and_about_render_the_sheet_and_offline_fallback(cx: &mut TestAppContext) {
    cx.update(|cx| {
        crate::test_init(cx);
        bind_keys(cx);
        cx.set_reduce_motion(true);
    });
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("start.md"), "# Start\n").unwrap();
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = cx.new(|cx| {
            Reader::new(
                Opts {
                    vault: Some(temp.path().to_owned()),
                    note: Some("start.md".into()),
                    session_directory: Some(temp.path().join("state")),
                    index_dir: Some(temp.path().join("index")),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        Root::new(reader, window, cx)
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        let view = offline_view(cx);
        open(view, window, cx);
    });
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        visual.debug_bounds("whats-new-content").is_some(),
        "actual Reader sheet layer"
    );
    assert!(visual.debug_bounds("whats-new-offline").is_some());
    // Open the real Settings/About window through the application's public path.
    visual.update(|_, cx| crate::reader_settings::show_about(cx));
    visual.run_until_parked();
    let settings = visual
        .windows()
        .into_iter()
        .find(|&handle| {
            VisualTestContext::from_window(handle, visual)
                .window_title()
                .as_deref()
                == Some("Okilum Settings")
        })
        .unwrap();
    let mut settings = VisualTestContext::from_window(settings, visual);
    settings.run_until_parked();
    settings.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        settings.debug_bounds("desktop-about").is_some(),
        "positive control: About drawn"
    );
    // Populate the real About window with the same sheet and a known offline
    // result, so this render regression never contacts a server.
    settings.update(|window, cx| {
        let view = offline_view(cx);
        open(view, window, cx);
    });
    settings.run_until_parked();
    settings.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        settings.debug_bounds("whats-new-content").is_some(),
        "actual Settings sheet layer"
    );
    assert!(settings.debug_bounds("whats-new-offline").is_some());
    assert!(
        settings.debug_bounds("whats-new-releases").is_some(),
        "offline release link retained"
    );
}

#[gpui::test]
fn unpublished_and_failed_ranges_show_changes_link_and_only_total_failures_offer_retry(
    cx: &mut TestAppContext,
) {
    cx.update(crate::test_init);
    let mut view = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let notes = offline_view(cx);
        view = Some(notes.clone());
        Root::new(notes, window, cx)
    });
    let view = view.unwrap();
    for reason in [
        model::Unavailable::NotPublished,
        model::Unavailable::FetchFailed,
    ] {
        for partial in [false, true] {
            view.update(visual, |view, cx| {
                view.history = "Repair typing on fence lines";
                view.notes = Some(Range {
                    unavailable: Some(reason),
                    builds: if partial {
                        vec![serde_json::from_slice(include_bytes!("fixtures/15053.json")).unwrap()]
                    } else {
                        vec![]
                    },
                });
                cx.notify();
            });
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
            assert!(
                visual.debug_bounds("whats-new-source").is_some(),
                "useful merged-changes fallback"
            );
            // A partial chain already survived the automatic retry and shows
            // the builds that did load, so only a total failure offers Retry.
            assert_eq!(
                visual.debug_bounds("whats-new-retry").is_some(),
                reason == model::Unavailable::FetchFailed && !partial
            );
            assert_eq!(
                visual.debug_bounds("whats-new-unpublished").is_some(),
                reason == model::Unavailable::NotPublished && partial
            );
            assert_eq!(
                visual.debug_bounds("whats-new-offline").is_some(),
                reason == model::Unavailable::FetchFailed && partial
            );
            assert_eq!(visual.debug_bounds("whats-new-history").is_some(), !partial);
            let changes = visual.debug_bounds("whats-new-source").unwrap();
            let releases = visual.debug_bounds("whats-new-releases").unwrap();
            assert_eq!(
                changes.left(),
                releases.left(),
                "both link rows stay left aligned"
            );
            view.read_with(visual, |view, _| {
                let notes = view.notes.as_ref().unwrap();
                assert_eq!(notes.builds.len(), usize::from(partial));
                if partial {
                    assert_eq!(notes.builds[0].items[0].pr, 1482);
                }
            });
        }
    }
}

#[gpui::test]
fn channel_and_client_problems_explain_themselves_without_offering_retry(cx: &mut TestAppContext) {
    cx.update(crate::test_init);
    let mut view = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let notes = offline_view(cx);
        view = Some(notes.clone());
        Root::new(notes, window, cx)
    });
    let view = view.unwrap();
    for (reason, selector) in [
        (model::Unavailable::UnknownChannel, "whats-new-channel"),
        (model::Unavailable::NoClient, "whats-new-no-client"),
    ] {
        view.update(visual, |view, cx| {
            view.notes = Some(Range {
                unavailable: Some(reason),
                builds: Vec::new(),
            });
            cx.notify();
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        // The message says what is wrong instead of blaming the network.
        assert!(visual.debug_bounds(selector).is_some());
        assert!(visual.debug_bounds("whats-new-offline").is_none());
        assert!(visual.debug_bounds("whats-new-unpublished").is_none());
        assert!(
            visual.debug_bounds("whats-new-retry").is_none(),
            "retrying a deterministic problem is pointless"
        );
        assert!(
            visual.debug_bounds("whats-new-source").is_some(),
            "useful merged-changes fallback"
        );
    }
}
