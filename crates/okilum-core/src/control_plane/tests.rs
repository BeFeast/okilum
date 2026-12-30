use super::*;

/// Shapes copied from the overseer's first live lines (2026-12-04), with
/// personal text, thread ids, hosts and URLs replaced.
const LIVE_SHAPED: &str = include_str!("../../tests/fixtures/control-plane/2026-12.jsonl");
const ROLLUP: &str = include_str!("../../tests/fixtures/control-plane/control-plane.json");

const CORRECTED: &str = "01M90DWH5GDJS4ZBHPVGPMN8RD";
const QUESTION: &str = "01M90DWH8KJ82P0HA2J1JP9FQQ";
const ANSWERED: &str = "01M90DWHA1B2C3D4E5F6G7H8J9";
const CORRECTION: &str = "01M90DWJ0000000000000000ZZ";

fn item_line(id: &str, rev: u64, at: &str, topic: &str, status: &str) -> String {
    serde_json::json!({
        "schema": ITEMS_SCHEMA, "id": id, "rev": rev, "at": at, "project": "p",
        "topic": {"id": topic, "title": topic}, "kind": "result", "status": status,
        "blocking": false, "title": format!("{id} r{rev}"),
    })
    .to_string()
}

fn find<'a>(fold: &'a Fold, id: &str) -> &'a FoldedItem {
    fold.items()
        .find(|item| item.item.id == id)
        .unwrap_or_else(|| panic!("{id} missing from fold"))
}

#[test]
fn folds_live_shaped_lines_into_projects_topics_items() {
    let fold = fold_logs([(
        "state/dev/demo/ops/items/2026-12.jsonl",
        LIVE_SHAPED.as_bytes(),
    )]);
    assert!(fold.problems.is_empty(), "{:?}", fold.problems);
    assert_eq!(
        fold.files,
        vec![LogFile {
            path: "state/dev/demo/ops/items/2026-12.jsonl".into(),
            lines: 5,
            valid: 5,
        }]
    );
    let projects: Vec<_> = fold.projects.iter().map(|p| p.project.as_str()).collect();
    assert_eq!(projects, ["demo", "other"]);

    // Topics oldest activity first; the correction moved issue-3336 last.
    let demo: Vec<_> = fold.projects[0]
        .topics
        .iter()
        .map(|t| t.id.as_str())
        .collect();
    assert_eq!(demo, ["demo/t-design-control-plane", "demo/issue-3336"]);
    let issue = &fold.projects[0].topics[1];
    let ids: Vec<_> = issue.items.iter().map(|i| i.item.id.as_str()).collect();
    assert_eq!(ids, [CORRECTED, CORRECTION]);
    assert_eq!(issue.first_at, "2026-12-04T11:43:58Z");
    assert_eq!(issue.last_at, "2026-12-04T12:10:00Z");
    assert_eq!(issue.open, 2);

    // supersedes is kept and linked back.
    assert_eq!(
        find(&fold, CORRECTION).item.supersedes.as_deref(),
        Some(CORRECTED)
    );
    assert_eq!(find(&fold, CORRECTED).superseded_by, [CORRECTION]);
    assert_eq!(find(&fold, CORRECTION).item.reply, Some(Reply::None));
    assert_eq!(find(&fold, CORRECTION).item.source, Source::default());

    // Last rev wins and keeps the answer.
    let answered = find(&fold, ANSWERED);
    assert_eq!(
        (answered.item.rev, answered.revisions, answered.line),
        (2, 2, 4)
    );
    assert_eq!(answered.item.status, Status::Answered);
    let answer = answered.item.answer.as_ref().expect("answer kept");
    assert_eq!(
        (answer.via.clone(), answer.operation_id.as_str()),
        (Via::Okilum, "op-1")
    );
    assert_eq!(
        answered.item.reply,
        Some(Reply::T3PendingRequest {
            env: "env-a".into(),
            thread_id: "00000000-0000-4000-8000-000000000004".into(),
            request_id: "req-1".into(),
            question_ids: vec!["q1".into()],
        })
    );
    let other = &fold.projects[1].topics[0];
    assert_eq!((other.open, other.blocking_open), (0, 0));

    let question = find(&fold, QUESTION);
    assert_eq!(question.item.kind, Kind::Question);
    assert_eq!(question.item.links.len(), 2);
    assert!(matches!(question.item.reply, Some(Reply::T3Thread { .. })));
}

#[test]
fn highest_rev_wins_regardless_of_line_order() {
    let id = "01M90DWH000000000000000001";
    let text = [
        item_line(id, 3, "2026-12-04T10:00:00Z", "p/a", "resolved"),
        item_line(id, 1, "2026-12-04T09:00:00Z", "p/a", "open"),
        item_line(id, 2, "2026-12-04T09:30:00Z", "p/b", "answered"),
    ]
    .join("\n");
    let fold = fold_logs([("p/ops/items/2026-12.jsonl", text.as_bytes())]);
    assert!(fold.problems.is_empty(), "{:?}", fold.problems);
    let item = find(&fold, id);
    assert_eq!((item.item.rev, item.line, item.revisions), (3, 1, 3));
    assert_eq!(item.item.status, Status::Resolved);
    // The item belongs to the topic of its winning revision only.
    let topics: Vec<_> = fold.projects[0]
        .topics
        .iter()
        .map(|t| t.id.as_str())
        .collect();
    assert_eq!(topics, ["p/a"]);
}

#[test]
fn later_month_file_overrides_earlier_one() {
    let id = "01M90DWH000000000000000002";
    let november = item_line(id, 1, "2026-11-30T23:59:00Z", "p/a", "open");
    let december = item_line(id, 2, "2026-12-01T00:01:00Z", "p/a", "resolved");
    let fold = fold_logs([
        ("p/ops/items/2026-11.jsonl", november.as_bytes()),
        ("p/ops/items/2026-12.jsonl", december.as_bytes()),
    ]);
    let item = find(&fold, id);
    assert_eq!(
        (item.path.as_str(), item.item.status),
        ("p/ops/items/2026-12.jsonl", Status::Resolved)
    );
}

#[test]
fn bad_lines_are_reported_by_line_and_healthy_items_survive() {
    let good_a = item_line(
        "01M90DWH000000000000000003",
        1,
        "2026-12-04T09:00:00Z",
        "p/a",
        "open",
    );
    let good_b = item_line(
        "01M90DWH000000000000000004",
        1,
        "2026-12-04T09:01:00Z",
        "p/a",
        "open",
    );
    let mut wrong_schema: serde_json::Value = serde_json::from_str(&good_a).unwrap();
    wrong_schema["schema"] = "okilum-inbox/v1".into();
    let mut bad_id: serde_json::Value = serde_json::from_str(&good_a).unwrap();
    bad_id["id"] = "not-a-ulid".into();
    let mut bad_kind: serde_json::Value = serde_json::from_str(&good_a).unwrap();
    bad_kind["kind"] = "progress".into();
    let mut bad_reply: serde_json::Value = serde_json::from_str(&good_a).unwrap();
    bad_reply["reply"] = serde_json::json!({"kind": "email", "to": "x"});
    let mut bad_at: serde_json::Value = serde_json::from_str(&good_a).unwrap();
    bad_at["at"] = "yesterday".into();
    let mut bad_answer: serde_json::Value = serde_json::from_str(&good_a).unwrap();
    // An unknown channel is kept (see overseer_answer_shapes_…); an answer
    // that is not an object is still a bad line.
    bad_answer["answer"] = "yes".into();
    let mut no_topic: serde_json::Value = serde_json::from_str(&good_a).unwrap();
    no_topic.as_object_mut().unwrap().remove("topic");

    let mut bytes = Vec::new();
    for line in [
        good_a.clone(),           // 1
        "{not json".into(),       // 2
        wrong_schema.to_string(), // 3
        String::new(),            // 4 blank: skipped, not counted
        bad_id.to_string(),       // 5
        bad_kind.to_string(),     // 6
        bad_reply.to_string(),    // 7
        bad_at.to_string(),       // 8
        bad_answer.to_string(),   // 9
        no_topic.to_string(),     // 10
    ] {
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
    }
    bytes.extend_from_slice(b"\xff\xfe\n"); // 11 not UTF-8
    bytes.extend_from_slice(good_b.as_bytes()); // 12, no trailing newline
    let fold = fold_logs([("p/ops/items/2026-12.jsonl", &bytes[..])]);

    let lines: Vec<_> = fold.problems.iter().map(|p| p.line.unwrap()).collect();
    assert_eq!(lines, [2, 3, 5, 6, 7, 8, 9, 10, 11], "{:#?}", fold.problems);
    assert!(fold
        .problems
        .iter()
        .all(|p| p.path == "p/ops/items/2026-12.jsonl"));
    assert!(fold.problems[1].message.contains("okilum-inbox/v1"));
    assert!(fold.problems[2].message.contains("not a ULID"));
    assert_eq!(fold.problems[8].message, "not UTF-8");
    assert_eq!((fold.files[0].lines, fold.files[0].valid), (11, 2));
    assert_eq!(fold.items().count(), 2);
}

#[test]
fn conflicting_equal_revisions_and_dangling_supersedes_are_surfaced() {
    let id = "01M90DWH000000000000000005";
    let first = item_line(id, 1, "2026-12-04T09:00:00Z", "p/a", "open");
    let mut conflict: serde_json::Value = serde_json::from_str(&first).unwrap();
    conflict["title"] = "different".into();
    let mut dangling: serde_json::Value = serde_json::from_str(&item_line(
        "01M90DWH000000000000000006",
        1,
        "2026-12-04T09:05:00Z",
        "p/a",
        "open",
    ))
    .unwrap();
    dangling["supersedes"] = "01M90DWH0000000000000000ZZ".into();
    let text = [
        first.clone(),
        first,
        conflict.to_string(),
        dangling.to_string(),
    ]
    .join("\n");
    let fold = fold_logs([("p/ops/items/2026-12.jsonl", text.as_bytes())]);
    assert_eq!(fold.problems.len(), 2, "{:#?}", fold.problems);
    assert_eq!(fold.problems[0].line, Some(3));
    assert!(fold.problems[0]
        .message
        .contains("differs from p/ops/items/2026-12.jsonl:2"));
    assert_eq!(fold.problems[1].line, Some(4));
    assert!(fold.problems[1].message.contains("not in the logs"));
    assert_eq!(find(&fold, id).item.title, "different");
    assert_eq!(fold.items().count(), 2);
}

fn write(root: &Path, rel: &str, bytes: &[u8]) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn load_walks_project_and_domain_folders_and_reads_the_rollup() {
    let root = tempfile::tempdir().unwrap();
    let vault = root.path();
    write(
        vault,
        "state/dev/demo/ops/items/2026-12.jsonl",
        LIVE_SHAPED.as_bytes(),
    );
    let grove = item_line(
        "01M90DWH000000000000000007",
        1,
        "2026-12-04T08:00:00Z",
        "grove/t-x",
        "open",
    )
    .replace("\"project\":\"p\"", "\"project\":\"grove\"");
    write(vault, "state/ops/items/2026-12.jsonl", grove.as_bytes());
    // Not logs: wrong name, wrong folder, hidden folder.
    write(
        vault,
        "state/dev/demo/ops/items/2026-12.jsonl.tmp",
        b"garbage",
    );
    write(vault, "state/dev/demo/ops/items/notes.jsonl", b"garbage");
    write(vault, "state/dev/demo/items/2026-12.jsonl", b"garbage");
    write(vault, ".trash/state/ops/items/2026-12.jsonl", b"garbage");
    write(vault, "@views/out/control-plane.json", ROLLUP.as_bytes());

    let plane = load(vault, None);
    assert!(plane.fold.problems.is_empty(), "{:#?}", plane.fold.problems);
    let files: Vec<_> = plane.fold.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        files,
        [
            "state/dev/demo/ops/items/2026-12.jsonl",
            "state/ops/items/2026-12.jsonl"
        ]
    );
    let projects: Vec<_> = plane
        .fold
        .projects
        .iter()
        .map(|p| p.project.as_str())
        .collect();
    assert_eq!(projects, ["demo", "grove", "other"]);
    let RollupOutcome::Ready { rollup } = &plane.rollup else {
        panic!("rollup {:?}", plane.rollup);
    };
    assert_eq!((rollup.open, rollup.blocking), (3, 1));
    assert_eq!(rollup.projects["other"].topics["other/issue-2"].blocking, 1);

    let only = load(vault, Some("other"));
    let projects: Vec<_> = only
        .fold
        .projects
        .iter()
        .map(|p| p.project.as_str())
        .collect();
    assert_eq!(projects, ["other"]);
    let RollupOutcome::Ready { rollup } = &only.rollup else {
        panic!()
    };
    assert_eq!(rollup.projects.keys().collect::<Vec<_>>(), ["other"]);
}

#[test]
fn oversized_log_is_a_file_problem_and_other_logs_still_load() {
    let root = tempfile::tempdir().unwrap();
    let vault = root.path();
    write(
        vault,
        "state/dev/demo/ops/items/2026-12.jsonl",
        LIVE_SHAPED.as_bytes(),
    );
    let big = std::fs::File::create(vault.join("state/dev/demo/ops/items/2026-11.jsonl")).unwrap();
    big.set_len(MAX_LOG_BYTES + 1).unwrap();
    let plane = load(vault, None);
    assert_eq!(
        plane.fold.problems,
        vec![Problem {
            path: "state/dev/demo/ops/items/2026-11.jsonl".into(),
            line: None,
            message: "exceeds 8 MiB".into(),
            item_id: None,
        }]
    );
    assert_eq!(plane.fold.items().count(), 4);
    assert_eq!(plane.rollup, RollupOutcome::Absent);
}

#[cfg(unix)]
#[test]
fn symlinked_logs_and_item_folders_are_refused() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let vault = root.path();
    write(outside.path(), "2026-12.jsonl", LIVE_SHAPED.as_bytes());
    std::fs::create_dir_all(vault.join("a/ops/items")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("2026-12.jsonl"),
        vault.join("a/ops/items/2026-12.jsonl"),
    )
    .unwrap();
    std::fs::create_dir_all(vault.join("b/ops")).unwrap();
    std::os::unix::fs::symlink(outside.path(), vault.join("b/ops/items")).unwrap();
    std::fs::create_dir_all(vault.join("@views/out")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("2026-12.jsonl"),
        vault.join("@views/out/control-plane.json"),
    )
    .unwrap();

    let plane = load(vault, None);
    let paths: Vec<_> = plane
        .fold
        .problems
        .iter()
        .map(|p| p.path.as_str())
        .collect();
    assert_eq!(paths, ["a/ops/items/2026-12.jsonl", "b/ops/items"]);
    assert!(plane
        .fold
        .problems
        .iter()
        .all(|p| p.message.contains("symlink")));
    assert_eq!(plane.fold.items().count(), 0);
    assert!(matches!(plane.rollup, RollupOutcome::Invalid { error } if error.contains("symlink")));
}

#[test]
fn rollup_rejects_other_schemas_and_bad_times() {
    assert!(parse_rollup(ROLLUP.as_bytes()).is_ok());
    let mut value: serde_json::Value = serde_json::from_str(ROLLUP).unwrap();
    value["schema"] = "okilum-inbox-rollup/v1".into();
    assert!(parse_rollup(value.to_string().as_bytes())
        .unwrap_err()
        .contains("unsupported"));
    value["schema"] = ROLLUP_SCHEMA.into();
    value["generated"] = "now".into();
    assert!(parse_rollup(value.to_string().as_bytes())
        .unwrap_err()
        .contains("RFC 3339"));
    assert!(parse_rollup(b"[]").is_err());
}

#[test]
fn log_names_are_month_files_only() {
    assert!(is_log_name("2026-12.jsonl"));
    assert!(!is_log_name("2026-13.jsonl"));
    assert!(!is_log_name("2026-12.json"));
    assert!(!is_log_name("x2026-12.jsonl"));
}

#[test]
fn reads_and_orders_a_200_project_rollup_within_the_dashboard_budget() {
    let root = tempfile::tempdir().unwrap();
    let projects: serde_json::Map<String, serde_json::Value> = (0..200)
        .map(|project| {
            let slug = format!("project-{project:03}");
            let open = u64::from(project < 25);
            let blocking = u64::from(project == 4 || project == 8);
            let stamp = format!("2026-12-04T{:02}:00:00Z", 23 - project % 24);
            let topics: serde_json::Map<String, serde_json::Value> = (0..4)
                .map(|topic| {
                    (
                        format!("{slug}/topic-{topic}"),
                        serde_json::json!({
                            "title": "Prepare the next release and verify it on both platforms",
                            "open": if topic == 0 { open } else { 0 },
                            "blocking": if topic == 0 { blocking } else { 0 },
                            "last_at": stamp
                        }),
                    )
                })
                .collect();
            (
                slug,
                serde_json::json!({
                    "open": open, "blocking": blocking, "last_at": stamp, "topics": topics
                }),
            )
        })
        .collect();
    let encoded = serde_json::to_vec(&serde_json::json!({
        "schema": ROLLUP_SCHEMA, "generated": "2026-12-04T23:00:00Z",
        "open": 25, "blocking": 2, "projects": projects
    }))
    .unwrap();
    assert!(encoded.len() <= 300_000);
    write(root.path(), ROLLUP_PATH, &encoded);

    let start = std::time::Instant::now();
    let RollupOutcome::Ready { rollup } = load_rollup(root.path()) else {
        panic!("expected rollup");
    };
    let parsed = start.elapsed();
    let view::RollupRows { active: rows, idle } = view::rollup_projects(&rollup);
    assert_eq!((rows.len(), idle.len()), (25, 175));
    assert_eq!((rows[0].0, rows[1].0), ("project-008", "project-004"));
    diagnostic_println!(
        "200 projects, {} bytes: read + parse {:?}, read + parse + order {:?}",
        encoded.len(),
        parsed,
        start.elapsed()
    );
}

/// Answered revisions as the overseer writes them on 04.12: `operation_id`
/// null, channels `t3` and `overseer-policy`, or an answer with no `via`.
/// Each must win over its open rev 1; dropping it would bring the question
/// back to «Ждёт тебя».
#[test]
fn overseer_answer_shapes_win_over_the_open_revision() {
    let shapes = [
        (
            "01M90DWH000000000000000011",
            serde_json::json!({"text": "ok", "at": "2026-12-04T16:27:25Z", "via": "assistant", "operation_id": null}),
            Via::Assistant,
        ),
        (
            "01M90DWH000000000000000012",
            serde_json::json!({"text": null, "at": "2026-12-04T16:30:00Z", "via": "t3", "operation_id": null}),
            Via::T3,
        ),
        (
            "01M90DWH000000000000000013",
            serde_json::json!({"text": "policy", "at": "2026-12-04T14:15:00Z", "via": "overseer-policy", "operation_id": null}),
            Via::OverseerPolicy,
        ),
        (
            "01M90DWH000000000000000014",
            serde_json::json!({"by": "oleg", "choice": "a", "at": "2026-12-04T21:24:23Z"}),
            Via::Unknown,
        ),
        (
            "01M90DWH000000000000000015",
            serde_json::json!({"text": "later", "via": "pager", "operation_id": "op-9"}),
            Via::Other("pager".into()),
        ),
    ];
    let mut lines = Vec::new();
    for (id, _, _) in &shapes {
        let mut open: serde_json::Value =
            serde_json::from_str(&item_line(id, 1, "2026-12-04T09:00:00Z", "p/q", "open")).unwrap();
        open["kind"] = "question".into();
        lines.push(open.to_string());
    }
    for (id, answer, _) in &shapes {
        let mut answered: serde_json::Value =
            serde_json::from_str(&item_line(id, 2, "2026-12-04T10:00:00Z", "p/q", "answered"))
                .unwrap();
        answered["kind"] = "question".into();
        answered["answer"] = answer.clone();
        lines.push(answered.to_string());
    }
    let text = lines.join("\n");
    let fold = fold_logs([("p/ops/items/2026-12.jsonl", text.as_bytes())]);
    assert!(fold.problems.is_empty(), "{:?}", fold.problems);
    for (id, _, via) in shapes {
        let item = find(&fold, id);
        assert_eq!(
            (item.item.rev, item.item.status),
            (2, Status::Answered),
            "{id}"
        );
        assert_eq!(item.item.answer.as_ref().unwrap().via, via, "{id}");
        assert!(!super::view::is_waiting(item), "{id} still waiting");
    }
    assert_eq!(
        find(&fold, "01M90DWH000000000000000015")
            .item
            .answer
            .as_ref()
            .unwrap()
            .operation_id,
        "op-9"
    );
    assert_eq!(
        find(&fold, "01M90DWH000000000000000012")
            .item
            .answer
            .as_ref()
            .unwrap()
            .operation_id,
        ""
    );
    let topic = &fold.projects[0].topics[0];
    assert_eq!(topic.open, 0);
    // A known channel serializes back as written.
    let json = serde_json::to_value(&find(&fold, "01M90DWH000000000000000013").item).unwrap();
    assert_eq!(json["answer"]["via"], "overseer-policy");
}

/// #3582: the overseer's rollup names projects (`Sonereli (Karaoke)` for
/// `karaoke`) and gives their folder; idle projects are listed by title
/// instead of collapsing into a count.
#[test]
fn grove3582_rollup_keeps_titles_folders_and_idle_projects() {
    let rollup: Rollup = serde_json::from_value(serde_json::json!({
        "schema": ROLLUP_SCHEMA, "generated": "2026-12-17T09:48:08Z", "open": 2, "blocking": 1,
        "projects": {
            "karaoke": {"open": 1, "blocking": 0, "title": "Sonereli (Karaoke)",
                        "folder": "state/dev/karaoke", "slug": "karaoke"},
            "scribe": {"open": 1, "blocking": 1, "title": "Scribe",
                       "folder": "state/dev/scribe-service", "slug": "scribe-service"},
            "pomoi": {"open": 0, "blocking": 0, "title": "pomoi", "folder": "state/dev/pomoi"},
            "apertune": {"open": 0, "blocking": 0, "title": "Apertune"},
            "untitled": {"open": 0, "blocking": 0, "title": "  "}
        }
    }))
    .unwrap();
    let karaoke = &rollup.projects["karaoke"];
    assert_eq!(karaoke.display_title("karaoke"), "Sonereli (Karaoke)");
    assert_eq!(karaoke.folder.as_deref(), Some("state/dev/karaoke"));
    assert_eq!(
        rollup.projects["scribe"].slug.as_deref(),
        Some("scribe-service")
    );
    // A blank title falls back to the key.
    assert_eq!(
        rollup.projects["untitled"].display_title("untitled"),
        "untitled"
    );
    let rows = view::rollup_projects(&rollup);
    let active: Vec<_> = rows.active.iter().map(|(slug, _)| *slug).collect();
    assert_eq!(active, ["scribe", "karaoke"]);
    let idle: Vec<_> = rows.idle.iter().map(|(slug, _)| *slug).collect();
    assert_eq!(idle, ["apertune", "pomoi", "untitled"]);
}

#[test]
fn grove3582_dashboard_link_is_recognised() {
    for link in [
        "okilum://dashboard",
        "okilum://dashboard/",
        "OKILUM://Dashboard?v=1",
    ] {
        assert!(view::is_dashboard_link(link), "{link}");
    }
    for link in [
        "okilum://control-plane?v=1&topic=x",
        "okilum://file/dashboard",
        "https://dashboard",
        "dashboard",
    ] {
        assert!(!view::is_dashboard_link(link), "{link}");
    }
}

/// The five overseer lines of 2026-12 whose options have no `key` (#4146),
/// with their text replaced: two revisions in the shared `state/ops` folder
/// (`{label, consequence}`) and three in launchbay's (`{label, recommended}`),
/// among them the open blocking #107 question.
const NO_KEY_SHARED: &str =
    include_str!("../../tests/fixtures/control-plane/malformed-options-shared.jsonl");
const NO_KEY_OWN: &str =
    include_str!("../../tests/fixtures/control-plane/malformed-options-own.jsonl");
const NO_KEY_SHARED_PATH: &str = "state/ops/items/2026-12.jsonl";
const NO_KEY_OWN_PATH: &str = "state/dev/launchbay/ops/items/2026-12.jsonl";
const URGENT_107: &str = "01MA90ZG4SW4PWWDPY9AKSKY0K";

fn no_key_fold(extra: &[(&'static str, String)]) -> Fold {
    let mut inputs: Vec<(&str, &[u8])> = vec![
        (NO_KEY_SHARED_PATH, NO_KEY_SHARED.as_bytes()),
        (NO_KEY_OWN_PATH, NO_KEY_OWN.as_bytes()),
    ];
    inputs.extend(extra.iter().map(|(path, text)| (*path, text.as_bytes())));
    fold_logs(inputs)
}

#[test]
fn options4146_without_key_are_keyed_by_position_and_the_items_read() {
    let fold = no_key_fold(&[]);
    assert!(fold.problems.is_empty(), "{:?}", fold.problems);
    assert_eq!(fold.items().count(), 3);
    let urgent = find(&fold, URGENT_107);
    assert_eq!(
        (urgent.item.status, urgent.item.blocking),
        (Status::Open, true)
    );
    assert_eq!(urgent.item.options_problem, None);
    let keys: Vec<_> = urgent
        .item
        .options
        .iter()
        .map(|option| (option.key.as_str(), option.recommended))
        .collect();
    assert_eq!(keys, [("a", true), ("b", false), ("c", false)]);
    assert_eq!(
        urgent.item.options[1].label,
        "Move the publication to tomorrow"
    );
    // The last revision still wins: rev 2 of each two-line item.
    assert_eq!(find(&fold, "01M91MG19A553N4AXK4K28BWD7").item.rev, 2);
    assert_eq!(
        find(&fold, "01MA2WRX1EEX175ZZY51S5RX5Q").item.status,
        Status::Answered
    );
    // The derived keys are not written back into the raw line: two equal
    // keyless revisions still compare equal on a tie.
    let twice = format!("{NO_KEY_OWN}{NO_KEY_OWN}");
    let fold = fold_logs([(NO_KEY_OWN_PATH, twice.as_bytes())]);
    assert!(fold.problems.is_empty(), "{:?}", fold.problems);
}

#[test]
fn options4146_that_cannot_be_keyed_leave_the_item_visible_and_read_only() {
    let line = |options: serde_json::Value| {
        let mut value: serde_json::Value =
            serde_json::from_str(NO_KEY_OWN.lines().last().expect("the #107 line")).unwrap();
        value["options"] = options;
        value.to_string()
    };
    for (options, reason, kept) in [
        // A position key equal to a written one: which is `b`?
        (
            serde_json::json!([{"key": "b", "label": "One"}, {"label": "Two"}]),
            "options without a key cannot be keyed: key b is used twice",
            2,
        ),
        (
            serde_json::json!([{"label": "One"}, {"recommended": true}]),
            "option 2 has no label",
            0,
        ),
        (
            serde_json::json!(["One", "Two"]),
            "option 1 is not an object",
            0,
        ),
        (serde_json::json!({"a": "One"}), "options are not a list", 0),
    ] {
        let fold = fold_logs([(NO_KEY_OWN_PATH, line(options).as_bytes())]);
        assert!(fold.problems.is_empty(), "{:?}", fold.problems);
        let item = find(&fold, URGENT_107);
        assert_eq!(item.item.options_problem.as_deref(), Some(reason));
        assert_eq!(item.item.options.len(), kept);
    }
    // Written keys are kept as written, whatever they are.
    let fold = fold_logs([(
        NO_KEY_OWN_PATH,
        line(serde_json::json!([{"key": "x", "label": "One"}, {"key": "x", "label": "Two"}]))
            .as_bytes(),
    )]);
    assert_eq!(find(&fold, URGENT_107).item.options_problem, None);
}

#[test]
fn problems4146_name_the_item_they_may_hide() {
    let partial =
        r#"{"schema":"control-plane-items/v1","id":"01MA90ZG4SW4PWWDPY9AKSKY0K","rev":2,"#;
    let invalid =
        r#"{"schema":"control-plane-items/v1","id":"01MA90ZG4SW4PWWDPY9AKSKY0K","rev":2}"#;
    let other_folder = "state/dev/demo/ops/items/2026-12.jsonl";
    let fold = no_key_fold(&[
        (NO_KEY_OWN_PATH, invalid.to_string()),
        (
            "state/dev/launchbay/ops/items/2027-01.jsonl",
            partial.into(),
        ),
        (other_folder, "not json".into()),
    ]);
    let problems: Vec<_> = fold
        .problems
        .iter()
        .map(|problem| (problem.path.as_str(), problem.item_id.as_deref()))
        .collect();
    assert_eq!(
        problems,
        [
            (NO_KEY_OWN_PATH, Some(URGENT_107)),
            ("state/dev/launchbay/ops/items/2027-01.jsonl", None),
            (other_folder, None),
        ]
    );
    let urgent = find(&fold, URGENT_107);
    let shared = find(&fold, "01M91MG19A553N4AXK4K28BWD7");
    let answered = find(&fold, "01MA2WRX1EEX175ZZY51S5RX5Q");
    // The named line holds only its own item; the partial line in
    // launchbay's folder may be any launchbay item; nothing reaches the
    // shared folder's item.
    assert_eq!(fold.problems_for(urgent).count(), 2);
    assert_eq!(fold.problems_for(answered).count(), 1);
    assert_eq!(fold.problems_for(shared).count(), 0);
    // An unreadable folder affects the items in it.
    let folder = Problem {
        path: "state/ops/items".into(),
        line: None,
        message: "Permission denied".into(),
        item_id: None,
    };
    assert!(folder.affects(shared));
    assert!(!folder.affects(urgent));
}

/// #4233: an unreadable place where logs live is a failed read, not «no items».
#[test]
fn an_unreadable_vault_or_project_folder_is_reported() {
    let root = tempfile::tempdir().unwrap();
    let fold = load_fold(&root.path().join("unmounted"));
    assert!(fold.read_failed(), "{fold:?}");
    assert_eq!(fold.problems[0].path, ".");
    // An empty vault is read, and has nothing.
    let fold = load_fold(root.path());
    assert!(!fold.has_unread_logs() && !fold.read_failed());

    let vault = Path::new("/vault");
    for (path, gone, expected) in [
        ("/vault", true, true),
        ("/vault/state", false, true),
        ("/vault/state/dev/demo", false, true),
        ("/vault/state/dev/demo/ops", false, true),
        ("/vault/state/dev/demo", true, false),
        ("/vault/state/dev/demo/assets", false, false),
        ("/vault/private", false, false),
    ] {
        assert_eq!(
            leads_to_logs(vault, Path::new(path), gone),
            expected,
            "{path}"
        );
    }
}
