use ::core::prelude::v1::test;
use anyhow::{bail, Result};
use gpui::*;
use gpui_component::Root;
use okilum_shell::reader_open_fixture::*;
use std::path::{Path, PathBuf};

#[test]
fn open_failures_show_plain_words_without_os_errors() {
    use std::io::{Error as Io, ErrorKind};
    let denied = anyhow::Error::from(Io::from(ErrorKind::PermissionDenied))
        .context("This file or folder couldn’t be opened.");
    let missing = anyhow::Error::from(Io::from(ErrorKind::NotFound))
        .context("The requested path is missing or inaccessible");
    let other = anyhow::Error::from(Io::other("device not ready (os error 21)"));
    let utf8 = anyhow::Error::from(Io::from(ErrorKind::InvalidData))
        .context("The Markdown file cannot be read as UTF-8");
    for (error, expected) in [
        (&denied, "Okilum doesn’t have permission"),
        (&missing, "This file or folder no longer exists"),
        (&other, "This file or folder couldn’t be opened."),
        (&utf8, "The Markdown file cannot be read as UTF-8"),
    ] {
        let text = open_error_text(error);
        assert!(text.starts_with(expected), "{text}");
        assert!(!text.contains("os error"), "{text}");
        assert!(!text.contains(':'), "{text}");
    }
    // Positive control: the raw chain still carries the OS detail for stderr.
    assert!(format!("{other:#}").contains("os error 21"));
    let authored = anyhow::anyhow!("Select exactly one file or folder");
    assert_eq!(
        open_error_text(&authored),
        "Select exactly one file or folder"
    );
}

fn tree(root: &Path) -> std::collections::BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn walk(
        root: &Path,
        dir: &Path,
        out: &mut std::collections::BTreeMap<PathBuf, Option<Vec<u8>>>,
    ) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path.strip_prefix(root).unwrap().to_path_buf();
            if path.is_dir() {
                out.insert(rel, None);
                walk(root, &path, out);
            } else {
                out.insert(rel, Some(std::fs::read(path).unwrap()));
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(root, root, &mut out);
    out
}
fn parse(args: &[&str]) -> Result<Opts> {
    match parse_args(args.iter().map(std::ffi::OsString::from), Opts::default())? {
        Command::Launch(opts) => Ok(*opts),
        Command::Help => bail!("Unexpected help"),
        Command::UninstallData { .. } => bail!("Unexpected uninstall"),
        Command::BuildInfo => bail!("Unexpected build info"),
    }
}
/// #3208: `--no-history` is an option, not a path to open.
#[test]
fn issue3208_no_history_is_an_option() {
    let opts = parse(&["--no-history"]).unwrap();
    assert!(opts.no_history);
    assert!(opts.open_path.is_none() && opts.vault.is_none());
    assert!(!parse(&[]).unwrap().no_history, "control: off by default");
}

/// #1049: a clicked link arrives as the argument; a `%u` file arrives
/// as a file: URL. Neither becomes a bogus path.
#[test]
fn link_and_file_url_arguments() {
    let opts = parse(&["okilum://v/Notes/Plan.md?line=3"]).unwrap();
    assert_eq!(
        opts.link.as_deref(),
        Some("okilum://v/Notes/Plan.md?line=3")
    );
    assert!(opts.open_path.is_none(), "a link is not a file path");
    assert!(parse(&["OKILUM://v/N/a.md"]).unwrap().link.is_some());
    assert!(parse(&["okilum://v/N/a.md", "okilum://v/N/b.md"]).is_err());
    // A local Windows file URL must name a drive. The Unix fixture has none.
    #[cfg(windows)]
    let (url, path) = (
        "file:///C:/Users/Name/My%20notes/a.md",
        r"C:\Users\Name\My notes\a.md",
    );
    #[cfg(not(windows))]
    let (url, path) = ("file:///tmp/My%20notes/a.md", "/tmp/My notes/a.md");
    let file = parse(&[url]).unwrap();
    assert_eq!(file.open_path.as_deref(), Some(Path::new(path)));
    assert!(file.link.is_none());
    // Positive control: after `--` both are ordinary file names.
    let literal = parse(&["--", "okilum:x"]).unwrap();
    assert!(literal.link.is_none());
    assert_eq!(literal.open_path.as_deref(), Some(Path::new("okilum:x")));
    // Non-ASCII names are paths, not schemes, and never split a character.
    let name = parse(&["öööö.md"]).unwrap();
    assert_eq!(name.open_path.as_deref(), Some(Path::new("öööö.md")));
    assert!(name.link.is_none());
}

/// #1160: several log files open together; any other second path is
/// still refused.
#[test]
fn several_log_paths_open_together() {
    let opts = parse(&["a.jsonl", "logs/b.log", "c.ndjson"]).unwrap();
    assert_eq!(opts.open_path.as_deref(), Some(Path::new("a.jsonl")));
    assert_eq!(
        opts.extra_logs,
        [PathBuf::from("logs/b.log"), PathBuf::from("c.ndjson")]
    );
    assert!(parse(&["a.jsonl", "notes.md"]).is_err());
    assert!(parse(&["notes.md", "a.jsonl"]).is_err());
    // Positive control: one path still opens alone.
    let single = parse(&["notes.md"]).unwrap();
    assert!(single.extra_logs.is_empty());
}

#[test]
fn build_info_is_a_standalone_command() {
    let command =
        |args: &[&str]| parse_args(args.iter().map(std::ffi::OsString::from), Opts::default());
    assert!(matches!(command(&["--build-info"]), Ok(Command::BuildInfo)));
    assert!(command(&["--build-info", "--vault", "/notes"]).is_err());
    // Positive control: after `--` it is a file name.
    assert!(matches!(
        command(&["--", "--build-info"]),
        Ok(Command::Launch(_))
    ));
}

#[test]
fn uninstall_data_is_a_standalone_command() {
    let command =
        |args: &[&str]| parse_args(args.iter().map(std::ffi::OsString::from), Opts::default());
    assert!(matches!(
        command(&["--uninstall-data"]),
        Ok(Command::UninstallData { assume_yes: false })
    ));
    assert!(matches!(
        command(&["--uninstall-data", "--yes"]),
        Ok(Command::UninstallData { assume_yes: true })
    ));
    assert!(command(&["--uninstall-data", "--vault", "/notes"]).is_err());
    // After `--` it is an ordinary file name, not the command.
    assert!(matches!(
        command(&["--", "--uninstall-data"]),
        Ok(Command::Launch(_))
    ));
}
#[gpui::test]
fn dock_folder_urls_ask_replace_and_remember(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let roots: Vec<_> = ["one", "two", "three"]
        .into_iter()
        .map(|name| {
            let root = fixture.path().join(name);
            std::fs::create_dir(&root).unwrap();
            std::fs::write(root.join("note.md"), "# Note").unwrap();
            root.canonicalize().unwrap()
        })
        .collect();
    // Dock deliveries below open folders that already are vaults; a folder
    // that is not yet one opens as a folder view without the prompt (#3098).
    for root in &roots {
        okilum_shell_kit::reader_history::ReadingHistory::record_usable_document(
            &state, root, "note.md",
        )
        .unwrap();
    }
    let opts = |index: usize| Opts {
        vault: Some(roots[index].clone()),
        session_directory: Some(state.clone()),
        note: Some("note.md".into()),
        ..Default::default()
    };
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
            state.clone(),
        ));
        reader_ui_state::install(&state, cx);
        assert_eq!(reader_ui_state::vault_open(cx), "ask");
        finish_open(Ok(opts(0)), cx);
    });
    cx.run_until_parked();
    let source = cx.update(|cx| readers(cx)[0].downgrade());
    let original = cx.update(|cx| source.upgrade().unwrap().read(cx).reader_window());
    cx.update(|cx| {
        focused(source.clone(), cx);
        dispatch_urls(
            vec![url::Url::from_directory_path(&roots[1]).unwrap().into()],
            cx,
        );
    });
    cx.run_until_parked();
    assert_eq!(
        cx.windows().len(),
        2,
        "ask creates a choice, not a second Reader"
    );
    cx.update(|cx| {
        assert_eq!(readers(cx).len(), 1);
        assert_eq!(source.upgrade().unwrap().read(cx).vault_root(), roots[0]);
        let prompt = cx.windows().into_iter().find(|w| *w != original).unwrap();
        with_destination(prompt, cx, |this| {
            this.remember();
            this.answer(true);
        });
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(reader_ui_state::vault_open(cx), "current");
        assert_eq!(source.upgrade().unwrap().read(cx).vault_root(), roots[1]);
        assert_eq!(source.upgrade().unwrap().read(cx).reader_window(), original);
        reader_ui_state::flush(cx);
        reader_ui_state::install(&state, cx);
        assert_eq!(
            reader_ui_state::vault_open(cx),
            "current",
            "remember survives reload"
        );
        reader_ui_state::set_vault_open("new", cx);
        dispatch_urls(
            vec![url::Url::from_directory_path(&roots[2]).unwrap().into()],
            cx,
        );
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(readers(cx).len(), 2);
        assert_eq!(source.upgrade().unwrap().read(cx).vault_root(), roots[1]);
    });
    cx.update(|cx| {
        reader_ui_state::set_vault_open("ask", cx);
        original
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        new_window(cx);
    });
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(readers(cx).len(), 3, "New Window bypasses Ask"));
    cx.update(|cx| {
        for handle in cx.windows() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    });
}

#[gpui::test]
fn pending_vault_choice_survives_its_source_window_closing(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let roots: Vec<_> = ["first", "requested"]
        .into_iter()
        .map(|name| {
            let root = fixture.path().join(name);
            std::fs::create_dir(&root).unwrap();
            std::fs::write(root.join("note.md"), "# Note").unwrap();
            root.canonicalize().unwrap()
        })
        .collect();
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        reader_ui_state::install(&fixture.path().join("state"), cx);
        finish_open(
            Ok(Opts {
                vault: Some(roots[0].clone()),
                ..Default::default()
            }),
            cx,
        );
    });
    cx.run_until_parked();
    let source = cx.update(|cx| readers(cx)[0].clone());
    let original = cx.update(|cx| source.read(cx).reader_window());
    cx.update(|cx| {
        finish_open_from(
            Ok(Opts {
                vault: Some(roots[1].clone()),
                ..Default::default()
            }),
            Some(source.downgrade()),
            cx,
        )
    });
    cx.run_until_parked();
    let prompt = cx.windows().into_iter().find(|w| *w != original).unwrap();
    cx.update(|cx| {
        original
            .update(cx, |_, window, _| window.remove_window())
            .unwrap()
    });
    cx.run_until_parked();
    // Keep the Reader entity alive: native-window liveness matters too.
    cx.update(|cx| {
        with_destination(prompt, cx, |this| {
            this.remember();
            assert!(!this.source_is_open());
            this.answer(true);
            assert_eq!(
                reader_ui_state::vault_open(this.app()),
                "ask",
                "unavailable choice is not remembered"
            );
        })
    });
    cx.run_until_parked();
    assert!(
        cx.windows().contains(&prompt),
        "request remains available for an explicit new-window choice"
    );
    cx.update(|cx| with_destination(prompt, cx, |this| this.answer(false)));
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(reader_ui_state::vault_open(cx), "new");
        assert!(reader_of(&roots[1], cx).is_some());
        assert!(!cx.windows().contains(&prompt));
        for handle in cx.windows() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    });
}

#[gpui::test]
fn ordinary_startup_restores_local_document_and_first_run_opens_entry(cx: &mut TestAppContext) {
    use okilum_shell_kit::reader_history::ReadingHistory;
    let fixture = std::env::temp_dir().join(format!("okilum-startup364-{}", uuid::Uuid::new_v4()));
    let state = fixture.join("state");
    let root = fixture.join("vault");
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("last.md"), "# Last document").unwrap();
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        reader_startup::launch(
            Opts {
                session_directory: Some(state.clone()),
                ..Default::default()
            },
            cx,
        );
    });
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1, "first run offers local entry");
    cx.update(|cx| assert!(registered(cx).is_empty()));
    ReadingHistory::record_usable_document(&state, &root, "last.md").unwrap();
    cx.update(|cx| {
        reader_startup::launch(
            Opts {
                session_directory: Some(state.clone()),
                index_dir: Some(fixture.join("index")),
                ..Default::default()
            },
            cx,
        )
    });
    cx.run_until_parked();
    assert_eq!(
        cx.windows().len(),
        1,
        "publication removes the entry window"
    );
    cx.update(|cx| {
        let readers = &registered(cx);
        assert_eq!(readers.len(), 1);
        let reader = readers[0].0.upgrade().unwrap();
        assert_eq!(reader.read(cx).current_rel(), "last.md");
        assert_eq!(reader.read(cx).vault_root(), root);
        assert!(reader.read(cx).document_ready());
    });
    std::fs::remove_dir_all(fixture).unwrap();
}

#[gpui::test]
fn window_open_reports_platform_view_and_first_draw_inside_native_window_open(
    cx: &mut TestAppContext,
) {
    // #1008: the first launch's window cost must be attributable to a step.
    use okilum_shell_kit::reader_history::ReadingHistory;
    use okilum_shell_platform::diagnostic_trace as reader_diagnostics;
    let fixture =
        std::env::temp_dir().join(format!("okilum-window-phases-{}", uuid::Uuid::new_v4()));
    let state = fixture.join("state");
    let root = fixture.join("vault");
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("last.md"), "# Last document").unwrap();
    // A remembered document makes the launch open the Reader window, not the entry.
    ReadingHistory::record_usable_document(&state, &root, "last.md").unwrap();
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(reader_diagnostics::LaunchTrace(
            reader_diagnostics::Trace::new(Some(state.clone()), None),
        ));
        reader_startup::launch(
            Opts {
                session_directory: Some(state.clone()),
                index_dir: Some(fixture.join("index")),
                ..Default::default()
            },
            cx,
        );
    });
    cx.run_until_parked();
    let wanted = [
        "window_platform_create",
        "window_view_build",
        "window_first_draw",
        "native_window_open",
    ];
    let mut seen: Vec<(String, f64)> = Vec::new();
    // The diagnostic thread writes asynchronously; leave it ample time on a loaded runner.
    for _ in 0..2000 {
        let text = std::fs::read_to_string(state.join("reader-diagnostic.log")).unwrap_or_default();
        seen = text
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter_map(|event| {
                let phase = event["phase"].as_str()?.to_string();
                wanted.contains(&phase.as_str()).then(|| {
                    (
                        phase,
                        event["details"]["duration_ms"].as_f64().unwrap_or(-1.),
                    )
                })
            })
            .collect();
        if seen.len() >= wanted.len() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let names: Vec<&str> = seen.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, wanted, "each step reports once, the whole last");
    assert!(seen.iter().all(|(_, ms)| *ms >= 0.), "{seen:?}");
    let steps: f64 = seen[..3].iter().map(|(_, ms)| ms).sum();
    assert!(
        steps <= seen[3].1 + 1.,
        "the steps are parts of native_window_open: {seen:?}"
    );
    std::fs::remove_dir_all(fixture).unwrap();
}

#[gpui::test]
fn restored_quick_session_does_not_index_its_folder(cx: &mut TestAppContext) {
    use okilum_shell_kit::reader_history::ReadingHistory;
    let fixture =
        std::env::temp_dir().join(format!("okilum-quick-restore-{}", uuid::Uuid::new_v4()));
    let root = fixture.join("notes");
    let state = fixture.join("state");
    let cache = fixture.join("cache");
    std::fs::create_dir_all(root.join(".obsidian")).unwrap();
    std::fs::write(root.join("last.md"), "# Restored quick document").unwrap();
    ReadingHistory::record_document_mode(&state, &root, "last.md", true).unwrap();
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        reader_startup::launch(
            Opts {
                session_directory: Some(state),
                index_dir: Some(cache.clone()),
                ..Default::default()
            },
            cx,
        );
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let readers = &registered(cx);
        assert_eq!(readers.len(), 1);
        let reader = readers[0].0.upgrade().unwrap();
        assert!(reader.read(cx).single_file());
        assert!(reader.read(cx).document_ready());
        assert_eq!(reader.read(cx).current_rel(), "last.md");
    });
    assert!(!cache.exists());
    std::fs::remove_dir_all(fixture).unwrap();
}

fn explicit_delivery_wins_startup(cx: &mut TestAppContext, entry_first: bool) {
    use okilum_shell_kit::reader_history::ReadingHistory;
    let fixture =
        std::env::temp_dir().join(format!("okilum-startup-delivery-{}", uuid::Uuid::new_v4()));
    let state = fixture.join("state");
    let root = fixture.join("vault");
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("saved.md"), "# Saved").unwrap();
    std::fs::write(root.join("explicit.md"), "# Explicit").unwrap();
    if !entry_first {
        ReadingHistory::record_usable_document(&state, &root, "saved.md").unwrap();
    }
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
            state.clone(),
        ));
        reader_startup::launch(
            Opts {
                session_directory: Some(state.clone()),
                index_dir: Some(fixture.join("index")),
                ..Default::default()
            },
            cx,
        );
    });
    if entry_first {
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1, "entry was actually shown");
        cx.update(|cx| assert!(registered(cx).is_empty()));
    }
    cx.update(|cx| {
        dispatch_urls(
            vec![url::Url::from_file_path(root.join("explicit.md"))
                .unwrap()
                .into()],
            cx,
        );
        if entry_first {
            // #1110: the window is created after a background step; the
            // start window must stay until then or the app quits.
            assert_eq!(cx.windows().len(), 1, "start window kept meanwhile");
        }
    });
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1, "no stale restore or entry remains");
    cx.update(|cx| {
        let readers = &registered(cx);
        assert_eq!(readers.len(), 1);
        let reader = readers[0].0.upgrade().unwrap();
        assert_eq!(
            reader.read(cx).current_rel(),
            "explicit.md",
            "positive delivery control"
        );
        assert!(reader.read(cx).document_ready());
    });
    std::fs::remove_dir_all(fixture).unwrap();
}

#[gpui::test]
fn explicit_delivery_supersedes_pending_restore(cx: &mut TestAppContext) {
    explicit_delivery_wins_startup(cx, false);
}

#[gpui::test]
fn explicit_delivery_replaces_first_run_entry(cx: &mut TestAppContext) {
    explicit_delivery_wins_startup(cx, true);
}

/// #1137: on macOS the app outlives its last window; a reopen (Dock
/// click, `open -a`) with no window brings back the last vault, or the
/// start screen when there is none. With a window it opens nothing new.
#[gpui::test]
fn reopen_without_windows_restores_the_last_vault_or_the_start_screen(cx: &mut TestAppContext) {
    use okilum_shell_kit::reader_history::ReadingHistory;
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let root = fixture.path().join("Notes");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("Plan.md"), "# Plan").unwrap();
    let root = root.canonicalize().unwrap();
    let base = Opts {
        session_directory: Some(state.clone()),
        index_dir: Some(fixture.path().join("index")),
        ..Default::default()
    };
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
            state.clone(),
        ));
        reader_startup::set_reopen_base(base.clone(), cx);
        // macOS keeps the app running without windows (#1137).
        cx.set_quit_mode(gpui::QuitMode::Explicit);
        // No history yet: the first launch shows the start screen.
        reader_startup::launch(base.clone(), cx);
    });
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1, "start screen");
    let close_all = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            for window in cx.windows() {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        });
        cx.run_until_parked();
        assert!(
            cx.update(|cx| cx.windows().is_empty()),
            "all windows closed"
        );
    };
    // Reopen with no window and no history: the start screen again.
    close_all(cx);
    cx.update(reader_startup::reopen);
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(cx.windows().len(), 1);
        assert!(registered(cx).iter().all(|(r, _)| r.upgrade().is_none()));
    });
    // With a remembered vault, reopen restores it.
    ReadingHistory::record_usable_document(&state, &root, "Plan.md").unwrap();
    close_all(cx);
    cx.update(reader_startup::reopen);
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(cx.windows().len(), 1, "one window, the vault");
        let reader = registered(cx)
            .iter()
            .find_map(|(r, _)| r.upgrade())
            .expect("a Reader was opened");
        assert_eq!(reader.read(cx).vault_root(), root);
        assert_eq!(reader.read(cx).current_rel(), "Plan.md");
    });
    // Positive control: a reopen while a window exists opens nothing new.
    cx.update(reader_startup::reopen);
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1);
}

/// #1325: every open vault window comes back after a quit and a launch,
/// each on its own last note; a vault that is gone is skipped and the
/// others still open. The set is on disk before the quit (a crash keeps
/// it), and windows closing as the app ends do not change it.
#[gpui::test]
fn launch_reopens_every_vault_window_and_skips_a_missing_one(cx: &mut TestAppContext) {
    use okilum_shell_kit::reader_history::ReadingHistory;
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let roots: Vec<PathBuf> = ["Home", "Work", "Archive"]
        .iter()
        .map(|name| {
            let root = fixture.path().join(name);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("Start.md"), "# Start").unwrap();
            std::fs::write(root.join(format!("{name}.md")), "# Note").unwrap();
            root.canonicalize().unwrap()
        })
        .collect();
    let base = Opts {
        session_directory: Some(state.clone()),
        index_dir: Some(fixture.path().join("index")),
        ..Default::default()
    };
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
            state.clone(),
        ));
        reader_open_windows::install(state.clone(), cx);
        reader_startup::set_reopen_base(base.clone(), cx);
        cx.set_quit_mode(gpui::QuitMode::Explicit);
    });
    for root in &roots {
        let name = root.file_name().unwrap().to_string_lossy().into_owned();
        cx.update(|cx| {
            open_window(
                Opts {
                    vault: Some(root.clone()),
                    note: Some(format!("{name}.md")),
                    ..base.clone()
                },
                cx,
            )
            .unwrap()
        });
        cx.run_until_parked();
    }
    let open_roots = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let mut open: Vec<(PathBuf, String)> = readers(cx)
                .iter()
                .filter(|r| cx.windows().contains(&r.read(cx).reader_window()))
                .map(|r| {
                    (
                        r.read(cx).vault_root().clone(),
                        r.read(cx).current_rel().clone(),
                    )
                })
                .collect();
            open.sort();
            open
        })
    };
    // A restore opens one window after another, waiting on timers.
    let settle = |cx: &mut TestAppContext| {
        for _ in 0..60 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(100));
            cx.run_until_parked();
        }
    };
    // Every window shows its note and no notice.
    let all_shown = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            for reader in readers(cx) {
                let reader = reader.read(cx);
                if !cx.windows().contains(&reader.reader_window()) {
                    continue;
                }
                let root = reader.vault_root();
                let name = root.file_name().unwrap().to_string_lossy();
                assert!(reader.document_ready(), "{name} shows its note");
                assert!(reader.prepared(), "{name} prepared its note");
                assert!(reader.link_notice().is_none(), "{name} shows no notice");
            }
        })
    };
    let mut expected: Vec<(PathBuf, String)> = roots
        .iter()
        .map(|root| {
            let name = root.file_name().unwrap().to_string_lossy();
            (root.clone(), format!("{name}.md"))
        })
        .collect();
    expected.sort();
    assert_eq!(
        open_roots(cx),
        expected,
        "three vault windows before the quit"
    );
    // Recorded as they opened, before any quit: a crash keeps this.
    let mut recorded = reader_open_windows::load(&state);
    recorded.sort();
    let mut sorted_roots = roots.clone();
    sorted_roots.sort();
    assert_eq!(recorded, sorted_roots);

    // Focus decides the front window, not the opening order (#1329):
    // Archive opened last, then the focus goes to Work and on to Home.
    // A crash right after keeps Home in front.
    let window_of = |cx: &mut TestAppContext, root: &PathBuf| {
        cx.update(|cx| {
            readers(cx)
                .into_iter()
                .map(|r| r.read(cx))
                .find(|r| r.vault_root() == *root)
                .map(|r| r.reader_window())
                .unwrap()
        })
    };
    for root in [&roots[1], &roots[0]] {
        let window = window_of(cx, root);
        cx.update(|cx| {
            let _ = window.update(cx, |_, window, _| window.activate_window());
        });
        cx.run_until_parked();
    }
    settle(cx);
    assert_eq!(
        reader_open_windows::load(&state).last(),
        Some(&roots[0]),
        "the window focused last is the front one on disk"
    );

    // Quit, then the windows go away as the app ends.
    cx.update(reader_open_windows::quit);
    cx.update(|cx| {
        for window in cx.windows() {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
    });
    cx.run_until_parked();
    assert_eq!(
        reader_open_windows::load(&state).len(),
        3,
        "closing after quit keeps the set"
    );

    // Launch: all three come back, each on its own last note. The windows
    // record their notes as they come up; here another write holds the
    // history lock meanwhile (#1325, muninn gate): the writes wait for it
    // and no window reports it.
    let busy = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(state.join("reader-session.lock"))
        .unwrap();
    busy.try_lock().unwrap();
    cx.update(|cx| {
        reader_startup::reset(cx);
        reader_startup::launch(base.clone(), cx);
    });
    // Held for 1.5 s, well inside the recorder's patience.
    for _ in 0..15 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        cx.run_until_parked();
    }
    drop(busy);
    settle(cx);
    assert_eq!(open_roots(cx), expected, "every vault window reopens");
    assert_eq!(cx.windows().len(), 3, "no start screen next to them");
    all_shown(cx);
    assert_eq!(
        reader_open_windows::load(&state).last(),
        Some(&roots[0]),
        "the restored front window stays the front one"
    );
    for root in &roots {
        assert!(
            ReadingHistory::last_document(&state, root)
                .unwrap()
                .is_some(),
            "{} recorded its note once the lock was free",
            root.display()
        );
    }

    // Switching between windows re-records each one's note (the VM 150
    // gate saw the notice there too): with the lock held meanwhile, the
    // writes wait and no window reports it.
    let busy = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(state.join("reader-session.lock"))
        .unwrap();
    busy.try_lock().unwrap();
    for reader in cx.update(|cx| readers(cx)) {
        cx.update(|cx| reader.rerecord_usable_document(cx));
    }
    for _ in 0..15 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        cx.run_until_parked();
    }
    drop(busy);
    settle(cx);
    all_shown(cx);

    // A vault folder that is gone is skipped; the other two still open.
    cx.update(reader_open_windows::quit);
    cx.update(|cx| {
        for window in cx.windows() {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
    });
    cx.run_until_parked();
    std::fs::remove_dir_all(&roots[1]).unwrap();
    cx.update(|cx| {
        reader_startup::reset(cx);
        reader_startup::launch(base.clone(), cx);
    });
    settle(cx);
    expected.retain(|(root, _)| root != &roots[1]);
    assert_eq!(open_roots(cx), expected, "the missing vault is skipped");
    assert_eq!(cx.windows().len(), 2);
    all_shown(cx);

    // A damaged reading history does not cost the recorded windows.
    cx.update(reader_open_windows::quit);
    cx.update(|cx| {
        for window in cx.windows() {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
    });
    cx.run_until_parked();
    std::fs::write(state.join("update-session.json"), b"{ damaged").unwrap();
    cx.update(|cx| {
        reader_startup::reset(cx);
        reader_startup::launch(base.clone(), cx);
    });
    settle(cx);
    let reopened: Vec<PathBuf> = open_roots(cx).into_iter().map(|(root, _)| root).collect();
    assert_eq!(
        reopened,
        expected
            .iter()
            .map(|(root, _)| root.clone())
            .collect::<Vec<_>>(),
        "the window set survives a damaged history"
    );
}

/// #1335: duplicate windows of a vault (New Window) and closing either the
/// duplicate or the original keep that vault in the recorded set, and a
/// launch brings back one window per vault.
#[gpui::test]
fn closing_a_duplicate_or_its_original_keeps_the_vault(cx: &mut TestAppContext) {
    use okilum_shell_kit::reader_history::TestSessionDirectory;
    for close_originals in [false, true] {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let roots: Vec<PathBuf> = ["Gate1", "Gate2", "Gate3"]
            .iter()
            .map(|name| {
                let root = fixture.path().join(name);
                std::fs::create_dir_all(&root).unwrap();
                std::fs::write(root.join(format!("{name}.md")), "# Note").unwrap();
                root.canonicalize().unwrap()
            })
            .collect();
        let base = Opts {
            session_directory: Some(state.clone()),
            index_dir: Some(fixture.path().join("index")),
            ..Default::default()
        };
        cx.update(|cx| {
            test_init(cx);
            install(cx);
            cx.set_global(TestSessionDirectory(state.clone()));
            reader_open_windows::install(state.clone(), cx);
            // This fixture explicitly opens several independent vault windows.
            reader_ui_state::install(&state, cx);
            reader_ui_state::set_vault_open("new", cx);
            reader_startup::set_reopen_base(base.clone(), cx);
            cx.set_quit_mode(gpui::QuitMode::Explicit);
        });
        let window_of = |cx: &mut TestAppContext, root: &PathBuf| {
            cx.update(|cx| {
                readers(cx)
                    .into_iter()
                    .filter(|r| cx.windows().contains(&r.read(cx).reader_window()))
                    .find(|r| r.read(cx).vault_root() == *root)
                    .map(|r| r.read(cx).reader_window())
                    .unwrap()
            })
        };
        // As the gate did: each vault opened, and New Window on the first
        // two before the next vault opens.
        for (i, root) in roots.iter().enumerate() {
            if i > 0 {
                let previous = window_of(cx, &roots[i - 1]);
                cx.update(|cx| {
                    let _ = previous.update(cx, |_, window, _| window.activate_window());
                    new_window(cx);
                });
                cx.run_until_parked();
            }
            cx.update(|cx| dispatch_vault(root, cx));
            cx.run_until_parked();
        }
        assert_eq!(cx.windows().len(), 5, "three vaults and two duplicates");
        // Close one window of each duplicated vault.
        let doomed: Vec<gpui::AnyWindowHandle> = cx.update(|cx| {
            let open: Vec<_> = readers(cx)
                .into_iter()
                .filter(|r| cx.windows().contains(&r.read(cx).reader_window()))
                .map(|r| (r.read(cx).vault_root().clone(), r.read(cx).reader_window()))
                .collect();
            roots[..2]
                .iter()
                .map(|root| {
                    let mine: Vec<_> = open.iter().filter(|(r, _)| r == root).collect();
                    assert_eq!(mine.len(), 2, "{} has a duplicate", root.display());
                    mine[if close_originals { 0 } else { 1 }].1
                })
                .collect()
        });
        for window in doomed {
            cx.update(|cx| {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            });
            cx.run_until_parked();
        }
        assert_eq!(cx.windows().len(), 3);
        let mut recorded = reader_open_windows::load(&state);
        recorded.sort();
        assert_eq!(
            recorded, roots,
            "close_originals={close_originals}: recorded set"
        );
        cx.update(reader_open_windows::quit);
        cx.update(|cx| {
            for window in cx.windows() {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        });
        cx.run_until_parked();
        cx.update(|cx| {
            reader_startup::reset(cx);
            reader_startup::launch(base.clone(), cx);
        });
        for _ in 0..60 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(100));
            cx.run_until_parked();
        }
        let mut reopened: Vec<PathBuf> = cx.update(|cx| {
            readers(cx)
                .into_iter()
                .filter(|r| cx.windows().contains(&r.read(cx).reader_window()))
                .map(|r| r.read(cx).vault_root().clone())
                .collect()
        });
        reopened.sort();
        assert_eq!(
            reopened, roots,
            "close_originals={close_originals}: restored"
        );
        cx.update(|cx| {
            for window in cx.windows() {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        });
        cx.run_until_parked();
    }
}

/// #1338: each Reader stays bound to its own window. GPUI binds an entity
/// to the window whose draw last read it, and runs its window callbacks
/// (the quick-open Enter among them) there; a Reader read while another
/// window draws took that window's title.
#[gpui::test]
fn every_reader_stays_bound_to_its_own_window(cx: &mut TestAppContext) {
    use Opts;
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let roots: Vec<PathBuf> = ["Amber", "Bravo", "Charlie"]
        .iter()
        .map(|name| {
            let root = fixture.path().join(name);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join(format!("{name}.md")), "# Note").unwrap();
            std::fs::write(root.join("Other.md"), "# Other").unwrap();
            root.canonicalize().unwrap()
        })
        .collect();
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
            state.clone(),
        ));
        reader_ui_state::install(&state, cx);
    });
    for root in &roots {
        cx.update(|cx| {
            open_window(
                Opts {
                    vault: Some(root.clone()),
                    session_directory: Some(state.clone()),
                    index_dir: Some(fixture.path().join("index")),
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });
        cx.run_until_parked();
    }
    let readers_now = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            readers(cx)
                .into_iter()
                .filter(|r| cx.windows().contains(&r.read(cx).reader_window()))
                .collect::<Vec<_>>()
        })
    };
    let all = readers_now(cx);
    assert_eq!(all.len(), 3);
    // Work in each window as a person does: focus it, open another note,
    // let every window draw.
    for reader in &all {
        let handle = cx.update(|cx| reader.read(cx).reader_window());
        cx.update(|cx| {
            handle
                .update(cx, |_, window, cx| {
                    window.activate_window();
                    reader.update_in(window, cx, |r| r.open_note("Other.md"));
                })
                .unwrap();
            for window in cx.windows() {
                let _ = window.update(cx, |_, window, _| window.refresh());
            }
        });
        cx.run_until_parked();
    }
    cx.update(|cx| {
        for reader in &all {
            let own = reader.read(cx).reader_window();
            let name = reader
                .read(cx)
                .vault_root()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let bound = cx.with_window(reader.entity_id(), |window, _| window.window_handle());
            assert_eq!(
                bound,
                Some(own),
                "{name}'s Reader runs its window callbacks in its own window"
            );
        }
    });
}

/// #1327: a renamed vault is named by its display name in its window
/// titles only; another vault's window keeps its own. Links still name
/// the folder and open the renamed vault; a blank name is the folder.
#[gpui::test]
fn a_renamed_vault_titles_its_windows_and_links_still_open(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let roots: Vec<PathBuf> = ["Gate1", "Gate2"]
        .iter()
        .map(|name| {
            let root = fixture.path().join(name);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("Plan.md"), "# Plan").unwrap();
            root.canonicalize().unwrap()
        })
        .collect();
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
            state.clone(),
        ));
        reader_ui_state::install(&state, cx);
        reader_ui_state::trust_for_links(&roots[1], cx);
    });
    for root in &roots {
        cx.update(|cx| {
            open_window(
                Opts {
                    vault: Some(root.clone()),
                    note: Some("Plan.md".into()),
                    session_directory: Some(state.clone()),
                    index_dir: Some(fixture.path().join("index")),
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });
        cx.run_until_parked();
    }
    let window_of = |cx: &mut TestAppContext, root: &PathBuf| {
        cx.update(|cx| {
            readers(cx)
                .into_iter()
                .find(|r| r.read(cx).vault_root() == *root)
                .map(|r| r.read(cx).reader_window())
                .unwrap()
        })
    };
    let title = |cx: &mut TestAppContext, root: &PathBuf| {
        let window = window_of(cx, root);
        gpui::VisualTestContext::from_window(window, cx).window_title()
    };
    assert_eq!(
        title(cx, &roots[0]).as_deref(),
        Some("Okilum — Plan — Gate1")
    );
    assert_eq!(
        title(cx, &roots[1]).as_deref(),
        Some("Okilum — Plan — Gate2")
    );

    cx.update(|cx| vault_name::set(&roots[1], "  Work  ", cx));
    cx.run_until_parked();
    assert_eq!(
        title(cx, &roots[1]).as_deref(),
        Some("Okilum — Plan — Work"),
        "the renamed vault's window"
    );
    assert_eq!(
        title(cx, &roots[0]).as_deref(),
        Some("Okilum — Plan — Gate1"),
        "the other vault's window keeps its name"
    );
    let copy = || {
        okilum_shell_viewers::reader_files::copy_link(
            &roots[1],
            "Plan.md",
            okilum_shell_viewers::reader_files::LinkScope::Vault,
            &Default::default(),
        )
        .unwrap()
    };
    let display_name = std::fs::read(roots[1].join(".okilum/vault.json")).unwrap();
    cx.update(|cx| {
        assert_eq!(vault_name::shown(&roots[1], cx), "Work");
        // The link still names the folder, never the display name.
        let link = copy();
        assert!(link.contains("Gate2") && !link.contains("Work"), "{link}");
    });
    // #1414: the identity lives beside the display name, never in it.
    assert_eq!(
        std::fs::read(roots[1].join(".okilum/vault.json")).unwrap(),
        display_name
    );
    // The link opens the renamed vault: its window comes forward, no
    // new window and no error.
    let link = copy();
    cx.update(|cx| open_deep_link_among(&link, &roots, cx));
    cx.run_until_parked();
    assert_eq!(
        cx.windows().len(),
        2,
        "the link reuses the renamed vault's window"
    );

    // A blank name goes back to the folder name.
    cx.update(|cx| vault_name::set(&roots[1], "   ", cx));
    cx.run_until_parked();
    assert_eq!(
        title(cx, &roots[1]).as_deref(),
        Some("Okilum — Plan — Gate2")
    );
}

/// #1327: a rename made on another machine arrives as a changed
/// `.okilum/vault.json` (Syncthing); the open window takes the new name
/// without a restart. A broken file afterwards means the folder name.
#[gpui::test]
fn a_name_synced_from_another_machine_shows_without_restart(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let root = fixture.path().join("Gate1");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("Plan.md"), "# Plan").unwrap();
    let root = root.canonicalize().unwrap();
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
            state.clone(),
        ));
        open_window(
            Opts {
                vault: Some(root.clone()),
                note: Some("Plan.md".into()),
                session_directory: Some(state.clone()),
                index_dir: Some(fixture.path().join("index")),
                ..Default::default()
            },
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    let window = cx.update(|cx| cx.windows()[0]);
    let title =
        |cx: &mut TestAppContext| gpui::VisualTestContext::from_window(window, cx).window_title();
    let wait = |cx: &mut TestAppContext| {
        for _ in 0..30 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(100));
            cx.run_until_parked();
        }
    };
    assert_eq!(title(cx).as_deref(), Some("Okilum — Plan — Gate1"));
    // Machine A renamed the vault; Syncthing replaces the file here.
    let file = root.join(vault_name::DIRECTORY).join("vault.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, r#"{"version":1,"name":"Work"}"#).unwrap();
    wait(cx);
    assert_eq!(
        title(cx).as_deref(),
        Some("Okilum — Plan — Work"),
        "picked up"
    );
    cx.update(|cx| assert_eq!(vault_name::shown(&root, cx), "Work"));
    // A conflict copy next to it is never read.
    std::fs::write(
        file.with_file_name("vault.sync-conflict-20261015-120000-ABCDEFG.json"),
        r#"{"version":1,"name":"Home"}"#,
    )
    .unwrap();
    wait(cx);
    assert_eq!(title(cx).as_deref(), Some("Okilum — Plan — Work"));
    // A broken file means the folder name, and is left as it is.
    std::fs::write(&file, b"{ broken").unwrap();
    wait(cx);
    assert_eq!(
        title(cx).as_deref(),
        Some("Okilum — Plan — Gate1"),
        "fallback"
    );
    assert_eq!(
        std::fs::read(&file).unwrap(),
        b"{ broken",
        "never rewritten"
    );
}

/// #1327: the name is read back from the vault after a restart, and the
/// restored windows carry it.
#[gpui::test]
fn a_vault_name_survives_restart_and_restore(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let roots: Vec<PathBuf> = ["Gate1", "Gate2", "Gate3"]
        .iter()
        .map(|name| {
            let root = fixture.path().join(name);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("Plan.md"), "# Plan").unwrap();
            root.canonicalize().unwrap()
        })
        .collect();
    let base = Opts {
        session_directory: Some(state.clone()),
        index_dir: Some(fixture.path().join("index")),
        ..Default::default()
    };
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
            state.clone(),
        ));
        reader_open_windows::install(state.clone(), cx);
        reader_startup::set_reopen_base(base.clone(), cx);
        cx.set_quit_mode(gpui::QuitMode::Explicit);
    });
    for root in &roots {
        cx.update(|cx| {
            open_window(
                Opts {
                    vault: Some(root.clone()),
                    note: Some("Plan.md".into()),
                    ..base.clone()
                },
                cx,
            )
            .unwrap()
        });
        cx.run_until_parked();
    }
    cx.update(|cx| vault_name::set(&roots[1], "Work", cx));
    cx.update(reader_open_windows::quit);
    cx.update(|cx| {
        for window in cx.windows() {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
        // The next process starts with nothing in memory.
        cx.set_global(vault_name::Names::default());
    });
    cx.run_until_parked();
    cx.update(|cx| {
        reader_startup::reset(cx);
        reader_startup::launch(base.clone(), cx);
    });
    for _ in 0..60 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        cx.run_until_parked();
    }
    let windows: Vec<gpui::AnyWindowHandle> = cx.update(|cx| {
        readers(cx)
            .into_iter()
            .filter(|r| cx.windows().contains(&r.read(cx).reader_window()))
            .map(|r| r.read(cx).reader_window())
            .collect()
    });
    let mut titles: Vec<String> = windows
        .into_iter()
        .filter_map(|window| gpui::VisualTestContext::from_window(window, cx).window_title())
        .collect();
    titles.sort();
    assert_eq!(
        titles,
        [
            "Okilum — Plan — Gate1",
            "Okilum — Plan — Gate3",
            "Okilum — Plan — Work",
        ],
        "all three restored, the renamed one by its name"
    );
}

/// New Window with a single-file window in front opens another window
/// of the open vault; it used to do nothing.
#[gpui::test]
fn new_window_from_a_single_file_window_opens_the_vault(cx: &mut TestAppContext) {
    use Opts;
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let root = fixture.path().join("Vault");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("Plan.md"), "# Plan").unwrap();
    std::fs::write(root.join("Loose.md"), "# Loose").unwrap();
    let root = root.canonicalize().unwrap();
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
            state.clone(),
        ));
        open_window(
            Opts {
                vault: Some(root.clone()),
                note: Some("Plan.md".into()),
                session_directory: Some(state.clone()),
                index_dir: Some(fixture.path().join("index")),
                ..Default::default()
            },
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    cx.update(|cx| {
        create_window(
            Opts {
                vault: Some(root.clone()),
                note: Some("Loose.md".into()),
                single_file: true,
                session_directory: Some(state.clone()),
                index_dir: Some(fixture.path().join("index")),
                ..Default::default()
            },
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    let loose = cx.update(|cx| {
        let vault: Vec<_> = readers(cx)
            .into_iter()
            .filter(|reader| !reader.read(cx).single_file())
            .map(|reader| reader.read(cx).reader_window())
            .collect();
        cx.windows()
            .into_iter()
            .find(|window| !vault.contains(window))
            .unwrap()
    });
    cx.update(|cx| {
        let _ = loose.update(cx, |_, window, _| window.activate_window());
    });
    cx.run_until_parked();
    let vault_windows = |cx: &App| {
        readers(cx)
            .into_iter()
            .filter(|reader| !reader.read(cx).single_file())
            .count()
    };
    assert_eq!(cx.update(|cx| vault_windows(cx)), 1);
    cx.update(new_window);
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| vault_windows(cx)),
        2,
        "New Window opened a second window of the vault"
    );
    cx.update(|cx| {
        for handle in cx.windows() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    });
}

/// #1364: a rename made in a vault window (its sidebar menu or its
/// dialog runs inside that window's update) retitles that window and
/// every other window of the vault.
#[gpui::test]
fn a_rename_from_inside_a_window_retitles_it_and_its_siblings(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let root = fixture.path().join("Gate1");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("Plan.md"), "# Plan").unwrap();
    let root = root.canonicalize().unwrap();
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
            state.clone(),
        ));
        open_window(
            Opts {
                vault: Some(root.clone()),
                note: Some("Plan.md".into()),
                session_directory: Some(state.clone()),
                index_dir: Some(fixture.path().join("index")),
                ..Default::default()
            },
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    // A second window of the same vault.
    let first = cx.update(|cx| cx.windows()[0]);
    cx.update(|cx| {
        let _ = first.update(cx, |_, window, _| window.activate_window());
        new_window(cx);
    });
    cx.run_until_parked();
    let windows = cx.update(|cx| cx.windows());
    assert_eq!(windows.len(), 2);
    // Renamed from inside the first window, as its menu and dialog do.
    cx.update(|cx| {
        first
            .update(cx, |_, _, cx| vault_name::set(&root, "Work", cx))
            .unwrap()
    });
    cx.run_until_parked();
    for window in windows {
        assert_eq!(
            gpui::VisualTestContext::from_window(window, cx)
                .window_title()
                .as_deref(),
            Some("Okilum — Plan — Work"),
            "every window of the vault has the new name"
        );
    }
}

/// #1364: the start screen names a renamed vault (read from the vault at
/// launch), and a vault without a name by its folder.
#[gpui::test]
fn the_start_screen_names_vaults_like_everywhere_else(cx: &mut TestAppContext) {
    use okilum_shell_kit::reader_history::ReadingHistory;
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let roots: Vec<PathBuf> = ["Gate1", "Gate2", "Gone"]
        .iter()
        .map(|name| {
            let root = fixture.path().join(name);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("Plan.md"), "# Plan").unwrap();
            root.canonicalize().unwrap()
        })
        .collect();
    std::fs::create_dir_all(roots[1].join(vault_name::DIRECTORY)).unwrap();
    std::fs::write(
        roots[1].join(vault_name::DIRECTORY).join("vault.json"),
        r#"{"version":1,"name":"Work"}"#,
    )
    .unwrap();
    for root in &roots {
        ReadingHistory::record_usable_document(&state, root, "Plan.md").unwrap();
    }
    // The last vault is gone, so the start screen lists the others.
    std::fs::remove_dir_all(&roots[2]).unwrap();
    let base = Opts {
        session_directory: Some(state.clone()),
        index_dir: Some(fixture.path().join("index")),
        ..Default::default()
    };
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
            state.clone(),
        ));
        cx.set_quit_mode(gpui::QuitMode::Explicit);
        reader_startup::launch(base.clone(), cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let named = reader_startup::recent_label(&roots[1], cx);
        assert!(named.starts_with("Work — "), "{named}");
        let plain = reader_startup::recent_label(&roots[0], cx);
        assert!(plain.starts_with("Gate1 — "), "{plain}");
    });
}

/// #1335: two windows of one vault come back as two after a restart, a
/// third vault as one; the recorded set lists the vault twice. Night QA
/// saw A+A → A on Linux and Windows.
#[gpui::test]
fn restore_multiple_vaults_ignores_ask_policy(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let roots: Vec<PathBuf> = ["Amber", "Bravo"]
        .iter()
        .map(|name| {
            let root = fixture.path().join(name);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join(format!("{name}.md")), "# Note").unwrap();
            root.canonicalize().unwrap()
        })
        .collect();
    let base = Opts {
        session_directory: Some(state.clone()),
        index_dir: Some(fixture.path().join("index")),
        ..Default::default()
    };
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
            state.clone(),
        ));
        reader_open_windows::install(state.clone(), cx);
        // This fixture explicitly opens several independent vault windows.
        reader_ui_state::install(&state, cx);
        reader_ui_state::set_vault_open("new", cx);
        reader_startup::set_reopen_base(base.clone(), cx);
        cx.set_quit_mode(gpui::QuitMode::Explicit);
    });
    let settle = |cx: &mut TestAppContext| {
        for _ in 0..60 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(100));
            cx.run_until_parked();
        }
    };
    // Amber, a second Amber window (New Window), then Bravo.
    cx.update(|cx| dispatch_vault(&roots[0], cx));
    settle(cx);
    let amber = cx.update(|cx| cx.windows()[0]);
    cx.update(|cx| {
        let _ = amber.update(cx, |_, window, _| window.activate_window());
        new_window(cx);
    });
    settle(cx);
    cx.update(|cx| dispatch_vault(&roots[1], cx));
    settle(cx);
    let count = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let mut per_vault: Vec<PathBuf> = readers(cx)
                .into_iter()
                .filter(|r| cx.windows().contains(&r.read(cx).reader_window()))
                .map(|r| r.read(cx).vault_root().clone())
                .collect();
            per_vault.sort();
            per_vault
        })
    };
    let expected = vec![roots[0].clone(), roots[0].clone(), roots[1].clone()];
    assert_eq!(
        count(cx),
        expected,
        "two Amber windows and one Bravo before quit"
    );
    let mut recorded = reader_open_windows::load(&state);
    recorded.sort();
    assert_eq!(recorded, expected, "the recorded set lists Amber twice");
    cx.update(|cx| {
        assert_eq!(
            reader_update_restart::capture_count(cx),
            3,
            "update restart includes both windows of the same vault"
        );
        reader_ui_state::set_vault_open("ask", cx);
        reader_ui_state::flush(cx);
    });
    cx.update(reader_open_windows::quit);
    cx.update(|cx| {
        for window in cx.windows() {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
    });
    cx.run_until_parked();
    cx.update(|cx| {
        reader_startup::reset(cx);
        reader_ui_state::install(&state, cx);
        assert_eq!(reader_ui_state::vault_open(cx), "ask");
        reader_startup::launch(base.clone(), cx);
    });
    settle(cx);
    assert_eq!(
        count(cx),
        expected,
        "both Amber windows and Bravo come back"
    );
    assert_eq!(cx.windows().len(), 3, "no start screen next to them");
}

#[gpui::test]
fn switching_one_duplicate_to_quick_keeps_the_other_vault_session(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("notes");
    let state = fixture.path().join("state");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("note.md"), "# Shared vault\n").unwrap();
    let root = root.canonicalize().unwrap();
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        reader_open_windows::install(state.clone(), cx);
        open_window(
            Opts {
                vault: Some(root.clone()),
                note: Some("note.md".into()),
                session_directory: Some(state.clone()),
                cache_base_override: Some(fixture.path().join("cache")),
                ..Default::default()
            },
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    let source = cx.update(|cx| reader_of(&root, cx).unwrap().upgrade().unwrap());
    let weak_source = source.downgrade();
    cx.update(|cx| duplicate_window(weak_source, Some("note.md".into()), cx).detach());
    for _ in 0..60 {
        cx.run_until_parked();
        if cx.update(|cx| readers(cx).len() == 2) {
            break;
        }
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
    }
    let (other, session, searcher) = cx.update(|cx| {
        let all = readers(cx);
        assert_eq!(all.len(), 2, "positive control: a real duplicate window");
        let other = all.into_iter().find(|reader| *reader != source).unwrap();
        let session = source.read(cx).shared_session().unwrap();
        assert!(SharedSession::ptr_eq(
            other.read(cx).shared_session().as_ref().unwrap(),
            &session
        ));
        let searcher = other.read(cx).searcher().unwrap();
        (other, session, searcher)
    });
    cx.update(|cx| {
        source
            .read(cx)
            .reader_window()
            .update(cx, |_, window, cx| {
                source.update_in(window, cx, |reader| reader.switch_window_mode());
            })
            .unwrap();
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let source = source.read(cx);
        assert!(source.single_file());
        assert!(source.shared_session().is_none() && source.searcher().is_none());
        let other = other.read(cx);
        assert!(!other.single_file());
        assert!(SharedSession::ptr_eq(
            other.shared_session().as_ref().unwrap(),
            &session
        ));
        assert!(Searcher::ptr_eq(
            other.searcher().as_ref().unwrap(),
            &searcher
        ));
        assert_eq!(other.current_rel(), "note.md");
        let saved = reader_open_windows::load_session_windows(&state);
        assert_eq!(saved.len(), 2);
        assert_eq!(saved.iter().filter(|(_, quick)| *quick).count(), 1);
    });
}

/// #3098: a folder opened like a file (picker, Finder, drop, command
/// line) is a folder view: single-file mode on that folder, no file
/// selected, nothing indexed and not listed as a vault. «Open folder as
/// vault» converts it; after that the same folder opens as the vault.
#[gpui::test]
fn a_plain_folder_open_is_a_folder_view_until_converted(cx: &mut TestAppContext) {
    use okilum_shell_kit::reader_history::ReadingHistory;
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let root = fixture.path().join("Cline");
    std::fs::create_dir_all(root.join("tasks")).unwrap();
    std::fs::write(root.join("notes.md"), "# Notes").unwrap();
    std::fs::write(root.join("tasks/deep.md"), "# Deep").unwrap();
    let root = root.canonicalize().unwrap();
    let plain = |cx: &mut App| {
        open_window(
            Opts {
                open_path: Some(root.clone()),
                session_directory: Some(state.clone()),
                cache_base_override: Some(fixture.path().join("cache")),
                ..Default::default()
            },
            cx,
        )
        .unwrap();
    };
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
            state.clone(),
        ));
        reader_ui_state::install(&state, cx);
        reader_ui_state::set_vault_open("new", cx);
        plain(cx);
    });
    cx.run_until_parked();
    let reader = cx.update(|cx| {
        let all = readers(cx);
        assert_eq!(all.len(), 1, "one window for the folder");
        all[0].clone()
    });
    cx.update(|cx| {
        let r = reader.read(cx);
        assert!(r.single_file(), "a plain folder open is not a vault");
        assert_eq!(r.vault_root(), root);
        assert_eq!(r.selected_file(), "", "no file is chosen for the user");
        assert!(
            r.searcher().is_none() && r.index_dir().is_none(),
            "nothing indexed"
        );
        let listed = |path: &str| r.lists(path);
        assert!(
            listed("notes.md") && listed("tasks"),
            "the folder is listed"
        );
        assert!(
            !listed("tasks/deep.md"),
            "shallow, like a single file's folder"
        );
        assert_eq!(r.window_mode_label(), "Open folder as vault");
    });
    assert!(
        !ReadingHistory::known_vault_roots(&state)
            .unwrap()
            .contains(&root),
        "a folder view is not recorded as a vault"
    );
    // «Open folder as vault» converts the same window.
    cx.update(|cx| {
        reader
            .read(cx)
            .reader_window()
            .update(cx, |_, window, cx| {
                reader.update_in(window, cx, |reader| reader.switch_window_mode());
            })
            .unwrap();
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let r = reader.read(cx);
        assert!(!r.single_file(), "converted to a vault");
        assert_eq!(r.vault_root(), root);
        assert!(r.searcher().is_some(), "the vault is indexed");
    });
    assert!(
        ReadingHistory::known_vault_roots(&state)
            .unwrap()
            .contains(&root),
        "the converted folder is a known vault"
    );
    // The converted folder opens as its vault again: the open window is reused.
    cx.update(plain);
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(readers(cx).len(), 1, "the vault window is reused");
        assert!(!reader.read(cx).single_file());
    });
    // A closed known vault also reopens as a vault, not a folder view.
    cx.update(|cx| {
        reader
            .read(cx)
            .reader_window()
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
    });
    cx.run_until_parked();
    // #3123: with no vault window open, a file inside the vault opened on
    // its own (Finder, drop) opens in the quick viewer on the vault folder.
    // That must not demote the folder from the known vaults.
    cx.update(|cx| {
        open_window(
            Opts {
                open_path: Some(root.join("notes.md")),
                session_directory: Some(state.clone()),
                cache_base_override: Some(fixture.path().join("cache")),
                ..Default::default()
            },
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    let open_readers = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            readers(cx)
                .into_iter()
                .filter(|r| cx.windows().contains(&r.read(cx).reader_window()))
                .collect::<Vec<_>>()
        })
    };
    let file = open_readers(cx);
    cx.update(|cx| {
        assert_eq!(file.len(), 1);
        let r = file[0].read(cx);
        assert!(r.single_file(), "the file opens in the quick viewer");
        assert_eq!(r.vault_root(), root);
        assert_eq!(r.selected_file(), "notes.md");
    });
    assert!(
        ReadingHistory::known_vault_roots(&state)
            .unwrap()
            .contains(&root),
        "a file opened inside a vault keeps the vault known"
    );
    cx.update(|cx| {
        file[0]
            .read(cx)
            .reader_window()
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
    });
    cx.run_until_parked();
    cx.update(plain);
    cx.run_until_parked();
    let open = open_readers(cx);
    cx.update(|cx| {
        assert_eq!(open.len(), 1);
        assert!(!open[0].read(cx).single_file(), "history makes it a vault");
    });
}

/// #4302: with only a folder window open, the New Window shortcut opens a
/// second window of the same folder, on the same file, and still no vault.
#[gpui::test]
fn issue4302_new_window_opens_a_second_window_of_a_folder(cx: &mut TestAppContext) {
    for note in ["", "notes.md", "tasks/deep.md", "data.json"] {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let root = fixture.path().join("Cline");
        std::fs::create_dir_all(root.join("tasks")).unwrap();
        std::fs::write(root.join("notes.md"), "# Notes").unwrap();
        std::fs::write(root.join("tasks/deep.md"), "# Deep").unwrap();
        std::fs::write(root.join("data.json"), "{}").unwrap();
        let root = root.canonicalize().unwrap();
        cx.update(|cx| {
            test_init(cx);
            install(cx);
            cx.set_quit_mode(gpui::QuitMode::Explicit);
            cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
                state.clone(),
            ));
            reader_ui_state::install(&state, cx);
            open_window(
                Opts {
                    open_path: Some(root.clone()),
                    session_directory: Some(state.clone()),
                    ..Default::default()
                },
                cx,
            )
            .unwrap();
        });
        cx.run_until_parked();
        let shown = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                readers(cx)
                    .into_iter()
                    .filter(|r| cx.windows().contains(&r.read(cx).reader_window()))
                    .collect::<Vec<_>>()
            })
        };
        let first = shown(cx).remove(0);
        let window = cx.update(|cx| first.read(cx).reader_window());
        cx.update(|cx| {
            window
                .update(cx, |_, window, cx| {
                    window.activate_window();
                    if !note.is_empty() {
                        first.update_in(window, cx, |reader| reader.open_note(note));
                    }
                })
                .unwrap();
        });
        cx.run_until_parked();
        // The real shortcut, dispatched inside the folder window.
        let mut visual = gpui::VisualTestContext::from_window(window, cx);
        visual.simulate_keystrokes("secondary-shift-n");
        cx.run_until_parked();
        let open = shown(cx);
        assert_eq!(open.len(), 2, "a second window for {note:?}");
        cx.update(|cx| {
            for reader in &open {
                let r = reader.read(cx);
                assert!(r.single_file(), "a folder does not become a vault");
                assert_eq!(r.vault_root(), root, "the same folder for {note:?}");
                assert_eq!(r.selected_file(), note, "the same file");
            }
            for window in cx.windows() {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        });
        cx.run_until_parked();
    }
}

/// #4302: a draft is one file that its window owns, so New Window says why it
/// opens no second window of it instead of doing nothing.
#[gpui::test]
fn issue4302_new_window_of_a_draft_says_why_not(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    std::fs::create_dir(&state).unwrap();
    let state = state.canonicalize().unwrap();
    let drafts = state.join(okilum_shell_kit::draft_storage::ACTIVE);
    std::fs::create_dir(&drafts).unwrap();
    std::fs::write(drafts.join("Untitled.md"), "# Draft").unwrap();
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
            state.clone(),
        ));
        reader_ui_state::install(&state, cx);
        open_window(
            Opts {
                open_path: Some(drafts.join("Untitled.md")),
                session_directory: Some(state.clone()),
                single_file: true,
                ..Default::default()
            },
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    let window = cx.update(|cx| cx.windows()[0]);
    let mut visual = gpui::VisualTestContext::from_window(window, cx);
    visual.simulate_keystrokes("secondary-shift-n");
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| readers(cx).len()), 1, "one window owns it");
    let notice = cx.update(|cx| cx.windows().into_iter().find(|other| *other != window));
    let notice = notice.expect("a message is shown");
    assert_eq!(
        gpui::VisualTestContext::from_window(notice, cx)
            .window_title()
            .as_deref(),
        Some("Okilum — Cannot open document")
    );
}

/// #3098 control: the Finder Service «Open in Okilum as Vault» shares the
/// open queue with ordinary folder opens and still opens a vault; the same
/// folder URL without its mark is a folder view.
#[gpui::test]
fn the_vault_service_url_opens_a_vault_and_a_plain_folder_url_does_not(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let make = |name: &str| {
        let root = fixture.path().join(name);
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.md"), "# A").unwrap();
        root.canonicalize().unwrap()
    };
    let (service, plain) = (make("Service"), make("Plain"));
    let url = |root: &Path| String::from(url::Url::from_file_path(root).unwrap());
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
            state.clone(),
        ));
        reader_ui_state::install(&state, cx);
        reader_ui_state::set_vault_open("new", cx);
        dispatch_urls(vec![format!("{VAULT_URL_PREFIX}{}", url(&service))], cx);
    });
    cx.run_until_parked();
    cx.update(|cx| dispatch_urls(vec![url(&plain)], cx));
    cx.run_until_parked();
    cx.update(|cx| {
        let all = readers(cx);
        assert_eq!(all.len(), 2);
        let mode = |root: &Path| {
            all.iter()
                .find(|r| r.read(cx).vault_root() == root)
                .map(|r| r.read(cx).single_file())
                .unwrap()
        };
        assert!(!mode(&service), "the Service opens a vault");
        assert!(mode(&plain), "an ordinary folder open is a folder view");
    });
}

/// #3098: a folder view survives restarts. The update restart captures
/// it as a single-file window whose path is the folder; the session
/// restore as a single-file window without a note.
#[gpui::test]
async fn a_folder_view_resolves_back_to_a_folder_view(cx: &mut TestAppContext) {
    use Opts;
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("Folder");
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    cx.update(|cx| {
        test_init(cx);
        install(cx);
    });
    let restart = cx.update(|cx| {
        resolve(
            Opts {
                vault: root.parent().map(Path::to_path_buf),
                note: Some("Folder".into()),
                single_file: true,
                ..Default::default()
            },
            cx,
        )
    });
    let session = cx.update(|cx| {
        resolve(
            Opts {
                vault: Some(root.clone()),
                single_file: true,
                ..Default::default()
            },
            cx,
        )
    });
    for opts in [restart.await.unwrap(), session.await.unwrap()] {
        assert_eq!(opts.vault.as_deref(), Some(root.as_path()));
        assert_eq!(opts.note, None);
        assert!(opts.single_file);
    }
    // Control: an explicit vault request for the same folder stays a vault.
    let vault = cx.update(|cx| {
        resolve(
            Opts {
                vault: Some(root.clone()),
                ..Default::default()
            },
            cx,
        )
    });
    assert!(!vault.await.unwrap().single_file);
}

/// #3264: `--single-file <path>` parses a single-file open intent and
/// rejects contradictory or missing targets.
#[test]
fn single_file_cli_flag_parses_and_validates() {
    let opts = parse(&["--single-file", "/notes/alpha.md"]).unwrap();
    assert!(opts.single_file);
    assert_eq!(
        opts.open_path.as_deref(),
        Some(Path::new("/notes/alpha.md"))
    );
    assert!(opts.vault.is_none());

    let trailing = parse(&["/notes/alpha.md", "--single-file"]).unwrap();
    assert!(trailing.single_file);
    assert_eq!(
        trailing.open_path.as_deref(),
        Some(Path::new("/notes/alpha.md"))
    );

    // Inherited OKILUM_VAULT is cleared so `--single-file` stays standalone.
    let inherited = parse_args(
        ["--single-file", "/notes/alpha.md"].map(std::ffi::OsString::from),
        Opts {
            vault: Some(PathBuf::from("/notes")),
            ..Default::default()
        },
    )
    .unwrap();
    let Command::Launch(inherited) = inherited else {
        panic!("expected launch");
    };
    assert!(inherited.single_file);
    assert!(inherited.vault.is_none());

    for bad in [
        vec!["--single-file"],
        vec!["--single-file", "/notes/alpha.md", "--vault", "/notes"],
        vec!["--vault", "/notes", "--single-file", "/notes/alpha.md"],
        vec!["--single-file", "/notes/alpha.md", "--note", "alpha.md"],
        vec!["--single-file", "okilum://open?vault=Notes&file=alpha.md"],
    ] {
        assert!(parse(&bad).is_err(), "{bad:?}");
    }
}

/// #3264: opening a `.md` inside an already-open unmarked vault with
/// `single_file: true` opens an isolated single-file window with no index
/// and leaves the open vault window untouched.
#[gpui::test]
fn single_file_inside_open_vault_stays_isolated_without_index(cx: &mut TestAppContext) {
    use Opts;
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let root = fixture.path().join("Vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("Alpha.md"), "# Alpha\n").unwrap();
    std::fs::write(root.join("Beta.md"), "# Beta\n").unwrap();
    let root = root.canonicalize().unwrap();
    let beta = root.join("Beta.md");
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
            state.clone(),
        ));
        reader_ui_state::install(&state, cx);
        reader_ui_state::set_vault_open("new", cx);
        open_window(
            Opts {
                vault: Some(root.clone()),
                note: Some("Alpha.md".into()),
                session_directory: Some(state.clone()),
                cache_base_override: Some(state.join("cache")),
                ..Default::default()
            },
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    let vault_reader = cx.update(|cx| {
        let all = readers(cx);
        assert_eq!(all.len(), 1);
        let reader = all[0].read(cx);
        assert!(!reader.single_file());
        assert_eq!(reader.current_rel(), "Alpha.md");
        all[0].clone()
    });
    cx.update(|cx| {
        open_window(
            Opts {
                open_path: Some(beta.clone()),
                single_file: true,
                session_directory: Some(state.clone()),
                cache_base_override: Some(state.join("cache")),
                ..Default::default()
            },
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let all = readers(cx);
        assert_eq!(
            all.len(),
            2,
            "must open a second window, not hijack the vault"
        );
        let vault_state = vault_reader.read(cx);
        assert!(!vault_state.single_file());
        assert_eq!(
            vault_state.current_rel(),
            "Alpha.md",
            "open vault window must stay on Alpha.md"
        );
        let single = all
            .iter()
            .find(|r| r.entity_id() != vault_reader.entity_id())
            .unwrap()
            .read(cx);
        assert!(single.single_file(), "new window must be single-file mode");
        assert!(single.vault_single_file());
        assert!(
            single.searcher().is_none(),
            "single-file window has no index"
        );
        assert!(
            single.index_dir().is_none(),
            "single-file window has no index_dir"
        );
        assert_eq!(single.current_rel(), "Beta.md");
    });
    // macOS Finder Service route (`SINGLE_FILE_URL_PREFIX`) also opens
    // isolated without hijacking the open vault window.
    let beta_url = String::from(url::Url::from_file_path(&beta).unwrap());
    cx.update(|cx| {
        dispatch_urls(vec![format!("{SINGLE_FILE_URL_PREFIX}{beta_url}")], cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(readers(cx).len(), 3);
        assert_eq!(vault_reader.read(cx).current_rel(), "Alpha.md");
    });
}

/// #3491: checkout rule files opened through `open_outside_file_read_only`
/// require folder consent, open in a strictly read-only single-file view,
/// hide edit/vault-conversion controls, and fail closed on edit, save,
/// file mutations, and vault conversion. Ordinary `okilum://file/` links
/// stay editable.
#[gpui::test]
fn outside_file_read_only_refuses_edit_save_and_vault_conversion(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let repo = fixture.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let original = "# Repo rules\nDo not rewrite.\n";
    let agents = repo.join("AGENTS.md");
    std::fs::write(&agents, original).unwrap();
    let repo = repo.canonicalize().unwrap();
    let agents = repo.join("AGENTS.md");
    std::fs::create_dir(repo.join("docs")).unwrap();
    std::fs::write(repo.join("links.md"), "[rules](AGENTS.md)\n").unwrap();

    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
            state.clone(),
        ));
        reader_ui_state::install(&state, cx);
        reader_open_windows::install(state.clone(), cx);
        // Untrusted folder must prompt for consent first.
        open_outside_file_read_only(&agents, cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(
            readers(cx).is_empty(),
            "untrusted folder must wait for consent"
        );
        assert!(
            link_prompts(cx).contains_key(&repo),
            "consent prompt must be registered for the folder"
        );
        // Trust the folder and open directly.
        reader_ui_state::trust_for_links(&repo, cx);
        open_outside_file_read_only(&agents, cx);
    });
    cx.run_until_parked();

    let (ro_reader, ro_window) = cx.update(|cx| {
        let all = readers(cx);
        assert_eq!(all.len(), 1);
        let reader = all[0].clone();
        let state = reader.read(cx);
        assert!(state.single_file());
        assert!(state.read_only());
        assert_eq!(state.current_rel(), "AGENTS.md");
        (reader, state.reader_window())
    });

    std::fs::create_dir(repo.join(".obsidian")).unwrap();
    std::fs::write(
        repo.join(".obsidian/daily-notes.json"),
        r#"{"folder":"Daily"}"#,
    )
    .unwrap();

    ro_window
        .update(cx, |_, window, cx| {
            ro_reader.update_in(window, cx, |r| {
                r.toggle_source();
                assert!(!r.editing(), "toggle_source must refuse");
                r.open_live_preview();
                assert!(!r.editing(), "open_live_preview must refuse");
                assert!(
                    !r.save_source_explicit(),
                    "explicit save must fail closed in read-only mode"
                );
                assert!(
                    r.save_source_for_close(),
                    "closing an unedited read-only window must succeed cleanly"
                );
                r.switch_window_mode();
                assert!(
                    r.single_file() && r.read_only(),
                    "switch_window_mode must refuse vault conversion"
                );
                r.new_note();
                assert!(!r.creation(), "new_note must refuse");
                r.rename_note();
                assert!(!r.renaming(), "rename_note must refuse");
                r.new_folder();
                assert!(!r.creation(), "new_folder must refuse");
                r.delete_note();
                assert!(!r.trash_pending());
                // #3634 rejects read-only moves before checking recovery storage.
                assert_eq!(
                    r.move_to_folder(&repo, "AGENTS.md", "docs")
                        .unwrap_err()
                        .to_string(),
                    "This vault is read-only.",
                    "tree drops must stop at write admission"
                );
                assert!(!r.note_move_pending());
                r.source_history(false);
                assert!(!r.active_timeline(), "Note history must refuse");
                assert!(
                    r.restore_source_version(original, "# Replacement").is_err(),
                    "text history restore must refuse"
                );
                assert!(
                    r.restore_source_bytes(original.as_bytes(), b"raw replacement")
                        .is_err(),
                    "byte history restore must refuse"
                );
                r.open_daily_note();
                assert!(!r.session_directory(), "write storage must be withheld");
                assert_eq!(r.selected_file(), "AGENTS.md");
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert!(!repo.join("Daily").exists());
    assert!(!repo.join("docs/AGENTS.md").exists());
    assert_eq!(
        std::fs::read_to_string(repo.join("links.md")).unwrap(),
        "[rules](AGENTS.md)\n"
    );
    cx.update(|cx| {
        reader_open_windows::quit(cx);
        assert!(reader_open_windows::load_session_windows(&state).is_empty());
        assert!(reader_update_restart::capture_count(cx) == 0);
    });
    assert_eq!(
        std::fs::read_to_string(&agents).unwrap(),
        original,
        "file on disk must remain untouched"
    );

    // Verify the UI hides the pencil (Edit) button and "Open folder as vault".
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(
            Opts {
                vault: Some(repo.clone()),
                note: Some("AGENTS.md".into()),
                single_file: true,
                read_only: true,
                session_directory: Some(state.clone()),
                cache_base_override: Some(state.join("cache")),
                ..Default::default()
            },
            window,
            cx,
        );
        root_view(&reader, window, cx)
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("reader-edit").is_none(),
        "Edit/pencil button must be hidden in read-only mode"
    );
    assert!(
        visual.debug_bounds("open-folder-as-vault").is_none(),
        "Open folder as vault must be hidden in read-only mode"
    );

    // Ordinary `okilum://file/` deep links remain editable (`read_only: false`).
    let link = okilum_core::deep_link::build_file_copy(
        &agents,
        &okilum_core::deep_link::Position::default(),
    )
    .unwrap();
    cx.update(|cx| open_deep_link(&link, cx));
    cx.run_until_parked();
    cx.update(|cx| {
        let editable = readers(cx)
            .into_iter()
            .find(|r| r.entity_id() != ro_reader.entity_id() && !r.read(cx).read_only());
        assert!(
            editable.is_some(),
            "ordinary okilum://file/ link must stay editable"
        );
    });
}

/// #1357: «Create a new vault…» names a folder in the save dialog,
/// creates it and opens it as a vault.
#[gpui::test]
fn a_new_vault_is_created_and_opened(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("My Notes");
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        dispatch_new_vault(cx);
    });
    cx.run_until_parked();
    assert!(cx.did_prompt_for_new_path(), "the save dialog is shown");
    cx.simulate_new_path_selection(|_| Some(path.clone()));
    cx.run_until_parked();
    assert!(path.is_dir(), "the folder is created");
    cx.update(|cx| {
        let readers = readers(cx);
        assert_eq!(readers.len(), 1, "and opened as a vault");
        let reader = readers[0].read(cx);
        assert_eq!(reader.vault_root(), path.canonicalize().unwrap());
        assert!(!reader.single_file());
    });
}

#[test]
fn a_new_vault_folder_is_new_or_empty() {
    let fixture = tempfile::tempdir().unwrap();
    let fresh = fixture.path().join("Fresh");
    create_vault_folder(&fresh).unwrap();
    assert!(fresh.is_dir());
    // An empty folder that is already there is fine.
    create_vault_folder(&fresh).unwrap();
    // A folder with files in it is an existing vault: refused.
    std::fs::write(fresh.join("Note.md"), "# Note").unwrap();
    let error = create_vault_folder(&fresh).unwrap_err().to_string();
    assert!(error.contains("“Fresh” already exists"), "{error}");
    // A file, or a place that cannot be created, is refused too.
    let file = fixture.path().join("file.md");
    std::fs::write(&file, "x").unwrap();
    assert!(create_vault_folder(&file).is_err());
    assert!(create_vault_folder(&fixture.path().join("missing/Child")).is_err());
}

/// #1375: two windows of one vault on different notes come back each on
/// its own note, not both on the note used last.
#[gpui::test]
fn two_windows_of_one_vault_come_back_on_their_own_notes(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let amber = fixture.path().join("Amber");
    let bravo = fixture.path().join("Bravo");
    std::fs::create_dir_all(amber.join("Folder")).unwrap();
    std::fs::create_dir_all(&bravo).unwrap();
    std::fs::write(amber.join("Alpha.md"), "# Alpha").unwrap();
    std::fs::write(amber.join("Folder/Beta.md"), "# Beta").unwrap();
    std::fs::write(bravo.join("Bravo.md"), "# Bravo").unwrap();
    let amber = amber.canonicalize().unwrap();
    let bravo = bravo.canonicalize().unwrap();
    let base = Opts {
        session_directory: Some(state.clone()),
        index_dir: Some(fixture.path().join("index")),
        ..Default::default()
    };
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
            state.clone(),
        ));
        reader_open_windows::install(state.clone(), cx);
        // As in the app: a vault opened without a note takes the one its
        // UI state names (the muninn run of #1375 failed on this).
        reader_ui_state::install(&fixture.path().join("ui-state"), cx);
        reader_ui_state::set_vault_open("new", cx);
        reader_startup::set_reopen_base(base.clone(), cx);
        cx.set_quit_mode(gpui::QuitMode::Explicit);
    });
    let settle = |cx: &mut TestAppContext| {
        for _ in 0..60 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(100));
            cx.run_until_parked();
        }
    };
    let shown = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let mut shown: Vec<(PathBuf, String)> = readers(cx)
                .into_iter()
                .filter(|r| cx.windows().contains(&r.read(cx).reader_window()))
                .map(|r| {
                    (
                        r.read(cx).vault_root().clone(),
                        r.read(cx).current_rel().clone(),
                    )
                })
                .collect();
            shown.sort();
            shown
        })
    };
    // Amber on Alpha; New Window, which then goes to Beta; then Bravo.
    cx.update(|cx| {
        open_window(
            Opts {
                vault: Some(amber.clone()),
                note: Some("Alpha.md".into()),
                ..base.clone()
            },
            cx,
        )
        .unwrap()
    });
    settle(cx);
    let first = cx.update(|cx| cx.windows()[0]);
    cx.update(|cx| {
        let _ = first.update(cx, |_, window, _| window.activate_window());
        new_window(cx);
    });
    settle(cx);
    let second = cx.update(|cx| {
        readers(cx)
            .into_iter()
            .find(|r| r.read(cx).reader_window() != first)
            .unwrap()
    });
    let second_window = cx.update(|cx| second.read(cx).reader_window());
    cx.update(|cx| {
        let _ = second_window.update(cx, |_, window, cx| {
            second.update_in(window, cx, |reader| reader.open_note("Folder/Beta.md"))
        });
    });
    settle(cx);
    cx.update(|cx| {
        open_window(
            Opts {
                vault: Some(bravo.clone()),
                ..base.clone()
            },
            cx,
        )
        .unwrap()
    });
    settle(cx);
    let expected = vec![
        (amber.clone(), "Alpha.md".to_string()),
        (amber.clone(), "Folder/Beta.md".to_string()),
        (bravo.clone(), "Bravo.md".to_string()),
    ];
    assert_eq!(shown(cx), expected, "Alpha and Beta in Amber, and Bravo");

    cx.update(reader_open_windows::quit);
    let mut recorded = reader_open_windows::load_windows(&state);
    recorded.sort();
    assert_eq!(
        recorded,
        expected
            .iter()
            .map(|(root, note)| (root.clone(), Some(note.clone())))
            .collect::<Vec<_>>(),
        "each window is recorded with its note"
    );
    cx.update(|cx| {
        for window in cx.windows() {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
    });
    cx.run_until_parked();
    cx.update(|cx| {
        reader_startup::reset(cx);
        reader_startup::launch(base.clone(), cx);
    });
    settle(cx);
    assert_eq!(shown(cx), expected, "each window is back on its own note");
    assert_eq!(cx.windows().len(), 3, "no start screen next to them");

    // A recorded note that is gone: that window opens like its vault.
    cx.update(reader_open_windows::quit);
    cx.update(|cx| {
        for window in cx.windows() {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
    });
    cx.run_until_parked();
    std::fs::remove_file(amber.join("Alpha.md")).unwrap();
    cx.update(|cx| {
        reader_startup::reset(cx);
        reader_startup::launch(base.clone(), cx);
    });
    settle(cx);
    let back = shown(cx);
    assert_eq!(back.len(), 3, "all three windows come back");
    assert!(
        back.iter().all(|(_, note)| note != "Alpha.md"),
        "the deleted note is not shown: {back:?}"
    );
    assert!(back.contains(&(amber.clone(), "Folder/Beta.md".to_string())));
}

/// #1335: a second window of a vault that is still loading does not hold
/// back the vaults after it; it opens once the vault is ready.
#[gpui::test]
fn a_loading_vault_does_not_hold_back_the_restore(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let roots: Vec<PathBuf> = ["Amber", "Bravo"]
        .iter()
        .map(|name| {
            let root = fixture.path().join(name);
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join(format!("{name}.md")), "# Note").unwrap();
            root.canonicalize().unwrap()
        })
        .collect();
    let base = Opts {
        session_directory: Some(state.clone()),
        index_dir: Some(fixture.path().join("index")),
        ..Default::default()
    };
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
            state.clone(),
        ));
        cx.set_quit_mode(gpui::QuitMode::Explicit);
    });
    let settle = |cx: &mut TestAppContext| {
        for _ in 0..60 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(100));
            cx.run_until_parked();
        }
    };
    let per_vault = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let mut roots: Vec<PathBuf> = readers(cx)
                .into_iter()
                .filter(|r| cx.windows().contains(&r.read(cx).reader_window()))
                .map(|r| r.read(cx).vault_root().clone())
                .collect();
            roots.sort();
            roots
        })
    };
    cx.update(|cx| dispatch_vault(&roots[0], cx));
    settle(cx);
    let amber = cx.update(|cx| reader_of(&roots[0], cx)).unwrap();
    // Amber cannot share its session yet.
    cx.update(|cx| amber.set_incremental_initializing(true, cx))
        .unwrap();
    let windows = roots.iter().map(|root| (root.clone(), None)).collect();
    let restoring = cx.update(|cx| reader_startup::restore_windows(windows, base.clone(), cx));
    settle(cx);
    settle(cx);
    assert_eq!(
        per_vault(cx),
        vec![roots[0].clone(), roots[1].clone()],
        "Bravo opens while Amber's second window waits"
    );
    cx.update(|cx| amber.set_incremental_initializing(false, cx))
        .unwrap();
    settle(cx);
    assert_eq!(
        per_vault(cx),
        vec![roots[0].clone(), roots[0].clone(), roots[1].clone()],
        "Amber's second window opens once Amber is ready"
    );
    drop(restoring);
}

/// The window that was in front opens first and stays in front: on the
/// M4 a second window of the open vault came up ~6 s into the launch, once
/// the vault could share its session, and took the front from the window
/// shown until then. Here Front.md (recorded last) is that second window.
/// It must open first and keep the keyboard; the others open behind it
/// after its note is painted, and Older.md, which has to share Front's
/// session (#1335), does not hold back the single-file window.
#[gpui::test]
fn restore_opens_the_front_window_first_and_keeps_it_in_front(cx: &mut TestAppContext) {
    use okilum_shell_kit::reader_history::TestSessionDirectory;
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let root = fixture.path().join("Amber");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    for note in ["Older", "Loose", "Front"] {
        std::fs::write(root.join(format!("{note}.md")), format!("# {note}\n")).unwrap();
    }
    let root = root.canonicalize().unwrap();
    std::fs::write(
        state.join("open-windows.json"),
        serde_json::to_vec(&serde_json::json!({"version": 1,
            "roots": [&root, &root, &root],
            "notes": ["Older.md", "Loose.md", "Front.md"],
            "single_file": [false, true, false]}))
        .unwrap(),
    )
    .unwrap();
    let base = Opts {
        session_directory: Some(state.clone()),
        index_dir: Some(fixture.path().join("index")),
        ..Default::default()
    };
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(TestSessionDirectory(state.clone()));
        reader_open_windows::install(state.clone(), cx);
        cx.set_quit_mode(gpui::QuitMode::Explicit);
        reader_startup::launch(base.clone(), cx);
    });
    let shown = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            cx.windows()
                .into_iter()
                .filter_map(|handle| {
                    let reader = readers(cx)
                        .into_iter()
                        .find(|reader| reader.read(cx).reader_window() == handle)?;
                    let reader = reader.read(cx);
                    Some((reader.current_rel().clone(), reader.single_file()))
                })
                .collect::<Vec<_>>()
        })
    };
    // The front window alone, its note painted, before any other opens.
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| cx.windows().len()), 1, "{:?}", shown(cx));
    assert_eq!(shown(cx), vec![("Front.md".to_string(), false)]);
    let front = cx.update(|cx| reader_of(&root, cx)).unwrap();
    let front_window = cx.update(|cx| front.upgrade().unwrap().read(cx).reader_window());
    // On macOS `window_state::reveal` and `reveal_behind` order restored
    // windows through AppKit directly (`makeKeyAndOrderFront:` /
    // `orderWindow:relativeTo:`) without calling `Window::activate_window`.
    // GPUI's `TestPlatform` has no `NSWindow` (`HasWindowHandle` returns
    // `NotSupported`) and only records `active_window()` on
    // `Window::activate_window()`, whereas Linux and Windows call
    // `front.activate_window()` in `reveal_behind`. Mirror the front window's
    // initial `makeKeyAndOrderFront:` here on macOS so the checks below still
    // fail if any later window activates itself and `reader_open_windows::quit`
    // still sees `Front.md` as the front window.
    #[cfg(target_os = "macos")]
    cx.update(|cx| {
        assert_eq!(cx.active_window(), None);
        let _ = front_window.update(cx, |_, window, _| window.activate_window());
    });
    cx.update(|cx| {
        let front = front.upgrade().unwrap();
        let reader = front.read(cx);
        assert!(reader.document_painted(), "Front.md is painted first");
        assert!(reader.shared_session().is_none());
    });
    // Its vault is not ready to share a session yet (on the M4: seconds).
    cx.update(|cx| front.set_incremental_initializing(true, cx))
        .unwrap();
    for _ in 0..30 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        cx.run_until_parked();
    }
    assert_eq!(
        shown(cx),
        vec![
            ("Front.md".to_string(), false),
            ("Loose.md".to_string(), true)
        ],
        "the single-file window opens while Older.md waits for the session"
    );
    assert_eq!(cx.update(|cx| cx.active_window()), Some(front_window));
    cx.update(|cx| front.set_incremental_initializing(false, cx))
        .unwrap();
    for _ in 0..30 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        cx.run_until_parked();
    }
    assert_eq!(
        shown(cx),
        vec![
            ("Front.md".to_string(), false),
            ("Loose.md".to_string(), true),
            ("Older.md".to_string(), false),
        ],
        "every window is back on its note (#1375)"
    );
    assert_eq!(
        cx.update(|cx| cx.active_window()),
        Some(front_window),
        "the late window did not take the front (#1325)"
    );
    cx.update(|cx| {
        let vault_windows: Vec<_> = readers(cx)
            .into_iter()
            .filter(|reader| !reader.read(cx).single_file())
            .collect();
        assert_eq!(vault_windows.len(), 2);
        let sessions: Vec<_> = vault_windows
            .iter()
            .map(|reader| reader.read(cx).shared_session().unwrap())
            .collect();
        assert!(
            SharedSession::ptr_eq(&sessions[0], &sessions[1]),
            "one vault preparation, shared by both windows (#1335)"
        );
    });
    cx.update(reader_open_windows::quit);
    assert_eq!(
        reader_open_windows::load_windows(&state).last(),
        Some(&(root.clone(), Some("Front.md".to_string()))),
        "Front.md is still recorded as the front window"
    );
}

/// #1049: a link to a vault name that two known vaults share opens a
/// chooser listing both (the one without the note cannot be chosen); a
/// newer link replaces it; choosing opens that vault on the note.
#[gpui::test]
fn same_name_vaults_ask_which_one_and_open_the_choice(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().join("home/Notes");
    let work = fixture.path().join("work/Notes");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(home.join("Plan.md"), "# Plan").unwrap();
    let home = home.canonicalize().unwrap();
    let work = work.canonicalize().unwrap();
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        reader_ui_state::install(&fixture.path().join("ui-state"), cx);
        open_deep_link_among(
            "okilum://v/Notes/Plan.md",
            &[home.clone(), work.clone()],
            cx,
        );
    });
    cx.run_until_parked();
    let chooser = cx.update(|cx| {
        assert_eq!(cx.windows().len(), 1, "the chooser, nothing opened yet");
        assert!(registered(cx).is_empty());
        link_chooser(cx).expect("a chooser is shown")
    });
    let choices = cx.update(|cx| link_choices(chooser, cx));
    assert_eq!(choices, vec![(home.clone(), true), (work.clone(), false)]);
    // A newer link replaces the chooser: still one window.
    cx.update(|cx| {
        open_deep_link_among(
            "okilum://v/Notes/Plan.md",
            &[home.clone(), work.clone()],
            cx,
        )
    });
    cx.run_until_parked();
    let chooser = cx.update(|cx| {
        assert_eq!(cx.windows().len(), 1, "one chooser at a time");
        link_chooser(cx).unwrap()
    });
    // Choosing the home vault opens it on the note and trusts it.
    let _ = cx.update(|cx| {
        chooser.update(cx, |_, window, cx| {
            clear_link_chooser(cx);
            open_from_prompt(
                &home,
                Opts {
                    vault: Some(home.clone()),
                    note: Some("Plan.md".into()),
                    index_dir: Some(fixture.path().join("index")),
                    ..Default::default()
                },
                window,
                cx,
            )
        })
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let readers = &registered(cx);
        assert_eq!(readers.len(), 1);
        assert_eq!(readers[0].1, home);
        assert!(reader_ui_state::link_trusted(&home, cx));
    });
}

/// #1269: a link's line lands through the entry path an OS link takes,
/// from a cold start (a trusted vault, no window) and into the window
/// already showing that vault. Roots are canonical, as `known_roots`
/// makes them (verbatim `\\?\` paths on Windows).
#[gpui::test]
fn line_links_land_on_the_line_cold_and_in_a_running_window(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("Notes");
    std::fs::create_dir_all(&root).unwrap();
    // Paragraph i is block i-1 on file line 2i-1 (line 81: paragraph 41, block 40).
    let body: String = (1..=60).map(|i| format!("Paragraph {i}.\n\n")).collect();
    std::fs::write(root.join("target.md"), &body).unwrap();
    std::fs::write(root.join("other.md"), &body).unwrap();
    let root = root.canonicalize().unwrap();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        install(cx);
        reader_ui_state::install(&fixture.path().join("ui-state"), cx);
        reader_ui_state::trust_for_links(&root, cx);
    });
    let settle = |cx: &mut TestAppContext| {
        for _ in 0..5 {
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(300));
        }
        cx.run_until_parked();
    };
    let landed = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let readers = &registered(cx);
            assert_eq!(readers.len(), 1, "one Reader for the vault");
            let reader = readers[0].0.upgrade().unwrap();
            let reader = reader.read(cx);
            (
                reader.current_rel().clone(),
                reader.scroll_top_item(),
                reader.link_notice(),
            )
        })
    };
    let open = |link: &str, cx: &mut TestAppContext| {
        let root = root.clone();
        cx.update(|cx| open_deep_link_among(link, &[root], cx));
    };

    open("okilum://v/Notes/target.md?line=81", cx);
    settle(cx);
    assert_eq!(landed(cx), ("target.md".into(), 40, None), "cold start");

    // Positive control: without a line the running window opens a note at the top.
    open("okilum://v/Notes/other.md", cx);
    settle(cx);
    assert_eq!(landed(cx), ("other.md".into(), 0, None));

    open("okilum://v/Notes/target.md?line=81", cx);
    settle(cx);
    assert_eq!(landed(cx), ("target.md".into(), 40, None), "running window");
}

/// #1271: the link confirmation answers the keyboard like any dialog:
/// Enter is Open (the vault opens and is trusted), Esc is Cancel
/// (nothing opens). Another key leaves it waiting.
#[gpui::test]
fn link_confirmation_answers_enter_and_escape(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("Notes");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("Plan.md"), "# Plan\n").unwrap();
    let root = root.canonicalize().unwrap();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        install(cx);
        reader_ui_state::install(&fixture.path().join("ui-state"), cx);
    });
    let prompt = |cx: &mut TestAppContext| {
        let known = [root.clone()];
        cx.update(|cx| open_deep_link_among("okilum://v/Notes/Plan.md", &known, cx));
        cx.run_until_parked();
        cx.update(|cx| {
            link_prompts(cx)
                .get(&root)
                .map(|(handle, _)| *handle)
                .expect("the link asks first")
        })
    };
    let state = |cx: &mut TestAppContext, window: AnyWindowHandle| {
        cx.update(|cx| {
            (
                cx.windows().contains(&window),
                registered(cx).len(),
                reader_ui_state::link_trusted(&root, cx),
            )
        })
    };

    let window = prompt(cx);
    let mut visual = gpui::VisualTestContext::from_window(window, cx);
    visual.simulate_keystrokes("a");
    cx.run_until_parked();
    assert_eq!(
        state(cx, window),
        (true, 0, false),
        "another key: still asking"
    );
    visual.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(state(cx, window), (false, 0, false), "Esc cancels");

    let window = prompt(cx);
    let mut visual = gpui::VisualTestContext::from_window(window, cx);
    visual.simulate_keystrokes("enter");
    cx.run_until_parked();
    // The prompt closes once the vault's window exists (a 50 ms poll).
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(500));
    cx.run_until_parked();
    assert_eq!(
        state(cx, window),
        (false, 1, true),
        "Enter opens and trusts"
    );
}

/// #1414 native gate (link-identity-native, hosted macOS and Windows):
/// a failed first Copy leaves everything as it was, the next Copy creates
/// the vault's identity once without touching other metadata, the synced
/// identity reopens the vault under another folder name (and a reopened
/// vault copies the same id without rewriting it), a different identity is
/// refused without opening or writing anything, and the legacy
/// folder-name link still opens.
#[gpui::test]
fn issue1414_identity_first_copy_write_failure_reopen_and_mismatch(cx: &mut TestAppContext) {
    use okilum_core::vault_link_identity::{read, FILE};
    use okilum_shell_viewers::reader_files::{copy_link, LinkScope};
    let fixture = tempfile::tempdir().unwrap();
    let make = |path: std::path::PathBuf| {
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("Plan.md"), "# Plan\n\nBody.\n").unwrap();
        path.canonicalize().unwrap()
    };
    // The same synced vault under two folder names, and an unrelated namesake.
    let first = make(fixture.path().join("machine-a").join("Obsidian Vault"));
    let second = make(fixture.path().join("machine-b").join("Brain"));
    // Named like the copying machine's folder, with its own identity.
    let namesake = make(fixture.path().join("machine-c").join("Obsidian Vault"));
    let identity = |root: &Path| root.join(FILE);
    let entries = |root: &Path| {
        let mut names: Vec<_> = std::fs::read_dir(root.join(".okilum"))
            .map(|dir| dir.map(|e| e.unwrap().file_name()).collect())
            .unwrap_or_default();
        names.sort();
        names
    };

    // Forced write failure: a file where the metadata folder belongs.
    std::fs::write(first.join(".okilum"), "not a folder").unwrap();
    let failed = copy_link(&first, "Plan.md", LinkScope::Vault, &Default::default());
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(
        std::fs::read(first.join(".okilum")).unwrap(),
        b"not a folder",
        "the obstruction is left as it was"
    );
    std::fs::remove_file(first.join(".okilum")).unwrap();

    // Other metadata with fields from a newer Okilum is never touched.
    std::fs::create_dir(first.join(".okilum")).unwrap();
    let display = br#"{"name":"Work","future":{"keep":[1,2]}}"#;
    std::fs::write(first.join(".okilum/vault.json"), display).unwrap();
    // A failure inside the folder: a directory where the identity belongs.
    std::fs::create_dir(identity(&first)).unwrap();
    assert!(copy_link(&first, "Plan.md", LinkScope::Vault, &Default::default()).is_err());
    assert!(identity(&first).is_dir(), "nothing replaced it");
    std::fs::remove_dir(identity(&first)).unwrap();
    assert_eq!(read(&first).unwrap(), None, "the failures created nothing");

    // First Copy: one identity file, the display name byte-identical.
    let link = copy_link(&first, "Plan.md", LinkScope::Vault, &Default::default()).unwrap();
    let id = read(&first).unwrap().expect("the first Copy created it");
    assert!(link.contains(&format!("vault_id={id}")), "{link}");
    assert_eq!(
        entries(&first),
        vec![
            std::ffi::OsString::from("link-identity.json"),
            std::ffi::OsString::from("vault.json")
        ],
        "no temporary leftovers"
    );
    assert_eq!(
        std::fs::read(first.join(".okilum/vault.json")).unwrap(),
        display
    );
    // A newer Okilum adds a field; every later Copy keeps the bytes.
    let synced = format!(r#"{{"version":1,"id":"{id}","future":"keep"}}"#);
    std::fs::write(identity(&first), &synced).unwrap();
    assert_eq!(
        copy_link(&first, "Plan.md", LinkScope::Vault, &Default::default()).unwrap(),
        link,
        "the same id again"
    );
    assert_eq!(std::fs::read_to_string(identity(&first)).unwrap(), synced);

    // Sync: the other machine's folder is named differently.
    std::fs::create_dir(second.join(".okilum")).unwrap();
    std::fs::write(identity(&second), &synced).unwrap();
    // A namesake with its own, different identity (the losing first Copy).
    let losing = copy_link(&namesake, "Plan.md", LinkScope::Vault, &Default::default()).unwrap();
    assert!(!losing.contains(&id));
    let namesake_bytes = std::fs::read(identity(&namesake)).unwrap();

    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        install(cx);
        reader_ui_state::install(&fixture.path().join("ui-state"), cx);
        reader_ui_state::trust_for_links(&second, cx);
        reader_ui_state::trust_for_links(&namesake, cx);
    });
    let settle = |cx: &mut TestAppContext| {
        for _ in 0..5 {
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(300));
        }
        cx.run_until_parked();
    };
    let open = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            readers(cx)
                .iter()
                .map(|r| {
                    (
                        r.read(cx).vault_root().clone(),
                        r.read(cx).current_rel().clone(),
                    )
                })
                .collect::<Vec<_>>()
        })
    };
    let error_text = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            cx.windows().iter().find_map(|handle| {
                Some(
                    handle
                        .downcast::<Root>()?
                        .read(cx)
                        .ok()?
                        .view()
                        .clone()
                        .downcast::<OpenError>()
                        .ok()?
                        .read(cx)
                        .0
                        .clone(),
                )
            })
        })
    };

    // Mismatch: only the namesake with another identity is known.
    cx.update(|cx| open_deep_link_among(&link, std::slice::from_ref(&namesake), cx));
    settle(cx);
    assert!(open(cx).is_empty(), "no vault is selected");
    let refusal = error_text(cx).expect("a clear refusal is shown");
    assert!(refusal.contains("different identity"), "{refusal}");
    assert_eq!(std::fs::read(identity(&namesake)).unwrap(), namesake_bytes);

    // Reopen: the synced identity finds the vault under its other name.
    cx.update(|cx| open_deep_link_among(&link, &[namesake.clone(), second.clone()], cx));
    settle(cx);
    assert_eq!(open(cx), vec![(second.clone(), "Plan.md".to_string())]);
    assert_eq!(std::fs::read_to_string(identity(&second)).unwrap(), synced);
    // Copy on the reopened vault: the same id, nothing rewritten.
    let again = copy_link(&second, "Plan.md", LinkScope::Vault, &Default::default()).unwrap();
    assert!(again.contains(&format!("vault_id={id}")), "{again}");
    assert!(again.starts_with("okilum://v/Brain/"), "{again}");
    assert_eq!(std::fs::read_to_string(identity(&second)).unwrap(), synced);
    // The legacy folder-name link still opens, in the same window.
    cx.update(|cx| {
        open_deep_link_among(
            "okilum://v/Brain/Plan.md",
            std::slice::from_ref(&second),
            cx,
        )
    });
    settle(cx);
    assert_eq!(open(cx), vec![(second.clone(), "Plan.md".to_string())]);
    assert_eq!(std::fs::read_to_string(identity(&second)).unwrap(), synced);
    assert_eq!(std::fs::read(identity(&namesake)).unwrap(), namesake_bytes);
    assert_eq!(
        std::fs::read(first.join(".okilum/vault.json")).unwrap(),
        display
    );
}

/// #1439: a folder seen only through a single-file view is not a known
/// vault, so a link to its file can never open the folder as one.
#[gpui::test]
fn single_file_folders_are_not_known_vaults(cx: &mut TestAppContext) {
    use okilum_shell_kit::reader_history::ReadingHistory;
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let vault = fixture.path().join("Journey");
    let outside = fixture.path().join("Outside");
    for (root, note) in [(&vault, "Start.md"), (&outside, "Landing.md")] {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join(note), "# Note\n").unwrap();
    }
    let vault = vault.canonicalize().unwrap();
    let outside = outside.canonicalize().unwrap();
    ReadingHistory::record_document_mode(&state, &vault, "Start.md", false).unwrap();
    ReadingHistory::record_document_mode(&state, &outside, "Landing.md", true).unwrap();
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        let known = known_roots_from(Some(&state), cx);
        assert!(known.contains(&vault), "positive control: {known:?}");
        assert!(!known.contains(&outside), "{known:?}");
        // The copied file link of the quick file opens it on its own.
        let link = okilum_core::deep_link::build_file_copy(
            &outside.join("Landing.md"),
            &Default::default(),
        )
        .unwrap();
        assert!(matches!(
            okilum_core::deep_link::resolve(
                &okilum_core::deep_link::parse(&link).unwrap(),
                &known,
                &|p| p.is_file()
            ),
            okilum_core::deep_link::Resolution::SingleFile { .. }
        ));
    });
}

/// #1414, #1439: in a single-file view, «Copy Okilum link» and «Copy
/// link to heading» copy links that reopen this file on its own and land
/// on the heading; its folder never becomes a vault and nothing is
/// written next to the file. The file link asks once for its folder.
#[gpui::test]
fn single_file_copied_links_reopen_the_file_and_land(cx: &mut TestAppContext) {
    use okilum_core::deep_link::{parse, resolve, Address, Position, Resolution};
    let fixture = tempfile::tempdir().unwrap();
    let journey = fixture.path().join("Journey");
    let outside = fixture.path().join("Outside");
    std::fs::create_dir_all(&journey).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(journey.join("Start.md"), "# Start\n").unwrap();
    let body: String = (1..=60).map(|i| format!("Paragraph {i}.\n\n")).collect();
    std::fs::write(
        outside.join("Landing.md"),
        // Text after the heading too, so landing can put it at the top.
        format!(
            "# Landing\n\n{body}## Distant checkpoint\n\nQA1414_HEADING_LANDING_MARKER\n\n{body}"
        ),
    )
    .unwrap();
    let journey = journey.canonicalize().unwrap();
    let outside = outside.canonicalize().unwrap();
    let file = outside.join("Landing.md");
    let known = [journey.clone()];
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        install(cx);
        reader_ui_state::install(&fixture.path().join("ui-state"), cx);
    });
    let settle = |cx: &mut TestAppContext| {
        for _ in 0..5 {
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(300));
        }
        cx.run_until_parked();
    };
    let views = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            readers(cx)
                .iter()
                .map(|r| {
                    let r = r.read(cx);
                    (
                        r.single_file(),
                        r.vault_root().clone(),
                        r.current_rel().clone(),
                    )
                })
                .collect::<Vec<_>>()
        })
    };
    let quick = (true, outside.clone(), "Landing.md".to_string());

    // The absolute file link asks once for the folder, then opens the file.
    let first = okilum_core::deep_link::build_file_copy(&file, &Position::default()).unwrap();
    cx.update(|cx| open_deep_link_among(&first, &known, cx));
    settle(cx);
    assert!(views(cx).is_empty(), "nothing opens before consent");
    let prompt = cx.update(|cx| {
        let prompts = link_prompts(cx);
        let (handle, opts) = prompts.get(&outside).unwrap();
        assert!(opts.single_file, "the folder is asked about, not a vault");
        *handle
    });
    gpui::VisualTestContext::from_window(prompt, cx).simulate_keystrokes("enter");
    settle(cx);
    assert_eq!(views(cx), vec![quick.clone()]);
    cx.update(|cx| assert!(!cx.windows().contains(&prompt), "the prompt closes"));

    // Copy from the quick view, as the menus do.
    let reader = cx.update(|cx| readers(cx)[0].clone());
    let window = cx.update(|cx| reader.read(cx).reader_window());
    let mut visual = gpui::VisualTestContext::from_window(window, cx);
    let (note, heading) = visual.update(|window, cx| {
        reader.update_in(window, cx, |r| {
            r.copy_document_link();
            let note = r.clipboard_text();
            r.copy_heading_link("Distant checkpoint".into());
            let heading = r.clipboard_text();
            (note, heading)
        })
    });
    for (link, position) in [
        (&note, Position::default()),
        (
            &heading,
            Position {
                heading: Some("Distant checkpoint".into()),
                ..Default::default()
            },
        ),
    ] {
        let parsed = parse(link).unwrap();
        assert!(matches!(parsed.address, Address::File(_)), "{link}");
        assert_eq!(
            resolve(&parsed, &known, &|p| p.is_file()),
            Resolution::SingleFile {
                file: file.clone(),
                position,
            },
            "{link}"
        );
    }

    // Redelivered exactly as copied: the file opens on its own again,
    // without asking twice, and the heading link lands on the heading.
    for (count, link) in [(2, &note), (3, &heading)] {
        cx.update(|cx| open_deep_link_among(link, &known, cx));
        settle(cx);
        let opened = views(cx);
        assert_eq!(opened.len(), count, "{link}");
        assert!(opened.iter().all(|view| *view == quick), "{opened:?}");
    }
    let landed = cx.update(|cx| {
        let reader = readers(cx).last().unwrap().clone();
        let reader = reader.read(cx);
        let block = reader.outline_block("Distant checkpoint");
        (block, reader.scroll_top_item())
    });
    assert!(landed.0.is_some_and(|block| block > 30), "{landed:?}");
    assert_eq!(Some(landed.1), landed.0, "the heading link lands on it");
    assert!(
        cx.update(|cx| !reusable_roots(cx).contains(&outside)),
        "the folder never opens as a vault"
    );
    assert!(
        !outside.join(".okilum").exists(),
        "nothing is written next to the file"
    );
    assert!(!journey.join(".okilum").exists(), "nor in the other vault");
}

/// #1441: an `okilum://logs` link opens the Kibana window of the one
/// vault that saved its source, behind the same first-link consent as
/// notes; a trusted vault opens at once; an unknown vault is refused.
#[gpui::test]
fn kibana_log_links_open_the_linked_vault_kibana_window(cx: &mut TestAppContext) {
    use okilum_core::remote_log::{self, discover::TimeRange, link::RemoteLink, Source};
    // The Kibana session worker wakes the test from an OS thread.
    cx.executor().allow_parking();
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("Work");
    let other = fixture.path().join("elsewhere/Work");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let root = root.canonicalize().unwrap();
    let other = other.canonicalize().unwrap();
    let state = fixture.path().join("ui-state");
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        install(cx);
        reader_ui_state::install(&state, cx);
    });
    let state = cx
        .update(|cx| reader_ui_state::state_directory(cx))
        .unwrap();
    let source = Source::import("Work", "https://logs.example/app/discover#/?_a=(index:events,query:(language:kuery,query:'service:checkout'),columns:!(description),sort:!(!('@timestamp',desc)))&_g=(time:(from:now-15m,to:now),refreshInterval:(pause:!f,value:5000))").unwrap();
    remote_log::save_source(&state, &root, &source).unwrap();
    let range = TimeRange {
        from: "2026-11-13T10:00:00Z".into(),
        to: "2026-11-13T10:15:00Z".into(),
    };
    let id = okilum_core::vault_link_identity::for_copy(&root).unwrap();
    let link = RemoteLink::for_view(id.parse().unwrap(), &source, &range).unwrap();
    let encoded = link.encode().unwrap();
    let known = [other.clone(), root.clone()];
    let kibana = |cx: &mut TestAppContext, vault: &Path| {
        cx.update(|cx| {
            okilum_shell_logs::reader_log::remote::test_window_state(vault, source.id, cx)
        })
    };

    // Control: a vault this computer never opened is refused.
    let before = cx.update(|cx| cx.windows().len());
    cx.update(|cx| open_deep_link_among(&encoded, std::slice::from_ref(&other), cx));
    cx.run_until_parked();
    assert!(kibana(cx, &root).is_none() && kibana(cx, &other).is_none());
    assert_eq!(
        cx.update(|cx| cx.windows().len()),
        before + 1,
        "only the error window opens"
    );

    // First link to an untrusted vault asks, opening nothing yet.
    cx.update(|cx| open_deep_link_among(&encoded, &known, cx));
    cx.run_until_parked();
    let prompt = cx.update(|cx| {
        link_prompts(cx)
            .get(&root)
            .map(|(handle, _)| *handle)
            .expect("the logs link asks first")
    });
    assert!(kibana(cx, &root).is_none(), "nothing opens before consent");
    let mut visual = gpui::VisualTestContext::from_window(prompt, cx);
    visual.simulate_keystrokes("enter");
    cx.run_until_parked();
    let (pending, message) = kibana(cx, &root).expect("Enter opens the vault's Kibana window");
    // The window consumed this link, and the Stop acknowledgement of
    // switching to it did not replace the link notice.
    assert!(
        pending.is_none() && message.contains("Linked query and fixed time range"),
        "the window applied the link: {pending:?} / {message}"
    );
    assert!(
        kibana(cx, &other).is_none(),
        "a same-named vault never wins"
    );
    cx.update(|cx| {
        assert!(!cx.windows().contains(&prompt), "the prompt closed");
        assert!(reader_ui_state::link_trusted(&root, cx));
        assert_eq!(registered(cx).len(), 0, "no Reader window for a logs link");
    });

    // Trusted now: the next link reuses the Kibana window without asking.
    let windows = cx.update(|cx| cx.windows().len());
    cx.update(|cx| open_deep_link_among(&encoded, &known, cx));
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(!link_prompts(cx).contains_key(&root), "no second prompt");
        assert_eq!(
            cx.windows().len(),
            windows,
            "the open Kibana window is reused"
        );
    });
    cx.quit();
}

/// #3599: with Logs off, opening an `okilum://logs` link (saved source or
/// Discover link) shows an inline "Logs is off" offer in the open Reader
/// window without opening Logs silently or failing. "Not now" leaves the
/// current note as it was; "Turn on Logs" saves Logs on and opens the
/// linked source.
#[gpui::test]
fn issue3599_logs_link_with_logs_off_offers_turn_on_logs_inline(cx: &mut TestAppContext) {
    use okilum_core::remote_log::{self, discover::TimeRange, link::RemoteLink, Source};
    use okilum_shell_kit::reader_features::{self, Feature};

    cx.executor().allow_parking();
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("Work");
    std::fs::create_dir_all(&root).unwrap();
    let note_bytes = b"# Harbour schedule\n\nFerries leave at nine.\n";
    std::fs::write(root.join("schedule.md"), note_bytes).unwrap();
    let root = root.canonicalize().unwrap();
    let state = fixture.path().join("ui-state");
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        install(cx);
        reader_ui_state::install(&state, cx);
        reader_features::install(&state, cx);
    });
    assert!(!cx.update(|cx| reader_features::enabled(Feature::Logs, cx)));
    let state_dir = cx
        .update(|cx| reader_ui_state::state_directory(cx))
        .unwrap();
    let discover_url = "https://logs.example/app/discover#/?_a=(index:events,query:(language:kuery,query:'service:checkout'),columns:!(description),sort:!(!('@timestamp',desc)))&_g=(time:(from:now-15m,to:now),refreshInterval:(pause:!f,value:5000))";
    let source = Source::import("Work", discover_url).unwrap();
    remote_log::save_source(&state_dir, &root, &source).unwrap();
    let range = TimeRange {
        from: "2026-11-13T10:00:00Z".into(),
        to: "2026-11-13T10:15:00Z".into(),
    };
    let id = okilum_core::vault_link_identity::for_copy(&root).unwrap();
    let saved_link = RemoteLink::for_view(id.parse().unwrap(), &source, &range)
        .unwrap()
        .encode()
        .unwrap();
    let mut discover_link = url::Url::parse("okilum://logs?v=1").unwrap();
    discover_link
        .query_pairs_mut()
        .append_pair("vault", &id)
        .append_pair("discover", discover_url);
    let discover_link = discover_link.to_string();

    let mut reader_entity = None;
    let handle = cx.add_window(|window, cx| {
        let view = new_loaded_reader(
            Opts {
                defer_loading: true,
                vault: Some(root.clone()),
                session_directory: Some(state.clone()),
                ..Default::default()
            },
            &root,
            "schedule.md",
            window,
            cx,
        );
        reader_entity = Some(view.clone());
        root_view(&view, window, cx)
    });
    cx.run_until_parked();
    let reader = reader_entity.unwrap();
    let known = [root.clone()];

    // 1. Saved-source link with Logs off: inline offer shown, no Kibana window.
    cx.update(|cx| open_deep_link_among(&saved_link, &known, cx));
    cx.run_until_parked();
    {
        let mut visual = gpui::VisualTestContext::from_window(handle.into(), cx);
        visual.run_until_parked();
        assert!(visual.debug_bounds("logs-link-offer").is_some());
        assert!(visual.update(|_, cx| {
            okilum_shell_logs::reader_log::remote::test_window_state(&root, source.id, cx).is_none()
        }));
        assert!(!visual.update(|_, cx| reader_features::enabled(Feature::Logs, cx)));

        // 2. "Not now" hides the offer, leaves Logs off and the current note intact.
        let dismiss = visual.debug_bounds("logs-link-offer-dismiss").unwrap();
        visual.simulate_click(dismiss.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds("logs-link-offer").is_none());
        assert!(!visual.update(|_, cx| reader_features::enabled(Feature::Logs, cx)));
        assert_eq!(
            visual.update(|_, cx| reader.read(cx).current_rel()),
            "schedule.md"
        );
        assert_eq!(std::fs::read(root.join("schedule.md")).unwrap(), note_bytes);
        assert!(visual.update(|_, cx| {
            okilum_shell_logs::reader_log::remote::test_window_state(&root, source.id, cx).is_none()
        }));
    }

    // 3. Discover link also shows the inline offer while Logs is off.
    cx.update(|cx| open_deep_link_among(&discover_link, &known, cx));
    cx.run_until_parked();
    {
        let mut visual = gpui::VisualTestContext::from_window(handle.into(), cx);
        visual.run_until_parked();
        assert!(visual.debug_bounds("logs-link-offer").is_some());
        assert!(!visual.update(|_, cx| reader_features::enabled(Feature::Logs, cx)));
    }

    // 4. Replace with the saved-source link and click "Turn on Logs".
    cx.update(|cx| open_deep_link_among(&saved_link, &known, cx));
    cx.run_until_parked();
    {
        let mut visual = gpui::VisualTestContext::from_window(handle.into(), cx);
        visual.run_until_parked();
        let enable = visual.debug_bounds("logs-link-offer-enable").unwrap();
        visual.simulate_click(enable.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds("logs-link-offer").is_none());
        assert!(visual.update(|_, cx| reader_features::enabled(Feature::Logs, cx)));
        let (pending, message) = visual
            .update(|_, cx| {
                okilum_shell_logs::reader_log::remote::test_window_state(&root, source.id, cx)
            })
            .expect("Turn on Logs opens the linked Kibana window");
        assert!(
            pending.is_none() && message.contains("Linked query and fixed time range"),
            "unexpected Kibana state: {pending:?} / {message}"
        );
        // Persisted to features.json.
        visual.update(|_, cx| {
            reader_features::install(&state, cx);
            assert!(reader_features::enabled(Feature::Logs, cx));
        });
    }
    cx.quit();
}

/// #1110: on a clean first run, opening a vault from the start screen
/// (New Vault's `dispatch_vault`) never leaves the app without a window,
/// and the vault opens. A plain folder pick is a folder view (#3098).
#[gpui::test]
fn first_run_choosing_a_vault_folder_keeps_a_window_until_it_opens(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let root = fixture.path().join("Brain");
    std::fs::create_dir_all(root.join("Inbox")).unwrap();
    std::fs::write(root.join("Inbox/First.md"), "# First").unwrap();
    let root = root.canonicalize().unwrap();
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
            state.clone(),
        ));
        reader_startup::launch(
            Opts {
                session_directory: Some(state.clone()),
                index_dir: Some(fixture.path().join("index")),
                ..Default::default()
            },
            cx,
        );
    });
    cx.run_until_parked();
    assert_eq!(
        cx.windows().len(),
        1,
        "positive control: the start screen is shown"
    );
    let entry = cx.update(|cx| cx.windows()[0]);
    cx.update(|cx| {
        dispatch_vault(&root, cx);
        assert_eq!(
            cx.windows(),
            vec![entry],
            "the start window stays while the vault window is prepared"
        );
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(
            cx.windows().len(),
            1,
            "the vault window replaced the start window"
        );
        assert!(!cx.windows().contains(&entry));
        let readers = &registered(cx);
        assert_eq!(readers.len(), 1);
        assert_eq!(readers[0].1, root, "the chosen vault is open");
    });
}

#[cfg(all(unix, feature = "brain"))]
#[test]
fn managed_startup_requires_explicit_argument() {
    assert!(!parse(&[]).unwrap().managed_workspace);
    assert!(parse(&["--managed-workspace"]).unwrap().managed_workspace);
    assert!(parse(&["--managed-workspace", "notes.md"]).is_err());
    assert!(parse(&["--managed-workspace", "--vault", "/notes"]).is_err());
    assert!(parse(&["--brain-endpoint", "127.0.0.1:44171"])
        .unwrap()
        .brain_endpoint
        .is_some());
}

#[cfg(not(all(unix, feature = "brain")))]
#[test]
fn reader_build_rejects_managed_launch_with_positive_reader_control() {
    assert!(parse(&[]).is_ok());
    assert!(parse(&["--managed-workspace"]).is_err());
    assert!(parse(&["--brain-endpoint", "127.0.0.1:99"]).is_err());
}

#[test]
fn folder_picker_never_promises_read_only() {
    assert_eq!(picker_prompt(true), "Open folder");
    // Positive control: the file picker keeps its own wording.
    assert!(picker_prompt(false).starts_with("Open Markdown"));
    assert!(!picker_prompt(true).to_lowercase().contains("read-only"));
}

#[test]
fn cli_picker_and_url_adapters_share_exact_intent() {
    let root = std::env::temp_dir().join(format!("okilum-327-adapters-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let parent = root.join("Library/Mobile Documents/iCloud~md~obsidian/Documents/Example Vault");
    std::fs::create_dir_all(&parent).unwrap();
    let file = parent.join("space # Ю%.md");
    std::fs::write(&file, "# Test\n").unwrap();
    let opts = parse(&[file.to_str().unwrap()]).unwrap();
    assert_eq!(opts.open_path.as_deref(), Some(file.as_path()));
    assert!(opts.vault.is_none());
    assert!(opts.index_dir.is_none());
    let intent = OpenIntent::validate(opts.open_path.as_deref().unwrap(), None, None).unwrap();
    assert_eq!(intent.note.as_deref(), Some("space # Ю%.md"));
    // The opener expands temporary directory aliases (Windows 8.3, macOS /var).
    assert_eq!(intent.root, parent.canonicalize().unwrap());
    let url = url::Url::from_file_path(&file).unwrap();
    assert_eq!(file_url_path(url.as_str()).unwrap(), file);
    let selected = picker_path(Ok(Some(vec![file.clone()])), false)
        .unwrap()
        .unwrap();
    assert_eq!(
        OpenIntent::validate(&selected, None, None).unwrap().note,
        intent.note
    );
    assert!(picker_path(Ok(None), false).unwrap().is_none());
    assert!(picker_path(Ok(Some(vec![])), false).is_err());
    assert!(picker_path(Ok(Some(vec![file.clone()])), true).is_err());
    assert!(picker_path(Err(anyhow::anyhow!("picker unavailable")), false).is_err());
    assert!(format!(
        "{:#}",
        picker_path(Ok(Some(vec![root.join("missing")])), true).unwrap_err()
    )
    .contains("missing or inaccessible"));
    for input in [
        "https://example.org/test.md",
        "file://remote-host/test.md",
        "file:///tmp/a.md#heading",
    ] {
        assert!(file_url_path(input).is_err(), "{input}");
    }
    for args in [
        vec!["--vault"],
        vec!["--note", "a.md"],
        vec![file.to_str().unwrap(), "--note", "different.md"],
        vec![file.to_str().unwrap(), "--brain-endpoint", "127.0.0.1:99"],
        vec![file.to_str().unwrap(), "--jump"],
        vec![file.to_str().unwrap(), file.to_str().unwrap()],
    ] {
        assert!(parse(&args).is_err(), "{args:?}");
    }
    #[cfg(all(unix, feature = "brain"))]
    {
        let managed = parse_args(
            ["--brain-endpoint", "127.0.0.1:99"].map(std::ffi::OsString::from),
            Opts {
                vault: Some(root.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        let Command::Launch(managed) = managed else {
            panic!("expected launch")
        };
        assert_eq!(managed.brain_endpoint.unwrap().port(), 99);
        assert!(managed.vault.is_none());
    }
    let old = parse(&[
        "--vault",
        parent.to_str().unwrap(),
        "--note",
        file.file_name().unwrap().to_str().unwrap(),
        "--query",
        "Test",
        "--copy-source",
        "--index-dir",
        "/explicit/cache",
    ])
    .unwrap();
    assert_eq!(old.note, intent.note);
    assert!(old.copy_source);
    assert_eq!(old.query.as_deref(), Some("Test"));
    assert_eq!(old.index_dir, Some(PathBuf::from("/explicit/cache")));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "# Test\n");
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn vault_opens_coalesce_while_preparing_and_explicit_windows_share_resources(
    cx: &mut TestAppContext,
) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    let other = fixture.path().join("other");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(root.join("a.md"), "# Alpha\n").unwrap();
    std::fs::write(root.join("b.md"), "# Bravo\n").unwrap();
    std::fs::write(other.join("a.md"), "# Other\n").unwrap();
    let root = root.canonicalize().unwrap();
    cx.update(|cx| {
        test_init(cx);
        install(cx);
        reader_ui_state::install(&fixture.path().join("ui-state"), cx);
        let opts = Opts {
            vault: Some(root.clone()),
            note: Some("a.md".into()),
            index_dir: Some(fixture.path().join("index")),
            ..Default::default()
        };
        // Both requests arrive before the first background preparation.
        open_window(opts.clone(), cx).unwrap();
        open_window(opts, cx).unwrap();
    });
    cx.run_until_parked();
    let first = cx.update(|cx| {
        assert_eq!(cx.windows().len(), 1);
        let first = registered(cx)[0].0.upgrade().unwrap();
        assert!(
            first.read(cx).searcher().is_some(),
            "full-vault positive control"
        );
        first
    });
    #[cfg(unix)]
    {
        let alias = fixture.path().join("alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        cx.update(|cx| dispatch_path(&alias, cx));
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 1, "symlink is the same vault");
    }
    cx.update(|cx| {
        let handle = first.read(cx).reader_window();
        handle
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        first.set_properties_open_and_recent_expanded(cx);
        new_window(cx);
    });
    cx.run_until_parked();
    let second = cx.update(|cx| {
        assert_eq!(cx.windows().len(), 2, "explicit New Window bypasses reuse");
        let second = registered(cx).last().unwrap().0.upgrade().unwrap();
        assert_ne!(first.entity_id(), second.entity_id());
        assert_eq!(second.read(cx).current_rel(), "a.md");
        assert!(
            second.read(cx).properties_open(),
            "snapshot reaches duplicate restore"
        );
        assert!(second.read(cx).recent_expanded());
        assert_eq!(
            second.read(cx).navigation_history(),
            first.read(cx).navigation_history()
        );

        assert!(SharedSession::ptr_eq(
            first.read(cx).shared_session().as_ref().unwrap(),
            second.read(cx).shared_session().as_ref().unwrap()
        ));
        assert!(Searcher::ptr_eq(
            first.read(cx).searcher().as_ref().unwrap(),
            second.read(cx).searcher().as_ref().unwrap()
        ));
        let handle = second.read(cx).reader_window();
        handle
            .update(cx, |_, window, cx| {
                second.update_in(window, cx, |reader| reader.open_note("b.md"))
            })
            .unwrap();
        second
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(first.read(cx).current_rel(), "a.md");
        assert_eq!(second.read(cx).current_rel(), "b.md");
        assert_eq!(
            first.read(cx).navigation_history(),
            vec!["a.md".to_string()]
        );
        assert_eq!(
            second.read(cx).navigation_history(),
            vec!["a.md".to_string(), "b.md".to_string()]
        );
        second.record_ui_state(true, cx);
        first.record_ui_state(false, cx);
        let (saved, _) = reader_ui_state::layout(&root, cx).unwrap();
        assert_eq!(
            saved.note, "b.md",
            "background sibling cannot overwrite active state"
        );
        reader_ui_state::set_reading(20., 960., cx);
        assert_eq!(reader_ui_state::font_size(cx), 20.);
        assert_eq!(reader_ui_state::reading_width(cx), 960.);
    });
    let (release, hold) = async_channel::bounded(1);
    std::fs::write(root.join("b.md"), "# Changed after first window closed\n").unwrap();
    cx.update(|cx| {
        let shared = first.read(cx).shared_session().unwrap();
        shared.hold(hold);
        let handle = first.read(cx).reader_window();
        handle
            .update(cx, |_, window, cx| {
                first.update_in(window, cx, |reader| {
                    reader.apply_vault_changes(okilum_core::Changes {
                        changed: ["b.md".to_string()].into(),
                        ..Default::default()
                    });
                })
            })
            .unwrap();
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let handle = second.read(cx).reader_window();
        handle
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        new_window(cx);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(cx.windows().len(), 3);
        let third = registered(cx).last().unwrap().0.upgrade().unwrap();
        assert_eq!(
            third.read(cx).current_rel(),
            "b.md",
            "attachment during a held worker uses the last published snapshot"
        );
        assert!(third.read(cx).searcher().is_some());
        let handle = third.read(cx).reader_window();
        handle
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
    });
    cx.update(|cx| {
        let handle = first.read(cx).reader_window();
        handle
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
    });
    release.try_send(()).unwrap();
    cx.run_until_parked();
    // Another sibling's poll can own the baseline while this window consumes
    // the completed publication. A refresh must survive that exact ordering.
    let shared = cx.update(|cx| second.read(cx).shared_session().unwrap());
    shared.with_worker_baseline_detached(|| {
        cx.update(|cx| {
            let handle = second.read(cx).reader_window();
            handle
                .update(cx, |_, window, cx| {
                    second.update_in(window, cx, |reader| reader.poll_shared_session());
                })
                .unwrap();
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(
                second
                    .read(cx)
                    .note_source()
                    .contains("Changed after first window closed"),
                "published document refresh cannot depend on worker-owned baseline"
            );
        });
    });
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(300));
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(second
            .read(cx)
            .note_source()
            .contains("Changed after first window closed"));
        dispatch_path(&root, cx);
        open_window(
            Opts {
                vault: Some(other),
                index_dir: Some(fixture.path().join("other-index")),
                ..Default::default()
            },
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    assert_eq!(
        cx.windows().len(),
        2,
        "existing vault focuses survivor; another vault opens independently"
    );
}

#[gpui::test]
fn cold_and_warm_delivery_preserve_existing_reader(cx: &mut TestAppContext) {
    let root = std::env::temp_dir().join(format!("okilum-327-events-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("start.md"), "# Start\n\n[Go](sub/Ю.md#Landing)\n").unwrap();
    std::fs::write(root.join("sub/Ю.md"), "# Target\n\n## Landing\n").unwrap();
    // Reader identity and persisted history use the canonical root, while
    // OS events below still arrive with the original temporary path.
    let canonical_root = root.canonicalize().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [root.join("start.md"), root.join("sub/Ю.md")] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o444)).unwrap();
        }
        for path in [&root, &root.join("sub")] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o555)).unwrap();
        }
    }
    // A folder's first discovered note follows filesystem enumeration order.
    // Seed the initial selection explicitly so the later file event proves
    // navigation to a different note on every filesystem.
    let state = root.with_extension("state");
    okilum_shell_kit::reader_history::ReadingHistory::record_usable_document(
        &state,
        &canonical_root,
        "start.md",
    )
    .unwrap();
    let before_tree = tree(&root);
    let (sender, receiver) = async_channel::unbounded();
    // Delivery before app initialization must not be lost.
    sender
        .try_send(vec![url::Url::from_file_path(&root).unwrap().into()])
        .unwrap();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        install(cx);
        cx.set_global(okilum_shell_kit::reader_history::TestSessionDirectory(
            state.clone(),
        ));
        receive_events(receiver, cx);
    });
    cx.run_until_parked();
    let first = cx.update(|cx| {
        assert_eq!(registered(cx).len(), 1);
        let first = registered(cx)[0].0.upgrade().unwrap();
        let reader = first.read(cx);
        assert_eq!(reader.current_rel(), "start.md");
        assert_eq!(reader.vault_root(), canonical_root);
        first.clone()
    });
    // Finder Service / Linux directory open: delivering the folder again
    // to a warm app reuses the same vault Reader, without a picker.
    sender
        .try_send(vec![url::Url::from_file_path(&root).unwrap().into()])
        .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(registered(cx).len(), 1);
        assert_eq!(registered(cx)[0].0.upgrade().unwrap(), first);
        assert!(!first.read(cx).single_file());
    });
    sender
        .try_send(vec![url::Url::from_file_path(root.join("sub/Ю.md"))
            .unwrap()
            .into()])
        .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(registered(cx).len(), 1);
        assert_eq!(first.read(cx).current_rel(), "sub/Ю.md");
        assert_eq!(first.read(cx).vault_root(), canonical_root);
        assert!(!first.read(cx).single_file());
    });
    // Exercise the actual watcher batch handler with enough entries for a bulk rebuild.
    let window = cx.windows()[0];
    cx.update_window(window, |_, window, cx| {
        first.update_in(window, cx, |reader| {
            assert!(reader.searcher(), "index positive control");
            let index = reader.index_dir();
            assert!(!index.as_ref().unwrap().starts_with(&canonical_root));
            let changes = okilum_core::Changes {
                changed: (0..okilum_core::watch::BULK_THRESHOLD)
                    .map(|i| format!("synthetic-{i}.md"))
                    .collect(),
                ..Default::default()
            };
            assert!(changes.is_bulk());
            reader.apply_vault_changes(changes);
            assert_eq!(reader.index_dir(), index);
            assert!(reader.searcher());
            reader.apply_vault_changes(okilum_core::Changes::default());
        })
    })
    .unwrap();
    let selected = picker_path(Ok(Some(vec![root.clone()])), true)
        .unwrap()
        .unwrap();
    cx.update(|cx| dispatch_path(&selected, cx));
    cx.run_until_parked();
    assert_eq!(
        tree(&root),
        before_tree,
        "file/folder opens and bulk/refresh cannot create canonical entries"
    );
    // The preceding opens must work without write access. The explicit
    // missing-note request below intentionally creates a file (#1835), so
    // restore its parent's write permission for every runner identity.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let before = cx.windows().len();
    sender
        .try_send(vec![url::Url::from_file_path(root.join("missing.md"))
            .unwrap()
            .into()])
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.windows().len(),
        before,
        "creation reuses the existing Reader"
    );
    cx.update(|cx| {
        assert_eq!(registered(cx).len(), 1, "no namesake or second Reader");
        let reused = registered(cx)[0].0.upgrade().unwrap();
        assert_eq!(reused.entity_id(), first.entity_id());
        let reader = first.read(cx);
        assert_eq!(reader.vault_root(), canonical_root);
        assert_eq!(reader.current_rel(), "missing.md");
        assert!(reader.editing(), "the newly created file opens its editor");
    });
    assert_eq!(std::fs::read(root.join("missing.md")).unwrap(), b"");
    let mut after_creation = before_tree.clone();
    assert!(after_creation
        .insert(PathBuf::from("missing.md"), Some(Vec::new()))
        .is_none());
    assert_eq!(
        tree(&root),
        after_creation,
        "only the requested empty file is added"
    );

    // Keep the visible-refusal coverage on the same real OS delivery path.
    // A missing parent is never implicitly created, regardless of uid.
    sender
        .try_send(vec![url::Url::from_file_path(
            root.join("missing-parent/new.md"),
        )
        .unwrap()
        .into()])
        .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), before + 1, "visible refusal window");
    cx.update(|cx| {
        assert_eq!(registered(cx).len(), 1, "refusal must not open a namesake");
        assert_eq!(first.read(cx).current_rel(), "missing.md");
        let error = cx
            .windows()
            .iter()
            .find_map(|handle| {
                handle
                    .downcast::<Root>()?
                    .read(cx)
                    .ok()?
                    .view()
                    .clone()
                    .downcast::<OpenError>()
                    .ok()
            })
            .expect("a real refusal view was shown");
        assert!(
            error.read(cx).0.contains("missing-parent"),
            "the error names the missing folder"
        );
    });
    assert!(!root.join("missing-parent").exists());
    assert_eq!(
        tree(&root),
        after_creation,
        "refusal adds no canonical entries"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("start.md")).unwrap(),
        "# Start\n\n[Go](sub/Ю.md#Landing)\n"
    );
    assert_eq!(
        std::fs::read_dir(&root).unwrap().count(),
        3,
        "no derived files in canonical folder"
    );
    // Release the live Reader's cache and state handles before deleting the
    // fixture. Windows refuses to delete files still held open by the app.
    drop(sender);
    drop(first);
    cx.update(|cx| {
        for handle in cx.windows() {
            handle
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        }
    });
    cx.run_until_parked();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [&root, &root.join("sub")] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    std::fs::remove_dir_all(root).unwrap();
    std::fs::remove_dir_all(state).unwrap();
}
