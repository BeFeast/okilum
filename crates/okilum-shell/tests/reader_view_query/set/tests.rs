use ::core::prelude::v1::test;
use gpui::*;
use okilum_core::records::FieldSchema;
use okilum_shell::reader_loading_fixture::{bind_keys, open_reader, test_init, Opts};
use okilum_shell_text::reader_view_query_set_ui::format_iso_date;
use std::{path::Path, time::Duration};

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

fn wait_for_bounds(visual: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    for _ in 0..60 {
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
    let undo = wait_for_bounds(visual, "frontmatter-undo");
    visual.simulate_mouse_move(undo.center(), None, Modifiers::default());
    visual.simulate_click(undo.center(), Modifiers::default());
    visual.run_until_parked();
}

#[gpui::test]
fn view_set_status_updates_bom_crlf_note_removes_row_and_undo_restores_exact_bytes(
    cx: &mut TestAppContext,
) {
    let temp = crate::reader_temp::directory(cx);
    let vault = temp.join("vault");
    copy_tree(Path::new(FIXTURE_VIEWS), &vault);

    // Create a view with `set: status` on active Finance/Dev projects.
    let view_src = concat!(
        "---\n",
        "type: view\n",
        "view: query\n",
        "title: Active projects\n",
        "---\n",
        "# Active projects\n\n",
        "```view\n",
        "from: notes\n",
        "where: kind = project and status = active and area in (Dev, Finance)\n",
        "cols: [title, status]\n",
        "sort: title\n",
        "show: table\n",
        "actions:\n",
        "  - {set: status}\n",
        "```\n",
    );
    std::fs::write(vault.join("@views/set-status.md"), view_src).unwrap();

    // Give the first row (`state/finance/budget/index.md`) BOM + CRLF + comment to verify exact preservation.
    let budget_path = vault.join("state/finance/budget/index.md");
    let original_lf = std::fs::read_to_string(&budget_path).unwrap();
    let original = format!(
        "\u{feff}{}",
        original_lf
            .replace('\n', "\r\n")
            .replace("area: Finance\r\n", "# keep comment\r\narea: Finance\r\n")
    );
    std::fs::write(&budget_path, &original).unwrap();

    cx.executor().allow_parking();
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        test_init(cx);
        bind_keys(cx);
    });
    let (_reader, visual) = open_reader(
        cx,
        Opts {
            vault: Some(vault.clone()),
            note: Some("@views/set-status.md".into()),
            index_dir: Some(temp.join("index")),
            session_directory: Some(temp.join("state")),
            panel_settings_override: Some(temp.join("panels.json")),
            ..Default::default()
        },
    );
    visual.simulate_resize(size(px(1400.), px(960.)));

    let status_btn = wait_for_bounds(visual, "view-action-set-status-0-0");
    assert!(
        visual.debug_bounds("view-action-set-status-0-1").is_some(),
        "two active projects initially (Budget 2027 and Okilum)"
    );
    visual.simulate_click(status_btn.center(), Modifiers::default());
    let parked_opt = wait_for_bounds(visual, "view-action-set-status-opt-0-0-parked");
    visual.simulate_click(parked_opt.center(), Modifiers::default());

    for _ in 0..60 {
        visual.run_until_parked();
        if visual.debug_bounds("view-action-set-status-0-1").is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        visual.debug_bounds("view-action-set-status-0-1").is_none(),
        "setting Budget 2027 to parked removes it from the active table"
    );
    let expected = original.replacen("status: active\r\n", "status: parked\r\n", 1);
    assert_eq!(
        std::fs::read(&budget_path).unwrap(),
        expected.as_bytes(),
        "only status line changed; BOM, CRLF and comments preserved"
    );

    // Undo restores exact preimage bytes and brings Budget 2027 back.
    click_undo(visual);
    for _ in 0..60 {
        visual.run_until_parked();
        if visual.debug_bounds("view-action-set-status-0-1").is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        std::fs::read(&budget_path).unwrap(),
        original.as_bytes(),
        "Undo restores exact previous bytes"
    );
    assert!(
        visual.debug_bounds("view-action-set-status-0-1").is_some(),
        "Undo brings Budget 2027 back into the active table"
    );
}

#[gpui::test]
fn view_set_stale_revision_refuses_without_writing_and_shows_error_toast(cx: &mut TestAppContext) {
    let temp = crate::reader_temp::directory(cx);
    let vault = temp.join("vault");
    copy_tree(Path::new(FIXTURE_VIEWS), &vault);
    let view_src = concat!(
        "---\n",
        "type: view\n",
        "view: query\n",
        "title: Active projects\n",
        "---\n",
        "# Active projects\n\n",
        "```view\n",
        "from: notes\n",
        "where: kind = project and status = active and area = Finance\n",
        "cols: [title, status]\n",
        "show: table\n",
        "actions:\n",
        "  - {set: status}\n",
        "```\n",
    );
    std::fs::write(vault.join("@views/set-stale.md"), view_src).unwrap();

    cx.executor().allow_parking();
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        test_init(cx);
        bind_keys(cx);
    });
    let (_reader, visual) = open_reader(
        cx,
        Opts {
            vault: Some(vault.clone()),
            note: Some("@views/set-stale.md".into()),
            index_dir: Some(temp.join("index")),
            session_directory: Some(temp.join("state")),
            panel_settings_override: Some(temp.join("panels.json")),
            ..Default::default()
        },
    );
    visual.simulate_resize(size(px(1400.), px(960.)));

    let status_btn = wait_for_bounds(visual, "view-action-set-status-0-0");
    let budget_path = vault.join("state/finance/budget/index.md");
    let external = format!(
        "{}\nExternal edit\n",
        std::fs::read_to_string(&budget_path).unwrap()
    );
    std::fs::write(&budget_path, &external).unwrap();

    visual.simulate_click(status_btn.center(), Modifiers::default());
    let parked_opt = wait_for_bounds(visual, "view-action-set-status-opt-0-0-parked");
    visual.simulate_click(parked_opt.center(), Modifiers::default());

    let toast = wait_for_bounds(visual, "reader-error-toast");
    assert!(toast.size.width > px(0.));
    assert_eq!(
        std::fs::read(&budget_path).unwrap(),
        external.as_bytes(),
        "stale revision refuses without touching disk"
    );
}

#[gpui::test]
fn view_set_owner_and_due_append_absent_fields_and_undo_restores_bytes(cx: &mut TestAppContext) {
    let temp = crate::reader_temp::directory(cx);
    let vault = temp.join("vault");
    copy_tree(Path::new(FIXTURE_VIEWS), &vault);
    let view_src = concat!(
        "---\n",
        "type: view\n",
        "view: query\n",
        "title: Okilum project\n",
        "---\n",
        "# Okilum project\n\n",
        "```view\n",
        "from: notes\n",
        "where: kind = project and context = okilum\n",
        "cols: [title, owner, due]\n",
        "show: table\n",
        "actions:\n",
        "  - {set: owner}\n",
        "  - {set: due}\n",
        "```\n",
    );
    std::fs::write(vault.join("@views/set-owner-due.md"), view_src).unwrap();

    let okilum_path = vault.join("state/dev/okilum/index.md");
    let original = std::fs::read_to_string(&okilum_path).unwrap();
    assert!(!original.contains("\nowner:"));
    assert!(!original.contains("\ndue:"));

    cx.executor().allow_parking();
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        test_init(cx);
        bind_keys(cx);
    });
    let (_reader, visual) = open_reader(
        cx,
        Opts {
            vault: Some(vault.clone()),
            note: Some("@views/set-owner-due.md".into()),
            index_dir: Some(temp.join("index")),
            session_directory: Some(temp.join("state")),
            panel_settings_override: Some(temp.join("panels.json")),
            ..Default::default()
        },
    );
    visual.simulate_resize(size(px(1400.), px(960.)));

    // Set due date via "Due today" quick menu item.
    let due_btn = wait_for_bounds(visual, "view-action-set-due-0-0");
    visual.simulate_click(due_btn.center(), Modifiers::default());
    let today_opt = wait_for_bounds(visual, "view-action-set-due-opt-0-0-today");
    visual.simulate_click(today_opt.center(), Modifiers::default());

    let schema = FieldSchema::load(&vault).unwrap();
    let today_str = format_iso_date(schema.today_now());
    let expected_due = original.replacen("\n---\n", &format!("\ndue: {today_str}\n---\n"), 1);
    for _ in 0..60 {
        visual.run_until_parked();
        if std::fs::read_to_string(&okilum_path).unwrap() == expected_due {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        std::fs::read(&okilum_path).unwrap(),
        expected_due.as_bytes(),
        "setting absent due appends one line at the end of frontmatter"
    );

    // Undo restores exact original bytes.
    click_undo(visual);
    for _ in 0..60 {
        visual.run_until_parked();
        if std::fs::read_to_string(&okilum_path).unwrap() == original {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(std::fs::read(&okilum_path).unwrap(), original.as_bytes());

    // Set owner via the inline slug popover: invalid slug refuses, valid slug appends + Undo restores.
    let owner_btn = wait_for_bounds(visual, "view-action-set-owner-0-0");
    visual.simulate_click(owner_btn.center(), Modifiers::default());
    let owner_input = wait_for_bounds(visual, "view-action-set-owner-input-0-0");
    visual.simulate_click(owner_input.center(), Modifiers::default());
    visual.simulate_input("Bad Owner");
    let apply_btn = wait_for_bounds(visual, "view-action-set-owner-apply-0-0");
    visual.simulate_click(apply_btn.center(), Modifiers::default());
    let err_toast = wait_for_bounds(visual, "reader-error-toast");
    assert!(err_toast.size.width > px(0.));
    assert_eq!(
        std::fs::read(&okilum_path).unwrap(),
        original.as_bytes(),
        "invalid owner slug must refuse without touching disk"
    );

    let owner_btn = wait_for_bounds(visual, "view-action-set-owner-0-0");
    visual.simulate_click(owner_btn.center(), Modifiers::default());
    let owner_input = wait_for_bounds(visual, "view-action-set-owner-input-0-0");
    visual.simulate_click(owner_input.center(), Modifiers::default());
    visual.simulate_keystrokes("ctrl-a backspace");
    visual.simulate_input("okilum-assistant");
    let apply_btn = wait_for_bounds(visual, "view-action-set-owner-apply-0-0");
    visual.simulate_click(apply_btn.center(), Modifiers::default());
    let expected_owner = original.replacen("\n---\n", "\nowner: okilum-assistant\n---\n", 1);
    for _ in 0..60 {
        visual.run_until_parked();
        if std::fs::read_to_string(&okilum_path).unwrap() == expected_owner {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        std::fs::read(&okilum_path).unwrap(),
        expected_owner.as_bytes(),
        "setting absent owner appends one line at the end of frontmatter"
    );
    click_undo(visual);
    for _ in 0..60 {
        visual.run_until_parked();
        if std::fs::read_to_string(&okilum_path).unwrap() == original {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(std::fs::read(&okilum_path).unwrap(), original.as_bytes());
}
