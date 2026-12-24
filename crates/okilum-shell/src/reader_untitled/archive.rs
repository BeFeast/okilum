//! Recoverable lifecycle UI and background scheduler for closed scratch drafts.
use super::{discard::Target, *};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use okilum_shell_kit::draft_storage::ACTIVE as DIRECTORY;
#[cfg(test)]
use okilum_shell_kit::draft_storage::ARCHIVE;
pub(crate) use okilum_shell_platform::reader_untitled::archive::list_archived;
use okilum_shell_platform::reader_untitled::archive::{archive_one, eligible, files, restore, DAY};
use std::collections::HashSet;

pub(crate) fn menu(button: Button, session: PathBuf, drafts: &[Listed]) -> impl IntoElement {
    let drafts = drafts.to_vec();
    button
        .label(format!("Archived drafts ({})", drafts.len()))
        .dropdown_caret(true)
        .dropdown_menu(move |mut menu, _, _| {
            menu = menu.scrollable(true);
            for draft in &drafts {
                let session = session.clone();
                let file = draft.file.clone();
                menu = menu.item(
                    PopupMenuItem::new(format!("Restore {}", draft.label)).on_click(
                        move |_, window, cx| {
                            restore_from_menu(session.clone(), file.clone(), window, cx)
                        },
                    ),
                );
            }
            menu
        })
}

fn restore_from_menu(session: PathBuf, file: PathBuf, window: &mut Window, cx: &mut App) {
    let handle = window.window_handle();
    let task = cx
        .background_executor()
        .spawn(async move { restore(&session, &file) });
    cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| {
            if result.is_ok() {
                refresh(cx);
            }
            let _ = handle.update(cx, |_, window, cx| match result {
                Ok(()) => reader_toast::transient("Draft restored", window, cx),
                Err(error) => {
                    reader_toast::error(format!("Cannot restore draft: {error:#}"), window, cx)
                }
            });
        });
    })
    .detach();
}

#[derive(Default)]
struct ArchiveChanged;
impl Global for ArchiveChanged {}

pub(crate) fn changed(cx: &App) -> bool {
    cx.has_global::<ArchiveChanged>()
}

fn live_readers(cx: &App) -> Vec<Entity<Reader>> {
    // A single-file window has a Reader before its load registers it.
    // The registry also covers Readers embedded in other views.
    let mut seen = HashSet::new();
    let window_readers = cx.windows().into_iter().filter_map(|window| {
        let root = window.downcast::<Root>()?;
        root.read(cx).ok()?.view().clone().downcast::<Reader>().ok()
    });
    reader_open::readers(cx)
        .into_iter()
        .chain(window_readers)
        .filter(|reader| seen.insert(reader.entity_id()))
        .collect()
}

fn refresh(cx: &mut App) {
    cx.set_global(ArchiveChanged);
    for reader in live_readers(cx) {
        reader.update(cx, |reader, cx| {
            reader.refresh_recent_drafts(None, cx);
            reader.refresh_open_drafts(None, cx);
        });
    }
    if let Some(entry) = reader_startup::entry_entity(cx) {
        entry.update(cx, |entry, cx| entry.refresh_drafts(None, cx));
    }
}

fn open_paths(cx: &App) -> HashSet<PathBuf> {
    let windows = cx.windows();
    let mut paths = HashSet::new();
    for reader in live_readers(cx) {
        let reader = reader.read(cx);
        if !windows.contains(&reader.reader_window) {
            continue;
        }
        paths.insert(reader.vault_root.clone());
        paths.insert(reader.vault_root.join(&reader.pane.current_rel));
        if let Some(split) = &reader.split {
            paths.insert(reader.vault_root.join(&split.other.current_rel));
        }
        if let Some(loading) = &reader.loading {
            paths.extend(loading.opts.open_path.clone());
            if let Some(root) = &loading.opts.vault {
                paths.insert(root.clone());
                if let Some(note) = &loading.opts.note {
                    paths.insert(root.join(note));
                }
            }
        }
    }
    paths
}

fn archive_candidates(
    session: &Path,
    candidates: &[PathBuf],
    startup: &[PathBuf],
    now: u64,
    days: u32,
    cx: &mut App,
) {
    let mut open = open_paths(cx);
    open.extend(startup.iter().cloned());
    open.extend(reader_open::opening_draft_paths(cx));
    let open: HashSet<_> = open
        .into_iter()
        .map(|path| path.canonicalize().unwrap_or(path))
        .collect();
    let mut moved = false;
    for file in candidates {
        let folder = file.parent().expect("draft folder");
        if open.iter().any(|path| path.starts_with(folder)) || discard::pending(file, cx) {
            continue;
        }
        match archive_one(session, file, now, days) {
            Ok(archived) => moved |= archived,
            Err(error) => diagnostic_error!("Cannot archive draft: {error:#}"),
        }
    }
    if moved {
        refresh(cx);
    }
}

/// The recorded windows' folders and notes, whose drafts stay.
fn recorded_paths(session: &Path) -> Result<Vec<PathBuf>, reader_open_windows::Unknown> {
    let windows = reader_open_windows::read_recorded_windows(session)?;
    Ok(windows
        .into_iter()
        .flat_map(|((root, note), _)| [note.map(|note| root.join(note)), Some(root)])
        .flatten()
        .collect())
}

pub(crate) fn install(opts: &Opts, cx: &mut App) {
    let Ok(session) = opts
        .session_directory
        .clone()
        .map(Ok)
        .unwrap_or_else(reader_history::state_directory)
    else {
        return;
    };
    let mut startup = Vec::new();
    startup.extend(opts.open_path.clone());
    if let Some(root) = &opts.vault {
        startup.push(root.clone());
        if let Some(note) = &opts.note {
            startup.push(root.join(note));
        }
    }
    for window in &opts.restart_windows {
        use reader_update_restart::Window;
        match window {
            Window::Vault { root, note } | Window::Quick { root, note } => {
                startup.push(root.clone());
                if let Some(note) = note {
                    startup.push(root.join(note));
                }
            }
            Window::File { path } => startup.push(path.clone()),
        }
    }
    if let Some(link) = opts
        .link
        .as_deref()
        .and_then(|link| okilum_core::deep_link::parse(link).ok())
    {
        if let okilum_core::deep_link::Address::File(path) = link.address {
            startup.push(path.into());
        }
    }
    let mut unread = false;
    // Capture the saved window set before the first restored window can
    // publish a smaller set while the other windows are still opening.
    if opts.open_path.is_none()
        && opts.vault.is_none()
        && opts.link.is_none()
        && opts.restart_windows.is_empty()
        && opts.brain_endpoint.is_none()
        && !opts.managed_workspace
    {
        match recorded_paths(&session) {
            Ok(paths) => startup.extend(paths),
            Err(unknown) => {
                reader_open_windows::hold(&unknown, cx);
                // Invalid contents will never say which drafts were open.
                unread = matches!(unknown, reader_open_windows::Unknown::Unreadable(_));
            }
        }
    }
    cx.spawn(async move |cx| {
        let executor = cx.background_executor().clone();
        let mut startup = startup;
        loop {
            let days = cx.update(|cx| reader_ui_state::draft_archive_days(cx));
            if let Some(days) = days {
                let session = session.clone();
                let now = reader_sidebar::now();
                let scan = executor.spawn(async move {
                    let session = session.canonicalize().ok()?;
                    // Which drafts were open is not known yet: archive none
                    // (#4240). The list still holds them when it is readable.
                    let recorded = match unread {
                        true => recorded_paths(&session).ok()?,
                        false => Vec::new(),
                    };
                    let candidates = files(&drafts_directory(&session))
                        .filter(|file| {
                            Target::verify_in(&session, file, DIRECTORY)
                                .is_ok_and(|target| eligible(&target, now, days).unwrap_or(false))
                        })
                        .collect::<Vec<_>>();
                    Some((session, candidates, recorded))
                });
                if let Some((session, candidates, recorded)) = scan.await {
                    startup.extend(recorded);
                    unread = false;
                    cx.update(|cx| {
                        if reader_ui_state::draft_archive_days(cx) != Some(days) {
                            return;
                        }
                        archive_candidates(&session, &candidates, &startup, now, days, cx);
                    });
                }
            }
            startup.clear();
            executor.timer(Duration::from_secs(DAY)).await;
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use std::fs;
    use std::time::{Duration, SystemTime};

    fn age(file: &Path, days: u64) {
        fs::OpenOptions::new()
            .write(true)
            .open(file)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(days * DAY))
            .unwrap();
    }

    fn archived(session: &Path, draft: &Path) -> PathBuf {
        session
            .join(ARCHIVE)
            .join(draft.strip_prefix(drafts_directory(session)).unwrap())
    }

    /// #4240: the list of open windows cannot be read at the start, so no one
    /// knows which drafts were open; the pass waits until it can be.
    #[gpui::test]
    fn an_unreadable_window_list_archives_no_draft_that_was_open(cx: &mut gpui::TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().canonicalize().unwrap().join("state");
        let draft = |text: &str| {
            let file = create(&session, None).unwrap();
            fs::write(&file, text).unwrap();
            age(&file, 60);
            file
        };
        let (open, closed) = (draft("Open at quit"), draft("Closed"));
        let list = session.join("open-windows.json");
        let kept = temp.path().join("kept.json");
        let root = open.parent().unwrap();
        let name = open.file_name().unwrap().to_str().unwrap();
        fs::write(
            &kept,
            serde_json::json!({"version": 1, "roots": [root], "notes": [name],
                "single_file": [true]})
            .to_string(),
        )
        .unwrap();
        // A folder in its place cannot be read as a file by any user.
        fs::create_dir(&list).unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            cx.set_global(reader_open::Readers::default());
            reader_ui_state::install(&session, cx);
            reader_open_windows::install(session.clone(), cx);
            install(
                &Opts {
                    session_directory: Some(session.clone()),
                    ..Opts::default()
                },
                cx,
            );
        });
        cx.run_until_parked();
        assert!(open.is_file(), "a draft that was open stays");
        assert!(closed.is_file(), "nothing tells the two apart yet");

        fs::remove_dir(&list).unwrap();
        fs::rename(&kept, &list).unwrap();
        // A save in between keeps the draft in the list.
        cx.update(reader_open_windows::quit);
        cx.executor().advance_clock(Duration::from_secs(DAY + 1));
        cx.run_until_parked();
        assert!(open.is_file(), "the list says it was open");
        assert!(!closed.exists(), "positive control: archiving goes on");
        assert!(archived(&session, &closed).is_file());
    }

    #[gpui::test]
    async fn archive_skips_a_loading_single_file_draft(cx: &mut gpui::TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().canonicalize().unwrap().join("state");
        let file = create(&session, None).unwrap();
        fs::write(&file, "Keep this draft").unwrap();
        age(&file, 31);
        let candidates = [file.clone()];
        let now = reader_sidebar::now();

        let window_task = cx.update(|cx| {
            crate::test_init(cx);
            cx.set_global(reader_open::Readers::default());
            cx.set_reduce_motion(true);
            let opts = reader_open::resolve_sync(
                Opts {
                    open_path: Some(file.clone()),
                    single_file: true,
                    session_directory: Some(session.clone()),
                    index_dir: Some(temp.path().join("index")),
                    ..Opts::default()
                },
                Some(session.clone()),
            )
            .unwrap();
            reader_open::open_reader_window(opts, None, None, None, cx)
        });
        let window = window_task.await.unwrap();
        cx.update(|cx| {
            let root = window.downcast::<Root>().unwrap();
            let reader = root
                .read(cx)
                .unwrap()
                .view()
                .clone()
                .downcast::<Reader>()
                .unwrap();
            let load = reader.read(cx).loading.as_ref().unwrap();
            assert!(load.active && load.opts.single_file);
            assert!(reader_open::readers(cx).is_empty());
            assert!(reader_open::opening_draft_paths(cx).next().is_none());

            // Run before yielding to preparation, just after path resolution
            // handed the draft to an unregistered native window.
            archive_candidates(&session, &candidates, &[], now, 30, cx);
            assert!(file.is_file(), "the opening window still needs the draft");
            assert!(!archived(&session, &file).exists());
            root.update(cx, |_, window, _| window.remove_window())
                .unwrap();
        });

        cx.update(|cx| {
            assert!(cx.windows().is_empty());
            archive_candidates(&session, &candidates, &[], now, 30, cx);
            assert!(!file.exists());
            assert_eq!(
                fs::read(archived(&session, &file)).unwrap(),
                b"Keep this draft"
            );
        });
    }
}
