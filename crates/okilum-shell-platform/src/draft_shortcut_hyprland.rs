//! Hyprland has no custom-keybinding service and its GlobalShortcuts portal
//! only fires while the app runs, after the user binds it by hand. Okilum
//! owns one small binding file beside the user's Hyprland config and one
//! marked include block in it, so the shortcut also starts a closed Okilum.
//! Turning the shortcut off (or `--uninstall-data`) removes both.
//! The app crate supplies the key and the launch command (#3473).
//!
//! # Invariant
//!
//! Okilum never removes or rewrites a byte it did not write. When it cannot
//! tell, it refuses, changes nothing, and says what the user has to fix.
//!
//! # What Okilum owns
//!
//! For each syntax (`hyprland.lua` + `okilum-new-draft.lua`, and
//! `hyprland.conf` + `okilum-new-draft.conf`) everything is read as bytes
//! and sorted into one state:
//!
//! Main config `M` (followed through symlinks):
//! - `M0` absent, or not a regular file.
//! - `M1` no Okilum markers and no reference to the binding file (any bytes,
//!   also non-UTF-8).
//! - `M2` exactly one block whose only line is the include Okilum writes for
//!   this syntax's binding file. Each of the three lines is compared without
//!   its leading and trailing whitespace, because Hyprland ignores it and a
//!   formatter may indent the block. Removing the block removes those three
//!   whole lines, indentation included.
//! - `MX` anything else with a marker: a user line inside the block, another
//!   include, a lone marker, two blocks. Also any line outside the block,
//!   other than a whole-line comment, that names `okilum-new-draft`: the
//!   include left behind after its markers were deleted or reworded. Removing
//!   `B` would then leave Hyprland sourcing a missing file, and adding a block
//!   would load the binding twice.
//!
//! Binding file `B` (the reserved name itself, never followed):
//! - `B0` nothing at that name.
//! - `B1` a regular file holding exactly the bytes Okilum generates. The first
//!   line carries a SHA-256 of the rest, and the rest must be the canonical
//!   form for the key and command it names. An edited command or key, an extra
//!   line, or an older header fails this check.
//! - `BF` the user's: no Okilum marker in the bytes (UTF-8 or not), or not a
//!   regular file (a symlink, even a dangling one).
//! - `BT` a regular file that carries Okilum's marker but is not `B1`.
//!
//! # Operations
//!
//! Enable and key change use the layout Hyprland reads (`hyprland.lua`
//! first). Refresh (startup, launch target moved) uses the same layout.
//! Disable and uninstall check both syntaxes, whether or not the main config
//! still exists: a user may have renamed `hyprland.conf` to a backup.
//!
//! | M  | B  | enable / key change               | refresh                         | disable / uninstall           |
//! |----|----|-----------------------------------|---------------------------------|-------------------------------|
//! | M0 | *  | refuse: no Hyprland config        | nothing to do (also for `BT`)   | see the B column alone        |
//! | M0 | B0 | –                                 | –                               | nothing to do                 |
//! | M0 | B1 | –                                 | –                               | remove B                      |
//! | M0 | BF | –                                 | –                               | leave B alone                 |
//! | M1 | B0 | create B, add the block           | refuse: not installed           | nothing to do                 |
//! | M1 | B1 | replace B if it differs, add block| refuse: block missing           | remove B                      |
//! | M1 | BF | refuse: B is the user's           | refuse                          | leave B alone                 |
//! | M2 | B0 | create B (repair)                 | refuse: B missing               | remove the block              |
//! | M2 | B1 | replace B if it differs           | see "Refresh" below             | remove the block, then B      |
//! | M2 | BF | refuse: B is the user's           | refuse                          | refuse: block includes it     |
//! | *  | BT | refuse                            | refuse                          | refuse                        |
//! | MX | *  | refuse                            | refuse                          | refuse                        |
//!
//! The `M0` row wins over `* BT` for enable and refresh: without a main
//! config Hyprland reads no binding file, so refresh has nothing to keep
//! current and leaves `B` alone. For disable and uninstall `M0` defers to
//! the `B` column, so `M0 BT` refuses there.
//!
//! `M2` with an indented block (only whitespace added around the three lines)
//! follows the `M2` rows; any other change to them is `MX`.
//!
//! Refresh on `M2 B1` compares the command in `B` with the current launch
//! command:
//! - same: `B` stays;
//! - different: `B` is rewritten with the current command;
//! - different, and `hyprland.conf` cannot run the current command (it
//!   contains `#` or `$`; Hyprlang cuts a line at `#`, even inside quotes):
//!   refuse, `B` stays, and the error says the shortcut still starts the old
//!   location.
//!
//! With Hyprland's IPC socket available, enable refuses a key another bind
//! uses, and after the change (also when no file changed) it reloads and runs
//! the same check as refresh, described below. Disable reloads when it
//! changed a file, a reload is pending or the compositor still has Okilum's
//! bind, and requires that bind to be gone: Hyprland answers `ok` to `reload`
//! even when a config error makes it keep the old binds. A failed check undoes
//! the change like a failed write.
//!
//! Refresh checks the running compositor every time, not only after it
//! rewrote `B`, so a reload that failed at an earlier launch is retried: it
//! requires exactly one bind on the key with Okilum's description, and for
//! `hyprland.conf` that bind's command must be the current one. The IPC
//! cannot show the command of a Lua bind, and Hyprland keeps every old bind
//! when `hyprland.lua` fails to load, so for Lua `hyprctl configerrors` must
//! be empty. If the check fails, refresh reloads once and checks again; if
//! it still fails, refresh reports it and keeps the rewritten `B`, the only
//! binding that can start Okilum once Hyprland loads its config again.
//!
//! # Reload pending
//!
//! Hyprland reloads on its own when the main config changes, but it does not
//! watch a file loaded with `pcall(dofile, ...)`, and a Lua bind looks the
//! same in the IPC whatever command it runs. So a rewritten `B` that nobody
//! reloaded is invisible: the bytes on disk are current, the bind is there,
//! `j/configerrors` is empty, and the shortcut still starts the old path.
//!
//! Okilum therefore records "reload pending" in its own state folder (never
//! in the user's config) before it changes a file. The record is removed in
//! one place only, [`Pending::confirmed`]: after Okilum reloaded Hyprland and
//! the check of the result passed.
//!
//! | pending | IPC | enable / key change                | refresh (`M2 B1`)                    | disable           |
//! |---------|-----|------------------------------------|--------------------------------------|-------------------|
//! | any     | no  | change files; set if one changed;  | rewrite if needed, set if rewritten; | remove files;     |
//! |         |     | set → [`ReloadPending`]            | set → [`ReloadPending`]              | set → [`ReloadPending`] |
//! | no      | yes | change files, reload, check; clear | check, reload only if the check fails| reload if needed, |
//! |         |     |                                    |                                      | check; clear      |
//! | yes     | yes | change files, reload, check; clear | always reload, then check; clear     | reload, check;    |
//! |         |     |                                    |                                      | clear             |
//!
//! [`ReloadPending`] means the files are changed and stay changed: the caller
//! stores the new setting and shows the message, it does not undo anything.
//! Everything else keeps the record, including a failed reload or check and
//! an interruption between the change and the reload. Without IPC, disable
//! records a reload even when the files are already gone: the compositor can
//! still be running the old binding.
//!
//! # Applying a change
//!
//! Every decision is made on the bytes read first. Each file change is then
//! one atomic operation on the path, and the entry it displaces is checked
//! against those bytes afterwards, so a dotfile manager writing at the same
//! moment never loses its file:
//! - create: a staged file is linked in without replacing anything, not even
//!   a dangling symlink;
//! - replace: a staged file is exchanged with the entry (`RENAME_EXCHANGE`),
//!   so the path never goes missing. If the displaced entry is not what was
//!   checked, it is exchanged back. A file system without the exchange
//!   refuses;
//! - remove: the entry is renamed aside, then deleted only if it is what was
//!   checked; otherwise it goes back without overwriting a newer file.
//!
//! This covers a writer that replaces the path. A writer that edits the file
//! in place and still holds it open can write after the check; that edit goes
//! with the replaced or removed file.
//!
//! Something Okilum cannot put back stays beside the config under a
//! `.okilum-new-draft-*` name that the error message reports.
//!
//! Enable writes B before the block, and disable removes the block before B,
//! so an include never points at a missing file. A failed step or check undoes
//! the earlier steps in reverse: the binding goes back before its include. If
//! one undo meets a conflict, the remaining undos for that syntax stop, so an
//! include is never reattached to a file that is not there. The other syntax
//! is undone anyway, and the error is an [`IncompleteRollback`] carrying the
//! original failure. The caller then keeps the recorded state (a disable
//! intent is retried at the next launch; an enabled shortcut stays recorded
//! and refresh reports what is missing) instead of restoring the old setting.

use anyhow::{anyhow, bail, ensure, Context as _};
use rustix::fs::{renameat_with, RenameFlags, CWD};
use rustix::io::Errno;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use std::fs;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

const OWNED: &str = "X-Okilum-Managed-Draft-Shortcut";
const BEGIN: &str =
    ">>> Okilum: New draft shortcut (managed by Okilum; turn it off in Okilum Settings) >>>";
const END: &str = "<<< Okilum: New draft shortcut <<<";
const DESCRIPTION: &str = "Okilum: New draft";
/// Prefix of the files Okilum stages, and of anything it has to set aside.
const TEMP_PREFIX: &str = ".okilum-new-draft-";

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

/// The main config of `syntax` in `directory`, resolved through symlinks,
/// or `None` (`M0`) when it is missing or not a regular file.
fn main_config(directory: &Path, syntax: Syntax) -> anyhow::Result<Option<PathBuf>> {
    let candidate = directory.join(syntax.main_name());
    if !candidate.is_file() {
        return Ok(None);
    }
    fs::canonicalize(&candidate)
        .map(Some)
        .with_context(|| format!("Could not resolve {}", candidate.display()))
}

/// The layout Hyprland reads: `hyprland.lua` first, then `hyprland.conf`.
fn layout(directory: &Path) -> anyhow::Result<Option<Layout>> {
    for syntax in SYNTAXES {
        if let Some(main) = main_config(directory, syntax)? {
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

    /// The app's Settings text (`Ctrl+Alt+N`).
    pub fn label(self) -> String {
        let key = char::from(self.key).to_string();
        [
            (self.control, "Ctrl"),
            (self.alt, "Alt"),
            (self.shift, "Shift"),
            (self.super_key, "Super"),
        ]
        .into_iter()
        .filter_map(|(active, name)| active.then_some(name))
        .chain(std::iter::once(key.as_str()))
        .collect::<Vec<_>>()
        .join("+")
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

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The binding file without its first line.
fn binding_body(syntax: Syntax, key: Shortcut, command: &str) -> String {
    let comment = syntax.comment();
    let note = format!(
        "{comment} Okilum writes and removes this file. Change the shortcut in Okilum Settings.\n"
    );
    let key_name = char::from(key.key).to_string();
    match syntax {
        Syntax::Lua => {
            let mut combo = key.hyprland_modifiers();
            combo.push(&key_name);
            format!(
                "{note}hl.bind({}, hl.dsp.exec_cmd({}), {{ description = {} }})\n",
                lua_string(&combo.join(" + ")),
                lua_string(command),
                lua_string(DESCRIPTION),
            )
        }
        Syntax::Conf => format!(
            "{note}bindd = {}, {key_name}, {DESCRIPTION}, exec, {command}\n",
            key.hyprland_modifiers().join(" "),
        ),
    }
}

/// The first line names the SHA-256 of the rest, so an edit that keeps the
/// header (a dotfile merge, a hand-changed command) no longer counts as
/// Okilum's.
fn binding_file(syntax: Syntax, key: Shortcut, command: &str) -> String {
    let body = binding_body(syntax, key, command);
    format!(
        "{} {OWNED} sha256={}\n{body}",
        syntax.comment(),
        sha256_hex(body.as_bytes())
    )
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

/// The key of a `B1` binding file: its digest matches and the whole file is
/// exactly what [`binding_file`] writes for the key and command it names.
fn generated(bytes: &[u8], syntax: Syntax) -> Option<Shortcut> {
    let text = std::str::from_utf8(bytes).ok()?;
    let (header, body) = text.split_once('\n')?;
    let digest = header.strip_prefix(&format!("{} {OWNED} sha256=", syntax.comment()))?;
    if digest != sha256_hex(body.as_bytes()) {
        return None;
    }
    let line = body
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
    (binding_file(syntax, key, &command).as_bytes() == bytes).then_some(key)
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

/// What every Okilum binding file name starts with, for both syntaxes.
const BINDING_STEM: &str = "okilum-new-draft";

/// What a main config holds of Okilum's.
enum Include {
    /// `M1`.
    Absent,
    /// `M2`, with the config as it is without the block.
    Present { rest: Vec<u8> },
}

/// Sorts a main config (any bytes) into `M1`/`M2`; `MX` is an error.
fn inspect_include(config: &[u8], syntax: Syntax, binding: &Path) -> anyhow::Result<Include> {
    let begin = format!("{} {BEGIN}", syntax.comment());
    let end = format!("{} {END}", syntax.comment());
    let lines: Vec<&[u8]> = config.split_inclusive(|byte| *byte == b'\n').collect();
    // Hyprland ignores the whitespace around a line, and so does Okilum.
    let is = |line: &[u8], text: &str| line.trim_ascii() == text.as_bytes();
    let Some(start) = lines.iter().position(|line| is(line, &begin)) else {
        ensure!(
            !lines.iter().any(|line| is(line, &end)),
            "The Okilum block in the Hyprland config is damaged; remove it by hand"
        );
        if let Some(line) = lines.iter().map(|line| line.trim_ascii()).find(|line| {
            !line.starts_with(syntax.comment().as_bytes())
                && line
                    .windows(BINDING_STEM.len())
                    .any(|window| window == BINDING_STEM.as_bytes())
        }) {
            bail!(
                "The Hyprland config refers to Okilum's shortcut file outside Okilum's block \
                 (`{}`), so Okilum cannot tell whether Hyprland still loads it; remove that \
                 line by hand and try again",
                String::from_utf8_lossy(line)
            );
        }
        return Ok(Include::Absent);
    };
    let Some(length) = lines[start..].iter().position(|line| is(line, &end)) else {
        bail!("The Okilum block in the Hyprland config is damaged; remove it by hand");
    };
    let include = include_line(syntax, binding).ok();
    ensure!(
        length == 2 && include.is_some_and(|line| is(lines[start + 1], &line)),
        "The Okilum block in the Hyprland config holds lines Okilum did not write; \
         move them out of the block or remove the block by hand"
    );
    let mut rest = lines[..start].concat();
    rest.extend(lines[start + length + 1..].concat());
    ensure!(
        matches!(inspect_include(&rest, syntax, binding)?, Include::Absent),
        "The Hyprland config has more than one Okilum block; remove them by hand"
    );
    Ok(Include::Present { rest })
}

/// [`inspect_include`] for the main config at `main`; the message names it.
fn inspect_main(
    main: &Path,
    config: &[u8],
    syntax: Syntax,
    binding: &Path,
) -> anyhow::Result<Include> {
    inspect_include(config, syntax, binding).map_err(|error| anyhow!("{}: {error}", main.display()))
}

fn with_block(config: &[u8], block: &str) -> Vec<u8> {
    let mut next = config.to_vec();
    if !next.is_empty() && !next.ends_with(b"\n") {
        next.push(b'\n');
    }
    next.extend_from_slice(block.as_bytes());
    next
}

/// What sits at a path, read without following a symlink there.
#[derive(Debug, Eq, PartialEq)]
enum Found {
    Regular(Vec<u8>),
    /// A symlink (even a dangling one), folder, FIFO or device.
    Other,
}

fn read_entry(path: &Path) -> std::io::Result<Option<Found>> {
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => return Ok(Some(Found::Other)),
        Err(error) => return Err(error),
    };
    if !file.metadata()?.file_type().is_file() {
        return Ok(Some(Found::Other));
    }
    let mut bytes = Vec::new();
    (&file).read_to_end(&mut bytes)?;
    Ok(Some(Found::Regular(bytes)))
}

/// What sits at the reserved binding file name.
enum Binding {
    /// `B0`.
    Missing,
    /// `B1`: the bytes, kept for the check at the change, and the key.
    Owned { bytes: Vec<u8>, key: Shortcut },
    /// `BF`.
    Foreign,
    /// `BT`.
    Tampered,
}

fn inspect_binding(path: &Path, syntax: Syntax) -> anyhow::Result<Binding> {
    let found = read_entry(path).with_context(|| format!("Could not read {}", path.display()))?;
    Ok(match found {
        None => Binding::Missing,
        Some(Found::Other) => Binding::Foreign,
        Some(Found::Regular(bytes)) => match generated(&bytes, syntax) {
            Some(key) => Binding::Owned { bytes, key },
            None if bytes
                .windows(OWNED.len())
                .any(|window| window == OWNED.as_bytes()) =>
            {
                Binding::Tampered
            }
            None => Binding::Foreign,
        },
    })
}

fn tampered(path: &Path) -> anyhow::Error {
    anyhow!(
        "{} carries Okilum's header but holds lines Okilum did not write; \
         move them to another file or delete the file by hand",
        path.display()
    )
}

fn parent(path: &Path) -> anyhow::Result<&Path> {
    path.parent()
        .context("Hyprland config has no parent folder")
}

// Tests replace a file here, right before Okilum changes the path, the way
// a dotfile manager writing at the same moment would.
#[cfg(test)]
type RaceHook = Box<dyn FnMut(&Path)>;

#[cfg(test)]
thread_local! {
    static RACE: std::cell::RefCell<Option<RaceHook>> = const { std::cell::RefCell::new(None) };
}

fn race_point(_path: &Path) {
    #[cfg(test)]
    RACE.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook(_path);
        }
    });
}

fn stage(path: &Path, contents: &[u8], mode: u32) -> anyhow::Result<tempfile::NamedTempFile> {
    let mut temp = tempfile::Builder::new()
        .prefix(TEMP_PREFIX)
        .tempfile_in(parent(path)?)?;
    temp.write_all(contents)?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(mode & 0o7777))?;
    temp.as_file().sync_all()?;
    Ok(temp)
}

fn unsupported(errno: Errno) -> bool {
    errno == Errno::INVAL || errno == Errno::NOSYS || errno == Errno::OPNOTSUPP
}

/// Moves `from` to `to` without replacing anything at `to`.
fn move_noclobber(from: &Path, to: &Path) -> std::io::Result<()> {
    match renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(()),
        Err(errno) if unsupported(errno) => {
            fs::hard_link(from, to)?;
            fs::remove_file(from)
        }
        Err(errno) => Err(errno.into()),
    }
}

fn exchange(staged: &Path, path: &Path) -> anyhow::Result<()> {
    renameat_with(CWD, staged, CWD, path, RenameFlags::EXCHANGE).map_err(|errno| {
        if errno == Errno::NOENT {
            anyhow!("{} changed while Okilum was updating it", path.display())
        } else if unsupported(errno) {
            anyhow!(
                "The file system holding {} cannot replace it atomically; Okilum left it unchanged",
                path.display()
            )
        } else {
            anyhow::Error::from(std::io::Error::from(errno))
                .context(format!("Could not update {}", path.display()))
        }
    })
}

fn holds(path: &Path, expected: &[u8]) -> bool {
    matches!(read_entry(path), Ok(Some(Found::Regular(bytes))) if bytes == expected)
}

/// Creates `path`; fails when anything is there, even a dangling symlink.
fn create(path: &Path, contents: &[u8]) -> anyhow::Result<()> {
    let staged = stage(path, contents, 0o644)?;
    race_point(path);
    staged.persist_noclobber(path).map_err(|error| {
        if error.error.kind() == std::io::ErrorKind::AlreadyExists {
            anyhow!(
                "{} appeared while Okilum was writing it; it was left as it is",
                path.display()
            )
        } else {
            anyhow::Error::from(error.error).context(format!("Could not write {}", path.display()))
        }
    })?;
    Ok(())
}

/// Puts `contents` at `path` in place of a regular file holding exactly
/// `expected`. The path never goes missing; a displaced entry that is not
/// `expected` goes back.
fn swap(path: &Path, expected: &[u8], contents: &[u8]) -> anyhow::Result<()> {
    let mode = fs::symlink_metadata(path)
        .with_context(|| format!("Could not read {}", path.display()))?
        .mode();
    let staged = stage(path, contents, mode)?;
    let ours = staged.as_file().metadata()?;
    // Deleted by hand from here: after the exchange this name holds the
    // displaced entry, which is never deleted before it is checked.
    let displaced = staged.into_temp_path().keep()?;
    race_point(path);
    if let Err(error) = exchange(&displaced, path) {
        let _ = fs::remove_file(&displaced);
        return Err(error);
    }
    if holds(&displaced, expected) {
        return fs::remove_file(&displaced)
            .with_context(|| format!("Could not remove {}", displaced.display()));
    }
    if exchange(&displaced, path).is_err() {
        bail!(
            "{} changed while Okilum was updating it; the changed file is at {}",
            path.display(),
            displaced.display()
        );
    }
    let back = fs::symlink_metadata(&displaced);
    if back.is_ok_and(|meta| meta.dev() == ours.dev() && meta.ino() == ours.ino()) {
        fs::remove_file(&displaced)?;
        bail!(
            "{} changed while Okilum was updating it; it was left as it is",
            path.display()
        );
    }
    bail!(
        "{} changed twice while Okilum was updating it; the newer file is at {}",
        path.display(),
        displaced.display()
    )
}

/// Removes `path` if it is a regular file holding exactly `expected`. The
/// entry is renamed aside first, so the file checked is the file removed;
/// anything else goes back without replacing a newer file. Returns `false`
/// when nothing was there any more.
fn remove(path: &Path, expected: &[u8]) -> anyhow::Result<bool> {
    // An empty placeholder Okilum owns; the rename replaces only it.
    let displaced = tempfile::Builder::new()
        .prefix(TEMP_PREFIX)
        .tempfile_in(parent(path)?)?
        .into_temp_path()
        .keep()?;
    race_point(path);
    if let Err(error) = fs::rename(path, &displaced) {
        let _ = fs::remove_file(&displaced);
        if error.kind() == std::io::ErrorKind::NotFound {
            return Ok(false);
        }
        return Err(error).with_context(|| format!("Could not remove {}", path.display()));
    }
    if holds(&displaced, expected) {
        fs::remove_file(&displaced)
            .with_context(|| format!("Could not remove {}", displaced.display()))?;
        return Ok(true);
    }
    match move_noclobber(&displaced, path) {
        Ok(()) => bail!(
            "{} changed while Okilum was removing it; it was left as it is",
            path.display()
        ),
        Err(_) => bail!(
            "{} changed while Okilum was removing it and a newer file took its place; \
             the changed file is at {}",
            path.display(),
            displaced.display()
        ),
    }
}

enum Change {
    Create(Vec<u8>),
    Swap { before: Vec<u8>, after: Vec<u8> },
    Remove(Vec<u8>),
}

/// One file change of a plan. Steps of one syntax depend on each other.
struct Step {
    syntax: Syntax,
    path: PathBuf,
    change: Change,
}

impl Step {
    /// Whether the path changed. All or nothing.
    fn apply(&self) -> anyhow::Result<bool> {
        match &self.change {
            Change::Create(contents) => create(&self.path, contents).map(|()| true),
            Change::Swap { before, after } => swap(&self.path, before, after).map(|()| true),
            Change::Remove(contents) => remove(&self.path, contents),
        }
    }

    fn undo(&self) -> anyhow::Result<()> {
        match &self.change {
            Change::Create(contents) => remove(&self.path, contents).map(drop),
            Change::Swap { before, after } => swap(&self.path, after, before),
            Change::Remove(contents) => create(&self.path, contents),
        }
    }
}

/// The change could not be undone completely. The caller keeps its recorded
/// state, so a disable is retried and refresh reports what is missing.
#[derive(Debug)]
pub struct IncompleteRollback {
    failure: anyhow::Error,
    conflicts: Vec<anyhow::Error>,
}

impl std::fmt::Display for IncompleteRollback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:#}\nOkilum could not undo all of its Hyprland changes:",
            self.failure
        )?;
        for conflict in &self.conflicts {
            write!(f, "\n- {conflict:#}")?;
        }
        write!(
            f,
            "\nTurn the shortcut off in Settings to remove what Okilum wrote."
        )
    }
}

impl std::error::Error for IncompleteRollback {}

/// Whether `error` left the Hyprland files partly changed.
pub fn rollback_incomplete(error: &anyhow::Error) -> bool {
    error.downcast_ref::<IncompleteRollback>().is_some()
}

/// Undo the applied steps in reverse. After a conflict the remaining steps of
/// that syntax stay as they are, so an include is never reattached to a
/// missing file; the other syntax is still undone.
fn undo(steps: &[&Step]) -> Vec<anyhow::Error> {
    let mut conflicts = Vec::new();
    let mut stuck = Vec::new();
    for step in steps.iter().rev() {
        if stuck.contains(&step.syntax) {
            conflicts.push(anyhow!(
                "{} was left as it is, because an earlier undo for it failed",
                step.path.display()
            ));
            continue;
        }
        if let Err(error) = step.undo() {
            conflicts.push(error);
            stuck.push(step.syntax);
        }
    }
    conflicts
}

/// Applies `steps` in order, then `check`s the compositor (when reachable)
/// with whether anything changed. Any failure undoes what was applied.
/// Returns the paths that changed.
fn transact(
    steps: &[Step],
    socket: Option<&Path>,
    check: impl FnOnce(&Path, bool) -> anyhow::Result<()>,
) -> anyhow::Result<Vec<PathBuf>> {
    let mut applied = Vec::new();
    let outcome = (|| {
        for step in steps {
            if step.apply()? {
                applied.push(step);
            }
        }
        socket.map_or(Ok(()), |socket| check(socket, !applied.is_empty()))
    })();
    let Err(failure) = outcome else {
        return Ok(applied.iter().map(|step| step.path.clone()).collect());
    };
    let conflicts = undo(&applied);
    if let (Some(socket), false) = (socket, applied.is_empty()) {
        // Best effort: Hyprland may have picked up the files on its own.
        let _ = reload(socket);
    }
    Err(if conflicts.is_empty() {
        failure
    } else {
        IncompleteRollback { failure, conflicts }.into()
    })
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
    #[serde(default)]
    dispatcher: String,
    #[serde(default)]
    arg: String,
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

/// Okilum's record that the binding on disk may not be what Hyprland runs
/// (module doc, "Reload pending"). A file in Okilum's state folder.
#[derive(Clone, Copy)]
struct Pending<'a>(&'a Path);

impl Pending<'_> {
    /// An unreadable record counts as set: a reload too many costs nothing.
    fn is_set(self) -> bool {
        fs::symlink_metadata(self.0).map_or_else(
            |error| error.kind() != std::io::ErrorKind::NotFound,
            |_| true,
        )
    }

    fn set(self) -> anyhow::Result<()> {
        let write = || -> std::io::Result<()> {
            fs::create_dir_all(parent(self.0).map_err(std::io::Error::other)?)?;
            fs::write(
                self.0,
                "Okilum changed its Hyprland New draft binding and has not seen Hyprland reload it.\n",
            )
        };
        write().with_context(|| format!("Could not write {}", self.0.display()))
    }

    /// The only way the record goes: `checked` is the result of the check
    /// that ran after Okilum reloaded Hyprland. Best effort: the change is
    /// in place, and a record left behind costs one reload.
    fn confirmed(self, checked: &anyhow::Result<()>) {
        if checked.is_ok() {
            let _ = fs::remove_file(self.0);
        }
    }
}

/// The binding on disk is current, but Okilum could not reach Hyprland to
/// reload it (module doc, "Reload pending"). The change itself succeeded: the
/// caller keeps it and shows this message instead of reporting success.
#[derive(Debug)]
pub struct ReloadPending;

impl std::fmt::Display for ReloadPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "The New draft shortcut will apply after Hyprland reloads its config: Okilum updated \
             it but could not reach Hyprland to reload it. Run `hyprctl reload`, or start Okilum \
             from the Hyprland session",
        )
    }
}

impl std::error::Error for ReloadPending {}

/// Whether `error` is [`ReloadPending`]: the change is in place and waits for
/// a reload.
pub fn reload_is_pending(error: &anyhow::Error) -> bool {
    error.downcast_ref::<ReloadPending>().is_some()
}

/// Whether the running compositor still has Okilum's binding.
fn ours_live(socket: &Path) -> anyhow::Result<bool> {
    Ok(binds(socket)?
        .iter()
        .any(|bind| bind.description == DESCRIPTION))
}

/// Whether `syntax` runs `command` as written: Hyprlang cuts a line at `#`,
/// even inside quotes, and expands `$` variables.
fn bindable(syntax: Syntax, command: &str) -> bool {
    syntax == Syntax::Lua || !command.contains(['#', '$'])
}

/// The errors Hyprland reports for its config (`hyprctl configerrors`).
fn config_errors(socket: &Path) -> anyhow::Result<Vec<String>> {
    let errors: Vec<String> = serde_json::from_str(&request(socket, "j/configerrors")?)
        .context("Could not read Hyprland's config errors")?;
    Ok(errors
        .into_iter()
        .filter(|error| !error.trim().is_empty())
        .collect())
}

/// Checks that the running compositor starts `command` on `key`. The IPC
/// cannot show a Lua bind's command, and Hyprland keeps the old binds when
/// `hyprland.lua` fails to load, so for Lua the config must have no errors.
fn ensure_running(
    socket: &Path,
    syntax: Syntax,
    key: Shortcut,
    command: &str,
) -> anyhow::Result<()> {
    let binds = binds(socket)?;
    let matching = bound(&binds, key);
    let [bind] = matching.as_slice() else {
        bail!("Hyprland has not loaded the New draft shortcut; check `hyprctl configerrors`");
    };
    ensure!(
        bind.description == DESCRIPTION,
        "Hyprland has not loaded the New draft shortcut; check `hyprctl configerrors`"
    );
    match syntax {
        Syntax::Conf => ensure!(
            bind.dispatcher == "exec" && bind.arg.trim() == command.trim(),
            "Hyprland still runs `{}` for the New draft shortcut; fix the errors \
             `hyprctl configerrors` lists, then restart Okilum",
            bind.arg.trim()
        ),
        Syntax::Lua => {
            let errors = config_errors(socket)?;
            ensure!(
                errors.is_empty(),
                "Hyprland reports config errors, so the New draft shortcut may still start \
                 Okilum's previous location: {}. Fix them, then restart Okilum",
                errors.join("; ")
            );
        }
    }
    Ok(())
}

/// Okilum's "reload pending" record, beside `draft-shortcut.json` (`state`):
/// a rewritten binding Hyprland has not been seen to reload.
fn pending_record(state: &Path) -> PathBuf {
    state.with_file_name("draft-shortcut-hyprland-reload-pending")
}

/// Binds `shortcut` to `command` (`None` removes the binding). `state` is
/// `draft-shortcut.json`; the reload-pending record lives beside it.
pub fn set(
    shortcut: Option<Shortcut>,
    command: impl FnOnce() -> anyhow::Result<String>,
    state: &Path,
) -> anyhow::Result<()> {
    let pending = &pending_record(state);
    let directory = config_directory()?;
    let socket = socket();
    match shortcut {
        Some(key) => enable(
            &directory,
            key,
            &command()?,
            socket.as_deref(),
            Pending(pending),
        ),
        None => disable(&directory, socket.as_deref(), Some(Pending(pending))).map(drop),
    }
}

/// Enable and key change, per the table in the module doc.
fn enable(
    directory: &Path,
    key: Shortcut,
    command: &str,
    socket: Option<&Path>,
    pending: Pending,
) -> anyhow::Result<()> {
    let Some(layout) = layout(directory)? else {
        bail!("No Hyprland config found in {}", directory.display());
    };
    ensure!(
        bindable(layout.syntax, command),
        "Hyprland cannot bind a command containing # or $ in hyprland.conf"
    );
    let block = include_block(layout.syntax, &layout.binding)?;
    let binding = inspect_binding(&layout.binding, layout.syntax)?;
    let config = fs::read(&layout.main)
        .with_context(|| format!("Could not read {}", layout.main.display()))?;
    let include = inspect_main(&layout.main, &config, layout.syntax, &layout.binding)?;
    let contents = binding_file(layout.syntax, key, command).into_bytes();
    let mut steps = Vec::new();
    let binding_step = |change| Step {
        syntax: layout.syntax,
        path: layout.binding.clone(),
        change,
    };
    let ours = match binding {
        Binding::Missing => {
            steps.push(binding_step(Change::Create(contents)));
            None
        }
        Binding::Owned {
            bytes,
            key: written,
        } => {
            if bytes != contents {
                steps.push(binding_step(Change::Swap {
                    before: bytes,
                    after: contents,
                }));
            }
            Some(written)
        }
        Binding::Foreign => bail!(
            "{} exists and is not Okilum's; move it away to turn the shortcut on",
            layout.binding.display()
        ),
        Binding::Tampered => return Err(tampered(&layout.binding)),
    };
    if matches!(include, Include::Absent) {
        steps.push(Step {
            syntax: layout.syntax,
            path: layout.main.clone(),
            change: Change::Swap {
                after: with_block(&config, &block),
                before: config,
            },
        });
    }
    if let Some(socket) = socket {
        ensure_free(socket, key, ours)?;
    }
    if !steps.is_empty() {
        pending.set()?;
    }
    // Saving the same combination changes no file but still reloads and
    // runs the refresh check: a reload `ok` with the old bind still loaded
    // (a Lua syntax error elsewhere) must not count as current.
    let syntax = layout.syntax;
    transact(&steps, socket, |socket, _| {
        reload(socket)?;
        let checked = ensure_running(socket, syntax, key, command);
        pending.confirmed(&checked);
        checked
    })?;
    // Without IPC nobody reloaded: the change stands and waits for a reload.
    if socket.is_none() && pending.is_set() {
        return Err(ReloadPending.into());
    }
    Ok(())
}

/// The steps that remove Okilum's blocks and binding files, for both syntaxes,
/// per the table in the module doc. Everything is checked before anything is
/// changed.
fn removal_plan(directory: &Path) -> anyhow::Result<Vec<Step>> {
    let mut steps = Vec::new();
    for syntax in SYNTAXES {
        let binding_path = directory.join(syntax.binding_name());
        let mut include = None;
        if let Some(main) = main_config(directory, syntax)? {
            let config =
                fs::read(&main).with_context(|| format!("Could not read {}", main.display()))?;
            if let Include::Present { rest } = inspect_main(&main, &config, syntax, &binding_path)?
            {
                include = Some((main, config, rest));
            }
        }
        let binding = match inspect_binding(&binding_path, syntax)? {
            Binding::Missing => None,
            Binding::Owned { bytes, .. } => Some(bytes),
            Binding::Tampered => return Err(tampered(&binding_path)),
            Binding::Foreign => {
                if let Some((main, _, _)) = &include {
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
        if let Some((main, config, rest)) = include {
            steps.push(Step {
                syntax,
                path: main,
                change: Change::Swap {
                    before: config,
                    after: rest,
                },
            });
        }
        if let Some(bytes) = binding {
            steps.push(Step {
                syntax,
                path: binding_path,
                change: Change::Remove(bytes),
            });
        }
    }
    Ok(steps)
}

/// The files that removing the shortcut would change.
fn owned(directory: &Path) -> anyhow::Result<Vec<PathBuf>> {
    Ok(removal_plan(directory)?
        .into_iter()
        .map(|step| step.path)
        .collect())
}

/// Disable and uninstall. Returns the files it changed. `pending` is the
/// reload-pending record; uninstall removes Okilum's state folder instead.
fn disable(
    directory: &Path,
    socket: Option<&Path>,
    pending: Option<Pending>,
) -> anyhow::Result<Vec<PathBuf>> {
    let steps = removal_plan(directory)?;
    let mut flagged = pending.is_some_and(Pending::is_set);
    if let Some(pending) = pending.filter(|_| !flagged && (socket.is_none() || !steps.is_empty())) {
        pending.set()?;
        flagged = true;
    }
    let changed = transact(&steps, socket, |socket, changed| {
        if changed || flagged || ours_live(socket)? {
            reload(socket)?;
            let checked = ours_live(socket).and_then(|live| {
                ensure!(
                    !live,
                    "Hyprland kept the Okilum shortcut after reloading; fix the errors \
                     `hyprctl configerrors` lists and turn the shortcut off again"
                );
                Ok(())
            });
            if let Some(pending) = pending {
                pending.confirmed(&checked);
            }
            checked?;
        }
        Ok(())
    })?;
    if socket.is_none() && pending.is_some() {
        return Err(ReloadPending.into());
    }
    Ok(changed)
}

/// Keep an enabled binding pointing at `command` (startup, moved app).
/// `state` is `draft-shortcut.json`; the reload-pending record lives beside it.
pub fn refresh(
    command: impl FnOnce() -> anyhow::Result<String>,
    state: &Path,
) -> anyhow::Result<()> {
    refresh_in(
        &config_directory()?,
        command,
        socket().as_deref(),
        Pending(&pending_record(state)),
    )
}

/// Refresh, per the table in the module doc: an incomplete installation or a
/// compositor still running an old command is reported, not silently accepted.
fn refresh_in(
    directory: &Path,
    command: impl FnOnce() -> anyhow::Result<String>,
    socket: Option<&Path>,
    pending: Pending,
) -> anyhow::Result<()> {
    let Some(layout) = layout(directory)? else {
        return Ok(());
    };
    let config = fs::read(&layout.main)
        .with_context(|| format!("Could not read {}", layout.main.display()))?;
    let include = inspect_main(&layout.main, &config, layout.syntax, &layout.binding)?;
    let main = layout.main.display();
    let binding = layout.binding.display();
    match (include, inspect_binding(&layout.binding, layout.syntax)?) {
        (_, Binding::Tampered) => Err(tampered(&layout.binding)),
        (_, Binding::Foreign) => {
            bail!("{binding} is not Okilum's; move it away and turn the shortcut off and on again")
        }
        (Include::Present { .. }, Binding::Missing) => bail!(
            "The New draft shortcut file {binding} is missing; turn the shortcut off and on again"
        ),
        (Include::Absent, Binding::Owned { .. }) => bail!(
            "{main} no longer includes the New draft shortcut; turn the shortcut off and on again"
        ),
        (Include::Absent, Binding::Missing) => {
            bail!("The New draft shortcut is not in {main}; turn the shortcut off and on again")
        }
        (Include::Present { .. }, Binding::Owned { bytes, key }) => {
            let command = command()?;
            let contents = binding_file(layout.syntax, key, &command).into_bytes();
            let changed = contents != bytes;
            ensure!(
                !changed || bindable(layout.syntax, &command),
                "Okilum now starts with `{command}`, which {main} cannot run because it \
                 contains # or $; the New draft shortcut still starts the previous location. \
                 Move Okilum to a folder without # or $ in its path"
            );
            if changed {
                // Recorded first, so an interruption before the reload
                // still leaves it. A failed swap keeps it too.
                pending.set()?;
                swap(&layout.binding, &bytes, &contents)?;
            }
            let Some(socket) = socket else {
                // Hyprland does not watch `B`: the rewrite waits for a reload.
                return if pending.is_set() {
                    Err(ReloadPending.into())
                } else {
                    Ok(())
                };
            };
            // A pending rewrite is always reloaded: for Lua the IPC cannot
            // tell the old bind from the new one. Otherwise the check runs at
            // every launch, so a stale conf bind is caught too. A record is
            // only ever set together with a reload due, so with no record
            // and a passing check there is nothing to clear.
            if pending.is_set() || ensure_running(socket, layout.syntax, key, &command).is_err() {
                reload(socket)?;
                let checked = ensure_running(socket, layout.syntax, key, &command);
                pending.confirmed(&checked);
                checked?;
            }
            Ok(())
        }
    }
}

/// The key of the installed binding (`M2 B1` in the layout Hyprland reads),
/// or `None`. The app compares it with its stored setting: a Save
/// interrupted after the binding changed but before the setting was stored
/// leaves the binding newer than the setting.
pub fn installed() -> Option<Shortcut> {
    installed_in(&config_directory().ok()?)
}

fn installed_in(directory: &Path) -> Option<Shortcut> {
    let layout = layout(directory).ok()??;
    let config = fs::read(&layout.main).ok()?;
    let include = inspect_main(&layout.main, &config, layout.syntax, &layout.binding).ok()?;
    match (
        include,
        inspect_binding(&layout.binding, layout.syntax).ok()?,
    ) {
        (Include::Present { .. }, Binding::Owned { key, .. }) => Some(key),
        _ => None,
    }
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
        disable(&directory, socket().as_deref(), None)
    })
}

#[cfg(test)]
#[path = "draft_shortcut_hyprland_tests.rs"]
mod tests;
