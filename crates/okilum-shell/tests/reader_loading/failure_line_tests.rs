//! #4244: the status line of a vault that could not be prepared.
use ::core::prelude::v1::test;
use anyhow::Context as _;
use gpui::*;
use okilum_shell::reader_loading_fixture::*;
use okilum_shell_kit::load_failure::{Action, LoadFailure};
use std::path::Path;

/// Open a vault in a window of the smallest width and let `spoil` break it
/// before its preparation.
fn failed_reader(
    cx: &mut TestAppContext,
    spoil: impl FnOnce(&Path),
    injected: Option<std::io::Error>,
) -> (Reader, &mut VisualTestContext) {
    cx.update(|cx| {
        test_init(cx);
        okilum_shell::reader_startup_fixture::bind_keys(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n").unwrap();
    let (release, hold) = async_channel::bounded(1);
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(
            Opts {
                vault: Some(root.clone()),
                note: Some("start.md".into()),
                index_dir: Some(temp.path().join("cache")),
                session_directory: Some(temp.path().join("state")),
                preparation_hold: Some(hold),
                ..Default::default()
            },
            window,
            cx,
        );
        entity = Some(reader.clone());
        root_view(&reader, window, cx)
    });
    let reader = entity.unwrap();
    visual.run_until_parked();
    visual.simulate_resize(size(px(600.), px(400.)));
    reader.update_in(visual, |reader, window, cx| {
        assert!(reader.document_ready(), "control: the note is open");
        if let Some(error) = injected {
            let error = Err::<(), _>(error)
                .with_context(|| format!("Scan vault inventory {}", root.display()))
                .with_context(|| format!("Prepare vault {}", root.display()))
                .unwrap_err();
            let failure = LoadFailure::new(Action::PrepareVault(Some(&root)), &error);
            let generation = *reader.loading().generation();
            reader.apply_preparation_event(generation, Event::Failed(failure, None), window, cx);
        }
    });
    spoil(&root);
    release.send_blocking(()).unwrap();
    visual.run_until_parked();
    (reader, visual)
}

/// The status line and tooltip of [`failed_reader`], after checking that the
/// line fits its window.
fn failed_line(
    cx: &mut TestAppContext,
    spoil: impl FnOnce(&Path),
    injected: Option<std::io::Error>,
) -> (String, String) {
    let (reader, visual) = failed_reader(cx, spoil, injected);
    let (line, tooltip) = reader.read_with(visual, |reader, _| {
        assert!(!*reader.loading().active(), "control: the load ended");
        reader.loading_line().expect("a failed load has a line")
    });
    let shown = visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        let run = TextRun {
            len: line.len(),
            font: window.text_style().font(),
            color: black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let size = rems(0.75).to_pixels(window.rem_size());
        window
            .text_system()
            .shape_line(line.clone().into(), size, &[run], None)
            .width()
    });
    let place = visual.debug_bounds("reader-loading-phase").unwrap();
    assert!(
        shown <= place.size.width + px(1.),
        "«{line}» needs {shown:?} and is cut at {:?}",
        place.size.width
    );
    assert!(tooltip.starts_with("Prepare vault "), "{tooltip}");
    let root = reader.read_with(visual, |reader, _| reader.vault_root().clone());
    assert!(tooltip.contains(&root.display().to_string()), "{tooltip}");
    (line, tooltip)
}

#[gpui::test]
fn issue4244_a_full_disk_is_named_in_the_visible_line(cx: &mut TestAppContext) {
    let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
    let message = full.to_string();
    let (line, tooltip) = failed_line(cx, |_| {}, Some(full));
    assert_eq!(line, "Can’t prepare this vault: the disk is full");
    assert!(tooltip.ends_with(&message), "{tooltip}");
}

#[cfg(unix)]
#[gpui::test]
fn issue4244_a_refused_permission_is_named_in_the_visible_line(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    let (line, tooltip) = failed_line(
        cx,
        |root| {
            let none = std::fs::Permissions::from_mode(0o000);
            std::fs::set_permissions(root, none).unwrap();
            let error = std::fs::read_dir(root).expect_err("control: not run as root");
            assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        },
        None,
    );
    assert_eq!(line, "Can’t prepare this vault: no permission");
    assert!(tooltip.contains("Permission denied"), "{tooltip}");
}

#[cfg(unix)]
#[gpui::test]
fn issue4244_a_missing_folder_is_named_in_the_visible_line(cx: &mut TestAppContext) {
    let (line, tooltip) = failed_line(
        cx,
        |root| std::fs::rename(root, root.with_extension("away")).unwrap(),
        None,
    );
    assert_eq!(line, "Can’t prepare this vault: the folder is missing");
    assert!(tooltip.contains("No such file or directory"), "{tooltip}");
}

#[gpui::test]
fn issue4244_a_lost_network_folder_is_named_in_the_visible_line(cx: &mut TestAppContext) {
    let away = std::io::Error::from(std::io::ErrorKind::HostUnreachable);
    let (line, _) = failed_line(cx, |_| {}, Some(away));
    assert_eq!(line, "Can’t prepare this vault: network folder offline");
}

/// A folder in the quick viewer that exists but may not be listed.
#[cfg(unix)]
fn open_unreadable_folder(
    cx: &mut TestAppContext,
) -> (tempfile::TempDir, Reader, &mut VisualTestContext) {
    use std::os::unix::fs::PermissionsExt as _;
    cx.update(|cx| {
        test_init(cx);
        okilum_shell::reader_startup_fixture::bind_keys(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().canonicalize().unwrap().join("folder");
    std::fs::create_dir(&folder).unwrap();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o000)).unwrap();
    let error = std::fs::read_dir(&folder).expect_err("control: not run as root");
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    let (reader, visual) = open_reader(
        cx,
        Opts {
            open_path: Some(folder),
            single_file: true,
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    (temp, reader, visual)
}

#[cfg(unix)]
#[gpui::test]
fn issue4244_an_unreadable_quick_view_folder_is_called_a_folder(cx: &mut TestAppContext) {
    let (_temp, reader, visual) = open_unreadable_folder(cx);
    let (line, tooltip) = reader
        .read_with(visual, |reader, _| reader.loading_line())
        .expect("a failed load has a line");
    assert_eq!(line, "Can’t open this folder: no permission");
    assert!(
        tooltip.contains("The requested directory cannot be read"),
        "{tooltip}"
    );
}

#[cfg(unix)]
#[gpui::test]
fn issue4244_an_unchanged_failure_is_logged_once_across_retries(cx: &mut TestAppContext) {
    let (temp, reader, visual) = open_unreadable_folder(cx);
    let log = temp
        .path()
        .join("state")
        .join(okilum_shell_platform::diagnostic_trace::LOG_FILE);
    let logged = || {
        let log = std::fs::read_to_string(&log).unwrap_or_default();
        log.matches("The requested directory cannot be read")
            .count()
    };
    assert_eq!(logged(), 1, "control: the failure is logged");
    for _ in 0..2 {
        let before = reader.read_with(visual, |reader, _| *reader.loading().generation());
        reader.update_in(visual, |reader, window, cx| {
            reader.retry_loading(window, cx)
        });
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| {
            assert_ne!(
                *reader.loading().generation(),
                before,
                "control: it retried"
            );
            assert!(reader.loading_line().is_some(), "control: it failed again");
        });
    }
    assert_eq!(logged(), 1);
}

/// #4348: the folder was shown, and a later listing failed. Retry lists it
/// again, with the folders open in the tree, and the error goes away.
#[cfg(unix)]
#[gpui::test]
fn issue4348_retry_lists_a_quick_view_folder_that_failed_later(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    cx.update(|cx| {
        test_init(cx);
        okilum_shell::reader_startup_fixture::bind_keys(cx);
    });
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().canonicalize().unwrap().join("folder");
    std::fs::create_dir_all(folder.join("sub/deep")).unwrap();
    std::fs::write(folder.join("one.md"), "# One\n").unwrap();
    std::fs::write(folder.join("sub/deep/nested.md"), "# Nested\n").unwrap();
    let (reader, visual) = open_reader(
        cx,
        Opts {
            open_path: Some(folder.clone()),
            single_file: true,
            session_directory: Some(temp.path().join("state")),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    let listed = |reader: &Reader, visual: &mut VisualTestContext| {
        reader.read_with(visual, |reader, _| {
            let entries = reader.vault().entries.iter();
            entries.map(|entry| entry.path.clone()).collect::<Vec<_>>()
        })
    };
    for browsed in ["sub", "sub/deep"] {
        reader.update_in(visual, |reader, _, cx| {
            reader.load_quick_folder(browsed.into(), cx)
        });
        visual.run_until_parked();
    }
    let before = listed(&reader, visual);
    assert!(before.contains(&"sub/deep/nested.md".to_owned()), "control");

    let mode = |mode| {
        let mode = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(&folder, mode).unwrap();
    };
    let retry = |reader: &Reader, visual: &mut VisualTestContext| {
        reader.update_in(visual, |reader, window, cx| {
            reader.retry_loading(window, cx)
        });
        visual.run_until_parked();
    };
    // The listing after the first publication is refused.
    mode(0o000);
    let error = std::fs::read_dir(&folder).expect_err("control: not run as root");
    reader.update_in(visual, |reader, window, cx| {
        let action = Action::OpenFolder(&folder);
        let failure = LoadFailure::new(action, &error.into());
        let generation = *reader.loading().generation();
        reader.apply_preparation_event(generation, Event::Failed(failure, None), window, cx);
    });
    let line = |reader: &Reader, visual: &mut VisualTestContext| {
        reader.read_with(visual, |reader, _| reader.loading_line().map(|line| line.0))
    };
    let refused = Some("Can’t open this folder: no permission".to_owned());
    assert_eq!(line(&reader, visual), refused, "control");
    retry(&reader, visual);
    assert_eq!(line(&reader, visual), refused, "still refused");

    mode(0o755);
    std::fs::write(folder.join("two.md"), "# Two\n").unwrap();
    retry(&reader, visual);
    assert_eq!(line(&reader, visual), None, "the error is gone");
    let after = listed(&reader, visual);
    assert!(after.contains(&"two.md".to_owned()), "{after:?}");
    for path in before {
        assert!(after.contains(&path), "{path} is no longer listed");
    }
}

/// #4347: the whole chain can be read in the narrowest window.
#[gpui::test]
fn issue4347_the_tooltip_wraps_inside_the_window(cx: &mut TestAppContext) {
    let (reader, visual) = failed_reader(cx, |_| {}, Some(std::io::ErrorKind::StorageFull.into()));
    let line = visual.debug_bounds("reader-loading-phase").unwrap();
    visual.simulate_mouse_move(line.center(), None, Modifiers::default());
    for _ in 0..20 {
        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(100));
        visual.run_until_parked();
    }
    let window = visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        window.viewport_size()
    });
    let shown = visual
        .debug_bounds("reader-loading-tooltip")
        .expect("control: the tooltip is up");
    assert!(shown.left() >= px(0.) && shown.top() >= px(0.), "{shown:?}");
    assert!(shown.right() <= window.width, "{shown:?} in {window:?}");
    assert!(shown.bottom() <= window.height, "{shown:?} in {window:?}");
    let text = reader.read_with(visual, |reader, _| reader.loading_line().unwrap().1);
    let (needed, line_height) = visual.update(|window, _| {
        let run = TextRun {
            len: text.len(),
            font: window.text_style().font(),
            color: black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let size = rems(0.875).to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(text.into(), size, &[run], None);
        (line.width(), size)
    });
    assert!(needed > window.width, "control: longer than the window");
    let lines = (needed / shown.size.width).ceil();
    assert!(
        shown.size.height >= line_height * lines,
        "{shown:?} cannot hold {lines} lines"
    );
}
