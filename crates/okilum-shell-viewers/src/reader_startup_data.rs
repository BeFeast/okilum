//! Startup history loading, session window reconciliation, and start-screen
//! data models below the okilum app crate (epic #3241). Nothing here knows
//! `Reader`.
use crate::reader_open_intent::OpenIntent;
use gpui::*;
use okilum_shell_kit::{
    reader_history, reader_open_windows,
    reader_recent_vaults::{self, Status, Unavailable},
    reader_sidebar::{self, cutover::Cutover},
    reader_ui_state, vault_name,
};
use okilum_shell_platform::{diagnostic_trace::Trace, reader_untitled};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// The last vault, and whether it can be reopened.
pub type Restore = (PathBuf, anyhow::Result<OpenIntent>);

/// The vault's `start.note`, only while the sidebar state still holds the
/// `left_mode: now` of a version whose Now was a sidebar view. Selecting Now
/// no longer writes that value and selecting Tree replaces it (#4362).
pub fn now_start_note(directory: &Path, root: &Path) -> Option<String> {
    let saved = reader_sidebar::State::load(&reader_sidebar::State::path(directory, root));
    if saved.now_enabled() && saved.left_mode == reader_sidebar::LeftMode::Now {
        return okilum_core::vault_descriptor::start_note(root);
    }
    None
}

pub fn known_roots(directory: Option<&Path>, startup: bool) -> Vec<PathBuf> {
    let Some(directory) = directory else {
        return Vec::new();
    };
    let mut roots = reader_recent_vaults::cutover_history_roots(directory, startup);
    roots.extend(
        reader_open_windows::load_session_windows(directory)
            .into_iter()
            .filter(|(_, single)| !single)
            .map(|((root, _), _)| root),
    );
    roots
}

pub struct FallbackData {
    pub history: anyhow::Result<(PathBuf, Vec<PathBuf>, Option<Restore>)>,
    pub names: Vec<(PathBuf, String)>,
    pub status: Vec<(PathBuf, Status)>,
    pub sync_names: Vec<(PathBuf, String)>,
    pub listing: Listing,
}

/// Startup history and restorable windows loaded off the main thread so disk
/// I/O overlaps with platform initialization. Saved target validation runs
/// after the front window is visible (#3807).
pub struct Preloaded {
    pub directory: Option<PathBuf>,
    pub restorable: Vec<(reader_open_windows::Window, bool)>,
    /// Why `restorable` is empty although a window list was saved (#4240).
    pub unknown: Option<reader_open_windows::Unknown>,
    pub sync_names: Vec<(PathBuf, String)>,
    pub fallback: Option<FallbackData>,
}

/// Test seam: how long the fallback takes, as with a vault on a dead share.
#[cfg(any(test, feature = "test-support"))]
pub static FALLBACK_DELAY_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn load_fallback_data(
    directory: anyhow::Result<PathBuf>,
    read_sync_names: impl Fn(&Path) -> Vec<(PathBuf, String)>,
) -> FallbackData {
    #[cfg(any(test, feature = "test-support"))]
    std::thread::sleep(std::time::Duration::from_millis(
        FALLBACK_DELAY_MS.load(std::sync::atomic::Ordering::SeqCst),
    ));
    if let Ok(directory) = &directory {
        reader_recent_vaults::prune_user_history(directory);
    }
    let history = history(directory);
    let listing = history
        .as_ref()
        .map(|(dir, _, _)| Listing::read(dir))
        .unwrap_or_default();
    // Why a listed vault cannot be opened (#1368, #3208), each folder on its
    // own thread with a deadline: a dead share must not hold up start screen.
    let status: Vec<(PathBuf, Status)> = history
        .as_ref()
        .map(|(_, roots, restore)| {
            let mut checked: Vec<PathBuf> = roots
                .iter()
                .take(2 * reader_recent_vaults::LIMIT)
                .cloned()
                .collect();
            if let Some((last, Err(_))) = restore {
                if !checked.contains(last) {
                    checked.push(last.clone());
                }
            }
            reader_recent_vaults::check_all(
                &checked,
                &listing.network,
                reader_recent_vaults::CHECK_PATIENCE,
            )
        })
        .unwrap_or_default();
    let names = history
        .as_ref()
        .map(|(_, roots, _)| {
            roots
                .iter()
                .filter(|root| {
                    !status
                        .iter()
                        .any(|(c, s)| c == *root && s.unavailable().is_some())
                })
                .filter_map(|root| vault_name::read(root).map(|name| (root.clone(), name)))
                .collect()
        })
        .unwrap_or_default();
    let sync_names = history
        .as_ref()
        .map(|(profile, _, _)| read_sync_names(profile))
        .unwrap_or_default();
    FallbackData {
        history,
        names,
        status,
        sync_names,
        listing,
    }
}

pub fn load_startup_data(
    directory: Option<PathBuf>,
    diagnostics: Option<Trace>,
    read_sync_names: impl Fn(&Path) -> Vec<(PathBuf, String)>,
) -> Preloaded {
    let _phase = diagnostics
        .as_ref()
        .map(|trace| trace.phase("startup_history_and_root_validation"));
    let directory = directory
        .map(Ok)
        .unwrap_or_else(reader_history::state_directory);
    let selection_phase = diagnostics
        .as_ref()
        .map(|trace| trace.phase("startup_saved_window_selection"));
    let (restorable, unknown) = match directory.as_deref() {
        Ok(dir) => match reader_open_windows::read_session_windows(dir) {
            Ok(windows) => (restorable_windows(dir, windows), None),
            Err(unknown) => (Vec::new(), Some(unknown)),
        },
        Err(_) => (Vec::new(), None),
    };
    drop(selection_phase);
    // Defer start-screen `check_all` (1.5 s timeout) and draft scans when restoring windows.
    if restorable.is_empty() {
        return Preloaded {
            directory: None,
            restorable,
            unknown,
            sync_names: Vec::new(),
            fallback: Some(load_fallback_data(directory, read_sync_names)),
        };
    }
    let sync_names = directory
        .as_deref()
        .map(read_sync_names)
        .unwrap_or_default();
    Preloaded {
        directory: directory.ok(),
        restorable,
        unknown,
        sync_names,
        fallback: None,
    }
}

/// The last vault or quick viewer to reopen, and the vaults the start screen lists.
pub fn history(
    directory: anyhow::Result<PathBuf>,
) -> anyhow::Result<(PathBuf, Vec<PathBuf>, Option<Restore>)> {
    let directory = directory?;
    let (last, _) = reader_history::ReadingHistory::startup_roots(&directory)?;
    // Folders opened as vaults, newest first (#3208). A folder that only held
    // a file opened on its own, or a folder view, was never chosen as a vault.
    let roots = reader_history::ReadingHistory::known_vault_roots(&directory)?;
    // The caller tries the saved window set first. An explicit file/folder
    // delivery supersedes this entire path; a default never redirects it.
    let last = reader_history::ReadingHistory::default_vault(&directory)?.or(last);
    let restore = last.map(|root| {
        let intent = match reader_history::ReadingHistory::quick_document(&directory, &root) {
            // A folder view (#3098): the folder again, still not a vault.
            Ok(Some(note)) if note.is_empty() && root.is_dir() => Ok(OpenIntent {
                root: root.clone(),
                single_file: true,
                note: None,
                created_note: false,
            }),
            Ok(Some(note)) if note.is_empty() => Err(anyhow::anyhow!(
                "The last folder view is missing or inaccessible"
            )),
            // The recorded root is the folder the window was opened with; a
            // document in a subfolder keeps it (#3124). Not a vault either way.
            Ok(Some(note))
                if matches!(root.join(&note).try_exists(), Ok(false)) && root.is_dir() =>
            {
                Ok(OpenIntent {
                    root: root.clone(),
                    single_file: true,
                    note: None,
                    created_note: false,
                })
            }
            Ok(Some(note)) => {
                OpenIntent::validate(&root.join(note), Some(&root), None).map(|intent| OpenIntent {
                    single_file: true,
                    ..intent
                })
            }
            Ok(None) => {
                let mapped = Cutover::from_archive(&root, &roots).and_then(|cutover| {
                    let old =
                        reader_history::ReadingHistory::last_document(&directory, &root).ok()??;
                    let target = cutover.target(&old)?;
                    Some((cutover.grove, target))
                });
                match mapped {
                    Some((grove, target)) => {
                        let note = now_start_note(&directory, &grove).unwrap_or(target);
                        OpenIntent::validate(&grove.join(note), Some(&grove), None)
                    }
                    None => OpenIntent::validate(&root, Some(&root), None),
                }
            }
            Err(error) => Err(error),
        };
        (root, intent)
    });
    Ok((directory, roots, restore))
}

/// Reconcile all saved windows of one vault against the same move evidence.
pub fn restorable_windows(
    directory: &Path,
    windows: Vec<(reader_open_windows::Window, bool)>,
) -> Vec<(reader_open_windows::Window, bool)> {
    let mut counts = BTreeMap::new();
    for ((root, _), _) in &windows {
        *counts.entry(root.clone()).or_insert(0) += 1;
    }
    // A lone vault window uses the document captured with its layout. The
    // window list can lag a note change. Siblings retain their separate notes.
    let mut notes = reader_ui_state::persisted_notes(directory);
    notes.retain(|root, _| counts.get(root) == Some(&1));
    let windows: Vec<_> = windows
        .into_iter()
        .map(|((root, note), single_file)| {
            let saved = if single_file {
                None
            } else {
                notes.get(&root).cloned()
            };
            ((root, saved.or(note)), single_file)
        })
        .collect();
    let mut paths = BTreeMap::<PathBuf, Vec<String>>::new();
    for ((root, note), single_file) in &windows {
        if let Some(note) = note.as_ref().filter(|_| !single_file) {
            paths.entry(root.clone()).or_default().push(note.clone());
        }
    }
    let roots = known_roots(Some(directory), true);
    let cutovers: BTreeMap<_, _> = paths
        .keys()
        .filter_map(|root| Some((root.clone(), Cutover::from_archive(root, &roots)?)))
        .collect();
    let plans: BTreeMap<_, _> = paths
        .into_iter()
        .map(|(root, saved)| {
            let plan = reader_sidebar::moves::resolve_startup_selection(&root, directory, saved);
            (root, plan)
        })
        .collect();
    windows
        .into_iter()
        .map(|((root, note), single_file)| {
            if !single_file {
                if let Some((cutover, target)) = cutovers
                    .get(&root)
                    .and_then(|cutover| Some((cutover, cutover.target(note.as_deref()?)?)))
                {
                    let note = now_start_note(directory, &cutover.grove).unwrap_or(target);
                    return ((cutover.grove.clone(), Some(note)), false);
                }
            }
            let start = (!single_file && !notes.contains_key(&root))
                .then(|| now_start_note(directory, &root))
                .flatten();
            let note = start.or_else(|| {
                note.and_then(|note| {
                    if let Some(target) = plans.get(&root).and_then(|plan| plan.target(&note)) {
                        return Some(target.to_owned());
                    }
                    // Unless the whole folder is away: it may come back (#4346).
                    if root.join(&note).is_file() || std::fs::read_dir(&root).is_err() {
                        Some(note)
                    } else {
                        // Keep the window in its original mode with no selected file.
                        (!single_file).then(String::new)
                    }
                })
            });
            ((root, note), single_file)
        })
        .collect()
}

/// The order windows reopen in: the front one (recorded last) first, then the
/// others in their recorded order.
pub fn restore_order<T>(mut windows: Vec<T>) -> Vec<T> {
    if let Some(front) = windows.pop() {
        windows.insert(0, front);
    }
    windows
}

/// Each recorded window's frame slot: windows of one folder share a frame key
/// and are numbered in recorded order, the order they opened in before.
pub fn recorded_slots(windows: &[(reader_open_windows::Window, bool)]) -> Vec<usize> {
    windows
        .iter()
        .enumerate()
        .map(|(index, ((root, _), _))| {
            windows[..index]
                .iter()
                .filter(|((other, _), _)| other == root)
                .count()
        })
        .collect()
}

/// A vault on the start screen: its name (display name, else folder) and
/// where it is, as every other place names a vault (#1364).
pub fn recent_label(root: &Path, cx: &App) -> String {
    format!(
        "{} — {}",
        vault_name::shown(root, cx),
        okilum_core::vault::display_path(root)
    )
}

/// A notice the start screen shows above its list: the history could not be
/// read, a window that is not on the list did not reopen, or the list could
/// not be updated. A listed vault's problem is shown on its own row (#3208).
#[derive(Clone, Debug)]
pub struct Notice {
    pub text: String,
    pub root: Option<PathBuf>,
}

impl Notice {
    pub fn unopened(root: &Path, reason: Option<String>, cx: &App) -> Self {
        let name = vault_name::shown(root, cx);
        let reason = reason.unwrap_or_else(|| "it can’t be opened right now".into());
        Self {
            text: format!("Couldn’t reopen “{name}”: {reason}."),
            root: Some(root.to_path_buf()),
        }
    }
}

/// A quiet notice in the front window naming the vaults that did not reopen.
pub fn skipped_message(skipped: &[PathBuf], cx: &App) -> String {
    let names: Vec<_> = (skipped.iter())
        .map(|root| vault_name::shown(root, cx))
        .collect();
    let names = names.join(", ");
    format!("Couldn’t reopen {names}: the folder is missing or can’t be read.")
}

/// What the start screen lists besides the vault roots, read off the UI
/// thread with the history (#3208).
#[derive(Clone, Debug, Default)]
pub struct Listing {
    /// Unsaved untitled drafts, newest first (#1528).
    pub drafts: Vec<reader_untitled::Listed>,
    pub archived_drafts: Vec<reader_untitled::Listed>,
    /// When each vault was last opened (seconds since the epoch).
    pub last_opened: HashMap<PathBuf, u64>,
    pub default_root: Option<PathBuf>,
    /// Vaults last seen on a network volume.
    pub network: BTreeSet<PathBuf>,
}

impl Listing {
    pub fn read(directory: &Path) -> Self {
        let vaults = reader_history::ReadingHistory::known_vaults(directory).unwrap_or_default();
        Self {
            drafts: reader_untitled::list(directory),
            archived_drafts: reader_untitled::archive::list_archived(directory),
            last_opened: vaults
                .iter()
                .filter_map(|vault| vault.last_opened.map(|at| (vault.root.clone(), at)))
                .collect(),
            default_root: vaults
                .iter()
                .find(|vault| vault.is_default)
                .map(|vault| vault.root.clone()),
            network: reader_history::ReadingHistory::network_roots(directory).unwrap_or_default(),
        }
    }
}

/// Start screen state besides the vault list.
#[derive(Default)]
pub struct EntryState {
    /// The Reader state the list comes from; removing a vault writes there.
    pub directory: Option<PathBuf>,
    /// Whether each checked vault opens, and why not (#3208).
    pub status: HashMap<PathBuf, Status>,
    pub notice: Option<Notice>,
    pub listing: Listing,
}

impl EntryState {
    pub fn unavailable(&self, root: &Path) -> Option<&Unavailable> {
        self.status.get(root).and_then(Status::unavailable)
    }
}

/// The start window's smallest size: the narrow layout goes down to here.
pub fn entry_min_size() -> Size<Pixels> {
    size(px(400.), px(420.))
}
