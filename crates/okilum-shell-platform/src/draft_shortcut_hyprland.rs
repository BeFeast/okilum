//! Hyprland has no custom-keybinding service and its GlobalShortcuts portal
//! only fires while the app runs, after the user binds it by hand. Okilum
//! owns one small binding file beside the user's Hyprland config and one
//! marked include line in it, so the shortcut also starts a closed Okilum.
//! Turning the shortcut off (or `--uninstall-data`) removes both.
//! The app crate supplies the key and the launch command (#3473).

use anyhow::{bail, ensure, Context as _};
use serde::Deserialize;
use std::fs;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

const OWNED: &str = "X-Okilum-Managed-Draft-Shortcut";
const BEGIN: &str =
    ">>> Okilum: New draft shortcut (managed by Okilum; turn it off in Okilum Settings) >>>";
const END: &str = "<<< Okilum: New draft shortcut <<<";
const DESCRIPTION: &str = "Okilum: New draft";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Syntax {
    /// `hyprland.lua` (Hyprland 0.55+).
    Lua,
    /// `hyprland.conf` (hyprlang).
    Conf,
}

impl Syntax {
    fn comment(self) -> &'static str {
        match self {
            Self::Lua => "--",
            Self::Conf => "#",
        }
    }

    fn binding_name(self) -> &'static str {
        match self {
            Self::Lua => "okilum-new-draft.lua",
            Self::Conf => "okilum-new-draft.conf",
        }
    }
}

/// Where Hyprland reads its configuration for this user.
struct Layout {
    syntax: Syntax,
    /// The user's main config, resolved through symlinks (dotfile managers).
    main: PathBuf,
    binding: PathBuf,
}

pub fn detected() -> bool {
    std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some_and(|value| !value.is_empty())
        || std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| {
            desktop
                .split(':')
                .any(|name| name.eq_ignore_ascii_case("Hyprland"))
        })
}

fn config_directory() -> anyhow::Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("User config folder is unavailable")?;
    Ok(std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".config"))
        .join("hypr"))
}

fn layout(directory: &Path) -> anyhow::Result<Option<Layout>> {
    for (name, syntax) in [
        ("hyprland.lua", Syntax::Lua),
        ("hyprland.conf", Syntax::Conf),
    ] {
        let candidate = directory.join(name);
        if candidate.is_file() {
            let main = fs::canonicalize(&candidate)
                .with_context(|| format!("Could not resolve {}", candidate.display()))?;
            return Ok(Some(Layout {
                syntax,
                main,
                binding: directory.join(syntax.binding_name()),
            }));
        }
    }
    Ok(None)
}

fn lua_string(value: &str) -> String {
    let mut quoted = String::from("\"");
    for ch in value.chars() {
        match ch {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            _ => quoted.push(ch),
        }
    }
    quoted.push('"');
    quoted
}

fn checked_path(path: &Path) -> anyhow::Result<&str> {
    let text = path
        .to_str()
        .context("Hyprland config path must be UTF-8")?;
    ensure!(
        !text.chars().any(char::is_control),
        "Hyprland config path contains controls"
    );
    Ok(text)
}

/// The New draft key combination: one letter or digit with modifiers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Shortcut {
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_key: bool,
    /// Uppercase ASCII letter or digit.
    pub key: u8,
}

impl Shortcut {
    /// Reads `Ctrl+Alt+N`-style text (also Hyprland's `CTRL+ALT+N`).
    fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('+').map(str::trim);
        let [key] = parts.next_back()?.as_bytes() else {
            return None;
        };
        let mut shortcut = Self {
            control: false,
            alt: false,
            shift: false,
            super_key: false,
            key: key
                .is_ascii_alphanumeric()
                .then(|| key.to_ascii_uppercase())?,
        };
        for modifier in parts {
            let flag = match modifier.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => &mut shortcut.control,
                "alt" | "option" => &mut shortcut.alt,
                "shift" => &mut shortcut.shift,
                "cmd" | "command" | "super" | "meta" => &mut shortcut.super_key,
                _ => return None,
            };
            if *flag {
                return None;
            }
            *flag = true;
        }
        (shortcut.control || shortcut.alt || shortcut.super_key).then_some(shortcut)
    }

    fn hyprland_modifiers(self) -> Vec<&'static str> {
        [
            (self.control, "CTRL"),
            (self.alt, "ALT"),
            (self.shift, "SHIFT"),
            (self.super_key, "SUPER"),
        ]
        .into_iter()
        .filter_map(|(active, name)| active.then_some(name))
        .collect()
    }

    fn hyprland_modmask(self) -> u64 {
        u64::from(self.shift)
            | (u64::from(self.control) << 2)
            | (u64::from(self.alt) << 3)
            | (u64::from(self.super_key) << 6)
    }
}

fn binding_file(syntax: Syntax, key: Shortcut, command: &str) -> String {
    let comment = syntax.comment();
    let header = format!(
        "{comment} {OWNED}\n{comment} Okilum writes and removes this file. Change the shortcut in Okilum Settings.\n"
    );
    let key_name = char::from(key.key).to_string();
    match syntax {
        Syntax::Lua => {
            let mut combo = key.hyprland_modifiers();
            combo.push(&key_name);
            format!(
                "{header}hl.bind({}, hl.dsp.exec_cmd({}), {{ description = {} }})\n",
                lua_string(&combo.join(" + ")),
                lua_string(command),
                lua_string(DESCRIPTION),
            )
        }
        Syntax::Conf => format!(
            "{header}bindd = {}, {key_name}, {DESCRIPTION}, exec, {command}\n",
            key.hyprland_modifiers().join(" "),
        ),
    }
}

fn include_block(syntax: Syntax, binding: &Path) -> anyhow::Result<String> {
    let comment = syntax.comment();
    let path = checked_path(binding)?;
    let line = match syntax {
        // A missing or broken binding file must not break the user's config.
        Syntax::Lua => format!("pcall(dofile, {})", lua_string(path)),
        Syntax::Conf => {
            ensure!(
                !path.contains(['#', '$']),
                "Hyprland cannot source a path containing # or $"
            );
            format!("source = {path}")
        }
    };
    Ok(format!("{comment} {BEGIN}\n{line}\n{comment} {END}\n"))
}

/// The config without Okilum's block, or `None` when there is no block.
fn without_block(config: &str, syntax: Syntax) -> anyhow::Result<Option<String>> {
    let begin = format!("{} {BEGIN}", syntax.comment());
    let end = format!("{} {END}", syntax.comment());
    let lines: Vec<&str> = config.split_inclusive('\n').collect();
    let trimmed = |line: &str| line.trim_end_matches(['\n', '\r']).to_owned();
    let Some(start) = lines.iter().position(|line| trimmed(line) == begin) else {
        ensure!(
            !lines.iter().any(|line| trimmed(line) == end),
            "The Okilum block in the Hyprland config is damaged; remove it by hand"
        );
        return Ok(None);
    };
    let Some(length) = lines[start..].iter().position(|line| trimmed(line) == end) else {
        bail!("The Okilum block in the Hyprland config is damaged; remove it by hand");
    };
    let mut kept: String = lines[..start].concat();
    kept.push_str(&lines[start + length + 1..].concat());
    ensure!(
        without_block(&kept, syntax)?.is_none(),
        "The Hyprland config has more than one Okilum block; remove them by hand"
    );
    Ok(Some(kept))
}

fn with_block(config: &str, block: &str) -> String {
    let mut next = config.to_owned();
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str(block);
    next
}

/// Replace `path` atomically if it still holds `expected`, keeping its mode.
fn replace(path: &Path, expected: Option<&str>, contents: &str) -> anyhow::Result<()> {
    let parent = path
        .parent()
        .context("Hyprland config has no parent folder")?;
    fs::create_dir_all(parent)?;
    let mode = fs::metadata(path)
        .ok()
        .map(|meta| meta.permissions().mode());
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(contents.as_bytes())?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(mode.unwrap_or(0o644) & 0o7777))?;
    temp.as_file().sync_all()?;
    let current = match fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    ensure!(
        current.as_deref() == expected,
        "{} changed while Okilum was updating it",
        path.display()
    );
    temp.persist(path)?;
    Ok(())
}

fn read_owned(path: &Path) -> anyhow::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => {
            ensure!(
                text.lines().next().is_some_and(|line| {
                    line == format!("-- {OWNED}") || line == format!("# {OWNED}")
                }),
                "{} exists and is not Okilum's",
                path.display()
            );
            Ok(Some(text))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Hyprland's IPC socket for this session, when the compositor is reachable.
fn socket() -> Option<PathBuf> {
    let signature = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    let path = PathBuf::from(runtime)
        .join("hypr")
        .join(signature)
        .join(".socket.sock");
    path.exists().then_some(path)
}

fn request(socket: &Path, command: &str) -> anyhow::Result<String> {
    let mut stream =
        std::os::unix::net::UnixStream::connect(socket).context("Could not reach Hyprland")?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(std::time::Duration::from_secs(5)))?;
    stream.write_all(command.as_bytes())?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    Ok(reply)
}

#[derive(Deserialize)]
struct Bind {
    modmask: u64,
    key: String,
    #[serde(default)]
    submap: String,
    #[serde(default)]
    description: String,
}

fn bound(binds: &[Bind], key: Shortcut) -> Vec<&Bind> {
    let name = char::from(key.key).to_string();
    binds
        .iter()
        .filter(|bind| {
            bind.submap.is_empty()
                && bind.modmask == key.hyprland_modmask()
                && bind.key.eq_ignore_ascii_case(&name)
        })
        .collect()
}

fn binds(socket: &Path) -> anyhow::Result<Vec<Bind>> {
    serde_json::from_str(&request(socket, "j/binds")?)
        .context("Could not read Hyprland's key bindings")
}

/// Check that nothing else uses `key`, ignoring Okilum's own current binding.
fn ensure_free(socket: &Path, key: Shortcut, ours: Option<Shortcut>) -> anyhow::Result<()> {
    let binds = binds(socket)?;
    let taken = bound(&binds, key);
    ensure!(
        taken
            .iter()
            .all(|bind| ours == Some(key) && bind.description == DESCRIPTION),
        "Another Hyprland shortcut uses this combination{}",
        taken
            .iter()
            .find(|bind| !bind.description.is_empty())
            .map(|bind| format!(" ({})", bind.description))
            .unwrap_or_default()
    );
    Ok(())
}

fn reload(socket: &Path) -> anyhow::Result<()> {
    let reply = request(socket, "reload config-only")?;
    ensure!(
        reply.trim() == "ok",
        "Hyprland could not reload: {}",
        reply.trim()
    );
    Ok(())
}

/// The key a binding file currently binds, read back from its own text.
fn written_key(text: &str, syntax: Syntax) -> Option<Shortcut> {
    let line = text
        .lines()
        .find(|line| !line.starts_with(syntax.comment()))?;
    let combo = match syntax {
        Syntax::Lua => line
            .strip_prefix("hl.bind(\"")?
            .split('"')
            .next()?
            .to_owned(),
        Syntax::Conf => {
            let mut fields = line
                .strip_prefix("bindd = ")
                .or_else(|| line.strip_prefix("bind = "))?
                .split(", ");
            let modifiers = fields.next()?.split(' ').filter(|name| !name.is_empty());
            let key = fields.next()?;
            modifiers.chain([key]).collect::<Vec<_>>().join(" + ")
        }
    };
    Shortcut::parse(&combo.replace(' ', ""))
}

/// Binds `shortcut` to `command` (`None` removes the binding).
pub fn set(
    shortcut: Option<Shortcut>,
    command: impl FnOnce() -> anyhow::Result<String>,
) -> anyhow::Result<()> {
    let directory = config_directory()?;
    let socket = socket();
    match shortcut {
        Some(key) => {
            let Some(layout) = layout(&directory)? else {
                bail!("No Hyprland config found in {}", directory.display());
            };
            enable(&layout, key, &command()?, socket.as_deref())
        }
        None => match layout(&directory)? {
            Some(layout) => disable(&layout, socket.as_deref()),
            None => Ok(()),
        },
    }
}

fn enable(
    layout: &Layout,
    key: Shortcut,
    command: &str,
    socket: Option<&Path>,
) -> anyhow::Result<()> {
    ensure!(
        layout.syntax == Syntax::Lua || !command.contains(['#', '$']),
        "Hyprland cannot bind a command containing # or $ in hyprland.conf"
    );
    let previous = read_owned(&layout.binding)?;
    if let Some(socket) = socket {
        let ours = previous
            .as_deref()
            .and_then(|text| written_key(text, layout.syntax));
        ensure_free(socket, key, ours)?;
    }
    let config = fs::read_to_string(&layout.main)?;
    let block = include_block(layout.syntax, &layout.binding)?;
    // Validates that at most one well-formed block exists before any write.
    let rest = without_block(&config, layout.syntax)?;
    let contents = binding_file(layout.syntax, key, command);
    let binding_changed = previous.as_deref() != Some(contents.as_str());
    if binding_changed {
        replace(&layout.binding, previous.as_deref(), &contents)?;
    }
    let updated_config =
        (!config.contains(&block)).then(|| with_block(rest.as_deref().unwrap_or(&config), &block));
    let mut config_written = false;
    let install = (|| {
        if let Some(updated) = &updated_config {
            replace(&layout.main, Some(&config), updated)?;
            config_written = true;
        }
        if let Some(socket) = socket {
            reload(socket)?;
            let binds = binds(socket)?;
            let matching = bound(&binds, key);
            ensure!(
                matching.len() == 1 && matching[0].description == DESCRIPTION,
                "Hyprland did not load the shortcut; check `hyprctl configerrors`"
            );
        }
        Ok(())
    })();
    if install.is_err() {
        if let Some(updated) = updated_config.as_deref().filter(|_| config_written) {
            replace(&layout.main, Some(updated), &config)
                .context("Could not restore the Hyprland configuration")?;
        }
        if binding_changed {
            if let Some(previous) = previous {
                replace(&layout.binding, Some(&contents), &previous)
                    .context("Could not restore the previous Hyprland shortcut")?;
            } else if read_owned(&layout.binding)?.as_deref() == Some(contents.as_str()) {
                fs::remove_file(&layout.binding)
                    .context("Could not remove the incomplete Hyprland shortcut")?;
            }
        }
        if let Some(socket) = socket {
            reload(socket)?;
        }
    }
    install
}

fn disable(layout: &Layout, socket: Option<&Path>) -> anyhow::Result<()> {
    let previous = read_owned(&layout.binding)?;
    let config = fs::read_to_string(&layout.main)?;
    let rest = without_block(&config, layout.syntax)?;
    if let Some(rest) = &rest {
        replace(&layout.main, Some(&config), rest)?;
    }
    if previous.is_some() {
        fs::remove_file(&layout.binding)?;
    }
    if let (Some(socket), true) = (socket, rest.is_some() || previous.is_some()) {
        reload(socket)?;
    }
    Ok(())
}

/// Keep an existing binding pointing at `command`.
pub fn refresh(command: impl FnOnce() -> anyhow::Result<String>) -> anyhow::Result<()> {
    let Some(layout) = layout(&config_directory()?)? else {
        return Ok(());
    };
    let Some(previous) = read_owned(&layout.binding)? else {
        return Ok(());
    };
    let Some(key) = written_key(&previous, layout.syntax) else {
        return Ok(());
    };
    let contents = binding_file(layout.syntax, key, &command()?);
    if contents != previous {
        replace(&layout.binding, Some(&previous), &contents)?;
        if let Some(socket) = socket() {
            reload(&socket)?;
        }
    }
    Ok(())
}

/// `--uninstall-data`: remove Okilum's Hyprland binding and include line.
/// Returns the files it changed.
pub fn remove_for_uninstall() -> anyhow::Result<Vec<PathBuf>> {
    let Some(layout) = layout(&config_directory()?)? else {
        return Ok(Vec::new());
    };
    let mut changed = Vec::new();
    let config = fs::read_to_string(&layout.main)?;
    if without_block(&config, layout.syntax)?.is_some() {
        changed.push(layout.main.clone());
    }
    if read_owned(&layout.binding)?.is_some() {
        changed.push(layout.binding.clone());
    }
    if !changed.is_empty() {
        disable(&layout, socket().as_deref())?;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn shortcut(text: &str) -> Shortcut {
        Shortcut::parse(text).unwrap()
    }

    fn fixture(syntax: Syntax, config: &str) -> (tempfile::TempDir, Layout) {
        let directory = tempfile::tempdir().unwrap();
        let name = match syntax {
            Syntax::Lua => "hyprland.lua",
            Syntax::Conf => "hyprland.conf",
        };
        fs::write(directory.path().join(name), config).unwrap();
        let layout = layout(directory.path()).unwrap().unwrap();
        assert_eq!(layout.syntax, syntax);
        (directory, layout)
    }

    #[test]
    fn hyprland_lua_binding_is_added_and_removed_byte_for_byte() {
        let original = "require(\"hypr.bindings\")\n-- user line\n";
        let (_directory, layout) = fixture(Syntax::Lua, original);
        let key = shortcut("Ctrl+Alt+N");
        enable(&layout, key, "'/opt/o k/okilum' --new-draft", None).unwrap();

        let binding = fs::read_to_string(&layout.binding).unwrap();
        assert!(binding.contains(
            r#"hl.bind("CTRL + ALT + N", hl.dsp.exec_cmd("'/opt/o k/okilum' --new-draft"), { description = "Okilum: New draft" })"#
        ), "{binding}");
        assert_eq!(written_key(&binding, Syntax::Lua), Some(key));
        let config = fs::read_to_string(&layout.main).unwrap();
        assert!(config.starts_with(original));
        assert!(config.contains(&format!(
            "pcall(dofile, {})",
            lua_string(layout.binding.to_str().unwrap())
        )));

        // Enabling again (same or changed key) keeps a single block.
        let other = shortcut("Super+Shift+D");
        enable(&layout, other, "okilum --new-draft", None).unwrap();
        let config_again = fs::read_to_string(&layout.main).unwrap();
        assert_eq!(config_again, config);
        let binding = fs::read_to_string(&layout.binding).unwrap();
        assert!(
            binding.contains(r#"hl.bind("SHIFT + SUPER + D""#),
            "{binding}"
        );
        assert_eq!(written_key(&binding, Syntax::Lua), Some(other));

        disable(&layout, None).unwrap();
        assert_eq!(fs::read_to_string(&layout.main).unwrap(), original);
        assert!(!layout.binding.exists());
        // Disabling twice is a no-op.
        disable(&layout, None).unwrap();
        assert_eq!(fs::read_to_string(&layout.main).unwrap(), original);
    }

    #[test]
    fn hyprland_conf_binding_uses_source_and_bind() {
        let original = "bind = SUPER, Q, exec, kitty\n";
        let (_directory, layout) = fixture(Syntax::Conf, original);
        let key = shortcut("Ctrl+Alt+N");
        enable(&layout, key, "okilum --new-draft", None).unwrap();
        let binding = fs::read_to_string(&layout.binding).unwrap();
        assert!(
            binding.contains("bindd = CTRL ALT, N, Okilum: New draft, exec, okilum --new-draft\n"),
            "{binding}"
        );
        assert_eq!(written_key(&binding, Syntax::Conf), Some(key));
        let config = fs::read_to_string(&layout.main).unwrap();
        assert!(config.contains(&format!("\nsource = {}\n", layout.binding.display())));
        disable(&layout, None).unwrap();
        assert_eq!(fs::read_to_string(&layout.main).unwrap(), original);
    }

    #[test]
    fn hyprland_config_through_symlink_stays_a_symlink() {
        let directory = tempfile::tempdir().unwrap();
        let dotfiles = directory.path().join("dotfiles.lua");
        fs::write(&dotfiles, "-- mine").unwrap();
        fs::set_permissions(&dotfiles, fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink(&dotfiles, directory.path().join("hyprland.lua")).unwrap();
        let layout = layout(directory.path()).unwrap().unwrap();
        enable(&layout, shortcut("Ctrl+Alt+N"), "okilum --new-draft", None).unwrap();
        assert!(fs::symlink_metadata(directory.path().join("hyprland.lua"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            fs::metadata(&dotfiles).unwrap().permissions().mode() & 0o777,
            0o640
        );
        disable(&layout, None).unwrap();
        // A file without a final newline gets one; nothing else changes.
        assert_eq!(fs::read_to_string(&dotfiles).unwrap(), "-- mine\n");
    }

    #[test]
    fn hyprland_refuses_foreign_files_and_damaged_blocks() {
        let (_directory, layout) = fixture(Syntax::Lua, "-- x\n");
        fs::write(&layout.binding, "-- someone else's file\n").unwrap();
        let key = shortcut("Ctrl+Alt+N");
        assert!(enable(&layout, key, "okilum --new-draft", None).is_err());
        assert_eq!(fs::read_to_string(&layout.main).unwrap(), "-- x\n");

        let damaged = format!("-- {BEGIN}\npcall(dofile, \"x\")\n");
        assert!(without_block(&damaged, Syntax::Lua).is_err());
        let twice = format!("-- {BEGIN}\n-- {END}\n-- {BEGIN}\n-- {END}\n");
        assert!(without_block(&twice, Syntax::Lua).is_err());
    }

    #[test]
    fn hyprland_conflicts_match_modmask_and_key() {
        let binds: Vec<Bind> = serde_json::from_str(
            r#"[{"modmask":12,"key":"n","submap":"","description":"Notes"},
                {"modmask":12,"key":"N","submap":"resize","description":""},
                {"modmask":76,"key":"N","submap":"","description":""}]"#,
        )
        .unwrap();
        let taken = bound(&binds, shortcut("Ctrl+Alt+N"));
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].description, "Notes");
        assert!(bound(&binds, shortcut("Ctrl+Alt+M")).is_empty());
    }

    #[test]
    fn hyprland_failed_reload_restores_the_original_config() {
        use std::os::unix::net::UnixListener;

        let original = "-- original\n";
        let (directory, layout) = fixture(Syntax::Lua, original);
        let socket = directory.path().join("test.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let compositor = std::thread::spawn(move || {
            for (request, reply) in [
                ("j/binds", "[]"),
                ("reload config-only", "ok"),
                ("j/binds", "[]"),
                ("reload config-only", "ok"),
            ] {
                let (mut connection, _) = listener.accept().unwrap();
                let mut message = vec![0; request.len()];
                connection.read_exact(&mut message).unwrap();
                assert_eq!(message, request.as_bytes());
                connection.write_all(reply.as_bytes()).unwrap();
            }
        });
        let error = enable(
            &layout,
            shortcut("Ctrl+Alt+N"),
            "okilum --new-draft",
            Some(&socket),
        )
        .unwrap_err();
        assert!(error.to_string().contains("did not load the shortcut"));
        compositor.join().unwrap();
        assert_eq!(fs::read_to_string(&layout.main).unwrap(), original);
        assert!(!layout.binding.exists());
    }
}
