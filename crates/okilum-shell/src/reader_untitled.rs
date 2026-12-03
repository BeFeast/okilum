//! Untitled new files kept as drafts (#1528), like Notepad++ and Zed.
//!
//! «New untitled file» needs no name and no folder. Its text is a real file
//! in Okilum's own state directory (`<state>/untitled/<id>/Untitled.md`),
//! opened in single-file mode, so the editor's autosave and recovery drafts
//! protect it exactly like any other file: a crash or kill loses nothing, and
//! quitting never asks «Save changes?». The draft reappears in Recent with an
//! «Unsaved» badge until Save puts it in a chosen folder. Save proposes the
//! folder of the file the draft was created from.
use super::*;
use serde::{Deserialize, Serialize};

pub(super) mod archive;
pub(super) mod discard;
pub(super) mod types;

/// Below the session directory; never inside a vault or an index.
const DIRECTORY: &str = "untitled";
/// The one document of a Markdown draft folder, the default type. A draft
/// of another type (#3474) is `Untitled.<extension>`; `document` finds it.
pub(super) const FILE: &str = "Untitled.md";
/// The name of every draft document, before its extension.
pub(super) use okilum_shell_kit::draft_types::STEM;
const META: &str = "draft.json";
/// Written when Save put the text and attachments elsewhere: a manifest of
/// exactly what was saved. It counts only while it still matches the folder.
const SAVED: &str = "saved";
/// How long a saved draft folder stays before it is removed.
const SAVED_LIFETIME: u64 = 600;
/// Recent shows at most this many drafts.
const LISTED: usize = 40;
/// A draft folder with more files than this is never classified, only kept.
const MAX_ATTACHMENTS: usize = 512;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
struct Meta {
    /// The folder of the file the draft was created from: where Save starts.
    #[serde(default)]
    origin: Option<PathBuf>,
    #[serde(default)]
    created: u64,
    #[serde(default)]
    number: Option<u64>,
    /// Metadata from before typed drafts always denotes Untitled.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    document: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retype: Option<types::PendingMove>,
}

/// One attachment of a draft: its path below the draft folder, size and digest.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Attachment {
    pub relative: PathBuf,
    pub size: u64,
    pub sha256: String,
}

/// What Save put elsewhere. The draft is retired only while its current text
/// and attachments are exactly these: newer edits from any window revive it.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
struct Manifest {
    text_sha256: String,
    attachments: Vec<Attachment>,
}

/// What a draft holds right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Content {
    /// The newest text: the recovery journal when it is ahead of the file
    /// (a crash before the first autosave), else the file.
    Text(String),
    /// The file or its recovery data cannot be read: keep, never classify.
    Unknown,
}

/// One unsaved draft, as Recent lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Listed {
    pub file: PathBuf,
    pub label: String,
    pub default_label: String,
    pub modified: u64,
}

/// The person's home folder.
pub(super) fn home() -> Option<PathBuf> {
    #[cfg(windows)]
    let home = dirs::home_dir();
    #[cfg(not(windows))]
    let home = std::env::var_os("HOME").map(PathBuf::from);
    home.filter(|home| home.is_absolute())
}

fn drafts_directory(session: &Path) -> PathBuf {
    session.join(DIRECTORY)
}

/// The editor's recovery journals, as `Reader::open_source` uses them.
fn recovery_directory(session: &Path) -> PathBuf {
    session.join("editor-drafts")
}

fn seconds(time: std::time::SystemTime) -> u64 {
    time.duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

fn digest(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    format!("{:x}", sha2::Sha256::digest(bytes))
}

/// Whether `name` is a draft document's name: `Untitled.md` or
/// `Untitled.<extension>` of a type a draft can have.
pub(super) fn is_document_name(name: &str) -> bool {
    name.strip_prefix(STEM)
        .and_then(|rest| rest.strip_prefix('.'))
        .is_some_and(|extension| types::by_extension(extension).is_some())
}

/// Only draft metadata can authorize a document. In particular, a missing
/// legacy Markdown file never makes an attachment the document.
pub(super) fn authoritative_document_name(folder: &Path) -> Option<String> {
    let meta = read_meta(folder)?;
    document_name_in(folder, &meta)
}

fn document_name_in(folder: &Path, meta: &Meta) -> Option<String> {
    let name = meta.document.as_deref().unwrap_or(FILE);
    if !is_document_name(name) {
        return None;
    }
    let source = folder.join(name);
    if let Some(pending) = &meta.retype {
        return pending.resolve(&source);
    }
    std::fs::symlink_metadata(source)
        .ok()
        .filter(|meta| meta.is_file())
        .map(|_| name.to_owned())
}

/// The draft's document file, when its metadata and files establish one.
pub(super) fn document(folder: &Path) -> Option<PathBuf> {
    authoritative_document_name(folder).map(|name| folder.join(name))
}

/// The draft's type extension, from its document's name (`md` by default).
pub(super) fn document_extension(folder: &Path) -> String {
    authoritative_document_name(folder).map_or_else(|| "md".into(), |name| extension_of(&name))
}

fn extension_of(name: &str) -> String {
    Path::new(name)
        .extension()
        .map(|extension| extension.to_string_lossy().into_owned())
        .unwrap_or_else(|| "md".into())
}

/// Create an empty draft and return its file. The folder and its metadata are
/// synced before the path is handed out, so a crash right after leaves a
/// draft that Recent can list, never a dangling reference.
pub(super) fn create(session: &Path, origin: Option<&Path>) -> anyhow::Result<PathBuf> {
    create_typed(session, origin, &types::MARKDOWN)
}

/// `create` for a draft of `kind`: its document is `Untitled.<extension>`.
pub(super) fn create_typed(
    session: &Path,
    origin: Option<&Path>,
    kind: &types::DraftType,
) -> anyhow::Result<PathBuf> {
    let parent = drafts_directory(session);
    std::fs::create_dir_all(&parent)?;
    collect(session, reader_sidebar::now());
    let number = reserve_number(session)?;
    let directory = parent.join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&directory)?;
    let meta = Meta {
        origin: origin
            .filter(|path| path.is_absolute())
            .map(Path::to_path_buf),
        created: reader_sidebar::now(),
        number: Some(number),
        document: Some(kind.file_name()),
        retype: None,
    };
    write_new(&directory.join(META), &serde_json::to_vec(&meta)?)?;
    let file = directory.join(kind.file_name());
    write_new(&file, b"")?;
    #[cfg(unix)]
    {
        std::fs::File::open(&directory)?.sync_all()?;
        std::fs::File::open(&parent)?.sync_all()?;
    }
    Ok(file)
}

/// Reserve before creating the draft so a removed or trashed draft's number
/// cannot be reused, even if it is later restored. A failed create can leave
/// a gap. The separate lock serializes reservations across windows/processes.
fn reserve_number(session: &Path) -> anyhow::Result<u64> {
    use std::io::Write as _;

    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(session.join("untitled-number.lock"))?;
    lock.lock()?;
    let counter = session.join("untitled-number");
    let previous: u64 = match std::fs::read_to_string(&counter) {
        Ok(value) => value.trim().parse()?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
        Err(error) => return Err(error.into()),
    };
    let number = previous
        .checked_add(1)
        .ok_or_else(|| anyhow::anyhow!("Scratch draft numbers exhausted"))?;
    let mut next = tempfile::NamedTempFile::new_in(session)?;
    writeln!(next, "{number}")?;
    next.as_file().sync_all()?;
    next.persist(counter)?;
    #[cfg(unix)]
    std::fs::File::open(session)?.sync_all()?;
    Ok(number)
}

/// Create `path` (never replace it) with `bytes`, synced.
fn write_new(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

/// The draft's newest text, consulting recovery before the file.
pub(super) fn content(session: &Path, folder: &Path) -> Content {
    let Some(file) = document(folder) else {
        return Content::Unknown;
    };
    match okilum_core::file_editor::FileEditor::unsaved_draft_text(
        &file,
        &recovery_directory(session),
    ) {
        Ok(Some(text)) => return Content::Text(text),
        Ok(None) => {}
        Err(_) => return Content::Unknown,
    }
    match std::fs::read_to_string(&file) {
        Ok(text) => Content::Text(text),
        Err(_) => Content::Unknown,
    }
}

/// Every file of the draft folder except its own bookkeeping and hidden
/// top-level temporaries: pasted images and files. `None` when the folder cannot be read completely.
pub(super) fn attachments(folder: &Path) -> Option<Vec<Attachment>> {
    let own = authoritative_document_name(folder)?;
    let mut found = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        for entry in std::fs::read_dir(folder.join(&relative)).ok()? {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let child = relative.join(&name);
            let kind = entry.file_type().ok()?;
            // Okilum's own bookkeeping and hidden temporaries at the top.
            if relative.as_os_str().is_empty()
                && ([own.as_str(), META, SAVED].iter().any(|own| name == *own)
                    || name.to_string_lossy().starts_with('.'))
            {
                continue;
            }
            if kind.is_dir() {
                pending.push(child);
            } else {
                let bytes = std::fs::read(folder.join(&child)).ok()?;
                found.push(Attachment {
                    relative: child,
                    size: bytes.len() as u64,
                    sha256: digest(&bytes),
                });
            }
            if found.len() + pending.len() > MAX_ATTACHMENTS {
                return None;
            }
        }
    }
    found.sort();
    Some(found)
}

/// Whether an editor in any window still holds the draft. Unknown counts as live.
pub(super) fn live(session: &Path, folder: &Path) -> bool {
    document(folder).is_none_or(|file| {
        okilum_core::file_editor::FileEditor::editor_active(&file, &recovery_directory(session))
            .unwrap_or(true)
    })
}

/// The draft was saved elsewhere and has not changed since: its manifest
/// still matches its text (recovery included) and its attachments.
fn retired(session: &Path, folder: &Path) -> bool {
    let Ok(bytes) = std::fs::read(folder.join(SAVED)) else {
        return false;
    };
    let Ok(manifest) = serde_json::from_slice::<Manifest>(&bytes) else {
        return false;
    };
    let Content::Text(text) = content(session, folder) else {
        return false;
    };
    digest(text.as_bytes()) == manifest.text_sha256
        && attachments(folder).as_ref() == Some(&manifest.attachments)
}

/// Reclaim a Save staging copy only after its manifest proves its contents
/// were explicitly saved elsewhere. Unsaved drafts use the recoverable archive.
fn collect(session: &Path, now: u64) {
    let Ok(entries) = std::fs::read_dir(drafts_directory(session)) else {
        return;
    };
    for entry in entries.flatten().take(256) {
        let folder = entry.path();
        if !folder.is_dir() {
            continue;
        }
        // Held through classification and removal: no editor can take the
        // draft in between. Busy or unknown keeps the folder.
        let Some(file) = document(&folder) else {
            continue;
        };
        let Ok(Some(_claim)) =
            okilum_core::file_editor::FileEditor::claim_idle(&file, &recovery_directory(session))
        else {
            continue;
        };
        let age = |name: &str| {
            std::fs::symlink_metadata(folder.join(name))
                .and_then(|m| m.modified())
                .map(|t| now.saturating_sub(seconds(t)))
                .ok()
        };
        let expired =
            age(SAVED).is_some_and(|age| age > SAVED_LIFETIME) && retired(session, &folder);
        if expired {
            #[cfg(test)]
            BEFORE_REMOVAL.with(|hook| {
                if let Some(hook) = hook.borrow().as_ref() {
                    hook(&folder)
                }
            });
            let _ = std::fs::remove_dir_all(&folder);
        }
    }
}

/// A test hook given the draft folder about to be removed.
#[cfg(test)]
type RemovalHook = Option<Box<dyn Fn(&Path)>>;

#[cfg(test)]
thread_local! {
    /// Runs right before a draft folder is removed, with the claim still held.
    static BEFORE_REMOVAL: std::cell::RefCell<RemovalHook> =
        const { std::cell::RefCell::new(None) };
}

/// The draft folder `root` is, when it is one: a direct child of this
/// session's drafts directory. Both sides are compared canonically.
pub(super) fn draft_folder(session: &Path, root: &Path) -> Option<PathBuf> {
    let parent = drafts_directory(session).canonicalize().ok()?;
    let root = root.canonicalize().ok()?;
    (root.parent() == Some(parent.as_path())).then_some(root)
}

/// Where Save starts: the folder the draft came from, while it exists.
pub(super) fn origin(folder: &Path) -> Option<PathBuf> {
    read_meta(folder)?.origin.filter(|origin| origin.is_dir())
}

fn read_meta(folder: &Path) -> Option<Meta> {
    let path = folder.join(META);
    if !std::fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Stable name used before there is a first line. Older drafts keep their
/// identity without rewriting their metadata.
/// A draft of another type than Markdown shows its extension
/// (`Untitled 2.js`), so the window title and lists tell the types apart.
pub(super) fn default_label(folder: &Path) -> String {
    let label = fallback_label(folder, read_meta(folder).and_then(|meta| meta.number));
    match document_extension(folder).as_str() {
        "md" => label,
        extension => format!("{label}.{extension}"),
    }
}

/// `default_label` without the type's extension: the stem Save proposes.
fn default_stem(folder: &Path) -> String {
    fallback_label(folder, read_meta(folder).and_then(|meta| meta.number))
}

fn fallback_label(folder: &Path, number: Option<u64>) -> String {
    match number {
        Some(1) => "Untitled".into(),
        Some(number) => format!("Untitled {number}"),
        None => format!(
            "Untitled ({})",
            folder.file_name().unwrap_or_default().to_string_lossy()
        ),
    }
}

/// The first non-empty line of a draft, without heading marks.
pub(super) fn first_text_line(text: &str) -> Option<&str> {
    text.lines()
        .map(|line| line.trim_start_matches('#').trim())
        .find(|line| !line.is_empty())
}

pub(super) fn label(text: &str) -> Option<String> {
    text.lines().find_map(|line| label_from_line(line.chars()))
}

pub(super) fn label_from_line(line: impl Iterator<Item = char>) -> Option<String> {
    let mut characters = line
        .skip_while(|&c| c == '#')
        .skip_while(|c| c.is_whitespace());
    let mut label: String = characters.by_ref().take(60).collect();
    if label.is_empty() {
        return None;
    }
    if characters.any(|c| !c.is_whitespace()) {
        label.push('…');
    } else {
        label.truncate(label.trim_end().len());
    }
    Some(label)
}

/// A window can switch back to an empty draft as long as it still exists.
pub(super) fn switchable(session: &Path, folder: &Path, cx: &App) -> bool {
    document(folder).is_some_and(|file| !discard::pending(&file, cx) && !retired(session, folder))
}

/// A file name for Save: the label without characters no system accepts,
/// with the draft type's extension. Code and data drafts start with code, not
/// a title, so they propose the draft's own name.
fn suggested_name(text: &str, fallback: &str, extension: &str) -> String {
    let titled = matches!(extension, "md" | "txt");
    let stem: String = titled
        .then(|| label(text))
        .flatten()
        .unwrap_or_default()
        .trim_end_matches('…')
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
                '-'
            } else {
                c
            }
        })
        .collect();
    let stem = stem.trim().trim_matches('.').trim();
    format!(
        "{}.{extension}",
        if stem.is_empty() { fallback } else { stem }
    )
}

/// Openable drafts, newest first, bounded. Omit drafts explicitly saved elsewhere.
pub(super) fn list(session: &Path) -> Vec<Listed> {
    let Ok(entries) = std::fs::read_dir(drafts_directory(session)) else {
        return Vec::new();
    };
    let mut listed: Vec<Listed> = entries
        .flatten()
        .take(256)
        .filter_map(|entry| {
            let folder = entry.path();
            let name = authoritative_document_name(&folder)?;
            let file = folder.join(name);
            let metadata = std::fs::symlink_metadata(&file).ok()?;
            let modified = metadata.modified().map(seconds).unwrap_or_default();
            let restored = std::fs::symlink_metadata(folder.join(archive::RESTORED))
                .ok()
                .filter(|meta| meta.is_file())
                .and_then(|meta| meta.modified().ok())
                .map(seconds)
                .unwrap_or_default();
            let modified = modified.max(restored);
            if !metadata.is_file() || retired(session, &folder) {
                return None;
            }
            let text = match content(session, &folder) {
                Content::Text(text) => text,
                Content::Unknown => String::new(),
            };
            let default_label = default_label(&folder);
            Some(Listed {
                label: label(&text).unwrap_or_else(|| default_label.clone()),
                default_label,
                modified,
                file,
            })
        })
        .collect();
    listed.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.file.cmp(&b.file)));
    listed.truncate(LISTED);
    listed
}

/// Characters a wiki target cannot carry, and that the attachment folder's
/// own name therefore never gets.
const WIKI_UNSAFE: &[char] = &['|', '#', '^', '[', ']', '\\', '\n', '\r'];

/// Percent-encoded in a rewritten Markdown destination: whatever would end
/// the destination, start a fragment or query, or be decoded differently.
const DESTINATION: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'&')
    .add(b'#')
    .add(b'%')
    .add(b'(')
    .add(b')')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

/// What Save wrote for a draft: the note and its attachments folder.
#[derive(Debug)]
#[cfg_attr(not(test), allow(dead_code, reason = "read by tests"))]
pub(super) struct Written {
    /// The fresh attachments folder, if the draft had attachments.
    pub folder: Option<PathBuf>,
    /// The saved note's text, its links to attachments pointing into it.
    pub text: String,
}

/// Why Save refused; nothing it wrote is left behind and the draft is kept.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Refused(pub String);

/// The folder name for a note's attachments: `<stem> attachments`, without
/// characters a wiki link could not carry.
fn attachments_folder_name(stem: &str, n: usize) -> String {
    let stem: String = stem
        .chars()
        // `&` too: a folder name like `A&amp;B` would read as `A&B`.
        .map(|c| {
            if WIKI_UNSAFE.contains(&c) || c == '&' {
                '-'
            } else {
                c
            }
        })
        .collect();
    let stem = stem.trim();
    let stem = if stem.is_empty() { "Untitled" } else { stem };
    if n <= 1 {
        format!("{stem} attachments")
    } else {
        format!("{stem} attachments {n}")
    }
}

/// One link destination in the source: where it is, how it is written and
/// the path Okilum reads from it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Destination {
    range: std::ops::Range<usize>,
    wiki: bool,
    angled: bool,
    /// From the parser: why this destination cannot be rewritten in place
    /// (a reference-style usage, an escaped target).
    reason: Option<String>,
    /// The destination as the parser decoded it.
    url: String,
    /// What the renderer resolves: the parser's decoded URL (entities and
    /// escapes resolved), percent-decoded later by the resolver.
    decoded: String,
}

/// Every link, embed and reference Okilum reads in `text` written in `from`:
/// the parser's targets including Okilum's existing-file fallback for
/// destinations with spaces (`targets_in_vault`), plus reference definitions
/// outside code and front matter.
fn destinations(text: &str, vault: &okilum_core::Vault, from: &str) -> Vec<Destination> {
    let bytes = text.as_bytes();
    let angled = |range: &std::ops::Range<usize>| {
        range.start > 0 && bytes[range.start - 1] == b'<' && bytes.get(range.end) == Some(&b'>')
    };
    let mut found: Vec<Destination> =
        okilum_core::link_candidates::syntax::targets_in_vault(text, vault, from)
            .into_iter()
            .map(|target| Destination {
                angled: !target.wiki && target.reason.is_none() && angled(&target.range),
                range: target.range,
                wiki: target.wiki,
                reason: target.reason,
                url: target.text,
                decoded: target.decoded,
            })
            .collect();
    let body = okilum_core::render::without_frontmatter(text);
    let offset = text.len() - body.len();
    let definition =
        regex::Regex::new(r"^ {0,3}\[(?:[^\]\\\n]|\\.)+\]:[ \t]*(<[^<>\n]*>|[^ \t\n]+)")
            .expect("valid reference definition pattern");
    let fence = regex::Regex::new(r"^ {0,3}(`{3,}|~{3,})").expect("valid fence pattern");
    let mut open: Option<(char, usize)> = None;
    let mut at = offset;
    for line in body.split_inclusive('\n') {
        let start = at;
        at += line.len();
        if let Some(found_fence) = fence.captures(line).and_then(|c| c.get(1)) {
            let mark = found_fence.as_str();
            let (c, n) = (mark.chars().next().unwrap_or('`'), mark.len());
            match open {
                None => open = Some((c, n)),
                Some((open_c, open_n)) if open_c == c && n >= open_n => open = None,
                Some(_) => {}
            }
            continue;
        }
        if open.is_some() {
            continue;
        }
        if let Some(dest) = definition.captures(line).and_then(|c| c.get(1)) {
            let raw = dest.as_str();
            let (range, is_angled) = if raw.starts_with('<') {
                (start + dest.start() + 1..start + dest.end() - 1, true)
            } else {
                (start + dest.start()..start + dest.end(), false)
            };
            found.push(Destination {
                decoded: commonmark_unescape(&text[range.clone()]),
                url: text[range.clone()].to_owned(),
                range,
                wiki: false,
                angled: is_angled,
                reason: None,
            });
        }
    }
    found.sort_by_key(|d| d.range.start);
    found.dedup_by(|a, b| a.range == b.range);
    found
}

/// The path a destination names, as Okilum reads it, without its fragment.
fn destination_path(text: &str, destination: &Destination) -> String {
    let raw = &text[destination.range.clone()];
    let raw = raw.split('#').next().unwrap_or(raw);
    if destination.wiki {
        raw.trim().to_owned()
    } else {
        okilum_core::document_links::decode(raw)
    }
}

/// Where Okilum's resolver takes one destination as the viewer reads it.
/// Any local resolution counts (attachments and notes alike); external URLs
/// do not.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Lands {
    Nowhere,
    One(String),
    Several(Vec<String>),
}

fn lands(
    text: &str,
    destination: &Destination,
    resolver: &okilum_core::document_links::IndexedResolver<'_>,
    from: &str,
) -> Lands {
    // Exactly what the viewer resolves: the parser's decoded target, which
    // the resolver percent-decodes, never the raw source bytes.
    let _ = text;
    let resolved = resolver.resolve(&destination.decoded, destination.wiki, from);
    if resolved.status == "external" {
        return Lands::Nowhere;
    }
    match resolved.candidates.as_slice() {
        [] => Lands::Nowhere,
        [one] => Lands::One(one.clone()),
        many => Lands::Several(many.to_vec()),
    }
}

/// A destination as CommonMark reads it: backslash-escaped punctuation and
/// numeric or common named character references decoded.
fn commonmark_unescape(raw: &str) -> String {
    let entity = regex::Regex::new(
        r"&(?:#([0-9]{1,7})|#[xX]([0-9a-fA-F]{1,6})|(amp|lt|gt|quot|apos|nbsp));",
    )
    .expect("valid entity pattern");
    let escaped = regex::Regex::new(r"\\([!-/:-@\[-`{-~])").expect("valid escape pattern");
    let text = escaped.replace_all(raw, "$1");
    entity
        .replace_all(&text, |c: &regex::Captures| {
            let code = if let Some(n) = c.get(1) {
                n.as_str().parse::<u32>().ok()
            } else if let Some(h) = c.get(2) {
                u32::from_str_radix(h.as_str(), 16).ok()
            } else {
                Some(match &c[3] {
                    "amp" => '&' as u32,
                    "lt" => '<' as u32,
                    "gt" => '>' as u32,
                    "quot" => '"' as u32,
                    "apos" => '\'' as u32,
                    _ => 0xa0,
                })
            };
            code.and_then(char::from_u32)
                .map(String::from)
                .unwrap_or_else(|| c[0].to_owned())
        })
        .into_owned()
}

/// A carried attachment's path below the draft folder, as a vault path.
fn vault_path(relative: &Path) -> String {
    relative
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Before Save: every link, embed and reference of the draft that Okilum
/// resolves into the draft folder, with the copy it must reach afterwards
/// (`<prefix>/<path>`). A link into the draft that Save cannot carry (an
/// ambiguous one, a file not carried) refuses.
fn record_links(
    text: &str,
    draft: &Path,
    prefix: &str,
    note_name: &str,
    found: &[Attachment],
) -> Result<Vec<Option<String>>, Refused> {
    let vault = okilum_core::Vault::scan(draft)
        .map_err(|error| Refused(format!("The draft folder could not be read: {error:#}")))?;
    let resolver = okilum_core::document_links::IndexedResolver::new(&vault);
    let carried: Vec<String> = found.iter().map(|a| vault_path(&a.relative)).collect();
    let own = authoritative_document_name(draft)
        .ok_or_else(|| Refused("The draft document changed".into()))?;
    destinations(text, &vault, &own)
        .iter()
        .map(
            |destination| match lands(text, destination, &resolver, &own) {
                // A link to the draft itself must reach the saved note.
                Lands::One(path) if path == own => Ok(Some(note_name.to_owned())),
                Lands::One(path) if carried.contains(&path) => Ok(Some(format!("{prefix}/{path}"))),
                Lands::One(path) => Err(Refused(format!(
                    "The link «{}» points to «{path}» in the draft, which Save does not carry.",
                    &text[destination.range.clone()]
                ))),
                Lands::Several(_) => Err(Refused(format!(
                    "The link «{}» could mean several files of the draft.",
                    &text[destination.range.clone()]
                ))),
                Lands::Nowhere => Ok(None),
            },
        )
        .collect()
}

/// Rewrite the destinations recorded for a copy so they name it explicitly.
/// Wiki links stay wiki links (keeping fragment, alias and a missing `.md`);
/// Markdown destinations are percent-encoded or keep their angle brackets.
/// Reference usages and escaped targets are left for the post-check.
fn rewrite_links(text: &str, all: &[Destination], recorded: &[Option<String>]) -> String {
    let mut edits = Vec::new();
    for (destination, expected) in all.iter().zip(recorded) {
        let Some(path) = expected else { continue };
        if destination.reason.is_some() {
            continue;
        }
        let raw = &text[destination.range.clone()];
        let fragment = raw.find('#').map_or("", |at| &raw[at..]);
        let replacement = if destination.wiki {
            let written = destination_path(text, destination);
            let path = if !written.to_lowercase().ends_with(".md") {
                path.strip_suffix(".md").unwrap_or(path)
            } else {
                path.as_str()
            };
            if path.contains(WIKI_UNSAFE) {
                continue;
            }
            format!("{path}{fragment}")
        } else if destination.angled {
            // Inside angle brackets entities and escapes still decode: anything
            // that would is percent-encoded there too.
            if path.contains(['<', '>', '\n', '\r', '\\', '&']) {
                format!(
                    "{}{fragment}",
                    percent_encoding::utf8_percent_encode(path, DESTINATION)
                )
            } else {
                format!("{path}{fragment}")
            }
        } else {
            format!(
                "{}{fragment}",
                percent_encoding::utf8_percent_encode(path, DESTINATION)
            )
        };
        edits.push((destination.range.clone(), replacement));
    }
    let mut out = text.to_owned();
    for (range, replacement) in edits.into_iter().rev() {
        out.replace_range(range, &replacement);
    }
    out
}

/// After Save: resolve every link of the written note again from its new
/// place, with exactly what Save wrote (the note and the copies, hard-linked
/// into a scratch folder laid out like the destination). Each recorded link
/// must reach its copy and name it explicitly; a bare name that only a
/// lenient search finds does not count.
fn verify_links(
    note: &Path,
    folder: Option<&Path>,
    text: &str,
    recorded: &[Option<String>],
) -> Result<(), Refused> {
    let fail = |why: String| Refused(format!("The saved links did not check out: {why}"));
    if recorded.iter().all(Option::is_none) {
        return Ok(());
    }
    let name = note
        .file_name()
        .ok_or_else(|| fail("the saved file has no name".into()))?
        .to_string_lossy()
        .into_owned();
    let scratch = tempfile::tempdir().map_err(|error| fail(error.to_string()))?;
    let place = |from: &Path, to: &Path| -> std::io::Result<()> {
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::hard_link(from, to).or_else(|_| std::fs::copy(from, to).map(|_| ()))
    };
    place(note, &scratch.path().join(&name)).map_err(|error| fail(error.to_string()))?;
    if let Some(folder) = folder {
        let folder_name = folder
            .file_name()
            .ok_or_else(|| fail("the attachments folder has no name".into()))?;
        let mut pending = vec![PathBuf::new()];
        while let Some(relative) = pending.pop() {
            for entry in
                std::fs::read_dir(folder.join(&relative)).map_err(|e| fail(e.to_string()))?
            {
                let entry = entry.map_err(|e| fail(e.to_string()))?;
                let child = relative.join(entry.file_name());
                if entry.file_type().map_err(|e| fail(e.to_string()))?.is_dir() {
                    pending.push(child);
                } else {
                    place(
                        &folder.join(&child),
                        &scratch.path().join(folder_name).join(&child),
                    )
                    .map_err(|e| fail(e.to_string()))?;
                }
            }
        }
    }
    let written = std::fs::read_to_string(scratch.path().join(&name))
        .map_err(|error| fail(error.to_string()))?;
    if written != text {
        return Err(fail("the note on disk is not the text Save wrote".into()));
    }
    let vault = okilum_core::Vault::scan(scratch.path()).map_err(|e| fail(format!("{e:#}")))?;
    let resolver = okilum_core::document_links::IndexedResolver::new(&vault);
    let after = destinations(text, &vault, &name);
    if after.len() != recorded.len() {
        return Err(fail(format!(
            "{} links before Save, {} after",
            recorded.len(),
            after.len()
        )));
    }
    for (destination, expected) in after.iter().zip(recorded) {
        let Some(expected) = expected else { continue };
        let shown = &text[destination.range.clone()];
        if lands(text, destination, &resolver, &name) != Lands::One(expected.clone()) {
            return Err(fail(format!("«{shown}» no longer reaches «{expected}»")));
        }
        // What the viewer reads, not the source bytes.
        let target = destination.decoded.split('#').next().unwrap_or("");
        let named = if destination.wiki {
            target.trim().to_owned()
        } else {
            okilum_core::document_links::decode(target)
                .trim()
                .to_owned()
        };
        if named != *expected && format!("{named}.md") != *expected {
            return Err(fail(format!("«{shown}» does not name «{expected}»")));
        }
    }
    Ok(())
}

/// Save a draft as `note`: record where its links lead, copy its attachments
/// into a fresh `<stem> attachments` folder (numbered only at folder level
/// when taken) under their own names, write the note with those links
/// pointing into it, then resolve every link again from the note's new place.
/// Anything that does not check out removes what this call wrote (the note
/// and the fresh folder, nothing else) and refuses; the draft is untouched.
pub(super) fn save_draft(
    draft: &Path,
    note: &Path,
    found: &[Attachment],
    text: &str,
) -> Result<Written, Refused> {
    let destination = note
        .parent()
        .ok_or_else(|| Refused("The saved file has no folder.".into()))?;
    if note.exists() {
        return Err(Refused("A file with that name already exists.".into()));
    }
    let stem = note
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut chosen = None;
    if !found.is_empty() {
        for n in 1..1000 {
            let name = attachments_folder_name(&stem, n);
            let folder = destination.join(&name);
            match std::fs::create_dir(&folder) {
                Ok(()) => {
                    chosen = Some((name, folder));
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(Refused(format!("The attachments folder: {error}"))),
            }
        }
        if chosen.is_none() {
            return Err(Refused("No free name for the attachments folder.".into()));
        }
    }
    let folder = chosen.as_ref().map(|(_, folder)| folder.clone());
    let roll_back = |note_written: bool| {
        if note_written {
            let _ = std::fs::remove_file(note);
        }
        if let Some(folder) = &folder {
            // Only the fresh folder this call created.
            let _ = std::fs::remove_dir_all(folder);
        }
    };
    let prefix = chosen.as_ref().map_or("", |(name, _)| name.as_str());
    let result = (|| -> Result<Written, (bool, Refused)> {
        let note_name = note
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        // Only Markdown has links Okilum reads: other types are saved as typed.
        let markdown = document_extension(draft) == "md";
        let recorded = if markdown {
            record_links(text, draft, prefix, &note_name, found).map_err(|r| (false, r))?
        } else {
            Vec::new()
        };
        if let Some(folder) = &folder {
            for attachment in found {
                let copied = (|| -> anyhow::Result<()> {
                    anyhow::ensure!(
                        attachment
                            .relative
                            .components()
                            .all(|c| matches!(c, std::path::Component::Normal(_))),
                        "Unexpected attachment path"
                    );
                    let bytes = std::fs::read(draft.join(&attachment.relative))?;
                    anyhow::ensure!(
                        digest(&bytes) == attachment.sha256,
                        "An attachment changed while saving"
                    );
                    let target = folder.join(&attachment.relative);
                    std::fs::create_dir_all(
                        target
                            .parent()
                            .ok_or_else(|| anyhow::anyhow!("Attachment has no folder"))?,
                    )?;
                    write_new(&target, &bytes)?;
                    anyhow::ensure!(
                        std::fs::read(&target)? == bytes,
                        "An attachment copy could not be verified"
                    );
                    Ok(())
                })();
                copied.map_err(|error| (false, Refused(format!("{error:#}"))))?;
            }
        }
        let vault = okilum_core::Vault::scan(draft).map_err(|e| {
            (
                false,
                Refused(format!("The draft folder could not be read: {e:#}")),
            )
        })?;
        let rewritten = if markdown {
            let own = authoritative_document_name(draft)
                .ok_or_else(|| (false, Refused("The draft document changed".into())))?;
            let all = destinations(text, &vault, &own);
            rewrite_links(text, &all, &recorded)
        } else {
            text.to_owned()
        };
        reader_deleted_note::save_new_copy(note, &rewritten)
            .map_err(|error| (false, Refused(format!("{error:#}"))))?;
        verify_links(note, folder.as_deref(), &rewritten, &recorded).map_err(|r| (true, r))?;
        Ok(Written {
            folder: folder.clone(),
            text: rewritten,
        })
    })();
    result.map_err(|(note_written, refused)| {
        roll_back(note_written);
        refused
    })
}

/// Bring the draft file to the saved text, so retirement can prove nothing in
/// the draft is newer. Written only when the disk still holds `expected` (what
/// this window last knew): anything else is an edit made elsewhere while
/// saving, kept as it is. Rechecked right before the atomic replace.
pub(super) fn sync_draft_file(
    folder: &Path,
    saved: &str,
    expected: &str,
) -> anyhow::Result<DraftFile> {
    let name = authoritative_document_name(folder)
        .ok_or_else(|| anyhow::anyhow!("The draft document changed"))?;
    let file = folder.join(&name);
    let disk = std::fs::read_to_string(&file)?;
    if disk == saved {
        return Ok(DraftFile::Same);
    }
    if disk != expected {
        return Ok(DraftFile::ChangedElsewhere);
    }
    let temporary = folder.join(format!(".{name}.{}", uuid::Uuid::new_v4()));
    write_new(&temporary, saved.as_bytes())?;
    if std::fs::read_to_string(&file)? != expected {
        let _ = std::fs::remove_file(&temporary);
        return Ok(DraftFile::ChangedElsewhere);
    }
    if let Err(error) = std::fs::rename(&temporary, &file) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error.into());
    }
    Ok(DraftFile::Written)
}

/// What `sync_draft_file` did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DraftFile {
    Same,
    Written,
    /// The draft changed outside this window: both are kept, nothing retired.
    ChangedElsewhere,
}

/// Retire a saved draft: only when no editor holds it and its current text and
/// attachments are exactly what was saved. Otherwise it stays an unsaved draft
/// in Recent; nothing is removed here. Only a draft folder of this session.
pub(super) fn retire(
    session: &Path,
    folder: &Path,
    saved_text: &str,
    saved_attachments: &[Attachment],
) -> anyhow::Result<bool> {
    let folder = draft_folder(session, folder)
        .ok_or_else(|| anyhow::anyhow!("Not an untitled draft of this session"))?;
    if live(session, &folder)
        || content(session, &folder) != Content::Text(saved_text.to_owned())
        || attachments(&folder).as_deref() != Some(saved_attachments)
    {
        return Ok(false);
    }
    let manifest = Manifest {
        text_sha256: digest(saved_text.as_bytes()),
        attachments: saved_attachments.to_vec(),
    };
    std::fs::write(folder.join(SAVED), serde_json::to_vec(&manifest)?)?;
    Ok(true)
}

impl Reader {
    /// The draft folder of the document on screen, if it is an untitled draft.
    /// A code or data draft shows as a file preview, so this reads the
    /// selected file, not only the note on screen (#3474).
    pub(super) fn current_draft(&self) -> Option<PathBuf> {
        if !self.single_file || !is_document_name(self.selected_file()) {
            return None;
        }
        let folder = draft_folder(self.session_directory.as_deref()?, &self.vault_root)?;
        (authoritative_document_name(&folder).as_deref() == Some(self.selected_file()))
            .then_some(folder)
    }

    /// The folder a new draft remembers for Save: the open file's folder.
    fn draft_origin(&self) -> Option<PathBuf> {
        if let Some(folder) = self.current_draft() {
            return origin(&folder);
        }
        if self.vault_root.as_os_str().is_empty() {
            return None;
        }
        let document = self.vault_root.join(self.selected_file());
        let folder = if self.selected_file().is_empty() {
            self.vault_root.clone()
        } else {
            document.parent()?.to_path_buf()
        };
        folder.is_dir().then_some(folder)
    }

    /// «New untitled file»: a draft with no name, opened for typing. In a
    /// single-file window it replaces the file on screen (no tabs: Recent
    /// brings the file back); a vault window keeps its vault and the draft
    /// gets its own window.
    pub(super) fn new_untitled(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.new_untitled_typed(&types::MARKDOWN, window, cx);
    }

    /// `new_untitled` for a draft of `kind` (#3474).
    pub(super) fn new_untitled_typed(
        &mut self,
        kind: &'static types::DraftType,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session_directory.clone() else {
            reader_toast::error(
                "Draft storage is unavailable, so no untitled file was created.",
                window,
                cx,
            );
            return;
        };
        let origin = self.draft_origin();
        let in_place = self.single_file;
        let created = cx.background_executor().spawn(async move {
            create_typed(&session, origin.as_deref(), kind).map(|file| (file, session))
        });
        cx.spawn_in(window, async move |this, cx| {
            let created = created.await;
            let _ = this.update_in_own_window(cx, |this, window, cx| match created {
                Ok((file, session)) => {
                    this.load_open_drafts(cx);
                    let source = cx.entity_id();
                    cx.defer(move |cx| reader_open_drafts::refresh_scratch_windows(source, cx));
                    if in_place {
                        this.close_recent_gallery(window, cx);
                        this.start_loading(
                            Opts {
                                open_path: Some(file),
                                single_file: true,
                                created_note: true,
                                ..Default::default()
                            },
                            window,
                            cx,
                        );
                    } else {
                        // Opening a window reads the registered Readers, including this one.
                        cx.defer(move |cx| {
                            if let Err(error) = reader_open::open_window(
                                Opts {
                                    open_path: Some(file),
                                    single_file: true,
                                    created_note: true,
                                    session_directory: Some(session),
                                    ..Default::default()
                                },
                                cx,
                            ) {
                                reader_open::show_error(error, cx);
                            }
                        });
                    }
                }
                Err(error) => {
                    diagnostic_error!("Could not create an untitled draft: {error:#}");
                    reader_toast::error("The untitled file couldn’t be created.", window, cx);
                }
            });
        })
        .detach();
    }

    /// Open a file Recent lists outside this window's vault: a draft or a file
    /// opened on its own. A single-file window switches to it; a vault window
    /// opens it in its own window (or focuses the window that has it).
    pub(super) fn open_recent_file(
        &mut self,
        file: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if discard::pending(&file, cx) {
            return;
        }
        if self.single_file && self.vault_root.join(self.selected_file()) == file {
            return;
        }
        if self.single_file {
            self.start_loading(
                Opts {
                    open_path: Some(file),
                    single_file: true,
                    ..Default::default()
                },
                window,
                cx,
            );
        } else {
            let opts = Opts {
                open_path: Some(file),
                single_file: true,
                session_directory: self.session_directory.clone(),
                ..Default::default()
            };
            // Window reuse inspects all Readers, including this one once its
            // current update has ended.
            cx.defer(move |cx| {
                if let Err(error) = reader_open::open_window(opts, cx) {
                    reader_open::show_error(error, cx);
                }
            });
        }
    }

    /// Another window of this app shows the same draft.
    fn draft_open_elsewhere(&self, folder: &Path, cx: &Context<Self>) -> bool {
        reader_open::root_open_elsewhere(folder, cx.entity_id(), cx)
    }

    fn save_listed_scratch(
        &mut self,
        target: discard::Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session_directory.clone() else {
            return;
        };
        let folder = target.folder();
        if target.verify_unchanged().is_err() || !switchable(&session, folder, cx) {
            reader_toast::error("This draft is no longer available.", window, cx);
            return;
        }
        if self.current_draft().as_deref() == Some(folder) {
            self.save_open_draft_as(Some(target), window, cx);
            return;
        }
        let own = cx.entity_id();
        if let Some(owner) = reader_open::readers(cx)
            .into_iter()
            .find(|reader| reader.entity_id() != own && reader.read(cx).vault_root == folder)
        {
            let handle = owner.read(cx).reader_window;
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, cx| {
                    owner.update(cx, |reader, cx| {
                        if reader.current_draft().as_deref() == Some(target.folder())
                            && target.verify_unchanged().is_ok()
                            && !discard::pending(&target.file, cx)
                        {
                            window.activate_window();
                            reader.save_open_draft_as(Some(target), window, cx);
                        } else {
                            reader_toast::error("Open this draft before saving it.", window, cx);
                        }
                    });
                });
            });
            return;
        }

        let contents = match content(&session, folder) {
            Content::Text(text) => text,
            Content::Unknown => {
                reader_toast::error(
                    "The draft couldn’t be read completely. It is kept.",
                    window,
                    cx,
                );
                return;
            }
        };
        let picker = prompt_draft_destination(folder, &contents, cx);
        cx.spawn_in(window, async move |this, cx| {
            let Some(path) = picker.await else {
                return;
            };
            let path = typed_destination(path, target.folder());
            let allowed = this.update_in_own_window(cx, |this, window, cx| {
                if discard::pending(&target.file, cx)
                    || this.current_draft().as_deref() == Some(target.folder())
                    || this.draft_open_elsewhere(target.folder(), cx)
                {
                    reader_toast::error(
                        "The draft is busy. Open it to save its latest text.",
                        window,
                        cx,
                    );
                    return false;
                }
                true
            });
            if !matches!(allowed, Ok(true)) {
                return;
            }
            let result = cx
                .background_executor()
                .spawn(async move { save_closed_draft(&session, &target, &path) })
                .await;
            let _ = this.update_in_own_window(cx, |this, window, cx| match result {
                Ok((name, retired)) => {
                    report_draft_saved(&name, retired, window, cx);
                    this.load_open_drafts(cx);
                    let source = cx.entity_id();
                    cx.defer(move |cx| reader_open_drafts::refresh_scratch_windows(source, cx));
                }
                Err(error) => show_draft_save_error(error, window, cx),
            });
        })
        .detach();
    }

    /// Save on an untitled draft: choose its name and folder (proposed: the
    /// folder it was created from), write it and its attachments there
    /// without overwriting anything, show the saved file in this window and
    /// retire the draft once nothing in it is newer than what was saved.
    pub(super) fn save_draft_as(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_open_draft_as(None, window, cx);
    }

    fn save_open_draft_as(
        &mut self,
        target: Option<discard::Target>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(folder), Some(session)) = (self.current_draft(), self.session_directory.clone())
        else {
            return;
        };
        let file = folder.join(self.selected_file());
        if discard::pending(&file, cx) {
            return;
        }
        if self.draft_open_elsewhere(&folder, cx) {
            reader_toast::error(
                "This draft is also open in another window. Close it there, then Save here.",
                window,
                cx,
            );
            return;
        }
        // The newest text: this editor, else recovery ahead of the file.
        let contents = match self.source_text(cx) {
            Some(text) => text,
            None => match content(&session, &folder) {
                Content::Text(text) => text,
                Content::Unknown => {
                    reader_toast::error(
                        "This draft couldn’t be read completely, so it was not saved. It is kept.",
                        window,
                        cx,
                    );
                    return;
                }
            },
        };
        let root = self.vault_root.clone();
        // Without an editor, the disk as Save found it is what this window knows.
        let disk_before = std::fs::read_to_string(&file).unwrap_or_default();
        let picker = prompt_draft_destination(&folder, &contents, cx);
        cx.spawn_in(window, async move |this, cx| {
            let Some(path) = picker.await else {
                return;
            };
            let path = typed_destination(path, &folder);
            let _ = this.update_in_own_window(cx, |this, window, cx| {
                // The picker can outlive the draft on screen.
                if this.vault_root != root
                    || folder.join(this.selected_file()) != file
                    || this.current_draft().is_none()
                    || !switchable(&session, &folder, cx)
                    || target.as_ref().is_some_and(|target| target.verify_unchanged().is_err())
                {
                    return;
                }
                if this.draft_open_elsewhere(&folder, cx) {
                    reader_toast::error(
                        "This draft is also open in another window. Close it there, then Save here.",
                        window,
                        cx,
                    );
                    return;
                }
                // Text typed while the picker was open is saved too. The
                // draft keeps its own text; only the saved copy may get links
                // rewritten to renamed attachments.
                let draft_text = this.source_text(cx).unwrap_or(contents);
                // What this window last knew on disk, before Save changes it.
                let expected = this.source_disk_base().unwrap_or(disk_before);
                let Some(found) = attachments(&folder) else {
                    show_draft_save_error(anyhow::anyhow!("draft attachments unreadable"), window, cx);
                    return;
                };
                // Attachments go to a fresh folder beside the note under their
                // own names; links Okilum resolves to them are rewritten, and
                // every one is resolved again from the note's new place.
                // Anything that does not check out leaves nothing written.
                if let Err(Refused(reason)) = save_draft(&folder, &path, &found, &draft_text) {
                    diagnostic_error!("Save of the untitled draft refused: {reason}");
                    reader_toast::error(
                        format!("Nothing was saved and the draft is kept. {reason}"),
                        window,
                        cx,
                    );
                    return;
                }
                // Its text is saved: the draft's editor has nothing left to
                // protect. The draft file gets the same text only while the
                // disk is still what this window knew, so the manifest below
                // can prove nothing in the draft is newer.
                this.source_saved_elsewhere(cx);
                this.remember_source_mode();
                this.pane.editing = None;
                let retirable = match sync_draft_file(&folder, &draft_text, &expected) {
                    Ok(DraftFile::Same | DraftFile::Written) => true,
                    Ok(DraftFile::ChangedElsewhere) => {
                        reader_toast::error(
                            "The draft changed outside this window while saving. The saved file has this window’s text; the draft keeps the other changes and stays in Recent.",
                            window,
                            cx,
                        );
                        false
                    }
                    Err(error) => {
                        diagnostic_error!("Could not update the saved draft: {error:#}");
                        false
                    }
                };
                this.start_loading(
                    Opts {
                        open_path: Some(path.clone()),
                        single_file: true,
                        ..Default::default()
                    },
                    window,
                    cx,
                );
                let label = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                reader_toast::transient(format!("Saved as «{label}»"), window, cx);
                let history = this.session_directory.clone();
                if !retirable {
                    cx.notify();
                    return;
                }
                // The editor lock is released once its last journal write is
                // done; retire only then, and only if nothing changed.
                let source = cx.entity_id();
                cx.spawn(async move |this, cx| {
                    for _ in 0..50 {
                        let (at_session, at_folder, text, found) =
                            (session.clone(), folder.clone(), draft_text.clone(), found.clone());
                        let outcome = cx
                            .background_executor()
                            .spawn(async move { retire(&at_session, &at_folder, &text, &found) })
                            .await;
                        match outcome {
                            Ok(true) => {
                                if let Some(history) = &history {
                                    let _ = reader_history::ReadingHistory::forget_root(
                                        history, &folder,
                                    );
                                }
                                let _ = this.update(cx, |this, cx| this.load_open_drafts(cx));
                                cx.update(|cx| reader_open_drafts::refresh_scratch_windows(source, cx));
                                return;
                            }
                            Ok(false) => {
                                cx.background_executor()
                                    .timer(Duration::from_millis(100))
                                    .await
                            }
                            Err(error) => {
                                diagnostic_error!("Could not retire the saved draft: {error:#}");
                                return;
                            }
                        }
                    }
                    diagnostic_error!("The saved draft changed or stayed open; it is kept");
                })
                .detach();
                cx.notify();
            });
        })
        .detach();
    }
}

fn prompt_draft_destination(
    folder: &Path,
    contents: &str,
    cx: &mut App,
) -> impl std::future::Future<Output = Option<PathBuf>> {
    let directory = origin(folder)
        .or_else(|| {
            home().map(|home| {
                let documents = home.join("Documents");
                if documents.is_dir() {
                    documents
                } else {
                    home
                }
            })
        })
        .unwrap_or_else(std::env::temp_dir);
    let name = suggested_name(contents, &default_stem(folder), &document_extension(folder));
    let picker = cx.prompt_for_new_path(&directory, Some(&name));
    async move { picker.await.ok()?.ok()? }
}

/// A chosen path without an extension gets the draft type's own.
fn typed_destination(mut path: PathBuf, folder: &Path) -> PathBuf {
    if path.extension().is_none() {
        path.set_extension(document_extension(folder));
    }
    path
}

fn save_closed_draft(
    session: &Path,
    target: &discard::Target,
    destination: &Path,
) -> anyhow::Result<(String, bool)> {
    use okilum_core::file_editor::{FileEditor, Save};

    // Acquire the normal editor lock and adopt its latest recovery. The save
    // picker may have been open while another editor modified this draft.
    target.verify_unchanged()?;
    let folder = target.folder();
    let mut editor = FileEditor::open(&target.file, &recovery_directory(session))?;
    target.verify_unchanged()?;
    anyhow::ensure!(!retired(session, folder), "The draft was already saved");
    let text = editor.text().to_owned();
    let found =
        attachments(folder).ok_or_else(|| anyhow::anyhow!("Unreadable draft attachments"))?;
    save_draft(folder, destination, &found, &text)
        .map_err(|Refused(reason)| anyhow::anyhow!(reason))?;

    // A conflict may have another version on disk. Keep the scratch in that
    // case, even though the chosen destination now has the recovery text.
    let saved = matches!(editor.save(), Ok(Save::Saved));
    drop(editor);
    let retired = saved && retire(session, folder, &text, &found).unwrap_or(false);
    if retired {
        let _ = reader_history::ReadingHistory::forget_root(session, folder);
    }
    let name = destination
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    Ok((name.into_owned(), retired))
}

fn report_draft_saved(name: &str, retired: bool, window: &mut Window, cx: &mut App) {
    if retired {
        reader_toast::transient(format!("Saved as «{name}»"), window, cx);
    } else {
        reader_toast::error(
            format!("Saved as «{name}». The original draft is kept."),
            window,
            cx,
        );
    }
}

fn show_draft_save_error(error: anyhow::Error, window: &mut Window, cx: &mut App) {
    diagnostic_error!("Could not save the untitled draft: {error:#}");
    reader_toast::error(
        format!("Couldn’t save this file. The draft is kept. {error}"),
        window,
        cx,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use gpui::{size, TestAppContext, VisualTestContext};

    use okilum_core::file_editor::FileEditor;

    const LATER: u64 = 172_800;

    #[test]
    fn draft_is_durable_listed_and_keeps_its_origin() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        let origin_folder = temp.path().join("docs");
        std::fs::create_dir_all(&origin_folder).unwrap();
        let file = create(&session, Some(&origin_folder)).unwrap();
        assert_eq!(file.file_name().unwrap(), FILE);
        assert!(file.is_file());
        let folder = file.parent().unwrap();
        assert_eq!(
            origin(folder).unwrap().canonicalize().unwrap(),
            origin_folder.canonicalize().unwrap()
        );
        assert!(draft_folder(&session, folder).is_some());
        assert_eq!(list(&session)[0].label, "Untitled");
        let text = "# Shopping list\n\nmilk\n";
        std::fs::write(&file, text).unwrap();
        let listed = list(&session);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].label, "Shopping list");
        assert_eq!(listed[0].file, file);
        assert!(!retire(&session, folder, "other text", &[]).unwrap());
        assert_eq!(
            list(&session).len(),
            1,
            "a mismatching Save retires nothing"
        );
        assert!(retire(&session, folder, text, &[]).unwrap());
        assert!(list(&session).is_empty(), "a saved draft leaves Recent");
        collect(&session, reader_sidebar::now());
        assert!(folder.exists(), "the window may still show it for a while");
        collect(&session, reader_sidebar::now() + SAVED_LIFETIME + 60);
        assert!(!folder.exists(), "a retired draft folder is removed later");
    }

    #[test]
    fn sidebar_save_uses_closed_draft_recovery_and_respects_existing_destination() {
        let tmp = tempfile::tempdir().unwrap();
        let session = tmp.path().canonicalize().unwrap();
        let file = create(&session, None).unwrap();
        let folder = file.parent().unwrap();
        let target = discard::Target::verify(&session, &file).unwrap();
        let destination = session.join("Plan.md");
        std::fs::write(&destination, "Existing note").unwrap();
        {
            let mut editor = FileEditor::open(&file, &recovery_directory(&session)).unwrap();
            editor.set_text("Recovered text".into()).unwrap();
        }

        assert!(save_closed_draft(&session, &target, &destination).is_err());
        assert_eq!(
            std::fs::read_to_string(&destination).unwrap(),
            "Existing note"
        );
        assert_eq!(
            content(&session, folder),
            Content::Text("Recovered text".into())
        );
        assert!(!retired(&session, folder));

        let saved_copy = session.join("Recovered.md");
        assert_eq!(
            save_closed_draft(&session, &target, &saved_copy).unwrap(),
            ("Recovered.md".into(), true)
        );
        assert_eq!(
            std::fs::read_to_string(saved_copy).unwrap(),
            "Recovered text"
        );
        assert!(retired(&session, folder));
    }

    #[test]
    fn numbers_survive_removal_and_concurrent_creates() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path();
        let first = create(session, None).unwrap();
        let first_folder = first.parent().unwrap();
        assert_eq!(default_label(first_folder), "Untitled");
        std::fs::remove_dir_all(first_folder).unwrap();
        let (second, third) = std::thread::scope(|scope| {
            let pending = scope.spawn(|| create(session, None).unwrap());
            let other = create(session, None).unwrap();
            (pending.join().unwrap(), other)
        });
        let mut labels = [second, third].map(|file| default_label(file.parent().unwrap()));
        labels.sort();
        assert_eq!(labels, ["Untitled 2", "Untitled 3"]);
    }

    #[test]
    fn legacy_empty_draft_remains_openable_and_distinct() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path();
        let folder = drafts_directory(session).join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(META), r#"{"created": 1}"#).unwrap();
        std::fs::write(folder.join(FILE), "").unwrap();

        create(session, None).unwrap();
        let listed = list(session);
        assert_eq!(listed.len(), 2);
        let legacy = listed
            .iter()
            .find(|item| item.file.starts_with(&folder))
            .unwrap();
        assert_eq!(legacy.label, default_label(&folder));
        assert_ne!(legacy.label, "Untitled");
        assert_eq!(
            std::fs::read_to_string(folder.join(META)).unwrap(),
            r#"{"created": 1}"#
        );
    }

    #[test]
    fn only_this_sessions_drafts_count_or_can_be_removed() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        let other = temp.path().join("notes");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join(FILE), "keep").unwrap();
        create(&session, None).unwrap();
        assert!(draft_folder(&session, &other).is_none());
        assert!(draft_folder(&session, &session.join(DIRECTORY)).is_none());
        assert!(retire(&session, &other, "keep", &[]).is_err());
        assert!(!other.join(SAVED).exists());
        assert!(
            other.join(FILE).is_file(),
            "a non-draft folder is never removed"
        );
    }

    #[test]
    fn creating_a_draft_never_deletes_closed_unsaved_drafts() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        let empty = create(&session, None).unwrap();
        let typed = create(&session, None).unwrap();
        std::fs::write(&typed, "words").unwrap();
        collect(&session, reader_sidebar::now());
        assert!(empty.exists(), "a fresh empty draft may still be on screen");
        collect(&session, reader_sidebar::now() + LATER);
        assert!(
            empty.exists(),
            "the saved-copy collector leaves empty unsaved drafts alone"
        );
        assert!(typed.exists(), "a draft with text is never collected");
    }

    /// Review P1-1: a crash after the recovery journal was written but before
    /// the first autosave leaves `Untitled.md` empty. Recovery holds the text:
    /// Recent lists the draft under it, Save would use it, cleanup keeps it.
    #[test]
    fn crash_before_first_autosave_keeps_the_draft_from_recovery() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        let file = create(&session, None).unwrap();
        let folder = file.parent().unwrap().to_path_buf();
        {
            let mut editor = FileEditor::open(&file, &recovery_directory(&session)).unwrap();
            editor
                .queue_text("Before autosave\nmilk\n".into())
                .persist()
                .unwrap();
            // Crash: the editor goes away without saving the file.
        }
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "",
            "never autosaved"
        );
        assert_eq!(
            content(&session, &folder),
            Content::Text("Before autosave\nmilk\n".into())
        );
        let listed = list(&session);
        assert_eq!(listed.len(), 1, "Recent lists the recovered draft");
        assert_eq!(listed[0].label, "Before autosave");
        collect(&session, reader_sidebar::now() + LATER);
        assert!(file.exists(), "recovery data keeps the draft folder");
    }

    /// Review P1-2 / re-review 3: pasted images live below the draft folder.
    /// Save carries them into a fresh `<note> attachments` folder (numbered
    /// only at folder level when taken) under their own names, verified;
    /// attachments alone keep a draft listed and stop cleanup.
    #[test]
    fn attachments_keep_the_draft_and_travel_under_their_own_names() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        let file = create(&session, None).unwrap();
        let folder = file.parent().unwrap().to_path_buf();
        let image = Path::new("@Assets/Images/my pic (1).png");
        std::fs::create_dir_all(folder.join(image).parent().unwrap()).unwrap();
        std::fs::write(folder.join(image), b"draft image").unwrap();
        assert_eq!(
            list(&session).len(),
            1,
            "an attachment alone is unsaved work"
        );
        collect(&session, reader_sidebar::now() + LATER);
        assert!(folder.join(image).exists(), "cleanup keeps attachments");

        let text = "![[my pic (1).png]]\n";
        std::fs::write(&file, text).unwrap();
        let docs = temp.path().join("docs");
        std::fs::create_dir_all(docs.join("Note attachments")).unwrap();
        std::fs::write(docs.join("Note attachments/keep.txt"), b"theirs").unwrap();
        let found = attachments(&folder).unwrap();
        assert_eq!(found.len(), 1);
        let carried = save_draft(&folder, &docs.join("Note.md"), &found, text).unwrap();
        let fresh = docs.join("Note attachments 2");
        assert_eq!(carried.folder.as_deref(), Some(fresh.as_path()));
        assert_eq!(
            std::fs::read_to_string(docs.join("Note.md")).unwrap(),
            carried.text
        );
        assert_eq!(std::fs::read(fresh.join(image)).unwrap(), b"draft image");
        assert_eq!(
            carried.text,
            "![[Note attachments 2/@Assets/Images/my pic (1).png]]\n"
        );
        assert_eq!(
            std::fs::read(docs.join("Note attachments/keep.txt")).unwrap(),
            b"theirs",
            "a taken folder is never touched"
        );

        // An attachment added after Save was prepared keeps the draft.
        std::fs::write(folder.join("@Assets/Images/late.png"), b"late").unwrap();
        assert!(!retire(&session, &folder, text, &found).unwrap());
        assert_eq!(list(&session).len(), 1);
        std::fs::remove_file(folder.join("@Assets/Images/late.png")).unwrap();
        assert!(retire(&session, &folder, text, &found).unwrap());
        collect(&session, reader_sidebar::now() + SAVED_LIFETIME + 60);
        assert!(
            !folder.exists(),
            "removed only once everything was carried over"
        );
    }

    /// Review P1-3: Save in one window must not retire a draft another window
    /// still edits, and newer edits after Save revive it; cleanup keeps it.
    #[test]
    fn a_live_editor_or_newer_edits_keep_a_saved_draft() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        let file = create(&session, None).unwrap();
        let folder = file.parent().unwrap().to_path_buf();
        std::fs::write(&file, "v1").unwrap();
        let mut other = FileEditor::open(&file, &recovery_directory(&session)).unwrap();
        assert!(
            live(&session, &folder),
            "positive control: the lock is seen"
        );
        assert!(
            !retire(&session, &folder, "v1", &[]).unwrap(),
            "another window still edits it"
        );
        drop(other);
        assert!(!live(&session, &folder));
        assert!(retire(&session, &folder, "v1", &[]).unwrap());
        // The other window comes back and keeps typing after that Save.
        other = FileEditor::open(&file, &recovery_directory(&session)).unwrap();
        collect(&session, reader_sidebar::now() + SAVED_LIFETIME + 60);
        assert!(file.exists(), "a live editor keeps the folder");
        other.queue_text("v2".into()).persist().unwrap();
        drop(other);
        assert_eq!(list(&session).len(), 1, "newer edits revive the draft");
        collect(&session, reader_sidebar::now() + SAVED_LIFETIME + 60);
        assert!(file.exists(), "newer recovery text keeps the folder");
        std::fs::write(&file, "v3").unwrap();
        collect(&session, reader_sidebar::now() + LATER);
        assert!(file.exists(), "a newer file keeps the folder");
    }

    fn draft_with(files: &[&str]) -> (tempfile::TempDir, PathBuf, Vec<Attachment>, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("draft");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(FILE), "").unwrap();
        std::fs::write(folder.join(META), b"{}").unwrap();
        for file in files {
            let path = folder.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, file.as_bytes()).unwrap();
        }
        let found = attachments(&folder).unwrap();
        let docs = temp.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        (temp, folder, found, docs)
    }

    /// Nothing at all was written into `docs`.
    fn untouched_docs(docs: &Path) -> bool {
        std::fs::read_dir(docs).unwrap().next().is_none()
    }

    /// Re-review 3: only links Okilum's resolver resolves to a draft
    /// attachment change: inline images (percent-encoded or in angle
    /// brackets, names with spaces and parentheses), reference definitions,
    /// wiki embeds with alias, root and subfolder files of the same name.
    /// Prose, code, web URLs and the reference usage keep their bytes.
    #[test]
    fn draft_links_are_rewritten_where_they_resolve_to_attachments() {
        let (_temp, folder, found, docs) =
            draft_with(&["a.png", "sub/a.png", "my pic (1).png", "ref pic.png"]);
        let text = "\
I named it a.png yesterday, see `![[a.png]]`.\n\
![[a.png]] and ![[sub/a.png|small]]\n\
![x](my%20pic%20%281%29.png) and ![y](<my pic (1).png>)\n\
![z](sub/a.png \"title\")\n\
![r][pic]\n\
[web](https://example.com/a.png)\n\
\n\
[pic]: <ref pic.png> \"Ref\"\n";
        let saved = save_draft(&folder, &docs.join("Note.md"), &found, text).unwrap();
        assert_eq!(
            saved.text,
            "\
I named it a.png yesterday, see `![[a.png]]`.\n\
![[Note attachments/a.png]] and ![[Note attachments/sub/a.png|small]]\n\
![x](Note%20attachments/my%20pic%20%281%29.png) and ![y](<Note attachments/my pic (1).png>)\n\
![z](Note%20attachments/sub/a.png \"title\")\n\
![r][pic]\n\
[web](https://example.com/a.png)\n\
\n\
[pic]: <Note attachments/ref pic.png> \"Ref\"\n"
        );
        // A plain reference definition is percent-encoded like inline ones.
        let plain = "![r][pic]\n\n[pic]: my%20pic%20%281%29.png\n";
        assert_eq!(
            save_draft(&folder, &docs.join("Plain.md"), &found, plain)
                .unwrap()
                .text,
            "![r][pic]\n\n[pic]: Plain%20attachments/my%20pic%20%281%29.png\n"
        );
    }

    /// Re-review 4 (1): a reference definition the rewrite does not reach
    /// (here inside a list item) while another definition of the same file
    /// is rewritten. The post-check sees its usage no longer reaching the
    /// copy, rolls back and refuses.
    #[test]
    fn an_unrewritten_reference_definition_refuses_and_rolls_back() {
        let (_temp, folder, found, docs) = draft_with(&["a.png"]);
        let text = "![p][p] ![q][q]\n\n[p]: a.png\n\n- [q]: a.png\n";
        let refused = save_draft(&folder, &docs.join("Note.md"), &found, text);
        assert!(refused.is_err(), "must refuse: {refused:?}");
        assert!(untouched_docs(&docs), "the note and copies are rolled back");
    }

    /// Re-review 4 (2): Okilum's existing-file fallback reads a destination
    /// with a space; the link is rewritten (now valid CommonMark) and checked.
    #[test]
    fn a_destination_with_spaces_is_carried() {
        let (_temp, folder, found, docs) = draft_with(&["my pic.png"]);
        let saved = save_draft(
            &folder,
            &docs.join("Note.md"),
            &found,
            "[file](my pic.png)\n",
        )
        .unwrap();
        assert_eq!(saved.text, "[file](Note%20attachments/my%20pic.png)\n");
    }

    /// Re-review 4 (3): a pasted Markdown file is a resolved note link, not an
    /// attachment link; it is carried and its wiki and Markdown links follow.
    #[test]
    fn a_pasted_markdown_file_is_carried_and_its_links_follow() {
        let (_temp, folder, found, docs) = draft_with(&["notes.md"]);
        let text = "[[notes]] and [n](notes.md)\n";
        let saved = save_draft(&folder, &docs.join("Note.md"), &found, text).unwrap();
        assert_eq!(
            saved.text,
            "[[Note attachments/notes]] and [n](Note%20attachments/notes.md)\n"
        );
        assert!(docs.join("Note attachments/notes.md").is_file());
    }

    /// Re-review 5 (1): the viewer reads a destination after CommonMark
    /// decoding. A note saved as `A&amp;B.md` gets an attachments folder
    /// whose name cannot decode differently, and rewritten destinations
    /// encode `&`, so each link decodes to its copy; an attachment whose own
    /// name looks like an entity is percent-encoded rather than left to decode.
    #[test]
    fn destinations_decode_to_their_copies_like_the_viewer_reads_them() {
        let (_temp, folder, found, docs) = draft_with(&["a.png", "x&amp;y.png"]);
        let text = "![a](a.png) ![[a.png]] ![b](<a.png>) ![x](x%26amp;y.png)\n";
        let saved = save_draft(&folder, &docs.join("A&amp;B.md"), &found, text).unwrap();
        assert_eq!(
            saved.folder.as_deref(),
            Some(docs.join("A-amp;B attachments").as_path())
        );
        assert_eq!(
            saved.text,
            "![a](A-amp;B%20attachments/a.png) ![[A-amp;B attachments/a.png]] \
             ![b](<A-amp;B attachments/a.png>) ![x](A-amp;B%20attachments/x%26amp;y.png)\n"
        );
        assert!(docs.join("A-amp;B attachments/x&amp;y.png").is_file());
        // What the viewer resolves for every link of the saved note.
        for target in okilum_core::link_candidates::syntax::targets(&saved.text) {
            assert!(
                okilum_core::document_links::decode(&target.decoded)
                    .starts_with("A-amp;B attachments/"),
                "{target:?}"
            );
        }
    }

    /// Re-review 5 (2): a link to the draft itself follows it to the saved
    /// note's name, in Markdown and wiki form, keeping the fragment.
    #[test]
    fn self_links_follow_the_draft_to_its_saved_name() {
        let (_temp, folder, found, docs) = draft_with(&[]);
        let text = "[self](Untitled.md) and [[Untitled#Top]]\n";
        let saved = save_draft(&folder, &docs.join("New note.md"), &found, text).unwrap();
        assert_eq!(saved.text, "[self](New%20note.md) and [[New note#Top]]\n");
        assert_eq!(saved.folder, None, "no attachments, no folder");
        assert_eq!(
            std::fs::read_to_string(docs.join("New note.md")).unwrap(),
            saved.text
        );
    }

    /// Re-review 3: a link to an attachment that cannot be rewritten safely
    /// refuses the Save; whatever was written is rolled back.
    #[test]
    fn unsafe_attachment_links_refuse_before_writing() {
        let (_temp, folder, found, docs) = draft_with(&["a.png"]);
        for text in [
            // The definition sits in a quote the scan does not rewrite.
            "![q][qq]\n\n> [qq]: a.png\n",
            // An entity-encoded destination the parser cannot round-trip.
            "![e](a&#46;png)\n",
        ] {
            let refused = save_draft(&folder, &docs.join("Note.md"), &found, text);
            assert!(refused.is_err(), "{text:?} must refuse: {refused:?}");
            assert!(untouched_docs(&docs), "nothing is left for {text:?}");
        }
        // Positive control: the same attachment linked plainly is carried.
        let carried = save_draft(&folder, &docs.join("Note.md"), &found, "![[a.png]]\n").unwrap();
        assert_eq!(carried.text, "![[Note attachments/a.png]]\n");
    }

    /// Retirement holds the editor lock from classification through removal
    /// of an explicitly saved copy.
    #[test]
    fn saved_copy_cleanup_holds_ownership_until_the_folder_is_gone() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        let file = create(&session, None).unwrap();
        let folder = file.parent().unwrap().to_path_buf();
        assert!(retire(&session, &folder, "", &[]).unwrap());
        let recovery = recovery_directory(&session);
        let attempts = Rc::new(std::cell::RefCell::new(Vec::new()));
        BEFORE_REMOVAL.with(|hook| {
            let (attempts, recovery) = (attempts.clone(), recovery.clone());
            *hook.borrow_mut() = Some(Box::new(move |folder: &Path| {
                // Another window tries to open the draft for editing now.
                let refused = FileEditor::open(&folder.join(FILE), &recovery)
                    .err()
                    .map(|error| format!("{error:#}"));
                attempts.borrow_mut().push(refused);
            }));
        });
        collect(&session, reader_sidebar::now() + LATER);
        BEFORE_REMOVAL.with(|hook| *hook.borrow_mut() = None);
        let attempts = attempts.borrow();
        assert_eq!(attempts.len(), 1, "positive control: removal was reached");
        assert!(
            attempts[0]
                .as_deref()
                .is_some_and(|error| error.contains(okilum_core::file_editor::BEING_EDITED)),
            "no editor got in while cleanup decided: {attempts:?}"
        );
        assert!(!folder.exists());
    }

    /// Real time for the watcher and writers, test time for the Reader's
    /// timers, until `done` holds or ~15 s are up.
    fn settle(
        visual: &mut VisualTestContext,
        reader: &Entity<Reader>,
        what: &str,
        done: impl Fn(&Reader, &App) -> bool,
    ) {
        for _ in 0..150 {
            std::thread::sleep(Duration::from_millis(100));
            visual.executor().advance_clock(Duration::from_millis(300));
            visual.run_until_parked();
            if reader.read_with(visual, |reader, cx| done(reader, cx)) {
                return;
            }
        }
        let state = reader.read_with(visual, |r, _| {
            format!(
                "root={:?} rel={:?} single={} editing={} loading={:?} notice={:?}",
                r.vault_root,
                r.pane.current_rel,
                r.single_file,
                r.pane.editing.is_some(),
                r.loading.as_ref().map(|l| l.active),
                r.link_notice
            )
        });
        panic!("not reached after 15 s: {what}; {state}");
    }

    fn open_single<'a>(
        cx: &'a mut TestAppContext,
        file: &Path,
        session: &Path,
    ) -> (Entity<Reader>, &'a mut VisualTestContext) {
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        open_path: Some(file.to_path_buf()),
                        session_directory: Some(session.to_path_buf()),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        visual.simulate_resize(size(px(1400.), px(900.)));
        visual.run_until_parked();
        (entity.unwrap(), visual)
    }

    /// #3182 review: an untitled draft's folder is app state, not a vault.
    /// Today's note there is refused: nothing is published into the draft
    /// folder and the draft keeps its text and its Save As.
    #[gpui::test]
    fn todays_note_is_refused_in_an_untitled_draft(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let docs = temp.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        let docs = docs.canonicalize().unwrap();
        std::fs::write(docs.join("Start.md"), "# Start\n").unwrap();
        let session = temp.path().join("state");
        let (reader, visual) = open_single(cx, &docs.join("Start.md"), &session);
        reader.update_in(visual, |r, window, cx| r.new_untitled(window, cx));
        settle(visual, &reader, "the draft is open for typing", |r, _| {
            r.current_draft().is_some() && r.pane.editing.is_some()
        });
        visual.simulate_input("Keep me");
        visual.run_until_parked();
        let folder = reader.read_with(visual, |r, cx| {
            assert_eq!(r.source_text(cx).as_deref(), Some("Keep me"));
            r.current_draft().unwrap()
        });
        let today = okilum_core::daily_notes::Settings::default()
            .relative_path(crate::reader_daily_notes::now())
            .unwrap();
        reader.update_in(visual, |r, window, cx| r.open_daily_note(window, cx));
        visual.run_until_parked();
        assert!(!folder.join(&today).exists(), "no daily note in app state");
        assert!(!docs.join(&today).exists());
        let notes: Vec<_> = std::fs::read_dir(&folder)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.to_lowercase().ends_with(".md"))
            .collect();
        assert_eq!(notes, [FILE], "only the draft itself");
        reader.read_with(visual, |r, cx| {
            assert_eq!(r.current_draft().as_deref(), Some(folder.as_path()));
            assert_eq!(r.pane.current_rel, FILE);
            assert_eq!(r.source_text(cx).as_deref(), Some("Keep me"));
            assert!(
                r.link_notice
                    .as_ref()
                    .is_some_and(|notice| notice.contains("needs a vault")),
                "the refusal says why: {:?}",
                r.link_notice.as_deref()
            );
        });
    }

    /// #1528 end to end: New untitled file needs no name; its text reaches
    /// Okilum's own storage while typing, so a kill loses nothing; after a
    /// restart Recent lists it with an «Unsaved» badge; Save proposes the
    /// folder it came from and the saved file replaces the draft.
    #[gpui::test]
    fn untitled_draft_survives_a_kill_and_saves_beside_its_source(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let docs = temp.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        let docs = docs.canonicalize().unwrap();
        std::fs::write(docs.join("Start.md"), "# Start\n").unwrap();
        let session = temp.path().join("state");

        let (reader, visual) = open_single(cx, &docs.join("Start.md"), &session);
        reader.update_in(visual, |r, window, cx| {
            assert!(r.single_file, "positive control: a file opened on its own");
            assert_eq!(r.pane.current_rel, "Start.md");
            assert!(r.current_draft().is_none());
            r.new_untitled(window, cx);
        });
        settle(visual, &reader, "the draft is open for typing", |r, _| {
            r.current_draft().is_some() && r.pane.editing.is_some()
        });
        let draft = reader.read_with(visual, |r, _| r.vault_root.join(FILE));
        assert!(draft.starts_with(session.canonicalize().unwrap()));
        assert_eq!(std::fs::read_to_string(&draft).unwrap(), "");
        visual.simulate_input("Shopping list\nmilk");
        visual.run_until_parked();
        reader.read_with(visual, |r, cx| {
            // Positive control: the keystrokes reached the draft's editor.
            assert_eq!(r.source_text(cx).as_deref(), Some("Shopping list\nmilk"));
        });
        // Nothing explicit: autosave alone must put the text on disk.
        for _ in 0..150 {
            if std::fs::read_to_string(&draft).unwrap_or_default() == "Shopping list\nmilk" {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
            visual.executor().advance_clock(Duration::from_millis(300));
            visual.run_until_parked();
        }
        assert_eq!(
            std::fs::read_to_string(&draft).unwrap(),
            "Shopping list\nmilk",
            "the text is durable before any close: a kill now loses nothing"
        );
        // Kill: the window goes away without Save or any question.
        reader.update_in(visual, |_, window, _| window.remove_window());
        visual.run_until_parked();
        // A killed process holds no editor lock: release this one's too.
        drop(reader);
        visual.run_until_parked();
        // The draft had a pasted image, which lives below the draft folder
        // until Save, and an embed of it.
        let folder = draft.parent().unwrap().to_path_buf();
        let image = Path::new("@Assets/Images/Pasted image 1.png");
        std::fs::create_dir_all(folder.join(image).parent().unwrap()).unwrap();
        std::fs::write(folder.join(image), b"pasted").unwrap();
        std::fs::write(&draft, "Shopping list\nmilk\n![[Pasted image 1.png]]\n").unwrap();

        // Restart on the original file.
        let (reader, visual) = open_single(cx, &docs.join("Start.md"), &session);
        reader.update_in(visual, |r, window, cx| r.toggle_recent_gallery(window, cx));
        let draft_path = draft.to_string_lossy().into_owned();
        settle(visual, &reader, "Recent lists the draft", |r, _| {
            r.recent_gallery_entries()
                .iter()
                .any(|entry| entry.path == draft_path && entry.unsaved)
        });
        reader.read_with(visual, |r, _| {
            let entries = r.recent_gallery_entries();
            assert_eq!(entries[0].path, draft_path, "unsaved drafts lead");
            assert_eq!(entries[0].label, "Shopping list");
            let start = docs.join("Start.md").to_string_lossy().into_owned();
            assert!(
                entries
                    .iter()
                    .any(|entry| entry.path == start && !entry.unsaved),
                "the file on screen is listed too: {entries:?}"
            );
        });
        visual.update(|window, _| window.refresh());
        visual.run_until_parked();
        assert!(visual.debug_bounds("recent-gallery-overlay").is_some());
        assert!(
            visual.debug_bounds("recent-gallery-unsaved-0").is_some(),
            "the draft's card carries the Unsaved badge"
        );
        // The gallery opened on the file on screen; the draft card arrived
        // from the background read before it, and selection stayed put.
        reader.read_with(visual, |r, cx| {
            let start = docs.join("Start.md").to_string_lossy().into_owned();
            assert_eq!(r.recent_switcher.gallery_selection(cx), Some(start));
        });
        visual.simulate_keystrokes("left");
        visual.run_until_parked();
        reader.read_with(visual, |r, cx| {
            assert_eq!(
                r.recent_switcher.gallery_selection(cx).as_deref(),
                Some(draft_path.as_str())
            );
        });
        visual.simulate_keystrokes("enter");
        settle(visual, &reader, "the draft is back on screen", |r, _| {
            r.current_draft().is_some() && r.pane.note_source.contains("milk")
        });

        // Save: the dialog starts in the folder the draft came from.
        reader.update_in(visual, |r, window, cx| {
            r.focus_handle.focus(window, cx);
        });
        visual.simulate_keystrokes("secondary-s");
        visual.run_until_parked();
        assert!(visual.did_prompt_for_new_path(), "Save asks where");
        let proposed = Rc::new(std::cell::RefCell::new(None));
        let saved = docs.join("Shopping list.md");
        visual.simulate_new_path_selection({
            let (proposed, saved) = (proposed.clone(), saved.clone());
            move |directory| {
                *proposed.borrow_mut() = Some(directory.to_path_buf());
                Some(saved)
            }
        });
        settle(
            visual,
            &reader,
            "the saved file replaces the draft",
            |r, _| r.pane.current_rel == "Shopping list.md" && r.current_draft().is_none(),
        );
        assert_eq!(proposed.borrow().as_deref(), Some(docs.as_path()));
        assert_eq!(
            std::fs::read_to_string(&saved).unwrap(),
            "Shopping list\nmilk\n![[Shopping list attachments/@Assets/Images/Pasted image 1.png]]\n",
            "the embed points into the attachments folder"
        );
        assert_eq!(
            std::fs::read(docs.join("Shopping list attachments").join(image)).unwrap(),
            b"pasted",
            "the attachment travels with the saved file under its own name"
        );
        settle(visual, &reader, "the saved draft leaves Recent", |_, _| {
            list(&session).is_empty()
        });
        collect(&session, reader_sidebar::now());
        assert!(folder.join(image).exists(), "kept for a while after Save");
        collect(&session, reader_sidebar::now() + SAVED_LIFETIME + 60);
        assert!(!folder.exists(), "removed once retired and expired");
        reader.read_with(visual, |r, _| assert!(r.single_file));
    }

    /// #3474 end to end in a window: typed text survives Change type, the
    /// window shows the draft under its new name without asking to save a
    /// «deleted» note, and Save proposes and keeps the new extension.
    #[gpui::test]
    fn change_type_reopens_the_draft_and_saves_with_its_extension(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let docs = temp.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        let docs = docs.canonicalize().unwrap();
        std::fs::write(docs.join("Start.md"), "# Start\n").unwrap();
        let session = temp.path().join("state");
        let (reader, visual) = open_single(cx, &docs.join("Start.md"), &session);
        reader.update_in(visual, |r, window, cx| r.new_untitled(window, cx));
        settle(visual, &reader, "the draft is open for typing", |r, _| {
            r.current_draft().is_some() && r.pane.editing.is_some()
        });
        visual.simulate_input("const lantern = 42;");
        visual.run_until_parked();
        let folder = reader.read_with(visual, |r, cx| {
            // Positive control: the keystrokes reached the Markdown draft.
            assert_eq!(r.pane.current_rel, FILE);
            assert_eq!(r.source_text(cx).as_deref(), Some("const lantern = 42;"));
            r.current_draft().unwrap()
        });
        let js = types::by_extension("js").unwrap();
        reader.update_in(visual, |r, window, cx| r.change_draft_type(js, window, cx));
        settle(
            visual,
            &reader,
            "the draft shows under its new name",
            // A code draft shows as a file preview with its own editor.
            |r, cx| {
                r.selected_file() == "Untitled.js"
                    && r.source_text(cx)
                        .is_some_and(|text| text.contains("lantern"))
            },
        );
        assert!(
            !visual.update(gpui_component::WindowExt::has_active_dialog),
            "no «Save this note’s contents?» for the renamed draft"
        );
        reader.read_with(visual, |r, _| {
            assert!(r.pane.deleted_note.is_none());
            assert_eq!(r.current_draft().as_deref(), Some(folder.as_path()));
        });
        assert!(!folder.join(FILE).exists());
        assert_eq!(
            std::fs::read_to_string(folder.join("Untitled.js")).unwrap(),
            "const lantern = 42;"
        );

        reader.update_in(visual, |r, window, cx| r.save_draft_as(window, cx));
        visual.run_until_parked();
        assert!(visual.did_prompt_for_new_path(), "Save asks where");
        // A name typed without an extension keeps the draft's type.
        visual.simulate_new_path_selection(|_| Some(docs.join("lantern")));
        settle(
            visual,
            &reader,
            "the saved file replaces the draft",
            |r, _| r.selected_file() == "lantern.js" && r.current_draft().is_none(),
        );
        assert_eq!(
            std::fs::read_to_string(docs.join("lantern.js")).unwrap(),
            "const lantern = 42;",
            "saved as typed, no link rewriting for code"
        );
    }

    #[gpui::test]
    fn only_one_change_type_request_starts_per_draft(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        let file = create(&session, None).unwrap();
        std::fs::write(&file, "const lantern = 42;").unwrap();
        let (reader, visual) = open_single(cx, &file, &session);
        settle(visual, &reader, "the draft is open", |r, _| {
            r.current_draft().is_some()
        });
        reader.update_in(visual, |r, window, cx| {
            let before = r.watcher_generation;
            r.change_draft_type(types::by_extension("js").unwrap(), window, cx);
            let first = r.watcher_generation;
            assert_ne!(before, first, "the first request started");
            r.change_draft_type(types::by_extension("json").unwrap(), window, cx);
            assert_eq!(
                r.watcher_generation, first,
                "the second request did not start"
            );
        });
        settle(visual, &reader, "the first request wins", |r, _| {
            r.selected_file() == "Untitled.js"
        });
        assert!(!file.exists());
        assert!(!file.with_extension("json").exists());
        assert_eq!(
            std::fs::read_to_string(file.with_extension("js")).unwrap(),
            "const lantern = 42;"
        );
    }

    #[gpui::test]
    fn failed_change_type_does_not_recreate_a_missing_markdown_draft(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        let file = create(&session, None).unwrap();
        let (reader, visual) = open_single(cx, &file, &session);
        settle(visual, &reader, "the draft is open", |r, _| {
            r.current_draft().is_some()
        });

        let mut generation = 0;
        reader.update_in(visual, |r, window, cx| {
            generation = r.pane.navigation.preparation_generation;
            r.change_draft_type(types::by_extension("js").unwrap(), window, cx);
            std::fs::remove_file(&file).unwrap();
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert_eq!(r.pane.navigation.preparation_generation, generation);
        });
        assert!(!file.exists());
        assert!(!file.with_extension("js").exists());
    }

    #[gpui::test]
    fn change_draft_type_completion_after_navigation_preserves_deleted_note_guard(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let docs = temp.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        let docs = docs.canonicalize().unwrap();
        let keep = docs.join("Keep.md");
        std::fs::write(&keep, "# Keep me\n\nOnly copy in Read view.\n").unwrap();
        let session = temp.path().join("state");
        let (reader, visual) = open_single(cx, &keep, &session);

        reader.update_in(visual, |r, window, cx| r.new_untitled(window, cx));
        settle(visual, &reader, "the draft is open for typing", |r, _| {
            r.current_draft().is_some() && r.pane.editing.is_some()
        });
        let folder = reader.read_with(visual, |r, _| r.current_draft().unwrap());
        let draft_file = document(&folder).unwrap();
        reader.update(visual, |r, cx| {
            assert!(r.release_draft_editor(&draft_file, cx));
        });
        let recovery = recovery_directory(&session);
        let lock = okilum_core::file_editor::FileEditor::open(&draft_file, &recovery).unwrap();

        let js = types::by_extension("js").unwrap();
        reader.update_in(visual, |r, window, cx| r.change_draft_type(js, window, cx));

        // Navigate away while the background retype retry loop is still waiting.
        reader.update_in(visual, |r, window, cx| {
            r.start_loading(
                Opts {
                    open_path: Some(keep.clone()),
                    single_file: true,
                    ..Default::default()
                },
                window,
                cx,
            );
        });
        settle(visual, &reader, "Keep.md is open", |r, _| {
            r.selected_file() == "Keep.md" && r.pane.note_source.contains("Only copy")
        });
        std::fs::remove_file(&keep).unwrap();
        reader.update(visual, |r, cx| {
            assert!(r.track_deleted_note(&Default::default(), cx));
            assert!(r.pane.deleted_note.is_some());
        });

        drop(lock);
        settle(visual, &reader, "draft renamed on disk", |_, _| {
            folder.join("Untitled.js").is_file()
        });
        visual.run_until_parked();

        reader.read_with(visual, |r, _| {
            assert_eq!(r.selected_file(), "Keep.md");
            assert!(
                r.pane.deleted_note.is_some(),
                "late retype completion must not clear another note's deleted-note guard"
            );
            assert!(
                !r.left_deleted_note(),
                "late retype completion must not authorize leaving another deleted note"
            );
        });
    }

    #[gpui::test]
    fn type_picker_acceptance_after_navigation_does_not_retype_other_draft(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        std::fs::create_dir_all(&session).unwrap();
        let draft_a = create(&session, None).unwrap();
        let draft_b = create(&session, None).unwrap();
        std::fs::write(&draft_a, "Draft A\n").unwrap();
        std::fs::write(&draft_b, "Draft B\n").unwrap();

        let (reader, visual) = open_single(cx, &draft_a, &session);
        settle(visual, &reader, "draft A open", |r, _| {
            r.current_draft().as_deref() == draft_a.parent()
        });

        reader.update_in(visual, |r, window, cx| r.choose_draft_type(window, cx));
        let picker = reader.read_with(visual, |r, _| {
            r.open_drafts.type_picker.clone().expect("picker open")
        });

        // Navigate to draft B while the picker captured draft A.
        reader.update_in(visual, |r, window, cx| {
            r.start_loading(
                Opts {
                    open_path: Some(draft_b.clone()),
                    single_file: true,
                    ..Default::default()
                },
                window,
                cx,
            );
        });
        settle(visual, &reader, "draft B open", |r, _| {
            r.current_draft().as_deref() == draft_b.parent()
        });

        // Pick a non-Markdown type in the stale picker and accept it.
        picker.update_in(visual, |picker, window, cx| {
            picker.step(1, cx);
            picker.accept(window, cx);
        });
        visual.run_until_parked();

        assert!(
            draft_b.is_file(),
            "stale picker acceptance must not retype draft B"
        );
        assert!(
            draft_a.is_file(),
            "stale picker acceptance must not retype draft A either"
        );
    }

    #[gpui::test]
    fn non_authoritative_recognized_sibling_is_not_current_draft(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path().join("state");
        std::fs::create_dir_all(&session).unwrap();
        let md = create(&session, None).unwrap();
        std::fs::write(&md, "# Authoritative draft\n").unwrap();
        let attachment = md.parent().unwrap().join("Untitled.txt");
        std::fs::write(&attachment, "attachment text\n").unwrap();

        let (reader, visual) = open_single(cx, &attachment, &session);
        settle(visual, &reader, "attachment opened", |r, _| {
            r.selected_file() == "Untitled.txt"
        });
        reader.read_with(visual, |r, _| {
            assert!(
                r.current_draft().is_none(),
                "Untitled.txt attachment must not be treated as the draft document when Untitled.md is authoritative"
            );
        });
    }

    /// Re-review P1-2: an edit to the draft made outside this window while
    /// the Save dialog is open is never overwritten. Both are kept: the saved
    /// file has this window's text, the draft keeps the other edit and stays
    /// an unsaved draft in Recent.
    #[gpui::test]
    fn an_edit_elsewhere_during_save_keeps_both(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let docs = temp.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        let docs = docs.canonicalize().unwrap();
        let session = temp.path().join("state");
        let draft = create(&session, Some(&docs)).unwrap();
        std::fs::write(&draft, "Mine\n").unwrap();
        let (reader, visual) = open_single(cx, &draft, &session);
        settle(visual, &reader, "the draft is on screen", |r, _| {
            r.current_draft().is_some() && r.pane.note_source.contains("Mine")
        });
        reader.update_in(visual, |r, window, cx| r.focus_handle.focus(window, cx));
        visual.simulate_keystrokes("secondary-s");
        visual.run_until_parked();
        assert!(visual.did_prompt_for_new_path(), "Save asks where");
        // Meanwhile something else writes the draft file.
        std::fs::write(&draft, "Theirs\n").unwrap();
        let saved = docs.join("Mine.md");
        visual.simulate_new_path_selection({
            let saved = saved.clone();
            move |_| Some(saved)
        });
        settle(visual, &reader, "the saved file is on screen", |r, _| {
            r.pane.current_rel == "Mine.md"
        });
        assert_eq!(std::fs::read_to_string(&saved).unwrap(), "Mine\n");
        assert_eq!(
            std::fs::read_to_string(&draft).unwrap(),
            "Theirs\n",
            "the other edit is never overwritten"
        );
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(50));
            visual.executor().advance_clock(Duration::from_millis(300));
            visual.run_until_parked();
        }
        let listed = list(&session);
        assert_eq!(listed.len(), 1, "the draft stays unsaved in Recent");
        assert_eq!(listed[0].label, "Theirs");
        collect(&session, reader_sidebar::now() + LATER);
        assert!(draft.exists());
    }

    /// Re-review 4: when the post-check refuses, Save leaves nothing behind
    /// and the draft is not retired: still on screen, unchanged, in Recent.
    #[gpui::test]
    fn a_refused_post_check_keeps_the_draft_unretired(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let docs = temp.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        let docs = docs.canonicalize().unwrap();
        let session = temp.path().join("state");
        let draft = create(&session, Some(&docs)).unwrap();
        let folder = draft.parent().unwrap().to_path_buf();
        std::fs::write(folder.join("a.png"), b"image").unwrap();
        let text = "Mine ![p][p] ![q][q]\n\n[p]: a.png\n\n- [q]: a.png\n";
        std::fs::write(&draft, text).unwrap();
        let (reader, visual) = open_single(cx, &draft, &session);
        settle(visual, &reader, "the draft is on screen", |r, _| {
            r.current_draft().is_some() && r.pane.note_source.contains("Mine")
        });
        reader.update_in(visual, |r, window, cx| r.focus_handle.focus(window, cx));
        visual.simulate_keystrokes("secondary-s");
        visual.run_until_parked();
        assert!(visual.did_prompt_for_new_path(), "Save asks where");
        visual.simulate_new_path_selection({
            let saved = docs.join("Mine.md");
            move |_| Some(saved)
        });
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(50));
            visual.executor().advance_clock(Duration::from_millis(300));
            visual.run_until_parked();
        }
        assert!(
            std::fs::read_dir(&docs).unwrap().next().is_none(),
            "nothing is left in the destination"
        );
        assert_eq!(std::fs::read_to_string(&draft).unwrap(), text);
        assert!(!folder.join(SAVED).exists(), "never retired");
        assert_eq!(list(&session).len(), 1, "still unsaved in Recent");
        reader.read_with(visual, |r, _| {
            assert!(r.current_draft().is_some(), "the draft stays on screen")
        });
        collect(&session, reader_sidebar::now() + LATER);
        assert!(draft.exists());
    }

    /// In a single-file window New note proposes the open file's folder, not
    /// the tree selection (#1528); explicit destinations and New Folder keep
    /// the tree's.
    #[gpui::test]
    fn single_file_new_note_goes_beside_the_open_file(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("folder");
        std::fs::create_dir_all(root.join("Child")).unwrap();
        std::fs::write(root.join("Start.md"), "# Start\n").unwrap();
        std::fs::write(root.join("Child/Next.md"), "# Next\n").unwrap();
        let (reader, visual) = open_single(cx, &root.join("Start.md"), &temp.path().join("state"));
        reader.update_in(visual, |r, window, cx| {
            assert!(r.single_file);
            r.load_quick_folder("Child".into(), cx);
            r.open_note("Child/Next.md", None, window, cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            assert_eq!(r.selected_file(), "Child/Next.md");
            // A real, unrelated selection is the positive control: without
            // the fix New note proposes the root instead of Child.
            r.tree.cursor = Some("Start.md".into());
            assert_eq!(r.tree.selected_creation_folder().as_deref(), Some(""));
            r.new_note(None, window, cx);
            assert_eq!(r.creation.as_ref().unwrap().folder, "Child");
            let input = r.creation.as_ref().unwrap().input.clone();
            input.update(cx, |input, cx| input.set_value("Sibling", window, cx));
        });
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        assert!(root.join("Child/Sibling.md").is_file());
        assert!(!root.join("Sibling.md").exists());
        reader.update_in(visual, |r, window, cx| {
            assert!(r.single_file, "creating a file never enrolls a vault");
            r.new_note(Some(""), window, cx);
            assert_eq!(r.creation.as_ref().unwrap().folder, "");
            r.cancel_creation(window, cx);
            r.tree.cursor = Some("Start.md".into());
            r.new_folder(None, window, cx);
            assert_eq!(r.creation.as_ref().unwrap().folder, "");
            r.cancel_creation(window, cx);
        });
    }

    /// #3458: the primary New scratch shortcut works from a single-file window
    /// (opening a draft in place) and from the start screen (app-level handler).
    #[gpui::test]
    fn new_scratch_shortcut_opens_draft_from_single_file_window(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            crate::test_init(cx);
            bind_keys(cx);
            reader_open::install(cx);
        });
        let temp = tempfile::tempdir().unwrap();
        let docs = temp.path().join("docs");
        std::fs::create_dir_all(&docs).unwrap();
        let docs = docs.canonicalize().unwrap();
        std::fs::write(docs.join("Start.md"), "# Start\n").unwrap();
        let session = temp.path().join("state");
        let (reader, visual) = open_single(cx, &docs.join("Start.md"), &session);
        reader.read_with(visual, |r, _| {
            assert!(r.single_file);
            assert!(r.current_draft().is_none());
        });
        visual.simulate_keystrokes(reader_open::NEW_SCRATCH_KEY);
        settle(
            visual,
            &reader,
            "the primary New scratch shortcut opens a draft in a single-file window",
            |r, _| r.current_draft().is_some() && r.pane.editing.is_some(),
        );
    }

    #[test]
    fn names_and_labels_come_from_the_first_line() {
        assert_eq!(label("\n\n## Plan: Q4 \nrest").as_deref(), Some("Plan: Q4"));
        assert_eq!(label("   \n"), None);
        assert_eq!(
            suggested_name("## Plan: Q4/5?\n", "Untitled 2", "md"),
            "Plan- Q4-5-.md"
        );
        assert_eq!(suggested_name("", "Untitled 2", "md"), "Untitled 2.md");
        assert_eq!(suggested_name("...", "Untitled 2", "md"), "Untitled 2.md");
        let long = "x".repeat(100);
        assert_eq!(
            suggested_name(&long, "Untitled 2", "md"),
            format!("{}.md", "x".repeat(60))
        );
    }
}
