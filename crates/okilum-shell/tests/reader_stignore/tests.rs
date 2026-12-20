use ::core::prelude::v1::test;
use gpui::*;
use okilum_core::syncthing_ignore::{Status, BLOCK_COMMENT, MARKER};
use okilum_shell::reader_editor_fixture::{bind_keys, test_init, EditorReader, Opts};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const BEFORE: &[u8] = b".archive-index\n// kept as it is\n/.claude/worktrees\n";

/// A vault in a temporary directory; `ignore` is the `.stignore` it starts with.
fn vault(syncthing: bool, ignore: Option<&[u8]>) -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("Note.md"), "# Note\n").unwrap();
    if syncthing {
        std::fs::create_dir(root.join(MARKER)).unwrap();
    }
    if let Some(ignore) = ignore {
        std::fs::write(root.join(".stignore"), ignore).unwrap();
    }
    (temp, root)
}

fn open<'a>(
    cx: &'a mut TestAppContext,
    temp: &tempfile::TempDir,
    root: &Path,
) -> (EditorReader, &'a mut VisualTestContext) {
    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(root.to_owned()),
            note: Some("Note.md".into()),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        },
        cx,
    );
    visual.run_until_parked();
    (reader, visual)
}

fn shown(visual: &mut VisualTestContext, id: &'static str) -> bool {
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.debug_bounds(id).is_some()
}

/// The toast leaves with a short exit transition; give it that, far below its own lifetime.
fn gone(visual: &mut VisualTestContext, id: &'static str) -> bool {
    visual.executor().advance_clock(Duration::from_secs(1));
    visual.run_until_parked();
    !shown(visual, id)
}

fn click(visual: &mut VisualTestContext, id: &'static str) {
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let bounds = visual
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("{id} is shown"));
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
}

fn ignore(root: &Path) -> Vec<u8> {
    std::fs::read(root.join(".stignore")).unwrap()
}

fn status(reader: &EditorReader, visual: &mut VisualTestContext) -> Option<Status> {
    reader.read_with(visual, |r| r.stignore_status())
}

fn setup(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        test_init(cx);
        bind_keys(cx);
    });
}

#[gpui::test]
fn a_syncthing_vault_without_the_block_is_offered_and_nothing_is_written_before_the_click(
    cx: &mut TestAppContext,
) {
    setup(cx);
    let (temp, root) = vault(true, Some(BEFORE));
    let (reader, visual) = open(cx, &temp, &root);
    assert!(
        matches!(status(&reader, visual), Some(Status::Missing(_))),
        "positive control: the lines are found missing"
    );
    assert!(shown(visual, "stignore-add"), "the offer is shown");
    assert_eq!(ignore(&root), BEFORE, "an offer writes nothing");
    // Time passes, the offer goes away on its own: still nothing written.
    visual.executor().advance_clock(Duration::from_secs(25));
    visual.run_until_parked();
    assert!(!shown(visual, "stignore-add"), "the offer is not sticky");
    assert_eq!(ignore(&root), BEFORE, "an ignored offer writes nothing");
    // It is not offered again in this launch, even when the vault is checked again.
    reader.update_in(visual, |r, window| r.check_stignore(window));
    visual.run_until_parked();
    assert!(!shown(visual, "stignore-add"), "once per launch and vault");
    assert_eq!(ignore(&root), BEFORE);
}

#[gpui::test]
fn the_button_appends_the_block_and_the_vault_is_not_offered_again(cx: &mut TestAppContext) {
    setup(cx);
    let (temp, root) = vault(true, Some(BEFORE));
    {
        let (reader, visual) = open(cx, &temp, &root);
        assert!(shown(visual, "stignore-add"), "positive control");
        click(visual, "stignore-add");
        let after = ignore(&root);
        assert!(after.starts_with(BEFORE), "every other byte stays");
        let appended = String::from_utf8(after[BEFORE.len()..].to_vec()).unwrap();
        assert_eq!(
            appended,
            format!("\n{BLOCK_COMMENT}\n.okilum-index\n.okilum-save-*\n")
        );
        assert_eq!(status(&reader, visual), Some(Status::Covered));
        assert!(gone(visual, "stignore-add"), "the offer is closed");
    }
    let written = ignore(&root);
    // A new launch finds the lines and offers nothing.
    let (reader, visual) = open(cx, &temp, &root);
    assert_eq!(status(&reader, visual), Some(Status::Covered));
    assert!(!shown(visual, "stignore-add"));
    assert_eq!(ignore(&root), written);
}

#[gpui::test]
fn not_asking_for_this_vault_is_remembered_and_writes_nothing(cx: &mut TestAppContext) {
    setup(cx);
    let (temp, root) = vault(true, Some(BEFORE));
    {
        let (reader, visual) = open(cx, &temp, &root);
        assert!(shown(visual, "stignore-decline"), "positive control");
        click(visual, "stignore-decline");
        assert!(gone(visual, "stignore-decline"), "the offer is closed");
        reader.read_with(visual, |r| assert!(r.stignore_declined()));
        assert_eq!(ignore(&root), BEFORE, "declining writes nothing");
        visual.run_until_parked();
    }
    // The decline lives in the app state: a new launch does not offer, and still sees it missing.
    let (reader, visual) = open(cx, &temp, &root);
    assert!(matches!(status(&reader, visual), Some(Status::Missing(_))));
    assert!(
        !shown(visual, "stignore-add"),
        "not offered after a decline"
    );
    reader.read_with(visual, |r| assert!(r.stignore_declined()));
    assert_eq!(ignore(&root), BEFORE);
}

#[gpui::test]
fn a_vault_that_is_not_a_syncthing_folder_or_already_covers_the_lines_is_not_offered(
    cx: &mut TestAppContext,
) {
    setup(cx);
    // No `.stfolder`: an `.stignore` without the lines is none of Okilum's business.
    let (temp, root) = vault(false, Some(BEFORE));
    {
        let (reader, visual) = open(cx, &temp, &root);
        assert_eq!(status(&reader, visual), Some(Status::NotSyncthing));
        assert!(!shown(visual, "stignore-add"));
        assert_eq!(ignore(&root), BEFORE);
    }
    // A Syncthing folder that has them (the owner's own block).
    let covered = format!("{BLOCK_COMMENT}\n.okilum-index\n.okilum-save-*\n");
    let (temp, root) = vault(true, Some(covered.as_bytes()));
    let (reader, visual) = open(cx, &temp, &root);
    assert_eq!(status(&reader, visual), Some(Status::Covered));
    assert!(!shown(visual, "stignore-add"));
    assert_eq!(ignore(&root), covered.as_bytes());
}
