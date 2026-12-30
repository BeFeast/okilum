//! macOS peer authentication for the private socket (design:
//! docs/sync-sidecar-discovery.md). After connect, the kernel's audit token for the
//! peer (`LOCAL_PEERTOKEN`, which carries the PID version so reuse cannot be mistaken
//! for the same process) is turned into a `SecCode`; that code must satisfy the
//! injected requirement (Team ID + identifier in releases, a pinned code directory
//! hash in development) and live at the expected executable path. The user is checked
//! first. Nothing here pins a signer: the requirement comes from policy.
use super::{
    code_requirement::CodeRequirement,
    unix_transport::{peer_uid, PeerCheck, PeerEnd},
};
use anyhow::{ensure, Context, Result};
use core_foundation_sys::{
    base::{kCFAllocatorDefault, CFGetTypeID, CFIndex, CFRelease, CFTypeRef},
    data::{CFDataCreate, CFDataGetBytePtr, CFDataGetLength, CFDataGetTypeID},
    dictionary::{
        kCFTypeDictionaryKeyCallBacks, kCFTypeDictionaryValueCallBacks, CFDictionaryCreate,
        CFDictionaryGetValue, CFDictionaryRef,
    },
    string::{
        kCFStringEncodingUTF8, CFStringCreateWithBytes, CFStringGetCString, CFStringGetTypeID,
        CFStringRef,
    },
    url::{
        CFURLCreateFromFileSystemRepresentation, CFURLGetFileSystemRepresentation, CFURLGetTypeID,
        CFURLRef,
    },
};
use std::{
    ffi::c_void,
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, net::UnixStream},
    },
    path::{Path, PathBuf},
};

type OSStatus = i32;
type SecCodeRef = *const c_void;
type SecRequirementRef = *const c_void;

#[link(name = "Security", kind = "framework")]
extern "C" {
    static kSecGuestAttributeAudit: CFStringRef;
    static kSecCodeInfoMainExecutable: CFStringRef;
    static kSecCodeInfoIdentifier: CFStringRef;
    static kSecCodeInfoTeamIdentifier: CFStringRef;
    static kSecCodeInfoUnique: CFStringRef;
    fn SecCodeCopyGuestWithAttributes(
        host: SecCodeRef,
        attributes: CFDictionaryRef,
        flags: u32,
        guest: *mut SecCodeRef,
    ) -> OSStatus;
    fn SecRequirementCreateWithString(
        text: CFStringRef,
        flags: u32,
        requirement: *mut SecRequirementRef,
    ) -> OSStatus;
    fn SecCodeCheckValidity(
        code: SecCodeRef,
        flags: u32,
        requirement: SecRequirementRef,
    ) -> OSStatus;
    fn SecStaticCodeCreateWithPath(path: CFURLRef, flags: u32, code: *mut SecCodeRef) -> OSStatus;
    fn SecStaticCodeCheckValidity(
        code: SecCodeRef,
        flags: u32,
        requirement: SecRequirementRef,
    ) -> OSStatus;
    fn SecCodeCopySigningInformation(
        code: SecCodeRef,
        flags: u32,
        information: *mut CFDictionaryRef,
    ) -> OSStatus;
}

const SOL_LOCAL: libc::c_int = 0;
/// `LOCAL_PEERTOKEN` (sys/un.h): the peer's `audit_token_t`.
const LOCAL_PEERTOKEN: libc::c_int = 6;
const DEFAULT_FLAGS: u32 = 0; // kSecCSDefaultFlags
const SIGNING_INFORMATION: u32 = 1 << 1; // kSecCSSigningInformation
/// Error texts the tests assert on, so wording changes cannot silently decouple them.
pub(crate) const NOT_SATISFIED: &str = "peer does not satisfy the code requirement";
pub(crate) const DIFFERENT_EXECUTABLE: &str = "socket peer runs a different executable";

/// A retained Core Foundation / Security object, released on drop.
struct Owned(CFTypeRef);
impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}
fn status(what: &str, code: OSStatus) -> Result<()> {
    ensure!(code == 0, "{what} failed (OSStatus {code})");
    Ok(())
}

/// The peer's audit token as the kernel reports it for this connection.
pub fn peer_audit_token(stream: &UnixStream) -> Result<[u8; 32]> {
    let mut token = [0u8; 32];
    let mut length = token.len() as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            SOL_LOCAL,
            LOCAL_PEERTOKEN,
            token.as_mut_ptr().cast(),
            &mut length,
        )
    };
    ensure!(
        result == 0 && length as usize == token.len(),
        "cannot read the socket peer audit token"
    );
    Ok(token)
}
fn guest_code(token: &[u8; 32]) -> Result<Owned> {
    unsafe {
        let data = Owned(CFDataCreate(kCFAllocatorDefault, token.as_ptr(), 32 as CFIndex).cast());
        ensure!(!data.0.is_null(), "cannot wrap the audit token");
        let keys = [kSecGuestAttributeAudit as *const c_void];
        let values = [data.0];
        let attributes = Owned(
            CFDictionaryCreate(
                kCFAllocatorDefault,
                keys.as_ptr(),
                values.as_ptr(),
                1,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            )
            .cast(),
        );
        ensure!(!attributes.0.is_null(), "cannot build the guest attributes");
        let mut guest: SecCodeRef = std::ptr::null();
        status(
            "SecCodeCopyGuestWithAttributes",
            SecCodeCopyGuestWithAttributes(
                std::ptr::null(),
                attributes.0.cast(),
                DEFAULT_FLAGS,
                &mut guest,
            ),
        )?;
        Ok(Owned(guest))
    }
}
fn compiled_requirement(requirement: &CodeRequirement) -> Result<Owned> {
    unsafe {
        let text = requirement.as_str();
        let text = Owned(
            CFStringCreateWithBytes(
                kCFAllocatorDefault,
                text.as_ptr(),
                text.len() as CFIndex,
                kCFStringEncodingUTF8,
                0,
            )
            .cast(),
        );
        ensure!(!text.0.is_null(), "cannot wrap the requirement text");
        let mut compiled: SecRequirementRef = std::ptr::null();
        status(
            "SecRequirementCreateWithString",
            SecRequirementCreateWithString(text.0.cast(), DEFAULT_FLAGS, &mut compiled),
        )?;
        Ok(Owned(compiled))
    }
}
fn check_requirement(code: &Owned, requirement: &CodeRequirement) -> Result<()> {
    let compiled = compiled_requirement(requirement)?;
    unsafe {
        status(
            "SecCodeCheckValidity",
            SecCodeCheckValidity(code.0, DEFAULT_FLAGS, compiled.0),
        )
        .context(NOT_SATISFIED)
    }
}

/// Validate code on disk, including the bundle's resource seal when `path` names
/// an app. This is read-only and never invokes codesign or repairs a signature.
/// The caller revalidates layout/ownership before every native effect; this is
/// not an atomic lease over a path another process can replace.
pub fn verify_static_code(path: &Path, requirement: &CodeRequirement) -> Result<()> {
    let compiled = compiled_requirement(requirement)?;
    let code = static_code(path)?;
    unsafe {
        status(
            "SecStaticCodeCheckValidity",
            SecStaticCodeCheckValidity(code.0, DEFAULT_FLAGS, compiled.0),
        )
        .context("static code does not satisfy the signature requirement")
    }
}
fn static_code(path: &Path) -> Result<Owned> {
    ensure!(path.is_absolute(), "absolute code path required");
    unsafe {
        let bytes = path.as_os_str().as_bytes();
        let url = Owned(
            CFURLCreateFromFileSystemRepresentation(
                kCFAllocatorDefault,
                bytes.as_ptr(),
                bytes.len() as CFIndex,
                u8::from(path.is_dir()),
            )
            .cast(),
        );
        ensure!(!url.0.is_null(), "cannot create the code URL");
        let mut code: SecCodeRef = std::ptr::null();
        status(
            "SecStaticCodeCreateWithPath",
            SecStaticCodeCreateWithPath(url.0.cast(), DEFAULT_FLAGS, &mut code),
        )?;
        Ok(Owned(code))
    }
}
/// Signing identifier, team (none for ad hoc code) and code directory hash the
/// file at `path` declares. Read-only and not a validity check: callers verify the
/// code before acting on it.
pub fn static_code_identity(path: &Path) -> Result<(String, Option<String>, Vec<u8>)> {
    let code = static_code(path)?;
    unsafe {
        let mut information: CFDictionaryRef = std::ptr::null();
        status(
            "SecCodeCopySigningInformation",
            SecCodeCopySigningInformation(code.0, SIGNING_INFORMATION, &mut information),
        )?;
        let information = Owned(information.cast());
        ensure!(!information.0.is_null(), "signing information missing");
        let identifier = dictionary_text(&information, kSecCodeInfoIdentifier)?
            .context("the code is not signed")?;
        let team = dictionary_text(&information, kSecCodeInfoTeamIdentifier)?;
        let unique = CFDictionaryGetValue(information.0.cast(), kSecCodeInfoUnique.cast());
        ensure!(
            !unique.is_null() && CFGetTypeID(unique) == CFDataGetTypeID(),
            "the code is not signed"
        );
        let length = usize::try_from(CFDataGetLength(unique.cast()))?;
        ensure!(length > 0, "the code has no directory hash");
        let hash = std::slice::from_raw_parts(CFDataGetBytePtr(unique.cast()), length).to_vec();
        Ok((identifier, team, hash))
    }
}
/// A string value of a signing information dictionary; None when absent.
unsafe fn dictionary_text(information: &Owned, key: CFStringRef) -> Result<Option<String>> {
    let value = CFDictionaryGetValue(information.0.cast(), key.cast());
    if value.is_null() {
        return Ok(None);
    }
    let mut buffer = [0u8; 1024];
    ensure!(
        CFGetTypeID(value) == CFStringGetTypeID()
            && CFStringGetCString(
                value.cast(),
                buffer.as_mut_ptr().cast(),
                buffer.len() as CFIndex,
                kCFStringEncodingUTF8,
            ) != 0,
        "cannot read the signing information"
    );
    Ok(Some(
        std::ffi::CStr::from_bytes_until_nul(&buffer)?
            .to_str()?
            .to_owned(),
    ))
}
fn code_path(code: &Owned) -> Result<PathBuf> {
    unsafe {
        // SecCodeCopyPath names the entire .app directory for bundled code.
        // Compare the authenticated code's main executable instead, for both
        // bundles and loose helpers. SignedPeer checks validity before this call.
        let mut information: CFDictionaryRef = std::ptr::null();
        status(
            "SecCodeCopySigningInformation",
            SecCodeCopySigningInformation(code.0, DEFAULT_FLAGS, &mut information),
        )?;
        let information = Owned(information.cast());
        ensure!(!information.0.is_null(), "peer signing information missing");
        let url = CFDictionaryGetValue(information.0.cast(), kSecCodeInfoMainExecutable.cast());
        ensure!(
            !url.is_null() && CFGetTypeID(url) == CFURLGetTypeID(),
            "peer main executable URL missing"
        );
        let mut buffer = vec![0u8; libc::PATH_MAX as usize];
        ensure!(
            CFURLGetFileSystemRepresentation(
                url.cast(),
                1,
                buffer.as_mut_ptr(),
                buffer.len() as CFIndex
            ) != 0,
            "cannot read the peer's code path"
        );
        let end = buffer
            .iter()
            .position(|&b| b == 0)
            .context("unterminated path")?;
        Ok(PathBuf::from(std::ffi::OsStr::new(
            std::str::from_utf8(&buffer[..end]).context("non-UTF-8 code path")?,
        )))
    }
}

/// Peer must be the same user, satisfy `requirement`, and be the code at `executable`.
/// Both paths are resolved at each check, so an update that retargets a link is
/// followed and a long-lived value never compares against a stale resolution.
#[derive(Clone)]
pub struct SignedPeer {
    requirement: CodeRequirement,
    executable: PathBuf,
}
impl SignedPeer {
    /// The isolated helper accepts its inherited launch channel only from its
    /// actual parent, signed as the app beside this helper. A marker or --state
    /// path alone is never launch permission.
    pub fn verify_parent(&self, stream: &UnixStream) -> Result<()> {
        self.verify(stream, PeerEnd::Client)?;
        let token = peer_audit_token(stream)?;
        let pid = u32::from_ne_bytes(token[20..24].try_into()?);
        ensure!(
            pid == unsafe { libc::getppid() } as u32,
            "QA launch peer is not the helper parent"
        );
        Ok(())
    }
    pub fn new(requirement: CodeRequirement, executable: &Path) -> Result<Self> {
        std::fs::canonicalize(executable).context("the expected executable does not exist")?;
        Ok(Self {
            requirement,
            executable: executable.to_path_buf(),
        })
    }
}
impl PeerCheck for SignedPeer {
    fn verify(&self, stream: &UnixStream, _: PeerEnd) -> Result<()> {
        ensure!(
            peer_uid(stream)? == rustix::process::geteuid().as_raw(),
            "socket peer belongs to another user"
        );
        let token = peer_audit_token(stream)?;
        let code = guest_code(&token)?;
        check_requirement(&code, &self.requirement)?;
        let path = std::fs::canonicalize(code_path(&code)?)?;
        let expected = std::fs::canonicalize(&self.executable)
            .context("the expected executable does not exist")?;
        ensure!(path == expected, DIFFERENT_EXECUTABLE);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
