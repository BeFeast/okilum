//! Bind every note operation to the directory opened with the editor.
use super::*;
use std::ffi::OsStr;

pub(crate) use okilum_safe_write::unix_files::open_regular_at;

#[cfg(test)]
thread_local! {
    /// Whole-note reads on this thread, for tests that a refresh skips them.
    pub(super) static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) struct Directory(okilum_safe_write::unix_files::Directory);

impl std::ops::Deref for Directory {
    type Target = okilum_safe_write::unix_files::Directory;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Directory {
    pub fn open(path: &Path) -> Result<Self> {
        Ok(Self(okilum_safe_write::unix_files::Directory::open(path)?))
    }

    pub fn try_clone(&self) -> Result<Self> {
        Ok(Self(self.0.try_clone()?))
    }

    pub fn read(&self, name: &OsStr) -> Result<(String, fs::Metadata)> {
        let (bytes, metadata) = self.read_bytes(name)?;
        Ok((
            String::from_utf8(bytes).context("Only lossless UTF-8 source editing is supported")?,
            metadata,
        ))
    }

    pub fn read_bytes(&self, name: &OsStr) -> Result<(Vec<u8>, fs::Metadata)> {
        #[cfg(test)]
        READS.with(|reads| reads.set(reads.get() + 1));
        self.0.read_bytes(name)
    }
}
