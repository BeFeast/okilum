//! Cross-platform decisions for a Windows release that crosses a publisher,
//! issuer-chain or bundled-runtime change (#3317).
//!
//! Helper refresh authenticates the *outgoing* helper before its Stop, under
//! the *incoming* app's policy. Without an explicit transition, a changed
//! publisher or a new runtime pin rejects the saved helper or runtime before
//! that Stop, and the old background task keeps running.
//!
//! - [`Signers`]: the build's own publisher plus, only in a release configured
//!   for it, the other side of a publisher/issuer transition. Ordinary
//!   leaf-certificate renewal under the same names needs no transition.
//! - [`RUNTIME_PINS`]: the bundled Syncthing body pin plus, after a runtime
//!   bump, the outgoing pins still selected by installs. Each is an exact body.
//! - [`runtime_source`]: a prepared runtime is read through its receipt (the
//!   published selection), never recomputed from the current `CLIENT_VERSION`.
//!
//! Every check fails closed. The native caller owns Authenticode, DACLs and
//! file handles; Linux builds exercise these decisions from unit tests.
#![cfg_attr(not(windows), allow(dead_code))]
use crate::sidecar::store::Selection;
use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// One release-configured publisher and its issuer chain, as canonical X.500
/// text (the Windows caller decodes names through CryptoAPI first).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Signer {
    subject: String,
    issuers: Vec<String>,
}
impl Signer {
    pub(crate) fn new(subject: String, issuers: Vec<String>) -> Result<Self> {
        ensure!(!subject.is_empty(), "Authenticode policy needs a publisher");
        ensure!(
            (1..=16).contains(&issuers.len()) && issuers.iter().all(|name| !name.is_empty()),
            "Authenticode policy needs its complete issuer chain"
        );
        Ok(Self { subject, issuers })
    }
    /// The leaf must be the configured publisher and the configured issuers an
    /// ordered prefix of the rest: Windows may extend a trusted chain past the
    /// configured root, for example through a cross-signed root certificate.
    fn matches_chain(&self, actual: &[String]) -> bool {
        actual.len() > self.issuers.len()
            && actual[0] == self.subject
            && actual[1..]
                .iter()
                .zip(&self.issuers)
                .all(|(actual, expected)| actual == expected)
    }
}

/// The build's signer, plus the other side of an explicit transition. Both
/// the app (helper and runtime images, the helper server) and the helper
/// (connecting app clients) use the same set, so the outgoing release can
/// accept the incoming app's Stop and the incoming app can authenticate the
/// outgoing helper before it.
#[derive(Clone, Debug)]
pub(crate) struct Signers {
    current: Signer,
    transition: Option<Signer>,
}
impl Signers {
    pub(crate) fn new(current: Signer, transition: Option<Signer>) -> Result<Self> {
        ensure!(
            transition.as_ref() != Some(&current),
            "Authenticode transition policy repeats this build's policy"
        );
        Ok(Self {
            current,
            transition,
        })
    }
    pub(crate) fn accepts(&self, actual: &[String]) -> bool {
        self.current.matches_chain(actual)
            || self
                .transition
                .as_ref()
                .is_some_and(|signer| signer.matches_chain(actual))
    }
}

/// Release configuration of a transition: both halves or neither. An empty
/// value counts as unset (a release workflow input left blank). A half
/// configuration is a release error, never a silently single policy.
pub(crate) fn transition_config<'a>(
    subject: Option<&'a str>,
    issuers: Option<&'a str>,
) -> Result<Option<(&'a str, &'a str)>> {
    let present = |value: Option<&'a str>| value.map(str::trim).filter(|value| !value.is_empty());
    match (present(subject), present(issuers)) {
        (None, None) => Ok(None),
        (Some(subject), Some(issuers)) => Ok(Some((subject, issuers))),
        _ => bail!("Authenticode transition policy needs both its publisher and issuer chain"),
    }
}

/// An exact upstream Syncthing executable body: the PE image without its
/// Authenticode certificate table, checksum and table directory entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RuntimePin {
    /// The upstream release; tests tie the first pin to `CLIENT_VERSION`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub version: &'static str,
    pub body_size: usize,
    pub body_hash: &'static str,
}

/// The first pin is the bundled runtime (`CLIENT_VERSION`). A runtime bump
/// keeps every previous pin an install may still select after it: helper
/// refresh preserves the selected runtime (and so device identity and
/// configuration); it never switches it.
pub(crate) const RUNTIME_PINS: &[RuntimePin] = &[RuntimePin {
    version: "v2.1.6",
    body_size: 27_432_960,
    body_hash: "3e348ea195ff81fc3b23f6a261afcada8a8e007992ddbab88629344273ae89fc",
}];

pub(crate) const MAX_RUNTIME_BYTES: usize = 100_000_000;

pub(crate) fn smallest_runtime_body(pins: &[RuntimePin]) -> usize {
    pins.iter().map(|pin| pin.body_size).min().unwrap_or(0)
}

/// Checks a whole signed runtime image against `pins`. Returns the matched
/// pin and the SHA-256 of the packaged (signed) bytes. Authenticode trust is
/// the caller's; this only binds the executable body.
pub(crate) fn pinned_runtime(
    mut bytes: Vec<u8>,
    pins: &[RuntimePin],
) -> Result<(RuntimePin, String)> {
    ensure!(
        bytes.len() <= MAX_RUNTIME_BYTES && bytes.starts_with(b"MZ"),
        "unsupported Windows Sync payload"
    );
    let u16_at = |bytes: &[u8], offset: usize| -> Result<u16> {
        Ok(u16::from_le_bytes(
            bytes
                .get(offset..offset.checked_add(2).context("invalid PE offset")?)
                .context("truncated PE header")?
                .try_into()?,
        ))
    };
    let u32_at = |bytes: &[u8], offset: usize| -> Result<u32> {
        Ok(u32::from_le_bytes(
            bytes
                .get(offset..offset.checked_add(4).context("invalid PE offset")?)
                .context("truncated PE header")?
                .try_into()?,
        ))
    };
    let pe = u32_at(&bytes, 0x3c)? as usize;
    let optional = pe.checked_add(24).context("invalid PE offset")?;
    ensure!(
        bytes.get(pe..pe + 4) == Some(b"PE\0\0")
            && u16_at(&bytes, pe + 4)? == 0x8664
            && u16_at(&bytes, pe + 20)? >= 240
            && u16_at(&bytes, optional)? == 0x20b,
        "unsupported Windows Sync PE architecture"
    );
    let certificate = u32_at(&bytes, optional + 144)? as usize;
    let certificate_size = u32_at(&bytes, optional + 148)? as usize;
    // PE FileAlignment padding lets two releases share a body size, so the
    // size only selects the layout; the pin is the (size, hash) pair.
    ensure!(
        pins.iter().any(|pin| pin.body_size == certificate),
        "Windows Sync runtime differs from every pinned upstream executable body"
    );
    ensure!(
        pe <= certificate.saturating_sub(264)
            && certificate_size >= 8
            && certificate.checked_add(certificate_size) == Some(bytes.len()),
        "unsupported Windows Sync PE certificate layout"
    );
    let packaged_hash = format!("{:x}", Sha256::digest(&bytes));
    bytes.truncate(certificate);
    bytes[optional + 64..optional + 68].fill(0);
    bytes[optional + 144..optional + 152].fill(0);
    let body_hash = format!("{:x}", Sha256::digest(&bytes));
    let pin = *pins
        .iter()
        .find(|pin| pin.body_size == certificate && pin.body_hash == body_hash)
        .context("Windows Sync runtime differs from the pinned upstream executable body")?;
    Ok((pin, packaged_hash))
}

/// Where preparation finds its runtime.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RuntimeSource {
    /// Already staged and selected: the published selection is the receipt.
    /// Nothing is created or recomputed; the caller verifies these bytes.
    Receipt {
        version: String,
        executable: PathBuf,
    },
    /// Not selected yet: stage the bundled runtime under this label.
    Stage {
        version: String,
        executable: PathBuf,
    },
}
impl RuntimeSource {
    pub(crate) fn version(&self) -> &str {
        match self {
            Self::Receipt { version, .. } | Self::Stage { version, .. } => version,
        }
    }
    pub(crate) fn executable(&self) -> &Path {
        match self {
            Self::Receipt { executable, .. } | Self::Stage { executable, .. } => executable,
        }
    }
}

/// `selection` is the published runtime selection, read only once preparation
/// may have published it (Configured or Ready). A Ready preparation without a
/// selection, or a selection naming another digest, is recovery: never a
/// fresh directory beside a running instance.
pub(crate) fn runtime_source(
    state: &Path,
    ready: bool,
    record_hash: &str,
    selection: Option<&Selection>,
    client_version: &str,
) -> Result<RuntimeSource> {
    ensure!(
        record_hash.len() == 64 && record_hash.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "invalid prepared executable digest"
    );
    if let Some(selection) = selection {
        ensure!(
            selection.digest() == record_hash,
            "runtime selection differs from its preparation receipt; recovery required"
        );
        let executable = selection.resolve(state)?;
        ensure!(
            executable.file_name() == Some(std::ffi::OsStr::new("syncthing.exe"))
                && executable.parent() == Some(&state.join("runtime").join(selection.version())),
            "runtime selection is not a staged Sync runtime; recovery required"
        );
        return Ok(RuntimeSource::Receipt {
            version: selection.version().into(),
            executable,
        });
    }
    ensure!(
        !ready,
        "prepared Sync runtime has no selection receipt; recovery required"
    );
    let version = format!("{client_version}-{}", &record_hash[..16]);
    let executable = state.join("runtime").join(&version).join("syncthing.exe");
    Ok(RuntimeSource::Stage {
        version,
        executable,
    })
}

#[cfg(test)]
mod tests;
