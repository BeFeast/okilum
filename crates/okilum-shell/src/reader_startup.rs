//! Local Reader startup. Saved managed identities are never read on this path.
use super::{
    reader_history, reader_open,
    reader_recent_vaults::{self, Status, Unavailable},
    Opts,
};
use gpui::*;
use gpui_component::Root;
use okilum_shell_platform::first_window;
pub(crate) use okilum_shell_viewers::reader_startup_data::{
    entry_min_size, recorded_slots, restore_order, EntryState, Notice, Preloaded,
};
/// Entry points for the startup integration harness (#4047, epic #3241).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;
pub(crate) mod unopened;
use okilum_shell_kit::reader_open_windows::as_saved;
use okilum_shell_viewers::reader_startup_data::FallbackData;
use std::path::{Path, PathBuf};

fn load_fallback_data(directory: anyhow::Result<PathBuf>) -> FallbackData {
    okilum_shell_viewers::reader_startup_data::load_fallback_data(
        directory,
        super::vault_name::read_sync_names,
    )
}

fn load_startup_data(
    directory: Option<PathBuf>,
    diagnostics: Option<super::reader_diagnostics::Trace>,
) -> Preloaded {
    okilum_shell_viewers::reader_startup_data::load_startup_data(
        directory,
        diagnostics,
        super::vault_name::read_sync_names,
    )
}

#[derive(Default)]
pub(crate) struct Startup {
    superseded: bool,
    /// By a request of the user, whose window may not be up yet.
    requested: bool,
    entry: Option<AnyWindowHandle>,
    /// A launch is reading history and opening its windows (#4148).
    launching: bool,
    /// The default or last vault, or the start screen, was asked for.
    fell_back: bool,
}
impl Global for Startup {}
impl Startup {
    /// Startup has not yet opened its windows or the start screen.
    pub(crate) fn launching(&self) -> bool {
        self.launching
    }

    /// The start window, while it is up.
    pub(crate) fn entry_window(&self) -> Option<AnyWindowHandle> {
        self.entry
    }
}

/// Explicit file delivery or a picker choice wins over an in-flight history read.
///
/// The start window closes only once another window exists. A vault window
/// is created after a background step, and closing the last window ends the
/// app on Linux and Windows (#1110); callers run this again once their window
/// is up, which retires the start window then.
///
/// An explicit open also drops a cold `okilum://dashboard` link still waiting
/// for a vault window (#4148): what the user asked for last wins.
pub(crate) fn supersede(cx: &mut App) {
    reader_open::clear_pending_dashboard_link(cx);
    if cx.has_global::<Startup>() {
        cx.global_mut::<Startup>().requested = true;
    }
    retire(cx);
}

/// [`supersede`] for a window that has just come up, whatever opened it.
/// A launch's own vault window still takes a pending dashboard link.
pub(crate) fn retire(cx: &mut App) {
    unopened::replace(cx);
    if cx.try_global::<Startup>().is_none() {
        return;
    }
    let state = cx.global_mut::<Startup>();
    state.superseded = true;
    let Some(entry) = state.entry else {
        return;
    };
    // Owned tools (including first-run Sync Settings) do not replace the start
    // window. Keep its owner alive until the received vault window really exists.
    if cx
        .windows()
        .iter()
        .any(|window| *window != entry && super::reader_owned_windows::owner(*window, cx) != entry)
    {
        cx.global_mut::<Startup>().entry = None;
        let _ = entry.update(cx, |_, window, cx| {
            // Named in the close log, not left as an unexplained removal (#2805).
            super::reader_diagnostics::window_close_requested(
                window,
                cx,
                "start window replaced by a vault window",
            );
            window.remove_window()
        });
    }
}

/// The options the process started its Reader with (state, index and
/// diagnostics), kept so a macOS reopen can start the same way again.
pub(crate) struct ReopenBase(pub Opts);
impl Global for ReopenBase {}

/// macOS reopen (Dock click, `open -a`) while no window is visible (#1137).
/// Closing every window keeps the app running there, so this brings a
/// minimized window back, or runs startup again: the last vault, or the
/// start screen. Linux and Windows end the app with its last window (#1110).
pub(crate) fn reopen(cx: &mut App) {
    let windows = cx.windows();
    if let Some(trace) = super::reader_diagnostics::trace(cx) {
        trace.event(
            "app_reopen",
            serde_json::json!({ "windows": windows.len() }),
        );
    }
    if let Some(window) = windows.first() {
        let _ = window.update(cx, |_, window, _| window.activate_window());
        cx.activate(true);
        return;
    }
    let Some(base) = cx.try_global::<ReopenBase>().map(|base| base.0.clone()) else {
        return;
    };
    launch_again(base, cx);
}

/// Start again with no window up. Nothing asked before it counts.
pub(crate) fn launch_again(base: Opts, cx: &mut App) {
    cx.set_global(Startup::default());
    unopened::reset(cx);
    launch(base, cx);
}

/// Preload startup history and resolve the first restorable window off the
/// main thread while platform initialization runs.
pub(crate) fn preload(opts: Opts) -> Preloaded {
    let directory = opts.session_directory.clone();
    let diagnostics = opts.diagnostics.clone();
    let data = load_startup_data(directory, diagnostics);
    // The window recorded last was in front and opens first (`restore_order`);
    // a link that starts the app usually opens a note of the same vault.
    let last = match data.restorable.last() {
        Some(((root, _), single_file)) => (!single_file).then(|| root.clone()),
        None => data.fallback.as_ref().and_then(|fallback| {
            let (_, _, restore) = fallback.history.as_ref().ok()?;
            let (_, intent) = restore.as_ref()?;
            let intent = intent.as_ref().ok()?;
            (!intent.single_file).then(|| intent.root.clone())
        }),
    };
    if let Some(root) = last {
        super::reader_loading::preload::start(&root, &opts);
    }
    data
}

pub(crate) fn launch(opts: Opts, cx: &mut App) {
    launch_with_preloaded(opts, None, cx);
}

pub(crate) fn launch_with_preloaded(
    mut opts: Opts,
    preloaded: Option<std::thread::JoinHandle<Preloaded>>,
    cx: &mut App,
) {
    opts.restore_workspace = true;
    let directory = opts.session_directory.clone();
    let diagnostics = opts.diagnostics.clone();
    if cx.has_global::<Startup>() {
        cx.global_mut::<Startup>().launching = true;
        cx.global_mut::<Startup>().fell_back = false;
    }
    let attempt = first_window::attempt();
    cx.spawn(async move |cx| {
        let _attempt = attempt;
        launch_task(opts, preloaded, directory, diagnostics, cx).await;
        cx.update(|cx| {
            if cx.has_global::<Startup>() {
                cx.global_mut::<Startup>().launching = false;
            }
            // Startup ended on the start screen or without a vault window:
            // the dashboard link has no window left to open in (#4148).
            reader_open::drop_unclaimed_dashboard_link(cx);
        });
    })
    .detach();
}

async fn launch_task(
    mut opts: Opts,
    preloaded: Option<std::thread::JoinHandle<Preloaded>>,
    directory: Option<PathBuf>,
    diagnostics: Option<super::reader_diagnostics::Trace>,
    cx: &mut AsyncApp,
) {
    {
        if let Some(trace) = &diagnostics {
            trace.event("startup_launch_task_start", serde_json::json!({}));
        }
        let preloaded = match preloaded {
            Some(handle) if handle.is_finished() => match handle.join() {
                Ok(data) => data,
                Err(_) => {
                    cx.background_executor()
                        .spawn(async move { load_startup_data(directory, diagnostics) })
                        .await
                }
            },
            Some(handle) => {
                cx.background_executor()
                    .spawn(async move {
                        handle
                            .join()
                            .unwrap_or_else(|_| load_startup_data(directory, diagnostics))
                    })
                    .await
            }
            None => {
                cx.background_executor()
                    .spawn(async move { load_startup_data(directory, diagnostics) })
                    .await
            }
        };
        if let Some(unknown) = &preloaded.unknown {
            cx.update(|cx| super::reader_open_windows::not_restored(unknown, cx));
        }
        if !preloaded.restorable.is_empty() {
            let sync_names = preloaded.sync_names;
            let restorable = preloaded.restorable;
            let names_roots: Vec<PathBuf> = restorable
                .iter()
                .map(|((root, _), _)| root.clone())
                .collect();
            let restored = cx.update(|cx| {
                super::vault_name::remember_sync(sync_names, cx);
                if cx.global::<Startup>().superseded {
                    return None;
                }
                if let Some(dir) = &preloaded.directory {
                    opts.session_directory = Some(dir.clone());
                }
                super::reader_open_windows::restoring(&restorable, cx);
                Some(restore_session_windows(restorable, opts.clone(), cx))
            });
            let Some(restoring) = restored else {
                return;
            };
            if restoring.await {
                let names = cx.background_executor().spawn(async move {
                    names_roots
                        .into_iter()
                        .filter_map(|root| super::vault_name::read(&root).map(|name| (root, name)))
                        .collect::<Vec<_>>()
                });
                let names = names.await;
                cx.update(|cx| super::vault_name::remember(names, cx));
                if let Some(directory) = preloaded.directory {
                    cx.background_executor()
                        .spawn(async move { reader_recent_vaults::prune_user_history(&directory) })
                        .detach();
                }
                return;
            }
            // No saved window could be opened: try the default, then the
            // existing last-used fallback when no default is configured.
        }
        let fallback = match preloaded.fallback {
            Some(data) => data,
            None => {
                let dir = preloaded
                    .directory
                    .or_else(|| opts.session_directory.clone());
                read_fallback(dir, cx).await
            }
        };
        open_fallback(opts, fallback, cx).await;
    }
}

async fn read_fallback(directory: Option<PathBuf>, cx: &mut AsyncApp) -> FallbackData {
    let directory = directory
        .map(Ok)
        .unwrap_or_else(reader_history::state_directory);
    cx.background_executor()
        .spawn(async move { load_fallback_data(directory) })
        .await
}

/// Startup without the saved windows: the default or last vault, or the start
/// screen.
pub(crate) async fn fall_back(opts: Opts, cx: &mut AsyncApp) {
    let fallback = read_fallback(opts.session_directory.clone(), cx).await;
    open_fallback(opts, fallback, cx).await;
}

async fn open_fallback(mut opts: Opts, fb: FallbackData, cx: &mut AsyncApp) {
    let (history, status, listing) = (fb.history, fb.status, fb.listing);
    // Its folder is back, so this opens a window that was kept (#4384): on its
    // note, or on the last document if that note is gone.
    let kept = match &history {
        Ok((_, _, Some((_, Ok(intent))))) => cx
            .update(|cx| super::reader_open_windows::kept(&intent.root, intent.single_file, cx))
            .map(|saved| {
                cx.background_executor().spawn(async move {
                    let ((root, note), _) = &saved;
                    let note = note.clone().filter(|note| root.join(note).is_file());
                    (saved, note)
                })
            }),
        _ => None,
    };
    let kept = match kept {
        Some(kept) => Some(kept.await),
        None => None,
    };
    cx.update(|cx| {
        super::vault_name::remember(fb.names, cx);
        super::vault_name::remember_sync(fb.sync_names, cx);
        // A saved window that did not open supersedes nothing (#4346).
        let &mut Startup {
            requested,
            superseded,
            fell_back,
            ..
        } = cx.default_global::<Startup>();
        let done = requested || fell_back || unopened::all_closed(cx);
        if done || (superseded && !unopened::nothing_else(cx)) {
            return;
        }
        cx.global_mut::<Startup>().fell_back = true;
        // The details go to the log; the start screen says it in plain words (#1368).
        let (roots, restore, notice) = match history {
            Ok((directory, roots, restore)) => {
                opts.session_directory = Some(directory);
                match restore {
                    Some((_, Ok(intent))) => (roots, Some(intent), None),
                    Some((last, Err(error))) => {
                        diagnostic_error!("Cannot restore {}: {error:#}", last.display());
                        // A listed vault shows why on its own row (#3208);
                        // a window off the list is named above it.
                        let notice = (!roots.contains(&last)).then(|| {
                            let reason = status
                                .iter()
                                .find(|(root, _)| root == &last)
                                .and_then(|(_, status)| status.reason());
                            Notice::unopened(&last, reason, cx)
                        });
                        (roots, None, notice)
                    }
                    None => (roots, None, None),
                }
            }
            Err(error) => {
                diagnostic_error!("Cannot read the Reader session: {error:#}");
                let notice = Notice {
                    text: "Your last session couldn’t be restored. Choose a folder to continue."
                        .into(),
                    root: None,
                };
                (Vec::new(), None, Some(notice))
            }
        };
        let untold = unopened::untold(cx)
            .iter()
            .find(|root| !roots.contains(root));
        let notice = notice.or_else(|| {
            let reason = "the folder is missing or can’t be read";
            Some(Notice::unopened(untold?, Some(reason.into()), cx))
        });
        let entry = EntryState {
            directory: opts.session_directory.clone(),
            status: status.into_iter().collect(),
            notice,
            listing,
        };
        if let Some(intent) = restore {
            let last = intent.root.clone();
            // Folder intent revalidates the last document and falls back if it disappeared.
            // A folder view comes back as a folder view (#3098), and a
            // quick viewer on the folder it was opened with, not on the
            // folder of its last document (#3124).
            opts.single_file |= intent.single_file;
            let (saved, note) = kept.unzip();
            opts.saved = saved;
            opts.note = note.flatten().or(intent.note);
            opts.vault = Some(intent.root);
            if let Err(error) = reader_open::open_window(opts, cx) {
                diagnostic_error!("Cannot open {}: {error:#}", last.display());
                let notice = Notice::unopened(&last, None, cx);
                show_entry(
                    roots,
                    EntryState {
                        notice: Some(notice),
                        ..entry
                    },
                    cx,
                );
            }
        } else {
            show_entry(roots, entry, cx);
        }
    });
}

/// Reopen every recorded vault window, each on the note it showed (#1375),
/// with the window that was in front (recorded last) in front again (#1325).
/// A vault that is gone or unreadable is skipped and named in a notice; the
/// others open. Resolves to whether any window opened.
pub(crate) fn restore_windows(
    windows: Vec<super::reader_open_windows::Window>,
    base: Opts,
    cx: &mut App,
) -> Task<bool> {
    // Explicit update-restart vault targets must ignore ordinary saved modes.
    restore_session_windows(
        windows.into_iter().map(|window| (window, false)).collect(),
        base,
        cx,
    )
}

fn restore_session_windows(
    windows: Vec<(super::reader_open_windows::Window, bool)>,
    base: Opts,
    cx: &mut App,
) -> Task<bool> {
    cx.spawn(async move |cx| {
        let mut opened = 0;
        let mut skipped = Vec::new();
        // Vaults whose first window did not open.
        let mut away: Vec<PathBuf> = Vec::new();
        // The front window opens first and alone: its note is on screen as
        // early as a lone window's, and nothing opened later takes the front
        // or the keyboard from it. The others open behind it once its note
        // has been painted, so they never delay that first paint.
        let mut front: Option<AnyWindowHandle> = None;
        // Second windows of a vault share its session (#1335), which exists
        // only once the vault is prepared: seconds on a large vault. They
        // open behind the front window when it does and hold nothing back.
        let mut sharing = Vec::new();
        // Windows restored behind the front one.
        let mut behind: Vec<AnyWindowHandle> = Vec::new();
        let slots = recorded_slots(&windows);
        for (((root, note), single_file), slot) in
            restore_order(windows).into_iter().zip(restore_order(slots))
        {
            // It stays saved, also when the folder is back by now.
            if !single_file && away.contains(&root) {
                continue;
            }
            let saved = as_saved(&((root.clone(), note.clone()), single_file));
            // A single-file window without a file is a folder view (#3098);
            // `resolve` refuses a folder that is gone, and it is skipped below.
            // A second window of a vault already back: New Window's path,
            // sharing that window's session, not a second open (#1335).
            if let Some(source) = cx.update(|cx| {
                (!single_file)
                    .then(|| reader_open::reader_of(&root, cx))
                    .flatten()
            }) {
                let duplicating = cx.update(|cx| {
                    reader_open::duplicate_window_behind(
                        source,
                        note.clone(),
                        front,
                        Some((slot, saved, base.landing.clone())),
                        cx,
                    )
                });
                if front.is_some() {
                    sharing.push(duplicating);
                    continue;
                }
                // Only an update restart into an already open vault gets
                // here: that window is the front one.
                let patience = cx.background_executor().timer(RESTORE_PATIENCE);
                match futures::future::select(duplicating, patience).await {
                    futures::future::Either::Left((true, _)) => {
                        opened += 1;
                        front = cx.update(|cx| cx.active_window());
                    }
                    futures::future::Either::Left((false, _)) => {}
                    futures::future::Either::Right((_, duplicating)) => duplicating.detach(),
                }
                continue;
            }
            let open_opts = Opts {
                vault: Some(root.clone()),
                note: note.clone(),
                single_file,
                restore_workspace: true,
                frame_slot: Some(slot),
                saved: Some(saved),
                ..base.clone()
            };
            let is_front = front.is_none();
            let handle = if is_front {
                let open_task = cx.update(|cx| {
                    reader_open::open_reader_window(open_opts.clone(), None, None, front, cx)
                });
                match open_task.await {
                    Ok(handle) => {
                        #[cfg(any(test, debug_assertions))]
                        okilum_shell_kit::reader_startup_saved_target::test_record_front_window_opened();
                        handle
                    }
                    Err(error) => {
                        diagnostic_error!("Cannot reopen {}: {error:#}", root.display());
                        skipped.push(root);
                        continue;
                    }
                }
            } else {
                let resolved = {
                    let resolving = cx.update(|cx| reader_open::resolve(open_opts.clone(), cx));
                    resolving.await
                };
                let opts = match resolved {
                    Ok(opts) => Opts {
                        frame_slot: Some(slot),
                        ..opts
                    },
                    Err(error) => {
                        diagnostic_error!("Cannot reopen {}: {error:#}", root.display());
                        skipped.push(root);
                        unopened::check(open_opts, cx).await;
                        continue;
                    }
                };
                let open_task =
                    cx.update(|cx| reader_open::open_reader_window(opts, None, None, front, cx));
                match open_task.await {
                    Ok(handle) => handle,
                    Err(error) => {
                        diagnostic_error!("Cannot reopen {}: {error:#}", root.display());
                        skipped.push(root);
                        continue;
                    }
                }
            };
            let validating = is_front.then(|| {
                let checking = cx.update(|cx| {
                    reader_open::resolve_saved_startup_target(open_opts.clone(), cx)
                });
                let root = root.clone();
                cx.background_executor().spawn(async move {
                    let failed = checking.await.err();
                    if let Some(error) = &failed {
                        diagnostic_error!("Cannot reopen {}: {error:#}", root.display());
                    }
                    failed.is_some()
                })
            });
            opened += 1;
            // One window at a time: the next opens once this one has its
            // note, so restored windows never prepare at once. The front
            // window waits for the frame that shows its note.
            let painted = front.is_none();
            if !painted {
                behind.push(handle);
            }
            front.get_or_insert(handle);
            for _ in 0..RESTORE_PATIENCE.as_millis() / 50 {
                if cx.update(|cx| settled(handle, painted, cx)) {
                    break;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(50))
                    .await;
            }
            let Some(validating) = validating else {
                continue;
            };
            let ended = cx.update(|cx| unopened::ended_empty(handle, cx));
            // A check held up by a dead disk does not hold up the other windows.
            let checked = if ended {
                let patience = cx.background_executor().timer(RESTORE_PATIENCE);
                match futures::future::select(validating, patience).await {
                    futures::future::Either::Left((failed, _)) => Ok(failed),
                    futures::future::Either::Right((_, validating)) => Err(validating),
                }
            } else {
                Err(validating)
            };
            let failed = match checked {
                Ok(failed) => failed && !cx.update(|cx| unopened::moved_on(handle, cx)),
                Err(validating) => {
                    let base = base.clone();
                    cx.spawn(async move |cx| {
                        if validating.await {
                            unopened::failed_late(handle, open_opts, base, cx).await;
                        }
                    })
                    .detach();
                    continue;
                }
            };
            if failed {
                // The next saved window opens in front instead.
                let folder_away = unopened::check(open_opts, cx).await;
                cx.update(|cx| unopened::add(handle, cx));
                if !single_file && folder_away {
                    away.push(root.clone());
                }
                skipped.push(root);
                front = None;
                opened -= 1;
            }
        }
        // Wayland and X11 compositors focus each new window: hand the
        // keyboard back to the front window only when the window restore
        // opened last took it. macOS and Windows open restored windows behind
        // without focus, so a window the user picked meanwhile keeps it.
        #[cfg(target_os = "linux")]
        if let Some(front) = front.filter(|_| !sharing.is_empty() || opened > 1) {
            cx.update(|cx| {
                if cx
                    .active_window()
                    .is_some_and(|active| active != front && behind.last() == Some(&active))
                {
                    let _ = front.update(cx, |_, window, _| window.activate_window());
                }
            });
        }
        for duplicating in sharing {
            let patience = cx.background_executor().timer(RESTORE_PATIENCE);
            match futures::future::select(duplicating, patience).await {
                futures::future::Either::Left((up, _)) => opened += usize::from(up),
                futures::future::Either::Right((_, duplicating)) => duplicating.detach(),
            }
        }
        if !skipped.is_empty() {
            cx.update(|cx| {
                unopened::tell(skipped, cx);
                unopened::replace(cx);
            });
        }
        opened > 0
    })
}

/// How long a restored window may take to show its note before the next opens.
const RESTORE_PATIENCE: std::time::Duration = std::time::Duration::from_secs(10);

/// The Reader shown in this window.
pub(crate) fn reader_in(handle: AnyWindowHandle, cx: &App) -> Option<Entity<super::Reader>> {
    let root = handle.downcast::<Root>()?;
    root.read(cx)
        .ok()?
        .view()
        .clone()
        .downcast::<super::Reader>()
        .ok()
}

/// The window shows its note (`painted`: in a drawn frame), or its
/// preparation has ended without one.
fn settled(handle: AnyWindowHandle, painted: bool, cx: &App) -> bool {
    let Some(reader) = reader_in(handle, cx) else {
        // Closed, or not a Reader: nothing to wait for.
        return true;
    };
    let reader = reader.read(cx);
    let ended = reader.loading.as_ref().is_some_and(|load| !load.active);
    if painted {
        reader.document_painted || (ended && !reader.document_ready())
    } else {
        reader.document_ready() || ended
    }
}

fn show_entry(roots: Vec<PathBuf>, state: EntryState, cx: &mut App) {
    let (mut options, frame_key) =
        super::window_state::prepare(reader_open::window_options(cx), "entry", cx);
    options.window_min_size = Some(entry_min_size());
    let open_task = cx.open_window(options, move |window, cx| {
        super::sync_appearance(window, cx);
        window.set_window_title("Okilum");
        window
            .observe_window_appearance(|window, cx| {
                super::sync_appearance(window, cx);
                window.refresh();
            })
            .detach();
        let entry = cx.new(|cx| Entry::new(roots, state, window, cx));
        let root = cx.new(|cx| Root::new(entry, window, cx));
        super::window_state::track(&root, frame_key, window, cx);
        root
    });
    let attempt = first_window::attempt();
    cx.spawn(async move |cx| {
        let _attempt = attempt;
        match open_task.await {
            Ok(window) => {
                cx.update(|cx| {
                    let window = AnyWindowHandle::from(window);
                    super::window_state::reveal(window, cx);
                    cx.global_mut::<Startup>().entry = Some(window);
                    unopened::replace(cx);
                    if super::reader_untitled::archive::changed(cx) {
                        if let Some(entry) = entry_entity(cx) {
                            entry.update(cx, |entry, cx| entry.refresh_drafts(None, cx));
                        }
                    }
                    #[cfg(target_os = "linux")]
                    let _ = window.update(cx, |_, window, cx| {
                        super::reader_sync_conflicts::show_startup_notice(window, cx);
                    });
                });
            }
            Err(error) => diagnostic_error!("Cannot open Reader entry: {error:#}"),
        }
    })
    .detach();
}

/// The open start screen entity, when the start screen is showing.
pub(crate) fn entry_entity(cx: &App) -> Option<Entity<Entry>> {
    cx.try_global::<Startup>()
        .and_then(|startup| startup.entry)
        .and_then(|window| {
            window
                .downcast::<Root>()?
                .read(cx)
                .ok()?
                .view()
                .clone()
                .downcast::<Entry>()
                .ok()
        })
}

/// New file (#3208): an untitled draft (#1528) from the start screen, where
/// no Reader exists to create one. The start screen closes once the draft's
/// window is up, as for any other open.
pub(crate) fn new_file(cx: &mut App) {
    let directory = entry_entity(cx).and_then(|entry| entry.read(cx).state.directory.clone());
    #[cfg(any(test, feature = "reader-test-support"))]
    let directory = directory.or_else(|| {
        cx.try_global::<reader_history::TestSessionDirectory>()
            .map(|directory| directory.0.clone())
    });
    #[cfg(not(any(test, feature = "reader-test-support")))]
    let directory = directory.or_else(|| reader_history::state_directory().ok());
    open_new_draft(
        Opts {
            session_directory: directory,
            ..Default::default()
        },
        cx,
    );
}

pub(crate) fn open_new_draft(mut opts: Opts, cx: &mut App) {
    supersede(cx);
    let Some(session) = opts
        .session_directory
        .take()
        .or_else(|| reader_history::state_directory().ok())
    else {
        reader_open::show_error(anyhow::anyhow!("Draft storage is unavailable."), cx);
        return;
    };
    let creating = cx.background_executor().spawn({
        let session = session.clone();
        async move { super::reader_untitled::create(&session, None) }
    });
    let flight = crate::reader_instance::take_in_flight(cx);
    let attempt = first_window::attempt();
    cx.spawn(async move |cx| {
        let _attempt = attempt;
        let created = creating.await;
        cx.update(|cx| match created {
            Ok(file) => {
                cx.activate(true);
                for reader in reader_open::readers(cx) {
                    reader.update(cx, |reader, cx| reader.load_open_drafts(cx));
                }
                opts.open_path = Some(file);
                opts.single_file = true;
                opts.created_note = true;
                opts.session_directory = Some(session);
                use crate::reader_instance::with_in_flight;
                if let Err(e) = with_in_flight(flight, cx, |cx| reader_open::open_window(opts, cx))
                {
                    reader_open::show_error(e, cx);
                }
            }
            Err(error) => {
                diagnostic_error!("Could not create an untitled draft: {error:#}");
                reader_open::show_error(
                    anyhow::anyhow!("The untitled file couldn’t be created."),
                    cx,
                );
            }
        });
    })
    .detach();
}

pub(crate) use okilum_shell_platform::reader_welcome::Row;

pub(crate) struct Entry {
    /// Every vault in the history, newest first.
    pub(crate) roots: Vec<PathBuf>,
    pub(crate) state: EntryState,
    pub(crate) view: super::reader_welcome::View,
    draft_generation: u64,
}
impl Entry {
    fn new(
        roots: Vec<PathBuf>,
        state: EntryState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = super::reader_welcome::View::new(window, cx);
        // Availability is checked again whenever the window comes back to
        // the front: a volume may have been mounted meanwhile (#3208).
        view.keep(cx.observe_window_activation(window, |entry, window, cx| {
            if window.is_window_active() {
                entry.recheck(cx);
            }
        }));
        let mut entry = Self {
            roots,
            state,
            view,
            draft_generation: 0,
        };
        entry.select_first_available(cx);
        let first_launch = entry.first_launch();
        entry.view.focus_initial(first_launch, window, cx);
        #[cfg(feature = "welcome-ui-harness")]
        super::reader_welcome::apply_harness(&mut entry, window, cx);
        entry
    }

    /// Nothing to list: the first-launch screen (#3208).
    pub(crate) fn first_launch(&self) -> bool {
        self.roots.is_empty()
            && self.state.listing.drafts.is_empty()
            && self.state.listing.archived_drafts.is_empty()
    }

    /// The vaults listed without Show all: the newest
    /// [`reader_recent_vaults::LIMIT`], less the drafts listed above them.
    #[cfg(all(feature = "reader-test-support", not(test)))]
    pub(crate) fn shown(&self) -> &[PathBuf] {
        let (_, vaults, _) = super::reader_welcome::compose(
            self.state.listing.drafts.len(),
            self.roots.len(),
            false,
        );
        &self.roots[..vaults]
    }

    fn select_first_available(&mut self, cx: &App) {
        let rows = self.rows(cx);
        self.view.selected = rows
            .iter()
            .position(|row| match row {
                Row::Vault(root) => self.state.unavailable(root).is_none(),
                Row::Draft(_) => false,
            })
            .unwrap_or(0);
    }

    /// The rows on screen now: drafts first, then vaults, filtered by the
    /// query or capped unless Show all.
    pub(crate) fn rows(&self, cx: &App) -> Vec<Row> {
        super::reader_welcome::visible_rows(self, cx)
    }

    pub(crate) fn open_row(&mut self, row: Row, cx: &mut Context<Self>) {
        match row {
            Row::Vault(root) => self.open(root, cx),
            Row::Draft(file) => {
                if let Err(error) = reader_open::open_window(
                    Opts {
                        open_path: Some(file),
                        single_file: true,
                        existing_path_only: true,
                        session_directory: self.state.directory.clone(),
                        ..Default::default()
                    },
                    cx,
                ) {
                    reader_open::show_error(error, cx);
                }
            }
        }
    }

    pub(crate) fn open(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        self.view.start_opening(Row::Vault(root.clone()), cx);
        // The folder may have gone while the start screen was up. Checked off
        // the UI thread: a dead network share must not stall the window.
        let network = self.state.listing.network.clone();
        let checking = cx.background_executor().spawn({
            let root = root.clone();
            async move {
                reader_recent_vaults::check_all(
                    std::slice::from_ref(&root),
                    &network,
                    reader_recent_vaults::CHECK_PATIENCE,
                )
                .pop()
                .map_or(Status::Ready, |(_, status)| status)
            }
        });
        cx.spawn(async move |entry, cx| {
            let status = checking.await;
            let _ = entry.update(cx, |entry, cx| {
                let unavailable = status.unavailable().is_some();
                entry.state.status.insert(root.clone(), status);
                if unavailable {
                    entry.view.opening = None;
                    cx.notify();
                    return;
                }
                if let Err(error) = reader_open::open_window(
                    Opts {
                        vault: Some(root.clone()),
                        ..Default::default()
                    },
                    cx,
                ) {
                    diagnostic_error!("Cannot open recent folder: {error:#}");
                    entry.view.opening = None;
                    entry.state.status.insert(
                        root.clone(),
                        Status::Unavailable(Unavailable::CantOpen(format!("{error:#}"))),
                    );
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Check every listed vault again (window back in front, Try again).
    pub(crate) fn recheck(&mut self, cx: &mut Context<Self>) {
        let roots: Vec<PathBuf> = self
            .roots
            .iter()
            .take(2 * reader_recent_vaults::LIMIT)
            .cloned()
            .collect();
        self.check(roots, cx);
    }

    /// Check these vaults off the UI thread and show what was found.
    pub(crate) fn check(&mut self, roots: Vec<PathBuf>, cx: &mut Context<Self>) {
        if roots.is_empty() {
            return;
        }
        let network = self.state.listing.network.clone();
        let checking = cx.background_executor().spawn(async move {
            reader_recent_vaults::check_all(&roots, &network, reader_recent_vaults::CHECK_PATIENCE)
        });
        cx.spawn(async move |entry, cx| {
            let checked = checking.await;
            let _ = entry.update(cx, |entry, cx| {
                for (root, status) in checked {
                    entry.state.status.insert(root, status);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Try again on one vault; if it is still unavailable, its row briefly
    /// says so.
    pub(crate) fn try_again(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let network = self.state.listing.network.clone();
        let checking = cx.background_executor().spawn({
            let root = root.clone();
            async move {
                reader_recent_vaults::check_all(
                    std::slice::from_ref(&root),
                    &network,
                    reader_recent_vaults::CHECK_PATIENCE,
                )
            }
        });
        cx.spawn(async move |entry, cx| {
            let checked = checking.await;
            let _ = entry.update(cx, |entry, cx| {
                let still = checked
                    .iter()
                    .any(|(_, status)| status.unavailable().is_some());
                for (checked, status) in checked {
                    entry.state.status.insert(checked, status);
                }
                if still {
                    entry.view.still_unavailable(root, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Locate… / Allow access…: the folder chosen replaces the entry and
    /// keeps its colour (its display name lives in the folder itself).
    pub(crate) fn locate(&mut self, old: PathBuf, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose folder".into()),
        });
        cx.spawn(async move |entry, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(chosen) = paths.into_iter().next() else {
                return;
            };
            let chosen = cx
                .background_executor()
                .spawn(async move { okilum_core::vault::canonical_root(&chosen).ok() })
                .await;
            let Some(chosen) = chosen else {
                return;
            };
            let _ = entry.update(cx, |entry, cx| {
                if chosen != old {
                    let color = super::reader_ui_state::vault_color(&old, cx);
                    if color.is_some() {
                        super::reader_ui_state::set_vault_color(&chosen, color, cx);
                    }
                    if let Some(index) = entry.roots.iter().position(|root| root == &old) {
                        entry.roots[index] = chosen.clone();
                    }
                    entry.state.status.remove(&old);
                    super::reader_open_windows::forget(&old, cx);
                    entry.forget_in_history(old.clone(), cx);
                }
                entry.open(chosen, cx);
            });
        })
        .detach();
    }

    fn forget_in_history(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let Some(directory) = self.state.directory.clone() else {
            return;
        };
        cx.background_executor()
            .spawn(async move {
                if let Err(error) = reader_history::ReadingHistory::forget_root(&directory, &root) {
                    diagnostic_error!("Cannot replace {} in the list: {error:#}", root.display());
                }
            })
            .detach();
    }

    /// Take a vault off the list; its folder is left alone. Undo lists it
    /// again in the same place.
    pub(crate) fn remove(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let directory = self.state.directory.clone();
        let hiding = cx.background_executor().spawn({
            let root = root.clone();
            async move {
                match directory {
                    Some(directory) => reader_history::ReadingHistory::hide_roots(
                        &directory,
                        std::slice::from_ref(&root),
                    ),
                    None => Ok(()),
                }
            }
        });
        cx.spawn(async move |entry, cx| {
            let result = hiding.await;
            let _ = entry.update(cx, |entry, cx| {
                match result {
                    Ok(()) => {
                        if let Some(index) = entry.roots.iter().position(|old| old == &root) {
                            entry.roots.remove(index);
                            entry.view.removed(root.clone(), index, cx);
                        }
                        entry.state.status.remove(&root);
                        super::reader_open_windows::forget(&root, cx);
                        if entry
                            .state
                            .notice
                            .as_ref()
                            .is_some_and(|notice| notice.root.as_ref() == Some(&root))
                        {
                            entry.state.notice = None;
                        }
                        let rows = entry.rows(cx).len();
                        entry.view.clamp_selection(rows);
                    }
                    Err(error) => {
                        diagnostic_error!(
                            "Cannot remove {} from the list: {error:#}",
                            root.display()
                        );
                        entry.state.notice = Some(Notice {
                            text: "The list couldn’t be updated. Try again.".into(),
                            root: Some(root),
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Undo of Remove: the vault returns to its place in the list.
    pub(crate) fn undo_remove(&mut self, root: PathBuf, index: usize, cx: &mut Context<Self>) {
        let directory = self.state.directory.clone();
        let showing = cx.background_executor().spawn({
            let root = root.clone();
            async move {
                match directory {
                    Some(directory) => reader_history::ReadingHistory::unhide_roots(
                        &directory,
                        std::slice::from_ref(&root),
                    ),
                    None => Ok(()),
                }
            }
        });
        cx.spawn(async move |entry, cx| {
            let result = showing.await;
            let _ = entry.update(cx, |entry, cx| {
                match result {
                    Ok(()) if !entry.roots.contains(&root) => {
                        let index = index.min(entry.roots.len());
                        entry.roots.insert(index, root.clone());
                        entry.check(vec![root], cx);
                    }
                    Ok(()) => {}
                    Err(error) => {
                        diagnostic_error!("Cannot undo the removal: {error:#}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Refresh the start screen's draft list after a safe discard or restore (#3453).
    pub(crate) fn refresh_drafts(&mut self, discarded: Option<&Path>, cx: &mut Context<Self>) {
        if let Some(file) = discarded {
            self.state.listing.drafts.retain(|draft| {
                draft.file != file && draft.file.canonicalize().ok().as_deref() != Some(file)
            });
            let rows = self.rows(cx).len();
            self.view.clamp_selection(rows);
            cx.notify();
        }
        let Some(directory) = self.state.directory.clone() else {
            return;
        };
        self.draft_generation = self.draft_generation.wrapping_add(1);
        let generation = self.draft_generation;
        let reading = cx.background_executor().spawn(async move {
            (
                super::reader_untitled::list(&directory),
                super::reader_untitled::archive::list_archived(&directory),
            )
        });
        cx.spawn(async move |entry, cx| {
            let (drafts, archived) = reading.await;
            let _ = entry.update(cx, |entry, cx| {
                if entry.draft_generation != generation {
                    return;
                }
                entry.state.listing.drafts = drafts;
                entry.state.listing.archived_drafts = archived;
                let rows = entry.rows(cx).len();
                entry.view.clamp_selection(rows);
                cx.notify();
            });
        })
        .detach();
    }

    /// Clear list (#3208): every listed vault leaves the list; the folders
    /// and their reading places are left alone, unsaved drafts stay, and
    /// opening one as a vault again lists it again.
    pub(crate) fn clear(&mut self, cx: &mut Context<Self>) {
        let directory = self.state.directory.clone();
        let roots = self.roots.clone();
        let hiding = cx.background_executor().spawn(async move {
            match directory {
                Some(directory) => reader_history::ReadingHistory::hide_roots(&directory, &roots),
                None => Ok(()),
            }
        });
        cx.spawn(async move |entry, cx| {
            let result = hiding.await;
            let _ = entry.update(cx, |entry, cx| {
                match result {
                    Ok(()) => {
                        for root in std::mem::take(&mut entry.roots) {
                            super::reader_open_windows::forget(&root, cx);
                        }
                        entry.state.status.clear();
                        entry.state.notice = None;
                        entry.view.cleared();
                    }
                    Err(error) => {
                        diagnostic_error!("Cannot clear the list of vaults: {error:#}");
                        entry.state.notice = Some(Notice {
                            text: "The list couldn’t be updated. Try again.".into(),
                            root: None,
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
