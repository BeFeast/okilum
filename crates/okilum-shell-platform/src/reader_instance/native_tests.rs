//! The fake callbacks run on the same UI thread as the native installers.
use super::native_restart::{sparkle, velopack};
use super::*;

fn refused(state: &Path) {
    let mut request = intent().request(state).unwrap();
    assert!(matches!(
        forward(state, &mut request, Instant::now() + Duration::from_secs(2)),
        Answer::NotTaken(_)
    ));
}

#[gpui::test]
fn native_large_queue(cx: &mut TestAppContext) {
    if !crate::full_disk::in_child(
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
    if !crate::full_disk::in_child(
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
    if !crate::full_disk::in_child(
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
    native_restart::cancel_sparkle();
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
    if !crate::full_disk::in_child(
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
    if !crate::full_disk::in_child(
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
    if !crate::full_disk::in_child(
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
            let got = extract_reopen(&args);
            assert_eq!(got.len(), 2);
            assert_eq!(got[0].path.as_ref(), Some(&path));
            assert_eq!(got[1].link.as_deref(), Some(SHELL_CHARS));
            Ok(())
        })
        .unwrap();
    });
    owner.queue.restart();
    assert!(native_restart::take(state).unwrap().is_empty());
}
