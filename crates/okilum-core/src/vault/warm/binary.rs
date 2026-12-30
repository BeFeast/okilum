//! Versioned binary encoding for the derived Reader source bank (`reader-snapshot.bin`).
//!
//! Layout (all integers little-endian):
//! - `[0..8]`   ASCII magic `OKSNAP01`
//! - `[8..12]`  binary format version (`u32`, v2)
//! - `[12..20]` declared total file size in bytes (`u64`)
//! - `[20..24]` header CRC32 (`u32`, covers `[0..20]`, `[28..32]`, and `header_bytes`)
//! - `[24..28]` payload CRC32 (`u32`, covers `[32 + header_len .. declared_size]`)
//! - `[28..32]` JSON header byte length (`u32`)
//! - `[32..]`   UTF-8 JSON `SnapshotHeader` (root, id, schema, search_generation,
//!   folders, nested_boundaries, aliases, unreadable)
//! - `entries`  `u32` count + `(str path, u8 kind)`
//! - `links`    `u32` target count + `(str target, u32 incoming_count, Backlink...)`
//! - `sources`  `u32` count + `(str path, opt SourceRevision, opt str title, u32 bytes_len, raw bytes)`
//!
//! Source bytes are sliced zero-copy out of the single loaded `Arc<Vec<u8>>`
//! buffer, eliminating Base64 bloat, JSON escaping, and per-note copies.
use super::*;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::sync::Arc;

pub(super) const SNAPSHOT_MAGIC: &[u8; 8] = b"OKSNAP01";
pub(super) const SNAPSHOT_FORMAT_VERSION: u32 = 2;
pub(super) const PREFIX_LEN: usize = 32;
const MAX_HEADER_BYTES: usize = 64 * 1024 * 1024;

struct CrcWriter<W> {
    inner: W,
    hasher: crc32fast::Hasher,
    written: u64,
}

impl<W: Write> CrcWriter<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            hasher: crc32fast::Hasher::new(),
            written: 0,
        }
    }

    fn finish(mut self) -> std::io::Result<(u32, u64)> {
        self.inner.flush()?;
        Ok((self.hasher.finalize(), self.written))
    }
}

impl<W: Write> Write for CrcWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hasher.update(&buf[..n]);
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

pub(super) fn compute_header_crc(
    prefix_0_20: &[u8],
    header_len_bytes: &[u8],
    header_bytes: &[u8],
) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(prefix_0_20);
    hasher.update(header_len_bytes);
    hasher.update(header_bytes);
    hasher.finalize()
}

fn valid_search_generation_name(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[derive(Serialize, Deserialize)]
struct SnapshotHeader {
    schema: u32,
    root: PathBuf,
    #[serde(default)]
    folders: crate::vault_conventions::Folders,
    nested_boundaries: super::super::NestedBoundaries,
    id: String,
    aliases: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    unreadable: Vec<CachedUnreadable>,
    search_generation: Option<String>,
}

#[derive(Deserialize)]
struct HeaderHint {
    schema: u32,
    id: String,
    #[serde(default)]
    search_generation: Option<String>,
}

pub(super) fn encode_snapshot(file: &mut std::fs::File, snapshot: &Snapshot) -> Result<()> {
    let header = SnapshotHeader {
        schema: snapshot.schema,
        root: snapshot.root.clone(),
        folders: snapshot.folders.clone(),
        nested_boundaries: snapshot.nested_boundaries.clone(),
        id: snapshot.id.clone(),
        aliases: snapshot.aliases.clone(),
        unreadable: snapshot.unreadable.clone(),
        search_generation: snapshot.search_generation.clone(),
    };
    let header_bytes = serde_json::to_vec(&header)?;
    ensure!(
        header_bytes.len() <= MAX_HEADER_BYTES,
        "Snapshot header exceeds size limit"
    );

    let header_len = u32::try_from(header_bytes.len())?;
    {
        let mut head = BufWriter::with_capacity(64 * 1024, &mut *file);
        head.write_all(&[0u8; PREFIX_LEN])?;
        head.write_all(&header_bytes)?;
        head.flush()?;
    }

    let mut out = CrcWriter::new(BufWriter::with_capacity(256 * 1024, &mut *file));

    write_u32(&mut out, u32::try_from(snapshot.entries.len())?)?;
    for entry in &snapshot.entries {
        write_str(&mut out, &entry.path)?;
        let kind = match entry.kind {
            EntryKind::Markdown => 0u8,
            EntryKind::Directory => 1u8,
            EntryKind::Attachment => 2u8,
        };
        out.write_all(&[kind])?;
    }

    write_u32(&mut out, u32::try_from(snapshot.links.len())?)?;
    let mut targets: Vec<_> = snapshot.links.iter().collect();
    targets.sort_by_key(|(target, _)| *target);
    for (target, incoming) in targets {
        write_str(&mut out, target)?;
        write_u32(&mut out, u32::try_from(incoming.len())?)?;
        for link in incoming {
            write_str(&mut out, &link.path)?;
            write_str(&mut out, &link.title)?;
            write_str(&mut out, &link.context)?;
            write_str(&mut out, &link.link)?;
            out.write_all(&[u8::from(link.ambiguous)])?;
            match &link.property {
                Some(property) => {
                    out.write_all(&[1])?;
                    write_str(&mut out, property)?;
                }
                None => out.write_all(&[0])?,
            }
        }
    }

    write_u32(&mut out, u32::try_from(snapshot.sources.len())?)?;
    for (path, source) in &snapshot.sources {
        write_str(&mut out, path)?;
        match &source.stamp {
            Some(stamp) => {
                out.write_all(&[1])?;
                out.write_all(&stamp.size.to_le_bytes())?;
                out.write_all(&stamp.modified.to_le_bytes())?;
                out.write_all(&stamp.device.to_le_bytes())?;
                out.write_all(&stamp.inode.to_le_bytes())?;
                out.write_all(&stamp.changed.to_le_bytes())?;
                match &stamp.content_hash {
                    Some(hash) => {
                        out.write_all(&[1])?;
                        out.write_all(hash)?;
                    }
                    None => out.write_all(&[0])?,
                }
            }
            None => out.write_all(&[0])?,
        }
        match &source.title {
            Some(title) => {
                out.write_all(&[1])?;
                write_str(&mut out, title)?;
            }
            None => out.write_all(&[0])?,
        }
        let raw = source.bytes.as_slice();
        write_u32(&mut out, u32::try_from(raw.len())?)?;
        out.write_all(raw)?;
    }

    let (payload_crc32, payload_len) = out.finish()?;
    let declared_size = (PREFIX_LEN as u64)
        .checked_add(header_bytes.len() as u64)
        .and_then(|v| v.checked_add(payload_len))
        .context("Snapshot size overflow")?;
    let mut prefix = [0u8; PREFIX_LEN];
    prefix[0..8].copy_from_slice(SNAPSHOT_MAGIC);
    prefix[8..12].copy_from_slice(&SNAPSHOT_FORMAT_VERSION.to_le_bytes());
    prefix[12..20].copy_from_slice(&declared_size.to_le_bytes());
    prefix[28..32].copy_from_slice(&header_len.to_le_bytes());
    let header_crc32 = compute_header_crc(&prefix[0..20], &prefix[28..32], &header_bytes);
    prefix[20..24].copy_from_slice(&header_crc32.to_le_bytes());
    prefix[24..28].copy_from_slice(&payload_crc32.to_le_bytes());
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&prefix)?;
    file.seek(SeekFrom::End(0))?;
    Ok(())
}

pub(super) fn decode_snapshot(backing: Arc<Vec<u8>>) -> Result<Snapshot> {
    let mut cursor = Cursor::new(&backing);
    let prefix = cursor.read_exact(PREFIX_LEN)?;
    ensure!(
        &prefix[0..8] == SNAPSHOT_MAGIC,
        "Invalid Reader source bank magic"
    );
    let format_version = u32::from_le_bytes(prefix[8..12].try_into().unwrap());
    ensure!(
        format_version == SNAPSHOT_FORMAT_VERSION,
        "Unsupported Reader source bank format version {format_version}"
    );
    let declared_size = u64::from_le_bytes(prefix[12..20].try_into().unwrap());
    ensure!(
        declared_size == backing.len() as u64,
        "Reader source bank size mismatch (declared {declared_size}, actual {})",
        backing.len()
    );
    let expected_header_crc = u32::from_le_bytes(prefix[20..24].try_into().unwrap());
    let expected_payload_crc = u32::from_le_bytes(prefix[24..28].try_into().unwrap());
    let header_len = u32::from_le_bytes(prefix[28..32].try_into().unwrap()) as usize;
    ensure!(
        header_len <= MAX_HEADER_BYTES,
        "Invalid Reader source bank header size"
    );
    let header_bytes = cursor.read_exact(header_len)?;
    let actual_header_crc = compute_header_crc(&prefix[0..20], &prefix[28..32], header_bytes);
    ensure!(
        actual_header_crc == expected_header_crc,
        "Corrupt Reader source bank header checksum"
    );
    let actual_payload_crc = crc32fast::hash(&backing[PREFIX_LEN + header_len..]);
    ensure!(
        actual_payload_crc == expected_payload_crc,
        "Corrupt Reader source bank payload checksum"
    );
    let header: SnapshotHeader =
        serde_json::from_slice(header_bytes).context("Decode Reader source bank header")?;

    let entries_count = cursor.read_u32()? as usize;
    let mut entries = Vec::with_capacity(entries_count.min(cursor.remaining() / 5));
    for _ in 0..entries_count {
        let path = cursor.read_string()?;
        let kind = match cursor.read_u8()? {
            0 => EntryKind::Markdown,
            1 => EntryKind::Directory,
            2 => EntryKind::Attachment,
            other => bail!("Invalid cached entry kind {other}"),
        };
        entries.push(VaultEntry { path, kind });
    }

    let links_count = cursor.read_u32()? as usize;
    let mut links = HashMap::with_capacity(links_count.min(cursor.remaining() / 8));
    for _ in 0..links_count {
        let target = cursor.read_string()?;
        let incoming_count = cursor.read_u32()? as usize;
        let mut incoming = Vec::with_capacity(incoming_count.min(cursor.remaining() / 18));
        for _ in 0..incoming_count {
            let path = cursor.read_string()?;
            let title = cursor.read_string()?;
            let context = cursor.read_string()?;
            let link = cursor.read_string()?;
            let ambiguous = cursor.read_bool()?;
            let property = if cursor.read_bool()? {
                Some(cursor.read_string()?)
            } else {
                None
            };
            incoming.push(Backlink {
                path,
                title,
                context,
                link,
                ambiguous,
                property,
            });
        }
        ensure!(
            links.insert(target, incoming).is_none(),
            "Duplicate backlink target in Reader source bank"
        );
    }

    let sources_count = cursor.read_u32()? as usize;
    let mut sources = BTreeMap::new();
    for _ in 0..sources_count {
        let path = cursor.read_string()?;
        let stamp = if cursor.read_bool()? {
            let size = cursor.read_u64()?;
            let modified = cursor.read_u128()?;
            let device = cursor.read_u64()?;
            let inode = cursor.read_u64()?;
            let changed = cursor.read_i128()?;
            let content_hash = if cursor.read_bool()? {
                let mut hash = [0u8; 32];
                hash.copy_from_slice(cursor.read_exact(32)?);
                Some(hash)
            } else {
                None
            };
            Some(SourceRevision {
                size,
                modified,
                device,
                inode,
                changed,
                content_hash,
            })
        } else {
            None
        };
        let title = if cursor.read_bool()? {
            Some(Arc::<str>::from(cursor.read_str()?))
        } else {
            None
        };
        let raw_len = cursor.read_u32()? as usize;
        let range = cursor.read_range(raw_len)?;
        ensure!(
            sources
                .insert(
                    path,
                    Source {
                        stamp,
                        bytes: SharedBytes::from_slice(backing.clone(), range),
                        title,
                    },
                )
                .is_none(),
            "Duplicate source entry in Reader source bank"
        );
    }

    ensure!(
        cursor.remaining() == 0,
        "Trailing bytes in Reader source bank"
    );

    Ok(Snapshot {
        schema: header.schema,
        root: header.root,
        folders: header.folders,
        nested_boundaries: header.nested_boundaries,
        id: header.id,
        entries,
        links: Arc::new(links),
        aliases: header.aliases,
        sources,
        unreadable: header.unreadable,
        search_generation: header.search_generation,
        persisted: None,
    })
}

/// The prefix and complete JSON header of a source bank, without its payload,
/// or `None` for any other file. Revision evidence only: validation stays with
/// [`read_header_hint`]. An impossible header length is an error, never `None`.
/// Reads through the caller's guarded handle, the same file instance as its edges.
pub(super) fn header_region(
    file: &mut std::fs::File,
    size: u64,
) -> std::io::Result<Option<Vec<u8>>> {
    if size < PREFIX_LEN as u64 {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(0))?;
    let mut region = vec![0u8; PREFIX_LEN];
    file.read_exact(&mut region)?;
    if &region[0..8] != SNAPSHOT_MAGIC {
        return Ok(None);
    }
    let header_len = u32::from_le_bytes(region[28..32].try_into().unwrap()) as usize;
    if header_len > MAX_HEADER_BYTES || (PREFIX_LEN + header_len) as u64 > size {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Invalid Reader source bank header length",
        ));
    }
    region.resize(PREFIX_LEN + header_len, 0);
    file.read_exact(&mut region[PREFIX_LEN..])?;
    Ok(Some(region))
}

fn read_header_hint(path: &Path) -> Result<HeaderHint> {
    let meta = std::fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && meta.len() >= PREFIX_LEN as u64 && meta.len() <= MAX_BYTES,
        "Invalid Reader source bank size/type"
    );
    let mut file = std::fs::File::open(path)?;
    let mut prefix = [0u8; PREFIX_LEN];
    file.read_exact(&mut prefix)
        .context("Read Reader source bank header prefix")?;
    ensure!(
        &prefix[0..8] == SNAPSHOT_MAGIC,
        "Invalid Reader source bank magic"
    );
    let format_version = u32::from_le_bytes(prefix[8..12].try_into().unwrap());
    ensure!(
        format_version == SNAPSHOT_FORMAT_VERSION,
        "Unsupported Reader source bank format version {format_version}"
    );
    let declared_size = u64::from_le_bytes(prefix[12..20].try_into().unwrap());
    ensure!(
        declared_size == meta.len(),
        "Reader source bank size mismatch (declared {declared_size}, actual {})",
        meta.len()
    );
    let expected_header_crc = u32::from_le_bytes(prefix[20..24].try_into().unwrap());
    let header_len = u32::from_le_bytes(prefix[28..32].try_into().unwrap()) as usize;
    ensure!(
        header_len <= MAX_HEADER_BYTES
            && (header_len as u64).saturating_add(PREFIX_LEN as u64) <= meta.len(),
        "Invalid Reader source bank header length"
    );
    let mut header_bytes = vec![0u8; header_len];
    file.read_exact(&mut header_bytes)
        .context("Read Reader source bank header")?;
    let actual_header_crc = compute_header_crc(&prefix[0..20], &prefix[28..32], &header_bytes);
    ensure!(
        actual_header_crc == expected_header_crc,
        "Corrupt Reader source bank header checksum"
    );
    let hint: HeaderHint =
        serde_json::from_slice(&header_bytes).context("Decode Reader source bank header hint")?;
    ensure!(
        hint.search_generation
            .as_deref()
            .is_none_or(valid_search_generation_name),
        "Invalid search generation hint in Reader source bank"
    );
    Ok(hint)
}

/// Read only the small header to recover `search_generation` without touching
/// the source payload. Returns `Err` for corrupt or unreadable files so callers
/// (such as search generation GC) treat uncertainty conservatively.
pub(super) fn read_search_generation_hint(path: &Path) -> Result<Option<String>> {
    Ok(read_header_hint(path)?.search_generation)
}

pub(super) fn matches_persisted_header(
    path: &Path,
    schema: u32,
    id: &str,
    search_generation: Option<&str>,
) -> bool {
    read_header_hint(path).is_ok_and(|hint| {
        hint.schema == schema
            && hint.id == id
            && hint.search_generation.as_deref() == search_generation
    })
}

fn write_u32(out: &mut impl Write, value: u32) -> std::io::Result<()> {
    out.write_all(&value.to_le_bytes())
}

fn write_str(out: &mut impl Write, value: &str) -> Result<()> {
    write_u32(out, u32::try_from(value.len())?)?;
    out.write_all(value.as_bytes())?;
    Ok(())
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.pos
    }

    fn read_range(&mut self, len: usize) -> Result<std::ops::Range<usize>> {
        let end = self
            .pos
            .checked_add(len)
            .filter(|&end| end <= self.bytes.len())
            .context("Truncated Reader source bank")?;
        let range = self.pos..end;
        self.pos = end;
        Ok(range)
    }

    fn read_exact(&mut self, len: usize) -> Result<&'a [u8]> {
        let range = self.read_range(len)?;
        Ok(&self.bytes[range])
    }

    fn read_u8(&mut self) -> Result<u8> {
        Ok(self.read_exact(1)?[0])
    }

    fn read_bool(&mut self) -> Result<bool> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => bail!("Invalid boolean tag {other} in Reader source bank"),
        }
    }

    fn read_u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.read_exact(4)?.try_into().unwrap()))
    }

    fn read_u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.read_exact(8)?.try_into().unwrap()))
    }

    fn read_u128(&mut self) -> Result<u128> {
        Ok(u128::from_le_bytes(
            self.read_exact(16)?.try_into().unwrap(),
        ))
    }

    fn read_i128(&mut self) -> Result<i128> {
        Ok(i128::from_le_bytes(
            self.read_exact(16)?.try_into().unwrap(),
        ))
    }

    fn read_str(&mut self) -> Result<&'a str> {
        let len = self.read_u32()? as usize;
        let slice = self.read_exact(len)?;
        std::str::from_utf8(slice).context("Invalid UTF-8 string in Reader source bank")
    }

    fn read_string(&mut self) -> Result<String> {
        Ok(self.read_str()?.to_owned())
    }
}
