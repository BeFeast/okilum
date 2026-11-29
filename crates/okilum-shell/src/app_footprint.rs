//! Everything Okilum creates on this machine outside the user's vaults, and its
//! removal on uninstall (#974). The inventory is docs/uninstall.md; the source
//! gate test below fails when code computes a new base directory that the
//! inventory and `roots()` do not know about.
// Windows runs the purge from the Velopack hook, Linux from
// `okilum --uninstall-data`, macOS from Settings → About → Uninstall Okilum….
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
use okilum_shell_kit::macos_cli;

/// Prefix of the per-run full-text search sessions in the system temp dir.
pub(crate) const SEARCH_SESSION_PREFIX: &str = "okilum-search-session-";
/// Unsaved drafts are exported here before the app's state is removed.
const DRAFT_EXPORT_FOLDER: &str = "Okilum unsaved drafts";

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
    use std::os::unix::process::CommandExt;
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
    let source = PathBuf::from(source);
    // A non-numeric (development) build never replaces a known managed build.
    let build = env!("OKILUM_BUILD_VERSION").parse().unwrap_or(0);
    let target = match okilum_appimage::installation::install(Path::new(&home), &source, build) {
        Ok(target) => target,
        Err(error) => {
            diagnostic_error!("AppImage installation: {error:#}");
            return;
        }
    };
    refresh_desktop_database(Path::new(&home));
    if target == source {
        return;
    }
    let error = std::process::Command::new(&target)
        .args(std::env::args_os().skip(1))
        .env_remove("APPIMAGE")
        .env_remove("APPDIR")
        .env_remove("LD_LIBRARY_PATH")
        .env("APPIMAGE_EXTRACT_AND_RUN", "1")
        .exec();
    // #3308: exec denial (noexec mount, mode) must not kill the image that
    // just launched. Installation already refused to retarget launchers;
    // this is the backstop when the handoff itself is refused.
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        diagnostic_error!(
            "Cannot execute installed AppImage {}: {error}; continuing the current image",
            target.display()
        );
        return;
    }
    diagnostic_error!("Cannot launch installed AppImage: {error}");
    std::process::exit(1);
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
        .spawn(move || {
            if let Err(error) = okilum_appimage::desktop::install(&home, &image) {
                diagnostic_error!("AppImage desktop integration: {error:#}");
                return;
            }
            refresh_desktop_database(&home);
        });
}

#[cfg(target_os = "linux")]
fn refresh_desktop_database(home: &Path) {
    let Ok((desktop, icon)) = okilum_appimage::desktop::paths(home) else {
        return;
    };
    // Optional cache refresh only, never change defaults or MIME associations.
    if let Some(directory) = desktop.parent() {
        let _ = std::process::Command::new("update-desktop-database")
            .arg(directory)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .env_remove("LD_LIBRARY_PATH")
            .env_remove("LD_PRELOAD")
            .status();
    }
    if let Some(theme) = icon
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .filter(|theme| theme.is_dir())
    {
        let _ = std::process::Command::new("gtk-update-icon-cache")
            .args(["--force", "--ignore-theme-index"])
            .arg(theme)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .env_remove("LD_LIBRARY_PATH")
            .env_remove("LD_PRELOAD")
            .status();
    }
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
    refresh_desktop_database(home);
}

#[cfg(all(test, target_os = "linux"))]
fn remove_appimage_desktop(home: &Path, report: &mut Report) {
    apply_appimage_uninstall(
        home,
        okilum_appimage::installation::PreparedUninstall::prepare(home),
        report,
    );
}

/// What an uninstall removed, kept or could not remove; printed for support.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Report {
    pub removed: Vec<PathBuf>,
    pub exported_drafts: Vec<PathBuf>,
    pub kept_holding_vault: Vec<PathBuf>,
    pub failed: Vec<(PathBuf, String)>,
    /// Roots emptied around Sync's retained identity instead of removed (#588).
    pub kept_for_sync: Vec<PathBuf>,
    /// Draft journals whose export was not confirmed: left in place (#3307).
    pub kept_drafts: Vec<KeptDraft>,
    /// Roots emptied around those journals, or left whole, instead of removed.
    pub kept_for_drafts: Vec<PathBuf>,
    /// What still holds kept drafts after the purge, resolved: the drafts
    /// folder and the targets of linked journals. Later cleanup keeps them.
    pub drafts_left: Vec<PathBuf>,
}

/// An unsaved draft the purge left where the app stores it, and why.
#[derive(Debug, PartialEq)]
pub(crate) struct KeptDraft {
    /// The journal (or, when it cannot be listed, the whole drafts folder).
    pub source: PathBuf,
    /// The note the draft belongs to, when the journal says.
    pub note: Option<PathBuf>,
    pub reason: String,
}

/// Notice sizes: the Linux terminal lists every draft; a dialog (the macOS
/// prompt, the Windows fallback message box) lists what fits and counts the
/// rest. Both always name the folder.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) const NOTICE_ALL: usize = usize::MAX;
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) const NOTICE_DIALOG: usize = 4000;

/// What the user is told when drafts were kept instead of exported, or `None`
/// when every unsaved draft was exported. It always names the folders that
/// hold the kept drafts, and lists drafts up to `max_chars` characters.
pub(crate) fn kept_drafts_notice(report: &Report, max_chars: usize) -> Option<String> {
    if report.kept_drafts.is_empty() {
        return None;
    }
    let folders: BTreeSet<String> = report
        .kept_drafts
        .iter()
        .map(|kept| {
            kept.source
                .parent()
                .unwrap_or(&kept.source)
                .display()
                .to_string()
        })
        .collect();
    let total = report.kept_drafts.len();
    let mut notice = format!(
        "{total} unsaved draft(s) could not be saved to Documents/{DRAFT_EXPORT_FOLDER} and \
         were kept in {}:\n",
        folders.into_iter().collect::<Vec<_>>().join(", ")
    );
    let mut listed = 0;
    let mut used = 0;
    for kept in &report.kept_drafts {
        let note = kept
            .note
            .as_deref()
            .map(|note| note.display().to_string())
            .unwrap_or_else(|| "unknown note".into());
        let entry = format!(
            "\n• {note}\n  {}\n  ({})\n",
            kept.source.display(),
            kept.reason
        );
        // An entry too long for what is left is counted; shorter ones that
        // still fit are listed.
        let length = entry.chars().count();
        if used + length > max_chars {
            continue;
        }
        used += length;
        notice.push_str(&entry);
        listed += 1;
    }
    if listed < total {
        notice.push_str(&format!(
            "\n…and {} more in the same folder.\n",
            total - listed
        ));
    }
    notice.push_str(
        "\nThe draft text is the \"text\" field of each file. Installing Okilum again \
         and opening the note also offers to recover it.",
    );
    Some(notice)
}

/// Vault roots recorded in the state dir. Windows stores verbatim prefixes.
fn recorded_vaults(state: &Path) -> Vec<PathBuf> {
    let mut vaults = Vec::new();
    let mut add = |value: &serde_json::Value| {
        if let Some(path) = value.as_str() {
            let plain = path
                .strip_prefix(r"\\?\UNC\")
                .map(|rest| format!(r"\\{rest}"))
                .unwrap_or_else(|| path.strip_prefix(r"\\?\").unwrap_or(path).to_owned());
            vaults.push(PathBuf::from(plain));
        }
    };
    if let Some(session) = read_json(&state.join("update-session.json")) {
        for key in ["recent_roots", "quick_roots"] {
            for root in session[key].as_array().into_iter().flatten() {
                add(root);
            }
        }
        for root in session["last_documents"].as_object().into_iter().flatten() {
            add(&serde_json::Value::String(root.0.clone()));
        }
    }
    if let Some(ui) = read_json(&state.join("reader-ui.json")) {
        for key in ["vaults", "vault_colors"] {
            for root in ui[key].as_object().into_iter().flatten() {
                let root = root.0.strip_prefix("reader:").unwrap_or(root.0);
                add(&serde_json::Value::String(root.to_owned()));
            }
        }
    }
    vaults
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// The editor's recovery journal (`okilum_core::file_editor::Draft`), read
/// as strictly as the editor reads it: a journal the editor would refuse is
/// not a draft the purge may judge, so it is kept.
#[derive(serde::Deserialize)]
#[allow(dead_code)] // `base` is only validated.
struct Journal {
    path: PathBuf,
    base: String,
    text: String,
    #[serde(default)]
    pending_input: bool,
}

/// The editor's drafts folder and what the root purge must not remove while
/// its journals are settled one by one (#3307): the folder entry itself (a
/// link or junction stays a link), the folder it leads to, and the target of
/// every linked journal, all resolved like the plan's roots.
/// The folder is protected even while it does not exist: an editor that
/// starts its first draft during the purge creates it inside a root that is
/// then emptied around it, not removed with it.
#[derive(Debug, Default)]
struct DraftGuard {
    /// `<state>/editor-drafts` as the app spells it.
    folder: Option<PathBuf>,
    /// The folder entry resolved without following it.
    resolved: Option<PathBuf>,
    /// The folder it leads to (itself when not a link), when it exists.
    target: Option<PathBuf>,
    protected: Vec<PathBuf>,
    /// A protected path could not be resolved, or the folder could not be
    /// fully inspected: no root may be removed.
    unresolved: bool,
}

impl DraftGuard {
    fn of(state: &Path) -> Self {
        let folder = state.join("editor-drafts");
        let mut guard = Self::default();
        match resolve_final(&folder) {
            Ok(resolved) => {
                guard.protected.push(resolved.clone());
                guard.resolved = Some(resolved);
            }
            Err(_) => guard.unresolved = true,
        }
        match std::fs::symlink_metadata(&folder) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => guard.unresolved = true,
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    guard.protect(std::fs::canonicalize(&folder));
                }
                guard.target = std::fs::canonicalize(&folder).ok();
                // A linked journal keeps what it leads to; an entry that
                // cannot be inspected might be one, so nothing is removed.
                match std::fs::read_dir(&folder) {
                    Ok(entries) => {
                        for entry in entries {
                            match entry.and_then(|entry| Ok((entry.file_type()?, entry.path()))) {
                                Ok((kind, path)) if kind.is_symlink() => {
                                    guard.protect(std::fs::canonicalize(path))
                                }
                                Ok(_) => {}
                                Err(_) => guard.unresolved = true,
                            }
                        }
                    }
                    Err(_) => guard.unresolved = true,
                }
            }
        }
        guard.folder = Some(folder);
        guard
    }
    fn protect(&mut self, resolved: std::io::Result<PathBuf>) {
        match resolved {
            Ok(path) => self.protected.push(path),
            Err(_) => self.unresolved = true,
        }
    }
    /// Where to settle the journals: the folder as the app spells it while
    /// that path still leads there, else the folder it resolved to (a link
    /// on the way, inside a removed root, may be gone).
    fn settle_at(&self) -> Option<PathBuf> {
        let folder = self.folder.as_ref()?;
        if std::fs::symlink_metadata(folder).is_ok() {
            return Some(folder.clone());
        }
        self.target.clone().or_else(|| self.resolved.clone())
    }
    /// Whether `root` holds a protected path, also through a symlinked root.
    /// A root that cannot be resolved is assumed to hold one.
    fn within(&self, root: &Path) -> bool {
        if self.protected.is_empty() {
            return false;
        }
        let Some(forms) = resolved_forms(root) else {
            return true;
        };
        self.protected
            .iter()
            .any(|kept| forms.iter().any(|form| inside(kept, form, IGNORE_CASE)))
    }
}

/// `path` resolved without following its final component, plus the folder
/// it leads to when it is a link; `None` when either cannot be resolved.
fn resolved_forms(path: &Path) -> Option<Vec<PathBuf>> {
    let mut forms = vec![resolve_final(path).ok()?];
    if std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        forms.push(std::fs::canonicalize(path).ok()?);
    }
    Some(forms)
}

/// Why drafts must not be exported to `export`: the folder lies inside, or
/// holds, something this uninstall removes (Documents redirected into
/// Okilum's own data, or into what is removed after the purge), so the
/// export would be removed with it.
fn export_refused(
    export: &Path,
    plan: &Plan,
    sessions: &[PathBuf],
    later: &[PathBuf],
) -> Option<String> {
    let Some(target) = resolved_forms(export) else {
        return Some("the folder cannot be resolved".into());
    };
    let removed = plan
        .roots
        .iter()
        .filter(|(_, step)| *step != Step::Leave)
        .map(|(root, _)| root)
        .chain(sessions)
        .chain(
            later
                .iter()
                .filter(|path| std::fs::symlink_metadata(path).is_ok()),
        );
    for root in removed {
        let Some(forms) = resolved_forms(root) else {
            return Some(format!("{} cannot be resolved", root.display()));
        };
        let overlaps = target.iter().any(|t| {
            forms
                .iter()
                .any(|f| inside(t, f, IGNORE_CASE) || inside(f, t, IGNORE_CASE))
        });
        if overlaps {
            return Some(format!(
                "the folder overlaps {}, which uninstall removes",
                root.display()
            ));
        }
    }
    None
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
    targets.extend(dirs::data_local_dir().map(|local| local.join("BeFeast.Okilum")));
    targets
}

/// After the roots are purged, settle every journal in the drafts folder:
/// one that equals its note, or whose export was written, flushed and read
/// back, is removed exactly as it was judged; any other is kept and
/// reported. Removal moves the journal aside atomically and compares it
/// again, so a revision a still-running editor published meanwhile is never
/// removed unjudged: it is settled in the next round. The editor's own
/// bookkeeping beside them (`editor_bookkeeping`) is removed unless it holds
/// a protected path; anything else is left alone.
fn settle_drafts(
    folder: &Path,
    export: &Path,
    refused: Option<&str>,
    protected: &[PathBuf],
    report: &mut Report,
) {
    const ROUNDS: usize = 5;
    let mut skip = BTreeSet::new();
    // The export folder is created (and flushed) once; a failure there keeps
    // every draft that needed it, also on later rounds.
    let mut export_folder = None;
    fn keep(report: &mut Report, skip: &mut BTreeSet<PathBuf>, kept: KeptDraft) {
        skip.insert(kept.source.clone());
        report.kept_drafts.push(kept);
    }
    for _ in 0..ROUNDS {
        let entries = match std::fs::read_dir(folder) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => {
                let kept = KeptDraft {
                    source: folder.to_path_buf(),
                    note: None,
                    reason: format!("cannot list the drafts folder: {error}"),
                };
                keep(report, &mut skip, kept);
                return;
            }
        };
        let mut changed = false;
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    // An entry that cannot be listed may be a draft.
                    if !skip.contains(folder) {
                        let kept = KeptDraft {
                            source: folder.to_path_buf(),
                            note: None,
                            reason: format!("cannot list the drafts folder: {error}"),
                        };
                        keep(report, &mut skip, kept);
                    }
                    continue;
                }
            };
            let path = entry.path();
            if skip.contains(&path) {
                continue;
            }
            let kind = entry.file_type();
            if !is_journal(&path) {
                let holds = protected
                    .iter()
                    .any(|kept| resolve_final(&path).is_ok_and(|p| inside(kept, &p, IGNORE_CASE)));
                if editor_bookkeeping(&entry.file_name()) && !holds {
                    match remove_entry(&path, kind.as_ref().ok()) {
                        Ok(()) => report.removed.push(path.clone()),
                        Err(error) => report.failed.push((path.clone(), error.to_string())),
                    }
                }
                skip.insert(path);
                continue;
            }
            if !kind.is_ok_and(|kind| kind.is_file()) {
                let leads = std::fs::canonicalize(&path)
                    .map(|target| format!("; it leads to {}", target.display()))
                    .unwrap_or_default();
                let kept = KeptDraft {
                    source: path,
                    note: None,
                    reason: format!(
                        "the draft is not a plain file and was kept with what it leads to{leads}"
                    ),
                };
                keep(report, &mut skip, kept);
                continue;
            }
            match settle_journal(&path, export, refused, &mut export_folder, report) {
                Settled::Removed => {}
                Settled::Changed => changed = true,
                Settled::Stuck(claim) => {
                    skip.insert(claim);
                }
                Settled::Kept { note, reason } => {
                    let kept = KeptDraft {
                        source: path,
                        note,
                        reason,
                    };
                    keep(report, &mut skip, kept);
                }
            }
        }
        if !changed {
            return;
        }
    }
    // Still changing after every round: whatever is left stays.
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if is_journal(&path) && !skip.contains(&path) {
            let kept = KeptDraft {
                source: path,
                note: None,
                reason: "the draft kept changing while Okilum was uninstalled".into(),
            };
            keep(report, &mut skip, kept);
        }
    }
}

/// A recovery journal: `*.json`, any case (case-insensitive volumes open
/// `<key>.JSON` as the editor's `<key>.json`), and what a journal write in
/// flight or interrupted leaves beside it (`.tmp*`; on Windows
/// `.okilum-save-*.prepared`, `.previous`, `.raced`), which hold journal
/// bytes too.
fn is_journal(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    name.ends_with(".json")
        // A journal write in flight (`tempfile` in the drafts folder): once
        // flushed it holds a whole newer revision, so it is judged too; a
        // partial one does not parse and is kept.
        || name.starts_with(".tmp")
        || (name.starts_with(".okilum-save-")
            && [".prepared", ".previous", ".raced"]
                .iter()
                .any(|suffix| name.ends_with(suffix)))
}

/// What the editor keeps beside its journals: note locks (`*.lock`) and the
/// saved-version history (`source-history`).
fn editor_bookkeeping(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    name.ends_with(".lock") || name == "source-history"
}

enum Settled {
    Removed,
    /// The journal was replaced while it was judged; the newer revision was
    /// moved aside under a new `.json` name and is settled next round.
    Changed,
    /// Judged and moved aside, but not removable; reported as a failure.
    Stuck(PathBuf),
    Kept {
        note: Option<PathBuf>,
        reason: String,
    },
}

/// Test-only: runs at `"guarded"` (after the drafts guard, before any
/// removal; the state folder), `"claim"` (just before a judged journal is
/// moved aside; the journal), standing in for a racing editor, and
/// `"purged"` (when the purge has finished; the state folder).
#[cfg(test)]
type PurgeHook = Box<dyn FnMut(&'static str, &Path)>;
#[cfg(test)]
thread_local! {
    static PURGE_HOOK: std::cell::RefCell<Option<PurgeHook>> = std::cell::RefCell::new(None);
}
#[cfg(test)]
fn purge_hook(event: &'static str, path: &Path) {
    PURGE_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook(event, path)
        }
    });
}

fn settle_journal(
    path: &Path,
    export: &Path,
    refused: Option<&str>,
    export_folder: &mut Option<Result<(), String>>,
    report: &mut Report,
) -> Settled {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            return Settled::Kept {
                note: None,
                reason: format!("cannot read the draft: {error}"),
            }
        }
    };
    let journal: Journal = match serde_json::from_slice(&bytes) {
        Ok(journal) => journal,
        Err(error) => {
            let note = serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|value| value["path"].as_str().map(PathBuf::from));
            return Settled::Kept {
                note,
                reason: format!("cannot parse the draft: {error}"),
            };
        }
    };
    // Pending input (an Undo back to the saved text, say) is a newer intent
    // than the file even when the bytes match: a save still in flight can
    // publish an older revision over it. It is exported like any change.
    let saved = !journal.pending_input
        && std::fs::read(&journal.path).is_ok_and(|disk| disk == journal.text.as_bytes());
    if !saved {
        let failed = |error: &dyn std::fmt::Display| Settled::Kept {
            note: Some(journal.path.clone()),
            reason: format!("cannot save it to {}: {error}", export.display()),
        };
        if let Some(refused) = refused {
            return failed(&refused);
        }
        let ready = export_folder
            .get_or_insert_with(|| create_folders_durably(export).map_err(|e| e.to_string()));
        if let Err(error) = ready {
            return failed(&*error);
        }
        let name = journal
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "draft.md".into());
        match export_durably(export, &name, journal.text.as_bytes()) {
            Ok(target) => report.exported_drafts.push(target),
            Err(error) => return failed(&error),
        }
    }
    #[cfg(test)]
    purge_hook("claim", path);
    let Some(claim) = claim_name(path) else {
        return Settled::Kept {
            note: Some(journal.path),
            reason: "no free name to remove it under".into(),
        };
    };
    if let Err(error) = std::fs::rename(path, &claim) {
        return Settled::Kept {
            note: Some(journal.path),
            reason: format!("cannot remove the draft: {error}"),
        };
    }
    match std::fs::read(&claim) {
        Ok(claimed) if claimed == bytes => match std::fs::remove_file(&claim) {
            Ok(()) => Settled::Removed,
            Err(error) => {
                report.failed.push((claim.clone(), error.to_string()));
                Settled::Stuck(claim)
            }
        },
        _ => Settled::Changed,
    }
}

/// A free `<stem>.uninstall-<random>.json` beside `path`, unique to this
/// uninstall so a concurrent one never renames onto it. It keeps the
/// `.json` extension: a claim an interrupted uninstall left behind is still
/// settled as a journal by the next one.
fn claim_name(path: &Path) -> Option<PathBuf> {
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    let folder = path.parent()?;
    (0..8)
        .map(|_| {
            folder.join(format!(
                "{stem}.uninstall-{}.json",
                uuid::Uuid::new_v4().simple()
            ))
        })
        .find(|candidate| std::fs::symlink_metadata(candidate).is_err())
}

/// Remove one directory entry; a link or junction is removed as a link.
fn remove_entry(path: &Path, kind: Option<&std::fs::FileType>) -> std::io::Result<()> {
    match kind {
        Some(kind) if kind.is_dir() => std::fs::remove_dir_all(path),
        Some(kind) if cfg!(windows) && kind.is_symlink() => {
            std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
        }
        _ => std::fs::remove_file(path),
    }
}

/// Test-only faults injected into `export_durably` after its file exists.
#[cfg(test)]
#[derive(Clone, Copy)]
enum ExportFault {
    /// The volume is full: the write fails.
    Full,
    /// Only half of the text reaches the file: verification must catch it.
    Short,
    /// The text is written but flushing it to disk fails.
    Flush,
    /// The first flush of the export folder chain fails; later ones work.
    FolderFlush,
}
#[cfg(test)]
thread_local! {
    static EXPORT_FAULT: std::cell::Cell<Option<ExportFault>> = const { std::cell::Cell::new(None) };
}

/// Write `text` to a new file in the existing `folder` (see
/// `create_folders_durably`) named after `name`, flush it to disk with its
/// folder entry and read it back. Any failure removes the partial file and
/// returns the error; the draft's journal is then kept.
fn export_durably(folder: &Path, name: &str, text: &[u8]) -> std::io::Result<PathBuf> {
    let (file, target) = create_unique(folder, name)?;
    match write_verified(file, &target, text) {
        Ok(()) => Ok(target),
        Err(error) => {
            let _ = std::fs::remove_file(&target);
            Err(error)
        }
    }
}

/// `create_dir_all`, then flush the export folder, Documents and the folder
/// that holds Documents, also when they already existed: an earlier run may
/// have created them and failed before its flush.
fn create_folders_durably(folder: &Path) -> std::io::Result<()> {
    let mut missing = Vec::new();
    let mut existing = folder;
    loop {
        match std::fs::metadata(existing) {
            Ok(metadata) if metadata.is_dir() => break,
            Ok(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!("{} is not a folder", existing.display()),
                ))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                missing.push(existing);
                existing = existing.parent().ok_or(error)?;
            }
            Err(error) => return Err(error),
        }
    }
    for created in missing.into_iter().rev() {
        match std::fs::create_dir(created) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && created.is_dir() => {
            }
            Err(error) => return Err(error),
        }
    }
    for dir in folder.ancestors().take(3) {
        #[cfg(test)]
        if EXPORT_FAULT.with(|fault| {
            let once = matches!(fault.get(), Some(ExportFault::FolderFlush));
            if once {
                fault.set(None);
            }
            once
        }) {
            return Err(std::io::Error::other("injected folder flush failure"));
        }
        sync_directory(dir)?;
    }
    Ok(())
}

fn write_verified(mut file: std::fs::File, target: &Path, text: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    #[cfg(test)]
    match EXPORT_FAULT.with(std::cell::Cell::get) {
        Some(ExportFault::Full) => return Err(std::io::ErrorKind::StorageFull.into()),
        Some(ExportFault::Short) => file.write_all(&text[..text.len() / 2])?,
        Some(ExportFault::Flush) => {
            file.write_all(text)?;
            return Err(std::io::Error::other("injected flush failure"));
        }
        Some(ExportFault::FolderFlush) | None => file.write_all(text)?,
    }
    #[cfg(not(test))]
    file.write_all(text)?;
    file.sync_all()?;
    drop(file);
    if std::fs::read(target)? != text {
        return Err(std::io::Error::other(
            "the saved copy does not match the draft",
        ));
    }
    sync_directory(target.parent().unwrap_or(target))
}

/// Flush a folder's entries; NTFS commits them with the file's own flush.
fn sync_directory(folder: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    std::fs::File::open(folder)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = folder;
    Ok(())
}

/// Create a new file `name`, or `stem (n).ext`, never replacing one.
fn create_unique(folder: &Path, name: &str) -> std::io::Result<(std::fs::File, PathBuf)> {
    let (stem, extension) = name.rsplit_once('.').unwrap_or((name, "md"));
    let candidates = std::iter::once(folder.join(name))
        .chain((2..10_000).map(|n| folder.join(format!("{stem} ({n}).{extension}"))));
    for candidate in candidates {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((file, candidate)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "no free file name",
    ))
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

/// What the purge does to each root, decided before anything changes (#588).
#[derive(Debug)]
pub(crate) struct Plan {
    roots: Vec<(PathBuf, Step)>,
    keep: Vec<PathBuf>,
    /// Leave the (empty) drafts folder for a cleanup after quit: the app
    /// still runs its editors, whose next journal write needs it (#3307).
    leave_drafts_folder: bool,
}
#[derive(Debug, PartialEq)]
enum Step {
    Remove,
    /// A symlinked root where Sync's identity may live, or a root that is
    /// itself (inside) a kept folder: never followed, enumerated or removed.
    Leave,
    /// Empty this resolved directory around the kept paths.
    EmptyAround(PathBuf),
}
impl Plan {
    #[cfg_attr(all(any(target_os = "macos", windows), not(test)), allow(dead_code))]
    fn remove_all(roots: &[PathBuf]) -> Self {
        Self {
            roots: roots
                .iter()
                .map(|root| (root.clone(), Step::Remove))
                .collect(),
            keep: Vec::new(),
            leave_drafts_folder: false,
        }
    }
    /// Sync's retained identity survives even when a root contains it: on
    /// macOS `Application Support/okilum` (config) is the same folder as
    /// `Application Support/Okilum`, the parent of `Sync/` (#588), and on
    /// Windows `%LOCALAPPDATA%\okilum` (state) is the same NTFS folder as
    /// `%LOCALAPPDATA%\Okilum` (#3109). Roots and kept paths are compared
    /// canonically (symlinked HOME or XDG folders, NTFS junctions, 8.3 names,
    /// case-insensitive names); any path that cannot be resolved refuses.
    #[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
    pub(crate) fn keeping(roots: &[PathBuf], keep: &[PathBuf]) -> anyhow::Result<Self> {
        use anyhow::Context as _;
        // Each kept path in two forms: the path itself (final component not
        // followed) and, when it is a symlink, the folder it leads to. A kept
        // `Sync` linked into another root keeps that root too.
        let mut resolved_keep = Vec::new();
        for kept in keep {
            resolved_keep.push(
                resolve_final(kept)
                    .with_context(|| format!("cannot resolve {}", kept.display()))?,
            );
            match std::fs::symlink_metadata(kept) {
                Ok(metadata) if metadata.file_type().is_symlink() => resolved_keep.push(
                    std::fs::canonicalize(kept)
                        .with_context(|| format!("cannot resolve {}", kept.display()))?,
                ),
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| format!("cannot inspect {}", kept.display()))
                }
            }
        }
        let mut steps = Vec::new();
        for root in roots {
            // Also for a missing root: a dangling symlink among its ancestors
            // (a broken XDG_CONFIG_HOME, say) cannot be resolved and refuses.
            let resolved = resolve_final(root)
                .with_context(|| format!("cannot resolve {}", root.display()))?;
            let metadata = match std::fs::symlink_metadata(root) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    steps.push((root.clone(), Step::Remove));
                    continue;
                }
                Err(error) => {
                    return Err(error).with_context(|| format!("cannot inspect {}", root.display()))
                }
                Ok(metadata) => metadata,
            };
            let within_kept = resolved_keep
                .iter()
                .any(|kept| inside(&resolved, kept, IGNORE_CASE));
            let holds_kept = resolved_keep
                .iter()
                .any(|kept| inside(kept, &resolved, IGNORE_CASE));
            let step = if within_kept {
                Step::Leave
            } else if metadata.file_type().is_symlink() {
                // A link or junction root is never followed by the purge, but
                // its target must resolve: a dangling one refuses (#3109).
                std::fs::canonicalize(root)
                    .with_context(|| format!("cannot resolve the target of {}", root.display()))?;
                // Removing a link never touches its target; keep the link when
                // Sync's identity is reached through it.
                if holds_kept || keep.iter().any(|kept| inside(kept, root, IGNORE_CASE)) {
                    Step::Leave
                } else {
                    Step::Remove
                }
            } else if holds_kept {
                Step::EmptyAround(resolved)
            } else {
                Step::Remove
            };
            steps.push((root.clone(), step));
        }
        Ok(Self {
            roots: steps,
            keep: resolved_keep,
            leave_drafts_folder: false,
        })
    }
    /// See `leave_drafts_folder`.
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub(crate) fn leaving_drafts_folder(mut self) -> Self {
        self.leave_drafts_folder = true;
        self
    }
}

/// Canonical form for comparison: the nearest existing ancestor is resolved
/// (symlinks and junctions, 8.3 names expanded, case as stored), missing
/// components are appended, and the final component itself is never
/// followed: an existing final directory or file is resolved too, a final
/// symlink or junction is not. Any error other than "missing" fails.
fn resolve_final(path: &Path) -> std::io::Result<PathBuf> {
    use std::io::{Error, ErrorKind};
    let invalid = || {
        Error::new(
            ErrorKind::InvalidInput,
            "not an absolute path with a final name",
        )
    };
    if !path.is_absolute() {
        return Err(invalid());
    }
    let name = path.file_name().ok_or_else(invalid)?;
    match std::fs::symlink_metadata(path) {
        // Not a link: resolving it changes only its spelling (case, 8.3).
        Ok(metadata) if !metadata.file_type().is_symlink() => {
            return std::fs::canonicalize(path);
        }
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut existing = path.parent().ok_or_else(invalid)?;
    let mut missing = Vec::new();
    loop {
        match std::fs::symlink_metadata(existing) {
            Ok(_) => break,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                missing.push(existing.file_name().ok_or_else(invalid)?);
                existing = existing.parent().ok_or_else(invalid)?;
            }
            Err(error) => return Err(error),
        }
    }
    let mut resolved = std::fs::canonicalize(existing)?;
    for component in missing.iter().rev() {
        resolved.push(component);
    }
    resolved.push(name);
    Ok(resolved)
}

/// Run a `Plan`: remove roots and stale search sessions in `temp`, keeping
/// vaults and the plan's kept paths. The editor's drafts folder is never
/// removed with its root (#3307): roots and sessions are emptied around it,
/// then each journal is settled on its own (`settle_drafts`), and folders
/// left only for the drafts go once they are empty.
pub(crate) fn purge_planned(
    plan: &Plan,
    state: Option<&Path>,
    temp: &Path,
    documents: &Path,
) -> Report {
    let report = purge_and_settle(plan, state, temp, documents);
    #[cfg(test)]
    if let Some(state) = state {
        purge_hook("purged", state);
    }
    report
}

fn purge_and_settle(plan: &Plan, state: Option<&Path>, temp: &Path, documents: &Path) -> Report {
    let mut report = Report::default();
    let vaults = state.map(recorded_vaults).unwrap_or_default();
    let guard = state.map(DraftGuard::of).unwrap_or_default();
    #[cfg(test)]
    if let Some(state) = state {
        purge_hook("guarded", state);
    }
    let sessions = search_sessions(temp);
    let export = documents.join(DRAFT_EXPORT_FOLDER);
    let refused = export_refused(&export, plan, &sessions, &after_purge_targets());
    // Roots and sessions emptied around the drafts folder (with their resolved
    // form), or (linked) left whole for it; removed at the end when nothing
    // else is left in them.
    let mut emptied = Vec::new();
    let mut linked = Vec::new();
    let mut around_sync = Vec::new();
    for (root, step) in &plan.roots {
        if *step == Step::Leave {
            report.kept_for_sync.push(root.clone());
            continue;
        }
        if !root.exists() {
            continue;
        }
        // Records can be lost (an earlier purge, a reset state dir), so a
        // root that holds notes is kept even when no record names it.
        if vaults
            .iter()
            .any(|vault| inside(vault, root, cfg!(windows)))
            || holds_user_notes(root)
        {
            report.kept_holding_vault.push(root.clone());
            continue;
        }
        // A drafts path that cannot be resolved keeps every root.
        if guard.unresolved {
            report.kept_for_drafts.push(root.clone());
            continue;
        }
        if let Step::EmptyAround(resolved) = step {
            let keep: Vec<PathBuf> = plan.keep.iter().chain(&guard.protected).cloned().collect();
            remove_except(resolved, &keep, &mut report);
            report.kept_for_sync.push(root.clone());
            if guard.within(root) {
                around_sync.push((root.clone(), resolved.clone()));
            }
            continue;
        }
        if guard.within(root) {
            empty_around_drafts(root, &guard, &mut emptied, &mut linked, &mut report);
            continue;
        }
        // Removes a symlinked root's link, never its target.
        match std::fs::remove_dir_all(root) {
            Ok(()) => report.removed.push(root.clone()),
            Err(error) => report.failed.push((root.clone(), error.to_string())),
        }
    }
    for session in sessions {
        if guard.unresolved {
            report.kept_for_drafts.push(session);
        } else if guard.within(&session) {
            empty_around_drafts(&session, &guard, &mut emptied, &mut linked, &mut report);
        } else {
            match std::fs::remove_dir_all(&session) {
                Ok(()) => report.removed.push(session),
                Err(error) => report.failed.push((session, error.to_string())),
            }
        }
    }
    let Some(folder) = guard.settle_at() else {
        return report;
    };
    settle_drafts(
        &folder,
        &export,
        refused.as_deref(),
        &guard.protected,
        &mut report,
    );
    // An empty drafts folder goes (a linked one as a link, its target
    // stays), then the folders between it and an emptied root, then the root.
    match std::fs::symlink_metadata(&folder) {
        Ok(_) if plan.leave_drafts_folder => {}
        Ok(metadata) if metadata.file_type().is_symlink() => {
            if std::fs::read_dir(&folder).is_ok_and(|mut entries| entries.next().is_none()) {
                let _ = remove_entry(&folder, Some(&metadata.file_type()));
            }
        }
        _ => {
            let _ = std::fs::remove_dir(&folder);
        }
    }
    let drafts_left = std::fs::symlink_metadata(&folder).is_ok();
    if drafts_left {
        report.drafts_left = std::fs::canonicalize(&folder)
            .into_iter()
            .chain(
                guard
                    .protected
                    .iter()
                    .filter_map(|path| std::fs::canonicalize(path).ok()),
            )
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
    }
    for (root, resolved) in &emptied {
        prune_up_to(guard.resolved.as_deref(), resolved);
        match std::fs::remove_dir(resolved) {
            Ok(()) => {
                report
                    .removed
                    .retain(|path| !inside(path, resolved, IGNORE_CASE) && !path.starts_with(root));
                report.removed.push(root.clone());
            }
            Err(_) => report.kept_for_drafts.push(root.clone()),
        }
    }
    for root in linked {
        if drafts_left {
            report.kept_for_drafts.push(root);
            continue;
        }
        // Removing a link never touches its target.
        let removed = std::fs::symlink_metadata(&root)
            .and_then(|metadata| remove_entry(&root, Some(&metadata.file_type())));
        match removed {
            Ok(()) => report.removed.push(root),
            Err(error) => report.failed.push((root, error.to_string())),
        }
    }
    for (root, resolved) in around_sync {
        prune_up_to(guard.resolved.as_deref(), &resolved);
        if drafts_left {
            report.kept_for_drafts.push(root);
        }
    }
    report
}

/// Remove the empty folders from the drafts folder's parent up to, not
/// including, the resolved `root`; stops at the first that is not empty.
fn prune_up_to(drafts: Option<&Path>, root: &Path) {
    let mut dir = drafts.and_then(Path::parent);
    while let Some(current) = dir {
        if !inside(current, root, IGNORE_CASE) || inside(root, current, IGNORE_CASE) {
            break;
        }
        if std::fs::remove_dir(current).is_err() {
            break;
        }
        dir = current.parent();
    }
}

/// Empty `root` around the drafts folder; a symlinked or unresolvable root
/// is never followed and stays whole.
fn empty_around_drafts(
    root: &Path,
    guard: &DraftGuard,
    emptied: &mut Vec<(PathBuf, PathBuf)>,
    linked: &mut Vec<PathBuf>,
    report: &mut Report,
) {
    match std::fs::symlink_metadata(root) {
        Ok(metadata) if metadata.file_type().is_symlink() => linked.push(root.to_path_buf()),
        _ => match resolve_final(root) {
            Ok(resolved) => {
                remove_except(&resolved, &guard.protected, report);
                emptied.push((root.to_path_buf(), resolved));
            }
            Err(_) => report.kept_for_drafts.push(root.to_path_buf()),
        },
    }
}

/// macOS (APFS default) and Windows compare names without case.
const IGNORE_CASE: bool = cfg!(any(windows, target_os = "macos"));

/// Remove everything in the resolved directory `dir` except the resolved
/// paths in `keep` and their ancestors. Symlinks are removed as links and
/// never followed; a symlink on the way to a kept path is left alone.
fn remove_except(dir: &Path, keep: &[PathBuf], report: &mut Report) {
    // An unreadable folder fails safe (nothing is removed) but is reported.
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            report.failed.push((dir.to_path_buf(), error.to_string()));
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                report.failed.push((dir.to_path_buf(), error.to_string()));
                continue;
            }
        };
        let path = entry.path();
        if keep.iter().any(|kept| inside(&path, kept, IGNORE_CASE)) {
            continue;
        }
        let kind = entry.file_type();
        if keep.iter().any(|kept| inside(kept, &path, IGNORE_CASE)) {
            if kind.as_ref().is_ok_and(|kind| kind.is_dir()) {
                remove_except(&path, keep, report);
            }
            continue;
        }
        let removed = match kind {
            Ok(kind) if kind.is_dir() => std::fs::remove_dir_all(&path),
            // A directory symlink or junction on Windows is removed as a
            // directory entry; its target is never touched.
            Ok(kind) if cfg!(windows) && kind.is_symlink() => {
                std::fs::remove_file(&path).or_else(|_| std::fs::remove_dir(&path))
            }
            _ => std::fs::remove_file(&path),
        };
        match removed {
            Ok(()) => report.removed.push(path),
            Err(error) => report.failed.push((path, error.to_string())),
        }
    }
}

/// Whether `path` is `root` or below it. NTFS paths are case-insensitive, so
/// a recorded vault that differs from the app root only in case still counts.
fn inside(path: &Path, root: &Path, ignore_case: bool) -> bool {
    if !ignore_case {
        return path.starts_with(root);
    }
    let lower = |p: &Path| -> Vec<String> {
        p.components()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect()
    };
    lower(path).starts_with(&lower(root))
}

/// App directories hold JSON, logs and index files, never notes; Markdown or
/// an Obsidian folder inside one means a user put their vault there.
fn holds_user_notes(root: &Path) -> bool {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if name == ".obsidian" {
                return true;
            }
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(path);
            } else if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
            {
                return true;
            }
        }
    }
    false
}

fn search_sessions(temp: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(temp) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(SEARCH_SESSION_PREFIX)
        })
        .map(|e| e.path())
        .collect()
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
    match windows_hook(&windows::Installed) {
        Ok(report) => diagnostic_error!("Okilum uninstall: {report:?}"),
        Err(error) => diagnostic_error!("Okilum uninstall removed nothing: {error:#}"),
    }
}

/// What the Windows hook does to the machine; `windows::Installed` is the
/// real one, tests inject fakes so they drive `windows_hook` itself.
#[cfg(any(windows, test))]
trait WindowsHost {
    fn roots(&self) -> Vec<PathBuf>;
    /// `Okilum\Sync` as `sidecar::windows::bootstrap` resolves it.
    fn sync_state_directory(&self) -> anyhow::Result<PathBuf>;
    /// An isolated Reader profile never touches the account's Sync task.
    fn isolated_profile(&self) -> bool;
    /// The authenticated stop of the account's Sync task, then unregister it.
    fn stop_sync(&self) -> anyhow::Result<()>;
    /// File associations, folder and `okilum:` registrations, the AUMID.
    fn remove_registrations(&self);
    fn state_directory(&self) -> Option<PathBuf>;
    fn temp_directory(&self) -> PathBuf;
    fn documents_directory(&self) -> PathBuf;
    /// The detached cleanup that waits for Update.exe: with `remove`, crash
    /// dumps now and Okilum's records then; with `notify`, once the
    /// uninstall has finished, a list of the journals still in `drafts`
    /// (#3307). Returns whether that cleanup started.
    fn remove_leftovers(&self, drafts: &[PathBuf], remove: bool, notify: bool) -> Launch;
    /// Shown by the hook itself when the detached cleanup could not start.
    fn show_notice(&self, notice: &str);
}

/// The Windows hook (#3109). The purge plan that keeps Sync's identity
/// (`Okilum\Sync`, `Okilum\SyncDirect`; `%LOCALAPPDATA%\okilum` is the same
/// NTFS folder as their parent) is decided canonically first; then Sync's task
/// is stopped through the authenticated stop and unregistered; only then are
/// registrations, state, config and dumps removed. When a path cannot be
/// resolved or the stop fails, it removes nothing.
#[cfg(any(windows, test))]
fn windows_hook(host: &impl WindowsHost) -> anyhow::Result<Report> {
    // The drafts notice is launched first, read-only and on its own thread
    // (#3307), so it never takes time from the Sync stop or the purge: after
    // Update.exe has exited it lists the journals still in the drafts folder,
    // whatever happened here.
    let state = host.state_directory();
    let drafts = state.as_deref().map(draft_spellings).unwrap_or_default();
    let notice = host.remove_leftovers(&drafts, false, true);
    let outcome = stop_then_remove(
        || {
            use anyhow::Context as _;
            let sync = host.sync_state_directory()?;
            let direct = sync
                .parent()
                .context("Sync state parent unavailable")?
                .join("SyncDirect");
            let plan = Plan::keeping(&host.roots(), &[sync, direct])?;
            if !host.isolated_profile() {
                host.stop_sync()?;
            }
            Ok(plan)
        },
        |plan| {
            host.remove_registrations();
            purge_planned(
                &plan,
                state.as_deref(),
                &host.temp_directory(),
                &host.documents_directory(),
            )
        },
    );
    let notifying = notice.started();
    match &outcome {
        Ok(report) => {
            // As on main, the removing cleanup starts after the purge; it also
            // carries the notice when the first helper did not start.
            let removing = host.remove_leftovers(&drafts, true, !notifying).started();
            if !notifying && !removing {
                if let Some(text) = kept_drafts_notice(report, NOTICE_DIALOG) {
                    host.show_notice(&text);
                }
            }
        }
        // Nothing was removed, yet Velopack still removes the app.
        Err(_) if !notifying => {
            if let Some(text) = drafts_stay_notice(&drafts) {
                host.show_notice(&text);
            }
        }
        Err(_) => {}
    }
    outcome
}

/// A detached-helper launch, done or still running on its own thread.
#[cfg(any(windows, test))]
pub(crate) enum Launch {
    Done(bool),
    Running(std::thread::JoinHandle<bool>),
}
#[cfg(any(windows, test))]
impl Launch {
    /// Whether the helper started (waits for a launch still running; each is
    /// bounded by `HELPER_LAUNCH_LIMIT`).
    fn started(self) -> bool {
        match self {
            Self::Done(started) => started,
            Self::Running(launch) => launch.join().unwrap_or(false),
        }
    }
}

/// When the hook removed nothing: the journals that stay, read-only.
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
                reason: "Okilum could not stop Sync and removed none of its data".into(),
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

/// How long the hook waits for one detached-helper launch (#3307).
#[cfg_attr(not(windows), allow(dead_code))]
const HELPER_LAUNCH_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Run `command` to completion within `limit`: true only when it exited
/// successfully in time; one still running at the deadline is killed.
#[cfg_attr(not(windows), allow(dead_code))]
fn run_bounded(command: &mut std::process::Command, limit: std::time::Duration) -> bool {
    let Ok(mut child) = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = std::time::Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50))
            }
            _ => {
                // Termination is asynchronous on Windows: never wait for it.
                let _ = child.kill();
                return false;
            }
        }
    }
}

/// `windows_uninstall_cleanup.ps1` with its install root, local app data and
/// the drafts folder whose remaining journals it lists (empty: none).
// Called by the Windows uninstall hook; tested everywhere.
#[cfg_attr(not(windows), allow(dead_code))]
fn cleanup_script(local: &Path, drafts: &[PathBuf], remove: bool, notify: bool) -> String {
    let drafts: Vec<String> = drafts.iter().map(|d| d.display().to_string()).collect();
    format!(
        "$Root={}\n$Local={}\n$Drafts={}\n$Remove=${remove}\n$Notify=${notify}\n{}",
        powershell_string(&local.join("BeFeast.Okilum").display().to_string()),
        powershell_string(&local.display().to_string()),
        powershell_string(&drafts.join("\n")),
        include_str!("windows_uninstall_cleanup.ps1")
    )
}

/// A PowerShell expression for `text`, carried as base64 UTF-8: PowerShell
/// also ends single-quoted strings at typographic quotes (`O’Brien`).
#[cfg_attr(not(windows), allow(dead_code))]
fn powershell_string(text: &str) -> String {
    format!(
        "[System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String('{}'))",
        base64_encode(text.as_bytes())
    )
}

/// PowerShell `-EncodedCommand`: base64 of the UTF-16LE script.
// Called by the Windows uninstall hook; tested everywhere.
#[cfg_attr(not(windows), allow(dead_code))]
fn encoded_command(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64_encode(&bytes)
}

// Called by the Windows uninstall hook; tested everywhere.
#[cfg_attr(not(windows), allow(dead_code))]
fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                TABLE[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

/// `okilum --uninstall-data [--yes]`: remove this user's Okilum data after
/// `pacman -Rns okilum` (or before), keeping vaults. Returns the exit code.
#[cfg(target_os = "linux")]
pub(crate) fn uninstall_data(assume_yes: bool) -> i32 {
    if crate::linux_sprint::enabled() {
        diagnostic_error!("Remove Linux Sprint through its dedicated installer; ordinary Okilum cleanup is disabled.");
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
    if targets.is_empty() {
        diagnostic_println!("No Okilum data was found for this user. Nothing to remove.");
        return 0;
    }
    diagnostic_println!(
        "This removes Okilum's settings, history, caches and search index for this user:"
    );
    for target in &targets {
        diagnostic_println!("  {}", target.display());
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
    let mut report = purge(&roots(), state.as_deref(), &temp, &documents);
    if let (Some(home), Some(prepared)) = (desktop_home.as_deref(), prepared) {
        apply_appimage_uninstall(home, Ok(prepared), &mut report);
    }
    for lock in enrollment.into_iter().filter(|p| p.exists()) {
        match std::fs::remove_file(&lock) {
            Ok(()) => report.removed.push(lock),
            Err(error) => report.failed.push((lock, error.to_string())),
        }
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
/// the state folder after the purge (#1284). Arguments: bundle path, pid,
/// state folder, then resolved paths that hold kept drafts (#3307) and
/// `reported:`-prefixed journal paths already covered by the purge notice.
#[cfg(any(target_os = "macos", test))]
const MACOS_CLEANUP: &str = r#"
app=$1; pid=$2; state=$3
if [ $# -ge 3 ]; then shift 3; else set --; fi
while kill -0 "$pid" 2>/dev/null; do sleep 0.5; done
sleep 1
# Editors can publish one last journal on quit. List what was not in the
# purge report, without opening, exporting or deleting any of those files.
notice=; late=; omitted=0; unresolved=
if [ -n "$state" ]; then
    drafts="$state/editor-drafts"
    if [ -d "$drafts" ] && ls -a "$drafts" >/dev/null 2>&1; then
        for journal in "$drafts"/* "$drafts"/.[!.]* "$drafts"/..?*; do
            [ -e "$journal" ] || [ -L "$journal" ] || continue
            case "${journal##*/}" in
                *.[jJ][sS][oO][nN]|.[tT][mM][pP]*) ;;
                *) continue ;;
            esac
            for known do
                [ "$known" = "reported:$journal" ] && continue 2
            done
            # A new symlink's target was not protected by the purge.
            [ -L "$journal" ] && unresolved=1
            if [ $((${#late} + ${#journal})) -lt 4000 ]; then
                late="$late
$journal"
            else
                omitted=$((omitted + 1))
            fi
        done
    elif [ -e "$drafts" ] || [ -L "$drafts" ]; then
        unresolved=1
    fi
    if [ -n "$late" ] || [ "$omitted" -gt 0 ]; then
        resolved=$(cd -P "$drafts" && pwd -P) || unresolved=1
        set -- "$@" "$resolved"
        notice="More recovery journals were found after Okilum quit. They were kept in $drafts:
$late"
        [ "$omitted" -eq 0 ] || notice="$notice
…and $omitted more in the same folder."
    fi
fi
if [ -n "$unresolved" ]; then
    notice="${notice:+$notice

}Automatic cleanup stopped because recovery journal paths could not be verified in $drafts."
fi
if [ -n "$notice" ]; then
    alert_late_drafts() {
        osascript -e 'on run argv' \
            -e 'display alert (item 1 of argv) message (item 2 of argv) as warning' \
            -e 'end run' 'Some unsaved drafts were kept' "$notice" || :
    }
    trap alert_late_drafts EXIT
fi
[ -z "$unresolved" ] || exit 0
# Only a real Okilum bundle names what to clean: no bundle, no guess.
case "$app" in *.app) ;; *) exit 0 ;; esac
id=$(defaults read "$app/Contents/Info" CFBundleIdentifier 2>/dev/null) || exit 0
case "$id" in com.befeast.okilum|com.befeast.okilum.*) ;; *) exit 0 ;; esac
defaults delete "$id" >/dev/null 2>&1
# The quit line written after the purge: only the log, and the folder only if
# nothing else is in it.
if [ -n "$state" ]; then
    rm -f "$state/reader-diagnostic.log" "$state/reader-diagnostic.log.previous"
    # Only an empty drafts folder is removed.
    rmdir "$state/editor-drafts" 2>/dev/null
    rmdir "$state" 2>/dev/null
fi
lib="$HOME/Library"
lower() { printf '%s' "$1" | tr '[:upper:]' '[:lower:]'; }
for target in "$lib/Preferences/$id.plist" "$lib/Saved Application State/$id.savedState" \
    "$lib/HTTPStorages/$id" "$lib/HTTPStorages/$id.binarycookies" "$lib/Caches/$id" "$lib/WebKit/$id"; do
    # The state folder, or a path that still holds kept unsaved drafts (the
    # resolved drafts folder, a linked journal's target; #3307): never remove
    # a folder that contains one. APFS compares names without case.
    held=
    parent=$(cd -P "${target%/*}" 2>/dev/null && pwd -P)
    for kept in "$state" "$@"; do
        if [ -n "$kept" ] && [ -e "$kept" ]; then
            kept=$(lower "$kept")
            case "$kept/" in "$(lower "$target")"/*) held=1 ;; esac
            if [ -n "$parent" ]; then
                case "$kept/" in "$(lower "$parent/${target##*/}")"/*) held=1 ;; esac
            fi
        fi
    done
    [ -n "$held" ] && continue
    rm -rf "$target"
done
find "$lib/Logs/DiagnosticReports" -maxdepth 1 -iname 'okilum*' -exec rm -f {} + 2>/dev/null
case "$app" in
    *.app) mkdir -p "$HOME/.Trash" && mv "$app" "$HOME/.Trash/Okilum $(date +%Y-%m-%d\ %H.%M.%S).app" ;;
esac
"#;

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
#[cfg(any(target_os = "macos", windows, test))]
fn stop_then_remove<K, T>(
    stop: impl FnOnce() -> anyhow::Result<K>,
    remove: impl FnOnce(K) -> T,
) -> anyhow::Result<T> {
    Ok(remove(stop()?))
}

/// Settings → About → Uninstall Okilum…: one confirmation, then remove
/// everything Okilum created for this user, move the app to the Trash and quit.
#[cfg(target_os = "macos")]
pub(crate) fn uninstall_from_settings(window: &mut gpui::Window, cx: &mut gpui::App) {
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
        if answer.recv().await != Ok(true) {
            return;
        }
        // Every open editor saves its note or makes its latest text a durable
        // journal first, the same boundary as a quit for an update, so the
        // purge settles what the editors hold (#3307). Otherwise nothing is
        // removed.
        if let Err(error) = cx.update(crate::reader_update_restart::protect_editors) {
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
                stop_then_remove(stop_sync_for_uninstall, |plan| {
                    let home = std::env::var_os("HOME")
                        .map(PathBuf::from)
                        .unwrap_or_default();
                    let report = purge_planned(
                        &plan,
                        state.as_deref(),
                        &std::env::temp_dir(),
                        &home.join("Documents"),
                    );
                    if let Err(error) = macos_cli::remove() {
                        diagnostic_error!("Cannot remove the Okilum terminal command: {error}");
                    }
                    diagnostic_error!("Okilum uninstall: {report:?}");
                    let app = std::env::current_exe()
                        .ok()
                        .and_then(|exe| exe.ancestors().nth(3).map(Path::to_path_buf))
                        .unwrap_or_default();
                    use std::os::unix::process::CommandExt;
                    let _ = std::process::Command::new("/bin/sh")
                        .args(["-c", MACOS_CLEANUP, "okilum-uninstall"])
                        .arg(&app)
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
                })
            })
            .await;
        let notice = match removed {
            Ok(notice) => notice,
            Err(error) => {
                diagnostic_error!(
                    "Okilum uninstall cancelled, Sync could not be stopped: {error:#}"
                );
                let shown = asking.update(cx, |_, window, cx| {
                    window.prompt(
                        gpui::PromptLevel::Critical,
                        "Okilum was not uninstalled",
                        Some(SYNC_STOP_FAILED),
                        &["OK"],
                        cx,
                    )
                });
                // Okilum stays: admit Sync actions and serve paired computers again.
                crate::reader_settings_sync::ADMISSION.reopen();
                cx.update(crate::reader_settings_sync::serve_paired);
                if let Ok(answer) = shown {
                    let _ = answer.await;
                }
                return;
            }
        };
        // Drafts whose export failed stay in the state folder (#3307); say
        // where before the app quits and goes to the Trash.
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
mod windows {
    use std::process::Command;

    /// Notifications register this AUMID (gpui system_notifications).
    const AUMID_KEY: &str = r"HKCU\Software\Classes\AppUserModelId\com.befeast.okilum";

    /// The installed app's effects for `windows_hook`.
    pub(super) struct Installed;
    impl super::WindowsHost for Installed {
        fn roots(&self) -> Vec<std::path::PathBuf> {
            super::roots()
        }
        fn sync_state_directory(&self) -> anyhow::Result<std::path::PathBuf> {
            okilum_sync_controller::sidecar::windows::bootstrap::active_state_directory()
        }
        fn isolated_profile(&self) -> bool {
            crate::reader_history::isolated_state_directory().is_some()
        }
        fn stop_sync(&self) -> anyhow::Result<()> {
            // Returns at once when Sync was never set up on this account;
            // identity, configuration and journal stay, the hub is not told.
            okilum_sync_controller::sidecar::windows::bootstrap::disable_current_app()
        }
        fn remove_registrations(&self) {
            crate::markdown_handler::uninstall();
            okilum_core::folder_registration::uninstall();
            crate::url_protocol::uninstall();
            remove_registrations();
        }
        fn state_directory(&self) -> Option<std::path::PathBuf> {
            crate::reader_history::state_directory().ok()
        }
        fn temp_directory(&self) -> std::path::PathBuf {
            std::env::temp_dir()
        }
        fn documents_directory(&self) -> std::path::PathBuf {
            dirs::document_dir()
                .or_else(dirs::home_dir)
                .unwrap_or_else(std::env::temp_dir)
        }
        fn remove_leftovers(
            &self,
            drafts: &[std::path::PathBuf],
            remove: bool,
            notify: bool,
        ) -> super::Launch {
            if remove {
                remove_crash_dumps();
                return super::Launch::Done(remove_leftovers_after_exit(drafts, remove, notify));
            }
            // The read-only notice launch must not hold up the hook.
            let drafts = drafts.to_vec();
            match std::thread::Builder::new()
                .name("uninstall-notice".into())
                .spawn(move || remove_leftovers_after_exit(&drafts, remove, notify))
            {
                Ok(launch) => super::Launch::Running(launch),
                Err(_) => super::Launch::Done(false),
            }
        }
        fn show_notice(&self, notice: &str) {
            use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK};
            let text: Vec<u16> = notice.encode_utf16().chain(Some(0)).collect();
            let title: Vec<u16> = "Okilum: unsaved drafts were kept"
                .encode_utf16()
                .chain(Some(0))
                .collect();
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

    pub(super) fn remove_registrations() {
        let _ = Command::new("reg.exe")
            .args(["delete", AUMID_KEY, "/f"])
            .status();
    }

    /// The rest of the uninstall (`windows_uninstall_cleanup.ps1`) has to wait
    /// until Velopack's Update.exe exits: Velopack appends to its per-app log
    /// after this hook returns, and Explorer records the shortcuts and
    /// executables while they are removed. Velopack runs the hook in a job that
    /// ends with it, which kills ordinary child processes, so the waiting
    /// cleanup is created through WMI (`Win32_Process.Create`), outside that job.
    pub(super) fn remove_leftovers_after_exit(
        drafts: &[std::path::PathBuf],
        remove: bool,
        notify: bool,
    ) -> bool {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let Some(local) = dirs::data_local_dir() else {
            return false;
        };
        // Exit status 0 only when WMI answers and reports the process created.
        let launch = format!(
            "try {{ $created = Invoke-CimMethod -ErrorAction Stop -OperationTimeoutSec 8 \
             -ClassName Win32_Process -MethodName Create -Arguments @{{CommandLine='powershell.exe -NoProfile \
             -NonInteractive -WindowStyle Hidden -EncodedCommand {}'}} }} catch {{ exit 1 }}; \
             if ($null -ne $created -and $created.ReturnValue -eq 0) {{ exit 0 }} else {{ exit 1 }}",
            super::encoded_command(&super::cleanup_script(&local, drafts, remove, notify))
        );
        let mut command = Command::new("powershell.exe");
        command
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                &launch,
            ])
            .creation_flags(CREATE_NO_WINDOW);
        // A launcher that hangs counts as not started; the hook never waits
        // on it before the Sync stop and the purge.
        super::run_bounded(&mut command, super::HELPER_LAUNCH_LIMIT)
    }

    /// Windows Error Reporting keeps local dumps named after the executable.
    pub(super) fn remove_crash_dumps() {
        let Some(folder) = dirs::data_local_dir().map(|d| d.join("CrashDumps")) else {
            return;
        };
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .to_ascii_lowercase()
                .starts_with("okilum.exe.")
            {
                let _ = std::fs::remove_file(entry.path());
            }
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

    #[test]
    fn encoded_command_is_powershell_utf16le_base64() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        // Checked against Python: base64("ls 'a'".encode("utf-16-le")).
        assert_eq!(encoded_command("ls 'a'"), "bABzACAAJwBhACcA");
    }

    #[test]
    fn windows_cleanup_script_quotes_its_paths_and_covers_shell_records() {
        // A typographic apostrophe ends a single-quoted PowerShell string too.
        let local = Path::new("C:\\Users\\o’brien\\AppData\\Local");
        let drafts = [
            local.join("okilum").join("editor-drafts"),
            PathBuf::from(r"D:\Okilum’s drafts"),
        ];
        let script = cleanup_script(local, &drafts, true, false);
        let root = local.join("BeFeast.Okilum").display().to_string();
        let mut lines = script.lines();
        assert_eq!(
            lines.next(),
            Some(format!("$Root={}", powershell_string(&root)).as_str())
        );
        assert_eq!(
            lines.next(),
            Some(format!("$Local={}", powershell_string(&local.display().to_string())).as_str())
        );
        assert_eq!(
            lines.next(),
            Some(
                format!(
                    "$Drafts={}",
                    powershell_string(&format!("{}\n{}", drafts[0].display(), drafts[1].display()))
                )
                .as_str()
            )
        );
        // Only base64 sits between quotes: no apostrophe of any kind.
        let head: String = script.lines().take(3).collect();
        for quote in ['\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}', '"'] {
            assert!(!head.contains(quote), "{head}");
        }
        assert_eq!(head.matches('\'').count(), 6, "{head}");
        assert_eq!(
            powershell_string("O’Brien"),
            "[System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String('T+KAmUJyaWVu'))"
        );
        assert!(script.contains("Get-ChildItem -LiteralPath $folder"));
        assert!(script.contains("$Drafts -split"));
        assert!(script.contains("MessageBox]::Show($text"));
        assert!(script.contains("\n$Remove=$true\n$Notify=$false\n"));
        let notice_only = cleanup_script(local, &[], false, true);
        assert!(notice_only.contains("FromBase64String(''))\n$Remove=$false\n$Notify=$true\n"));
        for wanted in [
            "velopack_BeFeast.Okilum.log",
            r"Shell\MuiCache",
            r"Compatibility Assistant\Store",
            "ApplicationAssociationToasts",
            r"Search\JumplistData",
            r"Start\TileProperties\W~$id",
            "UserAssist",
        ] {
            assert!(script.contains(wanted), "cleanup misses {wanted}");
        }
    }

    #[test]
    fn purge_removes_owned_dirs_and_sessions_but_never_a_vault_or_unsaved_text() {
        let fixture = tempfile::tempdir().unwrap();
        let base = fixture.path();
        let state = base.join("state/okilum");
        let config = base.join("config/okilum");
        let temp = base.join("tmp");
        let documents = base.join("Documents");
        let vault = base.join("Notes");
        write(&vault.join("saved.md"), "same text");
        write(&vault.join("edited.md"), "old text");
        // A vault that lives inside a root keeps that whole root.
        let inner_vault = base.join("cache/okilum/inner-vault");
        write(&inner_vault.join("note.md"), "inner");
        write(
            &state.join("update-session.json"),
            &serde_json::json!({
                "recent_roots": [vault, inner_vault],
                "last_documents": {},
            })
            .to_string(),
        );
        write(&state.join("reader-ui.json"), "{}");
        for (key, note, text) in [
            ("a", vault.join("saved.md"), "same text"),
            ("b", vault.join("edited.md"), "unsaved שלום text"),
            ("c", vault.join("deleted.md"), "orphan draft"),
        ] {
            write(
                &state.join(format!("editor-drafts/{key}.json")),
                &serde_json::json!({"path": note, "base": "", "text": text}).to_string(),
            );
        }
        write(&config.join("reader-layout.json"), "{}");
        write(
            &temp.join(format!("{SEARCH_SESSION_PREFIX}x/meta.json")),
            "{}",
        );
        write(&temp.join("someone-else/keep.txt"), "not ours");
        let roots = vec![state.clone(), config.clone(), base.join("cache/okilum")];
        let report = purge(&roots, Some(&state), &temp, &documents);

        assert!(!state.exists() && !config.exists(), "{report:?}");
        assert_eq!(report.kept_holding_vault, vec![base.join("cache/okilum")]);
        assert!(
            inner_vault.join("note.md").exists(),
            "a root holding a vault stays"
        );
        assert_eq!(
            std::fs::read_to_string(vault.join("edited.md")).unwrap(),
            "old text"
        );
        assert!(
            vault.join("saved.md").exists(),
            "vault files are never touched"
        );
        assert!(!temp.join(format!("{SEARCH_SESSION_PREFIX}x")).exists());
        assert!(
            temp.join("someone-else/keep.txt").exists(),
            "positive control"
        );
        let exported: BTreeSet<String> = report
            .exported_drafts
            .iter()
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect();
        assert_eq!(
            exported,
            BTreeSet::from(["unsaved שלום text".to_owned(), "orphan draft".to_owned()]),
            "only drafts that differ from disk are exported"
        );
        assert!(report.failed.is_empty(), "{report:?}");
        assert!(report.kept_drafts.is_empty(), "{report:?}");
        // A second run has lost the vault records with the state dir, yet
        // still keeps the root holding notes and changes nothing else.
        let again = purge(&roots, Some(&state), &temp, &documents);
        assert!(
            again.removed.is_empty() && again.exported_drafts.is_empty(),
            "{again:?}"
        );
        assert_eq!(again.kept_holding_vault, vec![base.join("cache/okilum")]);
        assert!(inner_vault.join("note.md").exists());
    }

    /// #3307: a state root whose only unsaved draft must reach Documents.
    struct DraftFixture {
        _dir: tempfile::TempDir,
        base: PathBuf,
        state: PathBuf,
        documents: PathBuf,
        note: PathBuf,
        journal: PathBuf,
        journal_text: String,
    }
    impl DraftFixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().to_path_buf();
            let state = base.join("state/okilum");
            let note = base.join("Notes/edited.md");
            write(&note, "saved text");
            let journal = state.join("editor-drafts/k1.json");
            let journal_text =
                serde_json::json!({"path": note, "base": "saved text", "text": "only copy"})
                    .to_string();
            write(&journal, &journal_text);
            write(&state.join("editor-drafts/k1.lock"), "");
            write(&state.join("editor-drafts/source-history/old.json"), "{}");
            write(&state.join("settings.json"), "{}");
            write(&state.join("reader/index.bin"), "index");
            Self {
                documents: base.join("Documents"),
                _dir: dir,
                base,
                state,
                note,
                journal,
                journal_text,
            }
        }
        fn export(&self) -> PathBuf {
            self.documents.join(DRAFT_EXPORT_FOLDER)
        }
        fn purge(&self) -> Report {
            purge(
                std::slice::from_ref(&self.state),
                Some(&self.state),
                &self.base.join("tmp"),
                &self.documents,
            )
        }
        /// The draft's journal survived intact, everything else of the state
        /// root went, and the report and notice say which draft and where.
        fn assert_kept(&self, report: &Report, reason: &str) {
            assert_eq!(
                std::fs::read_to_string(&self.journal).unwrap(),
                self.journal_text,
                "{report:?}"
            );
            assert!(!self.state.join("settings.json").exists(), "{report:?}");
            assert!(!self.state.join("reader").exists(), "{report:?}");
            assert!(!self.state.join("editor-drafts/k1.lock").exists());
            assert!(report.exported_drafts.is_empty(), "{report:?}");
            assert_eq!(report.kept_drafts.len(), 1, "{report:?}");
            let kept = &report.kept_drafts[0];
            assert_eq!(kept.source, self.journal);
            assert_eq!(kept.note.as_deref(), Some(self.note.as_path()));
            assert!(kept.reason.contains(reason), "{kept:?}");
            assert_eq!(report.kept_for_drafts, vec![self.state.clone()]);
            assert!(!report.removed.contains(&self.state), "{report:?}");
            let notice = kept_drafts_notice(report, NOTICE_ALL).unwrap();
            assert!(
                notice.contains(&self.journal.display().to_string()),
                "{notice}"
            );
            assert!(
                notice.contains(&self.note.display().to_string()),
                "{notice}"
            );
        }
        /// Positive control: with a working export the same purge exports the
        /// draft durably and removes the whole state root.
        fn assert_exports_once_fixed(&self) {
            let report = self.purge();
            assert!(report.kept_drafts.is_empty(), "{report:?}");
            assert_eq!(report.exported_drafts.len(), 1, "{report:?}");
            assert_eq!(
                std::fs::read_to_string(&report.exported_drafts[0]).unwrap(),
                "only copy"
            );
            assert!(report.exported_drafts[0].starts_with(self.export()));
            assert!(!self.state.exists(), "{report:?}");
            assert_eq!(kept_drafts_notice(&report, NOTICE_ALL), None);
        }
    }

    /// Whether this process ignores file permissions (root, CAP_DAC_OVERRIDE),
    /// seen by `still_works` succeeding on a locked path: permission cases
    /// cannot fail for it and are skipped, loudly.
    #[cfg(unix)]
    fn permissions_ignored(still_works: bool) -> bool {
        if still_works {
            diagnostic_error!("skipped: this process ignores file permissions");
        }
        still_works
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// #3307: `Documents/Okilum unsaved drafts` is a regular file.
    #[test]
    fn a_draft_whose_export_folder_is_a_file_is_kept_not_purged() {
        let fixture = DraftFixture::new();
        write(&fixture.export(), "not a folder");
        let report = fixture.purge();
        fixture.assert_kept(&report, "cannot save it to");
        assert_eq!(
            std::fs::read_to_string(fixture.export()).unwrap(),
            "not a folder"
        );
        std::fs::remove_file(fixture.export()).unwrap();
        fixture.assert_exports_once_fixed();
    }

    /// #3307: the export folder exists but is not writable.
    #[cfg(unix)]
    #[test]
    fn a_draft_whose_export_folder_is_read_only_is_kept_not_purged() {
        let fixture = DraftFixture::new();
        std::fs::create_dir_all(fixture.export()).unwrap();
        set_mode(&fixture.export(), 0o555);
        let probe = fixture.export().join(".probe");
        if permissions_ignored(std::fs::write(&probe, "").is_ok()) {
            return;
        }
        let report = fixture.purge();
        set_mode(&fixture.export(), 0o755);
        fixture.assert_kept(&report, "cannot save it to");
        fixture.assert_exports_once_fixed();
    }

    /// #3307: the volume is full while the export is written; the partial
    /// file is removed and the journal stays.
    #[test]
    fn a_draft_whose_export_hits_a_full_volume_is_kept_not_purged() {
        let fixture = DraftFixture::new();
        EXPORT_FAULT.with(|fault| fault.set(Some(ExportFault::Full)));
        let report = fixture.purge();
        EXPORT_FAULT.with(|fault| fault.set(None));
        fixture.assert_kept(&report, "cannot save it to");
        assert_eq!(
            std::fs::read_dir(fixture.export()).unwrap().count(),
            0,
            "no partial export is left behind"
        );
        fixture.assert_exports_once_fixed();
    }

    /// #3307: an export that reads back different from the draft is not
    /// confirmed.
    #[test]
    fn a_draft_whose_export_does_not_verify_is_kept_not_purged() {
        let fixture = DraftFixture::new();
        EXPORT_FAULT.with(|fault| fault.set(Some(ExportFault::Short)));
        let report = fixture.purge();
        EXPORT_FAULT.with(|fault| fault.set(None));
        fixture.assert_kept(&report, "does not match");
        assert_eq!(std::fs::read_dir(fixture.export()).unwrap().count(), 0);
        fixture.assert_exports_once_fixed();
    }

    /// #3307: a journal that cannot be read is kept.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_journal_is_kept_not_purged() {
        let fixture = DraftFixture::new();
        set_mode(&fixture.journal, 0o000);
        if permissions_ignored(std::fs::read(&fixture.journal).is_ok()) {
            return;
        }
        let report = fixture.purge();
        set_mode(&fixture.journal, 0o644);
        assert_eq!(
            std::fs::read_to_string(&fixture.journal).unwrap(),
            fixture.journal_text
        );
        assert_eq!(report.kept_drafts.len(), 1, "{report:?}");
        assert_eq!(report.kept_drafts[0].source, fixture.journal);
        assert!(report.kept_drafts[0].reason.contains("cannot read"));
        assert!(!fixture.state.join("settings.json").exists());
        fixture.assert_exports_once_fixed();
    }

    /// #3307: a drafts folder that cannot be listed might hold a linked
    /// journal whose target lies in any root: nothing is removed.
    #[cfg(unix)]
    #[test]
    fn an_unlistable_drafts_folder_is_kept_whole() {
        let fixture = DraftFixture::new();
        let drafts = fixture.state.join("editor-drafts");
        set_mode(&drafts, 0o000);
        if permissions_ignored(std::fs::read_dir(&drafts).is_ok()) {
            set_mode(&drafts, 0o755);
            return;
        }
        let report = fixture.purge();
        set_mode(&drafts, 0o755);
        assert_eq!(report.kept_drafts.len(), 1, "{report:?}");
        assert_eq!(report.kept_drafts[0].source, drafts);
        assert!(report.kept_drafts[0].reason.contains("cannot list"));
        assert_eq!(
            std::fs::read_to_string(&fixture.journal).unwrap(),
            fixture.journal_text
        );
        assert!(drafts.join("source-history/old.json").exists());
        assert!(fixture.state.join("settings.json").exists(), "{report:?}");
        assert_eq!(report.kept_for_drafts, vec![fixture.state.clone()]);
        fixture.assert_exports_once_fixed();
    }

    /// #3307: one draft exports, another cannot: only the unconfirmed one
    /// stays.
    #[test]
    fn only_drafts_without_a_confirmed_export_are_kept() {
        let fixture = DraftFixture::new();
        // No volume takes a 300-byte file name, so this export fails while
        // the first draft's export works.
        let other_note = fixture
            .base
            .join("Notes")
            .join(format!("{}.md", "a".repeat(300)));
        let other = fixture.state.join("editor-drafts/k2.json");
        write(
            &other,
            &serde_json::json!({"path": other_note, "base": "", "text": "second"}).to_string(),
        );
        let report = fixture.purge();
        assert_eq!(report.exported_drafts.len(), 1, "{report:?}");
        assert_eq!(
            std::fs::read_to_string(&report.exported_drafts[0]).unwrap(),
            "only copy"
        );
        assert!(!fixture.journal.exists(), "{report:?}");
        assert!(other.exists(), "{report:?}");
        assert_eq!(report.kept_drafts.len(), 1, "{report:?}");
        assert_eq!(report.kept_drafts[0].source, other);
        assert!(!fixture.state.join("settings.json").exists());
    }

    /// #3307: a symlinked state root holding a kept draft is left whole,
    /// neither unlinked nor followed.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_state_root_holding_a_kept_draft_stays() {
        let fixture = DraftFixture::new();
        let real = fixture.base.join("real-state");
        std::fs::rename(&fixture.state, &real).unwrap();
        std::os::unix::fs::symlink(&real, &fixture.state).unwrap();
        write(&fixture.export(), "not a folder");
        let report = fixture.purge();
        assert!(
            std::fs::symlink_metadata(&fixture.state).is_ok(),
            "{report:?}"
        );
        assert!(real.join("settings.json").exists(), "never followed");
        assert_eq!(
            std::fs::read_to_string(&fixture.journal).unwrap(),
            fixture.journal_text
        );
        assert_eq!(report.kept_for_drafts, vec![fixture.state.clone()]);
        // Positive control: once exported, the link goes and its target stays.
        std::fs::remove_file(fixture.export()).unwrap();
        let report = fixture.purge();
        assert!(report.kept_drafts.is_empty(), "{report:?}");
        assert!(std::fs::symlink_metadata(&fixture.state).is_err());
        assert!(real.join("settings.json").exists());
    }

    /// #3307: a journal the editor would refuse (garbled JSON, no text, no
    /// note, no `base`) is kept, not skipped and deleted, even when its text
    /// equals the note; a clean draft still goes.
    #[test]
    fn unparseable_journals_are_kept_not_purged() {
        let fixture = DraftFixture::new();
        let drafts = fixture.state.join("editor-drafts");
        write(&drafts.join("garbled.json"), "{\"path\": \"/x.md\", \"te");
        write(
            &drafts.join("no-text.json"),
            &serde_json::json!({"path": fixture.note, "base": ""}).to_string(),
        );
        write(
            &drafts.join("no-note.json"),
            r#"{"base": "", "text": "orphan"}"#,
        );
        write(
            &drafts.join("no-base.json"),
            &serde_json::json!({"path": fixture.note, "text": "saved text"}).to_string(),
        );
        let clean = drafts.join("clean.json");
        write(
            &clean,
            &serde_json::json!({"path": fixture.note, "base": "", "text": "saved text"})
                .to_string(),
        );
        // The only valid unsaved draft is exported, so its journal may go.
        let report = fixture.purge();
        assert_eq!(report.exported_drafts.len(), 1, "{report:?}");
        assert!(!fixture.journal.exists(), "an exported journal goes");
        assert!(!clean.exists(), "a draft equal to its note goes");
        let names = [
            "garbled.json",
            "no-text.json",
            "no-note.json",
            "no-base.json",
        ];
        let sources: BTreeSet<PathBuf> = report
            .kept_drafts
            .iter()
            .map(|kept| kept.source.clone())
            .collect();
        assert_eq!(
            sources,
            names.iter().map(|name| drafts.join(name)).collect(),
            "{report:?}"
        );
        for kept in &report.kept_drafts {
            assert!(kept.reason.contains("cannot parse"), "{kept:?}");
        }
        let no_base = report
            .kept_drafts
            .iter()
            .find(|kept| kept.source.ends_with("no-base.json"))
            .unwrap();
        assert_eq!(no_base.note.as_deref(), Some(fixture.note.as_path()));
        for name in names {
            assert!(drafts.join(name).exists(), "{name} kept: {report:?}");
        }
        assert!(!fixture.state.join("settings.json").exists());
        assert_eq!(report.kept_for_drafts, vec![fixture.state.clone()]);
    }

    /// #3307: flushing the export to disk fails.
    #[test]
    fn a_draft_whose_export_cannot_be_flushed_is_kept_not_purged() {
        let fixture = DraftFixture::new();
        EXPORT_FAULT.with(|fault| fault.set(Some(ExportFault::Flush)));
        let report = fixture.purge();
        EXPORT_FAULT.with(|fault| fault.set(None));
        fixture.assert_kept(&report, "injected flush failure");
        assert_eq!(std::fs::read_dir(fixture.export()).unwrap().count(), 0);
        fixture.assert_exports_once_fixed();
    }

    /// #3307: an editor still running publishes a newer revision after the
    /// purge judged the old one. The newer one is never removed unjudged: it
    /// is exported too.
    #[test]
    fn a_revision_published_during_the_purge_is_exported_not_lost() {
        let fixture = DraftFixture::new();
        let journal = fixture.journal.clone();
        let newer =
            serde_json::json!({"path": fixture.note, "base": "saved text", "text": "newer"})
                .to_string();
        let mut fired = false;
        PURGE_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |event, path: &Path| {
                if event == "claim" && !fired && path == journal {
                    fired = true;
                    std::fs::write(path, &newer).unwrap();
                }
            }))
        });
        let report = fixture.purge();
        PURGE_HOOK.with(|hook| *hook.borrow_mut() = None);
        let exported: BTreeSet<String> = report
            .exported_drafts
            .iter()
            .map(|path| std::fs::read_to_string(path).unwrap())
            .collect();
        assert_eq!(
            exported,
            BTreeSet::from(["only copy".to_owned(), "newer".to_owned()]),
            "{report:?}"
        );
        assert!(report.kept_drafts.is_empty(), "{report:?}");
        assert!(!fixture.state.exists(), "{report:?}");
    }

    /// #3307: a drafts folder linked to another place stays linked when a
    /// draft is kept, so the notice's path still leads to the journal.
    #[cfg(unix)]
    #[test]
    fn a_linked_drafts_folder_keeps_its_link_and_target() {
        let fixture = DraftFixture::new();
        let drafts = fixture.state.join("editor-drafts");
        let outside = fixture.base.join("elsewhere/drafts");
        std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
        std::fs::rename(&drafts, &outside).unwrap();
        std::os::unix::fs::symlink(&outside, &drafts).unwrap();
        write(&fixture.export(), "not a folder");
        let report = fixture.purge();
        fixture.assert_kept(&report, "cannot save it to");
        assert!(std::fs::symlink_metadata(&drafts)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(outside.join("k1.json").exists());
        // Positive control: once exported, the journal goes; the outside
        // folder is not Okilum's and stays.
        std::fs::remove_file(fixture.export()).unwrap();
        fixture.assert_exports_once_fixed();
        assert!(outside.exists() && !outside.join("k1.json").exists());
    }

    /// #3307: a journal that is a link into another removed root keeps the
    /// file it leads to.
    #[cfg(unix)]
    #[test]
    fn a_linked_journal_keeps_its_target_in_another_root() {
        let fixture = DraftFixture::new();
        let cache = fixture.base.join("cache/okilum");
        let target = cache.join("real.json");
        write(&target, &fixture.journal_text);
        write(&cache.join("index.bin"), "index");
        std::fs::remove_file(&fixture.journal).unwrap();
        std::os::unix::fs::symlink(&target, &fixture.journal).unwrap();
        let roots = vec![fixture.state.clone(), cache.clone()];
        let report = purge(
            &roots,
            Some(&fixture.state),
            &fixture.base.join("tmp"),
            &fixture.documents,
        );
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            fixture.journal_text,
            "{report:?}"
        );
        assert!(std::fs::symlink_metadata(&fixture.journal).is_ok());
        assert!(!cache.join("index.bin").exists(), "{report:?}");
        assert_eq!(report.kept_drafts.len(), 1, "{report:?}");
        assert!(report.kept_drafts[0].reason.contains("not a plain file"));
    }

    /// #3307: a state folder inside a stale search session survives the
    /// session sweep while it holds a kept draft.
    #[test]
    fn the_session_sweep_keeps_a_state_folder_holding_a_kept_draft() {
        let fixture = DraftFixture::new();
        let temp = fixture.base.join("tmp");
        let state = temp.join(format!("{SEARCH_SESSION_PREFIX}x/state"));
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        std::fs::rename(&fixture.state, &state).unwrap();
        let journal = state.join("editor-drafts/k1.json");
        write(&fixture.export(), "not a folder");
        let report = purge(&[], Some(&state), &temp, &fixture.documents);
        assert_eq!(
            std::fs::read_to_string(&journal).unwrap(),
            fixture.journal_text,
            "{report:?}"
        );
        assert!(!state.join("settings.json").exists(), "{report:?}");
        assert_eq!(
            report.kept_for_drafts,
            vec![temp.join(format!("{SEARCH_SESSION_PREFIX}x"))]
        );
    }

    /// #3307: Documents redirected into a root the purge removes: the export
    /// would go with it, so the draft is kept and nothing is written there.
    #[test]
    fn an_export_folder_inside_a_removed_root_keeps_the_draft() {
        let fixture = DraftFixture::new();
        let cache = fixture.base.join("cache/okilum");
        write(&cache.join("index.bin"), "index");
        let note = fixture.base.join("Notes/plain.txt");
        write(&note, "saved");
        let journal = fixture.state.join("editor-drafts/k2.json");
        write(
            &journal,
            &serde_json::json!({"path": note, "base": "saved", "text": "unsaved"}).to_string(),
        );
        let documents = cache.join("Documents");
        let roots = vec![fixture.state.clone(), cache.clone()];
        let report = purge(
            &roots,
            Some(&fixture.state),
            &fixture.base.join("tmp"),
            &documents,
        );
        assert!(report.exported_drafts.is_empty(), "{report:?}");
        assert_eq!(report.kept_drafts.len(), 2, "{report:?}");
        assert!(report
            .kept_drafts
            .iter()
            .all(|kept| kept.reason.contains("uninstall removes")));
        assert!(journal.exists() && fixture.journal.exists());
        assert!(!documents.exists(), "{report:?}");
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

    /// #3307, macOS: the app runs its editors until quit, so the purge leaves
    /// the emptied drafts folder for their next journal write; the post-quit
    /// cleanup removes it when it is still empty.
    #[test]
    fn a_purge_for_a_running_app_leaves_the_empty_drafts_folder() {
        let fixture = DraftFixture::new();
        let plan = Plan::remove_all(std::slice::from_ref(&fixture.state)).leaving_drafts_folder();
        let report = purge_planned(
            &plan,
            Some(&fixture.state),
            &fixture.base.join("tmp"),
            &fixture.documents,
        );
        assert_eq!(report.exported_drafts.len(), 1, "{report:?}");
        let drafts = fixture.state.join("editor-drafts");
        assert!(drafts.is_dir(), "{report:?}");
        assert_eq!(std::fs::read_dir(&drafts).unwrap().count(), 0);
        assert!(!fixture.state.join("settings.json").exists());
        assert_eq!(
            std::fs::read_dir(&fixture.state).unwrap().count(),
            1,
            "only the drafts folder stays"
        );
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
        PURGE_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |event, _: &Path| match event {
                "guarded" => pending.store(!done.load(SeqCst), SeqCst),
                "purged" => purged.store(true, SeqCst),
                _ => {}
            }))
        });
        let started = std::time::Instant::now();
        let report = windows_hook(&host);
        PURGE_HOOK.with(|hook| *hook.borrow_mut() = None);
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
                "roots",
                "stop",
                "registrations",
                "leftovers"
            ]
        );
    }

    /// #3307: a helper launch that never returns cannot hold the Windows
    /// hook past its budget; it counts as not started and is killed.
    #[cfg(unix)]
    #[test]
    fn a_hanging_helper_launch_is_bounded_and_counts_as_not_started() {
        let limit = std::time::Duration::from_millis(300);
        let started = std::time::Instant::now();
        assert!(!run_bounded(
            std::process::Command::new("/bin/sh").args(["-c", "sleep 30"]),
            limit
        ));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert!(!run_bounded(
            std::process::Command::new("/bin/sh").args(["-c", "exit 1"]),
            limit
        ));
        assert!(!run_bounded(
            &mut std::process::Command::new("/nonexistent/okilum-launcher"),
            limit
        ));
        // Positive control: a launch that succeeds in time.
        assert!(run_bounded(
            std::process::Command::new("/bin/sh").args(["-c", "exit 0"]),
            std::time::Duration::from_secs(5)
        ));
    }

    /// #3307: Sync cannot be stopped, so the hook removes nothing; the drafts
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
        assert_eq!(host.events(), ["state", "notice", "roots", "stop"]);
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
        assert!(notice.contains("could not stop Sync"), "{notice}");
    }

    /// #3307: an editor that starts its first draft after the guard looked
    /// (no drafts folder yet) creates it in a root that is emptied around it,
    /// so the new journal is judged, not removed with the root.
    #[test]
    fn a_first_draft_written_during_the_purge_is_judged() {
        let fixture = DraftFixture::new();
        let drafts = fixture.state.join("editor-drafts");
        std::fs::remove_dir_all(&drafts).unwrap();
        let journal = fixture.journal.clone();
        let text = fixture.journal_text.clone();
        PURGE_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |event, _: &Path| {
                if event == "guarded" {
                    write(&journal, &text);
                }
            }))
        });
        write(&fixture.export(), "not a folder");
        let report = fixture.purge();
        PURGE_HOOK.with(|hook| *hook.borrow_mut() = None);
        fixture.assert_kept(&report, "cannot save it to");
        // Positive control: without any draft the whole root goes.
        std::fs::remove_file(fixture.export()).unwrap();
        fixture.assert_exports_once_fixed();
        let fresh = DraftFixture::new();
        std::fs::remove_dir_all(fresh.state.join("editor-drafts")).unwrap();
        let report = fresh.purge();
        assert!(!fresh.state.exists(), "{report:?}");
        assert_eq!(report.removed, vec![fresh.state.clone()]);
    }

    /// #3307: a journal spelled `.JSON` is still a journal; a folder in the
    /// drafts folder that holds a linked journal's target, or is not the
    /// editor's bookkeeping, is left alone.
    #[cfg(unix)]
    #[test]
    fn only_the_editors_bookkeeping_is_removed_beside_journals() {
        let fixture = DraftFixture::new();
        let drafts = fixture.state.join("editor-drafts");
        let upper = drafts.join("K2.JSON");
        write(
            &upper,
            &serde_json::json!({"path": fixture.base.join("Notes/u.md"), "base": "", "text": "u"})
                .to_string(),
        );
        let archived = drafts.join("archive/k3.json");
        write(&archived, &fixture.journal_text);
        std::os::unix::fs::symlink(&archived, drafts.join("k3.json")).unwrap();
        write(&drafts.join("notes-by-hand/idea.txt"), "mine");
        // A journal write in flight: partial (kept) and flushed (judged).
        write(&drafts.join(".tmpAbC1"), "{\"path\": \"/x.md\", \"te");
        write(
            &drafts.join(".tmpDeF2"),
            &serde_json::json!({"path": fixture.note, "base": "", "text": "saved text"})
                .to_string(),
        );
        write(&fixture.export(), "not a folder");
        let report = fixture.purge();
        assert!(upper.exists(), "{report:?}");
        assert!(report.kept_drafts.iter().any(|kept| kept.source == upper));
        assert_eq!(
            std::fs::read_to_string(&archived).unwrap(),
            fixture.journal_text
        );
        assert!(drafts.join("notes-by-hand/idea.txt").exists());
        assert!(drafts.join(".tmpAbC1").exists(), "{report:?}");
        assert!(report
            .kept_drafts
            .iter()
            .any(|kept| kept.source == drafts.join(".tmpAbC1")));
        assert!(!drafts.join(".tmpDeF2").exists(), "{report:?}");
        assert!(!drafts.join("source-history").exists(), "{report:?}");
        assert!(!drafts.join("k1.lock").exists(), "{report:?}");
    }

    /// #3307: the state folder reached through a link inside a stale search
    /// session: the session goes with its link, the drafts are settled where
    /// the link led, and the notice names that place.
    #[cfg(unix)]
    #[test]
    fn drafts_behind_a_removed_link_are_still_settled_and_named() {
        let fixture = DraftFixture::new();
        let temp = fixture.base.join("tmp");
        let session = temp.join(format!("{SEARCH_SESSION_PREFIX}old"));
        std::fs::create_dir_all(&session).unwrap();
        let link = session.join("profile-link");
        std::os::unix::fs::symlink(&fixture.state, &link).unwrap();
        write(&fixture.export(), "not a folder");
        let report = purge(&[], Some(&link), &temp, &fixture.documents);
        assert!(!session.exists(), "{report:?}");
        assert_eq!(
            std::fs::read_to_string(&fixture.journal).unwrap(),
            fixture.journal_text
        );
        let real = std::fs::canonicalize(&fixture.journal).unwrap();
        assert_eq!(report.kept_drafts.len(), 1, "{report:?}");
        assert_eq!(report.kept_drafts[0].source, real);
        assert!(kept_drafts_notice(&report, NOTICE_ALL)
            .unwrap()
            .contains(&real.display().to_string()));
    }

    /// #3307: pending input whose text equals the note (an Undo back to the
    /// saved text while an older save is in flight) is a newer intent than
    /// the file: it is exported, or kept, never dropped as saved.
    #[test]
    fn pending_input_equal_to_the_note_is_exported_not_dropped() {
        let fixture = DraftFixture::new();
        let pending = fixture.state.join("editor-drafts/k2.json");
        let text = serde_json::json!({
            "path": fixture.note, "base": "older", "text": "saved text", "pending_input": true
        })
        .to_string();
        write(&pending, &text);
        write(&fixture.export(), "not a folder");
        let report = fixture.purge();
        assert_eq!(std::fs::read_to_string(&pending).unwrap(), text);
        assert!(report.kept_drafts.iter().any(|kept| kept.source == pending));
        std::fs::remove_file(fixture.export()).unwrap();
        let report = fixture.purge();
        let exported: BTreeSet<String> = report
            .exported_drafts
            .iter()
            .map(|path| std::fs::read_to_string(path).unwrap())
            .collect();
        assert_eq!(
            exported,
            BTreeSet::from(["only copy".to_owned(), "saved text".to_owned()]),
            "{report:?}"
        );
        assert!(!fixture.state.exists(), "{report:?}");
    }

    /// #3307: what an interrupted Windows journal write leaves beside the
    /// journal holds journal bytes: it is settled like a journal, so a
    /// normal uninstall still removes everything.
    #[test]
    fn interrupted_windows_journal_writes_are_settled_like_journals() {
        let fixture = DraftFixture::new();
        let prepared = fixture
            .state
            .join("editor-drafts/.okilum-save-0f1e.prepared");
        write(
            &prepared,
            &serde_json::json!({"path": fixture.note, "base": "saved text", "text": "prepared"})
                .to_string(),
        );
        let report = fixture.purge();
        assert!(report.kept_drafts.is_empty(), "{report:?}");
        assert_eq!(report.exported_drafts.len(), 2, "{report:?}");
        assert!(!fixture.state.exists(), "{report:?}");
    }

    /// #3307: a newly created export folder whose entry cannot be flushed
    /// into its parent keeps every draft, not only the first: the failure
    /// is remembered although a second flush would work.
    #[test]
    fn a_new_export_folder_that_cannot_be_flushed_keeps_every_draft() {
        let fixture = DraftFixture::new();
        write(
            &fixture.state.join("editor-drafts/k2.json"),
            &serde_json::json!({"path": fixture.base.join("Notes/two.md"), "base": "", "text": "2"})
                .to_string(),
        );
        EXPORT_FAULT.with(|fault| fault.set(Some(ExportFault::FolderFlush)));
        let report = fixture.purge();
        EXPORT_FAULT.with(|fault| fault.set(None));
        assert!(report.exported_drafts.is_empty(), "{report:?}");
        assert_eq!(report.kept_drafts.len(), 2, "{report:?}");
        assert!(report
            .kept_drafts
            .iter()
            .all(|kept| kept.reason.contains("injected folder flush failure")));
        assert!(fixture.journal.exists());
    }

    /// #3307: what is removed after the purge (macOS post-quit cleanup,
    /// Velopack's install folder) is no place for an export.
    #[test]
    fn exports_never_go_where_cleanup_removes_later() {
        let fixture = tempfile::tempdir().unwrap();
        let caches = fixture.path().join("Library/Caches/com.befeast.okilum");
        std::fs::create_dir_all(&caches).unwrap();
        let plan = Plan::remove_all(&[]);
        let export = caches.join("Documents").join(DRAFT_EXPORT_FOLDER);
        let refused = export_refused(&export, &plan, &[], std::slice::from_ref(&caches));
        assert!(refused.unwrap().contains("uninstall removes"));
        let elsewhere = fixture.path().join("Documents").join(DRAFT_EXPORT_FOLDER);
        assert_eq!(
            export_refused(&elsewhere, &plan, &[], std::slice::from_ref(&caches)),
            None
        );
    }

    #[test]
    fn the_kept_drafts_notice_names_its_folder_and_fits_its_bound() {
        let mut report = Report::default();
        for n in 0..30 {
            report.kept_drafts.push(KeptDraft {
                source: PathBuf::from(format!("/state/editor-drafts/{n}.json")),
                note: None,
                reason: "cannot parse the draft".into(),
            });
        }
        let all = kept_drafts_notice(&report, NOTICE_ALL).unwrap();
        assert!(all.starts_with("30 unsaved draft(s)"), "{all}");
        assert!(all.contains("kept in /state/editor-drafts:"), "{all}");
        assert!(
            all.contains("/29.json") && !all.contains("more in"),
            "{all}"
        );
        let bounded = kept_drafts_notice(&report, 300).unwrap();
        assert!(bounded.contains("kept in /state/editor-drafts:"));
        assert!(bounded.contains("/0.json") && !bounded.contains("/29.json"));
        assert!(bounded.contains("more in the same folder"), "{bounded}");
        let listed = bounded.matches(".json\n").count();
        assert!(bounded.contains(&format!("…and {} more", 30 - listed)));
        assert_eq!(kept_drafts_notice(&Report::default(), NOTICE_ALL), None);
        // An entry too long for the budget is counted, later ones still listed.
        report.kept_drafts.insert(
            0,
            KeptDraft {
                source: PathBuf::from(format!("/state/editor-drafts/{}.json", "x".repeat(400))),
                note: None,
                reason: "cannot parse the draft".into(),
            },
        );
        let bounded = kept_drafts_notice(&report, 300).unwrap();
        assert!(
            !bounded.contains("xxxx") && bounded.contains("/0.json"),
            "{bounded}"
        );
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
        write(
            &bin.join("defaults"),
            "#!/bin/sh\n[ \"$1\" = read ] && echo com.befeast.okilum\nexit 0\n",
        );
        std::fs::set_permissions(bin.join("defaults"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let app = fixture.path().join("Applications/Okilum.app");
        write(&app.join("Contents/Info.plist"), "plist");
        write(&lib.join("Preferences/com.befeast.okilum.plist"), "x");
        let state = lib.join("Caches/com.befeast.okilum/state");
        write(&state.join("editor-drafts/k.json"), "draft");
        let exited = std::process::Command::new("true").spawn().unwrap();
        let pid = exited.id();
        let mut exited = exited;
        exited.wait().unwrap();
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", MACOS_CLEANUP, "okilum-uninstall"])
            .arg(&app)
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
        write(&app.join("Contents/Info.plist"), "plist");
        let state = lib.join("Application Support/com.befeast.okilum");
        write(&state.join("settings.json"), "{}");
        let drafts = lib.join("Caches/com.befeast.okilum/linked-drafts");
        write(&drafts.join("k.json"), "linked draft");
        // A linked journal's target in another cleaned folder stays too.
        let target = lib.join("WebKit/com.befeast.okilum/k2.json");
        write(&target, "linked journal");
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", MACOS_CLEANUP, "okilum-uninstall"])
            .arg(&app)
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

        let fixture = DraftFixture::new();
        let real_home = fixture.base.join("real home");
        let home = fixture.base.join("home");
        let cache = real_home.join("Library/Caches/com.befeast.okilum");
        let drafts = fixture.state.join("editor-drafts");
        std::fs::create_dir_all(&cache).unwrap();
        symlink(&real_home, &home).unwrap();
        std::fs::rename(&drafts, cache.join("journals")).unwrap();
        symlink(cache.join("journals"), &drafts).unwrap();
        let known = drafts.join("already-reported.json");
        write(&known, "unreadable draft");
        let plan = Plan::remove_all(std::slice::from_ref(&fixture.state)).leaving_drafts_folder();
        let report = purge_planned(
            &plan,
            Some(&fixture.state),
            &fixture.base.join("tmp"),
            &fixture.documents,
        );
        assert_eq!(report.kept_drafts.len(), 1, "{report:?}");
        assert_eq!(report.kept_drafts[0].source, known);
        assert_eq!(report.exported_drafts.len(), 1, "{report:?}");

        let bin = fixture.base.join("bin");
        for (name, script) in [
            (
                "defaults",
                "if [ \"$1\" = read ]; then echo com.befeast.okilum; fi",
            ),
            ("osascript", "printf '%s\\n' \"$@\" > \"$HOME/alert\""),
        ] {
            let command = bin.join(name);
            write(&command, &format!("#!/bin/sh\n{script}\n"));
            std::fs::set_permissions(command, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let app = fixture.base.join("Applications/Okilum.app");
        write(&app.join("Contents/Info.plist"), "plist");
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
            .arg(&app)
            .arg(editor.id().to_string())
            .arg(&fixture.state)
            .args(&report.drafts_left)
            .arg(format!("reported:{}", known.display()))
            .env("HOME", &home)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .spawn()
            .unwrap();
        assert!(!journal.exists());
        writeln!(editor.stdin.take().unwrap(), "quit").unwrap();
        assert!(editor.wait().unwrap().success());
        assert!(cleanup.wait().unwrap().success());
        assert!(!app.exists(), "ordinary bundle cleanup still runs");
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
        fn isolated_profile(&self) -> bool {
            self.isolated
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
        fn remove_registrations(&self) {
            self.event("registrations");
        }
        fn state_directory(&self) -> Option<PathBuf> {
            self.event("state");
            Some(self.state.clone())
        }
        fn temp_directory(&self) -> PathBuf {
            self.documents.clone()
        }
        fn documents_directory(&self) -> PathBuf {
            self.documents.clone()
        }
        fn remove_leftovers(&self, drafts: &[PathBuf], remove: bool, notify: bool) -> Launch {
            self.event(match (remove, notify) {
                (false, _) => "notice",
                (true, false) => "leftovers",
                (true, true) => "leftovers+notice",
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
                Some(delay) if !remove => {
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

    /// #3109, through the production hook `windows_hook`: Sync's task is
    /// stopped (authenticated stop + unregister) before registrations and
    /// files go, and the state root `%LOCALAPPDATA%\okilum` keeps
    /// `Okilum\Sync` and `Okilum\SyncDirect`. The pre-#3109 hook (no stop,
    /// whole roots removed) fails both the event order and the identity checks.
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
                "roots",
                "stop",
                "registrations",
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

    /// #3109: a failed authenticated stop removes nothing, not even
    /// registrations.
    #[test]
    fn windows_hook_removes_nothing_when_sync_cannot_be_stopped() {
        let fixture = tempfile::tempdir().unwrap();
        let mut host = FakeHost::new(fixture.path());
        host.stop = Err("Sync helper is not answering");
        let error = windows_hook(&host).unwrap_err();
        assert!(format!("{error:#}").contains("not answering"), "{error:#}");
        assert_eq!(host.events(), ["state", "notice", "roots", "stop"]);
        assert!(host.untouched());
    }

    /// #3109: an unresolvable kept path or root refuses before Sync is
    /// touched; nothing is stopped or removed.
    #[test]
    fn windows_hook_removes_nothing_when_a_path_cannot_be_resolved() {
        let fixture = tempfile::tempdir().unwrap();
        let mut host = FakeHost::new(fixture.path());
        host.sync = PathBuf::from("Okilum").join("Sync");
        assert!(windows_hook(&host).is_err());
        assert_eq!(host.events(), ["state", "notice", "roots"]);
        assert!(host.untouched());
        // A dangling link as the final component of a root (#3112 review).
        #[cfg(unix)]
        {
            let host = FakeHost::new(fixture.path());
            let config = host.roots[1].clone();
            std::fs::remove_dir_all(&config).unwrap();
            std::os::unix::fs::symlink(fixture.path().join("gone"), &config).unwrap();
            assert!(windows_hook(&host).is_err());
            assert_eq!(host.events(), ["state", "notice", "roots"]);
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
            ["state", "notice", "roots", "registrations", "leftovers"]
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

    /// #3109 FIX FIRST: `%LOCALAPPDATA%` reached through a junction. The root
    /// and Sync's kept folders name the same NTFS folder through different
    /// spellings; the purge empties it around Sync either way.
    #[cfg(windows)]
    #[test]
    fn windows_junctioned_local_app_data_keeps_sync_identity() {
        let fixture = tempfile::tempdir().unwrap();
        let real = fixture.path().join("Local");
        let alias = fixture.path().join("LocalLink");
        let state = real.join("okilum");
        write(&state.join("Sync/config/cert.pem"), "certificate");
        write(&state.join("SyncDirect/direct.json"), "{}");
        junction(&alias, &real);
        let documents = fixture.path().join("Documents");
        for (root_base, keep_base) in [(&alias, &real), (&real, &alias)] {
            write(&state.join("settings.json"), "{}");
            write(&state.join("reader/index.bin"), "index");
            let root = root_base.join("okilum");
            let keep = vec![
                keep_base.join("Okilum").join("Sync"),
                keep_base.join("Okilum").join("SyncDirect"),
            ];
            let plan = Plan::keeping(std::slice::from_ref(&root), &keep).unwrap();
            let report = purge_planned(&plan, None, &documents, &documents);
            assert!(report.failed.is_empty(), "{report:?}");
            assert_eq!(report.kept_for_sync, vec![root.clone()], "{report:?}");
            assert!(!state.join("settings.json").exists(), "{report:?}");
            assert!(!state.join("reader").exists(), "{report:?}");
            assert_eq!(
                std::fs::read_to_string(state.join("Sync/config/cert.pem")).unwrap(),
                "certificate"
            );
            assert!(state.join("SyncDirect/direct.json").exists());
            assert!(is_link(&alias), "the junction itself stays");
        }
    }

    /// #3109 FIX FIRST: a state root that is itself a junction is never
    /// followed or emptied; an unrelated junctioned root loses only its link,
    /// and a junction inside an emptied root is removed as a link.
    #[cfg(windows)]
    #[test]
    fn windows_junctioned_roots_are_never_followed() {
        let fixture = tempfile::tempdir().unwrap();
        let outside = fixture.path().join("Elsewhere");
        write(&outside.join("sentinel.pdf"), "not notes");
        let local = fixture.path().join("Local");
        std::fs::create_dir_all(&local).unwrap();
        let documents = fixture.path().join("Documents");
        let state = local.join("okilum");
        junction(&state, &outside);
        let keep = vec![
            local.join("Okilum").join("Sync"),
            local.join("Okilum").join("SyncDirect"),
        ];
        let plan = Plan::keeping(std::slice::from_ref(&state), &keep).unwrap();
        let report = purge_planned(&plan, None, &documents, &documents);
        assert_eq!(report.kept_for_sync, vec![state.clone()]);
        assert!(report.removed.is_empty(), "{report:?}");
        assert!(outside.join("sentinel.pdf").exists(), "target untouched");
        assert!(is_link(&state));

        // Positive control: an unrelated junctioned root loses only its link.
        let cache = local.join("cache-okilum");
        junction(&cache, &outside);
        let plan = Plan::keeping(std::slice::from_ref(&cache), &keep).unwrap();
        let report = purge_planned(&plan, None, &documents, &documents);
        assert_eq!(report.removed, vec![cache.clone()], "{report:?}");
        assert!(std::fs::symlink_metadata(&cache).is_err());
        assert!(
            outside.join("sentinel.pdf").exists(),
            "link removed, target kept"
        );

        // A junction inside a root emptied around Sync goes as a link.
        let real = fixture.path().join("Local2").join("okilum");
        write(&real.join("Sync/journal.json"), "{}");
        junction(&real.join("link"), &outside);
        let keep = vec![real.join("Sync")];
        let plan = Plan::keeping(std::slice::from_ref(&real), &keep).unwrap();
        let report = purge_planned(&plan, None, &documents, &documents);
        assert!(report.failed.is_empty(), "{report:?}");
        assert!(std::fs::symlink_metadata(real.join("link")).is_err());
        assert!(outside.join("sentinel.pdf").exists(), "target untouched");
        assert!(real.join("Sync/journal.json").exists());
    }

    /// #3109 FIX FIRST: a dangling junction on a root's way or on a kept path
    /// cannot be resolved, so the plan refuses and nothing is removed.
    #[cfg(windows)]
    #[test]
    fn windows_dangling_junction_refuses_the_plan() {
        let fixture = tempfile::tempdir().unwrap();
        let local = fixture.path().join("Local");
        let state = local.join("okilum");
        write(&state.join("settings.json"), "{}");
        let gone = fixture.path().join("gone");
        std::fs::create_dir_all(&gone).unwrap();
        let broken = fixture.path().join("Broken");
        junction(&broken, &gone);
        std::fs::remove_dir(&gone).unwrap();
        let keep = vec![local.join("Okilum").join("Sync")];
        let roots = vec![state.clone(), broken.join("okilum")];
        assert!(Plan::keeping(&roots, &keep).is_err());
        std::fs::create_dir_all(&gone).unwrap();
        junction(&local.join("Okilum").join("Sync"), &gone);
        std::fs::remove_dir(&gone).unwrap();
        assert!(Plan::keeping(std::slice::from_ref(&state), &keep).is_err());
        assert!(
            state.join("settings.json").exists(),
            "planning changes nothing"
        );
    }

    /// #3112 review: a dangling junction as the final component of a root
    /// (`%APPDATA%\okilum`) refuses in the production hook before Sync is
    /// stopped; nothing is removed and the junction stays.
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
        assert_eq!(host.events(), ["state", "notice", "roots"]);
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
    fn purge_keeps_sync_identity_inside_a_config_root_that_shares_its_folder() {
        let fixture = tempfile::tempdir().unwrap();
        let base = fixture.path().join("Application Support");
        // The config root as `roots()` names it on macOS.
        let config = base.join("okilum");
        write(&config.join("reader-layout.json"), "{}");
        write(&config.join("profiles/brain.json"), "{}");
        write(&config.join("Sync/journal.json"), "{}");
        write(&config.join("Sync/config/cert.pem"), "certificate");
        write(&config.join("SyncDirect/journal.json"), "{}");
        let documents = fixture.path().join("Documents");
        // Sync's own spelling; on a case-insensitive volume the same folder.
        let spelled = if IGNORE_CASE { "Okilum" } else { "okilum" };
        let keep = vec![
            base.join(spelled).join("Sync"),
            base.join(spelled).join("SyncDirect"),
        ];
        let plan = Plan::keeping(std::slice::from_ref(&config), &keep).unwrap();
        let report = purge_planned(&plan, None, &documents, &documents);
        assert!(!config.join("reader-layout.json").exists());
        assert!(!config.join("profiles").exists());
        assert_eq!(
            std::fs::read_to_string(config.join("Sync/config/cert.pem")).unwrap(),
            "certificate"
        );
        assert!(config.join("Sync/journal.json").exists());
        assert!(config.join("SyncDirect/journal.json").exists());
        assert_eq!(report.kept_for_sync, vec![config.clone()]);
        assert!(report.failed.is_empty(), "{report:?}");
        // Positive control: without a kept path the root goes as before.
        let report = purge(std::slice::from_ref(&config), None, &documents, &documents);
        assert_eq!(report.removed, vec![config.clone()]);
        assert!(!config.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_config_root_is_never_followed_or_emptied() {
        let fixture = tempfile::tempdir().unwrap();
        let outside = fixture.path().join("Elsewhere");
        write(&outside.join("sentinel.pdf"), "not notes");
        let base = fixture.path().join("Application Support");
        std::fs::create_dir_all(&base).unwrap();
        let config = base.join("okilum");
        std::os::unix::fs::symlink(&outside, &config).unwrap();
        // Sync never set up: the kept paths do not exist.
        let keep = vec![config.join("Sync"), config.join("SyncDirect")];
        let documents = fixture.path().join("Documents");
        let plan = Plan::keeping(std::slice::from_ref(&config), &keep).unwrap();
        let report = purge_planned(&plan, None, &documents, &documents);
        assert_eq!(report.kept_for_sync, vec![config.clone()]);
        assert!(report.removed.is_empty(), "{report:?}");
        assert!(outside.join("sentinel.pdf").exists(), "target untouched");
        assert!(std::fs::symlink_metadata(&config)
            .unwrap()
            .file_type()
            .is_symlink());
        // Positive control: an unrelated symlinked root loses only its link.
        let cache = base.join("cache-okilum");
        std::os::unix::fs::symlink(&outside, &cache).unwrap();
        let plan = Plan::keeping(std::slice::from_ref(&cache), &keep).unwrap();
        let report = purge_planned(&plan, None, &documents, &documents);
        assert_eq!(report.removed, vec![cache.clone()]);
        assert!(std::fs::symlink_metadata(&cache).is_err());
        assert!(
            outside.join("sentinel.pdf").exists(),
            "link removed, target kept"
        );
    }

    #[cfg(unix)]
    #[test]
    fn kept_paths_match_a_config_root_reached_through_a_symlinked_home() {
        let fixture = tempfile::tempdir().unwrap();
        let real = fixture.path().join("real-home");
        let alias = fixture.path().join("alias-home");
        let config = real.join("Application Support/okilum");
        write(&config.join("reader-layout.json"), "{}");
        write(&config.join("Sync/config/key.pem"), "key");
        write(&config.join("SyncDirect/journal.json"), "{}");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let documents = fixture.path().join("Documents");
        // Root through the alias, kept paths through the real home, and back.
        for (root_home, keep_home) in [(&alias, &real), (&real, &alias)] {
            let root = root_home.join("Application Support/okilum");
            write(&root.join("reader-layout.json"), "{}");
            let keep = vec![
                keep_home.join("Application Support/okilum/Sync"),
                keep_home.join("Application Support/okilum/SyncDirect"),
            ];
            let plan = Plan::keeping(std::slice::from_ref(&root), &keep).unwrap();
            let report = purge_planned(&plan, None, &documents, &documents);
            assert!(report.failed.is_empty(), "{report:?}");
            assert!(!config.join("reader-layout.json").exists());
            assert_eq!(
                std::fs::read_to_string(config.join("Sync/config/key.pem")).unwrap(),
                "key"
            );
            assert!(config.join("SyncDirect/journal.json").exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_kept_symlink_into_another_root_keeps_that_root() {
        let fixture = tempfile::tempdir().unwrap();
        let config = fixture.path().join("Application Support/okilum");
        write(&config.join("reader-layout.json"), "{}");
        // XDG_CONFIG_HOME's okilum is another root; Sync links into it.
        let xdg = fixture.path().join("xdg/okilum");
        write(&xdg.join("config/key.pem"), "key");
        std::os::unix::fs::symlink(&xdg, config.join("Sync")).unwrap();
        let keep = vec![config.join("Sync"), config.join("SyncDirect")];
        let roots = vec![config.clone(), xdg.clone()];
        let documents = fixture.path().join("Documents");
        let plan = Plan::keeping(&roots, &keep).unwrap();
        let report = purge_planned(&plan, None, &documents, &documents);
        assert!(report.failed.is_empty(), "{report:?}");
        assert!(!config.join("reader-layout.json").exists());
        assert!(std::fs::symlink_metadata(config.join("Sync"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            std::fs::read_to_string(xdg.join("config/key.pem")).unwrap(),
            "key"
        );
        assert!(report.kept_for_sync.contains(&xdg), "{report:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_on_a_root_or_kept_path_refuses_the_plan() {
        let fixture = tempfile::tempdir().unwrap();
        let config = fixture.path().join("Application Support/okilum");
        write(&config.join("reader-layout.json"), "{}");
        let keep = vec![config.join("Sync")];
        // XDG_CONFIG_HOME is a dangling symlink: its okilum root is missing
        // but cannot be resolved either.
        let xdg = fixture.path().join("xdg");
        std::os::unix::fs::symlink(fixture.path().join("gone"), &xdg).unwrap();
        let roots = vec![config.clone(), xdg.join("okilum")];
        assert!(Plan::keeping(&roots, &keep).is_err());
        // A kept path that is a dangling symlink cannot be resolved either.
        std::os::unix::fs::symlink(fixture.path().join("gone"), config.join("Sync")).unwrap();
        assert!(Plan::keeping(std::slice::from_ref(&config), &keep).is_err());
        // Control: an ordinary missing root is fine.
        std::fs::remove_file(config.join("Sync")).unwrap();
        let missing = vec![config.clone(), fixture.path().join("absent/okilum")];
        assert!(Plan::keeping(&missing, &keep).is_ok());
        assert!(
            config.join("reader-layout.json").exists(),
            "planning changes nothing"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_config_root_is_reported_not_silently_kept() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = tempfile::tempdir().unwrap();
        let config = fixture.path().join("Application Support/okilum");
        write(&config.join("reader-layout.json"), "{}");
        write(&config.join("Sync/journal.json"), "{}");
        let keep = vec![config.join("Sync")];
        let documents = fixture.path().join("Documents");
        let plan = Plan::keeping(std::slice::from_ref(&config), &keep).unwrap();
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = std::fs::read_dir(&config).is_err();
        let report = purge_planned(&plan, None, &documents, &documents);
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o700)).unwrap();
        // A privileged runner can read anything; the report needs a real denial.
        if unreadable {
            assert!(
                report
                    .failed
                    .iter()
                    .any(|(path, _)| path.ends_with("okilum")),
                "{report:?}"
            );
            assert!(config.join("reader-layout.json").exists(), "fails safe");
        }
        assert!(config.join("Sync/journal.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn an_unresolvable_kept_path_refuses_the_plan() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = tempfile::tempdir().unwrap();
        let locked = fixture.path().join("locked");
        std::fs::create_dir_all(locked.join("inner")).unwrap();
        let config = fixture.path().join("okilum");
        write(&config.join("reader-layout.json"), "{}");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = std::fs::read_dir(locked.join("inner")).is_err();
        let planned = Plan::keeping(
            std::slice::from_ref(&config),
            &[locked.join("inner/Okilum/Sync")],
        );
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        // A privileged runner can read anything; the refusal needs a real denial.
        if unreadable {
            assert!(planned.is_err(), "{planned:?}");
        }
        assert!(Plan::keeping(
            std::slice::from_ref(&config),
            &[PathBuf::from("relative/Sync")]
        )
        .is_err());
        assert!(
            config.join("reader-layout.json").exists(),
            "planning changes nothing"
        );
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
        // A fake `defaults` records calls and answers the bundle id.
        write(
            &bin.join("defaults"),
            &format!(
                "#!/bin/sh\necho \"$@\" >> '{}'\n[ \"$1\" = read ] && echo com.befeast.okilum\nexit 0\n",
                calls.display()
            ),
        );
        std::fs::set_permissions(bin.join("defaults"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let app = fixture.path().join("Applications/Okilum.app");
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
            .arg(&app)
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
        assert!(!app.exists(), "the app moved to the Trash");
        let trash: Vec<_> = std::fs::read_dir(home.join(".Trash"))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(trash.len(), 1);
        assert!(trash[0].path().join("Contents/Info.plist").exists());

        // A state folder holding anything besides the log keeps it (a vault
        // there is never touched); only the log goes.
        let app = fixture.path().join("Applications/Okilum.app");
        write(&app.join("Contents/Info.plist"), "plist");
        write(&state.join("reader-diagnostic.log"), "x");
        write(&state.join("Notes/note.md"), "keep");
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", MACOS_CLEANUP, "okilum-uninstall"])
            .arg(&app)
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

        // An executable outside an app bundle (a development build) must not
        // fall back to the production id: nothing is cleaned.
        write(&lib.join("Preferences/com.befeast.okilum.plist"), "x");
        let loose = fixture.path().join("target/debug");
        std::fs::create_dir_all(&loose).unwrap();
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", MACOS_CLEANUP, "okilum-uninstall"])
            .arg(&loose)
            .arg(pid.to_string())
            .env("HOME", &home)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .status()
            .unwrap();
        assert!(status.success());
        assert!(lib.join("Preferences/com.befeast.okilum.plist").exists());
        assert!(loose.exists());
    }

    #[test]
    fn vault_containment_ignores_case_where_the_file_system_does() {
        let root = Path::new("/Users/u/AppData/Local/okilum");
        let vault = Path::new("/users/U/appdata/local/OKILUM/notes");
        assert!(inside(vault, root, true), "NTFS-style comparison");
        assert!(
            !inside(vault, root, false),
            "positive control: exact comparison differs"
        );
        assert!(!inside(
            Path::new("/Users/u/AppData/Local/okilum2/x"),
            root,
            true
        ));
        assert!(inside(root, root, true));
    }

    #[test]
    fn windows_verbatim_vault_roots_are_recognised() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path();
        write(
            &state.join("update-session.json"),
            r#"{"recent_roots":["\\\\?\\C:\\Users\\u\\Notes","\\\\?\\UNC\\nas\\share\\vault"]}"#,
        );
        write(
            &state.join("reader-ui.json"),
            r#"{"vaults":{"reader:/home/u/notes":{}}}"#,
        );
        assert_eq!(
            recorded_vaults(state),
            vec![
                PathBuf::from(r"C:\Users\u\Notes"),
                PathBuf::from(r"\\nas\share\vault"),
                PathBuf::from("/home/u/notes"),
            ]
        );
    }

    /// Production code that computes a base directory, per source file. A new
    /// site means the app may write somewhere the uninstaller does not know:
    /// add it to docs/uninstall.md and `roots()` (or the OS-specific removal),
    /// then update this list.
    const BASE_DIRECTORY_SITES: &[(&str, usize)] = &[
        ("crates/okilum-shell/src/linux_sprint.rs", 5),
        // Explicit macOS Sync QA validates HOME inside its caller-owned profile;
        // it adds no account root. See the isolated QA inventory in uninstall.md.
        ("crates/okilum-shell/src/main.rs", 1),
        // Roots, crash dumps, the Velopack log folder, the Linux sync units,
        // the drafts export, the macOS home, and the places removed after the
        // purge that exports must avoid (macOS Library, Velopack's install
        // folder; all in the inventory).
        ("crates/okilum-shell/src/app_footprint.rs", 13),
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
        // Linux editor icons (#1400): reads desktop entries, icon themes and
        // the GTK/KDE icon-theme setting; writes nothing.
        (
            "crates/okilum-shell-platform/src/open_in/icons/desktop.rs",
            3,
        ),
        ("crates/okilum-shell-kit/src/reader_history.rs", 4),
        ("crates/okilum-shell-kit/src/reader_layout.rs", 3),
        // Two more: Create a new vault suggests ~/Documents in the save
        // dialog (#1357); the user picks the folder, it is theirs.
        ("crates/okilum-shell/src/reader_open.rs", 6),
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
        // Moves notes to the system trash; not an app-owned location.
        ("crates/okilum-shell-platform/src/reader_trash_fs.rs", 2),
        // Reads the home folder only to suggest ~/Documents when a new untitled
        // file is saved (the user picks the folder) and to shorten paths to «~»
        // in Recent (#1528); drafts live under the state root.
        ("crates/okilum-shell/src/reader_untitled.rs", 2),
        ("crates/okilum-shell/src/workspace.rs", 3),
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
            3
        );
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
        assert_eq!(
            found, expected,
            "update docs/uninstall.md, roots() and this list"
        );
    }
}
