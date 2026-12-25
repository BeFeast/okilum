//! Everything Okilum creates on this machine outside the user's vaults, and its
//! removal on uninstall (#974). The inventory is docs/uninstall.md; the source
//! gate test below fails when code computes a new base directory that the
//! inventory and `roots()` do not know about.
// Windows runs the purge from the Velopack hook, Linux from
// `okilum --uninstall-data`, macOS from Settings → About → Uninstall Okilum….
#[cfg(any(windows, all(feature = "reader-test-support", not(test))))]
use okilum_shell_platform::path_resolution::resolve_final;
use okilum_shell_platform::path_resolution::{inside, resolved_forms};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;

#[cfg(target_os = "macos")]
use okilum_shell_kit::macos_cli;

#[cfg(not(windows))]
use okilum_shell_platform::app_footprint_purge::recorded_vaults;
#[cfg(target_os = "linux")]
use okilum_shell_platform::app_footprint_purge::NOTICE_ALL;
#[cfg(any(
    not(target_os = "linux"),
    all(feature = "reader-test-support", not(test))
))]
use okilum_shell_platform::app_footprint_purge::NOTICE_DIALOG;
#[cfg(any(windows, all(feature = "reader-test-support", not(test))))]
use okilum_shell_platform::app_footprint_purge::{is_journal, KeptDraft};
use okilum_shell_platform::app_footprint_purge::{
    kept_drafts_notice, purge_planned_with_after_purge, search_sessions, DraftGuard, Plan, Report,
    IGNORE_CASE,
};

/// Every directory the app owns, from the same functions that decide where it
/// writes. A root that holds a recorded vault is never removed.
pub(crate) fn roots() -> Vec<PathBuf> {
    let mut roots = BTreeSet::new();
    if let Ok(state) = crate::reader_history::state_directory() {
        roots.insert(state);
    }
    if let Some(config) = crate::reader_layout::config_base() {
        roots.insert(config.join("okilum"));
    }
    if let Ok(cache) = crate::reader_open::cache_base() {
        roots.insert(cache.join("okilum"));
    }
    // Brain profiles and outboxes always use XDG config, also on macOS.
    #[cfg(unix)]
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        roots.insert(config.join("okilum"));
    }
    roots.into_iter().filter(|p| p.is_absolute()).collect()
}

/// Relocate ordinary AppImage launches before any instance/update transaction.
/// An in-flight update must acknowledge its original target first; its next
/// ordinary launch performs migration. CLI/QA routes never reach this function.
#[cfg(target_os = "linux")]
pub(crate) fn enter_managed_appimage(refused: Option<okilum_appimage::Refusal>) {
    #[cfg(feature = "appimage-acceptance-harness")]
    if crate::appimage_acceptance::active() {
        return;
    }
    // An unpacked build started by a pre-#3910-F1 `okilum-launch` has APPDIR
    // but no APPIMAGE. Refresh that launcher so the next launch exports
    // APPIMAGE; this process continues unchanged (#3910 F5).
    if std::env::var_os("APPIMAGE").is_none() {
        if let (Some(appdir), Ok(exe)) = (std::env::var_os("APPDIR"), std::env::current_exe()) {
            if let Err(error) = okilum_appimage::installation::refresh_launcher_for_unpacked_runtime(
                Path::new(&appdir),
                &exe,
            ) {
                diagnostic_error!("AppImage launcher refresh: {error:#}");
            }
        }
        return;
    }
    if std::env::var_os("OKILUM_APPIMAGE_UPDATE_RECEIPT").is_some() {
        return;
    }
    let (Some(home), Some(source)) = (std::env::var_os("HOME"), std::env::var_os("APPIMAGE"))
    else {
        return;
    };
    let build = env!("OKILUM_BUILD_VERSION").parse().unwrap_or(0);
    let source = PathBuf::from(source);
    match okilum_appimage::enter_managed(Path::new(&home), &source, build, refused) {
        okilum_appimage::EnterManaged::Continue(message) => {
            if let Some(message) = message {
                diagnostic_error!("{message}");
            }
            let _ = PENDING_UNPACK.set((PathBuf::from(home), source, build));
        }
        okilum_appimage::EnterManaged::Exit { code, message } => {
            diagnostic_error!("{message}");
            std::process::exit(code);
        }
    }
}

/// The ordinary managed start that may still need its unpacked tree (#4018).
#[cfg(target_os = "linux")]
static PENDING_UNPACK: std::sync::OnceLock<(PathBuf, PathBuf, u64)> = std::sync::OnceLock::new();

/// Unpack the managed AppImage on a background thread once the first window
/// has drawn its first frame, never during startup (#4018). The primary
/// instance calls this; receipt and unpacked starts have nothing pending
/// or publish nothing.
#[cfg(target_os = "linux")]
pub(crate) fn publish_unpacked_after_first_frame(cx: &mut gpui::App) {
    let Some((home, source, build)) = PENDING_UNPACK.get().cloned() else {
        return;
    };
    let (frame_ready, first_frame) = async_channel::bounded(1);
    let windows = cx.observe_new::<gpui_component::Root>(move |_, window, _| {
        if let Some(window) = window {
            let frame_ready = frame_ready.clone();
            window.on_next_frame(move |_, _| {
                let _ = frame_ready.try_send(());
            });
        }
    });
    // GPUI runs on_next_frame callbacks before presenting the frame; the
    // main executor resumes this after the frame callback has returned.
    cx.spawn(async move |_| {
        if first_frame.recv().await.is_err() {
            return;
        }
        drop(windows);
        let _ = std::thread::Builder::new()
            .name("appimage-unpack".into())
            .spawn(move || {
                match okilum_appimage::installation::publish_managed_unpacked(&home, &source, build)
                {
                    Ok(Some(tree)) => {
                        diagnostic_error!("AppImage unpacked to {}", tree.display())
                    }
                    Ok(None) => {}
                    Err(error) => diagnostic_error!("AppImage unpack: {error:#}"),
                }
            });
    })
    .detach();
}

/// Ordinary Linux AppImage startup only; CLI commands and acceptance fixtures
/// return before reaching this hook. The primary instance owns the background job.
#[cfg(target_os = "linux")]
pub(crate) fn install_appimage_desktop() {
    if crate::linux_sprint::enabled() {
        return; // The Sprint installer owns only okilum-sprint.desktop.
    }
    #[cfg(feature = "appimage-acceptance-harness")]
    if crate::appimage_acceptance::active() {
        return;
    }
    let Some(image) = std::env::var_os("APPIMAGE").map(PathBuf::from) else {
        return;
    };
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("appimage-desktop".into())
        .spawn(
            move || match okilum_appimage::desktop::install_if_changed(&home, &image) {
                Ok(true) => okilum_appimage::desktop::refresh_caches(&home),
                Ok(false) => {}
                Err(error) => diagnostic_error!("AppImage desktop integration: {error:#}"),
            },
        );
}

#[cfg(target_os = "linux")]
fn desktop_payload(home: &Path) -> Vec<PathBuf> {
    okilum_appimage::desktop::paths(home)
        .map(|(desktop, icon)| {
            let mut paths = vec![desktop, icon];
            if let Ok(launcher) = okilum_appimage::desktop::launcher(home) {
                paths.push(launcher);
            }
            if let Ok((image, command)) = okilum_appimage::installation::paths(home) {
                paths.extend([image, command]);
            }
            paths
        })
        .unwrap_or_default()
        .into_iter()
        .filter(|path| path.symlink_metadata().is_ok())
        .collect()
}

#[cfg(target_os = "linux")]
fn apply_appimage_uninstall(
    home: &Path,
    prepared: anyhow::Result<okilum_appimage::installation::PreparedUninstall>,
    report: &mut Report,
) {
    let before = desktop_payload(home);
    let result = prepared.and_then(|prepared| prepared.finish());
    for path in before {
        if path.symlink_metadata().is_err() {
            report.removed.push(path);
        } else if let Err(error) = &result {
            report.failed.push((path, error.to_string()));
        }
    }
    okilum_appimage::desktop::refresh_caches(home);
}

#[cfg(all(feature = "reader-test-support", not(test), target_os = "linux"))]
fn remove_appimage_desktop(home: &Path, report: &mut Report) {
    apply_appimage_uninstall(
        home,
        okilum_appimage::installation::PreparedUninstall::prepare(home),
        report,
    );
}

/// What is removed after the purge, outside its plan: on macOS the post-quit
/// cleanup's Library folders (`MACOS_CLEANUP`), on Windows Velopack's
/// install folder. Exports may not go there.
#[cfg(any(
    test,
    feature = "reader-test-support",
    not(any(target_os = "macos", windows))
))]
fn after_purge_targets() -> Vec<PathBuf> {
    Vec::new()
}
#[cfg(all(not(any(test, feature = "reader-test-support")), target_os = "macos"))]
fn after_purge_targets() -> Vec<PathBuf> {
    let Some(library) = std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library"))
    else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    for folder in [
        "Preferences",
        "Saved Application State",
        "HTTPStorages",
        "Caches",
        "WebKit",
    ] {
        for entry in std::fs::read_dir(library.join(folder))
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if name.starts_with("com.befeast.okilum") {
                targets.push(entry.path());
            }
        }
    }
    targets
}
#[cfg(all(not(any(test, feature = "reader-test-support")), windows))]
fn after_purge_targets() -> Vec<PathBuf> {
    // Velopack 1.2.161 `uninstall`: the install root's contents and
    // `%TEMP%\velopack_<id>` are removed after the hook.
    let mut targets = vec![std::env::temp_dir().join("velopack_BeFeast.Okilum")];
    targets.extend(windows::install_root().ok());
    targets
}

/// Remove `roots` and stale search sessions in `temp`, keeping vaults.
// Linux `--uninstall-data`; macOS and the Windows hook use `purge_planned`.
#[cfg_attr(
    all(
        any(target_os = "macos", windows),
        not(all(feature = "reader-test-support", not(test)))
    ),
    allow(dead_code)
)]
pub(crate) fn purge(
    roots: &[PathBuf],
    state: Option<&Path>,
    temp: &Path,
    documents: &Path,
) -> Report {
    purge_planned(&Plan::remove_all(roots), state, temp, documents)
}

/// Run a `Plan`: remove roots and stale search sessions in `temp`, keeping
/// vaults and the plan's kept paths.
pub(crate) fn purge_planned(
    plan: &Plan,
    state: Option<&Path>,
    temp: &Path,
    documents: &Path,
) -> Report {
    purge_planned_with_after_purge(plan, state, temp, documents, after_purge_targets)
}
/// A crashed or killed run leaves its search session behind (~100 MB each).
/// Sweep the ones older than a day at startup; a live session is recent.
pub(crate) fn sweep_stale_search_sessions() {
    let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(24 * 60 * 60);
    // A state folder placed inside a session (an override) is never swept
    // with it: it may hold kept drafts (#3307).
    // Neither is the drafts folder, wherever it is linked to.
    let held = crate::reader_history::state_directory().ok().map(|state| {
        let guard = DraftGuard::of(&state);
        resolved_forms(&state)
            .filter(|_| !guard.unresolved)
            .map(|mut forms| {
                forms.extend(guard.protected);
                forms
            })
    });
    for session in search_sessions(&std::env::temp_dir()) {
        let holds_state = match (&held, resolved_forms(&session)) {
            (None, _) => false,
            (Some(Some(held)), Some(session)) => held
                .iter()
                .any(|s| session.iter().any(|f| inside(s, f, IGNORE_CASE))),
            _ => true,
        };
        if holds_state {
            continue;
        }
        let stale = std::fs::metadata(&session)
            .and_then(|m| m.modified())
            .is_ok_and(|modified| modified < cutoff);
        if stale {
            let _ = std::fs::remove_dir_all(&session);
        }
    }
}

/// Velopack's before-uninstall hook: everything Okilum created for this user.
#[cfg(windows)]
pub(crate) fn uninstall() {
    // Leave room for Velopack to regain control even if a diagnostic sink stalls.
    let _ = okilum_shell_platform::windows_uninstall::hook_step(
        "callback",
        std::time::Duration::from_secs(58),
        || {
            if let Err(error) = okilum_shell_platform::windows_cli_path::uninstall() {
                diagnostic_error!("Okilum CLI PATH cleanup: {error}");
            }
            match windows_hook(&windows::Installed) {
                Ok(report) => diagnostic_error!("Okilum uninstall: {report:?}"),
                Err(error) => diagnostic_error!("Okilum uninstall cleanup incomplete: {error:#}"),
            }
        },
    );
}

#[cfg(any(windows, all(feature = "reader-test-support", not(test))))]
use okilum_shell_platform::windows_uninstall::HookHost;
#[cfg(windows)]
use okilum_shell_platform::windows_uninstall::{windows_hook, Launch};

#[cfg(any(windows, all(feature = "reader-test-support", not(test))))]
pub trait WindowsHost: HookHost<Plan = Plan, Report = Report> {
    fn roots(&self) -> Vec<PathBuf>;
    fn sync_state_directory(&self) -> anyhow::Result<PathBuf>;
    fn stop_sync(&self) -> anyhow::Result<()>;
}

/// Resolve the retained data before requesting the authenticated Sync stop.
#[cfg(any(windows, all(feature = "reader-test-support", not(test))))]
fn windows_retention_plan(host: &impl WindowsHost) -> anyhow::Result<Plan> {
    use anyhow::Context as _;
    let sync = host.sync_state_directory()?;
    let direct = sync
        .parent()
        .context("Sync state parent unavailable")?
        .join("SyncDirect");
    Plan::keeping(&host.roots(), &[sync, direct])
}

#[cfg(any(windows, all(feature = "reader-test-support", not(test))))]
fn stop_windows_sync(host: &impl WindowsHost) -> anyhow::Result<()> {
    use anyhow::Context as _;
    if !host.isolated_profile() {
        host.stop_sync()
            .context("Okilum could not stop and unregister Sync")?;
    }
    Ok(())
}

/// Velopack removes the install root after the hook, outside Okilum's plan.
#[cfg(any(windows, all(feature = "reader-test-support", not(test))))]
fn preflight_windows_uninstall(host: &impl WindowsHost, update: &Path) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let plan = windows_retention_plan(host)?;
    let state = host
        .state_directory()
        .context("Reader state is unavailable")?;
    let drafts = DraftGuard::of(&state);
    anyhow::ensure!(
        !drafts.unresolved,
        "Could not resolve the unsaved drafts folder."
    );
    okilum_shell_platform::windows_uninstall::ensure_retained_outside_install(
        update,
        plan.keep.iter().chain(&drafts.protected),
    )?;
    stop_windows_sync(host)
}

/// When the hook kept app data: the journals that stay, read-only.
#[cfg(any(windows, all(feature = "reader-test-support", not(test))))]
fn drafts_stay_notice(drafts: &[PathBuf]) -> Option<String> {
    let folder = drafts.iter().find(|folder| folder.is_dir())?;
    let mut report = Report::default();
    for entry in std::fs::read_dir(folder).ok()?.flatten() {
        let path = entry.path();
        if is_journal(&path) {
            let note = std::fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .and_then(|value| value["path"].as_str().map(PathBuf::from));
            report.kept_drafts.push(KeptDraft {
                source: path,
                note,
                reason: "Okilum could not finish its uninstall cleanup and kept its app data"
                    .into(),
            });
        }
    }
    kept_drafts_notice(&report, NOTICE_DIALOG)
}

/// Every spelling the drafts folder has now (as named, resolved without and
/// with following it), so a later reader still finds it when a link on the
/// way is removed with a root. The order is kept: readers take the first
/// spelling that exists, and the notice names that one, so the folder as
/// Okilum spells it comes before the resolved `\\?\C:\…` form (#4016).
#[cfg(any(windows, all(feature = "reader-test-support", not(test))))]
fn draft_spellings(state: &Path) -> Vec<PathBuf> {
    let folder = state.join("editor-drafts");
    let resolved = [
        resolve_final(&folder).ok(),
        std::fs::canonicalize(&folder).ok(),
    ];
    let mut spellings = vec![folder];
    for path in resolved.into_iter().flatten() {
        if !spellings.contains(&path) {
            spellings.push(path);
        }
    }
    spellings
}

/// `okilum --uninstall-data [--yes]`: remove this user's Okilum data after
/// `pacman -Rns okilum` (or before), keeping vaults. Returns the exit code.
#[cfg(target_os = "linux")]
pub(crate) fn uninstall_data(assume_yes: bool) -> i32 {
    if crate::linux_sprint::enabled() {
        diagnostic_error!(
            "Remove Linux Sprint through its dedicated installer; ordinary Okilum cleanup is disabled."
        );
        return 2;
    }
    use std::io::{BufRead, Write};
    let state = crate::reader_history::state_directory().ok();
    let units = crate::reader_settings_sync::managed_service_directory().ok();
    // Held until this function returns, which is after the purge.
    let admission = match okilum_sync_controller::linux_uninstall::begin_data_removal(
        state.as_deref(),
        units.as_deref(),
    ) {
        Ok(admission) => admission,
        Err(reason) => {
            diagnostic_error!("{reason}\nNothing was removed.");
            return 2;
        }
    };
    let temp = std::env::temp_dir();
    let desktop_home = std::env::var_os("HOME").map(PathBuf::from);
    let mut targets: Vec<PathBuf> = roots().into_iter().filter(|p| p.exists()).collect();
    targets.extend(search_sessions(&temp));
    if let Some(home) = &desktop_home {
        targets.extend(desktop_payload(home));
    }
    let enrollment = enrollment_lock();
    targets.extend(enrollment.iter().filter(|p| p.exists()).cloned());
    let vaults: BTreeSet<PathBuf> = state
        .as_deref()
        .map(recorded_vaults)
        .unwrap_or_default()
        .into_iter()
        .collect();
    let hyprland = crate::draft_shortcut::hyprland_binding_files().map_err(|e| format!("{e:#}"));
    if !okilum_shell_platform::draft_shortcut_uninstall::has_work(&targets, &hyprland) {
        diagnostic_println!("No Okilum data was found for this user. Nothing to remove.");
        return 0;
    }
    let shortcut = state
        .as_deref()
        .and_then(okilum_shell_platform::draft_shortcut_uninstall::persistent_binding);
    diagnostic_println!(
        "This removes Okilum's settings, history, caches and search index for this user:"
    );
    for target in &targets {
        diagnostic_println!("  {}", target.display());
    }
    if let Some(shortcut) = &shortcut {
        diagnostic_println!("  {}", crate::draft_shortcut::describe_binding(shortcut));
    }
    for item in okilum_shell_platform::draft_shortcut_uninstall::hyprland_items(&hyprland) {
        diagnostic_println!("  {item}");
    }
    diagnostic_println!(
        "Your notes stay where they are. Unsaved drafts are saved to Documents first."
    );
    if !vaults.is_empty() {
        diagnostic_println!("Vaults Okilum knew about (not touched):");
        for vault in &vaults {
            diagnostic_println!("  {}", vault.display());
        }
    }
    if !assume_yes {
        print!("Remove? [y/N] ");
        let _ = std::io::stdout().flush();
        let mut answer = String::new();
        let _ = std::io::stdin().lock().read_line(&mut answer);
        if !matches!(answer.trim(), "y" | "Y" | "yes" | "Yes") {
            diagnostic_println!("Nothing was removed.");
            return 1;
        }
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| temp.clone());
    let documents = std::env::var_os("XDG_DOCUMENTS_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join("Documents"));
    // Okilum or Sync may have started while the question was open.
    if let Err(reason) = admission.recheck() {
        diagnostic_error!("{reason}\nNothing was removed.");
        return 2;
    }
    // Locks and the backup-link check precede the first deletion.
    let prepared = if let Some(home) = &desktop_home {
        match okilum_appimage::installation::PreparedUninstall::prepare(home) {
            Ok(prepared) => Some(prepared),
            Err(error) => {
                diagnostic_error!("{error:#}\nNothing was removed.");
                return 2;
            }
        }
    } else {
        None
    };
    if let Err(reason) = admission.retire() {
        diagnostic_error!("{reason}\nNothing was removed.");
        return 2;
    }
    let (mut report, shortcut) =
        match okilum_shell_platform::draft_shortcut_uninstall::purge_after_shortcut(
            shortcut.as_ref(),
            crate::draft_shortcut::remove_binding,
            crate::draft_shortcut::remove_hyprland_binding,
            || purge(&roots(), state.as_deref(), &temp, &documents),
        ) {
            Ok(done) => done,
            Err(message) => {
                diagnostic_error!("{message}");
                return 2;
            }
        };
    if let (Some(home), Some(prepared)) = (desktop_home.as_deref(), prepared) {
        apply_appimage_uninstall(home, Ok(prepared), &mut report);
    }
    for lock in enrollment.into_iter().filter(|p| p.exists()) {
        match std::fs::remove_file(&lock) {
            Ok(()) => report.removed.push(lock),
            Err(error) => report.failed.push((lock, error.to_string())),
        }
    }
    for item in &shortcut.removed {
        diagnostic_println!("Removed {item}");
    }
    for warning in &shortcut.warnings {
        diagnostic_error!("{warning}");
    }
    for path in &report.removed {
        diagnostic_println!("Removed {}", path.display());
    }
    for path in &report.exported_drafts {
        diagnostic_println!("Saved unsaved draft to {}", path.display());
    }
    for path in &report.kept_holding_vault {
        diagnostic_println!("Kept {} because it contains notes", path.display());
    }
    for (path, error) in &report.failed {
        diagnostic_error!("Could not remove {}: {error}", path.display());
    }
    if let Some(notice) = kept_drafts_notice(&report, NOTICE_ALL) {
        diagnostic_error!("{notice}");
    }
    if report.failed.is_empty() && report.kept_drafts.is_empty() {
        0
    } else {
        1
    }
}

/// Sync enrollment serialises through a lock in `/tmp` (see the sync controller).
#[cfg(target_os = "linux")]
fn enrollment_lock() -> Option<PathBuf> {
    let uid = rustix::process::geteuid().as_raw();
    Some(PathBuf::from(format!("/tmp/okilum-sync-enrollment-{uid}")))
}

/// What macOS keeps outside the app roots, removed after the app has quit:
/// preferences go through `defaults` (cfprefsd caches them), and AppKit
/// writes Saved Application State on quit, and Okilum logs its own quit to
/// the state folder after the purge (#1284). Arguments: validated bundle ID, pid,
/// state folder, then resolved paths that hold kept drafts (#3307) and
/// `reported:`-prefixed journal paths already covered by the purge notice.
#[cfg(any(target_os = "macos", all(feature = "reader-test-support", not(test))))]
const MACOS_CLEANUP: &str = include_str!("macos_uninstall_cleanup.sh");

#[cfg(target_os = "macos")]
const KEPT_DRAFTS_TITLE: &str = "Some unsaved drafts were kept";

/// An alert from its own process, so it stays after Okilum quits.
#[cfg(target_os = "macos")]
fn alert_after_quit(notice: &str) {
    use std::os::unix::process::CommandExt;
    let _ = std::process::Command::new("/usr/bin/osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            "display alert (item 1 of argv) message (item 2 of argv) as warning",
            "-e",
            "end run",
            KEPT_DRAFTS_TITLE,
            notice,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn();
}

/// Shown when uninstall stops before removing anything (#588).
#[cfg(target_os = "macos")]
const SYNC_STOP_FAILED: &str = "Sync on this Mac could not be stopped, so nothing was removed. \
     Open Settings → Sync, press Fix if Sync needs attention, then try again.";

/// The account's Sync helper and its login agent belong to this app bundle
/// (#588). Stop and unregister them before uninstall removes anything; Sync's
/// identity and journal stay. An isolated Reader profile never touches them.
/// Returns the purge plan that keeps Sync's retained identity folders: the
/// config root `Application Support/okilum` is the same folder as their
/// parent `Application Support/Okilum` on a case-insensitive volume.
#[cfg(target_os = "macos")]
fn stop_sync_for_uninstall() -> anyhow::Result<Plan> {
    use anyhow::Context as _;
    let sync = okilum_sync_controller::sidecar::macos::account_state_directory()?;
    let direct = sync
        .parent()
        .context("Sync state parent unavailable")?
        .join("SyncDirect");
    // Decided before the helper stops: an unresolvable path changes nothing.
    let plan = Plan::keeping(&roots(), &[sync, direct])?.leaving_drafts_folder();
    if crate::reader_history::isolated_state_directory().is_none() {
        // Checks the login agent even when Sync's state folder is gone; the
        // signing policy is needed only when a journal exists.
        okilum_sync_controller::sidecar::macos::bootstrap::disable_current_app(
            crate::reader_settings_sync::native_signing_policy,
        )?;
    }
    Ok(plan)
}

/// Uninstall order (#588, #3109): Sync is stopped first, and when that fails
/// nothing is purged, exported or moved to the Trash.
#[cfg(all(feature = "reader-test-support", not(test)))]
fn stop_then_remove<K, T>(
    stop: impl FnOnce() -> anyhow::Result<K>,
    remove: impl FnOnce(K) -> T,
) -> anyhow::Result<T> {
    Ok(remove(stop()?))
}

/// Keep the installed bundle available to Sync and launcher discovery, then
/// require a confirmed Trash move before deleting user data (#3310).
#[cfg(any(target_os = "macos", all(feature = "reader-test-support", not(test))))]
fn macos_uninstall<P, C, T>(
    preflight: impl FnOnce() -> anyhow::Result<(PathBuf, String)>,
    stop_sync: impl FnOnce() -> anyhow::Result<P>,
    discover_cli: impl FnOnce() -> C,
    trash: impl FnOnce(&Path) -> anyhow::Result<()>,
    purge: impl FnOnce(P, String, C) -> T,
) -> anyhow::Result<T> {
    use anyhow::Context as _;

    let (app, id) = preflight()?;
    let plan = stop_sync()?;
    let command = discover_cli();
    trash(&app).context(
        "Your data was kept. Sync was stopped on this Mac. If you use Sync, start it again.",
    )?;
    Ok(purge(plan, id, command))
}

#[cfg(target_os = "macos")]
fn prepare_bundle_trash() -> anyhow::Result<(PathBuf, String)> {
    use anyhow::{ensure, Context as _};
    use objc2_foundation::{NSBundle, NSFileManager, NSString};

    let exe = std::env::current_exe()?;
    let app = exe
        .ancestors()
        .nth(3)
        .filter(|app| app.extension().is_some_and(|extension| extension == "app"))
        .filter(|app| exe.parent() == Some(app.join("Contents/MacOS").as_path()))
        .context("The running executable is not inside an Okilum app bundle.")?;
    let path = NSString::from_str(app.to_str().context("The app path is not valid UTF-8.")?);
    let id = NSBundle::bundleWithPath(&path)
        .and_then(|bundle| bundle.bundleIdentifier())
        .map(|id| id.to_string())
        .filter(|id| id == "com.befeast.okilum" || id.starts_with("com.befeast.okilum."))
        .context("Could not identify the Okilum app bundle.")?;
    ensure!(
        NSFileManager::defaultManager().isDeletableFileAtPath(&path),
        "macOS does not allow moving {} to the Trash with your current permissions.",
        app.display()
    );
    Ok((app.to_path_buf(), id))
}

#[cfg(target_os = "macos")]
fn trash_bundle(app: &Path) -> anyhow::Result<()> {
    use anyhow::Context as _;
    use objc2_foundation::{NSFileManager, NSString, NSURL};

    let path = NSString::from_str(app.to_str().context("The app path is not valid UTF-8.")?);
    let url = NSURL::fileURLWithPath(&path);
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, None)
        .map_err(|error| {
            anyhow::anyhow!(
                "macOS could not move {} to the Trash. {}",
                app.display(),
                error.localizedDescription()
            )
        })
}

/// Settings → About → Uninstall Okilum…: confirm, move the app to the Trash,
/// then remove user state and quit.
#[cfg(target_os = "macos")]
pub(crate) fn uninstall_from_settings(window: &mut gpui::Window, cx: &mut gpui::App) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static UNINSTALLING: AtomicBool = AtomicBool::new(false);

    let state = crate::reader_history::state_directory().ok();
    let mut items: Vec<String> = roots()
        .into_iter()
        .filter(|p| p.exists())
        .map(|p| p.display().to_string())
        .collect();
    items.push("Okilum's preferences, caches and saved window state".into());
    if let Some(command) = macos_cli::owned_command() {
        items.push(command.display().to_string());
    }
    items.push("Okilum.app (moved to the Trash)".into());
    let vaults: BTreeSet<PathBuf> = state
        .as_deref()
        .map(recorded_vaults)
        .unwrap_or_default()
        .into_iter()
        .collect();
    let mut outro =
        vec!["Your notes stay where they are. Unsaved drafts are saved to Documents first.".into()];
    if !vaults.is_empty() {
        outro.push(format!(
            "Vaults that stay: {}",
            vaults
                .iter()
                .map(|v| v.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let answer = crate::reader_confirm::confirm(
        window,
        cx,
        "Uninstall Okilum?",
        crate::reader_confirm::Body {
            intro: vec!["This removes Okilum from this Mac:".into()],
            items,
            outro,
        },
        "Uninstall",
    );
    let asking = window.window_handle();
    cx.spawn(async move |cx| {
        if answer.recv().await != Ok(true) || UNINSTALLING.swap(true, Ordering::Relaxed) {
            return;
        }
        // Every open editor saves its note or makes its latest text a durable
        // journal first, the same boundary as a quit for an update, so the
        // purge settles what the editors hold (#3307). Otherwise nothing is
        // removed.
        let hotkey = cx.update(|cx| {
            crate::reader_update_restart::protect_editors(cx)?;
            crate::draft_shortcut::macos::begin_uninstall(cx)
        });
        let hotkey = match hotkey {
            Ok(hotkey) => hotkey,
            Err(error) => {
                UNINSTALLING.store(false, Ordering::Relaxed);
                let message = format!("{error:#}");
                let shown = asking.update(cx, |_, window, cx| {
                    window.prompt(
                        gpui::PromptLevel::Critical,
                        "Okilum was not uninstalled",
                        Some(message.as_str()),
                        &["OK"],
                        cx,
                    )
                });
                if let Ok(answer) = shown {
                    let _ = answer.await;
                }
                return;
            }
        };
        // No Sync action of this app (Settings, Fix, forwarded `okilum sync`
        // commands, background serving) may run from the helper's stop to the
        // quit: closed admission refuses even actions already queued.
        crate::reader_settings_sync::ADMISSION.close();
        cx.update(crate::reader_settings_sync::suspend);
        // The Sync helper runs from inside the bundle that goes to the Trash.
        // Stop it and unregister its agent first; otherwise remove nothing.
        let removed = cx
            .background_executor()
            .spawn(async move {
                // Waits for an in-flight Sync action and blocks new ones.
                let _serial = crate::reader_settings_sync::serial_actions();
                macos_uninstall(
                    || objc2::rc::autoreleasepool(|_| prepare_bundle_trash()),
                    || {
                        let plan = stop_sync_for_uninstall().map_err(|error| {
                            diagnostic_error!(
                                "Okilum uninstall cancelled, Sync could not be stopped: {error:#}"
                            );
                            use okilum_sync_controller::sidecar::macos::StopExitUnconfirmed;
                            if error.is::<StopExitUnconfirmed>() {
                                anyhow::anyhow!("{StopExitUnconfirmed} Nothing was removed.")
                            } else {
                                anyhow::anyhow!(SYNC_STOP_FAILED)
                            }
                        })?;
                        if let Some(path) = hotkey.as_deref() {
                            okilum_draft_shortcut::unregister_for_uninstall(path)?;
                        }
                        Ok(plan)
                    },
                    macos_cli::owned_command,
                    |app| objc2::rc::autoreleasepool(|_| trash_bundle(app)),
                    |plan, id, command| {
                        let home = std::env::var_os("HOME")
                            .map(PathBuf::from)
                            .unwrap_or_default();
                        let report = purge_planned(
                            &plan,
                            state.as_deref(),
                            &std::env::temp_dir(),
                            &home.join("Documents"),
                        );
                        if let Err(error) = command.as_deref().map_or(Ok(()), macos_cli::remove) {
                            diagnostic_error!("Cannot remove the Okilum terminal command: {error}");
                        }
                        diagnostic_error!("Okilum uninstall: {report:?}");
                        use std::os::unix::process::CommandExt;
                        let _ = std::process::Command::new("/bin/sh")
                            .args(["-c", MACOS_CLEANUP, "okilum-uninstall"])
                            .arg(&id)
                            .arg(std::process::id().to_string())
                            .arg(state.as_deref().unwrap_or(Path::new("")))
                            .args(&report.drafts_left)
                            .args(report.kept_drafts.iter().map(|draft| {
                                let mut reported = std::ffi::OsString::from("reported:");
                                reported.push(&draft.source);
                                reported
                            }))
                            .stdin(std::process::Stdio::null())
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .process_group(0)
                            .spawn();
                        kept_drafts_notice(&report, NOTICE_DIALOG)
                    },
                )
            })
            .await;
        let notice = match removed {
            Ok(notice) => notice,
            Err(error) => {
                diagnostic_error!("Okilum uninstall cancelled: {error:#}");
                let message = format!("{error:#}");
                let shown = asking.update(cx, |_, window, cx| {
                    window.prompt(
                        gpui::PromptLevel::Critical,
                        "Okilum was not uninstalled",
                        Some(message.as_str()),
                        &["OK"],
                        cx,
                    )
                });
                // Okilum stays: admit Sync actions and serve paired computers again.
                crate::reader_settings_sync::ADMISSION.reopen();
                cx.update(crate::reader_settings_sync::serve_paired);
                cx.update(crate::draft_shortcut::macos::cancel_uninstall);
                UNINSTALLING.store(false, Ordering::Relaxed);
                if let Ok(answer) = shown {
                    let _ = answer.await;
                }
                return;
            }
        };
        // Drafts whose export failed stay in the state folder (#3307); say
        // where before the app quits.
        if let Some(notice) = notice {
            let shown = asking.update(cx, |_, window, cx| {
                window.prompt(
                    gpui::PromptLevel::Warning,
                    KEPT_DRAFTS_TITLE,
                    Some(notice.as_str()),
                    &["OK"],
                    cx,
                )
            });
            match shown {
                Ok(answer) => {
                    let _ = answer.await;
                }
                // The asking window is gone: an alert that outlives the app.
                Err(_) => alert_after_quit(&notice),
            }
        }
        cx.update(|cx| cx.quit());
    })
    .detach();
}

#[cfg(windows)]
pub(crate) use windows::uninstall_from_settings;

pub(crate) fn settings_uninstall_available() -> bool {
    #[cfg(windows)]
    return windows::uninstaller().is_ok();
    #[cfg(not(windows))]
    cfg!(target_os = "macos")
}

#[cfg(windows)]
mod windows {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{Duration, Instant};

    use okilum_shell_platform::windows_uninstall::{
        hook_step, remove_leftovers_after_exit, remove_owned_registrations, running_updater,
        settings_uninstall,
    };

    pub(super) fn install_root() -> anyhow::Result<std::path::PathBuf> {
        let exe = std::env::current_exe()?;
        exe.parent()
            .and_then(std::path::Path::parent)
            .map(std::path::Path::to_path_buf)
            .ok_or_else(|| anyhow::anyhow!("Could not locate the Okilum installation."))
    }

    pub(super) fn uninstaller() -> anyhow::Result<std::path::PathBuf> {
        use okilum_core::shell_integration::{read_install_witness, startup_repair, StartupRepair};
        anyhow::ensure!(
            crate::reader_history::isolated_state_directory().is_none(),
            "Uninstall is unavailable in an isolated profile."
        );
        let exe = std::env::current_exe()?;
        anyhow::ensure!(
            startup_repair(&exe, &read_install_witness(&exe)) == StartupRepair::Restore,
            "Open the installed Okilum app to uninstall it."
        );
        let root = install_root()?;
        anyhow::ensure!(
            !root.join(".msi-installed").try_exists()?,
            "Remove the MSI installation from Windows Settings."
        );
        Ok(root.join("Update.exe"))
    }

    pub(crate) fn uninstall_from_settings(window: &mut gpui::Window, cx: &mut gpui::App) {
        use crate::reader_settings_sync::{serial_actions, serve_paired, suspend, ADMISSION};
        use anyhow::Context as _;
        let asking = window.window_handle();
        let confirmed = window.prompt(
            gpui::PromptLevel::Warning,
            "Uninstall Okilum?",
            Some("This removes Okilum and its settings from this computer. Your notes and Sync identity are kept."),
            &["Uninstall", "Cancel"],
            cx,
        );
        cx.spawn(async move |cx| {
            if confirmed.await != Ok(0) || !ADMISSION.try_close() {
                return;
            }
            let result = settings_uninstall(
                cx,
                |cx| cx.update(crate::reader_update_restart::protect_editors),
                async |cx| {
                    cx.update(suspend);
                    cx.background_executor()
                        .spawn(async {
                            let _serial = serial_actions();
                            let update = uninstaller()?;
                            super::preflight_windows_uninstall(&Installed, &update)
                                .context("Could not verify that Okilum can safely uninstall")?;
                            Ok(update)
                        })
                        .await
                },
                |cx, update| {
                    Command::new(update)
                        .arg("--uninstall")
                        .spawn()
                        .context("Could not launch the Okilum uninstaller")?;
                    cx.update(|cx| cx.quit());
                    Ok(())
                },
            )
            .await;
            if let Err(error) = result {
                ADMISSION.reopen();
                cx.update(serve_paired);
                let message = format!("{error:#}");
                let title = "Okilum was not uninstalled";
                let shown = asking.update(cx, |_, window, cx| {
                    window.prompt(
                        gpui::PromptLevel::Critical,
                        title,
                        Some(&message),
                        &["OK"],
                        cx,
                    )
                });
                match shown {
                    Ok(answer) => {
                        let _ = answer.await;
                    }
                    Err(_) => show_warning(title, &message),
                }
            }
        })
        .detach();
    }

    /// The installed app's effects for `windows_hook`.
    pub(super) struct Installed;
    impl super::WindowsHost for Installed {
        fn roots(&self) -> Vec<std::path::PathBuf> {
            super::roots()
        }
        fn sync_state_directory(&self) -> anyhow::Result<std::path::PathBuf> {
            okilum_sync_controller::sidecar::windows::bootstrap::active_state_directory()
        }
        fn stop_sync(&self) -> anyhow::Result<()> {
            okilum_sync_controller::sidecar::windows::bootstrap::disable_current_app()
        }
    }
    impl super::HookHost for Installed {
        type Plan = super::Plan;
        type Report = super::Report;

        fn isolated_profile(&self) -> bool {
            crate::reader_history::isolated_state_directory().is_some()
        }
        fn remove_registrations(&self) {
            let _ = hook_step("shell registrations", Duration::from_secs(4), || {
                if let Ok(executable) = std::env::current_exe() {
                    remove_owned_registrations(&executable);
                }
            });
        }
        fn state_directory(&self) -> Option<PathBuf> {
            hook_step("Reader state", Duration::from_secs(1), || {
                crate::reader_history::state_directory().ok()
            })
            .ok()
            .flatten()
        }
        fn draft_paths(&self, state: &Path) -> Vec<PathBuf> {
            let path = state.to_owned();
            hook_step("draft locations", Duration::from_secs(1), move || {
                super::draft_spellings(&path)
            })
            .unwrap_or_else(|_| vec![state.join("editor-drafts")])
        }
        fn prepare_hook_purge(&self) -> anyhow::Result<super::Plan> {
            let deadline = Instant::now() + Duration::from_secs(29);
            hook_step(
                "Sync stop and retention checks",
                Duration::from_secs(29),
                move || {
                    let plan = super::windows_retention_plan(&Installed)?;
                    anyhow::ensure!(Instant::now() < deadline, "Retention checks timed out");
                    super::stop_windows_sync(&Installed)?;
                    Ok(plan)
                },
            )?
        }
        fn purge(
            &self,
            plan: super::Plan,
            state: Option<PathBuf>,
            limit: Duration,
        ) -> anyhow::Result<super::Report> {
            let state = state.ok_or_else(|| anyhow::anyhow!("Reader state is unavailable"))?;
            hook_step("app data cleanup", limit, move || {
                let documents = dirs::document_dir()
                    .or_else(dirs::home_dir)
                    .unwrap_or_else(std::env::temp_dir);
                super::purge_planned(&plan, Some(&state), &std::env::temp_dir(), &documents)
            })
        }
        fn kept_drafts_notice(&self, report: &super::Report) -> Option<String> {
            super::kept_drafts_notice(report, super::NOTICE_DIALOG)
        }
        fn fallback_drafts_notice(&self, drafts: &[PathBuf]) -> Option<String> {
            let drafts = drafts.to_vec();
            hook_step("draft notice", Duration::from_secs(1), move || {
                super::drafts_stay_notice(&drafts)
            })
            .ok()
            .flatten()
        }
        fn remove_leftovers(
            &self,
            drafts: &[PathBuf],
            remove: bool,
            notify: bool,
            sync_unverified: bool,
        ) -> super::Launch {
            let drafts = drafts.to_vec();
            let launch = move || {
                install_root().is_ok_and(|root| {
                    remove_leftovers_after_exit(
                        &root,
                        running_updater(),
                        &drafts,
                        remove,
                        notify,
                        sync_unverified,
                    )
                })
            };
            if remove || sync_unverified {
                return super::Launch::Done(
                    hook_step("cleanup helper", Duration::from_secs(10), launch).unwrap_or(false),
                );
            }
            // The drafts-only launch runs in parallel with registry and Sync.
            match std::thread::Builder::new()
                .name("uninstall-drafts".into())
                .spawn(move || {
                    hook_step("drafts helper", Duration::from_secs(10), launch).unwrap_or(false)
                }) {
                Ok(launch) => super::Launch::Running(launch),
                Err(_) => super::Launch::Done(false),
            }
        }
        fn show_notice(&self, notice: &str) {
            let notice = notice.to_owned();
            let _ = hook_step("uninstall warning", Duration::from_secs(5), move || {
                show_warning("Okilum uninstall warning", &notice);
            });
        }
    }

    fn show_warning(title: &str, message: &str) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK};
        let text: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
        let title: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        // The buffers remain alive throughout the synchronous Win32 call.
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONWARNING,
            );
        }
    }
}
