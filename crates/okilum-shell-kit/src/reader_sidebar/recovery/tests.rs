use super::super::{cutover::ArchiveShortcuts, LeftMode, Section};
use super::*;

/// A state file that no user can read: a folder stands in its place.
struct Outage {
    _directory: tempfile::TempDir,
    path: PathBuf,
    kept: PathBuf,
}

impl Outage {
    fn of(saved: &State) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("vault.json");
        let kept = directory.path().join("kept");
        saved.save(&path).unwrap();
        std::fs::rename(&path, &kept).unwrap();
        std::fs::create_dir(&path).unwrap();
        Self {
            _directory: directory,
            path,
            kept,
        }
    }

    fn end(&self) {
        std::fs::remove_dir(&self.path).unwrap();
        std::fs::rename(&self.kept, &self.path).unwrap();
    }
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

fn set(values: &[&str]) -> BTreeSet<String> {
    strings(values).into_iter().collect()
}

fn saved_state() -> State {
    let mut saved = State {
        now_offer_answered: true,
        agents_offer_answered: true,
        open_area: Some("health".into()),
        now_collapsed: set(&["pins"]),
        now_expanded: set(&["hidden"]),
        recent: vec![("b.md".into(), 2), ("a.md".into(), 1)],
        pinned: strings(&["a.md", "Work", "b.md"]),
        archive_shortcuts: Some(ArchiveShortcuts {
            root: "/archive".into(),
            vault_id: "id".into(),
            recent: vec![("old.md".into(), 1)],
            pinned: strings(&["old-pin.md"]),
        }),
        collapsed: [Section::Folders].into(),
        properties_collapsed: true,
        open_drafts_collapsed: true,
        show_hidden: true,
        first_seen: [("b.md".to_owned(), 77)].into(),
        baseline_taken: true,
        stignore_declined: true,
        recent_projects: strings(&["P1", "P2"]),
        recent_t3_projects: strings(&["t1"]),
        nav_all_vault: set(&["P1"]),
        ..State::default()
    };
    saved.set_now_enabled(true);
    saved.select_left_mode(LeftMode::Tree);
    saved.choose_all_files(true);
    saved
}

#[test]
fn an_untouched_session_gets_the_saved_state_back_whole() {
    let saved = saved_state();
    let outage = Outage::of(&saved);
    let mut state = State::load(&outage.path);
    assert!(state.is_unread());
    // What a start does on its own is no choice of the user.
    assert!(!state.initialize_now());
    state.baseline_taken = true;
    state.first_seen.insert("b.md".into(), 0);
    assert!(state.save(&outage.path).is_err());
    assert!(state.clone().save_unread(&outage.path).is_err());
    assert!(read_again(&outage.path).is_none());
    outage.end();
    assert!(state.recover(read_again(&outage.path).unwrap()));
    assert_eq!(state, saved);
    assert!(!state.recover(State::default()), "decided once");
    assert_eq!(state, saved);
}

#[test]
fn choices_of_the_session_win_and_lists_are_joined() {
    let outage = Outage::of(&saved_state());
    let mut state = State::load(&outage.path);
    state.record_open("a.md", 9);
    state.toggle_pin("new.md");
    state.toggle_pin("b.md");
    // Pinned again by mistake, then removed on purpose.
    state.toggle_pin("a.md");
    state.toggle_pin("a.md");
    state.set_now_enabled(false);
    state.choose_all_files(false);
    state.open_area = Some("work".into());
    state.now_collapsed.insert("changes".into());
    state.recent_projects = strings(&["P3", "P2"]);
    state.recent_t3_projects = strings(&["t2"]);
    state.nav_all_vault.insert("P3".into());
    outage.end();
    state.save_unread(&outage.path).unwrap();

    let after = State::load(&outage.path);
    assert_eq!(after.pinned, ["Work", "b.md", "new.md"]);
    assert_eq!(after.recent, [("a.md".into(), 9), ("b.md".into(), 2)]);
    assert!(!after.now_enabled());
    assert!(!after.all_files());
    assert_eq!(after.open_area.as_deref(), Some("work"));
    assert_eq!(after.now_collapsed, set(&["changes", "pins"]));
    assert_eq!(after.recent_projects, ["P3", "P2", "P1"]);
    assert_eq!(after.recent_t3_projects, ["t2", "t1"]);
    assert_eq!(after.nav_all_vault, set(&["P1", "P3"]));
    // Not touched: as saved.
    assert!(after.show_hidden && after.properties_collapsed && after.stignore_declined);
    assert!(after.is_collapsed(Section::Folders));
    assert_eq!(after.first_seen["b.md"], 77);
    assert_eq!(
        after.archive_shortcuts,
        saved_state().archive_shortcuts,
        "an import that is already done"
    );
}

#[test]
fn renames_and_cleared_recents_reach_the_saved_entries() {
    let outage = Outage::of(&State {
        pinned: strings(&["Work/a.md", "Work", "keep.md", "drop.md"]),
        ..saved_state()
    });
    let mut state = State::load(&outage.path);
    state.record_open("early.md", 5);
    state.toggle_pin("drop.md");
    state.toggle_pin("drop.md");
    state.follow_move("drop.md", "dropped.md");
    state.follow_move("Work", "Home");
    assert_eq!(state.clear_recent().len(), 1);
    state.record_open("later.md", 6);
    let mut undone = state.clone();
    undone.restore_recent(vec![("early.md".into(), 5)]);
    outage.end();
    let saved = read_again(&outage.path).unwrap();
    assert!(state.recover(saved.clone()) && undone.recover(saved));
    assert_eq!(state.pinned, ["Home/a.md", "Home", "keep.md"]);
    assert_eq!(state.recent, [("later.md".into(), 6)]);
    assert!(state.archive_shortcuts.unwrap().recent.is_empty());
    assert_eq!(undone.recent.len(), 3);
}

/// `reader-ui.json` overrides these copies at any start, so it does here too.
#[test]
fn a_restored_layout_keeps_its_sections() {
    let mut state = State::unread();
    state.restore_layout(&Default::default());
    assert!(state.recover(saved_state()));
    assert!(!state.show_hidden && !state.properties_collapsed);
    assert!(!state.is_collapsed(Section::Folders));
}

#[test]
fn a_missing_file_is_a_new_state() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("vault.json");
    let mut state = State::load(&path);
    assert!(!state.is_unread());
    assert!(state.initialize_now());
    state.save(&path).unwrap();
    assert_eq!(State::load(&path), state);
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[test]
fn invalid_contents_are_set_aside_before_the_first_save() {
    for contents in [&b"{ not json"[..], br#"{"pinned":{"schema":2}}"#] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("vault.json");
        std::fs::write(&path, contents).unwrap();
        let mut state = State::load(&path);
        assert!(!state.is_unread());
        assert_eq!(
            std::fs::read(&path).unwrap(),
            contents,
            "a load moves nothing"
        );
        for pin in ["a.md", "b.md"] {
            state.toggle_pin(pin);
            state.save(&path).unwrap();
        }
        assert_eq!(State::load(&path).pinned, ["a.md", "b.md"]);
        let kept: Vec<_> = std::fs::read_dir(directory.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|file| *file != path)
            .collect();
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(std::fs::read(&kept[0]).unwrap(), contents);
    }
}
