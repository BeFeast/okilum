//! Mounted project service storage test, moved from
//! `okilum-shell/src/reader_service_storage.rs`.
use ::core::prelude::v1::test;
use gpui::{px, size, Modifiers, TestAppContext, VisualTestContext};
use gpui_component::Root;
use okilum_shell::reader_open_fixture::*;
use okilum_shell_kit::reader_service_storage::State;

fn click(visual: &mut VisualTestContext, selector: &'static str) {
    let bounds = visual
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("mounted control {selector}"));
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
}

#[gpui::test]
fn service2772_review_apply_refuses_stale_preview_and_requires_explicit_confirmation(
    cx: &mut TestAppContext,
) {
    cx.update(test_init);
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    let context = vault.join("Areas/App");
    std::fs::create_dir_all(context.join("ops/daily")).unwrap();
    std::fs::write(vault.join("Start.md"), "# Synthetic\n").unwrap();
    std::fs::write(
        context.join("ops/project.yaml"),
        "# preserve YAML\nname: Synthetic\nkind: knowledge\n",
    )
    .unwrap();
    std::fs::write(
        context.join("ops/daily/keep.md"),
        "# keep ordinary ops notes\r\n",
    )
    .unwrap();
    let mut owner = None;
    let mut storage = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(
            Opts {
                vault: Some(vault.clone()),
                note: Some("Start.md".into()),
                index_dir: Some(temp.path().join("index")),
                session_directory: Some(temp.path().join("state")),
                ..Default::default()
            },
            window,
            cx,
        );
        owner = Some(reader.clone());
        let view = reader.service_storage(
            vault.clone(),
            "Areas/App".into(),
            Some(temp.path().join("state")),
            window,
            cx,
        );
        storage = Some(view.clone());
        Root::new(view, window, cx)
    });
    visual.simulate_resize(size(px(900.), px(900.)));
    visual.run_until_parked();
    let storage = storage.unwrap();
    click(visual, "service-storage-review");
    storage.read_with(visual, |view, _| {
        assert!(matches!(view.state, State::Plan(_)), "{:?}", view.error)
    });
    click(visual, "service-storage-apply");
    assert!(context.join("ops/project.yaml").is_file());
    assert!(
        !context.join(".okilum/project.yaml").exists(),
        "disabled Apply cannot mutate"
    );
    let newer = "# intervening edit\nname: Newer\nkind: knowledge\n";
    std::fs::write(context.join("ops/project.yaml"), newer).unwrap();
    click(visual, "service-storage-compatible");
    click(visual, "service-storage-apply");
    storage.read_with(visual, |view, _| {
        assert!(view.error.is_some(), "stale plan must be refused")
    });
    assert_eq!(
        std::fs::read_to_string(context.join("ops/project.yaml")).unwrap(),
        newer
    );
    click(visual, "service-storage-review");
    click(visual, "service-storage-compatible");
    click(visual, "service-storage-apply");
    storage.read_with(visual, |view, _| {
        assert!(matches!(view.state, State::Done(_)), "{:?}", view.error)
    });
    assert_eq!(
        std::fs::read_to_string(context.join(".okilum/project.yaml")).unwrap(),
        newer
    );
    assert!(!context.join("ops/project.yaml").exists());
    assert!(!vault.join("ops").exists());
    assert_eq!(
        std::fs::read(context.join("ops/daily/keep.md")).unwrap(),
        b"# keep ordinary ops notes\r\n"
    );
    click(visual, "service-storage-rollback");
    click(visual, "service-storage-compatible");
    click(visual, "service-storage-apply");
    assert_eq!(
        std::fs::read_to_string(context.join("ops/project.yaml")).unwrap(),
        newer
    );
    assert!(!context.join(".okilum/project.yaml").exists());
    let _ = owner;
}
