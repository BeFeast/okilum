//! KDE global shortcut service binding for the New draft shortcut (#3473,
//! moved from the app crate's `draft_shortcut::kde`, #3241).
use crate::draft_shortcut_keys::Shortcut;
use crate::draft_shortcut_launcher::executable;
use anyhow::{ensure, Context as _};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

const DESKTOP_ID: &str = "com.befeast.Okilum.NewDraft.desktop";
const OWNED: &str = "X-Okilum-Managed-Draft-Shortcut=true";
const ACTION: &str = "_launch";

pub fn desktop_path() -> anyhow::Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("User data folder is unavailable")?;
    Ok(okilum_appimage::xdg::data_home(&home)
        .join("kglobalaccel")
        .join(DESKTOP_ID))
}

fn read_desktop(path: &Path) -> anyhow::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(entry) => {
            ensure!(
                entry.lines().any(|line| line == OWNED),
                "The Okilum shortcut file is already in use"
            );
            Ok(Some(entry))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub fn refresh() -> anyhow::Result<()> {
    let path = desktop_path()?;
    if let Some(entry) = read_desktop(&path)? {
        write_desktop(&path, Some(&entry), &executable()?)?;
    }
    Ok(())
}

pub async fn set(shortcut: Option<Shortcut>) -> anyhow::Result<()> {
    let path = desktop_path()?;
    let existing = read_desktop(&path)?.is_some();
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

    let entry = read_desktop(&path)?;
    write_desktop(&path, entry.as_deref(), &executable()?)?;

    let result = bind(&proxy, key, sequence).await;
    if result.is_err() && entry.is_none() {
        let _: Result<bool, _> = proxy.call("unregister", &(DESKTOP_ID, ACTION)).await;
        fs::remove_file(path)?;
    }
    result
}

/// Removes the owned binding; the file it removed, if there was one.
pub async fn remove() -> anyhow::Result<Option<PathBuf>> {
    let path = desktop_path()?;
    let owned = read_desktop(&path)?.is_some();
    set(None).await?; // A no-op without the owned file.
    Ok(owned.then_some(path))
}

fn write_desktop(path: &Path, existing: Option<&str>, executable: &str) -> anyhow::Result<()> {
    let executable = okilum_appimage::desktop::exec_path(Path::new(executable))?;
    let exec = format!("Exec={executable} --new-draft");
    if existing.is_some_and(|entry| entry.lines().any(|line| line == exec)) {
        return Ok(());
    }
    let desktop = format!(
        "[Desktop Entry]\nType=Application\nName=Okilum: New draft\n{exec}\nIcon=okilum\nNoDisplay=true\nStartupNotify=true\n{OWNED}\n"
    );
    let parent = path
        .parent()
        .context("KDE shortcut file has no parent folder")?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(desktop.as_bytes())?;
    if let Some(previous) = existing {
        ensure!(
            read_desktop(path)?.as_deref() == Some(previous),
            "The Okilum shortcut file changed while updating it"
        );
        temp.persist(path)?;
    } else {
        temp.persist_noclobber(path)?;
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_shortcut_updates_kde_desktop_exec_on_edit() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(DESKTOP_ID);
        write_desktop(&path, None, "/old location/okilum").unwrap();
        let before = fs::read_to_string(&path).unwrap();
        assert!(before.lines().any(|line| line == OWNED));
        assert!(before.contains(r#"Exec="/old location/okilum" --new-draft"#));
        write_desktop(&path, Some(&before), "/new location/okilum").unwrap();
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            before.replace("/old location/okilum", "/new location/okilum")
        );
    }
}
