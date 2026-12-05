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

    fn main_name(self) -> &'static str {
        match self {
            Self::Lua => "hyprland.lua",
            Self::Conf => "hyprland.conf",
        }
    }

    fn binding_name(self) -> &'static str {
        match self {
            Self::Lua => "okilum-new-draft.lua",
            Self::Conf => "okilum-new-draft.conf",
        }
    }
}

/// In the order Hyprland prefers them.
const SYNTAXES: [Syntax; 2] = [Syntax::Lua, Syntax::Conf];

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

/// The layout Hyprland reads: `hyprland.lua` first, then `hyprland.conf`.
fn layout(directory: &Path) -> anyhow::Result<Option<Layout>> {
    for syntax in SYNTAXES {
        let candidate = directory.join(syntax.main_name());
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

/// The one line Okilum writes between its markers.
fn include_line(syntax: Syntax, binding: &Path) -> anyhow::Result<String> {
    let path = checked_path(binding)?;
    Ok(match syntax {
        // A missing or broken binding file must not break the user's config.
        Syntax::Lua => format!("pcall(dofile, {})", lua_string(path)),
        Syntax::Conf => format!("source = {path}"),
    })
}

fn include_block(syntax: Syntax, binding: &Path) -> anyhow::Result<String> {
    let comment = syntax.comment();
    ensure!(
        syntax == Syntax::Lua || !checked_path(binding)?.contains(['#', '$']),
        "Hyprland cannot source a path containing # or $"
    );
    let line = include_line(syntax, binding)?;
    Ok(format!("{comment} {BEGIN}\n{line}\n{comment} {END}\n"))
}

/// The config without Okilum's block, or `None` when there is no block.
/// The block must hold exactly the include line Okilum writes for `binding`:
/// any other line between the markers is the user's, so it is refused.
fn without_block(config: &str, syntax: Syntax, binding: &Path) -> anyhow::Result<Option<String>> {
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
    let include = include_line(syntax, binding).ok();
    ensure!(
        length == 2 && Some(trimmed(lines[start + 1])) == include,
        "The Okilum block in the Hyprland config holds lines Okilum did not write; \
         move them out of the block or remove the block by hand"
    );
    let mut kept: String = lines[..start].concat();
    kept.push_str(&lines[start + length + 1..].concat());
    ensure!(
        without_block(&kept, syntax, binding)?.is_none(),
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

/// What sits at the reserved binding file name.
enum BindingFile {
    Missing,
    /// Exactly a file Okilum generates; the text is kept for a final check
    /// right before the file is replaced or removed.
    Owned(String),
    /// The user's own file without Okilum's header.
    Foreign,
}

fn read_binding(path: &Path, syntax: Syntax) -> anyhow::Result<BindingFile> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(BindingFile::Missing)
        }
        Err(error) => return Err(error.into()),
    };
    if generated(&text, syntax).is_some() {
        return Ok(BindingFile::Owned(text));
    }
    let header = |comment: &str| format!("{comment} {OWNED}");
    ensure!(
        !text
            .lines()
            .next()
            .is_some_and(|line| line == header("--") || line == header("#")),
        "{} carries Okilum's header but holds lines Okilum did not write; \
         move them to another file or delete the file by hand",
        path.display()
    );
    Ok(BindingFile::Foreign)
}

/// The binding file Okilum wrote, or `None` when there is none. A file
/// Okilum did not write is refused.
fn read_owned(path: &Path, syntax: Syntax) -> anyhow::Result<Option<String>> {
    match read_binding(path, syntax)? {
        BindingFile::Missing => Ok(None),
        BindingFile::Owned(text) => Ok(Some(text)),
        BindingFile::Foreign => bail!("{} exists and is not Okilum's", path.display()),
    }
}

/// Remove `path` only while it still holds `expected`, the text checked
/// earlier, so a file a dotfile manager wrote in between stays.
fn remove_if_unchanged(path: &Path, expected: &str) -> anyhow::Result<()> {
    let current =
        fs::read_to_string(path).with_context(|| format!("Could not read {}", path.display()))?;
    ensure!(
        current == expected,
        "{} changed while Okilum was removing it",
        path.display()
    );
    fs::remove_file(path).with_context(|| format!("Could not remove {}", path.display()))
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

/// Reads a Lua string literal written by [`lua_string`]; returns it and the rest.
fn lua_literal(text: &str) -> Option<(String, &str)> {
    let mut chars = text.strip_prefix('"')?.char_indices();
    let mut value = String::new();
    while let Some((index, ch)) = chars.next() {
        match ch {
            '\\' => value.push(chars.next()?.1),
            '"' => return Some((value, &text[index + 2..])),
            _ => value.push(ch),
        }
    }
    None
}

/// The key and command of a binding file, only when the file is exactly
/// what [`binding_file`] writes for them. Anything else is not Okilum's.
fn generated(text: &str, syntax: Syntax) -> Option<(Shortcut, String)> {
    let line = text
        .lines()
        .find(|line| !line.starts_with(syntax.comment()))?;
    let (combo, command) = match syntax {
        Syntax::Lua => {
            let (combo, rest) = lua_literal(line.strip_prefix("hl.bind(")?)?;
            let (command, _) = lua_literal(rest.strip_prefix(", hl.dsp.exec_cmd(")?)?;
            (combo, command)
        }
        Syntax::Conf => {
            let mut fields = line.strip_prefix("bindd = ")?.splitn(5, ", ");
            let modifiers = fields.next()?.split(' ').filter(|name| !name.is_empty());
            let key = fields.next()?;
            let combo = modifiers.chain([key]).collect::<Vec<_>>().join(" + ");
            (combo, fields.nth(2)?.to_owned())
        }
    };
    let key = Shortcut::parse(&combo.replace(' ', ""))?;
    (binding_file(syntax, key, &command) == text).then_some((key, command))
}

/// The key a binding file Okilum wrote currently binds.
fn written_key(text: &str, syntax: Syntax) -> Option<Shortcut> {
    generated(text, syntax).map(|(key, _)| key)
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
        None => disable(&directory, socket.as_deref()).map(drop),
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
    let previous = read_owned(&layout.binding, layout.syntax)?;
    if let Some(socket) = socket {
        let ours = previous
            .as_deref()
            .and_then(|text| written_key(text, layout.syntax));
        ensure_free(socket, key, ours)?;
    }
    let config = fs::read_to_string(&layout.main)?;
    let block = include_block(layout.syntax, &layout.binding)?;
    // Validates that at most one well-formed block exists before any write.
    let rest = without_block(&config, layout.syntax, &layout.binding)?;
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
            } else if layout.binding.exists() {
                remove_if_unchanged(&layout.binding, &contents)
                    .context("Could not remove the incomplete Hyprland shortcut")?;
            }
        }
        if let Some(socket) = socket {
            reload(socket)?;
        }
    }
    install
}

/// What removing the shortcut changes for one syntax. Both are checked
/// whether or not their main config still exists: a user may have renamed
/// `hyprland.conf` to a backup and moved to Lua.
struct Removal {
    /// The main config, its text and the text without Okilum's block, when
    /// it has one.
    main: Option<(PathBuf, String, String)>,
    binding_path: PathBuf,
    /// The binding file's text as checked, removed only while unchanged.
    binding: Option<String>,
}

impl Removal {
    fn files(&self) -> impl Iterator<Item = &Path> {
        let main = self.main.as_ref().map(|(path, _, _)| path.as_path());
        let binding = self.binding.as_ref().map(|_| self.binding_path.as_path());
        main.into_iter().chain(binding)
    }
}

/// Okilum's blocks and binding files in `directory`, checked before anything
/// is changed. A file at the reserved name that Okilum did not write is the
/// user's: cleanup leaves it alone unless an Okilum block includes it, which
/// is refused so the user decides.
fn removals(directory: &Path) -> anyhow::Result<Vec<Removal>> {
    let mut found = Vec::new();
    for syntax in SYNTAXES {
        let candidate = directory.join(syntax.main_name());
        let binding_path = directory.join(syntax.binding_name());
        let main = if candidate.is_file() {
            let main = fs::canonicalize(&candidate)
                .with_context(|| format!("Could not resolve {}", candidate.display()))?;
            let config = fs::read_to_string(&main)?;
            without_block(&config, syntax, &binding_path)
                .with_context(|| main.display().to_string())?
                .map(|rest| (main, config, rest))
        } else {
            None
        };
        let binding = match read_binding(&binding_path, syntax)? {
            BindingFile::Missing => None,
            BindingFile::Owned(text) => Some(text),
            BindingFile::Foreign => {
                if let Some((main, _, _)) = &main {
                    bail!(
                        "{} is not Okilum's, but the Okilum block in {} includes it; \
                         remove that block by hand",
                        binding_path.display(),
                        main.display()
                    );
                }
                None
            }
        };
        found.push(Removal {
            main,
            binding_path,
            binding,
        });
    }
    Ok(found)
}

/// The files that removing the shortcut would change.
fn owned(directory: &Path) -> anyhow::Result<Vec<PathBuf>> {
    Ok(removals(directory)?
        .iter()
        .flat_map(Removal::files)
        .map(Path::to_path_buf)
        .collect())
}

/// Whether the running compositor still has Okilum's binding.
fn ours_live(socket: &Path) -> anyhow::Result<bool> {
    Ok(binds(socket)?
        .iter()
        .any(|bind| bind.description == DESCRIPTION))
}

/// Removes Okilum's blocks and binding files, including ones the user
/// migrated away from. Returns the files it changed.
fn disable(directory: &Path, socket: Option<&Path>) -> anyhow::Result<Vec<PathBuf>> {
    apply_removals(&removals(directory)?, socket)
}

/// Applies checked removals. With Hyprland reachable, the compositor must
/// drop the binding: `reload` answers `ok` even when a config error makes it
/// keep the old binds. Otherwise the files are put back, so the recorded
/// backend stays and a retry reloads again.
fn apply_removals(removals: &[Removal], socket: Option<&Path>) -> anyhow::Result<Vec<PathBuf>> {
    let mut changed = Vec::new();
    let removed = (|| {
        for removal in removals {
            if let Some((main, config, rest)) = &removal.main {
                replace(main, Some(config), rest)?;
                changed.push(main.clone());
            }
            if let Some(text) = &removal.binding {
                remove_if_unchanged(&removal.binding_path, text)?;
                changed.push(removal.binding_path.clone());
            }
        }
        let Some(socket) = socket else {
            return Ok(());
        };
        if !changed.is_empty() || ours_live(socket)? {
            reload(socket)?;
            ensure!(
                !ours_live(socket)?,
                "Hyprland kept the Okilum shortcut after reloading; fix the errors \
                 `hyprctl configerrors` lists and turn the shortcut off again"
            );
        }
        Ok(())
    })();
    if let Err(error) = removed {
        restore(removals, &changed).context("Could not put the Hyprland shortcut back")?;
        if let (Some(socket), false) = (socket, changed.is_empty()) {
            // Best effort: the old binds are still loaded if this fails.
            let _ = reload(socket);
        }
        return Err(error);
    }
    Ok(changed)
}

/// Undo the removals that changed `changed`.
fn restore(removals: &[Removal], changed: &[PathBuf]) -> anyhow::Result<()> {
    for removal in removals {
        if let Some((main, config, rest)) = &removal.main {
            if changed.contains(main) {
                replace(main, Some(rest), config)?;
            }
        }
        if let Some(text) = &removal.binding {
            if changed.contains(&removal.binding_path) {
                replace(&removal.binding_path, None, text)?;
            }
        }
    }
    Ok(())
}

/// Keep an existing binding pointing at `command`.
pub fn refresh(command: impl FnOnce() -> anyhow::Result<String>) -> anyhow::Result<()> {
    let Some(layout) = layout(&config_directory()?)? else {
        return Ok(());
    };
    let Some(previous) = read_owned(&layout.binding, layout.syntax)? else {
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

/// `--uninstall-data`: the files holding Okilum's Hyprland binding, so a
/// retry after a partial uninstall still finds a leftover shortcut.
pub fn owned_for_uninstall() -> anyhow::Result<Vec<PathBuf>> {
    // Without HOME there is no Hyprland config Okilum could have written.
    config_directory().map_or(Ok(Vec::new()), |directory| owned(&directory))
}

/// `--uninstall-data`: remove Okilum's Hyprland binding and include line.
/// Returns the files it changed.
pub fn remove_for_uninstall() -> anyhow::Result<Vec<PathBuf>> {
    config_directory().map_or(Ok(Vec::new()), |directory| {
        disable(&directory, socket().as_deref())
    })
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
        let (directory, layout) = fixture(Syntax::Lua, original);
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

        disable(directory.path(), None).unwrap();
        assert_eq!(fs::read_to_string(&layout.main).unwrap(), original);
        assert!(!layout.binding.exists());
        // Disabling twice is a no-op.
        disable(directory.path(), None).unwrap();
        assert_eq!(fs::read_to_string(&layout.main).unwrap(), original);
    }

    #[test]
    fn hyprland_conf_binding_uses_source_and_bind() {
        let original = "bind = SUPER, Q, exec, kitty\n";
        let (directory, layout) = fixture(Syntax::Conf, original);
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
        disable(directory.path(), None).unwrap();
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
        disable(directory.path(), None).unwrap();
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

        let binding = Path::new("/h/hypr/okilum-new-draft.lua");
        let damaged = format!("-- {BEGIN}\npcall(dofile, \"x\")\n");
        assert!(without_block(&damaged, Syntax::Lua, binding).is_err());
        let block = include_block(Syntax::Lua, binding).unwrap();
        let twice = format!("{block}{block}");
        assert!(without_block(&twice, Syntax::Lua, binding).is_err());
        assert_eq!(
            without_block(&format!("a\n{block}b\n"), Syntax::Lua, binding).unwrap(),
            Some("a\nb\n".to_owned())
        );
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

    /// A fake Hyprland socket answering `script` in order, one request per
    /// connection.
    fn compositor(
        socket: &Path,
        script: Vec<(&'static str, &'static str)>,
    ) -> std::thread::JoinHandle<()> {
        let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
        std::thread::spawn(move || {
            for (request, reply) in script {
                let (mut connection, _) = listener.accept().unwrap();
                let mut message = vec![0; request.len()];
                connection.read_exact(&mut message).unwrap();
                assert_eq!(String::from_utf8_lossy(&message), request);
                connection.write_all(reply.as_bytes()).unwrap();
            }
        })
    }

    #[test]
    fn hyprland_failed_reload_restores_the_original_config() {
        let original = "-- original\n";
        let (directory, layout) = fixture(Syntax::Lua, original);
        let socket = directory.path().join("test.sock");
        let compositor = compositor(
            &socket,
            vec![
                ("j/binds", "[]"),
                ("reload config-only", "ok"),
                ("j/binds", "[]"),
                ("reload config-only", "ok"),
            ],
        );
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

    #[test]
    fn hyprland_keeps_a_user_line_inside_the_okilum_block() {
        let (directory, layout) = fixture(Syntax::Conf, "bind = SUPER, Q, exec, kitty\n");
        enable(&layout, shortcut("Ctrl+Alt+N"), "okilum --new-draft", None).unwrap();
        let config = fs::read_to_string(&layout.main).unwrap();
        let source = format!("source = {}\n", layout.binding.display());
        // A dotfile merge leaves a user binding between Okilum's markers.
        let edited = config.replace(
            &source,
            &format!("{source}bind = SUPER, E, exec, nautilus\n"),
        );
        assert_ne!(edited, config);
        fs::write(&layout.main, &edited).unwrap();

        let error = disable(directory.path(), None).unwrap_err();
        assert!(format!("{error:#}").contains("did not write"), "{error:#}");
        assert!(owned(directory.path()).is_err());
        assert!(enable(&layout, shortcut("Ctrl+Alt+M"), "okilum --new-draft", None).is_err());
        // Nothing was changed: the user's line and Okilum's binding stay.
        assert_eq!(fs::read_to_string(&layout.main).unwrap(), edited);
        assert!(layout.binding.exists());

        // A block with a different include line is not Okilum's either.
        let foreign = edited
            .replace("bind = SUPER, E, exec, nautilus\n", "")
            .replace(&source, "source = ~/.config/hypr/mine.conf\n");
        fs::write(&layout.main, &foreign).unwrap();
        assert!(disable(directory.path(), None).is_err());
        assert_eq!(fs::read_to_string(&layout.main).unwrap(), foreign);
    }

    #[test]
    fn hyprland_disable_also_cleans_the_config_the_user_migrated_from() {
        let original_conf = "bind = SUPER, Q, exec, kitty\n";
        let (directory, conf) = fixture(Syntax::Conf, original_conf);
        enable(&conf, shortcut("Ctrl+Alt+N"), "okilum --new-draft", None).unwrap();
        // The user moves to hyprland.lua and keeps hyprland.conf beside it.
        let lua_config = directory.path().join("hyprland.lua");
        fs::write(&lua_config, "-- new config\n").unwrap();
        assert_eq!(
            layout(directory.path()).unwrap().unwrap().syntax,
            Syntax::Lua
        );
        let mut expected = vec![conf.main.clone(), conf.binding.clone()];
        expected.sort();
        let mut found = owned(directory.path()).unwrap();
        found.sort();
        assert_eq!(found, expected);

        let mut changed = disable(directory.path(), None).unwrap();
        changed.sort();
        assert_eq!(changed, expected);
        assert_eq!(fs::read_to_string(&conf.main).unwrap(), original_conf);
        assert!(!conf.binding.exists());
        assert_eq!(fs::read_to_string(&lua_config).unwrap(), "-- new config\n");
        assert!(owned(directory.path()).unwrap().is_empty());
        assert!(disable(directory.path(), None).unwrap().is_empty());
    }

    #[test]
    fn hyprland_keeps_a_user_binding_added_under_the_okilum_header() {
        let (directory, layout) = fixture(Syntax::Conf, "bind = SUPER, Q, exec, kitty\n");
        enable(&layout, shortcut("Ctrl+Alt+N"), "okilum --new-draft", None).unwrap();
        let config = fs::read_to_string(&layout.main).unwrap();
        let generated = fs::read_to_string(&layout.binding).unwrap();
        // A dotfile merge keeps Okilum's header and adds a user binding.
        let edited = format!("{generated}bind = SUPER, E, exec, nautilus\n");
        fs::write(&layout.binding, &edited).unwrap();

        let error = disable(directory.path(), None).unwrap_err();
        assert!(format!("{error:#}").contains("did not write"), "{error:#}");
        assert!(owned(directory.path()).is_err());
        for key in ["Ctrl+Alt+N", "Ctrl+Alt+M"] {
            assert!(enable(&layout, shortcut(key), "okilum --new-draft", None).is_err());
        }
        assert!(enable(&layout, shortcut("Ctrl+Alt+N"), "okilum --other", None).is_err());
        assert_eq!(fs::read_to_string(&layout.binding).unwrap(), edited);
        assert_eq!(fs::read_to_string(&layout.main).unwrap(), config);

        // A dotfile manager replaces the file after the check: it stays,
        // and the include line removed a moment earlier is put back.
        fs::write(&layout.binding, &generated).unwrap();
        let plan = removals(directory.path()).unwrap();
        let replacement = "bind = SUPER, E, exec, nautilus\n";
        fs::write(&layout.binding, replacement).unwrap();
        assert!(apply_removals(&plan, None).is_err());
        assert_eq!(fs::read_to_string(&layout.binding).unwrap(), replacement);
        assert_eq!(fs::read_to_string(&layout.main).unwrap(), config);
    }

    #[test]
    fn hyprland_cleanup_leaves_a_foreign_file_without_an_include() {
        let original = "-- my config\n";
        let (directory, layout) = fixture(Syntax::Lua, original);
        let mine = "hl.bind(\"SUPER + E\", hl.dsp.exec_cmd(\"nautilus\"))\n";
        fs::write(&layout.binding, mine).unwrap();
        // The user never turned the shortcut on: uninstall has nothing to do.
        assert!(owned(directory.path()).unwrap().is_empty());
        assert!(disable(directory.path(), None).unwrap().is_empty());
        assert_eq!(fs::read_to_string(&layout.binding).unwrap(), mine);
        assert_eq!(fs::read_to_string(&layout.main).unwrap(), original);
        // Enable still refuses to overwrite it.
        assert!(enable(&layout, shortcut("Ctrl+Alt+N"), "okilum --new-draft", None).is_err());
        assert_eq!(fs::read_to_string(&layout.binding).unwrap(), mine);

        // An Okilum block that includes the user's file is refused.
        let block = include_block(Syntax::Lua, &layout.binding).unwrap();
        let included = format!("{original}{block}");
        fs::write(&layout.main, &included).unwrap();
        assert!(owned(directory.path()).is_err());
        assert!(disable(directory.path(), None).is_err());
        assert_eq!(fs::read_to_string(&layout.main).unwrap(), included);
        assert_eq!(fs::read_to_string(&layout.binding).unwrap(), mine);
    }

    #[test]
    fn hyprland_disable_finds_a_binding_whose_config_was_renamed() {
        let original_conf = "bind = SUPER, Q, exec, kitty\n";
        let (directory, conf) = fixture(Syntax::Conf, original_conf);
        enable(&conf, shortcut("Ctrl+Alt+N"), "okilum --new-draft", None).unwrap();
        let enabled_conf = fs::read_to_string(&conf.main).unwrap();
        // The user keeps hyprland.conf only as a backup and moves to Lua.
        let backup = directory.path().join("hyprland.conf.bak");
        fs::rename(directory.path().join("hyprland.conf"), &backup).unwrap();
        let lua_config = directory.path().join("hyprland.lua");
        fs::write(&lua_config, "-- new config\n").unwrap();

        assert_eq!(
            owned(directory.path()).unwrap(),
            std::slice::from_ref(&conf.binding)
        );
        assert_eq!(
            disable(directory.path(), None).unwrap(),
            std::slice::from_ref(&conf.binding)
        );
        assert!(!conf.binding.exists());
        assert_eq!(fs::read_to_string(&backup).unwrap(), enabled_conf);
        assert_eq!(fs::read_to_string(&lua_config).unwrap(), "-- new config\n");
        assert!(owned(directory.path()).unwrap().is_empty());
    }

    #[test]
    fn hyprland_disable_waits_until_the_compositor_drops_the_bind() {
        let original = "-- original\n";
        let (directory, layout) = fixture(Syntax::Lua, original);
        enable(&layout, shortcut("Ctrl+Alt+N"), "okilum --new-draft", None).unwrap();
        let config = fs::read_to_string(&layout.main).unwrap();
        let binding = fs::read_to_string(&layout.binding).unwrap();
        let live = r#"[{"modmask":12,"key":"N","submap":"","description":"Okilum: New draft"}]"#;
        let socket = directory.path().join("test.sock");

        // Hyprland 0.55 answers `ok` but keeps the old binds after a Lua
        // syntax error elsewhere in the config.
        let fake = compositor(
            &socket,
            vec![
                ("reload config-only", "ok"),
                ("j/binds", live),
                ("reload config-only", "ok"),
            ],
        );
        let error = disable(directory.path(), Some(&socket)).unwrap_err();
        fake.join().unwrap();
        assert!(
            error.to_string().contains("kept the Okilum shortcut"),
            "{error:#}"
        );
        // The files are back, so the retry below changes them and reloads.
        assert_eq!(fs::read_to_string(&layout.main).unwrap(), config);
        assert_eq!(fs::read_to_string(&layout.binding).unwrap(), binding);
        fs::remove_file(&socket).unwrap();

        // The IPC fails after the files are removed: they are put back too.
        let fake = compositor(
            &socket,
            vec![
                ("reload config-only", "error: busy"),
                ("reload config-only", "ok"),
            ],
        );
        assert!(disable(directory.path(), Some(&socket)).is_err());
        fake.join().unwrap();
        assert_eq!(fs::read_to_string(&layout.binding).unwrap(), binding);
        fs::remove_file(&socket).unwrap();

        // A clean disable, then a retry with nothing left on disk while the
        // compositor still has the bind (files removed by hand).
        let fake = compositor(
            &socket,
            vec![
                ("reload config-only", "ok"),
                ("j/binds", "[]"),
                ("j/binds", live),
                ("reload config-only", "ok"),
                ("j/binds", "[]"),
            ],
        );
        let mut changed = disable(directory.path(), Some(&socket)).unwrap();
        changed.sort();
        let mut expected = vec![layout.main.clone(), layout.binding.clone()];
        expected.sort();
        assert_eq!(changed, expected);
        assert_eq!(fs::read_to_string(&layout.main).unwrap(), original);
        assert!(!layout.binding.exists());
        assert!(disable(directory.path(), Some(&socket)).unwrap().is_empty());
        fake.join().unwrap();
    }
}
