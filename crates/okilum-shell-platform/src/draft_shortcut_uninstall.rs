//! What `okilum --uninstall-data` does with a desktop-owned New draft
//! shortcut (#3566). This module reads the backend from
//! `draft-shortcut.json` and decides what to remove. The app crate talks to
//! GNOME and KDE through [`Desktop`].
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The desktop backend `draft-shortcut.json` records for the shortcut.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Kind {
    Portal,
    Gnome,
    Kde,
    Hyprland,
}

/// The binding uninstall removes from `state`. A portal binding has nothing
/// to remove: the portal keeps its own record and offers no unbind. The
/// Hyprland binding lives in the user's compositor config, which uninstall
/// cleans up separately whatever the record says. Only
/// `backend` is read, so another damaged field does not hide a binding.
pub fn persistent_binding(state: &Path) -> Option<PersistentBinding> {
    #[derive(Deserialize)]
    struct Recorded {
        #[serde(default)]
        backend: Option<Kind>,
    }
    let file = state.join("draft-shortcut.json");
    let read = std::fs::read(&file)
        .map_err(anyhow::Error::from)
        .and_then(|bytes| Ok(serde_json::from_slice::<Recorded>(&bytes)?.backend));
    let recorded = match read {
        Ok(Some(Kind::Gnome)) => self::Recorded::Gnome,
        Ok(Some(Kind::Kde)) => self::Recorded::Kde,
        Ok(Some(Kind::Portal | Kind::Hyprland) | None) => return None,
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
        {
            return None
        }
        Err(error) => self::Recorded::Unreadable(format!("{error:#}")),
    };
    Some(PersistentBinding { file, recorded })
}

/// A binding that outlives Okilum, which uninstall removes before it purges
/// the preference file recording it.
pub struct PersistentBinding {
    pub file: PathBuf,
    pub recorded: Recorded,
}

pub enum Recorded {
    Gnome,
    Kde,
    /// Malformed, or written by a build with a backend this one lacks.
    Unreadable(String),
}

/// What removing a [`PersistentBinding`] did, for the uninstall report.
#[derive(Debug, Default, PartialEq)]
pub struct Removal {
    pub removed: Vec<String>,
    pub warnings: Vec<String>,
}

pub const GNOME_ITEM: &str = "New draft shortcut in GNOME (custom shortcut \"Okilum: New draft\")";

pub fn kde_item(path: &Path) -> String {
    format!("{} (New draft shortcut in KDE)", path.display())
}

pub fn hyprland_item(path: &Path) -> String {
    format!("{} (New draft shortcut in Hyprland)", path.display())
}

/// The uninstall confirmation lines for `hyprland`: one per file holding
/// Okilum's Hyprland binding, or one saying why they could not be checked.
pub fn hyprland_items(hyprland: &Result<Vec<PathBuf>, String>) -> Vec<String> {
    match hyprland {
        Ok(files) => files.iter().map(|file| hyprland_item(file)).collect(),
        Err(reason) => vec![format!(
            "Any Okilum New draft shortcut in Hyprland (its config could not be checked: {reason})"
        )],
    }
}

/// Whether uninstall has anything to do. `hyprland` lists the files holding
/// Okilum's Hyprland binding (or why they could not be checked); they live
/// outside the app data, so an earlier partial uninstall can leave them.
pub fn has_work(targets: &[PathBuf], hyprland: &Result<Vec<PathBuf>, String>) -> bool {
    !targets.is_empty() || !matches!(hyprland, Ok(files) if files.is_empty())
}

pub trait Desktop {
    /// True when Okilum's custom shortcut was there.
    fn remove_gnome(&mut self) -> anyhow::Result<bool>;
    /// The marker-bearing file that was removed, if any.
    fn remove_kde(&mut self) -> anyhow::Result<Option<PathBuf>>;
}

impl PersistentBinding {
    /// One line for the uninstall confirmation list.
    pub fn describe(&self, kde_file: Option<&Path>) -> String {
        match &self.recorded {
            Recorded::Gnome => GNOME_ITEM.into(),
            Recorded::Kde => kde_file.map_or_else(|| "New draft shortcut in KDE".into(), kde_item),
            Recorded::Unreadable(reason) => format!(
                "Any Okilum New draft shortcut in GNOME or KDE ({} could not be read: {reason})",
                self.file.display()
            ),
        }
    }

    pub fn remove_with(&self, desktop: &mut impl Desktop) -> anyhow::Result<Removal> {
        let mut removal = Removal::default();
        match &self.recorded {
            Recorded::Gnome => {
                if desktop.remove_gnome()? {
                    removal.removed.push(GNOME_ITEM.into());
                }
            }
            Recorded::Kde => removal
                .removed
                .extend(desktop.remove_kde()?.as_deref().map(kde_item)),
            Recorded::Unreadable(reason) => {
                let file = self.file.display();
                // The backend is unknown. KDE's marker file proves an owned
                // binding exists, so a failure there stops uninstall.
                match desktop.remove_kde() {
                    Ok(path) => removal.removed.extend(path.as_deref().map(kde_item)),
                    Err(error) => anyhow::bail!(
                        "{file} could not be read ({reason}), and the KDE shortcut it may record could not be removed: {error:#}"
                    ),
                }
                // Without GNOME (no gsettings or schema) this check fails on
                // every other desktop, so it only warns.
                match desktop.remove_gnome() {
                    Ok(true) => removal.removed.push(GNOME_ITEM.into()),
                    Ok(false) => {}
                    Err(error) => removal.warnings.push(format!(
                        "{file} could not be read ({reason}), and GNOME could not be checked for an Okilum New draft shortcut: {error:#}. If GNOME Settings → Keyboard → Custom Shortcuts still lists \"Okilum: New draft\", remove it there."
                    )),
                }
            }
        }
        Ok(removal)
    }
}

/// Removes the recorded shortcut and Okilum's Hyprland binding, then purges.
/// A failed removal returns before the purge, so the preference file stays
/// for a retry.
pub fn purge_after_shortcut<R>(
    shortcut: Option<&PersistentBinding>,
    remove: impl FnOnce(&PersistentBinding) -> anyhow::Result<Removal>,
    remove_hyprland: impl FnOnce() -> anyhow::Result<Vec<PathBuf>>,
    purge: impl FnOnce() -> R,
) -> Result<(R, Removal), String> {
    let mut removal = match shortcut {
        Some(shortcut) => remove(shortcut).map_err(|error| {
            format!(
                "Could not remove the New draft shortcut: {error:#}\n\
                 Sync services may have been stopped; the app-data purge has not run.\n\
                 Run okilum --uninstall-data again from the desktop session, or remove the \
                 shortcut in the desktop's keyboard settings, delete {}, and run it again.",
                shortcut.file.display()
            )
        })?,
        None => Removal::default(),
    };
    let hyprland = remove_hyprland().map_err(|error| {
        format!(
            "Could not remove the New draft shortcut from the Hyprland config: {error:#}\n\
             Sync services may have been stopped; the app-data purge has not run.\n\
             Fix the Hyprland config and run okilum --uninstall-data again."
        )
    })?;
    removal
        .removed
        .extend(hyprland.iter().map(|path| hyprland_item(path)));
    Ok((purge(), removal))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[derive(Default)]
    struct FakeDesktop {
        gnome: Option<anyhow::Result<bool>>,
        kde: Option<anyhow::Result<Option<PathBuf>>>,
        calls: Vec<&'static str>,
    }

    impl Desktop for FakeDesktop {
        fn remove_gnome(&mut self) -> anyhow::Result<bool> {
            self.calls.push("gnome");
            self.gnome.take().expect("unexpected GNOME removal")
        }

        fn remove_kde(&mut self) -> anyhow::Result<Option<PathBuf>> {
            self.calls.push("kde");
            self.kde.take().expect("unexpected KDE removal")
        }
    }

    fn binding(recorded: Recorded) -> PersistentBinding {
        PersistentBinding {
            file: PathBuf::from("/state/okilum/draft-shortcut.json"),
            recorded,
        }
    }

    #[test]
    fn draft_shortcut_uninstall_removes_and_reports_the_recorded_binding() {
        let kde = PathBuf::from("/home/u/.local/share/kglobalaccel/x.desktop");
        let binding = binding(Recorded::Kde);
        let mut desktop = FakeDesktop {
            kde: Some(Ok(Some(kde.clone()))),
            ..Default::default()
        };
        let removal = binding.remove_with(&mut desktop).unwrap();
        assert_eq!(desktop.calls, ["kde"]);
        assert_eq!(removal.removed, [kde_item(&kde)]);
        assert_eq!(binding.describe(Some(&kde)), kde_item(&kde));

        let binding = super::tests::binding(Recorded::Gnome);
        assert_eq!(binding.describe(None), GNOME_ITEM);
        let mut desktop = FakeDesktop {
            gnome: Some(Ok(true)),
            ..Default::default()
        };
        assert_eq!(
            binding.remove_with(&mut desktop).unwrap().removed,
            [GNOME_ITEM]
        );
        // An unreachable desktop is an error, so uninstall stops before purging.
        let mut desktop = FakeDesktop {
            gnome: Some(Err(anyhow::anyhow!("gsettings: no session bus"))),
            ..Default::default()
        };
        assert!(binding.remove_with(&mut desktop).is_err());
    }

    #[test]
    fn draft_shortcut_uninstall_still_clears_an_unreadable_preference() {
        let binding = binding(Recorded::Unreadable("expected value".into()));
        let file = binding.file.display().to_string();
        assert!(binding.describe(None).contains(&file));

        let kde = PathBuf::from("/k/com.befeast.Okilum.NewDraft.desktop");
        let mut desktop = FakeDesktop {
            kde: Some(Ok(Some(kde.clone()))),
            gnome: Some(Err(anyhow::anyhow!("No such schema"))),
            ..Default::default()
        };
        let removal = binding.remove_with(&mut desktop).unwrap();
        assert_eq!(desktop.calls, ["kde", "gnome"]);
        assert_eq!(removal.removed, [kde_item(&kde)]);
        assert_eq!(removal.warnings.len(), 1);
        assert!(removal.warnings[0].contains(&file));

        let mut desktop = FakeDesktop {
            kde: Some(Ok(None)),
            gnome: Some(Ok(true)),
            ..Default::default()
        };
        let removal = binding.remove_with(&mut desktop).unwrap();
        assert_eq!(removal.removed, [GNOME_ITEM]);
        assert!(removal.warnings.is_empty());

        let mut desktop = FakeDesktop {
            kde: Some(Err(anyhow::anyhow!("no session bus"))),
            ..Default::default()
        };
        let error = binding.remove_with(&mut desktop).unwrap_err().to_string();
        assert!(error.contains(&file), "{error}");
    }

    #[test]
    fn draft_shortcut_uninstall_reads_the_recorded_backend() {
        let state = tempfile::tempdir().unwrap();
        let file = state.path().join("draft-shortcut.json");
        let recorded = |json: Option<&str>| {
            let _ = std::fs::remove_file(&file);
            if let Some(json) = json {
                std::fs::write(&file, json).unwrap();
            }
            persistent_binding(state.path()).map(|binding| binding.recorded)
        };
        let with = |backend: &str| {
            format!(r#"{{"enabled":true,"combination":"Ctrl+Alt+N","backend":{backend}}}"#)
        };
        // Portal, Hyprland and None (or no file) have nothing to remove here.
        assert!(recorded(None).is_none());
        assert!(recorded(Some(&with(r#""Portal""#))).is_none());
        assert!(recorded(Some(&with(r#""Hyprland""#))).is_none());
        assert!(recorded(Some(&with("null"))).is_none());
        assert!(matches!(
            recorded(Some(&with(r#""Gnome""#))),
            Some(Recorded::Gnome)
        ));
        assert!(matches!(
            recorded(Some(&with(r#""Kde""#))),
            Some(Recorded::Kde)
        ));
        let damaged = r#"{"enabled":"yes","combination":7,"backend":"Gnome"}"#;
        assert!(matches!(recorded(Some(damaged)), Some(Recorded::Gnome)));
        for unreadable in ["{not json".to_owned(), with(r#""Sway""#)] {
            assert!(
                matches!(recorded(Some(&unreadable)), Some(Recorded::Unreadable(_))),
                "{unreadable}"
            );
        }
        // The shell's preference serializes Kind with these names.
        assert_eq!(serde_json::to_string(&Kind::Gnome).unwrap(), r#""Gnome""#);
    }

    #[test]
    fn uninstall_removes_the_draft_shortcut_before_purging() {
        let binding = binding(Recorded::Gnome);
        let mut purged = false;
        let error = purge_after_shortcut(
            Some(&binding),
            |_| Err(anyhow::anyhow!("gsettings: no session bus")),
            || panic!("the Hyprland step follows the recorded binding"),
            || purged = true,
        )
        .unwrap_err();
        assert!(!purged, "purge must not run after a failed removal");
        assert!(error.contains("no session bus"), "{error}");
        assert!(
            error.contains(&binding.file.display().to_string()),
            "{error}"
        );

        let (_, removal) = purge_after_shortcut(
            Some(&binding),
            |_| {
                Ok(Removal {
                    removed: vec![GNOME_ITEM.into()],
                    warnings: Vec::new(),
                })
            },
            || Ok(Vec::new()),
            || (),
        )
        .unwrap();
        assert_eq!(removal.removed, [GNOME_ITEM]);

        let (purged, removal) = purge_after_shortcut(
            None,
            |_| panic!("no recorded binding, nothing to remove"),
            || Ok(Vec::new()),
            || true,
        )
        .unwrap();
        assert!(purged);
        assert_eq!(removal, Removal::default());
    }

    #[test]
    fn uninstall_removes_the_hyprland_binding_before_purging() {
        let config = PathBuf::from("/h/.config/hypr/hyprland.conf");
        let mut purged = false;
        let error = purge_after_shortcut(
            None,
            |_| panic!("no recorded binding"),
            || Err(anyhow::anyhow!("Permission denied")),
            || purged = true,
        )
        .unwrap_err();
        assert!(!purged, "app data must stay for a retry");
        assert!(error.contains("Permission denied"), "{error}");

        let (purged, removal) = purge_after_shortcut(
            None,
            |_| panic!("no recorded binding"),
            || Ok(vec![config.clone()]),
            || true,
        )
        .unwrap();
        assert!(purged);
        assert_eq!(removal.removed, [hyprland_item(&config)]);
    }

    #[test]
    fn uninstall_retry_still_finds_a_leftover_hyprland_binding() {
        let config = PathBuf::from("/h/.config/hypr/hyprland.conf");
        // The app data is gone after an earlier partial run.
        assert!(!has_work(&[], &Ok(Vec::new())));
        assert!(has_work(&[], &Ok(vec![config])));
        assert!(has_work(&[], &Err("damaged block".into())));
        assert!(has_work(&[PathBuf::from("/state")], &Ok(Vec::new())));
    }
}
