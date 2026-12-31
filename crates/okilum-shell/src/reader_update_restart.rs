//! Exact update relaunch targets, independent of the ordinary saved session.
use crate::{reader_open, reader_open_windows as list, reader_startup, Opts};
#[cfg(any(test, feature = "reader-test-support"))]
use gpui::Global;
use gpui::{App, Task};
use okilum_shell_kit::reader_open_windows::{as_saved, Recorded, RestartWindow};

#[cfg(any(test, feature = "reader-test-support"))]
#[derive(Default)]
pub(crate) struct RestoreHold(pub(crate) Option<async_channel::Receiver<()>>);
#[cfg(any(test, feature = "reader-test-support"))]
impl Global for RestoreHold {}
#[cfg(any(windows, target_os = "linux", test))]
use std::ffi::OsString;

pub(crate) type Window = RestartWindow;

/// The open windows. One that still loads shows no note yet: the saved window
/// it opens stands for it, with its note (#4384).
pub(crate) fn capture(cx: &App) -> Vec<Window> {
    let mut windows = list::open_windows(cx);
    // About/Settings may own focus when Restart is clicked. Keep the last
    // focused document in front, as ordinary session restoration does.
    let front = reader_open::opening_source(cx)
        .and_then(|reader| reader.upgrade())
        .map(|reader| reader.read(cx).reader_window);
    windows.sort_by_key(|(window, _)| Some(*window) == front);
    let readers = reader_open::readers(cx);
    windows
        .into_iter()
        .map(|(window, shown)| {
            let live = readers
                .iter()
                .find(|r| r.read(cx).reader_window == window)
                .and_then(|r| {
                    let r = r.read(cx);
                    let nav = &r.pane.navigation;
                    let prep = nav
                        .preparing_note
                        .as_ref()
                        .and_then(|(g, n, f)| f.is_live().then_some((*g, n.as_str())));
                    let load = r
                        .loading
                        .as_ref()
                        .filter(|l| l.active && !l.published)
                        .map(|l| {
                            (
                                l.opts.vault.as_deref(),
                                l.opts.note.as_deref(),
                                l.opts.single_file,
                            )
                        });
                    crate::reader_instance::pending_window_target(
                        &r.vault_root,
                        r.single_file,
                        r.pane.queued_open_note.as_deref(),
                        prep,
                        nav.preparation_generation,
                        load,
                    )
                });
            live.or_else(|| list::standing(window, cx))
                .unwrap_or(shown)
                .into()
        })
        .collect()
}

#[cfg(any(windows, target_os = "linux", test))]
pub(crate) fn arguments(cx: &App) -> Vec<OsString> {
    capture(cx)
        .into_iter()
        .flat_map(Window::into_args)
        .collect()
}

/// Shared final save boundary for Windows, AppImage and Sparkle.
pub(crate) fn protect_editors(cx: &mut App) -> anyhow::Result<()> {
    okilum_shell_kit::restart_refusal::edits(crate::reader_editor::protect_all_for_quit(cx))
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn prepare(cx: &mut App) -> anyhow::Result<Vec<OsString>> {
    let open = cx.windows();
    let asking = reader_open::readers(cx).into_iter().any(|reader| {
        let reader = reader.read(cx);
        reader.deleted_note_asking && open.contains(&reader.reader_window)
    });
    okilum_shell_kit::restart_refusal::deleted_note_prompt(asking)?;
    let args = reader_open::update_restart_args(cx)?;
    protect_editors(cx)?;
    crate::reader_ui_state::prepare_for_restart(cx)?;
    Ok(args)
}

/// The windows that links opened while a restore runs, each with what it was opened
/// for. One of them stands for one saved window of the same target (#4548).
#[derive(Default)]
struct LinkOpened(Vec<(gpui::AnyWindowHandle, Recorded)>);
impl gpui::Global for LinkOpened {}

/// A link opens `window`; it may still load.
pub(crate) fn link_opened(window: gpui::AnyWindowHandle, opts: &Opts, cx: &mut App) {
    if let Some(root) = opts.vault.clone().filter(|_| cx.has_global::<LinkOpened>()) {
        let target = same_target(&((root, opts.note.clone()), opts.single_file));
        cx.global_mut::<LinkOpened>().0.push((window, target));
    }
}

/// A link has opened a window for this saved one. Until that window is up the entry
/// stays saved, so a load that fails does not lose it.
fn link_stands_for(saved: &Recorded, cx: &mut App) -> bool {
    let (open, target) = (cx.windows(), same_target(saved));
    let mut links = cx.try_global::<LinkOpened>().into_iter().flat_map(|l| &l.0);
    let Some(index) = links.position(|(w, t)| *t == target && open.contains(w)) else {
        return false;
    };
    let (window, _) = cx.global_mut::<LinkOpened>().0.remove(index);
    // A vault window has a Reader before its folder is up.
    let up = |r: gpui::Entity<crate::Reader>| {
        let reader = r.read(cx);
        reader.reader_window == window && reader.is_up()
    };
    if reader_open::readers(cx).into_iter().any(up) {
        list::replace(saved, None, cx);
    } else {
        list::stands_for(window, saved.clone(), cx);
    }
    true
}

/// A vault window is the same target whatever note it shows; single files of one
/// folder are different targets.
fn same_target(window: &Recorded) -> Recorded {
    let ((root, note), single_file) = as_saved(window);
    ((root, note.filter(|_| single_file)), single_file)
}

pub(crate) fn restore(mut base: Opts, cx: &mut App) -> Task<bool> {
    let windows = std::mem::take(&mut base.restart_windows);
    // Inherited launch defaults must not redirect any of these targets.
    base.vault = None;
    base.open_path = None;
    base.note = None;
    base.single_file = false;
    base.reusable_roots.clear();
    base.restore_workspace = true;
    let windows: Vec<_> = windows.into_iter().map(Window::recorded).collect();
    list::restarting(windows.clone(), cx);
    let attempt = okilum_shell_platform::first_window::attempt();
    let hold = crate::reader_instance::hold_serve(cx);
    cx.default_global::<LinkOpened>();
    cx.spawn(async move |cx| {
        let (_attempt, _hold) = (attempt, hold);
        let mut opened = false;
        let state = base.session_directory.clone();
        let documents = cx.background_executor().spawn(async move {
            let state = state.or_else(|| crate::reader_history::state_directory().ok());
            let scratch = (state.as_deref()).map(okilum_shell_kit::draft_storage::Storage::new);
            (windows.into_iter())
                .partition(|((root, _), _)| scratch.as_ref().is_some_and(|s| s.contains(root)))
        });
        let (drafts, windows): (Vec<Recorded>, Vec<Recorded>) = documents.await;
        // Drafts are not reopened, so nothing would take them off the list.
        cx.update(|cx| (drafts.iter()).for_each(|draft| list::replace(&as_saved(draft), None, cx)));
        #[cfg(any(test, feature = "reader-test-support"))]
        if let Some(gate) = cx.update(|cx| cx.default_global::<RestoreHold>().0.take()) {
            let _ = gate.recv().await;
        }
        for window in windows {
            let saved = as_saved(&window);
            let ((root, note), single_file) = window;
            if !single_file {
                if cx.update(|cx| link_stands_for(&saved, cx)) {
                    opened = true;
                    continue;
                }
                opened |= cx
                    .update(|cx| {
                        reader_startup::restore_windows(vec![(root, note)], base.clone(), cx)
                    })
                    .await;
                continue;
            }
            let quick = Opts {
                vault: Some(root),
                note,
                single_file,
                saved: Some(saved.clone()),
                ..base.clone()
            };
            let resolving = cx.update(|cx| reader_open::resolve(quick.clone(), cx));
            match resolving.await {
                Ok(opts) => {
                    if cx.update(|cx| link_stands_for(&saved, cx)) {
                        opened = true;
                        continue;
                    }
                    // Do not route this file into an already restored vault,
                    // even when its directory is inside that vault.
                    opened |= cx.update(|cx| {
                        reader_open::create_window(opts, None, None, cx)
                            .map_err(|error| reader_open::show_error(error, cx))
                            .is_ok()
                    });
                }
                // Await the error window, so the start-screen check below sees it.
                Err(error) => {
                    cx.update(|cx| reader_open::show_error_window(error, cx))
                        .await;
                    reader_startup::unopened::check(quick, cx).await;
                }
            }
        }
        cx.update(|cx| {
            if cx.has_global::<LinkOpened>() {
                cx.remove_global::<LinkOpened>();
            }
        });
        // If every saved vault disappeared, use the normal start screen /
        // missing-folder notice instead of leaving an invisible application.
        let unopened = cx.update(|cx| {
            if cx.windows().is_empty() {
                reader_startup::launch(base.clone(), cx);
                return false;
            }
            reader_startup::unopened::nothing_else(cx)
        });
        if unopened {
            reader_startup::fall_back(base, cx).await;
        }
        opened
    })
}

#[cfg(any(target_os = "macos", test))]
pub(crate) use okilum_shell_kit::reader_open_windows::{
    clear_restart_windows as clear, take_restart_windows as take,
};

#[cfg(any(target_os = "macos", test))]
pub(crate) fn persist(directory: &std::path::Path, cx: &App) -> anyhow::Result<()> {
    okilum_shell_kit::reader_open_windows::persist_restart_windows(directory, &capture(cx))
}

/// Cold launch only: a Dock reopen in the old process must not consume an
/// updater handoff while Sparkle is still waiting for termination.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn with_pending(mut opts: Opts) -> Opts {
    let windows = opts
        .session_directory
        .clone()
        .map(Ok)
        .unwrap_or_else(crate::reader_history::state_directory)
        .and_then(|directory| take(&directory));
    match windows {
        Ok(windows) if !windows.is_empty() => opts.restart_windows = windows,
        Ok(_) => {}
        Err(error) => diagnostic_error!("Cannot restore update windows: {error:#}"),
    }
    opts
}

#[cfg(test)]
mod tests {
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
}
