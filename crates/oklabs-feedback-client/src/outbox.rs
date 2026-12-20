//! Immutable draft revisions. Recovery never sends a report.
use crate::MAX_IMAGE;
use anyhow::{ensure, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::SystemTime,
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
    /// Publish a revision. After a valid receipt set `sent` to remove the draft
    /// from discovery while retaining its local history.
    pub fn save<T: Serialize>(
        &mut self,
        mut saved: Draft<T>,
        screenshot: Option<&[u8]>,
    ) -> Result<()> {
        fs::create_dir_all(&self.directory)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.directory, fs::Permissions::from_mode(0o700))?;
        }
        ensure!(
            self.latest()? == self.revision,
            "Feedback draft has a newer revision. Reopen it before editing or retrying."
        );
        if let Some(bytes) = screenshot {
            use sha2::{Digest, Sha256};
            ensure!(
                bytes.len() <= MAX_IMAGE,
                "Feedback screenshot exceeds its limit."
            );
            let name = format!("{:x}.png", Sha256::digest(bytes));
            if !self.directory.join(&name).try_exists()? {
                publish(&self.directory, &name, bytes)?;
            } else {
                ensure!(
                    read_bounded(&self.directory.join(&name), MAX_IMAGE as u64)? == bytes,
                    "Saved screenshot changed. Its files have been kept."
                );
            }
            saved.screenshot = Some(name);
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
        Ok(())
    }
    /// Commit the draft before starting the request. A process exit during the
    /// request leaves the revision uncertain, so discovery never schedules a retry.
    pub fn begin_send<T: Serialize>(
        &mut self,
        mut draft: Draft<T>,
        screenshot: Option<&[u8]>,
    ) -> Result<()> {
        ensure!(!draft.sent, "Feedback draft was already sent.");
        draft.delivery.check_retry()?;
        draft.delivery = DeliveryState::Uncertain;
        self.save(draft, screenshot)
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
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        // A corrupt committed draft is visible as an error, never silently
        // treated as an empty draft or overwritten by a newly allocated one.
        if Outbox::new(entry.path()).latest()? == 0 {
            continue;
        }
        match Outbox::load(entry.path()).and_then(|(store, mut draft)| {
            restore(&mut draft)?;
            Ok((store, draft))
        }) {
            Ok(loaded) if !loaded.1.sent => result.push(loaded),
            Ok(_) => {}
            Err(error) => errors.push(format!(
                "Couldn't reopen a saved Feedback draft: {error}. Its files have been kept."
            )),
        }
    }
    result.sort_by(|a, b| a.0.directory.cmp(&b.0.directory));
    Ok((result, errors))
}

/// Persist an absolute time for HTTP-date and delta-seconds alike, so a
/// restart does not reset a rate limit's delay.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryAfter(pub chrono::DateTime<chrono::Utc>);
impl RetryAfter {
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        let time = if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
            let delay = chrono::TimeDelta::try_seconds(value.parse().ok()?)?;
            chrono::DateTime::<chrono::Utc>::from(SystemTime::now()).checked_add_signed(delay)?
        } else {
            chrono::DateTime::parse_from_rfc2822(value).ok()?.to_utc()
        };
        Some(Self(time))
    }
}
impl std::fmt::Display for RetryAfter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0.format("%Y-%m-%d %H:%M:%S UTC"))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeliveryState {
    #[default]
    Draft,
    Uncertain,
    RateLimited(Option<RetryAfter>),
}
impl DeliveryState {
    /// Check an explicit retry before preparing attachments. A missing or
    /// expired deadline permits user action, never automatic resubmission.
    pub fn check_retry(self) -> Result<()> {
        if let Self::RateLimited(Some(deadline)) = self {
            ensure!(
                chrono::DateTime::<chrono::Utc>::from(SystemTime::now()) >= deadline.0,
                "Feedback is rate limited. Retry after {deadline}."
            );
        }
        Ok(())
    }

    fn is_draft(&self) -> bool {
        *self == Self::Draft
    }
}
