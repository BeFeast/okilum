use super::*;
use anyhow::{bail, Context as _};
use ashpd::desktop::global_shortcuts::{
    BindShortcutsOptions, ConfigureShortcutsOptions, GlobalShortcuts, NewShortcut,
};
use ashpd::desktop::Session;
use futures_util::{pin_mut, FutureExt, StreamExt};
use std::sync::Arc;

const ID: &str = "new-draft";

pub(super) fn executable() -> anyhow::Result<String> {
    let path = std::env::var_os("APPIMAGE")
        .map(|image| {
            appimage_executable(
                image.into(),
                std::env::var_os("HOME").as_deref().map(Path::new),
            )
        })
        .map_or_else(std::env::current_exe, Ok)?;
    let path = path
        .to_str()
        .context("Okilum executable path must be UTF-8")?;
    anyhow::ensure!(
        !path.chars().any(char::is_control),
        "Okilum executable path contains controls"
    );
    Ok(path.into())
}

fn appimage_executable(image: PathBuf, home: Option<&Path>) -> PathBuf {
    home.and_then(|home| okilum_appimage::desktop::launcher(home).ok())
        .filter(|launcher| launcher.is_file())
        .unwrap_or(image)
}

pub(super) enum Backend {
    Portal(GlobalShortcuts),
    Gnome,
    Kde,
    Hyprland,
}

impl Backend {
    pub(super) async fn select(saved: Option<Kind>) -> anyhow::Result<Self> {
        match saved {
            Some(Kind::Gnome) => return Ok(Self::Gnome),
            Some(Kind::Kde) => return Ok(Self::Kde),
            Some(Kind::Hyprland) => return Ok(Self::Hyprland),
            _ => (),
        }
        // Hyprland's portal reports success but fires only while Okilum runs,
        // and only after the user binds it by hand in the Hyprland config.
        if hyprland::detected() {
            return Ok(Self::Hyprland);
        }
        match GlobalShortcuts::new().await {
            Ok(portal) => match portal
                .get_property::<u32>("version")
                .await
                .map_err(zbus::fdo::Error::from)
            {
                Ok(_) => return Ok(Self::Portal(portal)),
                Err(
                    zbus::fdo::Error::ServiceUnknown(_)
                    | zbus::fdo::Error::NameHasNoOwner(_)
                    | zbus::fdo::Error::UnknownInterface(_)
                    | zbus::fdo::Error::UnknownProperty(_)
                    | zbus::fdo::Error::UnknownMethod(_)
                    | zbus::fdo::Error::InvalidArgs(_),
                ) if saved.is_none() => {}
                Err(error) => return Err(error.into()),
            },
            Err(ashpd::Error::PortalNotFound(_)) if saved.is_none() => (),
            Err(error) => return Err(error.into()),
        }
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        if desktop
            .split(':')
            .any(|name| name.eq_ignore_ascii_case("GNOME") || name.eq_ignore_ascii_case("ubuntu"))
        {
            Ok(Self::Gnome)
        } else if desktop
            .split(':')
            .any(|name| name.eq_ignore_ascii_case("KDE"))
        {
            Ok(Self::Kde)
        } else {
            bail!(
                "This desktop has no GlobalShortcuts portal or supported custom keybinding service"
            )
        }
    }

    pub(super) fn kind(&self) -> Kind {
        match self {
            Self::Portal(_) => Kind::Portal,
            Self::Gnome => Kind::Gnome,
            Self::Kde => Kind::Kde,
            Self::Hyprland => Kind::Hyprland,
        }
    }

    /// `state` is `draft-shortcut.json`; Hyprland keeps a record beside it.
    pub(super) async fn bind(
        self,
        key: Shortcut,
        state: &Path,
    ) -> anyhow::Result<Option<Arc<Portal>>> {
        match self {
            Self::Portal(portal) => Portal::bind(portal, key).await.map(Arc::new).map(Some),
            Self::Gnome => gnome::set(Some(key)).map(|()| None),
            Self::Kde => kde::set(Some(key)).await.map(|()| None),
            Self::Hyprland => hyprland::set(Some(key), state).map(|()| None),
        }
    }
}

pub(super) async fn disable(
    kind: Option<Kind>,
    portal: Option<&Portal>,
    state: &Path,
) -> anyhow::Result<()> {
    match kind {
        Some(Kind::Portal) => {
            if let Some(portal) = portal {
                portal.session.close().await?;
            }
            Ok(())
        }
        Some(Kind::Gnome) => gnome::set(None),
        Some(Kind::Kde) => kde::set(None).await,
        Some(Kind::Hyprland) => hyprland::set(None, state),
        None => Ok(()),
    }
}

pub(super) struct Portal {
    proxy: GlobalShortcuts,
    session: Session<GlobalShortcuts>,
    pub(super) description: String,
}

impl Portal {
    async fn bind(proxy: GlobalShortcuts, key: Shortcut) -> anyhow::Result<Self> {
        let session = proxy.create_session(Default::default()).await?;
        let options = BindShortcutsOptions::default();
        let shortcuts =
            [NewShortcut::new(ID, "New draft").preferred_trigger(key.portal().as_str())];
        let result = async {
            let request = proxy
                .bind_shortcuts(&session, &shortcuts, None, options)
                .await?;
            let response = request.response()?;
            let shortcut = response
                .shortcuts()
                .iter()
                .find(|shortcut| shortcut.id() == ID)
                .context("The desktop did not enable the New draft shortcut")?;
            Ok(shortcut.trigger_description().to_owned())
        }
        .await;
        match result {
            Ok(description) => Ok(Self {
                proxy,
                session,
                description,
            }),
            Err(error) => {
                let _ = session.close().await;
                Err(error)
            }
        }
    }

    pub(super) fn can_configure(&self) -> bool {
        self.proxy.version() >= 2
    }

    pub(super) async fn configure(&self) -> anyhow::Result<()> {
        self.proxy
            .configure_shortcuts(&self.session, None, ConfigureShortcutsOptions::default())
            .await?;
        Ok(())
    }

    pub(super) async fn listen(&self, output: async_channel::Sender<Event>) -> anyhow::Result<()> {
        let session_path: String = serde_json::from_value(serde_json::to_value(&self.session)?)?;
        let activated = self.proxy.receive_activated().await?;
        let changed = self.proxy.receive_shortcuts_changed().await?;
        let closed = self.session.receive_closed().await?;
        pin_mut!(activated, changed, closed);
        loop {
            futures_util::select! {
                event = activated.next().fuse() => {
                    let Some(event) = event else { break };
                    if event.session_handle() == session_path.as_str() && event.shortcut_id() == ID {
                        let token = event.options().get("activation_token")
                            .and_then(|token| <&str>::try_from(token).ok())
                            .map(str::to_owned);
                        let _ = output.try_send(Event::Open(token));
                    }
                }
                event = changed.next().fuse() => {
                    let Some(event) = event else { break };
                    if event.session_handle() == session_path.as_str() {
                        let text = event.shortcuts().iter().find(|shortcut| shortcut.id() == ID)
                            .map_or_else(|| "Unassigned".to_owned(), |shortcut| shortcut.trigger_description().to_owned());
                        let _ = output.try_send(Event::PortalDescription(text));
                    }
                }
                _ = closed.next().fuse() => break,
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn draft_shortcut_prefers_installed_appimage_launcher() {
        let home = tempfile::tempdir().unwrap();
        let image = home.path().join("Downloads/Okilum.AppImage");
        let launcher = okilum_appimage::desktop::launcher(home.path()).unwrap();
        assert_eq!(appimage_executable(image.clone(), Some(home.path())), image);
        std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        std::fs::write(&launcher, "#!/bin/sh\n").unwrap();
        assert_eq!(appimage_executable(image, Some(home.path())), launcher);
    }
}
