//! Windows Shell Link (`.lnk`) shortcuts inside a vault (#4164).
//!
//! A `.lnk` file stays an ordinary vault file: it is not a symlink, not a
//! note, and is never indexed as its target. Opening one in the Reader reads
//! its target from the MS-SHLLINK binary format in pure Rust (no COM, no
//! shell): the `LinkInfo` local base path plus common path suffix, the
//! network share name, and the `StringData` relative path. A target that is a
//! Markdown note is shown read-only. Anything else (a folder, another file, a
//! network location) is described, never opened, executed, or launched, since
//! a shortcut can point at a program.
//!
//! [`resolve`] touches the file system, so callers run it off the UI thread.
//! A network target is reported without any file-system access at all.

use anyhow::{bail, ensure, Context, Result};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

/// Shortcut files are small; refuse anything larger before parsing.
pub const MAX_LINK_BYTES: u64 = 1024 * 1024;
/// Largest target note shown through a shortcut.
pub const MAX_TARGET_NOTE_BYTES: u64 = 8 * 1024 * 1024;

const HEADER_SIZE: u32 = 0x4C;
const LINK_CLSID: [u8; 16] = [
    0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
];

const HAS_LINK_TARGET_ID_LIST: u32 = 0x0000_0001;
const HAS_LINK_INFO: u32 = 0x0000_0002;
const HAS_NAME: u32 = 0x0000_0004;
const HAS_RELATIVE_PATH: u32 = 0x0000_0008;
const HAS_WORKING_DIR: u32 = 0x0000_0010;
const IS_UNICODE: u32 = 0x0000_0080;
const FORCE_NO_LINK_INFO: u32 = 0x0000_0100;

const VOLUME_ID_AND_LOCAL_BASE_PATH: u32 = 0x1;
const COMMON_NETWORK_RELATIVE_LINK_AND_PATH_SUFFIX: u32 = 0x2;

/// Whether `path` names a Windows shortcut file (by extension, any case).
pub fn is_shell_link(path: impl AsRef<Path>) -> bool {
    path.as_ref()
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
}

/// The target fields of a parsed shortcut. Paths are as stored, in Windows
/// form (`\` separators).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShellLink {
    /// `LocalBasePath` + `CommonPathSuffix`, e.g. `C:\Notes\Plan.md`.
    pub local_path: Option<String>,
    /// `NetName` + `CommonPathSuffix`, e.g. `\\server\share\Plan.md`.
    pub network_path: Option<String>,
    /// `StringData` relative path, relative to the `.lnk` file's folder.
    pub relative_path: Option<String>,
    pub working_dir: Option<String>,
}

/// What a shortcut points at, as far as Okilum will follow it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkTarget {
    /// A Markdown note; shown read-only.
    Note(PathBuf),
    /// A folder; described and revealable, never opened.
    Folder(PathBuf),
    /// Some other file (possibly a program); described and revealable only.
    File(PathBuf),
    /// A network location. Not accessed at all.
    Network(String),
    /// The stored target does not exist here. Carries its display form.
    Missing(String),
    /// The shortcut file could not be read or parsed.
    Unreadable(String),
}

impl LinkTarget {
    /// One-sentence status the shortcut view shows for this target.
    pub fn message(&self) -> String {
        match self {
            Self::Note(_) => "Opened through a Windows shortcut. Read-only.".into(),
            // The shortcut view shows the target path on its own line.
            Self::Folder(_) => {
                "This shortcut points to a folder. Okilum doesn't open folders from shortcuts."
                    .into()
            }
            Self::File(_) => {
                "Okilum only opens shortcuts to Markdown notes and never runs a shortcut's target."
                    .into()
            }
            Self::Network(_) => {
                "This shortcut points to a network location. Okilum doesn't open network shortcut targets."
                    .into()
            }
            Self::Missing(_) => "This shortcut's target is missing.".into(),
            Self::Unreadable(reason) => format!("This shortcut couldn't be read: {reason}"),
        }
    }
}

/// Read and resolve the shortcut at `link`. Blocking; never on the UI thread.
pub fn resolve(link: &Path) -> LinkTarget {
    let parsed = match read_link(link) {
        Ok(parsed) => parsed,
        Err(error) => return LinkTarget::Unreadable(format!("{error:#}")),
    };
    resolve_parsed(link, &parsed)
}

fn read_link(link: &Path) -> Result<ShellLink> {
    let mut bytes = Vec::new();
    fs::File::open(link)
        .with_context(|| "the file can't be opened")?
        .take(MAX_LINK_BYTES + 1)
        .read_to_end(&mut bytes)
        .context("the file can't be read")?;
    ensure!(
        bytes.len() as u64 <= MAX_LINK_BYTES,
        "the file is too large for a shortcut"
    );
    parse(&bytes)
}

/// Resolve already-parsed fields relative to the shortcut at `link`.
pub fn resolve_parsed(link: &Path, parsed: &ShellLink) -> LinkTarget {
    let network = parsed
        .network_path
        .clone()
        .or_else(|| parsed.local_path.clone().filter(|path| is_unc(path)));
    let mut candidates = Vec::new();
    if let Some(local) = parsed.local_path.as_deref().filter(|path| !is_unc(path)) {
        if let Some(path) = absolute_on_this_os(local) {
            candidates.push(path);
        }
    }
    if let Some(relative) = parsed.relative_path.as_deref() {
        if let Some(path) = relative_to(link, relative) {
            candidates.push(path);
        }
    }
    if candidates.is_empty() {
        if let Some(network) = network {
            return LinkTarget::Network(network);
        }
    }
    for candidate in &candidates {
        let Ok(meta) = fs::metadata(candidate) else {
            continue;
        };
        if meta.is_dir() {
            return LinkTarget::Folder(candidate.clone());
        }
        let markdown = candidate
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
        return if meta.is_file() && markdown {
            LinkTarget::Note(candidate.clone())
        } else {
            LinkTarget::File(candidate.clone())
        };
    }
    if let Some(network) = network {
        return LinkTarget::Network(network);
    }
    let shown = parsed
        .local_path
        .clone()
        .or_else(|| parsed.relative_path.clone());
    match shown {
        Some(shown) => LinkTarget::Missing(shown),
        None => LinkTarget::Unreadable("it names no file-system target".into()),
    }
}

/// Bytes of a [`LinkTarget::Note`] target, bounded by [`MAX_TARGET_NOTE_BYTES`].
pub fn read_target_note(path: &Path) -> Result<String> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .context("The target note can't be opened")?
        .take(MAX_TARGET_NOTE_BYTES + 1)
        .read_to_end(&mut bytes)
        .context("The target note can't be read")?;
    ensure!(
        bytes.len() as u64 <= MAX_TARGET_NOTE_BYTES,
        "The target note is too large to show through a shortcut"
    );
    let text = String::from_utf8_lossy(&bytes);
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned())
}

fn is_unc(path: &str) -> bool {
    path.starts_with(r"\\") || path.starts_with("//")
}

/// A stored `C:\…` path is absolute only on Windows; elsewhere it cannot name
/// a local file, so it is skipped rather than joined.
fn absolute_on_this_os(stored: &str) -> Option<PathBuf> {
    let path = PathBuf::from(native_separators(stored));
    path.is_absolute().then_some(path)
}

fn relative_to(link: &Path, relative: &str) -> Option<PathBuf> {
    let relative = native_separators(relative);
    let relative = Path::new(&relative);
    if relative.is_absolute() || relative.has_root() {
        return None;
    }
    // Lexically drop `.` so the shown target reads `vault/archive/Plan.md`;
    // `..` stays for the file system to resolve.
    let mut joined = link.parent()?.to_path_buf();
    for component in relative.components() {
        match component {
            std::path::Component::CurDir => {}
            other => joined.push(other),
        }
    }
    Some(joined)
}

fn native_separators(path: &str) -> String {
    if cfg!(windows) {
        path.to_owned()
    } else {
        path.replace('\\', "/")
    }
}

/// Parse MS-SHLLINK bytes (header, optional ID list, LinkInfo, StringData).
/// ExtraData blocks are not read.
pub fn parse(bytes: &[u8]) -> Result<ShellLink> {
    let mut reader = Cursor { bytes, at: 0 };
    ensure!(
        reader.u32()? == HEADER_SIZE,
        "the file is not a Windows shortcut"
    );
    ensure!(
        reader.take(16)? == LINK_CLSID,
        "the file is not a Windows shortcut"
    );
    let flags = reader.u32()?;
    reader.seek(HEADER_SIZE as usize)?;
    if flags & HAS_LINK_TARGET_ID_LIST != 0 {
        let size = reader.u16()? as usize;
        reader.take(size)?;
    }
    let mut link = ShellLink::default();
    if flags & HAS_LINK_INFO != 0 {
        // LinkInfoSize counts itself; offsets inside are from its first byte.
        let size = Cursor {
            bytes,
            at: reader.at,
        }
        .u32()? as usize;
        ensure!(size >= 0x1C, "the shortcut's link information is damaged");
        let info = reader.take(size)?;
        if flags & FORCE_NO_LINK_INFO == 0 {
            parse_link_info(info, &mut link)?;
        }
    }
    let unicode = flags & IS_UNICODE != 0;
    if flags & HAS_NAME != 0 {
        reader.string_data(unicode)?;
    }
    if flags & HAS_RELATIVE_PATH != 0 {
        link.relative_path = Some(reader.string_data(unicode)?).filter(|s| !s.is_empty());
    }
    if flags & HAS_WORKING_DIR != 0 {
        link.working_dir = Some(reader.string_data(unicode)?).filter(|s| !s.is_empty());
    }
    Ok(link)
}

fn parse_link_info(info: &[u8], link: &mut ShellLink) -> Result<()> {
    let field = |at: usize| -> Result<u32> { Cursor { bytes: info, at }.u32() };
    let header_size = field(4)? as usize;
    let info_flags = field(8)?;
    let local_base_offset = field(16)? as usize;
    let network_offset = field(20)? as usize;
    let suffix_offset = field(24)? as usize;
    let (local_unicode, suffix_unicode) = if header_size >= 0x24 {
        (field(28)? as usize, field(32)? as usize)
    } else {
        (0, 0)
    };
    let suffix = if suffix_unicode != 0 {
        utf16z(info, suffix_unicode)?
    } else if suffix_offset != 0 {
        ansiz(info, suffix_offset)?
    } else {
        String::new()
    };
    if info_flags & VOLUME_ID_AND_LOCAL_BASE_PATH != 0 {
        let base = if local_unicode != 0 {
            utf16z(info, local_unicode)?
        } else {
            ansiz(info, local_base_offset)?
        };
        if !base.is_empty() {
            link.local_path = Some(join_windows(&base, &suffix));
        }
    }
    if info_flags & COMMON_NETWORK_RELATIVE_LINK_AND_PATH_SUFFIX != 0 && network_offset != 0 {
        let net = info.get(network_offset..).context("damaged network link")?;
        let net_field = |at: usize| -> Result<u32> { Cursor { bytes: net, at }.u32() };
        let net_name_offset = net_field(8)? as usize;
        let name = if net_name_offset > 0x14 {
            utf16z(net, net_field(20)? as usize)?
        } else {
            ansiz(net, net_name_offset)?
        };
        if !name.is_empty() {
            link.network_path = Some(join_windows(&name, &suffix));
        }
    }
    Ok(())
}

fn join_windows(base: &str, suffix: &str) -> String {
    if suffix.is_empty() {
        base.to_owned()
    } else if base.ends_with('\\') {
        format!("{base}{suffix}")
    } else {
        format!("{base}\\{suffix}")
    }
}

/// NUL-terminated string in the system code page. ASCII is exact; other bytes
/// are read as Windows-1252/Latin-1, so a non-ASCII path may not resolve and
/// the relative path is tried next.
fn ansiz(bytes: &[u8], at: usize) -> Result<String> {
    let tail = bytes.get(at..).context("damaged shortcut string")?;
    let end = tail
        .iter()
        .position(|b| *b == 0)
        .context("unterminated shortcut string")?;
    Ok(tail[..end].iter().map(|b| char::from(*b)).collect())
}

fn utf16z(bytes: &[u8], at: usize) -> Result<String> {
    let tail = bytes.get(at..).context("damaged shortcut string")?;
    let units: Vec<u16> = tail
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|unit| *unit != 0)
        .collect();
    ensure!(
        units.len() * 2 + 2 <= tail.len(),
        "unterminated shortcut string"
    );
    String::from_utf16(&units).context("invalid shortcut string")
}

struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(len).context("damaged shortcut")?;
        let Some(slice) = self.bytes.get(self.at..end) else {
            bail!("the shortcut is truncated");
        };
        self.at = end;
        Ok(slice)
    }
    fn seek(&mut self, at: usize) -> Result<()> {
        ensure!(at <= self.bytes.len(), "the shortcut is truncated");
        self.at = at;
        Ok(())
    }
    fn u16(&mut self) -> Result<u16> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn string_data(&mut self, unicode: bool) -> Result<String> {
        let count = self.u16()? as usize;
        if unicode {
            let raw = self.take(count * 2)?;
            let units: Vec<u16> = raw
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .collect();
            String::from_utf16(&units).context("invalid shortcut string")
        } else {
            Ok(self.take(count)?.iter().map(|b| char::from(*b)).collect())
        }
    }
}

#[cfg(test)]
#[path = "shell_link_tests.rs"]
mod tests;
