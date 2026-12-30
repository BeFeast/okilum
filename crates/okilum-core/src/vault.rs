use crate::prose::prose_spans;
use crate::text_encoding::{self, TextEncoding};
use crate::vault_descriptor::{self, NestedBoundaries};
use anyhow::{Context, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};

mod attachment_index;
mod publication;
#[doc(hidden)]
pub use attachment_index::attachment_index_builds;
pub(crate) use attachment_index::AttachmentIndex;
pub use publication::Aliases;
pub mod warm;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

/// Convert an OS relative path into the canonical slash-separated note identity.
/// Only the platform separator changes; a literal Unix backslash stays literal.
pub fn note_path(path: &std::path::Path) -> String {
    path.to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/")
}

/// Lookup key for a path, file name or link target: Unicode NFC, then lowercase.
///
/// Stored identities keep the bytes the directory listing returned, so file I/O
/// opens the real file. Keys compare canonically equivalent spellings as equal:
/// macOS and Syncthing copies often store names decomposed (NFD, `и` + U+0306)
/// while Markdown text is composed (NFC, `й`), and a byte-for-byte key left
/// those links unresolved. Distinct files that share a key are ambiguous, never
/// silently one of them.
pub trait LinkKey {
    fn link_key(&self) -> String;
}

impl LinkKey for str {
    fn link_key(&self) -> String {
        use unicode_normalization::{is_nfc_quick, IsNormalized, UnicodeNormalization};
        if self.is_ascii() {
            return self.to_ascii_lowercase();
        }
        let lower = self.to_lowercase();
        if is_nfc_quick(lower.chars()) == IsNormalized::Yes {
            lower
        } else {
            lower.nfc().collect()
        }
    }
}

/// The composed (NFC) spelling of `text`, borrowed when it already is NFC.
/// Text Okilum writes, such as a completed link, uses this form; the name on
/// disk may be decomposed.
pub fn nfc(text: &str) -> std::borrow::Cow<'_, str> {
    use unicode_normalization::{is_nfc_quick, IsNormalized, UnicodeNormalization};
    if text.is_ascii() || is_nfc_quick(text.chars()) == IsNormalized::Yes {
        std::borrow::Cow::Borrowed(text)
    } else {
        std::borrow::Cow::Owned(text.nfc().collect())
    }
}

/// Case-, diacritic-, and normalization-insensitive search key (Unicode NFKD,
/// combining marks dropped, lowercased). Matches across scripts (Latin,
/// Cyrillic, etc.), diacritics (`café`/`cafe`, `ё`/`е`), and NFD/NFC forms.
pub fn fold_search(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    text.nfkd()
        .filter(|ch| {
            !matches!(
                *ch,
                '\u{0300}'..='\u{036F}'
                    | '\u{1AB0}'..='\u{1AFF}'
                    | '\u{1DC0}'..='\u{1DFF}'
                    | '\u{20D0}'..='\u{20FF}'
                    | '\u{FE20}'..='\u{FE2F}'
            )
        })
        .flat_map(char::to_lowercase)
        .collect()
}

/// Canonical vault root. On Windows a share root (`\\server\share`, or a mapped
/// drive resolving to one) canonicalizes to a bare UNC prefix without a root
/// directory, so `strip_prefix` of every descendant kept a leading separator and
/// all vault paths started with `/` (#922). Other roots are unchanged.
pub fn canonical_root(path: &Path) -> std::io::Result<PathBuf> {
    Ok(with_root_directory(path.canonicalize()?))
}

/// Give a bare Windows path prefix its root directory; identity elsewhere.
pub fn with_root_directory(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        use std::path::Component;
        let mut components = path.components();
        if matches!(components.next(), Some(Component::Prefix(_))) && components.next().is_none() {
            let mut rooted = path.into_os_string();
            rooted.push("\\");
            return PathBuf::from(rooted);
        }
    }
    path
}

/// Human-readable paths and error chains; keep verbatim prefixes for filesystem I/O.
pub fn display_path(path: &Path) -> String {
    plain_path(path).to_string_lossy().into_owned()
}

/// The path as the user knows it, for what is shown, copied or handed to another
/// program (#1391). On Windows `canonicalize` returns the verbatim form; this drops
/// its prefix: `\\?\C:\…` → `C:\…`, `\\?\UNC\server\share\…` → `\\server\share\…`.
/// Other verbatim forms (`\\?\Volume{…}`) have no plain spelling and stay. Okilum's
/// own filesystem I/O keeps the verbatim path. Other platforms: unchanged.
pub fn plain_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    if let Some(text) = path.to_str() {
        return PathBuf::from(strip_verbatim(text));
    }
    path.to_owned()
}

#[cfg(any(windows, test))]
fn strip_verbatim(path: &str) -> String {
    if let Some(share) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{share}");
    }
    match path.strip_prefix(r"\\?\") {
        Some(rest) if matches!(rest.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic()) => {
            rest.to_owned()
        }
        _ => path.to_owned(),
    }
}

pub fn display_error(message: &str) -> String {
    #[cfg(windows)]
    {
        display_windows_error(message)
    }
    #[cfg(not(windows))]
    {
        message.to_owned()
    }
}

#[cfg(any(windows, test))]
fn display_windows_error(message: &str) -> String {
    message.replace(r"\\?\UNC\", r"\\").replace(r"\\?\", "")
}

/// Keep the OS cause and explain names that Windows cannot open over SMB.
pub fn read_error(path: &Path, error: &std::io::Error) -> String {
    #[cfg(windows)]
    if error.raw_os_error() == Some(123) {
        return windows_name_error(&error.to_string(), long_windows_name(path).as_deref());
    }
    let _ = path;
    error.to_string()
}

#[cfg(any(windows, test))]
fn windows_name_error(cause: &str, original: Option<&Path>) -> String {
    let original = original
        .map(|path| format!(" Original name: {}.", display_path(path)))
        .unwrap_or_default();
    format!(
        "{cause} Name not valid on Windows (possibly an SMB short alias).{original} Rename the original file on the server or another platform."
    )
}

#[cfg(windows)]
fn long_windows_name(path: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;
    let input: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // Some SMB servers expose only the mangled alias. Recover a long name only
    // when the OS actually supplies one; do not infer it from an 8.3 basename.
    let needed = unsafe { GetLongPathNameW(input.as_ptr(), std::ptr::null_mut(), 0) };
    if needed == 0 || needed > 32768 {
        return None;
    }
    let mut output = vec![0; needed as usize];
    let written = unsafe { GetLongPathNameW(input.as_ptr(), output.as_mut_ptr(), needed) };
    if written == 0 || written >= needed {
        return None;
    }
    let long = PathBuf::from(std::ffi::OsString::from_wide(&output[..written as usize]));
    (long.file_name() != path.file_name()).then_some(long)
}

#[cfg(test)]
mod root_tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn windows_share_roots_gain_a_root_directory_so_vault_paths_are_relative() {
        // canonicalize() returns the verbatim form, which has no root directory.
        for bare in [r"\\?\UNC\10.10.0.35\qa516w"] {
            let root = with_root_directory(PathBuf::from(bare));
            assert_eq!(root.as_os_str(), &*format!("{bare}\\"));
            let note = root.join("notes").join("a.md");
            assert_eq!(note_path(note.strip_prefix(&root).unwrap()), "notes/a.md");
            // Positive control: the bare prefix is what produced "/notes/a.md".
            let bare = PathBuf::from(bare);
            assert_eq!(note_path(note.strip_prefix(&bare).unwrap()), "/notes/a.md");
        }
        for rooted in [
            r"\\10.10.0.35\qa516w",
            r"\\?\C:\vault",
            r"\\?\UNC\server\share\vault",
            r"C:\",
        ] {
            assert_eq!(
                with_root_directory(PathBuf::from(rooted)),
                PathBuf::from(rooted)
            );
        }
    }

    #[test]
    fn ordinary_roots_are_unchanged() {
        let root = std::env::temp_dir();
        assert_eq!(with_root_directory(root.clone()), root);
        assert_eq!(canonical_root(&root).unwrap(), root.canonicalize().unwrap());
    }
}

#[cfg(test)]
mod display_tests {
    /// #1391: «Copy absolute path» copied `\\?\C:\…`. The four prefix cases, plus a
    /// verbatim form that has no plain spelling.
    #[test]
    fn windows_verbatim_prefixes_become_plain_paths() {
        for (verbatim, plain) in [
            (r"\\?\C:\Users\qa\Notes\a.md", r"C:\Users\qa\Notes\a.md"),
            (
                r"\\?\UNC\server\share\Notes\a.md",
                r"\\server\share\Notes\a.md",
            ),
            (r"C:\Users\qa\Notes\a.md", r"C:\Users\qa\Notes\a.md"),
            (r"\\server\share\Notes\a.md", r"\\server\share\Notes\a.md"),
            (
                r"\\?\Volume{0b3c}\Notes\a.md",
                r"\\?\Volume{0b3c}\Notes\a.md",
            ),
        ] {
            assert_eq!(super::strip_verbatim(verbatim), plain);
        }
        #[cfg(windows)]
        {
            // A real canonicalized path: positive control that it is verbatim at all.
            let dir = std::env::temp_dir().canonicalize().unwrap();
            assert!(
                dir.to_str().unwrap().starts_with(r"\\?\"),
                "{}",
                dir.display()
            );
            let plain = super::plain_path(&dir);
            assert!(
                !plain.to_str().unwrap().starts_with(r"\\?\"),
                "{}",
                plain.display()
            );
            assert!(plain.is_dir() && plain.canonicalize().unwrap() == dir);
        }
        #[cfg(not(windows))]
        {
            let literal = std::path::Path::new(r"\\?\C:\weird name");
            assert_eq!(super::plain_path(literal), literal);
        }
    }

    #[test]
    fn windows_invalid_name_explains_alias_and_only_reports_supplied_original() {
        let cause = "The filename syntax is incorrect. (os error 123)";
        let unknown = super::windows_name_error(cause, None);
        assert!(unknown.contains("os error 123") && unknown.contains("Name not valid on Windows"));
        assert!(unknown.contains("SMB short alias") && !unknown.contains("Original name:"));
        let known = super::windows_name_error(
            cause,
            Some(std::path::Path::new("Эскалация переговоров?.md")),
        );
        assert!(known.contains("Original name: Эскалация переговоров?.md"));
    }

    #[test]
    fn windows_error_paths_hide_prefixes_and_other_platforms_preserve_literal_names() {
        let error = r"Prepare \\?\C:\vault: Read \\?\UNC\server\share\note.md: Access is denied. (os error 5)";
        assert_eq!(
            super::display_windows_error(error),
            r"Prepare C:\vault: Read \\server\share\note.md: Access is denied. (os error 5)"
        );
        #[cfg(not(windows))]
        {
            let literal = r"weird\\?\file.md";
            assert_eq!(super::display_path(std::path::Path::new(literal)), literal);
            assert_eq!(super::display_error(error), error);
        }
    }
}

const SKIP_DIRS: &[&str] = &[
    ".git",
    ".obsidian",
    ".trash",
    ".stfolder",
    ".stversions",
    ".okilum-index",
    // Okilum's per-vault settings (the display name, #1327); synced with the
    // vault, never a note.
    ".okilum",
    "node_modules",
];
/// Exact Windows preimage spelling reserved for native safe-save recovery.
/// Keep the parser portable: Syncthing can bring these files to Unix clients.
pub fn windows_preimage_name(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .and_then(|s| s.strip_prefix(".okilum-save-"))
        .and_then(|s| s.strip_suffix(".previous"))
        .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok_and(|u| u.to_string() == id))
}

/// Service directories are excluded from every inventory consumer. Visibility
/// of ordinary dot/underscore paths belongs only to the browsing tree.
pub fn service_path(path: &Path) -> bool {
    if path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| {
            matches!(
                name,
                "project.toml"
                    | "project.yaml"
                    | "board.toml"
                    | "board.yaml"
                    | "board-local.toml"
                    | "board-local.yaml"
                    | "board-context.toml"
                    | "board-delivery.toml"
                    | "thread-ids.md"
                    | ".service-layout-generation"
            )
        })
        && path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "ops")
    {
        return true;
    }
    path.components().any(|component| {
        let name = component.as_os_str();
        name.as_encoded_bytes().starts_with(b".okilum-save-")
            || name.as_encoded_bytes().starts_with(b".service-relocate-")
            || name.as_encoded_bytes().starts_with(b".okilum-create-")
            || name.as_encoded_bytes().starts_with(b"._")
            || name.to_str().is_some_and(|name| SKIP_DIRS.contains(&name))
    })
}

/// Map a legacy `.name.ext.icloud` stub to its document without any filesystem
/// access. Shared by metadata reconciliation and the explicit-open UI on all OSes.
pub fn cloud_document_path(path: &Path) -> PathBuf {
    match path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix('.'))
        .and_then(|name| name.strip_suffix(".icloud"))
    {
        Some(name) if !name.is_empty() && name != "." && name != ".." => path.with_file_name(name),
        _ => path.to_path_buf(),
    }
}

/// iCloud placeholders must not be opened just to populate derived data.
/// SF_DATALESS identifies evicted files that retain their ordinary filename.
pub(crate) fn cloud_placeholder(path: &Path) -> bool {
    let legacy_stub = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("icloud"));
    #[cfg(target_os = "macos")]
    {
        legacy_stub || {
            const SF_DATALESS: u32 = 0x4000_0000;
            let _phase = crate::open_diagnostics::phase("macos_placeholder_stat");
            crate::open_diagnostics::fs(|| rustix::fs::stat(path))
                .is_ok_and(|stat| stat.st_flags & SF_DATALESS != 0)
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        legacy_stub
    }
}

#[derive(Debug)]
pub(crate) struct CloudPlaceholder;
impl std::fmt::Display for CloudPlaceholder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(CLOUD_PENDING)
    }
}
impl std::error::Error for CloudPlaceholder {}

pub(crate) fn cloud_read_error(error: &std::io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|source| source.is::<CloudPlaceholder>())
}

/// Classify rooted read errors consistently across cold and incremental scans.
fn read_failure_operation(error: &std::io::Error) -> &'static str {
    if unavailable_link_read_error(error) {
        UNAVAILABLE_NOTE_LINK
    } else if error.kind() == std::io::ErrorKind::InvalidData {
        DECODE_NOTE
    } else {
        "read note"
    }
}

fn unavailable_link_read_error(error: &std::io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|source| source.is::<crate::note_symlink::UnavailableNoteLink>())
}

#[cfg(test)]
pub(crate) fn read_source(path: &Path) -> std::io::Result<String> {
    if cloud_placeholder(path) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            CloudPlaceholder,
        ));
    }
    text_encoding::editable_utf8(std::fs::read(path)?)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error.to_string()))
}

/// A display projection only. Editing requires a separate, exact source read.
#[derive(Debug, Clone)]
pub struct DisplayNote {
    pub text: String,
    pub encoding: TextEncoding,
}

/// Preserve raw source bytes for Reader snapshots, including malformed UTF-8.
/// Mutation/rewrite paths keep using the strict `read_source` above.
pub(crate) fn read_source_bytes(path: &Path) -> std::io::Result<Vec<u8>> {
    if cloud_placeholder(path) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            CloudPlaceholder,
        ));
    }
    std::fs::read(path)
}

pub fn read_note_source_bytes(vault_root: &Path, path: &Path) -> std::io::Result<Vec<u8>> {
    crate::note_symlink::read_note_bytes(vault_root, path)
}

/// Read a bounded prefix through the same vault-relative open as a full note.
pub fn read_note_source_prefix(
    vault_root: &Path,
    path: &Path,
    limit: usize,
) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    crate::note_symlink::open_note(vault_root, path)?
        .take(limit as u64)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub fn read_display_source(path: &Path) -> std::io::Result<DisplayNote> {
    Ok(display_note_from_bytes(&read_source_bytes(path)?))
}

pub(crate) fn display_note_from_bytes(bytes: &[u8]) -> DisplayNote {
    let (text, encoding) = text_encoding::display(bytes);
    DisplayNote {
        text: text.into_owned(),
        encoding,
    }
}

fn read_display_in_vault(root: &Path, path: &Path) -> std::io::Result<DisplayNote> {
    Ok(display_note_from_bytes(
        &crate::note_symlink::read_note_bytes(root, path)?,
    ))
}

/// Scan-admitted browser metadata. Identity is the complete root-relative path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryKind {
    Directory,
    Markdown,
    Attachment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultEntry {
    pub path: String,
    pub kind: EntryKind,
}

impl VaultEntry {
    /// A source document can be an ordinary note or Markdown asset content.
    pub fn markdown_document(&self) -> bool {
        self.kind != EntryKind::Directory
            && Path::new(&self.path)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
    }
}

/// The `operation` of an [`UnreadableEntry`] for a note that exists under its real name
/// but whose bytes are not valid UTF-8.
pub const DECODE_NOTE: &str = "decode note";
const UNAVAILABLE_NOTE_LINK: &str = "read unavailable linked note";

/// Cache tag for an unavailable cloud source, not an I/O failure.
pub const CLOUD_PLACEHOLDER: &str = "cloud placeholder";
pub(crate) const CLOUD_PENDING: &str = "iCloud placeholder is not downloaded";

/// Recognize current cache tags and the legacy diagnostic representation.
pub fn is_cloud_placeholder_diagnostic(operation: &str, error: &str) -> bool {
    operation == CLOUD_PLACEHOLDER
        || (matches!(operation, "read note" | "previous scan") && error.ends_with(CLOUD_PENDING))
}

/// Old snapshots wrapped diagnostics with "previous scan" on each publication.
pub fn is_note_encoding_diagnostic(operation: &str, error: &str) -> bool {
    if operation == DECODE_NOTE {
        return true;
    }
    if operation != "previous scan" {
        return false;
    }
    let mut original = error;
    while let Some(inner) = original.strip_prefix("previous scan: ") {
        original = inner;
    }
    original.starts_with("decode note: ")
}

/// A skipped entry, retained so a partial inventory is never presented as complete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnreadableEntry {
    pub path: PathBuf,
    pub operation: &'static str,
    pub error: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Note {
    /// Path relative to vault root, with extension ("Dev/Areas/x/@index.md").
    pub path: String,
    /// Display title: file stem.
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Backlink {
    pub path: String,
    pub title: String,
    /// The line of the source note that contains the link.
    pub context: String,
    /// The target of the wikilink that produced this backlink, as written in
    /// the source (`[[target|alias]]` records `target`), so the link can be
    /// found again inside `context` without re-resolving anything.
    pub link: String,
    /// The link that produced this backlink named several notes, and this is
    /// one of them. It is not established that the author meant *this* note.
    pub ambiguous: bool,
    /// The frontmatter key when the link sits in the source's properties
    /// (`related: [[x]]`), so the target can show the relation (#386).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub property: Option<String>,
}

impl Backlink {
    /// The context line with inline Markdown stripped for display (#22):
    /// emphasis markers, wikilink brackets (alias wins), link syntax (text
    /// wins), and leading block markers. Code spans are kept verbatim.
    pub fn context_plain(&self) -> String {
        crate::render::strip_inline_markdown(&self.context)
    }

    /// `context_plain` plus the byte range, inside the returned string, of the
    /// display text of the wikilink that produced this backlink (#38): the
    /// first `[[...]]` on the line whose target is `self.link`. `None` when
    /// that link is not on the line (a context truncated at 240 chars can
    /// lose it).
    pub fn context_plain_with_link(&self) -> (String, Option<Range<usize>>) {
        crate::render::strip_inline_markdown_tracking(&self.context, Some(&self.link))
    }
}

/// What a wikilink target names.
///
/// The third case is the point. A link that names several notes used to be
/// resolved to whichever candidate happened to sort first, which is a guess the
/// reader cannot see and cannot correct. Making it a variant forces every call
/// site to decide what to do about it rather than silently inheriting a winner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Resolution {
    /// Exactly one note answers to this target.
    Resolved { path: String },
    /// Several notes answer to it and nothing in the link says which.
    /// Candidates are sorted by path, so the order is stable across runs.
    Ambiguous { candidates: Vec<String> },
    /// No note answers to it.
    Unresolved,
}

/// Borrowed resolution avoids allocating all candidates for bounded derived queries.
pub enum ResolutionRef<'a> {
    Resolved(&'a str),
    Ambiguous(&'a [String]),
    Unresolved,
}

/// Visit prose wikilinks in original byte order. Returning false stops scanning.
/// The target excludes display aliases and heading/block fragments, as in backlinks.
pub fn visit_wikilinks(text: &str, mut visit: impl FnMut(&str, Range<usize>) -> bool) {
    let re = wikilink_re();
    for span in prose_spans(text) {
        for cap in re.captures_iter(&text[span.clone()]) {
            let whole = cap.get(0).unwrap();
            if !visit(
                cap[1].trim(),
                span.start + whole.start()..span.start + whole.end(),
            ) {
                return;
            }
        }
    }
}

impl Resolution {
    /// The resolved path, or `None` for ambiguous and unresolved alike.
    ///
    /// For call sites that genuinely have nothing to do with an ambiguous link.
    /// Reaching for this to "just get a path" is how the old behaviour worked;
    /// prefer matching on the variants.
    pub fn path(&self) -> Option<&str> {
        match self {
            Resolution::Resolved { path } => Some(path),
            _ => None,
        }
    }
}

/// What `Vault::discover` found at the top of a folder.
#[derive(Debug, PartialEq, Eq)]
pub enum Discovery {
    Found(String),
    /// No Markdown anywhere and nothing skipped: a new vault.
    Empty,
    /// Only unavailable cloud sources were found; metadata scanning can proceed.
    CloudPending,
    /// Markdown or folders that could not be read.
    Unreadable,
}

pub struct Vault {
    /// Explicit quick-view scope: direct document links can be checked without a recursive inventory.
    pub single_file: bool,
    publication: std::sync::OnceLock<publication::Publication>,
    publication_id: u64,
    /// No entries were skipped during enumeration or source reads.
    pub inventory_complete: bool,
    /// Enumeration has finished, including a usable partial inventory.
    pub inventory_scanned: bool,
    pub unreadable: Vec<UnreadableEntry>,
    /// Metadata-only availability state. Never a read error or a download request.
    pub cloud_placeholders: Vec<PathBuf>,
    pub root: PathBuf,
    nested_boundaries: std::sync::Arc<NestedBoundaries>,
    folders: std::sync::Arc<crate::vault_conventions::Folders>,
    pub notes: Vec<Note>,
    pub entries: Vec<VaultEntry>,
    /// Every segment-boundary suffix of a note's path (lowercased, without the
    /// `.md`) -> the notes carrying that suffix.
    ///
    /// A wikilink is a suffix of a path: `[[alpha]]`, `[[notes/alpha]]` and
    /// `[[a/b/notes/alpha]]` are progressively more qualified names for the same
    /// note, and each resolves exactly when it names one note and no other. The
    /// previous index was keyed on the bare stem alone, which had two
    /// consequences: colliding stems silently kept the shortest path, and a
    /// path-qualified link was reduced to its last segment before lookup, so
    /// `[[c/note]]` could resolve to a note with no `c/` anywhere in its path.
    suffix_map: HashMap<String, Vec<String>>,
    /// lowercase full rel path without .md -> rel path
    path_map: HashMap<String, String>,
    pub(crate) aliases: std::collections::BTreeMap<String, Vec<String>>,
    alias_map: HashMap<String, Vec<String>>,
    /// lowercase asset filename -> absolute path
    asset_map: HashMap<String, PathBuf>,
    /// target rel path -> backlinks
    backlink_map: HashMap<String, Vec<Backlink>>,
    // Metadata facts include skipped symlinks/non-directories, so an occupied
    // local path cannot redirect to a root/suffix namesake during graph build.
    occupied_paths: HashSet<String>,
    non_directory_paths: HashSet<String>,
    symlink_paths: HashSet<String>,
    unavailable_links: std::collections::BTreeSet<String>,
    utf16_notes: std::collections::BTreeSet<String>,
    pub(crate) graph_root: Option<PathBuf>,
    pub(crate) graph_os_paths: std::sync::Arc<std::sync::Mutex<HashMap<String, Option<String>>>>,
    /// Attachment suffix lookup for this exact inventory (#2803).
    attachment_index: attachment_index::Slot,
    directory_index: attachment_index::DirectorySlot,
}

fn available_link_candidates(
    mut candidates: Vec<String>,
    admits: &impl Fn(&str) -> bool,
) -> Resolution {
    candidates.retain(|path| admits(path));
    match candidates.len() {
        0 => Resolution::Unresolved,
        1 => Resolution::Resolved {
            path: candidates.remove(0),
        },
        _ => Resolution::Ambiguous { candidates },
    }
}

impl Vault {
    pub fn folders(&self) -> &std::sync::Arc<crate::vault_conventions::Folders> {
        &self.folders
    }

    /// Worker-only equality of the published graph, excluding memoized OS
    /// lookups. Source bytes live in Snapshot, never in this inventory.
    fn same_inventory(&self, other: &Self) -> bool {
        self.root == other.root
            && self.single_file == other.single_file
            && self.nested_boundaries == other.nested_boundaries
            && self.folders == other.folders
            && self.inventory_complete == other.inventory_complete
            && self.inventory_scanned == other.inventory_scanned
            && self.unreadable == other.unreadable
            && self.cloud_placeholders == other.cloud_placeholders
            && self
                .notes
                .iter()
                .map(|n| (&n.path, &n.title))
                .eq(other.notes.iter().map(|n| (&n.path, &n.title)))
            && self.entries == other.entries
            && self.suffix_map == other.suffix_map
            && self.path_map == other.path_map
            && self.asset_map == other.asset_map
            && self.occupied_paths == other.occupied_paths
            && self.non_directory_paths == other.non_directory_paths
            && self.symlink_paths == other.symlink_paths
            && self.unavailable_links == other.unavailable_links
            && self.utf16_notes == other.utf16_notes
            && self.graph_root == other.graph_root
    }

    pub fn scan(root: &Path) -> Result<Vault> {
        Self::scan_with(root, &mut |_, _| Ok(()))
    }

    /// Cooperative scan. The callback runs between entries and source reads.
    pub fn scan_with(
        root: &Path,
        checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
    ) -> Result<Vault> {
        let mut vault = Self::scan_metadata_with(root, checkpoint)?;
        let mut unreadable = Vec::new();
        let mut cloud_placeholders = Vec::new();
        let mut utf16_notes = std::collections::BTreeSet::new();
        vault.build_backlinks_from(checkpoint, |rel| {
            let path = root.join(rel);
            match crate::note_symlink::read_note_bytes(root, &path).and_then(|bytes| {
                let (text, encoding) = text_encoding::decode_note(&bytes)?;
                Ok((text.into_owned(), encoding))
            }) {
                Ok((text, encoding)) => {
                    if encoding == TextEncoding::Utf16 {
                        utf16_notes.insert(rel.to_owned());
                    } else if encoding == TextEncoding::DamagedUtf8 {
                        unreadable.push(UnreadableEntry {
                            path,
                            operation: DECODE_NOTE,
                            error: text_encoding::DAMAGED_UTF8.into(),
                        });
                    }
                    Some(text)
                }
                Err(error) if cloud_read_error(&error) || cloud_placeholder(&path) => {
                    cloud_placeholders.push(path);
                    None
                }
                Err(error) => {
                    unreadable.push(UnreadableEntry {
                        path,
                        operation: read_failure_operation(&error),
                        error: error.to_string(),
                    });
                    None
                }
            }
        })?;
        vault.utf16_notes = utf16_notes;
        vault.unreadable.extend(unreadable);
        vault.cloud_placeholders.extend(cloud_placeholders);
        vault.finish_scan_report();
        Ok(vault)
    }

    /// Collect each source once, retaining the exact bytes used for backlinks
    /// and the Reader's content-addressed search snapshot.
    pub fn scan_snapshot_with(
        root: &Path,
        checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
    ) -> Result<(Vault, HashMap<String, Vec<u8>>)> {
        Self::scan_snapshot_read_with(root, checkpoint, &mut |path| {
            read_note_source_bytes(root, path)
        })
    }

    /// [`Self::scan_snapshot_with`] for a process that never writes, such as
    /// the headless `okilum probe` checks (#3771): it does not register the
    /// vault's local writer scope in account state, so the scan leaves no file
    /// behind. Never mutate the vault on the strength of this scan.
    pub fn scan_snapshot_read_only_with(
        root: &Path,
        checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
    ) -> Result<(Vault, HashMap<String, Vec<u8>>)> {
        Self::scan_snapshot_scoped(
            root,
            checkpoint,
            &mut |path| read_note_source_bytes(root, path),
            false,
        )
    }

    fn scan_snapshot_read_with(
        root: &Path,
        checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
        read: &mut impl FnMut(&Path) -> std::io::Result<Vec<u8>>,
    ) -> Result<(Vault, HashMap<String, Vec<u8>>)> {
        Self::scan_snapshot_scoped(root, checkpoint, read, true)
    }

    fn scan_snapshot_scoped(
        root: &Path,
        checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
        read: &mut impl FnMut(&Path) -> std::io::Result<Vec<u8>>,
        writer_scope: bool,
    ) -> Result<(Vault, HashMap<String, Vec<u8>>)> {
        let mut vault = Self::scan_metadata_scoped(root, checkpoint, None, writer_scope)?;
        let mut sources = HashMap::with_capacity(vault.notes.len());
        for count in 0..vault.notes.len() {
            checkpoint("Reading notes", count)?;
            let rel = vault.notes[count].path.clone();
            let path = root.join(&rel);
            if cloud_placeholder(&path) {
                vault.cloud_placeholders.push(path);
                continue;
            }
            let result = read(&path);
            match result {
                Ok(bytes) => {
                    vault.add_note_encoding(&rel, &bytes);
                    sources.insert(rel, bytes);
                }
                Err(error) if cloud_read_error(&error) => vault.cloud_placeholders.push(path),
                Err(error) => vault.unreadable.push(UnreadableEntry {
                    error: read_error(&path, &error),
                    operation: read_failure_operation(&error),
                    path,
                }),
            }
        }
        vault.finish_scan_report();
        vault.build_backlinks_from(checkpoint, |path| {
            sources
                .get(path)
                .and_then(|bytes| text_encoding::decode_note(bytes).ok())
                .map(|(text, _)| text.into_owned())
        })?;
        Ok((vault, sources))
    }

    /// Build the shared resolver from directory metadata without opening note
    /// contents. Root-bounded services supply their own source reader instead
    /// of using the desktop reader's filesystem access for backlinks.
    pub fn scan_metadata(root: &Path) -> Result<Vault> {
        Self::scan_metadata_with(root, &mut |_, _| Ok(()))
    }

    pub(crate) fn scan_metadata_with(
        root: &Path,
        checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
    ) -> Result<Vault> {
        Self::scan_metadata_capturing(root, checkpoint, None)
    }

    pub(crate) fn scan_metadata_capturing(
        root: &Path,
        checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
        outside: Option<&mut crate::note_symlink::OutsideNoteLinks>,
    ) -> Result<Vault> {
        Self::scan_metadata_scoped(root, checkpoint, outside, true)
    }

    /// `writer_scope: false` skips registering the local writer scope, the only
    /// account-state write of a scan; see [`Self::scan_snapshot_read_only_with`].
    fn scan_metadata_scoped(
        root: &Path,
        checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
        outside: Option<&mut crate::note_symlink::OutsideNoteLinks>,
        writer_scope: bool,
    ) -> Result<Vault> {
        checkpoint("Discovering notes", 0)?;
        // Register the vault scope before a nested editor/publisher resolves it.
        // Surface scope/identity failures instead of silently leaving sibling
        // folders registered under independent authorities.
        // Read-only Windows locations may not support the full identities
        // required by writer authority (for example FileIdInfo on exFAT).
        // Do not weaken mutation identity or invent an authority for them.
        #[cfg(windows)]
        let register_writer = match crate::windows_files::Directory::open(root) {
            Ok(_) => true,
            Err(error)
                if error
                    .downcast_ref::<crate::windows_files::UnsupportedLocation>()
                    .is_some() =>
            {
                false
            }
            // Ancestor/reparse restrictions belong to source mutation, not
            // metadata reading. Authority retains its canonical-root identity
            // and binding checks, including for readable directory aliases.
            Err(_) => true,
        };
        #[cfg(not(windows))]
        let register_writer = true;
        if writer_scope && register_writer {
            okilum_write_authority::Authority::for_root(root).with_context(|| {
                format!("Cannot establish local writer scope for {}", root.display())
            })?;
        }
        #[cfg(unix)]
        let _ = crate::unix_publish::register_vault(root);
        // A bad root is a failed open, not an empty successful inventory.
        std::fs::read_dir(root)
            .with_context(|| format!("Read vault directory {}", root.display()))?;
        let mut boundaries = vault_descriptor::declared_boundaries(root);
        let mut walk = WalkDir::new(root).into_iter();
        let mut vault = Self::scan_metadata_entries(
            root,
            checkpoint,
            outside,
            std::iter::from_fn(|| loop {
                let item = walk.next()?;
                let Ok(entry) = &item else { return Some(item) };
                if entry.depth() > 0 {
                    if entry.file_type().is_dir()
                        && crate::note_symlink::unfollowed_directory(entry.path())
                    {
                        walk.skip_current_dir();
                    }
                    let relative = entry.path().strip_prefix(root).unwrap_or(entry.path());
                    if service_path(relative) {
                        if entry.file_type().is_dir() {
                            walk.skip_current_dir();
                        }
                        continue;
                    }
                    if entry.file_type().is_dir() {
                        let key = note_path(relative);
                        if let Some((declared, _)) =
                            vault_descriptor::boundary_at(root, &boundaries, &key)
                        {
                            if declared != &key {
                                let declared = declared.clone();
                                let boundary = boundaries.remove(&declared).unwrap();
                                boundaries.insert(key, boundary);
                            }
                            walk.skip_current_dir();
                        } else {
                            if let Some(boundary) = vault_descriptor::marked_boundary(entry.path())
                            {
                                boundaries.insert(key, boundary);
                                walk.skip_current_dir();
                            }
                        }
                    }
                }
                return Some(item);
            }),
        )?;
        vault.nested_boundaries = boundaries.into();
        Ok(vault)
    }

    fn scan_metadata_entries(
        root: &Path,
        checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
        mut outside: Option<&mut crate::note_symlink::OutsideNoteLinks>,
        walker: impl IntoIterator<Item = walkdir::Result<walkdir::DirEntry>>,
    ) -> Result<Vault> {
        let folders = crate::vault_conventions::Folders::load(root);
        let mut inventory_complete = true;
        let mut unreadable = Vec::new();
        let mut cloud_placeholders = Vec::new();
        let mut notes = Vec::new();
        let mut entries = Vec::new();
        let mut suffix_map: HashMap<String, Vec<String>> = HashMap::new();
        let mut path_map = HashMap::new();
        let mut asset_map = HashMap::new();
        let mut occupied_paths = HashSet::new();
        let mut non_directory_paths = HashSet::new();
        let mut symlink_paths = HashSet::new();
        let mut unavailable_links = std::collections::BTreeSet::new();

        for entry in walker {
            checkpoint("Discovering notes", notes.len())?;
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    inventory_complete = false;
                    unreadable.push(UnreadableEntry {
                        path: error.path().unwrap_or(root).to_path_buf(),
                        operation: "enumerate entry",
                        error: error.to_string(),
                    });
                    continue;
                }
            };
            let path = entry.path();
            let relative = path.strip_prefix(root)?;
            if service_path(relative) {
                continue;
            }
            let rel = note_path(relative);
            if !rel.is_empty() {
                occupied_paths.insert(rel.link_key());
                if !entry.file_type().is_dir() {
                    non_directory_paths.insert(rel.link_key());
                }
                if entry.file_type().is_symlink() {
                    symlink_paths.insert(rel.link_key());
                }
            }
            if cloud_placeholder(path) {
                cloud_placeholders.push(path.to_path_buf());
                inventory_complete = false;
                continue;
            }
            if entry.file_type().is_dir() && !rel.is_empty() {
                if crate::note_symlink::unfollowed_directory(path) {
                    symlink_paths.insert(rel.link_key());
                    continue;
                }
                entries.push(VaultEntry {
                    path: rel,
                    kind: EntryKind::Directory,
                });
                continue;
            }
            if entry.file_type().is_symlink() {
                use crate::note_symlink::LinkKind;
                match crate::note_symlink::classify(root, path) {
                    LinkKind::Outside => {
                        if let Some(snapshot) = outside.as_deref_mut() {
                            if path
                                .extension()
                                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                            {
                                snapshot.record(&rel, path);
                            }
                        }
                        unavailable_links.insert(rel.clone());
                    }
                    LinkKind::Unavailable => {
                        unavailable_links.insert(rel.clone());
                    }
                    LinkKind::Inside(_) => {}
                    LinkKind::Plain | LinkKind::Directory => continue,
                }
                // Keep file links under their own path, including unavailable rows.
                symlink_paths.remove(&rel.link_key());
            } else if !entry.file_type().is_file() {
                continue;
            }
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().link_key())
                .unwrap_or_default();
            if ext == "md" {
                entries.push(VaultEntry {
                    path: rel.clone(),
                    kind: if folders.asset_content(&rel) {
                        EntryKind::Attachment
                    } else {
                        EntryKind::Markdown
                    },
                });
                let stem = path
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                let key = rel.link_key();
                let key = key.trim_end_matches(".md");
                // Index every suffix, not just the stem: "a/b/note" is reachable
                // as "note", "b/note" and "a/b/note", and each of those is a
                // legitimate way to write the link.
                let segments: Vec<&str> = key.split('/').collect();
                for i in 0..segments.len() {
                    suffix_map
                        .entry(segments[i..].join("/"))
                        .or_default()
                        .push(rel.clone());
                }
                path_map.insert(key.to_string(), rel.clone());
                if folders.asset_content(&rel) {
                    let name = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .link_key();
                    asset_map.entry(name).or_insert_with(|| path.to_path_buf());
                } else {
                    notes.push(Note {
                        path: rel,
                        title: stem,
                    });
                }
            } else {
                entries.push(VaultEntry {
                    path: rel,
                    kind: EntryKind::Attachment,
                });
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .link_key();
                asset_map.entry(name).or_insert_with(|| path.to_path_buf());
            }
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        notes.sort_by(|a, b| a.path.cmp(&b.path));
        // Stable candidate order: an ambiguity report that reshuffles between
        // runs is not a report anyone can act on.
        for candidates in suffix_map.values_mut() {
            candidates.sort();
            candidates.dedup();
        }

        Ok(Vault {
            single_file: false,
            publication: Default::default(),
            publication_id: publication::next_id(),
            inventory_complete,
            inventory_scanned: true,
            unreadable,
            cloud_placeholders,
            root: root.to_path_buf(),
            nested_boundaries: Default::default(),
            folders,
            notes,
            entries,
            suffix_map,
            path_map,
            aliases: Default::default(),
            alias_map: Default::default(),
            asset_map,
            backlink_map: HashMap::new(),
            occupied_paths,
            non_directory_paths,
            symlink_paths,
            unavailable_links,
            utf16_notes: Default::default(),
            graph_root: None,
            graph_os_paths: Default::default(),
            attachment_index: Default::default(),
            directory_index: Default::default(),
        })
    }

    /// Every note path in the vault is known, so a link can be resolved, and a missing target
    /// reported as missing, even though the inventory is not [`complete`](Self::inventory_complete).
    ///
    /// A note with invalid UTF-8 or an unavailable symlink target still has a known
    /// identity. A failed directory listing, a cloud placeholder or an inventory still
    /// being scanned may hide paths.
    pub fn paths_complete(&self) -> bool {
        self.inventory_complete
            || (self.inventory_scanned
                && self.cloud_placeholders.is_empty()
                && !self.unreadable.is_empty()
                && self
                    .unreadable
                    .iter()
                    .all(|entry| matches!(entry.operation, DECODE_NOTE | UNAVAILABLE_NOTE_LINK)))
    }

    fn finish_scan_report(&mut self) {
        self.unreadable.sort_by(|a, b| a.path.cmp(&b.path));
        self.unreadable.dedup_by(|a, b| a.path == b.path);
        self.unavailable_links.extend(
            self.unreadable
                .iter()
                .filter(|item| item.operation == UNAVAILABLE_NOTE_LINK)
                .filter_map(|item| item.path.strip_prefix(&self.root).ok())
                .map(note_path),
        );
        self.cloud_placeholders.sort();
        self.cloud_placeholders.dedup();
        self.inventory_complete &= self.unreadable.is_empty() && self.cloud_placeholders.is_empty();
    }

    /// Apply a validated regular-note identity without a directory walk.
    fn set_note_identity(&mut self, path: &str, present: bool) {
        self.invalidate_attachment_index();
        self.entries.retain(|entry| entry.path != path);
        self.notes.retain(|note| note.path != path);
        self.path_map.retain(|_, value| value != path);
        self.suffix_map.retain(|_, values| {
            values.retain(|value| value != path);
            !values.is_empty()
        });
        self.occupied_paths.remove(&path.link_key());
        self.non_directory_paths.remove(&path.link_key());
        self.symlink_paths.remove(&path.link_key());
        self.unavailable_links.remove(path);
        if present {
            self.occupied_paths.insert(path.link_key());
            self.non_directory_paths.insert(path.link_key());
            self.entries.push(VaultEntry {
                path: path.into(),
                kind: if self.folders.asset_content(path) {
                    EntryKind::Attachment
                } else {
                    EntryKind::Markdown
                },
            });
            if !self.folders.asset_content(path) {
                self.notes.push(Note {
                    path: path.into(),
                    title: Path::new(path)
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                });
            }
            let lower = path.link_key();
            let key = lower.trim_end_matches(".md");
            self.path_map.insert(key.into(), path.into());
            let parts: Vec<_> = key.split('/').collect();
            for i in 0..parts.len() {
                let values = self.suffix_map.entry(parts[i..].join("/")).or_default();
                values.push(path.into());
                values.sort();
                values.dedup();
            }
            self.entries.sort_by(|a, b| a.path.cmp(&b.path));
            self.notes.sort_by(|a, b| a.path.cmp(&b.path));
        }
        if self.folders.asset_content(path) {
            self.refresh_attachment_name(path);
        }
        self.rebuild_alias_map();
    }

    /// Apply a validated regular non-note file identity without a directory walk.
    /// The bare-filename asset lookup keeps the warm-load precedence: the first
    /// attachment with that name in path order.
    fn set_attachment_identity(&mut self, path: &str, present: bool) {
        self.invalidate_attachment_index();
        let lower = path.link_key();
        self.entries.retain(|entry| entry.path != path);
        self.occupied_paths.remove(&lower);
        self.non_directory_paths.remove(&lower);
        self.symlink_paths.remove(&lower);
        self.unavailable_links.remove(path);
        if present {
            self.occupied_paths.insert(lower);
            self.non_directory_paths.insert(path.link_key());
            self.entries.push(VaultEntry {
                path: path.into(),
                kind: EntryKind::Attachment,
            });
            self.entries.sort_by(|a, b| a.path.cmp(&b.path));
        }
        self.refresh_attachment_name(path);
    }

    fn refresh_attachment_name(&mut self, path: &str) {
        let name = Path::new(path)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .link_key();
        let first = self
            .entries
            .iter()
            .filter(|entry| entry.kind == EntryKind::Attachment)
            .find(|entry| {
                Path::new(&entry.path)
                    .file_name()
                    .is_some_and(|file| file.to_string_lossy().link_key() == name)
            })
            .map(|entry| self.root.join(&entry.path));
        match first {
            Some(first) => {
                self.asset_map.insert(name, first);
            }
            None => {
                self.asset_map.remove(&name);
            }
        }
    }

    fn refresh_backlinks_from(
        &mut self,
        selected: &std::collections::BTreeSet<String>,
        checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
        source: impl FnMut(&str) -> Option<String>,
    ) -> Result<()> {
        let mut retained = std::mem::take(&mut self.backlink_map);
        for incoming in retained.values_mut() {
            incoming.retain(|link| !selected.contains(&link.path));
        }
        // Data files are backlink targets too (#2905).
        let identities: HashSet<_> = self
            .notes
            .iter()
            .map(|note| &note.path)
            .chain(
                self.entries
                    .iter()
                    .filter(|entry| entry.kind == EntryKind::Attachment)
                    .map(|entry| &entry.path),
            )
            .collect();
        retained.retain(|target, incoming| identities.contains(target) && !incoming.is_empty());
        let result = self.build_backlinks_selected(Some(selected), checkpoint, source);
        if result.is_ok() {
            for (target, incoming) in std::mem::take(&mut self.backlink_map) {
                let links = retained.entry(target).or_default();
                links.extend(incoming);
                links.sort_by(|a, b| a.path.cmp(&b.path));
            }
        }
        self.backlink_map = retained;
        result
    }

    /// Build only note identity from an already accepted inventory; performs no I/O.
    pub fn from_note_paths(paths: impl IntoIterator<Item = String>) -> Self {
        Self::from_paths_with(paths, crate::vault_conventions::defaults().clone())
    }

    /// The vault at `root` before its inventory: only the given notes, but with
    /// the layout its descriptor declares. Reads that one file.
    pub fn before_inventory(root: &Path, paths: impl IntoIterator<Item = String>) -> Self {
        let mut vault = Self::from_paths_with(paths, crate::vault_conventions::Folders::load(root));
        vault.root = root.to_owned();
        vault
    }

    fn from_paths_with(
        paths: impl IntoIterator<Item = String>,
        folders: std::sync::Arc<crate::vault_conventions::Folders>,
    ) -> Self {
        Self::from_markdown_entries(
            paths.into_iter().map(|path| {
                let kind = if folders.asset_content(&path) {
                    EntryKind::Attachment
                } else {
                    EntryKind::Markdown
                };
                VaultEntry { path, kind }
            }),
            folders.clone(),
        )
    }

    fn from_markdown_entries(
        entries: impl IntoIterator<Item = VaultEntry>,
        folders: std::sync::Arc<crate::vault_conventions::Folders>,
    ) -> Self {
        let mut vault = Self {
            single_file: false,
            publication: Default::default(),
            publication_id: publication::next_id(),
            inventory_complete: false,
            inventory_scanned: false,
            unreadable: Vec::new(),
            cloud_placeholders: Vec::new(),
            root: PathBuf::new(),
            nested_boundaries: Default::default(),
            folders,
            notes: Vec::new(),
            entries: Vec::new(),
            suffix_map: HashMap::new(),
            path_map: HashMap::new(),
            aliases: Default::default(),
            alias_map: Default::default(),
            asset_map: HashMap::new(),
            backlink_map: HashMap::new(),
            occupied_paths: HashSet::new(),
            non_directory_paths: HashSet::new(),
            symlink_paths: HashSet::new(),
            unavailable_links: Default::default(),
            utf16_notes: Default::default(),
            graph_root: None,
            graph_os_paths: Default::default(),
            attachment_index: Default::default(),
            directory_index: Default::default(),
        };
        for entry in entries {
            let path = &entry.path;
            if service_path(Path::new(path)) {
                continue;
            }
            let key = path.link_key();
            let key = key.trim_end_matches(".md");
            let segments: Vec<_> = key.split('/').collect();
            for i in 0..segments.len() {
                vault
                    .suffix_map
                    .entry(segments[i..].join("/"))
                    .or_default()
                    .push(path.clone());
            }
            vault.path_map.insert(key.to_owned(), path.clone());
            if entry.kind == EntryKind::Markdown {
                vault.notes.push(Note {
                    title: Self::title_of(path),
                    path: path.clone(),
                });
            }
            vault.entries.push(entry);
        }
        vault.notes.sort_by(|a, b| a.path.cmp(&b.path));
        for candidates in vault.suffix_map.values_mut() {
            candidates.sort();
            candidates.dedup();
        }
        vault
    }

    /// Publish a successfully created canonical note before watcher delivery.
    /// Updates only identity; the watcher still owns derived content/backlinks.
    pub fn register_created_note(&mut self, path: &str) {
        if self.nested_boundary(path).is_some() {
            return;
        }
        self.freeze_publication();
        self.set_note_identity(&note_path(Path::new(path)), true);
    }

    /// Publish a completed local directory creation, including any new parents,
    /// before a lazy folder refresh replaces the visible tree (#1823).
    pub fn register_created_directory(&mut self, path: &str) {
        if self.nested_boundary(path).is_some() {
            return;
        }
        self.freeze_publication();
        self.invalidate_attachment_index();
        for directory in Path::new(path)
            .ancestors()
            .take_while(|path| !path.as_os_str().is_empty())
        {
            let path = note_path(directory);
            self.occupied_paths.insert(path.link_key());
            if !self.entries.iter().any(|entry| entry.path == path) {
                self.entries.push(VaultEntry {
                    path,
                    kind: EntryKind::Directory,
                });
            }
        }
        self.entries.sort_by(|a, b| a.path.cmp(&b.path));
    }

    /// Find a readable document without collecting or sorting the inventory.
    pub fn discover_document(
        root: &Path,
        checkpoint: &mut impl FnMut() -> Result<()>,
    ) -> Result<Option<String>> {
        Ok(match Self::discover(root, checkpoint)? {
            Discovery::Found(rel) => Some(rel),
            Discovery::Empty | Discovery::CloudPending | Discovery::Unreadable => None,
        })
    }

    /// The first readable note, or why there is none: a folder with no
    /// Markdown at all and nothing skipped is a new, empty vault (#1123);
    /// Markdown that cannot be read, or an entry that cannot be walked, is
    /// a failure the user should see.
    pub fn discover(root: &Path, checkpoint: &mut impl FnMut() -> Result<()>) -> Result<Discovery> {
        let mut skipped = false;
        let mut cloud_pending = false;
        let boundaries = vault_descriptor::declared_boundaries(root);
        for entry in WalkDir::new(root).into_iter().filter_entry(|e| {
            if e.depth() > 0
                && e.file_type().is_dir()
                && crate::note_symlink::unfollowed_directory(e.path())
            {
                return false;
            }
            let relative = e.path().strip_prefix(root).unwrap_or(e.path());
            e.depth() == 0
                || (!service_path(relative)
                    && (!e.file_type().is_dir()
                        || (vault_descriptor::boundary_at(
                            root,
                            &boundaries,
                            &note_path(relative),
                        )
                        .is_none()
                            && !vault_descriptor::boundary_marker(e.path()))))
        }) {
            checkpoint()?;
            let Ok(entry) = entry else {
                skipped = true;
                continue;
            };
            if cloud_placeholder(entry.path()) {
                cloud_pending = true;
                continue;
            }
            let note_file = entry.file_type().is_file()
                || (entry.file_type().is_symlink()
                    && crate::note_symlink::lists_as_file(root, entry.path()));
            if note_file
                && entry
                    .path()
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("md"))
            {
                if read_display_in_vault(root, entry.path()).is_ok() {
                    return Ok(Discovery::Found(note_path(
                        entry.path().strip_prefix(root)?,
                    )));
                }
                skipped = true;
            }
        }
        Ok(if skipped {
            Discovery::Unreadable
        } else if cloud_pending {
            Discovery::CloudPending
        } else {
            Discovery::Empty
        })
    }

    /// Markdown document identities, including Markdown assets. Source operations
    /// use this rather than the user-facing note list.
    pub fn markdown_entries(&self) -> impl Iterator<Item = &VaultEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.markdown_document())
    }

    pub fn nested_boundaries(&self) -> &NestedBoundaries {
        &self.nested_boundaries
    }

    /// Resolve a browsing path against the nearest enclosing boundary.
    pub fn nested_boundary(&self, path: &str) -> Option<(&str, &vault_descriptor::NestedBoundary)> {
        if self.nested_boundaries.is_empty() {
            return None;
        }
        let mut candidate = path;
        loop {
            if let Some((root, boundary)) =
                vault_descriptor::boundary_at(&self.root, &self.nested_boundaries, candidate)
            {
                return Some((root, boundary));
            }
            candidate = candidate.rsplit_once('/')?.0;
        }
    }

    pub(crate) fn crosses_nested_boundary(&self, relative: &Path, from: &str) -> bool {
        if self.nested_boundaries.is_empty() {
            return false;
        }
        let mut normalized = PathBuf::new();
        for part in relative.components() {
            match part {
                std::path::Component::Normal(name) => normalized.push(name),
                std::path::Component::ParentDir => {
                    if !normalized.pop() {
                        return false;
                    }
                }
                std::path::Component::CurDir => {}
                _ => return false,
            }
        }
        self.nested_boundary(&note_path(&normalized))
            .map(|(root, _)| root)
            != self.nested_boundary(from).map(|(root, _)| root)
    }

    fn indexed_nested_path(&self, lowercase_path: &str) -> bool {
        self.nested_boundaries
            .keys()
            .any(|root| vault_descriptor::within(lowercase_path, &root.link_key()))
    }

    /// The first note in scan order, or `None` for an empty vault.
    ///
    /// Used when the shell is started without `--note`: there is no
    /// vault-specific default note to fall back on, and an empty window is a
    /// worse first impression than an arbitrary real one.
    pub fn first_note(&self) -> Option<String> {
        self.notes.first().map(|n| n.path.clone())
    }

    pub fn read_note(&self, rel: &str) -> Result<String> {
        anyhow::ensure!(!service_path(Path::new(rel)), "Service files are not notes");
        crate::open_diagnostics::fs(|| {
            let bytes = read_note_source_bytes(&self.root, &self.root.join(rel))?;
            Ok::<_, std::io::Error>(text_encoding::decode_note(&bytes)?.0.into_owned())
        })
        .with_context(|| format!("read {rel}"))
    }

    pub fn read_note_display(&self, rel: &str) -> Result<DisplayNote> {
        anyhow::ensure!(!service_path(Path::new(rel)), "Service files are not notes");
        let path = self.root.join(rel);
        crate::open_diagnostics::fs(|| read_display_in_vault(&self.root, &path))
            .with_context(|| format!("read {rel}"))
    }

    /// Encoding information captured with a cached display source.
    pub fn note_encoding(&self, rel: &str) -> TextEncoding {
        if self.utf16_notes.contains(rel) {
            return TextEncoding::Utf16;
        }
        let path = self.root.join(rel);
        if let Some(item) = self.unreadable.iter().find(|item| {
            item.path == path && is_note_encoding_diagnostic(item.operation, &item.error)
        }) {
            if item.error == text_encoding::DAMAGED_UTF8 {
                TextEncoding::DamagedUtf8
            } else {
                TextEncoding::Unsupported
            }
        } else {
            TextEncoding::Utf8
        }
    }

    fn record_note_encoding(&mut self, rel: &str, bytes: &[u8]) {
        let path = self.root.join(rel);
        self.unreadable.retain(|item| {
            item.path != path || !is_note_encoding_diagnostic(item.operation, &item.error)
        });
        self.utf16_notes.remove(rel);
        self.add_note_encoding(rel, bytes);
    }

    fn add_note_encoding(&mut self, rel: &str, bytes: &[u8]) {
        let decoded = text_encoding::decode_note(bytes);
        if matches!(decoded, Ok((_, TextEncoding::Utf16))) {
            self.utf16_notes.insert(rel.to_owned());
        }
        if let Some(error) = text_encoding::note_encoding_warning(&decoded) {
            self.unreadable.push(UnreadableEntry {
                path: self.root.join(rel),
                operation: DECODE_NOTE,
                error: error.into(),
            });
        }
    }

    /// Resolve a wikilink target ("Note", "Dir/Note", "Note#Heading", with any
    /// "|alias" already split off) against the vault.
    ///
    /// Identity is the path from the vault root, and a link is a suffix of one:
    /// it resolves exactly when it names one note and no other. Where several
    /// notes answer, the answer is [`Resolution::Ambiguous`] and the caller
    /// decides — this never picks a winner on the reader's behalf.
    pub fn resolve(&self, target: &str) -> Resolution {
        self.resolve_from(target, "")
    }

    /// Resolve `target` as written inside `from_note` (a rel path; pass `""`
    /// when there is no source note).
    ///
    /// Bare `@index` additionally prefers the source folder's unambiguous @ index.
    /// `_index` is an ordinary name and retains root-first resolution.
    /// Relative targets — those starting with `./` or `../` — use the
    /// source note, and for them it is not a hint but the whole meaning:
    /// `[[../ops/signoff]]` names a sibling directory of the *linking* note and
    /// says nothing on its own. The vault has hundreds of these. Resolving them
    /// by suffix instead would answer with whichever unrelated note happened to
    /// end in `ops/signoff`.
    pub fn resolve_from(&self, target: &str, from_note: &str) -> Resolution {
        self.resolve_from_admitting(target, from_note, &|path| self.link_target_available(path))
    }

    pub(crate) fn resolve_from_admitting(
        &self,
        target: &str,
        from_note: &str,
        admits: &impl Fn(&str) -> bool,
    ) -> Resolution {
        if self.nested_boundary(from_note).is_some() {
            return Resolution::Unresolved;
        }
        let bare = target.split(['#', '^']).next().unwrap_or("").trim();
        if bare.eq_ignore_ascii_case("@index") || bare.eq_ignore_ascii_case("@index.md") {
            let folder = from_note.rsplit_once('/').map_or("", |(folder, _)| folder);
            let key = if folder.is_empty() {
                "@index".to_owned()
            } else {
                format!("{folder}/@index").link_key()
            };
            let candidates: Vec<_> = self
                .suffix_map
                .get(&key)
                .into_iter()
                .flatten()
                .filter(|path| path.rsplit_once('/').map_or("", |(parent, _)| parent) == folder)
                .cloned()
                .collect();
            match candidates.as_slice() {
                [] => {}
                _ => return available_link_candidates(candidates, admits),
            }
        }
        if let Some(graph) = self.published_graph() {
            return self.distinct_identity(
                self.resolve_published(target, from_note, &graph.alias_map),
                admits,
            );
        }
        match self.resolve_from_ref(target, from_note) {
            ResolutionRef::Resolved(path) => self.distinct_identity(
                Resolution::Resolved {
                    path: path.to_owned(),
                },
                admits,
            ),
            ResolutionRef::Ambiguous(candidates) => {
                available_link_candidates(candidates.to_vec(), admits)
            }
            ResolutionRef::Unresolved => Resolution::Unresolved,
        }
    }

    /// A resolved note whose key is shared by another file is ambiguous. On a
    /// filesystem that stores both an NFC and an NFD spelling (or two cases) of
    /// one name, the key cannot tell them apart and neither may win silently.
    fn distinct_identity(
        &self,
        resolution: Resolution,
        admits: &impl Fn(&str) -> bool,
    ) -> Resolution {
        let path = match resolution {
            Resolution::Resolved { path } => path,
            Resolution::Ambiguous { candidates } => {
                return available_link_candidates(candidates, admits);
            }
            Resolution::Unresolved => return Resolution::Unresolved,
        };
        let key = path.link_key();
        let key = key.trim_end_matches(".md");
        let same: Vec<_> = self
            .suffix_map
            .get(key)
            .into_iter()
            .flatten()
            .filter(|candidate| candidate.link_key().trim_end_matches(".md") == key)
            .cloned()
            .collect();
        if same.is_empty() {
            available_link_candidates(vec![path], admits)
        } else {
            available_link_candidates(same, admits)
        }
    }

    pub(crate) fn link_target_available(&self, path: &str) -> bool {
        !self.note_link_is_unavailable(path)
    }

    /// Name-only navigation can list unavailable notes without resolving them
    /// as document-link destinations or claiming that they have indexed text.
    pub fn note_link_is_unavailable(&self, path: &str) -> bool {
        self.unavailable_links.contains(path)
    }

    /// Same identity rules as `resolve_from`, with borrowed candidate storage.
    fn resolve_from_ref(&self, target: &str, from_note: &str) -> ResolutionRef<'_> {
        let _phase = crate::open_diagnostics::phase("wiki_index_lookup");
        let t = target.split(['#', '^']).next().unwrap_or("").trim();
        let key = t.link_key();
        let key = key.trim_end_matches(".md").trim_matches('/');
        if key.is_empty() {
            return ResolutionRef::Unresolved;
        }
        if key.starts_with("./") || key.starts_with("../") {
            return self
                .walk_relative(key, from_note)
                .and_then(|abs| self.path_map.get(&abs))
                .map_or(ResolutionRef::Unresolved, |p| ResolutionRef::Resolved(p));
        }
        if let Some(path) = self.path_map.get(key) {
            return ResolutionRef::Resolved(path);
        }
        if self.indexed_nested_path(key) {
            return ResolutionRef::Unresolved;
        }
        match self.alias_map.get(key).or_else(|| self.suffix_map.get(key)) {
            None => ResolutionRef::Unresolved,
            Some(c) if c.len() == 1 => ResolutionRef::Resolved(&c[0]),
            Some(c) => ResolutionRef::Ambiguous(c),
        }
    }

    /// Authored aliases, keyed by canonical path. No filesystem I/O.
    pub fn aliases(&self) -> Aliases<'_> {
        self.alias_view()
    }

    fn rebuild_alias_map(&mut self) {
        self.alias_map.clear();
        if self.aliases.is_empty() {
            return;
        }
        let identities: HashSet<_> = self.notes.iter().map(|note| &note.path).collect();
        for (path, names) in &self.aliases {
            if !identities.contains(path) {
                continue;
            }
            for name in names {
                let lower = name.link_key();
                let key = lower.trim_end_matches(".md").trim_matches('/');
                let candidates = self
                    .alias_map
                    .entry(key.into())
                    .or_insert_with(|| self.suffix_map.get(key).cloned().unwrap_or_default());
                candidates.push(path.clone());
            }
        }
        for candidates in self.alias_map.values_mut() {
            candidates.sort();
            candidates.dedup();
        }
    }

    fn update_aliases(&mut self, path: &str, source: Option<&str>) -> bool {
        let aliases = source.map(crate::properties::aliases).unwrap_or_default();
        let previous = self.aliases.remove(path).unwrap_or_default();
        let changed = previous != aliases;
        if !aliases.is_empty() {
            self.aliases.insert(path.into(), aliases);
        }
        changed
    }

    /// Ordinary Markdown is relative-first; existing but unreadable/invalid
    /// local entries must never redirect to a root or suffix namesake.
    pub fn resolve_markdown(&self, path: &str, from: &str) -> Resolution {
        let _phase = crate::open_diagnostics::phase("markdown_index_lookup");
        let Some(path) = crate::document_links::markdown_path(self, path) else {
            return Resolution::Unresolved;
        };
        self.resolve_markdown_admitting(path.as_ref(), from, false, &|path| {
            self.link_target_available(path)
        })
    }

    /// Render-time identity lookup over the captured inventory. Never probes a
    /// filesystem path; local-file verification remains a separate operation.
    pub(crate) fn resolve_markdown_indexed(&self, path: &str, from: &str) -> Resolution {
        let _phase = crate::open_diagnostics::phase("markdown_index_lookup");
        self.resolve_markdown_admitting(path, from, true, &|path| self.link_target_available(path))
    }

    pub(crate) fn resolve_markdown_admitting(
        &self,
        path: &str,
        from: &str,
        indexed: bool,
        admits: &impl Fn(&str) -> bool,
    ) -> Resolution {
        if let Some((nested_root, _)) = self.nested_boundary(from) {
            // The outer inventory does not index a nested vault, but its notes
            // open from the tree. Their relative links name files of that
            // nested vault only (#3950); render-time lookups never probe.
            if indexed {
                return Resolution::Unresolved;
            }
            return self
                .resolve_nested_markdown(path, from, nested_root)
                .filter(|path| admits(path))
                .map_or(Resolution::Unresolved, |path| Resolution::Resolved { path });
        }
        let key = path.link_key();
        let key = key.strip_suffix(".md").unwrap_or(&key);
        let exact = |key: &str| {
            // The wiki index strips repeated .md suffixes. Narrow to that
            // bucket, then retain exactly one filename extension for Markdown.
            let mut candidates: Vec<_> = self
                .suffix_map
                .get(key.trim_end_matches(".md"))
                .into_iter()
                .flatten()
                .filter(|path| path.link_key().strip_suffix(".md") == Some(key))
                .cloned()
                .collect();
            candidates.sort();
            available_link_candidates(candidates, admits)
        };
        if self.single_file && !indexed {
            let candidate = if path.starts_with('/') {
                self.root.join(path.trim_start_matches('/'))
            } else {
                self.root
                    .join(Path::new(from).parent().unwrap_or(Path::new("")))
                    .join(path)
            };
            if candidate
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
            {
                if let Ok(canonical) = crate::open_diagnostics::fs(|| candidate.canonicalize()) {
                    if crate::open_diagnostics::fs(|| canonical.is_file())
                        && canonical.starts_with(&self.root)
                    {
                        return Resolution::Resolved {
                            path: note_path(canonical.strip_prefix(&self.root).unwrap()),
                        };
                    }
                }
            }
        }
        if path.starts_with('/') {
            return self
                .walk_relative(key.trim_start_matches('/'), "")
                .map_or(Resolution::Unresolved, |key| exact(&key));
        }
        let Some(relative) = self.walk_relative(key, from) else {
            return Resolution::Unresolved;
        };
        let local = exact(&relative);
        if local != Resolution::Unresolved {
            return local;
        }
        if self.indexed_nested_path(&relative) {
            return Resolution::Unresolved;
        }
        // A provisional snapshot cannot establish lexical absence. Do not
        // probe cloud-backed paths before the first document is published, or
        // redirect to a root/suffix namesake while local occupancy is unknown.
        if !self.paths_complete() {
            return Resolution::Unresolved;
        }
        // The complete graph uses metadata captured by enumeration, including
        // dangling links and non-directory ancestors, rather than probing per link.
        let local_occupied = if indexed || self.graph_root.is_some() {
            self.indexed_occupied(&format!("{relative}.md"))
        } else {
            let candidate = self
                .root
                .join(Path::new(from).parent().unwrap_or(Path::new("")))
                .join(path);
            !matches!(crate::open_diagnostics::fs(|| std::fs::symlink_metadata(candidate)), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        };
        if local_occupied {
            return Resolution::Unresolved;
        }
        if path.starts_with("./") || path.starts_with("../") {
            return Resolution::Unresolved;
        }
        let root = exact(key);
        if root != Resolution::Unresolved {
            return root;
        }
        if self.indexed_nested_path(key) {
            return Resolution::Unresolved;
        }
        let root_occupied = if indexed || self.graph_root.is_some() {
            self.indexed_occupied(&format!("{key}.md"))
        } else {
            !matches!(crate::open_diagnostics::fs(|| std::fs::symlink_metadata(self.root.join(path))), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        };
        if root_occupied {
            return Resolution::Unresolved;
        }
        let suffix = format!("/{key}");
        let candidates: Vec<_> = self
            .suffix_map
            .get(key.trim_end_matches(".md"))
            .into_iter()
            .flatten()
            .filter(|path| {
                path.link_key()
                    .strip_suffix(".md")
                    .is_some_and(|p| p == key || p.ends_with(&suffix))
            })
            .cloned()
            .collect();
        available_link_candidates(candidates, admits)
    }

    pub(crate) fn graph_alias_path(&self, path: &Path) -> bool {
        path.components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
            || path
                .ancestors()
                .any(|part| self.symlink_paths.contains(&note_path(part).link_key()))
    }

    pub(crate) fn indexed_occupied(&self, path: &str) -> bool {
        self.occupied_paths.contains(path)
            || self.indexed_nested_path(path)
            || Path::new(path)
                .ancestors()
                .skip(1)
                .any(|parent| self.non_directory_paths.contains(&note_path(parent)))
    }

    pub(crate) fn find_directory(&self, key: &str, exact_rel: &str, from: &str) -> Option<String> {
        if self.paths_complete()
            && !self.occupied_paths.is_empty()
            && (!self.occupied_paths.contains(key) || self.non_directory_paths.contains(key))
        {
            return None;
        }
        let index = self.directory_index();
        let matches: Vec<&String> = index
            .paths(self, key)
            .filter(|path| !self.crosses_nested_boundary(Path::new(path), from))
            .collect();
        match matches.as_slice() {
            [only] => Some((*only).clone()),
            many if many.len() > 1 => many
                .iter()
                .find(|path| path.as_str() == exact_rel)
                .map(|path| (*path).clone()),
            _ => None,
        }
    }

    /// Whether a note exists at the exact vault-relative key (no root or suffix
    /// fallback). Used so `X` without a slash gives way only to its direct
    /// neighbour `X.md` (#4534).
    pub(crate) fn has_direct_note(&self, key_without_md: &str) -> bool {
        let bucket = key_without_md
            .rsplit('/')
            .next()
            .unwrap_or(key_without_md)
            .trim_end_matches(".md");
        self.suffix_map
            .get(bucket)
            .into_iter()
            .flatten()
            .any(|path| {
                path.link_key().strip_suffix(".md") == Some(key_without_md)
                    && self.link_target_available(path)
            })
    }

    pub(crate) fn is_directory_symlink(&self, key: &str) -> bool {
        !self.symlink_paths.is_empty()
            && self.symlink_paths.contains(key)
            && self.directory_index().is_directory_symlink(key)
    }

    /// A Markdown link written in a note of a nested vault names a file of that
    /// same nested vault, verified on disk (#3950). The outer inventory has no
    /// entries there, so there is no suffix or root-namesake fallback. A leading
    /// `/` starts at the nested vault's own root. The result is the on-disk
    /// spelling, so a case-insensitive file system opens the real note.
    fn resolve_nested_markdown(&self, path: &str, from: &str, nested_root: &str) -> Option<String> {
        if path.is_empty() || path.contains(['\0', '\\', ':']) {
            return None;
        }
        let (mut parts, rest): (Vec<&str>, &str) = match path.strip_prefix('/') {
            Some(rest) => (nested_root.split('/').collect(), rest),
            None => {
                let mut parts: Vec<&str> = from.split('/').collect();
                parts.pop();
                (parts, path)
            }
        };
        for segment in rest.split('/') {
            match segment {
                "" | "." => {}
                ".." => {
                    parts.pop()?;
                }
                other => parts.push(other),
            }
        }
        let relative = parts.join("/");
        if !Path::new(&relative)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        {
            return None;
        }
        if self.crosses_nested_boundary(Path::new(&relative), from) {
            return None;
        }
        let real = crate::open_diagnostics::fs(|| self.root.join(&relative).canonicalize()).ok()?;
        if !crate::open_diagnostics::fs(|| real.is_file()) {
            return None;
        }
        let root = crate::open_diagnostics::fs(|| self.root.canonicalize()).ok()?;
        let real = real.strip_prefix(&root).ok()?;
        (!self.crosses_nested_boundary(real, from)).then(|| note_path(real))
    }

    /// Apply a `./` `../` target to the directory of `from_note`, yielding a
    /// lowercased vault-relative key, or `None` if it walks above the root.
    pub(crate) fn walk_relative(&self, key: &str, from_note: &str) -> Option<String> {
        let from = from_note.link_key();
        let mut parts: Vec<&str> = from
            .trim_end_matches(".md")
            .split('/')
            .filter(|p| !p.is_empty())
            .collect();
        parts.pop(); // the note itself; links are relative to its directory
        for seg in key.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    // A link that climbs past the vault root names nothing here.
                    parts.pop()?;
                }
                other => parts.push(other),
            }
        }
        if parts.is_empty() {
            return None;
        }
        Some(parts.join("/"))
    }

    /// Every wikilink target written in a note, in document order, unresolved.
    ///
    /// Exposed so the index records what the resolver decided rather than
    /// re-deriving link resolution with a second regex that would be free to
    /// disagree with this one.
    ///
    /// A `[[link]]` inside inline code, a fence or an indented block is an
    /// example, not a link, and is not reported (#20).
    pub fn outbound_links(&self, rel: &str) -> Vec<String> {
        let Ok(text) = self.read_note(rel) else {
            return Vec::new();
        };
        Self::outbound_links_in(&text)
    }

    /// Extract from a source snapshot without reopening its canonical file.
    pub fn outbound_links_in(text: &str) -> Vec<String> {
        let re = wikilink_re();
        prose_spans(text)
            .into_iter()
            .flat_map(|span| {
                re.captures_iter(&text[span])
                    .map(|c| c[1].trim().to_string())
                    .collect::<Vec<_>>()
            })
            .filter(|t| !t.is_empty())
            .collect()
    }

    /// Resolve an image/asset reference (wikilink embed or relative md path) to an absolute path.
    pub fn resolve_asset(&self, target: &str, note_rel: &str) -> Option<PathBuf> {
        // Prefer a real filename, including literal #/% characters, before
        // treating a suffix as Obsidian fragment syntax.
        let target = target.trim();
        self.resolve_asset_path(target, note_rel).or_else(|| {
            let path = target.split(['#', '^']).next().unwrap_or("").trim();
            (path != target)
                .then(|| self.resolve_asset_path(path, note_rel))
                .flatten()
        })
    }

    fn resolve_asset_path(&self, t: &str, note_rel: &str) -> Option<PathBuf> {
        if t.is_empty() {
            return None;
        }
        if !self.paths_complete() && !self.single_file {
            let find = |key: &str| {
                self.entries
                    .iter()
                    .find(|entry| {
                        entry.kind == EntryKind::Attachment
                            && entry.path.link_key() == key.link_key()
                    })
                    .map(|entry| self.root.join(&entry.path))
            };
            let path = Path::new(t);
            if path.is_absolute() {
                return find(&note_path(path.strip_prefix(&self.root).ok()?));
            }
            let local = self.walk_relative(&t.link_key(), note_rel)?;
            if let Some(path) = find(&local) {
                return Some(path);
            }
            if t.starts_with("./") || t.starts_with("../") {
                return None;
            }
            find(t).or_else(|| {
                self.asset_map
                    .get(&t.rsplit('/').next()?.link_key())
                    .cloned()
            })
        } else {
            let visible = |candidate: &Path| {
                if self.nested_boundaries.is_empty() {
                    return candidate.is_file();
                }
                let admitted = |path: &Path| {
                    path.strip_prefix(&self.root)
                        .ok()
                        .is_none_or(|relative| !self.crosses_nested_boundary(relative, note_rel))
                };
                admitted(candidate)
                    && candidate
                        .canonicalize()
                        .ok()
                        .is_some_and(|real| admitted(&real) && real.is_file())
            };
            // relative to note dir
            if let Some(dir) = Path::new(note_rel).parent() {
                let cand = self.root.join(dir).join(t);
                if visible(&cand) {
                    return Some(cand);
                }
            }
            // relative to root
            let cand = self.root.join(t);
            if visible(&cand) {
                return Some(cand);
            }
            if self.nested_boundary(note_rel).is_some() {
                return None;
            }
            // bare filename lookup
            let name = t.rsplit('/').next().unwrap_or(t).link_key();
            self.asset_map.get(&name).cloned().or_else(|| {
                if !self.single_file {
                    return None;
                }
                // Quick mode has no recursive asset map. Resolve only a unique
                // already-admitted attachment, including completed local copies.
                let mut known = self.entries.iter().filter(|entry| {
                    entry.kind == EntryKind::Attachment
                        && Path::new(&entry.path)
                            .file_name()
                            .is_some_and(|file| file.to_string_lossy().link_key() == name)
                });
                let first = known.next()?;
                known.next().is_none().then(|| self.root.join(&first.path))
            })
        }
    }

    /// Stable identity of the metadata used by document-link resolution.
    /// Include occupied paths omitted from visible entries (symlinks, special
    /// files and non-directory ancestors), since they can block fallback.
    /// This reads only the captured inventory, never canonical file contents.
    pub fn link_inventory_revision(&self) -> String {
        if let Some(graph) = self.published_graph() {
            return graph.inventory_revision.clone();
        }
        use sha2::{Digest, Sha256};
        let sorted = |paths: &HashSet<String>| {
            let mut paths: Vec<_> = paths.iter().cloned().collect();
            paths.sort();
            paths
        };
        let bytes = serde_json::to_vec(&(
            &self.entries,
            &self.nested_boundaries.as_ref(),
            &self.unreadable,
            &self.cloud_placeholders,
            self.inventory_complete,
            &self.aliases,
            sorted(&self.occupied_paths),
            sorted(&self.non_directory_paths),
            sorted(&self.symlink_paths),
            &self.unavailable_links,
        ))
        .expect("serializable link inventory");
        format!("{:x}", Sha256::digest(bytes))
    }

    /// Backlinks to `rel`, grouped by source note (path order) and in
    /// source-line order within each note. Uncapped (#25).
    pub fn backlinks(&self, rel: &str) -> Vec<Backlink> {
        if let Some(graph) = self.published_graph() {
            return graph.backlinks.get(rel).cloned().unwrap_or_default();
        }
        self.backlink_map.get(rel).cloned().unwrap_or_default()
    }

    pub(crate) fn resolved_backlink_count(&self, rel: &str) -> usize {
        let graph = self.published_graph();
        let incoming = match &graph {
            Some(graph) => graph.backlinks.get(rel),
            None => self.backlink_map.get(rel),
        };
        incoming
            .into_iter()
            .flatten()
            .filter(|link| !link.ambiguous)
            .count()
    }

    pub fn note_title(&self, rel: &str) -> String {
        Self::title_of(rel)
    }

    /// The display title of a note at `rel`: its file stem.
    pub fn title_of(rel: &str) -> String {
        Path::new(rel)
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string()
    }

    /// Incoming references retain wiki/property extraction and use the shared
    /// document parser/resolver for Markdown links, including Obsidian paths.
    /// Code examples are excluded from both grammars.
    fn build_backlinks_from(
        &mut self,
        checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
        mut source: impl FnMut(&str) -> Option<String>,
    ) -> Result<()> {
        // Wiki resolution needs every declaration first. Retain only outgoing
        // link facts, not a second full-vault source bank; read each note once.
        let resolver = self.backlink_resolver()?;
        let mut links = HashMap::new();
        self.aliases.clear();
        for (count, path) in self
            .notes
            .iter()
            .map(|n| n.path.clone())
            .collect::<Vec<_>>()
            .into_iter()
            .enumerate()
        {
            checkpoint("Preparing aliases", count)?;
            if let Some(text) = source(&path) {
                self.update_aliases(&path, Some(&text));
                links.insert(path.clone(), graph_links(&text, &resolver, &path));
            }
        }
        self.rebuild_alias_map();
        self.build_backlinks_parsed(None, checkpoint, &resolver, |path| links.remove(path))
    }

    fn backlink_resolver(&self) -> Result<Self> {
        // Resolve graph identities against one metadata inventory and canonical
        // root. Full UI/file actions retain their explicit filesystem checks.
        let mut resolver = self.clone();
        resolver.graph_root = Some(canonical_root(&self.root)?);
        resolver.graph_os_paths = Default::default();
        Ok(resolver)
    }

    fn build_backlinks_selected(
        &mut self,
        selected: Option<&std::collections::BTreeSet<String>>,
        checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
        mut source: impl FnMut(&str) -> Option<String>,
    ) -> Result<()> {
        let resolver = self.backlink_resolver()?;
        self.build_backlinks_parsed(selected, checkpoint, &resolver, |path| {
            source(path).map(|text| graph_links(&text, &resolver, path))
        })
    }

    fn build_backlinks_parsed(
        &mut self,
        selected: Option<&std::collections::BTreeSet<String>>,
        checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
        resolver: &Self,
        mut source: impl FnMut(&str) -> Option<Vec<GraphLink>>,
    ) -> Result<()> {
        let indexed = crate::document_links::IndexedResolver::new(resolver);
        let mut map: HashMap<String, Vec<Backlink>> = HashMap::new();
        for (count, note) in self
            .notes
            .iter()
            .filter(|note| selected.is_none_or(|paths| paths.contains(&note.path)))
            .enumerate()
        {
            checkpoint("Preparing backlinks", count)?;
            let Some(links) = source(&note.path) else {
                continue;
            };
            for GraphLink {
                target,
                wiki,
                context,
                property,
            } in links
            {
                // An ambiguous link is recorded against EVERY candidate,
                // marked. The alternatives are both dishonest: giving it to
                // one candidate is the "duplicate stems steal backlinks"
                // bug, and dropping it hides a link that really was written.
                //
                // A link to a non-Markdown file (#2905) resolves through the
                // same index the Reader opens it with, so «Linked from» and
                // click-through can never name different files.
                let file = indexed.file_link(&target, wiki);
                let targets: Vec<(String, bool)> = match if wiki && !file {
                    self.resolve_from(&target, &note.path)
                } else {
                    let resolved = if file {
                        indexed.resolve(&target, wiki, &note.path)
                    } else {
                        crate::document_links::resolve(&target, false, resolver, &note.path)
                    };
                    match resolved.status {
                        "resolved" | "attachment" => Resolution::Resolved {
                            path: resolved.candidates[0].clone(),
                        },
                        "ambiguous" => Resolution::Ambiguous {
                            candidates: resolved.candidates,
                        },
                        _ => Resolution::Unresolved,
                    }
                } {
                    Resolution::Resolved { path } => vec![(path, false)],
                    Resolution::Ambiguous { candidates } => {
                        candidates.into_iter().map(|p| (p, true)).collect()
                    }
                    Resolution::Unresolved => Vec::new(),
                };
                for (resolved, ambiguous) in targets {
                    if resolved == note.path {
                        continue;
                    }
                    let entry = map.entry(resolved).or_default();
                    // Entries for one source note are contiguous at the
                    // tail (notes are walked in order), so the duplicate
                    // check only has to look at that tail. Scanning the
                    // whole list was what made the old 50-cap look like a
                    // performance necessity on hub notes.
                    let existing = entry
                        .iter()
                        .rev()
                        .take_while(|b| b.path == note.path)
                        .position(|b| b.context == context)
                        .map(|k| entry.len() - 1 - k);
                    match existing {
                        // One backlink per (source note, line). If the same
                        // line also names this note unambiguously, that
                        // settles it: keep the entry and drop the warning,
                        // or the reader is told a link is uncertain when a
                        // precise one sits right beside it.
                        Some(i) => entry[i].ambiguous &= ambiguous,
                        // No per-target cap (#25). The old `entry.len() < 50`
                        // guard silently made `Backlinks (50)` read as the
                        // truth on hub notes; measured on an 8k-note vault,
                        // dropping it did not move `Vault::scan` (see the
                        // PR for numbers), so there is nothing to surface.
                        None => entry.push(Backlink {
                            path: note.path.clone(),
                            title: note.title.clone(),
                            context: context.clone(),
                            link: target.to_string(),
                            ambiguous,
                            property: property.clone(),
                        }),
                    }
                }
            }
        }
        // Grouped by source note, in source-line order within a note (#22).
        // `notes` is walked in path order and lines in file order, so the
        // push order already is that; the sort makes it a contract rather
        // than an accident of the walk.
        for links in map.values_mut() {
            links.sort_by(|a, b| a.path.cmp(&b.path));
        }
        self.backlink_map = map;
        Ok(())
    }
}

/// Source-independent facts retained until all alias declarations are known.
struct GraphLink {
    target: String,
    wiki: bool,
    context: String,
    property: Option<String>,
}

fn graph_links(text: &str, resolver: &Vault, from: &str) -> Vec<GraphLink> {
    let frontmatter_len = text.len() - crate::render::without_frontmatter(text).len();
    // YAML-aware ranges exclude alias declarations even in flow mappings and
    // quoted keys. Body syntax keeps the existing cheap wiki graph path.
    let yaml_properties = crate::properties::frontmatter_block(text)
        .and_then(|yaml| crate::properties::parse(yaml).ok())
        .is_some_and(|properties| {
            properties
                .iter()
                .any(|p| crate::properties::alias_key(&p.key))
        });
    let mut occurrences = Vec::new();
    if yaml_properties {
        occurrences.extend(
            crate::link_candidates::syntax::property_targets(text)
                .into_iter()
                .filter_map(|link| {
                    let target = crate::document_links::wiki_parts(&link.text).0;
                    // The graph identifies notes; heading/block intent remains
                    // with the document-link navigation parser.
                    let target = target.split(['#', '^']).next()?.trim();
                    (!target.is_empty()).then(|| (link.range.start, target.to_owned(), true))
                }),
        );
    }
    for span in prose_spans(text) {
        for cap in wikilink_re().captures_iter(&text[span.clone()]) {
            let at = span.start + cap.get(0).unwrap().start();
            if yaml_properties && at < frontmatter_len {
                continue;
            }
            occurrences.push((at, cap[1].trim().to_owned(), true));
        }
    }
    if text.contains("](") || text.contains("]:") {
        occurrences.extend(
            crate::document_links::parse_in_vault(text, resolver, from)
                .into_iter()
                .filter(|link| !link.wiki)
                .map(|link| (link.range.start, link.target, false)),
        );
    }
    occurrences.sort_by_key(|(at, _, _)| *at);
    occurrences
        .into_iter()
        .filter_map(|(at, target, wiki)| {
            let property = (at < frontmatter_len)
                .then(|| property_key(&text[..at]))
                .flatten();
            if property
                .as_deref()
                .is_some_and(crate::properties::alias_key)
            {
                return None;
            }
            Some(GraphLink {
                target,
                wiki,
                context: line_around(text, at).trim().chars().take(240).collect(),
                property,
            })
        })
        .collect()
}

/// The wikilink shape the link graph and the index scan for: target, optional
/// `#heading` / `^block`, optional `|alias`.
fn wikilink_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\[\[([^\]\[|#^]+)(?:[#^][^\]\[|]*)?(?:\|[^\]\[]*)?\]\]").unwrap()
    })
}

/// The frontmatter key owning the link that starts after `before`: the last
/// unindented `key:` line at or above it (list items sit under their key).
fn property_key(before: &str) -> Option<String> {
    before.lines().rev().find_map(|line| {
        // Indented items belong to the key above; comments name nothing.
        if line.starts_with([' ', '\t', '-', '#']) || line.starts_with("---") {
            return None;
        }
        let (key, _) = line.split_once(':')?;
        let key = key
            .trim()
            .trim_start_matches('\u{feff}')
            .trim_matches(['"', '\'']);
        (!key.is_empty()).then(|| key.to_owned())
    })
}

/// The full source line containing byte offset `at`, without its newline.
fn line_around(text: &str, at: usize) -> &str {
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    text[start..end].trim_end_matches('\r')
}

#[cfg(test)]
mod context_link_tests {
    use super::Backlink;

    fn bl(context: &str, link: &str) -> Backlink {
        Backlink {
            path: "src.md".into(),
            title: "src".into(),
            context: context.into(),
            link: link.into(),
            ambiguous: false,
            property: None,
        }
    }

    fn check(context: &str, link: &str, plain: &str, shown: Option<&str>) {
        let (text, range) = bl(context, link).context_plain_with_link();
        assert_eq!(text, plain, "context {context:?}");
        assert_eq!(
            range.clone().map(|r| &text[r]),
            shown,
            "context {context:?} -> {text:?} {range:?}"
        );
    }

    #[test]
    fn link_at_start_middle_and_end() {
        check(
            "[[target]] opens the line",
            "target",
            "target opens the line",
            Some("target"),
        );
        check(
            "see [[target]] here",
            "target",
            "see target here",
            Some("target"),
        );
        check(
            "ends with [[target]]",
            "target",
            "ends with target",
            Some("target"),
        );
    }

    #[test]
    fn alias_range_is_the_alias() {
        check(
            "see [[target|the alias]] here",
            "target",
            "see the alias here",
            Some("the alias"),
        );
    }

    #[test]
    fn heading_and_block_refs_are_the_same_target() {
        check(
            "see [[target#Heading]] here",
            "target",
            "see target here",
            Some("target"),
        );
        check(
            "see [[target^blk|T]] here",
            "target",
            "see T here",
            Some("T"),
        );
    }

    #[test]
    fn link_inside_bold_maps_past_the_stripped_markers() {
        check(
            "**bold [[target]] text** tail",
            "target",
            "bold target text tail",
            Some("target"),
        );
        check("> - **also** [[target|T]]", "target", "also T", Some("T"));
    }

    #[test]
    fn only_the_matching_link_is_marked() {
        check(
            "[[other]] and then [[target]]",
            "target",
            "other and then target",
            Some("target"),
        );
        // Two hits: the first one is the range.
        check(
            "[[target]] / [[target|again]]",
            "target",
            "target / again",
            Some("target"),
        );
    }

    #[test]
    fn no_matching_link_is_none() {
        check(
            "plain prose without a link",
            "target",
            "plain prose without a link",
            None,
        );
        check("[[other]] only", "target", "other only", None);
        check(
            "[[targeted]] is not target",
            "target",
            "targeted is not target",
            None,
        );
    }

    #[test]
    fn link_inside_markdown_link_text_is_still_found() {
        check(
            "[go [[target]]](https://x)",
            "target",
            "go target",
            Some("target"),
        );
    }

    #[test]
    fn plain_and_with_link_agree() {
        let b = bl("- *x* `[[target]]` and [[target|T]]", "target");
        let (text, range) = b.context_plain_with_link();
        assert_eq!(text, b.context_plain());
        // The one in the code span is verbatim, not a link.
        assert_eq!(range.map(|r| &text[r]), Some("T"));
    }
}

#[cfg(test)]
mod browser_inventory_tests {
    #[test]
    fn cloud_document_paths_are_platform_neutral_and_metadata_only() {
        use std::path::Path;
        assert_eq!(
            super::cloud_document_path(Path::new("folder/.Заметка.md.icloud")),
            Path::new("folder/Заметка.md")
        );
        for name in ["Note.md", "note.icloud", ".icloud", "..icloud", "...icloud"] {
            assert_eq!(super::cloud_document_path(Path::new(name)), Path::new(name));
        }
    }

    use super::*;

    #[test]
    fn unreadable_source_does_not_discard_readable_notes_or_backlinks() {
        let root = std::env::temp_dir().join(format!("okilum-partial-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        for (name, source) in [
            ("blocked.md", "private"),
            ("good.md", "[[target]]"),
            ("target.md", "target"),
        ] {
            std::fs::write(root.join(name), source).unwrap();
        }
        let (vault, sources) =
            Vault::scan_snapshot_read_with(&root, &mut |_, _| Ok(()), &mut |path| {
                if path.ends_with("blocked.md") {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "Access is denied",
                    ))
                } else {
                    std::fs::read(path)
                }
            })
            .unwrap();
        assert!(vault.inventory_scanned);
        assert!(!vault.inventory_complete);
        assert_eq!(sources.len(), 2);
        assert_eq!(sources["good.md"], b"[[target]]");
        assert!(!sources.contains_key("blocked.md"));
        assert_eq!(vault.unreadable.len(), 1);
        assert_eq!(vault.unreadable[0].path, root.join("blocked.md"));
        assert_eq!(vault.unreadable[0].operation, "read note");
        // A file that cannot be read for another reason is not "just not UTF-8": paths are
        // still trusted only when the inventory is complete (#1120 keeps this boundary).
        assert!(!vault.paths_complete());
        assert!(vault.unreadable[0].error.contains("Access is denied"));
        assert_eq!(vault.backlinks("target.md")[0].path, "good.md");
        // Keep known identities: an unreadable duplicate must not turn into a
        // different apparently unique link target.
        assert_eq!(vault.resolve("blocked").path(), Some("blocked.md"));
        assert_eq!(std::fs::read(root.join("blocked.md")).unwrap(), b"private");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn enumeration_error_keeps_its_path_and_continues_to_healthy_entries() {
        let root =
            std::env::temp_dir().join(format!("okilum-enumeration-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("Readable")).unwrap();
        std::fs::write(root.join("Readable/note.md"), "readable").unwrap();
        let missing = root.join("Unavailable");
        let failure = WalkDir::new(&missing).into_iter().next().unwrap();
        assert!(
            failure.is_err(),
            "The error-injection positive control must fire"
        );
        let entries = std::iter::once(failure).chain(WalkDir::new(&root));
        let vault = Vault::scan_metadata_entries(&root, &mut |_, _| Ok(()), None, entries).unwrap();
        assert!(vault.inventory_scanned);
        assert!(!vault.inventory_complete);
        assert_eq!(vault.notes.len(), 1);
        assert_eq!(vault.notes[0].path, "Readable/note.md");
        assert_eq!(vault.unreadable[0].path, missing);
        assert_eq!(vault.unreadable[0].operation, "enumerate entry");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn discovery_tells_an_empty_vault_from_an_unreadable_one() {
        let fixture = tempfile::tempdir().unwrap();
        let mut ok = || Ok(());
        let empty = fixture.path().join("Fresh");
        std::fs::create_dir_all(empty.join("Pictures")).unwrap();
        std::fs::write(empty.join("Pictures/cat.png"), b"png").unwrap();
        assert_eq!(Vault::discover(&empty, &mut ok).unwrap(), Discovery::Empty);
        let notes = fixture.path().join("Notes");
        std::fs::create_dir_all(&notes).unwrap();
        std::fs::write(notes.join("Plan.md"), "# Plan").unwrap();
        assert_eq!(
            Vault::discover(&notes, &mut ok).unwrap(),
            Discovery::Found("Plan.md".into())
        );
        // Damaged encoding still has a readable display projection, as root too.
        let unreadable = fixture.path().join("Broken");
        std::fs::create_dir_all(&unreadable).unwrap();
        std::fs::write(unreadable.join("bad.md"), [0xff, 0xfe]).unwrap();
        assert_eq!(
            Vault::discover(&unreadable, &mut ok).unwrap(),
            Discovery::Found("bad.md".into()),
            "damaged Markdown stays discoverable"
        );
    }

    #[test]
    fn root_errors_and_cancellation_remain_fatal_and_pathful() {
        let root = std::env::temp_dir().join(format!("okilum-root-{}", uuid::Uuid::new_v4()));
        let error = Vault::scan(&root).err().expect("Missing root must fail");
        assert!(error.to_string().contains(&root.display().to_string()));
        std::fs::create_dir_all(&root).unwrap();
        let error = Vault::scan_snapshot_with(&root, &mut |phase, _| {
            if phase == "Reading notes" {
                anyhow::bail!("cancelled");
            }
            Ok(())
        });
        assert!(error.is_ok(), "Empty positive control completes");
        std::fs::write(root.join("note.md"), "body").unwrap();
        assert!(Vault::scan_snapshot_with(&root, &mut |phase, _| {
            if phase == "Reading notes" {
                anyhow::bail!("cancelled");
            }
            Ok(())
        })
        .is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn selected_hidden_root_is_read_but_nested_service_directories_are_excluded() {
        let temp = tempfile::tempdir().unwrap();
        for name in [".vault", ".git"] {
            let root = temp.path().join(name);
            std::fs::create_dir_all(root.join(".git")).unwrap();
            std::fs::create_dir_all(root.join("node_modules")).unwrap();
            std::fs::write(root.join("note.md"), "# Visible").unwrap();
            std::fs::write(root.join("diagram.svg"), "fixture").unwrap();
            std::fs::write(root.join(".git/ignored.md"), "hidden service data").unwrap();
            std::fs::write(root.join("node_modules/ignored.md"), "generated").unwrap();
            let vault = Vault::scan(&root).unwrap();
            assert_eq!(vault.notes.len(), 1);
            assert_eq!(vault.notes[0].path, "note.md");
            assert!(vault
                .entries
                .iter()
                .any(|entry| entry.path == "diagram.svg"));
            assert!(!vault
                .entries
                .iter()
                .any(|entry| entry.path.starts_with(".git")
                    || entry.path.starts_with("node_modules")));
            assert_eq!(
                Vault::discover_document(&root, &mut || Ok(())).unwrap(),
                Some("note.md".into())
            );
        }
    }

    #[test]
    fn metadata_preserves_empty_folders_duplicates_and_scan_boundaries() {
        let root = std::env::temp_dir().join(format!("okilum-tree-{}", uuid::Uuid::new_v4()));
        for dir in [
            "Dev/Areas/Empty",
            "Projects/Unicode З",
            "Arbitrary",
            ".hidden",
            "node_modules",
        ] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in [
            "Dev/Areas/duplicate.md",
            "Projects/Unicode З/duplicate.md",
            "Dev/Areas/image.png",
            "Arbitrary/image.png",
            "Arbitrary/manual.pdf",
            ".hidden/secret.md",
            "node_modules/generated.md",
            "Arbitrary/ignored.txt",
            "Arbitrary/photo.heic",
            "Arbitrary/slides.pptx",
            "Arbitrary/archive.zip",
            "Arbitrary/LICENSE",
        ] {
            std::fs::write(root.join(file), b"# fixture").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("Arbitrary"), root.join("shortcut")).unwrap();
        let v = Vault::scan_metadata(&root).unwrap();
        let entries: HashMap<_, _> = v
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e.kind))
            .collect();
        assert_eq!(entries["Dev/Areas/Empty"], EntryKind::Directory);
        assert_eq!(entries["Dev/Areas/image.png"], EntryKind::Attachment);
        assert_eq!(entries["Arbitrary/image.png"], EntryKind::Attachment);
        assert_eq!(entries["Arbitrary/manual.pdf"], EntryKind::Attachment);
        assert_eq!(v.notes.len(), 3);
        for file in ["photo.heic", "slides.pptx", "archive.zip", "LICENSE"] {
            assert_eq!(
                entries[format!("Arbitrary/{file}").as_str()],
                EntryKind::Attachment
            );
        }
        assert_eq!(entries["Arbitrary/ignored.txt"], EntryKind::Attachment);
        assert_eq!(entries[".hidden/secret.md"], EntryKind::Markdown);
        assert!(!entries
            .keys()
            .any(|p| p.starts_with("node_modules") || p.starts_with("shortcut")));
        assert!(matches!(
            v.resolve("duplicate"),
            Resolution::Ambiguous { .. }
        ));
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod property_backlink_tests {
    use super::*;

    #[test]
    fn frontmatter_links_carry_their_key_and_body_links_do_not() {
        let root = std::env::temp_dir().join(format!("okilum-386-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("a.md"),
            "---\ntype: note\nrelated:\n# TODO: verify\n  - \"[[b]]\"\n\"project\": \"[[c]]\"\n---\nBody mentions [[b]].\n",
        )
        .unwrap();
        std::fs::write(root.join("b.md"), "# B\n").unwrap();
        std::fs::write(root.join("c.md"), "# C\n").unwrap();
        let vault = Vault::scan(&root).unwrap();
        let to_b: Vec<Option<String>> = vault
            .backlinks("b.md")
            .into_iter()
            .map(|b| b.property)
            .collect();
        assert_eq!(to_b, [Some("related".to_string()), None]);
        let to_c: Vec<Option<String>> = vault
            .backlinks("c.md")
            .into_iter()
            .map(|b| b.property)
            .collect();
        assert_eq!(to_c, [Some("project".to_string())]);
        let _ = std::fs::remove_dir_all(root);
    }
}

#[cfg(test)]
mod preimage_visibility_tests {
    use super::*;
    use std::fs;

    #[test]
    fn appledouble_is_excluded_before_lossy_utf8_inventory_and_display() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        let bytes = [0x00, 0x05, 0x16, 0x07, 0xff];
        fs::write(root.join("._Note.md"), bytes).unwrap();
        fs::write(root.join("Note.md"), "# Visible note\n").unwrap();
        fs::write(root.join("Damaged.md"), b"# Damaged\n\xff").unwrap();
        assert!(service_path(Path::new("._Note.md")));
        let vault = Vault::scan(root).unwrap();
        assert_eq!(
            vault.notes.len(),
            2,
            "real damaged notes still enter the lossy display inventory"
        );
        assert!(vault.notes.iter().any(|note| note.path == "Note.md"));
        assert!(vault.notes.iter().all(|note| note.path != "._Note.md"));
        assert!(vault.entries.iter().all(|entry| entry.path != "._Note.md"));
        assert!(
            vault
                .unreadable
                .iter()
                .all(|entry| entry.path != root.join("._Note.md")),
            "metadata is excluded before it can become an encoding diagnostic"
        );
        assert!(!vault.note_encoding("._Note.md").read_only());
        assert!(
            vault.read_note_display("._Note.md").is_err(),
            "explicit display cannot offer Repair for a sidecar"
        );
        assert!(
            vault
                .read_note_display("Damaged.md")
                .unwrap()
                .encoding
                .read_only(),
            "positive control: genuine invalid UTF-8 remains repairable"
        );
        let cached = Vault::from_note_paths(["._Note.md".into(), "Note.md".into()]);
        assert_eq!(
            cached.notes.len(),
            1,
            "cached identities use the same exclusion"
        );
        assert_eq!(fs::read(root.join("._Note.md")).unwrap(), bytes);
    }
    #[test]
    fn windows_history_preimages_are_service_files_on_every_platform() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir(root.join("nested")).unwrap();
        let filename = format!(".okilum-save-{}.previous", uuid::Uuid::new_v4());
        let hidden = root.join("nested").join(&filename);
        fs::write(&hidden, "source preimage").unwrap();
        fs::write(root.join("nested/Visible.md"), "# positive control").unwrap();
        let service_names = [
            ".okilum-save-user.previous",
            ".okilum-save-icf3uR",
            ".okilum-save-legacy.md",
            ".okilum-save-proposed.prepared",
            ".okilum-save-conflict.raced",
            ".okilum-create-interrupted.md",
            ".okilum-create-8db23a26-cb93-4484-aafe-923e716e2f5c",
        ];
        for name in service_names {
            fs::write(root.join("nested").join(name), "protected recovery bytes").unwrap();
            assert!(service_path(Path::new(&format!("nested/{name}"))));
        }
        fs::write(
            root.join("nested/.ordinary.md"),
            "# ordinary hidden control",
        )
        .unwrap();
        assert!(service_path(Path::new(&format!("nested/{filename}"))));
        assert!(!windows_preimage_name(std::ffi::OsStr::new(
            ".okilum-save-user.previous"
        )));
        assert!(!service_path(Path::new("nested/.ordinary.md")));
        assert!(!windows_preimage_name(std::ffi::OsStr::new(
            &filename.replace('-', "")
        )));
        // Okilum's per-vault settings and their Syncthing conflict copies
        // (#1327) are never notes, files in the tree or search results.
        fs::create_dir_all(root.join(".okilum")).unwrap();
        fs::write(root.join(".okilum/vault.json"), r#"{"name":"Work"}"#).unwrap();
        fs::write(
            root.join(".okilum/vault.sync-conflict-20261015-120000-ABCDEFG.json"),
            r#"{"name":"Home"}"#,
        )
        .unwrap();
        fs::write(root.join(".okilum/Looks like a note.md"), "# not a note").unwrap();
        assert!(service_path(Path::new(".okilum/vault.json")));
        let vault = Vault::scan(root).unwrap();
        assert!(vault.notes.iter().any(|n| n.path == "nested/Visible.md"));
        assert!(
            vault
                .entries
                .iter()
                .all(|e| !e.path.starts_with(".okilum/"))
                && vault.notes.iter().all(|n| !n.path.starts_with(".okilum/")),
            "Okilum's vault settings stay out of the inventory"
        );
        assert!(vault
            .entries
            .iter()
            .any(|e| e.path == "nested/.ordinary.md"));
        assert!(vault
            .entries
            .iter()
            .all(|entry| !service_path(Path::new(&entry.path))));
        assert!(vault
            .notes
            .iter()
            .all(|note| !service_path(Path::new(&note.path))));
        for name in service_names {
            assert!(
                fs::read(root.join("nested").join(name)).is_ok(),
                "inventory preserves recovery bytes"
            );
        }
        assert!(!vault.entries.iter().any(|e| e.path.ends_with(&filename)));
        assert!(
            fs::read(&hidden).is_ok(),
            "inventory never deletes recovery"
        );
        // Older cached inventories may still contain this attachment. Quick Open
        // must suppress it before offering file-name matches as well.
        let mut cached = vec![
            VaultEntry {
                path: format!("nested/{filename}"),
                kind: EntryKind::Attachment,
            },
            VaultEntry {
                path: "nested/.ordinary.md".into(),
                kind: EntryKind::Markdown,
            },
        ];
        cached.extend(service_names.into_iter().map(|name| VaultEntry {
            path: format!("nested/{name}"),
            kind: EntryKind::Attachment,
        }));
        let palette = crate::quick_open::inventory(vault.notes.clone(), &cached);
        assert!(palette.iter().any(|n| n.path == "nested/Visible.md"));
        assert!(palette.iter().any(|n| n.path == "nested/.ordinary.md"));
        assert!(palette
            .iter()
            .all(|note| !service_path(Path::new(&note.path))));
        assert!(!palette.iter().any(|n| n.path.ends_with(&filename)));
    }
}

#[cfg(test)]
#[path = "vault/alias_tests.rs"]
mod alias_tests;

#[cfg(test)]
mod quick_attachment_receipt_tests {
    use super::*;

    #[test]
    fn quick_assets_use_only_unique_admitted_paths_without_scanning_other_folders() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for folder in ["attachments", "unexpanded"] {
            std::fs::create_dir(root.join(folder)).unwrap();
            std::fs::write(root.join(folder).join("image.png"), b"attachment").unwrap();
        }
        let mut vault = Vault::from_note_paths(std::iter::empty());
        vault.root = root.to_owned();
        vault.single_file = true;
        vault.entries.push(VaultEntry {
            path: "attachments/image.png".into(),
            kind: EntryKind::Attachment,
        });
        assert_eq!(
            vault.resolve_asset("image.png", "note.md"),
            Some(root.join("attachments/image.png"))
        );
        vault.entries.push(VaultEntry {
            path: "unexpanded/image.png".into(),
            kind: EntryKind::Attachment,
        });
        assert_eq!(
            vault.resolve_asset("image.png", "note.md"),
            None,
            "known duplicates must not pick a winner"
        );
        assert_eq!(
            vault.resolve_asset("attachments/image.png", "note.md"),
            Some(root.join("attachments/image.png"))
        );
        let unicode = "attachments/Снимок экрана.PNG";
        std::fs::write(root.join(unicode), b"unicode attachment").unwrap();
        vault.entries.push(VaultEntry {
            path: unicode.into(),
            kind: EntryKind::Attachment,
        });
        assert_eq!(
            vault.resolve_asset("Снимок экрана.PNG", "note.md"),
            Some(root.join(unicode)),
            "match the full-vault Unicode filename lookup while retaining exact path bytes"
        );
    }
}

impl Vault {
    /// Returns true when scan diagnostics indicate the network vault root itself
    /// is unavailable rather than a single denied child entry under an online share.
    pub fn network_root_unavailable(&self) -> bool {
        self.network_root_unavailable_with_probe(probe_root_readable)
    }

    fn network_root_unavailable_with_probe(
        &self,
        mut root_readable: impl FnMut(&Path) -> bool,
    ) -> bool {
        let mut probed: Option<bool> = None;
        self.unreadable.iter().any(|item| {
            if item.path != self.root {
                return false;
            }
            // Linux CIFS/SMB can report EACCES on a denied child entry under `root`
            // with `path == root` during `enumerate entry`. An SMB session revoked
            // mid-readdir after some notes were collected produces the same shape,
            // so probe `self.root` directly before concluding the share is online.
            let child_denied_during_walk = !self.notes.is_empty()
                && item.operation == "enumerate entry"
                && is_permission_denied_error(&item.error)
                && *probed.get_or_insert_with(|| root_readable(&self.root));
            !child_denied_during_walk
        })
    }
}

fn probe_root_readable(root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    entries.into_iter().any(|entry| entry.is_ok())
}

fn is_permission_denied_error(error: &str) -> bool {
    error.contains("Permission denied")
        || error.contains("Access is denied")
        || has_exact_os_error(error, 13)
}

fn has_exact_os_error(error: &str, code: i32) -> bool {
    let mut rest = error;
    while let Some(index) = rest.find("os error ") {
        rest = &rest[index + "os error ".len()..];
        let digits_len = rest
            .bytes()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if digits_len > 0 && rest[..digits_len].parse::<i32>().ok() == Some(code) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod network_root_unavailable_tests {
    use super::*;

    #[test]
    fn network_root_unavailable_allows_denied_child_entry_when_notes_loaded() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("00-Index.md"), "# Index\n").unwrap();
        let root = dir.path().to_path_buf();
        let mut vault = Vault::from_note_paths(["00-Index.md".into()]);
        vault.root = root.clone();
        vault.unreadable.push(UnreadableEntry {
            path: root,
            operation: "enumerate entry",
            error: "Permission denied (os error 13)".into(),
        });
        assert!(!vault.network_root_unavailable());

        vault.unreadable[0].error = "Input/output error (os error 5)".into();
        assert!(vault.network_root_unavailable());

        vault.unreadable[0].error = "Permission denied (os error 13)".into();
        vault.notes.clear();
        assert!(vault.network_root_unavailable());
    }

    #[test]
    fn network_root_unavailable_rejects_os_error_130_family() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("00-Index.md"), "# Index\n").unwrap();
        let root = dir.path().to_path_buf();
        for error in [
            "Owner died (os error 130)",
            "State not recoverable (os error 131)",
            "Operation not possible due to RF-kill (os error 132)",
            "Memory page has hardware error (os error 133)",
        ] {
            let mut vault = Vault::from_note_paths(["00-Index.md".into()]);
            vault.root = root.clone();
            vault.unreadable.push(UnreadableEntry {
                path: root.clone(),
                operation: "enumerate entry",
                error: error.into(),
            });
            assert!(
                vault.network_root_unavailable(),
                "must treat {error} as root unavailable"
            );
        }
    }

    #[test]
    fn network_root_unavailable_detects_revoked_root_after_partial_notes() {
        let dir = tempfile::tempdir().unwrap();
        let missing_root = dir.path().join("revoked-smb-session");
        let mut vault = Vault::from_note_paths(["00-Index.md".into()]);
        vault.root = missing_root.clone();
        vault.unreadable.push(UnreadableEntry {
            path: missing_root,
            operation: "enumerate entry",
            error: "Permission denied (os error 13)".into(),
        });
        assert!(
            vault.network_root_unavailable(),
            "revoked/unreadable root must be treated as unavailable even with partial notes"
        );
        assert!(
            vault.network_root_unavailable_with_probe(|_| false),
            "failed root probe must mark vault unavailable"
        );
        assert!(
            !vault.network_root_unavailable_with_probe(|_| true),
            "readable root probe confirms denied child entry only"
        );
    }
}
