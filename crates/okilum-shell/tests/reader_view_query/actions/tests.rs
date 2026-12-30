use ::core::prelude::v1::test;
use gpui::*;
use okilum_core::records::FieldSchema;
use okilum_shell::reader_editor_fixture::{bind_keys, test_init, EditorReader, Opts};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const FIXTURE_VIEWS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../okilum-core/tests/fixtures/views"
);

fn copy_tree(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let target = dst.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn mount<'a>(
    cx: &'a mut TestAppContext,
    temp: &tempfile::TempDir,
    open: &str,
) -> (EditorReader, PathBuf, &'a mut VisualTestContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        test_init(cx);
        bind_keys(cx);
    });
    let vault = temp.path().join("vault");
    copy_tree(Path::new(FIXTURE_VIEWS), &vault);
    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(vault.clone()),
            note: Some(open.into()),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(temp.path().join("state")),
            panel_settings_override: Some(temp.path().join("panels.json")),
            ..Default::default()
        },
        cx,
    );
    visual.simulate_resize(size(px(1400.), px(960.)));
    (reader, vault, visual)
}

fn wait_for_bounds(visual: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    for _ in 0..40 {
        visual.run_until_parked();
        if let Some(bounds) = visual.debug_bounds(selector) {
            return bounds;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("expected debug bounds for {selector}");
}

fn click_undo(visual: &mut VisualTestContext) {
    std::thread::sleep(Duration::from_millis(450));
    visual.update(|window, _| window.refresh());
    visual.executor().advance_clock(Duration::from_millis(400));
    visual.run_until_parked();
    let undo = wait_for_bounds(visual, "task-undo");
    visual.simulate_mouse_move(undo.center(), None, Modifiers::default());
    visual.simulate_click(undo.center(), Modifiers::default());
    visual.run_until_parked();
}

#[cfg(unix)]
#[gpui::test]
fn view_check_preserves_bom_crlf_trailing_spaces_shows_undo_and_restores_exact_bytes(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    copy_tree(Path::new(FIXTURE_VIEWS), &vault);
    let questions_path = vault.join("state/dev/okilum/questions.md");
    let original = std::fs::read_to_string(&questions_path).unwrap();
    let with_bom_crlf = format!(
        "\u{feff}{}",
        original
            .replace('\n', "\r\n")
            .replace("📅 2026-11-26\r\n", "📅 2026-11-26  \r\n")
    );
    std::fs::write(&questions_path, &with_bom_crlf).unwrap();

    cx.executor().allow_parking();
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        test_init(cx);
        bind_keys(cx);
    });
    let (_reader, visual) = EditorReader::open(
        Opts {
            vault: Some(vault.clone()),
            note: Some("@views/questions.md".into()),
            index_dir: Some(temp.path().join("index")),
            session_directory: Some(temp.path().join("state")),
            panel_settings_override: Some(temp.path().join("panels.json")),
            ..Default::default()
        },
        cx,
    );
    visual.simulate_resize(size(px(1400.), px(960.)));
    let check = wait_for_bounds(visual, "view-action-check-0-0");
    assert!(
        visual.debug_bounds("view-action-check-0-1").is_some(),
        "two rows in okilum group initially"
    );
    visual.simulate_click(check.center(), Modifiers::default());
    for _ in 0..40 {
        visual.run_until_parked();
        if visual.debug_bounds("view-action-check-0-1").is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        visual.debug_bounds("view-action-check-0-0").is_some(),
        "remaining unchecked row stays interactive"
    );
    assert!(
        visual.debug_bounds("view-action-check-0-1").is_none(),
        "checking removes the completed row from the unchecked view"
    );
    let schema = FieldSchema::load(&vault).unwrap();
    let today = schema.today_now();
    let done_str = format!(
        "{:04}-{:02}-{:02}",
        today.year(),
        u8::from(today.month()),
        today.day()
    );
    let expected = with_bom_crlf.replacen(
        "- [ ] Approve `@views/out/` as the only snapshot folder [owner:: oleg] [default:: approve] [thread:: t3code://threads/env-fixture/thread-views] ➕ 2026-11-10 📅 2026-11-26  \r\n",
        &format!(
            "- [x] Approve `@views/out/` as the only snapshot folder [owner:: oleg] [default:: approve] [thread:: t3code://threads/env-fixture/thread-views] ➕ 2026-11-10 📅 2026-11-26 [done:: {done_str}]  \r\n"
        ),
        1,
    );
    assert_eq!(
        std::fs::read(&questions_path).unwrap(),
        expected.as_bytes(),
        "only the checkbox char and inline done date changed; BOM, CRLF and trailing spaces stayed intact"
    );

    // Undo restores the exact previous bytes and brings the row back.
    click_undo(visual);
    for _ in 0..40 {
        visual.run_until_parked();
        if visual.debug_bounds("view-action-check-0-1").is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        std::fs::read(&questions_path).unwrap(),
        with_bom_crlf.as_bytes(),
        "Undo restores exact previous bytes"
    );
    assert!(
        visual.debug_bounds("view-action-check-0-1").is_some(),
        "Undo brings the checked row back into the view"
    );
}

#[cfg(unix)]
#[gpui::test]
fn view_open_thread_visibility_dispatch_and_stale_revision_refusal(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let (_reader, vault, visual) = mount(cx, &temp, "@views/questions.md");
    // The desktop handler is registered: otherwise the result depends on
    // the host's `t3code://` registration (absent on CI runners).
    visual.update(|_, cx| cx.set_global(okilum_shell_project::project::desktop::TestHandler(true)));
    let t3 = wait_for_bounds(visual, "view-action-thread-0-0");
    assert!(
        visual.debug_bounds("view-action-thread-0-1").is_none(),
        "second okilum row has no thread"
    );
    assert!(
        visual.debug_bounds("view-action-thread-1-0").is_none(),
        "tasker row has no thread"
    );
    let questions_path = vault.join("state/dev/okilum/questions.md");
    let before = std::fs::read(&questions_path).unwrap();
    visual.simulate_click(t3.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        visual.opened_url().as_deref(),
        Some("t3code://threads/env-fixture/thread-views")
    );
    assert_eq!(
        std::fs::read(&questions_path).unwrap(),
        before,
        "open: thread is navigation only"
    );

    // External write makes the displayed revision stale: click must refuse,
    // leave the file & row unchanged, and show an error toast.
    let external = format!("{}\nExternal edit\n", String::from_utf8(before).unwrap());
    std::fs::write(&questions_path, &external).unwrap();
    let check = wait_for_bounds(visual, "view-action-check-0-0");
    visual.simulate_click(check.center(), Modifiers::default());
    let error_toast = wait_for_bounds(visual, "reader-error-toast");
    assert!(error_toast.size.width > px(0.));
    assert_eq!(
        std::fs::read(&questions_path).unwrap(),
        external.as_bytes(),
        "stale revision refuses without writing"
    );
    assert!(
        visual.debug_bounds("view-action-check-0-1").is_some(),
        "failed write leaves the view rows unchanged"
    );
}
