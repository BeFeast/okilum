//! Inline completion queries, candidate ranking, and revision-bound rows.
use crate::reader_document::checked_path;
use gpui_component::input::projection::SourceStamp;
use okilum_core::{vault::warm::SourceRevision, Vault};
use okilum_shell_editor::reader_editor::{
    inline_complete::{self as providers, Kind},
    lists::{self, Edit},
};
use std::{ops::Range, path::PathBuf, sync::Arc};

/// Rows the list shows at most.
pub const MAX_ROWS: usize = 8;
/// A longer name is no longer being typed as a link.
#[cfg(test)]
const MAX_QUERY_CHARS: usize = 120;
/// Characters that end a wikilink name.
const NAME_END: [char; 5] = ['[', ']', '|', '#', '^'];

/// An open `[[` before the caret on the caret's line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkQuery {
    /// Just after the `[[`.
    pub start: usize,
    /// The caret.
    pub caret: usize,
    /// The name typed so far.
    pub query: String,
    pub kind: Kind,
}

/// The link being typed at `caret`, if any.
pub fn link_query(text: &str, caret: usize) -> Option<LinkQuery> {
    if caret > text.len() || !text.is_char_boundary(caret) {
        return None;
    }
    let line_start = text[..caret].rfind('\n').map_or(0, |at| at + 1);
    let before = &text[line_start..caret];
    let query = line_query(before, line_start, caret)?;
    if matches!(query.kind, Kind::Note | Kind::Heading(_))
        && text[..query.start - 2]
            .chars()
            .rev()
            .take_while(|c| *c == '\\')
            .count()
            % 2
            == 1
    {
        return None;
    }
    if before.starts_with("    ") || before.starts_with('\t') {
        return None;
    }
    if lists::in_code(text, line_start) {
        return None;
    }
    if !matches!(query.kind, Kind::Language) {
        // Inline code may cross a soft line break, but not a blank paragraph.
        let delimiter = if matches!(query.kind, Kind::Note | Kind::Heading(_)) {
            query.start - 2
        } else {
            query.start
        };
        let mut paragraph_start = line_start;
        for raw in text[..line_start].split_inclusive('\n').rev() {
            let body = raw.trim();
            // Blank lines end inline spans. Fence delimiters are block syntax,
            // including closing runs longer than their opening run.
            if body.is_empty() || body.starts_with("```") || body.starts_with("~~~") {
                break;
            }
            paragraph_start -= raw.len();
        }
        let paragraph = &text[paragraph_start..delimiter];
        if providers::in_inline_code(paragraph) {
            return None;
        }
    }
    Some(query)
}

/// The UI only copies the bounded tail of the caret's line. Full Markdown
/// context is validated on the worker before any rows can be published.
pub fn line_query(before: &str, line_start: usize, caret: usize) -> Option<LinkQuery> {
    let (kind, offset, query) = providers::trigger(before, true)?;
    let start = line_start + offset;
    Some(LinkQuery {
        start,
        caret,
        query,
        kind,
    })
}

/// A note the list offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// Vault-relative path, with `.md`.
    pub path: String,
    /// The note's name, as the sidebar shows it.
    pub title: String,
    /// Its folder, for telling namesakes apart; empty at the vault root.
    pub folder: String,
    /// What goes between `[[` and `]]`.
    pub target: String,
    pub badge: Option<String>,
}

/// The vault's notes, lowercased once for matching as the user types.
pub struct Index {
    vault: Arc<Vault>,
    show_hidden: bool,
    resolution: (u64, u64),
    /// (lowercase title, lowercase path without `.md`, title length, vault index)
    notes: std::sync::OnceLock<Vec<(String, String, usize, usize)>>,
}

impl Index {
    pub fn new(vault: Arc<Vault>, show_hidden: bool) -> Self {
        Self {
            resolution: vault.resolution_identity(),
            vault,
            show_hidden,
            notes: Default::default(),
        }
    }

    pub fn current(&self, vault: &Arc<Vault>, show_hidden: bool) -> bool {
        Arc::ptr_eq(&self.vault, vault)
            && self.resolution == vault.resolution_identity()
            && self.show_hidden == show_hidden
    }

    /// The best matches for `query`, written from the note at `from`.
    pub fn search(&self, query: &str, from: &str) -> Vec<Candidate> {
        use okilum_core::vault::LinkKey;
        let query = query.trim().link_key();
        let from_folder = folder_of(from);
        let matcher = providers::Matcher::new(&query);
        let notes = self.notes.get_or_init(|| {
            self.vault
                .notes
                .iter()
                .enumerate()
                .filter(|(_, note)| {
                    self.show_hidden || !okilum_core::vault_conventions::hidden(&note.path)
                })
                .filter(|(_, note)| !note.path.contains(NAME_END))
                .map(|(at, note)| {
                    let title = note.title.link_key();
                    let length = title.chars().count();
                    (title, strip_md(&note.path).link_key(), length, at)
                })
                .collect()
        });
        let mut ranked: Vec<(u8, usize, &str, usize)> = notes
            .iter()
            .filter(|(_, _, _, at)| self.vault.notes[*at].path != from)
            .filter_map(|(title, path, length, at)| {
                let score = if query.is_empty() {
                    // Nothing typed yet: the note's neighbours first.
                    u8::from(folder_of(&self.vault.notes[*at].path) != from_folder)
                } else {
                    matcher.score(title, path)?
                };
                Some((score, *length, path.as_str(), *at))
            })
            .collect();
        ranked.sort_unstable();
        ranked
            .into_iter()
            .map(|(_, _, _, at)| {
                let note = &self.vault.notes[at];
                Candidate {
                    path: note.path.clone(),
                    title: note.title.clone(),
                    folder: folder_of(&note.path).to_owned(),
                    target: target_for(&self.vault, &note.path, from),
                    badge: None,
                }
            })
            .collect()
    }
}

fn strip_md(path: &str) -> &str {
    path.strip_suffix(".md")
        .or_else(|| path.strip_suffix(".MD"))
        .or_else(|| path.strip_suffix(".Md"))
        .or_else(|| path.strip_suffix(".mD"))
        .unwrap_or(path)
}

fn folder_of(path: &str) -> &str {
    path.rfind('/').map_or("", |at| &path[..at])
}

/// The shortest trailing part of the note's path that resolves to it alone
/// from `from`; the whole path when none does.
pub fn target_for(vault: &Vault, path: &str, from: &str) -> String {
    let name = strip_md(path);
    let mut at = name.len();
    loop {
        let start = name[..at].rfind('/').map_or(0, |slash| slash + 1);
        let suffix = &name[start..];
        if matches!(
            vault.resolve_from(suffix, from),
            okilum_core::vault::Resolution::Resolved { path: found } if found == path
        ) {
            // A name stored decomposed on disk is still written composed.
            return okilum_core::vault::nfc(suffix).into_owned();
        }
        if start == 0 {
            return okilum_core::vault::nfc(name).into_owned();
        }
        at = start - 1;
    }
}

/// The edit that writes `target` for the link at `query`, and the caret
/// after it. The name around the caret is replaced up to the link's `]]`,
/// `|` or `#`; with none on the line, `]]` closes the link.
pub fn completion(text: &str, query: &LinkQuery, target: &str) -> (Vec<Edit>, usize) {
    let (range, replacement, caret) =
        providers::replacement(text, query.start, query.caret, &query.kind, target);
    (vec![(range, replacement)], caret)
}

pub type PreferredRow = (Kind, usize, String, String);

/// Reuse the same rows, key handling and acceptance path for every provider.
/// A source edit can temporarily empty an async provider's rows. Remember the
/// user's choice by identity across that gap, never by its old numeric position.
pub fn publish(
    open: &mut Option<Open>,
    preferred: &mut Option<PreferredRow>,
    query: LinkQuery,
    items: Vec<Candidate>,
) {
    let preferred_row = open
        .as_ref()
        .filter(|open| open.query.kind == query.kind && open.query.start == query.start)
        .and_then(|open| open.items.get(open.selected))
        .map(|item| {
            (
                query.kind.clone(),
                query.start,
                item.path.clone(),
                item.target.clone(),
            )
        })
        .or_else(|| preferred.clone())
        .filter(|(kind, start, _, _)| *kind == query.kind && *start == query.start);
    let selected = preferred_row
        .as_ref()
        .and_then(|(_, _, path, target)| {
            items
                .iter()
                .position(|item| item.path == *path && item.target == *target)
        })
        .unwrap_or(0);
    *preferred = items
        .get(selected)
        .map(|item| {
            (
                query.kind.clone(),
                query.start,
                item.path.clone(),
                item.target.clone(),
            )
        })
        .or(preferred_row);
    *open = (!items.is_empty()).then_some(Open {
        query,
        items,
        selected,
    });
}

/// A click belongs to the row that was painted, including its source revision.
/// A source edit or asynchronous reorder must never retarget an old click.
pub struct RowIntent {
    pub query: LinkQuery,
    pub source: SourceStamp,
    pub path: String,
    pub target: String,
}

impl RowIntent {
    pub fn choice(&self, open: &Open, source: SourceStamp) -> Option<usize> {
        if self.source != source || self.query != open.query {
            return None;
        }
        open.items
            .iter()
            .position(|item| item.path == self.path && item.target == self.target)
    }
}

fn row(title: &str, target: &str, folder: &str) -> Candidate {
    Candidate {
        path: String::new(),
        title: title.into(),
        folder: folder.into(),
        target: target.into(),
        badge: None,
    }
}

pub fn is_complete_language(query: &str) -> bool {
    let lower = query.to_ascii_lowercase();
    providers::LANGUAGES.contains(&lower.as_str())
        || okilum_core::code_language::ALIASES
            .iter()
            .any(|(alias, _)| *alias == lower)
}

pub fn catalog(query: &LinkQuery) -> Vec<Candidate> {
    let items = match query.kind {
        Kind::Language => providers::LANGUAGES
            .iter()
            .map(|name| row(name, name, "Language"))
            .chain(
                okilum_core::code_language::ALIASES
                    .iter()
                    .map(|(alias, name)| row(alias, alias, name)),
            )
            .collect(),
        Kind::Emoji => providers::EMOJI
            .iter()
            .map(|(name, emoji)| row(name, emoji, emoji))
            .collect(),
        Kind::Block => {
            let mut rows: Vec<_> = providers::BLOCKS
                .iter()
                .map(|(name, source)| row(name, source, "Markdown"))
                .collect();
            rows.push(row(
                "date",
                &chrono::Local::now().format("%Y-%m-%d").to_string(),
                "Today",
            ));
            rows
        }
        _ => Vec::new(),
    };
    rank_rows(&query.query, items)
}

fn rank_rows(query: &str, items: Vec<Candidate>) -> Vec<Candidate> {
    let query = query.to_lowercase();
    let matcher = providers::Matcher::new(&query);
    let mut ranked: Vec<_> = items
        .into_iter()
        .filter_map(|item| {
            let title = item.title.to_lowercase();
            let score = matcher.score(&title, &title)?;
            Some((score, item))
        })
        .collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.title.cmp(&b.1.title)));
    ranked.into_iter().map(|(_, row)| row).collect()
}

/// A named heading's immutable source identity. Validation runs off the UI
/// thread and checks exact bounded bytes as well as the native file revision.
#[derive(Clone)]
pub struct HeadingSource {
    root: PathBuf,
    note: String,
    path: PathBuf,
    revision: SourceRevision,
    digest: [u8; 32],
}

impl HeadingSource {
    const MAX_BYTES: u64 = 8 * 1024 * 1024;

    fn read(root: &std::path::Path, note: &str) -> Option<(Self, String)> {
        use sha2::{Digest, Sha256};
        use std::io::Read as _;
        if okilum_core::vault::service_path(std::path::Path::new(note)) {
            return None;
        }
        let path = checked_path(root, note).ok()?;
        let metadata = std::fs::symlink_metadata(&path).ok()?;
        if !metadata.is_file() || metadata.len() > Self::MAX_BYTES {
            return None;
        }
        #[cfg(target_os = "macos")]
        {
            use std::os::macos::fs::MetadataExt as _;
            if metadata.st_flags() & 0x4000_0000 != 0 {
                return None;
            }
        }
        let revision = SourceRevision::read(&path).ok()?;
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            options.custom_flags(
                windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
            );
        }
        let file = options.open(&path).ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt as _;
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
            if file.metadata().ok()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return None;
            }
        }
        let mut bytes = Vec::new();
        file.take(Self::MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > Self::MAX_BYTES
            || SourceRevision::read(&path).ok()? != revision
            || checked_path(root, note).ok()? != path
        {
            return None;
        }
        let digest = Sha256::digest(&bytes).into();
        let text = String::from_utf8(bytes).ok()?;
        Some((
            Self {
                root: root.into(),
                note: note.into(),
                path,
                revision,
                digest,
            },
            text,
        ))
    }

    pub fn current(&self) -> bool {
        Self::read(&self.root, &self.note).is_some_and(|(now, _)| {
            now.path == self.path && now.revision == self.revision && now.digest == self.digest
        })
    }
}

#[derive(Default)]
pub struct Enriched {
    pub rows: Vec<Candidate>,
    pub heading: Option<HeadingSource>,
}

/// Reads/parsing remain in the delivered provider's worker. Current-note
/// headings use the editor's unsaved source, never the disk copy. Named rows
/// bind the resolved note path and exact target source; one changed read is
/// retried, never published as if it belonged to a newer revision.
pub fn enrich_bound(
    vault: &Vault,
    from: &str,
    source: Option<&str>,
    query: &LinkQuery,
    items: Vec<Candidate>,
) -> Enriched {
    use okilum_core::{document_links::HeadingInventory, vault::Resolution};
    let Kind::Heading(target) = &query.kind else {
        return Enriched {
            rows: items,
            heading: None,
        };
    };
    let resolved;
    let path = if target.is_empty() {
        from
    } else {
        resolved = vault.resolve_from(target, from);
        match &resolved {
            Resolution::Resolved { path } => path.as_str(),
            _ => return Enriched::default(),
        }
    };
    for _ in 0..2 {
        let loaded;
        let (text, proof) = if path == from {
            (source.unwrap_or(""), None)
        } else {
            let Some((proof, text)) = HeadingSource::read(&vault.root, path) else {
                return Enriched::default();
            };
            loaded = text;
            (loaded.as_str(), Some(proof))
        };
        let inventory = HeadingInventory::new(text);
        let rows = inventory
            .entries
            .iter()
            .filter(|h| !h.text.contains(NAME_END) && inventory.locate(&h.text).is_ok())
            .map(|h| {
                let mut candidate = row(&h.text, &format!("{target}#{}", h.text), path);
                // Painted heading rows carry the resolved note identity too.
                candidate.path = path.into();
                candidate
            })
            .collect();
        if proof.as_ref().is_none_or(HeadingSource::current) {
            return Enriched {
                rows: rank_rows(&query.query, rows),
                heading: proof,
            };
        }
    }
    Enriched::default()
}

#[cfg(test)]
fn enrich(
    vault: &Vault,
    from: &str,
    source: Option<&str>,
    query: &LinkQuery,
    items: Vec<Candidate>,
) -> Vec<Candidate> {
    enrich_bound(vault, from, source, query, items).rows
}

/// Disposable presentation metadata. Native identity/change time catches
/// replacements and restored-mtime rewrites; a new vault snapshot also clears
/// the cache (watcher invalidation, including coarse/network filesystems).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetadataRevision {
    len: u64,
    modified: std::time::SystemTime,
    created: Option<std::time::SystemTime>,
    #[cfg(unix)]
    native: (u64, u64, i64, i64),
}

impl MetadataRevision {
    fn read(path: &std::path::Path) -> std::io::Result<Self> {
        let meta = std::fs::symlink_metadata(path)?;
        if !meta.is_file() {
            return Err(std::io::Error::other("Not a regular note"));
        }
        Ok(Self {
            len: meta.len(),
            modified: meta.modified()?,
            created: meta.created().ok(),
            #[cfg(unix)]
            native: {
                use std::os::unix::fs::MetadataExt;
                (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
            },
        })
    }
}

/// One visible page, bound to the exact editor context. It is also the
/// coalescing key: navigation during a read queues only the latest page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetadataPage {
    pub seen: (SourceStamp, Range<usize>, bool),
    pub query: LinkQuery,
    pub root: std::path::PathBuf,
    pub from: String,
    pub show_hidden: bool,
    pub rows: Vec<(String, String)>,
}

impl MetadataPage {
    pub fn rows(open: &Open) -> Vec<(String, String)> {
        let visible = providers::visible_rows(open.items.len(), open.selected, MAX_ROWS);
        open.items[visible]
            .iter()
            .map(|item| (item.path.clone(), item.target.clone()))
            .collect()
    }
}

pub struct BadgeUpdate {
    path: String,
    target: String,
    badge: Option<String>,
}

/// Update only metadata, never rank/order/selection or canonical note source.
pub fn apply_metadata(
    open: &mut Open,
    page: &MetadataPage,
    current: &(SourceStamp, Range<usize>, bool),
    updates: Vec<BadgeUpdate>,
) -> bool {
    if current != &page.seen || open.query != page.query || MetadataPage::rows(open) != page.rows {
        return false;
    }
    let visible = providers::visible_rows(open.items.len(), open.selected, MAX_ROWS);
    for update in updates {
        if let Some(item) = open.items[visible.clone()]
            .iter_mut()
            .find(|item| item.path == update.path && item.target == update.target)
        {
            item.badge = update.badge;
        }
    }
    true
}

const MAX_METADATA_BYTES: usize = 64 * 1024;

/// Match the badge inventory's regular-file policy and use the vault's
/// bounded reader so a concurrent redirect cannot substitute outside bytes.
fn metadata_prefix(root: &std::path::Path, path: &std::path::Path) -> std::io::Result<String> {
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(std::io::Error::other(
            "Completion metadata source is unavailable",
        ));
    }
    #[cfg(test)]
    METADATA_READS.with(|reads| reads.set(reads.get() + 1));
    let bytes = okilum_core::vault::read_note_source_prefix(root, path, MAX_METADATA_BYTES + 1)?;
    Ok(okilum_core::text_encoding::decode_prefix(
        &bytes[..bytes.len().min(MAX_METADATA_BYTES)],
        bytes.len() > MAX_METADATA_BYTES,
    )?
    .0
    .into_owned())
}

fn type_badge(text: &str) -> Option<String> {
    use okilum_core::properties::{self, PropertyValue};
    properties::frontmatter_block(text)
        .and_then(|yaml| properties::parse(yaml).ok())
        .and_then(|props| props.into_iter().find(|p| p.key == "type"))
        .and_then(|p| match p.value {
            PropertyValue::Text(value) if value.len() <= 256 => Some(value),
            _ => None,
        })
}

/// Called only on the background executor. At most one page (eight bounded
/// prefixes) is read per flight; stable no-type values are cached as well.
pub fn load_metadata(
    page: &MetadataPage,
    cache: &std::sync::Mutex<providers::MetadataCache<MetadataRevision>>,
) -> Vec<BadgeUpdate> {
    page.rows
        .iter()
        .take(MAX_ROWS)
        .map(|(path, target)| BadgeUpdate {
            path: path.clone(),
            target: target.clone(),
            // Unknown/unavailable metadata clears a previously painted badge.
            badge: cached_type_badge(&page.root, path, cache),
        })
        .collect()
}

fn cached_type_badge(
    root: &std::path::Path,
    path: &str,
    cache: &std::sync::Mutex<providers::MetadataCache<MetadataRevision>>,
) -> Option<String> {
    if okilum_core::vault::service_path(std::path::Path::new(path)) {
        return None;
    }
    let full_path = root.join(path);
    let before = MetadataRevision::read(&full_path).ok()?;
    if let Some(badge) = cache.lock().ok()?.get(root, path, &before).cloned() {
        return badge;
    }
    let prefix = metadata_prefix(root, &full_path).ok()?;
    let badge = type_badge(&prefix);
    if MetadataRevision::read(&full_path).ok()? != before {
        return None;
    }
    cache.lock().ok()?.insert(root, path, before, badge.clone());
    badge
}

/// The list while it is open.
pub struct Open {
    pub query: LinkQuery,
    pub items: Vec<Candidate>,
    pub selected: usize,
}

#[cfg(test)]
thread_local! {
    static METADATA_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod tests;
