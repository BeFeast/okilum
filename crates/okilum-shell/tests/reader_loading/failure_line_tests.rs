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
