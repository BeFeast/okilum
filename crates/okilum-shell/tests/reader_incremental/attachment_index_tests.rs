//! #2803 attachment-index regressions, moved from `src/reader_incremental/`.
use ::core::prelude::v1::test;
use gpui::TestAppContext;
use okilum_shell::reader_incremental_fixture::{
    self as harness, attachment_builds, init, ui_render, IncrementalReader,
};
use std::sync::Arc;
use std::time::Duration;

const NOTE: &str = "# Message\n\n![](diagram.png)\n\n[spec](file3_4.json)\n";

#[gpui::test]
fn edit2803_saves_and_ui_renders_reuse_the_background_attachment_index(cx: &mut TestAppContext) {
    cx.update(init);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(root.join("assets")).unwrap();
    for module in 0..20 {
        let dir = root.join(format!("integrations/module{module}/src"));
        std::fs::create_dir_all(&dir).unwrap();
        for file in 0..20 {
            std::fs::write(dir.join(format!("file{module}_{file}.json")), "{}\n").unwrap();
        }
    }
    std::fs::write(root.join("assets/diagram.png"), b"png").unwrap();
    std::fs::write(root.join("message.md"), NOTE).unwrap();
    std::fs::write(root.join("refs.md"), "Later: [new](new.png)\n").unwrap();
    let (reader, visual) = IncrementalReader::open(
        cx,
        root.clone(),
        "message.md",
        temp.path().join("cache"),
        temp.path().join("state"),
    );
    visual.run_until_parked();
    let index = visual.update(|_, cx| {
        assert!(reader.incremental_state_present(cx));
        assert!(
            reader.attachment_index_ready(cx),
            "background publication warms the index before the UI renders"
        );
        let before = attachment_builds();
        let rendered = ui_render(&reader.vault(cx), NOTE);
        assert_eq!(
            attachment_builds() - before,
            0,
            "a UI render builds no attachment index"
        );
        assert!(rendered.contains("assets/diagram.png"), "{rendered}");
        assert!(rendered.contains("file3_4.json"), "{rendered}");
        let mut cold = (*reader.vault(cx)).clone();
        cold.invalidate_attachment_index();
        let before = attachment_builds();
        assert_eq!(ui_render(&cold, NOTE), rendered);
        assert_eq!(attachment_builds() - before, 1, "positive control fired");
        reader.attachment_index_identity(cx).unwrap()
    });

    for round in 0..3 {
        let before = attachment_builds();
        if round == 0 {
            reader.toggle_source(visual);
        }
        reader.set_editing_value(&format!("{NOTE}\nedit {round} ![](diagram.png)\n"), visual);
        assert!(reader.save_source(visual));
        visual.run_until_parked();
        assert_eq!(
            attachment_builds() - before,
            0,
            "own save {round} rebuilt the attachment index"
        );
        visual.update(|_, cx| {
            assert!(
                !reader.incremental_active(cx),
                "the save batch was published"
            );
            assert_eq!(
                std::fs::read_to_string(root.join("message.md")).unwrap(),
                format!("{NOTE}\nedit {round} ![](diagram.png)\n")
            );
            assert_eq!(
                reader.attachment_index_identity(cx),
                Some(index),
                "a body-only save keeps the inventory index"
            );
        });
    }

    std::fs::write(root.join("assets/new.png"), b"png").unwrap();
    let before = attachment_builds();
    reader.queue_vault_mutation(
        okilum_core::Changes {
            directories: std::collections::BTreeSet::from(["assets".to_owned()]),
            ..Default::default()
        },
        visual,
    );
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert!(!reader.incremental_active(cx));
        assert_eq!(
            attachment_builds() - before,
            1,
            "the new attachment rebuilt the index exactly once, in the worker"
        );
        assert_eq!(
            reader.backlinks_len("assets/new.png", cx),
            1,
            "positive control: the affected file-link referrer was reparsed"
        );
        assert!(reader.attachment_index_ready(cx));
        assert_ne!(reader.attachment_index_identity(cx), Some(index));
        let published = attachment_builds();
        let rendered = ui_render(&reader.vault(cx), "![](new.png)");
        assert_eq!(
            attachment_builds(),
            published,
            "the UI render after it builds nothing"
        );
        assert!(rendered.contains("assets/new.png"), "{rendered}");
    });
}

#[gpui::test]
fn edit2803_body_batches_retire_indexes_off_ui(cx: &mut TestAppContext) {
    cx.update(init);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    for n in 0..192 {
        std::fs::write(
            root.join(format!("note-{n}.md")),
            format!("# Note {n}\n\n- [ ] Task {n}\n"),
        )
        .unwrap();
    }
    let (reader, visual) = IncrementalReader::open(
        cx,
        root.clone(),
        "note-0.md",
        temp.path().join("cache"),
        temp.path().join("state"),
    );
    visual.run_until_parked();
    let (inventory, titles) = visual.update(|_, cx| {
        assert!(reader.incremental_state_present(cx));
        assert_eq!(reader.quick_open_len(cx), 192);
        assert_eq!(
            reader.backlink_titles_len(cx),
            192,
            "full title-map control"
        );
        (reader.weak_inventory(cx), reader.weak_titles(cx))
    });
    let source = "# Changed title\n\n- [ ] New task\n";
    std::fs::write(root.join("note-0.md"), source).unwrap();
    harness::reset_editor_work();
    reader.start_incremental(
        okilum_core::Changes {
            changed: std::collections::BTreeSet::from(["note-0.md".into()]),
            ..Default::default()
        },
        visual,
    );
    visual.run_until_parked();
    let work = harness::take_editor_work();
    assert!(work.nanos > 0, "publication measurement must fire");
    assert!(work.frees < 128, "vault-sized UI destruction: {work:?}");
    visual.update(|_, cx| {
        assert!(!reader.incremental_active(cx), "the worker batch completed");
        assert_eq!(reader.backlink_title("note-0.md", cx), "Changed title");
        assert!(titles.upgrade().is_none(), "old title map actually retired");
        assert!(
            inventory.upgrade().is_none(),
            "old inventory actually retired"
        );
        assert_eq!(reader.quick_open_len(cx), 192);
        assert_eq!(
            std::fs::read_to_string(root.join("note-0.md")).unwrap(),
            source
        );
    });
    // The first index after the load is shown at once (#4107). This batch's
    // index waits, and the next batch supersedes it.
    let old_workbench = visual.update(|_, cx| reader.weak_workbench(cx));
    assert!(old_workbench.upgrade().is_some(), "pending index control");
    visual.executor().advance_clock(Duration::from_millis(250));
    visual.run_until_parked();
    reader.start_incremental(
        okilum_core::Changes {
            changed: std::collections::BTreeSet::from(["note-0.md".into()]),
            ..Default::default()
        },
        visual,
    );
    visual.run_until_parked();
    harness::reset_editor_work();
    visual.executor().advance_clock(Duration::from_millis(251));
    visual.run_until_parked();
    let delayed = harness::take_editor_work();
    assert!(
        old_workbench.upgrade().is_none(),
        "superseded index actually retired"
    );
    assert!(delayed.nanos > 0, "delayed publication control must fire");
    assert!(
        delayed.frees < 128,
        "superseded Now UI destruction: {delayed:?}"
    );
    std::fs::write(root.join("added.md"), "# Added\n").unwrap();
    reader.start_incremental(
        okilum_core::Changes {
            changed: std::collections::BTreeSet::from(["added.md".into()]),
            ..Default::default()
        },
        visual,
    );
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert_eq!(reader.quick_open_len(cx), 193);
        assert!(reader.inventory_has_note("added.md", cx));
        let next = reader.quick_open_inventory(cx);
        assert!(!inventory.ptr_eq(&Arc::downgrade(&next)));
    });
}
