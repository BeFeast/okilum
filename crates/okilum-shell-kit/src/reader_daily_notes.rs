//! Pure daily notes preferences, folder validation, and summary helpers (#3182, #3241).
use crate::vault_preference_storage::{atomic_store, vault_key};
use anyhow::Context as _;
use okilum_core::{
    daily_notes::{self, Settings as DailySettings},
    note_templates::Catalog,
    vault_conventions::Folders,
};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// Chosen in Okilum.
    Okilum,
    /// Read from `.obsidian/daily-notes.json`.
    Obsidian,
    /// Taken from the vault layout (`@Schema/layout.yaml` / `.okilum/vault.json`).
    Layout,
    /// Nothing set anywhere yet: the first press asks.
    Default,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prefs {
    pub settings: DailySettings,
    pub origin: Origin,
}

/// What the vault offers as daily templates, read with the preference.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Templates {
    /// Vault-relative Markdown files of the templates folder (or `Templates/`).
    pub candidates: Vec<String>,
    /// The one plainly meant for daily notes, prefilled when asking.
    pub suggested: Option<String>,
}

/// Preferences and template choices for the last vault read by the Reader.
#[derive(Default)]
pub struct State {
    loaded: Option<(PathBuf, Result<Prefs, String>)>,
    pub templates: Templates,
    pub error: Option<String>,
}

const NO_STORAGE: &str = "No preference storage is available.";

impl State {
    pub fn is_loaded_for(&self, root: &Path) -> bool {
        self.loaded.as_ref().is_some_and(|(vault, _)| vault == root)
    }

    pub fn reload(
        &mut self,
        state: Option<&Path>,
        root: &Path,
        folders: &Folders,
        catalog: anyhow::Result<Catalog>,
    ) -> Result<Prefs, String> {
        let loaded = match state {
            Some(state) => {
                load_with_folders(state, root, folders).map_err(|error| format!("{error:#}"))
            }
            None => Err(NO_STORAGE.into()),
        };
        self.templates = catalog
            .map(|catalog| {
                let candidates = daily_notes::template_candidates(root, &catalog);
                Templates {
                    suggested: daily_notes::suggested_template(&candidates),
                    candidates,
                }
            })
            .unwrap_or_default();
        self.loaded = Some((root.to_path_buf(), loaded.clone()));
        loaded
    }

    pub fn save(&mut self, state: &Path, root: &Path, settings: DailySettings) -> bool {
        self.error = save(state, root, &settings)
            .err()
            .map(|error| format!("Could not save: {error}"));
        if self.error.is_some() {
            return false;
        }
        self.loaded = Some((
            root.to_path_buf(),
            Ok(Prefs {
                settings,
                origin: Origin::Okilum,
            }),
        ));
        true
    }

    /// Use defaults when the stored preference cannot be read, so choosing
    /// again in Settings can repair it.
    pub fn settings(&self, root: &Path) -> DailySettings {
        match self.loaded.as_ref() {
            Some((vault, Ok(prefs))) if vault == root => effective_settings(prefs, &self.templates),
            _ => DailySettings::default(),
        }
    }

    pub fn for_controls(&self, root: &Path) -> (Option<Prefs>, Option<String>) {
        match self.loaded.as_ref() {
            Some((vault, Ok(prefs))) if vault == root => (Some(prefs.clone()), self.error.clone()),
            Some((vault, Err(error))) if vault == root => (None, Some(error.clone())),
            _ => (None, self.error.clone()),
        }
    }

    pub fn save_error(&self) -> String {
        self.error.clone().unwrap_or_else(|| NO_STORAGE.into())
    }
}

pub enum SettingsChange {
    Folder(String),
    Format(String),
    Template(Option<String>),
    Entry(Option<String>),
}

impl SettingsChange {
    pub fn apply(self, mut settings: DailySettings) -> Result<DailySettings, String> {
        match self {
            Self::Folder(folder) => settings.folder = folder,
            Self::Format(format) => settings.format = format,
            Self::Template(template) => {
                settings.template = template.unwrap_or_default();
                settings
                    .template_parts()
                    .map_err(|error| format!("{error:#}"))?;
            }
            Self::Entry(entry) => {
                settings.entry = entry.unwrap_or_default();
                settings
                    .entry_parts()
                    .map_err(|error| format!("{error:#}"))?;
            }
        }
        Ok(settings)
    }
}

pub fn setup_settings(
    typed: &str,
    template: String,
    date: time::OffsetDateTime,
) -> Result<DailySettings, String> {
    let settings = DailySettings {
        folder: typed_folder(typed)?,
        format: daily_notes::DEFAULT_FORMAT.into(),
        template,
        entry: String::new(),
    };
    settings
        .relative_path(date)
        .and(settings.template_parts())
        .map_err(|error| format!("{error:#}"))?;
    Ok(settings)
}

/// The name formats Settings offers. A format read from Obsidian that is not
/// one of them is kept and shown as it is.
pub const FORMATS: [&str; 4] = [
    "YYYY-MM-DD",
    "YYYY/MM/YYYY-MM-DD",
    "YYYY/MM/DD/YYYY-MM-DD",
    "DD.MM.YYYY",
];

pub fn path(state: &Path, root: &Path) -> PathBuf {
    state
        .join("daily-notes")
        .join(format!("{}.json", vault_key(root)))
}

pub fn load(state: &Path, root: &Path) -> anyhow::Result<Prefs> {
    let folders = Folders::load(root);
    load_with_folders(state, root, &folders)
}

pub fn load_with_folders(state: &Path, root: &Path, folders: &Folders) -> anyhow::Result<Prefs> {
    let fill_layout_default = |mut settings: DailySettings| {
        if folders.layout().is_some() && settings.folder.trim().trim_matches('/').is_empty() {
            settings.folder = daily_notes::default_folder(root, folders);
        }
        settings
    };
    match std::fs::read(path(state, root)) {
        Ok(bytes) => {
            let settings: DailySettings =
                serde_json::from_slice(&bytes).context("Invalid daily notes preference")?;
            return Ok(Prefs {
                settings: fill_layout_default(settings),
                origin: Origin::Okilum,
            });
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("Cannot read the daily notes preference"),
    }
    if let Some(settings) = DailySettings::from_obsidian(root)? {
        return Ok(Prefs {
            settings: fill_layout_default(settings),
            origin: Origin::Obsidian,
        });
    }
    if let Some(folder) = daily_notes::layout_folder(root, folders) {
        return Ok(Prefs {
            settings: DailySettings {
                folder,
                ..DailySettings::default()
            },
            origin: Origin::Layout,
        });
    }
    Ok(Prefs {
        settings: fill_layout_default(DailySettings::default()),
        origin: Origin::Default,
    })
}

pub fn save(state: &Path, root: &Path, settings: &DailySettings) -> std::io::Result<()> {
    let json = serde_json::to_string(settings).map_err(std::io::Error::other)?;
    atomic_store(&path(state, root), &json)
}

pub fn now() -> time::OffsetDateTime {
    time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc())
}

/// The vault-relative form of a picked folder, or `None` outside the vault,
/// through a symlink, or for the vault itself: daily notes never go there.
pub fn folder_in_vault(root: &Path, chosen: &Path) -> Option<String> {
    let root = root.canonicalize().ok()?;
    let chosen = chosen.canonicalize().ok()?;
    let relative = chosen.strip_prefix(&root).ok()?;
    let folder = relative
        .components()
        .map(|part| part.as_os_str().to_str())
        .collect::<Option<Vec<_>>>()?
        .join("/");
    (!folder.is_empty() && chosen.is_dir() && !okilum_core::vault::service_path(relative))
        .then_some(folder)
}

/// A folder typed in the dialog: inside the vault, not the vault itself, not
/// app storage. Leading and trailing `/` are dropped, as in Obsidian.
pub fn typed_folder(text: &str) -> Result<String, String> {
    let folder = text.trim().trim_matches('/');
    if folder.is_empty() {
        return Err("Enter a folder for daily notes; they never go into the vault root.".into());
    }
    // The raw segments, not `Path::components`, which would quietly fold
    // `a//b` into `a/b` and drop `.`.
    let parts: Vec<&str> = folder.split('/').map(str::trim).collect();
    let valid = parts.iter().all(|part| {
        !part.is_empty()
            && *part != "."
            && *part != ".."
            && !part.chars().any(|c| c.is_control() || c == '\\')
    }) && !okilum_core::vault::service_path(Path::new(folder));
    if valid {
        Ok(parts.join("/"))
    } else {
        Err("Enter a folder inside the vault, such as Daily or Journal/Days.".into())
    }
}

pub fn template_label(template: &str) -> String {
    let template = template.trim().trim_matches('/');
    if template.is_empty() {
        return "None".into();
    }
    let template = template.strip_suffix(".md").unwrap_or(template);
    template.to_owned()
}

/// Live preview line in «Set up daily notes»: `→ <vault> / <folder>/<date>.md`,
/// or the validation message when the folder field is empty or outside the vault.
pub fn setup_preview(vault_name: &str, typed: &str, now: time::OffsetDateTime) -> String {
    match typed_folder(typed).and_then(|folder| {
        DailySettings {
            folder,
            ..Default::default()
        }
        .relative_path(now)
        .map_err(|error| format!("{error:#}"))
    }) {
        Ok(path) => format!("→ {vault_name} / {}", okilum_core::vault::note_path(&path)),
        Err(error) => error,
    }
}

/// The values «Today's note» uses, as one line for Settings.
pub fn effective_summary(
    prefs: &Prefs,
    templates: &Templates,
    now: time::OffsetDateTime,
) -> String {
    let settings = effective_settings(prefs, templates);
    let path = settings
        .relative_path(now)
        .map(|path| okilum_core::vault::note_path(&path))
        .unwrap_or_else(|error| format!("{error:#}"));
    let template = template_label(&settings.template);
    match prefs.origin {
        Origin::Okilum => format!("Today's note: {path} · template: {template}"),
        Origin::Obsidian => format!(
            "Today's note: {path} · template: {template} · from Obsidian's Daily notes settings"
        ),
        Origin::Layout => {
            format!("Today's note: {path} · template: {template} · from the vault layout")
        }
        Origin::Default => format!(
            "Not set up yet. The first Today's note asks, proposing {path} · template: {template}"
        ),
    }
}

/// The settings in effect; while nothing is set up (or when configured by the
/// vault layout alone), the vault's suggested daily template is used.
pub fn effective_settings(prefs: &Prefs, templates: &Templates) -> DailySettings {
    let mut settings = prefs.settings.clone();
    if matches!(prefs.origin, Origin::Default | Origin::Layout)
        && settings.template.trim().is_empty()
    {
        settings.template = templates.suggested.clone().unwrap_or_default();
    }
    settings
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn okilum_choice_wins_over_obsidian_and_stays_out_of_the_vault() {
        let dir = tempfile::tempdir().unwrap();
        let (root, state) = (dir.path().join("vault"), dir.path().join("state"));
        std::fs::create_dir_all(root.join(".obsidian")).unwrap();
        let defaults = load(&state, &root).unwrap();
        assert_eq!(defaults.origin, Origin::Default);
        assert_eq!(defaults.settings, DailySettings::default());
        std::fs::write(
            root.join(".obsidian/daily-notes.json"),
            r#"{"folder":"Daily","format":"YYYY/YYYY-MM-DD"}"#,
        )
        .unwrap();
        let obsidian = load(&state, &root).unwrap();
        assert_eq!(obsidian.origin, Origin::Obsidian);
        assert_eq!(obsidian.settings.folder, "Daily");
        let chosen = DailySettings {
            folder: "Journal".into(),
            format: FORMATS[1].into(),
            template: "Templates/Day.md".into(),
            entry: String::new(),
        };
        save(&state, &root, &chosen).unwrap();
        let loaded = load(&state, &root).unwrap();
        assert_eq!(loaded.origin, Origin::Okilum);
        assert_eq!(loaded.settings, chosen);
        assert_eq!(
            std::fs::read_to_string(root.join(".obsidian/daily-notes.json")).unwrap(),
            r#"{"folder":"Daily","format":"YYYY/YYYY-MM-DD"}"#
        );
        assert_eq!(
            std::fs::read_dir(&root).unwrap().count(),
            1,
            "only .obsidian: nothing written into the vault"
        );
        // Another vault has its own choice.
        let other = dir.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        assert_eq!(load(&state, &other).unwrap().origin, Origin::Default);
    }

    #[test]
    fn folders_must_be_inside_the_vault_and_never_the_vault_itself() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("vault");
        std::fs::create_dir_all(root.join("Daily/2026")).unwrap();
        std::fs::create_dir_all(dir.path().join("outside")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("outside"), root.join("Link")).unwrap();
        assert_eq!(folder_in_vault(&root, &root), None, "never the vault root");
        assert_eq!(
            folder_in_vault(&root, &root.join("Daily/2026")).as_deref(),
            Some("Daily/2026")
        );
        assert_eq!(folder_in_vault(&root, &dir.path().join("outside")), None);
        assert_eq!(folder_in_vault(&root, &root.join("Link")), None);
        assert_eq!(typed_folder(" /Daily/ ").as_deref(), Ok("Daily"));
        assert_eq!(typed_folder("Journal/Days").as_deref(), Ok("Journal/Days"));
        for bad in ["", "/", "  ", "../out", "a//b", "./Daily"] {
            assert!(typed_folder(bad).is_err(), "{bad:?}");
        }
        assert_eq!(template_label(""), "None");
        assert_eq!(template_label("Templates/Daily.md"), "Templates/Daily");
    }

    #[test]
    fn cache_tracks_vault_and_preserves_preferences_when_save_fails() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("vault");
        let other = dir.path().join("other");
        let state_dir = dir.path().join("state");
        let blocked = dir.path().join("blocked");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(&blocked, "").unwrap();
        let mut state = State::default();
        let load_catalog = |root: &Path| Catalog::load_with_folder(root, None);

        let loaded = state
            .reload(
                Some(&state_dir),
                &root,
                &Folders::load(&root),
                load_catalog(&root),
            )
            .unwrap();
        assert_eq!(loaded.origin, Origin::Default);
        assert!(state.is_loaded_for(&root));
        assert!(!state.is_loaded_for(&other));

        let chosen = SettingsChange::Folder("Journal".into())
            .apply(loaded.settings)
            .unwrap();
        assert!(state.save(&state_dir, &root, chosen.clone()));
        assert_eq!(state.settings(&root), chosen);
        assert_eq!(state.for_controls(&other), (None, None));

        assert!(!state.save(&blocked, &root, DailySettings::default()));
        assert_eq!(state.settings(&root), chosen);
        assert!(state.save_error().starts_with("Could not save: "));

        let loaded = state
            .reload(
                Some(&state_dir),
                &other,
                &Folders::load(&other),
                load_catalog(&other),
            )
            .unwrap();
        assert_eq!(loaded.origin, Origin::Default);
        assert!(!state.is_loaded_for(&root));
        assert_eq!(state.settings(&other), DailySettings::default());
    }

    #[test]
    fn setup_and_settings_validate_their_template_paths() {
        let date = time::OffsetDateTime::UNIX_EPOCH;
        let settings =
            setup_settings(" /Journal/Days/ ", "Templates/Daily.md".into(), date).unwrap();
        assert_eq!(
            settings.relative_path(date).unwrap(),
            Path::new("Journal/Days/1970-01-01.md")
        );
        assert_eq!(settings.template, "Templates/Daily.md");
        assert!(setup_settings("/", settings.template.clone(), date).is_err());
        assert!(setup_settings("Journal", "../Daily.md".into(), date).is_err());
        assert!(SettingsChange::Entry(Some("../Entry.md".into()))
            .apply(settings.clone())
            .is_err());
        let changed = SettingsChange::Entry(Some("Templates/Entry.md".into()))
            .apply(settings.clone())
            .unwrap();
        assert_eq!(changed.entry, "Templates/Entry.md");
        assert_eq!(changed.template, settings.template);
        assert_eq!(
            SettingsChange::Template(None)
                .apply(changed)
                .unwrap()
                .template,
            ""
        );
    }

    #[test]
    fn settings_say_what_todays_note_will_use_and_where_it_comes_from() {
        let now = time::OffsetDateTime::parse(
            "2026-11-20T08:30:00+02:00",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap();
        let templates = Templates {
            candidates: vec!["Templates/Daily.md".into(), "Templates/Meeting.md".into()],
            suggested: Some("Templates/Daily.md".into()),
        };
        let prefs = |origin, folder: &str, template: &str| Prefs {
            settings: DailySettings {
                folder: folder.into(),
                format: String::new(),
                template: template.into(),
                entry: String::new(),
            },
            origin,
        };
        assert_eq!(
            effective_summary(&prefs(Origin::Default, "", ""), &templates, now),
            "Not set up yet. The first Today's note asks, proposing Daily/2026-11-20.md · template: Templates/Daily"
        );
        assert_eq!(
            effective_summary(
                &prefs(Origin::Obsidian, "Journal/", "Templates/Meeting"),
                &templates,
                now
            ),
            "Today's note: Journal/2026-11-20.md · template: Templates/Meeting · from Obsidian's Daily notes settings"
        );
        assert_eq!(
            effective_summary(&prefs(Origin::Okilum, "", ""), &templates, now),
            "Today's note: Daily/2026-11-20.md · template: None"
        );
        assert_eq!(
            effective_summary(
                &prefs(Origin::Layout, "log/life/journal/daily", ""),
                &templates,
                now
            ),
            "Today's note: log/life/journal/daily/2026-11-20.md · template: Templates/Daily · from the vault layout"
        );
        assert_eq!(
            setup_preview("Grove", "log/life/journal/daily", now),
            "→ Grove / log/life/journal/daily/2026-11-20.md"
        );
        assert_eq!(
            setup_preview("vault", "Daily", now),
            "→ vault / Daily/2026-11-20.md"
        );
        assert_eq!(
            setup_preview("vault", "", now),
            "Enter a folder for daily notes; they never go into the vault root."
        );
    }
}
