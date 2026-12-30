//! Compatibility for filesystems that reject exclusive rename flags (#1915).
//! File publication remains atomic and exclusive via linkat. Directory fallback
//! uses plain rename after a no-follow destination check; POSIX offers no atomic
//! exclusive directory rename here, so an external empty-directory race remains.
use rustix::{
    fd::AsFd,
    fs::{AtFlags, RenameFlags},
    io::{Errno, Result},
};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
};

#[derive(Default)]
struct Capabilities {
    unsupported: u32,
    reported: bool,
}
type Identity = (u64, u64);
type Scope = (Identity, u64);
#[derive(Default)]
struct Cache {
    roots: HashSet<Identity>,
    flags: HashMap<Scope, Capabilities>,
}
// Each open vault has independent capabilities, shared by its folders/editors.
// Include the actual device so a nested mount never inherits local support.
// Separate flags: a server may implement NOREPLACE but reject EXCHANGE.
#[cfg(not(any(test, feature = "test-support")))]
static CAPABILITIES: std::sync::LazyLock<std::sync::Mutex<Cache>> =
    std::sync::LazyLock::new(Default::default);
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static CAPABILITIES: std::cell::RefCell<Cache> = Default::default();
    static FLAG_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static FLAG_ERROR: std::cell::Cell<Option<Errno>> = const { std::cell::Cell::new(None) };
}
fn capabilities<T>(body: impl FnOnce(&mut Cache) -> T) -> T {
    #[cfg(not(any(test, feature = "test-support")))]
    {
        body(&mut CAPABILITIES.lock().unwrap())
    }
    #[cfg(any(test, feature = "test-support"))]
    {
        CAPABILITIES.with(|cache| body(&mut cache.borrow_mut()))
    }
}
fn identity(fd: impl AsFd) -> Result<Identity> {
    let stat = rustix::fs::fstat(fd)?;
    #[cfg(target_os = "macos")]
    let device = stat.st_dev as u64;
    #[cfg(not(target_os = "macos"))]
    let device = stat.st_dev;
    Ok((device, stat.st_ino))
}
/// Register a vault scope without probing/mutating its contents. The cache is
/// session-only, never operational state or an on-disk capability assumption.
pub fn register_vault(root: &std::path::Path) -> Result<()> {
    use rustix::fs::{open, Mode, OFlags};
    let fd = open(
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let root = identity(&fd)?;
    capabilities(|cache| {
        cache.roots.insert(root);
    });
    Ok(())
}
fn scope(fd: rustix::fd::BorrowedFd<'_>) -> Result<Scope> {
    use rustix::fs::{openat, Mode, OFlags};
    let directory = identity(fd)?;
    let mut current = directory;
    let mut parent = None;
    let root = loop {
        if capabilities(|cache| cache.roots.contains(&current)) {
            break current;
        }
        let next = match openat(
            parent.as_ref().map_or(fd, AsFd::as_fd),
            "..",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(next) => next,
            Err(_) => break directory, // ancestor permissions do not gate publication
        };
        let next_identity = identity(&next)?;
        if next_identity == current {
            break directory;
        } // single-file viewer
        current = next_identity;
        parent = Some(next);
    };
    // Cache capabilities, not mutable ancestry or open descriptors. A moved
    // folder must resolve its new vault, and closing a vault must not leave a
    // global directory handle that prevents unmounting the network drive.
    Ok((root, directory.0))
}

#[cfg(any(test, feature = "test-support"))]
pub fn inject<T>(error: Errno, body: impl FnOnce() -> T) -> T {
    struct Reset(Option<Errno>, Cache);
    impl Drop for Reset {
        fn drop(&mut self) {
            FLAG_ERROR.with(|v| v.set(self.0));
            capabilities(|cache| *cache = std::mem::take(&mut self.1));
        }
    }
    let reset = Reset(
        FLAG_ERROR.with(|v| v.replace(Some(error))),
        capabilities(std::mem::take),
    );
    let result = body();
    drop(reset);
    result
}

#[cfg(any(test, feature = "test-support"))]
pub fn reset_flag_calls() {
    FLAG_CALLS.with(|v| v.set(0));
}

#[cfg(any(test, feature = "test-support"))]
pub fn flag_calls() -> usize {
    FLAG_CALLS.with(|v| v.get())
}

#[cfg(any(test, feature = "test-support"))]
pub fn capabilities_len() -> usize {
    capabilities(|cache| cache.flags.len())
}

#[cfg(any(test, feature = "test-support"))]
pub fn all_capabilities_reported() -> bool {
    capabilities(|cache| cache.flags.values().all(|v| v.reported))
}

pub fn flagged_rename(
    a: impl AsFd,
    b: &OsStr,
    c: impl AsFd,
    d: &OsStr,
    flags: RenameFlags,
) -> Result<()> {
    let a = a.as_fd();
    let c = c.as_fd();
    let scope = scope(a)?;
    if capabilities(|cache| {
        cache
            .flags
            .get(&scope)
            .is_some_and(|v| v.unsupported & flags.bits() != 0)
    }) {
        return Err(Errno::NOTSUP);
    }
    #[cfg(any(test, feature = "test-support"))]
    FLAG_CALLS.with(|calls| calls.set(calls.get() + 1));
    #[cfg(any(test, feature = "test-support"))]
    let result = FLAG_ERROR
        .with(|v| v.get())
        .map_or_else(|| rustix::fs::renameat_with(a, b, c, d, flags), Err);
    #[cfg(not(any(test, feature = "test-support")))]
    let result = rustix::fs::renameat_with(a, b, c, d, flags);
    if result.is_err_and(unsupported) {
        capabilities(|cache| {
            let entry = cache.flags.entry(scope).or_default();
            entry.unsupported |= flags.bits();
            if !entry.reported {
                crate::stderr_best_effort(format_args!(
                    "Okilum: this vault's drive does not support exclusive rename/exchange; using compatible publication (vault {:?}, device {}).",
                    scope.0, scope.1
                ));
                entry.reported = true;
            }
        });
    }
    result
}

/// std exposes dev_t as u64 on every Unix; Darwin's native dev_t is signed
/// i32. Use the same conversion as std, preserving its exact bit/sign mapping.
pub fn same_identity(stat: &rustix::fs::Stat, metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    #[cfg(target_os = "macos")]
    let device = stat.st_dev as u64;
    #[cfg(not(target_os = "macos"))]
    let device = stat.st_dev;
    device == metadata.dev() && stat.st_ino == metadata.ino()
}

pub fn unsupported(error: Errno) -> bool {
    error == Errno::NOTSUP
        || error == Errno::OPNOTSUPP
        || error == Errno::INVAL
        || error == Errno::NOSYS
}

fn any_errno(error: &anyhow::Error, matches: impl Fn(Errno) -> bool) -> bool {
    error.chain().any(|cause| {
        let raw = cause.downcast_ref::<std::io::Error>();
        cause.downcast_ref::<Errno>().is_some_and(|e| matches(*e))
            || raw
                .and_then(|e| e.raw_os_error())
                .is_some_and(|e| matches(Errno::from_raw_os_error(e)))
    })
}

/// Whether the drive refused a safe file operation, anywhere in the chain.
pub fn is_unsupported(error: &anyhow::Error) -> bool {
    any_errno(error, unsupported)
}

/// Whether the file was not found, anywhere in the chain.
pub fn is_missing(error: &anyhow::Error) -> bool {
    any_errno(error, |e| e == Errno::NOENT)
}

pub fn no_replace(
    source_dir: impl AsFd,
    source: &OsStr,
    target_dir: impl AsFd,
    target: &OsStr,
) -> Result<()> {
    no_replace_with(source_dir, source, target_dir, target, |a, b, c, d| {
        flagged_rename(a, b, c, d, RenameFlags::NOREPLACE)
    })
}

pub fn no_replace_with(
    source_dir: impl AsFd,
    source: &OsStr,
    target_dir: impl AsFd,
    target: &OsStr,
    rename: impl FnOnce(
        rustix::fd::BorrowedFd<'_>,
        &OsStr,
        rustix::fd::BorrowedFd<'_>,
        &OsStr,
    ) -> Result<()>,
) -> Result<()> {
    let a = source_dir.as_fd();
    let b = target_dir.as_fd();
    match rename(a, source, b, target) {
        Ok(()) => return Ok(()),
        Err(e) if unsupported(e) => {}
        Err(e) => return Err(e),
    }
    no_replace_compatible(a, source, b, target)
}

/// Exclusive link-based publication when flag support was already refused.
/// Callers must handle both names remaining if source unlink fails.
pub fn no_replace_compatible(
    source_dir: impl AsFd,
    source: &OsStr,
    target_dir: impl AsFd,
    target: &OsStr,
) -> Result<()> {
    let a = source_dir.as_fd();
    let b = target_dir.as_fd();
    let metadata = rustix::fs::statat(a, source, AtFlags::SYMLINK_NOFOLLOW)?;
    if rustix::fs::FileType::from_raw_mode(metadata.st_mode) == rustix::fs::FileType::Directory {
        match rustix::fs::statat(b, target, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => return Err(Errno::EXIST),
            Err(Errno::NOENT) => {}
            Err(e) => return Err(e),
        }
        // Network-only compatibility: an external empty directory can appear
        // between the check and rename. Never recursively remove a destination.
        return rustix::fs::renameat(a, source, b, target);
    }
    rustix::fs::linkat(a, source, b, target, AtFlags::empty())?;
    // If removal fails, keep both names and report failure; do not roll back by
    // unlinking the target, which an external actor may already have replaced.
    rustix::fs::unlinkat(a, source, AtFlags::empty())
}
