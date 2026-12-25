//! #4233 on one project's Пульт: its cards say «nothing» only after a completed
//! read without rows; loading, a failed read and a refresh look different.
use super::grove_loading_tests::{changed, make_unreadable, write, write_items, LOG};
use super::test_host::{make_entry, make_thread, TestHost};
use super::*;
use ::core::prelude::v1::test;
use gpui::{TestAppContext, VisualTestContext};

const QUESTIONS: &str = "state/dev/demo/ops/oleg-questions.md";
const WAITING_ROW: &str = "t3-topic-waiting-0";
const DONE_ROW: &str = "t3-topic-done-0";

/// The Пульт of `state/dev/demo`, before any of its reads has finished.
pub(super) fn open<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
) -> (Entity<TestHost>, &'a mut VisualTestContext) {
    cx.update(reader_features::enable_test_modules);
    cx.update(crate::test_init);
    let root = root.to_path_buf();
    let (view, cx) = cx.add_window_view(|window, _| {
        let mut host = TestHost::new(root.clone(), window.window_handle());
        host.navigation.t3.entries =
            vec![make_entry(&root, "demo", "demo", "state/dev/demo", None)];
        host.navigation.t3.active_id = Some("demo".into());
        host.content = Some(Box::new(|host, cx| {
            let entry = host.navigation.t3.active_entry().unwrap();
            v_flex()
                .w(px(800.))
                .children(project_cards(host, entry, cx))
                .into_any_element()
        }));
        host
    });
    view.update(cx, |host, cx| sync_t3_dashboard_vault(host, None, cx));
    (view, cx)
}

/// What «Waiting for you», «Done today» and «Notes» say about their rows now,
/// without letting a background read finish. Empty when they only list rows.
pub(super) fn shown(view: &Entity<TestHost>, cx: &mut VisualTestContext) -> [Vec<&'static str>; 3] {
    cx.update(|window, cx| {
        view.update(cx, |_, cx| cx.notify());
        window.refresh();
        window.draw(cx).clear(cx);
    });
    ["Waiting for you", "Done today", "Notes"].map(|card| {
        ["loading", "failed", "empty"]
            .into_iter()
            .filter(|state| {
                let selector: &'static str = format!("{card}: {state}").leak();
                cx.debug_bounds(selector).is_some()
            })
            .collect()
    })
}

fn all(state: &'static str) -> [Vec<&'static str>; 3] {
    [vec![state], vec![state], vec![state]]
}

fn refresh(view: &Entity<TestHost>, path: &str, cx: &mut VisualTestContext) {
    view.update(cx, |host, cx| {
        sync_t3_dashboard_vault(host, Some(&changed(path)), cx)
    });
}

#[gpui::test]
async fn project4233_cards_load_before_they_say_nothing(cx: &mut TestAppContext) {
    let vault = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(vault.path().join("state/dev/demo")).unwrap();
    let (view, cx) = open(cx, vault.path());
    assert_eq!(shown(&view, cx), all("loading"));
    cx.run_until_parked();
    assert_eq!(shown(&view, cx), all("empty"));
}

#[gpui::test]
async fn project4233_a_missing_vault_is_a_failed_read(cx: &mut TestAppContext) {
    let vault = tempfile::tempdir().unwrap();
    let (view, cx) = open(cx, &vault.path().join("unmounted"));
    cx.run_until_parked();
    // «Waiting for you» names what could not be read in a row.
    assert_eq!(shown(&view, cx), [vec![], vec!["failed"], vec!["failed"]]);
}

#[gpui::test]
async fn project4233_an_unreadable_log_is_not_nothing(cx: &mut TestAppContext) {
    let vault = tempfile::tempdir().unwrap();
    make_unreadable(vault.path());
    let (view, cx) = open(cx, vault.path());
    cx.run_until_parked();
    // The folder itself was read, and it has no notes.
    assert_eq!(shown(&view, cx), [vec![], vec!["failed"], vec!["empty"]]);
}

#[gpui::test]
async fn project4233_a_refresh_keeps_the_rows(cx: &mut TestAppContext) {
    let vault = tempfile::tempdir().unwrap();
    write_items(vault.path());
    let (view, cx) = open(cx, vault.path());
    cx.run_until_parked();
    let rows = |cx: &mut VisualTestContext| {
        cx.debug_bounds(WAITING_ROW).is_some() && cx.debug_bounds(DONE_ROW).is_some()
    };
    let only_rows: [Vec<&str>; 3] = [vec![], vec![], vec![]];
    assert_eq!(shown(&view, cx), only_rows);
    assert!(rows(cx));

    refresh(&view, LOG, cx);
    assert_eq!(shown(&view, cx), only_rows, "while the logs are read again");
    assert!(rows(cx));
    cx.run_until_parked();
    assert_eq!(shown(&view, cx), only_rows);

    // The refresh cannot read the log: the rows stay, the failure is named.
    make_unreadable(vault.path());
    refresh(&view, LOG, cx);
    cx.run_until_parked();
    assert_eq!(shown(&view, cx), [vec![], vec!["failed"], vec![]]);
    assert!(rows(cx));

    // Read again and really empty: only now «nothing».
    std::fs::remove_file(vault.path().join(LOG)).unwrap();
    refresh(&view, LOG, cx);
    cx.run_until_parked();
    assert_eq!(shown(&view, cx), all("empty"));
    assert!(!rows(cx));
}

#[gpui::test]
async fn project4233_unreadable_questions_are_not_nothing(cx: &mut TestAppContext) {
    let vault = tempfile::tempdir().unwrap();
    // Not UTF-8, which is refused on every platform and for any user.
    let break_questions = || std::fs::write(vault.path().join(QUESTIONS), [0xff, 0xfe]).unwrap();
    write(vault.path(), QUESTIONS, "");
    break_questions();
    let (view, cx) = open(cx, vault.path());
    cx.run_until_parked();
    assert_eq!(shown(&view, cx)[0], ["failed"]);

    write(vault.path(), QUESTIONS, "## Open\n- Choose a colour.\n");
    refresh(&view, QUESTIONS, cx);
    cx.run_until_parked();
    assert!(shown(&view, cx)[0].is_empty());

    // The next read fails: the question stays, next to the failure.
    break_questions();
    refresh(&view, QUESTIONS, cx);
    cx.run_until_parked();
    assert_eq!(shown(&view, cx)[0], ["failed"]);
    view.update(cx, |host, _| {
        let questions = host.navigation.t3.dashboard.vault_blocks.questions.as_ref();
        assert_eq!(questions.unwrap().items, ["Choose a colour."]);
    });

    std::fs::remove_file(vault.path().join(QUESTIONS)).unwrap();
    refresh(&view, QUESTIONS, cx);
    cx.run_until_parked();
    assert_eq!(shown(&view, cx)[0], ["empty"]);
}

#[gpui::test]
async fn project4233_t3_threads_count_as_a_source(cx: &mut TestAppContext) {
    let vault = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(vault.path().join("state/dev/demo")).unwrap();
    let (view, cx) = open(cx, vault.path());
    cx.run_until_parked();

    // T3 is connecting: a thread may still need an answer.
    view.update(cx, |host, _| {
        host.navigation.t3.worker = Some(Task::ready(()));
        host.navigation.t3.origin = Some("https://t3.example.org".into());
    });
    let notes = vec!["empty"];
    let both = |state| [vec![state], vec![state], notes.clone()];
    assert_eq!(shown(&view, cx), both("loading"));
    view.update(cx, |host, _| host.navigation.t3.threads_failed = true);
    assert_eq!(shown(&view, cx), both("failed"));
    // No T3 connection is chosen: there are no threads to read.
    view.update(cx, |host, _| host.navigation.t3.origin = None);
    assert_eq!(shown(&view, cx), both("empty"));

    // A reconnect keeps the threads that were read.
    view.update(cx, |host, _| {
        let t3 = &mut host.navigation.t3;
        t3.origin = Some("https://t3.example.org".into());
        t3.threads_failed = false;
        t3.threads_read = true;
        let mut thread = make_thread("t-ask", "demo");
        thread.status = "waiting".into();
        thread.has_pending_user_input = true;
        t3.threads.insert(thread.id.clone(), thread);
    });
    let asked = [vec![], vec!["empty"], notes.clone()];
    assert_eq!(shown(&view, cx), asked);
    view.update(cx, |host, _| host.navigation.t3.stop_for_reconnect());
    assert_eq!(shown(&view, cx), asked);
}
