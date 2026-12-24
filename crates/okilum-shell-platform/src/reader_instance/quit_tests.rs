//! Launches and links that meet a quitting owner (#4255). The owner's UI thread
//! is the test thread; it is blocked by not running it, as by a slow save.
use super::tests::intent;
use super::*;
use ::core::prelude::v1::test;
use gpui::{App, TestAppContext};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

const A: &str = "okilum://open?note=a";
const B: &str = "okilum://open?note=b";

type Links = Vec<Option<String>>;

struct Owner {
    queue: Rc<Queue>,
    opened: Rc<RefCell<Links>>,
}

/// An owner that serves requests, as the app does after its launch.
fn owner(state: &Path, stay_closed: fn() -> bool, cx: &mut TestAppContext) -> Owner {
    cx.executor().allow_parking();
    let Ok(Instance::Primary(lock, requests)) = connect_reserved(state.into(), intent(), None)
    else {
        panic!("primary expected");
    };
    let queue = Queue::new(lock, requests, stay_closed);
    let opened = Rc::<RefCell<Links>>::default();
    let log = opened.clone();
    cx.update(|cx| {
        queue
            .clone()
            .serve(cx, move |request, _| log.borrow_mut().push(request.link))
    });
    cx.run_until_parked();
    Owner { queue, opened }
}

/// A second start, answered at once although the UI thread does not run.
fn launch(state: &Path, link: Option<&str>) {
    let mut intent = intent();
    intent.vault = None;
    intent.link = link.map(Into::into);
    let started = Instant::now();
    assert!(matches!(
        connect_reserved(state.into(), intent, None).unwrap(),
        Instance::Forwarded
    ));
    assert!(started.elapsed() < Duration::from_secs(1), "added wait");
}

fn links(requests: &[Request]) -> Links {
    requests
        .iter()
        .map(|request| request.link.clone())
        .collect()
}

/// What the process that `left` starts gets to open.
fn restarted(state: &Path, left: Vec<Request>) -> Links {
    let Ok(Instance::Primary(_lock, requests)) =
        connect_reopening(state.into(), intent(), None, left)
    else {
        panic!("the old process still owns the lock");
    };
    std::iter::from_fn(|| requests.try_recv().ok())
        .map(|request| request.link)
        .collect()
}

/// The user quits, and the saves of that quit block the UI thread meanwhile.
fn quit_with_blocked_save(cx: &mut TestAppContext, during: impl FnOnce() + 'static) {
    let mut during = Some(during);
    cx.update(|cx: &mut App| {
        cx.on_app_quit(move |_| {
            during.take().unwrap()();
            async {}
        })
        .detach();
        quit(cx);
    });
    cx.quit();
}

#[gpui::test]
fn a_link_during_a_blocked_save_of_a_quit_opens_once_afterwards(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = owner(&state, || false, cx);
    let sender = state.clone();
    quit_with_blocked_save(cx, move || launch(&sender, Some(A)));
    let left = owner.queue.finish();
    assert_eq!(links(&left), [Some(A.into())]);
    assert_eq!(restarted(&state, left), [Some(A.into())]);
    assert!(owner.opened.borrow().is_empty(), "opened twice");
    assert_eq!(restarted(&state, owner.queue.finish()), []);
}

/// One arrives during the save before the quit, one during the quit itself.
#[gpui::test]
fn two_links_during_a_quit_both_open(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = owner(&state, || false, cx);
    launch(&state, Some(A));
    let sender = state.clone();
    quit_with_blocked_save(cx, move || launch(&sender, Some(B)));
    let both = [Some(A.to_owned()), Some(B.to_owned())];
    assert_eq!(restarted(&state, owner.queue.finish()), both);
    assert!(owner.opened.borrow().is_empty());
}

#[gpui::test]
fn a_plain_start_during_a_quit_starts_okilum_again(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = owner(&state, || false, cx);
    // Control: without a quit it only raises the running app.
    launch(&state, None);
    cx.run_until_parked();
    assert_eq!(*owner.opened.borrow(), [None]);
    let sender = state.clone();
    quit_with_blocked_save(cx, move || launch(&sender, None));
    let left = owner.queue.finish();
    assert_eq!(left.len(), 1);
    assert!(!left[0].has_target(), "it opens the last windows");
}

/// A cancelled quit and a failed save both end without `quit`.
#[gpui::test]
fn a_link_during_a_stopped_quit_opens_in_the_window_that_stays(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = owner(&state, || false, cx);
    launch(&state, Some(A));
    assert!(owner.opened.borrow().is_empty(), "control: blocked");
    cx.run_until_parked();
    assert_eq!(*owner.opened.borrow(), [Some(A.to_owned())]);
    // The later quit has nothing left to open.
    quit_with_blocked_save(cx, || {});
    assert!(owner.queue.finish().is_empty());
}

/// The UI thread is busy for longer than any launch would wait.
#[gpui::test]
#[ignore = "takes 31 s"]
fn a_link_to_a_busy_app_opens_when_it_is_free_again(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let owner = owner(fixture.path(), || false, cx);
    launch(fixture.path(), Some(A));
    std::thread::sleep(Duration::from_secs(31));
    assert!(owner.opened.borrow().is_empty(), "control: blocked");
    cx.run_until_parked();
    assert_eq!(*owner.opened.borrow(), [Some(A.to_owned())]);
}

/// An update restart and SIGTERM quit without the user's Quit.
#[gpui::test]
fn an_update_restart_or_session_end_starts_nothing(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = owner(&state, || false, cx);
    launch(&state, Some(A));
    cx.quit();
    assert!(owner.queue.finish().is_empty());
    // The lock is free for the version that the helper starts.
    assert_eq!(restarted(&state, Vec::new()), []);
}

/// The session ends, or an update is armed, while the user's quit still saves.
#[gpui::test]
fn a_quit_that_must_stay_closed_starts_nothing(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = owner(&state, || true, cx);
    let sender = state.clone();
    quit_with_blocked_save(cx, move || launch(&sender, Some(A)));
    assert!(owner.queue.finish().is_empty());
}

/// Closing the last window quits, but work already queued on the UI thread runs
/// before that quit is processed.
#[cfg(not(target_os = "macos"))]
#[gpui::test]
fn a_link_while_the_last_window_closes_opens_afterwards(cx: &mut TestAppContext) {
    struct Empty;
    impl gpui::Render for Empty {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            gpui::div()
        }
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = owner(&state, || false, cx);
    let window = cx.add_window(|_, _| Empty);
    launch(&state, Some(A));
    window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    launch(&state, Some(B));
    cx.quit();
    let left = links(&owner.queue.finish());
    let opened = owner.opened.borrow().clone();
    assert_eq!([opened, left].concat(), [Some(A.into()), Some(B.into())]);
    assert!(!owner.opened.borrow().contains(&Some(B.into())));
}

/// Another launch became the owner before the restarted process.
#[test]
fn a_restarted_process_hands_its_links_to_another_owner() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let Ok(Instance::Primary(_lock, requests)) = connect_reserved(state.clone(), intent(), None)
    else {
        panic!("primary expected");
    };
    let left = [A, B].map(|link| {
        let mut intent = intent();
        intent.link = Some(link.into());
        intent.request(&state).unwrap()
    });
    assert!(matches!(
        connect_reopening(state, intent(), None, left.into()).unwrap(),
        Instance::Forwarded
    ));
    let received: Links = std::iter::from_fn(|| requests.try_recv().ok())
        .map(|request| request.link)
        .collect();
    assert_eq!(received, [Some(A.into()), Some(B.into())]);
}

/// Runs only as a subprocess: a quit app with one link left.
#[cfg(target_os = "linux")]
#[test]
fn reopen_child() {
    let Some(directory) = std::env::var_os("OKILUM_REOPEN_TEST") else {
        return;
    };
    let mut link = intent();
    link.link = Some(A.into());
    let request = link.request(Path::new(&directory)).unwrap();
    // Like the mount directory that the AppImage runtime leaves open.
    let mount = std::fs::File::open(&directory).unwrap();
    // SAFETY: duplicates an open descriptor; the copy survives an exec.
    assert!(unsafe { libc::dup(std::os::fd::AsRawFd::as_raw_fd(&mount)) } > 2);
    reopen(vec![request]);
    panic!("nothing replaced this process");
}

#[cfg(target_os = "linux")]
#[test]
fn the_restart_replaces_the_process_with_a_clean_one() {
    use std::os::unix::fs::PermissionsExt as _;
    let fixture = tempfile::tempdir().unwrap();
    let directory = fixture.path();
    let image = directory.join("Okilum.AppImage");
    let script = r#"#!/bin/sh
printf '%s' "$$" > "$OKILUM_REOPEN_TEST/pid"
printf '%s\n' "$@" > "$OKILUM_REOPEN_TEST/args"
env > "$OKILUM_REOPEN_TEST/env"
for fd in /proc/$$/fd/*; do readlink "$fd"; done > "$OKILUM_REOPEN_TEST/fds"
exit 0
"#;
    std::fs::write(&image, script).unwrap();
    std::fs::set_permissions(&image, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["reader_instance::quit_tests::reopen_child", "--exact"])
        .env("OKILUM_REOPEN_TEST", directory)
        .env("HOME", directory)
        .env("APPIMAGE", &image)
        .env("APPDIR", "/old")
        .env("LD_LIBRARY_PATH", "/old/lib")
        .env("OKILUM_APPIMAGE_UPDATE_RECEIPT", "/old/receipt")
        .spawn()
        .unwrap();
    assert!(child.wait().unwrap().success());
    let read = |name: &str| std::fs::read_to_string(directory.join(name)).unwrap();
    assert_eq!(read("pid"), child.id().to_string(), "a new process");
    let args = read("args");
    let (flag, requests) = args.split_once('\n').unwrap();
    assert_eq!(flag, "--reopen");
    let requests: Vec<Request> = serde_json::from_str(requests).unwrap();
    assert_eq!(links(&requests), [Some(A.into())]);
    let env = read("env");
    assert!(!env.contains("/old"), "{env}");
    let fds = read("fds");
    assert!(!fds.lines().any(|fd| Path::new(fd) == directory), "{fds}");
}
