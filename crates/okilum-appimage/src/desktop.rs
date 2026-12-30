//! AppImage-only user desktop payload. The shell owns startup/uninstall timing.
//! These explicit-path APIs never register defaults or touch system directories.
use anyhow::{ensure, Context, Result};
use std::os::unix::fs::OpenOptionsExt;
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

const MARKER: &str = "X-Okilum-AppImage=true\n";
const LAUNCHER_NAME: &str = "okilum-desktop-launch";
const ICON: &[u8] = include_bytes!("../../okilum-shell/assets/brand/app-icon-light.svg");

/// Exact files owned by this helper, kept separate from distribution launchers.
pub fn paths(home: &Path) -> Result<(PathBuf, PathBuf)> {
    ensure!(
        home.is_absolute(),
        "Desktop integration needs an absolute home"
    );
    let share = crate::xdg::data_home_for_install(home);
    Ok((
        share.join("applications/okilum-appimage.desktop"),
        share.join("icons/hicolor/scalable/apps/okilum-appimage.svg"),
    ))
}

/// Stable shortcut target. Desktop `Exec` lines name this path, not the image,
/// so moving the image does not leave a dead absolute path in the entry.
pub fn launcher(home: &Path) -> Result<PathBuf> {
    ensure!(
        home.is_absolute(),
        "Desktop integration needs an absolute home"
    );
    Ok(crate::xdg::data_home_for_install(home)
        .join("okilum")
        .join(LAUNCHER_NAME))
}

fn atomic_write(path: &Path, bytes: &[u8], mode: Option<u32>) -> Result<bool> {
    if fs::read(path).is_ok_and(|current| current == bytes)
        && mode.is_none_or(|mode| fs::metadata(path).is_ok_and(|meta| meta.mode() & 0o7777 == mode))
    {
        return Ok(false);
    }
    let parent = path.parent().context("Missing desktop payload parent")?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    if let Some(mode) = mode {
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(mode))?;
    }
    file.as_file().sync_all()?;
    file.persist(path)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(true)
}

// Exec quoting has two layers: desktop-entry string escaping and Exec quoting.
// Leave paths without reserved characters unquoted: xdg-open's generic desktop
// handler (used on Hyprland, Sway, etc.) runs `set -- $(... | last_word)`
// without stripping double quotes, so quoting a normal path passes literal `"`
// characters to `/usr/bin/env` and fails silently with ENOENT (#4134).
fn needs_exec_quotes(value: &str) -> bool {
    value.is_empty()
        || value.chars().any(|ch| {
            ch.is_whitespace()
                || matches!(
                    ch,
                    '"' | '\''
                        | '\\'
                        | '>'
                        | '<'
                        | '~'
                        | '|'
                        | '&'
                        | ';'
                        | '$'
                        | '*'
                        | '?'
                        | '#'
                        | '('
                        | ')'
                        | '`'
                        | '%'
                )
        })
}

pub fn exec_path(image: &Path) -> Result<String> {
    let value = image.to_str().context("AppImage path is not UTF-8")?;
    ensure!(
        !value.chars().any(char::is_control),
        "AppImage path contains controls"
    );
    if !needs_exec_quotes(value) {
        return Ok(value.to_string());
    }
    let mut escaped = String::from("\"");
    for ch in value.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\\\\\"),
            '"' | '`' | '$' => {
                escaped.push_str("\\\\");
                escaped.push(ch);
            }
            '%' => escaped.push_str("%%"),
            _ => escaped.push(ch),
        }
    }
    escaped.push('"');
    Ok(escaped)
}

// Desktop-entry string escaping is applied before the Exec argument grammar.
// Do not execute a desktop file to discover its target.
fn entry_string(value: &str) -> Option<String> {
    let mut result = String::new();
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            result.push(ch);
            continue;
        }
        result.push(match chars.next()? {
            's' => ' ',
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            '\\' => '\\',
            _ => return None,
        });
    }
    Some(result)
}

fn executable(entry: &str) -> Option<PathBuf> {
    let line = entry_string(entry)?;
    let words = shell_words::split(&line).ok()?;
    let mut arguments = words.iter();
    let mut program = arguments.next()?;
    if program == "env" || program == "/usr/bin/env" {
        program = loop {
            let arg = arguments.next()?;
            if arg == "--" || (!arg.starts_with('-') && arg.contains('=')) {
                continue;
            }
            break arg;
        };
    }
    // Only %% is a literal percent. Field codes are not executable path bytes.
    let mut path = String::new();
    let mut chars = program.chars();
    while let Some(ch) = chars.next() {
        if ch == '%' && chars.next()? != '%' {
            return None;
        }
        path.push(ch);
    }
    let path = PathBuf::from(path);
    path.is_absolute().then_some(path)
}

/// An existing visible launcher for these exact bytes owns desktop integration.
/// Gear Lever and AppImageLauncher choose their own names and directories; a
/// folder name or an environment flag alone never establishes that ownership.
pub fn external_launcher(home: &Path, image: &Path) -> Result<Option<PathBuf>> {
    use std::os::unix::fs::MetadataExt;
    let (desktop, _) = paths(home)?;
    let directory = desktop.parent().context("Missing applications directory")?;
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let previous_duplicate = crate::installation::recorded_install(home, image);
    for entry in entries {
        let path = entry?.path();
        if path.extension() != Some(std::ffi::OsStr::new("desktop")) {
            continue;
        }
        // Another installer may atomically replace/remove an unrelated entry
        // while we scan. That race must not prevent our own first launch.
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !metadata.is_file()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.len() > 1_048_576
        {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let mut main = false;
        let mut fields = std::collections::BTreeMap::new();
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') {
                main = line == "[Desktop Entry]";
            } else if main && !line.starts_with('#') {
                if let Some((key, value)) = line.split_once('=') {
                    fields.insert(key.trim(), value.trim());
                }
            }
        }
        if fields.get("Type") != Some(&"Application")
            || fields.get("Hidden") == Some(&"true")
            || fields.get("NoDisplay") == Some(&"true")
            || fields.get("X-Okilum-AppImage") == Some(&"true")
        {
            continue;
        }
        let executable = fields.get("Exec").and_then(|value| executable(value));
        let manager_target = previous_duplicate
            && fields.get("Name") == Some(&"Okilum")
            && fields.get("X-AppImage-Name") == Some(&"Okilum")
            && executable.as_ref().is_some_and(|target| {
                target != image
                    && fields
                        .get("TryExec")
                        .and_then(|value| entry_string(value))
                        .as_deref()
                        == target.to_str()
                    && fs::symlink_metadata(target).is_ok_and(|metadata| {
                        metadata.is_file()
                            && metadata.uid() == unsafe { libc::geteuid() }
                            && metadata.nlink() == 1
                            && metadata.mode() & 0o111 != 0
                    })
            });
        if executable.as_deref() == Some(image) || manager_target {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// Evidence that the exact legacy image belongs to our previous installation.
/// A distribution or user-authored launcher never authorizes deleting its target.
pub(crate) fn points_to(home: &Path, image: &Path) -> Result<bool> {
    let (desktop, _) = paths(home)?;
    let Some(entry) = read_regular(&desktop)? else {
        return Ok(false);
    };
    let Some(script) = read_regular(&launcher(home)?)? else {
        return Ok(false);
    };
    let image = image.to_str().context("AppImage path is not UTF-8")?;
    let chosen = format!("chosen={}", shell_quote(image));
    Ok(has_marker(&entry) && script_lines(&script).any(|line| line == chosen))
}

/// Optional desktop/icon cache refresh; never alters defaults or MIME handlers.
pub fn refresh_caches(home: &Path) {
    let Ok((desktop, icon)) = paths(home) else {
        return;
    };
    if let Some(directory) = desktop.parent() {
        let _ = std::process::Command::new("update-desktop-database")
            .arg(directory)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .env_remove("LD_LIBRARY_PATH")
            .env_remove("LD_PRELOAD")
            .status();
    }
    if let Some(theme) = icon
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .filter(|theme| theme.is_dir())
    {
        let _ = std::process::Command::new("gtk-update-icon-cache")
            .args(["--force", "--ignore-theme-index"])
            .arg(theme)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .env_remove("LD_LIBRARY_PATH")
            .env_remove("LD_PRELOAD")
            .status();
    }
}

/// `mimeinfo.cache` under the applications directory is missing or older than our
/// `.desktop` file, so launchers may not see the current handler until refreshed.
pub fn desktop_mime_cache_stale(home: &Path) -> bool {
    let Ok((desktop, _)) = paths(home) else {
        return false;
    };
    let Ok(desktop_meta) = fs::metadata(&desktop) else {
        return false;
    };
    let Some(applications) = desktop.parent() else {
        return false;
    };
    let cache = applications.join("mimeinfo.cache");
    let Ok(cache_meta) = fs::metadata(&cache) else {
        return true;
    };
    matches!(
        (cache_meta.modified(), desktop_meta.modified()),
        (Ok(cache_mtime), Ok(desktop_mtime)) if cache_mtime < desktop_mtime
    )
}

/// Spawn [`refresh_caches`] on a background thread so startup never blocks on
/// `update-desktop-database` or `gtk-update-icon-cache`.
pub fn refresh_caches_async(home: &Path) {
    let home = home.to_path_buf();
    let _ = std::thread::Builder::new()
        .name("appimage-cache-refresh".into())
        .spawn(move || refresh_caches(&home));
}

/// Publish desktop integration when needed. Cache refresh after install/update
/// is handled by [`enter_managed`] (async when unchanged, synchronous on the
/// handoff path that re-execs the managed install).
pub fn install(home: &Path, image: &Path) -> Result<()> {
    install_if_changed(home, image).map(|_| ())
}

/// Like [`install`], returning `true` when the desktop entry, icon, or legacy
/// desktop payload actually changed and desktop/icon caches should be refreshed.
pub fn install_if_changed(home: &Path, image: &Path) -> Result<bool> {
    ensure!(image.is_absolute(), "AppImage path must be absolute");
    let metadata = fs::symlink_metadata(image)?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.permissions().mode() & 0o111 != 0,
        "AppImage must be an executable regular file owned by you"
    );
    if external_launcher(home, image)?.is_some() {
        // Retire our previous duplicate only. Never rewrite or remove the
        // manager's launcher, icon, executable or update configuration.
        let (desktop, _) = paths(home)?;
        if read_regular(&desktop)?.is_some_and(|text| has_marker(&text)) {
            remove(home)?;
            return Ok(true);
        }
        return Ok(false);
    }
    let (desktop, icon) = paths(home)?;
    let launch = launcher(home)?;
    prepare_replace(&desktop, has_marker)?;
    prepare_replace(&icon, |bytes| bytes == ICON)?;
    prepare_replace(&launch, has_launcher_marker)?;
    // GNOME caches theme roots, not every nested apps directory. Installing a
    // new SVG beneath an existing hicolor tree can leave a valid old cache
    // without this icon. A file icon is immediately usable even before the
    // desktop's theme cache refreshes (or without gtk-update-icon-cache).
    let icon_value = icon.to_str().context("Desktop icon path is not UTF-8")?;
    ensure!(
        !icon_value.chars().any(char::is_control),
        "Desktop icon path contains controls"
    );
    let icon_value = icon_value.replace('\\', "\\\\");
    // GLib validates argv[0] before expanding desktop field codes. The stable
    // launcher path is the fixed executable. It resolves the chosen install
    // when a launcher action is used, so the Exec lines do not embed the
    // image path (#3264 keeps %u, --vault %f and --single-file %f).
    let exec = exec_path(&launch)?;
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=Okilum\nComment=Read and search your Markdown vault\nExec=/usr/bin/env -- {exec} %u\nIcon={icon_value}\nTerminal=false\nCategories=Office;Utility;\nMimeType=text/markdown;x-scheme-handler/okilum;inode/directory;\nActions=OpenVault;OpenSingleFile;NewDraft;\nStartupNotify=true\nStartupWMClass=okilum\n{MARKER}\n[Desktop Action OpenVault]\nName=Open in Okilum as Vault\nExec=/usr/bin/env -- {exec} --vault %f\n\n[Desktop Action OpenSingleFile]\nName=Open in Okilum as Single File\nExec=/usr/bin/env -- {exec} --single-file %f\n\n[Desktop Action NewDraft]\nName=New draft\nExec=/usr/bin/env -- {exec} --new-draft\n"
    );
    let script = launcher_script(home, image)?;
    // Icon and launcher first, so a published entry can always exec its target.
    let icon_changed = atomic_write(&icon, ICON, None)?;
    let _launch_changed = atomic_write(&launch, script.as_bytes(), Some(0o755))?;
    let desktop_changed = atomic_write(&desktop, entry.as_bytes(), None)?;
    let legacy_changed = retire_legacy(home)?;
    Ok(icon_changed || desktop_changed || legacy_changed)
}

/// Remove only this helper's payload, even when the original AppImage was moved.
/// The shell calls this after its existing uninstall safety/confirmation checks.
pub fn remove(home: &Path) -> Result<()> {
    let (desktop, icon) = paths(home)?;
    remove_owned(&desktop, has_marker)?;
    remove_owned(&icon, |bytes| bytes == ICON)?;
    remove_owned(&launcher(home)?, has_launcher_marker)?;
    let _ = retire_legacy(home)?;
    Ok(())
}

fn shell_quote(value: &str) -> String {
    let mut quoted = String::from("'");
    for ch in value.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

fn launcher_script(home: &Path, image: &Path) -> Result<String> {
    let chosen = image.to_str().context("AppImage path is not UTF-8")?;
    ensure!(
        !chosen.chars().any(char::is_control),
        "AppImage path contains controls"
    );
    let managed_path = crate::installation::paths(home)?.0;
    let managed = managed_path
        .to_str()
        .context("Managed AppImage path is not UTF-8")?;
    ensure!(
        !managed.chars().any(char::is_control),
        "Managed AppImage path contains controls"
    );
    let managed_launcher_path = crate::recovery::launcher_path(&managed_path);
    let managed_launcher = managed_launcher_path
        .to_str()
        .context("Managed AppImage launcher path is not UTF-8")?;
    ensure!(
        !managed_launcher.chars().any(char::is_control),
        "Managed AppImage launcher path contains controls"
    );
    let recovery_body = crate::recovery::launcher_body();
    // Prefer the recorded image while it is still executable (with interrupted-
    // update recovery); if it is the managed install or moved away, route
    // through okilum-launch when present, falling back to the managed image.
    Ok(format!(
        "#!/bin/sh\n# {marker}set -eu\nchosen={chosen}\nmanaged={managed}\nmanaged_launcher={managed_launcher}\nif [ \"$chosen\" = \"$managed\" ] && [ -x \"$managed_launcher\" ]; then exec \"$managed_launcher\" \"$@\"; fi\nif [ -x \"$chosen\" ]; then\n    target=$chosen\nelif [ -x \"$managed_launcher\" ]; then\n    exec \"$managed_launcher\" \"$@\"\nelif [ -x \"$managed\" ]; then\n    exec \"$managed\" \"$@\"\nelse\n    exit 127\nfi\n{recovery_body}",
        marker = MARKER,
        chosen = shell_quote(chosen),
        managed = shell_quote(managed),
        managed_launcher = shell_quote(managed_launcher),
    ))
}

fn has_marker(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok_and(|text| text.lines().any(|line| line == MARKER.trim()))
}

fn has_launcher_marker(bytes: &[u8]) -> bool {
    let comment = format!("# {}", MARKER.trim());
    script_lines(bytes).any(|line| line == comment)
}

fn script_lines(bytes: &[u8]) -> impl Iterator<Item = &str> {
    std::str::from_utf8(bytes)
        .unwrap_or("")
        .lines()
        .map(str::trim)
}

/// Owned regular file, read without following a symlink. `Ok(None)` when the
/// path is missing, a symlink, or not owned by this user.
fn read_regular(path: &Path) -> Result<Option<Vec<u8>>> {
    let meta = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(meta) => meta,
    };
    if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } {
        return Ok(None);
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let mut bytes = Vec::new();
    file.take(1_048_576).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

fn prepare_replace(path: &Path, owned: impl Fn(&[u8]) -> bool) -> Result<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
        Ok(meta) => {
            ensure!(
                meta.is_file() && meta.uid() == unsafe { libc::geteuid() },
                "Refusing to replace {}",
                path.display()
            );
        }
    }
    let bytes = read_regular(path)?.context("Missing desktop payload")?;
    ensure!(
        owned(&bytes),
        "Refusing to replace unowned {}",
        path.display()
    );
    Ok(())
}

fn remove_owned(path: &Path, owned: impl Fn(&[u8]) -> bool) -> Result<()> {
    if fs::symlink_metadata(path).is_err() {
        return Ok(());
    }
    prepare_replace(path, owned)?;
    fs::remove_file(path)?;
    Ok(())
}

/// Drop a previous copy under `~/.local/share` only when it is still our
/// regular file. Symlinks and foreign bytes stay where they are.
fn retire_legacy(home: &Path) -> Result<bool> {
    let active = crate::xdg::data_home(home);
    let legacy = crate::xdg::default_data_home(home);
    if active == legacy {
        return Ok(false);
    }
    let (desktop, icon) = paths(home)?;
    let desktop_removed = remove_if_verified(
        &legacy.join("applications/okilum-appimage.desktop"),
        &desktop,
        has_marker,
    )?;
    let icon_removed = remove_if_verified(
        &legacy.join("icons/hicolor/scalable/apps/okilum-appimage.svg"),
        &icon,
        |bytes| bytes == ICON,
    )?;
    let _launcher_removed = remove_if_verified(
        &legacy.join("okilum").join(LAUNCHER_NAME),
        &launcher(home)?,
        has_launcher_marker,
    )?;
    Ok(desktop_removed || icon_removed)
}

fn remove_if_verified(path: &Path, active: &Path, owned: impl Fn(&[u8]) -> bool) -> Result<bool> {
    // Equal filenames in the same directory may have different paths through
    // symlinked roots (or through a shared applications or icon directory).
    let active_parent = active.parent().context("Missing active payload parent")?;
    let legacy_parent = path.parent().context("Missing legacy payload parent")?;
    if let (Ok(active), Ok(legacy)) = (fs::metadata(active_parent), fs::metadata(legacy_parent)) {
        if (active.dev(), active.ino()) == (legacy.dev(), legacy.ino()) {
            return Ok(false);
        }
    }
    match read_regular(path)? {
        Some(bytes) if owned(&bytes) => {
            fs::remove_file(path)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn gio_icon_is_the_installed_file_without_theme_lookup() {
        let sandbox = tempfile::tempdir().unwrap();
        let home = sandbox.path().join("home space $percent% back\\slash");
        fs::create_dir(&home).unwrap();
        let image = home.join("Okilum.AppImage");
        fs::write(&image, b"not executed").unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o755)).unwrap();
        install(&home, &image).unwrap();
        let (desktop, icon) = paths(&home).unwrap();
        let result = std::process::Command::new("python3")
            .args(["-c", r#"import ctypes, sys
gio = ctypes.CDLL('libgio-2.0.so.0')
obj = ctypes.CDLL('libgobject-2.0.so.0')
gio.g_desktop_app_info_new_from_filename.argtypes = [ctypes.c_char_p]
gio.g_desktop_app_info_new_from_filename.restype = ctypes.c_void_p
gio.g_app_info_get_icon.argtypes = [ctypes.c_void_p]
gio.g_app_info_get_icon.restype = ctypes.c_void_p
gio.g_file_icon_get_type.restype = ctypes.c_size_t
obj.g_type_check_instance_is_a.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
obj.g_type_check_instance_is_a.restype = ctypes.c_int
gio.g_file_icon_get_file.argtypes = [ctypes.c_void_p]
gio.g_file_icon_get_file.restype = ctypes.c_void_p
gio.g_file_get_path.argtypes = [ctypes.c_void_p]
gio.g_file_get_path.restype = ctypes.c_char_p
app = gio.g_desktop_app_info_new_from_filename(sys.argv[1].encode())
assert app, 'GLib rejected the desktop entry'
icon = gio.g_app_info_get_icon(app)
assert obj.g_type_check_instance_is_a(icon, gio.g_file_icon_get_type()), 'Icon still needs theme-cache lookup'
assert gio.g_file_get_path(gio.g_file_icon_get_file(icon)) == sys.argv[2].encode(), 'Icon path changed'
"#])
            .arg(desktop)
            .arg(icon)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    #[test]
    fn manager_detection_requires_the_visible_main_entry_and_exact_executable() {
        let home = tempfile::tempdir().unwrap();
        let image = home.path().join("Programs/Okilum % image.AppImage");
        fs::create_dir_all(image.parent().unwrap()).unwrap();
        fs::write(&image, b"image").unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o755)).unwrap();
        let (desktop, _) = paths(home.path()).unwrap();
        fs::create_dir_all(desktop.parent().unwrap()).unwrap();
        let manager = desktop.with_file_name("gearlever_okilum.desktop");
        let command = format!(
            "/usr/bin/env DESKTOPINTEGRATION=1 -- {} %u",
            exec_path(&image).unwrap()
        );
        for extra in [
            "",
            "Hidden=true\n",
            "NoDisplay=true\n",
            "X-Okilum-AppImage=true\n",
        ] {
            fs::write(&manager, format!("[Desktop Entry]\nType=Application\nName=Okilum\nExec={command}\n{extra}[Desktop Action Other]\nExec=/unrelated\n")).unwrap();
            assert_eq!(
                external_launcher(home.path(), &image).unwrap().is_some(),
                extra.is_empty()
            );
        }
        for entry in [
            "[Desktop Entry]\nType=Application\nName=Okilum\nExec=/unrelated %u\n".to_string(),
            format!("[Desktop Entry]\nType=Application\nName=Okilum\nTryExec={}\nExec=/unrelated\n", image.display()),
            format!("[Desktop Entry]\nType=Application\nName=Other\nExec=/unrelated\n[Desktop Action Okilum]\nExec={command}\n"),
        ] {
            fs::write(&manager, entry).unwrap();
            assert!(external_launcher(home.path(), &image).unwrap().is_none());
        }
        // A pathname convention does not establish manager ownership.
        install(home.path(), &image).unwrap();
        assert!(desktop.exists());
    }

    #[test]
    fn adopting_external_integration_retires_only_our_old_duplicate() {
        let home = tempfile::tempdir().unwrap();
        let image = home.path().join("Okilum.AppImage");
        fs::write(&image, b"image").unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o755)).unwrap();
        install(home.path(), &image).unwrap();
        let (desktop, icon) = paths(home.path()).unwrap();
        let manager = desktop.with_file_name("gearlever_okilum.desktop");
        let entry = format!(
            "[Desktop Entry]\nType=Application\nName=Okilum\nExec={} %u\nIcon=/manager/icon.svg\n",
            exec_path(&image).unwrap()
        );
        fs::write(&manager, &entry).unwrap();
        install(home.path(), &image).unwrap();
        assert!(!desktop.exists() && !icon.exists());
        assert_eq!(fs::read_to_string(manager).unwrap(), entry);
        assert_eq!(fs::read(image).unwrap(), b"image");
    }

    #[test]
    fn install_move_remove_preserves_other_launchers() {
        let home = tempfile::tempdir().unwrap();
        let first = home.path().join("first $image%.AppImage");
        fs::write(&first, b"original image").unwrap();
        fs::set_permissions(&first, fs::Permissions::from_mode(0o755)).unwrap();
        let (desktop, icon) = paths(home.path()).unwrap();
        fs::create_dir_all(desktop.parent().unwrap()).unwrap();
        let peer = desktop.parent().unwrap().join("okilum.desktop");
        fs::write(&peer, b"distribution launcher").unwrap();
        install(home.path(), &first).unwrap();
        let initial = fs::read_to_string(&desktop).unwrap();
        let launch = launcher(home.path()).unwrap();
        assert_eq!(
            initial
                .matches(&launch.to_string_lossy().to_string())
                .count(),
            4
        );
        assert!(
            initial.contains("%u")
                && initial.contains("--vault %f")
                && initial.contains("--single-file %f")
        );
        assert!(!initial.contains("first "));
        let script = fs::read_to_string(&launch).unwrap();
        assert!(script.contains("first $image%.AppImage"));
        assert_eq!(fs::read(&icon).unwrap(), ICON);
        install(home.path(), &first).unwrap();
        assert_eq!(initial, fs::read_to_string(&desktop).unwrap());
        let moved = home.path().join("moved image.AppImage");
        fs::rename(&first, &moved).unwrap();
        install(home.path(), &moved).unwrap();
        assert_eq!(initial, fs::read_to_string(&desktop).unwrap());
        let refreshed = fs::read_to_string(&launch).unwrap();
        assert!(refreshed.contains("moved image.AppImage"));
        assert!(!refreshed.contains("first "));
        remove(home.path()).unwrap();
        remove(home.path()).unwrap();
        assert!(!desktop.exists() && !icon.exists());
        assert_eq!(fs::read(peer).unwrap(), b"distribution launcher");
    }

    // Use the real desktop-entry parser and launcher, not our own encoder as
    // the oracle. This runs only a disposable script in the hosted Linux gate.
    #[test]
    fn gio_launch_preserves_literal_executable_path() {
        if crate::tests::run_in_child(
            "desktop::tests::gio_launch_preserves_literal_executable_path",
        ) {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let image = home.path().join("space \\\"`$HOME; & %.AppImage");
        let receipt = home.path().join("launched");
        fs::write(
            &image,
            b"#!/bin/sh\nprintf '%s\\n' \"$0\" \"$#\" > \"$OKILUM_DESKTOP_PROBE\"\n",
        )
        .unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o755)).unwrap();
        install(home.path(), &image).unwrap();
        let (desktop, _) = paths(home.path()).unwrap();
        let result = std::process::Command::new("python3")
            .args([
                "-c",
                r#"import ctypes, sys, time
from pathlib import Path
gio = ctypes.CDLL('libgio-2.0.so.0')
gio.g_desktop_app_info_new_from_filename.argtypes = [ctypes.c_char_p]
gio.g_desktop_app_info_new_from_filename.restype = ctypes.c_void_p
gio.g_app_info_launch.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)]
gio.g_app_info_launch.restype = ctypes.c_int
app = gio.g_desktop_app_info_new_from_filename(sys.argv[1].encode())
assert app, 'GLib rejected the generated desktop entry'
error = ctypes.c_void_p()
assert gio.g_app_info_launch(app, None, None, ctypes.byref(error)), 'GIO launch failed'
receipt = Path(sys.argv[2])
deadline = time.monotonic() + 5
while not receipt.exists() and time.monotonic() < deadline:
    time.sleep(0.02)
assert receipt.read_text().splitlines() == [sys.argv[3], '0'], 'Executable path or argument count changed'
"#,
            ])
            .arg(desktop)
            .arg(&receipt)
            .arg(&image)
            .env("OKILUM_DESKTOP_PROBE", &receipt)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "GIO desktop launch: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    /// GLib parses the shipped action and expands its selected-file argument.
    /// The disposable executable records argv, so shell injection/path splitting
    /// cannot masquerade as a successful open.
    #[test]
    fn gio_folder_open_and_action_preserve_selected_path() {
        if crate::tests::run_in_child(
            "desktop::tests::gio_folder_open_and_action_preserve_selected_path",
        ) {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let image = home.path().join("Okilum $ percent%.AppImage");
        let folder = home.path().join("Vault space Заметки % #");
        fs::create_dir(&folder).unwrap();
        let note = folder.join("note space %.md");
        fs::write(&note, "# Note\n").unwrap();
        fs::write(
            &image,
            b"#!/bin/sh\nprintf '%s\\n' \"$#\" \"$@\" > \"$OKILUM_DESKTOP_PROBE\"\n",
        )
        .unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o755)).unwrap();
        install(home.path(), &image).unwrap();
        let (desktop, icon) = paths(home.path()).unwrap();
        let receipt = home.path().join("launched");
        let result = std::process::Command::new("python3")
            .args(["-c", r#"import configparser, ctypes, sys, time
from pathlib import Path
from urllib.parse import unquote, urlparse
entry, receipt, folder, note = map(Path, sys.argv[1:])
gio = ctypes.CDLL('libgio-2.0.so.0')
glib = ctypes.CDLL('libglib-2.0.so.0')
gio.g_desktop_app_info_new_from_filename.argtypes = [ctypes.c_char_p]
gio.g_desktop_app_info_new_from_filename.restype = ctypes.c_void_p
gio.g_file_new_for_path.argtypes = [ctypes.c_char_p]
gio.g_file_new_for_path.restype = ctypes.c_void_p
glib.g_list_append.argtypes = [ctypes.c_void_p, ctypes.c_void_p]
glib.g_list_append.restype = ctypes.c_void_p
gio.g_app_info_launch.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)]
gio.g_app_info_launch.restype = ctypes.c_int
config = configparser.ConfigParser(interpolation=None)
config.optionxform = str
config.read(entry)
assert 'inode/directory;' in config['Desktop Entry']['MimeType']
assert config['Desktop Entry']['Actions'] == 'OpenVault;OpenSingleFile;NewDraft;'
assert config['Desktop Action OpenVault']['Name'] == 'Open in Okilum as Vault'
assert config['Desktop Action NewDraft']['Name'] == 'New draft'
assert config['Desktop Action OpenSingleFile']['Name'] == 'Open in Okilum as Single File'
cases = [
    (None, folder, None),
    ('Desktop Action OpenVault', folder, ['2', '--vault', str(folder)]),
    ('Desktop Action OpenSingleFile', note, ['2', '--single-file', str(note)]),
    ('Desktop Action NewDraft', None, ['1', '--new-draft']),
]
for section, target, expected in cases:
    selected = glib.g_list_append(None, gio.g_file_new_for_path(str(target).encode())) if target else None
    launcher = entry
    if section:
        copy = configparser.ConfigParser(interpolation=None)
        copy.optionxform = str
        copy.read(entry)
        copy['Desktop Entry']['Exec'] = copy[section]['Exec']
        launcher = entry.with_name('action-test.desktop')
        with launcher.open('w') as stream: copy.write(stream, space_around_delimiters=False)
    app = gio.g_desktop_app_info_new_from_filename(str(launcher).encode())
    assert app, 'GLib rejected desktop entry'
    error = ctypes.c_void_p()
    assert gio.g_app_info_launch(app, selected, None, ctypes.byref(error)), 'GLib launch failed'
    deadline = time.monotonic() + 5
    need = len(expected) if expected else 2
    while (not receipt.exists() or len(receipt.read_text().splitlines()) < need) and time.monotonic() < deadline:
        time.sleep(.02)
    args = receipt.read_text().splitlines()
    if expected:
        assert args == expected, args
    else:
        assert args[0] == '1', args
        path = unquote(urlparse(args[1]).path) if args[1].startswith('file:') else args[1]
        assert path == str(target), args
    receipt.unlink()
"#])
            .arg(&desktop).arg(&receipt).arg(&folder).arg(&note)
            .env("OKILUM_DESKTOP_PROBE", &receipt).output().unwrap();
        assert!(
            result.status.success(),
            "GIO folder/action: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        remove(home.path()).unwrap();
        assert!(!desktop.exists() && !icon.exists());
        assert!(folder.is_dir());
    }

    #[test]
    fn refuses_unowned_entry_and_invalid_exec() {
        let home = tempfile::tempdir().unwrap();
        let (desktop, _) = paths(home.path()).unwrap();
        fs::create_dir_all(desktop.parent().unwrap()).unwrap();
        fs::write(&desktop, b"custom launcher").unwrap();
        assert!(remove(home.path()).is_err());
        assert_eq!(fs::read(&desktop).unwrap(), b"custom launcher");
        assert!(exec_path(Path::new("/tmp/bad\nimage")).is_err());
        assert!(paths(Path::new("relative")).is_err());
        assert_eq!(
            exec_path(Path::new(
                "/home/user/.local/share/okilum/okilum-desktop-launch"
            ))
            .unwrap(),
            "/home/user/.local/share/okilum/okilum-desktop-launch"
        );
        assert_eq!(
            exec_path(Path::new("/tmp/a\\b\"`$%.AppImage")).unwrap(),
            "\"/tmp/a\\\\\\\\b\\\\\"\\\\`\\\\$%%.AppImage\""
        );
    }

    #[test]
    fn xdg_open_generic_dispatches_okilum_scheme_url() {
        if crate::tests::run_in_child(
            "desktop::tests::xdg_open_generic_dispatches_okilum_scheme_url",
        ) {
            return;
        }
        // Reproduce #4134: on generic desktops (Hyprland/Sway/X-Generic),
        // xdg-open splits Exec with shell word splitting without unquoting.
        // A quoted launcher path fails with `env: '"..."': No such file`.
        let home = tempfile::tempdir().unwrap();
        let image = home.path().join("Okilum.AppImage");
        let receipt = home.path().join("launched-url");
        fs::write(
            &image,
            b"#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$OKILUM_DESKTOP_PROBE\"\n",
        )
        .unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o755)).unwrap();
        install(home.path(), &image).unwrap();
        let (desktop, _) = paths(home.path()).unwrap();
        let entry = fs::read_to_string(&desktop).unwrap();
        let launch = launcher(home.path()).unwrap();
        assert!(
            entry.contains(&format!("Exec=/usr/bin/env -- {} %u\n", launch.display())),
            "normal launcher path must be unquoted in Exec= for xdg-open generic: {entry}"
        );
        // Simulate xdg-open's search_desktop_file: `set -- $(... | last_word)`
        // and `env "$command" "$@"`.
        let url = "okilum://note/test-4134";
        let status = std::process::Command::new("/bin/sh")
            .args([
                "-eu",
                "-c",
                r#"
file="$1"
url="$2"
exec_line=$(sed -n '/^\[Desktop Entry\]/,/^\[/{s/^Exec=//p}' "$file" | head -n 1)
read -r cmd rest <<EOF
$exec_line
EOF
set -- $rest
args=$#
while [ "$args" -gt 0 ]; do
    case "$1" in
        %u|%U) shift; set -- "$@" "$url" ;;
        *) arg="$1"; shift; set -- "$@" "$arg" ;;
    esac
    args=$((args - 1))
done
env "$cmd" "$@"
"#,
                "xdg-open-sim",
            ])
            .arg(&desktop)
            .arg(url)
            .env("OKILUM_DESKTOP_PROBE", &receipt)
            .status()
            .unwrap();
        assert!(
            status.success(),
            "xdg-open generic Exec dispatch failed: {status}"
        );
        assert_eq!(
            fs::read_to_string(&receipt).unwrap().trim(),
            url,
            "okilum:// URL must reach the launcher intact"
        );
    }

    #[test]
    fn xdg_data_home_receives_payload_and_retires_only_owned_defaults() {
        const NAME: &str =
            "desktop::tests::xdg_data_home_receives_payload_and_retires_only_owned_defaults";
        let Ok(case) = std::env::var("OKILUM_XDG_TEST_CASE") else {
            let sandbox = tempfile::tempdir().unwrap();
            let home = sandbox.path().join("home");
            let data = sandbox.path().join("xdg");
            for (case, root) in [
                ("custom", data.as_path()),
                ("relative", Path::new("relative/data")),
                ("empty", Path::new("")),
            ] {
                crate::xdg::in_test_process(NAME, case, &home, root);
            }
            return;
        };
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let data = PathBuf::from(std::env::var_os("XDG_DATA_HOME").unwrap());
        let legacy = home.join(".local/share");
        let legacy_desktop = legacy.join("applications/okilum-appimage.desktop");
        if case != "custom" {
            assert_eq!(paths(&home).unwrap().0, legacy_desktop);
            return;
        }
        let image = home.join("Okilum.AppImage");
        fs::create_dir_all(&home).unwrap();
        fs::write(&image, b"image").unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o755)).unwrap();
        let legacy_icon = legacy.join("icons/hicolor/scalable/apps/okilum-appimage.svg");
        fs::create_dir_all(legacy_desktop.parent().unwrap()).unwrap();
        fs::create_dir_all(legacy_icon.parent().unwrap()).unwrap();
        fs::write(&legacy_desktop, format!("[Desktop Entry]\n{MARKER}")).unwrap();
        let foreign = legacy.join("applications/foreign.desktop");
        fs::write(&foreign, b"keep me").unwrap();
        let foreign_icon = legacy_icon.with_extension("foreign");
        fs::write(&foreign_icon, ICON).unwrap();
        std::os::unix::fs::symlink(&foreign_icon, &legacy_icon).unwrap();

        let (desktop, icon) = paths(&home).unwrap();
        assert_eq!(desktop, data.join("applications/okilum-appimage.desktop"));
        install(&home, &image).unwrap();
        assert!(desktop.is_file() && icon.is_file() && launcher(&home).unwrap().is_file());
        assert!(!legacy_desktop.exists());
        assert!(legacy_icon.is_symlink());
        assert_eq!(fs::read(&foreign).unwrap(), b"keep me");
        assert_eq!(fs::read(&foreign_icon).unwrap(), ICON);
        remove(&home).unwrap();
        assert!(!desktop.exists());
    }

    #[test]
    fn xdg_data_home_alias_preserves_the_active_desktop_payload() {
        const NAME: &str =
            "desktop::tests::xdg_data_home_alias_preserves_the_active_desktop_payload";
        if std::env::var_os("OKILUM_XDG_TEST_CASE").is_none() {
            let sandbox = tempfile::tempdir().unwrap();
            crate::xdg::in_test_process(
                NAME,
                "alias",
                &sandbox.path().join("home"),
                &sandbox.path().join("xdg"),
            );
            return;
        }
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let data = crate::xdg::data_home(&home);
        fs::create_dir_all(home.join(".local")).unwrap();
        fs::create_dir(&data).unwrap();
        std::os::unix::fs::symlink(&data, home.join(".local/share")).unwrap();
        let image = home.join("Okilum.AppImage");
        fs::write(&image, b"image").unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o755)).unwrap();

        install(&home, &image).unwrap();
        let (desktop, icon) = paths(&home).unwrap();
        let launch = launcher(&home).unwrap();
        assert!(desktop.is_file() && icon.is_file() && launch.is_file());
        assert_eq!(fs::metadata(&launch).unwrap().mode() & 0o777, 0o755);
        remove(&home).unwrap();
        assert!(!desktop.exists() && !icon.exists() && !launch.exists());
    }

    #[test]
    fn stable_launcher_survives_a_move_and_falls_back_to_the_managed_install() {
        if crate::tests::run_in_child(
            "desktop::tests::stable_launcher_survives_a_move_and_falls_back_to_the_managed_install",
        ) {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let chosen = home.path().join("download $image.AppImage");
        let receipt = home.path().join("launched");
        fs::write(
            &chosen,
            b"#!/bin/sh\nprintf '%s\\n' \"$0\" \"$@\" > \"$OKILUM_DESKTOP_PROBE\"\n",
        )
        .unwrap();
        fs::set_permissions(&chosen, fs::Permissions::from_mode(0o755)).unwrap();
        install(home.path(), &chosen).unwrap();
        let (desktop, _) = paths(home.path()).unwrap();
        let launch = launcher(home.path()).unwrap();
        let entry = fs::read_to_string(&desktop).unwrap();
        assert!(!entry.contains("download"));
        assert_eq!(
            entry.matches(&launch.to_string_lossy().to_string()).count(),
            4
        );
        let managed = crate::installation::paths(home.path()).unwrap().0;
        fs::create_dir_all(managed.parent().unwrap()).unwrap();
        fs::copy(&chosen, &managed).unwrap();
        fs::set_permissions(&managed, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_file(&chosen).unwrap();
        let status = std::process::Command::new(&launch)
            .args(["--vault", "Vault space"])
            .env("OKILUM_DESKTOP_PROBE", &receipt)
            .status()
            .unwrap();
        assert!(status.success(), "{status}");
        assert_eq!(
            fs::read_to_string(&receipt).unwrap(),
            format!("{}\n--vault\nVault space\n", managed.display())
        );
    }

    #[test]
    fn install_if_changed_detects_initial_write_repeat_and_updates() {
        let home = tempfile::tempdir().unwrap();
        let image = home.path().join("Okilum.AppImage");
        fs::write(&image, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(
            install_if_changed(home.path(), &image).unwrap(),
            "first install must report changed"
        );
        assert!(
            !install_if_changed(home.path(), &image).unwrap(),
            "unchanged repeat must report false"
        );

        let (desktop, icon) = paths(home.path()).unwrap();
        fs::remove_file(&icon).unwrap();
        assert!(
            install_if_changed(home.path(), &image).unwrap(),
            "restoring missing icon must report changed"
        );
        assert!(!install_if_changed(home.path(), &image).unwrap());

        let mut content = fs::read_to_string(&desktop).unwrap();
        content.push_str("# outdated entry\n");
        fs::write(&desktop, content).unwrap();
        assert!(
            install_if_changed(home.path(), &image).unwrap(),
            "updating desktop entry must report changed"
        );
        assert!(!install_if_changed(home.path(), &image).unwrap());
    }

    #[test]
    fn desktop_mime_cache_stale_detects_missing_and_older_cache() {
        use std::time::Duration;
        let home = tempfile::tempdir().unwrap();
        let image = home.path().join("Okilum.AppImage");
        fs::write(&image, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o755)).unwrap();
        install(home.path(), &image).unwrap();
        let (desktop, _) = paths(home.path()).unwrap();
        let cache = desktop.parent().unwrap().join("mimeinfo.cache");
        assert!(desktop_mime_cache_stale(home.path()));
        fs::write(&cache, b"cache").unwrap();
        assert!(!desktop_mime_cache_stale(home.path()));
        std::thread::sleep(Duration::from_millis(1100));
        fs::write(&desktop, fs::read(&desktop).unwrap()).unwrap();
        assert!(desktop_mime_cache_stale(home.path()));
    }
}
