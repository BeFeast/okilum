#![cfg(target_os = "linux")]
//! Linux AppImage updater. Production trust and endpoint cannot be overridden.
use anyhow::{ensure, Context, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{Read, Seek},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::LazyLock,
    time::{Duration, Instant},
};

pub mod channel;
pub mod desktop;
mod doh;
pub mod failed_update;
pub mod installation;
mod launch_notice;
#[cfg(test)]
mod logout_tests;
pub mod refusal_guard;
pub mod tmp_cleanup;
pub mod unpacked;
#[macro_use]
pub mod recovery;
pub mod xdg;
pub use failed_update::{
    decide_release, BuildIdentity, FailedUpdate, FailedUpdateTracker, ReleasePolicy,
    RollbackEventOutcome, FAILED_LAST_TIME_SENTENCE, MANUAL_RESTORED_MESSAGE, RESTORED_MESSAGE,
};
pub use launch_notice::{take_launch_notice, LaunchNotice, Refusal};
pub use recovery::{
    cli_restore_previous_update, enter_managed, EnterManaged, RESTORE_FLAG, ROLLED_BACK_ENV,
};
pub use refusal_guard::{
    BeginCheck, CheckId, CheckNotice, GuardDecision, QueuedManual, RefusalGuard, RefuseOutcome,
    RefuseStatus, StageClaim,
};
pub use tmp_cleanup::{cleanup_stale_extractions, spawn_cleanup_stale_extractions};

pub const FINGERPRINT: &str = "7FFE9F27ECC8E253E45BAEA08AACBFB2C9E47882";
const ORIGIN: &str = "https://updates.befeast.com/";
const IMAGE: &str = "Okilum-x86_64.AppImage";
const MAX_IMAGE: u64 = 2 * 1024 * 1024 * 1024;
const KEY: &str = include_str!("../../../scripts/arch/okilum-signing-key.asc");

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Release {
    pub schema: u64,
    pub platform: String,
    pub channel: String,
    pub build: u64,
    pub version: String,
    pub source: String,
    pub filename: String,
    pub sha256: String,
    pub size: u64,
    pub key: String,
    pub fingerprint: String,
    pub provenance_sha256: String,
}

impl Release {
    fn validate(&self, channel: &str) -> Result<()> {
        self.validate_authority(channel, FINGERPRINT)
    }
    fn validate_authority(&self, channel: &str, fingerprint: &str) -> Result<()> {
        ensure!(
            self.schema == 1 && self.platform == "linux-appimage",
            "Unsupported release format"
        );
        ensure!(
            self.channel == channel && matches!(channel, "beta" | "stable"),
            "Release channel mismatch"
        );
        ensure!(
            self.build > 5000 && self.version == format!("0.1.{}", self.build),
            "Release build/version mismatch"
        );
        ensure!(
            hex(&self.source, 40) && hex(&self.sha256, 64) && hex(&self.provenance_sha256, 64),
            "Invalid source/checksum"
        );
        ensure!(
            self.filename == IMAGE
                && self.key == format!("okilum/linux/builds/{}/{IMAGE}", self.build),
            "Invalid immutable payload path"
        );
        ensure!(
            self.fingerprint == fingerprint && self.size > 0 && self.size <= MAX_IMAGE,
            "Invalid signing authority or size"
        );
        Ok(())
    }
}
fn hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub(crate) fn sha(path: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    std::io::copy(&mut File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

const STAGE_PREFIX: &str = ".okilum-update-";
const STAGE_TARGET_FILE: &str = "target.json";
const MAX_STAGE_TARGET_BYTES: u64 = 4096;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct StageTarget {
    schema: u64,
    name_b64: String,
    name_sha256: String,
}

impl StageTarget {
    fn for_target(target: &Path) -> Result<Self> {
        let name = target.file_name().context("Missing AppImage name")?;
        let bytes = name.as_bytes();
        ensure!(!bytes.is_empty(), "Missing AppImage name");
        Ok(Self {
            schema: 1,
            name_b64: base64::engine::general_purpose::STANDARD.encode(bytes),
            name_sha256: format!("{:x}", Sha256::digest(bytes)),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StageBinding {
    Owned,
    OtherOrInvalid,
    Unproven,
}

fn parse_stage_digest(name: &OsStr) -> Option<&str> {
    let rest = name.to_str()?.strip_prefix(STAGE_PREFIX)?;
    let (digest, suffix) = rest.split_once('-')?;
    (hex(digest, 64) && !suffix.is_empty()).then_some(digest)
}

/// Publish a complete owner-only file only after its contents are durable.
fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let parent = path.parent().context("Missing parent")?;
    let mut file = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o600))
        .tempfile_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

fn classify_stage_binding(stage: &Path, target: &Path) -> StageBinding {
    let Ok(expected) = StageTarget::for_target(target) else {
        return StageBinding::OtherOrInvalid;
    };
    let name_digest = stage.file_name().and_then(parse_stage_digest);
    if let Some(digest) = name_digest {
        if digest != expected.name_sha256 {
            return StageBinding::OtherOrInvalid;
        }
    }
    let binding_path = stage.join(STAGE_TARGET_FILE);
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&binding_path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return if name_digest.is_none() {
                StageBinding::Unproven
            } else {
                StageBinding::OtherOrInvalid
            };
        }
        Err(_) => return StageBinding::OtherOrInvalid,
    };
    let Ok(metadata) = file.metadata() else {
        return StageBinding::OtherOrInvalid;
    };
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
        || metadata.len() > MAX_STAGE_TARGET_BYTES
    {
        return StageBinding::OtherOrInvalid;
    }
    let mut bytes = Vec::new();
    if file
        .take(MAX_STAGE_TARGET_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > MAX_STAGE_TARGET_BYTES
    {
        return StageBinding::OtherOrInvalid;
    }
    let Ok(parsed) = serde_json::from_slice::<StageTarget>(&bytes) else {
        return StageBinding::OtherOrInvalid;
    };
    if parsed.schema == 1
        && parsed.name_b64 == expected.name_b64
        && parsed.name_sha256 == expected.name_sha256
        && name_digest == Some(expected.name_sha256.as_str())
    {
        StageBinding::Owned
    } else {
        StageBinding::OtherOrInvalid
    }
}

fn is_private_stage_dir(path: &Path) -> Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    Ok(metadata.is_dir()
        && metadata.uid() == unsafe { libc::geteuid() }
        && metadata.mode() & 0o777 == 0o700)
}

// The producer and confirm_startup share the owner-only receipt contract.
// tempfile directories otherwise default to 0777 masked by the caller's umask.
fn stage_directory(target: &Path) -> Result<tempfile::TempDir> {
    let parent = target.parent().context("Missing AppImage parent")?;
    let binding = StageTarget::for_target(target)?;
    let prefix = format!("{STAGE_PREFIX}{}-", binding.name_sha256);
    let directory = tempfile::Builder::new()
        .prefix(&prefix)
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    write_private_atomic(
        &directory.path().join(STAGE_TARGET_FILE),
        &serde_json::to_vec(&binding)?,
    )?;
    Ok(directory)
}

pub(crate) fn update_lock_path(path: &Path) -> Result<PathBuf> {
    let parent = path.parent().context("Missing AppImage parent")?;
    let name = path.file_name().context("Missing AppImage name")?;
    let mut lock_name = OsString::from(".");
    lock_name.push(name);
    lock_name.push(".update-lock");
    Ok(parent.join(lock_name))
}

fn update_lock(path: &Path) -> Result<File> {
    #[cfg(test)]
    let _integration_serial = crate::recovery::shell_test_lock();
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(update_lock_path(path)?)?;
    let metadata = lock.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.nlink() == 1
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o077 == 0,
        "Unsafe AppImage update lock"
    );
    ensure!(
        unsafe {
            libc::flock(
                std::os::fd::AsRawFd::as_raw_fd(&lock),
                libc::LOCK_EX | libc::LOCK_NB,
            )
        } == 0,
        "Another AppImage updater is active"
    );
    Ok(lock)
}

#[cfg(test)]
fn private_stages(parent: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        if !entry
            .file_name()
            .as_bytes()
            .starts_with(STAGE_PREFIX.as_bytes())
        {
            continue;
        }
        let path = entry.path();
        if is_private_stage_dir(&path)? {
            paths.push(path);
        }
    }
    Ok(paths)
}

pub(crate) fn owned_stages(target: &Path) -> Result<Vec<PathBuf>> {
    let parent = target.parent().context("Missing AppImage parent")?;
    let expected = StageTarget::for_target(target)?;
    let mut paths = Vec::new();
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        if parse_stage_digest(&entry.file_name()) != Some(expected.name_sha256.as_str()) {
            continue;
        }
        let path = entry.path();
        if is_private_stage_dir(&path)?
            && classify_stage_binding(&path, target) == StageBinding::Owned
        {
            paths.push(path);
        }
    }
    Ok(paths)
}

/// Remove an abandoned updater-created link or restore an interrupted
/// post-rename replacement when no live probe is active (#3309).
pub fn recover_interrupted() -> Result<()> {
    let path = PathBuf::from(std::env::var_os("APPIMAGE").context("Not an AppImage launch")?);
    recover_interrupted_at(&path)
}
fn recover_interrupted_at(path: &Path) -> Result<()> {
    recovery::recover_interrupted_at_path(path)
}

// Called while holding this target's update lock.
fn prune_stages(target: &Path) -> Result<()> {
    let parent = target.parent().context("Missing AppImage parent")?;
    let stages = owned_stages(target)?;
    let active = recovery::referenced_stage(target)?;
    let mut completed = Vec::new();
    let mut interrupted = Vec::new();
    for stage in &stages {
        if let Ok(metadata) = fs::symlink_metadata(stage.join("completed")) {
            if metadata.is_file() {
                completed.push((metadata.modified()?, stage));
                continue;
            }
        }
        if fs::symlink_metadata(stage.join("previous.AppImage"))
            .is_ok_and(|metadata| metadata.is_file())
        {
            interrupted.push((fs::symlink_metadata(stage)?.modified()?, stage));
        }
    }
    completed.sort();
    interrupted.sort();
    let retained = completed.last().map(|(_, stage)| *stage);
    let recovery = interrupted.last().map(|(_, stage)| *stage);
    for stage in &stages {
        if Some(stage) != retained && Some(stage) != recovery && active.as_ref() != Some(stage) {
            fs::remove_dir_all(stage)
                .with_context(|| format!("Remove old update stage {}", stage.display()))?;
        }
    }
    File::open(parent)?.sync_all()?;
    Ok(())
}

/// APPIMAGE must designate the original regular user-owned file, never the
/// extracted executable. Symlinks and hardlinked installs require manual updates.
#[derive(Debug)]
pub struct Target {
    pub path: PathBuf,
    dev: u64,
    ino: u64,
    mode: u32,
    hash: String,
}
impl Target {
    /// The installed AppImage, to prepare an update of it.
    pub fn detect() -> Result<Self> {
        Self::open(&Self::launched()?)
    }
    fn launched() -> Result<PathBuf> {
        let path = std::env::var_os("APPIMAGE").context("Not an AppImage launch")?;
        Ok(path.into())
    }
    pub fn open(path: &Path) -> Result<Self> {
        let target = Self::identify(path)?;
        // Linux forbids write-opening a running executable (ETXTBSY), while
        // replacing its directory entry is supported. Never write-open it.
        // An actual create in the parent is necessary: access bits alone do not
        // establish whether rename is permitted (read-only mounts, ACLs).
        let probe = tempfile::NamedTempFile::new_in(path.parent().context("Missing parent")?)?;
        drop(probe);
        Ok(target)
    }
    /// Which file this is. Writes nothing, so it also answers on a disk where no
    /// file can be created (#4253).
    fn identify(path: &Path) -> Result<Self> {
        ensure!(path.is_absolute(), "APPIMAGE path must be absolute");
        let m = fs::symlink_metadata(path)?;
        ensure!(
            m.is_file() && m.nlink() == 1 && m.uid() == unsafe { libc::geteuid() },
            "AppImage must be a regular file owned by you, without links"
        );
        ensure!(
            m.permissions().mode() & 0o111 != 0 && m.permissions().mode() & 0o222 != 0,
            "AppImage is not writable/executable"
        );
        Ok(Self {
            path: path.to_owned(),
            dev: m.dev(),
            ino: m.ino(),
            mode: m.mode() & 0o777,
            hash: sha(path)?,
        })
    }
    fn unchanged(&self) -> Result<()> {
        let m = fs::symlink_metadata(&self.path)?;
        ensure!(
            m.is_file()
                && m.dev() == self.dev
                && m.ino() == self.ino
                && sha(&self.path)? == self.hash,
            "Original AppImage changed; check again"
        );
        Ok(())
    }
}

fn client_builder() -> reqwest::blocking::ClientBuilder {
    reqwest::blocking::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(300))
}

fn client() -> Result<reqwest::blocking::Client> {
    Ok(client_builder().build()?)
}

fn resolved_client(addrs: &[std::net::SocketAddr]) -> Result<reqwest::blocking::Client> {
    // A DNS override changes only the addresses. The HTTPS URL still selects
    // the SNI and the certificate name to verify.
    Ok(client_builder()
        .no_proxy()
        .resolve_to_addrs(doh::UPDATE_HOST, addrs)
        .build()?)
}

#[derive(Clone, Default)]
pub struct UpdateHttp {
    resolved: Option<reqwest::blocking::Client>,
    used_fallback_dns: bool,
}

impl UpdateHttp {
    pub fn for_check(allow_doh: bool, deadline: Instant) -> Result<Self> {
        let Some(resolution) = doh::resolve_update_host(allow_doh, deadline)? else {
            return Ok(Self::default());
        };
        Ok(Self {
            resolved: Some(resolved_client(&resolution.addrs)?),
            used_fallback_dns: resolution.used_fallback_dns,
        })
    }

    pub fn used_fallback_dns(&self) -> bool {
        self.used_fallback_dns
    }
}

// Keep the runtime alive across requests. Dropping the last blocking client
// can wait for system DNS even after the request itself timed out.
static METADATA_CLIENT: LazyLock<Result<reqwest::blocking::Client>> = LazyLock::new(client);

fn fetch_metadata(
    key: &str,
    path: &Path,
    limit: u64,
    http: &UpdateHttp,
    deadline: Instant,
) -> Result<()> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    ensure!(!remaining.is_zero(), "The update check timed out");
    let fetch = || -> Result<()> {
        let http = match &http.resolved {
            Some(client) => client,
            None => METADATA_CLIENT.as_ref().map_err(|error| {
                anyhow::anyhow!("Could not create the update HTTP client: {error}")
            })?,
        };
        let response = http
            .get(format!("{ORIGIN}{key}"))
            .timeout(remaining)
            .send()?
            .error_for_status()?;
        let mut bytes = Vec::new();
        response.take(limit + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= limit, "Download exceeds size limit");
        fs::write(path, bytes)?;
        Ok(())
    };
    let result = fetch();
    ensure!(
        Instant::now() < deadline
            && !result
                .as_ref()
                .is_err_and(|error| error.chain().any(|cause| {
                    cause
                        .downcast_ref::<reqwest::Error>()
                        .is_some_and(reqwest::Error::is_timeout)
                })),
        "The update check timed out"
    );
    result
}

fn download(key: &str, path: &Path, limit: u64) -> Result<()> {
    download_controlled(
        key,
        path,
        limit,
        &UpdateHttp::default(),
        &std::sync::atomic::AtomicBool::new(false),
        |_| {},
    )
}
fn copy_download(
    mut input: impl std::io::Read,
    mut output: impl std::io::Write,
    limit: u64,
    cancelled: &std::sync::atomic::AtomicBool,
    progress: impl Fn(u8),
) -> Result<()> {
    use std::sync::atomic::Ordering;
    let mut count = 0u64;
    let mut buffer = [0; 64 * 1024];
    loop {
        ensure!(
            !cancelled.load(Ordering::Acquire),
            "Update download cancelled"
        );
        let n = input.read(&mut buffer)?;
        ensure!(
            !cancelled.load(Ordering::Acquire),
            "Update download cancelled"
        );
        if n == 0 {
            break;
        }
        count += n as u64;
        ensure!(count <= limit, "Download exceeds size limit");
        output.write_all(&buffer[..n])?;
        progress(((u128::from(count) * 100 / u128::from(limit.max(1))).min(100)) as u8);
    }
    output.flush()?;
    Ok(())
}
fn download_controlled(
    key: &str,
    path: &Path,
    limit: u64,
    http: &UpdateHttp,
    cancelled: &std::sync::atomic::AtomicBool,
    progress: impl Fn(u8),
) -> Result<()> {
    ensure!(
        !cancelled.load(std::sync::atomic::Ordering::Acquire),
        "Update download cancelled"
    );
    let request = match &http.resolved {
        Some(client) => client.get(format!("{ORIGIN}{key}")),
        None => client()?.get(format!("{ORIGIN}{key}")),
    };
    let response = request.send()?.error_for_status()?;
    ensure!(
        response.content_length().is_none_or(|n| n <= limit),
        "Download exceeds size limit"
    );
    let mut output = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    copy_download(response, &mut output, limit, cancelled, progress)?;
    output.sync_all()?;
    Ok(())
}

/// A private keyring and empty homedir exclude user keyrings and network key lookup.
fn verify_authority(
    gpgv: &Path,
    data: &Path,
    sig: &Path,
    directory: &Path,
    public_key: &str,
    fingerprint: &str,
    deadline: Option<Instant>,
) -> Result<()> {
    let armored: String = public_key
        .lines()
        .skip_while(|l| !l.is_empty())
        .skip(1)
        .take_while(|l| !l.starts_with('=') && !l.starts_with('-'))
        .collect();
    let key = base64::engine::general_purpose::STANDARD.decode(armored)?;
    let keyring = directory.join("trusted.gpg");
    fs::write(&keyring, key)?;
    let mut verifier = Command::new(gpgv);
    verifier
        .args(["--homedir"])
        .arg(directory)
        .args(["--keyring"])
        .arg(&keyring)
        .args(["--status-fd", "1"])
        .arg(sig)
        .arg(data)
        .env_remove("GNUPGHOME");
    let (exit, stdout) = if let Some(deadline) = deadline {
        verifier_output_before(&mut verifier, directory, deadline)?
    } else {
        let output = verifier
            .output()
            .context("Packaged signature verifier could not run")?;
        (output.status, output.stdout)
    };
    ensure!(exit.success(), "Release signature verification failed");
    let status = String::from_utf8(stdout)?;
    ensure!(
        status.lines().any(|line| {
            let fields: Vec<_> = line.split_whitespace().collect();
            fields.len() >= 3
                && fields[0] == "[GNUPG:]"
                && fields[1] == "VALIDSIG"
                && (fields[2] == fingerprint || fields.last() == Some(&fingerprint))
        }),
        "Signature is not from the pinned Linux release authority"
    );
    Ok(())
}

fn verifier_output_before(
    verifier: &mut Command,
    directory: &Path,
    deadline: Instant,
) -> Result<(std::process::ExitStatus, Vec<u8>)> {
    ensure!(Instant::now() < deadline, "The update check timed out");
    // A file lets the verifier finish even when status exceeds a pipe buffer.
    let mut stdout = tempfile::tempfile_in(directory)?;
    let mut child = verifier
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(Stdio::null())
        .spawn()
        .context("Packaged signature verifier could not run")?;
    let exit = loop {
        match child.try_wait() {
            Ok(Some(exit)) => break exit,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            result => {
                let _ = child.kill();
                let _ = child.wait();
                result.context("Could not wait for the packaged signature verifier")?;
                anyhow::bail!("The update check timed out");
            }
        }
    };
    stdout.rewind()?;
    let mut status = Vec::new();
    stdout.read_to_end(&mut status)?;
    Ok((exit, status))
}

pub fn check(
    beta: bool,
    current: u64,
    gpgv: &Path,
    http: &UpdateHttp,
    deadline: Instant,
) -> Result<Option<Release>> {
    let channel = if beta { "beta" } else { "stable" };
    let release = descriptor(
        &format!("okilum/linux/{channel}/latest.json"),
        channel,
        gpgv,
        http,
        deadline,
    )?;
    Ok(newer_release(release, current))
}

fn newer_release(release: Release, current: u64) -> Option<Release> {
    (release.build > current).then_some(release)
}

fn descriptor(
    key: &str,
    channel: &str,
    gpgv: &Path,
    http: &UpdateHttp,
    deadline: Instant,
) -> Result<Release> {
    let dir = tempfile::tempdir()?;
    let descriptor = dir.path().join("release.json");
    let sig = dir.path().join("release.json.sig");
    fetch_metadata(key, &descriptor, 64 * 1024, http, deadline)?;
    fetch_metadata(&format!("{key}.sig"), &sig, 16 * 1024, http, deadline)?;
    verify_authority(
        gpgv,
        &descriptor,
        &sig,
        dir.path(),
        KEY,
        FINGERPRINT,
        Some(deadline),
    )?;
    let release: Release = serde_json::from_slice(&fs::read(descriptor)?)?;
    release.validate(channel)?;
    Ok(release)
}

/// Exclusive `flock` guard for an unarmed `Staged` update.
///
/// Dropping an unarmed guard explicitly calls `LOCK_UN` before closing the
/// descriptor so a child process forked while the lock was held (for example
/// background unpack between `fork` and `exec`) cannot keep the lock alive via
/// its inherited duplicate descriptor (#4460). When arming hands the lock to
/// the apply helper on fd 9, `hand_off` closes only the parent's descriptor
/// without unlocking.
pub(crate) struct UpdateLock(Option<File>);

impl UpdateLock {
    #[cfg(test)]
    pub(crate) fn from_file(file: File) -> Self {
        Self(Some(file))
    }

    fn acquire(path: &Path) -> Result<Self> {
        Ok(Self(Some(update_lock(path)?)))
    }

    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        use std::os::fd::AsRawFd;
        self.0
            .as_ref()
            .expect("UpdateLock used after handoff")
            .as_raw_fd()
    }

    fn hand_off(mut self) {
        drop(self.0.take());
    }

    fn matches_path(&self, path: &Path) -> Result<bool> {
        let Some(lock) = self.0.as_ref() else {
            return Ok(false);
        };
        let held = lock.metadata()?;
        let current = match fs::symlink_metadata(update_lock_path(path)?) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        Ok(current.is_file()
            && current.nlink() == 1
            && current.uid() == unsafe { libc::geteuid() }
            && current.mode() & 0o077 == 0
            && current.dev() == held.dev()
            && current.ino() == held.ino())
    }
}

impl Drop for UpdateLock {
    fn drop(&mut self) {
        if let Some(file) = self.0.take() {
            use std::os::fd::AsRawFd;
            unsafe {
                libc::flock(file.as_raw_fd(), libc::LOCK_UN);
            }
        }
    }
}

/// Staging is ephemeral until an explicit restart. Crash before restart leaves
/// the installed file intact. The private sibling directory survives apply and
/// holds the old executable plus a recovery log. The next preparation retains
/// the newest completed transaction plus one interrupted replacement's recovery
/// copy, removing older private stages.
pub struct Staged {
    directory: tempfile::TempDir,
    target: Target,
    release: Release,
    lock: UpdateLock,
}
impl Staged {
    /// Identity authenticated before this unarmed stage was published Ready.
    pub fn release(&self) -> &Release {
        &self.release
    }

    /// The folder of the installed file, where arming writes too.
    pub fn folder(&self) -> Option<&Path> {
        self.target.path.parent()
    }

    pub fn prepare(target: Target, release: Release, beta: bool, gpgv: &Path) -> Result<Self> {
        release.validate(if beta { "beta" } else { "stable" })?;
        Self::prepare_with(target, release, gpgv, KEY, FINGERPRINT, download)
    }
    /// Prepare `release`, in place of the unarmed `waiting` update if there is
    /// one: its held lock goes straight to the new preparation. So a child
    /// forked meanwhile, which holds a copy until `exec`, cannot refuse it, and
    /// no other updater can enter in between (#4460).
    ///
    /// Failure or cancellation removes both private stages and releases the
    /// lock. Nothing is applied until the separate explicit `arm` operation.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_cancellable(
        waiting: Option<Self>,
        target: Target,
        release: Release,
        beta: bool,
        gpgv: &Path,
        http: &UpdateHttp,
        cancelled: &std::sync::atomic::AtomicBool,
        progress: impl Fn(u8),
    ) -> Result<Self> {
        release.validate(if beta { "beta" } else { "stable" })?;
        let image_key = release.key.clone();
        let fetch = |key: &str, path: &Path, limit: u64| {
            download_controlled(key, path, limit, http, cancelled, |percent| {
                if key == image_key {
                    progress(percent);
                }
            })
        };
        match waiting {
            Some(waiting) => waiting.replace_with(target, release, gpgv, KEY, FINGERPRINT, fetch),
            None => Self::prepare_with(target, release, gpgv, KEY, FINGERPRINT, fetch),
        }
    }
    fn prepare_with(
        target: Target,
        release: Release,
        gpgv: &Path,
        public_key: &str,
        fingerprint: &str,
        fetch: impl Fn(&str, &Path, u64) -> Result<()>,
    ) -> Result<Self> {
        let lock = UpdateLock::acquire(&target.path)?;
        Self::prepare_locked(lock, target, release, gpgv, public_key, fingerprint, fetch)
    }
    fn replace_with(
        self,
        target: Target,
        release: Release,
        gpgv: &Path,
        public_key: &str,
        fingerprint: &str,
        fetch: impl Fn(&str, &Path, u64) -> Result<()>,
    ) -> Result<Self> {
        let Self {
            directory: old_directory,
            target: old_target,
            lock: old_lock,
            ..
        } = self;
        // Remove the superseded unarmed stage before pruning or downloading
        // the replacement so disk space is freed and prune_stages cannot race
        // with TempDir::drop.
        drop(old_directory);
        let lock = if old_target.path == target.path && old_lock.matches_path(&target.path)? {
            old_lock
        } else {
            drop(old_lock);
            UpdateLock::acquire(&target.path)?
        };
        Self::prepare_locked(lock, target, release, gpgv, public_key, fingerprint, fetch)
    }
    fn prepare_locked(
        lock: UpdateLock,
        target: Target,
        release: Release,
        gpgv: &Path,
        public_key: &str,
        fingerprint: &str,
        fetch: impl Fn(&str, &Path, u64) -> Result<()>,
    ) -> Result<Self> {
        target.unchanged()?;
        prune_stages(&target.path)?;
        let directory = stage_directory(&target.path)?;
        let image = directory.path().join("new.AppImage");
        let sig = directory.path().join("payload.sig");
        fetch(&release.key, &image, release.size)?;
        fetch(&format!("{}.sig", release.key), &sig, 16 * 1024)?;
        verify_authority(
            gpgv,
            &image,
            &sig,
            directory.path(),
            public_key,
            fingerprint,
            None,
        )?;
        ensure!(
            fs::metadata(&image)?.len() == release.size && sha(&image)? == release.sha256,
            "AppImage size/checksum mismatch"
        );
        // Check the signed provenance as well as the descriptor's executable identity.
        let provenance = directory.path().join("provenance.json");
        let provenance_key = release.key.replace(IMAGE, "provenance.json");
        fetch(&provenance_key, &provenance, 64 * 1024)?;
        ensure!(
            sha(&provenance)? == release.provenance_sha256,
            "Provenance checksum mismatch"
        );
        let provenance_hash: serde_json::Value = serde_json::from_slice(&fs::read(&provenance)?)?;
        let expected_build = release.build.to_string();
        ensure!(
            provenance_hash["source_sha"] == release.source
                && provenance_hash["build_version"].as_str() == Some(expected_build.as_str())
                && provenance_hash["release_version"] == release.version
                && provenance_hash["sha256"] == release.sha256,
            "Payload provenance identity mismatch"
        );
        fs::set_permissions(&image, fs::Permissions::from_mode(target.mode))?;
        File::open(&image)?.sync_all()?;
        Ok(Self {
            directory,
            target,
            release,
            lock,
        })
    }
    /// Must only be called after editors and window state have been protected.
    /// A bounded external helper waits for normal application shutdown before
    /// replacing the file. No user command/path is interpolated into shell code.
    pub fn arm(self, args: &[std::ffi::OsString]) -> Result<PathBuf> {
        self.arm_with(args, true)
    }

    /// `leave_service` is false only in tests, which must not ask systemd.
    #[allow(clippy::zombie_processes)] // Helper deliberately outlives the quitting GUI.
    fn arm_with(self, args: &[std::ffi::OsString], leave_service: bool) -> Result<PathBuf> {
        let log = self.record_transaction()?;
        let dir = self.directory.path();
        let mut note = log.try_clone()?;
        // Keep the flock across shutdown until the helper has finished.
        let mut command = helper_command(apply_script());
        command
            .arg(recovery::process_identity(std::process::id()))
            .arg(&self.target.path)
            .arg(dir)
            .arg(&self.release.sha256)
            .arg(&self.target.hash)
            .args(args)
            .stdout(log.try_clone()?)
            .stderr(log);
        let (_helper, outcome) = start_helper(command, self.lock.as_raw_fd(), leave_service)?;
        self.lock.hand_off();
        if let Some(outcome) = outcome {
            use std::io::Write;
            let _ = writeln!(note, "{outcome}");
            eprintln!("AppImage updater: {outcome}");
        }
        let path = self.directory.keep();
        Ok(path)
    }

    /// Everything the helper, and any start after it, needs on disk before the
    /// swap. An error leaves the installed file and its records as they are.
    fn record_transaction(&self) -> Result<File> {
        self.target.unchanged()?;
        recovery::validate_apply_state_target(&self.target.path)?;
        installation::require_current_launcher(&self.target.path)
            .context("Could not refresh the Okilum launcher")?;
        let previous_build = installation::recorded_build_for(&self.target.path);
        // An older external launcher copy must not replace these bytes between
        // apply and the new process's startup confirmation (#2455). Starts of
        // the confirmed build rely on this record as well (#4238).
        installation::note_incoming(
            &self.target.path,
            &self.directory.path().join("new.AppImage"),
            self.release.build,
        )
        .context("AppImage installation record")?;
        let dir = self.directory.path();
        ensure!(
            sha(&dir.join("new.AppImage"))? == self.release.sha256,
            "Staged payload changed"
        );
        fs::hard_link(&self.target.path, dir.join("previous.AppImage"))?;
        fs::write(
            dir.join("expected.json"),
            serde_json::to_vec(&self.release)?,
        )?;
        File::open(dir.join("expected.json"))?.sync_all()?;
        write_private_atomic(&dir.join("expected-sha256"), self.release.sha256.as_bytes())?;
        write_private_atomic(&dir.join("previous-sha256"), self.target.hash.as_bytes())?;
        if let Some(build) = previous_build {
            installation::write_build_record(
                &dir.join("previous-build-record"),
                build,
                &dir.join("previous.AppImage"),
            )?;
            write_private_atomic(&dir.join("previous-build"), build.to_string().as_bytes())?;
        }
        write_private_atomic(
            &dir.join("expected-build"),
            self.release.build.to_string().as_bytes(),
        )?;
        if let Some(build) = unpacked::runnable_build(&self.target.path) {
            unpacked::record_previous_unpacked_build(dir, build)?;
        }
        File::open(dir)?.sync_all()?;
        File::open(self.target.path.parent().unwrap())?.sync_all()?;
        let log = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join("apply.log"))?;
        Ok(log)
    }
}

/// The APPLY helper process: `/bin/sh -c <script> okilum-appimage-update`.
/// Callers append the positional arguments and stdout/stderr, then spawn it
/// with [`start_helper`], which installs its descriptors.
fn helper_command(script: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(script)
        .arg("okilum-appimage-update")
        .stdin(Stdio::null())
        .env_remove("APPIMAGE")
        .env_remove("APPDIR")
        .env_remove("LD_LIBRARY_PATH")
        // An earlier rollback's notice must not follow this update (#4088).
        .env_remove(recovery::ROLLED_BACK_ENV)
        .env_remove(launch_notice::UPDATE_REFUSED_ENV);
    // Synthetic probes exit immediately, including under a real user manager.
    // Only tests with a fake dialog provider should reach a desktop.
    #[cfg(test)]
    command.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
    command
}

/// Spawn the helper with the transaction lock as fd 9, held at APPLY's gate
/// (fd 8), and no other inherited descriptor; place it outside the app's
/// systemd service unit when `leave_service` is set, then release the gate.
/// Until released the helper runs shell builtins only, so it has no child
/// process that a move of its PID would leave behind in the service (#3077).
/// The gate also opens if this process dies: its write end closes with it.
///
/// If the helper cannot leave a service unit that would kill it when the app
/// exits, it is stopped at the gate (APPLY's trap removes the unapplied
/// backup link) and an error is returned while the app is still open.
fn start_helper(
    mut command: Command,
    lock_fd: std::os::fd::RawFd,
    leave_service: bool,
) -> Result<(std::process::Child, Option<String>)> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    let mut ends = [0; 2];
    ensure!(
        unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) } == 0,
        "helper gate: {}",
        std::io::Error::last_os_error()
    );
    let (gate_end, release) =
        unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
    // Command installs stdio on fds 0-2 before pre_exec runs, so a source on
    // one of them would be replaced first. Work from copies above stderr.
    let lock = above_stdio(lock_fd).context("helper lock descriptor")?;
    let gate = above_stdio(gate_end.as_raw_fd()).context("helper gate descriptor")?;
    drop(gate_end);
    let (lock_fd, gate_fd) = (lock.as_raw_fd(), gate.as_raw_fd());
    let open = open_descriptors();
    unsafe {
        command.pre_exec(move || {
            // #3076: the AppImage runtime keeps its mount directory open as a
            // non-CLOEXEC fd 1023 in this process. Inherited by the helper and
            // from there by the relaunched build, it kept the replaced image's
            // runtime and FUSE mount alive for the whole next session.
            inherit_no_descriptors(open.as_deref())?;
            place_descriptors([(lock_fd, 9), (gate_fd, 8)])
        });
    }
    let mut helper = command.spawn().context("Could not arm AppImage updater")?;
    drop((gate, lock));
    let outcome = if leave_service {
        match place_outside_service(helper.id()) {
            Ok(outcome) => outcome,
            Err(error) => {
                eprintln!("AppImage updater: helper stopped before apply: {error:#}");
                unsafe { libc::kill(helper.id() as libc::pid_t, libc::SIGTERM) };
                drop(release);
                let _ = helper.wait();
                return Err(error.context(
                    "Restart now would lose the update helper with this systemd service; \
                     quit Okilum and start it again outside the service (or with \
                     ExitType=cgroup), then retry",
                ));
            }
        }
    } else {
        None
    };
    drop(release);
    Ok((helper, outcome))
}

/// A close-on-exec copy of `fd` numbered above stderr.
fn above_stdio(fd: std::os::fd::RawFd) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if copy == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(copy) })
}

/// Install each `(source, target)` pair inheritable at its target, whatever
/// the overlap between sources and targets (a source may already sit on its
/// own or on another pair's target). Every source is first copied above all
/// targets, so no `dup2` can overwrite a source still to be placed; the copies
/// stay close-on-exec. Runs between fork and exec: async-signal-safe only.
fn place_descriptors<const N: usize>(
    pairs: [(std::os::fd::RawFd, std::os::fd::RawFd); N],
) -> std::io::Result<()> {
    let above = pairs.iter().map(|&(_, target)| target).max().unwrap_or(2) + 1;
    let mut copies = [-1; N];
    for (copy, &(source, _)) in copies.iter_mut().zip(&pairs) {
        *copy = unsafe { libc::fcntl(source, libc::F_DUPFD_CLOEXEC, above) };
        if *copy == -1 {
            return Err(std::io::Error::last_os_error());
        }
    }
    for (&copy, &(_, target)) in copies.iter().zip(&pairs) {
        // dup2 leaves the new descriptor without FD_CLOEXEC; clear it anyway.
        if unsafe { libc::dup2(copy, target) } == -1
            || unsafe { libc::fcntl(target, libc::F_SETFD, 0) } == -1
        {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// This process's open descriptors, read before fork (the child may not
/// allocate). The child inherits exactly this table plus close-on-exec
/// descriptors other threads open meanwhile. `None` without /proc.
fn open_descriptors() -> Option<Vec<std::os::fd::RawFd>> {
    let entries = fs::read_dir("/proc/self/fd").ok()?;
    Some(
        entries
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
            .collect(),
    )
}

/// Mark every descriptor above stderr close-on-exec. Runs between fork and
/// exec, so it only makes async-signal-safe calls.
fn inherit_no_descriptors(open: Option<&[std::os::fd::RawFd]>) -> std::io::Result<()> {
    // Linux 5.11+. Not yet exported by the libc crate.
    const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;
    let first: libc::c_uint = 3;
    let result = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            first,
            libc::c_uint::MAX,
            CLOSE_RANGE_CLOEXEC,
        )
    };
    if result == 0 {
        return Ok(());
    }
    scan_close_on_exec(open)
}

/// Kernels before 5.11 (or a filtered close_range): walk the descriptor
/// table read before fork, or every number up to the hard limit without it.
fn scan_close_on_exec(open: Option<&[std::os::fd::RawFd]>) -> std::io::Result<()> {
    match open {
        Some(open) => open
            .iter()
            .filter(|&&fd| fd > 2)
            .try_for_each(|&fd| mark_close_on_exec(fd)),
        None => {
            // No /proc: every number up to the hard limit, which also covers
            // descriptors opened before the soft limit was lowered.
            const CEILING: libc::rlim_t = 1 << 20;
            let mut limit = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            let last = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0 {
                limit.rlim_max.min(CEILING)
            } else {
                CEILING
            };
            (3..last as libc::c_int).try_for_each(mark_close_on_exec)
        }
    }
}

/// Set FD_CLOEXEC on `fd`; a descriptor that is not open is fine, an
/// interrupted call is retried and any other failure stops the spawn.
fn mark_close_on_exec(fd: std::os::fd::RawFd) -> std::io::Result<()> {
    let retry = |call: &dyn Fn() -> libc::c_int| loop {
        let result = call();
        if result != -1 {
            return Ok(result);
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINTR) {
            return Err(error);
        }
    };
    let flags = match retry(&|| unsafe { libc::fcntl(fd, libc::F_GETFD) }) {
        Ok(flags) => flags,
        Err(error) if error.raw_os_error() == Some(libc::EBADF) => return Ok(()),
        Err(error) => return Err(error),
    };
    if flags & libc::FD_CLOEXEC == 0 {
        retry(&|| unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) })?;
    }
    Ok(())
}

/// #3077: when Okilum runs as a systemd user *service* (`systemd-run --user`
/// without `--scope`, uwsm `-t service`) with the default `ExitType=main`,
/// systemd stops the unit as soon as the app exits for Restart now and kills
/// its whole cgroup, the helper included. Move the helper into its own
/// transient scope so the update does not depend on how the app was
/// launched. Desktop launchers that use scopes need nothing: `Ok(None)`.
/// When the move fails, a unit that keeps its remaining processes after the
/// app exits is still safe; any other unit is an error.
fn place_outside_service(helper: u32) -> Result<Option<String>> {
    let Some(unit) = service_unit()? else {
        return Ok(None);
    };
    match move_to_scope(helper, &unit) {
        Ok(scope) => Ok(Some(format!("Helper moved into {scope}"))),
        Err(error) => match unit_keeps_processes(&unit) {
            Ok(true) => Ok(Some(format!(
                "Helper stays in {unit}, which keeps it after the app exits ({error:#})"
            ))),
            Ok(false) => Err(error),
            Err(check) => Err(error.context(format!("{check:#}"))),
        },
    }
}

/// The systemd user service this process runs in, if any.
fn service_unit() -> Result<Option<String>> {
    let Some(own) = cgroup_of("self")? else {
        return Ok(None);
    };
    let leaf = own.rsplit('/').next().unwrap_or_default();
    Ok((leaf.ends_with(".service") && own.contains("/user@")).then(|| leaf.to_owned()))
}

/// Ask the user manager for a transient scope holding `helper` and confirm
/// the kernel moved it there.
fn move_to_scope(helper: u32, unit: &str) -> Result<String> {
    let scope = format!("okilum-update-{helper}.scope");
    let output = Command::new("busctl")
        .args([
            "--user",
            "--timeout=5",
            "call",
            "org.freedesktop.systemd1",
            "/org/freedesktop/systemd1",
            "org.freedesktop.systemd1.Manager",
            "StartTransientUnit",
            "ssa(sv)a(sa(sv))",
            &scope,
            "fail",
            "3",
            "PIDs",
            "au",
            "1",
            &helper.to_string(),
            "CollectMode",
            "s",
            "inactive-or-failed",
            "Description",
            "s",
            "Okilum AppImage update helper",
            "0",
        ])
        .stdin(Stdio::null())
        .env_remove("LD_LIBRARY_PATH")
        .output()
        .with_context(|| format!("could not run busctl to leave {unit}"))?;
    ensure!(
        output.status.success(),
        "busctl StartTransientUnit {scope} from {unit}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    // The job that moves the PID runs right after the call returns.
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        let current = cgroup_of(&helper.to_string())?;
        if current
            .as_deref()
            .is_some_and(|path| path.rsplit('/').next() == Some(scope.as_str()))
        {
            return Ok(scope);
        }
        ensure!(
            std::time::Instant::now() < deadline,
            "{scope} started but the helper is still in {}",
            current.unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Whether `unit` leaves its other processes running when its main process
/// exits: `ExitType=cgroup`, or a KillMode that does not kill the cgroup.
fn unit_keeps_processes(unit: &str) -> Result<bool> {
    let output = Command::new("systemctl")
        .args(["--user", "show", "-p", "ExitType", "-p", "KillMode", unit])
        .stdin(Stdio::null())
        .env_remove("LD_LIBRARY_PATH")
        .output()
        .with_context(|| format!("could not run systemctl to inspect {unit}"))?;
    ensure!(
        output.status.success(),
        "systemctl show {unit}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let text = String::from_utf8_lossy(&output.stdout);
    let value = |key: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
            .map(str::to_owned)
    };
    Ok(value("ExitType").as_deref() == Some("cgroup")
        || matches!(value("KillMode").as_deref(), Some("process" | "none")))
}

/// The unified-hierarchy cgroup path of a process, if it has one.
fn cgroup_of(pid: &str) -> Result<Option<String>> {
    let text = fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .with_context(|| format!("could not read /proc/{pid}/cgroup"))?;
    Ok(text
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(str::to_owned))
}

const APPLY_PREFIX: &str = concat!(
    r#"
set -eu
pid=$1; target=$2; stage=$3; digest=$4; original=$5; shift 5
case $target in
    */*) parent=${target%/*}; [ -n "$parent" ] || parent=/; target_name=${target##*/} ;;
    *) parent=.; target_name=$target ;;
esac
stage_name=${stage##*/}
state="$parent/.$target_name.apply-state"
lock="$parent/.$target_name.update-lock"
"#,
    posix_recovery_helpers!(),
);

const APPLY_SUFFIX: &str = r#"
# Shown by restart_failed: why the update stopped, and whether the installed
# file is no longer the one this transaction verified.
reason=
target_changed=
# Set once the previous image has really been put back: only then may the
# relaunched app report a restored version.
restored_stage=
# Half-second polls watching a restarted build. The restored version can fail
# several seconds in, for example on a full disk (#4088): watch it for 15 s.
restored_polls=30
updated_polls=4
# HANDED_OVER_EXIT
handed_over=75
# REFUSAL_SHOWN_EXIT
refusal_shown=76
# quit_watchdog::FORCED_EXIT
forced_exit=124
# Rounds of about a second for the old process to close: then the update is
# refused, and later this helper gives up. Approximate, as each round also takes
# the time of its look. /proc/uptime, the only clock without another tool, goes
# on during suspend: a lid closed meanwhile would use up both limits.
close_limit=120
close_give_up=3600
# Poll interval (0.5 s) and session-dependent display outage windows (#4303):
# - ended session + display unreachable: ~1 s (2 polls)
# - ended session + display still reachable: wait up to 5 s (10 polls) for it
#   to drop; if it stays reachable, the session id may belong to another session
# - active session + display unreachable: up to 60 s (120 polls) for a
#   compositor restart, then stop
# - unknown session + display unreachable: 10 s (20 polls)
display_poll_sleep=0.5
display_ended_polls=2
display_ended_live_polls=10
display_active_polls=120
display_unknown_polls=20
had_graphical_target=0
had_live_session=0
uptime_cs_sh() {
    _now_cs=
    read _u _ < /proc/uptime 2>/dev/null || return 1
    _us=${_u%.*}
    _uf=${_u#*.}
    case $_us$_uf in
        ''|*[!0-9]*) return 1 ;;
    esac
    _uf=${_uf#0}
    test -n "$_uf" || _uf=0
    _now_cs=$((_us * 100 + _uf))
}
sleep_to_cs_sh() {
    case $1 in
        *.*)
            _ss=${1%%.*}
            _sf=${1#*.}
            ;;
        *)
            _ss=$1
            _sf=00
            ;;
    esac
    test -n "$_ss" || _ss=0
    case $_sf in
        '') _sf=00 ;;
        ?) _sf=${_sf}0 ;;
        ??*) _sf=$(printf '%.2s' "$_sf") ;;
    esac
    case $_ss$_sf in
        *[!0-9]*) _poll_cs=50; return 0 ;;
    esac
    _sf=${_sf#0}
    test -n "$_sf" || _sf=0
    _poll_cs=$((_ss * 100 + _sf))
    test "$_poll_cs" -gt 0 || _poll_cs=1
}
run_bus_cmd_sh() {
    command -v timeout >/dev/null 2>&1 || return 124
    env -u LD_LIBRARY_PATH -u LD_PRELOAD timeout 2 "$@"
}
# Sets $sc_state to "ended", "active", or "unknown". If any signal that was
# alive at the start is still active, the state is "active"; "ended" only when
# none is active any more. A bus that times out once is disabled for the rest
# of this helper so a hanging bus cannot multiply poll latency (#4303).
session_control_state_sh() {
    sc_state=unknown
    command -v timeout >/dev/null 2>&1 || return 0
    _sc_any_active=0
    _sc_any_ended=0
    if test "$had_live_session" = 1 && test -n "${XDG_SESSION_ID:-}" && command -v loginctl >/dev/null 2>&1; then
        _sc_rc=0
        _sc_out=$(run_bus_cmd_sh loginctl show-session "$XDG_SESSION_ID" -p State 2>&1) || _sc_rc=$?
        if test "$_sc_rc" -eq 0; then
            case $_sc_out in
                State=active|State=online|State=active*|State=online*) _sc_any_active=1 ;;
                State=closing|State=closing*) _sc_any_ended=1 ;;
            esac
        elif test "$_sc_rc" -eq 124 || test "$_sc_rc" -eq 137; then
            had_live_session=0
        else
            _sc_lrc=0
            run_bus_cmd_sh loginctl list-sessions >/dev/null 2>&1 || _sc_lrc=$?
            if test "$_sc_lrc" -eq 0; then
                _sc_any_ended=1
            elif test "$_sc_lrc" -eq 124 || test "$_sc_lrc" -eq 137; then
                had_live_session=0
            fi
        fi
    fi
    if test "$had_graphical_target" = 1 && command -v systemctl >/dev/null 2>&1; then
        _sc_rc=0
        _sc_gt=$(run_bus_cmd_sh systemctl --user is-active graphical-session.target 2>/dev/null) || _sc_rc=$?
        if test "$_sc_rc" -eq 124 || test "$_sc_rc" -eq 137; then
            had_graphical_target=0
        else
            case $_sc_gt in
                active) _sc_any_active=1 ;;
                inactive|deactivating|failed) _sc_any_ended=1 ;;
            esac
        fi
    fi
    if test "$_sc_any_active" = 1; then
        sc_state=active
    elif test "$_sc_any_ended" = 1; then
        sc_state=ended
    fi
}
# Returns 0 only when BOTH the GPUI display is unreachable AND it stays so for
# the session-dependent duration. Returns 1 (session alive) as soon as the
# display answers. Optional $1 caps the poll count (e.g. during check_restart).
session_ended_sh() {
    _se_cap=${1:-}
    if display_reachable_sh; then
        session_control_state_sh
        if test "$sc_state" != ended; then
            return 1
        fi
        # Session control says ended, but display is still reachable: wait up to
        # display_ended_live_polls (5 s) for it to drop; if it stays reachable,
        # the session id says nothing -> forget it so the wait happens once.
        _se_live_limit=$display_ended_live_polls
        if test -n "$_se_cap" && test "$_se_cap" -lt "$_se_live_limit"; then
            _se_live_limit=$_se_cap
        fi
        sleep_to_cs_sh "$display_poll_sleep"
        _se_live_start=
        if uptime_cs_sh; then _se_live_start=$_now_cs; fi
        _se_live_budget=$((_se_live_limit * _poll_cs))
        _se_l=0
        while test "$_se_l" -lt "$_se_live_limit"; do
            if test -n "$_se_live_start" && uptime_cs_sh &&
                test $((_now_cs - _se_live_start)) -ge "$_se_live_budget"; then
                break
            fi
            sleep "$display_poll_sleep"
            if ! display_reachable_sh; then
                break
            fi
            _se_l=$((_se_l + 1))
        done
        if display_reachable_sh; then
            had_live_session=0
            had_graphical_target=0
            return 1
        fi
    fi
    sleep_to_cs_sh "$display_poll_sleep"
    _se_start=
    if uptime_cs_sh; then _se_start=$_now_cs; fi
    _se_i=0
    while :; do
        session_control_state_sh
        case $sc_state in
            ended) _se_limit=$display_ended_polls ;;
            active) _se_limit=$display_active_polls ;;
            *) _se_limit=$display_unknown_polls ;;
        esac
        if test -n "$_se_cap" && test "$_se_cap" -lt "$_se_limit"; then
            _se_limit=$_se_cap
        fi
        if test "$_se_i" -ge "$_se_limit"; then
            return 0
        fi
        if test -n "$_se_start" && uptime_cs_sh; then
            _se_budget=$((_se_limit * _poll_cs))
            if test $((_now_cs - _se_start)) -ge "$_se_budget"; then
                return 0
            fi
        fi
        sleep "$display_poll_sleep"
        if display_reachable_sh; then
            return 1
        fi
        _se_i=$((_se_i + 1))
    done
}
# Created before the replacement and removed only when the helper confirms a
# real startup failure or timeout on a live display (#4303). Its presence during
# applying/probing recovery means the update was interrupted (logout, TERM,
# SIGKILL, power cut, full disk) and must not be recorded as a failed build.
clear_interrupted_marker() {
    if test ! -L "$stage/apply-interrupted" && test -f "$stage/apply-interrupted"; then
        rm -f -- "$stage/apply-interrupted" && sync -- "$stage" || :
    fi
}
stop_on_logout_before_swap() {
    trap - EXIT
    echo 'Session ended before replacement; stopping update helper without replacing AppImage' >&2 || :
    cleanup_unapplied || :
    exec 9>&-
    exit 0
}
stop_on_logout_after_swap() {
    trap - EXIT
    printf '%s\n' "$1" >&2 || :
    exec 9>&-
    exit 0
}
write_state() {
    (
        umask 077
        printf 'version=1\nstage=%s\nnew_sha256=%s\nold_sha256=%s\nphase=%s\nprobe_pid=%s\nprobe_start=%s\n' \
            "$stage_name" "$digest" "$original" "$1" "$2" "$3" > "$stage/apply-state.tmp"
    ) || return 1
    sync -- "$stage/apply-state.tmp" || return 1
    mv -f -- "$stage/apply-state.tmp" "$state" || return 1
    sync -- "$parent" || return 1
}
remove_state() {
    if test -e "$state" || test -L "$state"; then
        if is_owned_regular_0600 "$state"; then
            rm -f -- "$state"
            sync -- "$parent" || :
        fi
    fi
}
restore_previous_copy() {
    if ! restore_verified_copy; then
        echo 'Could not safely restore the previous AppImage' >&2 || :
        return 1
    fi
}
restore_verified_copy() {
    if test -L "$target" || test ! -f "$target" || ! actual=$(sha256sum < "$target"); then
        reason='Installed AppImage is missing, linked or unreadable; leaving the backup in place'
        target_changed=1
        echo "$reason" || :
        return 1
    fi
    actual=${actual%% *}
    test ! -L "$stage/previous.AppImage" && test -f "$stage/previous.AppImage" || return 1
    if test "$actual" != "$digest"; then
        reason='Installed AppImage changed outside updater; leaving it and the backup in place'
        target_changed=1
        echo "$reason" || :
        remove_state
        return 1
    fi
    prev_actual=$(sha256sum < "$stage/previous.AppImage") || return 1; prev_actual=${prev_actual%% *}
    test "$prev_actual" = "$original" || return 1
    mv -f -- "$stage/previous.AppImage" "$target" || return 1
    # That rename is the whole rollback (#4238).
    restored_stage=$stage
    finish_restore_sh "$stage"
}
# The journal mirror's tee writes the log asynchronously; give it a second.
apply_log_has() {
    _al_n=0
    while test ! -L "$stage" && test ! -L "$stage/apply.log" && test -f "$stage/apply.log"; do
        if grep -qF -- "$1" "$stage/apply.log" 2>/dev/null; then return 0; fi
        _al_n=$((_al_n+1)); test "$_al_n" -le 10 || return 1
        sleep 0.1
    done
    return 1
}
# Any unexpected set -e exit after the rename (including fsync or probe
# setup) must be visible. Never retry an unverified target from this trap.
restart_failed() {
    exec 9>&-
    printf '%s\n' "$1" >&2 || :
    advice='Open Okilum again to recover.'
    test -z "$target_changed" || advice='Download Okilum again instead of opening that file.'
    if apply_log_has "$1"; then
        advice="$advice Update log: $stage/apply.log"
    else
        advice="$advice The update log is not available."
    fi
    printf '%s\n' "$advice" >&2 || :
    # The log can be unwritable or pruned by the reopened app, so the dialog
    # carries the reason itself.
    message="$1${reason:+
Update stopped: $reason}
$advice"
    test -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" && display_reachable_sh || return 0
    if command -v zenity >/dev/null 2>&1 &&
        zenity --warning --no-markup --title="Okilum update recovery" --text="$message"; then
        return 0
    fi
    if command -v kdialog >/dev/null 2>&1 &&
        kdialog --title "Okilum update recovery" --sorry "$message"; then
        return 0
    fi
    notify-send -u critical "Okilum update recovery" "$message" ||
        xmessage -center "$message" || :
}
# A receipt is final. Observe only the restart, for $4 polls, without holding
# the update lock, signalling the application or rolling back a confirmed build
# on a later session exit. Status 0 is the user quitting, not a failure.
check_restart() {
    exec 9>&-
    # From here a signal to this helper is not an update failure.
    trap - EXIT
    polls=$4
    while child_alive "$1" "$2"; do
        test "$polls" -gt 0 || return 0
        polls=$((polls-1))
        sleep 0.5
    done
    if test -n "${child_status:-}" && test "$1" = "$child"; then
        rc=$child_status
    else
        wait "$1" && rc=0 || rc=$?
    fi
    if test "$rc" -eq "$refusal_shown"; then
        # Its own window has told the user why, and the user closed it.
        echo "$3 could not start and said so in its window (status $rc)" >&2 || :
        return 0
    fi
    if test "$rc" -eq "$forced_exit"; then
        # The user quit, and the quit limit ended a teardown that hung after
        # every save was done (#4257).
        echo "$3 was closed; its quit limit ended it (status $rc)" >&2 || :
        return 0
    fi
    if test "$rc" -ne 0 && session_ended_sh 1; then
        echo "$3 exited after session end (status $rc); skipping recovery dialog" >&2 || :
        return 0
    fi
    test "$rc" -eq 0 || restart_failed "$3 exited during restart (status $rc)."
}
relaunch_previous() {
    if session_ended_sh; then
        trap - EXIT
        echo 'Session ended before relaunch; stopping without starting Okilum' >&2 || :
        exec 9>&-
        return 0
    fi
    # Chosen once, while this helper still holds the update lock. After a
    # refusal only $target itself was checksummed: use an unpacked build only
    # if the record bound to that file names it, otherwise the AppImage.
    if test -n "$restored_stage"; then
        select_build_sh
    else
        bound_build_sh || build=
        require_ready_sh
    fi
    exec 9>&-
    unset APPIMAGE APPDIR LD_LIBRARY_PATH APPIMAGE_EXTRACT_AND_RUN OKILUM_APPIMAGE_UPDATE_RECEIPT
    (
        trap - PIPE
        if test -n "$restored_stage"; then
            export OKILUM_APPIMAGE_ROLLED_BACK="$restored_stage"
        fi
        exec_build_sh "$@"
    ) </dev/null 9>&- &
    restored=$!
    info=$(proc_stat_info "$restored") || info="gone 0"
    relaunched='The installed version of Okilum'
    test -z "$restored_stage" || relaunched='The restored version of Okilum'
    check_restart "$restored" "${info#* }" "$relaunched" "$restored_polls"
}
commit_transaction() {
    # The new window is open. Only now is there time to sync the unpacked files.
    seal_unpacked_build_sh "$stage" || echo 'Could not seal the unpacked build' >&2 || :
    commit_active_sh "$stage"
    printf 'committed\n' > "$stage/completed.tmp"
    sync -- "$stage/completed.tmp"
    mv -- "$stage/completed.tmp" "$stage/completed"
    commit_incoming_build_record_sh "$target"
    if test -e "$state" || test -L "$state"; then
        if is_owned_regular_0600 "$state"; then
            rm -f -- "$state"
        fi
    fi
    prune_unpacked_builds_sh
    sync -- "$stage" "$parent"
    echo 'Startup confirmed; transaction committed and update lock released' || :
    check_restart "$child" "$child_start" "The updated version of Okilum" "$updated_polls"
}
cleanup_unapplied() {
    if test ! -L "$stage/previous.AppImage" && test -f "$stage/previous.AppImage" && test "$target" -ef "$stage/previous.AppImage"; then
        rm -f -- "$stage/previous.AppImage"
        sync -- "$stage" || :
        clear_incoming_build_record_sh "$target"
        remove_state || :
    fi
}
refuse_before_swap() {
    trap - EXIT
    # Why, as a launch_notice.rs code for the relaunched app, then for the log.
    export OKILUM_APPIMAGE_UPDATE_REFUSED="$1"
    reason=$2
    shift 2
    printf '%s\n' "$reason" >&2 || :
    cleanup_unapplied || :
    if test ! -L "$target" && test -f "$target" && test -x "$target" &&
        actual=$(sha256sum < "$target" 2>/dev/null) &&
        test "${actual%% *}" = "$original"; then
        relaunch_previous "$@"
        exit 1
    fi
    target_changed=1
    restart_failed 'The installed Okilum file changed or could not be verified, so it was not started.'
    exit 1
}
# Asked only after a failed write. The shell reports just "I/O error"; these
# tools name a full disk or an exhausted quota (#4235). mktemp creates a new file
# exclusively, so nothing already in the stage is opened, followed or removed.
# (noclobber would not do: the shell still opens an existing FIFO and hangs.)
no_space_left() {
    test ! -L "$stage" && test -d "$stage" || return 1
    if _ns_file=$(LC_ALL=C mktemp "$stage/space-check.XXXXXX" 2>&1); then
        _ns_error=$(LC_ALL=C dd if=/dev/zero of="$_ns_file" bs=4096 count=1 conv=fsync 2>&1) && _ns_error=
        rm -f -- "$_ns_file"
    else
        _ns_error=$_ns_file
    fi
    case $_ns_error in
        *': No space left on device'*|*': Disk quota exceeded'*) return 0 ;;
    esac
    return 1
}
refuse_failed_write() {
    write_error=$1
    shift
    if no_space_left; then
        refuse_before_swap disk-full "No free disk space. $write_error" "$@"
    fi
    refuse_before_swap write-failed "$write_error" "$@"
}
trap cleanup_unapplied EXIT
# Session end before the swap: the installed file is untouched, so tidy up and
# stop. Neither relaunch nor warn while the user is logging out.
trap 'trap - EXIT; cleanup_unapplied; exit 1' HUP INT TERM
# Gate (#3077): the app first moves this helper out of its service unit and
# then closes the write end. Builtins only until here: no child process.
if test -e /dev/fd/8; then
    read -r _ <&8 || :
    exec 8<&-
fi
if command -v timeout >/dev/null 2>&1; then
    if command -v systemctl >/dev/null 2>&1 &&
        test "$(run_bus_cmd_sh systemctl --user is-active graphical-session.target 2>/dev/null || :)" = active; then
        had_graphical_target=1
    fi
    if test -n "${XDG_SESSION_ID:-}" && command -v loginctl >/dev/null 2>&1; then
        _sc_init=$(run_bus_cmd_sh loginctl show-session "$XDG_SESSION_ID" -p State 2>/dev/null || :)
        case $_sc_init in
            State=active|State=online|State=active*|State=online*) had_live_session=1 ;;
        esac
    fi
fi
# A pending save can take longer than the limit and is never interrupted. The
# update is refused then, but the user still asked for a restart: start the
# installed version once the old process has gone (#4258). That process gave its
# own start time, so another one that got its PID, even before the first look,
# never holds this helper. Without a start time nothing tells them apart: wait
# only for the first limit then, and start nothing.
old_start=
case $pid in *:*) old_start=${pid#*:}; pid=${pid%%:*} ;; esac
test -n "$old_start" || close_give_up=$close_limit
old_alive() {
    kill -0 "$pid" 2>/dev/null || return 1
    test -n "$old_start" || return 0
    old_info=$(proc_stat_info "$pid") || return 1
    case $old_info in Z*|X*) return 1 ;; esac
    test "${old_info#* }" = "$old_start"
}
n=0
while old_alive; do
    n=$((n+1))
    test "$n" -ne $((close_limit+1)) || echo 'Shutdown timed out; original retained' || :
    test "$n" -le "$close_give_up" || { echo 'Okilum is still closing; nothing was started'; exit 1; }
    if test $((n % 5)) -eq 0 && session_ended_sh; then
        stop_on_logout_before_swap
    fi
    sleep 1
done
slow_close=
test "$n" -le "$close_limit" || slow_close=1
# Revalidate both the original inode and the staged bytes immediately before rename.
# Only after the service gate and shutdown wait. Keep the original log
# descriptor as tee's stdout. GNU tee -p continues writing there if journald
# disconnects. Mirror stdout too so every refusal and status line reaches the journal.
if test ! -L "$stage" && test -d "$stage" &&
    command -v systemd-cat >/dev/null 2>&1 && tee -p </dev/null >/dev/null 2>&1 &&
    mkfifo -m 600 "$stage/stderr.pipe" "$stage/journal.pipe"; then
    (
        rm -f -- "$stage/stderr.pipe" "$stage/journal.pipe"
        exec systemd-cat -t okilum-appimage-update
    ) 9>&- <"$stage/journal.pipe" &
    # tee quits once the journal and the log are both lost. Keep reading until
    # the last writer closes, so neither this helper nor the relaunched app is
    # left with a dead stderr. The drain holds no lock, log or journal.
    (
        tee -p "$stage/journal.pipe" || :
        exec cat >/dev/null 2>&1
    ) 9>&- <"$stage/stderr.pipe" >&2 &
    exec 2>"$stage/stderr.pipe"
    exec 1>&2
fi
# Even without that reader a lost output is an ordinary write error, not a
# signal. Launched applications get the default disposition back.
trap '' PIPE
trap 'refuse_before_swap unexpected "Okilum could not apply the update before replacement." "$@"' EXIT
if session_ended_sh; then
    stop_on_logout_before_swap
fi
test -z "$slow_close" || refuse_before_swap slow-close "Okilum took more than $close_limit seconds to close; refusing apply" "$@"
test ! -L "$target" && test ! -L "$stage" && test ! -L "$stage/previous.AppImage" && test ! -L "$stage/new.AppImage" || refuse_before_swap unsafe-files 'Unsafe link; refusing apply' "$@"
test "$target" -ef "$stage/previous.AppImage" || refuse_before_swap installed-unverified 'Original changed; refusing apply' "$@"
if test -e "$state" || test -L "$state"; then
    is_owned_regular_0600 "$state" || refuse_before_swap unsafe-files 'Unsafe apply state; refusing apply' "$@"
fi
# Hash stdin so checksum output never contains an escaped user pathname or a
# newline-delimited checksum record built from one. Keep read/hash failures fatal.
actual=$(sha256sum < "$stage/previous.AppImage") || refuse_before_swap installed-unverified 'Could not verify original AppImage; refusing apply' "$@"
actual=${actual%% *}
test "$actual" = "$original" || refuse_before_swap installed-unverified 'Original AppImage checksum mismatch; refusing apply' "$@"
test -f "$stage/new.AppImage" || refuse_before_swap download-damaged 'Staged AppImage missing; refusing apply' "$@"
actual=$(sha256sum < "$stage/new.AppImage") || refuse_before_swap download-damaged 'Could not verify staged AppImage; refusing apply' "$@"
actual=${actual%% *}
test "$actual" = "$digest" || refuse_before_swap download-damaged 'Staged AppImage checksum mismatch; refusing apply' "$@"
(
    umask 077
    printf 'pending\n' > "$stage/apply-interrupted.tmp"
) &&
    sync -- "$stage/apply-interrupted.tmp" &&
    mv -f -- "$stage/apply-interrupted.tmp" "$stage/apply-interrupted" &&
    sync -- "$stage" || refuse_failed_write 'Could not write apply interruption marker; refusing apply' "$@"
write_state applying 0 0 || refuse_failed_write 'Could not write apply state; refusing apply' "$@"
# With explicit operands and no -f, coreutils sync uses fsync per file,
# never syncfs of the entire busy filesystem. Persist the rename directory too.
mv -f -- "$stage/new.AppImage" "$target" || refuse_failed_write 'Could not replace AppImage; refusing apply' "$@"
trap 'restart_failed "Okilum could not finish the update or restart."' EXIT
trap 'exit 1' HUP INT TERM
sync -- "$target" "$(dirname -- "$target")"
new_build=
if test "$target_name" = Okilum.AppImage && is_owned_regular_0600 "$stage/expected-build"; then
    if looks_like_type2_appimage_sh "$target"; then
        expected_build=$(cat -- "$stage/expected-build" | tr -d '[:space:]')
        case $expected_build in
            *[!0-9]*|'')
                reason='Invalid expected build for unpacked activation'
                printf '%s\n' "$reason" >&2 || :
                session_ended_sh || clear_interrupted_marker
                restore_previous_copy || exit 1
                relaunch_previous "$@"
                exit 0
                ;;
        esac
        if ! unpack_target_into_stage_sh "$stage" "$target" ||
            ! publish_unpacked_build_sh "$expected_build" "$stage"; then
            reason='Unpacked activation failed'
            printf '%s\n' "$reason; restoring previous AppImage" >&2 || :
            session_ended_sh || clear_interrupted_marker
            restore_previous_copy || exit 1
            relaunch_previous "$@"
            exit 0
        fi
        new_build=$expected_build
    fi
fi
echo 'Applied; previous.AppImage is the manual rollback copy' || :
if session_ended_sh; then
    stop_on_logout_after_swap 'Session ended after replacement; leaving apply state for next start'
fi
unset APPIMAGE APPDIR LD_LIBRARY_PATH APPIMAGE_EXTRACT_AND_RUN
# The application never inherits the transaction lock. A startup confirmation
# commits this transaction; a later session exit must never trigger rollback.
# Keep the child behind a gate until its identity is on disk. If the helper
# dies earlier, the child exits without opening the unconfirmed replacement.
helper_pid=$$
helper_info=$(proc_stat_info "$helper_pid")
helper_start=${helper_info#* }
(
    while test ! -f "$stage/probe-go"; do
        child_alive "$helper_pid" "$helper_start" || exit 1
        sleep 0.02
    done
    trap - PIPE
    # The unconfirmed build is started by number; no record selects it yet.
    build=$new_build
    OKILUM_APPIMAGE_UPDATE_RECEIPT="$stage" exec_build_sh "$@"
) 9>&- &
child=$!
child_info=$(proc_stat_info "$child")
child_start=${child_info#* }
write_state probing "$child" "$child_start"
: > "$stage/probe-go"
n=0
while test ! -f "$stage/started" && child_alive "$child" "$child_start"; do
    n=$((n+1)); test "$n" -le 60 || {
        if session_ended_sh; then
            stop_on_logout_after_swap 'Session ended during startup confirmation; leaving apply state for next start'
        fi
        clear_interrupted_marker
        write_state timed_out "$child" "$child_start"
        echo 'Startup confirmation timed out; application remains open, previous copy retained for manual recovery' || :
        exec 9>&-
        if offer_live_recovery_sh "$target" "$stage" "$child"; then
            if test ! -L "$lock" && test -f "$lock" && is_owned_regular_0600 "$lock"; then
                exec 9<"$lock"
                if flock -x -w 15 9 &&
                    read_apply_state_sh "$state" && test "$as_stage" = "$stage_name"; then
                    if test -f "$stage/started" || test -f "$stage/completed"; then
                        commit_transaction
                        exit 0
                    fi
                    stop_probe_tree "$child" "$child_start"
                    if test -f "$stage/started"; then
                        commit_transaction
                        exit 0
                    fi
                    if ! child_alive "$child" "$child_start" && restore_previous_copy; then
                        echo 'User chose rollback after timeout; previous AppImage restored and launched' || :
                        relaunch_previous "$@"
                        exit 0
                    fi
                fi
            fi
        elif child_alive "$child" "$child_start"; then
            # The user chose to keep waiting for the live probe.
            trap - EXIT
        fi
        exit 1
    }
    sleep 1
done
if test -f "$stage/started"; then
    commit_transaction
    exit 0
fi
wait "$child" && child_status=0 || child_status=$?
if test -f "$stage/started"; then
    commit_transaction
    exit 0
fi
if test "$child_status" = "$handed_over"; then
    # An installed version that the user opened meanwhile owns the instance lock
    # (#4252). The new build never got to a window, so nothing shows that it
    # works: take it back, but say why. Its arguments are open in the running
    # version, so there is nothing to start.
    reason='Okilum was opened while the update was being installed, so the update was not installed. The Okilum that is open keeps working. Check for updates to try again.'
    printf '%s\n' "$reason" >&2 || :
    restore_previous_copy || exit 1
    trap - EXIT
    exec 9>&-
    recovery_notice_sh "$reason" </dev/null >/dev/null 2>&1 || :
    exit 0
fi
if session_ended_sh; then
    stop_on_logout_after_swap "Session ended during startup probe ($child_status); leaving apply state for next start"
fi
clear_interrupted_marker
reason="Updated application exited before startup confirmation ($child_status)"
printf '%s\n' "$reason; restoring previous AppImage" >&2 || :
# Do not clobber another install/update made while the child was starting.
restore_previous_copy || exit 1
relaunch_previous "$@"

"#;

pub(crate) fn apply_script() -> &'static str {
    static SCRIPT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SCRIPT.get_or_init(|| {
        format!(
            "{}{}{}",
            APPLY_PREFIX,
            unpacked::SHELL_HELPERS,
            APPLY_SUFFIX
        )
    })
}

/// The first start of an update ends with this status when another Okilum owns
/// the instance lock and has taken over its request (#4252). That says nothing
/// about the update, so APPLY must not take it for a user's quit or a crash.
pub const HANDED_OVER_EXIT: i32 = 75;

/// The start was refused, a window said why, and the user closed it. Whoever
/// started this process has nothing to add. A window that did not open, or a
/// crash while it is open, ends with another status.
pub const REFUSAL_SHOWN_EXIT: i32 = 76;

/// Whether APPLY started this process as the first start of an update.
pub fn is_update_start() -> bool {
    std::env::var_os("OKILUM_APPIMAGE_UPDATE_RECEIPT").is_some()
}

const RECEIPT_RETRY: Duration = Duration::from_secs(2);

/// Acknowledge a replacement only after the new GUI has a window. This receipt
/// never supplies trust/feeds; it can only confirm this executable's identity.
///
/// Without the receipt the next start restores the previous version. So a
/// failed write is repeated while this process runs, also when the helper has
/// given up (#4253); `delayed` hears of the first failure. Call it on a thread
/// of its own. An identity that does not match is an error at once.
pub fn confirm_startup(
    build: &str,
    source: &str,
    delayed: impl FnOnce(&anyhow::Error),
) -> Result<bool> {
    let Some(directory) = std::env::var_os("OKILUM_APPIMAGE_UPDATE_RECEIPT") else {
        return Ok(false);
    };
    let directory = PathBuf::from(directory);
    let mut delayed = Some(delayed);
    let mut verified = None;
    let (target, build) = loop {
        let written = (|| {
            if verified.is_none() {
                verified = Some(verify_receipt(&directory, build, source)?);
            }
            let (target, _) = verified.as_ref().unwrap();
            let current = fs::symlink_metadata(&target.path)?;
            ensure!(
                (current.dev(), current.ino()) == (target.dev, target.ino),
                "The updated AppImage was replaced"
            );
            write_started(&directory)
        })();
        let Err(error) = written else {
            break verified.unwrap();
        };
        // Only the disk can change its mind; a removed stage does not return.
        let temporary = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<std::io::Error>())
            .is_some_and(|cause| cause.kind() != std::io::ErrorKind::NotFound);
        if !temporary {
            return Err(error);
        }
        if let Some(delayed) = delayed.take() {
            delayed(&error);
        }
        std::thread::sleep(RECEIPT_RETRY);
    };
    if let Ok(install_lock) = installation::lock_install_if_managed(&target.path) {
        // A receipt start skips enter_managed; refresh the launcher here or an
        // older one stays (#3910 F5). The install lock is enough: the helper,
        // which may still hold the update lock, never writes it (#4238).
        if install_lock.is_some() {
            if let Err(error) = installation::refresh_managed_launcher_locked(&target.path) {
                eprintln!("AppImage launcher refresh: {error:#}");
            }
        }
        if let Ok(_lock) = update_lock(&target.path) {
            if target.unchanged().is_ok() {
                let _ = installation::commit_build_for_identity(
                    &target.path,
                    build,
                    target.dev,
                    target.ino,
                );
                if let Some(parent) = target.path.parent() {
                    let _ = recovery::commit_and_clear_state(&directory, &target.path, parent);
                }
            }
        }
    }
    Ok(true)
}

/// Path to the bundled `gpgv` binary beside the running executable.
pub fn gpgv_path() -> Result<PathBuf> {
    Ok(std::env::current_exe()?
        .parent()
        .context("Missing AppDir")?
        .join("gpgv"))
}

/// Run a blocking network/check step on a helper thread with a hard deadline.
pub fn check_before<T: Send + 'static>(
    deadline: Instant,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    ensure!(Instant::now() < deadline, "The update check timed out");
    let (finished, result) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new().spawn(move || {
        let _ = finished.send(work());
    })?;
    match result.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(result) if Instant::now() < deadline => result,
        Ok(_) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            anyhow::bail!("The update check timed out")
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            anyhow::bail!("The update check stopped unexpectedly")
        }
    }
}

/// Run recovery, target detection, HTTP setup and channel discovery under `deadline`.
pub fn discover_channel_for_check(
    preference: &Path,
    current: u64,
    source_commit: &str,
    verifier: &Path,
    allow_doh: bool,
    deadline: Instant,
    metadata_deadline: Instant,
) -> Result<(Target, UpdateHttp, channel::Resolution)> {
    let preference = preference.to_path_buf();
    let verifier = verifier.to_path_buf();
    let source = source_commit.to_owned();
    check_before(deadline, move || {
        recover_interrupted()?;
        let target = Target::detect()?;
        let http = UpdateHttp::for_check(allow_doh, metadata_deadline)?;
        let resolution = channel::discover(
            &preference,
            current,
            &source,
            &verifier,
            &http,
            metadata_deadline,
        )?;
        Ok((target, http, resolution))
    })
}

/// Run recovery, target detection, HTTP setup, channel resolution and release
/// check under `deadline`, returning `None` if `is_suppressed()` became true
/// before the release check.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn discover_and_check_release(
    preference: &Path,
    current: u64,
    source_commit: &str,
    verifier: &Path,
    allow_doh: bool,
    deadline: Instant,
    metadata_deadline: Instant,
    on_channel: impl FnOnce(channel::Channel, bool),
    is_suppressed: impl FnOnce() -> bool,
) -> Result<Option<(Target, UpdateHttp, bool, Option<Release>)>> {
    let (target, http, resolution) = discover_channel_for_check(
        preference,
        current,
        source_commit,
        verifier,
        allow_doh,
        deadline,
        metadata_deadline,
    )?;
    let used_fallback_dns = http.used_fallback_dns();
    let chosen = resolution.commit(preference)?;
    on_channel(chosen, used_fallback_dns);
    if is_suppressed() {
        return Ok(None);
    }
    let beta = chosen == channel::Channel::Beta;
    let (v, h) = (verifier.to_path_buf(), http.clone());
    let release = check_before(deadline, move || {
        check(beta, current, &v, &h, metadata_deadline)
    })?;
    Ok(Some((target, http, beta, release)))
}

/// Run one AppImage check/download cycle inside `GUARD`, applying the
/// remembered failed-update policy and emitting all status updates via `publish`.
#[allow(clippy::too_many_arguments)]
pub fn run_check_worker(
    id: CheckId,
    guard: &RefusalGuard<Staged>,
    failed: &FailedUpdateTracker,
    preference: PathBuf,
    current_version: &str,
    source_commit: &str,
    allow_doh: bool,
    download: bool,
    deadline: Instant,
    metadata_deadline: Instant,
    on_channel: impl FnOnce(channel::Channel, bool),
    begin_download: impl FnOnce() -> std::sync::Arc<std::sync::atomic::AtomicBool>,
    finish_download: impl FnOnce(Box<dyn FnOnce(bool) + '_>),
    publish: impl Fn(CheckNotice),
) {
    let publish = &publish;
    let mut replacing = false;
    let result = (|| -> Result<()> {
        let verifier = gpgv_path()?;
        let Some((target, http, beta, release)) = discover_and_check_release(
            &preference,
            current_version.parse()?,
            source_commit,
            &verifier,
            allow_doh,
            deadline,
            metadata_deadline,
            on_channel,
            || guard.suppressed(id),
        )?
        else {
            return Ok(());
        };
        match release {
            Some(release) => {
                let (should_download, failed_last_time) = match guard.decide_release(
                    id,
                    &release,
                    failed,
                    download,
                    |staged, f| f.matches_release(staged.release()),
                    publish,
                ) {
                    GuardDecision::Done => return Ok(()),
                    GuardDecision::Proceed {
                        should_download,
                        failed_last_time,
                    } => (should_download, failed_last_time),
                };
                let previous = match guard.claim_stage_with_failure(
                    id,
                    failed_last_time,
                    |staged| staged.release() == &release,
                    |staged| staged.release().build == release.build,
                    publish,
                ) {
                    StageClaim::Suppressed | StageClaim::Unchanged => return Ok(()),
                    StageClaim::BuildConflict => anyhow::bail!(
                        "The signed identity for this update build changed. Check for updates again"
                    ),
                    StageClaim::Replace(previous) => previous,
                };
                replacing = previous.is_some();
                if !should_download {
                    drop(previous);
                    guard.publish_available_outcome(
                        id,
                        release.version,
                        replacing,
                        failed_last_time,
                        publish,
                    );
                    return Ok(());
                }
                let token = begin_download();
                if !guard.begin_download(id, token.clone(), replacing, publish) {
                    drop(previous);
                    finish_download(Box::new(|_| {}));
                    return Ok(());
                }
                let staged = Staged::prepare_cancellable(
                    previous,
                    target,
                    release,
                    beta,
                    &verifier,
                    &http,
                    &token,
                    |percent| guard.progress(id, &token, percent, publish),
                );
                let mut staged = Some(staged);
                finish_download(Box::new(move |cancelled| {
                    if let Some(staged) = staged.take() {
                        guard.finish_download_with_failure(
                            id,
                            staged,
                            cancelled,
                            replacing,
                            failed_last_time,
                            publish,
                        );
                    }
                }));
            }
            None => guard.publish_up_to_date(id, publish),
        }
        Ok(())
    })();
    if let Err(error) = result {
        let reason = format!("{error}. The original AppImage has been retained.");
        guard.publish_error(id, reason, replacing, publish);
    }
}

/// Read and cache the current AppImage update channel label.
pub fn channel_label(
    cache: &std::sync::Mutex<Option<channel::Channel>>,
    preference: Result<PathBuf>,
) -> &'static str {
    let mut current = cache.lock().unwrap();
    if current.is_none() {
        *current = preference
            .ok()
            .and_then(|p| channel::read(&p).ok().flatten());
    }
    current.map_or("Not determined", channel::Channel::label)
}

/// Take the waiting staged update from `guard`, record its folder for error
/// reporting, and arm the apply helper with `args`.
pub fn arm_pending(
    guard: &RefusalGuard<Staged>,
    args: &[OsString],
    folder: &mut Option<PathBuf>,
) -> Result<PathBuf> {
    let staged = guard
        .take_pending()
        .ok_or_else(|| anyhow::anyhow!("Check for updates again"))?;
    *folder = staged.folder().map(Into::into);
    staged.arm(args)
}

/// Format the waiting staged update's identity key (`channel:build:sha256`).
pub fn ready_package_key(guard: &RefusalGuard<Staged>) -> Option<String> {
    guard.map_pending(|staged| {
        let r = staged.release();
        format!("{}:{}:{}", r.channel, r.build, r.sha256)
    })
}

/// Record or reload a rollback event under `guard`, invalidating matching
/// automatic work and invoking `on_outcome` while holding `guard`'s lock.
pub fn handle_rollback_event(
    guard: &RefusalGuard<Staged>,
    restart_requested: bool,
    load: impl FnOnce() -> (Option<FailedUpdate>, RollbackEventOutcome),
    on_outcome: impl FnOnce(RefuseOutcome, RollbackEventOutcome),
) -> bool {
    let mut hold = false;
    guard.rollback_failed_build(
        restart_requested,
        load,
        |s, f| f.matches_release(s.release()),
        |outcome, ev| {
            hold = !ev.identity_known && ev.show_notice;
            on_outcome(outcome, ev);
        },
    );
    hold
}

/// Save a Beta/Stable channel selection to `preference` and return the chosen [`channel::Channel`].
pub fn save_channel_choice(preference: &Path, beta: bool) -> Result<channel::Channel> {
    let chosen = if beta {
        channel::Channel::Beta
    } else {
        channel::Channel::Stable
    };
    channel::save(preference, chosen)?;
    Ok(chosen)
}

/// Spawn the background AppImage check worker, handling thread-spawn failure
/// and queued manual follow-ups via `on_follow_up`.
#[allow(clippy::too_many_arguments)]
pub fn spawn_check_worker(
    id: CheckId,
    guard: &'static RefusalGuard<Staged>,
    failed: &'static FailedUpdateTracker,
    busy: &'static std::sync::atomic::AtomicBool,
    preference: Result<PathBuf>,
    current_version: &'static str,
    source_commit: &'static str,
    allow_doh: bool,
    download: bool,
    check_timeout: Duration,
    metadata_timeout: Duration,
    on_channel: impl FnOnce(channel::Channel, bool) + Send + 'static,
    begin_download: impl FnOnce() -> std::sync::Arc<std::sync::atomic::AtomicBool> + Send + 'static,
    finish_download: impl FnOnce(Box<dyn FnOnce(bool) + '_>) + Send + 'static,
    publish: fn(CheckNotice),
    on_follow_up: fn(QueuedManual),
) -> bool {
    let deadline = Instant::now() + check_timeout;
    let worker = std::thread::Builder::new().spawn(move || {
        match preference {
            Ok(pref) => run_check_worker(
                id,
                guard,
                failed,
                pref,
                current_version,
                source_commit,
                allow_doh,
                download,
                deadline,
                deadline - (check_timeout - metadata_timeout),
                on_channel,
                begin_download,
                finish_download,
                publish,
            ),
            Err(error) => guard.publish_error(
                id,
                format!("{error}. The original AppImage has been retained."),
                false,
                publish,
            ),
        }
        if let Some(q) = guard.end_queued(id, || {
            busy.store(false, std::sync::atomic::Ordering::SeqCst)
        }) {
            on_follow_up(q);
        }
    });
    if let Err(error) = worker {
        guard.publish_error(
            id,
            format!("The update check could not start: {error}"),
            false,
            publish,
        );
        if let Some(q) = guard.end_queued(id, || {
            busy.store(false, std::sync::atomic::Ordering::SeqCst)
        }) {
            on_follow_up(q);
        }
        return false;
    }
    true
}

/// Spawn the one-time startup confirmation thread for an update receipt start.
#[allow(clippy::too_many_arguments)]
pub fn spawn_confirm_startup(
    started: &'static std::sync::atomic::AtomicBool,
    confirmed: &'static std::sync::atomic::AtomicBool,
    failed: &'static FailedUpdateTracker,
    failed_path: Option<PathBuf>,
    build: &'static str,
    source: &'static str,
    on_error: fn(String),
    on_delayed_cleared: fn(),
    on_install_record_error: fn(&anyhow::Error),
) {
    use std::sync::atomic::Ordering;
    if std::env::var_os("OKILUM_APPIMAGE_UPDATE_RECEIPT").is_none()
        || started.swap(true, Ordering::SeqCst)
    {
        return;
    }
    std::thread::spawn(move || {
        let Some(delayed) = confirm_startup_messages(build, source, on_error) else {
            return;
        };
        if delayed {
            on_delayed_cleared();
        }
        if let Err(error) = record_confirmed_running(build) {
            on_install_record_error(&error);
        }
        failed.clear_if_running(build.parse().ok(), source, failed_path.as_deref());
        confirmed.store(true, Ordering::SeqCst);
    });
}

/// Confirm an update start and report delayed/failed messages to `on_error`.
/// Returns `Some(was_delayed)` on confirmation, `None` on fatal failure.
pub fn confirm_startup_messages(
    build: &str,
    source: &str,
    mut on_error: impl FnMut(String),
) -> Option<bool> {
    let mut delayed = false;
    let confirmed = confirm_startup(build, source, |error| {
        delayed = true;
        on_error(format!(
            "Okilum could not record that this update works: {error:#}. It keeps trying. If you quit before that, the previous version may come back."
        ));
    });
    if let Err(error) = confirmed {
        on_error(format!(
            "Update startup confirmation failed: {error}. Run with {RESTORE_FLAG} or restore previous.AppImage beside this file."
        ));
        return None;
    }
    Some(delayed)
}

/// Record the running managed build after `confirm_startup` succeeds (#2455).
pub fn record_confirmed_running(build: &str) -> Result<()> {
    if let (Some(home), Some(image), Ok(build)) = (
        std::env::var_os("HOME"),
        std::env::var_os("APPIMAGE"),
        build.parse::<u64>(),
    ) {
        installation::record_running(Path::new(&home), Path::new(&image), build)?;
    }
    Ok(())
}

/// The installed AppImage and its build, if the receipt directory expects
/// exactly this executable.
fn verify_receipt(directory: &Path, build: &str, source: &str) -> Result<(Target, u64)> {
    let target = Target::identify(&Target::launched()?)?;
    let metadata = fs::symlink_metadata(directory)?;
    ensure!(
        metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o777 == 0o700,
        "Unsafe update receipt directory"
    );
    ensure!(
        directory.parent() == target.path.parent()
            && directory
                .file_name()
                .is_some_and(|n| n.as_bytes().starts_with(STAGE_PREFIX.as_bytes())),
        "Update receipt is not beside the AppImage"
    );
    ensure!(
        matches!(
            classify_stage_binding(directory, &target.path),
            StageBinding::Owned | StageBinding::Unproven
        ),
        "Update receipt is bound to a different AppImage"
    );
    let expected: Release = serde_json::from_slice(&fs::read(directory.join("expected.json"))?)?;
    ensure!(
        expected.build.to_string() == build
            && expected.source == source
            && expected.sha256 == target.hash,
        "Restarted AppImage identity mismatch"
    );
    installation::note_verified_running(&target.path, expected.build, target.dev, target.ino);
    Ok((target, expected.build))
}

/// Only the existence of `started` counts. On a full disk the signature of the
/// download, which nothing reads after arming, becomes it: a rename needs no
/// space, and the user may quit before there is any (#4253). A failed sync is an
/// error: the next call finds `started` and only repeats the sync.
fn write_started(directory: &Path) -> Result<()> {
    let started = directory.join("started");
    let Err(error) = atomic_receipt(&started, b"startup confirmed\n") else {
        return Ok(());
    };
    if !fs::symlink_metadata(&started).is_ok_and(|m| m.is_file()) {
        let spent = directory.join("payload.sig");
        if !fs::symlink_metadata(&spent).is_ok_and(|m| m.is_file())
            || fs::rename(&spent, &started).is_err()
        {
            return Err(error);
        }
    }
    recovery::checkpoint("receipt-sync")?;
    File::open(directory)?.sync_all()?;
    Ok(())
}

/// Publish a complete receipt only after its contents are durable.
fn atomic_receipt(path: &Path, bytes: &[u8]) -> Result<()> {
    write_private_atomic(path, bytes)
}

/// Compiled callers supply their own immutable identity, never fixture metadata.
#[cfg(feature = "acceptance-harness")]
pub fn acceptance_identity(build: &str, source: &str) -> Result<serde_json::Value> {
    let target = Target::detect()?;
    Ok(
        serde_json::json!({"build":build,"source":source,"sha256":sha(&target.path)?,"path":target.path}),
    )
}

/// Explicit fixture authority for the non-shipping native GUI harness only.
/// Production check/prepare never call this function.
#[cfg(feature = "acceptance-harness")]
pub fn acceptance_prepare(
    fixture: &Path,
    fingerprint: &str,
    build: &str,
    source: &str,
) -> Result<Staged> {
    acceptance_prepare_inner(fixture, fingerprint, build, source, false)
}

/// Positive lock/staging control while the replaced native GUI remains open.
/// Reverify and stage its exact signed current payload, then discard it. This
/// does not fabricate a newer version or permit an equal-build installation.
#[cfg(feature = "acceptance-harness")]
pub fn acceptance_restage_current(
    fixture: &Path,
    fingerprint: &str,
    build: &str,
    source: &str,
) -> Result<()> {
    drop(acceptance_prepare_inner(
        fixture,
        fingerprint,
        build,
        source,
        true,
    )?);
    Ok(())
}

#[cfg(feature = "acceptance-harness")]
fn acceptance_prepare_inner(
    fixture: &Path,
    fingerprint: &str,
    build: &str,
    source: &str,
    current_control: bool,
) -> Result<Staged> {
    let target = Target::detect()?;
    ensure!(fixture.is_absolute(), "Fixture path must be absolute");
    ensure!(
        fingerprint != FINGERPRINT && fingerprint.len() == 40,
        "Fixture must use a disposable authority"
    );
    let key = fs::read_to_string(fixture.join("public.asc"))?;
    let gpgv = std::env::current_exe()?
        .parent()
        .context("Missing AppDir")?
        .join("gpgv");
    let private = tempfile::tempdir()?;
    let descriptor = fixture.join("release.json");
    let sig = fixture.join("release.json.sig");
    ensure!(
        verify_authority(
            &gpgv,
            &descriptor,
            &sig,
            private.path(),
            KEY,
            FINGERPRINT,
            None
        )
        .is_err(),
        "Production verifier accepted fixture trust"
    );
    verify_authority(
        &gpgv,
        &descriptor,
        &sig,
        private.path(),
        &key,
        fingerprint,
        None,
    )?;
    eprintln!("APPIMAGE_PRODUCTION_REJECTED_VALID_FIXTURE");
    let release: Release = serde_json::from_slice(&fs::read(descriptor)?)?;
    release.validate_authority("beta", fingerprint)?;
    if current_control {
        ensure!(
            release.build == build.parse::<u64>()? && release.source == source,
            "Restaging control must match this executable's compiled identity"
        );
    } else {
        ensure!(
            release.build > build.parse::<u64>()? && release.source != source,
            "Acceptance requires two genuinely different builds/sources"
        );
    }
    Staged::prepare_with(
        target,
        release,
        &gpgv,
        &key,
        fingerprint,
        |key, output, limit| {
            let input = fixture.join(key);
            ensure!(
                fs::metadata(&input)?.len() <= limit,
                "Fixture exceeds size limit"
            );
            fs::copy(input, output)?;
            Ok(())
        },
    )
}

/// Non-shipping, explicit native QA entry. The only alternate trust call sites
/// are compiled behind this feature; production check/prepare pin KEY/FINGERPRINT.
/// No flags, environment variables or fixture files alter normal updater trust.
#[cfg(feature = "acceptance-harness")]
pub fn acceptance_entry(build: &str, source: &str) -> Option<Result<()>> {
    let args: Vec<_> = std::env::args_os().collect();
    let action = args.get(1)?.to_str()?;
    if !matches!(
        action,
        "--appimage-update-acceptance" | "--appimage-update-acceptance-confirm"
    ) {
        return None;
    }
    Some((|| -> Result<()> {
        ensure!(
            args.len() == 5,
            "Expected fixture-directory fingerprint receipt, or receipt build source"
        );
        if action == "--appimage-update-acceptance-confirm" {
            ensure!(
                args[3] == build && args[4] == source,
                "Relaunched executable build/source mismatch"
            );
            let receipt = acceptance_identity(build, source)?;
            // Open the external destination before confirming: an invalid receipt
            // destination is an actual early-child failure/rollback control.
            let destination = PathBuf::from(&args[2]);
            let probe = tempfile::NamedTempFile::new_in(
                destination.parent().context("Missing receipt parent")?,
            )?;
            drop(probe);
            ensure!(
                confirm_startup(build, source, |_| ())?,
                "Missing startup transaction"
            );
            atomic_receipt(&destination, &serde_json::to_vec(&receipt)?)?;
            println!("APPIMAGE_NATIVE_RESTART_IDENTITY_PASS {receipt}");
            return Ok(());
        }
        let fixture = PathBuf::from(&args[2]);
        let fingerprint = args[3].to_str().context("Invalid fixture fingerprint")?;
        let staged = acceptance_prepare(&fixture, fingerprint, build, source)?;
        let next_build = staged.release.build.to_string();
        let next_source = staged.release.source.clone();
        let directory = staged.arm(&[
            "--appimage-update-acceptance-confirm".into(),
            args[4].clone(),
            next_build.into(),
            next_source.into(),
        ])?;
        println!(
            "APPIMAGE_NATIVE_ARMED old_build={build} old_source={source} recovery={}",
            directory.display()
        );
        Ok(())
    })())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    // A fork in a sibling test can retain a writable executable until exec.
    // The two mount-handle probes also need independent descriptor tables:
    // at a soft limit of 1024 only one F_DUPFD can claim fd 1023.
    pub(super) fn run_in_child(name: &str) -> bool {
        use std::process::Stdio;
        const CHILD: &str = "OKILUM_FIXTURE_CHILD";
        if std::env::var(CHILD).as_deref() == Ok(name) {
            println!("running fixture {name}");
            return false;
        }
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(CHILD, name)
            // A sibling test may have it set right now, under a lock of this process.
            .env_remove("OKILUM_TEST_UNPACK_ROOT")
            .stdin(Stdio::inherit())
            .stderr(Stdio::inherit())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains(&format!("running fixture {name}")),
            "{name}: {}\n{stdout}",
            output.status
        );
        true
    }

    pub(super) fn release() -> Release {
        serde_json::from_value(serde_json::json!({
            "schema":1,"platform":"linux-appimage","channel":"beta",
            "build":5010,"version":"0.1.5010","source":"a".repeat(40),
            "filename":IMAGE,"sha256":"b".repeat(64),"size":100,
            "key":format!("okilum/linux/builds/5010/{IMAGE}"),
            "fingerprint":FINGERPRINT,"provenance_sha256":"c".repeat(64)
        }))
        .unwrap()
    }
    #[test]
    fn cancelled_stream_drops_unarmed_stage_releases_lock_and_can_retry() {
        if run_in_child("tests::cancelled_stream_drops_unarmed_stage_releases_lock_and_can_retry") {
            return;
        }
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("Okilum.AppImage");
        fs::write(&original, b"original executable").unwrap();
        fs::set_permissions(&original, fs::Permissions::from_mode(0o700)).unwrap();
        let token = AtomicBool::new(false);
        let calls = std::cell::Cell::new(0);
        let stage = Staged::prepare_with(
            Target::open(&original).unwrap(),
            release(),
            Path::new("unused-gpgv"),
            KEY,
            FINGERPRINT,
            |_, path, limit| {
                calls.set(calls.get() + 1);
                let output = File::create(path)?;
                copy_download(
                    std::io::Cursor::new(vec![42; 200_000]),
                    output,
                    limit.max(200_000),
                    &token,
                    |_| token.store(true, Ordering::Release),
                )
            },
        );
        assert!(stage.is_err());
        assert_eq!(calls.get(), 1, "positive control: the payload transfer ran");
        assert!(
            private_stages(dir.path()).unwrap().is_empty(),
            "partial stage removed"
        );
        assert_eq!(fs::read(&original).unwrap(), b"original executable");
        // Another test's fork can hold the lock for a moment after its release.
        let deadline = Instant::now() + Duration::from_secs(5);
        while update_lock(&original).is_err() {
            assert!(
                Instant::now() < deadline,
                "cancel releases the installation lock"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        token.store(false, Ordering::Release);
        let mut output = Vec::new();
        copy_download(
            std::io::Cursor::new(b"retry"),
            &mut output,
            5,
            &token,
            |_| {},
        )
        .unwrap();
        assert_eq!(output, b"retry");
    }
    #[test]
    fn channel_switch_never_replaces_an_equal_or_newer_install() {
        assert!(newer_release(release(), 5009).is_some());
        assert!(newer_release(release(), 5010).is_none());
        assert!(newer_release(release(), 7488).is_none());
    }
    #[test]
    fn descriptor_rejects_wrong_channel_authority_identity_and_paths() {
        release().validate("beta").unwrap(); // positive control
        assert!(release().validate("stable").is_err());
        for field in [
            "schema",
            "platform",
            "channel",
            "version",
            "source",
            "filename",
            "sha256",
            "key",
            "fingerprint",
            "provenance_sha256",
        ] {
            let mut value = serde_json::json!({
                "schema":1,"platform":"linux-appimage","channel":"beta",
                "build":5010,"version":"0.1.5010","source":"a".repeat(40),
                "filename":IMAGE,"sha256":"b".repeat(64),"size":100,
                "key":format!("okilum/linux/builds/5010/{IMAGE}"),
                "fingerprint":FINGERPRINT,"provenance_sha256":"c".repeat(64)
            });
            value[field] = if field == "schema" {
                2.into()
            } else {
                "../untrusted".into()
            };
            let bad: Release = serde_json::from_value(value).unwrap();
            assert!(bad.validate("beta").is_err(), "{field}");
        }
    }
    // A concurrent test can fork while fs::write still owns its writable fd.
    // CLOEXEC closes it on exec, but Linux can reject our probe before that.
    // Retry only kernel ETXTBSY; never hide permissions/noexec/fixture failures.
    pub(super) fn retry_text_busy<T>(
        operation: impl FnMut() -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        let start = std::time::Instant::now();
        retry_text_busy_with(operation, || start.elapsed(), std::thread::sleep)
    }

    fn retry_text_busy_with<T>(
        mut operation: impl FnMut() -> std::io::Result<T>,
        elapsed: impl Fn() -> Duration,
        mut sleep: impl FnMut(Duration),
    ) -> std::io::Result<T> {
        loop {
            match operation() {
                Err(error)
                    if error.raw_os_error() == Some(libc::ETXTBSY)
                        && elapsed() < Duration::from_secs(1) =>
                {
                    sleep(Duration::from_millis(10));
                }
                result => return result,
            }
        }
    }

    #[test]
    fn probe_retries_only_transient_text_busy_and_bounds_persistent_failure() {
        let mut attempts = 0;
        let result = retry_text_busy(|| {
            attempts += 1;
            if attempts < 3 {
                Err(std::io::Error::from_raw_os_error(libc::ETXTBSY))
            } else {
                Ok(42)
            }
        });
        assert_eq!(result.unwrap(), 42);
        assert_eq!(attempts, 3);
        let mut attempts = 0;
        let error = retry_text_busy::<()>(|| {
            attempts += 1;
            Err(std::io::Error::from_raw_os_error(libc::EACCES))
        })
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EACCES));
        assert_eq!(attempts, 1);
        let elapsed = std::cell::Cell::new(Duration::ZERO);
        let mut attempts = 0;
        let error = retry_text_busy_with::<()>(
            || {
                attempts += 1;
                Err(std::io::Error::from_raw_os_error(libc::ETXTBSY))
            },
            || elapsed.get(),
            |delay| elapsed.set(elapsed.get() + delay),
        )
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ETXTBSY));
        assert_eq!(elapsed.get(), Duration::from_secs(1));
        assert_eq!(attempts, 101);
    }

    #[test]
    fn probe_recovers_after_real_writable_descriptor_closes() {
        if run_in_child("tests::probe_recovers_after_real_writable_descriptor_closes") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("probe");
        executable(&path, b"#!/bin/sh\nexit 0\n");
        let writer = OpenOptions::new().write(true).open(&path).unwrap();
        assert_eq!(
            Command::new(&path).output().unwrap_err().raw_os_error(),
            Some(libc::ETXTBSY)
        );
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(writer);
        });
        let output = retry_text_busy(|| Command::new(&path).output()).unwrap();
        closer.join().unwrap();
        assert!(output.status.success());
    }

    fn executable(path: &Path, contents: &[u8]) {
        fs::write(path, contents).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[test]
    fn original_path_rejects_symlinks_readonly_hardlinks_and_changed_inode_or_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("original.AppImage");
        executable(&path, b"original");
        let target = Target::open(&path).unwrap();
        target.unchanged().unwrap();
        let alias = dir.path().join("alias");
        symlink(&path, &alias).unwrap();
        assert!(Target::open(&alias).is_err());
        fs::hard_link(&path, dir.path().join("hardlink")).unwrap();
        assert!(Target::open(&path).is_err());
        fs::remove_file(dir.path().join("hardlink")).unwrap();
        fs::write(&path, b"changed").unwrap();
        assert!(target.unchanged().is_err());
        executable(&dir.path().join("replacement"), b"original");
        fs::rename(dir.path().join("replacement"), &path).unwrap();
        assert!(target.unchanged().is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o555)).unwrap();
        assert!(Target::open(&path).is_err());
    }

    #[test]
    fn abandoned_link_recovery_requires_private_stage_and_free_lock() {
        if run_in_child("tests::abandoned_link_recovery_requires_private_stage_and_free_lock") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Okilum.AppImage");
        let digest = StageTarget::for_target(&target).unwrap().name_sha256;
        let other = dir.path().join("Other.AppImage");
        let other_binding = serde_json::to_vec(&StageTarget::for_target(&other).unwrap()).unwrap();
        let owned_binding = serde_json::to_vec(&StageTarget::for_target(&target).unwrap()).unwrap();

        #[derive(Clone, Copy)]
        enum Kind {
            Valid,
            Busy,
            Public,
            Unrelated,
            WrongFile,
            LegacyUnproven,
            OtherTarget,
            MissingBinding,
            PublicBinding,
            WrongBinding,
            SymlinkBinding,
        }

        for (label, kind, recovered) in [
            ("valid", Kind::Valid, true),
            ("busy", Kind::Busy, false),
            ("public", Kind::Public, false),
            ("unrelated", Kind::Unrelated, false),
            ("wrong-file", Kind::WrongFile, false),
            ("legacy-unproven", Kind::LegacyUnproven, false),
            ("other-target", Kind::OtherTarget, false),
            ("missing-binding", Kind::MissingBinding, false),
            ("public-binding", Kind::PublicBinding, false),
            ("wrong-binding", Kind::WrongBinding, false),
            ("symlink-binding", Kind::SymlinkBinding, false),
        ] {
            let case_dir = tempfile::tempdir().unwrap();
            let target = case_dir.path().join("Okilum.AppImage");
            executable(&target, b"original");
            let stage = match kind {
                Kind::Valid | Kind::Busy | Kind::WrongFile => {
                    stage_directory(&target).unwrap().keep()
                }
                Kind::Public => {
                    let s = stage_directory(&target).unwrap().keep();
                    fs::set_permissions(&s, fs::Permissions::from_mode(0o755)).unwrap();
                    s
                }
                Kind::Unrelated => {
                    let s = case_dir.path().join("unrelated");
                    fs::create_dir(&s).unwrap();
                    fs::set_permissions(&s, fs::Permissions::from_mode(0o700)).unwrap();
                    s
                }
                Kind::LegacyUnproven => {
                    let s = case_dir.path().join(".okilum-update-legacy");
                    fs::create_dir(&s).unwrap();
                    fs::set_permissions(&s, fs::Permissions::from_mode(0o700)).unwrap();
                    s
                }
                Kind::OtherTarget => stage_directory(&case_dir.path().join("Other.AppImage"))
                    .unwrap()
                    .keep(),
                Kind::MissingBinding => {
                    let s = case_dir
                        .path()
                        .join(format!("{STAGE_PREFIX}{digest}-nobind"));
                    fs::create_dir(&s).unwrap();
                    fs::set_permissions(&s, fs::Permissions::from_mode(0o700)).unwrap();
                    s
                }
                Kind::PublicBinding => {
                    let s = stage_directory(&target).unwrap().keep();
                    fs::set_permissions(
                        s.join(STAGE_TARGET_FILE),
                        fs::Permissions::from_mode(0o644),
                    )
                    .unwrap();
                    s
                }
                Kind::WrongBinding => {
                    let s = case_dir
                        .path()
                        .join(format!("{STAGE_PREFIX}{digest}-wrong"));
                    fs::create_dir(&s).unwrap();
                    fs::set_permissions(&s, fs::Permissions::from_mode(0o700)).unwrap();
                    write_private_atomic(&s.join(STAGE_TARGET_FILE), &other_binding).unwrap();
                    s
                }
                Kind::SymlinkBinding => {
                    let s = case_dir.path().join(format!("{STAGE_PREFIX}{digest}-sym"));
                    fs::create_dir(&s).unwrap();
                    fs::set_permissions(&s, fs::Permissions::from_mode(0o700)).unwrap();
                    let real = case_dir.path().join("real-target.json");
                    fs::write(&real, &owned_binding).unwrap();
                    symlink(&real, s.join(STAGE_TARGET_FILE)).unwrap();
                    s
                }
            };
            let previous = if matches!(kind, Kind::WrongFile) {
                "other.AppImage"
            } else {
                "previous.AppImage"
            };
            fs::hard_link(&target, stage.join(previous)).unwrap();
            assert_eq!(fs::metadata(&target).unwrap().nlink(), 2);
            assert!(Target::open(&target)
                .unwrap_err()
                .to_string()
                .contains("without links"));
            let busy = matches!(kind, Kind::Busy);
            let lock = busy.then(|| update_lock(&target).unwrap());
            let result = recover_interrupted_at(&target);
            assert_eq!(result.is_ok(), !busy, "{label}");
            assert_eq!(Target::open(&target).is_ok(), recovered, "{label}");
            assert_eq!(
                fs::metadata(&target).unwrap().nlink(),
                if recovered { 1 } else { 2 },
                "{label}"
            );
            assert_eq!(
                stage.join(previous).exists(),
                !recovered,
                "{label}: backup link fate"
            );
            drop(lock);
        }
    }

    #[test]
    fn stage_retention_keeps_only_newest_completed_and_ignores_unsafe_entries() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Okilum.AppImage");
        let other = dir.path().join("Other.AppImage");
        let first = stage_directory(&target).unwrap().keep();
        fs::write(first.join("completed"), b"committed").unwrap();
        // Resolve equal timestamps deterministically by the same path tie-breaker.
        let second = stage_directory(&target).unwrap().keep();
        fs::write(second.join("completed"), b"committed").unwrap();
        let unfinished = stage_directory(&target).unwrap().keep();
        let other_stage = stage_directory(&other).unwrap().keep();
        let legacy = dir.path().join(".okilum-update-legacy");
        fs::create_dir(&legacy).unwrap();
        fs::set_permissions(&legacy, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(legacy.join("previous.AppImage"), b"legacy").unwrap();
        let public = dir.path().join(".okilum-update-public");
        fs::create_dir(&public).unwrap();
        fs::set_permissions(&public, fs::Permissions::from_mode(0o755)).unwrap();
        let alias = dir.path().join(".okilum-update-symlink");
        symlink(&public, &alias).unwrap();
        assert_eq!(owned_stages(&target).unwrap().len(), 3);
        let mut ordered = [first.clone(), second.clone()];
        ordered.sort_by_key(|p| {
            (
                fs::metadata(p.join("completed"))
                    .unwrap()
                    .modified()
                    .unwrap(),
                p.clone(),
            )
        });
        let newest = ordered.last().unwrap();
        prune_stages(&target).unwrap();
        assert_eq!(owned_stages(&target).unwrap(), vec![newest.clone()]);
        assert!(!unfinished.exists());
        assert!(other_stage.is_dir());
        assert_eq!(
            fs::read(legacy.join("previous.AppImage")).unwrap(),
            b"legacy"
        );
        assert!(public.is_dir());
        assert!(fs::symlink_metadata(alias)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn retention_preserves_newest_interrupted_replacement_without_startup_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("Okilum.AppImage");
        let completed = stage_directory(&target).unwrap().keep();
        fs::write(completed.join("completed"), b"committed").unwrap();
        let old = stage_directory(&target).unwrap().keep();
        executable(&old.join("previous.AppImage"), b"older recovery");
        fs::write(old.join("apply.log"), b"Applied, no startup receipt").unwrap();
        let new = stage_directory(&target).unwrap().keep();
        executable(&new.join("previous.AppImage"), b"newer recovery");
        fs::write(new.join("apply.log"), b"Applied, no startup receipt").unwrap();
        let mut candidates = [old, new];
        candidates.sort_by_key(|p| (fs::metadata(p).unwrap().modified().unwrap(), p.clone()));
        let newest = candidates.last().unwrap();
        let previous = fs::read(newest.join("previous.AppImage")).unwrap();
        assert_eq!(owned_stages(&target).unwrap().len(), 3);
        prune_stages(&target).unwrap();
        assert!(completed.join("completed").exists());
        assert_eq!(
            fs::read(newest.join("previous.AppImage")).unwrap(),
            previous
        );
        assert!(newest.join("apply.log").exists());
        assert_eq!(owned_stages(&target).unwrap().len(), 2);
        assert!(!candidates[0].exists());
    }

    #[test]
    fn shutdown_timeout_and_term_remove_only_the_unapplied_backup_link() {
        let own = std::process::id();
        // An older caller passes only the PID.
        for (signal, old) in [
            (false, recovery::process_identity(own)),
            (false, own.to_string()),
            (true, recovery::process_identity(own)),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("Okilum.AppImage");
            executable(&target, b"original");
            let stage = stage_directory(&target).unwrap();
            fs::hard_link(&target, stage.path().join("previous.AppImage")).unwrap();
            let ready = "trap 'trap - EXIT; cleanup_unapplied; exit 1' HUP INT TERM\n";
            let script = apply_script();
            assert!(script.contains(ready));
            let mut body =
                script.replace(ready, &format!("{ready}printf ready > \"$stage/ready\"\n"));
            if !signal {
                for (limit, short) in [
                    ("close_limit=120", "close_limit=1"),
                    ("close_give_up=3600", "close_give_up=3"),
                ] {
                    assert!(body.contains(limit));
                    body = body.replace(limit, short);
                }
                body = body.replace("sleep 1", "sleep 0.01");
            }
            let log = File::create(stage.path().join("apply.log")).unwrap();
            let mut child = Command::new("/bin/sh")
                .args(["-c", &body, "test", &old])
                .arg(&target)
                .arg(stage.path())
                .args(["unused", "unused"])
                .stdout(log.try_clone().unwrap())
                .stderr(log)
                .spawn()
                .unwrap();
            if signal {
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                while !stage.path().join("ready").exists() {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "helper did not install traps"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
            }
            assert!(!child.wait().unwrap().success());
            let log = fs::read_to_string(stage.path().join("apply.log")).unwrap();
            if !signal {
                assert!(log.contains("Shutdown timed out"));
                assert!(log.contains("nothing was started"));
            }
            assert_eq!(fs::read(&target).unwrap(), b"original");
            assert_eq!(fs::metadata(&target).unwrap().nlink(), 1);
            assert!(!stage.path().join("previous.AppImage").exists());
            Target::open(&target).unwrap();
        }
    }

    const FILE_SYNC_ONLY: &str = r#"
# A whole-filesystem flush represents unrelated blocked I/O. Fail immediately
# rather than sleeping past the unchanged helper deadline. Positive controls
# below require every expected file/directory flush to reach the real utility.
sync() {
    test "$#" -gt 1 && test "$1" = -- || { echo 'unrelated filesystem I/O requested' >&2; return 91; }
    shift
    for sync_path do printf '%s\n' "$sync_path" >> "$SYNC_CALLS"; done
    command sync -- "$@"
}
"#;

    /// The production apply helper, real rename/rollback and real child process.
    /// Fake executable bodies are transaction controls, not native AppImage proof.
    fn transaction(payload: &[u8], tamper: bool, changed: bool) -> (Vec<u8>, String) {
        transaction_at(
            payload,
            tamper,
            changed,
            "apps",
            "Original with spaces.AppImage",
        )
    }
    fn transaction_at(
        payload: &[u8],
        tamper: bool,
        changed: bool,
        parent: &str,
        basename: &str,
    ) -> (Vec<u8>, String) {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join(parent);
        fs::create_dir(&parent).unwrap();
        let stage = parent.join("stage");
        fs::create_dir(&stage).unwrap();
        let original = parent.join(basename);
        executable(&original, b"original");
        Target::open(&original).unwrap().unchanged().unwrap();
        fs::hard_link(&original, stage.join("previous.AppImage")).unwrap();
        executable(&stage.join("new.AppImage"), payload);
        let digest = sha(&stage.join("new.AppImage")).unwrap();
        let old_digest = sha(&original).unwrap();
        if tamper {
            fs::write(stage.join("new.AppImage"), b"tampered").unwrap();
        }
        if changed {
            fs::write(&original, b"external replacement").unwrap();
        }
        let output = Command::new("/bin/sh")
            .current_dir(dir.path())
            .env("SYNC_CALLS", stage.join("sync-calls"))
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .args([
                "-c",
                &format!("{FILE_SYNC_ONLY}\n{}", apply_script()),
                "test",
                "2147483647",
            ])
            .arg(&original)
            .arg(&stage)
            .arg(digest)
            .arg(&old_digest)
            .arg("--vault")
            .arg("path with spaces")
            .output()
            .unwrap();
        assert!(!dir.path().join("injected").exists());
        if !tamper && !changed {
            let committed = stage.join("completed").exists();
            let external_replacement = !committed && sha(&original).unwrap() != old_digest;
            assert_eq!(
                output.status.success(),
                !external_replacement,
                "helper must refuse rollback over an external replacement: {:?}",
                output
            );
            let calls = fs::read_to_string(stage.join("sync-calls")).unwrap();
            let marker_pair = format!(
                "{}\n{}\n",
                stage.join("apply-interrupted.tmp").display(),
                stage.display()
            );
            let state_pair = format!(
                "{}\n{}\n",
                stage.join("apply-state.tmp").display(),
                parent.display()
            );
            let target_pair = format!("{}\n{}\n", original.display(), parent.display());
            let expected = if committed {
                format!(
                    "{marker_pair}{state_pair}{target_pair}{state_pair}{}\n{}\n{}\n",
                    stage.join("completed.tmp").display(),
                    stage.display(),
                    parent.display(),
                )
            } else if external_replacement {
                // The independent installer owns the new file. The identity
                // guard must stop before rollback, and clear stale apply state.
                format!(
                    "{marker_pair}{state_pair}{target_pair}{state_pair}{}\n{}\n",
                    stage.display(),
                    parent.display()
                )
            } else {
                // Failed launch must clear the interruption marker, persist both
                // the restored image and its parent, then remove durable apply
                // state and persist parent.
                format!(
                    "{marker_pair}{state_pair}{target_pair}{state_pair}{}\n{target_pair}{}\n",
                    stage.display(),
                    parent.display()
                )
            };
            assert_eq!(calls, expected, "exact commit/rollback fsync operands");
        }

        if tamper || changed {
            assert_eq!(fs::metadata(&original).unwrap().nlink(), 1);
            assert!(!stage.join("previous.AppImage").exists());
            Target::open(&original).unwrap();
        }
        if !tamper && fs::read(&original).unwrap() != b"original" && !changed {
            assert_eq!(
                fs::read(stage.join("previous.AppImage")).unwrap(),
                b"original"
            );
        }
        (
            fs::read(original).unwrap(),
            String::from_utf8_lossy(&[output.stdout, output.stderr].concat()).into_owned(),
        )
    }
    #[test]
    fn apply_preserves_original_on_tamper_and_external_change_and_rolls_back_launch_failure() {
        let good = b"#!/bin/sh\ntouch \"$OKILUM_APPIMAGE_UPDATE_RECEIPT/started\"\ntest \"$1\" = --appimage-extract-and-run && test \"$2\" = --vault && test \"$3\" = 'path with spaces'\n";
        let (result, log) = transaction(good, false, false);
        assert_eq!(result, good);
        assert!(log.contains("Applied")); // positive control: helper actually applied
        assert_eq!(transaction(good, true, false).0, b"original");
        assert_eq!(transaction(good, false, true).0, b"external replacement");
        let (result, log) = transaction(b"#!/bin/sh\nexit 42\n", false, false);
        assert_eq!(result, b"original");
        assert!(log.contains("restoring previous AppImage"));
    }
    #[test]
    fn unusual_paths_restore_failed_replacement_but_preserve_external_install() {
        for name in [
            "Okilum\\beta.AppImage",
            "Okilum\nbeta.AppImage",
            "Okilum beta.AppImage",
            "Okilum'$(touch injected)`touch injected`;beta.AppImage",
        ] {
            // Exercise both the target basename and the stage's user-owned parent.
            for (parent, basename) in [("apps", name), (name, "original.AppImage")] {
                let (result, log) =
                    transaction_at(b"#!/bin/sh\nexit 42\n", false, false, parent, basename);
                assert!(log.contains("Applied;"), "{parent:?}/{basename:?}: {log}");
                assert!(log.contains("restoring previous AppImage"), "{log}");
                assert_eq!(result, b"original", "{parent:?}/{basename:?}");

                // Rename over the running script, just like an independent installer.
                // The original backup must survive and rollback must not clobber it.
                let external = b"#!/bin/sh\nprintf 'external replacement' > \"$OKILUM_APPIMAGE_UPDATE_RECEIPT/external\"\nmv -f -- \"$OKILUM_APPIMAGE_UPDATE_RECEIPT/external\" \"$0\"\nexit 42\n";
                let (result, log) = transaction_at(external, false, false, parent, basename);
                assert!(log.contains("Applied;"), "{parent:?}/{basename:?}: {log}");
                assert!(log.contains("restoring previous AppImage"), "{log}");
                assert_eq!(result, b"external replacement", "{parent:?}/{basename:?}");
                assert_eq!(
                    transaction_at(external, true, false, parent, basename).0,
                    b"original"
                );
                assert_eq!(
                    transaction_at(external, false, true, parent, basename).0,
                    b"external replacement"
                );
            }
        }
    }
    /// Review of ff8823d5: the lock and the gate may already occupy each
    /// other's targets (or their own) when the helper is spawned. Every
    /// overlap must still end with the lock at fd 9 and the gate at fd 8.
    #[test]
    fn lock_and_gate_land_on_their_targets_whatever_their_source_descriptors() {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join("lock");
        let gate_path = dir.path().join("gate");
        let lock = File::create(&lock_path).unwrap();
        let gate = File::create(&gate_path).unwrap();
        // Park both well away from every slot a case arranges below.
        let parked = |file: &File| {
            let fd = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 100) };
            assert!(fd >= 100);
            fd
        };
        let (lock_parked, gate_parked) = (parked(&lock), parked(&gate));
        // (lock source, gate source) as the child holds them before placement.
        for (lock_at, gate_at) in [(8, 9), (9, 8), (9, 20), (20, 8), (20, 21)] {
            let output = unsafe {
                Command::new("/bin/sh")
                    .args(["-c", "readlink /proc/$$/fd/8 /proc/$$/fd/9"])
                    .pre_exec(move || {
                        if libc::dup2(lock_parked, lock_at) == -1
                            || libc::dup2(gate_parked, gate_at) == -1
                        {
                            return Err(std::io::Error::last_os_error());
                        }
                        place_descriptors([(lock_at, 9), (gate_at, 8)])
                    })
                    .output()
                    .unwrap()
            };
            assert!(
                output.status.success(),
                "lock={lock_at} gate={gate_at}: {output:?}"
            );
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                format!("{}\n{}\n", gate_path.display(), lock_path.display()),
                "fd 8 must be the gate and fd 9 the lock (lock={lock_at} gate={gate_at})"
            );
        }
        close_fd(lock_parked);
        close_fd(gate_parked);
    }

    #[test]
    fn running_executable_is_replaceable_even_though_write_open_is_etxtbsy() {
        let path = std::env::current_exe().unwrap();
        let error = OpenOptions::new().write(true).open(&path).unwrap_err();
        assert_eq!(
            error.raw_os_error(),
            Some(libc::ETXTBSY),
            "positive kernel control"
        );
        Target::open(&path).unwrap().unchanged().unwrap();
    }

    #[test]
    fn producer_receipt_confirms_in_same_version_under_standard_umask() {
        use std::os::unix::process::CommandExt;
        const MODE: &str = "OKILUM_RECEIPT_ROUNDTRIP_TEST";
        let source = "a".repeat(40);
        match std::env::var(MODE).as_deref() {
            Ok("confirm") => {
                assert!(confirm_startup("5010", &source, |_| ()).unwrap());
                return;
            }
            Ok("produce") => {}
            _ => {
                let mut command = Command::new(std::env::current_exe().unwrap());
                command
                    .args([
                        "--exact",
                        "tests::producer_receipt_confirms_in_same_version_under_standard_umask",
                        "--nocapture",
                    ])
                    .env(MODE, "produce");
                unsafe {
                    command.pre_exec(|| {
                        libc::umask(0o022);
                        Ok(())
                    });
                }
                assert!(command.status().unwrap().success());
                return;
            }
        }
        let root = tempfile::tempdir().unwrap();
        let image = root.path().join("Okilum.AppImage");
        executable(&image, b"same-version identity fixture");
        // This is the exact directory producer used by Staged::prepare_with.
        let directory = stage_directory(&image).unwrap();
        let metadata = fs::symlink_metadata(directory.path()).unwrap();
        assert_eq!(metadata.mode() & 0o777, 0o700);
        assert_eq!(metadata.uid(), unsafe { libc::geteuid() });
        let mut expected = release();
        expected.sha256 = sha(&image).unwrap();
        fs::write(
            directory.path().join("expected.json"),
            serde_json::to_vec(&expected).unwrap(),
        )
        .unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::producer_receipt_confirms_in_same_version_under_standard_umask",
                "--nocapture",
            ])
            .env(MODE, "confirm")
            .env("APPIMAGE", &image)
            .env("OKILUM_APPIMAGE_UPDATE_RECEIPT", directory.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "confirmation failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            fs::read(directory.path().join("started")).unwrap(),
            b"startup confirmed\n"
        );
    }

    #[test]
    fn confirmed_long_lived_child_does_not_retain_transaction_lock_or_trigger_late_rollback() {
        use std::os::fd::AsRawFd;
        let dir = tempfile::tempdir().unwrap();
        let stage = dir.path().join("stage");
        fs::create_dir(&stage).unwrap();
        let target = dir.path().join("original.AppImage");
        executable(&target, b"original");
        fs::hard_link(&target, stage.join("previous.AppImage")).unwrap();
        let payload = b"#!/bin/sh\necho $$ > \"$OKILUM_APPIMAGE_UPDATE_RECEIPT/child-pid\"\ntouch \"$OKILUM_APPIMAGE_UPDATE_RECEIPT/started\"\nexec sleep 30\n";
        let payload = [
            b"#!/bin/sh\nif [ \"$1\" = --probe-exec ]; then exit 0; fi\n".as_slice(),
            &payload[b"#!/bin/sh\n".len()..],
        ]
        .concat();
        let payload = payload.as_slice();
        executable(&stage.join("new.AppImage"), payload);
        let clock = std::time::Instant::now();
        let probe = retry_text_busy(|| {
            Command::new(stage.join("new.AppImage"))
                .arg("--probe-exec")
                .output()
        })
        .expect("fixture executable spawn failed (check path, mode, noexec/sandbox)");
        assert!(
            probe.status.success(),
            "fixture executable preflight: {:?}",
            probe
        );
        eprintln!(
            "helper trace: executable preflight PASS at {:?}; path={:?}, mode={:o}",
            clock.elapsed(),
            stage.join("new.AppImage"),
            fs::metadata(stage.join("new.AppImage"))
                .unwrap()
                .permissions()
                .mode()
        );
        let lockpath = dir.path().join("lock");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&lockpath)
            .unwrap();
        assert_eq!(
            unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        let fd = lock.as_raw_fd();
        let log_path = stage.join("apply.log");
        let log = File::create(&log_path).unwrap();
        // Instrument only this existing regression; production APPLY is unchanged.
        let mut traced = String::from(
            r#"
trace_stage() { stage_name=$1; printf 'helper trace %s stage=%s pid=%s\n' "$(date -u +%s.%N)" "$stage_name" "$$" >&2; }
trap 'rc=$?; printf "helper exit rc=%s stage=%s\n" "$rc" "${stage_name:-shell-start}" >&2' 0
trace_stage shell-start

"#,
        );
        let mut body = apply_script().to_string();
        for (before, after) in [
            (
                "n=0\nwhile old_alive",
                "trace_stage shutdown-wait\nn=0\nwhile old_alive",
            ),
            (
                "# Revalidate both",
                "trace_stage shutdown-complete\n# Revalidate both",
            ),
            (
                "actual=$(sha256sum < \"$stage/previous.AppImage\")",
                "trace_stage hash-original\nactual=$(sha256sum < \"$stage/previous.AppImage\")",
            ),
            (
                "actual=$(sha256sum < \"$stage/new.AppImage\")",
                "trace_stage hash-new\nactual=$(sha256sum < \"$stage/new.AppImage\")",
            ),
            (
                "mv -f -- \"$stage/new.AppImage\" \"$target\"",
                "trace_stage rename\nmv -f -- \"$stage/new.AppImage\" \"$target\"",
            ),
            (
                "sync -- \"$target\" \"$(dirname -- \"$target\")\"",
                "trace_stage sync-target\nsync -- \"$target\" \"$(dirname -- \"$target\")\"\ntrace_stage sync-target-complete",
            ),
            (
                "echo 'Applied;",
                "trace_stage post-rename-message\necho 'Applied;",
            ),
            (
                "OKILUM_APPIMAGE_UPDATE_RECEIPT=\"$stage\" exec_build_sh",
                "trace_stage child-spawn\nOKILUM_APPIMAGE_UPDATE_RECEIPT=\"$stage\" exec_build_sh",
            ),
            (
                "if test -f \"$stage/started\"; then",
                "trace_stage startup-wait-complete\nif test -f \"$stage/started\"; then",
            ),
        ] {
            assert!(body.contains(before), "trace stage disappeared: {before}");
            body = body.replace(before, after);
        }
        traced.push_str(FILE_SYNC_ONLY);
        traced.push_str(&body);
        // The production spawn: lock as fd 9, no other inherited descriptor.
        let mut command = helper_command(&traced);
        command
            .env("SYNC_CALLS", stage.join("sync-calls"))
            .arg("2147483647")
            .arg(&target)
            .arg(&stage)
            .arg(sha(&stage.join("new.AppImage")).unwrap())
            .arg(sha(&target).unwrap())
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log));
        let (mut helper, _) =
            start_helper(command, fd, false).expect("/bin/sh helper spawn/pre_exec failed");
        eprintln!(
            "helper trace: spawn PASS pid={} at {:?}; lock_fd={fd}; log={:?}",
            helper.id(),
            clock.elapsed(),
            log_path
        );
        drop(lock);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = helper.try_wait().unwrap() {
                let output = fs::read_to_string(&log_path).unwrap_or_default();
                eprintln!(
                    "helper trace: exit {status} at {:?}\n{output}",
                    clock.elapsed()
                );
                assert!(status.success(), "helper exit {status}: {output}");
                break;
            }
            if std::time::Instant::now() >= deadline {
                let output = fs::read_to_string(&log_path).unwrap_or_default();
                let started = stage.join("started").exists();
                let completed = stage.join("completed").exists();
                let _ = helper.kill();
                let _ = helper.wait();
                if let Ok(pid) = fs::read_to_string(stage.join("child-pid")) {
                    if let Ok(pid) = pid.trim().parse::<i32>() {
                        unsafe {
                            libc::kill(pid, libc::SIGTERM);
                        }
                    }
                }
                panic!("helper did not finish within 10s; started={started}, completed={completed}; apply log: {output}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let sync_calls = fs::read_to_string(stage.join("sync-calls")).unwrap();
        let synced: Vec<_> = sync_calls.lines().map(PathBuf::from).collect();
        assert_eq!(
            synced,
            vec![
                stage.join("apply-interrupted.tmp"),
                stage.clone(),
                stage.join("apply-state.tmp"),
                dir.path().to_path_buf(),
                target.clone(),
                dir.path().to_path_buf(),
                stage.join("apply-state.tmp"),
                dir.path().to_path_buf(),
                stage.join("completed.tmp"),
                stage.clone(),
                dir.path().to_path_buf(),
            ],
            "apply and commit must fsync only their own files and rename directories"
        );
        let pid: i32 = fs::read_to_string(stage.join("child-pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(
            unsafe { libc::kill(pid, 0) },
            0,
            "new application is still open"
        );
        let second = OpenOptions::new()
            .read(true)
            .write(true)
            .open(lockpath)
            .unwrap();
        let reacquired = unsafe { libc::flock(second.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
        assert_eq!(
            reacquired, 0,
            "another update can stage while the new app is open"
        );
        assert_eq!(
            fs::read(&target).unwrap(),
            payload,
            "later session failure cannot roll back a committed update"
        );
    }

    /// A directory fd without FD_CLOEXEC at >= 1023, like the AppImage
    /// runtime's keep-alive handle into its FUSE mount (#3076).
    fn leaked_mount_handle(mount: &Path) -> (File, i32) {
        use std::os::fd::AsRawFd;
        fs::create_dir(mount).unwrap();
        let handle = File::open(mount).unwrap();
        // F_DUPFD (unlike F_DUPFD_CLOEXEC) clears close-on-exec on the copy.
        let leaked = unsafe { libc::fcntl(handle.as_raw_fd(), libc::F_DUPFD, 1023) };
        assert!(leaked >= 1023, "{}", std::io::Error::last_os_error());
        assert_eq!(
            unsafe { libc::fcntl(leaked, libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
        (handle, leaked)
    }

    fn close_fd(fd: i32) {
        assert_eq!(unsafe { libc::close(fd) }, 0);
    }

    #[test]
    fn relaunched_build_and_helper_inherit_no_descriptor_into_the_old_image() {
        if run_in_child(
            "tests::relaunched_build_and_helper_inherit_no_descriptor_into_the_old_image",
        ) {
            return;
        }
        use std::os::fd::AsRawFd;
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join("old-image-mount");
        let (_handle, leaked) = leaked_mount_handle(&mount);
        let target = dir.path().join("Okilum.AppImage");
        executable(&target, b"original");
        let stage = dir.path().join("stage");
        fs::create_dir(&stage).unwrap();
        fs::hard_link(&target, stage.join("previous.AppImage")).unwrap();
        // The new build lists its own descriptors and its parent's (the helper,
        // still waiting for this confirmation) before confirming startup.
        let payload = b"#!/bin/sh\nls -l /proc/$$/fd > \"$OKILUM_APPIMAGE_UPDATE_RECEIPT/new-fds\" 2>&1\nls -l /proc/$PPID/fd > \"$OKILUM_APPIMAGE_UPDATE_RECEIPT/helper-fds\" 2>&1\ntouch \"$OKILUM_APPIMAGE_UPDATE_RECEIPT/started\"\n";
        executable(&stage.join("new.AppImage"), payload);
        let mount_name = mount.to_string_lossy().into_owned();

        // Positive control: the probe sees a descriptor inherited by plain spawn.
        let control = dir.path().join("control");
        fs::create_dir(&control).unwrap();
        let status = retry_text_busy(|| {
            Command::new(stage.join("new.AppImage"))
                .env("OKILUM_APPIMAGE_UPDATE_RECEIPT", &control)
                .status()
        })
        .unwrap();
        assert!(status.success());
        let seen = fs::read_to_string(control.join("new-fds")).unwrap();
        assert!(
            seen.contains(&format!("{leaked} -> {mount_name}")),
            "control must see the inherited mount handle: {seen}"
        );

        let lockpath = dir.path().join("lock");
        let lock = File::create(&lockpath).unwrap();
        let log_path = dir.path().join("apply.log");
        let log = File::create(&log_path).unwrap();
        let mut command = helper_command(&format!("{FILE_SYNC_ONLY}\n{}", apply_script()));
        command
            .env("SYNC_CALLS", stage.join("sync-calls"))
            .arg("2147483647")
            .arg(&target)
            .arg(&stage)
            .arg(sha(&stage.join("new.AppImage")).unwrap())
            .arg(sha(&target).unwrap())
            .stdout(log.try_clone().unwrap())
            .stderr(log);
        let (mut helper, _) = start_helper(command, lock.as_raw_fd(), false).unwrap();
        // The helper must face the same open mount handle as the control.
        close_fd(leaked);
        let status = helper.wait().unwrap();
        // The journal mirror's tee writes apply.log and may outlive the helper
        // by a moment, so the last line can land after it exits.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let log = loop {
            let log = fs::read_to_string(&log_path).unwrap();
            if log.contains("transaction committed") || std::time::Instant::now() >= deadline {
                break log;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success(), "{status}: {log}");
        assert!(log.contains("transaction committed"), "{log}");
        let new_fds = fs::read_to_string(stage.join("new-fds")).unwrap();
        let helper_fds = fs::read_to_string(stage.join("helper-fds")).unwrap();
        // Positive control for the parent listing: the helper holds the lock.
        assert!(
            helper_fds.contains(&format!("9 -> {}", lockpath.display())),
            "{helper_fds}"
        );
        assert!(!helper_fds.contains(&mount_name), "helper: {helper_fds}");
        assert!(!new_fds.contains(&mount_name), "new build: {new_fds}");
        assert!(
            !new_fds.contains(&lockpath.to_string_lossy().into_owned()),
            "{new_fds}"
        );
    }

    /// The pre-5.11 fallback, with the soft limit lowered below the leaked
    /// descriptor (Terra review of e77f4829): both the /proc table and the
    /// no-/proc hard-limit walk must still mark it close-on-exec.
    #[test]
    fn descriptor_scan_fallback_marks_inherited_descriptors_close_on_exec() {
        if run_in_child("tests::descriptor_scan_fallback_marks_inherited_descriptors_close_on_exec")
        {
            return;
        }
        use std::os::unix::process::CommandExt;
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join("old-image-mount");
        let (_handle, leaked) = leaked_mount_handle(&mount);
        let open = open_descriptors().expect("/proc/self/fd");
        assert!(open.contains(&leaked));
        let list = |scan: Option<Option<Vec<i32>>>| {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "ls -l /proc/$$/fd"]);
            unsafe {
                command.pre_exec(move || {
                    let mut limit = libc::rlimit {
                        rlim_cur: 0,
                        rlim_max: 0,
                    };
                    if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    limit.rlim_cur = 64;
                    if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    match &scan {
                        Some(open) => scan_close_on_exec(open.as_deref()),
                        None => Ok(()),
                    }
                });
            }
            let output = command.output().unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap()
        };
        let mount_name = mount.to_string_lossy().into_owned();
        let control = list(None);
        let from_table = list(Some(Some(open)));
        let without_proc = list(Some(None));
        close_fd(leaked);
        assert!(control.contains(&mount_name), "control: {control}");
        for scanned in [from_table, without_proc] {
            assert!(!scanned.contains(&mount_name), "scanned: {scanned}");
            assert!(scanned.contains("1 -> "), "stdio stays: {scanned}");
        }
    }

    /// Terra review of e77f4829: Command installs stdio on fds 0-2 before
    /// pre_exec, so a lock or gate that sat on one of them used to be replaced
    /// before reaching fd 9/8. Runs in a re-executed copy of this test binary
    /// because it rearranges the process's own stdio.
    #[test]
    fn lock_and_gate_on_stdio_descriptors_still_reach_fds_9_and_8() {
        use std::os::fd::AsRawFd;
        const MODE: &str = "OKILUM_STDIO_SOURCES_TEST";
        const NAME: &str = "tests::lock_and_gate_on_stdio_descriptors_still_reach_fds_9_and_8";
        if let Some(dir) = std::env::var_os(MODE) {
            let dir = PathBuf::from(dir);
            let out = File::create(dir.join("fds")).unwrap();
            let lock = File::create(dir.join("lock")).unwrap();
            // The lock on stdin; stdout closed so the gate's read end gets fd 1.
            assert_eq!(unsafe { libc::dup2(lock.as_raw_fd(), 0) }, 0);
            drop(lock);
            assert_eq!(unsafe { libc::close(1) }, 0);
            let mut command = helper_command("readlink /proc/$$/fd/8 /proc/$$/fd/9");
            command.stdout(out);
            let (mut helper, _) = start_helper(command, 0, false).unwrap();
            assert!(helper.wait().unwrap().success());
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
            .env(MODE, dir.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let fds = fs::read_to_string(dir.path().join("fds")).unwrap();
        let lines: Vec<_> = fds.lines().collect();
        assert_eq!(lines.len(), 2, "{fds}");
        assert!(
            lines[0].starts_with("pipe:["),
            "fd 8 must be the gate: {fds}"
        );
        assert_eq!(
            lines[1],
            dir.path().join("lock").to_string_lossy(),
            "fd 9 must be the lock: {fds}"
        );
    }

    /// #3077 against a real systemd user manager, with the production APPLY
    /// and spawn. Okilum (this test binary) runs as a transient service, arms
    /// a real transaction and exits, so systemd stops the unit. APPLY sleeps
    /// in an external `sleep` while it waits for the app, so a move that left
    /// a child behind would fail too. Cases:
    /// - not moved, ExitType=main (control): the update is lost;
    /// - moved, ExitType=main: the update commits;
    /// - move fails (busctl refuses), ExitType=main: arming fails while the
    ///   app is open, the helper is stopped and the original stays;
    /// - move fails, ExitType=cgroup: the unit keeps the helper; it commits.
    ///
    /// CI sets OKILUM_REQUIRE_SYSTEMD_USER so a missing manager fails, not skips.
    #[test]
    #[allow(clippy::zombie_processes)] // The helper must outlive the app side.
    fn update_commits_after_the_systemd_service_the_app_ran_in_stops() {
        use std::os::fd::AsRawFd;
        const NAME: &str = "tests::update_commits_after_the_systemd_service_the_app_ran_in_stops";
        if let Some(dir) = std::env::var_os("OKILUM_3077_DIR") {
            // The app side, inside the transient service.
            let dir = PathBuf::from(dir);
            let target = dir.join("Okilum.AppImage");
            let stage = dir.join("stage");
            let lock = File::create(dir.join("lock")).unwrap();
            let log = File::create(stage.join("apply.log")).unwrap();
            let own = cgroup_of("self").unwrap().unwrap_or_default();
            let mut command = helper_command(apply_script());
            command
                .arg(std::process::id().to_string())
                .arg(&target)
                .arg(&stage)
                .arg(sha(&stage.join("new.AppImage")).unwrap())
                .arg(sha(&target).unwrap())
                .stdout(log.try_clone().unwrap())
                .stderr(log);
            let detach = std::env::var("OKILUM_3077_DETACH").as_deref() == Ok("1");
            let (armed, placed) = match start_helper(command, lock.as_raw_fd(), detach) {
                Ok((helper, outcome)) => {
                    // Let APPLY reach its external `sleep` while the app lives.
                    std::thread::sleep(Duration::from_millis(1500));
                    let placed = cgroup_of(&helper.id().to_string())
                        .unwrap()
                        .unwrap_or_default();
                    (format!("armed {outcome:?}"), placed)
                }
                Err(error) => (format!("refused {error:#}"), "none".to_owned()),
            };
            fs::write(dir.join("outcome"), format!("{own}\n{armed}\n{placed}\n")).unwrap();
            return;
        }
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() })));
        let user = |args: &[&str]| {
            Command::new("systemctl")
                .arg("--user")
                .args(args)
                .env("XDG_RUNTIME_DIR", &runtime)
                .output()
        };
        let state = user(&["is-system-running"])
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
            .unwrap_or_default();
        if !matches!(state.as_str(), "running" | "degraded" | "starting") {
            assert!(
                std::env::var_os("OKILUM_REQUIRE_SYSTEMD_USER").is_none(),
                "systemd user manager required but unavailable (state {state:?})"
            );
            eprintln!("SKIP: no systemd user manager (state {state:?})");
            return;
        }
        // A busctl that refuses, ahead of the real one on PATH.
        let refusing = tempfile::tempdir().unwrap();
        executable(
            &refusing.path().join("busctl"),
            b"#!/bin/sh\necho 'refused by the test' >&2\nexit 1\n",
        );
        let payload = b"#!/bin/sh\ntouch \"$OKILUM_APPIMAGE_UPDATE_RECEIPT/started\"\n";
        // (case, move, busctl refuses, ExitType)
        for (case, detach, refuse, exit_type) in [
            ("control", false, false, "main"),
            ("moved", true, false, "main"),
            ("refused", true, true, "main"),
            ("kept", true, true, "cgroup"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("Okilum.AppImage");
            executable(&target, b"original");
            let stage = dir.path().join("stage");
            fs::create_dir(&stage).unwrap();
            fs::hard_link(&target, stage.join("previous.AppImage")).unwrap();
            executable(&stage.join("new.AppImage"), payload);
            let unit = format!("okilum-3077-test-{}-{case}.service", std::process::id());
            let mut command = Command::new("systemd-run");
            command
                .env("XDG_RUNTIME_DIR", &runtime)
                .args(["--user", "--quiet", "--collect", "--unit", &unit])
                .args(["--property", "Type=exec"])
                .args(["--property", &format!("ExitType={exit_type}")])
                .arg(format!("--setenv=OKILUM_3077_DIR={}", dir.path().display()))
                .arg(format!("--setenv=OKILUM_3077_DETACH={}", u8::from(detach)));
            if refuse {
                command.arg(format!(
                    "--setenv=PATH={}:/usr/local/bin:/usr/bin:/bin",
                    refusing.path().display()
                ));
            }
            let status = command
                .arg("--")
                .arg(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
                .status()
                .unwrap();
            assert!(status.success(), "systemd-run {unit}");
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            loop {
                let active = user(&["is-active", &unit]).unwrap();
                let active = String::from_utf8_lossy(&active.stdout).trim().to_owned();
                if matches!(active.as_str(), "inactive" | "failed") {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "{unit} still {active}"
                );
                std::thread::sleep(Duration::from_millis(50));
            }
            // APPLY notices the exit within a second; the commit follows.
            let committed = stage.join("completed");
            let deadline = std::time::Instant::now() + Duration::from_secs(15);
            let expect_commit = matches!(case, "moved" | "kept");
            while expect_commit && !committed.exists() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            if !expect_commit {
                // Give a wrongly surviving helper the time it would need.
                std::thread::sleep(Duration::from_secs(4));
            }
            let outcome = fs::read_to_string(dir.path().join("outcome")).unwrap_or_default();
            let log = fs::read_to_string(stage.join("apply.log")).unwrap_or_default();
            let lines: Vec<_> = outcome.lines().collect();
            assert_eq!(
                lines.len(),
                3,
                "{case}: the app side did not finish: {outcome} {log}"
            );
            assert!(
                lines[0].ends_with(&format!("/{unit}")),
                "{case}: the app must run in the service unit: {outcome}"
            );
            match case {
                "control" => {
                    assert!(lines[2].ends_with(&format!("/{unit}")), "{outcome}");
                    assert!(
                        !committed.exists() && fs::read(&target).unwrap() == b"original",
                        "control: systemd did not kill {unit}'s cgroup, so the test proves nothing: {log}"
                    );
                }
                "moved" => {
                    assert!(
                        lines[1].contains("Helper moved into okilum-update-"),
                        "{outcome}"
                    );
                    assert!(lines[2].ends_with(".scope"), "{outcome}");
                    assert!(
                        committed.exists(),
                        "update lost with {unit}: {outcome}\n{log}"
                    );
                    assert_eq!(fs::read(&target).unwrap(), payload, "{log}");
                }
                "refused" => {
                    assert!(lines[1].starts_with("refused "), "{outcome}");
                    assert!(lines[1].contains("refused by the test"), "{outcome}");
                    assert!(!committed.exists(), "{log}");
                    assert_eq!(fs::read(&target).unwrap(), b"original", "{log}");
                    assert!(
                        !stage.join("previous.AppImage").exists(),
                        "the stopped helper must remove its unapplied backup link: {log}"
                    );
                }
                _ => {
                    assert!(
                        lines[1].contains(&format!("Helper stays in {unit}")),
                        "{outcome}"
                    );
                    assert!(
                        committed.exists(),
                        "update lost with {unit}: {outcome}\n{log}"
                    );
                    assert_eq!(fs::read(&target).unwrap(), payload, "{log}");
                }
            }
        }
    }

    #[test]
    fn production_verifier_rejects_disposable_key_and_tampering() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let status = Command::new("gpg")
            .arg("--homedir")
            .arg(dir.path())
            .args([
                "--batch",
                "--pinentry-mode",
                "loopback",
                "--passphrase",
                "",
                "--quick-generate-key",
                "Disposable CI only",
                "ed25519",
                "sign",
                "0",
            ])
            .output()
            .unwrap();
        assert!(status.status.success());
        let data = dir.path().join("release.json");
        fs::write(&data, b"signed test bytes").unwrap();
        assert!(Command::new("gpg")
            .arg("--homedir")
            .arg(dir.path())
            .args(["--batch", "--detach-sign"])
            .arg(&data)
            .status()
            .unwrap()
            .success());
        let sig = dir.path().join("release.json.sig");
        // Positive control: generated signature verifies with its explicit keyring.
        assert!(Command::new("gpg")
            .arg("--homedir")
            .arg(dir.path())
            .arg("--verify")
            .arg(&sig)
            .arg(&data)
            .status()
            .unwrap()
            .success());
        let clean = tempfile::tempdir().unwrap();
        assert!(
            verify_authority(
                Path::new("gpgv"),
                &data,
                &sig,
                clean.path(),
                KEY,
                FINGERPRINT,
                None
            )
            .is_err(),
            "normal mode never accepts test trust"
        );
        fs::write(&data, b"tampered").unwrap();
        assert!(!Command::new("gpg")
            .arg("--homedir")
            .arg(dir.path())
            .arg("--verify")
            .arg(&sig)
            .arg(&data)
            .status()
            .unwrap()
            .success());
    }

    fn disposable_authority() -> (tempfile::TempDir, String, String) {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let out = Command::new("gpg")
            .arg("--homedir")
            .arg(dir.path())
            .args([
                "--batch",
                "--pinentry-mode",
                "loopback",
                "--passphrase",
                "",
                "--quick-generate-key",
                "Disposable 3325 test",
                "ed25519",
                "sign",
                "1d",
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let info = Command::new("gpg")
            .arg("--homedir")
            .arg(dir.path())
            .args(["--with-colons", "--list-keys"])
            .output()
            .unwrap();
        assert!(info.status.success());
        let fpr = String::from_utf8(info.stdout)
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("fpr:").and_then(|s| s.split(':').nth(8)))
            .unwrap()
            .to_owned();
        let exported = Command::new("gpg")
            .arg("--homedir")
            .arg(dir.path())
            .args(["--armor", "--export", &fpr])
            .output()
            .unwrap();
        assert!(exported.status.success());
        (dir, String::from_utf8(exported.stdout).unwrap(), fpr)
    }

    fn signed_fixture_release(
        signer: &Path,
        fixture: &Path,
        fingerprint: &str,
        build: u64,
        payload: &[u8],
    ) -> Release {
        let key = format!("okilum/linux/builds/{build}/{IMAGE}");
        let image = fixture.join(&key);
        fs::create_dir_all(image.parent().unwrap()).unwrap();
        fs::write(&image, payload).unwrap();
        let sig = Command::new("gpg")
            .arg("--homedir")
            .arg(signer)
            .args(["--batch", "--detach-sign"])
            .arg(&image)
            .output()
            .unwrap();
        assert!(sig.status.success(), "{sig:?}");
        let digest = sha(&image).unwrap();
        let source = format!("{build:040x}");
        let version = format!("0.1.{build}");
        let provenance_path = image.with_file_name("provenance.json");
        let provenance = serde_json::json!({
            "source_sha": source,
            "build_version": build.to_string(),
            "release_version": version,
            "sha256": digest,
        });
        fs::write(&provenance_path, serde_json::to_vec(&provenance).unwrap()).unwrap();
        Release {
            schema: 1,
            platform: "linux-appimage".to_owned(),
            channel: "beta".to_owned(),
            build,
            version,
            source,
            filename: IMAGE.to_owned(),
            sha256: digest,
            size: payload.len() as u64,
            key,
            fingerprint: fingerprint.to_owned(),
            provenance_sha256: sha(&provenance_path).unwrap(),
        }
    }

    #[test]
    fn side_by_side_images_preserve_each_others_stages_backups_and_unproven_stages() {
        if run_in_child(
            "tests::side_by_side_images_preserve_each_others_stages_backups_and_unproven_stages",
        ) {
            return;
        }
        use std::os::unix::ffi::OsStringExt;

        let dir = tempfile::tempdir().unwrap();
        let apps = dir.path().join("apps");
        fs::create_dir(&apps).unwrap();
        let app_a = apps.join("Okilum-A.AppImage");
        let app_b = apps.join("Okilum-B.AppImage");
        executable(&app_a, b"original A");
        executable(&app_b, b"original B");

        let legacy = apps.join(".okilum-update-legacy");
        fs::create_dir(&legacy).unwrap();
        fs::set_permissions(&legacy, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(legacy.join("previous.AppImage"), b"legacy backup").unwrap();

        let digest_a = StageTarget::for_target(&app_a).unwrap().name_sha256;
        let incomplete_a = apps.join(format!("{STAGE_PREFIX}{digest_a}-incomplete"));
        fs::create_dir(&incomplete_a).unwrap();
        fs::set_permissions(&incomplete_a, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(incomplete_a.join("previous.AppImage"), b"incomplete backup").unwrap();

        let public_binding_a = stage_directory(&app_a).unwrap().keep();
        fs::set_permissions(
            public_binding_a.join(STAGE_TARGET_FILE),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        fs::write(
            public_binding_a.join("previous.AppImage"),
            b"public binding",
        )
        .unwrap();

        let symlink_binding_a = apps.join(format!("{STAGE_PREFIX}{digest_a}-symlink"));
        fs::create_dir(&symlink_binding_a).unwrap();
        fs::set_permissions(&symlink_binding_a, fs::Permissions::from_mode(0o700)).unwrap();
        let outside_json = dir.path().join("outside-target.json");
        fs::write(
            &outside_json,
            serde_json::to_vec(&StageTarget::for_target(&app_a).unwrap()).unwrap(),
        )
        .unwrap();
        symlink(&outside_json, symlink_binding_a.join(STAGE_TARGET_FILE)).unwrap();
        fs::write(
            symlink_binding_a.join("previous.AppImage"),
            b"symlink binding",
        )
        .unwrap();

        // Older and newer completed stages plus an interrupted stage for A, and older stages for B.
        let b_completed_old = stage_directory(&app_b).unwrap().keep();
        fs::write(b_completed_old.join("completed"), b"b-old").unwrap();
        fs::write(b_completed_old.join("previous.AppImage"), b"B old backup").unwrap();
        let b_interrupted = stage_directory(&app_b).unwrap().keep();
        fs::write(b_interrupted.join("previous.AppImage"), b"B recovery").unwrap();

        std::thread::sleep(Duration::from_millis(20));
        let a_completed_old = stage_directory(&app_a).unwrap().keep();
        fs::write(a_completed_old.join("completed"), b"a-old").unwrap();
        fs::write(a_completed_old.join("previous.AppImage"), b"A old backup").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let a_completed_new = stage_directory(&app_a).unwrap().keep();
        fs::write(a_completed_new.join("completed"), b"a-new").unwrap();
        fs::write(a_completed_new.join("previous.AppImage"), b"A new backup").unwrap();
        let a_interrupted = stage_directory(&app_a).unwrap().keep();
        fs::write(a_interrupted.join("previous.AppImage"), b"A recovery").unwrap();

        let (signer, pubkey, fpr) = disposable_authority();
        let fixture = dir.path().join("fixture");
        fs::create_dir(&fixture).unwrap();
        let rel_a = signed_fixture_release(signer.path(), &fixture, &fpr, 5010, b"payload A");
        let rel_a2 = signed_fixture_release(signer.path(), &fixture, &fpr, 5012, b"payload A2");
        let rel_b = signed_fixture_release(signer.path(), &fixture, &fpr, 5011, b"payload B");

        let fetch = |key: &str, output: &Path, limit: u64| -> Result<()> {
            let src = fixture.join(key);
            ensure!(fs::metadata(&src)?.len() <= limit);
            fs::copy(src, output)?;
            Ok(())
        };

        let staged_a = Staged::prepare_with(
            Target::open(&app_a).unwrap(),
            rel_a,
            Path::new("gpgv"),
            &pubkey,
            &fpr,
            fetch,
        )
        .unwrap();
        let stage_a_dir = staged_a.directory.path().to_path_buf();
        assert_eq!(
            fs::read(stage_a_dir.join("new.AppImage")).unwrap(),
            b"payload A"
        );
        // Preparing A pruned A's older completed stage, leaving B's older stages untouched.
        assert!(!a_completed_old.exists());
        assert!(a_completed_new.exists());
        assert!(a_interrupted.exists());
        assert!(b_completed_old.exists());
        assert!(b_interrupted.exists());

        let staged_b = Staged::prepare_with(
            Target::open(&app_b).unwrap(),
            rel_b,
            Path::new("gpgv"),
            &pubkey,
            &fpr,
            fetch,
        )
        .unwrap();

        assert!(
            stage_a_dir.join("new.AppImage").is_file(),
            "preparing B must not delete A's unarmed stage"
        );
        assert_eq!(
            fs::read(stage_a_dir.join("new.AppImage")).unwrap(),
            b"payload A"
        );
        assert_eq!(
            fs::read(a_completed_new.join("previous.AppImage")).unwrap(),
            b"A new backup"
        );
        assert_eq!(
            fs::read(a_interrupted.join("previous.AppImage")).unwrap(),
            b"A recovery"
        );
        assert_eq!(
            fs::read(b_completed_old.join("previous.AppImage")).unwrap(),
            b"B old backup"
        );
        assert_eq!(
            fs::read(b_interrupted.join("previous.AppImage")).unwrap(),
            b"B recovery"
        );
        assert_eq!(
            fs::read(legacy.join("previous.AppImage")).unwrap(),
            b"legacy backup",
            "unproven legacy stage must stay intact"
        );
        assert_eq!(
            fs::read(incomplete_a.join("previous.AppImage")).unwrap(),
            b"incomplete backup"
        );
        assert_eq!(
            fs::read(public_binding_a.join("previous.AppImage")).unwrap(),
            b"public binding"
        );
        assert_eq!(
            fs::read(symlink_binding_a.join("previous.AppImage")).unwrap(),
            b"symlink binding"
        );

        // Next preparation for A only drops A's previous unarmed stage and leaves B's stages intact.
        drop(staged_a);
        let staged_a2 = Staged::prepare_with(
            Target::open(&app_a).unwrap(),
            rel_a2,
            Path::new("gpgv"),
            &pubkey,
            &fpr,
            fetch,
        )
        .unwrap();
        assert!(!stage_a_dir.exists());
        assert!(staged_b.directory.path().join("new.AppImage").is_file());
        assert!(b_completed_old.exists());
        assert!(b_interrupted.exists());
        assert!(legacy.join("previous.AppImage").is_file());
        assert!(incomplete_a.join("previous.AppImage").is_file());
        assert!(public_binding_a.join("previous.AppImage").is_file());
        assert!(symlink_binding_a.join("previous.AppImage").is_file());
        drop(staged_a2);
        drop(staged_b);

        // Non-UTF-8 filenames differing only in raw bytes get distinct locks and isolated stages.
        let non_utf8_a = apps.join(OsString::from_vec(b"Okilum-\xff.AppImage".to_vec()));
        let non_utf8_b = apps.join(OsString::from_vec(b"Okilum-\xfe.AppImage".to_vec()));
        executable(&non_utf8_a, b"raw a");
        executable(&non_utf8_b, b"raw b");
        let lock_a = update_lock(&non_utf8_a).unwrap();
        let lock_b =
            update_lock(&non_utf8_b).expect("distinct raw byte names must not collide on lock");
        let raw_stage_a = stage_directory(&non_utf8_a).unwrap().keep();
        let raw_stage_b = stage_directory(&non_utf8_b).unwrap().keep();
        assert_eq!(
            owned_stages(&non_utf8_a).unwrap(),
            vec![raw_stage_a.clone()]
        );
        assert_eq!(
            owned_stages(&non_utf8_b).unwrap(),
            vec![raw_stage_b.clone()]
        );
        prune_stages(&non_utf8_a).unwrap();
        assert!(raw_stage_b.is_dir());
        drop((lock_a, lock_b));
    }

    #[test]
    fn confirm_startup_enforces_stage_binding_and_accepts_legacy_unproven_receipt() {
        const MODE: &str = "OKILUM_STAGE_BINDING_CONFIRM_TEST";
        const NAME: &str =
            "tests::confirm_startup_enforces_stage_binding_and_accepts_legacy_unproven_receipt";
        let source = "a".repeat(40);
        if std::env::var_os(MODE).is_some() {
            match confirm_startup("5010", &source, |_| ()) {
                Ok(true) => return,
                Ok(false) => std::process::exit(3),
                Err(_) => std::process::exit(2),
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let app_a = dir.path().join("Okilum-A.AppImage");
        let app_b = dir.path().join("Okilum-B.AppImage");
        let bytes = b"same payload bytes";
        executable(&app_a, bytes);
        executable(&app_b, bytes);
        let mut expected = release();
        expected.sha256 = sha(&app_a).unwrap();
        let expected_json = serde_json::to_vec(&expected).unwrap();

        let run_confirm = |app: &Path, stage: &Path| {
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture"])
                .env(MODE, "confirm")
                .env("APPIMAGE", app)
                .env("OKILUM_APPIMAGE_UPDATE_RECEIPT", stage)
                .output()
                .unwrap()
        };

        // Bound stage for A confirms A and rejects B.
        let stage_a = stage_directory(&app_a).unwrap();
        fs::write(stage_a.path().join("expected.json"), &expected_json).unwrap();
        let rejected_b = run_confirm(&app_b, stage_a.path());
        assert_eq!(rejected_b.status.code(), Some(2));
        assert!(!stage_a.path().join("started").exists());
        let accepted_a = run_confirm(&app_a, stage_a.path());
        assert!(accepted_a.status.success());
        assert_eq!(
            fs::read(stage_a.path().join("started")).unwrap(),
            b"startup confirmed\n"
        );

        // Unproven legacy stage without target.json still confirms A (N -> N+1).
        let legacy = dir.path().join(".okilum-update-legacy");
        fs::create_dir(&legacy).unwrap();
        fs::set_permissions(&legacy, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(legacy.join("expected.json"), &expected_json).unwrap();
        assert!(run_confirm(&app_a, &legacy).status.success());
        assert!(legacy.join("started").is_file());

        // Legacy-named directory containing target.json is invalid/rejected.
        fs::remove_file(legacy.join("started")).unwrap();
        write_private_atomic(
            &legacy.join(STAGE_TARGET_FILE),
            &serde_json::to_vec(&StageTarget::for_target(&app_a).unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(run_confirm(&app_a, &legacy).status.code(), Some(2));
        assert!(!legacy.join("started").exists());

        // Bound-prefix stage with missing, public, or symlinked target.json is rejected.
        let digest_a = StageTarget::for_target(&app_a).unwrap().name_sha256;
        let missing = dir.path().join(format!("{STAGE_PREFIX}{digest_a}-missing"));
        fs::create_dir(&missing).unwrap();
        fs::set_permissions(&missing, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(missing.join("expected.json"), &expected_json).unwrap();
        assert_eq!(run_confirm(&app_a, &missing).status.code(), Some(2));
        assert!(!missing.join("started").exists());

        let public_meta = stage_directory(&app_a).unwrap();
        fs::write(public_meta.path().join("expected.json"), &expected_json).unwrap();
        fs::set_permissions(
            public_meta.path().join(STAGE_TARGET_FILE),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        assert_eq!(
            run_confirm(&app_a, public_meta.path()).status.code(),
            Some(2)
        );

        let sym_meta = dir.path().join(format!("{STAGE_PREFIX}{digest_a}-sym"));
        fs::create_dir(&sym_meta).unwrap();
        fs::set_permissions(&sym_meta, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(sym_meta.join("expected.json"), &expected_json).unwrap();
        let target_copy = dir.path().join("copied-target.json");
        fs::write(
            &target_copy,
            serde_json::to_vec(&StageTarget::for_target(&app_a).unwrap()).unwrap(),
        )
        .unwrap();
        symlink(&target_copy, sym_meta.join(STAGE_TARGET_FILE)).unwrap();
        assert_eq!(run_confirm(&app_a, &sym_meta).status.code(), Some(2));
    }

    /// A real child process paused inside `pre_exec` between `fork` and `exec`,
    /// holding a duplicate of every parent file descriptor (including O_CLOEXEC
    /// ones such as the update lock) until dropped.
    struct ChildPausedBeforeExec {
        release_write: Option<File>,
        spawner: Option<std::thread::JoinHandle<()>>,
    }

    impl ChildPausedBeforeExec {
        fn spawn() -> Self {
            use std::os::fd::{AsRawFd, FromRawFd};
            use std::os::unix::process::CommandExt;

            let pipe = || -> (File, File) {
                let mut fds = [0; 2];
                assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
                unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) }
            };
            let (mut ready_read, ready_write) = pipe();
            let (go_read, go_write) = pipe();
            let ready_fd = ready_write.as_raw_fd();
            let go_fd = go_read.as_raw_fd();

            let spawner = std::thread::spawn(move || {
                let mut cmd = Command::new("/bin/true");
                // SAFETY: only async-signal-safe syscalls run between fork and exec.
                unsafe {
                    cmd.pre_exec(move || {
                        let byte = *b"R";
                        loop {
                            let n = libc::write(ready_fd, byte.as_ptr().cast(), 1);
                            if n == 1 {
                                break;
                            }
                            if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                                return Err(std::io::Error::last_os_error());
                            }
                        }
                        let mut buf = [0u8; 1];
                        loop {
                            let n = libc::read(go_fd, buf.as_mut_ptr().cast(), 1);
                            if n >= 0 {
                                break;
                            }
                            if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                                return Err(std::io::Error::last_os_error());
                            }
                        }
                        Ok(())
                    });
                }
                let status = cmd.status().expect("spawn /bin/true");
                assert!(status.success());
                drop((ready_write, go_read));
            });

            let mut ack = [0u8; 1];
            ready_read
                .read_exact(&mut ack)
                .expect("child reached pre_exec");
            assert_eq!(&ack, b"R");

            Self {
                release_write: Some(go_write),
                spawner: Some(spawner),
            }
        }
    }

    impl Drop for ChildPausedBeforeExec {
        fn drop(&mut self) {
            use std::io::Write;
            if let Some(mut write) = self.release_write.take() {
                // Write a byte rather than relying on EOF: the forked child
                // itself still holds a duplicate of `go_write` until exec.
                let _ = write.write_all(b"G");
            }
            if let Some(spawner) = self.spawner.take() {
                let _ = spawner.join();
            }
        }
    }

    #[test]
    fn replacing_waiting_update_succeeds_while_child_holds_lock_before_exec() {
        if run_in_child(
            "tests::replacing_waiting_update_succeeds_while_child_holds_lock_before_exec",
        ) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("Okilum.AppImage");
        executable(&app, b"installed build");

        let (signer, pubkey, fpr) = disposable_authority();
        let fixture = dir.path().join("fixture");
        fs::create_dir(&fixture).unwrap();
        let rel_v1 = signed_fixture_release(signer.path(), &fixture, &fpr, 5010, b"payload v1");
        let rel_v2 = signed_fixture_release(signer.path(), &fixture, &fpr, 5011, b"payload v2");

        let fetch = |key: &str, output: &Path, limit: u64| -> Result<()> {
            let src = fixture.join(key);
            ensure!(fs::metadata(&src)?.len() <= limit);
            fs::copy(src, output)?;
            Ok(())
        };

        let staged_v1 = Staged::prepare_with(
            Target::open(&app).unwrap(),
            rel_v1,
            Path::new("gpgv"),
            &pubkey,
            &fpr,
            fetch,
        )
        .unwrap();

        // Another thread forks a child (e.g. background unpack) while the
        // waiting update holds the flock; the child has not reached exec yet.
        let child = ChildPausedBeforeExec::spawn();

        drop(staged_v1);
        let staged_v2 = Staged::prepare_with(
            Target::open(&app).unwrap(),
            rel_v2,
            Path::new("gpgv"),
            &pubkey,
            &fpr,
            fetch,
        )
        .expect("replacing a waiting update must succeed while a child holds the old lock fd before exec");

        assert_eq!(staged_v2.release().build, 5011);
        assert_eq!(
            fs::read(staged_v2.directory.path().join("new.AppImage")).unwrap(),
            b"payload v2"
        );
        drop(child);
        drop(staged_v2);
    }

    #[test]
    fn replace_with_keeps_lock_held_across_replacement_and_releases_on_failure() {
        const MODE: &str = "OKILUM_TEST_LOCK_PROBE";
        const NAME: &str =
            "tests::replace_with_keeps_lock_held_across_replacement_and_releases_on_failure";
        if let Some(app) = std::env::var_os(MODE) {
            match update_lock(Path::new(&app)) {
                Ok(_lock) => return,
                Err(error)
                    if error
                        .to_string()
                        .contains("Another AppImage updater is active") =>
                {
                    std::process::exit(42);
                }
                Err(error) => panic!("unexpected lock error: {error:#}"),
            }
        }
        if run_in_child(NAME) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("Okilum.AppImage");
        executable(&app, b"installed build");

        let (signer, pubkey, fpr) = disposable_authority();
        let fixture = dir.path().join("fixture");
        fs::create_dir(&fixture).unwrap();
        let rel_v1 = signed_fixture_release(signer.path(), &fixture, &fpr, 5010, b"payload v1");
        let rel_v2 = signed_fixture_release(signer.path(), &fixture, &fpr, 5011, b"payload v2");
        let rel_v3 = signed_fixture_release(signer.path(), &fixture, &fpr, 5012, b"payload v3");

        let probe_other_process = |app: &Path| {
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture"])
                .env(MODE, app)
                .status()
                .unwrap()
        };

        let fetch_ok = |key: &str, output: &Path, limit: u64| -> Result<()> {
            let src = fixture.join(key);
            ensure!(fs::metadata(&src)?.len() <= limit);
            fs::copy(src, output)?;
            Ok(())
        };

        let staged_v1 = Staged::prepare_with(
            Target::open(&app).unwrap(),
            rel_v1,
            Path::new("gpgv"),
            &pubkey,
            &fpr,
            fetch_ok,
        )
        .unwrap();
        let old_stage_dir = staged_v1.directory.path().to_path_buf();

        // Another thread forks a child while staged_v1 holds the lock.
        let child = ChildPausedBeforeExec::spawn();

        // Hand the held lock directly to the replacement preparation.
        let probed_during_replace = std::cell::Cell::new(false);
        let staged_v2 = staged_v1
            .replace_with(
                Target::open(&app).unwrap(),
                rel_v2,
                Path::new("gpgv"),
                &pubkey,
                &fpr,
                |key, output, limit| {
                    if !probed_during_replace.replace(true) {
                        assert!(
                            !old_stage_dir.exists(),
                            "superseded unarmed stage must be removed before downloading replacement"
                        );
                        assert_eq!(
                            probe_other_process(&app).code(),
                            Some(42),
                            "another process must stay excluded while replacing a waiting update"
                        );
                    }
                    fetch_ok(key, output, limit)
                },
            )
            .expect("replace_with must succeed while child holds old lock fd before exec");
        assert!(probed_during_replace.get());
        assert_eq!(staged_v2.release().build, 5011);
        assert_eq!(
            fs::read(staged_v2.directory.path().join("new.AppImage")).unwrap(),
            b"payload v2"
        );

        // Now fail halfway through a second replacement while the child STILL
        // holds a duplicate of the lock descriptor before exec.
        let failed = staged_v2.replace_with(
            Target::open(&app).unwrap(),
            rel_v3,
            Path::new("gpgv"),
            &pubkey,
            &fpr,
            |_, output, _| {
                fs::write(output, b"partial download")?;
                anyhow::bail!("simulated download failure");
            },
        );
        assert!(failed.is_err());
        assert!(
            private_stages(dir.path()).unwrap().is_empty(),
            "halfway replacement failure must leave no stage behind"
        );
        assert_eq!(
            fs::read(&app).unwrap(),
            b"installed build",
            "installed AppImage must stay untouched on failure"
        );
        assert!(
            probe_other_process(&app).success(),
            "halfway failure must release the lock even while child still holds old fd before exec"
        );
        drop(child);
    }

    #[test]
    fn two_processes_exclude_each_other_and_halfway_failure_leaves_no_lock() {
        const MODE: &str = "OKILUM_TEST_COMPETING_UPDATER";
        const NAME: &str =
            "tests::two_processes_exclude_each_other_and_halfway_failure_leaves_no_lock";
        if let Some(app) = std::env::var_os(MODE) {
            let app = PathBuf::from(app);
            let result = Staged::prepare_with(
                Target::open(&app).unwrap(),
                release(),
                Path::new("unused-gpgv"),
                KEY,
                FINGERPRINT,
                |_, _, _| anyhow::bail!("fetch must not run when lock is held"),
            );
            match result {
                Err(error)
                    if error
                        .to_string()
                        .contains("Another AppImage updater is active") =>
                {
                    std::process::exit(42);
                }
                Err(error) if error.to_string().contains("fetch must not run") => {
                    std::process::exit(0);
                }
                Ok(_) => panic!("unexpected competing updater success"),
                Err(error) => panic!("unexpected competing updater error: {error:#}"),
            }
        }
        if run_in_child(NAME) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("Okilum.AppImage");
        executable(&app, b"installed build");

        let (signer, pubkey, fpr) = disposable_authority();
        let fixture = dir.path().join("fixture");
        fs::create_dir(&fixture).unwrap();
        let rel_v1 = signed_fixture_release(signer.path(), &fixture, &fpr, 5010, b"payload v1");
        let rel_v2 = signed_fixture_release(signer.path(), &fixture, &fpr, 5011, b"payload v2");

        let run_competing_process = || {
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture"])
                .env(MODE, &app)
                .status()
                .unwrap()
        };

        let staged = Staged::prepare_with(
            Target::open(&app).unwrap(),
            rel_v1,
            Path::new("gpgv"),
            &pubkey,
            &fpr,
            |key, output, limit| {
                let src = fixture.join(key);
                ensure!(fs::metadata(&src)?.len() <= limit);
                fs::copy(src, output)?;
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(
            run_competing_process().code(),
            Some(42),
            "second process must be excluded while a waiting update holds the lock"
        );

        drop(staged);
        assert!(
            run_competing_process().success(),
            "second process must acquire the lock once the waiting update is dropped"
        );

        // Failure halfway through preparation leaves no lock behind and the
        // installed AppImage untouched.
        let failed = Staged::prepare_with(
            Target::open(&app).unwrap(),
            rel_v2,
            Path::new("gpgv"),
            &pubkey,
            &fpr,
            |_, output, _| {
                fs::write(output, b"partial")?;
                anyhow::bail!("network interrupted");
            },
        );
        assert!(failed.is_err());
        assert!(private_stages(dir.path()).unwrap().is_empty());
        assert_eq!(fs::read(&app).unwrap(), b"installed build");
        assert!(
            run_competing_process().success(),
            "second process must acquire the lock after a halfway preparation failure"
        );
    }
}
