use super::*;
use ::core::prelude::v1::test;
use std::{cell::Cell, rc::Rc};

fn message(position: u64) -> TimelineItem {
    serde_json::from_value(serde_json::json!({
        "position": position, "itemId": format!("item-{position}"), "messageId": format!("message-{position}"),
        "type": if position.is_multiple_of(2) { "user_message" } else { "assistant_message" },
        "status": "completed", "text": format!("Message {position}: **retained history** with a second line.\n\nText 🧠"), "updatedAt": "now"
    })).unwrap()
}
fn fixture(
    cx: &mut TestAppContext,
    count: u64,
) -> (
    Entity<ProjectView>,
    &mut VisualTestContext,
    tempfile::TempDir,
) {
    cx.update(crate::test_init);
    let temp = tempfile::tempdir().unwrap();
    let (root, visual) = cx.add_window_view(|window, cx| {
        let entity = cx.new(|cx| {
            let mut view = super::super::fixture::view(
                temp.path().to_owned(),
                Arc::new(super::super::fixture::Fake::default()),
                window,
                cx,
            );
            view.active = false;
            let chat = view.chat.as_mut().unwrap();
            chat.project_id = Some("fixture-managers".into());
            chat.items
                .extend((0..count).map(|position| (position, message(position))));
            view.identity = Some(ServerIdentity {
                environment_id: "fixture".into(),
                label: "Fixture".into(),
            });
            view.feed.update(cx, |feed, cx| {
                feed.apply(chat.items.values(), Some(&[]), cx)
            });
            view
        });
        Root::new(entity, window, cx)
    });
    visual.simulate_resize(size(px(760.), px(900.)));
    visual.run_until_parked();
    let entity = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<ProjectView>().unwrap()
    });
    (entity, visual, temp)
}
fn counters(view: &Entity<ProjectView>, visual: &VisualTestContext) -> (usize, usize) {
    view.read_with(visual, |view, cx| {
        let feed = view.feed.read(cx);
        (feed.row_calls.get(), feed.render_calls.get())
    })
}

#[gpui::test]
fn actual_wheel_scrolling_keeps_older_messages_when_new_replies_arrive(cx: &mut TestAppContext) {
    let (view, visual, _temp) = fixture(cx, 100);
    let history = visual.debug_bounds("project-history").unwrap();
    visual.simulate_event(gpui::ScrollEvent {
        position: history.center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(1600.))),
        ..Default::default()
    });
    visual.run_until_parked();
    let feed = view.read_with(visual, |view, _| view.feed.clone());
    feed.read_with(visual, |feed, cx| {
        assert!(
            !feed.scroller.read(cx).is_following_tail(),
            "real wheel input must leave the live edge"
        )
    });
    assert!(
        visual.debug_bounds("project-message-99").is_none(),
        "positive control: the wheel really moved away from the newest message"
    );
    view.update(visual, |view, cx| {
        view.feed.update(cx, |feed, cx| {
            feed.apply(std::iter::once(&message(100)), None, cx)
        })
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("project-message-100").is_none(),
        "a new reply must not pull a reader away from older history"
    );
    feed.read_with(visual, |feed, cx| {
        assert_eq!(feed.messages.len(), 101, "offscreen history is retained");
        assert!(!feed.scroller.read(cx).is_following_tail());
    });
    feed.update(visual, |feed, cx| {
        feed.scroller
            .update(cx, |state, cx| state.scroll_to_end(cx))
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("project-message-100").is_some());
}

#[gpui::test]
fn long_thread_scroll_and_streaming_stay_within_the_row_render_budget(cx: &mut TestAppContext) {
    let (view, visual, _temp) = fixture(cx, 5_000);
    let (initial_rows, _) = counters(&view, visual);
    assert!(
        initial_rows > 0,
        "positive control: real message rows were rendered"
    );
    assert!(initial_rows <= 512, "FEED1787: eager initialization exceeded 512 row renders across initial layouts: {initial_rows}");
    view.read_with(visual, |view, cx| view.feed.read(cx).row_calls.set(0));
    visual.simulate_resize(size(px(784.), px(900.)));
    visual.run_until_parked();
    let (rows, _) = counters(&view, visual);
    assert!(
        rows > 0 && rows <= 128,
        "FEED1787: redraw exceeded 128 rendered rows: {rows}"
    );
    assert!(
        visual.debug_bounds("project-message-4999").is_some(),
        "initial tail is visible"
    );
    let feed = view.read_with(visual, |view, _| view.feed.clone());
    feed.update(visual, |feed, cx| {
        assert!(feed.scroller.read(cx).is_following_tail());
        feed.row_calls.set(0);
        feed.scroller.update(cx, |state, cx| {
            assert!(state.scroll_to_item(100, cx));
        });
    });
    visual.run_until_parked();
    let (rows, _) = counters(&view, visual);
    assert!(rows > 0 && rows <= 128, "scroll budget: {rows}");
    feed.read_with(visual, |feed, cx| {
        assert!(!feed.scroller.read(cx).is_following_tail())
    });
    assert!(visual.debug_bounds("project-message-4999").is_none());
    view.update(visual, |view, cx| {
        let item = message(5_000);
        view.chat
            .as_mut()
            .unwrap()
            .items
            .insert(5_000, item.clone());
        view.feed.update(cx, |feed, cx| {
            feed.row_calls.set(0);
            feed.apply(std::iter::once(&item), None, cx);
        });
    });
    visual.run_until_parked();
    feed.read_with(visual, |feed, cx| {
        assert!(
            !feed.scroller.read(cx).is_following_tail(),
            "append preserves reader's scroll choice"
        )
    });
    feed.update(visual, |feed, cx| {
        feed.scroller
            .update(cx, |state, cx| state.scroll_to_end(cx))
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("project-message-5000").is_some());
    view.update(visual, |view, cx| {
        let item = view.chat.as_mut().unwrap().items.get_mut(&5_000).unwrap();
        item.text = Some("A growing streaming reply\n\n".repeat(20));
        view.feed.update(cx, |feed, cx| {
            feed.row_calls.set(0);
            feed.apply(std::iter::once(&*item), None, cx);
        });
    });
    visual.run_until_parked();
    feed.read_with(visual, |feed, cx| {
        assert!(
            feed.scroller.read(cx).is_following_tail(),
            "streaming row growth follows the live edge"
        );
        assert!(
            feed.row_calls.get() > 0 && feed.row_calls.get() <= 128,
            "streaming render budget: {}",
            feed.row_calls.get()
        );
    });
}

#[gpui::test]
fn composer_keystrokes_do_not_render_or_lay_out_history(cx: &mut TestAppContext) {
    // The scrollbar uses wall-clock Instant, independently of the test clock.
    // Disable decorative motion here to isolate input invalidation; the long
    // thread/scroll/stream budget test above exercises the normal motion policy.
    cx.update(|cx| cx.set_reduce_motion(true));
    let (view, visual, _temp) = fixture(cx, 5_000);
    view.update_in(visual, |view, window, cx| {
        view.compose.read(cx).focus_handle(cx).focus(window, cx)
    });
    visual.run_until_parked();
    // Enter keyboard modality before measuring input: GPUI refreshes the whole
    // window once when switching from mouse to keyboard focus styling.
    visual.simulate_keystrokes("left");
    visual.run_until_parked();
    let signals = Rc::new([Cell::new(0), Cell::new(0), Cell::new(0)]);
    let _observer: Entity<()> = visual.update(|_, cx| {
        let feed = view.read(cx).feed.clone();
        let composer = view.read(cx).composer.clone();
        cx.new(|cx| {
            let counts = signals.clone();
            cx.observe(&view, move |_, _, _| counts[0].set(counts[0].get() + 1))
                .detach();
            let counts = signals.clone();
            cx.observe(&feed, move |_, _, _| counts[1].set(counts[1].get() + 1))
                .detach();
            let counts = signals.clone();
            cx.observe(&composer, move |_, _, _| counts[2].set(counts[2].get() + 1))
                .detach();
        })
    });
    let before = counters(&view, visual);
    for text in ["alpha", "beta", "gamma"] {
        visual.simulate_input(text);
        visual.run_until_parked();
    }
    view.read_with(visual, |view, cx| {
        assert_eq!(view.compose.read(cx).value().as_ref(), "alphabetagamma")
    });
    assert_eq!(
        counters(&view, visual),
        before,
        "COMPOSER1787: typing invalidated the history entity"
    );
    assert_eq!(signals[0].get(), 0, "typing must not notify the panel");
    assert_eq!(signals[1].get(), 0, "typing must not notify the feed");
    assert!(signals[2].get() > 0, "positive control: composer changed");
    assert!(visual.debug_bounds("project-send").is_some());
}

#[gpui::test]
fn unchanged_poll_notifies_neither_panel_nor_feed_and_changed_reply_is_a_positive_control(
    cx: &mut TestAppContext,
) {
    cx.update(crate::test_init);
    let temp = tempfile::tempdir().unwrap();
    let gateway = Arc::new(super::super::fixture::Fake::default());
    let (root, visual) = cx.add_window_view(|window, cx| {
        let entity = cx.new(|cx| {
            super::super::fixture::view(temp.path().to_owned(), gateway.clone(), window, cx)
        });
        Root::new(entity, window, cx)
    });
    visual.run_until_parked();
    let view = root.read_with(visual, |root, _| {
        root.view().clone().downcast::<ProjectView>().unwrap()
    });
    let notified = Rc::new(Cell::new(0));
    let counter = notified.clone();
    let _observer: Entity<()> = visual.update(|_, cx| {
        cx.new(|cx| {
            cx.observe(&view, move |_, _, _| counter.set(counter.get() + 1))
                .detach();
        })
    });
    let before = counters(&view, visual);
    let reads = gateway.reads.lock().unwrap().len();
    visual.executor().advance_clock(Duration::from_secs(16));
    visual.run_until_parked();
    assert!(
        gateway.reads.lock().unwrap().len() > reads,
        "positive control: the idle poll actually ran"
    );
    assert_eq!(
        notified.get(),
        0,
        "POLL1787: unchanged poll notified the panel"
    );
    assert_eq!(counters(&view, visual), before);
    *gateway.grown.lock().unwrap() = true;
    visual.executor().advance_clock(Duration::from_secs(16));
    visual.run_until_parked();
    assert!(
        notified.get() > 0,
        "positive control: a changed reply notifies"
    );
    assert!(
        counters(&view, visual).0 > before.0,
        "a changed reply updates the visible feed"
    );
}

#[gpui::test]
fn projected_receipts_hide_retained_duplicates_without_changing_retry_identity(
    cx: &mut TestAppContext,
) {
    let (view, visual, _temp) = fixture(cx, 20);
    let mut queued = MessageRecord {
        created_at_millis: 1,
        message: okilum_t3::OutgoingMessage::queue("mcp:fixture-manager", "queued"),
        receipt: None,
        linked_scope: None,
        after_position: None,
    };
    let retry = queued.clone();
    queued.receipt = Some(okilum_t3::SendReceipt {
        thread_id: "mcp:fixture-manager".into(),
        message_id: "message-19".into(),
        run_id: "run".into(),
        status: "queued".into(),
        delivery: "queued".into(),
    });
    view.update(visual, |view, cx| {
        view.records = vec![queued, retry.clone()];
        view.feed.update(cx, |feed, cx| {
            feed.apply(std::iter::empty(), Some(&view.records), cx)
        });
    });
    visual.run_until_parked();
    view.read_with(visual, |view, cx| {
        let feed = view.feed.read(cx);
        assert_eq!(feed.rows.len(), 21);
        assert_eq!(feed.rows.last(), Some(&Row::Retained(1)));
        assert_eq!(
            feed.records[1].message.client_request_id,
            retry.message.client_request_id
        );
    });
    assert!(visual.debug_bounds("project-retry-1").is_some());
}

#[gpui::test]
fn activity_rows_render_tools_and_keep_reasoning_collapsed(cx: &mut TestAppContext) {
    let (view, visual, _temp) = fixture(cx, 0);
    let mut reasoning = message(1);
    reasoning.kind = "reasoning".into();
    reasoning.text = Some("Reasoning stays collapsed".into());
    let mut tool = message(2);
    tool.kind = "command_execution".into();
    tool.title = Some("Command · completed".into());
    tool.text = Some("cargo test".into());
    view.update(visual, |view, cx| {
        view.feed.update(cx, |feed, cx| {
            feed.apply([&reasoning, &tool].into_iter(), None, cx)
        })
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("project-tool-2").is_some(),
        "ACTIVITY1787: message-only filter hid the command row"
    );
    assert!(
        visual.debug_bounds("project-reasoning-toggle-1").is_some(),
        "ACTIVITY1787: reasoning disclosure is absent"
    );
}

#[gpui::test]
fn tool_disclosure_keeps_latest_detail_without_repainting_hidden_output(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (view, visual, _temp) = fixture(cx, 0);
    let mut tool = message(1);
    tool.kind = "command_execution".into();
    tool.title = Some("Command · running".into());
    tool.text = Some(format!(
        "cargo check\n{}",
        "output **detail**\n".repeat(2_000)
    ));
    let feed = view.read_with(visual, |view, _| view.feed.clone());
    feed.update(visual, |feed, cx| {
        feed.apply(std::iter::once(&tool), None, cx)
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("project-tool-preview-1").is_some());
    assert!(visual.debug_bounds("project-tool-detail-1").is_none());
    let notified = Rc::new(Cell::new(0));
    let _observer: Entity<()> = visual.update(|_, cx| {
        cx.new(|cx| {
            let counter = notified.clone();
            cx.observe(&feed, move |_, _, _| counter.set(counter.get() + 1))
                .detach();
        })
    });
    let before = counters(&view, visual);
    tool.text = Some("cargo check\n**Latest retained result**".into());
    feed.update(visual, |feed, cx| {
        feed.apply(std::iter::once(&tool), None, cx)
    });
    visual.run_until_parked();
    assert_eq!(
        notified.get(),
        0,
        "hidden output must not invalidate the feed"
    );
    assert_eq!(counters(&view, visual), before);
    feed.read_with(visual, |feed, _| {
        assert_eq!(
            feed.messages[&1].text.as_ref(),
            tool.text.as_deref().unwrap()
        );
    });
    let toggle = visual.debug_bounds("project-tool-toggle-1").unwrap();
    visual.simulate_click(toggle.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("project-tool-detail-1").is_some(),
        "positive control: a real click expands the retained detail"
    );
    assert!(visual.debug_bounds("project-tool-preview-1").is_none());
    assert!(notified.get() > 0);
    assert!(counters(&view, visual).0 > before.0);

    // Expanded output and changed status must still refresh visibly.
    let notified_before = notified.get();
    tool.text = Some("cargo check\nFinished".into());
    tool.title = Some("Command · completed".into());
    feed.update(visual, |feed, cx| {
        feed.apply(std::iter::once(&tool), None, cx)
    });
    visual.run_until_parked();
    assert!(notified.get() > notified_before);
    let toggle = visual.debug_bounds("project-tool-toggle-1").unwrap();
    visual.simulate_click(toggle.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("project-tool-detail-1").is_none());
    assert!(visual.debug_bounds("project-tool-preview-1").is_some());
    let before_preview = notified.get();
    tool.text = Some("cargo check --all-targets\nFinished".into());
    feed.update(visual, |feed, cx| {
        feed.apply(std::iter::once(&tool), None, cx)
    });
    visual.run_until_parked();
    assert!(
        notified.get() > before_preview,
        "positive control: a changed collapsed preview refreshes"
    );
}

#[gpui::test]
fn questions_and_failures_stay_visible_and_reasoning_can_expand(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_global(super::super::desktop::TestHandler(true)));
    let (view, visual, _temp) = fixture(cx, 0);
    let mut reasoning = message(1);
    reasoning.kind = "reasoning".into();
    reasoning.text = Some("Retained reasoning".into());
    let mut question = message(2);
    question.kind = "user_input_request".into();
    question.text = Some("Which branch?".into());
    let mut error = message(3);
    error.kind = "error".into();
    error.text = Some("The request failed".into());
    view.update(visual, |view, cx| {
        view.feed.update(cx, |feed, cx| {
            feed.apply([&reasoning, &question, &error].into_iter(), None, cx)
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("project-tool-detail-2").is_some());
    assert!(visual.debug_bounds("project-tool-detail-3").is_some());
    assert!(visual.debug_bounds("project-tool-toggle-2").is_none());
    assert!(visual.debug_bounds("project-tool-toggle-3").is_none());
    assert!(visual.debug_bounds("project-reasoning-detail-1").is_none());
    let toggle = visual.debug_bounds("project-reasoning-toggle-1").unwrap();
    visual.simulate_click(toggle.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("project-reasoning-detail-1").is_some());
    // The visible Open in T3 action still routes to the bound thread.
    let open = visual.debug_bounds("project-open-t3").unwrap();
    visual.simulate_click(open.center(), Modifiers::default());
    let expected = view.read_with(visual, |view, _| {
        view.identity
            .as_ref()
            .unwrap()
            .thread_url(&view.chat.as_ref().unwrap().thread_id)
    });
    assert_eq!(visual.opened_url().as_deref(), Some(expected.as_str()));
}

#[gpui::test]
fn composer_tab_order_reaches_work_and_response_disclosures(cx: &mut TestAppContext) {
    use okilum_t3::projection::TurnRow;
    use serde_json::json;

    fn press(visual: &mut VisualTestContext, key: &str) {
        // simulate_keystrokes sends only KeyDown; a native Button activates
        // on the matching KeyUp, so exercise the complete physical key press.
        let keystroke = gpui::Keystroke::parse_with_os(
            key,
            if cfg!(target_os = "macos") {
                gpui::OperatingSystem::Mac
            } else if cfg!(windows) {
                gpui::OperatingSystem::Windows
            } else {
                gpui::OperatingSystem::Linux
            },
        )
        .unwrap();
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        visual.simulate_event(gpui::KeyUpEvent { keystroke });
        visual.run_until_parked();
        visual.update(|window, cx| {
            for _ in 0..2 {
                window.simulate_next_frame(cx);
                window.refresh();
                window.draw(cx).clear(cx);
            }
        });
    }

    for completed in [false, true] {
        let (view, visual, _temp) = fixture(cx, 0);
        let feed = view.read_with(visual, |view, _| view.feed.clone());
        let mut rows: Vec<_> = (0..3)
            .map(|index| {
                Arc::new(TurnRow {
                    key: RowKey {
                        thread: "keyboard-thread".into(),
                        item: format!("tool-{index}"),
                    },
                    local: true,
                    item: Arc::new(json!({"type":"command_execution", "runId":"run",
                        "status":"completed", "input":format!("printf 'tool-{index}'"),
                        "output":format!("Full tool-{index} output")})),
                })
            })
            .collect();
        if completed {
            rows.push(Arc::new(TurnRow {
                key: RowKey {
                    thread: "keyboard-thread".into(),
                    item: "final".into(),
                },
                local: true,
                item: Arc::new(json!({"type":"assistant_message", "runId":"run",
                    "status":"completed", "streaming":false, "text":"Final answer stays visible"})),
            }));
        }
        feed.update(visual, |feed, cx| {
            feed.set_timeline_runs(
                "keyboard-thread",
                &[
                    json!({"id":"run", "threadId":"keyboard-thread", "ordinal":1,
                    "status":if completed {"completed"} else {"running"},
                    "startedAt":"2026-10-31T12:00:00Z",
                    "completedAt":if completed {json!("2026-10-31T12:00:47Z")} else {json!(null)}}),
                ],
                (!completed).then(|| "run".into()),
                cx,
            );
            feed.apply_native(
                NativeChanges {
                    order: Some(rows.iter().map(|row| row.key.clone()).collect()),
                    rows,
                    ..Default::default()
                },
                &[],
                cx,
            );
        });
        visual.run_until_parked();
        let context = if completed {
            "ManagerResponseDisclosure"
        } else {
            "ManagerWorkDisclosure"
        };
        let selector = if completed {
            "manager-fold-toggle"
        } else {
            "manager-work-toggle"
        };
        assert!(visual.debug_bounds(selector).is_some());
        let input = visual.debug_bounds("project-composer-input").unwrap();
        visual.simulate_click(input.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(
            visual.update(|window, cx| {
                view.read(cx)
                    .compose
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(window)
            }),
            "positive control: the actual composer owns focus"
        );
        let mut reached = false;
        // The disclosure precedes the composer and its adjacent controls,
        // rather than sorting after all the panel's ordinary controls.
        for _ in 0..4 {
            press(visual, "shift-tab");
            reached = visual.update(|window, _| {
                window
                    .context_stack()
                    .iter()
                    .any(|entry| entry.contains(context))
            });
            if reached {
                break;
            }
        }
        assert!(reached, "real ShiftTab from composer reaches {context}");
        let focused = visual.update(|window, cx| window.focused(cx).unwrap());
        press(visual, "enter");
        if completed {
            assert!(visual.debug_bounds("manager-work-toggle").is_some());
            assert!(visual.debug_bounds("project-message-4").is_some());
        } else {
            assert!(visual.debug_bounds("manager-work-details").is_some());
            press(visual, "tab");
            assert_ne!(
                visual.update(|window, cx| window.focused(cx)),
                Some(focused.clone())
            );
            press(visual, "space");
            assert!(
                visual.debug_bounds("project-tool-detail-1").is_some(),
                "Tab reaches the first actual nested tool"
            );
            press(visual, "shift-tab");
            assert_eq!(
                visual.update(|window, cx| window.focused(cx)),
                Some(focused.clone()),
                "ShiftTab returns to the same disclosure button"
            );
        }
        press(visual, "space");
        if completed {
            assert!(visual.debug_bounds("manager-work-toggle").is_none());
            assert!(visual.debug_bounds("project-message-4").is_some());
        } else {
            assert!(visual.debug_bounds("manager-work-details").is_none());
        }
    }
}

#[gpui::test]
fn native_activity_history_remains_virtualized_and_hidden_updates_are_quiet(
    cx: &mut TestAppContext,
) {
    use okilum_t3::projection::TurnRow;
    cx.update(|cx| cx.set_reduce_motion(true));
    let (view, visual, _temp) = fixture(cx, 0);
    let feed = view.read_with(visual, |view, _| view.feed.clone());
    let rows: Vec<_> = (0..5_000).map(|index| Arc::new(TurnRow {
        key: RowKey { thread: "native-fixture".into(), item: format!("tool-{index}") },
        local: true,
        item: Arc::new(serde_json::json!({"type": "command_execution", "status": "completed", "input": "x".repeat(240)})),
    })).collect();
    feed.update(visual, |feed, cx| {
        feed.row_calls.set(0);
        feed.apply_native(
            NativeChanges {
                order: Some(rows.iter().map(|row| row.key.clone()).collect()),
                rows: rows.clone(),
                reset: true,
                ..Default::default()
            },
            &[],
            cx,
        );
    });
    visual.run_until_parked();
    let before = counters(&view, visual);
    assert!(
        before.0 > 0 && before.0 <= 512,
        "positive control: native activity rows rendered within budget: {}",
        before.0
    );
    let toggle = visual
        .debug_bounds("manager-work-toggle")
        .expect("positive control: native history renders a work group");
    assert!(visual.debug_bounds("manager-work-details").is_none());
    feed.read_with(visual, |feed, _| {
        assert_eq!(feed.canonical_rows.len(), 5_000);
        assert_eq!(feed.rows.len(), 1, "one bounded outer work summary");
    });
    let replacement = Arc::new(TurnRow {
        key: rows.last().unwrap().key.clone(),
        local: true,
        item: Arc::new(
            serde_json::json!({"type": "command_execution", "status": "completed", "input": format!("{}latest hidden detail", "x".repeat(121))}),
        ),
    });
    feed.update(visual, |feed, cx| {
        feed.apply_native(
            NativeChanges {
                rows: vec![replacement],
                ..Default::default()
            },
            &[],
            cx,
        )
    });
    visual.run_until_parked();
    assert_eq!(
        counters(&view, visual),
        before,
        "unchanged native preview must not lay out history"
    );
    feed.read_with(visual, |feed, _| {
        assert!(feed.messages[&5000].text.contains("latest hidden detail"))
    });
    visual.simulate_click(toggle.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("manager-work-details").is_some(),
        "positive control: actual disclosure renders the nested work list"
    );
    assert!(visual.debug_bounds("project-tool-toggle-1").is_some());
    assert!(
        visual.debug_bounds("project-tool-toggle-5000").is_none(),
        "the same rendered list leaves distant members virtualized"
    );
    feed.read_with(visual, |feed, _| {
        assert_eq!(feed.rows.len(), 2, "only one outer details row");
    });
}

#[gpui::test]
fn chat_code_copy_preserves_exact_multiline_bytes(cx: &mut TestAppContext) {
    let (view, visual, _temp) = fixture(cx, 0);
    let mut item = message(1);
    item.text = Some("```rust\r\n  let x = 1;\r\n  // CODE_FINAL\r\n```".into());
    view.update(visual, |view, cx| {
        view.feed
            .update(cx, |feed, cx| feed.apply(std::iter::once(&item), None, cx))
    });
    visual.run_until_parked();
    let copy = visual
        .debug_bounds("reader-code-copy-0")
        .expect("chat code has the real Reader Copy action");
    visual.simulate_click(copy.center(), Modifiers::default());
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().as_deref(),
            Some("  let x = 1;\r\n  // CODE_FINAL\r\n")
        )
    });
}

#[gpui::test]
fn disclosure_fetches_full_output_from_the_inherited_source_item(cx: &mut TestAppContext) {
    use okilum_t3::{
        projection::TurnRow,
        stream::{NativeClient, NativeToken},
    };
    use serde_json::{json, Value};
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
        time::{Duration, Instant},
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let env = Environment::new(
        "detail-qa",
        &format!("http://{}", listener.local_addr().unwrap()),
    )
    .unwrap();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = calls.clone();
    let server = thread::spawn(move || {
        let accept = || {
            let start = Instant::now();
            loop {
                if let Ok((socket, _)) = listener.accept() {
                    // BSD/macOS inherits the listener's nonblocking mode.
                    socket.set_nonblocking(false).unwrap();
                    socket
                        .set_read_timeout(Some(Duration::from_secs(4)))
                        .unwrap();
                    return socket;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(8),
                    "positive control: full-detail request never reached the server"
                );
                thread::sleep(Duration::from_millis(5));
            }
        };
        let mut ticket = accept();
        let mut reader = BufReader::new(&mut ticket);
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
        }
        drop(reader);
        let body = r#"{"ticket":"fixture"}"#;
        write!(
            ticket,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        drop(ticket);
        let mut socket = tungstenite::accept(accept()).unwrap();
        let request: Value =
            serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(request["tag"], "orchestration.getTurnItem");
        assert_eq!(
            request["payload"],
            json!({"threadId":"inherited-source", "itemId":"source-command", "revision":"terminal-1"})
        );
        observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let item = json!({"id":"source-command","threadId":"inherited-source","type":"command_execution","status":"completed","input":"cargo test","output":format!("{}\nFULL_OUTPUT_FINAL", "line\n".repeat(200)),"exitCode":0});
        socket.send(tungstenite::Message::Text(json!({"_tag":"Exit","requestId":"1","exit":{"_tag":"Success","value":{"item":item}}}).to_string().into())).unwrap();
    });
    let token = NativeToken::from_secret(&env, &serde_json::to_vec(&json!({"origin":env.origin(),"access_token":"fixture","expires_at":chrono::Utc::now().timestamp() as u64 + 3600,"scope":"orchestration:read"})).unwrap()).unwrap();
    let client = Arc::new(NativeClient::new(env.clone(), token, Duration::from_secs(3)).unwrap());
    let (view, visual, _temp) = fixture(cx, 0);
    let feed = view.read_with(visual, |view, _| view.feed.clone());
    view.update(visual, |view, _| {
        view.environment = Some(env);
        view.native.set_detail_test_client(client);
    });
    let key = RowKey {
        thread: "inherited-source".into(),
        item: "source-command".into(),
    };
    feed.update(visual, |feed, cx| feed.apply_native(NativeChanges {
        order: Some(vec![key.clone()]), reset: true,
        rows: vec![Arc::new(TurnRow { key, local:false, item:Arc::new(json!({"type":"command_execution","status":"completed","input":"cargo test","outputOmitted":true,"updatedAt":"terminal-1"})) })],
        ..Default::default()
    }, &[], cx));
    visual.run_until_parked();
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "collapsed output must not fetch eagerly"
    );
    let toggle = visual.debug_bounds("project-tool-toggle-1").unwrap();
    visual.simulate_click(toggle.center(), Modifiers::default());
    visual.run_until_parked();
    server.join().unwrap();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    feed.read_with(visual, |feed, _| {
        assert_eq!(feed.messages[&1].preview.as_ref(), "cargo test");
        assert!(feed
            .detail_text(1, &feed.messages[&1].text)
            .contains("FULL_OUTPUT_FINAL"));
    });
}

#[test]
fn activity_preview_bounds_a_long_first_line_and_keeps_unicode_and_line_breaks() {
    assert_eq!(
        activity_preview(&"x".repeat(100_000)).as_ref(),
        format!("{}…", "x".repeat(120))
    );
    assert_eq!(
        activity_preview("café 🧠\r\nnot a preview").as_ref(),
        "café 🧠"
    );
    assert_eq!(
        activity_preview(&format!("{}\nnot a preview", "🧠".repeat(120))).as_ref(),
        "🧠".repeat(120)
    );
}

#[gpui::test]
fn prompt_history_uses_native_chronology_and_row_keys_across_id_retirement(
    cx: &mut TestAppContext,
) {
    use super::super::composer::history::{self, Direction, Position};
    use okilum_t3::projection::TurnRow;
    let (view, visual, _temp) = fixture(cx, 0);
    let feed = view.read_with(visual, |view, _| view.feed.clone());
    let key = |id: &str| RowKey {
        thread: "mcp:history".into(),
        item: id.into(),
    };
    let row = |id: &str, text: &str| {
        Arc::new(TurnRow {
            key: key(id),
            local: true,
            item: Arc::new(
                serde_json::json!({"id":id,"type":"user_message","text":text,"status":"completed"}),
            ),
        })
    };
    feed.update(visual, |feed, cx| {
        feed.apply_native(
            NativeChanges {
                // Allocation positions intentionally disagree with chronology.
                rows: vec![
                    row("newest", "same"),
                    row("oldest", "older"),
                    row("optimistic", "same"),
                ],
                order: Some(vec![key("oldest"), key("optimistic"), key("newest")]),
                ..Default::default()
            },
            &[],
            cx,
        );
    });
    let before = feed.read_with(visual, |feed, _| feed.prompt_history());
    assert_eq!(
        before
            .iter()
            .map(|entry| entry.prompt.as_str())
            .collect::<Vec<_>>(),
        ["older", "same"]
    );
    assert_eq!(
        before[1].id,
        key("newest").element_id(),
        "missing messageId must not become an allocation-slot identity"
    );
    feed.update(visual, |feed, cx| {
        feed.apply_native(
            NativeChanges {
                rows: vec![row("acknowledged", "same")],
                removed: vec![key("newest")],
                order: Some(vec![key("oldest"), key("optimistic"), key("acknowledged")]),
                ..Default::default()
            },
            &[],
            cx,
        );
    });
    let after = feed.read_with(visual, |feed, _| feed.prompt_history());
    assert_eq!(after[1].id, key("acknowledged").element_id());
    let step = history::step(
        Direction::Backward,
        &after,
        Some(&Position {
            entry_id: before[1].id.clone(),
            recalled: "same".into(),
        }),
        "same",
    )
    .unwrap();
    assert_eq!(
        step.prompt, "older",
        "retired ID resolves through newest identical prompt"
    );
}

#[gpui::test]
fn manager_ttfm_row_construction_does_not_count_as_visible_paint(cx: &mut TestAppContext) {
    let (view, visual, _temp) = fixture(cx, 1);
    let feed = view.read_with(visual, |view, _| view.feed.clone());
    let ttfm = feed.update(visual, |feed, cx| {
        let ttfm = super::super::ttfm::Ttfm::open(std::time::Instant::now(), true, cx);
        feed.ttfm = Some(ttfm.clone());
        feed.row_calls.set(0);
        ttfm
    });
    // MessageScroller also builds rows solely to measure their height. Build
    // one inside a draw, as the scroller does: outside a draw GPUI allocates
    // the element in a thread-local arena that never drops it, so its TextView
    // would keep the message state alive past the app (#3039).
    // The draw refreshes the window afterwards, which renders the feed again,
    // so measure right after the row is built.
    let built = Rc::new(Cell::new(None));
    visual.draw(point(px(0.), px(0.)), size(px(760.), px(900.)), {
        let (feed, ttfm, built) = (feed.clone(), ttfm.clone(), built.clone());
        move |_, cx| {
            feed.update(cx, |feed, cx| {
                drop(feed.row(0, cx));
                built.set(Some((feed.row_calls.get(), ttfm.needs_paint())));
            });
            div()
        }
    });
    let (rows, needs_paint) = built.get().expect("the draw built the row");
    assert_eq!(rows, 1, "positive control: a real row was built");
    assert!(needs_paint, "row construction must not complete TTFM");
    feed.update(visual, |_, cx| cx.notify());
    visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    visual.run_until_parked();
    assert!(
        !ttfm.needs_paint(),
        "positive control: a visible row actually painted"
    );
}

#[gpui::test]
fn issue2521_edit_menu_copy_uses_focused_feed_selection(cx: &mut TestAppContext) {
    let (view, visual, _temp) = fixture(cx, 0);
    let mut item = message(1);
    item.text = Some("Selected feed text 🧠".into());
    view.update(visual, |view, cx| {
        view.feed
            .update(cx, |feed, cx| feed.apply(std::iter::once(&item), None, cx));
    });
    visual.run_until_parked();
    let surface = visual.debug_bounds("project-message-surface-1").unwrap();
    let header = visual.debug_bounds("project-message-header-1").unwrap();
    visual.simulate_click(
        point(surface.left() + px(30.), header.bottom() + px(12.)),
        Modifiers::default(),
    );
    visual.run_until_parked();
    super::super::composer::input_tests::menu(visual, "Select All");
    visual
        .update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("sentinel".into())));
    super::super::composer::input_tests::menu(visual, "Copy");
    visual.update(|_, cx| {
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().as_deref(),
            Some("Selected feed text 🧠")
        )
    });
}
