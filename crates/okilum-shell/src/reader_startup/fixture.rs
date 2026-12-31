//! Fixture entry points for the startup and start-screen integration harness
//! (`tests/reader.rs` (`reader_startup`), #4047, epic #3241). Compiled only into the
//! `reader-test-support` library; `Startup` and `Entry` stay private to the app
//! and are reached through the narrow helpers below.
use super::*;
use gpui::{AnyWindowHandle, TestAppContext, VisualTestContext};

pub use okilum_shell_kit::reader_history::ReadingHistory;
pub use okilum_shell_kit::reader_recent_vaults::{Status, Unavailable, LIMIT};
pub use okilum_shell_kit::reader_sidebar::{LeftMode, State as SidebarState};
pub use okilum_shell_viewers::reader_open_intent::OpenIntent;
pub use okilum_shell_viewers::reader_startup_data::{
    history, recorded_slots, restorable_windows, restore_order, Listing,
};

pub const DIAGNOSTICS_LOG_FILE: &str = crate::reader_diagnostics::LOG_FILE;

pub fn test_init(cx: &mut App) {
    crate::reader_features::test_init(cx);
}

pub fn bind_keys(cx: &mut App) {
    crate::bind_keys(cx);
}

pub fn install_open(cx: &mut App) {
    reader_open::install(cx);
}

pub fn install_open_windows(state: PathBuf, cx: &mut App) {
    crate::reader_open_windows::install(state, cx);
}

/// Opens `note` in the Reader of `window`, as a link or the sidebar does.
pub fn navigate(window: AnyWindowHandle, note: &str, cx: &mut App) {
    let reader = reader_open::readers(cx)
        .into_iter()
        .find(|reader| reader.read(cx).reader_window == window)
        .expect("a Reader window");
    window
        .update(cx, |_, window, cx| {
            reader.update(cx, |reader, cx| reader.open_note(note, None, window, cx))
        })
        .unwrap();
}

/// Cancel in the progress line of the window that loads `root`.
pub fn cancel_loading(root: &Path, cx: &mut App) {
    let mut readers = reader_open::readers(cx).into_iter();
    let reader = readers.find(|reader| reader.read(cx).vault_root == root);
    reader.unwrap().update(cx, |r, cx| r.cancel_loading(cx));
}

/// Retry in the progress line of the window that failed to load `root`.
pub fn retry_loading(root: &Path, cx: &mut App) {
    let mut readers = reader_open::readers(cx).into_iter();
    let reader = readers.find(|reader| reader.read(cx).vault_root == root);
    let (reader, window) = reader
        .map(|r| (r.clone(), r.read(cx).reader_window))
        .unwrap();
    window
        .update(cx, |_, window, cx| {
            reader.update(cx, |r, cx| r.retry_loading(window, cx))
        })
        .unwrap();
}

/// Any event that saves the open windows.
pub fn record_open_windows(cx: &mut App) {
    crate::reader_open_windows::record_soon(cx);
}

pub fn quit_open_windows(cx: &mut App) {
    crate::reader_open_windows::quit(cx);
}

/// Closes ask for their folder only once the sender is dropped.
pub fn hold_close_checks(cx: &mut App) -> async_channel::Sender<()> {
    let (release, hold) = async_channel::bounded(1);
    cx.set_global(unopened::CloseCheckHold(hold));
    release
}

/// The windows an update restart reopens, and the restart with them.
pub struct UpdateRestart(Vec<crate::reader_update_restart::Window>);

impl UpdateRestart {
    pub fn capture(cx: &App) -> Self {
        Self(crate::reader_update_restart::capture(cx))
    }

    /// A window that did not say its note, as builds before #4384 hand it over.
    pub fn without_note(root: PathBuf) -> Self {
        let note = None;
        Self(vec![crate::reader_update_restart::Window::Vault {
            root,
            note,
        }])
    }

    /// One single-file window, such as a draft.
    pub fn quick(root: PathBuf, note: &str) -> Self {
        let note = Some(note.to_owned());
        Self(vec![crate::reader_update_restart::Window::Quick {
            root,
            note,
        }])
    }

    /// These windows and then those of `other`.
    pub fn and(mut self, other: Self) -> Self {
        self.0.extend(other.0);
        self
    }

    pub fn restore(self, state: PathBuf, cx: &mut App) {
        let opts = Opts {
            restart_windows: self.0,
            cache_base_override: Some(state.join("cache")),
            session_directory: Some(state),
            ..Default::default()
        };
        crate::reader_update_restart::restore(opts, cx).detach();
    }

    /// Hold the next `restore` until the returned sender is dropped (#4548).
    pub fn hold_next_restore(cx: &mut App) -> async_channel::Sender<()> {
        let (tx, rx) = async_channel::bounded(1);
        cx.set_global(crate::reader_update_restart::RestoreHold(Some(rx)));
        tx
    }
}

pub fn install_ui_state(state: &Path, cx: &mut App) {
    crate::reader_ui_state::install(state, cx);
}

pub fn set_test_session_directory(state: PathBuf, cx: &mut App) {
    cx.set_global(reader_history::TestSessionDirectory(state));
}

#[cfg(unix)]
pub fn set_test_trash_dir(trash: PathBuf, cx: &mut App) {
    cx.set_global(crate::reader_untitled::discard::TestTrashDir(trash));
}

pub fn create_untitled_draft(state: &Path) -> anyhow::Result<PathBuf> {
    crate::reader_untitled::create(state, None)
}

pub fn vault_name_shown(vault: &Path, cx: &App) -> String {
    crate::vault_name::shown(vault, cx)
}

pub fn launch_with_state(state: PathBuf, cache_base: Option<PathBuf>, cx: &mut App) {
    launch(
        Opts {
            session_directory: Some(state),
            cache_base_override: cache_base,
            ..Default::default()
        },
        cx,
    );
}

pub fn launch_with_explicit_override(
    state: PathBuf,
    cache_base: PathBuf,
    explicit_vault: Option<PathBuf>,
    cx: &mut App,
) {
    let base = Opts {
        session_directory: Some(state),
        cache_base_override: Some(cache_base),
        ..Default::default()
    };
    launch(base.clone(), cx);
    if let Some(vault) = explicit_vault {
        reader_open::finish_open(
            Ok(Opts {
                vault: Some(vault),
                note: Some("note.md".into()),
                ..base
            }),
            cx,
        );
    }
}

pub fn preload_and_launch(state: PathBuf, cache_base: PathBuf, cx: &mut TestAppContext) {
    let opts = Opts {
        session_directory: Some(state.clone()),
        cache_base_override: Some(cache_base),
        ..Default::default()
    };
    let preloaded = std::thread::spawn({
        let opts = opts.clone();
        move || {
            let data = preload(opts);
            assert!(
                data.fallback.is_none(),
                "start-screen check_all and draft scans are skipped when restoring windows"
            );
            data
        }
    });
    cx.update(|cx| {
        crate::reader_features::test_init(cx);
        reader_open::install(cx);
        cx.set_global(reader_history::TestSessionDirectory(state));
        launch_with_preloaded(opts, Some(preloaded), cx);
    });
}

pub fn show_empty_entry(cx: &mut App) {
    cx.set_global(Startup::default());
    show_entry(
        Vec::new(),
        EntryState {
            directory: None,
            ..Default::default()
        },
        cx,
    );
}

/// The check of the first window ends with a failure after it showed `note`.
pub fn fail_saved_window_late(root: PathBuf, note: &str, state: PathBuf, cx: &mut App) {
    let (handle, note) = (cx.windows()[0], Some(note.to_owned()));
    let base = Opts {
        session_directory: Some(state),
        ..Default::default()
    };
    let opts = Opts {
        saved: Some(((root.clone(), note.clone()), false)),
        vault: Some(root),
        note,
        ..base.clone()
    };
    cx.spawn(async move |cx| unopened::failed_late(handle, opts, base, cx).await)
        .detach();
}

pub fn install_launch_trace(state: PathBuf, cx: &mut App) {
    let trace = crate::reader_diagnostics::Trace::new(Some(state), None);
    cx.set_global(crate::reader_diagnostics::LaunchTrace(trace.clone()));
    trace.record_window_closes(cx);
}

pub fn supersede_entry(cx: &mut App) {
    supersede(cx);
}

#[cfg(target_os = "linux")]
pub fn set_startup_notice(messages: Vec<String>, cx: &mut App) {
    cx.set_global(crate::reader_sync_conflicts::StartupNotice(messages));
}

#[cfg(target_os = "linux")]
pub fn startup_notice_is_empty(cx: &App) -> bool {
    cx.global::<crate::reader_sync_conflicts::StartupNotice>()
        .0
        .is_empty()
}

pub fn trigger_new_file(cx: &mut App) {
    new_file(cx);
}

pub struct ReaderSnapshot {
    pub vault_root: PathBuf,
    pub current_rel: String,
    pub single_file: bool,
    pub document_ready: bool,
    /// The vault's Пульт is the open view (#4148).
    pub vault_dashboard: bool,
    /// The inline notice under the title bar, if any.
    pub link_notice: Option<String>,
    pub inventory_scanned: bool,
    /// The finished load's status line; "Ready" when it succeeded.
    pub load_phase: Option<String>,
    /// Current or pending scroll item index (0 = top of note).
    pub place_item: usize,
}

/// An `okilum://dashboard` link still waits for a vault window (#4148).
pub fn dashboard_link_pending(cx: &App) -> bool {
    cx.try_global::<reader_open::PendingDashboardLink>()
        .is_some_and(|pending| pending.0)
}

/// Every window's title, start screen and error windows included.
pub fn window_titles(cx: &mut App) -> Vec<String> {
    cx.windows()
        .into_iter()
        .map(|handle| {
            handle
                .update(cx, |_, window, _| window.window_title())
                .unwrap_or_default()
        })
        .collect()
}

pub fn reader_snapshots(cx: &App) -> Vec<ReaderSnapshot> {
    reader_open::readers(cx)
        .into_iter()
        .map(|reader| {
            let reader = reader.read(cx);
            ReaderSnapshot {
                vault_root: reader.vault_root.clone(),
                current_rel: reader.pane.current_rel.clone(),
                single_file: reader.single_file,
                document_ready: reader.document_ready(),
                vault_dashboard: reader.project_navigation.t3.viewing_vault_dashboard(),
                link_notice: reader
                    .link_notice
                    .as_ref()
                    .map(|notice| notice.text.clone()),
                inventory_scanned: reader.vault.inventory_scanned,
                load_phase: (reader.loading.as_ref())
                    .filter(|load| !load.active)
                    .map(|load| load.phase.clone()),
                place_item: reader
                    .pane
                    .navigation
                    .pending_landing
                    .map(|pos| pos.item)
                    .unwrap_or_else(|| reader.pane.place(cx).item),
            }
        })
        .collect()
}

#[derive(Clone)]
pub struct StartupEntry {
    entity: Entity<Entry>,
    window: AnyWindowHandle,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryRow {
    Vault(PathBuf),
    Draft(PathBuf),
}

impl From<Row> for EntryRow {
    fn from(row: Row) -> Self {
        match row {
            Row::Vault(path) => Self::Vault(path),
            Row::Draft(path) => Self::Draft(path),
        }
    }
}

impl StartupEntry {
    pub fn current(cx: &mut TestAppContext) -> Self {
        cx.update(|cx| {
            let window = cx
                .global::<Startup>()
                .entry
                .expect("the start screen is up");
            let entity = window
                .downcast::<Root>()
                .unwrap()
                .read(cx)
                .unwrap()
                .view()
                .clone()
                .downcast::<Entry>()
                .unwrap();
            Self { entity, window }
        })
    }

    pub fn window(&self) -> AnyWindowHandle {
        self.window
    }

    pub fn has_notice(&self, cx: &TestAppContext) -> bool {
        self.entity
            .read_with(cx, |entry, _| entry.state.notice.is_some())
    }

    pub fn status_reason(&self, root: &Path, cx: &TestAppContext) -> Option<String> {
        self.entity.read_with(cx, |entry, _| {
            entry.state.status.get(root).and_then(Status::reason)
        })
    }

    pub fn unavailable(&self, root: &Path, cx: &TestAppContext) -> Option<Unavailable> {
        self.entity
            .read_with(cx, |entry, _| entry.state.unavailable(root).cloned())
    }

    pub fn roots(&self, cx: &TestAppContext) -> Vec<PathBuf> {
        self.entity.read_with(cx, |entry, _| entry.roots.clone())
    }

    pub fn shown(&self, cx: &TestAppContext) -> Vec<PathBuf> {
        self.entity.read_with(cx, |entry, _| entry.shown().to_vec())
    }

    pub fn selected(&self, cx: &TestAppContext) -> usize {
        self.entity.read_with(cx, |entry, _| entry.view.selected)
    }

    pub fn opening(&self, cx: &TestAppContext) -> Option<EntryRow> {
        self.entity.read_with(cx, |entry, _| {
            entry.view.opening.clone().map(EntryRow::from)
        })
    }

    pub fn rows(&self, cx: &TestAppContext) -> Vec<EntryRow> {
        self.entity.read_with(cx, |entry, cx| {
            entry.rows(cx).into_iter().map(EntryRow::from).collect()
        })
    }

    pub fn draft_labels(&self, visual: &VisualTestContext) -> Vec<String> {
        self.entity.read_with(visual, |entry, _| {
            entry
                .state
                .listing
                .drafts
                .iter()
                .map(|draft| draft.label.clone())
                .collect()
        })
    }

    pub fn open(&self, root: PathBuf, cx: &mut TestAppContext) {
        self.entity.update(cx, |entry, cx| entry.open(root, cx));
    }

    pub fn remove(&self, root: PathBuf, cx: &mut TestAppContext) {
        self.entity.update(cx, |entry, cx| entry.remove(root, cx));
    }

    pub fn clear(&self, cx: &mut TestAppContext) {
        self.entity.update(cx, |entry, cx| entry.clear(cx));
    }

    pub fn set_query(&self, query: String, cx: &mut TestAppContext) {
        self.entity
            .update(cx, |entry, cx| entry.set_query(query, cx));
    }

    pub fn open_nth(&self, nth: usize, cx: &mut TestAppContext) {
        let entity = self.entity.clone();
        self.window
            .update(cx, |_, window, cx| {
                entity.update(cx, |entry, cx| entry.open_nth(nth, window, cx))
            })
            .unwrap();
    }

    pub fn confirm_discard(&self, file: PathBuf, cx: &mut TestAppContext) {
        let entity = self.entity.clone();
        self.window
            .update(cx, |_, window, cx| {
                entity.update(cx, |entry, cx| entry.confirm_discard(file, window, cx));
            })
            .unwrap();
    }

    pub fn confirm_discard_in(&self, file: PathBuf, visual: &mut VisualTestContext) {
        self.entity.update_in(visual, |entry, window, cx| {
            entry.confirm_discard(file, window, cx);
        });
    }
}
