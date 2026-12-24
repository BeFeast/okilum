//! Optional modules are application preferences, never vault metadata.
use gpui::{App, Global};
use okilum_t3::NetworkAccess;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Settings → Modules names the route to Now (#3513). Now is remembered per
/// vault in sidebar state and is independent of the Second brain module.
pub const NOW_GUIDANCE: &str = "Select Now beside Tree in a vault's sidebar. \
     Okilum remembers that choice for each vault. The Second brain switch above \
     only opens the managed workspace and does not change Now.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feature {
    Agents,
    SecondBrain,
    Sync,
    /// Remote log sources (#3598). Local log files open without it.
    Logs,
}

impl Feature {
    pub const ALL: [Self; 4] = [Self::Agents, Self::SecondBrain, Self::Sync, Self::Logs];

    pub fn key(self) -> &'static str {
        match self {
            Self::Agents => "agents",
            Self::SecondBrain => "second_brain",
            Self::Sync => "sync",
            Self::Logs => "logs",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Agents => "Agents",
            Self::SecondBrain => "Second brain",
            Self::Sync => "Sync",
            Self::Logs => "Logs",
        }
    }

    pub fn available(self) -> bool {
        match self {
            Self::Agents => true,
            Self::SecondBrain => cfg!(all(unix, feature = "brain")),
            Self::Sync => cfg!(any(target_os = "linux", target_os = "macos", windows)),
            Self::Logs => true,
        }
    }

    pub fn description(self) -> &'static str {
        if !self.available() {
            return "This module is not available on this platform yet.";
        }
        match self {
            Self::Agents => "Projects, Manager and T3. Set up a connection when you first use it.",
            Self::SecondBrain => {
                "Open a managed workspace in its own window. Your notes remain available in the editor."
            }
            Self::Sync => {
                "Keep folders in sync. Choose and connect a folder when you first use it."
            }
            Self::Logs => {
                "Remote log sources: Kibana and HTTPS log files. Local log files always open."
            }
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Agents => 0,
            Self::SecondBrain => 1,
            Self::Sync => 2,
            Self::Logs => 3,
        }
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    agents: bool,
    second_brain: bool,
    sync: bool,
    logs: bool,
}

impl Saved {
    fn get(self, feature: Feature) -> bool {
        match feature {
            Feature::Agents => self.agents,
            Feature::SecondBrain => self.second_brain,
            Feature::Sync => self.sync,
            Feature::Logs => self.logs,
        }
    }

    fn set(&mut self, feature: Feature, value: bool) {
        match feature {
            Feature::Agents => self.agents = value,
            Feature::SecondBrain => self.second_brain = value,
            Feature::Sync => self.sync = value,
            Feature::Logs => self.logs = value,
        }
    }
}

/// Observe this global to update UI/lifecycle immediately, including future Now.
#[derive(Clone)]
pub struct Features {
    saved: Saved,
    permits: [NetworkAccess; 4],
    path: Option<PathBuf>,
    error: Option<String>,
}
impl Global for Features {}

impl Features {
    fn new(saved: Saved, path: Option<PathBuf>) -> Self {
        Self {
            saved,
            permits: Feature::ALL.map(|feature| NetworkAccess::new(saved.get(feature))),
            path,
            error: None,
        }
    }
}

pub fn install_defaults(cx: &mut App) {
    let mut state = Features::new(Saved::default(), None);
    state.error =
        Some("Application preferences are unavailable. Optional modules remain off.".into());
    cx.set_global(state);
}

pub struct Prepared {
    state: Features,
}

impl Prepared {
    pub fn load(directory: &Path) -> Self {
        // Publish fail-closed defaults even when the profile is unreadable.
        let path = directory.join("features.json");
        let saved = if path.try_exists().unwrap_or(true) {
            std::fs::symlink_metadata(&path)
                .ok()
                .filter(|m| m.is_file() && m.len() <= 16 * 1024)
                .and_then(|_| std::fs::read(&path).ok())
                .and_then(|bytes| serde_json::from_slice::<Saved>(&bytes).ok())
        } else {
            Some(Saved::default())
        };
        let mut state = Features::new(saved.unwrap_or_default(), Some(path));
        if saved.is_none() {
            state.error = Some(
                "Could not read module preferences. The original file is preserved; modules are off."
                    .into(),
            );
        }
        Self { state }
    }
}

pub fn install_prepared(prepared: Prepared, cx: &mut App) {
    cx.set_global(prepared.state);
}

pub fn install(directory: &Path, cx: &mut App) {
    install_prepared(Prepared::load(directory), cx);
}

/// The error when turning `feature` on did not work. It names the page by its
/// own label, so a renamed page cannot leave an old name here (#4178).
pub fn enable_failed(feature: Feature) -> String {
    format!(
        "Could not enable {}. Check Settings → {}.",
        feature.label(),
        crate::reader_settings::Section::Features.label()
    )
}

/// Absent or unreadable application preferences never grant module access.
pub fn enabled(feature: Feature, cx: &App) -> bool {
    cx.try_global::<Features>()
        .is_some_and(|state| state.saved.get(feature))
}

pub fn access(feature: Feature, cx: &App) -> NetworkAccess {
    cx.try_global::<Features>()
        .map(|state| state.permits[feature.index()].clone())
        .unwrap_or_else(|| NetworkAccess::new(false))
}

pub fn set_enabled_with(
    feature: Feature,
    enabled: bool,
    resume: fn(Feature, &mut App),
    suspend: fn(Feature, &mut App),
    cx: &mut App,
) {
    let mut state = cx
        .try_global::<Features>()
        .cloned()
        .unwrap_or_else(|| Features::new(Saved::default(), None));
    if state.saved.get(feature) == enabled {
        return;
    }
    if state.error.is_some() && enabled {
        return;
    }
    let mut saved = state.saved;
    saved.set(feature, enabled);
    if let Some(path) = &state.path {
        let result = save(path, feature, enabled);
        if let Err(error) = result {
            state.error = Some(format!("Could not save module preferences: {error}"));
            // Refusing persistence must never prevent an immediate local stop.
            if !enabled {
                state.permits[feature.index()].revoke();
                state.permits[feature.index()] = NetworkAccess::new(false);
                state.saved.set(feature, false);
            }
            cx.set_global(state);
            if !enabled {
                suspend(feature, cx);
            }
            cx.refresh_windows();
            return;
        }
    }
    state.permits[feature.index()].revoke();
    state.permits[feature.index()] = NetworkAccess::new(enabled);
    state.saved = saved;
    cx.set_global(state);
    if enabled {
        resume(feature, cx);
    } else {
        suspend(feature, cx);
    }
    cx.refresh_windows();
}

/// Write one module flag under the profile's preferences lock, keeping keys
/// written by newer builds.
fn save(path: &Path, feature: Feature, enabled: bool) -> anyhow::Result<()> {
    use std::io::Write;
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Missing profile directory"))?;
    std::fs::create_dir_all(parent)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(parent.join("features.lock"))?;
    lock.try_lock()?;
    let mut latest: serde_json::Value = if path.try_exists()? {
        anyhow::ensure!(
            std::fs::symlink_metadata(path)?.is_file()
                && std::fs::metadata(path)?.len() <= 16 * 1024,
            "Invalid module preferences file"
        );
        serde_json::from_slice(&std::fs::read(path)?)?
    } else {
        serde_json::json!({})
    };
    let _: Saved = serde_json::from_value(latest.clone())?;
    latest[feature.key()] = serde_json::Value::Bool(enabled);
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(&serde_json::to_vec(&latest)?)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

/// Headless consent (#2589): `okilum sync` pairing turns the Sync module on,
/// like an opened pairing link, so the next app start keeps serving the pair.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub fn enable_saved(directory: &Path, feature: Feature) -> anyhow::Result<()> {
    let path = directory.join("features.json");
    if path.try_exists()? {
        anyhow::ensure!(
            std::fs::symlink_metadata(&path)?.is_file()
                && std::fs::metadata(&path)?.len() <= 16 * 1024,
            "Invalid module preferences file"
        );
        let saved: Saved = serde_json::from_slice(&std::fs::read(&path)?)?;
        if saved.get(feature) {
            return Ok(());
        }
    }
    save(&path, feature, true)
}

pub fn error(cx: &App) -> Option<String> {
    cx.try_global::<Features>().and_then(|s| s.error.clone())
}

/// Enable all optional modules in-memory for test fixtures when no production
/// preferences global has been installed.
pub fn enable_test_modules(cx: &mut App) {
    if !cx.has_global::<Features>() {
        cx.set_global(Features::new(
            Saved {
                agents: true,
                second_brain: true,
                sync: true,
                logs: true,
            },
            None,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use gpui::TestAppContext;

    fn set_enabled(feature: Feature, value: bool, cx: &mut App) {
        set_enabled_with(feature, value, |_, _| {}, |_, _| {}, cx);
    }

    #[test]
    fn a_failed_enable_names_the_settings_page_by_its_label() {
        assert_eq!(
            enable_failed(Feature::Logs),
            "Could not enable Logs. Check Settings → Modules."
        );
    }

    /// The page was renamed from Features to Modules (#4178): no text may send
    /// the user to a page that does not exist. Comments are not texts.
    #[test]
    fn no_text_names_the_old_features_page() {
        fn scan(folder: &Path, files: &mut usize, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    scan(&path, files, found);
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    *files += 1;
                    let source = std::fs::read_to_string(&path).unwrap();
                    for (index, line) in source.lines().enumerate() {
                        let line = line.trim_start().replace("\\u{2192}", "→");
                        if !line.starts_with("//") && line.contains(OLD) {
                            found.push(format!("{}:{}", path.display(), index + 1));
                        }
                    }
                }
            }
        }
        const OLD: &str = concat!("Settings → ", "Features");
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let (mut files, mut found) = (0, Vec::new());
        for entry in std::fs::read_dir(crates).unwrap() {
            let sources = entry.unwrap().path().join("src");
            if sources.is_dir() {
                scan(&sources, &mut files, &mut found);
            }
        }
        assert!(files > 300, "control: the app's sources were read: {files}");
        assert!(found.is_empty(), "{found:#?}");
    }

    #[gpui::test]
    fn missing_application_preferences_never_grant_a_module(cx: &mut TestAppContext) {
        cx.update(|cx| {
            for feature in Feature::ALL {
                assert!(!enabled(feature, cx));
                assert!(!access(feature, cx).allowed());
            }
        });
    }

    #[gpui::test]
    fn new_profile_is_core_only_and_preferences_survive_reopen_without_touching_data(
        cx: &mut TestAppContext,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let note = temp.path().join("note.md");
        let credential = temp.path().join("t3-connections.json");
        std::fs::write(&note, b"# Original\r\nExact bytes\0\xff").unwrap();
        std::fs::write(&credential, br#"{"project":"https://example.test"}"#).unwrap();
        let original = std::fs::read(&note).unwrap();
        let original_connection = std::fs::read(&credential).unwrap();
        cx.update(|cx| {
            install(temp.path(), cx);
            for feature in Feature::ALL {
                assert!(!enabled(feature, cx));
            }
            set_enabled(Feature::Agents, true, cx);
            set_enabled(Feature::SecondBrain, true, cx);
            let worker = access(Feature::Agents, cx);
            assert!(worker.allowed());
            set_enabled(Feature::Agents, false, cx);
            assert!(!worker.allowed());
            set_enabled(Feature::Agents, true, cx);
            assert!(access(Feature::Agents, cx).allowed());
            assert!(!worker.allowed(), "old workers never regain access");
            install(temp.path(), cx);
            assert!(enabled(Feature::Agents, cx));
            assert!(enabled(Feature::SecondBrain, cx));
            assert!(!enabled(Feature::Sync, cx));
        });
        assert_eq!(std::fs::read(&note).unwrap(), original);
        assert_eq!(std::fs::read(&credential).unwrap(), original_connection);
    }

    /// #4240: a file that cannot even be examined is not a missing one.
    #[cfg(unix)]
    #[gpui::test]
    fn a_state_file_that_cannot_be_examined_is_not_taken_for_a_new_profile(
        cx: &mut TestAppContext,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("features.json");
        // A link to itself fails for every user, yet a rename replaces it.
        std::os::unix::fs::symlink(&path, &path).unwrap();
        cx.update(|cx| {
            install(temp.path(), cx);
            assert!(error(cx).is_some());
            set_enabled(Feature::Agents, true, cx);
        });
        assert!(save(&path, Feature::Agents, true).is_err());
        assert!(std::fs::symlink_metadata(&path).unwrap().is_symlink());
        // Positive control: a missing file is written.
        std::fs::remove_file(&path).unwrap();
        save(&path, Feature::Agents, true).unwrap();
        assert!(path.is_file());
    }

    #[gpui::test]
    fn invalid_profile_is_preserved_and_disabling_still_revokes_when_storage_fails(
        cx: &mut TestAppContext,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("features.json");
        std::fs::write(&path, b"{broken original").unwrap();
        cx.update(|cx| {
            install(temp.path(), cx);
            assert!(error(cx).is_some());
            for feature in Feature::ALL {
                assert!(!enabled(feature, cx));
            }
            set_enabled(Feature::Agents, true, cx);
            assert!(!enabled(Feature::Agents, cx));
        });
        assert_eq!(std::fs::read(&path).unwrap(), b"{broken original");
        std::fs::remove_file(&path).unwrap();
        cx.update(|cx| {
            install(temp.path(), cx);
            set_enabled(Feature::Agents, true, cx);
            let worker = access(Feature::Agents, cx);
            std::fs::write(&path, b"{concurrent corruption").unwrap();
            set_enabled(Feature::Agents, false, cx);
            assert!(!enabled(Feature::Agents, cx));
            assert!(!worker.allowed());
            assert!(error(cx).is_some());
        });
        assert_eq!(std::fs::read(&path).unwrap(), b"{concurrent corruption");
    }
}
