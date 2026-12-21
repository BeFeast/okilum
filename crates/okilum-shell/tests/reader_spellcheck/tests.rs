//! GPUI Reader integration tests for Read-mode spelling corrections (#3930).
use gpui::TestAppContext;
use gpui_component::input::Undo;
use okilum_core::spellcheck::{
    languagetool::{Checked, Match},
    ModeOptions, Settings,
};
use okilum_shell::reader_outline_fixture as outline;
use okilum_shell_kit::reader_ui_state;
use okilum_shell_text::reader_spellcheck::{ReadCorrection, Refused};
use std::sync::Arc;

const NOTE: &str = "---\ntags: [notes]\n---\n# Read correction\n\nA [label](dest) speling slip.\n\nA label speling slip.\n";

fn setup(
    cx: &mut TestAppContext,
    enabled: bool,
    show: bool,
    correct: bool,
) -> (
    outline::OutlineReader,
    std::path::PathBuf,
    tempfile::TempDir,
    &mut gpui::VisualTestContext,
) {
    outline::init(cx, true);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("note.md"), NOTE).unwrap();
    std::fs::write(root.join("other.md"), NOTE).unwrap();
    let state = dir.path().join("state");
    cx.update(|cx| reader_ui_state::install(&state, cx));
    let (handle, visual) = outline::open(
        cx,
        root.clone(),
        "note.md",
        state,
        Some(dir.path().join("index")),
    );
    visual.update(|_, cx| {
        let mut settings = Settings {
            enabled,
            endpoint: "http://127.0.0.1:9/v2/check".into(),
            ..Settings::default()
        };
        settings.read = ModeOptions { show, correct };
        reader_ui_state::set_spellcheck(settings, cx);
    });
    visual.run_until_parked();
    (handle, root, dir, visual)
}

fn seed_matches(
    handle: &outline::OutlineReader,
    visual: &mut gpui::VisualTestContext,
) -> (usize, usize, usize) {
    handle.update(visual, |r| {
        let (_, body, _) = r.seed_read_spelling(Checked::default());
        let body = body.unwrap();
        let first = body.find("speling").unwrap();
        let second = body.rfind("speling").unwrap();
        let mk = |at: usize| Match {
            range: at..at + "speling".len(),
            message: "Possible spelling mistake found.".into(),
            short_message: "Spelling mistake".into(),
            replacements: vec!["spelling".into()],
            rule_id: "MORFOLOGIK_RULE_EN_US".into(),
            issue_type: "misspelling".into(),
            category: "Possible Typo".into(),
        };
        let (marks, _, shown) = r.seed_read_spelling(Checked {
            matches: vec![mk(first), mk(second)],
            ..Checked::default()
        });
        let shown = shown.unwrap();
        (
            marks,
            shown.find("speling").unwrap(),
            shown.rfind("speling").unwrap(),
        )
    })
}

fn editor_text(
    handle: &outline::OutlineReader,
    visual: &mut gpui::VisualTestContext,
) -> Option<String> {
    handle.read(visual, |r| {
        r.input().map(|input| input.read(r.cx()).text().to_string())
    })
}

#[gpui::test]
fn read_correction_switches_to_edit_for_exact_occurrence_and_undoes(cx: &mut TestAppContext) {
    let (handle, _root, _dir, visual) = setup(cx, true, false, true);
    let (marks, first, second) = seed_matches(&handle, visual);
    // Highlight is off: no underlines drawn, yet both occurrences resolve cleanly.
    assert_eq!(marks, 0);
    let first_fix = handle
        .update(visual, |r| r.read_spelling_offer_at(first + 2))
        .expect("first offered")
        .corrections
        .remove(0);
    let second_fix = handle
        .update(visual, |r| r.read_spelling_offer_at(second + 2))
        .expect("second offered")
        .corrections
        .remove(0);
    assert_ne!(first_fix.range, second_fix.range);

    assert_eq!(
        handle.update(visual, |r| r.apply_read_spelling(&first_fix)),
        Ok(())
    );
    visual.run_until_parked();
    assert_eq!(
        editor_text(&handle, visual).as_deref(),
        Some(NOTE.replacen("speling", "spelling", 1).as_str())
    );
    visual.dispatch_action(Undo);
    visual.run_until_parked();
    assert_eq!(editor_text(&handle, visual).as_deref(), Some(NOTE));
}

#[gpui::test]
fn highlight_on_underlines_and_corrects_second_occurrence_with_disabled_control(
    cx: &mut TestAppContext,
) {
    let (handle, _root, _dir, visual) = setup(cx, true, true, true);
    let (marks, _first, second) = seed_matches(&handle, visual);
    assert_eq!(marks, 2);

    let second_fix = handle
        .update(visual, |r| r.read_spelling_offer_at(second + 2))
        .expect("second offered")
        .corrections
        .remove(0);
    assert_eq!(
        handle.update(visual, |r| r.apply_read_spelling(&second_fix)),
        Ok(())
    );
    visual.run_until_parked();
    let second_at = NOTE.rfind("speling").unwrap();
    let mut expected = NOTE.to_string();
    expected.replace_range(second_at..second_at + 7, "spelling");
    assert_eq!(
        editor_text(&handle, visual).as_deref(),
        Some(expected.as_str())
    );
    visual.dispatch_action(Undo);
    visual.run_until_parked();
    assert_eq!(editor_text(&handle, visual).as_deref(), Some(NOTE));

    // Disabled control: with spellcheck off, no marks and no offer.
    let (off_handle, _r2, _d2, off_visual) = setup(cx, false, false, false);
    let (off_marks, first_off, _) = seed_matches(&off_handle, off_visual);
    assert_eq!(off_marks, 0);
    assert!(off_handle
        .update(off_visual, |r| r.read_spelling_offer_at(first_off + 2))
        .is_none());
}

#[gpui::test]
fn stale_wrong_note_mismatched_and_editing_corrections_are_refused(cx: &mut TestAppContext) {
    let (handle, root, _dir, visual) = setup(cx, true, true, true);
    let (_marks, first, _second) = seed_matches(&handle, visual);
    let good = handle
        .update(visual, |r| r.read_spelling_offer_at(first + 2))
        .unwrap()
        .corrections
        .remove(0);

    for (bad, why) in [
        (
            ReadCorrection {
                rel: "other.md".into(),
                ..good.clone()
            },
            Refused::WrongNote,
        ),
        (
            ReadCorrection {
                source: Arc::from(NOTE.replace("slip", "older")),
                ..good.clone()
            },
            Refused::Stale,
        ),
        (
            ReadCorrection {
                range: good.range.start + 1..good.range.end + 1,
                ..good.clone()
            },
            Refused::Mismatch,
        ),
    ] {
        assert_eq!(
            handle.update(visual, |r| r.apply_read_spelling(&bad)),
            Err(why)
        );
        visual.run_until_parked();
        assert_eq!(editor_text(&handle, visual), None);
    }

    // Already editing: refused without modifying text.
    handle.update(visual, |r| r.toggle_source());
    visual.run_until_parked();
    assert_eq!(
        handle.update(visual, |r| r.apply_read_spelling(&good)),
        Err(Refused::Editing)
    );
    assert_eq!(editor_text(&handle, visual).as_deref(), Some(NOTE));

    // Back to Read, then file changes on disk before Edit opens.
    handle.update(visual, |r| r.toggle_source());
    visual.run_until_parked();
    std::fs::write(root.join("note.md"), NOTE.replace("slip", "fresh")).unwrap();
    let res = handle.update(visual, |r| r.apply_read_spelling(&good));
    visual.run_until_parked();
    if let Some(text) = editor_text(&handle, visual) {
        assert_eq!(res, Err(Refused::EditorDiffers));
        assert!(text.contains("speling"));
    } else {
        assert_eq!(res, Err(Refused::Stale));
    }
}
