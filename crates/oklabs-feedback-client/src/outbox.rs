//! Immutable draft revisions. Recovery never sends a report.
mod retention;
use crate::{DeliveryState, MAX_IMAGE};
use anyhow::{ensure, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Serialize, Deserialize)]
pub struct Draft<T> {
    pub version: u32,
    /// App-owned recovery fields. Use a struct or object with distinct field names.
    #[serde(flatten)]
    pub contents: T,
    pub screenshot: Option<String>,
    /// App-owned status text for recovery and presentation.
    pub status: String,
    pub sent: bool,
    #[serde(default, skip_serializing_if = "DeliveryState::is_draft")]
    pub delivery: DeliveryState,
}
#[derive(Clone)]
pub struct Outbox {
    pub directory: PathBuf,
    revision: u64,
}
impl Outbox {
    pub fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            revision: 0,
        }
    }
    /// Move the draft to another folder in the same root. A window or process
    /// that still has the old folder open is refused on its next save.
    pub fn rename(&mut self, name: &str) -> Result<()> {
        let root = self
            .directory
            .parent()
            .context("Missing Feedback draft root")?;
        let _lock = retention::lock(root)?;
        ensure!(
            self.latest()? == self.revision,
            "Feedback draft has a newer revision."
        );
        let directory = root.join(name);
        ensure!(
            !directory.try_exists()?,
            "Feedback draft folder already exists."
        );
        fs::rename(&self.directory, &directory)?;
        #[cfg(unix)]
        fs::File::open(root)?.sync_all()?;
        self.directory = directory;
        Ok(())
    }
    fn latest(&self) -> Result<u64> {
        if !self.directory.try_exists()? {
            return Ok(0);
        }
        let mut latest = 0;
        for entry in fs::read_dir(&self.directory)? {
            let name = entry?.file_name();
            if let Some(revision) = name
                .to_str()
                .and_then(|n| n.strip_suffix(".json"))
                .and_then(|n| n.parse::<u64>().ok())
            {
                latest = latest.max(revision);
            }
        }
        Ok(latest)
    }
    pub fn save<T: Serialize + DeserializeOwned>(
        &mut self,
        saved: Draft<T>,
        screenshot: Option<&[u8]>,
    ) -> Result<()> {
        self.checkpoint(saved, screenshot, false, &[], |_, _| {})
    }

    /// Publish individual images, the composed screenshot and the revision under
    /// one lock. A concurrent cleanup must never see a pending image as orphaned.
    /// The caller stores the individual filenames in the flattened images field.
    pub fn checkpoint<T: Serialize + DeserializeOwned>(
        &mut self,
        mut saved: Draft<T>,
        screenshot: Option<&[u8]>,
        begin_send: bool,
        images: &[&[u8]],
        set_images: impl FnOnce(&mut T, Vec<String>),
    ) -> Result<()> {
        if begin_send {
            ensure!(!saved.sent, "Feedback draft was already sent.");
            saved.delivery.check_retry()?;
            saved.delivery = DeliveryState::Uncertain;
        }
        let root = self
            .directory
            .parent()
            .context("Missing Feedback draft root")?;
        let _lock = retention::lock(root)?;
        retention::private_directory(&self.directory)?;
        ensure!(
            self.latest()? == self.revision,
            "Feedback draft has a newer revision. Reopen it before editing or retrying."
        );
        let names = images
            .iter()
            .map(|bytes| self.publish_image(bytes))
            .collect::<Result<_>>()?;
        set_images(&mut saved.contents, names);
        if let Some(bytes) = screenshot {
            saved.screenshot = Some(self.publish_image(bytes)?);
        }
        let revision = self
            .revision
            .checked_add(1)
            .context("Feedback draft revision overflow")?;
        let bytes = serde_json::to_vec(&saved)?;
        ensure!(
            bytes.len() <= 128 * 1024,
            "Feedback draft exceeds its recovery size limit."
        );
        publish(&self.directory, &format!("{revision}.json"), &bytes)?;
        self.revision = revision;
        // Cleanup failure cannot turn a durable checkpoint into a failed send.
        if let Err(error) = retention::prune::<T>(self, false) {
            eprintln!("Could not prune Feedback history: {error}");
        }
        Ok(())
    }
    fn publish_image(&self, bytes: &[u8]) -> Result<String> {
        use sha2::{Digest, Sha256};
        ensure!(
            bytes.len() <= MAX_IMAGE,
            "Feedback screenshot exceeds its limit."
        );
        let name = format!("{:x}.png", Sha256::digest(bytes));
        let path = self.directory.join(&name);
        if path.try_exists()? {
            ensure!(
                read_bounded(&path, MAX_IMAGE as u64)? == bytes,
                "Saved screenshot changed. Its files have been kept."
            );
        } else {
            publish(&self.directory, &name, bytes)?;
        }
        Ok(name)
    }

    /// Commit the draft before starting the request. A process exit during the
    /// request leaves the revision uncertain, so discovery never schedules a retry.
    pub fn begin_send<T: Serialize + DeserializeOwned>(
        &mut self,
        draft: Draft<T>,
        screenshot: Option<&[u8]>,
    ) -> Result<()> {
        self.checkpoint(draft, screenshot, true, &[], |_, _| {})
    }

    pub fn load<T: DeserializeOwned>(directory: PathBuf) -> Result<(Self, Draft<T>)> {
        let mut store = Self::new(directory);
        store.revision = store.latest()?;
        ensure!(
            store.revision > 0,
            "Feedback draft has no committed revision."
        );
        let bytes = read_bounded(
            &store.directory.join(format!("{}.json", store.revision)),
            128 * 1024,
        )?;
        let saved: Draft<T> = serde_json::from_slice(&bytes).context("Read Feedback draft")?;
        ensure!(
            saved.version == 1,
            "Unsupported Feedback draft version; its files have been kept."
        );
        Ok((store, saved))
    }
    pub fn screenshot<T>(&self, saved: &Draft<T>) -> Result<Option<Vec<u8>>> {
        let Some(name) = &saved.screenshot else {
            return Ok(None);
        };
        ensure!(
            name.len() == 68
                && name.ends_with(".png")
                && name.as_bytes()[..64].iter().all(|b| b.is_ascii_hexdigit()),
            "Invalid saved screenshot identity."
        );
        let bytes = read_bounded(&self.directory.join(name), MAX_IMAGE as u64)?;
        use sha2::{Digest, Sha256};
        ensure!(
            format!("{:x}.png", Sha256::digest(&bytes)) == *name,
            "Saved Feedback screenshot changed; its files have been kept."
        );
        Ok(Some(bytes))
    }
}
fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "Feedback recovery file exceeds its limit."
    );
    Ok(bytes)
}
fn publish(directory: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    // persist_noclobber atomically refuses a concurrent revision. A crash before
    // this publication leaves the last committed revision readable.
    temporary
        .persist_noclobber(directory.join(name))
        .map_err(|e| e.error)?;
    #[cfg(unix)]
    fs::File::open(directory)?.sync_all()?;
    Ok(())
}
pub type Discovered<T> = (Vec<(Outbox, Draft<T>)>, Vec<String>);

pub fn discover<T: DeserializeOwned>(
    root: &Path,
    restore: impl Fn(&mut Draft<T>) -> Result<()>,
) -> Result<Discovered<T>> {
    if !root.try_exists()? {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut result = Vec::new();
    let mut errors = Vec::new();
    // Read-only recovery still works if maintenance cannot take the lock.
    let lock = retention::lock(root)
        .map_err(|error| errors.push(error.to_string()))
        .ok();
    let mut sent = Vec::new();
    for entry in fs::read_dir(root)? {
        let inspect = || -> Result<()> {
            let entry = entry?;
            if !entry.file_type()?.is_dir() || Outbox::new(entry.path()).latest()? == 0 {
                return Ok(());
            }
            let (store, mut draft) = Outbox::load(entry.path())?;
            restore(&mut draft)?;
            if draft.sent {
                let modified = store
                    .directory
                    .join(format!("{}.json", store.revision))
                    .metadata()?
                    .modified()?;
                sent.push((modified, store));
            } else {
                result.push((store, draft));
            }
            Ok(())
        };
        if let Err(error) = inspect() {
            errors.push(format!(
                "Couldn't reopen a saved Feedback draft: {error}. Its files have been kept."
            ));
        }
    }
    if lock.is_some() {
        sent.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.directory.cmp(&a.1.directory))
        });
        let sent = sent
            .iter()
            .enumerate()
            .map(|(index, (_, store))| (store, index >= retention::SENT_LIMIT));
        let unsent = result.iter().map(|(store, _)| (store, false));
        for (store, retire) in sent.chain(unsent) {
            if let Err(error) = retention::prune::<T>(store, retire) {
                errors.push(format!("Could not prune Feedback history: {error}"));
            }
        }
    }
    result.sort_by(|a, b| a.0.directory.cmp(&b.0.directory));
    Ok((result, errors))
}
