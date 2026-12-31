//! Requests arriving during an update restart: Linux AppImage (#4363), and
//! Velopack and Sparkle (#4255).
//! Ordered with channels/barriers rather than sleeps.
use super::quit::LIMIT;
use super::tests::intent;
use super::*;
use ::core::prelude::v1::test;
use gpui::{App, TestAppContext};
use std::cell::RefCell;
use std::ffi::OsString;
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Instant;

const A: &str = "okilum://open?note=a";
const B: &str = "okilum://open?note=b";
const C: &str = "okilum://open?note=c";
const SHELL_CHARS: &str = "okilum://open?note=a'b\"c$(id);`uname`";

struct Owner {
    queue: Rc<Queue>,
    opened: Rc<RefCell<Vec<Request>>>,
}

fn start_owner(state: &Path, cx: &mut TestAppContext) -> Owner {
    quit_cancelled();
    cx.executor().allow_parking();
    let Ok(Instance::Primary(lock, requests)) = connect_reserved(state.into(), intent(), None)
    else {
        panic!("primary expected");
    };
    let queue = Queue::restarting(lock, requests, false, |_| Ok(()));
    let opened = Rc::<RefCell<Vec<Request>>>::default();
    let log = opened.clone();
    cx.update(|cx| {
        queue
            .clone()
            .serve(cx, move |request, _| log.borrow_mut().push(request))
    });
    cx.run_until_parked();
    Owner { queue, opened }
}

fn send_intent(state: &Path, intent: LaunchIntent) {
    let started = Instant::now();
    assert!(matches!(
        connect_reserved(state.into(), intent, None).unwrap(),
        Instance::Forwarded
    ));
    assert!(started.elapsed() < Duration::from_secs(2), "added wait");
}

fn send_link(state: &Path, link: &str) {
    let mut req = intent();
    req.vault = None;
    req.link = Some(link.into());
    send_intent(state, req);
}

fn extract_reopen(args: &[OsString]) -> Vec<Request> {
    let Some(pos) = args.iter().position(|a| a == "--reopen") else {
        return Vec::new();
    };
    parse_reopen(&args[pos + 1]).unwrap()
}

fn receive_in_new_version(state: &Path, reopen: Vec<Request>) -> Vec<Request> {
    let Ok(Instance::Primary(_lock, requests)) =
        connect_reopening(state.into(), intent(), None, reopen)
    else {
        panic!("the old process still owns the lock");
    };
    std::iter::from_fn(|| requests.try_recv().ok()).collect()
}

#[gpui::test]
fn t1_request_before_preparation_opens_in_running_app_without_reopen(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::t1_request_before_preparation_opens_in_running_app_without_reopen",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = start_owner(&state, cx);
    send_link(&state, A);
    cx.run_until_parked();
    assert_eq!(owner.opened.borrow().len(), 1);
    assert_eq!(owner.opened.borrow()[0].link.as_deref(), Some(A));

    let armed = Rc::new(RefCell::new(Vec::<OsString>::new()));
    let armed_copy = armed.clone();
    cx.update(|cx| {
        run_update_restart(
            cx,
            |_| {
                Ok(vec![
                    "--restore-vault-window".into(),
                    "/v".into(),
                    "".into(),
                ])
            },
            |args| {
                *armed_copy.borrow_mut() = args.to_vec();
                Ok(())
            },
        )
        .unwrap();
        cx.quit();
    });
    cx.quit();
    owner.queue.restart();
    assert!(extract_reopen(&armed.borrow()).is_empty(), "opened twice");
    assert_eq!(owner.opened.borrow().len(), 1);
}

#[gpui::test]
fn t2_request_queued_before_preparation_reopens_in_new_version_once(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::t2_request_queued_before_preparation_reopens_in_new_version_once",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = start_owner(&state, cx);
    send_link(&state, A);
    let armed = Rc::new(RefCell::new(Vec::<OsString>::new()));
    let armed_copy = armed.clone();
    cx.update(|cx| {
        run_update_restart(
            cx,
            |_| {
                Ok(vec![
                    "--restore-vault-window".into(),
                    "/v".into(),
                    "".into(),
                ])
            },
            |args| {
                *armed_copy.borrow_mut() = args.to_vec();
                Ok(())
            },
        )
        .unwrap();
        cx.quit();
    });
    cx.quit();
    owner.queue.restart();
    assert!(owner.opened.borrow().is_empty(), "opened by old version");
    let reopened = extract_reopen(&armed.borrow());
    let got = receive_in_new_version(&state, reopened);
    assert_eq!(got.len(), 1, "request lost before preparation");
    assert_eq!(got[0].link.as_deref(), Some(A));
}

#[gpui::test]
fn t3_request_during_preparation_reopens_in_new_version_once(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::t3_request_during_preparation_reopens_in_new_version_once",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    // Absolute on every system: Windows adds a drive to `/vault-a`.
    let (vault_a, vault_b) = (state.join("vault-a"), state.join("vault-b"));
    let sent = (vault_a.clone(), vault_b.clone());
    let owner = start_owner(&state, cx);
    let (enter_tx, enter_rx) = mpsc::sync_channel(0);
    let (done_tx, done_rx) = mpsc::sync_channel(0);
    let sender_state = state.clone();
    let sender = std::thread::spawn(move || {
        enter_rx.recv().unwrap();
        // Exercise every request kind: link, note, vault, new_draft, refusal.
        send_link(&sender_state, A);
        let mut note = intent();
        note.vault = Some(sent.0);
        note.note = Some("sub/note.md".into());
        send_intent(&sender_state, note);
        let mut vault = intent();
        vault.vault = Some(sent.1);
        send_intent(&sender_state, vault);
        let mut draft = intent();
        draft.vault = None;
        draft.new_draft = true;
        send_intent(&sender_state, draft);
        let mut refused = intent();
        refused.vault = None;
        refused.update_refused = Some("disk-full".into());
        send_intent(&sender_state, refused);
        let _ = done_tx.send(());
    });
    let armed = Rc::new(RefCell::new(Vec::<OsString>::new()));
    let armed_copy = armed.clone();
    cx.update(|cx| {
        run_update_restart(
            cx,
            |_| {
                enter_tx.send(()).unwrap();
                done_rx.recv().unwrap();
                Ok(vec![
                    "--restore-vault-window".into(),
                    "/v".into(),
                    "".into(),
                ])
            },
            |args| {
                *armed_copy.borrow_mut() = args.to_vec();
                Ok(())
            },
        )
        .unwrap();
        cx.quit();
    });
    sender.join().unwrap();
    cx.quit();
    owner.queue.restart();
    assert!(owner.opened.borrow().is_empty(), "opened by old version");
    let got = receive_in_new_version(&state, extract_reopen(&armed.borrow()));
    assert_eq!(got.len(), 5, "all five request kinds must reopen");
    assert_eq!(got[0].link.as_deref(), Some(A));
    assert_eq!(got[1].vault.as_deref(), Some(vault_a.as_path()));
    assert_eq!(got[1].note.as_deref(), Some("sub/note.md"));
    assert_eq!(got[2].vault.as_deref(), Some(vault_b.as_path()));
    assert!(got[3].new_draft.is_some());
    assert_eq!(got[4].update_refused.as_deref(), Some("disk-full"));
}

#[gpui::test]
fn t3_plain_start_during_preparation_reopens_in_new_version_once(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::t3_plain_start_during_preparation_reopens_in_new_version_once",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = start_owner(&state, cx);
    let (enter_tx, enter_rx) = mpsc::sync_channel(0);
    let (done_tx, done_rx) = mpsc::sync_channel(0);
    let sender_state = state.clone();
    let sender = std::thread::spawn(move || {
        enter_rx.recv().unwrap();
        let mut plain = intent();
        plain.vault = None;
        send_intent(&sender_state, plain);
        let _ = done_tx.send(());
    });
    let armed = Rc::new(RefCell::new(Vec::<OsString>::new()));
    let armed_copy = armed.clone();
    cx.update(|cx| {
        run_update_restart(
            cx,
            |_| {
                enter_tx.send(()).unwrap();
                done_rx.recv().unwrap();
                Ok(Vec::new())
            },
            |args| {
                *armed_copy.borrow_mut() = args.to_vec();
                Ok(())
            },
        )
        .unwrap();
        cx.quit();
    });
    sender.join().unwrap();
    cx.quit();
    owner.queue.restart();
    assert!(owner.opened.borrow().is_empty());
    let got = receive_in_new_version(&state, extract_reopen(&armed.borrow()));
    assert_eq!(got.len(), 1);
    assert!(!got[0].has_target());
}

#[gpui::test]
fn t4_request_during_arm_is_not_answered_and_does_not_take_over(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::t4_request_during_arm_is_not_answered_and_does_not_take_over",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = start_owner(&state, cx);
    let (enter_tx, enter_rx) = mpsc::sync_channel(0);
    let sender_state = state.clone();
    let sender = std::thread::spawn(move || {
        enter_rx.recv().unwrap();
        let mut req = intent();
        req.vault = None;
        req.link = Some(A.into());
        connect_reserved(sender_state, req, None)
    });
    let armed = Rc::new(RefCell::new(Vec::<OsString>::new()));
    let armed_copy = armed.clone();
    cx.update(|cx| {
        run_update_restart(
            cx,
            |_| Ok(Vec::new()),
            |args| {
                *armed_copy.borrow_mut() = args.to_vec();
                enter_tx.send(()).unwrap();
                // Let the sender attempt a connection while arm is in flight.
                std::thread::sleep(Duration::from_millis(80));
                Ok(())
            },
        )
        .unwrap();
        cx.quit();
    });
    cx.quit();
    owner.queue.restart();
    let result = sender.join().unwrap();
    let Err(error) = result else {
        panic!("request during arm must not be answered OK or take over");
    };
    assert_eq!(error.downcast_ref(), Some(&NotHandedOver::Closing));
    assert!(owner.opened.borrow().is_empty());
    assert!(extract_reopen(&armed.borrow()).is_empty());
}

#[gpui::test]
fn t5_to_t7_request_after_arm_and_after_unlock_gets_closing_and_leaves_lock_free(
    cx: &mut TestAppContext,
) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::t5_to_t7_request_after_arm_and_after_unlock_gets_closing_and_leaves_lock_free",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = start_owner(&state, cx);
    let (enter_tx, enter_rx) = mpsc::sync_channel(0);
    let (done_tx, done_rx) = mpsc::sync_channel(0);
    let sender_state = state.clone();
    let during_quit = std::thread::spawn(move || {
        enter_rx.recv().unwrap();
        let mut req = intent();
        req.vault = None;
        req.link = Some(A.into());
        let res = connect_reserved(sender_state, req, None);
        let _ = done_tx.send(());
        res
    });
    cx.update(|cx: &mut App| {
        cx.on_app_quit(move |_| {
            enter_tx.send(()).unwrap();
            done_rx.recv().unwrap();
            async {}
        })
        .detach();
        run_update_restart(cx, |_| Ok(Vec::new()), |_| Ok(())).unwrap();
        cx.quit();
    });
    cx.quit();
    owner.queue.restart();
    let Err(error) = during_quit.join().unwrap() else {
        panic!("request during quit after arm must fail with Closing");
    };
    assert_eq!(error.downcast_ref(), Some(&NotHandedOver::Closing));
    assert!(
        !state.join(DESCRIPTOR).exists(),
        "endpoint must be withdrawn"
    );
    // T7: even after the old process releases the lock, an ordinary start must
    // see the withdrawn endpoint and leave the lock free for the new version.
    let lock = open_lock(&state).unwrap();
    assert!(
        lock.try_lock().is_ok(),
        "lock must be free for the new version"
    );
    lock.unlock().unwrap();
    assert!(owner.opened.borrow().is_empty());
}

#[gpui::test]
fn failed_prepare_keeps_app_open_and_opens_taken_requests_in_order(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::failed_prepare_keeps_app_open_and_opens_taken_requests_in_order",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = start_owner(&state, cx);
    send_link(&state, A);
    let (enter_tx, enter_rx) = mpsc::sync_channel(0);
    let (done_tx, done_rx) = mpsc::sync_channel(0);
    let sender_state = state.clone();
    let sender = std::thread::spawn(move || {
        enter_rx.recv().unwrap();
        send_link(&sender_state, B);
        let _ = done_tx.send(());
    });
    cx.update(|cx| {
        let err = run_update_restart(
            cx,
            |_| {
                enter_tx.send(()).unwrap();
                done_rx.recv().unwrap();
                anyhow::bail!("unsaved edit")
            },
            |_| -> anyhow::Result<()> { panic!("arm must not run after failed prepare") },
        );
        assert!(err.is_err());
    });
    sender.join().unwrap();
    assert!(!closing_for_update());
    cx.run_until_parked();
    send_link(&state, C);
    cx.run_until_parked();
    let links: Vec<_> = owner
        .opened
        .borrow()
        .iter()
        .map(|r| r.link.as_deref().map(str::to_owned))
        .collect();
    assert_eq!(links, vec![Some(A.into()), Some(B.into()), Some(C.into())]);
    owner.queue.restart();
}

#[gpui::test]
fn failed_arm_requeues_taken_requests_in_order_and_reopens_listener(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::failed_arm_requeues_taken_requests_in_order_and_reopens_listener",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = start_owner(&state, cx);
    send_link(&state, A);
    let (enter_tx, enter_rx) = mpsc::sync_channel(0);
    let (done_tx, done_rx) = mpsc::sync_channel(0);
    let sender_state = state.clone();
    let sender = std::thread::spawn(move || {
        enter_rx.recv().unwrap();
        send_link(&sender_state, B);
        let _ = done_tx.send(());
    });
    cx.update(|cx| {
        let err = run_update_restart(
            cx,
            |_| {
                enter_tx.send(()).unwrap();
                done_rx.recv().unwrap();
                Ok(Vec::new())
            },
            |args| -> anyhow::Result<()> {
                assert_eq!(extract_reopen(args).len(), 2);
                assert!(closing_for_update());
                anyhow::bail!("disk full while arming helper")
            },
        );
        assert!(err.is_err());
    });
    sender.join().unwrap();
    assert!(!closing_for_update(), "failed arm must clear stay_closed");
    cx.run_until_parked();
    send_link(&state, C);
    cx.run_until_parked();
    let links: Vec<_> = owner
        .opened
        .borrow()
        .iter()
        .map(|r| r.link.as_deref().map(str::to_owned))
        .collect();
    assert_eq!(links, vec![Some(A.into()), Some(B.into()), Some(C.into())]);
    owner.queue.restart();
}

#[gpui::test]
fn two_requests_across_preparation_reopen_in_order_once(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::two_requests_across_preparation_reopen_in_order_once",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = start_owner(&state, cx);
    send_link(&state, A);
    let (enter_tx, enter_rx) = mpsc::sync_channel(0);
    let (done_tx, done_rx) = mpsc::sync_channel(0);
    let sender_state = state.clone();
    let sender = std::thread::spawn(move || {
        enter_rx.recv().unwrap();
        send_link(&sender_state, B);
        let _ = done_tx.send(());
    });
    let armed = Rc::new(RefCell::new(Vec::<OsString>::new()));
    let armed_copy = armed.clone();
    cx.update(|cx| {
        run_update_restart(
            cx,
            |_| {
                enter_tx.send(()).unwrap();
                done_rx.recv().unwrap();
                Ok(Vec::new())
            },
            |args| {
                *armed_copy.borrow_mut() = args.to_vec();
                Ok(())
            },
        )
        .unwrap();
        cx.quit();
    });
    sender.join().unwrap();
    cx.quit();
    owner.queue.restart();
    assert!(owner.opened.borrow().is_empty());
    let got = receive_in_new_version(&state, extract_reopen(&armed.borrow()));
    let links: Vec<_> = got.iter().map(|r| r.link.as_deref()).collect();
    assert_eq!(links, vec![Some(A), Some(B)]);
}

#[gpui::test]
fn request_together_with_refusal_during_preparation_both_survive_reopen(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::request_together_with_refusal_during_preparation_both_survive_reopen",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = start_owner(&state, cx);
    let (enter_tx, enter_rx) = mpsc::sync_channel(0);
    let (done_tx, done_rx) = mpsc::sync_channel(0);
    let sender_state = state.clone();
    let sender = std::thread::spawn(move || {
        enter_rx.recv().unwrap();
        send_link(&sender_state, A);
        let mut refused = intent();
        refused.vault = None;
        refused.update_refused = Some("disk-full".into());
        send_intent(&sender_state, refused);
        let _ = done_tx.send(());
    });
    let armed = Rc::new(RefCell::new(Vec::<OsString>::new()));
    let armed_copy = armed.clone();
    cx.update(|cx| {
        run_update_restart(
            cx,
            |_| {
                enter_tx.send(()).unwrap();
                done_rx.recv().unwrap();
                Ok(Vec::new())
            },
            |args| {
                *armed_copy.borrow_mut() = args.to_vec();
                Ok(())
            },
        )
        .unwrap();
        cx.quit();
    });
    sender.join().unwrap();
    cx.quit();
    owner.queue.restart();
    let got = receive_in_new_version(&state, extract_reopen(&armed.borrow()));
    assert_eq!(got.len(), 2, "link and refusal must both survive");
    assert_eq!(got[0].link.as_deref(), Some(A));
    assert_eq!(got[1].update_refused.as_deref(), Some("disk-full"));
}

#[test]
fn reopen_with_launch_refusal_forwards_both_to_existing_owner() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let Ok(Instance::Primary(_owner, requests)) = connect_reserved(state.clone(), intent(), None)
    else {
        panic!("primary expected");
    };
    let mut link_intent = intent();
    link_intent.vault = None;
    link_intent.link = Some(A.into());
    let reopen = vec![link_intent.request(&state).unwrap()];

    let mut refused_launch = intent();
    refused_launch.vault = None;
    refused_launch.update_refused = Some("disk-full".into());
    assert!(matches!(
        connect_reopening(state, refused_launch, None, reopen).unwrap(),
        Instance::Forwarded
    ));
    let first = requests.try_recv().unwrap();
    let second = requests
        .try_recv()
        .expect("refusal code was dropped when --reopen was non-empty");
    assert_eq!(first.link.as_deref(), Some(A));
    assert_eq!(second.update_refused.as_deref(), Some("disk-full"));
}

#[test]
fn reopen_with_launch_refusal_does_not_duplicate_refusal_when_taking_over() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let lock = open_lock(&state).unwrap();
    lock.try_lock().unwrap();
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let endpoint = serde_json::json!({ "port": port, "pid": 1, "nonce": "quitting" });
    std::fs::write(state.join(DESCRIPTOR), endpoint.to_string()).unwrap();
    let quitting = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        std::io::BufReader::new(&mut stream)
            .read_line(&mut line)
            .unwrap();
        drop(listener);
        lock.unlock().unwrap();
        drop(stream);
    });
    let mut link_intent = intent();
    link_intent.vault = None;
    link_intent.link = Some(A.into());
    let reopen = vec![link_intent.request(&state).unwrap()];
    let mut refused_launch = intent();
    refused_launch.vault = None;
    refused_launch.update_refused = Some("disk-full".into());
    let Ok(Instance::Primary(_owner, requests)) =
        connect_reopening(state, refused_launch, None, reopen)
    else {
        panic!("must take over as primary when quitting owner disappears");
    };
    quitting.join().unwrap();
    let first = requests.try_recv().unwrap();
    assert_eq!(first.link.as_deref(), Some(A));
    assert!(
        requests.try_recv().is_err(),
        "own launch refusal must not be duplicated in queue on takeover"
    );
}

#[gpui::test]
fn update_restart_bounds_reopen_size_as_ordinary_quit(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::update_restart_bounds_reopen_size_as_ordinary_quit",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = start_owner(&state, cx);
    let big = format!("okilum://open?note={}", "x".repeat(LIMIT / 3));
    for _ in 0..5 {
        send_link(&state, &big);
    }
    let armed = Rc::new(RefCell::new(Vec::<OsString>::new()));
    let armed_copy = armed.clone();
    cx.update(|cx| {
        run_update_restart(
            cx,
            |_| Ok(Vec::new()),
            |args| {
                *armed_copy.borrow_mut() = args.to_vec();
                Ok(())
            },
        )
        .unwrap();
        cx.quit();
    });
    cx.quit();
    owner.queue.restart();
    let reopened = extract_reopen(&armed.borrow());
    assert!(
        (1..5).contains(&reopened.len()),
        "expected bounded subset, got {}",
        reopened.len()
    );
    let pos = armed.borrow().iter().position(|a| a == "--reopen").unwrap();
    assert!(armed.borrow()[pos + 1].len() <= LIMIT);
}

const TWO_PROC_ENV: &str = "OKILUM_TEST_UPDATE_RESTART_OWNER";

#[test]
fn two_real_processes_link_during_update_restart_reaches_new_process() {
    const NAME: &str = "reader_instance::update_restart_tests::two_real_processes_link_during_update_restart_reaches_new_process";
    if let Some(dir) = std::env::var_os(TWO_PROC_ENV).map(PathBuf::from) {
        let state = dir.join("state");
        let ready = dir.join("ready");
        let go = dir.join("go");
        let args_file = dir.join("armed-args.json");
        let opened_file = dir.join("opened-in-old.txt");
        let mut cx = TestAppContext::single();
        let owner = start_owner(&state, &mut cx);
        cx.update(|cx| {
            run_update_restart(
                cx,
                |_| {
                    std::fs::write(&ready, "in-prepare").unwrap();
                    while !go.exists() {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Ok(vec![
                        "--restore-vault-window".into(),
                        "/v".into(),
                        "".into(),
                    ])
                },
                |args| {
                    let strings: Vec<String> = args
                        .iter()
                        .map(|a| a.to_string_lossy().into_owned())
                        .collect();
                    std::fs::write(&args_file, serde_json::to_vec(&strings).unwrap()).unwrap();
                    Ok(())
                },
            )
            .unwrap();
            cx.quit();
        });
        cx.quit();
        owner.queue.restart();
        std::fs::write(&opened_file, owner.opened.borrow().len().to_string()).unwrap();
        return;
    }

    let fixture = tempfile::tempdir().unwrap();
    let dir = fixture.path();
    let state = dir.join("state");
    let ready = dir.join("ready");
    let go = dir.join("go");
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([NAME, "--exact"])
        .env(TWO_PROC_ENV, dir)
        .spawn()
        .unwrap();
    while !ready.exists() {
        assert!(child.try_wait().unwrap().is_none(), "child exited early");
        std::thread::sleep(Duration::from_millis(5));
    }
    send_link(&state, A);
    send_link(&state, SHELL_CHARS);
    std::fs::write(&go, "go").unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(
        std::fs::read_to_string(dir.join("opened-in-old.txt")).unwrap(),
        "0",
        "old process opened requests that belong to the new version"
    );
    let armed: Vec<String> =
        serde_json::from_slice(&std::fs::read(dir.join("armed-args.json")).unwrap()).unwrap();
    let armed_os: Vec<OsString> = armed.into_iter().map(OsString::from).collect();
    let reopened = extract_reopen(&armed_os);
    let got = receive_in_new_version(&state, reopened);
    let links: Vec<_> = got.iter().map(|r| r.link.as_deref()).collect();
    assert_eq!(links, vec![Some(A), Some(SHELL_CHARS)]);
}

#[gpui::test]
fn r2_no_history_is_carried_across_update_restart(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::r2_no_history_is_carried_across_update_restart",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = start_owner(&state, cx);
    okilum_shell_kit::reader_history::disable_recording();
    send_link(&state, A);
    let armed = Rc::new(RefCell::new(Vec::<OsString>::new()));
    let armed_copy = armed.clone();
    cx.update(|cx| {
        run_update_restart(
            cx,
            |_| {
                Ok(vec![
                    "--restore-vault-window".into(),
                    "/v".into(),
                    "".into(),
                ])
            },
            |args| {
                *armed_copy.borrow_mut() = args.to_vec();
                Ok(())
            },
        )
        .unwrap();
        cx.quit();
    });
    cx.quit();
    owner.queue.restart();
    assert!(
        armed.borrow().iter().any(|a| a == "--no-history"),
        "--no-history must be passed across update restart"
    );
}

#[gpui::test]
fn r3_ordinary_quit_with_in_flight_prompt_does_not_restart_okilum(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::r3_ordinary_quit_with_in_flight_prompt_does_not_restart_okilum",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    quit_cancelled();
    cx.executor().allow_parking();
    let Ok(Instance::Primary(lock, requests)) = connect_reserved(state.clone(), intent(), None)
    else {
        panic!("primary expected");
    };
    let started = Rc::new(RefCell::new(Vec::<Vec<OsString>>::new()));
    let started_copy = started.clone();
    let queue = Queue::restarting(lock, requests, false, move |args| {
        started_copy.borrow_mut().push(args);
        Ok(())
    });
    let held = Rc::new(RefCell::new(None::<InFlight>));
    let held_copy = held.clone();
    cx.update(|cx| {
        queue.clone().serve(cx, move |_request, cx| {
            *held_copy.borrow_mut() = take_in_flight(cx);
        });
    });
    cx.run_until_parked();
    send_link(&state, A);
    cx.run_until_parked();
    assert!(held.borrow().is_some(), "control: request is in flight");
    // Ordinary quit with a prompt/in-flight request open must NOT restart Okilum.
    cx.update(quit);
    cx.quit();
    queue.restart();
    assert!(
        started.borrow().is_empty(),
        "ordinary quit with an open prompt must not restart Okilum"
    );
}

#[gpui::test]
fn i4548_hung_serve_hold_releases_links_after_timeout(cx: &mut TestAppContext) {
    if !crate::own_process::in_child(
        "reader_instance::update_restart_tests::i4548_hung_serve_hold_releases_links_after_timeout",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    quit_cancelled();
    cx.executor().allow_parking();
    let Ok(Instance::Primary(lock, requests)) = connect_reserved(state.clone(), intent(), None)
    else {
        panic!("primary expected");
    };
    let queue = Queue::restarting(lock, requests, false, |_| Ok(()));
    let opened = Rc::new(RefCell::new(Vec::<String>::new()));
    let opened_copy = opened.clone();
    let _hold = cx.update(|cx| {
        queue.clone().serve(cx, move |request, _| {
            if let Some(link) = request.link {
                opened_copy.borrow_mut().push(link);
            }
        });
        hold_serve(cx)
    });
    cx.run_until_parked();
    send_link(&state, A);
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert!(
        opened.borrow().is_empty(),
        "link should still wait during normal restore window"
    );
    // Simulate a hung restore that never drops `_hold`: the link is served at the limit.
    for _ in 0..4 {
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        if !opened.borrow().is_empty() {
            break;
        }
    }
    assert_eq!(
        opened.borrow().as_slice(),
        &[A.to_owned()],
        "hung serve hold must release links after timeout"
    );
    cx.quit();
    queue.restart();
}

#[gpui::test]
fn native_velopack_after_save(cx: &mut TestAppContext) {
    if crate::own_process::in_child(
        "reader_instance::update_restart_tests::native_velopack_after_save",
    ) {
        native_after_save(cx, true);
    }
}

#[gpui::test]
fn native_sparkle_after_save(cx: &mut TestAppContext) {
    if crate::own_process::in_child(
        "reader_instance::update_restart_tests::native_sparkle_after_save",
    ) {
        native_after_save(cx, false);
    }
}

fn native_after_save(cx: &mut TestAppContext, windows: bool) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let owner = start_owner(state, cx);
    let mut armed = false;
    let mut args = Vec::new();
    cx.update(|cx| {
        let original = vec![
            OsString::from("--restore-vault-window"),
            state.into(),
            "".into(),
        ];
        send_link(state, A);
        if windows {
            native_restart::velopack(cx, state, original, |passed| {
                armed = true;
                args = passed;
                Ok(())
            })
            .unwrap();
        } else {
            okilum_shell_kit::reader_open_windows::persist_restart_windows(state, &[]).unwrap();
            native_restart::sparkle(cx, state, || {
                armed = true;
                Ok(())
            })
            .unwrap();
        }
    });
    assert!(armed);
    owner.queue.restart();
    assert!(owner.opened.borrow().is_empty());
    let carried = extract_reopen(&args);
    assert!(
        carried.is_empty(),
        "the saved batch must not also travel in argv"
    );
    let got = receive_in_new_version(state, carried);
    assert!(got.iter().all(|r| r.nonce.is_empty()));
    assert_eq!(got.len(), 1, "acknowledged link missing from relaunch");
    assert_eq!(got[0].link.as_deref(), Some(A));
}

#[path = "native_tests.rs"]
mod native_tests;

#[path = "windows_unpack_tests.rs"]
mod windows_unpack_tests;
