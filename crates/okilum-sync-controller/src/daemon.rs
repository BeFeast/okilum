//! Shared authenticated daemon inspection. Callers supply the complete explicit
//! inventory; this module never starts a daemon or claims to discover OS processes.
//! Linux process discovery and preparation are separate target-gated operations.
use crate::private;
use anyhow::{ensure, Context, Result};
use okilum_sync::Syncthing;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    net::SocketAddr,
    path::{Path, PathBuf},
};
use xmltree::Element;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::managed_listen_address;
#[cfg(target_os = "linux")]
pub(crate) use linux::managed_transport_identity;
#[cfg(target_os = "linux")]
pub use linux::{
    configuration_paths, managed_identity, managed_prepared_identity, prepare, prepare_lan,
    Preparation,
};
#[cfg(target_os = "linux")]
pub(crate) use linux::{managed_binary_pin, repin_managed_binary};

#[cfg(target_os = "macos")]
pub use crate::sidecar::macos::bootstrap::managed_source_identity as managed_identity;
#[cfg(target_os = "macos")]
pub(crate) use crate::sidecar::macos::bootstrap::managed_transport_identity;

#[cfg(windows)]
pub use crate::sidecar::windows::bootstrap::managed_source_identity as managed_identity;
#[cfg(windows)]
pub(crate) use crate::sidecar::windows::bootstrap::managed_transport_identity;

pub const CLIENT_VERSION: &str = "v2.1.6";

/// External compatibility is independent of the checksum-pinned bundled runtime.
/// Unknown releases remain unavailable rather than silently inheriting authority.
pub fn compatible_external_version(version: &str) -> bool {
    matches!(version, "v2.1.6" | "v2.1.7")
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DaemonIdentity {
    pub config_file: PathBuf,
    pub device_id: String,
    pub certificate_hash: String,
}
impl DaemonIdentity {
    pub(crate) fn rest_address(&self) -> Result<SocketAddr> {
        Ok(self.checked_config()?.address)
    }
    /// APFS may preserve a different spelling of the same configuration path
    /// across launches. Compare the file identity as well as authenticated
    /// device/certificate identity; never accept a similarly named copy.
    pub(crate) fn same_instance(&self, other: &Self) -> bool {
        if self.device_id != other.device_id || self.certificate_hash != other.certificate_hash {
            return false;
        }
        if self.config_file == other.config_file {
            return true;
        }
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::MetadataExt;
            match (
                std::fs::metadata(&self.config_file),
                std::fs::metadata(&other.config_file),
            ) {
                (Ok(a), Ok(b)) => {
                    a.is_file() && b.is_file() && a.dev() == b.dev() && a.ino() == b.ino()
                }
                _ => false,
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }
    /// Re-read the credential locally and authenticate the same instance.
    pub fn connect(&self) -> Result<Syncthing> {
        let config = self.checked_config()?;
        let api = Syncthing::connect(config.address, &config.key)?;
        api.verify_identity(&self.device_id)?;
        ensure!(
            api.version()?["version"]
                .as_str()
                .is_some_and(compatible_external_version),
            "unsupported Syncthing version"
        );
        Ok(api)
    }
    /// Offline identity/configuration verification only: no REST request,
    /// process launch, discovery, service registration, or credential output.
    pub fn verify_local(&self) -> Result<()> {
        self.checked_config().map(|_| ())
    }
    fn checked_config(&self) -> Result<RestConfig> {
        let config = read_config(&self.config_file)?;
        ensure!(
            fingerprint(&self.config_file)? == self.certificate_hash,
            "daemon certificate changed"
        );
        Ok(config)
    }
}
pub struct Candidate {
    pub identity: DaemonIdentity,
    pub folders: Vec<(String, PathBuf)>,
    pub version: String,
}
pub struct Discovery {
    pub candidates: Vec<Candidate>,
    /// Authenticated, but outside the releases Okilum can operate.
    /// Visible for diagnosis; never selectable and never treated as absence.
    pub incompatible: Vec<Candidate>,
    /// An inaccessible candidate cannot silently be treated as no existing daemon.
    pub unavailable: Vec<PathBuf>,
}
impl Discovery {
    pub fn select(&self, config: &Path) -> Result<&Candidate> {
        ensure!(
            self.unavailable.is_empty(),
            "resolve unavailable Syncthing configurations before enrollment"
        );
        let config = config.canonicalize()?;
        self.candidates
            .iter()
            .find(|c| c.identity.config_file == config)
            .context("explicit daemon selection required")
    }
    pub fn folders(&self) -> Result<Vec<(String, PathBuf)>> {
        ensure!(
            self.unavailable.is_empty(),
            "daemon inventory is incomplete"
        );
        Ok(self
            .candidates
            .iter()
            .chain(&self.incompatible)
            .flat_map(|c| c.folders.clone())
            .collect())
    }
}
/// The caller supplies explicit paths in addition to standard/proc discovery.
/// No credential, process, home, directory or service is created here.
pub fn discover(configs: &[PathBuf]) -> Discovery {
    let mut paths = BTreeSet::new();
    let mut result = Discovery {
        candidates: vec![],
        incompatible: vec![],
        unavailable: vec![],
    };
    for path in configs {
        let inspected = (|| -> Result<(Candidate, bool)> {
            let path = path.canonicalize()?;
            ensure!(paths.insert(path.clone()), "duplicate candidate");
            let config = read_config(&path)?;
            let api = Syncthing::connect(config.address, &config.key)?;
            let version = api.version()?["version"]
                .as_str()
                .context("missing version")?
                .to_owned();
            let supported = compatible_external_version(&version) || version == "v1.29.5";
            let id = api.identity()?["myID"]
                .as_str()
                .context("missing device identity")?
                .to_owned();
            let all = api.config()?;
            let folders = all["folders"]
                .as_array()
                .context("invalid daemon inventory")?
                .iter()
                .map(|f| -> Result<_> {
                    Ok((
                        f["id"].as_str().context("missing folder ID")?.to_owned(),
                        PathBuf::from(f["path"].as_str().context("missing folder path")?)
                            .canonicalize()?,
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            Ok((
                Candidate {
                    identity: DaemonIdentity {
                        device_id: id,
                        certificate_hash: fingerprint(&path)?,
                        config_file: path,
                    },
                    folders,
                    version,
                },
                supported,
            ))
        })();
        match inspected {
            Ok((candidate, true)) => result.candidates.push(candidate),
            Ok((candidate, false)) => result.incompatible.push(candidate),
            Err(_)
                if path.canonicalize().is_ok_and(|p| {
                    result
                        .candidates
                        .iter()
                        .chain(&result.incompatible)
                        .any(|c| c.identity.config_file == p)
                }) => {}
            Err(_) => result.unavailable.push(path.clone()),
        }
    }
    result
}
struct RestConfig {
    address: SocketAddr,
    key: String,
}
fn read_config(path: &Path) -> Result<RestConfig> {
    #[cfg(unix)]
    let bytes = private::read(path)?;
    #[cfg(windows)]
    let bytes = private::public_file(path)?;
    let xml = Element::parse(bytes.as_slice())?;
    let gui = xml.get_child("gui").context("GUI configuration missing")?;
    ensure!(
        gui.attributes.get("tls").is_none_or(|s| s == "false"),
        "existing HTTPS REST requires explicit support"
    );
    let address: SocketAddr = gui
        .get_child("address")
        .and_then(Element::get_text)
        .context("REST address missing")?
        .parse()?;
    ensure!(
        address.ip().is_loopback() && address.port() != 0,
        "REST must be literal loopback"
    );
    let key = gui
        .get_child("apikey")
        .and_then(Element::get_text)
        .context("REST credential missing")?
        .into_owned();
    ensure!(!key.is_empty(), "REST credential missing");
    Ok(RestConfig { address, key })
}
fn fingerprint(config: &Path) -> Result<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(private::public_file(&config.with_file_name("cert.pem"))?)
    ))
}
