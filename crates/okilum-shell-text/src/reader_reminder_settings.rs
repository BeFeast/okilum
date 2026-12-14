//! Per-vault reminder preferences (#724): which note receives reminders and
//! when date-only reminders notify. Stored with app state, never in the vault;
//! an unreadable or invalid file means the defaults, field by field.
//! Pure preference storage, validation, and time-stepping live here below the
//! app crate (#3241).
use okilum_shell_kit::reader_sidebar;
use std::path::{Path, PathBuf};
use time::Time;

pub const DEFAULT_NOTE: &str = "Reminders.md";
const STEP_MINUTES: i32 = 30;

fn minutes(at: Time) -> i32 {
    i32::from(at.hour()) * 60 + i32::from(at.minute())
}

/// Quiet hours are fixed policy and hold every notification, so a time inside
/// them would only be a promise the app does not keep: the choices are the
/// waking hours, from the end of quiet hours to the last half-hour before them.
fn waking_range() -> (i32, i32) {
    let policy = okilum_core::reminder_schedule::Policy::default();
    (
        minutes(policy.quiet_until),
        minutes(policy.quiet_from) - STEP_MINUTES,
    )
}

fn usable_time(at: Time) -> bool {
    let (earliest, latest) = waking_range();
    (earliest..=latest).contains(&minutes(at))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preferences {
    /// Vault-relative Markdown note.
    pub note: String,
    pub notify_at: Time,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            note: DEFAULT_NOTE.into(),
            notify_at: Time::from_hms(9, 0, 0).unwrap(),
        }
    }
}

/// Stable per-vault key for reminder settings and delivery ledger files.
pub fn vault_key(root: &Path) -> String {
    let keyed = reader_sidebar::State::path(Path::new(""), root);
    keyed
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Atomic write for reminder settings and delivery ledger JSON files.
pub fn atomic_store(path: &Path, json: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let directory = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(directory)?;
    let temporary = directory.join(format!(".ledger-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = std::fs::File::create(&temporary)?;
        file.write_all(json.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

fn path(state: &Path, root: &Path) -> PathBuf {
    state
        .join("reminder-settings")
        .join(format!("{}.json", vault_key(root)))
}

/// A note the writer and the index can address: vault-relative, normal
/// components only, Markdown, not an application file. The spelling must be the
/// canonical `a/b.md` the index uses as its key: `a//b.md` or `a\\b.md` would
/// name the same file yet never match its tasks.
pub fn valid_note(note: &str) -> bool {
    let relative = Path::new(note);
    let parts: Option<Vec<&str>> = relative
        .components()
        .map(|part| match part {
            std::path::Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    parts.is_some_and(|parts| parts.join("/") == note)
        && relative
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        && !okilum_core::vault::service_path(relative)
}

pub fn parse_time(text: &str) -> Option<Time> {
    let (hours, minutes) = text.split_once(':')?;
    Time::from_hms(hours.parse().ok()?, minutes.parse().ok()?, 0).ok()
}

pub fn time_label(at: Time) -> String {
    format!("{:02}:{:02}", at.hour(), at.minute())
}

/// Move by half-hours within the waking hours; the ends stop instead of
/// wrapping, so "later" can never become "earlier".
pub fn step(at: Time, direction: i32) -> Time {
    let (earliest, latest) = waking_range();
    let next = (minutes(at) + direction * STEP_MINUTES).clamp(earliest, latest);
    Time::from_hms((next / 60) as u8, (next % 60) as u8, 0).unwrap()
}

pub fn load(state: &Path, root: &Path) -> Preferences {
    let mut preferences = Preferences::default();
    let Ok(bytes) = std::fs::read(path(state, root)) else {
        return preferences;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return preferences;
    };
    if let Some(note) = value["note"].as_str().filter(|note| valid_note(note)) {
        preferences.note = note.into();
    }
    if let Some(at) = value["notify_at"]
        .as_str()
        .and_then(parse_time)
        .filter(|at| usable_time(*at))
    {
        preferences.notify_at = at;
    }
    preferences
}

pub fn save(state: &Path, root: &Path, preferences: &Preferences) -> std::io::Result<()> {
    let json = serde_json::json!({
        "note": preferences.note,
        "notify_at": time_label(preferences.notify_at),
    });
    atomic_store(&path(state, root), &json.to_string())
}

/// The vault-relative form of a picked file, or `None` when it is outside the
/// vault, reached through a symlink, or not a usable Markdown note.
#[cfg(any(unix, windows))]
pub fn note_in_vault(root: &Path, chosen: &Path) -> Option<String> {
    let root = root.canonicalize().ok()?;
    let chosen = chosen.canonicalize().ok()?;
    let relative = chosen.strip_prefix(&root).ok()?;
    let note = relative
        .components()
        .map(|part| part.as_os_str().to_str())
        .collect::<Option<Vec<_>>>()?
        .join("/");
    (valid_note(&note) && chosen.is_file()).then_some(note)
}

/// Delivery bookkeeping lives with app state, never inside the vault.
pub fn ledger_path(state: &Path, root: &Path) -> PathBuf {
    state
        .join("reminders")
        .join(format!("{}.json", vault_key(root)))
}

pub fn load_ledger(path: &Path) -> okilum_core::reminder_schedule::Ledger {
    match std::fs::read_to_string(path) {
        Ok(json) => {
            okilum_core::reminder_schedule::Ledger::from_json(&json).unwrap_or_else(|error| {
                // Rebuilt silently by the next evaluation: never replay old reminders.
                diagnostic_error!("Reminder ledger ignored: {error:#}");
                okilum_core::reminder_schedule::Ledger::default()
            })
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            okilum_core::reminder_schedule::Ledger::default()
        }
        Err(error) => {
            diagnostic_error!("Reminder ledger unreadable: {error:#}");
            okilum_core::reminder_schedule::Ledger::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn temp() -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("okilum-remind-prefs-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn notes_are_vault_relative_markdown_and_never_application_files() {
        for good in ["Reminders.md", "Inbox/Reminders.md", "Мои задачи.MD"] {
            assert!(valid_note(good), "{good}");
        }
        for bad in [
            "",
            "../Reminders.md",
            "/Reminders.md",
            "a//b.md",
            "Reminders.txt",
            "Reminders",
            "./x.md/..",
        ] {
            assert!(!valid_note(bad), "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn picked_files_must_be_real_markdown_notes_inside_the_vault() {
        let dir = temp();
        let (root, outside) = (dir.join("vault"), dir.join("outside"));
        std::fs::create_dir_all(root.join("Inbox")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("Inbox/Remind.md"), "").unwrap();
        std::fs::write(root.join("data.txt"), "").unwrap();
        std::fs::write(outside.join("Away.md"), "").unwrap();
        std::os::unix::fs::symlink(outside.join("Away.md"), root.join("Link.md")).unwrap();
        assert_eq!(
            note_in_vault(&root, &root.join("Inbox/Remind.md")).as_deref(),
            Some("Inbox/Remind.md")
        );
        for bad in [
            root.join("data.txt"),
            root.join("Inbox"),
            outside.join("Away.md"),
            root.join("Link.md"),
            root.join("missing.md"),
        ] {
            assert_eq!(note_in_vault(&root, &bad), None, "{}", bad.display());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn times_parse_strictly_and_steps_stop_at_the_ends() {
        let t = |h, m| Time::from_hms(h, m, 0).unwrap();
        assert_eq!(parse_time("09:30"), Some(t(9, 30)));
        assert_eq!(parse_time("9:05"), Some(t(9, 5)));
        for bad in ["", "24:00", "09:60", "nine", "09", "09:00:00", "-1:00"] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
        assert_eq!(step(t(9, 0), 1), t(9, 30));
        // Quiet hours (21:00-09:00) are not offered: the ends hold.
        assert_eq!(step(t(9, 0), -1), t(9, 0));
        assert_eq!(step(t(20, 30), 1), t(20, 30));
        assert_eq!(step(t(20, 0), 1), t(20, 30));
        assert!(usable_time(t(9, 0)) && usable_time(t(20, 30)));
        assert!(!usable_time(t(8, 59)) && !usable_time(t(21, 0)) && !usable_time(t(3, 0)));
        assert_eq!(time_label(t(7, 5)), "07:05");
    }

    #[test]
    fn missing_or_damaged_files_give_defaults_field_by_field() {
        let (state, root) = (temp(), PathBuf::from("/vault"));
        assert_eq!(load(&state, &root), Preferences::default());
        let wanted = Preferences {
            note: "Inbox/Remind.md".into(),
            notify_at: Time::from_hms(17, 30, 0).unwrap(),
        };
        save(&state, &root, &wanted).unwrap();
        assert_eq!(load(&state, &root), wanted);
        // One bad field falls back alone; the other stays.
        let file = path(&state, &root);
        std::fs::write(&file, r#"{"note":"../escape.md","notify_at":"16:30"}"#).unwrap();
        let loaded = load(&state, &root);
        assert_eq!(loaded.note, DEFAULT_NOTE);
        assert_eq!(loaded.notify_at, Time::from_hms(16, 30, 0).unwrap());
        // A time inside quiet hours is not a promise the app keeps: default.
        std::fs::write(&file, r#"{"note":"Remind.md","notify_at":"06:30"}"#).unwrap();
        let loaded = load(&state, &root);
        assert_eq!(
            (loaded.note.as_str(), loaded.notify_at),
            ("Remind.md", Preferences::default().notify_at)
        );
        std::fs::write(&file, "not json").unwrap();
        assert_eq!(load(&state, &root), Preferences::default());
        // Settings are per vault.
        assert_eq!(load(&state, Path::new("/other")), Preferences::default());
        std::fs::remove_dir_all(state).unwrap();
    }
}
