use super::*;
use crate::control_plane::{fold_logs, ITEMS_SCHEMA};

/// The overseer's real Apertune lines of 2026-12-04 (the verify fixture vault),
/// one folder of its own and one shared folder.
const OWN: &str = include_str!(
    "../../../../tests/fixtures/verify-control-plane/state/dev/apertune/ops/items/2026-12.jsonl"
);
const SHARED: &str = include_str!(
    "../../../../tests/fixtures/verify-control-plane/state/ai/second-brain-v3/ops/items/2026-12.jsonl"
);
const OWN_PATH: &str = "state/dev/apertune/ops/items/2026-12.jsonl";
const SHARED_PATH: &str = "state/ai/second-brain-v3/ops/items/2026-12.jsonl";

fn real() -> Fold {
    fold_logs([(OWN_PATH, OWN.as_bytes()), (SHARED_PATH, SHARED.as_bytes())])
}

fn ids<'a>(entries: &[Entry<'a>]) -> Vec<&'a str> {
    entries
        .iter()
        .map(|entry| entry.item.item.id.as_str())
        .collect()
}

#[test]
fn folder_keeps_its_own_projects_and_items_filed_elsewhere() {
    let other = serde_json::json!({
        "schema": ITEMS_SCHEMA, "id": "01M90DWJ0000000000000000ZZ", "rev": 1,
        "at": "2026-12-04T12:00:00Z", "project": "halenote",
        "topic": {"id": "halenote/t-x"}, "kind": "result", "status": "open",
        "blocking": false, "title": "other project",
    })
    .to_string();
    let mut fold = fold_logs([
        (OWN_PATH, OWN.as_bytes()),
        (SHARED_PATH, SHARED.as_bytes()),
        (
            "state/ai/second-brain-v3/ops/items/2026-11.jsonl",
            other.as_bytes(),
        ),
    ]);
    assert!(fold.problems.is_empty(), "{:?}", fold.problems);
    let keys = folder_projects(&fold, Path::new("state/dev/apertune")).unwrap();
    assert_eq!(keys.into_iter().collect::<Vec<_>>(), ["apertune"]);
    assert!(folder_projects(&fold, Path::new("")).is_none());
    retain_folder(&mut fold, Path::new("state/dev/apertune"));
    // Both revisions filed in the shared folder stay with Apertune.
    assert_eq!(fold.items().count(), 6);
    assert!(fold.items().all(|item| item.item.project == "apertune"));
}

#[test]
fn folder_named_differently_from_its_project_key_keeps_its_logs() {
    let line = serde_json::json!({
        "schema": ITEMS_SCHEMA, "id": "01M90DWJ0000000000000000ZZ", "rev": 1,
        "at": "2026-12-04T12:00:00Z", "project": "scribe",
        "topic": {"id": "scribe/t-x"}, "kind": "result", "status": "open",
        "blocking": false, "title": "scribe result",
    })
    .to_string();
    let mut fold = fold_logs([(
        "state/dev/scribe-service/ops/items/2026-12.jsonl",
        line.as_bytes(),
    )]);
    retain_folder(&mut fold, Path::new("state/dev/scribe-service"));
    assert_eq!(fold.items().count(), 1);
}

#[test]
fn topic_column_puts_same_topic_corrections_under_the_item() {
    let fold = real();
    let entries = topic_entries(&fold, "apertune/issue-2");
    // Ordered by the winning revision's time. 01M90GJZ… corrects 01M90F92…
    // in the same topic, so it is shown under it, not at its own place.
    assert_eq!(
        ids(&entries),
        [
            "01M90DWH8TFG13P2SHE3M7SXWV",
            "01M90DTXWMW3DK62M6CTNY22HW",
            "01M90F921KDEZK3QDGYHZMA53S",
        ]
    );
    let katana = &entries[1];
    assert!(is_superseded(katana.item));
    // Its correction lives in the manager topic.
    assert_eq!(katana.corrections.len(), 1);
    assert_eq!(
        katana.corrections[0].item.item.id,
        "01M90HBNV6SGZ9Q6QX78BN5KQ6"
    );
    assert_eq!(
        katana.corrections[0]
            .other_topic
            .map(|topic| topic.id.as_str()),
        Some("apertune/t-apertune-manager")
    );
    let guitar = &entries[2];
    assert!(is_superseded(guitar.item));
    assert_eq!(guitar.corrections.len(), 1);
    assert_eq!(
        guitar.corrections[0].item.item.id,
        "01M90GJZCVZQ4ZH8DDJ0W3WFR4"
    );
    assert!(guitar.corrections[0].other_topic.is_none());
    // Revision 3 marks the correction itself superseded.
    assert!(is_superseded(guitar.corrections[0].item));
    assert!(!is_superseded(entries[0].item));

    let manager = topic_entries(&fold, "apertune/t-apertune-manager");
    let live = manager
        .iter()
        .find(|entry| entry.item.item.id == "01M90HBNV6SGZ9Q6QX78BN5KQ6")
        .unwrap();
    assert_eq!(
        live.corrects_elsewhere.map(|item| item.item.id.as_str()),
        Some("01M90DTXWMW3DK62M6CTNY22HW")
    );
    assert!(topic_entries(&fold, "apertune/none").is_empty());
}

#[test]
fn waiting_lists_blocking_topics_and_done_today_lists_results() {
    let fold = real();
    let waiting = waiting_topics(&fold);
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].topic.id, "apertune/t-apertune-manager");
    assert_eq!((waiting[0].waiting, waiting[0].blocking), (1, 1));
    assert_eq!(waiting[0].latest.item.id, "01M90HBNV6SGZ9Q6QX78BN5KQ6");

    let day = NaiveDate::from_ymd_opt(2026, 12, 4).unwrap();
    let done = done_today(&fold, day, &chrono::Utc);
    assert_eq!(
        done.iter()
            .map(|row| row.topic.id.as_str())
            .collect::<Vec<_>>(),
        ["apertune/issue-2", "apertune/t-apertune-manager"]
    );
    // Both results were written `resolved` (rev 2): they are still today's
    // outcomes (#4147).
    assert!(done
        .iter()
        .all(|row| row.latest.item.status == Status::Resolved && row.unanswered.is_empty()));
    assert!(done_today(&fold, day.succ_opt().unwrap(), &chrono::Utc).is_empty());
    assert_eq!(
        recent_topics(&fold)
            .iter()
            .map(|topic| topic.id.as_str())
            .collect::<Vec<_>>(),
        ["apertune/issue-2", "apertune/t-apertune-manager"]
    );
}

#[test]
fn repeated_question_shows_the_earlier_answer() {
    let line = |id: &str, at: &str, answer: Option<&str>| {
        serde_json::json!({
            "schema": ITEMS_SCHEMA, "id": id, "rev": 1, "at": at, "project": "p",
            "topic": {"id": "p/t"}, "kind": "question",
            "status": if answer.is_some() { "answered" } else { "open" },
            "blocking": false, "title": "Merge #12?", "dedupe_key": "p/merge-12",
            "answer": answer.map(|text| serde_json::json!({
                "text": text, "at": at, "via": "okilum", "operation_id": "op-1",
            })),
        })
        .to_string()
    };
    let log = [
        line(
            "01M90DWJ0000000000000000A1",
            "2026-12-01T10:00:00Z",
            Some("Yes, merge."),
        ),
        line("01M90DWJ0000000000000000A2", "2026-12-04T10:00:00Z", None),
    ]
    .join("\n");
    let fold = fold_logs([("p/ops/items/2026-12.jsonl", log.as_bytes())]);
    let entries = topic_entries(&fold, "p/t");
    assert!(entries[0].earlier_answer.is_none());
    let earlier = entries[1].earlier_answer.unwrap();
    assert_eq!(
        earlier.item.answer.as_ref().unwrap().text.as_deref(),
        Some("Yes, merge.")
    );
}

#[test]
fn parses_topic_links_and_vault_redirects() {
    assert_eq!(
        parse_topic_link("okilum://control-plane?v=1&topic=apertune%2Fissue-2"),
        Some(Ok("apertune/issue-2".into()))
    );
    assert_eq!(
        parse_topic_link("OKILUM://Control-Plane?topic=a%2Fb&v=1&x=y"),
        Some(Ok("a/b".into()))
    );
    assert!(parse_topic_link("okilum://control-plane?v=2&topic=a")
        .unwrap()
        .is_err());
    assert!(parse_topic_link("okilum://control-plane?v=1")
        .unwrap()
        .is_err());
    assert!(
        parse_topic_link("okilum://control-plane?v=1&topic=a&topic=b")
            .unwrap()
            .is_err()
    );
    assert!(parse_topic_link("okilum://v/grove/a.md").is_none());
    assert!(parse_topic_link("https://control-plane/?v=1&topic=a").is_none());
    assert_eq!(topic_project("apertune/issue-2"), "apertune");

    assert_eq!(
        okilum_link("https://oklb.uk/okl/v/grove/state/a.md?vault_id=x").as_deref(),
        Some("okilum://v/grove/state/a.md?vault_id=x")
    );
    assert_eq!(
        okilum_link("okilum://control-plane?v=1&topic=a").as_deref(),
        Some("okilum://control-plane?v=1&topic=a")
    );
    assert!(okilum_link("https://oklb.uk/mighty-heron-7853").is_none());
    assert!(okilum_link("https://git.oklabs.uk/BeFeast/apertune/issues/2").is_none());
}

#[test]
fn ask_draft_tags_the_topic_and_quotes_the_last_five_open_items() {
    let fold = real();
    let draft = ask_draft(&fold, "apertune/t-apertune-manager", "op-1").unwrap();
    assert!(draft.starts_with("[topic:apertune/t-apertune-manager item:— op:op-1]\n"));
    // The resolved result is left out; the open blocking question stays.
    assert!(draft.contains("- question, blocking: Настроить живую гитару"));
    assert!(draft.contains("(item:01M90HBNV6SGZ9Q6QX78BN5KQ6)"));
    assert!(!draft.contains("01M90DWH8TFG13P2SH"));
    assert!(draft.ends_with("\nMy question:\n"));
    // Every item of issue-2 is resolved or superseded.
    let closed = ask_draft(&fold, "apertune/issue-2", "op-2").unwrap();
    assert!(closed.contains("(no open items)"));
    assert!(!closed.contains("item:01"));
    assert!(ask_draft(&fold, "apertune/none", "op-3").is_none());

    let log = (1..=7)
        .map(|n| {
            serde_json::json!({
                "schema": ITEMS_SCHEMA, "id": format!("01M90DWJ00000000000000000{n}"), "rev": 1,
                "at": format!("2026-12-04T10:0{n}:00Z"), "project": "p",
                "topic": {"id": "p/t"}, "kind": "question", "status": "open",
                "blocking": false, "title": format!("Question {n}"),
            })
            .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n");
    let fold = fold_logs([("p/ops/items/2026-12.jsonl", log.as_bytes())]);
    let draft = ask_draft(&fold, "p/t", "op").unwrap();
    let quoted: Vec<_> = draft
        .lines()
        .filter(|line| line.starts_with("- "))
        .collect();
    assert_eq!(quoted.len(), ASK_CONTEXT_ITEMS);
    assert!(quoted[0].contains("Question 3") && quoted[4].contains("Question 7"));
}

#[test]
fn actionable_waiting_filters_status_notices_and_non_actionable_items() {
    let lines = [
        // Blocking decision with reply target -> actionable.
        serde_json::json!({
            "schema": ITEMS_SCHEMA, "id": "01M90DWJ0000000000000000B1", "rev": 1,
            "at": "2026-12-17T09:00:00Z", "project": "homelab",
            "topic": {"id": "homelab/t-restart", "title": "Restart service"},
            "kind": "decision", "status": "open", "blocking": true,
            "title": "Restart service or stop stuck thread",
            "reply": {"kind": "t3_thread", "env": "local", "thread_id": "t-1"},
        }),
        // Status notice -> filtered out of actionable AND in_progress.
        serde_json::json!({
            "schema": ITEMS_SCHEMA, "id": "01M90DWJ0000000000000000B2", "rev": 1,
            "at": "2026-12-17T09:05:00Z", "project": "okilum",
            "topic": {"id": "okilum/t-notice", "title": "Assistant notice"},
            "kind": "question", "status": "open", "blocking": false,
            "title": "Ответ Ассистенту: okilum/issue-166, решение Олега записано.",
            "reply": {"kind": "t3_thread", "env": "local", "thread_id": "t-2"},
        }),
        // Non-blocking question with reply target -> actionable.
        serde_json::json!({
            "schema": ITEMS_SCHEMA, "id": "01M90DWJ0000000000000000B3", "rev": 1,
            "at": "2026-12-17T09:10:00Z", "project": "toroid",
            "topic": {"id": "toroid/issue-1", "title": "Publish scope"},
            "kind": "question", "status": "open", "blocking": false,
            "title": "OVERSEER: blocked-oleg Choose what to publish",
            "body_md": "Publish the docs only, or the docs and the demo?",
            "reply": {"kind": "t3_thread", "env": "local", "thread_id": "t-3"},
        }),
        // Non-blocking question with no reply target and no options -> in_progress, not actionable.
        serde_json::json!({
            "schema": ITEMS_SCHEMA, "id": "01M90DWJ0000000000000000B4", "rev": 1,
            "at": "2026-12-17T09:15:00Z", "project": "ceramics",
            "topic": {"id": "ceramics/t-note", "title": "Kiln check"},
            "kind": "question", "status": "open", "blocking": false,
            "title": "Follow up on kiln temperature",
            "reply": {"kind": "none"},
        }),
        // Non-blocking open incident (unclosed commitment after session end) -> in_progress, not actionable.
        serde_json::json!({
            "schema": ITEMS_SCHEMA, "id": "01M90DWJ0000000000000000B5", "rev": 1,
            "at": "2026-12-17T09:20:00Z", "project": "ok-player",
            "topic": {"id": "ok-player/t-proof", "title": "PR merge"},
            "kind": "incident", "status": "open", "blocking": false,
            "title": "PROOF не выполнен к сроку: pr-merged demo/repo#12",
            "reply": {"kind": "t3_thread", "env": "local", "thread_id": "t-5"},
        }),
        // Overseer -> Assistant notice -> filtered out everywhere.
        serde_json::json!({
            "schema": ITEMS_SCHEMA, "id": "01M90DWJ0000000000000000B6", "rev": 1,
            "at": "2026-12-17T09:25:00Z", "project": "grove",
            "topic": {"id": "grove/t-sync", "title": "Sync"},
            "kind": "question", "status": "open", "blocking": false,
            "title": "Overseer → Ассистент: направление записано.",
            "reply": {"kind": "t3_thread", "env": "local", "thread_id": "t-6"},
        }),
    ]
    .into_iter()
    .map(|line| line.to_string())
    .collect::<Vec<_>>()
    .join("\n");

    let fold = fold_logs([("ops/items/2026-12.jsonl", lines.as_bytes())]);
    let actionable: Vec<_> = actionable_waiting_topics(&fold)
        .into_iter()
        .map(|row| row.topic.id.as_str())
        .collect();
    assert_eq!(actionable, ["homelab/t-restart", "toroid/issue-1"]);

    let in_progress: Vec<_> = in_progress_topics(&fold)
        .into_iter()
        .map(|row| row.topic.id.as_str())
        .collect();
    assert_eq!(in_progress, ["ok-player/t-proof", "ceramics/t-note"]);

    assert_eq!(
        clean_display_title("OVERSEER: blocked-oleg Choose what to publish"),
        "Choose what to publish"
    );
    assert!(is_bounce_link(
        "okilum://control-plane?v=1&topic=homelab%2Ft-restart"
    ));
    assert!(is_bounce_link("t3-thread://v2/env-1/thread-1"));
    assert!(!is_bounce_link("https://example.com/pr/1"));
}

/// #3993: an open, non-blocking `question` with no options whose title and body
/// ask nothing (a manager's acknowledgement) is not «Waiting for you»; one that
/// asks (`?`), offers options or blocks still is.
#[test]
fn declarative_non_blocking_question_without_options_is_not_actionable() {
    let item = |id: &str, topic: &str, blocking: bool, title: &str, body: &str, options| {
        serde_json::json!({
            "schema": ITEMS_SCHEMA, "id": id, "rev": 1,
            "at": "2026-12-17T10:00:00Z", "project": "ok-player",
            "topic": {"id": topic, "title": topic},
            "kind": "question", "status": "open", "blocking": blocking,
            "title": title, "body_md": body, "options": options,
            "reply": {"kind": "t3_thread", "env": "local", "thread_id": "t-q"},
        })
        .to_string()
    };
    let none = serde_json::json!([]);
    let lines = [
        item(
            "01M90DWJ0000000000000000Q1",
            "ok-player/ack",
            false,
            "Принял поручение по подтягиванию Linux GTK до паритета",
            "Беру в работу, отчитаюсь результатом.",
            none.clone(),
        ),
        item(
            "01M90DWJ0000000000000000Q2",
            "ok-player/asks-title",
            false,
            "Выпускать Linux beta сегодня?",
            "",
            none.clone(),
        ),
        item(
            "01M90DWJ0000000000000000Q3",
            "ok-player/asks-body",
            false,
            "Linux beta",
            "Выпускать сегодня или ждать GTK?",
            none.clone(),
        ),
        item(
            "01M90DWJ0000000000000000Q4",
            "ok-player/options",
            false,
            "Linux beta channel",
            "",
            serde_json::json!([{"key": "a", "label": "Beta"}, {"key": "b", "label": "Stable"}]),
        ),
        item(
            "01M90DWJ0000000000000000Q5",
            "ok-player/blocking",
            true,
            "Linux beta blocked on signing",
            "",
            none,
        ),
    ]
    .join("\n");
    let fold = fold_logs([(
        "state/dev/ok-player/ops/items/2026-12.jsonl",
        lines.as_bytes(),
    )]);
    let mut actionable: Vec<_> = actionable_waiting_topics(&fold)
        .into_iter()
        .map(|row| row.topic.id.as_str())
        .collect();
    actionable.sort_unstable();
    assert_eq!(
        actionable,
        [
            "ok-player/asks-body",
            "ok-player/asks-title",
            "ok-player/blocking",
            "ok-player/options"
        ]
    );
    let in_progress: Vec<_> = in_progress_topics(&fold)
        .into_iter()
        .map(|row| row.topic.id.as_str())
        .collect();
    assert_eq!(in_progress, ["ok-player/ack"]);
    assert!(recent_topics(&fold).iter().any(|t| t.id == "ok-player/ack"));
}

#[test]
fn superseded_revision_never_appears_in_active_sections() {
    let log = [
        serde_json::json!({
            "schema": ITEMS_SCHEMA, "id": "01M90DWJ0000000000000000S1", "rev": 1,
            "at": "2026-12-04T10:00:00Z", "project": "homelab",
            "topic": {"id": "homelab/t-old-1", "title": "Old blocking item"},
            "kind": "decision", "status": "open", "blocking": true,
            "title": "Dismissed item from 04.12",
            "reply": {"kind": "t3_thread", "env": "local", "thread_id": "t-s1"},
        }),
        serde_json::json!({
            "schema": ITEMS_SCHEMA, "id": "01M90DWJ0000000000000000S1", "rev": 2,
            "at": "2026-12-17T10:00:00Z", "project": "homelab",
            "topic": {"id": "homelab/t-old-1", "title": "Old blocking item"},
            "kind": "decision", "status": "superseded", "blocking": true,
            "title": "Dismissed item from 04.12",
            "reply": {"kind": "t3_thread", "env": "local", "thread_id": "t-s1"},
        }),
        serde_json::json!({
            "schema": ITEMS_SCHEMA, "id": "01M90DWJ0000000000000000S2", "rev": 1,
            "at": "2026-12-14T10:00:00Z", "project": "ok-player",
            "topic": {"id": "ok-player/t-old-2", "title": "Old incident"},
            "kind": "incident", "status": "open", "blocking": false,
            "title": "Dismissed item from 14.12",
            "reply": {"kind": "t3_thread", "env": "local", "thread_id": "t-s2"},
        }),
        serde_json::json!({
            "schema": ITEMS_SCHEMA, "id": "01M90DWJ0000000000000000S2", "rev": 2,
            "at": "2026-12-17T10:05:00Z", "project": "ok-player",
            "topic": {"id": "ok-player/t-old-2", "title": "Old incident"},
            "kind": "incident", "status": "superseded", "blocking": false,
            "title": "Dismissed item from 14.12",
            "reply": {"kind": "t3_thread", "env": "local", "thread_id": "t-s2"},
        }),
    ]
    .into_iter()
    .map(|line| line.to_string())
    .collect::<Vec<_>>()
    .join("\n");

    let fold = fold_logs([("ops/items/2026-12.jsonl", log.as_bytes())]);
    assert!(waiting_topics(&fold).is_empty());
    assert!(actionable_waiting_topics(&fold).is_empty());
    assert!(in_progress_topics(&fold).is_empty());
}

#[test]
fn grove3582_first_screen_freshness_and_age() {
    let now = parse_at("2026-12-18T15:41:00+02:00").unwrap();
    // Oleg's 18.12 screen: a blocker from 5 December is not fresh, a decision
    // from this morning is.
    assert!(!is_fresh("2026-12-05T05:54:00Z", now));
    assert!(is_fresh("2026-12-18T00:21:00Z", now));
    assert!(is_fresh("2026-12-16T14:00:00Z", now));
    assert!(!is_fresh("2026-12-16T13:00:00Z", now));
    // A bad or future clock never hides an item.
    assert!(is_fresh("not a time", now));
    assert!(is_fresh("2026-12-19T00:00:00Z", now));
    assert_eq!(
        short_age("2026-12-18T13:36:00Z", now).as_deref(),
        Some("5 мин")
    );
    assert_eq!(
        short_age("2026-12-18T10:41:00Z", now).as_deref(),
        Some("3 ч")
    );
    assert_eq!(
        short_age("2026-12-05T05:54:00Z", now).as_deref(),
        Some("13 дн")
    );
    assert_eq!(short_age("x", now), None);
}

#[test]
fn grove3582_overseer_duplicates_share_a_key() {
    let item = |title: &str, project: &str| -> Item {
        serde_json::from_value(serde_json::json!({
            "schema": ITEMS_SCHEMA, "id": "01M90DWJ0000000000000000D1", "rev": 1,
            "at": "2026-12-05T05:54:00Z", "project": project,
            "topic": {"id": format!("{project}/t")}, "kind": "question", "status": "open",
            "blocking": true, "title": title,
        }))
        .unwrap()
    };
    assert_eq!(
        duplicate_key(&item("Сверить списание  в CAL", "finance")),
        duplicate_key(&item("OVERSEER: сверить списание в cal", "finance"))
    );
    assert_ne!(
        duplicate_key(&item("Сверить списание", "finance")),
        duplicate_key(&item("Сверить списание", "health"))
    );
}

#[test]
fn pult3582_project_topics_and_entries_fold_old_history_into_earlier() {
    let line = |id: &str, at: &str, topic: &str, kind: &str, status: &str, blocking: bool| {
        serde_json::json!({
            "schema": ITEMS_SCHEMA, "id": id, "rev": 1, "at": at, "project": "okilum",
            "topic": {"id": topic, "title": topic},
            "kind": kind, "status": status, "blocking": blocking,
            "title": format!("item {id}"),
        })
        .to_string()
    };
    let log = [
        // A closed topic from last week: only «Earlier».
        line(
            "01M90DWJ0000000000000000A1",
            "2026-12-06T10:00:00Z",
            "okilum/old",
            "result",
            "resolved",
            false,
        ),
        // The manager topic: old history, an old open blocker, today's work.
        line(
            "01M90DWJ0000000000000000B1",
            "2026-12-09T10:00:00Z",
            "okilum/manager",
            "question",
            "answered",
            true,
        ),
        line(
            "01M90DWJ0000000000000000B2",
            "2026-12-10T10:00:00Z",
            "okilum/manager",
            "decision",
            "open",
            true,
        ),
        line(
            "01M90DWJ0000000000000000B3",
            "2026-12-11T10:00:00Z",
            "okilum/manager",
            "question",
            "superseded",
            false,
        ),
        line(
            "01M90DWJ0000000000000000B4",
            "2026-12-18T08:00:00Z",
            "okilum/manager",
            "result",
            "resolved",
            false,
        ),
        line(
            "01M90DWJ0000000000000000B5",
            "2026-12-18T09:00:00Z",
            "okilum/manager",
            "incident",
            "open",
            false,
        ),
        line(
            "01M90DWJ0000000000000000B6",
            "2026-12-18T07:00:00Z",
            "okilum/manager",
            "question",
            "superseded",
            false,
        ),
        // An old topic with one open incident stays current.
        line(
            "01M90DWJ0000000000000000C1",
            "2026-12-12T10:00:00Z",
            "okilum/incident",
            "incident",
            "open",
            false,
        ),
    ]
    .join("\n");
    let fold = fold_logs([("state/dev/okilum/ops/items/2026-12.jsonl", log.as_bytes())]);
    let today = NaiveDate::from_ymd_opt(2026, 12, 18).unwrap();
    let utc = chrono::Utc;

    let topics = split_topics(&fold, today, &utc);
    let names = |list: &[&TopicFold]| list.iter().map(|t| t.id.clone()).collect::<Vec<_>>();
    assert_eq!(
        names(&topics.current),
        ["okilum/manager", "okilum/incident"]
    );
    assert_eq!(names(&topics.earlier), ["okilum/old"]);

    let split = split_entries(topic_entries(&fold, "okilum/manager"), today, &utc);
    // Open blocker first even though it is old, then today's open incident,
    // then today's result; today's superseded question is not current.
    assert_eq!(
        ids(&split.current),
        [
            "01M90DWJ0000000000000000B2",
            "01M90DWJ0000000000000000B5",
            "01M90DWJ0000000000000000B4",
        ]
    );
    assert_eq!(
        ids(&split.earlier),
        [
            "01M90DWJ0000000000000000B1",
            "01M90DWJ0000000000000000B3",
            "01M90DWJ0000000000000000B6",
        ]
    );

    // A settled topic shows its whole history when opened.
    let settled = split_entries(topic_entries(&fold, "okilum/old"), today, &utc);
    assert_eq!(ids(&settled.current), ["01M90DWJ0000000000000000A1"]);
    assert!(settled.earlier.is_empty());

    // A chain of corrections: the live end comes first under the head.
    let chain = [
        line(
            "01M90DWJ0000000000000000D1",
            "2026-12-18T01:00:00Z",
            "okilum/chain",
            "question",
            "superseded",
            false,
        ),
        line(
            "01M90DWJ0000000000000000D2",
            "2026-12-18T02:00:00Z",
            "okilum/chain",
            "incident",
            "superseded",
            false,
        ),
        line(
            "01M90DWJ0000000000000000D3",
            "2026-12-18T03:00:00Z",
            "okilum/chain",
            "incident",
            "open",
            false,
        ),
    ];
    let chain: Vec<String> = chain
        .into_iter()
        .enumerate()
        .map(|(index, line)| {
            let mut value: serde_json::Value = serde_json::from_str(&line).unwrap();
            if index > 0 {
                value["supersedes"] = format!("01M90DWJ0000000000000000D{index}").into();
            }
            value.to_string()
        })
        .collect();
    let chain = chain.join("\n");
    let fold = fold_logs([("state/dev/okilum/ops/items/2026-12.jsonl", chain.as_bytes())]);
    let split = split_entries(topic_entries(&fold, "okilum/chain"), today, &utc);
    assert_eq!(ids(&split.current), ["01M90DWJ0000000000000000D1"]);
    let corrections: Vec<_> = split.current[0]
        .corrections
        .iter()
        .map(|correction| correction.item.item.id.as_str())
        .collect();
    assert_eq!(
        corrections,
        ["01M90DWJ0000000000000000D3", "01M90DWJ0000000000000000D2"]
    );
}

/// #4147: the overseer writes outcomes already `resolved`, and some
/// questions are closed `resolved` without an answer.
#[test]
fn done4147_lists_resolved_results_and_flags_questions_closed_unanswered() {
    let line = |id: &str, kind: &str, status: &str, at: &str, answer: serde_json::Value| {
        serde_json::json!({
            "schema": ITEMS_SCHEMA, "id": id, "rev": 1, "at": at, "project": "ok-player",
            "topic": {"id": "ok-player/t-manager", "title": "OK Player manager"},
            "kind": kind, "status": status, "blocking": false, "title": format!("{kind} {id}"),
            "answer": answer,
        })
        .to_string()
    };
    let none = serde_json::Value::Null;
    let answered = serde_json::json!({"text": "Yes", "via": "assistant"});
    let lines = [
        line(
            "01MAC0ZQTCHMXXC3WNEVJWZ4M1",
            "result",
            "resolved",
            "2026-12-21T09:00:00Z",
            none.clone(),
        ),
        line(
            "01MAC0ZQTCHMXXC3WNEVJWZ4M2",
            "result",
            "open",
            "2026-12-21T09:10:00Z",
            none.clone(),
        ),
        line(
            "01MAC0ZQTCHMXXC3WNEVJWZ4M3",
            "question",
            "resolved",
            "2026-12-21T09:20:00Z",
            none.clone(),
        ),
        line(
            "01MAC0ZQTCHMXXC3WNEVJWZ4M4",
            "decision",
            "resolved",
            "2026-12-21T09:30:00Z",
            none.clone(),
        ),
        // Settled properly: an answered question, a resolved question with
        // its answer, a withdrawn result, a resolved result of yesterday.
        line(
            "01MAC0ZQTCHMXXC3WNEVJWZ4M5",
            "question",
            "answered",
            "2026-12-21T09:40:00Z",
            answered.clone(),
        ),
        line(
            "01MAC0ZQTCHMXXC3WNEVJWZ4M6",
            "question",
            "resolved",
            "2026-12-21T09:50:00Z",
            answered,
        ),
        line(
            "01MAC0ZQTCHMXXC3WNEVJWZ4M7",
            "result",
            "withdrawn",
            "2026-12-21T10:00:00Z",
            none.clone(),
        ),
        line(
            "01MAC0ZQTCHMXXC3WNEVJWZ4M8",
            "result",
            "resolved",
            "2026-12-20T10:00:00Z",
            none,
        ),
    ]
    .join("\n");
    let fold = fold_logs([(
        "state/dev/ok-player/ops/items/2026-12.jsonl",
        lines.as_bytes(),
    )]);
    assert!(fold.problems.is_empty(), "{:?}", fold.problems);
    let day = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
    let done = done_today(&fold, day, &chrono::Utc);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].results, 2);
    assert_eq!(
        done[0]
            .unanswered
            .iter()
            .map(|item| item.item.id.as_str())
            .collect::<Vec<_>>(),
        ["01MAC0ZQTCHMXXC3WNEVJWZ4M3", "01MAC0ZQTCHMXXC3WNEVJWZ4M4"]
    );
    assert_eq!(done[0].latest.item.id, "01MAC0ZQTCHMXXC3WNEVJWZ4M4");
    // The status stays as written: nothing is reopened into «Нужно от меня».
    assert!(actionable_waiting_topics(&fold).is_empty());
}

/// #4146: the real keyless #107 question reaches «Нужно от меня».
#[test]
fn waiting4146_shows_the_urgent_question_whose_options_have_no_key() {
    let own = include_str!("../../tests/fixtures/control-plane/malformed-options-own.jsonl");
    let fold = fold_logs([(
        "state/dev/launchbay/ops/items/2026-12.jsonl",
        own.as_bytes(),
    )]);
    let rows = actionable_waiting_topics(&fold);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].latest.item.id, "01MA90ZG4SW4PWWDPY9AKSKY0K");
    assert_eq!(rows[0].blocking, 1);
    assert_eq!(unreadable_summary(&fold), None);
    let bad = format!("{own}not json\n");
    let fold = fold_logs([(
        "state/dev/launchbay/ops/items/2026-12.jsonl",
        bad.as_bytes(),
    )]);
    assert_eq!(actionable_waiting_topics(&fold).len(), 1);
    assert_eq!(
        unreadable_summary(&fold).as_deref(),
        Some(
            "Журнал Пульта: не прочитано записей — 1. Первая: \
             state/dev/launchbay/ops/items/2026-12.jsonl:4: expected ident at line 1 column 2"
        )
    );
}
