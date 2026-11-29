//! Cross-platform decisions for the Windows first-time Sync preparation.
//! The native runner still owns Authenticode, DACLs and `syncthing generate`.
//! This module owns the resumable file set: publish three identity files
//! together, continue an unpublished generation, and accept a new helper
//! digest only while that generation has not started.
//!
//! Linux builds exercise the decisions from unit tests. The native caller is
//! Windows-only, so the library target on other hosts does not reference it.
#![cfg_attr(not(windows), allow(dead_code))]
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};

pub(crate) const IDENTITY_FILES: [&str; 3] = ["config.xml", "cert.pem", "key.pem"];
pub(crate) const IDENTITY_MARKER: &str = "identity-set.json";
const MAX_IDENTITY_BYTES: u64 = 4 * 1024 * 1024;
const MAX_HELPER_BYTES: u64 = 100_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetupPhase {
    Allocated,
    Staged,
    Generating,
    Generated,
    Configured,
    Ready,
}
impl SetupPhase {
    pub(crate) fn generation_started(self) -> bool {
        !matches!(self, Self::Allocated | Self::Staged)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HelperObserved {
    Missing,
    Regular { digest: String },
    Symlink,
    Other,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HelperDigestPlan {
    Keep,
    ReplaceWithCurrent,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum IdentityResume {
    /// Staging and the target hold no partial identity files. The caller
    /// generates into staging and calls again.
    Generate,
    /// The target holds the whole identity set.
    Published,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StartupWithoutJournal {
    Idle,
    ReconcileHelper,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentityMarker {
    schema: u32,
    config_xml: String,
    cert_pem: String,
    key_pem: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NodeKind {
    File,
    Symlink,
    Other,
}

struct Node {
    kind: NodeKind,
    bytes: Vec<u8>,
}

struct Snapshot {
    missing: bool,
    entries: BTreeMap<String, Node>,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn valid_digest(value: &str) -> Result<()> {
    ensure!(
        value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "invalid prepared executable digest"
    );
    Ok(())
}

fn allowed_name(name: &str) -> bool {
    IDENTITY_FILES.contains(&name)
        || name == IDENTITY_MARKER
        || name.starts_with(".identity-partial-")
}

/// A directory listing that does not follow links. Absence is an empty snapshot.
fn snapshot(path: &Path) -> Result<Snapshot> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Snapshot {
                missing: true,
                entries: BTreeMap::new(),
            });
        }
        Err(error) => return Err(error.into()),
        Ok(metadata) => {
            ensure!(
                !metadata.file_type().is_symlink(),
                "symlinked Sync path refused"
            );
            ensure!(metadata.is_dir(), "Sync identity path is not a directory");
        }
    }
    let mut entries = BTreeMap::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("foreign Sync preparation file refused"))?;
        let metadata = fs::symlink_metadata(entry.path())?;
        let node = if metadata.file_type().is_symlink() {
            Node {
                kind: NodeKind::Symlink,
                bytes: Vec::new(),
            }
        } else if metadata.is_file() {
            ensure!(
                metadata.len() <= MAX_IDENTITY_BYTES,
                "corrupted Sync identity file refused"
            );
            Node {
                kind: NodeKind::File,
                bytes: fs::read(entry.path())?,
            }
        } else {
            Node {
                kind: NodeKind::Other,
                bytes: Vec::new(),
            }
        };
        entries.insert(name, node);
    }
    Ok(Snapshot {
        missing: false,
        entries,
    })
}

fn refuse_hostile(found: &Snapshot) -> Result<()> {
    for (name, node) in &found.entries {
        ensure!(allowed_name(name), "foreign Sync preparation file refused");
        match node.kind {
            NodeKind::Symlink => anyhow::bail!("symlinked Sync path refused"),
            NodeKind::Other => anyhow::bail!("foreign Sync preparation file refused"),
            NodeKind::File => {}
        }
    }
    Ok(())
}

fn file_bytes<'a>(found: &'a Snapshot, name: &str) -> Option<&'a [u8]> {
    found.entries.get(name).and_then(|node| {
        if node.kind == NodeKind::File {
            Some(node.bytes.as_slice())
        } else {
            None
        }
    })
}

fn refuse_corrupt(found: &Snapshot) -> Result<()> {
    for name in IDENTITY_FILES {
        if let Some(bytes) = file_bytes(found, name) {
            ensure!(!bytes.is_empty(), "corrupted Sync identity file refused");
        }
    }
    if let Some(bytes) = file_bytes(found, IDENTITY_MARKER) {
        ensure!(!bytes.is_empty(), "corrupted Sync identity file refused");
        let marker: IdentityMarker =
            serde_json::from_slice(bytes).context("corrupted Sync identity file refused")?;
        ensure!(marker.schema == 1, "corrupted Sync identity file refused");
        let recorded = [
            ("config.xml", marker.config_xml),
            ("cert.pem", marker.cert_pem),
            ("key.pem", marker.key_pem),
        ];
        for (name, recorded) in recorded {
            let Some(bytes) = file_bytes(found, name) else {
                anyhow::bail!("corrupted Sync identity file refused");
            };
            ensure!(
                recorded.len() == 64
                    && recorded.bytes().all(|byte| byte.is_ascii_hexdigit())
                    && recorded.eq_ignore_ascii_case(&digest(bytes)),
                "corrupted Sync identity file refused"
            );
        }
    }
    Ok(())
}

fn identity_bytes(found: &Snapshot) -> Option<[Vec<u8>; 3]> {
    let config = file_bytes(found, "config.xml")?.to_vec();
    let cert = file_bytes(found, "cert.pem")?.to_vec();
    let key = file_bytes(found, "key.pem")?.to_vec();
    if config.is_empty() || cert.is_empty() || key.is_empty() {
        return None;
    }
    Some([config, cert, key])
}

fn marker_bytes(files: &[Vec<u8>; 3]) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&IdentityMarker {
        schema: 1,
        config_xml: digest(&files[0]),
        cert_pem: digest(&files[1]),
        key_pem: digest(&files[2]),
    })?)
}

fn write_atomic(directory: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let destination = directory.join(name);
    let temporary = directory.join(format!(".identity-partial-{name}-{}", uuid::Uuid::new_v4()));
    let created = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = created {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    if let Ok(metadata) = fs::symlink_metadata(&destination) {
        ensure!(
            !metadata.file_type().is_symlink() && metadata.is_file(),
            "symlinked Sync path refused"
        );
        fs::remove_file(&destination)?;
    }
    if let Err(error) = fs::rename(&temporary, &destination) {
        let _ = fs::remove_file(&temporary);
        return Err(error.into());
    }
    Ok(())
}

fn sync_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn remove_named(
    directory: &Path,
    found: &Snapshot,
    names: impl Iterator<Item = String>,
) -> Result<()> {
    for name in names {
        let Some(node) = found.entries.get(&name) else {
            continue;
        };
        ensure!(node.kind == NodeKind::File, "symlinked Sync path refused");
        fs::remove_file(directory.join(name))?;
    }
    Ok(())
}

fn remove_identity_files(directory: &Path, found: &Snapshot) -> Result<()> {
    remove_named(
        directory,
        found,
        IDENTITY_FILES
            .into_iter()
            .filter(|name| found.entries.contains_key(*name))
            .map(str::to_owned),
    )
}

fn remove_partials(directory: &Path, found: &Snapshot) -> Result<()> {
    remove_named(
        directory,
        found,
        found
            .entries
            .keys()
            .filter(|name| name.starts_with(".identity-partial-"))
            .cloned(),
    )
}

fn stage_conflicts(stage: &Snapshot, target: &Snapshot) -> bool {
    IDENTITY_FILES.iter().any(
        |name| match (file_bytes(stage, name), file_bytes(target, name)) {
            (Some(staged), Some(retained)) => staged != retained,
            _ => false,
        },
    )
}

fn publish_staged(target: &Path, stage: &Snapshot) -> Result<()> {
    let files = identity_bytes(stage).context("staged identity set is incomplete")?;
    if snapshot(target)?.missing {
        fs::create_dir_all(target)?;
    }
    for (name, bytes) in IDENTITY_FILES.into_iter().zip(files.iter()) {
        write_atomic(target, name, bytes)?;
    }
    write_atomic(target, IDENTITY_MARKER, &marker_bytes(&files)?)?;
    sync_dir(target)
}

/// Publish a staged identity set, or clear an unpublished partial set so the
/// caller can generate again. A published identity is never deleted or minted again.
pub(crate) fn resume_identity_set(
    stage: &Path,
    target: &Path,
    identity_published: bool,
) -> Result<IdentityResume> {
    let stage_state = snapshot(stage)?;
    let target_state = snapshot(target)?;
    refuse_hostile(&stage_state)?;
    refuse_hostile(&target_state)?;
    refuse_corrupt(&stage_state)?;
    refuse_corrupt(&target_state)?;
    let target_complete = identity_bytes(&target_state).is_some();
    if identity_published && !target_complete {
        anyhow::bail!(
            "interrupted identity generation requires recovery; no identity was regenerated"
        );
    }
    if target_complete {
        ensure!(
            !stage_conflicts(&stage_state, &target_state),
            "staged identity differs from the retained set"
        );
        if file_bytes(&target_state, IDENTITY_MARKER).is_none() {
            let files = identity_bytes(&target_state).context("retained identity set missing")?;
            write_atomic(target, IDENTITY_MARKER, &marker_bytes(&files)?)?;
            sync_dir(target)?;
        }
        if !stage_state.missing {
            remove_identity_files(stage, &stage_state)?;
            remove_partials(stage, &stage_state)?;
        }
        return Ok(IdentityResume::Published);
    }
    if !target_state.missing {
        remove_identity_files(target, &target_state)?;
        remove_partials(target, &target_state)?;
    }
    if identity_bytes(&stage_state).is_some() {
        publish_staged(target, &stage_state)?;
        remove_identity_files(stage, &stage_state)?;
        remove_partials(stage, &stage_state)?;
        return Ok(IdentityResume::Published);
    }
    if !stage_state.missing {
        remove_identity_files(stage, &stage_state)?;
        remove_partials(stage, &stage_state)?;
    }
    Ok(IdentityResume::Generate)
}

/// The config directory must still be empty when generation has not been entered.
pub(crate) fn require_empty_identity_dir(target: &Path) -> Result<()> {
    let found = snapshot(target)?;
    ensure!(
        found.missing || found.entries.is_empty(),
        "fresh preparation found an existing identity"
    );
    Ok(())
}

pub(crate) fn observe_helper(path: &Path) -> Result<HelperObserved> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(HelperObserved::Missing),
        Err(error) => Err(error.into()),
        Ok(metadata) if metadata.file_type().is_symlink() => Ok(HelperObserved::Symlink),
        Ok(metadata) if metadata.is_file() => {
            ensure!(
                metadata.len() <= MAX_HELPER_BYTES,
                "Sync executable exceeds preparation bound"
            );
            Ok(HelperObserved::Regular {
                digest: digest(&fs::read(path)?),
            })
        }
        Ok(_) => Ok(HelperObserved::Other),
    }
}

/// Replace a saved helper digest only when the staged file is absent, generation
/// has not started, and no identity has been published. A present, symlinked,
/// or differing file fails closed.
pub(crate) fn plan_helper_digest(
    phase: SetupPhase,
    identity_published: bool,
    observed: HelperObserved,
    saved_digest: &str,
    current_digest: &str,
) -> Result<HelperDigestPlan> {
    valid_digest(saved_digest)?;
    valid_digest(current_digest)?;
    match observed {
        HelperObserved::Symlink => anyhow::bail!("symlinked Sync helper refused"),
        HelperObserved::Other => anyhow::bail!("retained Sync executable is not a file"),
        HelperObserved::Regular { digest } if digest != saved_digest => {
            anyhow::bail!("retained Sync executable changed; recovery required")
        }
        HelperObserved::Regular { .. } | HelperObserved::Missing
            if current_digest == saved_digest =>
        {
            Ok(HelperDigestPlan::Keep)
        }
        HelperObserved::Missing if identity_published => {
            anyhow::bail!("helper digest is fixed once identity has been published")
        }
        HelperObserved::Missing if phase.generation_started() => {
            anyhow::bail!("helper digest is fixed once generation has started")
        }
        HelperObserved::Missing => Ok(HelperDigestPlan::ReplaceWithCurrent),
        HelperObserved::Regular { .. } => Ok(HelperDigestPlan::Keep),
    }
}

/// Startup has no journal until Connect publishes one. It may repair a helper
/// digest before generation. It does not mint an identity.
pub(crate) fn startup_without_journal(
    has_preparation: bool,
    phase: SetupPhase,
    identity_published: bool,
) -> StartupWithoutJournal {
    if !has_preparation || identity_published || phase.generation_started() {
        return StartupWithoutJournal::Idle;
    }
    StartupWithoutJournal::ReconcileHelper
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &[u8] = b"<configuration><device>one</device></configuration>";
    const CERT: &[u8] = b"-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n";
    const KEY: &[u8] = b"-----BEGIN PRIVATE KEY-----\nMIIB\n-----END PRIVATE KEY-----\n";

    fn names(dir: &Path) -> Vec<String> {
        let mut found = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        found.sort();
        found
    }

    fn write_set(dir: &Path, config: &[u8], cert: &[u8], key: &[u8]) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("config.xml"), config).unwrap();
        fs::write(dir.join("cert.pem"), cert).unwrap();
        fs::write(dir.join("key.pem"), key).unwrap();
    }

    fn link_file(from: &Path, to: &Path) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(from, to)
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(from, to)
        }
    }

    fn hex(bytes: &[u8]) -> String {
        digest(bytes)
    }

    #[test]
    fn issue3316_fresh_config_rejects_an_existing_file() -> Result<()> {
        let root = tempfile::tempdir()?;
        require_empty_identity_dir(&root.path().join("missing"))?;
        let config = root.path().join("config");
        fs::create_dir(&config)?;
        require_empty_identity_dir(&config)?;
        fs::write(config.join("config.xml"), CONFIG)?;
        let error = require_empty_identity_dir(&config).unwrap_err();
        assert!(
            format!("{error:#}").contains("fresh preparation found an existing identity"),
            "{error:#}"
        );
        assert_eq!(fs::read(config.join("config.xml"))?, CONFIG);
        Ok(())
    }

    #[test]
    fn issue3316_interrupted_generation_publishes_the_whole_set_on_resume() -> Result<()> {
        let root = tempfile::tempdir()?;
        let stage = root.path().join("identity-staging");
        let target = root.path().join("config");
        fs::create_dir_all(&stage)?;
        fs::create_dir_all(&target)?;
        fs::write(stage.join("cert.pem"), b"partial-cert")?;
        fs::write(
            target.join("config.xml"),
            b"<configuration>partial</configuration>",
        )?;
        assert_eq!(
            resume_identity_set(&stage, &target, false)?,
            IdentityResume::Generate
        );
        assert!(
            names(&stage).is_empty() && names(&target).is_empty(),
            "an unpublished partial set must not remain in staging or the target"
        );
        write_set(&stage, CONFIG, CERT, KEY);
        assert_eq!(
            resume_identity_set(&stage, &target, false)?,
            IdentityResume::Published
        );
        assert_eq!(
            names(&target),
            vec![
                "cert.pem".to_owned(),
                "config.xml".to_owned(),
                IDENTITY_MARKER.to_owned(),
                "key.pem".to_owned(),
            ]
        );
        assert_eq!(fs::read(target.join("config.xml"))?, CONFIG);
        assert_eq!(fs::read(target.join("cert.pem"))?, CERT);
        assert_eq!(fs::read(target.join("key.pem"))?, KEY);
        assert!(
            names(&stage).is_empty(),
            "staging must not keep a second key"
        );
        let marker = fs::read(target.join(IDENTITY_MARKER))?;
        assert_eq!(
            resume_identity_set(&stage, &target, false)?,
            IdentityResume::Published
        );
        assert_eq!(fs::read(target.join(IDENTITY_MARKER))?, marker);
        assert!(
            !target.join("recovery").exists() && !stage.join("recovery").exists(),
            "resume must not poison the preparation"
        );
        Ok(())
    }

    #[test]
    fn issue3316_allocated_update_replaces_a_missing_helper_digest() -> Result<()> {
        let saved = hex(b"old-helper");
        let current = hex(b"new-helper");
        assert_ne!(saved, current);
        assert_eq!(
            plan_helper_digest(
                SetupPhase::Allocated,
                false,
                HelperObserved::Missing,
                &saved,
                &current,
            )?,
            HelperDigestPlan::ReplaceWithCurrent
        );
        assert_eq!(
            plan_helper_digest(
                SetupPhase::Staged,
                false,
                HelperObserved::Missing,
                &saved,
                &current,
            )?,
            HelperDigestPlan::ReplaceWithCurrent
        );
        let helper = tempfile::NamedTempFile::new()?;
        fs::write(helper.path(), b"new-helper")?;
        let missing = helper.path().with_file_name("absent-helper.exe");
        assert_eq!(observe_helper(&missing)?, HelperObserved::Missing);
        assert_eq!(
            observe_helper(helper.path())?,
            HelperObserved::Regular {
                digest: current.clone(),
            }
        );
        assert_eq!(
            startup_without_journal(true, SetupPhase::Allocated, false),
            StartupWithoutJournal::ReconcileHelper
        );
        assert_eq!(
            startup_without_journal(true, SetupPhase::Staged, false),
            StartupWithoutJournal::ReconcileHelper
        );
        assert_eq!(
            startup_without_journal(false, SetupPhase::Allocated, false),
            StartupWithoutJournal::Idle
        );
        assert_eq!(
            startup_without_journal(true, SetupPhase::Generating, false),
            StartupWithoutJournal::Idle
        );
        assert_eq!(
            startup_without_journal(true, SetupPhase::Allocated, true),
            StartupWithoutJournal::Idle
        );
        Ok(())
    }

    #[test]
    fn issue3316_helper_digest_is_fixed_after_generation_or_publication() {
        let saved = hex(b"old-helper");
        let current = hex(b"new-helper");
        for phase in [
            SetupPhase::Generating,
            SetupPhase::Generated,
            SetupPhase::Configured,
            SetupPhase::Ready,
        ] {
            let error = plan_helper_digest(phase, false, HelperObserved::Missing, &saved, &current)
                .unwrap_err();
            assert!(
                format!("{error:#}").contains("helper digest is fixed once generation has started"),
                "{phase:?}: {error:#}"
            );
        }
        for phase in [SetupPhase::Allocated, SetupPhase::Staged, SetupPhase::Ready] {
            let error = plan_helper_digest(phase, true, HelperObserved::Missing, &saved, &current)
                .unwrap_err();
            assert!(
                format!("{error:#}")
                    .contains("helper digest is fixed once identity has been published"),
                "{phase:?}: {error:#}"
            );
        }
        let retained = plan_helper_digest(
            SetupPhase::Allocated,
            false,
            HelperObserved::Regular {
                digest: saved.clone(),
            },
            &saved,
            &current,
        )
        .unwrap();
        assert_eq!(retained, HelperDigestPlan::Keep);
    }

    #[test]
    fn issue3316_corrupt_foreign_and_symlinked_files_are_refused() -> Result<()> {
        let root = tempfile::tempdir()?;
        let stage = root.path().join("identity-staging");
        let target = root.path().join("config");
        write_set(&stage, CONFIG, CERT, b"");
        let corrupt = resume_identity_set(&stage, &target, false).unwrap_err();
        assert!(
            format!("{corrupt:#}").contains("corrupted Sync identity file refused"),
            "{corrupt:#}"
        );
        assert_eq!(fs::read(stage.join("key.pem"))?, b"");
        assert!(!target.exists());

        fs::remove_dir_all(&stage)?;
        write_set(&stage, CONFIG, CERT, KEY);
        fs::write(stage.join("extra.txt"), b"foreign")?;
        let foreign = resume_identity_set(&stage, &target, false).unwrap_err();
        assert!(
            format!("{foreign:#}").contains("foreign Sync preparation file refused"),
            "{foreign:#}"
        );
        assert_eq!(fs::read(stage.join("extra.txt"))?, b"foreign");
        assert!(!target.exists());

        fs::remove_file(stage.join("extra.txt"))?;
        let elsewhere = root.path().join("elsewhere");
        fs::write(&elsewhere, b"linked")?;
        fs::remove_file(stage.join("key.pem"))?;
        link_file(&elsewhere, &stage.join("key.pem"))?;
        let linked = resume_identity_set(&stage, &target, false).unwrap_err();
        assert!(
            format!("{linked:#}").contains("symlinked Sync path refused"),
            "{linked:#}"
        );
        assert!(fs::symlink_metadata(stage.join("key.pem"))?
            .file_type()
            .is_symlink());

        let linked_dir = root.path().join("linked-config");
        fs::create_dir(&target)?;
        link_file(&target, &linked_dir)?;
        let dir_link = resume_identity_set(&stage, &linked_dir, false).unwrap_err();
        assert!(
            format!("{dir_link:#}").contains("symlinked Sync path refused"),
            "{dir_link:#}"
        );
        assert!(fs::symlink_metadata(&linked_dir)?.file_type().is_symlink());

        let saved = hex(b"old-helper");
        let current = hex(b"new-helper");
        let helper_link = plan_helper_digest(
            SetupPhase::Allocated,
            false,
            HelperObserved::Symlink,
            &saved,
            &current,
        )
        .unwrap_err();
        assert!(
            format!("{helper_link:#}").contains("symlinked Sync helper refused"),
            "{helper_link:#}"
        );
        let changed = plan_helper_digest(
            SetupPhase::Allocated,
            false,
            HelperObserved::Regular {
                digest: current.clone(),
            },
            &saved,
            &current,
        )
        .unwrap_err();
        assert!(
            format!("{changed:#}").contains("retained Sync executable changed; recovery required"),
            "{changed:#}"
        );

        let retained = root.path().join("retained");
        write_set(&retained, CONFIG, CERT, KEY);
        let other = root.path().join("other-stage");
        write_set(&other, b"<configuration>other</configuration>", CERT, KEY);
        let differ = resume_identity_set(&other, &retained, false).unwrap_err();
        assert!(
            format!("{differ:#}").contains("staged identity differs from the retained set"),
            "{differ:#}"
        );
        assert_eq!(fs::read(retained.join("config.xml"))?, CONFIG);
        assert_eq!(
            fs::read(other.join("config.xml"))?,
            b"<configuration>other</configuration>"
        );

        fs::create_dir_all(root.path().join("published"))?;
        let published = root.path().join("published");
        fs::write(published.join("config.xml"), CONFIG)?;
        let held =
            resume_identity_set(&root.path().join("empty-stage"), &published, true).unwrap_err();
        assert!(
            format!("{held:#}").contains("no identity was regenerated"),
            "{held:#}"
        );
        assert_eq!(fs::read(published.join("config.xml"))?, CONFIG);
        assert!(!published.join("key.pem").exists());
        Ok(())
    }
}
