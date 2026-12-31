use super::*;
use ::core::prelude::v1::test;

#[gpui::test]
fn update_restart_without_documents_has_no_targets(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| assert!(reader_open::update_restart_args(cx).unwrap().is_empty()));
}

#[gpui::test]
fn update_restart_reopens_vault_and_single_file_windows(cx: &mut gpui::TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("A.md"), "# A").unwrap();
    std::fs::write(root.join("Б.md"), "# B").unwrap();
    let path = root.join("standalone file Ю.txt");
    std::fs::write(&path, "standalone").unwrap();
    let base = Opts {
        session_directory: Some(fixture.path().join("state")),
        cache_base_override: Some(fixture.path().join("cache")),
        ..Default::default()
    };
    cx.update(|cx| {
        crate::test_init(cx);
        reader_open::install(cx);
        cx.set_quit_mode(gpui::QuitMode::Explicit);
        cx.set_global(crate::reader_history::TestSessionDirectory(
            base.session_directory.clone().unwrap(),
        ));
        reader_open::open_window(
            Opts {
                vault: Some(root.clone()),
                note: Some("Б.md".into()),
                ..base.clone()
            },
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    cx.update(|cx| {
        // A separate file window inside the same vault must stay separate.
        // Bypass external-delivery routing, exactly as restoration must do.
        reader_open::create_window(
            Opts {
                vault: Some(root.clone()),
                note: Some("standalone file Ю.txt".into()),
                single_file: true,
                ..base.clone()
            },
            None,
            None,
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let source = reader_open::reader_of(&root, cx).unwrap();
        reader_open::duplicate_window(source, Some("A.md".into()), cx).detach();
    });
    cx.run_until_parked();
    let mut expected = vec![
        Window::Vault {
            root: root.clone(),
            note: Some("A.md".into()),
        },
        Window::Vault {
            root: root.clone(),
            note: Some("Б.md".into()),
        },
        Window::Quick {
            root: root.clone(),
            note: Some("standalone file Ю.txt".into()),
        },
    ];
    // Snapshot both the native argv path and Sparkle's one-use handoff.
    let opts = cx.update(|cx| {
        assert_eq!(capture(cx).len(), 3);
        persist(fixture.path(), cx).unwrap();
        let saved = with_pending(Opts {
            session_directory: Some(fixture.path().to_path_buf()),
            vault: Some(fixture.path().join("inherited-target")),
            ..Default::default()
        })
        .restart_windows;
        assert_eq!(saved, capture(cx));
        assert!(
            take(fixture.path()).unwrap().is_empty(),
            "handoff is consumed once"
        );
        persist(fixture.path(), cx).unwrap();
        clear(fixture.path());
        assert!(
            take(fixture.path()).unwrap().is_empty(),
            "a refused install clears its handoff"
        );
        let args = reader_open::update_restart_args(cx).unwrap();
        let reader_open::Command::Launch(opts) = reader_open::parse_args(
            args,
            Opts {
                vault: Some(fixture.path().join("old-launch-target")),
                ..base.clone()
            },
        )
        .unwrap() else {
            panic!("restart must launch the reader")
        };
        let opts = with_pending(*opts);
        assert_eq!(opts.restart_windows, saved);
        for window in cx.windows() {
            window
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        }
        opts
    });
    cx.run_until_parked();
    // A stale ordinary session cannot override explicit update-restart modes.
    // In particular each vault restore starts at index zero of its own list.
    std::fs::create_dir_all(base.session_directory.as_ref().unwrap()).unwrap();
    std::fs::write(
        base.session_directory
            .as_ref()
            .unwrap()
            .join("open-windows.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": 1, "roots": [&root], "notes": ["A.md"], "single_file": [true]
        }))
        .unwrap(),
    )
    .unwrap();
    restore_and_wait(opts, cx);
    cx.update(|cx| {
        let mut actual = capture(cx);
        // Focus ordering is platform-specific in GPUI's test context.
        let order = |window: &Window| match window {
            Window::Vault { root, note } => (false, root.clone(), note.clone()),
            Window::File { path } => (true, path.clone(), None),
            Window::Quick { root, note } => (true, root.clone(), note.clone()),
        };
        actual.sort_by_key(&order);
        expected.sort_by_key(order);
        assert_eq!(
            actual, expected,
            "both current targets reopen in their original window kinds"
        );
    });
}

#[test]
fn update_window_arguments_require_complete_targets_and_reject_other_launches() {
    let parse = |args: &[&str]| {
        reader_open::parse_args(args.iter().map(|arg| OsString::from(*arg)), Opts::default())
    };
    assert!(parse(&["--restore-file-window"]).is_err());
    assert!(parse(&["--restore-vault-window", "/vault"]).is_err());
    assert!(parse(&["--restore-file-window", "/note.md", "--vault", "/vault"]).is_err());
    assert!(parse(&["--restore-file-window", "/note.md", "/other.md"]).is_err());
    assert!(parse(&["--restore-file-window", "/note.md"]).is_ok());
    assert!(parse(&["--restore-quick-window", "/folder"]).is_err());
    let launched = |args: &[&str]| match parse(args).unwrap() {
        reader_open::Command::Launch(o) => (o.restart_windows, o.update_restart_attempt),
        _ => panic!("restart must launch the reader"),
    };
    // #3756: restore operands named like options never hide the attempt id.
    let attempt = okilum_shell_platform::windows_update_restart::ATTEMPT_ARGUMENT;
    let file = "--restore-file-window";
    let (windows, id) = launched(&[file, "--", file, attempt, attempt, "a"]);
    assert_eq!((windows.len(), id.as_deref()), (2, Some("a")));
    assert_eq!(
        launched(&["--restore-quick-window", "/folder", "B/C.md"]).0,
        vec![Window::Quick {
            root: "/folder".into(),
            note: Some("B/C.md".into()),
        }]
    );
    assert_eq!(
        launched(&["--restore-quick-window", "/folder", ""]).0,
        vec![Window::Quick {
            root: "/folder".into(),
            note: None,
        }]
    );
}

/// #3124: a folder view showing a document in a subfolder comes back
/// after an update restart rooted at the folder it was opened with,
/// on that document, and still not a vault.
#[gpui::test]
fn update_restart_keeps_the_folder_of_a_folder_view_on_a_nested_document(
    cx: &mut gpui::TestAppContext,
) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("A");
    std::fs::create_dir_all(root.join("B")).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("top.md"), "# Top").unwrap();
    std::fs::write(root.join("B").join("C.md"), "# C").unwrap();
    let base = Opts {
        session_directory: Some(fixture.path().join("state")),
        cache_base_override: Some(fixture.path().join("cache")),
        ..Default::default()
    };
    cx.update(|cx| {
        crate::test_init(cx);
        reader_open::install(cx);
        cx.set_quit_mode(gpui::QuitMode::Explicit);
        reader_open::create_window(
            Opts {
                vault: Some(root.clone()),
                note: Some("B/C.md".into()),
                single_file: true,
                ..base.clone()
            },
            None,
            None,
            cx,
        )
        .unwrap();
    });
    cx.run_until_parked();
    let expected = vec![Window::Quick {
        root: root.clone(),
        note: Some("B/C.md".into()),
    }];
    let opts = cx.update(|cx| {
        assert_eq!(capture(cx), expected);
        let args = reader_open::update_restart_args(cx).unwrap();
        let reader_open::Command::Launch(opts) =
            reader_open::parse_args(args, base.clone()).unwrap()
        else {
            panic!("restart must launch the reader")
        };
        assert_eq!(opts.restart_windows, expected);
        for window in cx.windows() {
            window
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        }
        opts
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(capture(cx).is_empty(), "every window closed before restart");
        restore(*opts, cx).detach();
    });
    for _ in 0..60 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        cx.run_until_parked();
        if cx.update(|cx| !capture(cx).is_empty()) {
            break;
        }
    }
    cx.update(|cx| {
        assert_eq!(capture(cx), expected, "rooted at A, on B/C.md");
        let windows = cx.windows();
        let reader = reader_open::readers(cx)
            .into_iter()
            .find(|reader| windows.contains(&reader.read(cx).reader_window))
            .unwrap();
        let reader = reader.read(cx);
        assert!(reader.single_file, "still not a vault");
        assert_eq!(reader.vault_root, root);
        assert_eq!(reader.pane.current_rel, "B/C.md");
    });
}

#[gpui::test]
fn update_restart_does_not_recreate_a_missing_single_file(cx: &mut gpui::TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("missing.md");
    cx.update(|cx| {
        crate::test_init(cx);
        reader_open::install(cx);
        restore(
            Opts {
                restart_windows: vec![Window::File { path: path.clone() }],
                session_directory: Some(fixture.path().join("state")),
                cache_base_override: Some(fixture.path().join("cache")),
                ..Default::default()
            },
            cx,
        )
        .detach();
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(
            !path.exists(),
            "session replay cannot create canonical files"
        );
        assert!(capture(cx).is_empty());
        assert_eq!(
            cx.windows().len(),
            1,
            "the failed target is surfaced in an error window"
        );
    });
}

#[gpui::test]
fn update_restart_with_only_missing_vaults_keeps_a_visible_start_window(
    cx: &mut gpui::TestAppContext,
) {
    let fixture = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        crate::test_init(cx);
        reader_open::install(cx);
        restore(
            Opts {
                restart_windows: vec![Window::Vault {
                    root: fixture.path().join("missing-vault"),
                    note: None,
                }],
                session_directory: Some(fixture.path().join("state")),
                cache_base_override: Some(fixture.path().join("cache")),
                ..Default::default()
            },
            cx,
        )
        .detach();
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(capture(cx).is_empty());
        assert_eq!(cx.windows().len(), 1, "normal startup remains available");
    });
}

#[cfg(target_os = "linux")]
mod positioned {
    use super::*;
    use okilum_core::deep_link::Position;
    use std::{path::Path, time::Duration};

    fn setup(cx: &mut gpui::TestAppContext) -> (tempfile::TempDir, Opts) {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("first.md"), "# First\n").unwrap();
        std::fs::write(root.join("other.md"), "# Other\n").unwrap();
        let filler: String = (1..=40).map(|i| format!("Paragraph {i}.\n\n")).collect();
        std::fs::write(
            root.join("target.md"),
            format!(
                "{filler}## Destination\n\nExact line.\n\nExact block. ^destination\n\n{filler}"
            ),
        )
        .unwrap();
        let opts = Opts {
            vault: Some(root.canonicalize().unwrap()),
            note: Some("first.md".into()),
            session_directory: Some(directory.path().join("state")),
            cache_base_override: Some(directory.path().join("cache")),
            ..Default::default()
        };
        cx.update(|cx| {
            crate::test_init(cx);
            reader_open::install(cx);
            cx.set_quit_mode(gpui::QuitMode::Explicit);
            cx.set_global(crate::reader_history::TestSessionDirectory(
                opts.session_directory.clone().unwrap(),
            ));
        });
        (directory, opts)
    }

    fn settle(cx: &mut gpui::TestAppContext) {
        cx.run_until_parked();
        for _ in 0..20 {
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
        }
    }

    fn reader(cx: &App) -> gpui::Entity<crate::Reader> {
        let open = cx.windows();
        let readers: Vec<_> = reader_open::readers(cx)
            .into_iter()
            .filter(|r| open.contains(&r.read(cx).reader_window))
            .collect();
        assert_eq!(readers.len(), 1);
        readers.into_iter().next().unwrap()
    }

    fn in_reader(
        cx: &mut App,
        f: impl FnOnce(&mut crate::Reader, &mut gpui::Window, &mut gpui::Context<crate::Reader>),
    ) {
        let reader = reader(cx);
        reader
            .read(cx)
            .reader_window
            .update(cx, |_, window, cx| {
                reader.update(cx, |reader, cx| f(reader, window, cx));
            })
            .unwrap();
    }

    fn replay(
        args: Vec<OsString>,
        state: &Path,
        expected: usize,
        single: bool,
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            let reader_open::Command::Launch(opts) = reader_open::parse_args(
                args,
                Opts {
                    session_directory: Some(state.into()),
                    cache_base_override: Some(state.join("cache")),
                    ..Default::default()
                },
            )
            .unwrap() else {
                panic!("restart must launch the reader")
            };
            for window in cx.windows() {
                window
                    .update(cx, |_, window, _| window.remove_window())
                    .unwrap();
            }
            restore(*opts, cx).detach();
        });
        settle(cx);
        cx.update(|cx| {
            assert_eq!(cx.windows().len(), 1, "restart opened another window");
            let reader = reader(cx);
            let reader = reader.read(cx);
            assert_eq!(reader.single_file, single);
            assert_eq!(reader.pane.current_rel, "target.md");
            assert_eq!(
                reader
                    .pane
                    .content
                    .read(cx)
                    .list_state()
                    .logical_scroll_top()
                    .item_ix,
                expected,
                "restart must land on the exact block"
            );
        });
    }

    fn prepare_link(position: Position, cx: &mut gpui::TestAppContext) -> Vec<OsString> {
        cx.update(|cx| {
            in_reader(cx, move |reader, window, cx| {
                assert_eq!(reader.pane.current_rel, "first.md");
                reader.open_link("target.md", position, window, cx);
            });
            arguments(cx)
        })
    }

    #[gpui::test]
    fn heading_survives_prepare(cx: &mut gpui::TestAppContext) {
        let (directory, opts) = setup(cx);
        cx.update(|cx| reader_open::open_window(opts, cx).unwrap());
        settle(cx);
        let args = prepare_link(
            Position {
                heading: Some("Destination".into()),
                ..Default::default()
            },
            cx,
        );
        assert_eq!(args[2], "target.md");
        replay(args, &directory.path().join("next"), 40, false, cx);
    }

    #[gpui::test]
    fn block_survives_prepare(cx: &mut gpui::TestAppContext) {
        let (directory, opts) = setup(cx);
        cx.update(|cx| reader_open::open_window(opts, cx).unwrap());
        settle(cx);
        let args = prepare_link(
            Position {
                block: Some("destination".into()),
                ..Default::default()
            },
            cx,
        );
        assert_eq!(args[2], "target.md");
        replay(args, &directory.path().join("next"), 42, false, cx);
    }

    #[gpui::test]
    fn line_survives_single_file_preparation(cx: &mut gpui::TestAppContext) {
        let (directory, opts) = setup(cx);
        cx.update(|cx| {
            reader_open::create_window(
                Opts {
                    note: Some("target.md".into()),
                    single_file: true,
                    ..opts
                },
                None,
                None,
                cx,
            )
            .unwrap();
        });
        settle(cx);
        let args = cx.update(|cx| {
            in_reader(cx, |reader, window, cx| {
                reader.open_link("target.md", line(), window, cx);
            });
            arguments(cx)
        });
        replay(args, &directory.path().join("next"), 41, true, cx);
    }

    fn line() -> Position {
        Position {
            line: Some(83),
            ..Default::default()
        }
    }

    fn hold_first_load(opts: &Opts, cx: &mut gpui::TestAppContext) -> async_channel::Sender<()> {
        let (release, hold) = async_channel::bounded(1);
        cx.update(|cx| {
            reader_open::create_window(
                Opts {
                    validation_hold: Some(hold),
                    ..opts.clone()
                },
                None,
                None,
                cx,
            )
            .unwrap()
        });
        cx.run_until_parked();
        cx.update(|cx| assert!(!reader(cx).read(cx).document_ready()));
        release
    }

    fn deliver_line(opts: &Opts, cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            reader_open::open_window(
                Opts {
                    note: Some("target.md".into()),
                    landing: Some(line()),
                    ..opts.clone()
                },
                cx,
            )
            .unwrap()
        });
    }

    #[gpui::test]
    fn queued_line_supersedes_first_load(cx: &mut gpui::TestAppContext) {
        let (directory, opts) = setup(cx);
        let _release = hold_first_load(&opts, cx);
        deliver_line(&opts, cx);
        cx.run_until_parked();
        let args = cx.update(|cx| {
            assert_eq!(
                reader(cx).read(cx).pane.queued_open_note.as_deref(),
                Some("target.md")
            );
            arguments(cx)
        });
        replay(args, &directory.path().join("next"), 41, false, cx);
    }

    #[gpui::test]
    fn superseded_and_finished_positions_are_not_replayed(cx: &mut gpui::TestAppContext) {
        let (_directory, opts) = setup(cx);
        cx.update(|cx| reader_open::open_window(opts, cx).unwrap());
        settle(cx);
        let position = Position {
            line: Some(83),
            ..Default::default()
        };
        let _ = prepare_link(position.clone(), cx);
        cx.update(|cx| {
            in_reader(cx, |reader, window, cx| {
                reader.open_note("other.md", None, window, cx)
            });
            let args = arguments(cx);
            assert_eq!(args.len(), 3, "superseded position was serialized");
            assert_eq!(args[2], "other.md");
        });
        settle(cx);
        cx.update(|cx| {
            in_reader(cx, |reader, window, cx| {
                reader.open_link("target.md", position, window, cx)
            })
        });
        settle(cx);
        cx.update(|cx| {
            let args = arguments(cx);
            assert_eq!(args.len(), 3, "finished position was serialized");
            assert_eq!(args[2], "target.md");
        });
    }

    #[gpui::test]
    fn cancelled_first_load_drops_queued_target(cx: &mut gpui::TestAppContext) {
        let (_directory, opts) = setup(cx);
        let _release = hold_first_load(&opts, cx);
        deliver_line(&opts, cx);
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(
                reader(cx).read(cx).pane.queued_open_note.as_deref(),
                Some("target.md")
            );
            in_reader(cx, |reader, _, cx| reader.cancel_loading(cx));
            assert_ne!(arguments(cx)[2], "target.md");
        });
    }

    #[gpui::test]
    fn failed_first_load_drops_queued_target(cx: &mut gpui::TestAppContext) {
        let (_directory, opts) = setup(cx);
        let release = hold_first_load(&opts, cx);
        deliver_line(&opts, cx);
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(
                reader(cx).read(cx).pane.queued_open_note.as_deref(),
                Some("target.md")
            )
        });
        drop(release);
        settle(cx);
        cx.update(|cx| {
            assert!(!reader(cx).read(cx).loading.as_ref().unwrap().active);
            assert_ne!(arguments(cx)[2], "target.md");
        });
    }

    #[gpui::test]
    fn inactive_preparation_does_not_replace_active_landing(cx: &mut gpui::TestAppContext) {
        let (directory, opts) = setup(cx);
        cx.update(|cx| reader_open::open_window(opts, cx).unwrap());
        settle(cx);
        cx.update(|cx| in_reader(cx, |reader, window, cx| reader.toggle_split(window, cx)));
        settle(cx);
        let (left, hold) = async_channel::bounded(1);
        let (_right, other_hold) = async_channel::bounded(1);
        cx.update(|cx| {
            in_reader(cx, move |reader, window, cx| {
                reader.pane.preparation_hold = Some(hold);
                reader.open_link(
                    "target.md",
                    Position {
                        heading: Some("Destination".into()),
                        ..Default::default()
                    },
                    window,
                    cx,
                );
                reader.focus_other_pane(window, cx);
                reader.pane.preparation_hold = Some(other_hold);
                reader.open_link("target.md", line(), window, cx);
            });
        });
        drop(left);
        settle(cx);
        let args = cx.update(|cx| arguments(cx));
        replay(args, &directory.path().join("next"), 41, false, cx);
    }

    #[gpui::test]
    fn link_waiting_for_editor_save_keeps_its_position(cx: &mut gpui::TestAppContext) {
        let (directory, opts) = setup(cx);
        let source = opts.vault.as_ref().unwrap().join("first.md");
        cx.update(|cx| reader_open::open_window(opts, cx).unwrap());
        settle(cx);
        let args = cx.update(|cx| {
            in_reader(cx, |reader, window, cx| {
                reader.toggle_source(window, cx);
                reader
                    .pane
                    .editing
                    .as_ref()
                    .unwrap()
                    .set_value("# Typed text\n", window, cx);
                reader.open_link("target.md", line(), window, cx);
                assert!(reader.pane.editing.as_ref().unwrap().leaving());
            });
            prepare(cx).unwrap()
        });
        settle(cx);
        assert_eq!(std::fs::read_to_string(source).unwrap(), "# Typed text\n");
        replay(args, &directory.path().join("next"), 41, false, cx);
    }
}

fn restore_and_wait(opts: Opts, cx: &mut gpui::TestAppContext) {
    let finished = std::rc::Rc::new(std::cell::Cell::new(None));
    cx.update(|cx| {
        let finished = finished.clone();
        let restoring = restore(opts, cx);
        cx.spawn(async move |_| finished.set(Some(restoring.await)))
            .detach();
    });
    // Normal vault restoration waits on loading timers between windows.
    // Drain the whole transaction, not just its first runnable batch.
    for _ in 0..60 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        cx.run_until_parked();
        if finished.get().is_some() {
            break;
        }
    }
    assert_eq!(finished.get(), Some(true), "the restore task completed");
}

fn restart_owner(
    state: &std::path::Path,
    cx: &mut gpui::TestAppContext,
) -> (
    std::rc::Rc<crate::reader_instance::Queue>,
    std::rc::Rc<std::cell::RefCell<Vec<String>>>,
) {
    use crate::reader_instance::{connect_reserved, Instance, Queue};
    let opts = Opts {
        session_directory: Some(state.into()),
        ..Default::default()
    };
    let Instance::Primary(lock, rx) = connect_reserved(&opts, None).unwrap() else {
        panic!("primary expected")
    };
    let queue = Queue::new(lock, rx);
    let seen = std::rc::Rc::<std::cell::RefCell<Vec<String>>>::default();
    let log = seen.clone();
    cx.update(|cx| {
        crate::test_init(cx);
        reader_open::install(cx);
        cx.set_quit_mode(gpui::QuitMode::Explicit);
        cx.set_global(crate::reader_history::TestSessionDirectory(state.into()));
        queue
            .clone()
            .serve(cx, move |r, _| log.borrow_mut().push(r.link.unwrap()));
    });
    (queue, seen)
}

#[gpui::test]
fn sparkle_carries_native_urls_before_and_after_arm(cx: &mut gpui::TestAppContext) {
    use okilum_shell_platform::reader_instance::native_restart;
    if !okilum_shell_platform::own_process::in_child(
        "reader_update_restart::tests::sparkle_carries_native_urls_before_and_after_arm",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let (queue, seen) = restart_owner(state, cx);
    let (tx, rx) = async_channel::unbounded();
    let a = "okilum://v/Notes/A.md";
    let b = "okilum://v/Notes/B.md";
    let c = "okilum://v/Notes/C.md";
    cx.update(|cx| {
        reader_open::receive_events(rx, cx);
        tx.try_send(vec![a.into()]).unwrap();
        native_restart::sparkle(cx, state, || Ok(())).unwrap();
        tx.try_send(vec![b.into()]).unwrap();
    });
    cx.run_until_parked();
    tx.try_send(vec![c.into()]).unwrap();
    native_restart::finish_sparkle();
    queue.restart();
    let bytes = std::fs::read(state.join("update-restart-requests.json"))
        .expect("Sparkle lost the native URL events");
    let saved: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let links: Vec<_> = saved["requests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["link"].as_str().unwrap())
        .collect();
    assert_eq!(links, [a, b, c]);
    assert!(seen.borrow().is_empty());
    assert!(cx.update(|cx| cx.windows().is_empty()));
}

#[gpui::test]
fn sparkle_restore_keeps_the_launch_link(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let root = state.join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("A.md"), "# A").unwrap();
    let link = "okilum://v/vault/B.md";
    okilum_shell_kit::reader_open_windows::persist_restart_windows(
        state,
        &[Window::Vault {
            root,
            note: Some("A.md".into()),
        }],
    )
    .unwrap();
    let (queue, seen) = restart_owner(state, cx);
    let opts = with_pending(Opts {
        link: Some(link.into()),
        session_directory: Some(state.into()),
        cache_base_override: Some(state.join("cache")),
        ..Default::default()
    });
    assert_eq!(opts.restart_windows.len(), 1);
    restore_and_wait(opts, cx);
    assert_eq!(cx.update(|cx| cx.windows().len()), 1);
    assert_eq!(seen.borrow().as_slice(), [link]);
    queue.restart();
}

#[gpui::test]
fn sparkle_preserves_native_link_awaiting_consent(cx: &mut gpui::TestAppContext) {
    use okilum_shell_platform::reader_instance::native_restart;
    if !okilum_shell_platform::own_process::in_child(
        "reader_update_restart::tests::sparkle_preserves_native_link_awaiting_consent",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let file = state.join("document.md");
    std::fs::write(&file, "# Document").unwrap();
    let link = okilum_core::deep_link::build_file_copy(&file, &Default::default()).unwrap();
    let (queue, seen) = restart_owner(state, cx);
    let (tx, rx) = async_channel::unbounded();
    cx.update(|cx| reader_open::receive_events(rx, cx));
    tx.try_send(vec![link.clone()]).unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| cx.windows().len()), 1, "consent window");
    cx.update(|cx| native_restart::sparkle(cx, state, || Ok(())).unwrap());
    let saved: serde_json::Value = serde_json::from_slice(
        &std::fs::read(state.join("update-restart-requests.json")).expect("missing prompt link"),
    )
    .unwrap();
    assert_eq!(saved["requests"][0]["link"], link);
    tx.try_send(vec!["okilum://v/vault/B.md".into()]).unwrap();
    cx.run_until_parked();
    native_restart::sparkle_report(16, "", false);
    cx.run_until_parked();
    assert_eq!(seen.borrow().as_slice(), ["okilum://v/vault/B.md"]);
    assert!(!state.join("update-restart-requests.json").exists());
    queue.restart();
}

#[gpui::test]
fn velopack_hooks_skip_reader_and_tagged_start_opens_saved_link_with_consent(
    cx: &mut gpui::TestAppContext,
) {
    use crate::reader_instance::{self, Instance, Queue, Request};
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    std::fs::create_dir(&state).unwrap();
    let base = Opts {
        session_directory: Some(state.clone()),
        ..Default::default()
    };
    for hook in [
        "--veloapp-install",
        "--veloapp-updated",
        "--veloapp-obsolete",
        "--veloapp-uninstall",
    ] {
        assert!(reader_instance::reserve_windows_launch(
            [OsString::from(hook), "51186".into()],
            base.clone()
        )
        .is_none());
    }
    assert!(!state.join("reader-instance.lock").exists());
    let file = fixture.path().join("Outside.md");
    std::fs::write(&file, "# Outside").unwrap();
    let link = okilum_core::deep_link::build_file_copy(&file, &Default::default()).unwrap();
    let batch = serde_json::json!({"no_history": false, "requests": [
        Request { link: Some(link), ..Default::default() }
    ]});
    let pending = state.join("update-restart-requests.json");
    std::fs::write(&pending, batch.to_string()).unwrap();
    let args = [OsString::from("--update-restart-attempt"), "example".into()];
    let reservation = reader_instance::reserve_windows_launch(args.clone(), base.clone()).unwrap();
    let reader_open::Command::Launch(opts) = reader_open::parse_args(args, base).unwrap() else {
        panic!("launch")
    };
    assert_eq!(opts.update_restart_attempt.as_deref(), Some("example"));
    let Instance::Primary(owner, requests) =
        reader_instance::connect_reserved(&opts, Some(reservation)).unwrap()
    else {
        panic!("tagged relaunch must be primary");
    };
    assert!(owner.saved_target);
    assert!(!pending.exists());
    let queue = Queue::new(owner, requests);
    cx.update(|cx| {
        crate::test_init(cx);
        reader_open::install(cx);
        cx.set_global(crate::reader_history::TestSessionDirectory(state));
        queue.clone().serve(cx, reader_instance::open);
    });
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(
            reader_open::readers(cx).is_empty(),
            "no Reader before consent"
        );
        let windows = cx.windows();
        assert_eq!(windows.len(), 1);
        assert!(
            okilum_shell_platform::reader_instance::take_window_flight(windows[0], cx).is_some(),
            "consent prompt owns the request"
        );
    });
    queue.restart();
}

#[test]
fn windows_reservation_error_continues_launch_outside_update() {
    use crate::reader_instance::reserve_windows_launch;
    if !okilum_shell_platform::own_process::in_child(
        "reader_update_restart::tests::windows_reservation_error_continues_launch_outside_update",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let base = Opts {
        session_directory: Some(dir.path().into()),
        ..Default::default()
    };
    assert!(reserve_windows_launch([], base.clone()).is_some());
    let lock = dir.path().join("reader-instance.lock");
    std::fs::remove_file(&lock).unwrap();
    std::fs::create_dir(lock).unwrap();
    assert!(reserve_windows_launch([], base).is_none());
}
