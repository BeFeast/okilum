//! How a Linux New draft change stores `draft-shortcut.json` around the
//! binding change (#3473). The app crate owns the stored preference and
//! the backends; it reaches these rules through [`Record`].
use crate::draft_shortcut_hyprland as hyprland;
use crate::draft_shortcut_uninstall::Kind;
use std::path::Path;

/// What [`store`] and [`reconcile`] read and write in the app's stored
/// preference (`draft-shortcut.json`).
pub trait Record: Clone {
    /// A parsed key combination.
    type Key: Copy + PartialEq;
    fn enabled(&self) -> bool;
    /// The stored combination, when it parses.
    fn key(&self) -> Option<Self::Key>;
    fn set_key(&mut self, key: Self::Key);
    fn backend(&self) -> Option<Kind>;
    fn set_backend(&mut self, backend: Option<Kind>);
    /// Writes `self` to `path` durably.
    fn persist(&self, path: &Path) -> anyhow::Result<()>;
}

/// What a Linux change leaves for Settings.
pub struct Applied<P> {
    pub portal: Option<P>,
    /// Shown in place of success: the change is stored but not active yet.
    pub notice: Option<String>,
}

/// A Save interrupted after the Hyprland binding changed but before the
/// setting was stored leaves the binding newer than `draft-shortcut.json`.
/// The binding is what the key does, so the setting follows it.
pub fn reconcile<T: Record>(
    next: &mut T,
    installed: Option<T::Key>,
    path: &Path,
) -> anyhow::Result<()> {
    if let Some(key) = installed {
        if next.key() != Some(key) {
            next.set_key(key);
            next.persist(path)?;
        }
    }
    Ok(())
}

/// Runs the binding `change` and stores `draft-shortcut.json` around it, so
/// the stored combination never names a key the binding does not have:
/// - Enable and key change store `next` only after `change` applied it. A
///   Hyprland [`hyprland::reload_is_pending`] result counts as applied: the
///   binding has the new key, the reload record stays, and its message is
///   the notice. Before the change only a new backend is recorded, with the
///   previous combination, so a launch after an interruption still finds
///   (and for a disabled shortcut removes) what was written. A failure
///   stores `previous` again, unless an incomplete Hyprland rollback left
///   files changed; then the recorded backend stays and the next launch
///   reports or removes what is left.
/// - Disable stores its intent (`enabled: false`, backend kept) first, so an
///   interrupted removal is finished at the next launch, and clears the
///   backend once the binding is gone. A pending Hyprland reload keeps the
///   backend so the next launch can check that the removal took effect.
pub async fn store<T: Record, P>(
    next: &mut T,
    previous: &T,
    path: &Path,
    user_change: bool,
    change: impl std::future::Future<Output = anyhow::Result<Option<P>>>,
) -> anyhow::Result<Applied<P>> {
    let intent = match user_change {
        false => None,
        true if next.enabled() => (previous.backend() != next.backend()).then(|| {
            let mut intent = previous.clone();
            intent.set_backend(next.backend());
            intent
        }),
        true => Some(next.clone()),
    };
    if let Some(intent) = &intent {
        intent.persist(path)?;
    }
    let (portal, notice) = match change.await {
        Ok(portal) => (portal, None),
        Err(error) if hyprland::reload_is_pending(&error) => (None, Some(error.to_string())),
        Err(error) => {
            if intent.is_some() && !hyprland::rollback_incomplete(&error) {
                previous.persist(path)?;
            }
            return Err(error);
        }
    };
    if user_change && next.enabled() {
        next.persist(path).map_err(|error| {
            anyhow::anyhow!(
                "The shortcut changed, but Okilum could not save the setting: {error:#}"
            )
        })?;
    }
    if !next.enabled() && notice.is_none() && next.backend().is_some() {
        next.set_backend(None);
        // The disabled intent is already durable. A later launch can repeat
        // the removal if clearing the recorded backend failed.
        next.persist(path).unwrap_or_else(|error| {
            diagnostic_error!("Could not clear the shortcut backend: {error:#}");
        });
    }
    Ok(Applied { portal, notice })
}

/// Review 105767 finding 2: `draft-shortcut.json` never names a key the
/// binding does not have, whatever moment Okilum stops at.
#[cfg(test)]
mod store_tests {
    use super::*;
    use crate::draft_shortcut_hyprland::ReloadPending;
    use ::core::prelude::v1::test;
    use serde::{Deserialize, Serialize};

    /// The app's `Preference`; keys are indexes into [`KEYS`], matched
    /// case-insensitively like the app's `Shortcut::parse`.
    #[derive(Clone, Deserialize, Serialize)]
    struct Preference {
        enabled: bool,
        combination: String,
        backend: Option<Kind>,
    }

    const KEYS: [&str; 2] = ["Ctrl+Alt+N", "Ctrl+Alt+M"];

    impl Record for Preference {
        type Key = usize;
        fn enabled(&self) -> bool {
            self.enabled
        }
        fn key(&self) -> Option<usize> {
            KEYS.iter()
                .position(|key| key.eq_ignore_ascii_case(&self.combination))
        }
        fn set_key(&mut self, key: usize) {
            self.combination = KEYS[key].to_owned();
        }
        fn backend(&self) -> Option<Kind> {
            self.backend
        }
        fn set_backend(&mut self, backend: Option<Kind>) {
            self.backend = backend;
        }
        fn persist(&self, path: &Path) -> anyhow::Result<()> {
            Ok(std::fs::write(path, serde_json::to_vec(self)?)?)
        }
    }

    fn preference(enabled: bool, combination: &str, backend: Option<Kind>) -> Preference {
        Preference {
            enabled,
            combination: combination.into(),
            backend,
        }
    }

    fn read_preference(path: &Path) -> anyhow::Result<Preference> {
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    }

    fn stored(path: &Path) -> (bool, String, Option<Kind>) {
        let value = read_preference(path).unwrap();
        (value.enabled, value.combination, value.backend)
    }

    type Change = anyhow::Result<Option<()>>;

    /// Runs `store` for `next` over `previous` (already stored). `change`
    /// sees what is stored at the moment the binding changes, as a launch
    /// after a crash there would.
    fn run(
        previous: &Preference,
        mut next: Preference,
        change: impl FnOnce(&Path) -> Change,
    ) -> (anyhow::Result<Applied<()>>, (bool, String, Option<Kind>)) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("draft-shortcut.json");
        previous.persist(&path).unwrap();
        let result = futures::executor::block_on(store(&mut next, previous, &path, true, async {
            change(&path)
        }));
        (result, stored(&path))
    }
    #[test]
    fn draft_shortcut_key_change_is_stored_after_the_binding_changed() {
        let previous = preference(true, "Ctrl+Alt+N", Some(Kind::Hyprland));
        let next = preference(true, "Ctrl+Alt+M", Some(Kind::Hyprland));
        let old = (true, "Ctrl+Alt+N".to_owned(), Some(Kind::Hyprland));
        let new = (true, "Ctrl+Alt+M".to_owned(), Some(Kind::Hyprland));

        // Applied: stored afterwards; before the change the old key is stored.
        let (result, after) = run(&previous, next.clone(), |path| {
            assert_eq!(stored(path), old, "stored before the binding changed");
            Ok(None)
        });
        assert!(result.unwrap().notice.is_none());
        assert_eq!(after, new);

        // Failed or undone: the old key stays and the error is shown.
        let (result, after) = run(&previous, next.clone(), |_| Err(anyhow::anyhow!("busy")));
        assert!(result.is_err());
        assert_eq!(after, old);

        // Written, reload pending: the new key is stored and the pending
        // message is shown instead of success.
        let (result, after) = run(&previous, next, |_| Err(ReloadPending.into()));
        let notice = result.unwrap().notice.unwrap();
        assert!(notice.contains("after Hyprland reloads"), "{notice}");
        assert_eq!(after, new);
    }

    #[test]
    fn draft_shortcut_first_enable_records_only_the_backend_before_the_change() {
        let previous = preference(false, "Ctrl+Alt+N", None);
        let next = preference(true, "Ctrl+Alt+M", Some(Kind::Hyprland));
        let intent = (false, "Ctrl+Alt+N".to_owned(), Some(Kind::Hyprland));
        let (result, after) = run(&previous, next.clone(), |path| {
            // A crash here: the next launch removes what was written.
            assert_eq!(stored(path), intent);
            Err(anyhow::anyhow!("busy"))
        });
        assert!(result.is_err());
        assert_eq!(after, (false, "Ctrl+Alt+N".to_owned(), None));
        let (result, after) = run(&previous, next, |_| Ok(None));
        assert!(result.is_ok());
        assert_eq!(after, (true, "Ctrl+Alt+M".to_owned(), Some(Kind::Hyprland)));
    }

    #[test]
    fn draft_shortcut_disable_keeps_hyprland_backend_until_checked() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("draft-shortcut.json");
        let previous = preference(true, "Ctrl+Alt+N", Some(Kind::Hyprland));
        let mut next = preference(false, "Ctrl+Alt+N", Some(Kind::Hyprland));
        let intent = (false, "Ctrl+Alt+N".to_owned(), Some(Kind::Hyprland));
        previous.persist(&path).unwrap();
        let result =
            futures::executor::block_on(store::<_, ()>(&mut next, &previous, &path, true, async {
                assert_eq!(stored(&path), intent);
                Err(ReloadPending.into())
            }));
        assert!(result.unwrap().notice.is_some());
        assert_eq!(next.backend, Some(Kind::Hyprland));
        assert_eq!(stored(&path), intent);

        let previous = read_preference(&path).unwrap();
        let mut next = previous.clone();
        let result = futures::executor::block_on(store::<_, ()>(
            &mut next,
            &previous,
            &path,
            false,
            async { Err(anyhow::anyhow!("Hyprland kept the binding")) },
        ));
        assert!(result.is_err());
        assert_eq!(stored(&path), intent);

        let result = futures::executor::block_on(store::<_, ()>(
            &mut next,
            &previous,
            &path,
            false,
            async { Ok(None) },
        ));
        assert!(result.unwrap().notice.is_none());
        assert_eq!(next.backend, None);
        assert_eq!(stored(&path), (false, "Ctrl+Alt+N".to_owned(), None));
    }

    #[test]
    fn draft_shortcut_refresh_adopts_the_installed_key() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("draft-shortcut.json");
        let mut next = preference(true, "Ctrl+Alt+N", Some(Kind::Hyprland));
        next.persist(&path).unwrap();
        reconcile(&mut next, None, &path).unwrap();
        reconcile(
            &mut next,
            Preference {
                combination: "ctrl+alt+n".into(),
                ..next.clone()
            }
            .key(),
            &path,
        )
        .unwrap();
        assert_eq!(stored(&path).1, "Ctrl+Alt+N");
        // Stopped after the binding became M but before the setting was stored.
        reconcile(&mut next, Some(1), &path).unwrap();
        assert_eq!(next.combination, "Ctrl+Alt+M");
        assert_eq!(stored(&path).1, "Ctrl+Alt+M");
    }
}
