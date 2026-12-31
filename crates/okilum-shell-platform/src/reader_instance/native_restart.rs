//! Native installers own the next launch. Take the same snapshot as AppImage,
//! but never truncate a batch to fit the Windows command line.
use super::{begin_update_restart, quit::LIMIT, Request, UpdateRestartHandoff};
use gpui::App;
use okilum_shell_kit::{reader_history, reader_open_windows::clear_restart_windows};
use std::{
    cell::RefCell,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

// Older versions ignore this sibling of update-restart-windows.json.
const FILE: &str = "update-restart-requests.json";

#[derive(serde::Serialize, serde::Deserialize)]
struct Saved {
    no_history: bool,
    requests: Vec<Request>,
}

fn save(directory: &Path, requests: Vec<Request>) -> anyhow::Result<()> {
    let no_history = reader_history::recording_disabled();
    if requests.is_empty() && !no_history {
        return Ok(());
    }
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(
        &mut file,
        &Saved {
            no_history,
            requests,
        },
    )?;
    file.as_file().sync_all()?;
    file.persist_noclobber(directory.join(FILE))?;
    Ok(())
}

fn clear(directory: &Path) {
    if let Err(error) = fs::remove_file(directory.join(FILE)) {
        if error.kind() != std::io::ErrorKind::NotFound {
            diagnostic_error!("Cannot clear update requests: {error}");
        }
    }
}

#[cfg(any(windows, target_os = "macos", test))]
pub(super) fn take(directory: &Path) -> anyhow::Result<Vec<Request>> {
    let path = directory.join(FILE);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(error) => return Err(error.into()),
    };
    // First: a file that cannot be read would refuse every later `save`.
    fs::remove_file(path)?;
    let saved: Saved = serde_json::from_slice(&bytes)?;
    if saved.no_history {
        reader_history::disable_recording();
    }
    Ok(saved.requests)
}

#[cfg(any(windows, target_os = "macos", test))]
pub(super) fn resume(directory: &Path, reopen: &mut Vec<Request>) -> bool {
    match take(directory) {
        Ok(mut requests) => {
            let target = requests.iter().any(Request::has_target);
            requests.append(reopen);
            *reopen = requests;
            target
        }
        Err(error) => {
            diagnostic_error!("Cannot restore update requests: {error:#}");
            false
        }
    }
}

// One separator, two surrounding quotes and at most two UTF-16 units per
// encoded byte (including doubled backslashes before quotes). LIMIT leaves
// room for the helper's own options and paths. CreateProcess failure still
// returns the entire batch to the running owner.
fn quoted_bound(arg: &std::ffi::OsStr) -> usize {
    3 + 2 * arg.len()
}

pub fn velopack(
    cx: &mut App,
    directory: &Path,
    mut args: Vec<OsString>,
    arm: impl FnOnce(Vec<OsString>) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let handoff = begin_update_restart(cx);
    let requests = handoff.native_requests()?;
    if reader_history::recording_disabled() {
        args.push("--no-history".into());
    }
    let mut saved = false;
    if !requests.is_empty() {
        let extra = [
            OsString::from("--reopen"),
            serde_json::to_string(&requests)?.into(),
        ];
        if args
            .iter()
            .chain(&extra)
            .map(|arg| quoted_bound(arg))
            .sum::<usize>()
            <= LIMIT
        {
            args.extend(extra);
        } else {
            save(directory, requests)?;
            saved = true;
        }
    }
    arm(args).inspect_err(|_| {
        if saved {
            clear(directory);
        }
    })?;
    handoff.commit();
    Ok(())
}

thread_local! {
    // AppKit may refuse synchronously inside the continuation or later,
    // after Sparkle returned success. Both callbacks run on the main thread.
    static SPARKLE: RefCell<Option<(PathBuf, UpdateRestartHandoff)>> = const { RefCell::new(None) };
}

pub fn sparkle(
    cx: &mut App,
    directory: &Path,
    arm: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let handoff = begin_update_restart(cx);
    save(directory, handoff.native_requests()?)?;
    SPARKLE.set(Some((directory.to_owned(), handoff)));
    arm().inspect_err(|_| cancel_sparkle())
}

/// An empty retry notification (10) can precede successful termination.
/// Only an error, cancellation or refused quit returns the batch to GPUI.
pub fn sparkle_report(kind: i32, terminating: bool) {
    if matches!(kind, 2 | 7 | 16) && !terminating {
        cancel_sparkle();
    }
}

pub fn cancel_sparkle() {
    if let Some((directory, handoff)) = SPARKLE.take() {
        clear(&directory);
        clear_restart_windows(&directory);
        drop(handoff);
    }
}

pub fn finish_sparkle() {
    if let Some((_, handoff)) = SPARKLE.take() {
        handoff.commit();
    }
}
