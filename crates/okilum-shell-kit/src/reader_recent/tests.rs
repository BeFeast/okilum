use super::*;
use crate::reader_recent_order::draft_row;

#[cfg(windows)]
const VAULT: &str = "C:/vault";
#[cfg(not(windows))]
const VAULT: &str = "/vault";

fn document(path: &str) -> RecentDocument {
    RecentDocument {
        root: VAULT.into(),
        path: path.into(),
        title: Vault::title_of(path),
        draft_name: None,
        single_file: false,
    }
}

fn row(path: &str, at: Option<u64>) -> NavEntry {
    NavEntry {
        path: path.into(),
        label: path.into(),
        at,
        ..NavEntry::default()
    }
}

fn paths(rows: &[NavEntry]) -> Vec<&str> {
    rows.iter().map(|entry| entry.path.as_str()).collect()
}

#[test]
fn frozen_mru_wraps_both_ways_and_commits_once() {
    let mut state = SwitcherState::default();
    for path in ["B.md", "A.md", "B.md", "C.md"] {
        state.remember(document(path));
    }
    let root = Path::new(VAULT);
    let candidates = state.candidates_for(root, false, false, None, |_| true);
    assert!(state.begin(candidates, Some((root, "C.md")), 1));
    state.remember(document("new.md"));
    for (delta, expected) in [(1, "B.md"), (1, "A.md"), (1, "C.md"), (-1, "A.md")] {
        let selected = state.step(delta).unwrap();
        assert_eq!(state.candidates()[selected].path, expected);
    }
    assert_eq!(state.take().unwrap().path, "A.md");
    assert!(state.take().is_none());
}

#[test]
fn cancellation_never_navigates() {
    let mut state = SwitcherState::default();
    assert!(state.begin(
        vec![document("A.md"), document("B.md")],
        Some((Path::new(VAULT), "A.md")),
        1,
    ));
    assert_eq!(state.step(1), Some(1));
    state.cancel();
    assert!(state.take().is_none());
}

#[test]
fn candidates_respect_split_inventory_and_draft_availability() {
    let mut state = SwitcherState::default();
    for entry in [
        document("present.md"),
        document("missing.md"),
        RecentDocument {
            single_file: true,
            ..document("standalone.md")
        },
        RecentDocument {
            root: "another-vault".into(),
            ..document("another.md")
        },
        RecentDocument {
            draft_name: Some("Untitled".into()),
            ..document("draft.md")
        },
    ] {
        state.remember(entry);
    }
    let root = Path::new(VAULT);
    let inventory = [Note {
        path: "present.md".into(),
        title: "Present".into(),
    }];
    let candidates = |split, inventory, drafts| {
        state
            .candidates_for(root, false, split, inventory, |_| drafts)
            .into_iter()
            .map(|entry| entry.path)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        candidates(false, Some(&inventory), false),
        ["another.md", "standalone.md", "present.md"]
    );
    assert_eq!(
        candidates(true, Some(&inventory), true),
        ["draft.md", "present.md"]
    );
    assert_eq!(candidates(true, None, false), ["missing.md", "present.md"]);
}

#[test]
fn accepted_inventory_identity_includes_same_path_source_updates() {
    let first = Arc::new(vec!["a.md"]);
    let retained = first.clone();
    let accepted = Arc::new(vec!["a.md"]);
    assert!(same_inventory(Some(&first), Some(&retained)));
    assert!(!same_inventory(Some(&first), Some(&accepted)));
    assert!(!same_inventory(Some(&first), None));
    assert!(same_inventory::<Vec<&str>>(None, None));
}

#[test]
fn vault_rows_keep_inventory_and_uncertain_moves_in_scope() {
    let absolute = format!("{VAULT}/standalone.md");
    let rows = [
        row("present.md", None),
        row("removed.md", None),
        row("uncertain.md", None),
        row(&absolute, None),
        NavEntry {
            folder: true,
            ..row("folder", None)
        },
    ];
    let inventory = ["present.md", "folder"].map(|path| Note {
        path: path.into(),
        title: path.into(),
    });
    let uncertain = BTreeSet::from(["uncertain.md".into()]);
    let local = vault_entries(rows.clone(), &inventory, &uncertain, true);
    assert_eq!(paths(&local), ["present.md", "uncertain.md"]);
    let all = vault_entries(rows, &inventory, &uncertain, false);
    assert_eq!(
        paths(&all),
        ["present.md", "uncertain.md", absolute.as_str()]
    );
}

#[test]
fn gallery_applies_history_before_merging_and_filters_outside_files_by_scope() {
    let root = Path::new(VAULT);
    let draft = format!("{VAULT}/draft.md");
    let outside = format!("{VAULT}/outside.md");
    let mut external = ExternalEntries::new(
        root,
        vec![
            row(&outside, Some(20)),
            draft_row(&draft, 1, "Draft".into()),
        ],
        HashMap::from([("opened.md".into(), 20)]),
    );
    let vault_rows = || vec![row("unopened.md", None), row("opened.md", Some(10))];
    let all = external.gallery_entries(root, "", false, false, vault_rows);
    assert_eq!(
        paths(&all),
        [draft.as_str(), "opened.md", outside.as_str(), "unopened.md"]
    );
    assert_eq!(all[1].at, Some(20));

    external.discard(Path::new(&draft));
    let local = external.gallery_entries(root, "", false, true, vault_rows);
    assert_eq!(paths(&local), ["opened.md", "unopened.md"]);
}

#[test]
fn standalone_gallery_inserts_the_current_file_after_drafts_only_if_missing() {
    let root = Path::new(VAULT);
    let current = root.join("open.md").to_string_lossy().into_owned();
    let draft = format!("{VAULT}/draft.md");
    let other = format!("{VAULT}/other.md");
    let drafts = draft_row(&draft, 1, "Draft".into());
    let external = ExternalEntries::new(
        root,
        vec![drafts.clone(), row(&other, Some(10))],
        HashMap::new(),
    );
    let no_inventory = || panic!("standalone gallery does not read vault inventory");
    let rows = external.gallery_entries(root, "open.md", true, false, no_inventory);
    assert_eq!(
        paths(&rows),
        [draft.as_str(), current.as_str(), other.as_str()]
    );
    assert_eq!(rows[1].at, Some(u64::MAX));

    let external = ExternalEntries::new(
        root,
        vec![drafts, row(&other, Some(10)), row(&current, Some(5))],
        HashMap::new(),
    );
    let rows = external.gallery_entries(root, "open.md", true, false, no_inventory);
    assert_eq!(
        paths(&rows),
        [draft.as_str(), other.as_str(), current.as_str()]
    );
}

#[test]
fn recent_documents_exclude_built_ins_drawings_and_non_markdown_files() {
    assert!(is_recent_document("nested/Title.MD", false));
    assert!(!is_recent_document("welcome.md", true));
    assert!(!is_recent_document("sketch.Excalidraw.MD", false));
    assert!(!is_recent_document("file.pdf", false));
}

#[test]
fn draft_title_uses_edited_source_before_canonical_source() {
    assert_eq!(
        recent_draft_title("Untitled", Some("## New title ##"), Some("# Old title")),
        "New title"
    );
    assert_eq!(
        recent_draft_title("Untitled", None, Some("# Saved title")),
        "Saved title"
    );
    assert_eq!(
        recent_draft_title("Untitled", Some("---"), Some("# Old title")),
        "Untitled"
    );
}
