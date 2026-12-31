//! Windows Restart now: notice when Velopack did not install the update (#3756).
//!
//! `Update.exe apply` shows no error dialog. When it cannot install the package
//! (for example because another process still has `<install>\current` open, so
//! the folder cannot be renamed), it starts the previous version again and
//! writes the reason only to its own log.
//!
//! Restart now writes a record under a temporary name and publishes it (rename)
//! as `windows-update-restart-<attempt id>` only after Update.exe has started.
//! The relaunch with that id in its arguments claims exactly that file
//! (rename), so it is reported at most once, and only within `LIFETIME`. Any
//! start removes records it read as expired; a fresh record of another
//! attempt has another name and is never touched. When the previous version is running, the report carries the
//! warning and error lines of the Update.exe session that waited for the
//! arming process, read off the UI thread with a hard byte cap. Paths in those
//! lines are replaced before anything is kept.
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const RECORD: &str = "windows-update-restart";
const HEADER: &str = "okilum-update-restart 4";
/// Restart now passes this option with the attempt id first in Velopack's
/// restart arguments. The Reader command line parser extracts it, and only a
/// launch carrying the record's id claims that record.
pub const ATTEMPT_ARGUMENT: &str = "--update-restart-attempt";
/// A record older than this describes another launch, not the relaunch.
const LIFETIME: Duration = Duration::from_secs(15 * 60);
/// While Update.exe may still be retrying and about to relaunch Okilum with
/// `--update-restart-attempt`, an ordinary launch of the old version leaves the
/// record for that relaunch. Past this grace window, Update.exe did not
/// relaunch Okilum (e.g. elevation denied or installer exit) and an ordinary
/// launch reconciles the pending attempt (#3320).
const RELAUNCH_GRACE: Duration = Duration::from_secs(60);
/// Velopack log lines kept in the diagnostic.
const EXCERPT_LINES: usize = 12;
const LINE_CHARS: usize = 400;
/// Hard cap on the bytes read from Velopack's log after the armed length.
const READ_CAP: u64 = 256 * 1024;
/// Velopack starts the old app before it logs its final error: wait for that
/// line at most `FLUSH_TRIES` × `FLUSH_WAIT`.
const FLUSH_TRIES: usize = 8;
const FLUSH_WAIT: Duration = Duration::from_millis(250);
const BANNER: &str = "Starting Velopack Updater";
const FINAL: [&str; 2] = ["An error has occurred", "applied successfully"];
const PATH: &str = "<path>";

/// What the restart armed earlier did, as seen by the next start.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The running version is the one the restart was to install.
    Installed { to: String },
    /// The previous version started again: the update was not installed.
    NotInstalled {
        from: String,
        to: String,
        /// Path-free warning and error lines of the Update.exe session that
        /// applied this attempt, oldest first; None when that session was not
        /// found in Velopack's log.
        log: Option<Vec<String>>,
        /// Velopack reported the app folder in use.
        in_use: bool,
        /// Velopack reported a permission or elevation error.
        access_denied: bool,
    },
    /// Neither version: this copy was changed in another way since.
    Unrelated { from: String, to: String },
    /// The record outlived `LIFETIME`; this start is not the relaunch.
    Expired { from: String, to: String },
}

impl Outcome {
    /// The diagnostic `update_restart` outcome name.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Installed { .. } => "installed",
            Self::NotInstalled { .. } => "not_installed",
            Self::Unrelated { .. } => "unrelated",
            Self::Expired { .. } => "expired",
        }
    }

    /// One diagnostic line plus the Velopack log excerpt, if any.
    pub fn diagnostic(&self) -> String {
        match self {
            Self::Installed { to } => format!("Restarted into {to}"),
            Self::Unrelated { from, to } => {
                format!("Restart from {from} to {to}; a different version is running")
            }
            Self::Expired { from, to } => {
                format!("Restart record from {from} to {to} expired before this start")
            }
            Self::NotInstalled { from, to, log, .. } => {
                let mut text = format!("Velopack did not install {to}; {from} started again");
                match log {
                    None => text.push_str(" (Velopack's log for this attempt was not found)"),
                    Some(lines) if lines.is_empty() => {
                        text.push_str(" (no warnings or errors in Velopack's log)")
                    }
                    Some(lines) => {
                        for line in lines {
                            text.push_str("\nVelopack: ");
                            text.push_str(line);
                        }
                    }
                }
                text
            }
        }
    }

    /// The text shown to the person, only when the update was not installed.
    pub fn message(&self) -> Option<String> {
        let Self::NotInstalled {
            from,
            to,
            in_use,
            access_denied,
            ..
        } = self
        else {
            return None;
        };
        let reason = if *in_use {
            "Windows kept the Okilum app folder in use. Close any terminal, editor or other \
             program that Okilum opened, then choose Restart now again, or download and \
             reinstall Okilum."
        } else if *access_denied {
            "Windows denied permission to update the Okilum app folder. Download and reinstall \
             Okilum, or run the installer with administrator permission."
        } else {
            "Download and reinstall Okilum, or try checking for updates again. If it keeps \
             failing, restart Windows, and send Feedback from Okilum: the diagnostic log has \
             the updater's details."
        };
        Some(format!(
            "Okilum {to} was not installed, so Okilum {from} started again. {reason}"
        ))
    }
}

/// Velopack's own log for this app (`%LOCALAPPDATA%\velopack`), as Update.exe
/// names it.
pub fn velopack_log(local_app_data: &Path, app_id: &str) -> PathBuf {
    local_app_data
        .join("velopack")
        .join(format!("velopack_{app_id}.log"))
}

fn local_velopack_log(app_id: &str) -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .map(|root| velopack_log(Path::new(&root), app_id))
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// A unique sibling name for this process, so concurrent writers and
/// claimers never share a file.
fn sibling(state: &Path, kind: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let serial = NEXT.fetch_add(1, Ordering::Relaxed);
    state.join(format!("{RECORD}.{kind}-{}-{serial}", std::process::id()))
}

/// A record written but not yet published. Only `finish` with a started
/// updater publishes it; otherwise it is removed.
#[must_use]
pub struct Pending {
    file: tempfile::TempPath,
    record: PathBuf,
    attempt: String,
}

/// Stable, path-free identity for an installation root so untagged launches
/// (e.g. a portable ZIP or another install folder) never claim this copy's
/// pending restart record (#3320).
pub fn install_id(root: &Path) -> String {
    use sha2::{Digest, Sha256};
    let normalized = root
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .replace('/', "\\")
        .to_ascii_lowercase();
    let digest = Sha256::digest(normalized.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Startup identity passed to `report_in_background_then`.
pub struct Launch {
    pub attempt: Option<String>,
    pub running: String,
    pub app_id: String,
    pub install_root: Option<PathBuf>,
}

/// Returns whether a matching Velopack `Update.exe` process may still be
/// running (for example waiting up to 10 minutes on an elevated apply).
/// Fails closed if `Update.exe` is running and its executable path cannot be
/// queried (common for elevated processes).
#[cfg(any(windows, test, feature = "test-support"))]
pub(crate) fn update_helper_running(install_root: Option<&Path>, app_id: &str) -> bool {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let fallback_root = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(|local| PathBuf::from(local).join(app_id));
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        ProcessRefreshKind::new().with_exe(UpdateKind::OnlyIfNotSet),
    );
    system.processes().values().any(|process| {
        if !process.name().eq_ignore_ascii_case("Update.exe") {
            return false;
        }
        let Some(exe) = process.exe() else {
            return true;
        };
        let Some(parent) = exe.parent() else {
            return true;
        };
        let matches = |root: &Path| {
            okilum_core::vault::plain_path(parent)
                .to_string_lossy()
                .eq_ignore_ascii_case(
                    okilum_core::vault::plain_path(root)
                        .to_string_lossy()
                        .trim_end_matches(['\\', '/']),
                )
        };
        install_root.is_none_or(&matches) || fallback_root.as_deref().is_some_and(matches)
    })
}

#[cfg(not(any(windows, test, feature = "test-support")))]
fn update_helper_running(_install_root: Option<&Path>, _app_id: &str) -> bool {
    false
}

/// Writes the record for `from` → `to` under a temporary name, with a new
/// attempt id for the restart arguments.
pub fn prepare(
    state: &Path,
    from: &str,
    to: &str,
    app_id: &str,
    install: &str,
) -> std::io::Result<Pending> {
    let log = local_velopack_log(app_id);
    let attempt = uuid::Uuid::new_v4().simple().to_string();
    let pid = std::process::id();
    prepare_at(
        state,
        from,
        to,
        pid,
        &attempt,
        install,
        now(),
        log.as_deref(),
    )
}

#[allow(clippy::too_many_arguments)]
fn prepare_at(
    state: &Path,
    from: &str,
    to: &str,
    pid: u32,
    attempt: &str,
    install: &str,
    armed_at: u64,
    log: Option<&Path>,
) -> std::io::Result<Pending> {
    std::fs::create_dir_all(state)?;
    // File ages are real times, whatever `armed_at` says.
    sweep(state, now());
    let length = log
        .and_then(|log| std::fs::metadata(log).ok())
        .map_or(0, |metadata| metadata.len());
    // The link snapshot can still fail before the launch closure runs.
    // Own the temporary file until finish publishes the attempt.
    let file = tempfile::Builder::new()
        .prefix("windows-update-restart.tmp-")
        .tempfile_in(state)?
        .into_temp_path();
    std::fs::write(
        &file,
        format!(
            "{HEADER}\nfrom={from}\nto={to}\npid={pid}\nattempt={attempt}\n\
             install={install}\narmed_at={armed_at}\nlog_len={length}\n"
        ),
    )?;
    let invalid = || std::io::Error::new(std::io::ErrorKind::InvalidInput, "attempt id");
    Ok(Pending {
        file,
        record: record_path(state, attempt).ok_or_else(invalid)?,
        attempt: attempt.to_owned(),
    })
}

/// The published record of one attempt. Ids are short ASCII alphanumerics,
/// so an argument can never name another file.
fn record_path(state: &Path, attempt: &str) -> Option<PathBuf> {
    let valid = (1..=64).contains(&attempt.len())
        && attempt.bytes().all(|byte| byte.is_ascii_alphanumeric());
    valid.then(|| state.join(format!("{RECORD}-{attempt}")))
}

impl Pending {
    /// The restart arguments that let the relaunch claim this record.
    pub fn arguments(&self) -> [std::ffi::OsString; 2] {
        [ATTEMPT_ARGUMENT.into(), self.attempt.clone().into()]
    }

    /// Publishes the record when the updater started; removes it otherwise.
    /// Once Update.exe runs it applies after this process exits, so a failed
    /// publication only loses the report and never stops the restart.
    pub fn finish<E>(self, launched: Result<(), E>) -> Result<(), E> {
        if launched.is_ok() {
            let _ = self.file.persist(&self.record);
        }
        launched
    }
}

/// Removes leftovers older than `LIFETIME`: temporary and claimed files of a
/// process that ended between writing and publishing or reading, and records
/// nobody claimed.
fn sweep(state: &Path, now: u64) {
    let Ok(entries) = std::fs::read_dir(state) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .is_some_and(|modified| now.saturating_sub(modified.as_secs()) > LIFETIME.as_secs());
        if old && entry.file_name().to_string_lossy().starts_with(RECORD) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Reports on a background thread what this process's restart attempt
/// installed. `log` gets the outcome name and diagnostic. `on_outcome`
/// receives the user-facing failure message (if any) so the shell can check
/// its epoch, surface the status, and call `show` only when still current (#3320).
pub fn report_in_background_then(
    state: PathBuf,
    launch: Launch,
    log: fn(&str, &str),
    on_outcome: impl FnOnce(Option<String>) + Send + 'static,
) -> bool {
    let spawned = std::thread::Builder::new()
        .name("update-restart-report".into())
        .spawn(move || {
            let Launch {
                attempt,
                running,
                app_id,
                install_root,
            } = launch;
            let velopack = local_velopack_log(&app_id);
            let install = install_root.as_deref().map(install_id);
            let helper_running = || update_helper_running(install_root.as_deref(), &app_id);
            let wait = &mut || std::thread::sleep(FLUSH_WAIT);
            let launch = (attempt.as_deref(), running.as_str(), install.as_deref());
            let message = report_with(
                &state,
                launch,
                &now,
                &helper_running,
                velopack.as_deref(),
                wait,
                log,
                |_| {},
            );
            on_outcome(message);
        });
    if spawned.is_err() {
        log("error", "could not spawn update-restart-report thread");
        return false;
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn report_with(
    state: &Path,
    launch: (Option<&str>, &str, Option<&str>),
    clock: &dyn Fn() -> u64,
    helper_running: &dyn Fn() -> bool,
    velopack: Option<&Path>,
    wait: &mut dyn FnMut(),
    log: impl FnOnce(&str, &str),
    show: impl FnOnce(String),
) -> Option<String> {
    let outcome = take_at(state, launch, clock, helper_running, velopack, wait)?;
    log(outcome.name(), &outcome.diagnostic());
    let message = outcome.message();
    if let Some(text) = message.clone() {
        show(text);
    }
    message
}

/// The fields `prepare` wrote.
struct Record {
    from: String,
    to: String,
    pid: u32,
    attempt: String,
    install: String,
    armed_at: u64,
    length: u64,
}

fn parse(text: &str) -> Option<Record> {
    let mut lines = text.lines();
    if lines.next() != Some(HEADER) {
        return None;
    }
    let mut field = |name: &str| {
        lines
            .next()
            .and_then(|line| line.strip_prefix(name))
            .and_then(|line| line.strip_prefix('='))
            .map(str::to_owned)
    };
    Some(Record {
        from: field("from")?,
        to: field("to")?,
        pid: field("pid")?.parse().ok()?,
        attempt: field("attempt")?,
        install: field("install")?,
        armed_at: field("armed_at")?.parse().ok()?,
        length: field("log_len")?.parse().ok()?,
    })
}

/// Takes the record at `path` by renaming it to a name only this call uses,
/// then reads and deletes it; None when another reader took it first.
fn claim(state: &Path, path: &Path) -> Option<Record> {
    let claimed = sibling(state, "claimed");
    std::fs::rename(path, &claimed).ok()?;
    let text = std::fs::read_to_string(&claimed);
    let _ = std::fs::remove_file(claimed);
    parse(&text.ok()?)
}

/// A clock moved back by more than a minute is not trusted either.
fn expired(record: &Record, now: u64) -> bool {
    now.saturating_sub(record.armed_at) > LIFETIME.as_secs() || record.armed_at > now + 60
}

/// A startup probe must leave the report available for the tagged relaunch.
#[cfg(any(windows, test, feature = "test-support"))]
pub(crate) fn fresh_attempt(state: &Path, root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(state) else {
        return false;
    };
    let prefix = format!("{RECORD}-");
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let Some(attempt) = name.to_str().and_then(|s| s.strip_prefix(&prefix)) else {
            return false;
        };
        if record_path(state, attempt).is_none() {
            return false;
        }
        std::fs::read_to_string(entry.path())
            .ok()
            .and_then(|text| parse(&text))
            .is_some_and(|record| {
                record.attempt == attempt
                    && !expired(&record, now())
                    && record.install == install_id(root)
            })
    })
}

/// Scans published records when this launch did not match a specific attempt id.
/// Corrupt records are removed safely. Records past `LIFETIME` are removed and
/// reported as `Expired`. On an ordinary launch (`allow_unclaimed`) from the
/// same installation (`install == Some(record.install)`), a live record is also
/// reconciled if the running version already moved off `from` (update applied or
/// replaced) or `RELAUNCH_GRACE` elapsed and the matching `Update.exe` helper is
/// no longer running (#3320). A portable copy (`install == None`) or another
/// installation never claims or deletes this installation's live record.
#[allow(clippy::too_many_arguments)]
fn scan_unclaimed(
    state: &Path,
    running: &str,
    install: Option<&str>,
    allow_unclaimed: bool,
    clock: &dyn Fn() -> u64,
    helper_running: &dyn Fn() -> bool,
    velopack: Option<&Path>,
    wait: &mut dyn FnMut(),
) -> Option<Outcome> {
    let (mut first_expired, mut reconciled, prefix) = (None, None, format!("{RECORD}-"));
    for entry in std::fs::read_dir(state).ok()?.flatten() {
        if !entry.file_name().to_string_lossy().starts_with(&prefix) {
            continue;
        }
        let path = entry.path();
        let Some(record) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| parse(&text))
        else {
            // Published records are published atomically via rename, so an
            // unparseable file is corrupt; remove it safely without reporting.
            let _ = claim(state, &path);
            continue;
        };
        let current = clock();
        if current.saturating_sub(record.armed_at) > LIFETIME.as_secs() {
            if let Some(record) = claim(state, &path) {
                let (from, to) = (record.from, record.to);
                first_expired.get_or_insert(Outcome::Expired { from, to });
            }
            continue;
        }
        if !allow_unclaimed || reconciled.is_some() || record.armed_at > current + 60 {
            continue;
        }
        let same_install = install.is_some_and(|id| !id.is_empty() && id == record.install);
        if !same_install {
            continue;
        }
        let version_changed = running != record.from;
        let past_grace = current.saturating_sub(record.armed_at) > RELAUNCH_GRACE.as_secs();
        if version_changed || (past_grace && !helper_running()) {
            if let Some(claimed) = claim(state, &path) {
                reconciled = Some(reconcile(claimed, running, velopack, wait));
            }
        }
    }
    reconciled.or(first_expired)
}

fn has_os_error_code_5(lower: &str) -> bool {
    let needle = "os { code: 5";
    let mut rest = lower;
    while let Some(pos) = rest.find(needle) {
        let after = &rest[pos + needle.len()..];
        if !after.starts_with(|c: char| c.is_ascii_digit()) {
            return true;
        }
        rest = after;
    }
    false
}

/// Classifies path-redacted (sanitized) Velopack error lines so directory names
/// cannot trigger false-positive permission diagnostics.
fn is_access_denied(sanitized_line: &str) -> bool {
    let lower = sanitized_line.to_ascii_lowercase();
    lower.contains("access is denied")
        || lower.contains("permissiondenied")
        || lower.contains("permission denied")
        || has_os_error_code_5(&lower)
        || lower.contains("requires elevation")
}

fn reconcile(
    record: Record,
    running: &str,
    velopack: Option<&Path>,
    wait: &mut dyn FnMut(),
) -> Outcome {
    let Record {
        from,
        to,
        pid,
        length,
        ..
    } = record;
    if running == to {
        return Outcome::Installed { to };
    }
    if running != from {
        return Outcome::Unrelated { from, to };
    }
    // Velopack may still be writing this session's final line. Without a
    // matching session after the waits, correlation failed and no lines are
    // attached.
    let read = || {
        velopack
            .and_then(|log| read_since(log, length))
            .and_then(|text| apply_session(&text, pid))
    };
    let mut session = read();
    for _ in 1..FLUSH_TRIES {
        if session.as_ref().is_some_and(|session| session.complete) {
            break;
        }
        wait();
        session = read();
    }
    let sanitized: Option<Vec<String>> = session.map(|session| {
        session
            .lines
            .iter()
            .map(|line| sanitize(line.trim()))
            .collect()
    });
    let in_use = sanitized.as_ref().is_some_and(|lines| {
        lines.iter().any(|line| {
            line.contains("Unable to start the update") || line.contains("used by another process")
        })
    });
    let access_denied = sanitized
        .as_ref()
        .is_some_and(|lines| lines.iter().any(|line| is_access_denied(line)));
    let log = sanitized.map(|lines| {
        let kept: Vec<String> = lines
            .into_iter()
            .map(|line| line.chars().take(LINE_CHARS).collect())
            .collect();
        let skip = kept.len().saturating_sub(EXCERPT_LINES);
        kept.into_iter().skip(skip).collect()
    });
    Outcome::NotInstalled {
        from,
        to,
        log,
        in_use,
        access_denied,
    }
}

/// Consumes this launch's record: the one named by its attempt id
/// (`launch.0`), which only Velopack's relaunch carries. An ordinary launch
/// of the same installation (`launch.2`) leaves a live record of the old
/// version until `RELAUNCH_GRACE` elapses and `Update.exe` has exited; once
/// the running version changes or the helper exits past grace, it reconciles
/// the unclaimed record (#3320). `launch.1` is the running version.
fn take_at(
    state: &Path,
    launch: (Option<&str>, &str, Option<&str>),
    clock: &dyn Fn() -> u64,
    helper_running: &dyn Fn() -> bool,
    velopack: Option<&Path>,
    wait: &mut dyn FnMut(),
) -> Option<Outcome> {
    let (attempt, running, install) = launch;
    let own = attempt
        .and_then(|attempt| record_path(state, attempt))
        .and_then(|path| claim(state, &path))
        .filter(|record| Some(record.attempt.as_str()) == attempt);
    let Some(record) = own else {
        return scan_unclaimed(
            state,
            running,
            install,
            attempt.is_none(),
            clock,
            helper_running,
            velopack,
            wait,
        );
    };
    if expired(&record, clock()) {
        let (from, to) = (record.from, record.to);
        return Some(Outcome::Expired { from, to });
    }
    Some(reconcile(record, running, velopack, wait))
}

/// At most `READ_CAP` bytes Velopack wrote after `length`. None when the
/// file is shorter than at arming (rotated or replaced), unreadable, or not
/// UTF-8 text (Update.exe 1.2.161 writes UTF-8; UTF-16 is not parsed).
fn read_since(log: &Path, length: u64) -> Option<String> {
    let mut file = std::fs::File::open(log).ok()?;
    if file.metadata().ok()?.len() < length {
        return None;
    }
    file.seek(SeekFrom::Start(length)).ok()?;
    let mut bytes = Vec::new();
    file.take(READ_CAP).read_to_end(&mut bytes).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The Update.exe session that applied for the arming process.
#[derive(Debug)]
struct Session {
    /// Raw warning and error lines, oldest first.
    lines: Vec<String>,
    /// Its final line (error or success) has been written.
    complete: bool,
}

/// Every line of an Update.exe process starts with `[update:<its pid>]`. The
/// session that applied this attempt logged `Command: Apply` and waited for
/// `WaitPid(<arming pid>)`. Lines of other updater processes are ignored.
fn apply_session(text: &str, pid: u32) -> Option<Session> {
    let lines: Vec<&str> = text.lines().collect();
    let waited = format!("WaitPid({pid})");
    for (index, banner) in lines.iter().enumerate() {
        if !banner.contains(BANNER) {
            continue;
        }
        let Some(prefix) = banner.split_inclusive(']').next() else {
            continue;
        };
        let own: Vec<&str> = lines[index + 1..]
            .iter()
            .filter(|line| line.starts_with(prefix))
            .take_while(|line| !line.contains(BANNER))
            .copied()
            .collect();
        let applied = own.iter().any(|line| line.contains("Command: Apply"))
            && own.iter().any(|line| line.contains(&waited));
        if !applied {
            continue;
        }
        return Some(Session {
            lines: own
                .iter()
                .filter(|line| line.contains("ERROR]") || line.contains("WARN]"))
                .map(|line| (*line).to_owned())
                .collect(),
            complete: own
                .iter()
                .any(|line| FINAL.iter().any(|marker| line.contains(marker))),
        });
    }
    None
}

/// The whole line is made path-free before it is shortened, so a cut can never
/// leave part of a path.
#[cfg(test)]
fn excerpt_line(line: &str) -> String {
    sanitize(line.trim()).chars().take(LINE_CHARS).collect()
}

/// Replaces every path with `<path>`, failing closed. A path starts at a
/// drive (`C:\`, `C:/`, `C:\\` as Rust Debug prints it) or a UNC/verbatim
/// prefix (`\\`). Inside a Debug string (opened by `"`) it ends at the
/// closing `"`, skipping `\` escapes; any other path hides the rest of the
/// line, because `'`, `` ` `` and spaces are valid in Windows names. Profile
/// folders, account names and network shares therefore never remain.
fn sanitize(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut index = 0;
    while index < chars.len() {
        if !path_starts(&chars, index) {
            out.push(chars[index]);
            index += 1;
            continue;
        }
        out.push_str(PATH);
        if index.checked_sub(1).map(|before| chars[before]) != Some('"') {
            break;
        }
        while index < chars.len() && chars[index] != '"' {
            index += if chars[index] == '\\' { 2 } else { 1 };
        }
    }
    out
}

fn path_starts(chars: &[char], index: usize) -> bool {
    let previous = index.checked_sub(1).map(|before| chars[before]);
    let at = |offset: usize| chars.get(index + offset).copied();
    let drive = !previous.is_some_and(char::is_alphanumeric)
        && at(0).is_some_and(|c| c.is_ascii_alphabetic())
        && at(1) == Some(':')
        && matches!(at(2), Some('\\' | '/'));
    let unc = at(0) == Some('\\') && at(1) == Some('\\') && previous != Some('\\');
    drive || unc
}

/// Elsewhere (unit tests) nothing is shown.
#[cfg(not(windows))]
pub fn show(_text: String) {}

/// Shows `text` in a standard Windows message box on its own thread, so the
/// app keeps running while it is open.
#[cfg(windows)]
pub fn show(text: String) {
    let _ = std::thread::Builder::new()
        .name("update-message".into())
        .spawn(move || {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                MessageBoxW, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND,
            };
            let text: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
            let title: Vec<u16> = "Okilum Updates".encode_utf16().chain(Some(0)).collect();
            // SAFETY: both NUL-terminated buffers outlive the synchronous call.
            unsafe {
                MessageBoxW(
                    std::ptr::null_mut(),
                    text.as_ptr(),
                    title.as_ptr(),
                    MB_OK | MB_ICONWARNING | MB_SETFOREGROUND,
                );
            }
        });
}

#[cfg(test)]
mod tests;
