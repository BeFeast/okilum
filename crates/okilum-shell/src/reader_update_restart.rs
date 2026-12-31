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
#[cfg(any(target_os = "macos", test, feature = "reader-test-support"))]
pub(crate) fn capture(cx: &App) -> Vec<Window> {
    targets(cx).into_iter().map(|(window, _)| window).collect()
}

fn targets(cx: &App) -> Vec<(Window, Option<okilum_core::deep_link::Position>)> {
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
                    let prep = nav.preparing_note.as_ref().and_then(
                        |(generation, note, live, landing)| {
                            (*generation == nav.preparation_generation && live.is_live())
                                .then_some((note.as_str(), landing.as_ref()))
                        },
                    );
                    let load = r
                        .loading
                        .as_ref()
                        .filter(|l| l.active && !l.published)
                        .map(|l| {
                            (
                                l.opts.vault.as_deref(),
                                l.opts.note.as_deref(),
                                l.opts.single_file,
                                l.opts.landing.as_ref(),
                            )
                        });
                    crate::reader_instance::pending_window_target(
                        &r.vault_root,
                        r.single_file,
                        r.pane
                            .queued_open_note
                            .as_deref()
                            .map(|note| (note, r.pane.queued_landing.as_ref())),
                        prep,
                        load,
                    )
                });
            let (target, landing) =
                live.unwrap_or_else(|| (list::standing(window, cx).unwrap_or(shown), None));
            (target.into(), landing)
        })
        .collect()
}

#[cfg(any(windows, target_os = "linux", test))]
pub(crate) fn arguments(cx: &App) -> Vec<OsString> {
    let (windows, landings): (Vec<_>, Vec<_>) = targets(cx).into_iter().unzip();
    let mut args = windows.into_iter().flat_map(Window::into_args).collect();
    if cfg!(target_os = "linux") {
        okilum_shell_platform::reader_instance::append_restart_landings(&mut args, landings);
    }
    args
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
    let mut landings = std::mem::take(&mut base.restart_landings);
    landings.resize(windows.len(), None);
    let attempt = okilum_shell_platform::first_window::attempt();
    let hold = crate::reader_instance::hold_restore(cx, base.link.take());
    cx.default_global::<LinkOpened>();
    cx.spawn(async move |cx| {
        let (_attempt, _hold) = (attempt, hold);
        let mut opened = false;
        let state = base.session_directory.clone();
        let documents = cx.background_executor().spawn(async move {
            let state = state.or_else(|| crate::reader_history::state_directory().ok());
            let scratch = (state.as_deref()).map(okilum_shell_kit::draft_storage::Storage::new);
            windows
                .into_iter()
                .zip(landings)
                .partition(|(((root, _), _), _)| scratch.as_ref().is_some_and(|s| s.contains(root)))
        });
        let (drafts, windows): (Vec<_>, Vec<_>) = documents.await;
        // Drafts are not reopened, so nothing would take them off the list.
        cx.update(|cx| {
            (drafts.iter()).for_each(|(draft, _)| list::replace(&as_saved(draft), None, cx))
        });
        #[cfg(any(test, feature = "reader-test-support"))]
        if let Some(gate) = cx.update(|cx| cx.default_global::<RestoreHold>().0.take()) {
            let _ = gate.recv().await;
        }
        for (window, landing) in windows {
            base.landing = landing;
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
        base.landing = None;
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
#[path = "../tests/unit/reader_update_restart.rs"]
mod tests;
