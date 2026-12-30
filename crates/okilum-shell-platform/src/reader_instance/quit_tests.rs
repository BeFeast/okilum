//! Launches and links that meet a quitting owner (#4255). The owner's UI thread
//! is the test thread; it is blocked by not running it, as by a slow save.
use super::quit::LIMIT;
use super::tests::intent;
use super::*;
use ::core::prelude::v1::test;
use gpui::{App, TestAppContext};
use std::cell::RefCell;
use std::ffi::OsString;
use std::rc::Rc;
use std::time::Instant;

const A: &str = "okilum://open?note=a";
const B: &str = "okilum://open?note=b";

type Links = Vec<Option<String>>;

struct Owner {
    queue: Rc<Queue>,
    opened: Rc<RefCell<Links>>,
    /// The arguments of the process that the quit started. On macOS the quit
    /// observer itself starts it, so nothing real may start in a test.
    started: Rc<RefCell<Vec<Vec<OsString>>>>,
}

impl Owner {
    /// What the quit app starts Okilum with, at most one process.
    fn reopened(&self) -> Vec<Request> {
        self.queue.restart();
        let mut started = self.started.take();
        assert!(started.len() <= 1);
        let Some(arguments) = started.pop() else {
            return Vec::new();
        };
        assert_eq!(arguments[arguments.len() - 2], "--reopen");
        parse_reopen(arguments.last().unwrap()).unwrap()
    }
}

/// An owner that serves requests, as the app does after its launch.
fn owner(state: &Path, cx: &mut TestAppContext) -> Owner {
    owner_with(state, cfg!(target_os = "macos"), cx)
}

fn owner_with(state: &Path, cancellable: bool, cx: &mut TestAppContext) -> Owner {
    // The decision of an earlier test on this thread.
    quit_cancelled();
    cx.executor().allow_parking();
    let Ok(Instance::Primary(lock, requests)) = connect_reserved(state.into(), intent(), None)
    else {
        panic!("primary expected");
    };
    let started = Rc::<RefCell<Vec<_>>>::default();
    let log = started.clone();
    let queue = Queue::restarting(lock, requests, cancellable, move |arguments| {
        log.borrow_mut().push(arguments);
        Ok(())
    });
    let opened = Rc::<RefCell<Links>>::default();
    let log = opened.clone();
    cx.update(|cx| {
        queue
            .clone()
            .serve(cx, move |request, _| log.borrow_mut().push(request.link))
    });
    cx.run_until_parked();
    Owner {
        queue,
        opened,
        started,
    }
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
    let owner = owner(&state, cx);
    let sender = state.clone();
    quit_with_blocked_save(cx, move || launch(&sender, Some(A)));
    let left = owner.reopened();
    assert_eq!(links(&left), [Some(A.into())]);
    assert_eq!(restarted(&state, left), [Some(A.into())]);
    assert!(owner.opened.borrow().is_empty(), "opened twice");
    assert_eq!(restarted(&state, owner.reopened()), []);
}

/// One arrives during the save before the quit, one during the quit itself.
#[gpui::test]
fn two_links_during_a_quit_both_open(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = owner(&state, cx);
    launch(&state, Some(A));
    let sender = state.clone();
    quit_with_blocked_save(cx, move || launch(&sender, Some(B)));
    let both = [Some(A.to_owned()), Some(B.to_owned())];
    assert_eq!(restarted(&state, owner.reopened()), both);
    assert!(owner.opened.borrow().is_empty());
}

#[gpui::test]
fn a_plain_start_during_a_quit_starts_okilum_again(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = owner(&state, cx);
    // Control: without a quit it only raises the running app.
    launch(&state, None);
    cx.run_until_parked();
    assert_eq!(*owner.opened.borrow(), [None]);
    let sender = state.clone();
    quit_with_blocked_save(cx, move || launch(&sender, None));
    let left = owner.reopened();
    assert_eq!(left.len(), 1);
    assert!(!left[0].has_target(), "it opens the last windows");
}

/// A cancelled quit and a failed save both end without `quit`.
#[gpui::test]
fn a_link_during_a_stopped_quit_opens_in_the_window_that_stays(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = owner(&state, cx);
    launch(&state, Some(A));
    assert!(owner.opened.borrow().is_empty(), "control: blocked");
    cx.run_until_parked();
    assert_eq!(*owner.opened.borrow(), [Some(A.to_owned())]);
    // The later quit has nothing left to open.
    quit_with_blocked_save(cx, || {});
    assert!(owner.reopened().is_empty());
}

/// The UI thread is busy for longer than any launch would wait.
#[gpui::test]
#[ignore = "takes 31 s"]
fn a_link_to_a_busy_app_opens_when_it_is_free_again(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let owner = owner(fixture.path(), cx);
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
    let owner = owner(&state, cx);
    launch(&state, Some(A));
    cx.quit();
    assert!(owner.reopened().is_empty());
    // The lock is free for the version that the helper starts.
    assert_eq!(restarted(&state, Vec::new()), []);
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
    let owner = owner(&state, cx);
    let window = cx.add_window(|_, _| Empty);
    launch(&state, Some(A));
    window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    launch(&state, Some(B));
    cx.quit();
    let left = links(&owner.reopened());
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
    okilum_shell_kit::reader_history::disable_recording();
    let state = Path::new(&directory).join("state");
    let mut options = intent();
    options.index_dir = Some("/index".into());
    let Ok(Instance::Primary(lock, requests)) = connect_reserved(state, options, None) else {
        panic!("primary expected");
    };
    let queue = Queue::new(lock, requests);
    queue.quit_with(vec![request]);
    if let Some(end) = std::env::var_os("OKILUM_REOPEN_ARMED") {
        if end == "update" {
            stay_closed();
        } else {
            session_ended();
        }
        queue.restart();
        return;
    }
    queue.restart();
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
    let options = "--no-history\n--index-dir\n/index\n--reopen\n";
    let requests = args.strip_prefix(options).expect(&args);
    let requests: Vec<Request> = serde_json::from_str(requests).unwrap();
    assert_eq!(links(&requests), [Some(A.into())]);
    let env = read("env");
    assert!(!env.contains("/old"), "{env}");
    let fds = read("fds");
    assert!(!fds.lines().any(|fd| Path::new(fd) == directory), "{fds}");
}

fn draft(id: uuid::Uuid) -> Request {
    let mut request = intent().request(Path::new("/other profile")).unwrap();
    request.vault = None;
    request.new_draft = Some(id);
    request
}

/// Quotes and backslashes grow in JSON, and again in a Windows command line.
#[gpui::test]
fn only_what_one_start_can_carry_is_answered(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = owner(&state, cx);
    let link = |name: &str, size| format!("okilum://{name}{}", "\"\\".repeat(size / 2));
    let small = move |name: &str| link(name, 2);
    // Before the quit everything is answered: one too large, and one that fits.
    let (large, half) = (link("large", LIMIT / 2), link("half", LIMIT / 8));
    for queued in [small("a"), large, half.clone()] {
        launch(&state, Some(&queued));
    }
    let sender = state.clone();
    quit_with_blocked_save(cx, move || {
        let mut refused = intent();
        refused.link = Some(link("refused", LIMIT / 8));
        assert!(connect_reserved(sender.clone(), refused, None).is_err());
        launch(&sender, Some(&small("b")));
    });
    let left = owner.reopened();
    let kept = [small("a"), half, small("b")].map(Some);
    assert_eq!(links(&left), kept);
    let json = serde_json::to_string(&left).unwrap();
    let windows = json.replace('\\', "\\\\").replace('"', "\\\"");
    assert!(windows.len() < 32_767, "{}", windows.len());
    assert!(
        windows.len() > json.len() * 5 / 4,
        "control: quoting grows it"
    );
}

/// The answer to a draft got lost, and its sender asks the new process again.
#[test]
fn an_inherited_draft_is_not_created_twice() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let id = uuid::Uuid::new_v4();
    let Ok(Instance::Primary(_lock, requests)) =
        connect_reopening(state.clone(), intent(), None, vec![draft(id)])
    else {
        panic!("primary expected");
    };
    for id in [id, uuid::Uuid::new_v4()] {
        let answer = forward(&state, &mut draft(id), Instant::now() + SILENCE);
        assert!(matches!(answer, Answer::Taken));
    }
    let drafts: Vec<_> = std::iter::from_fn(|| requests.try_recv().ok()).collect();
    assert_eq!(drafts.len(), 2, "one of each id");
    assert_eq!(drafts[0].new_draft, Some(id));
}

/// Another owner took the lock first, and ends after one of two requests.
#[test]
fn an_owner_that_ends_while_it_takes_the_requests_loses_none() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let lock = open_lock(&state).unwrap();
    lock.try_lock().unwrap();
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let endpoint = serde_json::json!({ "port": port, "pid": 1, "nonce": "other" });
    std::fs::write(state.join(DESCRIPTOR), endpoint.to_string()).unwrap();
    let other = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        std::io::BufReader::new(&mut stream)
            .read_line(&mut line)
            .unwrap();
        drop(listener);
        stream.write_all(b"OK\n").unwrap();
        lock.unlock().unwrap();
        serde_json::from_str::<Request>(&line).unwrap().link
    });
    let left = [A, B].map(|link| {
        let mut intent = intent();
        intent.link = Some(link.into());
        intent.request(&state).unwrap()
    });
    assert_eq!(restarted(&state, left.into()), [Some(B.into())]);
    assert_eq!(other.join().unwrap().as_deref(), Some(A));
}

#[test]
fn a_reopened_request_follows_the_rules_of_a_launch() {
    let valid = draft(uuid::Uuid::new_v4());
    let change = |change: fn(&mut Request)| {
        let mut request = valid.clone();
        change(&mut request);
        request
    };
    let refused = [
        change(|r| r.path = Some("/note.md".into())),
        change(|r| (r.new_draft, r.path) = (None, Some("note.md".into()))),
        change(|r| (r.new_draft, r.single_file) = (None, true)),
        change(|r| (r.new_draft, r.note) = (None, Some("note.md".into()))),
    ];
    let parse = |requests: &[Request]| {
        parse_reopen(serde_json::to_string(requests).unwrap().as_ref()).map(|kept| kept.len())
    };
    for request in refused {
        assert!(parse(std::slice::from_ref(&request)).is_err());
        assert_eq!(parse(&[request, valid.clone()]).unwrap(), 1, "control");
    }
}

/// An AppImage helper waits for this process, and a user's quit comes first:
/// an `exec` would keep the PID and start time that the helper watches.
#[cfg(target_os = "linux")]
#[test]
fn an_armed_update_or_session_end_lets_the_process_end() {
    use std::os::unix::fs::PermissionsExt as _;
    for end in ["", "update", "session"] {
        let fixture = tempfile::tempdir().unwrap();
        let image = fixture.path().join("Okilum.AppImage");
        let script = "#!/bin/sh\n: > \"$OKILUM_REOPEN_TEST/started\"\n";
        std::fs::write(&image, script).unwrap();
        std::fs::set_permissions(&image, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args(["reader_instance::quit_tests::reopen_child", "--exact"])
            .env("OKILUM_REOPEN_TEST", fixture.path())
            .env("HOME", fixture.path())
            .env("APPIMAGE", &image);
        if !end.is_empty() {
            child.env("OKILUM_REOPEN_ARMED", end);
        }
        assert!(child.status().unwrap().success());
        let started = fixture.path().join("started").exists();
        assert_eq!(started, end.is_empty(), "control: without either it starts");
        // A start that waits for the lock may take it, but not from an update.
        let endpoint = fixture.path().join("state").join(DESCRIPTOR);
        assert_eq!(endpoint.exists(), end != "update", "{end}");
    }
}

/// macOS: the app still opens requests while the updater decides on the quit.
#[gpui::test]
fn a_request_opened_before_the_final_shutdown_keeps_the_quit(cx: &mut TestAppContext) {
    for cancelled in [false, true] {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().to_owned();
        let owner = owner_with(&state, true, cx);
        cx.update(quit);
        launch(&state, Some(A));
        cx.run_until_parked();
        assert_eq!(*owner.opened.borrow(), [Some(A.to_owned())]);
        if cancelled {
            quit_cancelled();
        }
        // A logout or the Dock ends the app later, without the user's Quit.
        launch(&state, Some(B));
        let left = links(&owner.reopened());
        let kept = [Some(B.to_owned())];
        assert_eq!(left, if cancelled { &[][..] } else { &kept });
    }
}

/// Runs only as a subprocess: history is switched off for a whole process.
#[test]
fn successor_child() {
    let Some(state) = std::env::var_os("OKILUM_SUCCESSOR_TEST") else {
        return;
    };
    if std::env::var_os("OKILUM_SUCCESSOR_NO_HISTORY").is_some() {
        okilum_shell_kit::reader_history::disable_recording();
    }
    let mut document = intent();
    document.note = Some("private.md".into());
    let request = document.request(Path::new(&state)).unwrap();
    let left = vec![request.clone(), request];
    let connected = connect_reopening(state.into(), intent(), None, left);
    assert!(matches!(connected.unwrap(), Instance::Forwarded));
}

/// The owner that took the lock first records history; this process must not.
#[test]
fn a_successor_without_history_hands_nothing_to_another_owner() {
    for (no_history, received) in [(false, 2), (true, 0)] {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path();
        let Ok(Instance::Primary(_lock, requests)) = connect_reserved(state.into(), intent(), None)
        else {
            panic!("primary expected");
        };
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args(["reader_instance::quit_tests::successor_child", "--exact"])
            .arg("--nocapture")
            .env("OKILUM_SUCCESSOR_TEST", state);
        if no_history {
            child.env("OKILUM_SUCCESSOR_NO_HISTORY", "1");
        }
        let output = child.output().unwrap();
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{log}");
        assert_eq!(requests.len(), received, "control: history on");
        assert_eq!(log.contains("2 requests not reopened"), no_history, "{log}");
        assert!(!log.contains("private"), "{log}");
    }
}

/// What a start does that read the endpoint before the quit withdrew it.
/// Returns whether the owner answered "OK".
#[cfg(target_os = "linux")]
fn answered(state: &Path, endpoint: &Endpoint, link: &str) -> bool {
    let mut intent = intent();
    intent.link = Some(link.into());
    let mut request = intent.request(state).unwrap();
    request.nonce = endpoint.nonce.clone();
    let address = (std::net::Ipv4Addr::LOCALHOST, endpoint.port);
    let mut stream = TcpStream::connect(address).unwrap();
    let line = serde_json::to_string(&request).unwrap() + "\n";
    stream.write_all(line.as_bytes()).unwrap();
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer);
    answer == b"OK\n"
}

#[cfg(target_os = "linux")]
fn endpoint(state: &Path) -> Endpoint {
    serde_json::from_slice(&std::fs::read(state.join(DESCRIPTOR)).unwrap()).unwrap()
}

/// A quit without the user's Quit; `during` runs while its saves block.
#[cfg(target_os = "linux")]
fn end_with_blocked_save(cx: &mut TestAppContext, during: impl FnOnce() + 'static) {
    let mut during = Some(during);
    cx.update(|cx: &mut App| {
        cx.on_app_quit(move |_| {
            during.take().unwrap()();
            async {}
        })
        .detach();
    });
    cx.quit();
}

/// Its sender keeps the link, and opens it when the lock is free.
#[cfg(target_os = "linux")]
#[gpui::test]
fn a_quit_after_sigterm_answers_no_request(cx: &mut TestAppContext) {
    if !crate::full_disk::in_child(
        "reader_instance::quit_tests::a_quit_after_sigterm_answers_no_request",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = owner(&state, cx);
    let (known, sender) = (endpoint(&state), state.clone());
    assert!(answered(&state, &known, A), "control: before the quit");
    cx.run_until_parked();
    session_ended();
    end_with_blocked_save(cx, move || {
        assert!(!answered(&sender, &known, B), "answered and dropped");
    });
    assert!(owner.reopened().is_empty());
    assert_eq!(*owner.opened.borrow(), [Some(A.to_owned())]);
    assert!(state.join(DESCRIPTOR).exists(), "a start may take over");
    assert_eq!(restarted(&state, Vec::new()), []);
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn an_update_quit_answers_no_request(cx: &mut TestAppContext) {
    if !crate::full_disk::in_child("reader_instance::quit_tests::an_update_quit_answers_no_request")
    {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = owner(&state, cx);
    let (known, sender) = (endpoint(&state), state.clone());
    assert!(answered(&state, &known, A), "control: before the quit");
    cx.run_until_parked();
    stay_closed();
    end_with_blocked_save(cx, move || {
        assert!(!answered(&sender, &known, B), "answered and dropped");
        let Err(error) = connect_reserved(sender, intent(), None) else {
            panic!("took the lock from the new version");
        };
        assert_eq!(error.downcast_ref(), Some(&NotHandedOver::Closing));
    });
    assert!(owner.reopened().is_empty());
    assert!(!state.join(DESCRIPTOR).exists());
}

/// The user quits, and SIGTERM arrives during the saves of that quit.
#[cfg(target_os = "linux")]
#[gpui::test]
fn sigterm_during_a_users_quit_ends_the_answers(cx: &mut TestAppContext) {
    if !crate::full_disk::in_child(
        "reader_instance::quit_tests::sigterm_during_a_users_quit_ends_the_answers",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = owner(&state, cx);
    let (known, sender) = (endpoint(&state), state.clone());
    quit_with_blocked_save(cx, move || {
        assert!(answered(&sender, &known, A), "control: it starts again");
        session_ended();
        assert!(!answered(&sender, &known, B), "answered and dropped");
    });
    assert!(owner.reopened().is_empty());
}

/// macOS: the later quit is the user's own, not one for the cancelled update.
#[cfg(target_os = "linux")]
#[gpui::test]
fn a_cancelled_update_quit_leaves_an_ordinary_quit(cx: &mut TestAppContext) {
    if !crate::full_disk::in_child(
        "reader_instance::quit_tests::a_cancelled_update_quit_leaves_an_ordinary_quit",
    ) {
        return;
    }
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = owner_with(&state, true, cx);
    stay_closed();
    quit_cancelled();
    let sender = state.clone();
    quit_with_blocked_save(cx, move || launch(&sender, Some(A)));
    assert_eq!(links(&owner.reopened()), [Some(A.into())]);
    assert!(state.join(DESCRIPTOR).exists(), "withdrawn for no update");
}

/// The retry was past its check when the quit withdrew the endpoint.
#[cfg(target_os = "linux")]
#[test]
fn an_endpoint_published_during_an_update_quit_is_gone_before_the_lock_is_free() {
    if !crate::full_disk::in_child(
        "reader_instance::quit_tests::an_endpoint_published_during_an_update_quit_is_gone_before_the_lock_is_free",
    ) {
        return;
    }
    for for_update in [false, true] {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().to_owned();
        let Ok(Instance::Primary(mut owner, _requests)) =
            connect_reserved(state.clone(), intent(), None)
        else {
            panic!("primary expected");
        };
        let (running, ended) = mpsc::channel::<()>();
        let directory = state.clone();
        let retry = std::thread::spawn(move || {
            // Until the owner ends it, so after its withdrawal.
            let _ = ended.recv();
            publish(&directory, b"{}").unwrap();
        });
        owner.retry = Some((running, retry));
        if for_update {
            stay_closed();
        }
        owner.withdraw();
        drop(owner);
        let left = state.join(DESCRIPTOR).exists();
        assert_eq!(left, !for_update, "control: the retry did publish");
    }
}

/// The app is marked, but no quit observer has run yet: one that saves comes
/// first and can take long.
#[cfg(target_os = "linux")]
fn refused_before_the_quit_begins(mark: fn(), cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = owner(&state, cx);
    let known = endpoint(&state);
    assert!(answered(&state, &known, A), "control: before the mark");
    mark();
    assert!(!answered(&state, &known, B), "answered and dropped");
    // The whole start, while the lock stays held.
    let Err(error) = connect_reserved(state.clone(), intent(), None) else {
        panic!("a second owner, or nobody opens this request");
    };
    assert_eq!(error.downcast_ref(), Some(&NotHandedOver::Closing));
    quit_cancelled();
    assert!(answered(&state, &known, B), "Okilum stays open");
    cx.run_until_parked();
    let both = [Some(A.to_owned()), Some(B.to_owned())];
    assert_eq!(*owner.opened.borrow(), both);
}

/// `restart_verified` marks the app, then asks GPUI to quit.
#[cfg(target_os = "linux")]
#[gpui::test]
fn a_request_before_an_update_quit_begins_is_not_answered(cx: &mut TestAppContext) {
    if !crate::full_disk::in_child(
        "reader_instance::quit_tests::a_request_before_an_update_quit_begins_is_not_answered",
    ) {
        return;
    }
    refused_before_the_quit_begins(stay_closed, cx);
}

/// The signal handler marks the app; the quit follows up to 100 ms later.
#[cfg(target_os = "linux")]
#[gpui::test]
fn a_request_before_a_sigterm_quit_begins_is_not_answered(cx: &mut TestAppContext) {
    if !crate::full_disk::in_child(
        "reader_instance::quit_tests::a_request_before_a_sigterm_quit_begins_is_not_answered",
    ) {
        return;
    }
    refused_before_the_quit_begins(session_ended, cx);
}

/// #4352: an update that could not be installed takes back its own mark only.
#[cfg(target_os = "linux")]
#[test]
fn a_failed_update_leaves_a_sigterm_standing() {
    if !crate::full_disk::in_child(
        "reader_instance::quit_tests::a_failed_update_leaves_a_sigterm_standing",
    ) {
        return;
    }
    stay_closed();
    assert!(quit::closing_for_update() && quit::takes_nothing(true));
    update_failed();
    assert!(!quit::closing_for_update() && !quit::takes_nothing(true));
    stay_closed();
    session_ended();
    update_failed();
    assert!(quit::takes_nothing(true), "the session still ends");
    quit_cancelled();
    assert!(!quit::takes_nothing(true));
}

/// #4289: a refused-update relaunch that arrives during a user's quit is
/// carried through `--reopen`, even alongside a link that has its own target.
#[gpui::test]
fn a_refused_update_during_a_quit_is_reopened_even_alongside_a_link(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = owner(&state, cx);
    let sender = state.clone();
    quit_with_blocked_save(cx, move || {
        launch(&sender, Some(A));
        let mut refused = intent();
        refused.vault = None;
        refused.update_refused = Some("disk-full".into());
        assert!(matches!(
            connect_reserved(sender, refused, None).unwrap(),
            Instance::Forwarded
        ));
    });
    let left = owner.reopened();
    assert_eq!(
        left.len(),
        2,
        "both the link and the refusal survive --reopen"
    );
    assert_eq!(left[0].link.as_deref(), Some(A));
    assert_eq!(left[0].update_refused, None);
    assert_eq!(left[1].link, None);
    assert_eq!(left[1].update_refused.as_deref(), Some("disk-full"));
    // The reopened process gets both in its queue.
    let Ok(Instance::Primary(_lock, requests)) = connect_reopening(state, intent(), None, left)
    else {
        panic!("the old process still owns the lock");
    };
    let first = requests.try_recv().unwrap();
    let second = requests.try_recv().unwrap();
    assert_eq!(first.link.as_deref(), Some(A));
    assert_eq!(second.update_refused.as_deref(), Some("disk-full"));
    assert!(requests.try_recv().is_err());
}

#[test]
fn a_refused_update_with_invalid_code_in_reopen_is_rejected() {
    let valid = intent().request(Path::new("/profile")).unwrap();
    let mut oversized = valid.clone();
    oversized.update_refused = Some("a".repeat(MAX_UPDATE_REFUSED_LEN + 1));
    let mut bad_chars = valid.clone();
    bad_chars.update_refused = Some("<b>bad</b>".into());
    let mut empty = valid.clone();
    empty.update_refused = Some(String::new());
    for invalid in [oversized, bad_chars, empty] {
        let json = serde_json::to_string(&[invalid]).unwrap();
        assert!(parse_reopen(json.as_ref()).is_err());
    }
    let mut ok = valid;
    ok.update_refused = Some("disk-full".into());
    let json = serde_json::to_string(&[ok]).unwrap();
    let parsed = parse_reopen(json.as_ref()).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].update_refused.as_deref(), Some("disk-full"));
}
