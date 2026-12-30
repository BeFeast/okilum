//! Evidence saved with a shortcut before its source path disappears.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read},
    path::Path,
    time::SystemTime,
};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FileId {
    volume: u64,
    file: u64,
    birth: SystemTime,
}

/// A capped read refused a file larger than its cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Oversized;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub id: Option<FileId>,
    pub size: Option<u64>,
    modified: Option<SystemTime>,
    pub hash: Option<[u8; 32]>,
}

impl Identity {
    #[cfg(any(unix, windows))]
    pub(super) fn link_entry(hash: [u8; 32]) -> Self {
        Self {
            id: None,
            size: None,
            modified: None,
            hash: Some(hash),
        }
    }

    pub fn metadata(path: &Path, native_ids: bool) -> Option<Self> {
        let meta = fs::symlink_metadata(path).ok()?;
        if !meta.is_file() && !meta.is_dir() {
            return None;
        }
        Some(Self {
            id: if native_ids && meta.is_file() {
                meta.created().ok().and_then(|birth| {
                    let (volume, file) =
                        okilum_core::vault::warm::SourceRevision::native_file_id(path)?;
                    Some(FileId {
                        volume,
                        file,
                        birth,
                    })
                })
            } else {
                None
            },
            size: meta.is_file().then_some(meta.len()),
            modified: meta.modified().ok(),
            hash: None,
        })
    }

    pub fn read(path: &Path, native_ids: bool, previous: Option<&Self>) -> Option<Self> {
        Self::read_capped(path, native_ids, previous, u64::MAX)
            .ok()
            .flatten()
    }

    /// Like [`Self::read`], but never hashes more than `cap` bytes. A file
    /// observed larger than `cap` returns [`Oversized`]; the cap applies to the
    /// same metadata that bounds the hashing read and to the stream itself.
    pub fn read_capped(
        path: &Path,
        native_ids: bool,
        previous: Option<&Self>,
        cap: u64,
    ) -> Result<Option<Self>, Oversized> {
        let Some(mut current) = Self::metadata(path, native_ids) else {
            return Ok(None);
        };
        if current.size.is_some_and(|size| size > cap) {
            return Err(Oversized);
        }
        if let Some(old) = previous.filter(|old| {
            current.id.is_some()
                && current.id == old.id
                && current.size == old.size
                && current.modified == old.modified
        }) {
            return Ok(Some(old.clone()));
        }
        if let Some(size) = current.size {
            // Hash only this observed revision. Changing files are retried
            // on the next publication.
            let Ok(file) = fs::File::open(path) else {
                return Ok(None);
            };
            let mut digest = Sha256::new();
            // One byte past the observed size detects growth, but never past the cap;
            // growth at the cap is caught by the metadata comparison below.
            let limit = size.saturating_add(1).min(cap);
            let copied = io::copy(&mut file.take(limit), &mut digest).ok();
            let after = Self::metadata(path, native_ids);
            if after
                .as_ref()
                .and_then(|after| after.size)
                .is_some_and(|size| size > cap)
            {
                return Err(Oversized);
            }
            if copied != Some(size) || after.as_ref() != Some(&current) {
                return Ok(None);
            }
            current.hash = Some(digest.finalize().into());
        }
        Ok(Some(current))
    }
}
