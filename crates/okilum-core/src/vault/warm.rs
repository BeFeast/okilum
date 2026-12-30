//! Disposable Reader snapshots. Canonical notes remain the only source of truth.
use super::*;
use anyhow::{bail, ensure};
mod binary;
pub mod incremental;
use base64::{engine::general_purpose::STANDARD, Engine};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::sync::Arc;
#[cfg(any(not(windows), test))]
use std::time::UNIX_EPOCH;

/// Versioned binary source bank filename inside a vault's derived cache.
pub const SNAPSHOT_FILE: &str = "reader-snapshot.bin";
const LEGACY_SNAPSHOT_FILE: &str = "reader-snapshot.json";

// v3 adds alias identities and removes alias declarations from relationship edges.
// v5 resolves links to non-Markdown files (#2905); old derived graphs must be rebuilt.
// v7 rebuilds graphs whose fallback edges were suppressed by unavailable symlinks.
// v8 adds persisted display titles and moves the source bank to reader-snapshot.bin.
// v9 discards sources, graph and index references made under the outside-link read policy.
// v10 rebuilds search, titles and graph from strictly decoded note text.
// v11 restores the damaged UTF-8 recovery projection in search and backlinks.
const SCHEMA: u32 = 11;
const UTF16_NOTE: &str = "UTF-16 note";
const MAX_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceRevision {
    size: u64,
    modified: u128,
    device: u64,
    inode: u64,
    changed: i128,
    #[serde(default)]
    content_hash: Option<[u8; 32]>,
}
impl SourceRevision {
    /// Accepted source mtime for derived recency ordering, without additional IO.
    pub fn modified_nanoseconds(&self) -> u128 {
        self.modified
    }

    /// The filesystem's device and file number, independent of source edits
    /// and rename timestamps. Consumers supply their own reuse/volume checks.
    pub fn native_file_id(path: &Path) -> Option<(u64, u64)> {
        let revision = Self::metadata(path).ok()?;
        (revision.inode != 0).then_some((revision.device, revision.inode))
    }

    /// Reuse requires a verified fingerprint, or native timestamps outside the
    /// vulnerable tick on a known local filesystem. `read` supplies fingerprints
    /// whenever fractional timestamp digits cannot establish that guarantee.
    pub fn is_precise(&self) -> bool {
        self.content_hash.is_some()
            || !self.modified.is_multiple_of(1_000_000_000)
            || self.precise_change_time()
    }

    fn precise_change_time(&self) -> bool {
        cfg!(any(unix, windows)) && self.changed.rem_euclid(1_000_000_000) != 0
    }

    fn needs_content_check(&self, path: &Path) -> bool {
        let changed = u64::try_from(self.changed / 1_000_000_000)
            .ok()
            .and_then(|seconds| {
                std::time::UNIX_EPOCH.checked_add(std::time::Duration::new(
                    seconds,
                    self.changed.rem_euclid(1_000_000_000) as u32,
                ))
            })
            .unwrap_or(std::time::SystemTime::now());
        crate::change_detection::needs_content_check(path, changed)
    }

    pub fn read(path: &Path) -> std::io::Result<Self> {
        Self::read_with(path, |size| crate::change_detection::hash_file(path, size))
    }

    #[cfg(any(unix, windows))]
    pub(crate) fn read_rewrite_candidate(root: &Path, path: &Path) -> std::io::Result<Self> {
        Self::read_with(path, |size| {
            let file = crate::note_symlink::open_regular_note(root, path)?;
            crate::change_detection::hash_reader(file, size)
        })
    }

    fn read_in_vault(root: &Path, path: &Path) -> std::io::Result<Self> {
        Self::read_with(path, |size| {
            let file = crate::note_symlink::open_note(root, path)?;
            crate::change_detection::hash_reader(file, size)
        })
    }

    fn read_with(
        path: &Path,
        hash: impl FnOnce(u64) -> std::io::Result<[u8; 32]>,
    ) -> std::io::Result<Self> {
        let mut revision = Self::metadata(path)?;
        if revision.needs_content_check(path) {
            let hash = hash(revision.size)?;
            if Self::metadata(path)? != revision {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "File changed during revision check",
                ));
            }
            revision.content_hash = Some(hash);
        }
        Ok(revision)
    }

    fn matches_bytes(&self, bytes: &[u8]) -> bool {
        self.content_hash
            .is_none_or(|hash| hash == crate::change_detection::digest(bytes))
    }

    /// Accept a read only when metadata stayed stable and every observed
    /// fingerprint agrees with its bytes. Crossing the native ctime window may
    /// remove a fingerprint; retain that verified evidence for later reuse.
    fn verified_after_read(mut self, before: &Self, bytes: &[u8]) -> Option<Self> {
        if !self.same_metadata(before) {
            return None;
        }
        if let (Some(old), Some(new)) = (before.content_hash, self.content_hash) {
            if old != new {
                return None;
            }
        }
        self.content_hash = self.content_hash.or(before.content_hash);
        self.matches_bytes(bytes).then_some(self)
    }

    /// Compare a current observation with a saved revision. Once native ctime
    /// is outside the vulnerable tick, a saved fingerprint is extra evidence,
    /// not a change to the source. A current fingerprint still requires an
    /// identical saved fingerprint, including on coarse/unknown filesystems.
    fn matches_saved(&self, saved: &Self) -> bool {
        self.same_metadata(saved)
            && self
                .content_hash
                .is_none_or(|hash| saved.content_hash == Some(hash))
    }

    fn same_metadata(&self, saved: &Self) -> bool {
        self.size == saved.size
            && self.modified == saved.modified
            && self.device == saved.device
            && self.inode == saved.inode
            && self.changed == saved.changed
    }

    fn metadata(path: &Path) -> std::io::Result<Self> {
        #[cfg(windows)]
        {
            Self::read_windows(path)
        }
        #[cfg(not(windows))]
        {
            let meta = std::fs::symlink_metadata(path)?;
            if !meta.is_file() {
                return Err(std::io::Error::other("Not a regular Markdown file"));
            }
            let modified = meta
                .modified()?
                .duration_since(UNIX_EPOCH)
                .map_err(std::io::Error::other)?
                .as_nanos();
            #[cfg(unix)]
            let (device, inode, changed) = {
                use std::os::unix::fs::MetadataExt;
                let (seconds, nanos) =
                    crate::change_detection::change_time(meta.ctime(), meta.ctime_nsec());
                (
                    meta.dev(),
                    meta.ino(),
                    seconds as i128 * 1_000_000_000 + nanos as i128,
                )
            };
            #[cfg(not(unix))]
            let (device, inode, changed) = (0, 0, 0);
            Ok(Self {
                size: meta.len(),
                modified,
                device,
                inode,
                changed,
                content_hash: None,
            })
        }
    }

    #[cfg(windows)]
    fn read_windows(path: &Path) -> std::io::Result<Self> {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            FileBasicInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
            BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        let file = std::fs::File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(std::io::Error::other("Not a regular Markdown file"));
        }
        let handle = file.as_raw_handle();
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        let mut basic = FILE_BASIC_INFO::default();
        // Both observations refer to this owned, metadata-only handle. Opening
        // does not follow symlinks, read canonical bytes, or deny another writer.
        let ok = unsafe {
            GetFileInformationByHandle(handle, &mut info) != 0
                && GetFileInformationByHandleEx(
                    handle,
                    FileBasicInfo,
                    (&mut basic as *mut FILE_BASIC_INFO).cast(),
                    std::mem::size_of::<FILE_BASIC_INFO>() as u32,
                ) != 0
        };
        if !ok {
            // Unsupported/denied native metadata is uncertainty, never proof of
            // reuse. Reconciliation still reads the source and leaves no stamp.
            return Err(std::io::Error::last_os_error());
        }
        let modified = basic.LastWriteTime as i128 - 116_444_736_000_000_000;
        let modified = u128::try_from(modified).map_err(std::io::Error::other)? * 100;
        Ok(Self {
            size: (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
            modified,
            device: u64::from(info.dwVolumeSerialNumber),
            inode: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
            changed: (i128::from(basic.ChangeTime) - 116_444_736_000_000_000) * 100,
            content_hash: None,
        })
    }
}

/// Identity of a derived cache file that Okilum replaces only atomically
/// (temp file + rename). Unlike [`SourceRevision::read`], a fresh file is not
/// hashed in full: generation retention after each save read a 100+ MiB source
/// bank two or three times (#3761). The fingerprint covers the first and last
/// 64 KiB, where JSON hints keep their search generation, plus the complete
/// header of a binary source bank, whose generation may lie past the first
/// 64 KiB; never the source payload. Equal native metadata alone never proves
/// equality, and a header CRC32 is not relied on to distinguish generations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheFileRevision {
    metadata: SourceRevision,
    content: [u8; 32],
}

impl CacheFileRevision {
    pub fn read(path: &Path) -> std::io::Result<Self> {
        let metadata = SourceRevision::metadata(path)?;
        let content = Self::fingerprint(path, metadata.size)?;
        if SourceRevision::metadata(path)? != metadata {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "File changed during revision check",
            ));
        }
        Ok(Self { metadata, content })
    }

    /// One guarded handle (no symlink, FIFO or other non-regular file) supplies
    /// both the edges and the header, so they come from one file instance.
    fn fingerprint(path: &Path, size: u64) -> std::io::Result<[u8; 32]> {
        let mut file = crate::change_detection::open_regular(path)?;
        let edges = crate::change_detection::hash_edges(&mut file, size)?;
        Ok(match binary::header_region(&mut file, size)? {
            Some(header) => crate::change_detection::digest(&[&edges[..], &header].concat()),
            None => edges,
        })
    }
}

/// Shared slice into a backing byte buffer: O(1) clone and O(1) `Arc::ptr_eq`
/// comparison for unchanged reused sources, zero Base64 overhead in memory.
#[derive(Clone)]
struct SharedBytes {
    backing: Arc<Vec<u8>>,
    range: std::ops::Range<usize>,
}

impl SharedBytes {
    fn from_vec(bytes: Vec<u8>) -> Self {
        let len = bytes.len();
        Self {
            backing: Arc::new(bytes),
            range: 0..len,
        }
    }

    fn from_slice(backing: Arc<Vec<u8>>, range: std::ops::Range<usize>) -> Self {
        debug_assert!(range.start <= range.end && range.end <= backing.len());
        Self { backing, range }
    }

    fn as_slice(&self) -> &[u8] {
        &self.backing[self.range.clone()]
    }

    fn display_text(&self) -> String {
        text_encoding::display(self.as_slice()).0.into_owned()
    }

    fn decoded_text(&self) -> Option<Cow<'_, str>> {
        text_encoding::decode_note(self.as_slice())
            .ok()
            .map(|(text, _)| text)
    }
}

impl PartialEq for SharedBytes {
    fn eq(&self, other: &Self) -> bool {
        (Arc::ptr_eq(&self.backing, &other.backing) && self.range == other.range)
            || self.as_slice() == other.as_slice()
    }
}

impl Eq for SharedBytes {}

impl Serialize for SharedBytes {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        // Small JSON manifests/deltas keep base64 so invalid UTF-8 round-trips cleanly.
        serializer.serialize_str(&STANDARD.encode(self.as_slice()))
    }
}

impl<'de> Deserialize<'de> for SharedBytes {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let encoded = String::deserialize(deserializer)?;
        let bytes = STANDARD.decode(encoded).map_err(serde::de::Error::custom)?;
        Ok(Self::from_vec(bytes))
    }
}

mod opt_arc_str {
    use serde::{Deserialize, Deserializer, Serializer};
    use std::sync::Arc;

    pub fn serialize<S: Serializer>(
        value: &Option<Arc<str>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(text) => serializer.serialize_some(text.as_ref()),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Arc<str>>, D::Error> {
        Ok(Option::<String>::deserialize(deserializer)?.map(Arc::from))
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Source {
    stamp: Option<SourceRevision>,
    bytes: SharedBytes,
    #[serde(default, with = "opt_arc_str", skip_serializing_if = "Option::is_none")]
    title: Option<Arc<str>>,
}

impl Source {
    fn from_bytes(stamp: Option<SourceRevision>, bytes: Vec<u8>) -> Self {
        let title = crate::note_title::from_bytes(&bytes).map(Arc::from);
        Self {
            stamp,
            bytes: SharedBytes::from_vec(bytes),
            title,
        }
    }
}

#[derive(Clone)]
pub struct Snapshot {
    schema: u32,
    root: PathBuf,
    folders: crate::vault_conventions::Folders,
    nested_boundaries: super::NestedBoundaries,
    pub id: String,
    entries: Vec<VaultEntry>,
    links: Arc<HashMap<String, Vec<Backlink>>>,
    aliases: BTreeMap<String, Vec<String>>,
    sources: BTreeMap<String, Source>,
    unreadable: Vec<CachedUnreadable>,
    /// Basename of an immutable, completed Tantivy generation, never a path.
    pub search_generation: Option<String>,
    /// Set while every field except `search_generation` equals a source bank
    /// file on disk. Derived bookkeeping only; never serialised.
    persisted: Option<Persisted>,
}

/// The source bank file this in-memory snapshot was decoded from, unmodified.
#[derive(Clone)]
struct Persisted {
    path: PathBuf,
    file: SourceRevision,
    snapshot_id: String,
    search_generation: Option<String>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct CachedUnreadable {
    path: PathBuf,
    operation: String,
    error: String,
}

const UNAVAILABLE_LINK_TARGET: &str = "unavailable link target";

fn cached_unavailable_links(root: &Path, records: &[CachedUnreadable]) -> BTreeSet<String> {
    records
        .iter()
        .filter(|record| {
            matches!(
                record.operation.as_str(),
                UNAVAILABLE_LINK_TARGET | super::UNAVAILABLE_NOTE_LINK
            )
        })
        .filter_map(|record| record.path.strip_prefix(root).ok())
        .map(super::note_path)
        .collect()
}

// Keep the cache wire format compatible: availability records carry their own
// tag and are partitioned into runtime state when decoded, never into unreadable.
fn cached_availability(vault: &Vault) -> Vec<CachedUnreadable> {
    vault
        .unreadable
        .iter()
        .map(|item| CachedUnreadable {
            path: item.path.clone(),
            operation: item.operation.into(),
            error: item.error.clone(),
        })
        .chain(
            vault
                .cloud_placeholders
                .iter()
                .map(|path| CachedUnreadable {
                    path: path.clone(),
                    operation: super::CLOUD_PLACEHOLDER.into(),
                    error: super::CLOUD_PENDING.into(),
                }),
        )
        .chain(vault.unavailable_links.iter().map(|path| CachedUnreadable {
            path: vault.root.join(path),
            operation: UNAVAILABLE_LINK_TARGET.into(),
            error: String::new(),
        }))
        .chain(vault.utf16_notes.iter().map(|path| CachedUnreadable {
            path: vault.root.join(path),
            operation: UTF16_NOTE.into(),
            error: String::new(),
        }))
        .collect()
}

/// Small first-frame cache: inventory, graph and only the last displayed source.
/// The full source bank is loaded after publication for reconciliation.
#[derive(Serialize, Deserialize)]
pub struct StartupSnapshot {
    // Keep the small scalar identity prefix first so unchanged warm restarts can
    // verify `reader-startup.json` in one short read without re-serialising it.
    schema: u32,
    #[serde(default)]
    source_id: Option<String>,
    pub search_generation: Option<String>,
    #[serde(default)]
    primary_path: Option<String>,
    root: PathBuf,
    #[serde(default)]
    folders: crate::vault_conventions::Folders,
    nested_boundaries: super::NestedBoundaries,
    entries: Vec<VaultEntry>,
    // Sorted so an unchanged manifest serialises to identical bytes.
    #[serde(serialize_with = "sorted_links")]
    links: HashMap<String, Vec<Backlink>>,
    aliases: BTreeMap<String, Vec<String>>,
    unreadable: Vec<CachedUnreadable>,
    primary: Option<(String, Source)>,
    #[serde(skip)]
    previous: Option<Box<Snapshot>>,
    #[serde(skip)]
    latest: Option<(String, Source)>,
}

/// Exact serialized prefix of `StartupSnapshot` up to the first non-identity field.
#[derive(Serialize)]
struct StartupIdentityPrefix<'a> {
    schema: u32,
    source_id: Option<&'a str>,
    search_generation: Option<&'a str>,
    primary_path: Option<&'a str>,
    root: &'a Path,
}

fn sorted_links<S: serde::Serializer>(
    links: &HashMap<String, Vec<Backlink>>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.collect_map(links.iter().collect::<BTreeMap<_, _>>())
}

#[derive(Serialize, Deserialize)]
struct PrimarySnapshot {
    schema: u32,
    root: PathBuf,
    primary: (String, Source),
}

/// Called by the existing history worker after navigation. This small file is
/// independent of reconcile publication, which may finish after a newer open.
pub fn remember_primary(base: &Path, root: &Path, path: &str) -> Result<()> {
    ensure!(relative(path), "Invalid cached primary path");
    let root = super::canonical_root(root)?;
    let file_path = root.join(path);
    let before = SourceRevision::read_in_vault(&root, &file_path)?;
    ensure!(before.size <= MAX_BYTES, "Primary exceeds cache size limit");
    let mut bytes = Vec::new();
    crate::note_symlink::open_note(&root, &file_path)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_BYTES,
        "Primary exceeds cache size limit"
    );
    let stamp = SourceRevision::read_in_vault(&root, &file_path)?
        .verified_after_read(&before, &bytes)
        .context("Primary changed during cache read")?;
    let snapshot = PrimarySnapshot {
        schema: SCHEMA,
        root,
        primary: (
            path.to_owned(),
            Source {
                stamp: Some(stamp),
                bytes: SharedBytes::from_vec(bytes),
                title: None,
            },
        ),
    };
    std::fs::create_dir_all(base)?;
    let mut file = tempfile::NamedTempFile::new_in(base)?;
    write_json(file.as_file_mut(), &snapshot)?;
    ensure!(
        file.as_file().metadata()?.len() <= MAX_BYTES,
        "Primary cache exceeds size limit"
    );
    file.flush()?;
    file.persist(base.join("reader-primary.json"))?;
    Ok(())
}

fn latest_primary(base: &Path, root: &Path) -> Option<(String, Source)> {
    let path = base.join("reader-primary.json");
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    let snapshot: PrimarySnapshot = serde_json::from_slice(&bytes).ok()?;
    if snapshot.schema != SCHEMA || snapshot.root != root || !relative(&snapshot.primary.0) {
        return None;
    }
    Some(snapshot.primary)
}

fn validate_aliases(entries: &[VaultEntry], aliases: &BTreeMap<String, Vec<String>>) -> Result<()> {
    if aliases.is_empty() {
        return Ok(());
    }
    let notes: std::collections::HashSet<_> = entries
        .iter()
        .filter(|entry| entry.markdown_document())
        .map(|entry| &entry.path)
        .collect();
    ensure!(
        aliases.keys().all(|path| notes.contains(path)),
        "Invalid cached alias identity"
    );
    Ok(())
}

fn cached_vault(
    root: &Path,
    folders: &crate::vault_conventions::Folders,
    entries: &[VaultEntry],
    links: &HashMap<String, Vec<Backlink>>,
    aliases: &BTreeMap<String, Vec<String>>,
    unreadable: &[CachedUnreadable],
) -> Vault {
    let mut vault = Vault::from_markdown_entries(
        entries
            .iter()
            .filter(|entry| entry.markdown_document())
            .cloned(),
        std::sync::Arc::new(folders.clone()),
    );
    vault.root = root.to_path_buf();
    vault.entries = entries.to_vec();
    vault.unavailable_links = cached_unavailable_links(root, unreadable);
    vault
        .occupied_paths
        .extend(vault.unavailable_links.iter().map(|path| path.link_key()));
    vault.backlink_map = links.clone();
    vault.aliases = aliases.clone();
    vault.rebuild_alias_map();
    vault.cloud_placeholders = unreadable
        .iter()
        .filter(|item| super::is_cloud_placeholder_diagnostic(&item.operation, &item.error))
        .map(|item| item.path.clone())
        .collect();
    vault.utf16_notes = unreadable
        .iter()
        .filter(|item| item.operation == UTF16_NOTE)
        .filter_map(|item| item.path.strip_prefix(root).ok())
        .map(super::note_path)
        .collect();
    vault.unreadable = unreadable
        .iter()
        .filter(|item| {
            !matches!(
                item.operation.as_str(),
                UNAVAILABLE_LINK_TARGET | UTF16_NOTE
            ) && !super::is_cloud_placeholder_diagnostic(&item.operation, &item.error)
        })
        .map(|item| {
            let operation = if super::is_note_encoding_diagnostic(&item.operation, &item.error) {
                super::DECODE_NOTE
            } else if item.operation == super::UNAVAILABLE_NOTE_LINK {
                super::UNAVAILABLE_NOTE_LINK
            } else {
                "previous scan"
            };
            UnreadableEntry {
                path: item.path.clone(),
                operation,
                error: if operation == "previous scan" {
                    format!("{}: {}", item.operation, item.error)
                } else {
                    item.error.clone()
                },
            }
        })
        .collect();
    for entry in entries
        .iter()
        .filter(|entry| entry.kind == EntryKind::Attachment)
    {
        let path = Path::new(&entry.path);
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .link_key();
        vault
            .asset_map
            .entry(name)
            .or_insert_with(|| root.join(path));
    }
    vault.inventory_scanned = true;
    vault
}

fn validate_inventory(
    root: &Path,
    entries: &[VaultEntry],
    links: &HashMap<String, Vec<Backlink>>,
    unreadable: &[CachedUnreadable],
    generation: Option<&str>,
) -> Result<()> {
    for entry in entries {
        ensure!(
            relative(&entry.path),
            "Invalid inventory entry path {:?}",
            entry.path
        );
    }
    for (target, incoming) in links {
        ensure!(
            relative(target),
            "Invalid backlink destination path {target:?}"
        );
        for link in incoming {
            ensure!(
                relative(&link.path),
                "Invalid backlink source path {:?}",
                link.path
            );
        }
    }
    for item in unreadable {
        ensure!(
            item.path.strip_prefix(root).is_ok_and(|path| {
                path.components()
                    .all(|part| matches!(part, std::path::Component::Normal(_)))
            }),
            "Invalid unreadable entry path {}",
            item.path.display()
        );
    }
    ensure!(
        generation.is_none_or(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit())),
        "Invalid search generation {generation:?}"
    );
    Ok(())
}

// Serializing directly into File makes each JSON token a syscall. The source
// bank and graph can contain millions of tokens; always propagate final flush.
fn write_json(file: &mut std::fs::File, value: &impl Serialize) -> Result<()> {
    let mut writer = std::io::BufWriter::with_capacity(64 * 1024, file);
    serde_json::to_writer(&mut writer, value)?;
    writer.flush()?;
    Ok(())
}

impl StartupSnapshot {
    pub fn load(base: &Path, root: &Path) -> Result<Self> {
        let path = base.join("reader-startup.json");
        if !path.exists() {
            // One-launch migration for caches created before the small manifest.
            let snapshot = Snapshot::load_checked(base, root)
                .context("No usable persisted Reader snapshot")?;
            return Ok(Self {
                schema: SCHEMA,
                source_id: Some(snapshot.id.clone()),
                search_generation: snapshot.search_generation.clone(),
                primary_path: None,
                root: snapshot.root.clone(),
                folders: snapshot.folders.clone(),
                nested_boundaries: snapshot.nested_boundaries.clone(),
                entries: snapshot.entries.clone(),
                links: (*snapshot.links).clone(),
                aliases: snapshot.aliases.clone(),
                unreadable: snapshot.unreadable.clone(),
                primary: None,
                latest: latest_primary(base, &snapshot.root),
                previous: Some(Box::new(snapshot)),
            });
        }
        let metadata = std::fs::symlink_metadata(&path)?;
        ensure!(
            metadata.is_file() && metadata.len() <= MAX_BYTES,
            "Invalid Reader startup cache size/type"
        );
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= MAX_BYTES,
            "Reader startup cache exceeds size limit"
        );
        let mut snapshot: Self = serde_json::from_slice(&bytes)?;
        ensure!(
            snapshot.schema == SCHEMA && snapshot.root == super::canonical_root(root)?,
            "Reader startup cache schema/root mismatch"
        );
        let delta = incremental::Delta::load(base, &snapshot.root, snapshot.source_id.as_deref())?;
        if let Some(delta) = &delta {
            delta.apply_startup(&mut snapshot);
        }
        validate_inventory(
            &snapshot.root,
            &snapshot.entries,
            &snapshot.links,
            &snapshot.unreadable,
            snapshot.search_generation.as_deref(),
        )
        .context("Invalid Reader startup inventory")?;
        validate_aliases(&snapshot.entries, &snapshot.aliases)?;
        if let Some((path, _)) = &snapshot.primary {
            ensure!(
                relative(path)
                    && snapshot
                        .entries
                        .iter()
                        .any(|e| e.markdown_document() && &e.path == path),
                "Invalid Reader startup primary identity"
            );
        }
        verify_startup_manifest_crc(&bytes)?;
        snapshot.latest = latest_primary(base, &snapshot.root);
        if let Some(delta) = &delta {
            delta.apply_startup(&mut snapshot);
        }
        Ok(snapshot)
    }

    pub fn vault(&self) -> Vault {
        let mut vault = cached_vault(
            &self.root,
            &self.folders,
            &self.entries,
            &self.links,
            &self.aliases,
            &self.unreadable,
        );
        vault.nested_boundaries = self.nested_boundaries.clone().into();
        if let Some((path, source)) = self.latest.as_ref().or(self.primary.as_ref()) {
            vault.record_note_encoding(path, source.bytes.as_slice());
        }
        vault
    }

    pub fn source(&self, path: &str) -> Option<String> {
        // A link may have changed targets since the primary was cached.
        // Its bytes must be read again through the rooted note reader.
        if crate::note_symlink::is_vault_symlink_note(&self.root, Path::new(path)) {
            return None;
        }
        self.latest
            .as_ref()
            .filter(|(p, _)| p == path)
            .or_else(|| self.primary.as_ref().filter(|(p, _)| p == path))
            .map(|(_, source)| source.bytes.display_text())
            .or_else(|| self.previous.as_ref()?.source(path))
    }

    pub fn into_previous(self) -> Option<Box<Snapshot>> {
        self.previous
    }
}

#[derive(Default, Debug)]
pub struct ReconcileStats {
    pub read: usize,
    pub reused: usize,
    pub reuse: ReuseDiagnostics,
    /// True when the previous graph was retained, including bounded refreshes.
    pub graph_reused: bool,
    pub graph_refresh: GraphRefreshDiagnostics,
    /// Bounded graph/search batch against the retained baseline. Empty on a full
    /// rebuild; callers must first check `graph_reused`.
    pub affected: std::collections::BTreeSet<String>,
}

#[derive(Default, Debug, Serialize)]
pub struct GraphRefreshDiagnostics {
    changed_paths: usize,
    affected_sources: usize,
    limit: usize,
    rebuild_reason: Option<&'static str>,
}

/// Counts only; no source contents or additional filesystem probes.
#[derive(Default, Debug, Serialize)]
pub struct ReuseDiagnostics {
    pub forced: usize,
    pub missing_source: usize,
    pub invalidated_revision: usize,
    pub unavailable_metadata: usize,
    pub imprecise_revision: usize,
    pub changed_revision: usize,
    pub coarse_mtime: usize,
    pub precise_ctime: usize,
    /// Initial revision fingerprint IO, separate from source decoding reads.
    /// Changed/cold sources also verify a second revision after reading bytes.
    pub fingerprinted: usize,
    pub fingerprint_bytes: u64,
    pub mismatch: RevisionMismatches,
}

#[derive(Default, Debug, Serialize)]
pub struct RevisionMismatches {
    pub size: usize,
    pub modified: usize,
    pub device: usize,
    pub inode: usize,
    pub changed: usize,
}

impl ReuseDiagnostics {
    fn needs_read(
        &mut self,
        before: Option<&SourceRevision>,
        old: Option<&Source>,
        force: bool,
    ) -> bool {
        if let Some(stamp) = before {
            self.coarse_mtime += usize::from(stamp.modified.is_multiple_of(1_000_000_000));
            self.precise_ctime += usize::from(stamp.precise_change_time());
            self.fingerprinted += usize::from(stamp.content_hash.is_some());
            self.fingerprint_bytes += if stamp.content_hash.is_some() {
                stamp.size
            } else {
                0
            };
        }
        let counter = if force {
            &mut self.forced
        } else if old.is_none() {
            &mut self.missing_source
        } else if old.is_some_and(|source| source.stamp.is_none()) {
            &mut self.invalidated_revision
        } else if before.is_none() {
            &mut self.unavailable_metadata
        } else if let (Some(before), Some(saved)) =
            (before, old.and_then(|source| source.stamp.as_ref()))
        {
            if !before.matches_saved(saved) {
                self.mismatch.size += usize::from(before.size != saved.size);
                self.mismatch.modified += usize::from(before.modified != saved.modified);
                self.mismatch.device += usize::from(before.device != saved.device);
                self.mismatch.inode += usize::from(before.inode != saved.inode);
                self.mismatch.changed += usize::from(before.changed != saved.changed);
                &mut self.changed_revision
            } else if !before.is_precise() {
                &mut self.imprecise_revision
            } else {
                return false;
            }
        } else {
            unreachable!("metadata and saved revision checked above")
        };
        *counter += 1;
        true
    }
}

fn relative(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\0')
        && (!cfg!(windows) || (!path.contains(':') && !path.contains('\\')))
        && Path::new(path)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
        && !super::service_path(Path::new(path))
}

impl Snapshot {
    /// Count only prepared note-link edges; no source parsing or filesystem IO.
    pub fn has_note_links(&self, minimum: usize) -> bool {
        self.links.values().flatten().take(minimum).count() == minimum
    }

    /// Prepared outgoing identities, including ambiguous/property/Markdown
    /// targets. Scheduling this set never reads canonical files.
    pub fn linked_paths_from(&self, source: &str) -> Vec<String> {
        let mut targets: Vec<_> = self
            .links
            .iter()
            .filter(|(_, incoming)| incoming.iter().any(|link| link.path == source))
            .map(|(path, _)| path.clone())
            .collect();
        targets.sort();
        targets
    }

    pub fn load(base: &Path, root: &Path) -> Option<Self> {
        Self::load_checked(base, root).ok()
    }

    /// Read only the small header of a binary source bank to recover
    /// `search_generation` without touching the source payload.
    pub fn read_search_generation_hint(path: &Path) -> Result<Option<String>> {
        binary::read_search_generation_hint(path)
    }

    pub fn load_checked(base: &Path, root: &Path) -> Result<Self> {
        let path = base.join(SNAPSHOT_FILE);
        let meta = std::fs::symlink_metadata(&path).context("Inspect Reader source bank")?;
        ensure!(
            meta.is_file() && meta.len() <= MAX_BYTES,
            "Invalid source bank size/type"
        );
        let before_meta = SourceRevision::metadata(&path).ok();
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        std::fs::File::open(&path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= MAX_BYTES,
            "Reader source bank exceeds size limit"
        );
        // A file replaced during the read is decoded but never trusted as persisted.
        // Derived source banks are written only via atomic temp-file persist with
        // a fresh UUID header, so metadata + header identity avoids hashing 36+ MiB
        // of cache bytes on every warm launch inside the ctime window or on macOS.
        let after_meta = SourceRevision::metadata(&path).ok();
        let file = before_meta.zip(after_meta).and_then(|(before, after)| {
            (after.same_metadata(&before) && bytes.len() as u64 == after.size).then_some(after)
        });
        let mut snapshot =
            binary::decode_snapshot(Arc::new(bytes)).context("Decode Reader source bank")?;
        ensure!(
            snapshot.schema == SCHEMA,
            "Reader source bank schema mismatch"
        );
        ensure!(
            snapshot.root == super::canonical_root(root)?,
            "Reader source bank root mismatch"
        );
        if let Some(delta) = incremental::Delta::load(base, &snapshot.root, Some(&snapshot.id))? {
            delta.apply_snapshot(&mut snapshot);
        } else if let Some(file) = file {
            snapshot.persisted = Some(Persisted {
                path,
                file,
                snapshot_id: snapshot.id.clone(),
                search_generation: snapshot.search_generation.clone(),
            });
        }
        validate_inventory(
            &snapshot.root,
            &snapshot.entries,
            &snapshot.links,
            &snapshot.unreadable,
            snapshot.search_generation.as_deref(),
        )
        .context("Invalid Reader source inventory")?;
        validate_aliases(&snapshot.entries, &snapshot.aliases)?;
        let notes: std::collections::HashSet<_> = snapshot
            .entries
            .iter()
            .filter(|e| e.markdown_document())
            .map(|e| &e.path)
            .collect();
        for path in &notes {
            ensure!(
                snapshot.sources.contains_key(*path)
                    || snapshot
                        .unreadable
                        .iter()
                        .any(|item| item.path == snapshot.root.join(path)),
                "Missing cached source or unreadable entry for {path:?}"
            );
        }
        for path in snapshot.sources.keys() {
            ensure!(
                relative(path) && notes.contains(path),
                "Invalid cached source identity {path:?}"
            );
        }
        Ok(snapshot)
    }

    pub(crate) fn folders(&self) -> &crate::vault_conventions::Folders {
        &self.folders
    }

    pub fn vault(&self) -> Vault {
        let mut vault = cached_vault(
            &self.root,
            &self.folders,
            &self.entries,
            &self.links,
            &self.aliases,
            &self.unreadable,
        );
        vault.nested_boundaries = self.nested_boundaries.clone().into();
        vault
    }

    pub fn invalidate_paths(&mut self, paths: &[String]) {
        for (path, source) in &mut self.sources {
            if paths.iter().any(|dirty| {
                dirty.is_empty() || path == dirty || path.starts_with(&format!("{dirty}/"))
            }) {
                source.stamp = None;
                self.persisted = None;
            }
        }
    }

    /// True only when `base` already holds exactly this snapshot: same decoded
    /// fields, same search generation, and the file is unchanged since load.
    pub fn is_persisted_in(&self, base: &Path) -> bool {
        self.persisted.as_ref().is_some_and(|persisted| {
            persisted.snapshot_id == self.id
                && persisted.search_generation == self.search_generation
                && persisted.path == base.join(SNAPSHOT_FILE)
                && SourceRevision::metadata(&persisted.path)
                    .is_ok_and(|now| now.same_metadata(&persisted.file))
                && binary::matches_persisted_header(
                    &persisted.path,
                    SCHEMA,
                    &self.id,
                    self.search_generation.as_deref(),
                )
        })
    }

    pub fn source_revision(&self, path: &str) -> Option<&SourceRevision> {
        self.sources.get(path)?.stamp.as_ref()
    }

    pub fn has_source(&self, path: &str) -> bool {
        self.sources.contains_key(path)
    }

    pub fn source_slice(&self, path: &str) -> Option<&[u8]> {
        Some(self.sources.get(path)?.bytes.as_slice())
    }

    pub fn source_cow(&self, path: &str) -> Option<Cow<'_, str>> {
        self.sources.get(path)?.bytes.decoded_text()
    }

    /// Cached display title extracted from the note's H1 or frontmatter `title:`.
    pub fn display_title(&self, path: &str) -> Option<&str> {
        self.sources.get(path)?.title.as_deref()
    }

    /// Resolve display titles for all notes using persisted titles with filename fallback.
    pub fn display_titles(&self, notes: &[Note]) -> HashMap<String, String> {
        let mut titles = HashMap::with_capacity(notes.len());
        for note in notes {
            let title = self
                .display_title(&note.path)
                .map(str::to_owned)
                .unwrap_or_else(|| note.title.clone());
            titles.insert(note.path.clone(), title);
        }
        titles
    }

    /// Build Tantivy search documents (and optional content-addressed generation
    /// fingerprint) directly from cached bytes without Base64 decoding.
    pub fn search_documents(
        &self,
        notes: &[Note],
        compute_fingerprint: bool,
        cancel: &mut impl FnMut() -> Result<()>,
    ) -> Result<(Vec<crate::search::SearchDocument>, Option<String>)> {
        use sha2::{Digest, Sha256};
        let mut fingerprint = compute_fingerprint.then(|| {
            let mut fingerprint = Sha256::new();
            fingerprint.update(b"reader-search-v4");
            fingerprint
        });
        let mut documents = Vec::with_capacity(notes.len());
        for note in notes {
            cancel()?;
            // Unreadable identities still affect link resolution in the index.
            if let Some(fingerprint) = &mut fingerprint {
                fingerprint.update(note.path.len().to_le_bytes());
                fingerprint.update(note.path.as_bytes());
            }
            let Some(source) = self.source_slice(&note.path) else {
                if let Some(fingerprint) = &mut fingerprint {
                    fingerprint.update([0]);
                }
                continue;
            };
            if let Some(fingerprint) = &mut fingerprint {
                fingerprint.update([1]);
                fingerprint.update(source.len().to_le_bytes());
                fingerprint.update(source);
            }
            let Ok((text, _)) = text_encoding::decode_note(source) else {
                continue;
            };
            documents.push(crate::search::SearchDocument {
                path: note.path.clone(),
                title: note.title.clone(),
                text: text.into_owned(),
            });
        }
        let generation = fingerprint.map(|fingerprint| format!("{:x}", fingerprint.finalize()));
        Ok((documents, generation))
    }

    /// Collect display text for every note in `notes` that has cached bytes.
    pub fn note_sources(&self, notes: &[Note]) -> HashMap<String, String> {
        let mut out = HashMap::with_capacity(notes.len());
        for note in notes {
            if let Some(text) = self.source(&note.path) {
                out.insert(note.path.clone(), text);
            }
        }
        out
    }

    /// Every prepared Markdown document, including asset content used by embeds
    /// and revision-aware source operations. Not a note-list iterator.
    pub fn markdown_source_paths(&self) -> impl Iterator<Item = &str> {
        self.sources.keys().map(String::as_str)
    }

    pub fn source_paths(&self) -> impl Iterator<Item = &str> {
        self.entries
            .iter()
            .filter(|entry| {
                entry.kind == EntryKind::Markdown && self.sources.contains_key(&entry.path)
            })
            .map(|entry| entry.path.as_str())
    }

    pub fn is_note_source(&self, path: &str) -> bool {
        self.entries
            .binary_search_by(|entry| entry.path.as_str().cmp(path))
            .is_ok_and(|index| self.entries[index].kind == EntryKind::Markdown)
            && self.sources.contains_key(path)
    }

    pub fn sources(&self) -> Result<HashMap<String, Vec<u8>>> {
        Ok(self
            .sources
            .iter()
            .map(|(path, source)| (path.clone(), source.bytes.as_slice().to_vec()))
            .collect())
    }

    /// Return one canonical source's exact raw bytes for revision-aware projections.
    pub fn source_bytes(&self, path: &str) -> Option<Vec<u8>> {
        Some(self.sources.get(path)?.bytes.as_slice().to_vec())
    }

    /// Return one note's display text or its encoding error.
    pub fn source(&self, path: &str) -> Option<String> {
        Some(self.sources.get(path)?.bytes.display_text())
    }

    pub fn save(&self, base: &Path) -> Result<()> {
        // Defense in depth for callers outside Reader.
        let ancestor = base
            .ancestors()
            .find(|p| p.exists())
            .context("Cache has no ancestor")?;
        let resolved = ancestor.canonicalize()?.join(base.strip_prefix(ancestor)?);
        ensure!(
            !resolved.starts_with(&self.root),
            "Derived cache must be outside vault"
        );
        std::fs::create_dir_all(base)?;
        let mut file = tempfile::NamedTempFile::new_in(base)?;
        binary::encode_snapshot(file.as_file_mut(), self)?;
        ensure!(
            file.as_file().metadata()?.len() <= MAX_BYTES,
            "Snapshot exceeds size limit"
        );
        file.flush()?;
        file.persist(base.join(SNAPSHOT_FILE))?;
        // Remove any legacy JSON source bank or obsolete delta only after atomic persist succeeds.
        let _ = std::fs::remove_file(base.join(LEGACY_SNAPSHOT_FILE));
        let _ = std::fs::remove_file(base.join("reader-delta.json"));
        Ok(())
    }
}

/// Walk cheap metadata; only changed notes are opened. Graph parsing is skipped
/// entirely when both identities and source revisions match the saved snapshot.
pub fn reconcile(
    root: &Path,
    previous: Option<&Snapshot>,
    force_read: bool,
    checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
) -> Result<(Vault, Snapshot, ReconcileStats)> {
    let vault_root = super::canonical_root(root)?;
    reconcile_with_reader(root, previous, force_read, checkpoint, &mut |path| {
        super::read_note_source_bytes(&vault_root, path)
    })
}

/// Reconcile with a caller-owned source reader, retaining per-entry I/O failures.
/// Source paths are rooted at the canonical vault directory.
pub fn reconcile_with_reader(
    root: &Path,
    previous: Option<&Snapshot>,
    force_read: bool,
    checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
    read: &mut impl FnMut(&Path) -> std::io::Result<Vec<u8>>,
) -> Result<(Vault, Snapshot, ReconcileStats)> {
    reconcile_with_reader_and_inventory(root, previous, force_read, checkpoint, read, |_| Ok(()))
}

/// Publish the directory inventory before reading sources or preparing backlinks.
pub fn reconcile_with_reader_and_inventory(
    root: &Path,
    previous: Option<&Snapshot>,
    force_read: bool,
    checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
    read: &mut impl FnMut(&Path) -> std::io::Result<Vec<u8>>,
    inventory: impl FnOnce(&Vault) -> Result<()>,
) -> Result<(Vault, Snapshot, ReconcileStats)> {
    let (canonical, previous, mut vault) = begin_reconcile(root, previous, checkpoint, None)?;
    inventory(&vault)?;
    let mut bank = CheckedSources::default();
    for (count, note) in vault
        .entries
        .iter()
        .filter(|entry| {
            entry.kind != EntryKind::Directory && entry.path.to_ascii_lowercase().ends_with(".md")
        })
        .enumerate()
    {
        checkpoint("Checking notes", count)?;
        bank.insert(
            note.path.clone(),
            check_source(&canonical, &note.path, previous, force_read, read),
        );
    }
    vault.unreadable.extend(bank.unreadable);
    vault.cloud_placeholders.extend(bank.cloud_placeholders);
    finish_reconcile(
        canonical,
        vault,
        previous,
        bank.sources,
        bank.stats,
        force_read,
        checkpoint,
    )
}

/// Bound simultaneous metadata/source I/O without sharing mutable Reader state.
pub const SOURCE_READ_WORKERS: usize = 8;

pub fn reconcile_parallel(
    root: &Path,
    previous: Option<&Snapshot>,
    force_read: bool,
    checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
) -> Result<(Vault, Snapshot, ReconcileStats)> {
    reconcile_parallel_prioritized(root, previous, force_read, &[], checkpoint)
}

/// The coordinator alone calls progress/cancellation; at most eight files are
/// checked concurrently and at most sixteen completed sources wait in memory.
pub fn reconcile_parallel_with_reader(
    root: &Path,
    previous: Option<&Snapshot>,
    force_read: bool,
    checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
    read: &(impl Fn(&Path) -> std::io::Result<Vec<u8>> + Sync),
) -> Result<(Vault, Snapshot, ReconcileStats)> {
    reconcile_parallel_prioritized_with_reader(
        root,
        previous,
        force_read,
        &[],
        checkpoint,
        read,
        (|_: &Vault| Ok(()), None),
    )
}

pub fn reconcile_parallel_prioritized(
    root: &Path,
    previous: Option<&Snapshot>,
    force_read: bool,
    priority: &[String],
    checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
) -> Result<(Vault, Snapshot, ReconcileStats)> {
    reconcile_parallel_prioritized_with_inventory(
        root,
        previous,
        force_read,
        priority,
        checkpoint,
        |_| Ok(()),
        None,
    )
}

/// Parallel source reconciliation with an early metadata-only publication.
/// The Reader can capture outside-link identities during its initial scan.
pub fn reconcile_parallel_prioritized_with_inventory(
    root: &Path,
    previous: Option<&Snapshot>,
    force_read: bool,
    priority: &[String],
    checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
    inventory: impl FnOnce(&Vault) -> Result<()>,
    outside: Option<&std::sync::OnceLock<crate::note_symlink::OutsideNoteLinks>>,
) -> Result<(Vault, Snapshot, ReconcileStats)> {
    let vault_root = super::canonical_root(root)?;
    reconcile_parallel_prioritized_with_reader(
        root,
        previous,
        force_read,
        priority,
        checkpoint,
        &|path| super::read_note_source_bytes(&vault_root, path),
        (inventory, outside),
    )
}

fn reconcile_parallel_prioritized_with_reader(
    root: &Path,
    previous: Option<&Snapshot>,
    force_read: bool,
    priority: &[String],
    checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
    read: &(impl Fn(&Path) -> std::io::Result<Vec<u8>> + Sync),
    (inventory, outside): (
        impl FnOnce(&Vault) -> Result<()>,
        Option<&std::sync::OnceLock<crate::note_symlink::OutsideNoteLinks>>,
    ),
) -> Result<(Vault, Snapshot, ReconcileStats)> {
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    };
    let (canonical, previous, mut vault) = begin_reconcile(root, previous, checkpoint, outside)?;
    inventory(&vault)?;
    let mut work: Vec<_> = vault
        .entries
        .iter()
        .filter(|entry| {
            entry.path.to_ascii_lowercase().ends_with(".md") && entry.kind != EntryKind::Directory
        })
        .collect();
    if !priority.is_empty() {
        work.sort_by_key(|note| {
            priority
                .iter()
                .position(|path| {
                    path == &note.path
                        || (path == "/" && !note.path.contains('/'))
                        || (path.ends_with('/') && note.path.starts_with(path))
                })
                .unwrap_or(priority.len())
        });
    }
    let notes = &work;
    let next = AtomicUsize::new(0);
    let stopped = AtomicBool::new(false);
    let mut bank = CheckedSources::default();
    std::thread::scope(|scope| -> Result<()> {
        let (send, receive) = mpsc::sync_channel(SOURCE_READ_WORKERS * 2);
        let root = &canonical;
        for _ in 0..SOURCE_READ_WORKERS.min(notes.len()) {
            let send = send.clone();
            let next = &next;
            let stopped = &stopped;
            scope.spawn(move || {
                while !stopped.load(Ordering::Acquire) {
                    let Some(note) = notes.get(next.fetch_add(1, Ordering::Relaxed)) else {
                        break;
                    };
                    let result =
                        check_source(root, &note.path, previous, force_read, &mut |p| read(p));
                    if send.send((note.path.clone(), result)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(send);
        let result = (|| -> Result<()> {
            let mut completed = 0;
            while completed < notes.len() {
                checkpoint("Checking notes", completed)?;
                match receive.recv_timeout(std::time::Duration::from_millis(20)) {
                    Ok((path, result)) => {
                        bank.insert(path, result);
                        completed += 1;
                        if completed.is_multiple_of(64) {
                            std::thread::yield_now();
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        bail!("Source workers stopped before reconciliation completed")
                    }
                }
            }
            checkpoint("Checking notes", completed)
        })();
        stopped.store(true, Ordering::Release);
        // Drop the receiver before scope joins: workers cannot remain blocked
        // on a full result queue when the coordinator cancels or fails.
        drop(receive);
        result
    })?;
    vault.unreadable.extend(bank.unreadable);
    vault.cloud_placeholders.extend(bank.cloud_placeholders);
    finish_reconcile(
        canonical,
        vault,
        previous,
        bank.sources,
        bank.stats,
        force_read,
        checkpoint,
    )
}

fn begin_reconcile<'a>(
    root: &Path,
    previous: Option<&'a Snapshot>,
    checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
    outside: Option<&std::sync::OnceLock<crate::note_symlink::OutsideNoteLinks>>,
) -> Result<(PathBuf, Option<&'a Snapshot>, Vault)> {
    // Use one identity for scan paths, source diagnostics, and cache validation.
    let canonical = super::canonical_root(root)
        .with_context(|| format!("Resolve vault directory {}", display_path(root)))?;
    let previous = previous.filter(|p| p.root == canonical && p.schema == SCHEMA);
    let pending = outside.filter(|snapshot| snapshot.get().is_none());
    let mut links = pending.map(|_| crate::note_symlink::OutsideNoteLinks::new(&canonical));
    let vault = Vault::scan_metadata_capturing(&canonical, checkpoint, links.as_mut())?;
    if let (Some(pending), Some(links)) = (pending, links) {
        let _ = pending.set(links);
    }
    Ok((canonical, previous, vault))
}

#[derive(Default)]
struct CheckedSource {
    source: Option<Source>,
    unreadable: Option<UnreadableEntry>,
    cloud_placeholder: Option<PathBuf>,
    stats: ReconcileStats,
}

fn check_source(
    root: &Path,
    relative: &str,
    previous: Option<&Snapshot>,
    force_read: bool,
    read: &mut impl FnMut(&Path) -> std::io::Result<Vec<u8>>,
) -> CheckedSource {
    let mut result = CheckedSource::default();
    let stats = &mut result.stats;
    let path = root.join(relative);
    if super::cloud_placeholder(&path) {
        result.cloud_placeholder = Some(path);
        return result;
    }
    let before = SourceRevision::read_in_vault(root, &path).ok();
    let old = previous.and_then(|p| p.sources.get(relative));
    if !stats.reuse.needs_read(before.as_ref(), old, force_read) {
        result.source = Some(old.unwrap().clone());
        result.unreadable = previous
            .and_then(|snapshot| {
                snapshot.unreadable.iter().find(|item| {
                    item.path == path
                        && super::is_note_encoding_diagnostic(&item.operation, &item.error)
                })
            })
            .map(|item| UnreadableEntry {
                path: path.clone(),
                operation: super::DECODE_NOTE,
                error: item.error.clone(),
            });
        stats.reused += 1;
        return result;
    }
    stats.read += 1;
    match read(&path) {
        Ok(bytes) => {
            if let Some(error) =
                text_encoding::note_encoding_warning(&text_encoding::decode_note(&bytes))
            {
                result.unreadable = Some(UnreadableEntry {
                    path: path.clone(),
                    operation: super::DECODE_NOTE,
                    error: error.into(),
                });
            }
            let after = SourceRevision::read_in_vault(root, &path).ok();
            let stamp = before
                .zip(after)
                .and_then(|(before, after)| after.verified_after_read(&before, &bytes));
            result.source = Some(Source::from_bytes(stamp, bytes));
        }
        Err(error) if super::cloud_read_error(&error) => {
            result.cloud_placeholder = Some(path);
        }
        Err(error) => {
            result.unreadable = Some(UnreadableEntry {
                error: super::read_error(&path, &error),
                path,
                operation: if super::unavailable_link_read_error(&error) {
                    super::UNAVAILABLE_NOTE_LINK
                } else {
                    "read note"
                },
            })
        }
    }
    result
}

#[derive(Default)]
struct CheckedSources {
    sources: BTreeMap<String, Source>,
    unreadable: Vec<UnreadableEntry>,
    cloud_placeholders: Vec<PathBuf>,
    stats: ReconcileStats,
}
impl CheckedSources {
    fn insert(&mut self, path: String, checked: CheckedSource) {
        if let Some(source) = checked.source {
            self.sources.insert(path, source);
        }
        self.unreadable.extend(checked.unreadable);
        self.cloud_placeholders.extend(checked.cloud_placeholder);
        self.stats.read += checked.stats.read;
        self.stats.reused += checked.stats.reused;
        let other = checked.stats.reuse;
        let counters = &mut self.stats.reuse;
        counters.forced += other.forced;
        counters.missing_source += other.missing_source;
        counters.invalidated_revision += other.invalidated_revision;
        counters.unavailable_metadata += other.unavailable_metadata;
        counters.imprecise_revision += other.imprecise_revision;
        counters.changed_revision += other.changed_revision;
        counters.coarse_mtime += other.coarse_mtime;
        counters.precise_ctime += other.precise_ctime;
        counters.fingerprinted += other.fingerprinted;
        counters.fingerprint_bytes += other.fingerprint_bytes;
        counters.mismatch.size += other.mismatch.size;
        counters.mismatch.modified += other.mismatch.modified;
        counters.mismatch.device += other.mismatch.device;
        counters.mismatch.inode += other.mismatch.inode;
        counters.mismatch.changed += other.mismatch.changed;
    }
}

fn finish_reconcile(
    canonical: PathBuf,
    mut vault: Vault,
    previous: Option<&Snapshot>,
    sources: BTreeMap<String, Source>,
    mut stats: ReconcileStats,
    force_read: bool,
    checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
) -> Result<(Vault, Snapshot, ReconcileStats)> {
    let damaged: HashSet<_> = vault
        .unreadable
        .iter()
        .filter(|item| super::is_note_encoding_diagnostic(item.operation, &item.error))
        .map(|item| &item.path)
        .collect();
    vault.utf16_notes = sources
        .iter()
        .filter(|(path, source)| {
            text_encoding::has_utf16_bom(source.bytes.as_slice())
                && !damaged.contains(&vault.root.join(path))
        })
        .map(|(path, _)| path.clone())
        .collect();
    vault.finish_scan_report();
    // A reread is not necessarily a content change (replay/metadata may have
    // invalidated a stamp). Compare cached bytes in lockstep with O(1) Arc::ptr_eq
    // for unchanged reused sources, including readable membership.
    let mut affected = std::collections::BTreeSet::new();
    if let Some(old) = previous {
        let mut old_iter = old.sources.iter().peekable();
        let mut new_iter = sources.iter().peekable();
        loop {
            match (old_iter.peek(), new_iter.peek()) {
                (Some(&(old_path, old_src)), Some(&(new_path, new_src))) => {
                    match old_path.cmp(new_path) {
                        std::cmp::Ordering::Equal => {
                            if old_src.bytes != new_src.bytes {
                                affected.insert(new_path.clone());
                            }
                            old_iter.next();
                            new_iter.next();
                        }
                        std::cmp::Ordering::Less => {
                            affected.insert(old_path.clone());
                            old_iter.next();
                        }
                        std::cmp::Ordering::Greater => {
                            affected.insert(new_path.clone());
                            new_iter.next();
                        }
                    }
                }
                (Some(&(old_path, _)), None) => {
                    affected.insert(old_path.clone());
                    old_iter.next();
                }
                (None, Some(&(new_path, _))) => {
                    affected.insert(new_path.clone());
                    new_iter.next();
                }
                (None, None) => break,
            }
        }
    }
    // Inventory changes can alter unresolved/ambiguous destinations in otherwise
    // unchanged sources. Include conservative syntax candidates only for those
    // identities; ordinary content edits never build a second all-source index.
    let topology: std::collections::BTreeSet<_> = match previous {
        Some(old) if old.entries != vault.entries => {
            let old_entries: std::collections::BTreeSet<_> = old
                .entries
                .iter()
                .map(|entry| (&entry.path, entry.kind as u8))
                .collect();
            let new_entries: std::collections::BTreeSet<_> = vault
                .entries
                .iter()
                .map(|entry| (&entry.path, entry.kind as u8))
                .collect();
            old_entries
                .symmetric_difference(&new_entries)
                .map(|(path, _)| (*path).clone())
                .collect()
        }
        _ => Default::default(),
    };
    let content_unchanged = affected.is_empty();
    if let Some(old) = previous {
        vault.aliases = old.aliases.clone();
        let mut names = std::collections::BTreeSet::new();
        for path in &affected {
            let before = vault.aliases.get(path).cloned().unwrap_or_default();
            let raw = sources.get(path).and_then(|s| s.bytes.decoded_text());
            if vault.update_aliases(path, raw.as_deref()) {
                names.extend(before);
                names.extend(vault.aliases.get(path).into_iter().flatten().cloned());
            }
        }
        vault.rebuild_alias_map();
        if !names.is_empty() {
            let candidates = crate::link_candidates::CandidateIndex::from_snapshot(old);
            for name in names {
                affected.extend(candidates.referrers_for(&name));
            }
        }
    }
    // Count a new or removed Markdown file once, even though it changes both
    // source bytes and topology. A small share of a large vault is cheaper to
    // update in place; cap the batch separately from the watcher's bulk mode.
    let limit = (vault.notes.len() / 20).clamp(crate::watch::BULK_THRESHOLD, 128);
    let changed_paths = affected.union(&topology).count();
    // Classification can change searchable notes with identical source bytes.
    let rebuild_reason = match previous {
        _ if force_read => Some("forced"),
        None => Some("missing_baseline"),
        Some(old) if old.folders != **vault.folders() => Some("layout_changed"),
        Some(old) if old.nested_boundaries != *vault.nested_boundaries() => {
            Some("nested_boundaries_changed")
        }
        Some(old)
            if cached_unavailable_links(&old.root, &old.unreadable) != vault.unavailable_links
                || vault
                    .unavailable_links
                    .iter()
                    .any(|path| old.links.contains_key(path)) =>
        {
            Some("link_availability_changed")
        }
        _ if changed_paths >= limit => Some("changed_paths_limit"),
        _ => None,
    };
    if let Some(old) = previous.filter(|_| rebuild_reason.is_none() && !topology.is_empty()) {
        let candidates = crate::link_candidates::CandidateIndex::from_snapshot(old);
        for path in &topology {
            affected.extend(candidates.referrers_for(path));
        }
    }
    // A topology with many referrers is deliberately the bulk/rescan path.
    stats.graph_refresh = GraphRefreshDiagnostics {
        changed_paths,
        affected_sources: affected.len(),
        limit,
        rebuild_reason: rebuild_reason
            .or_else(|| (affected.len() >= limit).then_some("referrer_limit")),
    };
    stats.graph_reused = stats.graph_refresh.rebuild_reason.is_none();
    let reused_links = if stats.graph_reused {
        let old_links = &previous.unwrap().links;
        vault.backlink_map = (**old_links).clone();
        let kept = affected.is_empty();
        if !kept {
            checkpoint("Preparing backlinks", 0)?;
            vault.refresh_backlinks_from(&affected, checkpoint, |path| {
                Some(sources.get(path)?.bytes.decoded_text()?.into_owned())
            })?;
        }
        stats.affected = affected;
        kept.then(|| old_links.clone())
    } else {
        vault.build_backlinks_from(checkpoint, |path| {
            Some(sources.get(path)?.bytes.decoded_text()?.into_owned())
        })?;
        None
    };
    let unreadable = cached_availability(&vault);
    // An unchanged vault keeps the persisted snapshot's identity, so the source
    // bank need not be re-serialised. Identical bytes alone are not enough:
    // inventory, revisions and unreadable entries must also match.
    let unchanged = previous.filter(|old| {
        old.persisted.is_some()
            && stats.graph_reused
            && content_unchanged
            && old.root == canonical
            && old.folders == **vault.folders()
            && old.entries == vault.entries
            && old.unreadable == unreadable
            && old.sources.len() == sources.len()
            && old
                .sources
                .iter()
                .zip(&sources)
                .all(|((old_path, old), (path, new))| old_path == path && old.stamp == new.stamp)
    });
    let snapshot = Snapshot {
        schema: SCHEMA,
        root: canonical,
        folders: vault.folders().as_ref().clone(),
        nested_boundaries: vault.nested_boundaries().clone(),
        id: unchanged.map_or_else(|| uuid::Uuid::new_v4().to_string(), |old| old.id.clone()),
        entries: vault.entries.clone(),
        links: reused_links.unwrap_or_else(|| Arc::new(vault.backlink_map.clone())),
        aliases: vault.aliases.clone(),
        sources,
        unreadable,
        search_generation: if stats.graph_reused {
            previous.and_then(|p| p.search_generation.clone())
        } else {
            None
        },
        persisted: unchanged.and_then(|old| old.persisted.clone()),
    };
    Ok((vault, snapshot, stats))
}

/// Verify the full-file CRC32 envelope on `reader-startup.json` (`{"crc32":<u32>,...}`).
/// Returns `Ok(Some(rest))` where `rest` is the JSON object body after `{"crc32":<u32>,`
/// when present and valid, `Err` when present and corrupt, or `Ok(None)` if absent.
fn verify_startup_manifest_crc(bytes: &[u8]) -> Result<Option<&[u8]>> {
    const PREFIX: &[u8] = br#"{"crc32":"#;
    let Some(after_prefix) = bytes.strip_prefix(PREFIX) else {
        return Ok(None);
    };
    let Some(comma) = after_prefix.iter().position(|&b| b == b',') else {
        bail!("Truncated Reader startup manifest checksum header");
    };
    let expected: u32 = std::str::from_utf8(&after_prefix[..comma])
        .ok()
        .and_then(|s| s.parse().ok())
        .context("Invalid Reader startup manifest checksum value")?;
    let rest = &after_prefix[comma + 1..];
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(b"{");
    hasher.update(rest);
    ensure!(
        hasher.finalize() == expected,
        "Corrupt Reader startup manifest checksum"
    );
    Ok(Some(rest))
}

/// Validate `reader-startup.json` integrity and identity before skipping a
/// rewrite on unchanged warm restarts: checks the full-file CRC32 over the
/// entire manifest plus exact `(schema, source_id, search_generation, primary_path, root)`.
fn startup_manifest_matches(base: &Path, snapshot: &Snapshot, primary_path: Option<&str>) -> bool {
    let path = base.join("reader-startup.json");
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return false;
    };
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return false;
    }
    let Ok(mut prefix) = serde_json::to_vec(&StartupIdentityPrefix {
        schema: SCHEMA,
        source_id: Some(&snapshot.id),
        search_generation: snapshot.search_generation.as_deref(),
        primary_path,
        root: &snapshot.root,
    }) else {
        return false;
    };
    if prefix.first() != Some(&b'{') || prefix.pop() != Some(b'}') {
        return false;
    }
    prefix.push(b',');
    let Ok(bytes) = std::fs::read(&path) else {
        return false;
    };
    if bytes.len() as u64 > MAX_BYTES {
        return false;
    }
    let Ok(Some(rest)) = verify_startup_manifest_crc(&bytes) else {
        return false;
    };
    rest.starts_with(&prefix[1..])
}

pub fn save_complete(snapshot: &Snapshot, vault: &Vault, base: &Path) -> Result<()> {
    if !vault.inventory_complete || !vault.unreadable.is_empty() {
        bail!("Partial inventory is not a warm baseline");
    }
    snapshot.save(base)
}

/// Partial caches are provisional, never evidence of complete reconciliation.
/// Persist available inventory so one unreadable entry cannot disable warm start.
pub fn save_provisional(
    snapshot: &Snapshot,
    vault: &Vault,
    base: &Path,
    primary: Option<&str>,
) -> Result<()> {
    ensure!(
        vault.inventory_scanned && super::canonical_root(&vault.root)? == snapshot.root,
        "Cannot cache unfinished/foreign inventory"
    );
    let bank_unchanged = snapshot.is_persisted_in(base);
    if !bank_unchanged {
        snapshot.save(base)?;
    }
    let primary_path = primary.filter(|path| snapshot.sources.contains_key(*path));
    if bank_unchanged && startup_manifest_matches(base, snapshot, primary_path) {
        return Ok(());
    }
    let startup = StartupSnapshot {
        schema: SCHEMA,
        source_id: Some(snapshot.id.clone()),
        search_generation: snapshot.search_generation.clone(),
        primary_path: primary_path.map(str::to_owned),
        root: snapshot.root.clone(),
        folders: snapshot.folders.clone(),
        nested_boundaries: snapshot.nested_boundaries.clone(),
        entries: snapshot.entries.clone(),
        links: (*snapshot.links).clone(),
        aliases: snapshot.aliases.clone(),
        unreadable: snapshot.unreadable.clone(),
        primary: primary_path.and_then(|path| {
            snapshot.sources.get(path).map(|source| {
                (
                    path.to_owned(),
                    Source {
                        stamp: source.stamp.clone(),
                        bytes: source.bytes.clone(),
                        title: None,
                    },
                )
            })
        }),
        previous: None,
        latest: None,
    };
    let body_bytes = serde_json::to_vec(&startup)?;
    ensure!(
        body_bytes.first() == Some(&b'{'),
        "Unexpected StartupSnapshot JSON envelope"
    );
    let crc = crc32fast::hash(&body_bytes);
    let crc_prefix = format!(r#"{{"crc32":{crc},"#);
    let mut bytes = Vec::with_capacity(crc_prefix.len() + body_bytes.len() - 1);
    bytes.extend_from_slice(crc_prefix.as_bytes());
    bytes.extend_from_slice(&body_bytes[1..]);
    ensure!(
        bytes.len() as u64 <= MAX_BYTES,
        "Startup snapshot exceeds size limit"
    );
    let path = base.join("reader-startup.json");
    // The small manifest also carries the primary note; rewrite only on change.
    if std::fs::symlink_metadata(&path)
        .is_ok_and(|meta| meta.is_file() && meta.len() == bytes.len() as u64)
        && std::fs::read(&path).is_ok_and(|existing| existing == bytes)
    {
        return Ok(());
    }
    let mut file = tempfile::NamedTempFile::new_in(base)?;
    file.write_all(&bytes)?;
    file.flush()?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoding_diagnostics_remain_stable_across_repeated_cache_publications() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        let cache = temp.path().join("cache");
        std::fs::create_dir(&root).unwrap();
        let bytes = b"# Synthetic\n\nBefore \xff After\n";
        let path = root.join("Damaged.md");
        std::fs::write(&path, bytes).unwrap();
        let (_, mut snapshot, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        let diagnostic = snapshot.unreadable[0].error.clone();
        for _ in 0..8 {
            let restored = snapshot.vault();
            assert!(restored.note_encoding("Damaged.md").read_only());
            assert_eq!(restored.unreadable[0].error, diagnostic);
            snapshot.unreadable = cached_availability(&restored);
            snapshot.save(&cache).unwrap();
            snapshot = Snapshot::load(&cache, &root).unwrap();
            assert_eq!(snapshot.unreadable[0].error, diagnostic);
            assert_eq!(snapshot.sources().unwrap()["Damaged.md"], bytes);
        }
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }

    #[test]
    fn malformed_utf8_is_displayed_and_indexed_without_rewriting_its_raw_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir_all(&root).unwrap();
        let mut bytes = b"# Synthetic damaged note\n\nencodingcanary Before ".to_vec();
        bytes.push(0xff);
        bytes.extend_from_slice(b" After\n");
        let path = root.join("Damaged.md");
        std::fs::write(&path, &bytes).unwrap();
        let (vault, snapshot, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        let display = snapshot.source("Damaged.md").unwrap();
        assert!(display.contains('\u{fffd}'));
        assert_eq!(snapshot.sources().unwrap()["Damaged.md"], bytes);
        assert_eq!(vault.note_encoding("Damaged.md"), TextEncoding::DamagedUtf8);
        let document = crate::render::reader_document(&vault, "Damaged.md").unwrap();
        assert!(document.encoding.read_only());
        assert!(document.rendered.contains("encodingcanary"));
        assert!(document.rendered.contains('\u{fffd}'));
        let searcher = crate::Searcher::build(&vault, &temp.path().join("index")).unwrap();
        assert_eq!(searcher.search("encodingcanary", 10).unwrap().len(), 1);
        let cache = temp.path().join("cache");
        save_provisional(&snapshot, &vault, &cache, Some("Damaged.md")).unwrap();
        let saved = Snapshot::load(&cache, &root).unwrap();
        assert_eq!(saved.source("Damaged.md").unwrap(), display);
        assert_eq!(saved.sources().unwrap()["Damaged.md"], bytes);
        let mut legacy = saved.clone();
        for warning in &mut legacy.unreadable {
            warning.operation = "previous scan".into();
            warning.error = "previous scan: decode note: invalid UTF-8".into();
        }
        assert!(legacy.vault().note_encoding("Damaged.md").read_only());
        remember_primary(&cache, &root, "Damaged.md").unwrap();
        let startup = StartupSnapshot::load(&cache, &root).unwrap();
        assert!(startup.vault().note_encoding("Damaged.md").read_only());
        assert_eq!(startup.source("Damaged.md").unwrap(), display);
        assert!(
            super::super::read_source(&path).is_err(),
            "mutation/rewrite reads remain strict"
        );
        assert!(crate::file_editor::FileEditor::open(&path, &temp.path().join("drafts")).is_err());
        assert_eq!(
            std::fs::read(&path).unwrap(),
            bytes,
            "no replacement characters reach canonical bytes"
        );
        // Repair to a valid literal replacement character: it must become editable.
        std::fs::write(&path, display.as_bytes()).unwrap();
        let (_, repaired, _) = reconcile(&root, Some(&saved), true, &mut |_, _| Ok(())).unwrap();
        assert!(!repaired.vault().note_encoding("Damaged.md").read_only());
        assert!(
            !crate::render::reader_document(&repaired.vault(), "Damaged.md")
                .unwrap()
                .encoding
                .read_only()
        );
        assert!(
            crate::file_editor::FileEditor::open(&path, &temp.path().join("valid-drafts")).is_ok()
        );
    }

    #[test]
    fn cloud_placeholders_stay_pending_in_cache_then_materialize_on_reconcile() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("local.md"), "local positive control").unwrap();
        let root = root.canonicalize().unwrap();
        let stub = root.join(".Later.md.icloud");
        std::fs::write(&stub, "synthetic unavailable source").unwrap();
        let mut reads = Vec::new();
        let (vault, snapshot, stats) =
            reconcile_with_reader(&root, None, true, &mut |_, _| Ok(()), &mut |path| {
                assert_ne!(
                    path, stub,
                    "inventory must never read/download a placeholder"
                );
                reads.push(path.to_owned());
                std::fs::read(path)
            })
            .unwrap();
        assert!(
            vault.unreadable.is_empty(),
            "CLOUD1837: pending cloud files are not unreadable"
        );
        assert_eq!(
            vault.cloud_placeholders.as_slice(),
            std::slice::from_ref(&stub)
        );
        assert!(!vault.inventory_complete && !vault.paths_complete());
        assert_eq!(stats.read, 1);
        assert_eq!(
            reads,
            [root.join("local.md")],
            "positive control: real source reader ran"
        );
        let (parallel, _, _) =
            reconcile_parallel_with_reader(&root, None, true, &mut |_, _| Ok(()), &|path| {
                assert_ne!(path, stub);
                std::fs::read(path)
            })
            .unwrap();
        assert_eq!(parallel.cloud_placeholders, vault.cloud_placeholders);
        assert!(parallel.unreadable.is_empty());
        let cache = temp.path().join("cache");
        save_provisional(&snapshot, &vault, &cache, Some("local.md")).unwrap();
        let loaded = Snapshot::load(&cache, &root).unwrap();
        for cached in [
            loaded.vault(),
            StartupSnapshot::load(&cache, &root).unwrap().vault(),
        ] {
            assert!(cached.unreadable.is_empty());
            assert_eq!(
                cached.cloud_placeholders.as_slice(),
                std::slice::from_ref(&stub)
            );
        }
        let mut legacy = loaded.clone();
        for item in &mut legacy.unreadable {
            if item.operation == super::super::CLOUD_PLACEHOLDER {
                item.operation = "read note".into();
            }
        }
        assert!(
            legacy.vault().unreadable.is_empty(),
            "old cache records migrate without false errors"
        );
        assert_eq!(
            legacy.vault().cloud_placeholders.as_slice(),
            std::slice::from_ref(&stub)
        );
        std::fs::remove_file(&stub).unwrap();
        std::fs::write(root.join("Later.md"), "# Materialized\n[[local]]").unwrap();
        let (ready, current, stats) =
            reconcile(&root, Some(&loaded), false, &mut |_, _| Ok(())).unwrap();
        assert!(ready.unreadable.is_empty() && ready.cloud_placeholders.is_empty());
        assert!(ready.inventory_complete && ready.paths_complete());
        assert!(
            stats.read > 0,
            "positive control: materialized source was opened"
        );
        assert_eq!(
            current.source("Later.md").as_deref(),
            Some("# Materialized\n[[local]]")
        );
        assert_eq!(ready.backlinks("local.md").len(), 1);
        save_provisional(&current, &ready, &cache, Some("local.md")).unwrap();
        assert!(StartupSnapshot::load(&cache, &root)
            .unwrap()
            .vault()
            .cloud_placeholders
            .is_empty());
    }

    #[test]
    fn cloud_pending_discovery_and_scan_do_not_hide_real_read_errors() {
        let temp = tempfile::tempdir().unwrap();
        let stub = temp.path().join(".Pending.md.icloud");
        std::fs::write(&stub, "synthetic unavailable source").unwrap();
        assert_eq!(
            Vault::discover(temp.path(), &mut || Ok(())).unwrap(),
            super::super::Discovery::CloudPending
        );
        for vault in [
            Vault::scan(temp.path()).unwrap(),
            Vault::scan_snapshot_with(temp.path(), &mut |_, _| Ok(()))
                .unwrap()
                .0,
        ] {
            assert!(vault.unreadable.is_empty());
            assert_eq!(
                vault.cloud_placeholders.as_slice(),
                std::slice::from_ref(&stub)
            );
        }
        std::fs::write(temp.path().join("bad.md"), [0xff]).unwrap();
        let vault = Vault::scan(temp.path()).unwrap();
        assert_eq!(vault.unreadable.len(), 1);
        assert_eq!(vault.unreadable[0].operation, super::super::DECODE_NOTE);
        assert_eq!(vault.cloud_placeholders, [stub]);
        assert!(
            !vault.paths_complete(),
            "pending identities retain incomplete-inventory safeguards"
        );
        assert_eq!(
            Vault::discover(temp.path(), &mut || Ok(())).unwrap(),
            super::super::Discovery::Found("bad.md".into())
        );
    }

    #[test]
    fn parallel_reconciliation_matches_serial_sources_graph_errors_and_counters() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        for n in 0..48 {
            std::fs::write(
                root.join(format!("note-{n}.md")),
                format!("# Note {n}\n[[target]] [link](target.md)"),
            )
            .unwrap();
        }
        std::fs::write(root.join("target.md"), "target").unwrap();
        std::fs::write(root.join("denied.md"), "inaccessible").unwrap();
        std::fs::write(root.join("invalid.md"), [0xff]).unwrap();
        let read = |p: &Path| {
            if p.file_name().unwrap() == "denied.md" {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "read denial positive control",
                ))
            } else {
                std::fs::read(p)
            }
        };
        let (serial_vault, serial, serial_stats) =
            reconcile_with_reader(&root, None, false, &mut |_, _| Ok(()), &mut |p| read(p))
                .unwrap();
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let calls = AtomicUsize::new(0);
        let (parallel_vault, parallel, parallel_stats) =
            reconcile_parallel_with_reader(&root, None, false, &mut |_, _| Ok(()), &|p| {
                calls.fetch_add(1, Ordering::SeqCst);
                let in_flight = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(in_flight, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(5));
                let result = read(p);
                active.fetch_sub(1, Ordering::SeqCst);
                result
            })
            .unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            51,
            "all actual source reads observed"
        );
        assert!(
            peak.load(Ordering::SeqCst) > 1,
            "parallel I/O positive control"
        );
        assert!(peak.load(Ordering::SeqCst) <= SOURCE_READ_WORKERS);
        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert_eq!(serial.sources().unwrap(), parallel.sources().unwrap());
        for path in serial.source_paths() {
            assert_eq!(serial.source_revision(path), parallel.source_revision(path));
        }
        assert_eq!(serial.entries, parallel.entries);
        assert_eq!(
            serde_json::to_value(serial_vault.backlink_map).unwrap(),
            serde_json::to_value(parallel_vault.backlink_map).unwrap()
        );
        assert_eq!(
            serde_json::to_value(serial_vault.unreadable).unwrap(),
            serde_json::to_value(parallel_vault.unreadable).unwrap()
        );
        assert_eq!(
            (serial_stats.read, serial_stats.reused),
            (parallel_stats.read, parallel_stats.reused)
        );
        assert_eq!(
            serde_json::to_value(serial_stats.reuse).unwrap(),
            serde_json::to_value(parallel_stats.reuse).unwrap()
        );
    }

    #[test]
    fn parallel_cancellation_drops_a_full_result_queue_before_joining() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc, Arc,
        };
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        for n in 0..200 {
            std::fs::write(root.join(format!("note-{n}.md")), "source").unwrap();
        }
        let reads = Arc::new(AtomicUsize::new(0));
        let worker_reads = reads.clone();
        let (send, receive) = mpsc::channel();
        let (ready, started) = mpsc::channel();
        let (cancel, cancellation) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            // A failed deadline must not remove the worker's vault underneath
            // an unfinished read or turn the original failure into SendError.
            let _temp = temp;
            let result = reconcile_parallel_with_reader(
                &root,
                None,
                false,
                &mut |phase, _| {
                    if phase == "Checking notes" {
                        ready.send(()).unwrap();
                        cancellation.recv().unwrap();
                        let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
                        while worker_reads.load(Ordering::SeqCst) < SOURCE_READ_WORKERS * 3
                            && std::time::Instant::now() < until
                        {
                            std::thread::sleep(std::time::Duration::from_millis(1));
                        }
                        bail!("cancellation positive control");
                    }
                    Ok(())
                },
                &|p| {
                    worker_reads.fetch_add(1, Ordering::SeqCst);
                    std::fs::read(p)
                },
            );
            let _ = send.send(result.map(|_| ()));
        });
        // Metadata/authority preparation is not the cancellation operation.
        // The existing outer suite supervisor still bounds that preparation.
        started
            .recv()
            .expect("reconciliation reached source workers");
        cancel.send(()).unwrap();
        let error = receive
            .recv_timeout(std::time::Duration::from_secs(3))
            .expect("cancellation must not deadlock scoped workers")
            .unwrap_err();
        assert!(error.to_string().contains("cancellation positive control"));
        worker.join().unwrap();
        assert!(
            reads.load(Ordering::SeqCst) >= SOURCE_READ_WORKERS * 2,
            "full result queue positive control"
        );
        assert!(
            reads.load(Ordering::SeqCst) <= SOURCE_READ_WORKERS * 3,
            "cancellation leaves only queued or in-flight work"
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn parallel_warm_reuse_detects_same_size_restored_mtime_edits() {
        let temp = tempfile::tempdir().unwrap();
        if !crate::change_detection::native_ctime_changes(temp.path()) {
            return;
        }
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let path = root.join("source.md");
        let modified = UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        std::fs::write(&path, "[[Old]]").unwrap();
        std::fs::write(root.join("New.md"), "target").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(modified))
            .unwrap();
        let stamp = SourceRevision::read(&path).unwrap();
        assert!(
            stamp.is_precise(),
            "precise native change time positive control"
        );
        let (_, cold, _) = reconcile_parallel(&root, None, false, &mut |_, _| Ok(())).unwrap();
        let (_, warm, stats) =
            reconcile_parallel_with_reader(&root, Some(&cold), false, &mut |_, _| Ok(()), &|_| {
                panic!("unchanged sources must not be read")
            })
            .unwrap();
        assert_eq!((stats.read, stats.reused), (0, 2));
        assert!(stats.graph_reused);
        std::fs::write(&path, "[[New]]").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(modified))
            .unwrap();
        let (vault, updated, stats) =
            reconcile_parallel(&root, Some(&warm), false, &mut |_, _| Ok(())).unwrap();
        assert_eq!((stats.read, stats.reused), (1, 1));
        assert_eq!(stats.reuse.mismatch.modified, 0);
        assert_eq!(stats.reuse.mismatch.changed, 1);
        assert_eq!(updated.source("source.md").as_deref(), Some("[[New]]"));
        assert_eq!(vault.backlinks("New.md").len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn cached_inventory_accepts_scanned_literal_posix_names() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        let cache = temp.path().join("cache");
        std::fs::create_dir(&root).unwrap();
        for path in [
            "last.md",
            "log:2026.md",
            r"literal\name.md",
            "asset:2026.png",
        ] {
            std::fs::write(root.join(path), "# Literal filename\n").unwrap();
        }
        let (vault, snapshot, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        save_provisional(&snapshot, &vault, &cache, Some("last.md")).unwrap();
        let startup = StartupSnapshot::load(&cache, &root).unwrap();
        assert_eq!(startup.vault().notes.len(), 3);
        let saved =
            Snapshot::load(&cache, &root).expect("all scan-admitted identities must round-trip");
        let (_, _, stats) = reconcile(&root, Some(&saved), false, &mut |_, _| Ok(())).unwrap();
        assert_eq!(stats.read, 0);
        assert_eq!(stats.reused, 3);
    }

    #[test]
    fn rejected_inventory_reports_the_offending_path() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        let cache = temp.path().join("cache");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("note.md"), "# Note").unwrap();
        let (vault, snapshot, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        save_provisional(&snapshot, &vault, &cache, Some("note.md")).unwrap();
        let file = cache.join("reader-startup.json");
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        value["entries"][0]["path"] = "../outside.md".into();
        std::fs::write(file, serde_json::to_vec(&value).unwrap()).unwrap();
        let error = StartupSnapshot::load(&cache, &root).err().unwrap();
        assert!(format!("{error:#}").contains("../outside.md"));
        assert!(
            Snapshot::load(&cache, &root).is_some(),
            "untouched source bank positive control"
        );
    }

    #[test]
    fn graph_inventory_retains_precedence_and_occupied_paths() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::create_dir_all(root.join("other")).unwrap();
        for path in [
            "root.md",
            "notes/local.md",
            "local.md",
            "blocked.md",
            "other/suffix.md",
            "dangling.md",
        ] {
            std::fs::write(root.join(path), "# Target").unwrap();
        }
        std::fs::create_dir(root.join("notes/blocked.md")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("missing", root.join("notes/dangling.md")).unwrap();
        let absolute = root.canonicalize().unwrap().join("root.md");
        let text = format!(
            "[Local](local.md)\n[Root](root.md)\n[Suffix](suffix.md)\n[Absolute](<{}>)\n[Root slash](/root.md)\n[Blocked](blocked.md)\n[Strict](./root.md)\n[Escape](../../root.md)\n[Dangling](dangling.md)\n",
            absolute.display()
        );
        std::fs::write(root.join("notes/start.md"), text).unwrap();
        let (vault, _snapshot, _) =
            reconcile_parallel_prioritized(&root, None, false, &["notes/".into()], &mut |_, _| {
                Ok(())
            })
            .unwrap();
        assert_eq!(vault.backlinks("notes/local.md").len(), 1);
        assert!(vault.backlinks("local.md").is_empty());
        // Drive-letter Markdown destinations remain unsupported on Windows.
        assert_eq!(
            vault.backlinks("root.md").len(),
            if cfg!(windows) { 2 } else { 3 }
        );
        assert_eq!(vault.backlinks("other/suffix.md").len(), 1);
        assert!(vault.backlinks("blocked.md").is_empty());
        #[cfg(unix)]
        {
            assert!(vault.paths_complete());
            assert!(vault.backlinks("dangling.md").is_empty());
            assert!(vault
                .notes
                .iter()
                .any(|note| note.path == "notes/dangling.md"));
            assert!(vault.unreadable.iter().any(|item| {
                item.path.ends_with("notes/dangling.md")
                    && item.operation == super::super::UNAVAILABLE_NOTE_LINK
            }));
            let cache = temp.path().join("cache");
            save_provisional(&_snapshot, &vault, &cache, Some("notes/start.md")).unwrap();
            let startup = StartupSnapshot::load(&cache, &root).unwrap();
            let bank = Snapshot::load_checked(&cache, &root).unwrap();
            for restored in [startup.vault(), bank.vault()] {
                assert!(restored.paths_complete());
                assert_eq!(restored.backlinks("root.md").len(), 3);
                assert!(restored.backlinks("dangling.md").is_empty());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn graph_absolute_alias_and_outside_file_keep_their_identity() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("target.md"), "# Target").unwrap();
        let outside = temp.path().join("outside.md");
        std::fs::write(&outside, "# Outside").unwrap();
        let twin = outside.strip_prefix("/").unwrap();
        std::fs::create_dir_all(root.join(twin).parent().unwrap()).unwrap();
        std::fs::write(root.join(twin), "# Root namesake").unwrap();
        let alias = root.join("alias.md");
        std::os::unix::fs::symlink(root.join("target.md"), &alias).unwrap();
        let text = format!(
            "[Alias](<{}>)\n[Outside](<{}>)\n",
            alias.display(),
            outside.display()
        );
        std::fs::write(root.join("start.md"), text).unwrap();
        let (vault, _, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        assert_eq!(vault.backlinks("alias.md").len(), 1);
        assert!(vault.backlinks("target.md").is_empty());
        assert!(
            vault.backlinks(&note_path(twin)).is_empty(),
            "outside file cannot redirect to vault-root namesake"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "manual paired bounded source reading with actual filesystem latency"]
    fn parallel_source_latency_profile() {
        #[link(name = "dl")]
        unsafe extern "C" {
            fn dlsym(
                handle: *mut std::ffi::c_void,
                name: *const std::ffi::c_char,
            ) -> *mut std::ffi::c_void;
        }
        let (phase, count): (
            unsafe extern "C" fn(*const std::ffi::c_char),
            unsafe extern "C" fn(i32) -> std::ffi::c_ulong,
        ) = unsafe {
            let set = dlsym(std::ptr::null_mut(), c"okilum_slow_fs_phase".as_ptr());
            let count = dlsym(std::ptr::null_mut(), c"okilum_slow_fs_count".as_ptr());
            assert!(
                !set.is_null() && !count.is_null(),
                "use the slow-vault-fs preload"
            );
            (
                std::mem::transmute::<
                    *mut std::ffi::c_void,
                    unsafe extern "C" fn(*const std::ffi::c_char),
                >(set),
                std::mem::transmute::<
                    *mut std::ffi::c_void,
                    unsafe extern "C" fn(i32) -> std::ffi::c_ulong,
                >(count),
            )
        };
        let set = |name: &'static std::ffi::CStr| unsafe { phase(name.as_ptr()) };
        let temp = tempfile::Builder::new()
            .prefix("okilum-source-latency-")
            .tempdir()
            .unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::write(root.join("target.md"), "# Target").unwrap();
        for n in 0..5000 {
            std::fs::write(
                root.join(format!("notes/note-{n}.md")),
                format!(
                    "# Note {n}\n\n[[target]]\n\n[Target](target.md)\n\n{}",
                    "Source paragraph.\n\n".repeat(60)
                ),
            )
            .unwrap();
        }
        let read_ms: u64 = std::env::var("OKILUM_SLOW_FS_MS").unwrap().parse().unwrap();
        let metadata_us: u64 = std::env::var("OKILUM_SLOW_FS_METADATA_US")
            .unwrap()
            .parse()
            .unwrap();
        set(c"positive_control");
        let start = std::time::Instant::now();
        SourceRevision::read(&root.join("target.md")).unwrap();
        assert!(start.elapsed() >= std::time::Duration::from_micros(metadata_us));
        let start = std::time::Instant::now();
        assert_eq!(std::fs::read(root.join("target.md")).unwrap(), b"# Target");
        assert!(start.elapsed() >= std::time::Duration::from_millis(read_ms));
        set(c"setup");
        let samples: usize = std::env::var("OKILUM_CLOUD_PROFILE_SAMPLES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(2);
        for sample in 0..samples {
            let mut serial: Option<(Vault, Snapshot)> = None;
            for parallel in [false, true] {
                set(if parallel {
                    c"parallel_sources"
                } else {
                    c"serial_sources"
                });
                let before: Vec<_> = (0..4).map(|op| unsafe { count(op) }).collect();
                let start = std::time::Instant::now();
                let mut phase_name = String::new();
                let mut phase_start = start;
                let mut phases = BTreeMap::new();
                let mut checkpoint = |name: &str, _: usize| {
                    if phase_name != name {
                        if !phase_name.is_empty() {
                            phases.insert(
                                phase_name.clone(),
                                phase_start.elapsed().as_secs_f64() * 1000.,
                            );
                        }
                        phase_name = name.to_owned();
                        phase_start = std::time::Instant::now();
                    }
                    Ok(())
                };
                let (vault, snapshot, stats) = if parallel {
                    reconcile_parallel(&root, None, false, &mut checkpoint)
                } else {
                    reconcile_with_reader(&root, None, false, &mut checkpoint, &mut |p| {
                        std::fs::read(p)
                    })
                }
                .unwrap();
                let ms = start.elapsed().as_secs_f64() * 1000.;
                phases.insert(phase_name, phase_start.elapsed().as_secs_f64() * 1000.);
                let calls: Vec<_> = (0..4)
                    .map(|op| unsafe { count(op) } - before[op as usize])
                    .collect();
                set(c"setup");
                assert_eq!((stats.read, stats.reused), (5001, 0));
                assert!(vault.inventory_complete && vault.unreadable.is_empty());
                assert_eq!(vault.backlinks("target.md").len(), 10000);
                assert!(
                    calls[0] >= 5001 && calls[1] >= 5001 && calls[2] >= 10002,
                    "actual worker open/read/stat injection positive control: {calls:?}"
                );
                if let Some((old_vault, old_snapshot)) = serial.take() {
                    assert_eq!(old_snapshot.sources().unwrap(), snapshot.sources().unwrap());
                    assert_eq!(old_snapshot.entries, snapshot.entries);
                    assert_eq!(
                        serde_json::to_value(old_vault.backlink_map).unwrap(),
                        serde_json::to_value(&vault.backlink_map).unwrap()
                    );
                } else {
                    serial = Some((vault.clone(), snapshot.clone()));
                }
                diagnostic_error!(
                    "SOURCE_LATENCY_PROFILE sample={sample} parallel={parallel} notes=5001 read={} total_ms={ms:.2} phases={} actual_calls={calls:?}; open/read delay {read_ms}ms, stat delay {metadata_us}us; same host/session, search/persist/native SMB excluded",
                    stats.read,
                    serde_json::to_string(&phases).unwrap()
                );
                if parallel {
                    set(c"parallel_sources");
                    let before = unsafe { count(0) };
                    let start = std::time::Instant::now();
                    let (_, _, warm_stats) = reconcile_parallel_with_reader(
                        &root,
                        Some(&snapshot),
                        false,
                        &mut |_, _| Ok(()),
                        &|_| panic!("unchanged warm source must not be read"),
                    )
                    .unwrap();
                    let warm_ms = start.elapsed().as_secs_f64() * 1000.;
                    assert_eq!(unsafe { count(0) }, before, "no hidden warm source opens");
                    set(c"setup");
                    assert_eq!((warm_stats.read, warm_stats.reused), (0, 5001));
                    assert!(warm_stats.graph_reused);
                    diagnostic_error!(
                        "SOURCE_LATENCY_WARM sample={sample} read=0 reused=5001 graph_reused=true reconcile_ms={warm_ms:.2}"
                    );
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "manual slow-filesystem complete backlink profile"]
    fn complete_backlinks_cloud_profile() {
        fn phase(name: &'static std::ffi::CStr) {
            #[link(name = "dl")]
            unsafe extern "C" {
                fn dlsym(
                    handle: *mut std::ffi::c_void,
                    name: *const std::ffi::c_char,
                ) -> *mut std::ffi::c_void;
            }
            unsafe {
                let symbol = dlsym(std::ptr::null_mut(), c"okilum_slow_fs_phase".as_ptr());
                assert!(!symbol.is_null(), "use the slow-vault-fs preload");
                let set: unsafe extern "C" fn(*const std::ffi::c_char) =
                    std::mem::transmute(symbol);
                set(name.as_ptr());
            }
        }
        let temp = tempfile::Builder::new()
            .prefix("okilum-cloud-graph-")
            .tempdir()
            .unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::write(root.join("target.md"), "# Target").unwrap();
        let absolute = root.canonicalize().unwrap().join("target.md");
        for n in 0..5000 {
            std::fs::write(
                root.join(format!("notes/note-{n}.md")),
                format!(
                    "# Note {n}\n\n[Absolute](<{}>)\n\n[Suffix](target.md)\n",
                    absolute.display()
                ),
            )
            .unwrap();
        }
        phase(c"positive_control");
        let delay: u64 = std::env::var("OKILUM_SLOW_FS_MS").unwrap().parse().unwrap();
        let start = std::time::Instant::now();
        std::fs::metadata(&absolute).unwrap();
        assert!(start.elapsed() >= std::time::Duration::from_millis(delay));
        let start = std::time::Instant::now();
        assert_eq!(std::fs::read_to_string(&absolute).unwrap(), "# Target");
        assert!(start.elapsed() >= std::time::Duration::from_millis(delay));
        phase(c"setup");
        let samples: usize = std::env::var("OKILUM_CLOUD_PROFILE_SAMPLES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3);
        for sample in 0..samples {
            let mut graph_start = None;
            let (vault, _, stats) = reconcile(&root, None, true, &mut |name, _| {
                if name == "Preparing backlinks" && graph_start.is_none() {
                    phase(c"complete_graph");
                    graph_start = Some(std::time::Instant::now());
                }
                Ok(())
            })
            .unwrap();
            let ms = graph_start.unwrap().elapsed().as_secs_f64() * 1000.;
            phase(c"setup");
            assert!(vault.inventory_complete);
            assert_eq!(vault.notes.len(), 5001);
            assert_eq!(
                vault.backlinks("target.md").len(),
                10000,
                "absolute and suffix references preserved"
            );
            assert_eq!(stats.read, 5001);
            diagnostic_error!(
                "CLOUD_GRAPH_PROFILE sample={sample} notes=5001 links=10000 preparing_backlinks_ms={ms:.2}; actual vault filesystem delay, native Mac NOT_RUN"
            );
        }
    }

    /// Delays are injected into real Linux open/read/stat calls by the fixture
    /// preload in scripts/probes, never into an artificial post-ready hold.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "manual iCloud-like first-document phase profile"]
    fn warm_primary_five_thousand_links_cloud_profile() {
        fn phase(name: &'static std::ffi::CStr) {
            #[link(name = "dl")]
            unsafe extern "C" {
                fn dlsym(
                    handle: *mut std::ffi::c_void,
                    name: *const std::ffi::c_char,
                ) -> *mut std::ffi::c_void;
            }
            unsafe {
                let symbol = dlsym(std::ptr::null_mut(), c"okilum_slow_fs_phase".as_ptr());
                assert!(
                    !symbol.is_null(),
                    "run this probe with the slow-vault-fs preload"
                );
                let set_phase: unsafe extern "C" fn(*const std::ffi::c_char) =
                    std::mem::transmute(symbol);
                set_phase(name.as_ptr());
            }
        }
        let temp = tempfile::Builder::new()
            .prefix("okilum-cloud-link-")
            .tempdir()
            .unwrap();
        let root = temp.path().join("vault");
        let cache = temp.path().join("cache");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        let mut primary = String::from("# Last note\n\n");
        for n in 0..5000 {
            std::fs::write(
                root.join(format!("notes/note-{n}.md")),
                format!("# Note {n}\n\n{}", "A source paragraph.\n\n".repeat(350)),
            )
            .unwrap();
            primary.push_str(&format!("[Note {n}](note-{n}.md)\n\n"));
        }
        std::fs::write(root.join("last.md"), &primary).unwrap();
        let (vault, snapshot, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        save_provisional(&snapshot, &vault, &cache, Some("last.md")).unwrap();
        let startup_control = StartupSnapshot::load(&cache, &root).unwrap();
        let mut control = tempfile::NamedTempFile::new_in(&cache).unwrap();
        let start = std::time::Instant::now();
        serde_json::to_writer(&mut control, &startup_control).unwrap();
        control.flush().unwrap();
        let unbuffered_ms = start.elapsed().as_secs_f64() * 1000.;
        let mut buffered = tempfile::NamedTempFile::new_in(&cache).unwrap();
        let start = std::time::Instant::now();
        write_json(buffered.as_file_mut(), &startup_control).unwrap();
        let buffered_ms = start.elapsed().as_secs_f64() * 1000.;
        assert_eq!(
            std::fs::read(control.path()).unwrap(),
            std::fs::read(buffered.path()).unwrap()
        );
        diagnostic_error!(
            "CACHE_WRITE_PROFILE bytes={} unbuffered_ms={unbuffered_ms:.2} buffered_ms={buffered_ms:.2}; same JSON bytes, same host/session",
            control.as_file().metadata().unwrap().len()
        );
        phase(c"positive_control");
        let delay: u64 = std::env::var("OKILUM_SLOW_FS_MS").unwrap().parse().unwrap();
        let start = std::time::Instant::now();
        std::fs::metadata(root.join("last.md")).unwrap();
        assert!(
            start.elapsed() >= std::time::Duration::from_millis(delay),
            "actual stat latency positive control"
        );
        let start = std::time::Instant::now();
        assert_eq!(
            std::fs::read_to_string(root.join("last.md")).unwrap(),
            primary
        );
        assert!(
            start.elapsed() >= std::time::Duration::from_millis(delay),
            "actual filesystem latency positive control"
        );
        phase(c"setup");
        let samples: usize = std::env::var("OKILUM_CLOUD_PROFILE_SAMPLES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(3);
        for sample in 0..samples {
            let startup = StartupSnapshot::load(&cache, &root).unwrap();
            let warm = startup.vault();
            assert_eq!(warm.notes.len(), 5001);
            assert!(!warm.inventory_complete);
            let raw = startup.source("last.md").unwrap();
            phase(c"warm_primary");
            let start = std::time::Instant::now();
            let document = crate::render::reader_document_from_source(&warm, "last.md", &raw);
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.;
            phase(c"setup");
            assert_eq!(
                document.links.len(),
                5000,
                "every authored link was processed"
            );
            assert_eq!(document.original_body, primary);
            diagnostic_error!(
                "CLOUD_PRIMARY_PROFILE sample={sample} notes=5001 links=5000 delay_ms={delay} primary_source_and_render_ms={elapsed_ms:.2}; cached source, injected actual filesystem calls, native Mac NOT_RUN"
            );
        }
    }

    #[test]
    fn provisional_markdown_identities_do_not_redirect_unverified_paths() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        let cache = temp.path().join("cache");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::write(root.join("local.md"), "local").unwrap();
        std::fs::write(root.join("notes/suffix.md"), "suffix").unwrap();
        std::fs::write(root.join("last.md"), "last").unwrap();
        let (vault, snapshot, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        save_provisional(&snapshot, &vault, &cache, Some("last.md")).unwrap();
        let warm = StartupSnapshot::load(&cache, &root).unwrap().vault();
        assert_eq!(
            warm.resolve_markdown("local.md", "last.md"),
            Resolution::Resolved {
                path: "local.md".into()
            }
        );
        assert_eq!(
            warm.resolve_markdown("suffix.md", "last.md"),
            Resolution::Unresolved
        );
        assert_eq!(
            vault.resolve_markdown("suffix.md", "last.md"),
            Resolution::Resolved {
                path: "notes/suffix.md".into()
            }
        );
        // Current lexical occupancy can invalidate a cached suffix fallback.
        std::fs::create_dir(root.join("suffix.md")).unwrap();
        assert_eq!(
            vault.resolve_markdown("suffix.md", "last.md"),
            Resolution::Unresolved
        );
        assert_eq!(
            warm.resolve_markdown("suffix.md", "last.md"),
            Resolution::Unresolved
        );
        let absolute = warm.root.join("local.md");
        assert_eq!(
            crate::document_links::IndexedResolver::new(&warm)
                .resolve(&absolute.to_string_lossy(), false, "last.md")
                .candidates,
            vec!["local.md"]
        );
        let rendered = crate::render::reader_document_from_source(
            &warm,
            "last.md",
            "[Local](local.md) [Suffix](suffix.md) [File](file.pdf)",
        );
        assert_eq!(rendered.links.len(), 3);
        assert!(rendered.rendered.contains("okilum://unresolved/"));
    }

    #[test]
    fn latest_navigation_source_is_independent_of_late_reconcile_publication() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        let cache = temp.path().join("cache");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("First.md"), "first").unwrap();
        std::fs::write(
            root.join("Latest.md"),
            "---\r\ntitle: Latest\r\n---\r\nexact source",
        )
        .unwrap();
        let (vault, snapshot, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        remember_primary(&cache, &root, "Latest.md").unwrap();
        // A reconcile started on First can finish after navigation to Latest.
        save_provisional(&snapshot, &vault, &cache, Some("First.md")).unwrap();
        std::fs::write(root.join("Latest.md"), [0xff]).unwrap();
        let startup = StartupSnapshot::load(&cache, &root).unwrap();
        assert_eq!(startup.source("First.md").as_deref(), Some("first"));
        assert_eq!(
            startup.source("Latest.md").as_deref(),
            Some("---\r\ntitle: Latest\r\n---\r\nexact source")
        );
        assert!(remember_primary(&cache, &root, "../outside.md").is_err());
        // Corrupt/foreign optional primary data cannot invalidate the inventory.
        let mut primary: PrimarySnapshot =
            serde_json::from_slice(&std::fs::read(cache.join("reader-primary.json")).unwrap())
                .unwrap();
        primary.root = temp.path().to_path_buf();
        std::fs::write(
            cache.join("reader-primary.json"),
            serde_json::to_vec(&primary).unwrap(),
        )
        .unwrap();
        let startup = StartupSnapshot::load(&cache, &root).unwrap();
        assert!(startup.source("Latest.md").is_none());
        assert_eq!(startup.vault().notes.len(), 2);
    }

    #[test]
    fn partial_startup_inventory_survives_an_unreadable_entry_without_loading_all_sources() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        let cache = temp.path().join("cache");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("Last.md"), "exact\r\n[[Other]]").unwrap();
        std::fs::write(root.join("Other.md"), "another source").unwrap();
        std::fs::write(root.join("Denied.md"), "unavailable").unwrap();
        let (vault, snapshot, _) =
            reconcile_with_reader(&root, None, false, &mut |_, _| Ok(()), &mut |path| {
                if path.ends_with("Denied.md") {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "denied",
                    ))
                } else {
                    std::fs::read(path)
                }
            })
            .unwrap();
        assert_eq!(vault.unreadable.len(), 1, "denied read positive control");
        save_provisional(&snapshot, &vault, &cache, Some("Last.md")).unwrap();
        let loaded = Snapshot::load(&cache, &root).unwrap();
        assert_eq!(loaded.source_paths().count(), 2);
        assert_eq!(
            loaded.source("Last.md").as_deref(),
            Some("exact\r\n[[Other]]")
        );
        assert_eq!(
            loaded.source_revision("Last.md"),
            Some(&SourceRevision::read(&root.join("Last.md")).unwrap())
        );
        assert!(loaded.source_revision("Denied.md").is_none());
        // A corrupt/unavailable large source bank must not gate the startup frame.
        std::fs::write(cache.join(SNAPSHOT_FILE), "unavailable bank").unwrap();
        let startup = StartupSnapshot::load(&cache, &root).unwrap();
        assert_eq!(
            startup.source("Last.md").as_deref(),
            Some("exact\r\n[[Other]]")
        );
        let provisional = startup.vault();
        assert_eq!(provisional.notes.len(), 3);
        assert!(provisional.inventory_scanned);
        assert!(!provisional.inventory_complete);
        assert_eq!(
            provisional.unreadable[0].path,
            root.canonicalize().unwrap().join("Denied.md")
        );
        assert_eq!(provisional.backlinks("Other.md").len(), 1);
        assert!(StartupSnapshot::load(&cache, temp.path()).is_err());
        // Missing bytes without an explicit unreadable record are corruption.
        let mut corrupt = snapshot;
        corrupt.unreadable.clear();
        corrupt.save(&cache).unwrap();
        assert!(Snapshot::load(&cache, &root).is_none());
    }

    #[test]
    fn warm_inventory_reuses_sources_and_reconciles_changes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        let cache = temp.path().join("cache");
        std::fs::create_dir_all(root.join("_Assets")).unwrap();
        std::fs::write(root.join("Target.md"), "# Target").unwrap();
        std::fs::write(root.join("_Assets/Заметка.md"), "[[Target]] old").unwrap();
        let (vault, cold, stats) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        assert_eq!(stats.read, 2);
        assert_eq!(vault.backlinks("Target.md").len(), 1);
        save_complete(&cold, &vault, &cache).unwrap();
        assert!(cold.save(&root.join("cache")).is_err());
        let loaded = Snapshot::load(&cache, &root).unwrap();
        assert_eq!(loaded.vault().backlinks("Target.md").len(), 1);
        let (_, warm, stats) = reconcile(&root, Some(&loaded), false, &mut |_, _| Ok(())).unwrap();
        assert_eq!((stats.read, stats.reused), (0, 2));
        std::fs::write(root.join("_Assets/Заметка.md"), "[[Target]] updated source").unwrap();
        std::fs::write(root.join("New.md"), "[[Target]]").unwrap();
        let (vault, updated, stats) =
            reconcile(&root, Some(&warm), false, &mut |_, _| Ok(())).unwrap();
        assert_eq!((stats.read, stats.reused), (2, 1));
        assert_eq!(vault.backlinks("Target.md").len(), 2);
        std::fs::rename(root.join("New.md"), root.join("Moved.md")).unwrap();
        std::fs::remove_file(root.join("_Assets/Заметка.md")).unwrap();
        let (vault, mut moved, stats) =
            reconcile(&root, Some(&updated), false, &mut |_, _| Ok(())).unwrap();
        assert_eq!((stats.read, stats.reused), (1, 1));
        assert_eq!(vault.backlinks("Target.md")[0].path, "Moved.md");
        assert!(!moved.sources.contains_key("New.md"));
        moved.invalidate_paths(&["Moved.md".into()]);
        let (_, _, stats) = reconcile(&root, Some(&moved), false, &mut |_, _| Ok(())).unwrap();
        assert_eq!((stats.read, stats.reused), (1, 1));
        let (_, _, stats) = reconcile(&root, Some(&moved), true, &mut |_, _| Ok(())).unwrap();
        assert_eq!((stats.read, stats.reused), (2, 0));
    }

    // #2905: an incremental refresh keeps other notes' edges to a data file
    // and to its `.md` namesake.
    #[test]
    fn warm_refresh_keeps_data_file_and_md_namesake_backlinks() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("data.json"), "{}").unwrap();
        std::fs::write(root.join("data.json.md"), "# Data").unwrap();
        std::fs::write(root.join("a.md"), "[[data.json]]\n[[data.json.md]]").unwrap();
        std::fs::write(root.join("b.md"), "[[data.json.md]]\n[d](data.json)").unwrap();
        let (vault, cold, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        assert_eq!(vault.backlinks("data.json").len(), 2);
        assert_eq!(vault.backlinks("data.json.md").len(), 2);
        std::fs::write(root.join("a.md"), "[[data.json]] edited\n[[data.json.md]]").unwrap();
        let (vault, _, stats) = reconcile(&root, Some(&cold), false, &mut |_, _| Ok(())).unwrap();
        assert!(stats.graph_reused, "positive control: incremental refresh");
        assert_eq!(stats.affected.len(), 1);
        let paths = |target: &str| -> Vec<String> {
            vault
                .backlinks(target)
                .iter()
                .map(|b| b.path.clone())
                .collect()
        };
        assert_eq!(paths("data.json"), ["a.md", "b.md"]);
        assert_eq!(paths("data.json.md"), ["a.md", "b.md"]);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn coarse_mtime_with_precise_change_time_reuses_sources_and_detects_preserved_mtime_edits() {
        let temp = tempfile::tempdir().unwrap();
        if !crate::change_detection::native_ctime_changes(temp.path()) {
            return;
        }
        let path = temp.path().join("Coarse.md");
        std::fs::write(&path, "same length").unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_times(
            std::fs::FileTimes::new()
                .set_modified(UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000)),
        )
        .unwrap();
        drop(file);
        let cache = temp.path().join("external-cache");
        // Keep derived files outside the canonical root.
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let path_in_vault = root.join("Coarse.md");
        std::fs::rename(&path, &path_in_vault).unwrap();
        let stamp = SourceRevision::read(&path_in_vault).unwrap();
        assert_eq!(stamp.modified % 1_000_000_000, 0);
        assert_ne!(
            stamp.changed.rem_euclid(1_000_000_000),
            0,
            "precise native change time positive control"
        );
        let (vault, cold, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        save_provisional(&cold, &vault, &cache, Some("Coarse.md")).unwrap();
        let cold = Snapshot::load_checked(&cache, &root).unwrap();
        let (_, warm, stats) =
            reconcile_with_reader(&root, Some(&cold), false, &mut |_, _| Ok(()), &mut |_| {
                panic!("unchanged imported source must not be opened")
            })
            .unwrap();
        assert_eq!((stats.read, stats.reused), (0, 1));
        assert!(stats.graph_reused);
        assert_eq!(stats.reuse.coarse_mtime, 1);
        std::fs::write(&path_in_vault, "edit length").unwrap();
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&path_in_vault)
            .unwrap();
        file.set_times(
            std::fs::FileTimes::new()
                .set_modified(UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000)),
        )
        .unwrap();
        drop(file);
        let after = SourceRevision::read(&path_in_vault).unwrap();
        assert_eq!(
            (stamp.modified, stamp.size, stamp.inode),
            (after.modified, after.size, after.inode)
        );
        assert_ne!(
            stamp.changed, after.changed,
            "same-size preserved-mtime write positive control"
        );
        let (_, changed, stats) = reconcile(&root, Some(&warm), false, &mut |_, _| Ok(())).unwrap();
        assert_eq!((stats.read, stats.reused), (1, 0));
        assert_eq!(stats.reuse.changed_revision, 1);
        assert_eq!(stats.reuse.mismatch.modified, 0);
        assert_eq!(stats.reuse.mismatch.changed, 1);
        assert_eq!(changed.source("Coarse.md").as_deref(), Some("edit length"));
        let mut invalidated = changed.clone();
        invalidated.invalidate_paths(&["Coarse.md".into()]);
        let (_, _, dirty) =
            reconcile(&root, Some(&invalidated), false, &mut |_, _| Ok(())).unwrap();
        assert_eq!((dirty.read, dirty.reused), (1, 0));
        assert_eq!(dirty.reuse.invalidated_revision, 1);
        let (_, _, forced) = reconcile(&root, Some(&changed), true, &mut |_, _| Ok(())).unwrap();
        assert_eq!((forced.read, forced.reused), (1, 0));
        assert_eq!(forced.reuse.forced, 1);
        let replacement = temp.path().join("replacement");
        std::fs::write(&replacement, "swap length").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000)),
            )
            .unwrap();
        std::fs::rename(&replacement, &path_in_vault).unwrap();
        assert_ne!(
            after.inode,
            SourceRevision::read(&path_in_vault).unwrap().inode,
            "replacement inode positive control"
        );
        let (_, replaced, replacement_stats) =
            reconcile(&root, Some(&changed), false, &mut |_, _| Ok(())).unwrap();
        assert_eq!((replacement_stats.read, replacement_stats.reused), (1, 0));
        assert_eq!(replacement_stats.reuse.mismatch.modified, 0);
        assert_eq!(replacement_stats.reuse.mismatch.inode, 1);
        assert_eq!(replaced.source("Coarse.md").as_deref(), Some("swap length"));
    }

    #[test]
    fn genuinely_coarse_or_missing_revisions_do_not_reuse_sources() {
        let coarse = SourceRevision {
            size: 4,
            modified: 1_700_000_000_000_000_000,
            device: 1,
            inode: 2,
            changed: 1_700_000_000_000_000_000,
            content_hash: None,
        };
        let source = Source {
            stamp: Some(coarse.clone()),
            bytes: SharedBytes::from_vec(b"old!".to_vec()),
            title: None,
        };
        let mut diagnostics = ReuseDiagnostics::default();
        assert!(
            diagnostics.needs_read(Some(&coarse), Some(&source), false),
            "identical coarse metadata is not proof of identical bytes"
        );
        assert_eq!(diagnostics.imprecise_revision, 1);
        assert!(
            diagnostics.needs_read(None, Some(&source), false),
            "metadata errors cannot prove reuse"
        );
        assert_eq!(diagnostics.unavailable_metadata, 1);
        let mut precise_mtime = coarse.clone();
        precise_mtime.modified += 123;
        assert!(
            precise_mtime.is_precise(),
            "existing precise-mtime path remains supported on all platforms"
        );
        let mut precise_ctime = coarse;
        precise_ctime.changed += 123;
        assert_eq!(
            precise_ctime.is_precise(),
            cfg!(any(unix, windows)),
            "only a native change time can strengthen reuse"
        );
    }

    #[cfg(unix)]
    #[test]
    fn aged_native_revision_reuses_fingerprinted_source_but_new_checks_require_proof() {
        let saved = SourceRevision {
            size: 4,
            modified: 1_700_000_000_000_000_000,
            device: 1,
            inode: 2,
            changed: 1_700_000_000_000_000_123,
            content_hash: Some(crate::change_detection::digest(b"old!")),
        };
        let source = Source {
            stamp: Some(saved.clone()),
            bytes: SharedBytes::from_vec(b"old!".to_vec()),
            title: None,
        };
        // Deterministically model the same file aging out of the content-check
        // window: metadata is identical; the current native observation omits
        // its now-unnecessary fingerprint.
        let mut current = saved.clone();
        current.content_hash = None;
        let mut stats = ReuseDiagnostics::default();
        assert!(!stats.needs_read(Some(&current), Some(&source), false));
        assert_eq!(stats.changed_revision, 0);
        // A metadata-only old cache cannot supply proof when a current check
        // requires bytes, even if the stat keys still agree.
        let unverified = Source {
            stamp: Some(current.clone()),
            ..source.clone()
        };
        assert!(stats.needs_read(Some(&saved), Some(&unverified), false));
        current.content_hash = Some(crate::change_detection::digest(b"new!"));
        assert!(stats.needs_read(Some(&current), Some(&source), false));
        current = saved;
        current.changed += 1;
        current.content_hash = None;
        assert!(stats.needs_read(Some(&current), Some(&source), false));
        assert_eq!(stats.changed_revision, 3);
    }

    #[cfg(unix)]
    #[test]
    fn cold_read_crossing_native_ctime_window_keeps_stamp_and_relaunch_reuses_source() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        let cache = temp.path().join("cache");
        std::fs::create_dir(&root).unwrap();
        let path = root.join("source.md");
        std::fs::write(&path, "# Unchanged").unwrap();
        let metadata = SourceRevision::metadata(&path).unwrap();
        let changed = UNIX_EPOCH + std::time::Duration::from_nanos(metadata.changed as u64);
        let young = changed + std::time::Duration::from_millis(1999);
        let aged = changed + std::time::Duration::from_secs(2);
        let now = std::rc::Rc::new(std::cell::Cell::new(young));
        let clock = now.clone();
        crate::change_detection::with_native_ctime_clock(
            move || clock.get(),
            || {
                assert!(SourceRevision::read(&path).unwrap().content_hash.is_some());
                let (vault, cold, stats) =
                    reconcile_with_reader(&root, None, false, &mut |_, _| Ok(()), &mut |path| {
                        let bytes = std::fs::read(path)?;
                        now.set(aged);
                        Ok(bytes)
                    })
                    .unwrap();
                assert_eq!(stats.read, 1, "cold source read positive control");
                assert_eq!(stats.reuse.fingerprinted, 1, "before was inside the window");
                assert!(
                    SourceRevision::read(&path).unwrap().content_hash.is_none(),
                    "after crossed the window without any file edit"
                );
                assert_eq!(SourceRevision::metadata(&path).unwrap(), metadata);
                assert!(
                    cold.source_revision("source.md").is_some(),
                    "elapsed time must not invalidate a verified cold read"
                );
                assert!(
                    cold.source_revision("source.md")
                        .unwrap()
                        .content_hash
                        .is_some(),
                    "retain the fingerprint tied to the source bytes"
                );
                save_complete(&cold, &vault, &cache).unwrap();
                let saved = Snapshot::load_checked(&cache, &root).unwrap();
                let (_, _, stats) = reconcile_with_reader(
                    &root,
                    Some(&saved),
                    false,
                    &mut |_, _| Ok(()),
                    &mut |_| panic!("unchanged persisted source must not be re-read"),
                )
                .unwrap();
                assert_eq!((stats.read, stats.reused), (0, 1));
                assert_eq!(stats.reuse.invalidated_revision, 0);
                assert!(stats.graph_reused);
            },
        );
    }

    #[cfg(unix)]
    #[test]
    fn primary_and_source_bank_reads_crossing_native_ctime_window_keep_stamps() {
        fn crossing_window<T>(path: &Path, run: impl FnOnce() -> T) -> T {
            let metadata = SourceRevision::metadata(path).unwrap();
            let changed = UNIX_EPOCH + std::time::Duration::from_nanos(metadata.changed as u64);
            let mut first = true;
            crate::change_detection::with_native_ctime_clock(
                move || {
                    let age = if first { 1999 } else { 2000 };
                    first = false;
                    changed + std::time::Duration::from_millis(age)
                },
                run,
            )
        }
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        let cache = temp.path().join("cache");
        std::fs::create_dir(&root).unwrap();
        let path = root.join("source.md");
        std::fs::write(&path, "# Unchanged").unwrap();
        crossing_window(&path, || remember_primary(&cache, &root, "source.md")).unwrap();
        let (_, primary) = latest_primary(&cache, &root.canonicalize().unwrap()).unwrap();
        assert!(primary.stamp.unwrap().content_hash.is_some());

        let (vault, cold, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        save_complete(&cold, &vault, &cache).unwrap();
        crossing_window(&cache.join(SNAPSHOT_FILE), || {
            let loaded = Snapshot::load_checked(&cache, &root).unwrap();
            assert!(
                loaded.is_persisted_in(&cache),
                "stable bank retains its persisted identity"
            );
            assert!(loaded.persisted.is_some());
        });
    }

    #[test]
    fn verified_source_read_requires_every_observed_fingerprint_to_match_bytes() {
        let before = SourceRevision {
            size: 4,
            modified: 1_700_000_000_000_000_123,
            device: 1,
            inode: 2,
            changed: 1_700_000_000_000_000_123,
            content_hash: Some(crate::change_detection::digest(b"old!")),
        };
        let mut after = before.clone();
        after.content_hash = None;
        assert!(after
            .clone()
            .verified_after_read(&before, b"old!")
            .is_some());
        assert!(
            after
                .clone()
                .verified_after_read(&before, b"new!")
                .is_none(),
            "aging out must not discard the earlier fingerprint's byte check"
        );
        assert!(
            before
                .clone()
                .verified_after_read(&after, b"new!")
                .is_none(),
            "a later fingerprint must also match the read bytes"
        );
        after.content_hash = Some(crate::change_detection::digest(b"new!"));
        for bytes in [b"old!", b"new!"] {
            assert!(
                after.clone().verified_after_read(&before, bytes).is_none(),
                "a same-stat edit during the read never supplies a stable stamp"
            );
        }
        after = before.clone();
        after.changed += 1;
        assert!(
            after.verified_after_read(&before, b"old!").is_none(),
            "unchanged bytes do not hide a metadata race"
        );
    }

    /// #3761 review: a source bank header can extend past the first 64 KiB, so a
    /// changed generation between the sampled edges must still change the
    /// identity when native metadata, both edges and the header CRC32 collide.
    #[test]
    fn cache_revision_covers_a_bank_generation_between_the_sampled_edges() {
        let temp = tempfile::tempdir().unwrap();
        const PAD: usize = 96;
        let aliases: BTreeMap<String, Vec<String>> = (0..6_000)
            .map(|n| (format!("notes/{n:08}.md"), vec![format!("Alias {n}")]))
            .collect();
        let header = |generation: char| {
            serde_json::to_vec(&serde_json::json!({
                "schema": SCHEMA,
                "id": "bank",
                "aliases": aliases,
                "pad": "x".repeat(PAD),
                "search_generation": generation.to_string().repeat(64),
            }))
            .unwrap()
        };
        let first = header('a');
        let mut second = header('b');
        // Forge a genuine CRC32 collision: for equal lengths CRC32 is affine over
        // GF(2), so toggling pad bytes between 'x' and 'z' (one bit each) spans
        // the 32-bit difference. Solve with an XOR basis over the toggles.
        let pad = second.windows(PAD).position(|w| w == [b'x'; PAD]).unwrap();
        let base = crc32fast::hash(&second);
        let mut basis = [None::<(u32, u128)>; 32];
        for toggle in 0..PAD {
            let mut probe = second.clone();
            probe[pad + toggle] ^= b'x' ^ b'z';
            let (mut vector, mut combination) = (crc32fast::hash(&probe) ^ base, 1u128 << toggle);
            for bit in (0..32).rev() {
                if vector >> bit & 1 == 1 {
                    match basis[bit] {
                        Some((row, rows)) => {
                            (vector, combination) = (vector ^ row, combination ^ rows)
                        }
                        None => {
                            basis[bit] = Some((vector, combination));
                            break;
                        }
                    }
                }
            }
        }
        let (mut difference, mut toggles) = (crc32fast::hash(&first) ^ base, 0u128);
        for bit in (0..32).rev() {
            if difference >> bit & 1 == 1 {
                let (row, rows) = basis[bit].expect("pad toggles span every CRC32 bit");
                (difference, toggles) = (difference ^ row, toggles ^ rows);
            }
        }
        for toggle in (0..PAD).filter(|toggle| toggles >> toggle & 1 == 1) {
            second[pad + toggle] ^= b'x' ^ b'z';
        }
        assert_eq!(first.len(), second.len());
        assert_eq!(
            crc32fast::hash(&first),
            crc32fast::hash(&second),
            "CRC32 collision"
        );
        // Two honest, valid v2 banks: each prefix carries its own computed CRC.
        let bank = |header: &[u8]| {
            let size = (binary::PREFIX_LEN + header.len() + 200 * 1024) as u64;
            let mut bytes = binary::SNAPSHOT_MAGIC.to_vec();
            bytes.extend_from_slice(&binary::SNAPSHOT_FORMAT_VERSION.to_le_bytes());
            bytes.extend_from_slice(&size.to_le_bytes());
            bytes.extend_from_slice(&[0; 8]);
            bytes.extend_from_slice(&(header.len() as u32).to_le_bytes());
            let crc = binary::compute_header_crc(&bytes[0..20], &bytes[28..32], header);
            bytes[20..24].copy_from_slice(&crc.to_le_bytes());
            bytes.extend_from_slice(header);
            bytes.extend(std::iter::repeat_n(b'p', 200 * 1024));
            bytes
        };
        let (old, new) = (bank(&first), bank(&second));
        assert_eq!(old.len(), new.len());
        assert_eq!(old[20..24], new[20..24], "equal computed header CRCs");
        let edge = crate::change_detection::EDGE_BYTES as usize;
        let at = old.windows(64).position(|w| w == [b'a'; 64]).unwrap();
        assert!(
            at > edge && at < old.len() - edge,
            "generation between the edges"
        );
        let (old_path, new_path) = (temp.path().join("old.bin"), temp.path().join("new.bin"));
        std::fs::write(&old_path, &old).unwrap();
        std::fs::write(&new_path, &new).unwrap();
        for (path, generation) in [(&old_path, "a"), (&new_path, "b")] {
            assert_eq!(
                Snapshot::read_search_generation_hint(path).unwrap(),
                Some(generation.repeat(64)),
                "positive control: both are valid v2 source banks"
            );
        }
        let size = old.len() as u64;
        let edges = |path: &Path| {
            let mut file = crate::change_detection::open_regular(path).unwrap();
            crate::change_detection::hash_edges(&mut file, size).unwrap()
        };
        assert_eq!(
            edges(&old_path),
            edges(&new_path),
            "positive control: the sampled edges alone collide"
        );
        // Identical native metadata, as on a cache volume without reliable identity.
        let metadata = SourceRevision::metadata(&old_path).unwrap();
        let revision = |path: &Path| CacheFileRevision {
            metadata: metadata.clone(),
            content: CacheFileRevision::fingerprint(path, size).unwrap(),
        };
        assert_ne!(revision(&old_path), revision(&new_path));
        assert_eq!(revision(&old_path), revision(&old_path));
        // Any other file keeps the edge fingerprint alone.
        let json = temp.path().join("hint.json");
        std::fs::write(&json, &old[8..]).unwrap();
        let mut file = crate::change_detection::open_regular(&json).unwrap();
        assert_eq!(
            CacheFileRevision::fingerprint(&json, size - 8).unwrap(),
            crate::change_detection::hash_edges(&mut file, size - 8).unwrap()
        );
        // The guarded handle never follows a symlink or waits on a FIFO.
        #[cfg(unix)]
        {
            let link = temp.path().join("link.bin");
            std::os::unix::fs::symlink(&old_path, &link).unwrap();
            assert!(CacheFileRevision::fingerprint(&link, size).is_err());
        }
        #[cfg(target_os = "linux")]
        {
            let fifo = temp.path().join("fifo.bin");
            rustix::fs::mknodat(
                rustix::fs::CWD,
                &fifo,
                rustix::fs::FileType::Fifo,
                rustix::fs::Mode::from_raw_mode(0o600),
                0,
            )
            .unwrap();
            assert!(CacheFileRevision::fingerprint(&fifo, size).is_err());
        }
    }

    /// #3761 paired A/B of the warm "Checking notes" policy on one 8,000-note
    /// (~125 MiB) vault: content verification of every note, as on macOS before
    /// local APFS joined the known filesystems, against the known-local stat-only
    /// policy. Thread-scoped hooks need the sequential checker:
    /// `cargo test -p okilum-core --lib warm_check_policy_profile -- --ignored --nocapture`
    #[test]
    #[ignore = "profile"]
    fn warm_check_policy_profile() {
        let temp = tempfile::tempdir().unwrap();
        let body = "ordinary source text with [[links]] and words ".repeat(340);
        for n in 0..8_000 {
            let folder = temp.path().join(format!("area-{}", n % 40));
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(
                folder.join(format!("note-{n}.md")),
                format!("# Note {n}\n{body}\n"),
            )
            .unwrap();
        }
        let aged = || std::time::SystemTime::now() + std::time::Duration::from_secs(10);
        let warm = |previous: Option<&Snapshot>| {
            reconcile(temp.path(), previous, false, &mut |_, _| Ok(())).unwrap()
        };
        let verified = crate::change_detection::with_content_checks(|| warm(None).1);
        let native = crate::change_detection::with_native_ctime_clock(aged, || warm(None).1);
        for sample in 0..5 {
            for (policy, snapshot) in [("verify_all", &verified), ("known_local", &native)] {
                let started = std::time::Instant::now();
                let stats = if policy == "verify_all" {
                    crate::change_detection::with_content_checks(|| warm(Some(snapshot)).2)
                } else {
                    crate::change_detection::with_native_ctime_clock(aged, || {
                        warm(Some(snapshot)).2
                    })
                };
                diagnostic_error!(
                    "CHECK_POLICY_PROFILE sample={sample} policy={policy} notes=8000 elapsed_ms={:.3} read={} reused={} fingerprinted={} fingerprint_bytes={}",
                    started.elapsed().as_secs_f64() * 1000.,
                    stats.read,
                    stats.reused,
                    stats.reuse.fingerprinted,
                    stats.reuse.fingerprint_bytes
                );
                assert_eq!((stats.read, stats.reused), (0, 8_000));
                let expected = if policy == "verify_all" { 8_000 } else { 0 };
                assert_eq!(stats.reuse.fingerprinted, expected);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn content_fallback_detects_identical_stat_edits_and_reuses_unchanged_sources() {
        crate::change_detection::with_content_checks(|| {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("source.md");
            std::fs::write(&path, "[[Old]]").unwrap();
            std::fs::write(temp.path().join("New.md"), "target").unwrap();
            let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
            let cheap = SourceRevision::metadata(&path).unwrap();
            let (_, cold, _) = reconcile(temp.path(), None, false, &mut |_, _| Ok(())).unwrap();
            let (_, warm, stats) =
                reconcile(temp.path(), Some(&cold), false, &mut |_, _| Ok(())).unwrap();
            assert_eq!((stats.read, stats.reused), (0, 2));
            assert_eq!(stats.reuse.fingerprinted, 2);
            assert_eq!(stats.reuse.fingerprint_bytes, 13);
            std::fs::write(&path, "[[New]]").unwrap();
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(mtime)
                .unwrap();
            assert_eq!(
                cheap,
                SourceRevision::metadata(&path).unwrap(),
                "positive control: size, mtime, ctime and identity all collide"
            );
            let (vault, updated, stats) =
                reconcile(temp.path(), Some(&warm), false, &mut |_, _| Ok(())).unwrap();
            assert_eq!((stats.read, stats.reused), (1, 1));
            assert_eq!(updated.source("source.md").as_deref(), Some("[[New]]"));
            assert_eq!(vault.backlinks("New.md").len(), 1);
            // Old caches without a fingerprint must revalidate, never authorize reuse.
            let mut old_cache = updated.clone();
            old_cache
                .sources
                .get_mut("source.md")
                .unwrap()
                .stamp
                .as_mut()
                .unwrap()
                .content_hash = None;
            let (_, _, stats) =
                reconcile(temp.path(), Some(&old_cache), false, &mut |_, _| Ok(())).unwrap();
            assert_eq!((stats.read, stats.reused), (1, 1));
            // A same-stat write racing the source read cannot stamp stale bytes
            // with a fingerprint belonging to the later source.
            let (_, raced, _) = reconcile_with_reader(
                temp.path(),
                Some(&updated),
                true,
                &mut |_, _| Ok(()),
                &mut |read_path| {
                    let bytes = std::fs::read(read_path)?;
                    if read_path == path {
                        std::fs::write(read_path, "[[Old]]")?;
                        std::fs::File::options()
                            .write(true)
                            .open(read_path)?
                            .set_modified(mtime)?;
                    }
                    Ok(bytes)
                },
            )
            .unwrap();
            assert!(raced.source_revision("source.md").is_none());
        });
    }

    #[test]
    fn corrupt_foreign_and_partial_snapshots_are_not_used() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        let cache = temp.path().join("cache");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("One.md"), "one").unwrap();
        let (mut vault, snapshot, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        save_complete(&snapshot, &vault, &cache).unwrap();
        assert!(Snapshot::load(&cache, &root).is_some());
        assert!(Snapshot::load(&cache, temp.path()).is_none());
        vault.inventory_complete = false;
        assert!(save_complete(&snapshot, &vault, &cache).is_err());
        std::fs::write(cache.join(SNAPSHOT_FILE), b"broken").unwrap();
        assert!(Snapshot::load(&cache, &root).is_none());
        let mut bad = snapshot;
        bad.entries[0].path = "../outside.md".into();
        bad.save(&cache).unwrap();
        assert!(Snapshot::load(&cache, &root).is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "manual imported-mtime warm reconcile with real filesystem latency"]
    fn imported_mtime_warm_reconcile_profile() {
        fn phase(name: &'static std::ffi::CStr) {
            #[link(name = "dl")]
            unsafe extern "C" {
                fn dlsym(
                    handle: *mut std::ffi::c_void,
                    name: *const std::ffi::c_char,
                ) -> *mut std::ffi::c_void;
            }
            unsafe {
                let symbol = dlsym(std::ptr::null_mut(), c"okilum_slow_fs_phase".as_ptr());
                assert!(!symbol.is_null(), "run with slow-vault-fs preload");
                let set: unsafe extern "C" fn(*const std::ffi::c_char) =
                    std::mem::transmute(symbol);
                set(name.as_ptr());
            }
        }
        let temp = tempfile::Builder::new()
            .prefix("okilum-coarse-reconcile-")
            .tempdir()
            .unwrap();
        let root = temp.path().join("vault");
        let cache = temp.path().join("cache");
        std::fs::create_dir(&root).unwrap();
        let imported = UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        for n in 0..5092 {
            let path = root.join(format!("Note {n}.md"));
            std::fs::write(
                &path,
                format!(
                    "# Note {n}\n\n[[Note {}]]\n\n{}",
                    (n + 1) % 5092,
                    "A synced source paragraph.\n\n".repeat(350)
                ),
            )
            .unwrap();
            if n >= 66 {
                std::fs::File::options()
                    .write(true)
                    .open(path)
                    .unwrap()
                    .set_times(std::fs::FileTimes::new().set_modified(imported))
                    .unwrap();
            }
        }
        let (vault, cold, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        save_provisional(&cold, &vault, &cache, Some("Note 0.md")).unwrap();
        let saved = Snapshot::load_checked(&cache, &root).unwrap();
        assert_eq!(
            saved
                .sources
                .values()
                .filter(|source| source
                    .stamp
                    .as_ref()
                    .is_some_and(|stamp| stamp.modified.is_multiple_of(1_000_000_000)))
                .count(),
            5026,
            "imported mtime positive control"
        );
        let metadata_us: u64 = std::env::var("OKILUM_SLOW_FS_METADATA_US")
            .unwrap()
            .parse()
            .unwrap();
        let read_ms: u64 = std::env::var("OKILUM_SLOW_FS_MS").unwrap().parse().unwrap();
        phase(c"positive_control");
        let start = std::time::Instant::now();
        SourceRevision::read(&root.join("Note 0.md")).unwrap();
        assert!(start.elapsed() >= std::time::Duration::from_micros(metadata_us));
        let start = std::time::Instant::now();
        assert!(std::fs::read_to_string(root.join("Note 0.md"))
            .unwrap()
            .contains("# Note 0"));
        assert!(start.elapsed() >= std::time::Duration::from_millis(read_ms));
        phase(c"setup");
        let samples = std::env::var("OKILUM_CLOUD_PROFILE_SAMPLES")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(2);
        for sample in 0..samples {
            let mut graph = false;
            let start = std::time::Instant::now();
            phase(c"warm_reconcile");
            let (warm_vault, _, stats) = reconcile(&root, Some(&saved), false, &mut |name, _| {
                graph |= name == "Preparing backlinks";
                Ok(())
            })
            .unwrap();
            let ms = start.elapsed().as_secs_f64() * 1000.;
            phase(c"setup");
            assert_eq!(stats.read + stats.reused, 5092);
            assert_eq!((stats.read, stats.reused), (0, 5092));
            assert_eq!(stats.reuse.coarse_mtime, 5026);
            assert!(stats.graph_reused);
            assert_eq!(
                warm_vault.backlinks("Note 0.md").len(),
                1,
                "reused graph positive control"
            );
            diagnostic_error!(
                "IMPORTED_MTIME_PROFILE sample={sample} notes=5092 read={} reused={} graph_built={graph} reconcile_ms={ms:.2}; source opens/reads {read_ms}ms, metadata {metadata_us}us, actual filesystem injection; cache load/persist and search excluded, native Mac NOT_RUN",
                stats.read, stats.reused
            );
        }
        // A second process cannot reuse any parent memory. Each launch reloads
        // the persisted source bank and publishes its next cache for the next one.
        for launch in 1..=2 {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "vault::warm::tests::imported_mtime_relaunch_child",
                    "--exact",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("OKILUM_RELAUNCH_FIXTURE", temp.path())
                .env("OKILUM_RELAUNCH_SAMPLE", launch.to_string())
                .status()
                .unwrap();
            assert!(status.success(), "fresh-process warm launch {launch}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "child of the manual imported-mtime relaunch probe"]
    fn imported_mtime_relaunch_child() {
        let fixture = PathBuf::from(
            std::env::var_os("OKILUM_RELAUNCH_FIXTURE")
                .expect("run imported_mtime_warm_reconcile_profile"),
        );
        let launch = std::env::var("OKILUM_RELAUNCH_SAMPLE").unwrap();
        let root = fixture.join("vault");
        let cache = fixture.join("cache");
        let start = std::time::Instant::now();
        let startup = StartupSnapshot::load(&cache, &root).unwrap();
        assert_eq!(startup.vault().notes.len(), 5092);
        assert!(startup.source("Note 0.md").unwrap().contains("# Note 0"));
        let saved = Snapshot::load_checked(&cache, &root).unwrap();
        let cache_load_ms = start.elapsed().as_secs_f64() * 1000.;
        #[link(name = "dl")]
        unsafe extern "C" {
            fn dlsym(
                handle: *mut std::ffi::c_void,
                name: *const std::ffi::c_char,
            ) -> *mut std::ffi::c_void;
        }
        let set: unsafe extern "C" fn(*const std::ffi::c_char) = unsafe {
            let symbol = dlsym(std::ptr::null_mut(), c"okilum_slow_fs_phase".as_ptr());
            assert!(!symbol.is_null(), "inherited preload positive control");
            std::mem::transmute(symbol)
        };
        unsafe {
            set(c"warm_reconcile".as_ptr());
        }
        let start = std::time::Instant::now();
        let (vault, snapshot, stats) =
            reconcile_with_reader(&root, Some(&saved), false, &mut |_, _| Ok(()), &mut |_| {
                panic!("fresh-process unchanged source must not be opened")
            })
            .unwrap();
        let reconcile_ms = start.elapsed().as_secs_f64() * 1000.;
        unsafe {
            set(c"setup".as_ptr());
        }
        assert_eq!((stats.read, stats.reused), (0, 5092));
        assert_eq!(stats.reuse.coarse_mtime, 5026);
        assert!(stats.graph_reused);
        assert_eq!(vault.backlinks("Note 0.md").len(), 1);
        let start = std::time::Instant::now();
        save_provisional(&snapshot, &vault, &cache, Some("Note 0.md")).unwrap();
        let persist_ms = start.elapsed().as_secs_f64() * 1000.;
        diagnostic_error!(
            "IMPORTED_MTIME_RELAUNCH launch={launch} read={} reused={} graph_reused={} cache_load_ms={cache_load_ms:.2} reconcile_ms={reconcile_ms:.2} persist_ms={persist_ms:.2}; fresh process, actual syscall delay inherited, no canonical source writes, search/native GUI excluded",
            stats.read, stats.reused, stats.graph_reused
        );
    }

    #[test]
    #[ignore = "manual same-host cold/warm benchmark with 5000 notes"]
    fn benchmark_5000_notes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        let cache = temp.path().join("cache");
        std::fs::create_dir_all(&root).unwrap();
        for i in 0..5000 {
            std::fs::write(
                root.join(format!("Note {i}.md")),
                format!(
                    "# Note {i}\n\n[[Note {}]]\n{}",
                    (i + 1) % 5000,
                    "A paragraph of text. ".repeat(100)
                ),
            )
            .unwrap();
        }
        let mut cold_times = Vec::new();
        let mut warm_times = Vec::new();
        for _ in 0..5 {
            let start = std::time::Instant::now();
            let (vault, cold, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
            cold_times.push(start.elapsed().as_millis());
            save_complete(&cold, &vault, &cache).unwrap();
            let start = std::time::Instant::now();
            let saved = Snapshot::load(&cache, &root).unwrap();
            let published = saved.vault();
            let publish_ms = start.elapsed().as_millis();
            let (_, _, stats) = reconcile(&root, Some(&saved), false, &mut |_, _| Ok(())).unwrap();
            warm_times.push(start.elapsed().as_millis());
            assert_eq!(published.notes.len(), 5000);
            assert_eq!((stats.read, stats.reused), (0, 5000));
            diagnostic_println!(
                "warm publish {publish_ms}ms; warm sources read {}, reused {}",
                stats.read,
                stats.reused
            );
        }
        cold_times.sort();
        warm_times.sort();
        diagnostic_println!(
            "5000 notes, inventory+graph (search excluded), same-process OS-warm files: cold {cold_times:?}ms p50={}ms; snapshot-load+reconcile warm {warm_times:?}ms p50={}ms",
            cold_times[2], warm_times[2]
        );
    }
    #[test]
    fn warm_small_changes_match_full_graph_including_topology_and_unreadable_sources() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        let cache = fixture.path().join("cache");
        std::fs::create_dir_all(root.join("folder")).unwrap();
        for (path, text) in [
            (
                "a.md",
                "[[missing]] [[target]] [Target](target.md) ![[folder/target]]",
            ),
            ("b.md", "---\nlink: '[[target]]'\n---\n[[target]]"),
            ("target.md", "# Target"),
            ("folder/target.md", "# Duplicate"),
        ] {
            std::fs::write(root.join(path), text).unwrap();
        }
        let (vault, snapshot, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        save_complete(&snapshot, &vault, &cache).unwrap();
        let mut previous = Snapshot::load_checked(&cache, &root).unwrap();
        for step in 0..5 {
            match step {
                0 => std::fs::write(root.join("b.md"), "[[a]] changed").unwrap(),
                1 => std::fs::write(root.join("missing.md"), "[[a]]").unwrap(),
                2 => std::fs::remove_file(root.join("target.md")).unwrap(),
                3 => {} // existing readable source becomes inaccessible
                4 => {} // and recovers on the next persisted launch
                _ => unreachable!(),
            }
            if step == 3 {
                previous.invalidate_paths(&["a.md".into()]);
            }
            let read = |path: &Path| {
                if step == 3 && path.ends_with("a.md") {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "injected denied",
                    ))
                } else {
                    read_source(path).map(String::into_bytes)
                }
            };
            let (vault, updated, stats) = reconcile_with_reader(
                &root,
                Some(&previous),
                false,
                &mut |_, _| Ok(()),
                &mut |path| read(path),
            )
            .unwrap();
            let (full, _, _) =
                reconcile_with_reader(&root, None, true, &mut |_, _| Ok(()), &mut |path| {
                    read(path)
                })
                .unwrap();
            assert!(stats.graph_reused, "step {step}");
            assert_eq!(
                serde_json::to_value(&vault.backlink_map).unwrap(),
                serde_json::to_value(&full.backlink_map).unwrap(),
                "step {step}"
            );
            save_provisional(&updated, &vault, &cache, Some("b.md")).unwrap();
            previous = Snapshot::load_checked(&cache, &root).unwrap();
        }
        // Invalidated metadata with identical bytes needs no graph/search update.
        previous.invalidate_paths(&["b.md".into()]);
        let (_, _, stats) = reconcile(&root, Some(&previous), false, &mut |_, _| Ok(())).unwrap();
        assert_eq!(stats.read, 1);
        assert!(stats.graph_reused);
        assert!(stats.affected.is_empty());
        let (_, _, forced) = reconcile(&root, Some(&previous), true, &mut |_, _| Ok(())).unwrap();
        assert!(!forced.graph_reused);
    }

    #[test]
    fn replay_of_a_small_share_of_a_large_vault_keeps_the_graph() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        let cache = fixture.path().join("cache");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("hub.md"), "# Hub").unwrap();
        std::fs::write(root.join("referrer.md"), "[[added-0]]").unwrap();
        for index in 0..1600 {
            std::fs::write(root.join(format!("note-{index}.md")), "# Stable").unwrap();
        }
        let (vault, snapshot, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        assert!(vault.backlinks("hub.md").is_empty());
        save_complete(&snapshot, &vault, &cache).unwrap();
        let mut previous = Snapshot::load_checked(&cache, &root).unwrap();
        let mut changed = Vec::new();
        for index in 0..49 {
            let path = format!("note-{index}.md");
            std::fs::write(root.join(&path), "[[hub]]").unwrap();
            changed.push(path);
        }
        for index in 0..16 {
            let path = format!("added-{index}.md");
            std::fs::write(root.join(&path), "[[hub]]").unwrap();
            changed.push(path);
        }
        previous.invalidate_paths(&changed);

        let (vault, _, stats) =
            reconcile(&root, Some(&previous), false, &mut |_, _| Ok(())).unwrap();
        assert_eq!((stats.read, stats.reused), (65, 1553));
        assert!(
            stats.graph_reused,
            "a small batch of distinct paths should reuse the saved graph"
        );
        assert_eq!(stats.graph_refresh.changed_paths, 65);
        assert_eq!(stats.affected.len(), 66, "include the existing referrer");
        assert_eq!(vault.backlinks("hub.md").len(), 65);
        assert_eq!(vault.backlinks("added-0.md").len(), 1);
        let (full, _, _) = reconcile(&root, None, true, &mut |_, _| Ok(())).unwrap();
        assert_eq!(vault.backlink_map, full.backlink_map);
    }

    #[test]
    fn priority_schedules_current_folder_links_and_recent_before_rest_without_reordering_inventory()
    {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir_all(root.join("z")).unwrap();
        std::fs::create_dir_all(root.join("f")).unwrap();
        let mut preferred = std::collections::BTreeSet::from([
            "z/current.md".to_string(),
            "link.md".into(),
            "recent.md".into(),
        ]);
        for n in 0..5 {
            preferred.insert(format!("f/n{n}.md"));
        }
        for path in preferred
            .iter()
            .cloned()
            .chain((0..10).map(|n| format!("other{n}.md")))
        {
            std::fs::write(root.join(path), "# Source\n\n[[link]]").unwrap();
        }
        let (send, receive) = std::sync::mpsc::channel();
        let gate = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let read_gate = gate.clone();
        let work_root = root.canonicalize().unwrap();
        let (ready, started) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut ready = Some(ready);
            reconcile_parallel_prioritized_with_reader(
                &work_root,
                None,
                false,
                &[
                    "z/current.md".into(),
                    "f/".into(),
                    "link.md".into(),
                    "recent.md".into(),
                ],
                &mut |phase, _| {
                    if phase == "Checking notes" {
                        if let Some(ready) = ready.take() {
                            ready.send(()).unwrap();
                        }
                    }
                    Ok(())
                },
                &|path| {
                    send.send(note_path(path.strip_prefix(&work_root).unwrap()))
                        .unwrap();
                    let (lock, signal) = &*read_gate;
                    let mut released = lock.lock().unwrap();
                    while !*released {
                        released = signal.wait(released).unwrap();
                    }
                    std::fs::read(path)
                },
                (|_: &Vault| Ok(()), None),
            )
        });
        started.recv().expect("priority source workers started");
        let first: Result<std::collections::BTreeSet<_>, _> = (0..SOURCE_READ_WORKERS)
            .map(|_| receive.recv_timeout(std::time::Duration::from_secs(5)))
            .collect();
        // Release/join before assertions, including a failed read deadline, so
        // no blocked reader outlives the fixture or hangs a later test.
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        let (vault, snapshot, _) = worker.join().unwrap().unwrap();
        let first = first.expect("priority first-wave source reads completed");
        assert_eq!(
            first, preferred,
            "all first-wave workers take priority paths; positive control includes rest notes"
        );
        let (serial, full, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        assert_eq!(
            vault
                .notes
                .iter()
                .map(|note| &note.path)
                .collect::<Vec<_>>(),
            serial
                .notes
                .iter()
                .map(|note| &note.path)
                .collect::<Vec<_>>()
        );
        assert_eq!(snapshot.sources().unwrap(), full.sources().unwrap());
        assert_eq!(
            serde_json::to_value(vault.backlink_map).unwrap(),
            serde_json::to_value(serial.backlink_map).unwrap()
        );
    }

    /// #652: only a snapshot proven identical to the bank file skips the write.
    #[test]
    fn unchanged_reconcile_keeps_identity_only_for_untouched_persisted_bank() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        let cache = temp.path().join("cache");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.md"), "# A\n[[b]]").unwrap();
        std::fs::write(root.join("b.md"), "# B").unwrap();
        let checkpoint = &mut |_: &str, _| Ok(());
        let (vault, cold, _) = reconcile(&root, None, false, checkpoint).unwrap();
        assert!(
            !cold.is_persisted_in(&cache),
            "fresh reconcile is never persisted"
        );
        save_provisional(&cold, &vault, &cache, Some("a.md")).unwrap();

        let loaded = Snapshot::load_checked(&cache, &root).unwrap();
        assert!(loaded.is_persisted_in(&cache));
        let (_, warm, stats) = reconcile(&root, Some(&loaded), false, checkpoint).unwrap();
        assert_eq!((stats.read, stats.reused), (0, 2));
        assert_eq!(warm.id, cold.id);
        assert!(warm.is_persisted_in(&cache));
        assert!(!warm.is_persisted_in(&temp.path().join("other")));
        let mut renamed = warm.clone();
        renamed.id = uuid::Uuid::new_v4().to_string();
        assert!(
            !renamed.is_persisted_in(&cache),
            "a changed public snapshot identity must be persisted"
        );
        let mut regenerated = warm.clone();
        regenerated.search_generation = Some("a".repeat(64));
        assert!(
            !regenerated.is_persisted_in(&cache),
            "new generation is saved"
        );

        // Invalidated revisions and a replaced bank are never assumed persisted.
        let mut invalidated = Snapshot::load_checked(&cache, &root).unwrap();
        invalidated.invalidate_paths(&["a.md".into()]);
        let (_, reread, stats) = reconcile(&root, Some(&invalidated), false, checkpoint).unwrap();
        assert_eq!(stats.read, 1, "invalidation positive control");
        assert_ne!(reread.id, cold.id);
        assert!(!reread.is_persisted_in(&cache));
        std::thread::sleep(std::time::Duration::from_millis(20));
        cold.save(&cache).unwrap();
        assert!(!warm.is_persisted_in(&cache), "rewritten bank file");

        // A changed note gets a new identity and is saved.
        std::fs::write(root.join("b.md"), "# B changed").unwrap();
        let loaded = Snapshot::load_checked(&cache, &root).unwrap();
        let (vault, changed, _) = reconcile(&root, Some(&loaded), false, checkpoint).unwrap();
        assert_ne!(changed.id, cold.id);
        assert!(!changed.is_persisted_in(&cache));
        save_provisional(&changed, &vault, &cache, Some("a.md")).unwrap();
        let saved = Snapshot::load_checked(&cache, &root).unwrap();
        assert_eq!(saved.id, changed.id);
        assert_eq!(saved.source("b.md").as_deref(), Some("# B changed"));

        // A bank completed by an incremental delta differs from its file.
        let state = incremental::State::new(vault, saved);
        assert!(!state.snapshot.is_persisted_in(&cache));
        state.persist_delta(&cache).unwrap();
        let with_delta = Snapshot::load_checked(&cache, &root).unwrap();
        assert!(!with_delta.is_persisted_in(&cache));
        let (_, after_delta, _) = reconcile(&root, Some(&with_delta), false, checkpoint).unwrap();
        assert_ne!(
            after_delta.id, changed.id,
            "delta-applied bank is rewritten"
        );
    }

    #[test]
    fn persisted_titles_invalidate_on_h1_and_frontmatter_title_edits() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        let cache = temp.path().join("cache");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("h1.md"), "# Initial H1\n\nbody").unwrap();
        std::fs::write(
            root.join("fm.md"),
            "---\ntitle: Initial Frontmatter\n---\n\nbody without heading",
        )
        .unwrap();
        std::fs::write(root.join("plain.md"), "just body").unwrap();
        std::fs::write(root.join("stable.md"), "# Unchanged Title\n\nbody").unwrap();

        let (vault, cold, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        assert_eq!(cold.display_title("h1.md"), Some("Initial H1"));
        assert_eq!(cold.display_title("fm.md"), Some("Initial Frontmatter"));
        assert_eq!(cold.display_title("plain.md"), None);
        assert_eq!(cold.display_title("stable.md"), Some("Unchanged Title"));
        let titles = cold.display_titles(&vault.notes);
        assert_eq!(titles["h1.md"], "Initial H1");
        assert_eq!(titles["fm.md"], "Initial Frontmatter");
        assert_eq!(titles["plain.md"], "plain");
        assert_eq!(titles["stable.md"], "Unchanged Title");
        save_provisional(&cold, &vault, &cache, Some("h1.md")).unwrap();

        // Unchanged reload preserves persisted titles without rereading sources.
        let reloaded = Snapshot::load_checked(&cache, &root).unwrap();
        assert_eq!(reloaded.display_title("h1.md"), Some("Initial H1"));
        assert_eq!(reloaded.display_title("fm.md"), Some("Initial Frontmatter"));
        assert_eq!(reloaded.display_title("plain.md"), None);
        assert_eq!(reloaded.display_title("stable.md"), Some("Unchanged Title"));

        // Edit H1 and frontmatter `title:`; leave `stable.md` untouched.
        std::fs::write(root.join("h1.md"), "# Updated H1\n\nbody").unwrap();
        std::fs::write(
            root.join("fm.md"),
            "---\ntitle: Updated Frontmatter\n---\n\nbody without heading",
        )
        .unwrap();
        let (vault, updated, stats) =
            reconcile(&root, Some(&reloaded), false, &mut |_, _| Ok(())).unwrap();
        assert_eq!((stats.read, stats.reused), (2, 2));
        assert_eq!(updated.display_title("h1.md"), Some("Updated H1"));
        assert_eq!(updated.display_title("fm.md"), Some("Updated Frontmatter"));
        assert_eq!(updated.display_title("stable.md"), Some("Unchanged Title"));
        save_provisional(&updated, &vault, &cache, Some("h1.md")).unwrap();

        let saved = Snapshot::load_checked(&cache, &root).unwrap();
        assert_eq!(saved.display_title("h1.md"), Some("Updated H1"));
        assert_eq!(saved.display_title("fm.md"), Some("Updated Frontmatter"));

        // H1 added over frontmatter wins; removing H1 falls back to frontmatter;
        // removing both falls back to None (filename stem). Verify via incremental + delta reload!
        let mut state = incremental::State::new(vault, saved);
        std::fs::write(
            root.join("fm.md"),
            "---\ntitle: Updated Frontmatter\n---\n# Body H1 Wins\n",
        )
        .unwrap();
        std::fs::write(root.join("h1.md"), "No heading anymore\n").unwrap();
        state
            .apply(
                &crate::Changes {
                    changed: std::collections::BTreeSet::from(["fm.md".into(), "h1.md".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
            )
            .unwrap();
        assert_eq!(state.snapshot.display_title("fm.md"), Some("Body H1 Wins"));
        assert_eq!(state.snapshot.display_title("h1.md"), None);
        state.persist_delta(&cache).unwrap();
        let with_delta = Snapshot::load_checked(&cache, &root).unwrap();
        assert_eq!(with_delta.display_title("fm.md"), Some("Body H1 Wins"));
        assert_eq!(with_delta.display_title("h1.md"), None);
        assert_eq!(
            with_delta.display_title("stable.md"),
            Some("Unchanged Title")
        );
    }

    #[test]
    fn old_version_cache_is_clean_miss_rebuilds_and_cleans_up_legacy_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        let cache = temp.path().join("cache");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(root.join("a.md"), "# Alpha\n[[b]]").unwrap();
        std::fs::write(root.join("b.md"), "# Beta").unwrap();

        // 1. Valid v7 JSON source bank + leftover corrupt-Base64 v6 delta without binary file ->
        // clean miss + full rebuild + cleanup of both legacy bank and bad delta, followed
        // by a clean second launch hitting both startup manifest and binary bank.
        let canonical = super::canonical_root(&root).unwrap();
        let legacy = cache.join(LEGACY_SNAPSHOT_FILE);
        let legacy_bank = serde_json::json!({
            "schema": 7,
            "root": canonical,
            "folders": crate::vault_conventions::Folders::default(),
            "nested_boundaries": super::NestedBoundaries::default(),
            "id": "legacy-v7-snapshot-id",
            "entries": [
                {"path": "a.md", "kind": "Markdown"},
                {"path": "b.md", "kind": "Markdown"}
            ],
            "links": {
                "b.md": [{
                    "path": "a.md",
                    "title": "a",
                    "context": "[[b]]",
                    "link": "[[b]]",
                    "ambiguous": false,
                    "property": null
                }]
            },
            "aliases": {},
            "sources": {
                "a.md": {"stamp": null, "bytes": STANDARD.encode(b"# Alpha\n[[b]]")},
                "b.md": {"stamp": null, "bytes": STANDARD.encode(b"# Beta")}
            },
            "unreadable": [],
            "search_generation": null
        });
        std::fs::write(&legacy, serde_json::to_vec(&legacy_bank).unwrap()).unwrap();
        let mut legacy_startup = legacy_bank;
        legacy_startup.as_object_mut().unwrap().remove("sources");
        std::fs::write(
            cache.join("reader-startup.json"),
            serde_json::to_vec(&legacy_startup).unwrap(),
        )
        .unwrap();
        let bad_v6_delta = serde_json::json!({
            "schema": 6,
            "root": canonical,
            "source_id": "legacy-v7-snapshot-id",
            "entries": {},
            "sources": {
                "a.md": {"stamp": null, "bytes": "!!!not-valid-base64!!!"}
            },
            "aliases": {},
            "links": {},
            "graph_sources": [],
            "unreadable": [],
            "search_generation": null
        });
        let delta_path = cache.join("reader-delta.json");
        std::fs::write(&delta_path, serde_json::to_vec(&bad_v6_delta).unwrap()).unwrap();
        let startup_error = StartupSnapshot::load(&cache, &root).err().unwrap();
        assert!(startup_error.to_string().contains("schema/root mismatch"));
        assert!(Snapshot::load(&cache, &root).is_none());
        let (vault, rebuilt, stats) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        assert_eq!((stats.read, stats.reused), (2, 0));
        save_provisional(&rebuilt, &vault, &cache, Some("a.md")).unwrap();
        assert!(cache.join(SNAPSHOT_FILE).is_file());
        assert!(
            !legacy.exists(),
            "superseded reader-snapshot.json removed after atomic persist"
        );
        assert!(
            !delta_path.exists(),
            "obsolete reader-delta.json retired after rebuild"
        );
        // Even if a bad v6 delta reappears beside a schema 8 snapshot, Delta::load checks
        // schema/root/source_id BEFORE decoding Base64 so second launch still hits both caches.
        std::fs::write(&delta_path, serde_json::to_vec(&bad_v6_delta).unwrap()).unwrap();
        let startup2 = StartupSnapshot::load(&cache, &root).unwrap();
        assert_eq!(startup2.source("a.md").as_deref(), Some("# Alpha\n[[b]]"));
        let loaded = Snapshot::load_checked(&cache, &root).unwrap();
        assert_eq!(loaded.display_title("a.md"), Some("Alpha"));
        let (_, _, warm_stats) =
            reconcile(&root, Some(&loaded), false, &mut |_, _| Ok(())).unwrap();
        assert_eq!((warm_stats.read, warm_stats.reused), (0, 2));
        let _ = std::fs::remove_file(&delta_path);

        // 2. Old binary format version inside reader-snapshot.bin -> clean miss + full rebuild.
        let bin = cache.join(SNAPSHOT_FILE);
        let mut old_fmt = std::fs::read(&bin).unwrap();
        old_fmt[8..12].copy_from_slice(&0u32.to_le_bytes());
        std::fs::write(&bin, &old_fmt).unwrap();
        assert!(Snapshot::load(&cache, &root).is_none());
        let (vault, rebuilt2, stats) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        assert_eq!((stats.read, stats.reused), (2, 0));
        save_provisional(&rebuilt2, &vault, &cache, Some("a.md")).unwrap();
        assert_eq!(
            Snapshot::load_checked(&cache, &root)
                .unwrap()
                .display_title("b.md"),
            Some("Beta")
        );

        // 3. Old schema version in valid binary envelope -> clean miss + full rebuild.
        let mut old_schema = rebuilt2.clone();
        old_schema.schema = SCHEMA - 1;
        old_schema.save(&cache).unwrap();
        assert!(Snapshot::load(&cache, &root).is_none());
        let (vault, rebuilt3, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        save_provisional(&rebuilt3, &vault, &cache, Some("a.md")).unwrap();
        assert!(Snapshot::load(&cache, &root).is_some());
    }

    #[test]
    fn corrupt_and_truncated_binary_caches_are_clean_misses_and_rebuild_cleanly() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        let cache = temp.path().join("cache");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("note.md"), "# Healthy Note\n\nbody").unwrap();

        let (vault, cold, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        save_provisional(&cold, &vault, &cache, Some("note.md")).unwrap();
        let bin = cache.join(SNAPSHOT_FILE);
        let good = std::fs::read(&bin).unwrap();
        assert!(good.len() > 32, "positive control: valid binary bank");

        let mut bad_magic = good.clone();
        bad_magic[0] = b'X';
        let mut bogus_header_len = good.clone();
        bogus_header_len[28..32].copy_from_slice(&u32::MAX.to_le_bytes());
        let mut trailing = good.clone();
        trailing.push(0xAA);
        let mut bad_payload: Vec<Vec<u8>> = vec![
            vec![],
            good[..4].to_vec(),
            good[..16].to_vec(),
            good[..32].to_vec(),
            good[..good.len() / 2].to_vec(),
            good[..good.len() - 1].to_vec(),
            bad_magic,
            bogus_header_len,
            trailing,
        ];
        // Corrupt the entries count to verify header/payload checksum and bounds rejection.
        let header_len = u32::from_le_bytes(good[28..32].try_into().unwrap()) as usize;
        let entries_offset = binary::PREFIX_LEN + header_len;
        let mut bad_entries_count = good.clone();
        bad_entries_count[entries_offset..entries_offset + 4]
            .copy_from_slice(&u32::MAX.to_le_bytes());
        bad_payload.push(bad_entries_count);

        // Length-preserving single-byte corruption of the persisted title in payload.
        let payload_slice = &good[entries_offset..];
        let title_needle = b"Healthy Note";
        let title_rel = payload_slice
            .windows(title_needle.len())
            .position(|w| w == title_needle)
            .expect("persisted title bytes in payload");
        let mut bad_title = good.clone();
        bad_title[entries_offset + title_rel] = b'X';
        bad_payload.push(bad_title);

        // Length-preserving single-byte corruption of the cached source body in payload.
        let body_needle = b"# Healthy Note\n\nbody";
        let body_rel = payload_slice
            .windows(body_needle.len())
            .position(|w| w == body_needle)
            .expect("persisted body bytes in payload");
        let mut bad_body = good.clone();
        bad_body[entries_offset + body_rel + body_needle.len() - 1] = b'x';
        bad_payload.push(bad_body);

        for (case, payload) in bad_payload.iter().enumerate() {
            std::fs::write(&bin, payload).unwrap();
            assert!(
                Snapshot::load(&cache, &root).is_none(),
                "corrupt case {case} must be a clean miss"
            );
            assert!(
                Snapshot::load_checked(&cache, &root).is_err(),
                "corrupt case {case} must fail load_checked"
            );
        }

        // Full rebuild succeeds and leaves no stray temp files in cache dir.
        let (rebuilt_vault, rebuilt, stats) =
            reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        assert_eq!((stats.read, stats.reused), (1, 0));
        save_provisional(&rebuilt, &rebuilt_vault, &cache, Some("note.md")).unwrap();
        let recovered = Snapshot::load_checked(&cache, &root).unwrap();
        assert_eq!(recovered.display_title("note.md"), Some("Healthy Note"));
        assert_eq!(
            recovered.source("note.md").as_deref(),
            Some("# Healthy Note\n\nbody")
        );
        let leftovers: Vec<_> = std::fs::read_dir(&cache)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "no stray temp files: {leftovers:?}");
    }

    #[test]
    fn startup_manifest_skips_rewrite_only_when_snapshot_and_primary_are_unchanged() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        let cache = temp.path().join("cache");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.md"), "# A").unwrap();
        std::fs::write(root.join("b.md"), "# B").unwrap();

        let (vault, cold, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        save_provisional(&cold, &vault, &cache, Some("a.md")).unwrap();
        let startup_path = cache.join("reader-startup.json");
        let initial_rev = SourceRevision::metadata(&startup_path).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));

        // Same persisted snapshot + same primary -> manifest is NOT rewritten.
        let loaded = Snapshot::load_checked(&cache, &root).unwrap();
        let (warm_vault, warm, _) =
            reconcile(&root, Some(&loaded), false, &mut |_, _| Ok(())).unwrap();
        save_provisional(&warm, &warm_vault, &cache, Some("a.md")).unwrap();
        assert!(
            SourceRevision::metadata(&startup_path)
                .unwrap()
                .same_metadata(&initial_rev),
            "unchanged primary skips reader-startup.json rewrite"
        );

        // Changing primary note -> manifest IS rewritten.
        std::thread::sleep(std::time::Duration::from_millis(20));
        save_provisional(&warm, &warm_vault, &cache, Some("b.md")).unwrap();
        assert!(
            !SourceRevision::metadata(&startup_path)
                .unwrap()
                .same_metadata(&initial_rev),
            "changed primary rewrites reader-startup.json"
        );
        let manifest = StartupSnapshot::load(&cache, &root).unwrap();
        assert_eq!(manifest.source("b.md").as_deref(), Some("# B"));

        // Editing a note -> manifest IS rewritten even with same primary.
        let after_b_rev = SourceRevision::metadata(&startup_path).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(root.join("b.md"), "# B edited").unwrap();
        let loaded = Snapshot::load_checked(&cache, &root).unwrap();
        let (edited_vault, edited, _) =
            reconcile(&root, Some(&loaded), false, &mut |_, _| Ok(())).unwrap();
        save_provisional(&edited, &edited_vault, &cache, Some("b.md")).unwrap();
        assert!(
            !SourceRevision::metadata(&startup_path)
                .unwrap()
                .same_metadata(&after_b_rev),
            "edited note rewrites reader-startup.json"
        );
        // Damaging the middle of reader-startup.json (either invalid JSON or a
        // same-length Base64 change in `primary`) must fail StartupSnapshot::load
        // AND be repaired by the next unchanged warm reconcile + save_provisional.
        let healthy_manifest = std::fs::read(&startup_path).unwrap();
        let mut damaged_mid = healthy_manifest.clone();
        let mid = damaged_mid.len() / 2;
        damaged_mid[mid] = b'!';
        std::fs::write(&startup_path, &damaged_mid).unwrap();
        assert!(StartupSnapshot::load(&cache, &root).is_err());
        let loaded = Snapshot::load_checked(&cache, &root).unwrap();
        let (repaired_vault, repaired, stats) =
            reconcile(&root, Some(&loaded), false, &mut |_, _| Ok(())).unwrap();
        assert_eq!((stats.read, stats.reused), (0, 2));
        save_provisional(&repaired, &repaired_vault, &cache, Some("b.md")).unwrap();
        assert_eq!(
            StartupSnapshot::load(&cache, &root)
                .unwrap()
                .source("b.md")
                .as_deref(),
            Some("# B edited"),
            "unchanged warm reconcile repaired middle-damaged reader-startup.json"
        );

        // Length-preserving valid-Base64 flip inside `primary` is also caught and repaired.
        let b64_needle = STANDARD.encode(b"# B edited");
        let current_manifest = std::fs::read(&startup_path).unwrap();
        let pos = current_manifest
            .windows(b64_needle.len())
            .position(|w| w == b64_needle.as_bytes())
            .expect("base64 primary bytes in startup manifest");
        let mut flipped_b64 = current_manifest.clone();
        flipped_b64[pos] = if flipped_b64[pos] == b'A' { b'B' } else { b'A' };
        std::fs::write(&startup_path, &flipped_b64).unwrap();
        assert!(StartupSnapshot::load(&cache, &root).is_err());
        save_provisional(&repaired, &repaired_vault, &cache, Some("b.md")).unwrap();
        assert_eq!(
            StartupSnapshot::load(&cache, &root)
                .unwrap()
                .source("b.md")
                .as_deref(),
            Some("# B edited"),
            "unchanged warm reconcile repaired Base64-flipped reader-startup.json"
        );
    }
}
