//! Windows Restart now: notice when Velopack did not install the update (#3756).
//!
//! `Update.exe apply` shows no error dialog. When it cannot install the package
//! (for example because another process still has `<install>\current` open, so
//! the folder cannot be renamed), it starts the previous version again and
//! writes the reason only to its own log. Okilum writes a one-use record just
//! before it arms the updater. The next start compares the record with the
//! running version, and if the update was not installed it reports the failure
//! with the tail of Velopack's log.
use std::path::{Path, PathBuf};

const RECORD: &str = "windows-update-restart";
const HEADER: &str = "okilum-update-restart 1";
/// Velopack log lines kept in the diagnostic.
const EXCERPT_LINES: usize = 12;
const LINE_CHARS: usize = 400;
/// Bytes read from Velopack's log when the armed length no longer applies
/// (the log was rotated or replaced).
const TAIL_BYTES: u64 = 64 * 1024;

/// What the restart armed earlier did, as seen by the next start.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The running version is the one the restart was to install.
    Installed { to: String },
    /// The previous version started again: the update was not installed.
    NotInstalled {
        from: String,
        to: String,
        /// Warning and error lines of Velopack's last session, oldest first.
        log: Vec<String>,
    },
    /// Neither version: this copy was changed in another way since.
    Unrelated { from: String, to: String },
}

impl Outcome {
    /// The diagnostic `update_restart` outcome name.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Installed { .. } => "installed",
            Self::NotInstalled { .. } => "not_installed",
            Self::Unrelated { .. } => "unrelated",
        }
    }

    /// One diagnostic line plus the Velopack log excerpt, if any.
    pub fn diagnostic(&self) -> String {
        match self {
            Self::Installed { to } => format!("Restarted into {to}"),
            Self::Unrelated { from, to } => {
                format!("Restart from {from} to {to}; a different version is running")
            }
            Self::NotInstalled { from, to, log } => {
                let mut text = format!("Velopack did not install {to}; {from} started again");
                if log.is_empty() {
                    text.push_str(" (no Velopack log lines found)");
                }
                for line in log {
                    text.push_str("\nVelopack: ");
                    text.push_str(line);
                }
                text
            }
        }
    }

    /// The text shown to the person, only when the update was not installed.
    pub fn message(&self) -> Option<String> {
        let Self::NotInstalled { from, to, log } = self else {
            return None;
        };
        let in_use = log.iter().any(|line| {
            line.contains("Unable to start the update") || line.contains("used by another process")
        });
        let reason = if in_use {
            "Windows kept the Okilum app folder in use. Close any terminal, editor or other \
             program that Okilum opened, then choose Restart now again."
        } else {
            "Choose Restart now again. If it keeps failing, restart Windows, and send \
             Feedback from Okilum: the diagnostic log has the updater's details."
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

fn local_app_data() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Records that Restart now is about to hand `from` → `to` to Velopack.
pub fn arm(state: &Path, from: &str, to: &str, app_id: &str) -> std::io::Result<()> {
    let log = local_app_data().map(|root| velopack_log(&root, app_id));
    arm_at(state, from, to, log.as_deref())
}

fn arm_at(state: &Path, from: &str, to: &str, log: Option<&Path>) -> std::io::Result<()> {
    let length = log
        .and_then(|log| std::fs::metadata(log).ok())
        .map_or(String::new(), |metadata| metadata.len().to_string());
    std::fs::create_dir_all(state)?;
    std::fs::write(
        state.join(RECORD),
        format!("{HEADER}\nfrom={from}\nto={to}\nlog_len={length}\n"),
    )
}

/// The updater did not start: nothing will be installed.
pub fn disarm(state: &Path) {
    let _ = std::fs::remove_file(state.join(RECORD));
}

/// Consumes the record `arm` wrote; None when there is none.
pub fn take(state: &Path, running: &str, app_id: &str) -> Option<Outcome> {
    let root = local_app_data();
    let log = root.as_deref().map(|root| velopack_log(root, app_id));
    take_at(state, running, log.as_deref(), root.as_deref())
}

fn take_at(
    state: &Path,
    running: &str,
    log: Option<&Path>,
    local_app_data: Option<&Path>,
) -> Option<Outcome> {
    let path = state.join(RECORD);
    let text = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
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
    let (from, to, length) = (field("from")?, field("to")?, field("log_len")?);
    Some(if running == to {
        Outcome::Installed { to }
    } else if running == from {
        let text = log
            .map(|log| read_since(log, length.parse().ok()))
            .unwrap_or_default();
        let log = excerpt(&text)
            .into_iter()
            .map(|line| redact(&line, local_app_data))
            .collect();
        Outcome::NotInstalled { from, to, log }
    } else {
        Outcome::Unrelated { from, to }
    })
}

/// Consumes the record: `log` gets the outcome name and diagnostic, `show` the
/// message when the update was not installed.
pub fn report(
    state: &Path,
    running: &str,
    app_id: &str,
    log: impl FnOnce(&str, &str),
    show: impl FnOnce(String),
) {
    if let Some(outcome) = take(state, running, app_id) {
        log(outcome.name(), &outcome.diagnostic());
        if let Some(message) = outcome.message() {
            show(message);
        }
    }
}

/// What Velopack wrote after `length` bytes, or its last `TAIL_BYTES` when the
/// file is now shorter (rotated) or the length was unknown.
fn read_since(log: &Path, length: Option<u64>) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(log) else {
        return String::new();
    };
    let size = file.metadata().map_or(0, |metadata| metadata.len());
    let start = match length {
        Some(length) if length <= size && size - length <= TAIL_BYTES * 16 => length,
        _ => size.saturating_sub(TAIL_BYTES),
    };
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::Start(start)).is_err() || file.read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Warning and error lines of the last Update.exe session in `text`.
fn excerpt(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let session = lines
        .iter()
        .rposition(|line| line.contains("Starting Velopack Updater"))
        .unwrap_or(0);
    let kept: Vec<String> = lines[session..]
        .iter()
        .filter(|line| line.contains("ERROR]") || line.contains("WARN]"))
        .map(|line| line.trim().chars().take(LINE_CHARS).collect())
        .collect();
    let skip = kept.len().saturating_sub(EXCERPT_LINES);
    kept.into_iter().skip(skip).collect()
}

/// The per-user application data folder becomes `%LOCALAPPDATA%`, so the
/// excerpt carries no account name. ASCII lowercasing keeps byte offsets.
fn redact(line: &str, local_app_data: Option<&Path>) -> String {
    let Some(root) = local_app_data
        .and_then(Path::to_str)
        .filter(|root| !root.is_empty())
    else {
        return line.to_owned();
    };
    let lower = line.to_ascii_lowercase();
    let mut result = String::with_capacity(line.len());
    let mut rest = 0;
    for (index, _) in lower.match_indices(&root.to_ascii_lowercase()) {
        result.push_str(&line[rest..index]);
        result.push_str("%LOCALAPPDATA%");
        rest = index + root.len();
    }
    result.push_str(&line[rest..]);
    result
}

/// Shows `text` in a standard Windows message box on its own thread, so the
/// app keeps starting while it is open.
#[cfg(windows)]
pub fn show(text: String) {
    let _ = std::thread::Builder::new()
        .name("update-not-installed".into())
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
mod tests {
    use super::*;

    /// Lines in the format Velopack 1.2.161's Update.exe writes.
    const FAILED_APPLY: &str = "\
[update:4100] [09:00:01] [ INFO] Starting Velopack Updater (1.2.161)
[update:4100] [09:00:01] [ INFO] Applying package 0.1.2 to current: 0.1.1
[update:4100] [09:00:03] [ INFO] Backing up current dir to \"C:\\Users\\Someone\\AppData\\Local\\Example.App\\packages\\VelopackTemp\\x\"
[update:4100] [09:00:03] [ WARN] Retrying operation in 1000ms... (error was: Os { code: 32, kind: Uncategorized, message: \"The process cannot access the file because it is being used by another process.\" })
[update:4100] [09:00:13] [ERROR] An error has occurred: Error applying package: Unable to start the update, because one or more running processes prevented it. Try again later, or if the issue persists, restart your computer.
";

    fn armed(state: &Path, log: Option<&Path>) {
        arm_at(state, "0.1.1", "0.1.2", log).unwrap();
    }

    #[test]
    fn previous_version_running_after_restart_reports_velopacks_reason() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let log = dir.path().join("velopack_Example.App.log");
        // An older session before Restart now must not be reported.
        std::fs::write(
            &log,
            "[update:1] [08:00:00] [ERROR] An error has occurred: an older failure\n",
        )
        .unwrap();
        armed(&state, Some(&log));
        let mut text = std::fs::read_to_string(&log).unwrap();
        text.push_str(FAILED_APPLY);
        std::fs::write(&log, text).unwrap();

        let root = Path::new("C:\\Users\\Someone\\AppData\\Local");
        let outcome = take_at(&state, "0.1.1", Some(&log), Some(root)).unwrap();
        let Outcome::NotInstalled {
            from,
            to,
            log: lines,
        } = &outcome
        else {
            panic!("expected NotInstalled, got {outcome:?}");
        };
        assert_eq!((from.as_str(), to.as_str()), ("0.1.1", "0.1.2"));
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[1].contains("Unable to start the update"));
        assert!(!outcome.diagnostic().contains("older failure"));
        assert!(!outcome.diagnostic().contains("Someone"));
        let message = outcome.message().unwrap();
        assert!(message.contains("0.1.2 was not installed"), "{message}");
        assert!(message.contains("in use"), "{message}");
        assert_eq!(outcome.name(), "not_installed");
        // One use: the next start reports nothing.
        assert_eq!(take_at(&state, "0.1.1", Some(&log), Some(root)), None);
    }

    #[test]
    fn installed_version_is_success_and_shows_nothing() {
        let dir = tempfile::tempdir().unwrap();
        armed(dir.path(), None);
        let outcome = take_at(dir.path(), "0.1.2", None, None).unwrap();
        assert_eq!(outcome, Outcome::Installed { to: "0.1.2".into() });
        assert_eq!(outcome.message(), None);
    }

    #[test]
    fn no_record_disarmed_or_foreign_record_reports_nothing() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(take_at(dir.path(), "0.1.1", None, None), None);
        armed(dir.path(), None);
        disarm(dir.path());
        assert_eq!(take_at(dir.path(), "0.1.1", None, None), None);
        std::fs::write(dir.path().join(RECORD), "something else\n").unwrap();
        assert_eq!(take_at(dir.path(), "0.1.1", None, None), None);
        armed(dir.path(), None);
        assert_eq!(
            take_at(dir.path(), "0.1.9", None, None),
            Some(Outcome::Unrelated {
                from: "0.1.1".into(),
                to: "0.1.2".into()
            })
        );
    }

    #[test]
    fn missing_or_rotated_log_still_reports_the_failure() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("velopack_Example.App.log");
        std::fs::write(&log, "x".repeat(4096)).unwrap();
        armed(dir.path(), Some(&log));
        // Rotated: the file is now shorter than when Restart now was chosen.
        std::fs::write(&log, FAILED_APPLY).unwrap();
        let outcome = take_at(dir.path(), "0.1.1", Some(&log), None).unwrap();
        assert!(outcome.diagnostic().contains("Unable to start the update"));

        armed(dir.path(), None);
        let outcome = take_at(dir.path(), "0.1.1", Some(&dir.path().join("none")), None).unwrap();
        assert!(outcome.diagnostic().contains("no Velopack log lines"));
        let message = outcome.message().unwrap();
        assert!(message.contains("restart Windows"), "{message}");
    }

    #[test]
    fn excerpt_keeps_only_the_last_session_and_bounds_its_size() {
        let mut text = String::from("[update:1] [ERROR] first session\n");
        text.push_str("[update:2] [ INFO] Starting Velopack Updater (1.2.161)\n");
        for index in 0..40 {
            text.push_str(&format!(
                "[update:2] [ WARN] retry {index} {}\n",
                "y".repeat(900)
            ));
        }
        let lines = excerpt(&text);
        assert_eq!(lines.len(), EXCERPT_LINES);
        assert!(lines.iter().all(|line| line.chars().count() <= LINE_CHARS));
        assert!(lines.last().unwrap().contains("retry 39"));
        assert!(!lines.iter().any(|line| line.contains("first session")));
    }

    #[test]
    fn redaction_ignores_case_and_keeps_other_text() {
        let root = Path::new("C:\\Users\\Someone\\AppData\\Local");
        assert_eq!(
            redact(
                "at c:\\users\\someone\\appdata\\local\\App\\current",
                Some(root)
            ),
            "at %LOCALAPPDATA%\\App\\current"
        );
        assert_eq!(redact("no path", Some(root)), "no path");
        assert_eq!(redact("C:\\x", None), "C:\\x");
    }

    #[test]
    fn report_logs_every_outcome_and_shows_only_a_failed_install() {
        let dir = tempfile::tempdir().unwrap();
        let mut logged = Vec::new();
        let mut shown = Vec::new();
        for running in ["0.1.2", "0.1.1"] {
            armed(dir.path(), None);
            report(
                dir.path(),
                running,
                "Example.App",
                |name, text| logged.push((name.to_owned(), text.to_owned())),
                |message| shown.push(message),
            );
        }
        report(
            dir.path(),
            "0.1.1",
            "Example.App",
            |_, _| panic!(),
            |_| panic!(),
        );
        assert_eq!(logged[0].0, "installed");
        assert_eq!(logged[1].0, "not_installed");
        assert_eq!(shown.len(), 1);
        assert!(
            shown[0].contains("Okilum 0.1.1 started again"),
            "{}",
            shown[0]
        );
    }

    #[test]
    fn velopack_log_matches_update_exe_naming() {
        assert_eq!(
            velopack_log(Path::new("L"), "Example.App"),
            Path::new("L")
                .join("velopack")
                .join("velopack_Example.App.log")
        );
    }
}
