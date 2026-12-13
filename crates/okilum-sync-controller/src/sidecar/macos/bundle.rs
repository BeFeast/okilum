//! Read-only bundle ownership prerequisite for the native SMAppService guard.
//! This does not register, start, stop, or adopt a moved installation.
use super::{bundled_plist, Binding, PLIST};
use crate::sidecar::supervisor::ipc::code_requirement::CodeRequirement;
use anyhow::{ensure, Context, Result};
use std::{
    fs::{self, File},
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
};

pub const HELPER: &str = "Contents/MacOS/okilum-sync-supervisor";
pub const SYNCTHING: &str = "Contents/MacOS/syncthing";
const SYNCTHING_PROVENANCE: &str = "Contents/Resources/Syncthing/provenance.json";

// System-wide installs are root-owned; per-user installs belong to this account.
// Read-only mode bits do not make a different file owner's code trustworthy.
fn trusted_owner(owner: u32, current: u32) -> bool {
    owner == 0 || owner == current
}

/// Sync refuses to trust an app bundle or any entry inside it owned by another
/// non-root account even when its signature is valid and it is not
/// group/world-writable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UntrustedBundleOwner {
    pub bundle_path: PathBuf,
    pub entry_path: PathBuf,
    pub owner_uid: u32,
    pub current_uid: u32,
}

impl UntrustedBundleOwner {
    pub fn user_message(&self) -> String {
        if self.entry_path == self.bundle_path {
            format!(
                "Sync cannot use {} because it is owned by another user. Make it root-owned for everyone, or install a copy owned by this account.",
                self.bundle_path.display()
            )
        } else {
            let entry = self
                .entry_path
                .strip_prefix(&self.bundle_path)
                .unwrap_or(&self.entry_path);
            format!(
                "Sync cannot use {} because {} inside it is owned by another user. Make the app bundle and its contents root-owned for everyone, or install a copy owned by this account.",
                self.bundle_path.display(),
                entry.display()
            )
        }
    }
}

impl std::fmt::Display for UntrustedBundleOwner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.entry_path == self.bundle_path {
            write!(
                f,
                "bundle at {} is owned by another user (uid {}, current uid {}); Sync requires a root-owned install for everyone or a copy owned by this account",
                self.bundle_path.display(),
                self.owner_uid,
                self.current_uid,
            )
        } else {
            write!(
                f,
                "bundle entry {} inside {} is owned by another user (uid {}, current uid {}); Sync requires a root-owned install for everyone or a copy owned by this account",
                self.entry_path.display(),
                self.bundle_path.display(),
                self.owner_uid,
                self.current_uid,
            )
        }
    }
}

impl std::error::Error for UntrustedBundleOwner {}

fn check_entry_owner(root: &Path, entry: &Path, owner_uid: u32, current_uid: u32) -> Result<()> {
    if trusted_owner(owner_uid, current_uid) {
        return Ok(());
    }
    Err(UntrustedBundleOwner {
        bundle_path: root.to_path_buf(),
        entry_path: entry.to_path_buf(),
        owner_uid,
        current_uid,
    }
    .into())
}

/// No permissive default: production must evaluate the supplied requirement
/// with Security.framework. Tests inject a recording/refusing verifier.
pub trait SignatureVerifier {
    fn verify(&self, code: &Path, requirement: &CodeRequirement) -> Result<()>;
}

pub struct BundleGuard<V> {
    root: PathBuf,
    binding: Binding,
    app_executable: String,
    app_requirement: CodeRequirement,
    helper_requirement: CodeRequirement,
    verifier: V,
}
impl<V: SignatureVerifier> BundleGuard<V> {
    /// The preparation layer can select only this runtime inside the verified
    /// installed app, never PATH or an arbitrary download. No process is started.
    /// The returned digest is of the Developer-ID-signed bytes, not the upstream
    /// unsigned payload; retain this provenance when copying into private state.
    pub fn bundled_runtime(
        &self,
        binding: &Binding,
        runtime_requirement: &CodeRequirement,
    ) -> Result<(PathBuf, String, Vec<u8>)> {
        use sha2::{Digest, Sha256};
        self.verify(binding)?;
        self.inspect(Path::new(SYNCTHING), false)?;
        self.inspect(Path::new(SYNCTHING_PROVENANCE), false)?;
        let runtime = self.root.join(SYNCTHING);
        self.verifier.verify(&runtime, runtime_requirement)?;
        let provenance = fs::read(self.root.join(SYNCTHING_PROVENANCE))?;
        let parsed: serde_json::Value = serde_json::from_slice(&provenance)?;
        ensure!(
            parsed["version"]
                == crate::daemon::CLIENT_VERSION
                    .strip_prefix('v')
                    .unwrap_or(crate::daemon::CLIENT_VERSION)
                && parsed["signed"] == true,
            "untrusted bundled runtime provenance"
        );
        let hash = format!("{:x}", Sha256::digest(fs::read(&runtime)?));
        ensure!(
            parsed["signed_binary_sha256"].as_str() == Some(hash.as_str()),
            "bundled runtime digest changed"
        );
        Ok((runtime, hash, provenance))
    }

    /// The current app supplies its own bundle, never one discovered by label.
    /// Resolution reads only; no state, registration, or signature is created.
    pub fn new(
        root: &Path,
        app_executable: &str,
        binding: Binding,
        app_requirement: CodeRequirement,
        helper_requirement: CodeRequirement,
        verifier: V,
    ) -> Result<Self> {
        ensure!(
            !binding.installation.is_nil()
                && !binding.instance.is_nil()
                && !binding.device_identity.is_empty(),
            "prepared installation and device identity required"
        );
        ensure!(root.is_absolute(), "absolute bundle path required");
        ensure!(
            !app_executable.is_empty()
                && app_executable.len() <= 255
                && app_executable != "okilum-sync-supervisor"
                && app_executable != "."
                && app_executable != ".."
                && app_executable
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_')),
            "invalid app executable name"
        );
        ensure!(
            root.components()
                .all(|c| !matches!(c, Component::ParentDir | Component::CurDir)),
            "plain bundle path required"
        );
        let root = root.canonicalize().context("bundle is unavailable")?;
        ensure!(
            root.extension().is_some_and(|e| e == "app"),
            "app bundle required"
        );
        Ok(Self {
            root,
            binding,
            app_executable: app_executable.to_owned(),
            app_requirement,
            helper_requirement,
            verifier,
        })
    }

    /// Recheck before every native registration/lifecycle mutation. A successful
    /// check is an observation, not an atomic lease over a replaceable app bundle.
    pub fn verify(&self, binding: &Binding) -> Result<()> {
        ensure!(binding == &self.binding, "prepared bundle binding changed");
        ensure!(
            binding.owner == rustix::process::geteuid().as_raw().to_string(),
            "bundle binding belongs to another user"
        );
        let helper = self.root.join(HELPER);
        ensure!(
            Path::new(&binding.supervisor) == helper,
            "binding names another bundle or supervisor"
        );
        ensure!(
            Path::new(&binding.state_directory).is_absolute(),
            "absolute state path required"
        );
        let state = Path::new(&binding.state_directory)
            .canonicalize()
            .context("private state is unavailable")?;
        ensure!(
            !state.starts_with(&self.root),
            "state must be outside the bundle"
        );
        self.inspect(Path::new(""), true)?;
        let app = PathBuf::from("Contents/MacOS").join(&self.app_executable);
        for relative in [app.as_path(), Path::new(HELPER)] {
            self.inspect(relative, false)?;
            ensure!(
                fs::metadata(self.root.join(relative))?.mode() & 0o111 != 0,
                "bundle code is not executable"
            );
        }
        let plist = PathBuf::from("Contents/Library/LaunchAgents").join(PLIST);
        self.inspect(&plist, false)?;
        let mut options = File::options();
        options.read(true).custom_flags(libc::O_NOFOLLOW);
        let mut bytes = vec![];
        options
            .open(self.root.join(plist))?
            .take(65537)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes == bundled_plist(HELPER)?.as_bytes(),
            "bundled agent definition changed"
        );
        // Verify the outer resource seal as well as the dedicated helper identity.
        // A valid helper alone cannot authorize an unsigned/modified outer app.
        self.verifier.verify(&self.root, &self.app_requirement)?;
        self.verifier.verify(&helper, &self.helper_requirement)
    }

    fn inspect(&self, relative: &Path, directory: bool) -> Result<()> {
        inspect_entry(&self.root, relative, directory)
    }
}

#[cfg(target_os = "macos")]
pub struct NativeSignature;
#[cfg(target_os = "macos")]
impl SignatureVerifier for NativeSignature {
    fn verify(&self, code: &Path, requirement: &CodeRequirement) -> Result<()> {
        crate::sidecar::supervisor::ipc::macos_peer::verify_static_code(code, requirement)
    }
}

#[cfg(test)]
mod tests;

fn inspect_entry(root: &Path, relative: &Path, directory: bool) -> Result<()> {
    inspect_entry_with_owner(
        root,
        relative,
        directory,
        rustix::process::geteuid().as_raw(),
        |_path, metadata| metadata.uid(),
    )
}

fn inspect_entry_with_owner(
    root: &Path,
    relative: &Path,
    directory: bool,
    current_uid: u32,
    mut observed_owner: impl FnMut(&Path, &fs::Metadata) -> u32,
) -> Result<()> {
    let mut path = root.to_path_buf();
    let mut check = |path: &Path, directory: bool| -> Result<()> {
        let m = fs::symlink_metadata(path)?;
        ensure!(
            !m.file_type().is_symlink() && if directory { m.is_dir() } else { m.is_file() },
            "bundle entry is missing, linked or has the wrong type"
        );
        let owner_uid = observed_owner(path, &m);
        check_entry_owner(root, path, owner_uid, current_uid)?;
        ensure!(
            m.mode() & 0o022 == 0,
            "bundle entry is writable by other users"
        );
        Ok(())
    };
    check(&path, true)?;
    let mut parts = relative.components().peekable();
    while let Some(part) = parts.next() {
        ensure!(
            matches!(part, Component::Normal(_)),
            "plain bundle-relative path required"
        );
        path.push(part);
        check(&path, parts.peek().is_some() || directory)?;
    }
    Ok(())
}

/// Authenticate the current installed bundle before private identity exists.
/// Does not create state, execute code, register services or construct a Binding.
#[cfg(target_os = "macos")]
pub fn trusted_preparation_runtime(
    app: &Path,
    app_executable: &str,
    app_requirement: &CodeRequirement,
    helper_requirement: &CodeRequirement,
    runtime_requirement: &CodeRequirement,
) -> Result<(PathBuf, String, Vec<u8>)> {
    trusted_preparation_runtime_with(
        app,
        app_executable,
        app_requirement,
        helper_requirement,
        runtime_requirement,
        &std::env::current_exe()?,
        &NativeSignature,
    )
}

#[cfg(any(target_os = "macos", test))]
fn trusted_preparation_runtime_with<V: SignatureVerifier>(
    app: &Path,
    app_executable: &str,
    app_requirement: &CodeRequirement,
    helper_requirement: &CodeRequirement,
    runtime_requirement: &CodeRequirement,
    current_executable: &Path,
    verifier: &V,
) -> Result<(PathBuf, String, Vec<u8>)> {
    use sha2::{Digest, Sha256};
    ensure!(
        app.is_absolute()
            && app
                .components()
                .all(|c| !matches!(c, Component::ParentDir | Component::CurDir))
            && app.extension().is_some_and(|e| e == "app"),
        "plain absolute app bundle required"
    );
    ensure!(
        !app_executable.is_empty()
            && app_executable.len() <= 255
            && app_executable != "okilum-sync-supervisor"
            && app_executable != "."
            && app_executable != ".."
            && app_executable
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_')),
        "invalid app executable name"
    );
    ensure!(app.canonicalize()? == app, "linked bundle path refused");
    let own = PathBuf::from("Contents/MacOS").join(app_executable);
    ensure!(
        current_executable == app.join(&own),
        "not the current application bundle"
    );
    inspect_entry(app, Path::new(""), true)?;
    for relative in [own.as_path(), Path::new(HELPER), Path::new(SYNCTHING)] {
        inspect_entry(app, relative, false)?;
        ensure!(
            fs::metadata(app.join(relative))?.mode() & 0o111 != 0,
            "bundle code is not executable"
        );
    }
    let plist = PathBuf::from("Contents/Library/LaunchAgents").join(PLIST);
    inspect_entry(app, &plist, false)?;
    let read = |relative: &Path| -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(app.join(relative))?
            .take(65537)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 65536, "bundle metadata exceeds limit");
        Ok(bytes)
    };
    ensure!(
        read(&plist)? == bundled_plist(HELPER)?.as_bytes(),
        "bundled agent definition changed"
    );
    inspect_entry(app, Path::new(SYNCTHING_PROVENANCE), false)?;
    verifier.verify(app, app_requirement)?;
    verifier.verify(&app.join(HELPER), helper_requirement)?;
    let runtime = app.join(SYNCTHING);
    verifier.verify(&runtime, runtime_requirement)?;
    let provenance = read(Path::new(SYNCTHING_PROVENANCE))?;
    let parsed: serde_json::Value = serde_json::from_slice(&provenance)?;
    ensure!(
        parsed["version"]
            == crate::daemon::CLIENT_VERSION
                .strip_prefix('v')
                .unwrap_or(crate::daemon::CLIENT_VERSION)
            && parsed["signed"] == true,
        "untrusted bundled runtime provenance"
    );
    let mut file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&runtime)?;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    let hash = format!("{:x}", digest.finalize());
    ensure!(
        parsed["signed_binary_sha256"].as_str() == Some(hash.as_str()),
        "bundled runtime digest changed"
    );
    // Recheck the resource seal after metadata and runtime reads.
    verifier.verify(app, app_requirement)?;
    Ok((runtime, hash, provenance))
}
