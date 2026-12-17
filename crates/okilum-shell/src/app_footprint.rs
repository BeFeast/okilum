//! Everything Okilum creates on this machine outside the user's vaults, and its
//! removal on uninstall (#974). The inventory is docs/uninstall.md; the source
//! gate test below fails when code computes a new base directory that the
//! inventory and `roots()` do not know about.
// Windows runs the purge from the Velopack hook, Linux from
// `okilum --uninstall-data`, macOS from Settings → About → Uninstall Okilum….
#[cfg(any(windows, test))]
use okilum_shell_platform::path_resolution::resolve_final;
use okilum_shell_platform::path_resolution::{inside, resolved_forms};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
use okilum_shell_kit::macos_cli;

#[cfg(not(windows))]
use okilum_shell_platform::app_footprint_purge::recorded_vaults;
#[cfg(test)]
use okilum_shell_platform::app_footprint_purge::DRAFT_EXPORT_FOLDER;
#[cfg(target_os = "linux")]
use okilum_shell_platform::app_footprint_purge::NOTICE_ALL;
#[cfg(any(not(target_os = "linux"), test))]
use okilum_shell_platform::app_footprint_purge::NOTICE_DIALOG;
#[cfg(any(windows, test))]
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
pub(crate) fn enter_managed_appimage() {
    #[cfg(feature = "appimage-acceptance-harness")]
    if crate::appimage_acceptance::active() {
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
    match okilum_appimage::enter_managed(Path::new(&home), &PathBuf::from(source), build) {
        okilum_appimage::EnterManaged::Continue(Some(message)) => diagnostic_error!("{message}"),
        okilum_appimage::EnterManaged::Continue(None) => {}
        okilum_appimage::EnterManaged::Exit { code, message } => {
            diagnostic_error!("{message}");
            std::process::exit(code);
        }
    }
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

#[cfg(all(test, target_os = "linux"))]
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
#[cfg(any(test, not(any(target_os = "macos", windows))))]
fn after_purge_targets() -> Vec<PathBuf> {
    Vec::new()
}
#[cfg(all(not(test), target_os = "macos"))]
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
#[cfg(all(not(test), windows))]
fn after_purge_targets() -> Vec<PathBuf> {
    // Velopack 1.2.161 `uninstall`: the install root's contents and
    // `%TEMP%\velopack_<id>` are removed after the hook.
    let mut targets = vec![std::env::temp_dir().join("velopack_BeFeast.Okilum")];
    targets.extend(windows::install_root().ok());
    targets
}

/// Remove `roots` and stale search sessions in `temp`, keeping vaults.
// Linux `--uninstall-data`; macOS and the Windows hook use `purge_planned`.
#[cfg_attr(all(any(target_os = "macos", windows), not(test)), allow(dead_code))]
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

#[cfg(any(windows, test))]
use okilum_shell_platform::windows_uninstall::{windows_hook, HookHost, Launch};

#[cfg(any(windows, test))]
trait WindowsHost: HookHost<Plan = Plan, Report = Report> {
    fn roots(&self) -> Vec<PathBuf>;
    fn sync_state_directory(&self) -> anyhow::Result<PathBuf>;
    fn stop_sync(&self) -> anyhow::Result<()>;
}

/// Resolve the retained data before requesting the authenticated Sync stop.
#[cfg(any(windows, test))]
fn windows_retention_plan(host: &impl WindowsHost) -> anyhow::Result<Plan> {
    use anyhow::Context as _;
    let sync = host.sync_state_directory()?;
    let direct = sync
        .parent()
        .context("Sync state parent unavailable")?
        .join("SyncDirect");
    Plan::keeping(&host.roots(), &[sync, direct])
}

#[cfg(any(windows, test))]
fn stop_windows_sync(host: &impl WindowsHost) -> anyhow::Result<()> {
    use anyhow::Context as _;
    if !host.isolated_profile() {
        host.stop_sync()
            .context("Okilum could not stop and unregister Sync")?;
    }
    Ok(())
}

/// Velopack removes the install root after the hook, outside Okilum's plan.
#[cfg(any(windows, test))]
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
#[cfg(any(windows, test))]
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
/// way is removed with a root.
#[cfg(any(windows, test))]
fn draft_spellings(state: &Path) -> Vec<PathBuf> {
    let folder = state.join("editor-drafts");
    let resolved = [
        resolve_final(&folder).ok(),
        std::fs::canonicalize(&folder).ok(),
    ];
    std::iter::once(folder)
        .chain(resolved.into_iter().flatten())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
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
#[cfg(any(target_os = "macos", test))]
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
#[cfg(test)]
fn stop_then_remove<K, T>(
    stop: impl FnOnce() -> anyhow::Result<K>,
    remove: impl FnOnce(K) -> T,
) -> anyhow::Result<T> {
    Ok(remove(stop()?))
}

/// Keep the installed bundle available to Sync and launcher discovery, then
/// require a confirmed Trash move before deleting user data (#3310).
#[cfg(any(target_os = "macos", test))]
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

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// #3307 through the Windows hook: a kept draft stays beside Sync's
    /// identity in the state root; the detached cleanup, started before the
    /// purge, gets the drafts folder to list, and when it cannot start the
    /// hook shows the notice itself.
    #[test]
    fn windows_hook_keeps_an_unexported_draft_and_reports_it() {
        let fixture = tempfile::tempdir().unwrap();
        let host = FakeHost::new(fixture.path());
        let journal = host.state.join("editor-drafts/k.json");
        let text = serde_json::json!({
            "path": fixture.path().join("O’Brien.md"), "base": "", "text": "only"
        })
        .to_string();
        write(&journal, &text);
        write(&host.state.join("editor-drafts/k.lock"), "");
        write(&host.documents.join(DRAFT_EXPORT_FOLDER), "not a folder");
        let report = windows_hook(&host).unwrap();
        assert_eq!(std::fs::read_to_string(&journal).unwrap(), text);
        assert!(!host.state.join("settings.json").exists(), "{report:?}");
        assert!(!host.state.join("editor-drafts/k.lock").exists());
        assert!(host.sync.join("config/cert.pem").exists());
        assert_eq!(report.kept_drafts.len(), 1, "{report:?}");
        assert_eq!(report.kept_for_sync, vec![host.state.clone()]);
        assert_eq!(report.kept_for_drafts, vec![host.state.clone()]);
        assert!(
            host.drafts
                .borrow()
                .contains(&host.state.join("editor-drafts")),
            "{:?}",
            host.drafts.borrow()
        );
        assert_eq!(*host.notice.borrow(), None, "the cleanup lists them");
        // The cleanup cannot start: the hook shows the notice.
        let mut host = FakeHost::new(fixture.path());
        host.armed = false;
        let report = windows_hook(&host).unwrap();
        assert_eq!(report.kept_drafts.len(), 1, "{report:?}");
        let notice = host.notice.borrow().clone().unwrap();
        assert!(notice.contains(&journal.display().to_string()), "{notice}");
        assert!(notice.contains("O’Brien.md"), "{notice}");
        // Positive control: with the export working, the draft goes and no
        // notice is shown; Sync's identity still stays.
        std::fs::remove_file(host.documents.join(DRAFT_EXPORT_FOLDER)).unwrap();
        let mut host = FakeHost::new(fixture.path());
        host.armed = false;
        let report = windows_hook(&host).unwrap();
        assert!(report.kept_drafts.is_empty(), "{report:?}");
        assert_eq!(report.exported_drafts.len(), 1, "{report:?}");
        assert!(!host.state.join("editor-drafts").exists(), "{report:?}");
        assert!(host.sync.join("config/cert.pem").exists());
        assert_eq!(*host.notice.borrow(), None);
    }

    /// #3307: a slow read-only notice launch never delays the Sync stop or
    /// the purge; its outcome is only awaited after them.
    #[test]
    fn a_slow_notice_launch_does_not_delay_the_stop_or_the_purge() {
        use std::sync::atomic::Ordering::SeqCst;
        let fixture = tempfile::tempdir().unwrap();
        let mut host = FakeHost::new(fixture.path());
        host.notice_launch = Some(std::time::Duration::from_secs(2));
        // The purge starts while the notice launch is still pending.
        let (done, purged) = (host.notice_done.clone(), host.purged.clone());
        let pending_at_purge = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let pending = pending_at_purge.clone();
        okilum_shell_platform::app_footprint_purge::set_purge_hook(Some(Box::new(
            move |event, _: &Path| match event {
                "guarded" => pending.store(!done.load(SeqCst), SeqCst),
                "purged" => purged.store(true, SeqCst),
                _ => {}
            },
        )));
        let started = std::time::Instant::now();
        let report = windows_hook(&host);
        okilum_shell_platform::app_footprint_purge::set_purge_hook(None);
        let report = report.unwrap();
        let stopped = host.stopped_at.get().unwrap();
        assert!(
            stopped.duration_since(started) < std::time::Duration::from_secs(1),
            "the stop waited for the launch"
        );
        assert!(
            pending_at_purge.load(SeqCst),
            "the purge waited for the launch"
        );
        assert!(
            host.notice_done.load(SeqCst),
            "the launch was awaited after"
        );
        assert!(!host.state.join("settings.json").exists(), "{report:?}");
        assert_eq!(
            host.events(),
            [
                "state",
                "notice",
                "registrations",
                "roots",
                "stop",
                "leftovers"
            ]
        );
    }

    /// #3307: Sync cannot be stopped, so the hook keeps app data. The drafts
    /// notice was armed before the stop, and when it could not start the
    /// hook names the journals that stay itself.
    #[test]
    fn windows_hook_names_the_drafts_that_stay_when_sync_cannot_be_stopped() {
        let fixture = tempfile::tempdir().unwrap();
        let mut host = FakeHost::new(fixture.path());
        let journal = host.state.join("editor-drafts/k.json");
        let text =
            serde_json::json!({"path": fixture.path().join("n.md"), "base": "", "text": "only"})
                .to_string();
        write(&journal, &text);
        host.stop = Err("Sync helper is not answering");
        assert!(windows_hook(&host).is_err());
        assert_eq!(
            host.events(),
            [
                "state",
                "notice",
                "registrations",
                "roots",
                "stop",
                "sync warning"
            ]
        );
        assert!(host
            .drafts
            .borrow()
            .contains(&host.state.join("editor-drafts")));
        assert_eq!(*host.notice.borrow(), None, "the armed helper lists them");
        let mut host = FakeHost::new(fixture.path());
        host.stop = Err("Sync helper is not answering");
        host.armed = false;
        assert!(windows_hook(&host).is_err());
        assert!(host.untouched());
        assert_eq!(std::fs::read_to_string(&journal).unwrap(), text);
        let notice = host.notice.borrow().clone().unwrap();
        assert!(notice.contains(&journal.display().to_string()), "{notice}");
        assert!(notice.contains("kept its app data"), "{notice}");
    }

    /// #3307: the post-quit macOS cleanup never removes a Library folder
    /// that holds a state folder left for kept drafts.
    #[cfg(unix)]
    #[test]
    fn macos_cleanup_keeps_a_library_folder_holding_kept_drafts() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path().join("home");
        let lib = home.join("Library");
        let bin = fixture.path().join("bin");
        write(&bin.join("defaults"), "#!/bin/sh\nexit 0\n");
        std::fs::set_permissions(bin.join("defaults"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        write(&lib.join("Preferences/com.befeast.okilum.plist"), "x");
        let state = lib.join("Caches/com.befeast.okilum/state");
        write(&state.join("editor-drafts/k.json"), "draft");
        let exited = std::process::Command::new("true").spawn().unwrap();
        let pid = exited.id();
        let mut exited = exited;
        exited.wait().unwrap();
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", MACOS_CLEANUP, "okilum-uninstall"])
            .arg("com.befeast.okilum")
            .arg(pid.to_string())
            .arg(&state)
            .env("HOME", &home)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(
            std::fs::read_to_string(state.join("editor-drafts/k.json")).unwrap(),
            "draft"
        );
        assert!(
            !lib.join("Preferences/com.befeast.okilum.plist").exists(),
            "positive control: other folders still go"
        );
        // A regular state folder whose drafts folder (passed resolved) lies
        // in the Caches folder: that folder stays too.
        let state = lib.join("Application Support/com.befeast.okilum");
        write(&state.join("settings.json"), "{}");
        let drafts = lib.join("Caches/com.befeast.okilum/linked-drafts");
        write(&drafts.join("k.json"), "linked draft");
        // A linked journal's target in another cleaned folder stays too.
        let target = lib.join("WebKit/com.befeast.okilum/k2.json");
        write(&target, "linked journal");
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", MACOS_CLEANUP, "okilum-uninstall"])
            .arg("com.befeast.okilum")
            .arg(pid.to_string())
            .arg(&state)
            .arg(&drafts)
            .arg(&target)
            .env("HOME", &home)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(
            std::fs::read_to_string(drafts.join("k.json")).unwrap(),
            "linked draft"
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "linked journal");
    }

    #[cfg(unix)]
    #[test]
    fn macos_cleanup_names_journals_written_after_settlement() {
        use std::io::Write as _;
        use std::os::unix::fs::{symlink, PermissionsExt};
        use std::process::{Command, Stdio};

        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().to_path_buf();
        let state = base.join("state/okilum");
        let documents = base.join("Documents");
        let note = base.join("Notes/edited.md");
        write(&note, "saved text");
        write(
            &state.join("editor-drafts/k1.json"),
            &serde_json::json!({"path": note, "base": "saved text", "text": "only copy"})
                .to_string(),
        );
        let real_home = base.join("real home");
        let home = base.join("home");
        let cache = real_home.join("Library/Caches/com.befeast.okilum");
        let drafts = state.join("editor-drafts");
        std::fs::create_dir_all(&cache).unwrap();
        symlink(&real_home, &home).unwrap();
        std::fs::rename(&drafts, cache.join("journals")).unwrap();
        symlink(cache.join("journals"), &drafts).unwrap();
        let known = drafts.join("already-reported.json");
        write(&known, "unreadable draft");
        let plan = Plan::remove_all(std::slice::from_ref(&state)).leaving_drafts_folder();
        let report = purge_planned(&plan, Some(&state), &base.join("tmp"), &documents);
        assert_eq!(report.kept_drafts.len(), 1, "{report:?}");
        assert_eq!(report.kept_drafts[0].source, known);
        assert_eq!(report.exported_drafts.len(), 1, "{report:?}");

        let bin = base.join("bin");
        for (name, script) in [
            ("defaults", ":"),
            ("osascript", "printf '%s\\n' \"$@\" > \"$HOME/alert\""),
            (
                "sleep",
                "[ \"$1\" != 0.5 ] || touch \"$HOME/cleanup-waiting\"\nexec /bin/sleep \"$@\"",
            ),
        ] {
            let command = bin.join(name);
            write(&command, &format!("#!/bin/sh\n{script}\n"));
            std::fs::set_permissions(command, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let preferences = home.join("Library/Preferences/com.befeast.okilum.plist");
        write(&preferences, "preferences");
        write(&drafts.join("ignore.lock"), "bookkeeping");
        let journal = drafts.join("late draft.JSON");
        let interrupted = drafts.join(".tmpLate");
        let mut editor = Command::new("/bin/sh")
            .args([
                "-c",
                "read -r start; printf latest > \"$1\"; printf interrupted > \"$2\"",
                "editor",
            ])
            .arg(&journal)
            .arg(&interrupted)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut cleanup = Command::new("/bin/sh")
            .args(["-c", MACOS_CLEANUP, "okilum-uninstall"])
            .arg("com.befeast.okilum")
            .arg(editor.id().to_string())
            .arg(&state)
            .args(&report.drafts_left)
            .arg(format!("reported:{}", known.display()))
            .env("HOME", &home)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !home.join("cleanup-waiting").exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "cleanup must wait for the editor"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!journal.exists());
        writeln!(editor.stdin.take().unwrap(), "quit").unwrap();
        assert!(editor.wait().unwrap().success());
        assert!(cleanup.wait().unwrap().success());
        assert!(!preferences.exists(), "ordinary Library cleanup still runs");
        let alert = std::fs::read_to_string(home.join("alert"))
            .expect("post-quit cleanup must name the journals the purge did not see");
        assert!(alert.contains(&journal.display().to_string()), "{alert}");
        assert!(
            alert.contains(&interrupted.display().to_string()),
            "{alert}"
        );
        assert!(!alert.contains("ignore.lock"), "{alert}");
        assert!(!alert.contains("already-reported.json"), "{alert}");
        assert_eq!(std::fs::read_to_string(&journal).unwrap(), "latest");
        assert_eq!(
            std::fs::read_to_string(&interrupted).unwrap(),
            "interrupted"
        );
        assert_eq!(std::fs::read_to_string(&known).unwrap(), "unreadable draft");
    }

    /// Records what `windows_hook` asks of the machine, in order.
    struct FakeHost {
        roots: Vec<PathBuf>,
        sync: PathBuf,
        state: PathBuf,
        documents: PathBuf,
        stop: Result<(), &'static str>,
        isolated: bool,
        events: std::cell::RefCell<Vec<&'static str>>,
        /// Whether the detached cleanup starts; the drafts folder it got.
        armed: bool,
        /// How long the read-only notice launch takes, if it runs on a thread.
        notice_launch: Option<std::time::Duration>,
        /// When the Sync stop was reached.
        stopped_at: std::cell::Cell<Option<std::time::Instant>>,
        /// Set when the notice launch thread has finished; checked by the
        /// removing launch, which must come after the purge (`purged`).
        notice_done: std::sync::Arc<std::sync::atomic::AtomicBool>,
        purged: std::sync::Arc<std::sync::atomic::AtomicBool>,
        drafts: std::cell::RefCell<Vec<PathBuf>>,
        /// What the hook showed itself when the cleanup could not start.
        notice: std::cell::RefCell<Option<String>>,
    }
    impl FakeHost {
        /// `%LOCALAPPDATA%\okilum` with Sync's identity inside it (Sync's own
        /// spelling `Okilum`) and `%APPDATA%\okilum` with config.
        fn new(fixture: &Path) -> Self {
            let local = fixture.join("Local");
            let state = local.join("okilum");
            write(&state.join("settings.json"), "{}");
            write(&state.join("reader/index.bin"), "index");
            write(&state.join("Sync/config/cert.pem"), "certificate");
            write(&state.join("Sync/sidecar.json"), "{}");
            write(&state.join("SyncDirect/direct.json"), "{}");
            let config = fixture.join("Roaming").join("okilum");
            write(&config.join("reader-layout.json"), "{}");
            let spelled = if IGNORE_CASE { "Okilum" } else { "okilum" };
            Self {
                roots: vec![state.clone(), config],
                sync: local.join(spelled).join("Sync"),
                state,
                documents: fixture.join("Documents"),
                stop: Ok(()),
                isolated: false,
                events: Default::default(),
                armed: true,
                notice_launch: None,
                stopped_at: Default::default(),
                notice_done: Default::default(),
                purged: Default::default(),
                drafts: Default::default(),
                notice: Default::default(),
            }
        }
        fn event(&self, name: &'static str) {
            self.events.borrow_mut().push(name);
        }
        fn events(&self) -> Vec<&'static str> {
            self.events.borrow().clone()
        }
        /// Nothing of the fixture was removed.
        fn untouched(&self) -> bool {
            self.state.join("settings.json").exists()
                && self.state.join("reader/index.bin").exists()
                && self.roots[1].join("reader-layout.json").exists()
                && self.state.join("Sync/config/cert.pem").exists()
        }
    }
    impl WindowsHost for FakeHost {
        fn roots(&self) -> Vec<PathBuf> {
            self.event("roots");
            self.roots.clone()
        }
        fn sync_state_directory(&self) -> anyhow::Result<PathBuf> {
            Ok(self.sync.clone())
        }
        fn stop_sync(&self) -> anyhow::Result<()> {
            self.event("stop");
            self.stopped_at.set(Some(std::time::Instant::now()));
            assert!(
                self.untouched(),
                "Sync is stopped before anything is removed"
            );
            self.stop.map_err(anyhow::Error::msg)
        }
    }
    impl HookHost for FakeHost {
        type Plan = Plan;
        type Report = Report;

        fn isolated_profile(&self) -> bool {
            self.isolated
        }
        fn remove_registrations(&self) {
            self.event("registrations");
        }
        fn state_directory(&self) -> Option<PathBuf> {
            self.event("state");
            Some(self.state.clone())
        }
        fn draft_paths(&self, state: &Path) -> Vec<PathBuf> {
            draft_spellings(state)
        }
        fn prepare_hook_purge(&self) -> anyhow::Result<Plan> {
            let plan = windows_retention_plan(self)?;
            stop_windows_sync(self)?;
            Ok(plan)
        }
        fn purge(
            &self,
            plan: Plan,
            state: Option<PathBuf>,
            _: std::time::Duration,
        ) -> anyhow::Result<Report> {
            Ok(purge_planned(
                &plan,
                state.as_deref(),
                &self.documents,
                &self.documents,
            ))
        }
        fn kept_drafts_notice(&self, report: &Report) -> Option<String> {
            kept_drafts_notice(report, NOTICE_DIALOG)
        }
        fn fallback_drafts_notice(&self, drafts: &[PathBuf]) -> Option<String> {
            drafts_stay_notice(drafts)
        }
        fn remove_leftovers(
            &self,
            drafts: &[PathBuf],
            remove: bool,
            notify: bool,
            sync_unverified: bool,
        ) -> Launch {
            self.event(match (remove, notify, sync_unverified) {
                (_, _, true) => "sync warning",
                (false, _, false) => "notice",
                (true, false, false) => "leftovers",
                (true, true, false) => "leftovers+notice",
            });
            *self.drafts.borrow_mut() = drafts.to_vec();
            if remove && self.notice_launch.is_some() {
                assert!(
                    self.purged.load(std::sync::atomic::Ordering::SeqCst)
                        && !self.state.join("settings.json").exists(),
                    "the removing cleanup is launched after the purge has finished"
                );
            }
            let armed = self.armed;
            match self.notice_launch {
                Some(delay) if !remove && !sync_unverified => {
                    let done = self.notice_done.clone();
                    Launch::Running(std::thread::spawn(move || {
                        std::thread::sleep(delay);
                        done.store(true, std::sync::atomic::Ordering::SeqCst);
                        armed
                    }))
                }
                _ => Launch::Done(armed),
            }
        }
        fn show_notice(&self, notice: &str) {
            *self.notice.borrow_mut() = Some(notice.to_owned());
        }
    }

    /// The hook verifies the Sync stop before purging app data and keeps both
    /// Sync identity folders inside the state root.
    #[test]
    fn windows_hook_stops_sync_first_and_keeps_its_identity_in_the_state_root() {
        let fixture = tempfile::tempdir().unwrap();
        let host = FakeHost::new(fixture.path());
        let report = windows_hook(&host).unwrap();
        assert_eq!(
            host.events(),
            [
                "state",
                "notice",
                "registrations",
                "roots",
                "stop",
                "leftovers"
            ]
        );
        assert!(!host.state.join("settings.json").exists(), "{report:?}");
        assert!(!host.state.join("reader").exists(), "{report:?}");
        assert!(!host.roots[1].exists(), "{report:?}");
        assert_eq!(
            std::fs::read_to_string(host.sync.join("config/cert.pem")).unwrap(),
            "certificate"
        );
        assert!(host.sync.join("sidecar.json").exists());
        assert!(host.state.join("SyncDirect/direct.json").exists());
        assert_eq!(report.kept_for_sync, vec![host.state.clone()]);
        assert!(report.removed.contains(&host.roots[1]), "{report:?}");
        assert!(report.failed.is_empty(), "{report:?}");
    }

    /// #3319: the hook cannot veto Velopack, so it removes shell entries
    /// when stopping Sync fails, while keeping drafts and app data.
    #[test]
    fn windows_hook_removes_registrations_when_sync_cannot_be_stopped() {
        let fixture = tempfile::tempdir().unwrap();
        let mut host = FakeHost::new(fixture.path());
        host.stop = Err("Sync helper is not answering");
        let draft = host.state.join("editor-drafts/unsaved.json");
        write(&draft, "unsaved");
        let error = windows_hook(&host).unwrap_err();
        assert!(format!("{error:#}").contains("not answering"), "{error:#}");
        assert_eq!(
            host.events(),
            [
                "state",
                "notice",
                "registrations",
                "roots",
                "stop",
                "sync warning"
            ]
        );
        assert!(host.untouched());
        assert_eq!(std::fs::read_to_string(draft).unwrap(), "unsaved");
    }

    #[test]
    fn windows_settings_preflight_refuses_failed_sync_stop() {
        let fixture = tempfile::tempdir().unwrap();
        let mut host = FakeHost::new(fixture.path());
        host.stop = Err("Task Scheduler unavailable");
        let update = fixture.path().join("BeFeast.Okilum/Update.exe");
        write(&update, "");
        let error = preflight_windows_uninstall(&host, &update).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("could not stop and unregister Sync"));
        assert!(message.contains("Task Scheduler unavailable"));
        assert_eq!(host.events(), ["roots", "state", "stop"]);
        assert!(host.untouched());

        let host = FakeHost::new(fixture.path());
        assert!(preflight_windows_uninstall(&host, &update).is_ok());
        assert_eq!(host.events(), ["roots", "state", "stop"]);
        assert!(host.untouched());
    }

    #[test]
    fn windows_settings_preflight_refuses_a_moved_install_over_retained_data() {
        let fixture = tempfile::tempdir().unwrap();
        let host = FakeHost::new(fixture.path());
        let moved_root = &host.state;
        let update = moved_root.join("Update.exe");
        write(&update, "uninstaller");
        write(&moved_root.join("current/sq.version"), "installed");
        let error = preflight_windows_uninstall(&host, &update).unwrap_err();
        assert!(error.to_string().contains("overlaps retained Sync data"));
        assert_eq!(host.events(), ["roots", "state"]);
        assert!(host.untouched());

        let mut host = FakeHost::new(fixture.path());
        host.state = fixture.path().join("Moved");
        let update = host.state.join("Update.exe");
        write(&update, "uninstaller");
        write(&host.state.join("editor-drafts/unsaved.json"), "unsaved");
        assert!(preflight_windows_uninstall(&host, &update).is_err());
        assert_eq!(host.events(), ["roots", "state"]);
    }

    /// An unresolvable kept path or root leaves Sync and app data alone.
    #[test]
    fn windows_hook_keeps_app_data_when_a_path_cannot_be_resolved() {
        let fixture = tempfile::tempdir().unwrap();
        let mut host = FakeHost::new(fixture.path());
        host.sync = PathBuf::from("Okilum").join("Sync");
        assert!(windows_hook(&host).is_err());
        assert_eq!(
            host.events(),
            ["state", "notice", "registrations", "roots", "sync warning"]
        );
        assert!(host.untouched());
        // A dangling link as the final component of a root (#3112 review).
        #[cfg(unix)]
        {
            let host = FakeHost::new(fixture.path());
            let config = host.roots[1].clone();
            std::fs::remove_dir_all(&config).unwrap();
            std::os::unix::fs::symlink(fixture.path().join("gone"), &config).unwrap();
            assert!(windows_hook(&host).is_err());
            assert_eq!(
                host.events(),
                ["state", "notice", "registrations", "roots", "sync warning"]
            );
            assert!(host.state.join("settings.json").exists());
            assert!(std::fs::symlink_metadata(&config).is_ok(), "link kept");
        }
    }

    /// An isolated Reader profile never touches the account's Sync task, and
    /// still keeps its identity.
    #[test]
    fn windows_hook_in_an_isolated_profile_never_stops_sync() {
        let fixture = tempfile::tempdir().unwrap();
        let mut host = FakeHost::new(fixture.path());
        host.isolated = true;
        windows_hook(&host).unwrap();
        assert_eq!(
            host.events(),
            ["state", "notice", "registrations", "roots", "leftovers"]
        );
        assert!(host.sync.join("config/cert.pem").exists());
        assert!(!host.state.join("settings.json").exists());
    }

    /// `mklink /J`: junctions need no privilege, unlike directory symlinks.
    #[cfg(windows)]
    fn junction(link: &Path, target: &Path) {
        let status = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J {}", link.display());
        assert!(std::fs::symlink_metadata(link)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[cfg(windows)]
    fn is_link(path: &Path) -> bool {
        std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink())
    }

    /// #3112 review: a dangling junction as the final component of a root
    /// (`%APPDATA%\okilum`) refuses in the production hook before Sync is
    /// stopped. App data and the junction stay.
    #[cfg(windows)]
    #[test]
    fn windows_hook_refuses_a_dangling_junction_root() {
        let fixture = tempfile::tempdir().unwrap();
        let host = FakeHost::new(fixture.path());
        let config = host.roots[1].clone();
        std::fs::remove_dir_all(&config).unwrap();
        let gone = fixture.path().join("gone");
        std::fs::create_dir_all(&gone).unwrap();
        junction(&config, &gone);
        std::fs::remove_dir(&gone).unwrap();
        let error = windows_hook(&host).unwrap_err();
        assert!(format!("{error:#}").contains("cannot resolve"), "{error:#}");
        assert_eq!(
            host.events(),
            ["state", "notice", "registrations", "roots", "sync warning"]
        );
        assert!(host.state.join("settings.json").exists());
        assert!(host.state.join("Sync/config/cert.pem").exists());
        assert!(is_link(&config), "the junction stays");
    }

    /// #3109 FIX FIRST: 8.3 short names (CI temp is often `RUNNER~1`) and
    /// long names spell the same folder.
    #[cfg(windows)]
    #[test]
    fn windows_short_names_match_their_long_spelling() {
        use std::os::windows::process::CommandExt as _;
        let fixture = tempfile::tempdir().unwrap();
        let long = std::fs::canonicalize(fixture.path())
            .unwrap()
            .join("LongLocalAppData");
        let state = long.join("okilum");
        write(&state.join("Sync/config/cert.pem"), "certificate");
        let output = std::process::Command::new("cmd")
            .raw_arg(format!(
                "/C for %I in (\"{}\") do @echo %~sI",
                long.display().to_string().trim_start_matches(r"\\?\")
            ))
            .output()
            .unwrap();
        let short = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
        // Where 8.3 names are disabled `short` is the long spelling.
        assert!(short.is_absolute() && short.exists(), "{output:?}");
        let documents = fixture.path().join("Documents");
        for (root_base, keep_base) in [(&short, &long), (&long, &short)] {
            write(&state.join("settings.json"), "{}");
            let root = root_base.join("okilum");
            let keep = vec![keep_base.join("Okilum").join("Sync")];
            let plan = Plan::keeping(std::slice::from_ref(&root), &keep).unwrap();
            let report = purge_planned(&plan, None, &documents, &documents);
            assert!(report.failed.is_empty(), "{report:?}");
            assert!(!state.join("settings.json").exists(), "{report:?}");
            assert_eq!(
                std::fs::read_to_string(state.join("Sync/config/cert.pem")).unwrap(),
                "certificate"
            );
        }
    }

    #[test]
    fn a_refused_sync_stop_removes_nothing() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state/okilum");
        write(&state.join("settings.json"), "{}");
        let fixture_roots = vec![state.clone()];
        let documents = state.parent().unwrap().join("Documents");
        let mut stopped = false;
        let outcome = stop_then_remove(
            || -> anyhow::Result<()> {
                anyhow::bail!("recovery pending: Sync helper is not answering")
            },
            |()| purge(&fixture_roots, Some(&state), &documents, &documents),
        );
        assert!(outcome.is_err());
        assert!(state.join("settings.json").exists(), "nothing was purged");
        // Positive control: once Sync is stopped the same purge runs.
        let report = stop_then_remove(
            || {
                stopped = true;
                Ok(())
            },
            |()| purge(&fixture_roots, Some(&state), &documents, &documents),
        )
        .unwrap();
        assert!(stopped);
        assert_eq!(report.removed, vec![state.clone()]);
        assert!(!state.exists());
    }

    #[test]
    fn macos_uninstall_purges_only_after_confirmed_trash_move() {
        for (refused, expected) in [
            (
                Some("trash"),
                &["preflight", "stop", "discover", "trash"][..],
            ),
            (Some("preflight"), &["preflight"][..]),
            (Some("stop"), &["preflight", "stop"][..]),
            (
                None,
                &["preflight", "stop", "discover", "trash", "purge"][..],
            ),
        ] {
            let fixture = tempfile::tempdir().unwrap();
            let app = fixture.path().join("Okilum.app");
            let trashed = fixture.path().join("trashed.app");
            let settings = fixture.path().join("state/settings.json");
            write(&app.join("Contents/Info.plist"), "plist");
            write(&settings, "{}");
            let calls = std::cell::RefCell::new(Vec::new());
            let effect = |step| -> anyhow::Result<()> {
                calls.borrow_mut().push(step);
                anyhow::ensure!(refused != Some(step), "{step} refused");
                Ok(())
            };
            let result = macos_uninstall(
                || {
                    effect("preflight")?;
                    Ok((app.clone(), "com.befeast.okilum".to_owned()))
                },
                || effect("stop"),
                || effect("discover").unwrap(),
                |path| {
                    effect("trash")?;
                    std::fs::rename(path, &trashed)?;
                    Ok(())
                },
                |(), id, ()| {
                    effect("purge").unwrap();
                    assert_eq!(id, "com.befeast.okilum");
                    std::fs::remove_file(&settings).unwrap();
                },
            );
            if refused.is_some() {
                assert_eq!(
                    std::fs::read_to_string(&settings).ok().as_deref(),
                    Some("{}"),
                    "settings must survive a refused {refused:?}"
                );
                assert!(app.is_dir());
                let error = result.unwrap_err();
                if refused == Some("trash") {
                    let message = format!("{error:#}");
                    assert!(message.contains("Your data was kept."));
                    assert!(message.contains("Sync was stopped"));
                    assert!(message.contains("trash refused"));
                }
            } else {
                result.unwrap();
                assert!(!settings.exists());
                assert!(trashed.is_dir() && !app.exists());
            }
            assert_eq!(*calls.borrow(), expected, "refused stage: {refused:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn macos_cleanup_waits_for_exit_and_removes_only_okilum() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path().join("home");
        let lib = home.join("Library");
        let bin = fixture.path().join("bin");
        let calls = fixture.path().join("defaults.log");
        // A fake `defaults` records calls without touching the user's preferences.
        write(
            &bin.join("defaults"),
            &format!("#!/bin/sh\necho \"$@\" >> '{}'\nexit 0\n", calls.display()),
        );
        std::fs::set_permissions(bin.join("defaults"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let app = home.join(".Trash/Okilum.app");
        write(&app.join("Contents/Info.plist"), "plist");
        for path in [
            "Preferences/com.befeast.okilum.plist",
            "Saved Application State/com.befeast.okilum.savedState/data.data",
            "HTTPStorages/com.befeast.okilum/x",
            "Caches/com.befeast.okilum/org.sparkle-project.Sparkle/x",
            "Logs/DiagnosticReports/okilum-2026-10-10.ips",
            "Logs/DiagnosticReports/Other-2026.ips",
            "Preferences/com.other.app.plist",
        ] {
            write(&lib.join(path), "x");
        }
        // A pid that has already exited, so the wait loop returns at once.
        let exited = std::process::Command::new("true").spawn().unwrap();
        let pid = exited.id();
        let mut exited = exited;
        exited.wait().unwrap();
        // #1284: the quit line written after the purge.
        let state = lib.join("Application Support/com.befeast.okilum");
        write(
            &state.join("reader-diagnostic.log"),
            "{\"phase\":\"app_quit\"}\n",
        );
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", MACOS_CLEANUP, "okilum-uninstall"])
            .arg("com.befeast.okilum")
            .arg(pid.to_string())
            .arg(&state)
            .env("HOME", &home)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .status()
            .unwrap();
        assert!(status.success());
        assert!(std::fs::read_to_string(&calls)
            .unwrap()
            .contains("delete com.befeast.okilum"));
        for gone in [
            "Preferences/com.befeast.okilum.plist",
            "Saved Application State/com.befeast.okilum.savedState",
            "HTTPStorages/com.befeast.okilum",
            "Caches/com.befeast.okilum",
            "Logs/DiagnosticReports/okilum-2026-10-10.ips",
        ] {
            assert!(!lib.join(gone).exists(), "{gone}");
        }
        assert!(
            lib.join("Logs/DiagnosticReports/Other-2026.ips").exists(),
            "positive control"
        );
        assert!(
            lib.join("Preferences/com.other.app.plist").exists(),
            "positive control"
        );
        assert!(!state.exists(), "the quit log and its now empty folder");
        assert!(
            app.join("Contents/Info.plist").exists(),
            "the bundle stays in Trash"
        );

        // A state folder holding anything besides the log keeps it (a vault
        // there is never touched); only the log goes.
        write(&state.join("reader-diagnostic.log"), "x");
        write(&state.join("Notes/note.md"), "keep");
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", MACOS_CLEANUP, "okilum-uninstall"])
            .arg("com.befeast.okilum")
            .arg(pid.to_string())
            .arg(&state)
            .env("HOME", &home)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .status()
            .unwrap();
        assert!(status.success());
        assert!(!state.join("reader-diagnostic.log").exists());
        assert_eq!(
            std::fs::read_to_string(state.join("Notes/note.md")).unwrap(),
            "keep"
        );

        // A missing or foreign bundle ID must never clean the production domain.
        write(&lib.join("Preferences/com.befeast.okilum.plist"), "x");
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", MACOS_CLEANUP, "okilum-uninstall"])
            .arg("com.other.app")
            .arg(pid.to_string())
            .env("HOME", &home)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .status()
            .unwrap();
        assert!(status.success());
        assert!(lib.join("Preferences/com.befeast.okilum.plist").exists());
    }

    /// Production code that computes a base directory, per source file. A new
    /// site means the app may write somewhere the uninstaller does not know:
    /// add it to docs/uninstall.md and `roots()` (or the OS-specific removal),
    /// then update this list.
    const BASE_DIRECTORY_SITES: &[(&str, usize)] = &[
        ("crates/okilum-shell/src/linux_sprint.rs", 5),
        // KDE's marked launcher is removed through the same backend that
        // writes it. Linux also looks up the installed AppImage launcher.
        ("crates/okilum-shell/src/draft_shortcut/kde.rs", 1),
        ("crates/okilum-shell/src/draft_shortcut/linux.rs", 1),
        // Hyprland's config folder: uninstall removes Okilum's binding file
        // and include block there (docs/uninstall.md, New draft shortcut).
        (
            "crates/okilum-shell-platform/src/draft_shortcut_hyprland.rs",
            2,
        ),
        // Explicit macOS Sync QA validates HOME inside its caller-owned profile;
        // it adds no account root. See the isolated QA inventory in uninstall.md.
        ("crates/okilum-shell/src/lib.rs", 1),
        // Roots, the Linux sync units,
        // the drafts export, the macOS home, and the places removed after the
        // purge that exports must avoid (macOS Library, Velopack's install
        // folder; all in the inventory).
        ("crates/okilum-shell/src/app_footprint.rs", 10),
        // Windows crash dumps and the Velopack log folder.
        ("crates/okilum-shell-platform/src/windows_uninstall.rs", 1),
        // The macOS terminal command is removed separately as an owned file.
        ("crates/okilum-shell-kit/src/macos_cli/mod.rs", 1),
        // Suggests ~/Downloads in the export dialog: the user picks the target.
        ("crates/okilum-shell-brain/src/brain/context_ui.rs", 1),
        // Brain outboxes and profile: all under the `~/.config/okilum` root.
        (
            "crates/okilum-shell-brain/src/brain/discussion_send_outbox.rs",
            2,
        ),
        ("crates/okilum-shell-brain/src/brain/editor_recovery.rs", 2),
        ("crates/okilum-shell-brain/src/brain/native_outbox.rs", 2),
        ("crates/okilum-shell-brain/src/brain/t3_route_outbox.rs", 2),
        ("crates/okilum-shell-brain/src/brain.rs", 2),
        // Looks for installed editors in ~/Applications; reads only.
        ("crates/okilum-shell-platform/src/open_in.rs", 1),
        // Looks for the Okilum PDF helper in ~/Applications on macOS; reads only.
        ("crates/okilum-shell-viewers/src/reader_pdf/tools.rs", 1),
        // Linux editor icons (#1400): reads desktop entries, icon themes and
        // the GTK/KDE icon-theme setting; writes nothing.
        (
            "crates/okilum-shell-platform/src/open_in/icons/desktop.rs",
            3,
        ),
        ("crates/okilum-shell-kit/src/reader_history.rs", 4),
        ("crates/okilum-shell-kit/src/reader_layout.rs", 3),
        // Derived cache base moved from reader_open.rs (#3824); covered by
        // `roots()` via `reader_open::cache_base()`.
        ("crates/okilum-shell-platform/src/reader_cache.rs", 4),
        // Create a new vault suggests ~/Documents in the save
        // dialog (#1357); the user picks the folder, it is theirs.
        ("crates/okilum-shell/src/reader_open.rs", 2),
        // Sync lives under the state root; its systemd unit is removed by
        // the sync controller (Linux part of #974).
        // Managed Sync units share a systemd base. Uninstall checks the same
        // producer path and refuses until the controller has removed its unit.
        (
            "crates/okilum-shell-sync/src/reader_settings_sync/linux_runtime.rs",
            2,
        ),
        // Records the managed AppImage build beside
        // ~/.local/share/okilum/Okilum.AppImage, removed by installation::remove.
        ("crates/okilum-shell/src/updater/appimage.rs", 1),
        // Reads HOME only to say whether the app is in ~/Applications (About,
        // version info); writes nothing there.
        ("crates/okilum-shell/src/version_info.rs", 1),
        // Windows: long-lived children start in the home folder, outside the
        // install folder Velopack renames (#3756); writes nothing there.
        ("crates/okilum-shell-platform/src/child_dir.rs", 1),
        // Moves notes to the system trash; not an app-owned location.
        ("crates/okilum-shell-platform/src/reader_trash_fs.rs", 2),
        // Reads the home folder only to suggest ~/Documents when a new untitled
        // file is saved (the user picks the folder) and to shorten paths to «~»
        // in Recent (#1528); drafts live under the state root.
        ("crates/okilum-shell-platform/src/reader_untitled.rs", 2),
        ("crates/okilum-shell-brain/src/workspace_profile.rs", 2),
        // Moved from okilum-shell by #3241 slice 28 (#3874).
        ("crates/okilum-shell-brain/src/workspace.rs", 1),
        // Agent write proposals and settings use the shared durable state root
        // (#3964), covered by `roots()` via `reader_history::state_directory()`.
        ("crates/okilum-core/src/agent_write.rs", 3),
    ];

    /// Production code only: drop each `#[cfg(test)] mod … { … }` block, which
    /// may sit anywhere in a file. Braces inside string, raw string and char
    /// literals are skipped so `format!("{x}")` or `r#"{"a":1}"#` does not
    /// unbalance the match.
    fn strip_test_modules(text: &str) -> String {
        let bytes = text.as_bytes();
        let mut out = String::new();
        let mut start = 0;
        while let Some(found) = text
            .get(start..)
            .and_then(|rest| rest.find("#[cfg(test)]\nmod "))
        {
            let module = start + found;
            out.push_str(&text[start..module]);
            // `#[cfg(test)] mod name;` loads a file and has no body here:
            // skip the declaration alone, not code up to the next `{`.
            let declaration = text[module..].find(';').map(|i| module + i);
            let open = text[module..].find('{').map(|i| module + i);
            if let Some(end) = declaration.filter(|&end| open.is_none_or(|open| end < open)) {
                start = end + 1;
                continue;
            }
            let Some(open) = open else {
                return out;
            };
            let (mut depth, mut at) = (0usize, open);
            while at < bytes.len() {
                match bytes[at] {
                    // r"…", r#"…"#: no escapes; ends at a quote and as many #.
                    b'r' if at == 0
                        || !(bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_') =>
                    {
                        let hashes = bytes[at + 1..].iter().take_while(|&&b| b == b'#').count();
                        if bytes.get(at + 1 + hashes) == Some(&b'"') {
                            let close: Vec<u8> = std::iter::once(b'"')
                                .chain(std::iter::repeat_n(b'#', hashes))
                                .collect();
                            let body = at + 2 + hashes;
                            at = bytes[body..]
                                .windows(close.len())
                                .position(|w| w == close.as_slice())
                                .map_or(bytes.len(), |i| body + i + close.len() - 1);
                        }
                    }
                    b'"' => {
                        at += 1;
                        while at < bytes.len() && bytes[at] != b'"' {
                            at += if bytes[at] == b'\\' { 2 } else { 1 };
                        }
                    }
                    b'\'' if bytes.get(at + 2) == Some(&b'\'') => at += 2,
                    b'{' => depth += 1,
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                at += 1;
            }
            start = at + 1;
        }
        out.push_str(&text[start.min(text.len())..]);
        out
    }

    #[test]
    fn strip_test_modules_skips_braces_and_quotes_in_raw_strings() {
        let text = "a dirs::x\n#[cfg(test)]\nmod tests {\n const J: &str = r#\"{\"z\":1,\"a\":{}}\"#;\n const R: &str = r\"}\";\n fn f() { dirs::y }\n}\nb dirs::z\n";
        let production = strip_test_modules(text);
        assert_eq!(production.matches("dirs::").count(), 2, "{production}");
        assert!(production.contains("b dirs::z"), "{production}");
        // An unterminated module at the end must not slice out of bounds.
        let open = "x\n#[cfg(test)]\nmod t { r#\"";
        assert_eq!(strip_test_modules(open), "x\n");
    }

    #[test]
    fn strip_test_modules_skips_only_an_out_of_line_test_module_declaration() {
        // main.rs declares `#[cfg(test)] mod x_tests;` (file module) before
        // production code; that code must still be scanned.
        let text = "#[cfg(test)]\nmod conformance_tests;\nmod a;\nfn f() { dirs::x }\n#[cfg(test)]\nmod t {\n fn g() { dirs::y }\n}\nfn h() { dirs::z }\n";
        let production = strip_test_modules(text);
        assert_eq!(production.matches("dirs::").count(), 2, "{production}");
        assert!(!production.contains("conformance_tests"), "{production}");
        assert!(production.contains("dirs::x") && production.contains("dirs::z"));
    }

    #[test]
    fn strip_test_modules_keeps_code_after_a_mid_file_test_module() {
        let text = "a dirs::x\n#[cfg(test)]\nmod tests {\n fn f() { let _ = format!(\"{}\", '{'); dirs::y }\n}\nb dirs::z\n";
        let production = strip_test_modules(text);
        assert_eq!(production.matches("dirs::").count(), 2, "{production}");
        assert!(
            production.contains("b dirs::z"),
            "positive control: code after the module stays"
        );
    }

    /// #3308: exec denial must return to the running image and leave its launcher.
    #[cfg(target_os = "linux")]
    #[test]
    fn exec_denial_continues_the_running_image() {
        use std::os::unix::fs::PermissionsExt;
        const NAME: &str = "app_footprint::tests::exec_denial_continues_the_running_image";
        let home = tempfile::tempdir().unwrap();
        let legacy = home.path().join("Applications/Okilum.AppImage");
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, b"legacy image").unwrap();
        std::fs::set_permissions(&legacy, std::fs::Permissions::from_mode(0o755)).unwrap();
        okilum_appimage::desktop::install(home.path(), &legacy).unwrap();
        let (desktop, _) = okilum_appimage::desktop::paths(home.path()).unwrap();
        let before = std::fs::read(&desktop).unwrap();
        if std::env::var_os("OKILUM_EXEC_DENIED").is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([NAME, "--exact"])
                .env("OKILUM_EXEC_DENIED", "1")
                .env("HOME", home.path())
                .env("XDG_DATA_HOME", "")
                .env("APPIMAGE", &legacy)
                .status()
                .unwrap();
            assert!(status.success(), "{status}");
            assert_eq!(std::fs::read(&legacy).unwrap(), b"legacy image");
            assert_eq!(std::fs::read(&desktop).unwrap(), before);
            assert!(!okilum_appimage::installation::paths(home.path())
                .unwrap()
                .0
                .exists());
            return;
        }
        deny_execve_in_this_thread();
        enter_managed_appimage();
    }

    #[cfg(target_os = "linux")]
    fn deny_execve_in_this_thread() {
        use libc::{sock_filter, sock_fprog};
        let mut filter = [
            sock_filter {
                code: (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16,
                jt: 0,
                jf: 0,
                k: 0,
            },
            sock_filter {
                code: (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16,
                jt: 2,
                jf: 0,
                k: libc::SYS_execve as u32,
            },
            sock_filter {
                code: (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16,
                jt: 1,
                jf: 0,
                k: libc::SYS_execveat as u32,
            },
            sock_filter {
                code: (libc::BPF_RET | libc::BPF_K) as u16,
                jt: 0,
                jf: 0,
                k: 0x7fff_0000,
            },
            sock_filter {
                code: (libc::BPF_RET | libc::BPF_K) as u16,
                jt: 0,
                jf: 0,
                k: 0x0005_0000 | (libc::EACCES as u32),
            },
        ];
        let prog = sock_fprog {
            len: filter.len() as u16,
            filter: filter.as_mut_ptr(),
        };
        unsafe {
            assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
            assert_eq!(
                libc::prctl(
                    libc::PR_SET_SECCOMP,
                    libc::SECCOMP_MODE_FILTER,
                    &prog as *const sock_fprog,
                    0,
                    0
                ),
                0
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn managed_appimage_uninstall_removes_installation_and_update_artifacts() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let download = home.path().join("download.AppImage");
        std::fs::write(&download, b"not executed").unwrap();
        std::fs::set_permissions(&download, std::fs::Permissions::from_mode(0o755)).unwrap();
        let image = okilum_appimage::installation::install(home.path(), &download, 7547).unwrap();
        let (_, command) = okilum_appimage::installation::paths(home.path()).unwrap();
        let (desktop, icon) = okilum_appimage::desktop::paths(home.path()).unwrap();
        let launcher = okilum_appimage::desktop::launcher(home.path()).unwrap();
        let dir = image.parent().unwrap();
        let sha = "ab19d21cafb723d7b0b5bdfb35fc84c7674924e85b21fdafad4e98f023da7601";
        let b64 = "T2tpbHVtLkFwcEltYWdl";
        let stage = dir.join(format!(".okilum-update-{sha}-x"));
        std::fs::create_dir(&stage).unwrap();
        std::fs::set_permissions(&stage, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(stage.join("previous.AppImage"), b"rollback").unwrap();
        let binding = stage.join("target.json");
        let meta = format!("{{\"schema\":1,\"name_b64\":\"{b64}\",\"name_sha256\":\"{sha}\"}}");
        std::fs::write(&binding, meta).unwrap();
        std::fs::set_permissions(&binding, std::fs::Permissions::from_mode(0o600)).unwrap();
        let expected = vec![desktop, icon, launcher, image.clone(), command];
        assert_eq!(desktop_payload(home.path()), expected);
        let mut report = Report::default();
        remove_appimage_desktop(home.path(), &mut report);
        assert_eq!(report.removed, expected);
        assert!(report.failed.is_empty());
        assert!(!dir.exists());
        assert!(download.exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn appimage_desktop_lifecycle_reports_exact_owned_files_and_keeps_foreign_payloads() {
        use std::os::unix::fs::PermissionsExt;
        let sandbox = tempfile::tempdir().unwrap();
        let home = sandbox.path().join("isolated-home");
        let image = sandbox.path().join("first image.AppImage");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(&image, b"not executed").unwrap();
        std::fs::set_permissions(&image, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (desktop, icon) = okilum_appimage::desktop::paths(&home).unwrap();
        let launcher = okilum_appimage::desktop::launcher(&home).unwrap();
        let peer = desktop.parent().unwrap().join("okilum.desktop");
        std::fs::create_dir_all(peer.parent().unwrap()).unwrap();
        std::fs::write(&peer, b"distribution launcher").unwrap();
        okilum_appimage::desktop::install(&home, &image).unwrap();
        let initial = std::fs::read(&desktop).unwrap();
        okilum_appimage::desktop::install(&home, &image).unwrap();
        assert_eq!(std::fs::read(&desktop).unwrap(), initial);
        assert_eq!(
            desktop_payload(&home),
            vec![desktop.clone(), icon.clone(), launcher.clone()]
        );
        let moved = sandbox.path().join("updated image.AppImage");
        std::fs::rename(&image, &moved).unwrap();
        okilum_appimage::desktop::install(&home, &moved).unwrap();
        let entry = std::fs::read_to_string(&desktop).unwrap();
        assert!(!entry.contains("updated image.AppImage"));
        assert!(!entry.contains("first image.AppImage"));
        assert_eq!(
            entry
                .matches(&launcher.to_string_lossy().to_string())
                .count(),
            4
        );
        assert!(entry.contains("--new-draft"));
        let script = std::fs::read_to_string(&launcher).unwrap();
        assert!(script.contains("updated image.AppImage"));
        assert!(!script.contains("first image.AppImage"));
        let mut report = Report::default();
        remove_appimage_desktop(&home, &mut report);
        assert_eq!(
            report.removed,
            vec![desktop.clone(), icon.clone(), launcher]
        );
        assert!(report.failed.is_empty());
        assert_eq!(std::fs::read(&peer).unwrap(), b"distribution launcher");
        let mut repeated = Report::default();
        remove_appimage_desktop(&home, &mut repeated);
        assert_eq!(repeated, Report::default());
        std::fs::write(&desktop, b"foreign launcher").unwrap();
        std::fs::write(&icon, b"foreign icon").unwrap();
        assert!(okilum_appimage::desktop::install(&home, &moved).is_err());
        let mut refused = Report::default();
        remove_appimage_desktop(&home, &mut refused);
        assert!(refused.removed.is_empty());
        assert_eq!(refused.failed.len(), 2);
        assert_eq!(std::fs::read(&desktop).unwrap(), b"foreign launcher");
        assert_eq!(std::fs::read(&icon).unwrap(), b"foreign icon");
    }

    /// #3329: install, detect and remove follow the process data root.
    #[cfg(target_os = "linux")]
    #[test]
    fn appimage_paths_follow_the_process_xdg_data_home() {
        const CHILD: &str = "OKILUM_XDG_DATA_HOME_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let home = PathBuf::from(std::env::var_os("HOME").unwrap());
            let data = PathBuf::from(std::env::var_os("XDG_DATA_HOME").unwrap());
            let image = PathBuf::from(std::env::var_os("OKILUM_IMAGE").unwrap());
            okilum_appimage::desktop::install(&home, &image).unwrap();
            let (desktop, icon) = okilum_appimage::desktop::paths(&home).unwrap();
            assert_eq!(desktop, data.join("applications/okilum-appimage.desktop"));
            assert_eq!(
                icon,
                data.join("icons/hicolor/scalable/apps/okilum-appimage.svg")
            );
            assert!(desktop.is_file() && icon.is_file());
            assert!(!home
                .join(".local/share/applications/okilum-appimage.desktop")
                .exists());
            let (managed, command) = okilum_appimage::installation::paths(&home).unwrap();
            assert_eq!(managed, data.join("okilum/Okilum.AppImage"));
            assert_eq!(command, home.join(".local/bin/okilum"));
            let removed = desktop_payload(&home);
            assert!(removed
                .iter()
                .all(|path| path.starts_with(&data) || path == &command));
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let sandbox = tempfile::tempdir().unwrap();
        let home = sandbox.path().join("home");
        let data = sandbox.path().join("data");
        std::fs::create_dir(&home).unwrap();
        let image = sandbox.path().join("Okilum.AppImage");
        std::fs::write(&image, b"not executed").unwrap();
        std::fs::set_permissions(&image, std::fs::Permissions::from_mode(0o755)).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "app_footprint::tests::appimage_paths_follow_the_process_xdg_data_home",
                "--exact",
            ])
            .env(CHILD, "1")
            .env("HOME", &home)
            .env("XDG_DATA_HOME", &data)
            .env("OKILUM_IMAGE", &image)
            .status()
            .unwrap();
        assert!(status.success(), "{status}");
        assert!(data.join("applications/okilum-appimage.desktop").is_file());
        assert!(!home
            .join(".local/share/applications/okilum-appimage.desktop")
            .exists());
    }

    #[test]
    fn every_base_directory_in_production_code_is_in_the_uninstall_inventory() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut found = Vec::new();
        // okilum-shell is being split into okilum-shell-* crates (#3241): scan
        // every one of them, so moving a module cannot hide a base directory.
        let mut crate_dirs = vec![root.join("crates/okilum-core/src")];
        for entry in std::fs::read_dir(root.join("crates")).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == "okilum-shell" || name.starts_with("okilum-shell-") {
                crate_dirs.push(entry.path().join("src"));
            }
        }
        assert!(
            crate_dirs.len() >= 3,
            "okilum-shell and okilum-shell-kit are scanned"
        );
        for crate_dir in crate_dirs {
            let mut stack = vec![crate_dir];
            while let Some(dir) = stack.pop() {
                for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        stack.push(path);
                        continue;
                    }
                    let name = path.to_string_lossy();
                    if !name.ends_with(".rs")
                        || name.contains("/tests")
                        || name.ends_with("tests.rs")
                    {
                        continue;
                    }
                    let text = std::fs::read_to_string(&path).unwrap();
                    let production = strip_test_modules(&text);
                    let count = [
                        "dirs::",
                        "\"XDG_STATE_HOME\"",
                        "\"XDG_CONFIG_HOME\"",
                        "\"XDG_CACHE_HOME\"",
                        "\"XDG_DATA_HOME\"",
                        "var_os(\"HOME\")",
                    ]
                    .iter()
                    .map(|needle| production.matches(needle).count())
                    .sum::<usize>();
                    if count > 0 {
                        let relative = path
                            .strip_prefix(&root)
                            .unwrap()
                            .to_string_lossy()
                            .replace('\\', "/");
                        found.push((relative, count));
                    }
                }
            }
        }
        found.sort();
        let mut expected: Vec<(String, usize)> = BASE_DIRECTORY_SITES
            .iter()
            .map(|(path, count)| ((*path).to_owned(), *count))
            .collect();
        expected.sort();
        let only_in_code: Vec<_> = found.iter().filter(|s| !expected.contains(s)).collect();
        let only_in_list: Vec<_> = expected.iter().filter(|s| !found.contains(s)).collect();
        assert_eq!(
            found, expected,
            "in code, not in BASE_DIRECTORY_SITES: {only_in_code:?}; \
             in BASE_DIRECTORY_SITES, not in code: {only_in_list:?}. \
             A file moved between crates (#3241) only needs its path here; \
             a new base directory also needs docs/uninstall.md and roots()"
        );
    }
}
