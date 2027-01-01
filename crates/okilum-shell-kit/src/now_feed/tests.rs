use super::*;
use chrono::Utc;
use now_feed::{FeedGroup, FeedItem, FeedWarning};

fn time() -> DateTime<Utc> {
    "2026-12-30T12:00:00Z".parse().unwrap()
}

fn load(outcome: LoadOutcome) -> LoadedSnapshot {
    LoadedSnapshot {
        outcome,
        areas: BTreeMap::new(),
        role_names: BTreeMap::new(),
        stamp: String::new(),
    }
}

fn feed() -> NowFeed {
    NowFeed {
        version: 2,
        generated_at: time().to_rfc3339(),
        groups: Vec::new(),
        warnings: Vec::new(),
    }
}

fn accept(state: &mut State, root: &Path, outcome: LoadOutcome) {
    let generation = state.begin(root);
    assert!(state.accept(root, generation, load(outcome), Targets::default(), time()));
}

fn item(
    id: &str,
    group: &str,
    subgroup: Option<&str>,
    project: Option<&str>,
    answer_path: Option<&str>,
) -> FeedItem {
    serde_json::from_value(serde_json::json!({
        "id": id,
        "group": group,
        "subgroup": subgroup,
        "kind": "task",
        "title": id,
        "area": "dev",
        "project": project,
        "source_path": format!("{id}.md"),
        "overdue": false,
        "answer_target": answer_path.map(|path| serde_json::json!({"kind": "case", "path": path})),
    }))
    .unwrap()
}

#[test]
fn rejects_superseded_loads_even_after_switching_back_to_a_vault() {
    let root = Path::new("first");
    let other = Path::new("second");
    let mut state = State::default();
    let old = state.begin(root);
    assert!(state.covers(root));
    assert!(!state.covers(other));
    assert!(state.inflight());

    let other_generation = state.begin(other);
    let current = state.begin(root);
    for (loaded_root, generation) in [(root, old), (other, other_generation), (other, current)] {
        assert!(!state.accept(
            loaded_root,
            generation,
            load(LoadOutcome::Absent),
            Targets::default(),
            time(),
        ));
        assert!(state.inflight());
    }
    assert!(state.accept(
        root,
        current,
        load(LoadOutcome::Invalid("bad snapshot".into())),
        Targets::default(),
        time(),
    ));
    assert!(!state.inflight());
    assert!(state.covers(root));
    assert!(!state.is_ready(root));
    assert_eq!(state.warning(root), Some("bad snapshot"));
    assert_eq!(state.warning(other), None);
    assert!(state
        .present(|| panic!("invalid snapshot cannot present"))
        .is_none());
}

#[test]
fn refresh_preserves_session_replies_and_expires_snapshot_overlays() {
    let root = Path::new("vault");
    let mut state = State::default();
    let mut snapshot = feed();
    snapshot.warnings.push(FeedWarning {
        path: "note.md".into(),
        message: "warning".into(),
    });
    accept(&mut state, root, LoadOutcome::Ready(snapshot.clone()));
    state.warnings_open = true;
    state.actions.answered.insert("case.md".into());
    state.actions.sent.insert("sent".into());
    state.actions.pending_notes.insert("pending.md".into());
    state
        .actions
        .intentions
        .push(("note.md".into(), "id".into(), "text".into()));

    accept(&mut state, root, LoadOutcome::Ready(snapshot.clone()));
    assert!(state.warnings_open);
    assert!(state.actions.answered.contains("case.md"));
    assert_eq!(state.actions.intentions.len(), 1);

    snapshot.warnings.clear();
    accept(&mut state, root, LoadOutcome::Ready(snapshot));
    assert!(!state.warnings_open);
    assert!(state.actions.answered.is_empty());
    assert!(state.actions.intentions.is_empty());
    assert!(state.actions.sent.contains("sent"));
    assert!(state.actions.pending_notes.contains("pending.md"));

    state.begin(Path::new("other"));
    assert!(!state.is_ready(root));
    assert!(state.freshness().is_none());
    assert!(state.actions.sent.is_empty());
    assert!(state.actions.pending_notes.is_empty());
}

#[test]
fn freshness_changes_once_when_the_snapshot_becomes_stale() {
    let root = Path::new("vault");
    let mut state = State::default();
    accept(&mut state, root, LoadOutcome::Ready(feed()));
    assert!(state.is_ready(root));
    assert_eq!(state.freshness().unwrap().stamp, "12:00");
    assert!(!state.refresh_freshness(time() + now_feed::STALE_AFTER));

    let later = time() + now_feed::STALE_AFTER + chrono::Duration::minutes(1);
    assert!(state.refresh_freshness(later));
    assert!(state.freshness().unwrap().warning.is_some());
    assert!(!state.refresh_freshness(later));

    accept(&mut state, root, LoadOutcome::Absent);
    assert!(state.covers(root));
    assert!(!state.is_ready(root));
    assert!(state.freshness().is_none());
    assert!(!state.refresh_freshness(later));
}

#[test]
fn presents_visible_rows_in_group_order_with_reply_folds_and_hidden_items() {
    let mut snapshot = feed();
    snapshot.groups = vec![
        FeedGroup {
            id: "waiting".into(),
            items: Vec::new(),
            hidden_count: 3,
            hidden_items: vec![
                item("hidden-sent", "waiting", None, None, None),
                item("hidden-kept", "waiting", None, None, None),
            ],
        },
        FeedGroup {
            id: "available".into(),
            items: vec![
                item("review", "available", Some("review"), None, None),
                item("soon", "available", Some("soon"), None, None),
            ],
            hidden_count: 0,
            hidden_items: Vec::new(),
        },
        FeedGroup {
            id: "answer".into(),
            items: vec![
                item("answered", "answer", None, Some("Project"), Some("case.md")),
                item("vault-question", "answer", None, Some("Project"), None),
            ],
            hidden_count: 0,
            hidden_items: Vec::new(),
        },
    ];
    let mut state = State::default();
    accept(&mut state, Path::new("vault"), LoadOutcome::Ready(snapshot));
    state.actions.answered.insert("case.md".into());
    state.actions.sent.insert("hidden-sent".into());

    let presented = state
        .present(|| {
            (
                vec![LiveQuestion {
                    id: "live-question".into(),
                    project: Some("Project".into()),
                    title: "Live question".into(),
                    detail: String::new(),
                }],
                Vec::new(),
            )
        })
        .unwrap();
    let headings: Vec<_> = presented.groups.iter().map(|group| group.id).collect();
    assert_eq!(
        headings,
        ["urgent", "answer", "hands", "available", "waiting"]
    );

    let collapsed = ["feed-available".to_owned()].into();
    let expanded = ["feed-fold-Project".to_owned(), HIDDEN_KEY.to_owned()].into();
    let rows = entries(&presented.groups, &collapsed, &expanded);
    let ids: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            Entry::Item(item, _, _) => Some(item.id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(ids, ["vault-question", "live-question", "hidden-kept"]);
    assert!(rows
        .iter()
        .any(|row| matches!(row, Entry::Fold("Project", 2, true))));
    assert!(matches!(
        rows.last(),
        Some(Entry::Hidden {
            count: 2,
            expandable: true,
            open: true
        })
    ));

    let closed_folds = BTreeSet::new();
    let rows = entries(&presented.groups, &BTreeSet::new(), &closed_folds);
    let labels: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            Entry::Label(label) => Some(*label),
            _ => None,
        })
        .collect();
    assert_eq!(labels, ["Due soon", "Ready to review"]);
    assert!(rows
        .iter()
        .all(|row| !matches!(row, Entry::Item(_, _, "now-feed-hidden"))));
    assert!(rows
        .iter()
        .any(|row| matches!(row, Entry::Fold("Project", 2, false))));
}
