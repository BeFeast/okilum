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
    let snapshot = state.clone();
    assert!(snapshot.try_commit(&outage.path, 1).is_none());
    assert!(state.is_unread(), "until it is committed");
    outage.end();
    let committed = snapshot.try_commit(&outage.path, 1).unwrap();
    assert_eq!(state.settle(&snapshot, committed), Some(false));
    assert_eq!(state, saved);
    assert_eq!(state.settle(&snapshot, State::default()), None, "once");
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
    state.close(&outage.path, &Arc::default()).unwrap().commit();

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
    let saved = State::load(&outage.path);
    state.merge(saved.clone());
    undone.merge(saved);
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
    state.merge(saved_state());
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

/// Runs `meanwhile` after a recovery has read the file, before it writes.
fn recover_around(state: &State, path: &Path, meanwhile: impl FnOnce()) -> Result<()> {
    let mut meanwhile = Some(meanwhile);
    let commit = state.commit(path, 1, || {
        if let Some(meanwhile) = meanwhile.take() {
            meanwhile()
        }
    });
    commit.map(drop)
}

fn pins(pins: &[&str]) -> State {
    State {
        pinned: strings(pins),
        ..State::default()
    }
}

#[test]
fn a_save_during_the_recovery_is_kept() {
    let outage = Outage::of(&pins(&["a.md", "b.md"]));
    let mut state = State::load(&outage.path);
    state.toggle_pin("new.md");
    outage.end();
    recover_around(&state, &outage.path, || {
        pins(&["b.md", "c.md"]).save(&outage.path).unwrap();
    })
    .unwrap();
    let after = State::load(&outage.path);
    assert_eq!(after.pinned, ["b.md", "c.md", "new.md"]);
}

#[test]
fn a_file_that_never_rests_is_kept() {
    let outage = Outage::of(&pins(&["a.md"]));
    let state = State::load(&outage.path);
    outage.end();
    let mut saves = 0;
    let commit = state.commit(&outage.path, 1, || {
        saves += 1;
        pins(&[&format!("{saves}.md")]).save(&outage.path).unwrap();
    });
    assert!(commit.is_err());
    assert_eq!(saves, COMMIT_ATTEMPTS);
    assert_eq!(State::load(&outage.path).pinned, [format!("{saves}.md")]);
}

/// Invalid contents were read, and then the file fails while a rename over it
/// would still succeed.
#[cfg(unix)]
#[test]
fn invalid_contents_that_fail_to_reread_are_not_replaced() {
    let outage = Outage::of(&State::default());
    let unread = State::load(&outage.path);
    outage.end();
    std::fs::write(&outage.path, "{ newer").unwrap();
    let read = State::load(&outage.path);
    let fail = || {
        std::fs::remove_file(&outage.path).unwrap();
        std::os::unix::fs::symlink(&outage.path, &outage.path).unwrap();
    };
    let kept = || {
        std::fs::symlink_metadata(&outage.path)
            .unwrap()
            .is_symlink()
    };
    let recovered = recover_around(&unread, &outage.path, fail);
    assert!(recovered.is_err() && kept(), "during a recovery");
    assert!(read.save(&outage.path).is_err() && kept(), "a usual save");
}

#[test]
fn a_file_that_cannot_be_set_aside_is_not_replaced() {
    let directory = tempfile::tempdir().unwrap();
    assert!(set_aside(&directory.path().join("missing.json")).is_err());
}

#[test]
fn another_load_does_not_take_over_a_result() {
    let first = State::unread();
    let mut second = State::unread();
    assert_eq!(second.settle(&first, pins(&["a.md"])), None);
    assert!(second.is_unread() && second.pinned.is_empty());
}

#[test]
fn a_final_save_comes_before_older_snapshots_and_the_next_session() {
    let outage = Outage::of(&pins(&["a.md"]));
    let mut state = State::load(&outage.path);
    state.toggle_pin("dropped.md");
    let older = state.clone();
    state.toggle_pin("dropped.md");
    state.toggle_pin("b.md");
    outage.end();
    let last = state.close(&outage.path, &Arc::default()).unwrap();
    let mut next = State::open(&outage.path);
    assert!(next.is_unread(), "the final save is still to come");
    next.toggle_pin("c.md");
    // Whichever comes first, the older session is saved before the new one.
    let committed = next.try_commit(&outage.path, 1).unwrap();
    last.commit();
    assert!(older.try_commit(&outage.path, 1).is_none());
    assert_eq!(committed.pinned, ["a.md", "b.md", "c.md"]);
    assert_eq!(State::load(&outage.path).pinned, committed.pinned);
    assert!(!State::open(&outage.path).is_unread());
}

/// Changes made while the commit ran, and a rename that must not run twice.
#[test]
fn later_changes_join_the_committed_state() {
    let outage = Outage::of(&pins(&["a.md", "c.md"]));
    let mut state = State::load(&outage.path);
    state.follow_move("a.md", "b.md");
    state.follow_move("c.md", "a.md");
    state.toggle_pin("d.md");
    outage.end();
    let snapshot = state.clone();
    let committed = snapshot.try_commit(&outage.path, 1).unwrap();
    assert_eq!(committed.pinned, ["b.md", "a.md", "d.md"]);
    state.toggle_pin("d.md");
    state.toggle_pin("e.md");
    // A quit right here still has all of it.
    state.close(&outage.path, &Arc::default()).unwrap().commit();
    assert_eq!(State::load(&outage.path).pinned, ["b.md", "a.md", "e.md"]);
    assert_eq!(state.settle(&snapshot, committed), Some(true));
    assert_eq!(state.pinned, ["b.md", "a.md", "e.md"]);
}

#[test]
fn a_choice_that_was_taken_back_wins_over_the_saved_one() {
    let mut state = State::unread();
    for _ in 0..2 {
        state.toggle_section(Section::Folders);
        state.toggle_section(Section::Properties);
    }
    state.chose(Choice::NowCollapsed, "pins");
    state.chose(Choice::Drafts, "");
    state.chose(Choice::Hidden, "");
    state.merge(saved_state());
    assert!(!state.is_collapsed(Section::Folders) && !state.properties_collapsed);
    assert!(state.now_collapsed.is_empty() && !state.open_drafts_collapsed);
    assert!(!state.show_hidden);
    assert!(state.stignore_declined, "not touched");
    assert_eq!(state.now_expanded, set(&["hidden"]));
}

/// The second session removed what the first one had pinned.
#[test]
fn final_saves_run_in_the_order_the_sessions_ended() {
    let outage = Outage::of(&pins(&["a.md"]));
    let (mut first, mut second) = (State::load(&outage.path), State::load(&outage.path));
    first.toggle_pin("x.md");
    let first = first.close(&outage.path, &Arc::default()).unwrap();
    second.toggle_pin("x.md");
    second.toggle_pin("x.md");
    let second = second.close(&outage.path, &Arc::default()).unwrap();
    outage.end();
    second.commit();
    first.commit();
    assert_eq!(State::load(&outage.path).pinned, ["a.md"]);
}

#[test]
fn a_final_save_of_a_read_state_writes_only_a_pending_change() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("vault.json");
    let (state, saves) = (pins(&["a.md"]), Arc::new(Saves::default()));
    assert!(
        state.close(&path, &saves).is_none(),
        "nothing was asked for"
    );
    let sequence = saves.next(&path);
    // The save finishes after the session ended; another window saves then.
    let last = state.close(&path, &saves).unwrap();
    saves.saved(sequence);
    pins(&["b.md"]).save(&path).unwrap();
    last.commit();
    assert_eq!(State::load(&path).pinned, ["b.md"]);
}

/// Another window asks for a save before, while or after a recovery that was
/// itself asked for second. Only the older request is dropped.
#[test]
fn a_recovery_drops_only_saves_asked_for_before_its_own() {
    for (when, kept) in [(1, false), (3, true), (4, true)] {
        let outage = Outage::of(&pins(&["a.md"]));
        let mut state = State::load(&outage.path);
        state.toggle_pin("x.md");
        let (mine, other) = (Saves::default(), Saves::default());
        let mut asked = 0;
        let mut ask = |now| {
            if now == when {
                asked = other.next(&outage.path);
            }
        };
        ask(1);
        let sequence = mine.next(&outage.path);
        ask(3);
        outage.end();
        state.commit(&outage.path, sequence, || ask(4)).unwrap();
        let window = pins(&["a.md", "b.md"]);
        window.save_ordered(&outage.path, asked, &other).unwrap();
        let last = if kept { "b.md" } else { "x.md" };
        assert_eq!(State::load(&outage.path).pinned, ["a.md", last], "{when}");
    }
}
