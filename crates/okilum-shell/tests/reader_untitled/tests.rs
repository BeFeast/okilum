use gpui::{px, size, TestAppContext, VisualTestContext};
use okilum_shell::reader_untitled_fixture::{
    install_reader_registry, sidebar_now, test_init_and_bind_keys, todays_note, UntitledReader,
    UntitledRef, NEW_SCRATCH_KEY,
};
use okilum_shell_kit::draft_types::by_extension;
use okilum_shell_platform::reader_untitled::{
    collect, create, document, list, recovery_directory, FILE, SAVED, SAVED_LIFETIME,
};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

const LATER: u64 = 172_800;

/// Real time for the watcher and writers, test time for the Reader's
/// timers, until `done` holds or ~15 s are up.
fn settle(
    visual: &mut VisualTestContext,
    reader: &UntitledReader,
    what: &str,
    done: impl Fn(&UntitledRef<'_>) -> bool,
) {
    for _ in 0..150 {
        std::thread::sleep(Duration::from_millis(100));
        visual.executor().advance_clock(Duration::from_millis(300));
        visual.run_until_parked();
        if reader.read_with(visual, &done) {
            return;
        }
    }
    let state = reader.read_with(visual, |r| {
        format!(
            "root={:?} rel={:?} single={} editing={} loading={:?} notice={:?}",
            r.vault_root(),
            r.current_rel(),
            r.single_file(),
            r.editing(),
            r.loading_active(),
            r.link_notice()
        )
    });
    panic!("not reached after 15 s: {what}; {state}");
}

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        test_init_and_bind_keys(cx);
    });
}

fn open_single<'a>(
    cx: &'a mut TestAppContext,
    file: &Path,
    session: &Path,
) -> (UntitledReader, &'a mut VisualTestContext) {
    let (reader, visual) = UntitledReader::open(cx, file, session);
    visual.simulate_resize(size(px(1400.), px(900.)));
    visual.run_until_parked();
    (reader, visual)
}

/// #3182 review: an untitled draft's folder is app state, not a vault.
/// Today's note there is refused: nothing is published into the draft
/// folder and the draft keeps its text and its Save As.
#[gpui::test]
fn todays_note_is_refused_in_an_untitled_draft(cx: &mut TestAppContext) {
    init(cx);
    let temp = tempfile::tempdir().unwrap();
    let docs = temp.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    let docs = docs.canonicalize().unwrap();
    std::fs::write(docs.join("Start.md"), "# Start\n").unwrap();
    let session = temp.path().join("state");
    let (reader, visual) = open_single(cx, &docs.join("Start.md"), &session);
    reader.update(visual, |r| r.new_untitled());
    settle(visual, &reader, "the draft is open for typing", |r| {
        r.current_draft().is_some() && r.editing()
    });
    visual.simulate_input("Keep me");
    visual.run_until_parked();
    let folder = reader.read_with(visual, |r| {
        assert_eq!(r.source_text().as_deref(), Some("Keep me"));
        r.current_draft().unwrap()
    });
    let today = todays_note();
    reader.update(visual, |r| r.open_daily_note());
    visual.run_until_parked();
    assert!(!folder.join(&today).exists(), "no daily note in app state");
    assert!(!docs.join(&today).exists());
    let notes: Vec<_> = std::fs::read_dir(&folder)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.to_lowercase().ends_with(".md"))
        .collect();
    assert_eq!(notes, [FILE], "only the draft itself");
    reader.read_with(visual, |r| {
        assert_eq!(r.current_draft().as_deref(), Some(folder.as_path()));
        assert_eq!(r.current_rel(), FILE);
        assert_eq!(r.source_text().as_deref(), Some("Keep me"));
        assert!(
            r.link_notice()
                .is_some_and(|notice| notice.contains("needs a vault")),
            "the refusal says why: {:?}",
            r.link_notice()
        );
    });
}

/// #1528 end to end: New untitled file needs no name; its text reaches
/// Okilum's own storage while typing, so a kill loses nothing; after a
/// restart Recent lists it with an «Unsaved» badge; Save proposes the
/// folder it came from and the saved file replaces the draft.
#[gpui::test]
fn untitled_draft_survives_a_kill_and_saves_beside_its_source(cx: &mut TestAppContext) {
    init(cx);
    let temp = tempfile::tempdir().unwrap();
    let docs = temp.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    let docs = docs.canonicalize().unwrap();
    std::fs::write(docs.join("Start.md"), "# Start\n").unwrap();
    let session = temp.path().join("state");

    let (reader, visual) = open_single(cx, &docs.join("Start.md"), &session);
    reader.update(visual, |r| {
        let view = r.view();
        assert!(
            view.single_file(),
            "positive control: a file opened on its own"
        );
        assert_eq!(view.current_rel(), "Start.md");
        assert!(view.current_draft().is_none());
        r.new_untitled();
    });
    settle(visual, &reader, "the draft is open for typing", |r| {
        r.current_draft().is_some() && r.editing()
    });
    let draft = reader.read_with(visual, |r| r.vault_root().join(FILE));
    assert!(draft.starts_with(session.canonicalize().unwrap()));
    assert_eq!(std::fs::read_to_string(&draft).unwrap(), "");
    visual.simulate_input("Shopping list\nmilk");
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        // Positive control: the keystrokes reached the draft's editor.
        assert_eq!(r.source_text().as_deref(), Some("Shopping list\nmilk"));
    });
    // Nothing explicit: autosave alone must put the text on disk.
    for _ in 0..150 {
        if std::fs::read_to_string(&draft).unwrap_or_default() == "Shopping list\nmilk" {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        visual.executor().advance_clock(Duration::from_millis(300));
        visual.run_until_parked();
    }
    assert_eq!(
        std::fs::read_to_string(&draft).unwrap(),
        "Shopping list\nmilk",
        "the text is durable before any close: a kill now loses nothing"
    );
    // Kill: the window goes away without Save or any question.
    reader.update(visual, |r| r.remove_window());
    visual.run_until_parked();
    // A killed process holds no editor lock: release this one's too.
    drop(reader);
    visual.run_until_parked();
    // The draft had a pasted image, which lives below the draft folder
    // until Save, and an embed of it.
    let folder = draft.parent().unwrap().to_path_buf();
    let image = Path::new("@Assets/Images/Pasted image 1.png");
    std::fs::create_dir_all(folder.join(image).parent().unwrap()).unwrap();
    std::fs::write(folder.join(image), b"pasted").unwrap();
    std::fs::write(&draft, "Shopping list\nmilk\n![[Pasted image 1.png]]\n").unwrap();

    // Restart on the original file.
    let (reader, visual) = open_single(cx, &docs.join("Start.md"), &session);
    reader.update(visual, |r| r.toggle_recent_gallery());
    let draft_path = draft.to_string_lossy().into_owned();
    settle(visual, &reader, "Recent lists the draft", |r| {
        r.recent_gallery_entries()
            .iter()
            .any(|entry| entry.path == draft_path && entry.unsaved)
    });
    reader.read_with(visual, |r| {
        let entries = r.recent_gallery_entries();
        assert_eq!(entries[0].path, draft_path, "unsaved drafts lead");
        assert_eq!(entries[0].label, "Shopping list");
        let start = docs.join("Start.md").to_string_lossy().into_owned();
        assert!(
            entries
                .iter()
                .any(|entry| entry.path == start && !entry.unsaved),
            "the file on screen is listed too: {entries:?}"
        );
    });
    visual.update(|window, _| window.refresh());
    visual.run_until_parked();
    assert!(visual.debug_bounds("recent-gallery-overlay").is_some());
    assert!(
        visual.debug_bounds("recent-gallery-unsaved-0").is_some(),
        "the draft's card carries the Unsaved badge"
    );
    // The gallery opened on the file on screen; the draft card arrived
    // from the background read before it, and selection stayed put.
    reader.read_with(visual, |r| {
        let start = docs.join("Start.md").to_string_lossy().into_owned();
        assert_eq!(r.gallery_selection(), Some(start));
    });
    visual.simulate_keystrokes("left");
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert_eq!(r.gallery_selection().as_deref(), Some(draft_path.as_str()));
    });
    visual.simulate_keystrokes("enter");
    settle(visual, &reader, "the draft is back on screen", |r| {
        r.current_draft().is_some() && r.note_source().contains("milk")
    });

    // Save: the dialog starts in the folder the draft came from.
    reader.update(visual, |r| r.focus());
    visual.simulate_keystrokes("secondary-s");
    visual.run_until_parked();
    assert!(visual.did_prompt_for_new_path(), "Save asks where");
    let proposed = Rc::new(std::cell::RefCell::new(None));
    let saved = docs.join("Shopping list.md");
    visual.simulate_new_path_selection({
        let (proposed, saved) = (proposed.clone(), saved.clone());
        move |directory| {
            *proposed.borrow_mut() = Some(directory.to_path_buf());
            Some(saved)
        }
    });
    settle(visual, &reader, "the saved file replaces the draft", |r| {
        r.current_rel() == "Shopping list.md" && r.current_draft().is_none()
    });
    assert_eq!(proposed.borrow().as_deref(), Some(docs.as_path()));
    assert_eq!(
        std::fs::read_to_string(&saved).unwrap(),
        "Shopping list\nmilk\n![[Shopping list attachments/@Assets/Images/Pasted image 1.png]]\n",
        "the embed points into the attachments folder"
    );
    assert_eq!(
        std::fs::read(docs.join("Shopping list attachments").join(image)).unwrap(),
        b"pasted",
        "the attachment travels with the saved file under its own name"
    );
    settle(visual, &reader, "the saved draft leaves Recent", |_| {
        list(&session).is_empty()
    });
    collect(&session, sidebar_now());
    assert!(folder.join(image).exists(), "kept for a while after Save");
    collect(&session, sidebar_now() + SAVED_LIFETIME + 60);
    assert!(!folder.exists(), "removed once retired and expired");
    reader.read_with(visual, |r| assert!(r.single_file()));
}

/// #3474 end to end in a window: typed text survives Change type, the
/// window shows the draft under its new name without asking to save a
/// «deleted» note, and Save proposes and keeps the new extension.
#[gpui::test]
fn change_type_reopens_the_draft_and_saves_with_its_extension(cx: &mut TestAppContext) {
    init(cx);
    let temp = tempfile::tempdir().unwrap();
    let docs = temp.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    let docs = docs.canonicalize().unwrap();
    std::fs::write(docs.join("Start.md"), "# Start\n").unwrap();
    let session = temp.path().join("state");
    let (reader, visual) = open_single(cx, &docs.join("Start.md"), &session);
    reader.update(visual, |r| r.new_untitled());
    settle(visual, &reader, "the draft is open for typing", |r| {
        r.current_draft().is_some() && r.editing()
    });
    visual.simulate_input("const lantern = 42;");
    visual.run_until_parked();
    let folder = reader.read_with(visual, |r| {
        // Positive control: the keystrokes reached the Markdown draft.
        assert_eq!(r.current_rel(), FILE);
        assert_eq!(r.source_text().as_deref(), Some("const lantern = 42;"));
        r.current_draft().unwrap()
    });
    let js = by_extension("js").unwrap();
    reader.update(visual, |r| r.change_draft_type(js));
    settle(
        visual,
        &reader,
        "the draft shows under its new name",
        // A code draft shows as a file preview with its own editor.
        |r| {
            r.selected_file() == "Untitled.js"
                && r.source_text().is_some_and(|text| text.contains("lantern"))
        },
    );
    assert!(
        !visual.update(gpui_component::WindowExt::has_active_dialog),
        "no «Save this note’s contents?» for the renamed draft"
    );
    reader.read_with(visual, |r| {
        assert!(!r.has_deleted_note());
        assert_eq!(r.current_draft().as_deref(), Some(folder.as_path()));
    });
    assert!(!folder.join(FILE).exists());
    assert_eq!(
        std::fs::read_to_string(folder.join("Untitled.js")).unwrap(),
        "const lantern = 42;"
    );

    reader.update(visual, |r| r.save_draft_as());
    visual.run_until_parked();
    assert!(visual.did_prompt_for_new_path(), "Save asks where");
    // A name typed without an extension keeps the draft's type.
    visual.simulate_new_path_selection(|_| Some(docs.join("lantern")));
    settle(visual, &reader, "the saved file replaces the draft", |r| {
        r.selected_file() == "lantern.js" && r.current_draft().is_none()
    });
    assert_eq!(
        std::fs::read_to_string(docs.join("lantern.js")).unwrap(),
        "const lantern = 42;",
        "saved as typed, no link rewriting for code"
    );
}

#[gpui::test]
fn only_one_change_type_request_starts_per_draft(cx: &mut TestAppContext) {
    init(cx);
    let temp = tempfile::tempdir().unwrap();
    let session = temp.path().join("state");
    let file = create(&session, None).unwrap();
    std::fs::write(&file, "const lantern = 42;").unwrap();
    let (reader, visual) = open_single(cx, &file, &session);
    settle(visual, &reader, "the draft is open", |r| {
        r.current_draft().is_some()
    });
    reader.update(visual, |r| {
        let before = r.view().watcher_generation();
        r.change_draft_type(by_extension("js").unwrap());
        let first = r.view().watcher_generation();
        assert_ne!(before, first, "the first request started");
        r.change_draft_type(by_extension("json").unwrap());
        assert_eq!(
            r.view().watcher_generation(),
            first,
            "the second request did not start"
        );
    });
    settle(visual, &reader, "the first request wins", |r| {
        r.selected_file() == "Untitled.js"
    });
    assert!(!file.exists());
    assert!(!file.with_extension("json").exists());
    assert_eq!(
        std::fs::read_to_string(file.with_extension("js")).unwrap(),
        "const lantern = 42;"
    );
}

#[gpui::test]
fn failed_change_type_does_not_recreate_a_missing_markdown_draft(cx: &mut TestAppContext) {
    init(cx);
    let temp = tempfile::tempdir().unwrap();
    let session = temp.path().join("state");
    let file = create(&session, None).unwrap();
    let (reader, visual) = open_single(cx, &file, &session);
    settle(visual, &reader, "the draft is open", |r| {
        r.current_draft().is_some()
    });

    let mut generation = 0;
    reader.update(visual, |r| {
        generation = r.view().preparation_generation();
        r.change_draft_type(by_extension("js").unwrap());
        std::fs::remove_file(&file).unwrap();
    });
    visual.run_until_parked();
    reader.read_with(visual, |r| {
        assert_eq!(r.preparation_generation(), generation);
    });
    assert!(!file.exists());
    assert!(!file.with_extension("js").exists());
}

#[gpui::test]
fn change_draft_type_completion_after_navigation_preserves_deleted_note_guard(
    cx: &mut TestAppContext,
) {
    init(cx);
    let temp = tempfile::tempdir().unwrap();
    let docs = temp.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    let docs = docs.canonicalize().unwrap();
    let keep = docs.join("Keep.md");
    std::fs::write(&keep, "# Keep me\n\nOnly copy in Read view.\n").unwrap();
    let session = temp.path().join("state");
    let (reader, visual) = open_single(cx, &keep, &session);

    reader.update(visual, |r| r.new_untitled());
    settle(visual, &reader, "the draft is open for typing", |r| {
        r.current_draft().is_some() && r.editing()
    });
    let folder = reader.read_with(visual, |r| r.current_draft().unwrap());
    let draft_file = document(&folder).unwrap();
    reader.update(visual, |r| {
        assert!(r.release_draft_editor(&draft_file));
    });
    let recovery = recovery_directory(&session);
    let lock = okilum_core::file_editor::FileEditor::open(&draft_file, &recovery).unwrap();

    let js = by_extension("js").unwrap();
    reader.update(visual, |r| r.change_draft_type(js));

    // Navigate away while the background retype retry loop is still waiting.
    reader.update(visual, |r| r.open_single_file(keep.clone()));
    settle(visual, &reader, "Keep.md is open", |r| {
        r.selected_file() == "Keep.md" && r.note_source().contains("Only copy")
    });
    std::fs::remove_file(&keep).unwrap();
    reader.update(visual, |r| {
        assert!(r.track_deleted_note());
        assert!(r.view().has_deleted_note());
    });

    drop(lock);
    settle(visual, &reader, "draft renamed on disk", |_| {
        folder.join("Untitled.js").is_file()
    });
    visual.run_until_parked();

    reader.read_with(visual, |r| {
        assert_eq!(r.selected_file(), "Keep.md");
        assert!(
            r.has_deleted_note(),
            "late retype completion must not clear another note's deleted-note guard"
        );
        assert!(
            !r.left_deleted_note(),
            "late retype completion must not authorize leaving another deleted note"
        );
    });
}

#[gpui::test]
fn type_picker_acceptance_after_navigation_does_not_retype_other_draft(cx: &mut TestAppContext) {
    init(cx);
    let temp = tempfile::tempdir().unwrap();
    let session = temp.path().join("state");
    std::fs::create_dir_all(&session).unwrap();
    let draft_a = create(&session, None).unwrap();
    let draft_b = create(&session, None).unwrap();
    std::fs::write(&draft_a, "Draft A\n").unwrap();
    std::fs::write(&draft_b, "Draft B\n").unwrap();

    let (reader, visual) = open_single(cx, &draft_a, &session);
    settle(visual, &reader, "draft A open", |r| {
        r.current_draft().as_deref() == draft_a.parent()
    });

    reader.update(visual, |r| r.choose_draft_type());
    let picker = reader.read_with(visual, |r| r.type_picker().expect("picker open"));

    // Navigate to draft B while the picker captured draft A.
    reader.update(visual, |r| r.open_single_file(draft_b.clone()));
    settle(visual, &reader, "draft B open", |r| {
        r.current_draft().as_deref() == draft_b.parent()
    });

    // Pick a non-Markdown type in the stale picker and accept it.
    picker.update_in(visual, |picker, window, cx| {
        picker.step(1, cx);
        picker.accept(window, cx);
    });
    visual.run_until_parked();

    assert!(
        draft_b.is_file(),
        "stale picker acceptance must not retype draft B"
    );
    assert!(
        draft_a.is_file(),
        "stale picker acceptance must not retype draft A either"
    );
}

#[gpui::test]
fn non_authoritative_recognized_sibling_is_not_current_draft(cx: &mut TestAppContext) {
    init(cx);
    let temp = tempfile::tempdir().unwrap();
    let session = temp.path().join("state");
    std::fs::create_dir_all(&session).unwrap();
    let md = create(&session, None).unwrap();
    std::fs::write(&md, "# Authoritative draft\n").unwrap();
    let attachment = md.parent().unwrap().join("Untitled.txt");
    std::fs::write(&attachment, "attachment text\n").unwrap();

    let (reader, visual) = open_single(cx, &attachment, &session);
    settle(visual, &reader, "attachment opened", |r| {
        r.selected_file() == "Untitled.txt"
    });
    reader.read_with(visual, |r| {
        assert!(
            r.current_draft().is_none(),
            "Untitled.txt attachment must not be treated as the draft document when Untitled.md is authoritative"
        );
    });
}

/// Re-review P1-2: an edit to the draft made outside this window while
/// the Save dialog is open is never overwritten. Both are kept: the saved
/// file has this window's text, the draft keeps the other edit and stays
/// an unsaved draft in Recent.
#[gpui::test]
fn an_edit_elsewhere_during_save_keeps_both(cx: &mut TestAppContext) {
    init(cx);
    let temp = tempfile::tempdir().unwrap();
    let docs = temp.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    let docs = docs.canonicalize().unwrap();
    let session = temp.path().join("state");
    let draft = create(&session, Some(&docs)).unwrap();
    std::fs::write(&draft, "Mine\n").unwrap();
    let (reader, visual) = open_single(cx, &draft, &session);
    settle(visual, &reader, "the draft is on screen", |r| {
        r.current_draft().is_some() && r.note_source().contains("Mine")
    });
    reader.update(visual, |r| r.focus());
    visual.simulate_keystrokes("secondary-s");
    visual.run_until_parked();
    assert!(visual.did_prompt_for_new_path(), "Save asks where");
    // Meanwhile something else writes the draft file.
    std::fs::write(&draft, "Theirs\n").unwrap();
    let saved = docs.join("Mine.md");
    visual.simulate_new_path_selection({
        let saved = saved.clone();
        move |_| Some(saved)
    });
    settle(visual, &reader, "the saved file is on screen", |r| {
        r.current_rel() == "Mine.md"
    });
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "Mine\n");
    assert_eq!(
        std::fs::read_to_string(&draft).unwrap(),
        "Theirs\n",
        "the other edit is never overwritten"
    );
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(50));
        visual.executor().advance_clock(Duration::from_millis(300));
        visual.run_until_parked();
    }
    let listed = list(&session);
    assert_eq!(listed.len(), 1, "the draft stays unsaved in Recent");
    assert_eq!(listed[0].label, "Theirs");
    collect(&session, sidebar_now() + LATER);
    assert!(draft.exists());
}

/// Re-review 4: when the post-check refuses, Save leaves nothing behind
/// and the draft is not retired: still on screen, unchanged, in Recent.
#[gpui::test]
fn a_refused_post_check_keeps_the_draft_unretired(cx: &mut TestAppContext) {
    init(cx);
    let temp = tempfile::tempdir().unwrap();
    let docs = temp.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    let docs = docs.canonicalize().unwrap();
    let session = temp.path().join("state");
    let draft = create(&session, Some(&docs)).unwrap();
    let folder = draft.parent().unwrap().to_path_buf();
    std::fs::write(folder.join("a.png"), b"image").unwrap();
    let text = "Mine ![p][p] ![q][q]\n\n[p]: a.png\n\n- [q]: a.png\n";
    std::fs::write(&draft, text).unwrap();
    let (reader, visual) = open_single(cx, &draft, &session);
    settle(visual, &reader, "the draft is on screen", |r| {
        r.current_draft().is_some() && r.note_source().contains("Mine")
    });
    reader.update(visual, |r| r.focus());
    visual.simulate_keystrokes("secondary-s");
    visual.run_until_parked();
    assert!(visual.did_prompt_for_new_path(), "Save asks where");
    visual.simulate_new_path_selection({
        let saved = docs.join("Mine.md");
        move |_| Some(saved)
    });
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(50));
        visual.executor().advance_clock(Duration::from_millis(300));
        visual.run_until_parked();
    }
    assert!(
        std::fs::read_dir(&docs).unwrap().next().is_none(),
        "nothing is left in the destination"
    );
    assert_eq!(std::fs::read_to_string(&draft).unwrap(), text);
    assert!(!folder.join(SAVED).exists(), "never retired");
    assert_eq!(list(&session).len(), 1, "still unsaved in Recent");
    reader.read_with(visual, |r| {
        assert!(r.current_draft().is_some(), "the draft stays on screen")
    });
    collect(&session, sidebar_now() + LATER);
    assert!(draft.exists());
}

/// In a single-file window New note proposes the open file's folder, not
/// the tree selection (#1528); explicit destinations and New Folder keep
/// the tree's.
#[gpui::test]
fn single_file_new_note_goes_beside_the_open_file(cx: &mut TestAppContext) {
    init(cx);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("folder");
    std::fs::create_dir_all(root.join("Child")).unwrap();
    std::fs::write(root.join("Start.md"), "# Start\n").unwrap();
    std::fs::write(root.join("Child/Next.md"), "# Next\n").unwrap();
    let (reader, visual) = open_single(cx, &root.join("Start.md"), &temp.path().join("state"));
    reader.update(visual, |r| {
        assert!(r.view().single_file());
        r.load_quick_folder("Child");
        r.open_note("Child/Next.md");
    });
    visual.run_until_parked();
    reader.update(visual, |r| {
        assert_eq!(r.view().selected_file(), "Child/Next.md");
        // A real, unrelated selection is the positive control: without
        // the fix New note proposes the root instead of Child.
        r.set_tree_cursor(Some("Start.md".into()));
        assert_eq!(r.view().selected_creation_folder().as_deref(), Some(""));
        r.new_note(None);
        assert_eq!(r.view().creation_folder(), Some("Child"));
        r.set_creation_input("Sibling");
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(root.join("Child/Sibling.md").is_file());
    assert!(!root.join("Sibling.md").exists());
    reader.update(visual, |r| {
        assert!(
            r.view().single_file(),
            "creating a file never enrolls a vault"
        );
        r.new_note(Some(""));
        assert_eq!(r.view().creation_folder(), Some(""));
        r.cancel_creation();
        r.set_tree_cursor(Some("Start.md".into()));
        r.new_folder();
        assert_eq!(r.view().creation_folder(), Some(""));
        r.cancel_creation();
    });
}

/// #3458: the primary New scratch shortcut works from a single-file window
/// (opening a draft in place) and from the start screen (app-level handler).
#[gpui::test]
fn new_scratch_shortcut_opens_draft_from_single_file_window(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        test_init_and_bind_keys(cx);
        install_reader_registry(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let docs = temp.path().join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    let docs = docs.canonicalize().unwrap();
    std::fs::write(docs.join("Start.md"), "# Start\n").unwrap();
    let session = temp.path().join("state");
    let (reader, visual) = open_single(cx, &docs.join("Start.md"), &session);
    reader.read_with(visual, |r| {
        assert!(r.single_file());
        assert!(r.current_draft().is_none());
    });
    visual.simulate_keystrokes(NEW_SCRATCH_KEY);
    settle(
        visual,
        &reader,
        "the primary New scratch shortcut opens a draft in a single-file window",
        |r| r.current_draft().is_some() && r.editing(),
    );
}
