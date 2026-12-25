use ::core::prelude::v1::test;
use gpui::{AppContext as _, TestAppContext};
use okilum_shell::project_fixture::{self as harness, ProjectReader};
use okilum_shell_project::project::feed::content;
use okilum_shell_project::project::links::local_file;
use okilum_shell_project::project::ProjectView;

#[gpui::test]
fn chat_file_links_open_the_confirmed_project_note_in_the_real_reader(cx: &mut TestAppContext) {
    cx.update(harness::test_init);
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("vault");
    let area = vault.join("Project");
    std::fs::create_dir_all(&area).unwrap();
    std::fs::write(vault.join("start.md"), "# Outside the project").unwrap();
    std::fs::write(
        area.join("Target.md"),
        "# Target\n\n## Destination\nFrom chat.",
    )
    .unwrap();
    let project = okilum_t3::projects::Project {
        folder: area.clone(),
        name: "Project".into(),
        kind: okilum_t3::projects::Kind::Code,
        environment: None,
        manager_project: None,
        manager: okilum_t3::projects::Manager::NotStarted,
        appearance: Default::default(),
    };
    let (reader, visual) = ProjectReader::open(
        vault.clone(),
        "start.md",
        temp.path().join("index"),
        temp.path().join("state"),
        None,
        cx,
    );
    visual.run_until_parked();
    let manager = visual.update(|window, cx| {
        cx.new(|cx| {
            let mut view = ProjectView::empty(Some(temp.path().join("state")), window, cx);
            view.area = Some(area.clone());
            view.active = true;
            view
        })
    });
    reader.connect_manager_links(project, manager.clone(), visual);
    manager.update_in(visual, |manager, window, cx| {
        manager.open_chat_link(
            content::resolve_link("Target.md#Destination", Some(&area)),
            window,
            cx,
        );
    });
    visual.run_until_parked();
    assert_eq!(
        reader.current_rel(visual),
        "Project/Target.md",
        "file action must use the confirmed area, not start.md's directory"
    );
    assert!(reader.note_source(visual).contains("From chat."));
    manager.update_in(visual, |manager, window, cx| {
        manager.open_chat_link(content::resolve_link("Missing.md", Some(&area)), window, cx);
    });
    visual.run_until_parked();
    manager.read_with(visual, |manager, _| {
        assert!(manager
            .threads
            .link_notice
            .as_deref()
            .unwrap()
            .contains("missing"))
    });
    assert_eq!(reader.current_rel(visual), "Project/Target.md");
}

#[test]
fn file_validation_requires_a_real_file_under_the_confirmed_project() {
    let root = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("Note.md"), "# Note").unwrap();
    std::fs::write(other.path().join("Other.md"), "# Other").unwrap();
    assert_eq!(
        local_file(root.path(), &root.path().join("Note.md")).unwrap(),
        root.path().join("Note.md").canonicalize().unwrap()
    );
    assert!(local_file(root.path(), root.path()).is_err());
    assert!(local_file(root.path(), &root.path().join("missing.md")).is_err());
    assert!(local_file(root.path(), &other.path().join("Other.md")).is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(other.path().join("Other.md"), root.path().join("Alias.md"))
            .unwrap();
        assert!(local_file(root.path(), &root.path().join("Alias.md")).is_err());
    }
}
