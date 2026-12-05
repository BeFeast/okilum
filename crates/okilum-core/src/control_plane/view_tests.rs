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
    assert!(overview_done_today(&fold, day, &chrono::Utc).is_empty());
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
