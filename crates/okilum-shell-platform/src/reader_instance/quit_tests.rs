//! Launches and links that meet a quitting owner (#4255). The owner's UI
//! thread is the test thread; it is blocked by sleeping, as by a slow save.
use super::tests::intent;
use super::*;
use ::core::prelude::v1::test;
use gpui::{App, TestAppContext};
use std::cell::RefCell;
use std::rc::Rc;
use std::thread::JoinHandle;

const LINK: &str = "okilum://open?note=a";
/// Longer than the owner offers one request, so its sender asks again.
const SAVE: Duration = Duration::from_millis(2500);

struct Owner {
    lock: Ownership,
    opened: Rc<RefCell<Vec<Option<String>>>>,
}

/// An owner that serves requests, as the app does after its launch.
fn owner(state: &Path, cx: &mut TestAppContext) -> Owner {
    cx.executor().allow_parking();
    let Ok(Instance::Primary(lock, requests)) = connect_reserved(state.into(), intent(), None)
    else {
        panic!("primary expected");
    };
    let opened = Rc::<RefCell<Vec<_>>>::default();
    let log = opened.clone();
    cx.update(|cx| {
        serve(lock.admission(), requests, cx, move |request, _| {
            log.borrow_mut().push(request.link)
        })
    });
    cx.run_until_parked();
    Owner { lock, opened }
}

fn send_link(state: &Path, wait: Duration) -> JoinHandle<anyhow::Result<Instance>> {
    let state = state.to_owned();
    std::thread::spawn(move || {
        let mut link = intent();
        link.link = Some(LINK.into());
        connect_within(state, link, None, wait)
    })
}

/// Run the UI thread until the launch has an answer.
fn answer(
    launch: JoinHandle<anyhow::Result<Instance>>,
    cx: &mut TestAppContext,
) -> anyhow::Result<Instance> {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !launch.is_finished() {
        assert!(Instant::now() < deadline, "the launch got no answer");
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.run_until_parked();
    launch.join().unwrap()
}

fn block_the_quit(cx: &mut TestAppContext) {
    cx.update(|cx: &mut App| {
        cx.on_app_quit(|_| {
            std::thread::sleep(SAVE);
            async {}
        })
        .detach()
    });
}

/// Control: no quit, so the running app opens the link, at once and once.
#[gpui::test]
fn a_link_without_a_quit_opens_in_the_running_app(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let owner = owner(fixture.path(), cx);
    let started = Instant::now();
    let launch = send_link(fixture.path(), OWNER_WAIT);
    assert!(matches!(answer(launch, cx).unwrap(), Instance::Forwarded));
    assert!(started.elapsed() < Duration::from_secs(1), "added wait");
    assert_eq!(*owner.opened.borrow(), [Some(LINK.to_owned())]);
}

#[gpui::test]
fn a_link_during_a_blocked_quit_opens_after_the_old_process(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let Owner { lock, opened } = owner(fixture.path(), cx);
    block_the_quit(cx);
    let launch = send_link(fixture.path(), OWNER_WAIT);
    // The quit runs its saves on this thread and never serves the queue again.
    cx.quit();
    assert!(
        !launch.is_finished(),
        "a quitting app acknowledged the link"
    );
    drop(lock);
    let Instance::Primary(_lock, _) = launch.join().unwrap().unwrap() else {
        panic!("the link was handed to an app that has quit");
    };
    assert!(opened.borrow().is_empty());
}

/// Ctrl+Q and closing the last window save first, and quit only after that.
#[gpui::test]
fn a_link_during_the_save_before_a_quit_opens_after_the_old_process(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let Owner { lock, opened } = owner(fixture.path(), cx);
    let launch = send_link(fixture.path(), OWNER_WAIT);
    std::thread::sleep(SAVE);
    cx.update(quit);
    cx.quit();
    drop(lock);
    let Instance::Primary(_lock, _) = launch.join().unwrap().unwrap() else {
        panic!("the link was handed to an app that has quit");
    };
    assert!(opened.borrow().is_empty());
}

/// The save comes before the quit, and its failure stops the quit.
#[gpui::test]
fn a_link_during_a_stopped_quit_opens_in_the_running_app(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let owner = owner(fixture.path(), cx);
    let launch = send_link(fixture.path(), OWNER_WAIT);
    std::thread::sleep(SAVE);
    assert!(
        !launch.is_finished(),
        "acknowledged while a quit could still follow"
    );
    assert!(matches!(answer(launch, cx).unwrap(), Instance::Forwarded));
    assert_eq!(*owner.opened.borrow(), [Some(LINK.to_owned())]);
}

#[gpui::test]
fn a_save_longer_than_the_wait_ends_with_a_reason(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let owner = owner(fixture.path(), cx);
    cx.update(quit);
    let launch = send_link(fixture.path(), Duration::from_millis(300));
    let Err(error) = launch.join().unwrap() else {
        panic!("a closed owner took the link");
    };
    let error = format!("{error:#}");
    assert!(error.contains("nothing was opened"), "{error}");
    cx.run_until_parked();
    assert!(owner.opened.borrow().is_empty());
}

/// GPUI quits after the last window closes, but work that is already queued
/// on the UI thread runs first.
#[cfg(not(target_os = "macos"))]
#[gpui::test]
fn a_link_after_the_last_window_closed_is_not_taken(cx: &mut TestAppContext) {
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
    let owner = owner(fixture.path(), cx);
    let window = cx.add_window(|_, _| Empty);
    window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    let launch = send_link(fixture.path(), Duration::from_millis(300));
    assert!(answer(launch, cx).is_err(), "a quitting app took the link");
    assert!(owner.opened.borrow().is_empty());
    // Control: the same app with a window takes it.
    cx.add_window(|_, _| Empty);
    let launch = send_link(fixture.path(), OWNER_WAIT);
    assert!(matches!(answer(launch, cx).unwrap(), Instance::Forwarded));
}

/// The update helper starts the new version once the old process has gone. A
/// waiting link must not own the lock then: the new version would hand over to
/// it, and the helper would restore the old version.
#[gpui::test]
fn a_link_during_an_update_restart_opens_in_the_new_version(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path();
    let Owner { lock, opened } = owner(state, cx);
    block_the_quit(cx);
    let launch = send_link(state, OWNER_WAIT);
    cx.update(quit_for_update);
    cx.quit();
    drop(lock);
    assert!(
        matches!(launch.join().unwrap().unwrap(), Instance::Forwarded),
        "the old version became the owner"
    );
    let Ok(Instance::Primary(new, requests)) = connect_reserved(state.into(), intent(), None)
    else {
        panic!("the new version cannot start");
    };
    assert_eq!(requests.try_recv().unwrap().link.as_deref(), Some(LINK));
    assert!(requests.try_recv().is_err());
    assert!(opened.borrow().is_empty());
    // It is opened once, and the next quit is an ordinary one.
    drop(new);
    let Ok(Instance::Primary(_lock, requests)) = connect_reserved(state.into(), intent(), None)
    else {
        panic!("primary expected");
    };
    assert!(requests.try_recv().is_err(), "opened again");
    assert!(!handover::update_announced(state));
}

/// Nobody collected this one in time: no window appears out of nowhere.
#[test]
fn an_old_left_request_is_dropped() {
    let fixture = tempfile::tempdir().unwrap();
    let left = |age: u64| {
        let mut link = intent();
        link.link = Some(LINK.into());
        handover::leave(fixture.path(), &link.request(fixture.path()).unwrap()).unwrap();
        for entry in std::fs::read_dir(fixture.path().join("reader-handover")).unwrap() {
            std::fs::File::options()
                .write(true)
                .open(entry.unwrap().path())
                .unwrap()
                .set_modified(std::time::SystemTime::now() - Duration::from_secs(age))
                .unwrap();
        }
        handover::collect(fixture.path()).len()
    };
    assert_eq!(left(60), 1, "control");
    assert_eq!(left(3600), 0);
    assert_eq!(handover::collect(fixture.path()).len(), 0, "still there");
}

/// The acknowledgement got lost: the same launch asks again.
#[gpui::test]
fn a_repeated_draft_or_link_opens_once(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().to_owned();
    let owner = owner(&state, cx);
    let launch = std::thread::spawn(move || {
        let request = |new_draft, older| {
            let mut intent = intent();
            intent.new_draft = new_draft;
            let mut request = intent.request(&state).unwrap();
            if older {
                request.id = None;
            }
            request
        };
        // An older sender identifies only a draft.
        [(false, false), (true, false), (true, true)]
            .into_iter()
            .map(|(new_draft, older)| request(new_draft, older))
            .flat_map(|mut request| [(); 2].map(|()| forward(&state, &mut request)))
            .filter(|attempt| matches!(attempt, Attempt::Taken))
            .count()
    });
    while !launch.is_finished() {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    cx.run_until_parked();
    assert_eq!(launch.join().unwrap(), 6, "every try is acknowledged");
    assert_eq!(owner.opened.borrow().len(), 3, "each launch opens once");
}
