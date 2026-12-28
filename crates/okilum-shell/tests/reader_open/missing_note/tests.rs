//! Explicit OS/CLI paths may create a missing Markdown file, and only that.
use okilum_shell::reader_open_missing_note_fixture::{
    self as harness, open_error_text, resolve_explicit_path, MissingNoteReader,
};
use okilum_shell_viewers::reader_open_intent::OpenIntent;
use std::fs;
use std::path::Path;
use std::time::Duration;

#[test]
fn explicit_creation_never_overwrites_or_creates_parent_folders() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let existing = root.join("existing.md");
    let bytes = b"---\r\ntitle: Keep\r\n---\r\n# Exact bytes\r\n";
    std::fs::write(&existing, bytes).unwrap();
    let (opened, created) = resolve_explicit_path(&existing, None).unwrap();
    assert_eq!(opened, existing);
    assert!(!created);
    assert_eq!(std::fs::read(&existing).unwrap(), bytes);
    let new = root.join("new.MD");
    assert!(
        OpenIntent::validate(&new, None, None).is_err(),
        "validation remains read-only"
    );
    assert!(!new.exists());
    let (opened, created) = resolve_explicit_path(&new, None).unwrap();
    assert!(created);
    assert_eq!(opened, new);
    assert_eq!(std::fs::read(&new).unwrap(), b"");
    let absent_parent = root.join("missing-folder/new.md");
    let error = resolve_explicit_path(&absent_parent, None).unwrap_err();
    assert!(open_error_text(&error).contains("missing-folder"));
    assert!(open_error_text(&error).contains("folder"));
    assert!(!root.join("missing-folder").exists());
    for path in [root.join("not-a-note.txt"), root.join("missing-directory")] {
        assert!(resolve_explicit_path(&path, None).is_err());
        assert!(!path.exists());
    }
    let outside = root.join("outside.md");
    std::fs::create_dir(root.join("scope")).unwrap();
    assert!(resolve_explicit_path(&outside, Some(&root.join("scope"))).is_err());
    assert!(
        !outside.exists(),
        "an invalid explicit-root request creates nothing"
    );
}

#[test]
fn vd4_review_explicit_creation_refuses_nested_archive() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let archive = root.join("Archive");
    fs::create_dir(&archive).unwrap();
    fs::write(archive.join(".brain-read-only"), "").unwrap();
    let note = archive.join("new.md");
    let error = resolve_explicit_path(&note, Some(&root)).unwrap_err();
    assert!(error.to_string().contains("read-only archive"), "{error:#}");
    assert!(!note.exists());
}

fn init(cx: &mut gpui::TestAppContext, state: &Path) {
    cx.update(|cx| harness::init(state, cx));
}

fn settle(visual: &mut gpui::VisualTestContext) {
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(300));
    visual.run_until_parked();
}

#[gpui::test]
fn missing_cli_markdown_opens_an_empty_editor_without_a_vault(cx: &mut gpui::TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("folder");
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let state = fixture.path().join("state");
    init(cx, &state);
    let existing = root.join("existing.md");
    std::fs::write(&existing, "# Existing positive control\n").unwrap();
    assert!(OpenIntent::validate(&existing, None, None).is_ok());
    let path = root.join("new-note.MD");
    assert!(!path.exists());
    let (reader, visual) =
        MissingNoteReader::launch_cli(cx, path.clone(), state, fixture.path().join("cache"));
    settle(visual);
    visual.update(|_, cx| {
        let r = &reader;
        assert!(
            r.loading(cx),
            "positive control: requested opener actually ran"
        );
        assert!(
            path.is_file(),
            "CREATE1835: an explicit missing Markdown path must create a file"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"");
        assert!(
            r.single_file(cx),
            "outside a vault follows the existing quick-view path"
        );
        assert_eq!(r.current_rel(cx), "new-note.MD");
        assert!(r.editing(cx), "a newly created note opens its editor");
        assert!(r.source_value(cx).unwrap().is_empty());
        assert_eq!(
            std::fs::read_to_string(&existing).unwrap(),
            "# Existing positive control\n"
        );
    });
}

#[gpui::test]
fn running_vault_accepts_missing_cli_and_os_paths_without_overwriting(
    cx: &mut gpui::TestAppContext,
) {
    let fixture = tempfile::tempdir().unwrap();
    let requested_root = fixture.path().join("vault");
    std::fs::create_dir(&requested_root).unwrap();
    let root = requested_root.canonicalize().unwrap();
    let state = fixture.path().join("state");
    init(cx, &state);
    let existing = root.join("existing.md");
    let bytes = "# Keep this note\n\nOriginal content.\n";
    std::fs::write(&existing, bytes).unwrap();
    let (reader, visual) = MissingNoteReader::launch_vault(
        cx,
        root.clone(),
        "existing.md",
        state,
        fixture.path().join("cache"),
    );
    settle(visual);
    let windows = visual.update(|_, cx| cx.windows().len());
    let requests = [
        ("cli-new.md", root.join("cli-new.md"), false),
        ("os new #1.md", root.join("os new #1.md"), true),
        #[cfg(windows)]
        ("cli-plain.md", requested_root.join("cli-plain.md"), false),
        #[cfg(windows)]
        (
            "cli-alias.md",
            format!(
                "{}/VAULT/cli-alias.md",
                fixture.path().display().to_string().replace('\\', "/")
            )
            .into(),
            false,
        ),
        #[cfg(windows)]
        (
            "os-alias.md",
            fixture.path().join("VAULT").join("os-alias.md"),
            true,
        ),
    ];
    for (rel, path, os_event) in requests {
        assert!(
            !path.exists(),
            "the incoming path must be missing: {path:?}"
        );
        eprintln!("open missing note: vault={root:?}, incoming={path:?}, os_event={os_event}");
        visual.update(|_, cx| {
            if os_event {
                // Encode spaces and #, and translate a Windows verbatim drive
                // path to file:///C:/... without injecting its ? into the URL.
                let url = url::Url::from_file_path(&path).unwrap().to_string();
                eprintln!("OS open URL: {url}");
                harness::dispatch_urls(vec![url], cx);
            } else {
                harness::open_window(path.clone(), cx).unwrap();
            }
        });
        settle(visual);
        visual.update(|_, cx| {
            let r = &reader;
            assert_eq!(
                cx.windows().len(),
                windows,
                "the existing vault window is reused for {path:?}"
            );
            assert_eq!(r.current_rel(cx), rel);
            assert!(!r.single_file(cx));
            assert!(r.editing(cx));
            assert_eq!(std::fs::read(root.join(rel)).unwrap(), b"");
            assert_eq!(std::fs::read_to_string(&existing).unwrap(), bytes);
        });
    }
}
