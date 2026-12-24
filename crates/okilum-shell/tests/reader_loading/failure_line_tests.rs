//! #4244: the status line of a vault that could not be prepared.
use ::core::prelude::v1::test;
use anyhow::Context as _;
use gpui::*;
use okilum_shell::reader_loading_fixture::*;
use okilum_shell_kit::load_failure::{Action, LoadFailure};
use std::path::Path;

/// Open a vault, let `spoil` break it before its preparation, and return the
/// status line and tooltip after checking that the line fits a window of the
/// smallest width.
fn failed_line(
    cx: &mut TestAppContext,
    spoil: impl FnOnce(&Path),
    injected: Option<std::io::Error>,
) -> (String, String) {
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
