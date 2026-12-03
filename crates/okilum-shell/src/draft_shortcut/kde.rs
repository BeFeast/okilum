use super::*;
use anyhow::{Context as _, ensure};
use std::fs;

const DESKTOP_ID: &str = "com.befeast.Okilum.NewDraft.desktop";
const OWNED: &str = "X-Okilum-Managed-Draft-Shortcut=true";
const ACTION: &str = "_launch";

pub(super) async fn set(shortcut: Option<Shortcut>) -> anyhow::Result<()> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("User data folder is unavailable")?;
    let path = okilum_appimage::xdg::data_home(&home)
        .join("kglobalaccel")
        .join(DESKTOP_ID);
    let existing = match fs::read_to_string(&path) {
        Ok(entry) => {
            ensure!(
                entry.lines().any(|line| line == OWNED),
                "The Okilum shortcut file is already in use"
            );
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
    };
    if !existing && shortcut.is_none() {
        return Ok(());
    }
    let connection = zbus::Connection::session().await?;
    let proxy = zbus::Proxy::new(
        &connection,
        "org.kde.kglobalaccel",
        "/kglobalaccel",
        "org.kde.KGlobalAccel",
    )
    .await?;
    let Some(shortcut) = shortcut else {
        let _: bool = proxy.call("unregister", &(DESKTOP_ID, ACTION)).await?;
        fs::remove_file(path)?;
        return Ok(());
    };

    let key = shortcut.kde();
    let sequence = (vec![key],);
    let available = match proxy
        .call::<_, _, bool>("globalShortcutAvailable", &(&sequence, DESKTOP_ID))
        .await
    {
        Ok(available) => available,
        Err(zbus::Error::MethodError(name, _, _))
            if name.as_str() == "org.freedesktop.DBus.Error.UnknownMethod" =>
        {
            proxy
                .call("isGlobalShortcutAvailable", &(key, DESKTOP_ID))
                .await?
        }
        Err(error) => return Err(error.into()),
    };
    ensure!(available, "Another KDE shortcut uses this combination");

    if !existing {
        let executable = super::linux::executable()?;
        let executable = okilum_appimage::desktop::exec_path(Path::new(&executable))?;
        let desktop = format!(
            "[Desktop Entry]\nType=Application\nName=Okilum: New draft\nExec={executable} --new-draft\nIcon=okilum\nNoDisplay=true\nStartupNotify=true\n{OWNED}\n"
        );
        let parent = path
            .parent()
            .context("KDE shortcut file has no parent folder")?;
        fs::create_dir_all(parent)?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        use std::io::Write as _;
        temp.write_all(desktop.as_bytes())?;
        temp.persist_noclobber(&path)?;
    }

    let result = bind(&proxy, key, sequence).await;
    if result.is_err() && !existing {
        let _: Result<bool, _> = proxy.call("unregister", &(DESKTOP_ID, ACTION)).await;
        fs::remove_file(path)?;
    }
    result
}

async fn bind(proxy: &zbus::Proxy<'_>, key: i32, sequence: (Vec<i32>,)) -> anyhow::Result<()> {
    let action = vec![DESKTOP_ID, ACTION, "Okilum", "New draft"];
    let _: () = proxy.call("doRegister", &(&action,)).await?;
    // NoAutoloading updates this desktop service's existing registration. Its
    // presence and launching are owned by the service, not this D-Bus client.
    let flags = 4_u32;
    let accepted = match proxy
        .call::<_, _, Vec<(Vec<i32>,)>>("setShortcutKeys", &(&action, vec![sequence], flags))
        .await
    {
        Ok(keys) => keys.iter().any(|(keys,)| keys.first() == Some(&key)),
        Err(zbus::Error::MethodError(name, _, _))
            if name.as_str() == "org.freedesktop.DBus.Error.UnknownMethod" =>
        {
            let keys: Vec<i32> = proxy
                .call("setShortcut", &(&action, vec![key], flags))
                .await?;
            keys.contains(&key)
        }
        Err(error) => return Err(error.into()),
    };
    ensure!(accepted, "KDE did not accept this shortcut");
    Ok(())
}
