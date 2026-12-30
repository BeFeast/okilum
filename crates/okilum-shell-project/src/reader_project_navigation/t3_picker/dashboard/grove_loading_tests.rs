//! #4233: a card of the vault's Пульт says «nothing» only after a completed
//! read without rows; loading, a failed read and a refresh look different.
use super::test_host::{make_entry, make_thread, TestHost};
use super::*;
use ::core::prelude::v1::test;
use gpui::{TestAppContext, VisualTestContext};
use okilum_core::Changes;

pub(super) const LOG: &str = "state/dev/demo/ops/items/2026-12.jsonl";
const CARDS: [&str; 3] = ["Нужно от меня", "В работе", "Сделано сегодня"];
const STATES: [&str; 4] = ["loading", "empty", "failed", "rows"];

pub(super) fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// One open question and one result, both from now.
pub(super) fn write_items(root: &Path) {
    let at = chrono::Local::now().to_rfc3339();
    let line = |id: &str, kind: &str, topic: &str| {
        serde_json::json!({
            "schema": "control-plane-items/v1", "id": id, "rev": 1, "at": at,
            "project": "demo", "topic": {"id": topic}, "kind": kind,
            "status": "open", "blocking": false, "title": "Synthetic?",
            "reply": {"kind": "t3_thread", "env": "local", "thread_id": "t"}
        })
        .to_string()
    };
    let log = [
        line("01M90DWJ0000000000000000A1", "question", "demo/t-ask"),
        line("01M90DWJ0000000000000000A2", "result", "demo/t-done"),
    ];
    write(root, LOG, &log.join("\n"));
}

/// A log over the size cap is refused, on every platform and for any user.
pub(super) fn make_unreadable(root: &Path) {
    write(root, LOG, "");
    std::fs::File::options()
        .write(true)
        .open(root.join(LOG))
        .unwrap()
        .set_len(okilum_core::control_plane::MAX_LOG_BYTES + 1)
        .unwrap();
}

pub(super) fn changed(path: &str) -> Changes {
    Changes {
        changed: [path.to_owned()].into(),
        ..Default::default()
    }
}

/// The Пульт of `root`, before any of its reads has finished.
pub(super) fn open<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
) -> (Entity<TestHost>, &'a mut VisualTestContext) {
    cx.update(reader_features::enable_test_modules);
    cx.update(crate::test_init);
    let root = root.to_path_buf();
    let (view, cx) = cx.add_window_view(|window, _| {
        let mut host = TestHost::new(root.clone(), window.window_handle());
        let mut entry = make_entry(&root, "vault", "vault", "", None);
        entry.vault_folder = Some(root.clone());
        host.navigation.t3.entries = vec![entry];
        host.navigation.t3.active_id = Some("vault".into());
        host.content = Some(Box::new(|host, cx| {
            let entry = host.navigation.t3.active_entry().unwrap();
            let cards = grove::cards(host, entry, cx);
            v_flex()
                .w(px(800.))
                .children(cards.first)
                .children(cards.rest)
                .into_any_element()
        }));
        host
    });
    view.update(cx, |host, cx| sync_t3_dashboard_vault(host, None, cx));
    (view, cx)
}

/// What each card shows now, without letting a background read finish.
pub(super) fn shown(view: &Entity<TestHost>, cx: &mut VisualTestContext) -> [Vec<&'static str>; 3] {
    cx.update(|window, cx| {
        view.update(cx, |_, cx| cx.notify());
        window.refresh();
        window.draw(cx).clear(cx);
    });
    CARDS.map(|card| {
        STATES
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

#[gpui::test]
async fn grove4233_cards_load_before_they_say_nothing(cx: &mut TestAppContext) {
    let vault = tempfile::tempdir().unwrap();
    write(vault.path(), "@Index.md", "# Demo");
    let (view, cx) = open(cx, vault.path());
    assert_eq!(shown(&view, cx), all("loading"));
    cx.run_until_parked();
    assert_eq!(shown(&view, cx), all("empty"));
}

#[gpui::test]
async fn grove4233_first_rows_do_not_move_the_next_card(cx: &mut TestAppContext) {
    let vault = tempfile::tempdir().unwrap();
    write_items(vault.path());
    let (view, cx) = open(cx, vault.path());
    assert_eq!(shown(&view, cx), all("loading"));
    let loading = cx.debug_bounds("Нужно от меня: loading").unwrap();
    cx.run_until_parked();
    assert_eq!(
        shown(&view, cx),
        [vec!["rows"], vec!["empty"], vec!["rows"]]
    );
    let rows = cx.debug_bounds("Нужно от меня: rows").unwrap();
    assert_eq!(rows.top(), loading.top());
    let moved = f32::from(rows.size.height - loading.size.height).abs();
    assert!(moved <= 6., "{loading:?} -> {rows:?}");
}

#[gpui::test]
async fn grove4233_a_failed_read_is_not_nothing(cx: &mut TestAppContext) {
    let vault = tempfile::tempdir().unwrap();
    make_unreadable(vault.path());
    let (view, cx) = open(cx, vault.path());
    cx.run_until_parked();
    // «Нужно от меня» names the unreadable log in a row.
    assert_eq!(
        shown(&view, cx),
        [vec!["rows"], vec!["failed"], vec!["failed"]]
    );
}

#[gpui::test]
async fn grove4233_a_missing_vault_is_a_failed_read(cx: &mut TestAppContext) {
    let vault = tempfile::tempdir().unwrap();
    let (view, cx) = open(cx, &vault.path().join("unmounted"));
    cx.run_until_parked();
    assert_eq!(
        shown(&view, cx),
        [vec!["rows"], vec!["failed"], vec!["failed"]]
    );
}

#[gpui::test]
async fn grove4233_a_refresh_keeps_the_rows(cx: &mut TestAppContext) {
    let vault = tempfile::tempdir().unwrap();
    write_items(vault.path());
    let (view, cx) = open(cx, vault.path());
    cx.run_until_parked();
    let rows = [vec!["rows"], vec!["empty"], vec!["rows"]];
    assert_eq!(shown(&view, cx), rows);

    let refresh = |cx: &mut VisualTestContext| {
        view.update(cx, |host, cx| {
            sync_t3_dashboard_vault(host, Some(&changed(LOG)), cx)
        });
    };
    refresh(cx);
    assert_eq!(shown(&view, cx), rows, "while the logs are read again");
    cx.run_until_parked();
    assert_eq!(shown(&view, cx), rows);

    // The refresh cannot read the log: the rows stay, the failure is named.
    make_unreadable(vault.path());
    refresh(cx);
    cx.run_until_parked();
    assert_eq!(
        shown(&view, cx),
        [vec!["rows"], vec!["failed"], vec!["rows"]]
    );
    view.update(cx, |host, _| {
        let fold = host
            .navigation
            .t3
            .dashboard
            .vault_blocks
            .control_plane
            .as_ref();
        assert_eq!(fold.unwrap().items().count(), 2);
        assert!(fold.unwrap().has_unread_logs());
    });

    // Read again and really empty: only now «nothing».
    std::fs::remove_file(vault.path().join(LOG)).unwrap();
    refresh(cx);
    cx.run_until_parked();
    assert_eq!(shown(&view, cx), all("empty"));
}

#[gpui::test]
async fn grove4233_t3_sessions_and_the_queue_count_as_sources(cx: &mut TestAppContext) {
    let vault = tempfile::tempdir().unwrap();
    let (view, cx) = open(cx, vault.path());
    cx.run_until_parked();

    // T3 is connecting: its sessions may still need an answer.
    view.update(cx, |host, _| {
        host.navigation.t3.worker = Some(Task::ready(()));
        host.navigation.t3.origin = Some("https://t3.example.org".into());
    });
    assert_eq!(shown(&view, cx), all("loading"));
    view.update(cx, |host, _| host.navigation.t3.threads_failed = true);
    assert_eq!(shown(&view, cx), all("failed"));
    // No T3 connection is chosen: there are no sessions to read.
    view.update(cx, |host, _| host.navigation.t3.origin = None);
    assert_eq!(shown(&view, cx), all("empty"));
    view.update(cx, |host, _| {
        let t3 = &mut host.navigation.t3;
        t3.origin = Some("https://t3.example.org".into());
        t3.threads_failed = false;
        t3.threads_read = true;
        let mut thread = make_thread("t-live", "vault");
        thread.status = "running".into();
        t3.threads.insert(thread.id.clone(), thread);
    });
    let live = [vec!["empty"], vec!["rows"], vec!["empty"]];
    assert_eq!(shown(&view, cx), live);

    // A reconnect keeps the sessions and what was read from the vault.
    view.update(cx, |host, _| host.navigation.t3.stop_for_reconnect());
    assert_eq!(shown(&view, cx), live);

    // An unreadable Launch queue is named, not «no tasks».
    view.update(cx, |host, _| host.navigation.t3.threads.clear());
    let state = okilum_core::project_template::STATE_PATH;
    write(vault.path(), state, "{");
    view.update(cx, |host, cx| {
        sync_t3_dashboard_vault(host, Some(&changed(state)), cx)
    });
    cx.run_until_parked();
    assert_eq!(
        shown(&view, cx),
        [vec!["empty"], vec!["rows"], vec!["empty"]]
    );
    assert!(cx.debug_bounds("grove-queue-error").is_some());
}
