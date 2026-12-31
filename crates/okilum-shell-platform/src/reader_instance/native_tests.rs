//! The fake callbacks run on the same UI thread as the native installers.
use super::native_restart::{sparkle, velopack};
use super::*;
use ::core::prelude::v1::test;

fn refused(state: &Path) {
    let mut request = intent().request(state).unwrap();
    assert!(matches!(
        forward(state, &mut request, Instant::now() + Duration::from_secs(2)),
        Answer::NotTaken(_)
    ));
}

#[gpui::test]
fn native_large_queue(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::native_tests::native_large_queue",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let owner = start_owner(state, cx);
    let mut expected = Vec::new();
    let mut passed = Vec::new();
    cx.update(|cx| {
        for i in 0..140 {
            let mut open = intent();
            open.vault = None;
            let path = state.join(format!("Папка с пробелами/מסמך {i}.md"));
            expected.push(path.clone());
            open.open_path = Some(path);
            send_intent(state, open);
        }
        velopack(
            cx,
            state,
            vec![
                "--restore-quick-window".into(),
                state.into(),
                "ש Пример.md".into(),
            ],
            |args| {
                refused(state);
                passed = args;
                Ok(())
            },
        )
        .unwrap();
    });
    assert_eq!(passed.len(), 3, "no partial --reopen or new option");
    assert_eq!(passed[2], "ש Пример.md");
    owner.queue.restart();
    let got = receive_in_new_version(state, vec![]);
    assert_eq!(
        got.into_iter().map(|r| r.path.unwrap()).collect::<Vec<_>>(),
        expected
    );
    assert!(receive_in_new_version(state, vec![]).is_empty());
}

#[gpui::test]
fn native_failed_arm(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::native_tests::native_failed_arm",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let owner = start_owner(state, cx);
    for windows in [true, false] {
        let mut called = false;
        cx.update(|cx| {
            send_link(state, A);
            send_link(state, B);
            let mut reject = || {
                called = true;
                refused(state);
                anyhow::bail!("not ready")
            };
            let result = if windows {
                velopack(cx, state, vec!["x".repeat(28_000).into()], |_| reject())
            } else {
                sparkle(cx, state, &mut reject)
            };
            assert!(result.is_err());
        });
        assert!(called);
        send_link(state, C);
        cx.run_until_parked();
        assert_eq!(
            owner
                .opened
                .take()
                .into_iter()
                .map(|r| r.link.unwrap())
                .collect::<Vec<_>>(),
            [A, B, C]
        );
        assert!(native_restart::take(state).unwrap().is_empty());
    }
}

#[gpui::test]
fn native_sparkle_refused_after_arm(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::native_tests::native_sparkle_refused_after_arm",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let owner = start_owner(state, cx);
    cx.update(|cx| {
        send_link(state, A);
        okilum_shell_kit::reader_open_windows::persist_restart_windows(state, &[]).unwrap();
        sparkle(cx, state, || Ok(())).unwrap();
    });
    // Model AppKit before termination: the ordinary stay-closed mark alone
    // does not yet stop its listener. The handoff must own the room too.
    update_failed();
    refused(state);
    cx.run_until_parked();
    assert!(owner.opened.borrow().is_empty());
    native_restart::sparkle_report(10, "", false);
    native_restart::sparkle_report(2, "", true);
    refused(state);
    native_restart::sparkle_report(16, "", false);
    send_link(state, B);
    cx.run_until_parked();
    assert_eq!(
        owner
            .opened
            .take()
            .into_iter()
            .map(|r| r.link.unwrap())
            .collect::<Vec<_>>(),
        [A, B]
    );
    assert!(!state.join("update-restart-windows.json").exists());
    assert!(native_restart::take(state).unwrap().is_empty());
}

#[gpui::test]
fn native_in_flight(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::native_tests::native_in_flight",
    ) {
        return;
    }
    quit_cancelled();
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    cx.executor().allow_parking();
    let Instance::Primary(lock, rx) = connect_reserved(state.into(), intent(), None).unwrap()
    else {
        panic!("owner")
    };
    let queue = Queue::new(lock, rx);
    let held = Rc::new(RefCell::new(Vec::new()));
    let log = held.clone();
    cx.update(|cx| {
        queue.clone().serve(cx, move |r, cx| {
            log.borrow_mut()
                .push((r.link.unwrap(), take_in_flight(cx).unwrap()));
        })
    });
    send_link(state, A);
    cx.run_until_parked();
    assert_eq!(held.borrow()[0].0, A);
    cx.update(|cx| {
        send_link(state, B);
        assert!(sparkle(cx, state, || anyhow::bail!("cancel")).is_err());
    });
    cx.run_until_parked();
    assert_eq!(held.borrow().len(), 2, "only B should be requeued");
    assert_eq!(held.borrow()[1].0, B);
    held.borrow_mut().remove(0);
    cx.update(|cx| {
        send_link(state, C);
        sparkle(cx, state, || Ok(())).unwrap();
    });
    queue.restart();
    let got = receive_in_new_version(state, vec![]);
    assert_eq!(
        got.into_iter().map(|r| r.link.unwrap()).collect::<Vec<_>>(),
        [B, C]
    );
}

#[gpui::test]
fn native_write_failure(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::native_tests::native_write_failure",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let owner = start_owner(state, cx);
    let blocked = state.join("unavailable");
    std::fs::write(&blocked, b"file").unwrap();
    cx.update(|cx| {
        send_link(state, A);
        assert!(sparkle(cx, &blocked, || panic!("armed without state")).is_err());
        assert!(
            velopack(cx, &blocked, vec!["x".repeat(15_000).into()], |_| panic!(
                "unsafe command line"
            ))
            .is_err()
        );
    });
    send_link(state, B);
    cx.run_until_parked();
    assert_eq!(
        owner
            .opened
            .take()
            .into_iter()
            .map(|r| r.link.unwrap())
            .collect::<Vec<_>>(),
        [A, B]
    );
}

#[gpui::test]
fn native_small_batch(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::native_tests::native_small_batch",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let owner = start_owner(state, cx);
    okilum_shell_kit::reader_history::disable_recording();
    let path = state.join("Папка с пробелами/מסמך.md");
    cx.update(|cx| {
        let mut open = intent();
        open.vault = None;
        open.open_path = Some(path.clone());
        send_intent(state, open);
        send_link(state, SHELL_CHARS);
        velopack(cx, state, vec![], |args| {
            assert_eq!(args[0], "--no-history");
            assert!(extract_reopen(&args).is_empty(), "only one transport");
            Ok(())
        })
        .unwrap();
    });
    owner.queue.restart();
    let got = receive_in_new_version(state, vec![]);
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].path.as_ref(), Some(&path));
    assert_eq!(got[1].link.as_deref(), Some(SHELL_CHARS));
    assert!(native_restart::take(state).unwrap().is_empty());
}

#[gpui::test]
fn native_empty_and_invalid(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::native_tests::native_empty_and_invalid",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let owner = start_owner(state, cx);
    cx.update(|cx| {
        // Empty queues need neither a writable directory nor an option.
        sparkle(cx, &state.join("absent"), || Ok(())).unwrap();
        native_restart::sparkle_report(7, "", false);
        assert!(!closing_for_update());
        let result = velopack(cx, state, vec![], |args| {
            assert!(args.is_empty());
            anyhow::bail!("refused")
        });
        assert!(result.is_err());
        let mut invalid = intent();
        invalid.note = Some(state.to_string_lossy().into_owned());
        send_intent(state, invalid);
        assert!(sparkle(cx, state, || panic!("cannot relaunch invalid input")).is_err());
    });
    cx.run_until_parked();
    assert_eq!(owner.opened.borrow().len(), 1);
}

#[gpui::test]
fn native_damaged_file_does_not_block_the_next_restart(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::native_tests::native_damaged_file_does_not_block_the_next_restart",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    std::fs::write(state.join("update-restart-requests.json"), "{").unwrap();
    // The start that finds it opens nothing and goes on.
    let owner = start_owner(state, cx);
    cx.update(|cx| {
        send_link(state, A);
        sparkle(cx, state, || Ok(())).unwrap();
    });
    owner.queue.restart();
    let got = receive_in_new_version(state, vec![]);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].link.as_deref(), Some(A));
}

#[gpui::test]
fn native_cancel_inside_callback(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::native_tests::native_cancel_inside_callback",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let owner = start_owner(state, cx);
    cx.update(|cx| {
        send_link(state, A);
        sparkle(cx, state, || {
            native_restart::sparkle_report(2, "", false);
            Ok(())
        })
        .unwrap();
    });
    cx.run_until_parked();
    assert_eq!(owner.opened.borrow().len(), 1);
    assert!(native_restart::take(state).unwrap().is_empty());
}

#[test]
fn native_restore_history_and_target() {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::native_tests::native_restore_history_and_target",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let file = state.join("update-restart-requests.json");
    std::fs::write(&file, b"invalid").unwrap();
    assert!(native_restart::take(state).is_err());
    assert!(!file.exists());
    let saved =
        serde_json::json!({"no_history": true, "requests": [intent().request(state).unwrap()]});
    std::fs::write(&file, saved.to_string()).unwrap();
    let Instance::Primary(lock, rx) = connect_reserved(state.into(), intent(), None).unwrap()
    else {
        panic!("primary")
    };
    assert!(lock.saved_target);
    assert!(okilum_shell_kit::reader_history::recording_disabled());
    assert_eq!(rx.len(), 1);
    assert!(!file.exists());
}

#[gpui::test]
fn native_unreadable_slot_does_not_block_the_next_update(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::native_tests::native_unreadable_slot_does_not_block_the_next_update",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let obstacle = state.join("update-restart-requests.json");
    std::fs::create_dir(&obstacle).unwrap();
    std::fs::write(obstacle.join("keep"), "unrelated").unwrap();
    let owner = start_owner(state, cx);
    cx.update(|cx| {
        send_link(state, A);
        sparkle(cx, state, || Ok(())).expect("stale entry still blocks all updates with links");
    });
    owner.queue.restart();
    let got = receive_in_new_version(state, vec![]);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].link.as_deref(), Some(A));
    assert!(std::fs::read_dir(state)
        .unwrap()
        .flatten()
        .any(|e| std::fs::read(e.path().join("keep")).is_ok_and(|bytes| bytes == b"unrelated")));
}

#[gpui::test]
fn native_pre_arm_failure_discards_the_windows_attempt(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::native_tests::native_pre_arm_failure_discards_the_windows_attempt",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let owner = start_owner(state, cx);
    cx.update(|cx| {
        send_link(state, A);
        let record =
            crate::windows_update_restart::prepare(state, "1", "2", "example", "a").unwrap();
        let mut args = record.arguments().to_vec();
        args.push("x".repeat(LIMIT).into());
        let blocked = state.join("update-restart-requests.json");
        std::fs::create_dir(&blocked).unwrap();
        let result = velopack(cx, state, args, move |_| {
            record.finish(Ok::<_, anyhow::Error>(()))?;
            panic!("armed without saving the link")
        });
        assert!(result.is_err());
    });
    cx.run_until_parked();
    assert_eq!(owner.opened.borrow()[0].link.as_deref(), Some(A));
    assert!(
        !std::fs::read_dir(state).unwrap().flatten().any(|e| e
            .file_name()
            .to_string_lossy()
            .starts_with("windows-update-restart")),
        "unpublished restart attempt leaked"
    );
}

#[gpui::test]
fn native_velopack_missing_relaunch_preserves_the_link(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::native_tests::native_velopack_missing_relaunch_preserves_the_link",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let owner = start_owner(state, cx);
    cx.update(|cx| {
        send_link(state, A);
        let record =
            crate::windows_update_restart::prepare(state, "1", "2", "example", "a").unwrap();
        velopack(cx, state, record.arguments().to_vec(), |args| {
            assert_eq!(&args[..2], &record.arguments());
            record.finish(Ok(()))
        })
        .unwrap();
    });
    owner.queue.restart();
    assert!(owner.opened.borrow().is_empty());
    // Update.exe started but elevation was denied. No relaunch arguments
    // reach the next owner, as in the manual reconciliation path (#3320).
    let got = receive_in_new_version(state, vec![]);
    assert_eq!(got.len(), 1, "accepted link died with Update.exe");
    assert_eq!(got[0].link.as_deref(), Some(A));
    assert!(receive_in_new_version(state, vec![]).is_empty());
}

#[gpui::test]
fn native_sparkle_retry_freshness_refused(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::native_tests::native_sparkle_retry_freshness_refused",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let owner = start_owner(state, cx);
    cx.update(|cx| {
        send_link(state, A);
        sparkle(cx, state, || Ok(())).unwrap();
    });
    // Sparkle offered its retry continuation. Quit has not begun yet.
    native_restart::sparkle_report(10, "", false);
    refused(state);
    // The user retries but verification times out. bridge.m sends kind
    // 10 with a reason, before another editor guard can run.
    native_restart::sparkle_report(10, "Update verification is taking too long.", false);
    assert!(
        !closing_for_update(),
        "failed retry left the listener frozen"
    );
    send_link(state, B);
    cx.run_until_parked();
    assert_eq!(
        owner
            .opened
            .take()
            .into_iter()
            .map(|r| r.link.unwrap())
            .collect::<Vec<_>>(),
        [A, B]
    );
    assert!(native_restart::take(state).unwrap().is_empty());
}
