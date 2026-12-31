//! Safe background cleanup of stale `appimage_extracted_*` directories left by
//! killed AppImage starts (#4303, Part 2).
use std::{
    ffi::{CStr, CString, OsStr, OsString},
    fs::{self, File},
    io::{ErrorKind, Read},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

/// Minimum age before an `appimage_extracted_*` directory may be considered
/// stale (protects concurrent starts that are still unpacking).
pub const DEFAULT_MIN_AGE: Duration = Duration::from_secs(10 * 60);

const PREFIX: &str = "appimage_extracted_";
const MAX_PROOF_FILE_BYTES: u64 = 16 * 1024;
const DELETED_SUFFIX: &str = " (deleted)";

/// Spawn a detached background thread to remove stale Okilum
/// `appimage_extracted_*` directories from the user's temporary folder.
/// Never delays or fails startup.
pub fn spawn_cleanup_stale_extractions() {
    let _ = std::thread::Builder::new()
        .name("appimage-tmp-cleanup".into())
        .spawn(|| {
            let _ = cleanup_stale_extractions();
        });
}

/// Remove stale Okilum `appimage_extracted_*` directories from `std::env::temp_dir()`.
/// Returns the number of directories removed. Errors are swallowed; when in
/// doubt a directory is kept.
pub fn cleanup_stale_extractions() -> usize {
    let uid = unsafe { libc::geteuid() };
    cleanup_in_as_uid_with_mountinfo(
        &std::env::temp_dir(),
        Path::new("/proc"),
        Path::new("/proc/self/mountinfo"),
        uid,
        SystemTime::now(),
        DEFAULT_MIN_AGE,
    )
}

fn is_hex32(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Exact name form produced by Okilum's patched per-user AppImage runtime
/// (`scripts/appimage/runtime-per-user.diff`, since Linux build 7676):
/// `appimage_extracted_<uid>_<32-hex>_<6-alnum>`.
/// The legacy content-only form `appimage_extracted_<32-hex>` is intentionally
/// NOT matched because that older runtime reuses the folder across launches.
fn is_appimage_extracted_name(name: &str, expected_uid: u32) -> bool {
    let Some(rest) = name.strip_prefix(PREFIX) else {
        return false;
    };
    let mut parts = rest.split('_');
    let (Some(uid_str), Some(digest), Some(suffix), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    uid_str.parse::<u32>().ok() == Some(expected_uid)
        && is_hex32(digest)
        && suffix.len() == 6
        && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
}

#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

const RESOLVE_NO_XDEV: u64 = 0x01;
const RESOLVE_NO_SYMLINKS: u64 = 0x04;
const RESOLVE_BENEATH: u64 = 0x08;

/// Open a child directory strictly beneath `parent_fd` using Linux `openat2`
/// with `RESOLVE_NO_XDEV | RESOLVE_NO_SYMLINKS | RESOLVE_BENEATH`.
/// Refuses symlinks, path escape, and any mount point (including same-device
/// bind mounts). If `openat2` is unavailable (`ENOSYS`, `EPERM`) or fails for
/// any reason, returns `None` (fail closed: keep the directory).
fn open_dir_nofollow(parent_fd: RawFd, name: &CStr) -> Option<OwnedFd> {
    let how = OpenHow {
        flags: (libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) as u64,
        mode: 0,
        resolve: RESOLVE_NO_XDEV | RESOLVE_NO_SYMLINKS | RESOLVE_BENEATH,
    };
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            parent_fd,
            name.as_ptr(),
            &how as *const OpenHow,
            std::mem::size_of::<OpenHow>(),
        )
    };
    if fd < 0 {
        None
    } else {
        Some(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
    }
}

#[cfg(test)]
std::thread_local! {
    static FOREIGN_LEAF_SEAM: std::cell::RefCell<Option<CString>> = const { std::cell::RefCell::new(None) };
    static PROC_EACCES_SEAM: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
fn is_proc_eacces_injected(path: &Path) -> bool {
    PROC_EACCES_SEAM.with(|seam| seam.borrow().iter().any(|p| p == path))
}

#[cfg(not(test))]
fn is_proc_eacces_injected(_path: &Path) -> bool {
    false
}

fn read_proc_bytes(path: &Path) -> std::io::Result<Vec<u8>> {
    if is_proc_eacces_injected(path) {
        return Err(std::io::Error::from_raw_os_error(libc::EACCES));
    }
    fs::read(path)
}

fn read_proc_dir(path: &Path) -> std::io::Result<fs::ReadDir> {
    if is_proc_eacces_injected(path) {
        return Err(std::io::Error::from_raw_os_error(libc::EACCES));
    }
    fs::read_dir(path)
}

fn stat_child_nofollow(dir_fd: RawFd, child: &CStr) -> std::io::Result<libc::stat> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(dir_fd, child.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    #[cfg(test)]
    FOREIGN_LEAF_SEAM.with(|seam| {
        if seam.borrow().as_deref() == Some(child) {
            st.st_uid = st.st_uid.wrapping_add(1);
        }
    });
    Ok(st)
}

fn open_reg_nofollow(parent_fd: RawFd, name: &CStr) -> Option<OwnedFd> {
    let fd = unsafe {
        libc::openat(
            parent_fd,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        None
    } else {
        Some(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

fn fstat_fd(fd: RawFd) -> Option<libc::stat> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } == 0 {
        Some(st)
    } else {
        None
    }
}

fn is_old_enough(st: &libc::stat, now: SystemTime, min_age: Duration) -> bool {
    if st.st_mtime < 0 {
        return false;
    }
    let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(st.st_mtime as u64);
    now.duration_since(mtime).is_ok_and(|age| age >= min_age)
}

fn read_small_owned_file(
    parent_fd: RawFd,
    name: &CStr,
    expected_uid: u32,
    expected_dev: u64,
    require_exec: bool,
) -> Option<String> {
    let fd = open_reg_nofollow(parent_fd, name)?;
    let st = fstat_fd(fd.as_raw_fd())?;
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG
        || st.st_uid != expected_uid
        || st.st_dev != expected_dev
        || st.st_size <= 0
        || (st.st_size as u64) > MAX_PROOF_FILE_BYTES
    {
        return None;
    }
    if require_exec && (st.st_mode & 0o111) == 0 {
        return None;
    }
    let file = File::from(fd);
    let mut bytes = Vec::new();
    file.take(MAX_PROOF_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_PROOF_FILE_BYTES {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// Prove by content that `cand_fd` is an extracted Okilum AppImage owned by
/// `expected_uid` on the same device, without following any symlinks.
///
/// In a real AppDir built by `scripts/appimage/build.sh` (`linuxdeploy`),
/// root `okilum.desktop` is a symlink to `usr/share/applications/okilum.desktop`,
/// so we inspect the regular file `usr/share/applications/okilum.desktop` via
/// confined directory opens (`openat2`) without following any symlinks.
fn is_okilum_extraction(
    cand_fd: RawFd,
    expected_uid: u32,
    expected_dev: u64,
    now: SystemTime,
    min_age: Duration,
) -> bool {
    let Some(apprun) = read_small_owned_file(cand_fd, c"AppRun", expected_uid, expected_dev, true)
    else {
        return false;
    };
    if !apprun.contains("usr/bin/okilum") {
        return false;
    }
    let Some(usr_fd) = open_dir_nofollow(cand_fd, c"usr") else {
        return false;
    };
    let Some(usr_st) = fstat_fd(usr_fd.as_raw_fd()) else {
        return false;
    };
    if usr_st.st_uid != expected_uid || usr_st.st_dev != expected_dev {
        return false;
    }
    let Some(share_fd) = open_dir_nofollow(usr_fd.as_raw_fd(), c"share") else {
        return false;
    };
    let Some(share_st) = fstat_fd(share_fd.as_raw_fd()) else {
        return false;
    };
    if share_st.st_uid != expected_uid || share_st.st_dev != expected_dev {
        return false;
    }
    let Some(apps_fd) = open_dir_nofollow(share_fd.as_raw_fd(), c"applications") else {
        return false;
    };
    let Some(apps_st) = fstat_fd(apps_fd.as_raw_fd()) else {
        return false;
    };
    if apps_st.st_uid != expected_uid || apps_st.st_dev != expected_dev {
        return false;
    }
    let Some(desktop) = read_small_owned_file(
        apps_fd.as_raw_fd(),
        c"okilum.desktop",
        expected_uid,
        expected_dev,
        false,
    ) else {
        return false;
    };
    if !desktop.contains("Name=Okilum")
        || !desktop.contains("Exec=okilum")
        || !desktop.contains("StartupWMClass=okilum")
    {
        return false;
    }
    let Some(bin_fd) = open_dir_nofollow(usr_fd.as_raw_fd(), c"bin") else {
        return false;
    };
    let Some(bin_st) = fstat_fd(bin_fd.as_raw_fd()) else {
        return false;
    };
    if bin_st.st_uid != expected_uid
        || bin_st.st_dev != expected_dev
        || !is_old_enough(&bin_st, now, min_age)
    {
        return false;
    }
    let Some(exe_fd) = open_reg_nofollow(bin_fd.as_raw_fd(), c"okilum") else {
        return false;
    };
    let Some(exe_st) = fstat_fd(exe_fd.as_raw_fd()) else {
        return false;
    };
    (exe_st.st_mode & libc::S_IFMT) == libc::S_IFREG
        && exe_st.st_uid == expected_uid
        && exe_st.st_dev == expected_dev
        && (exe_st.st_mode & 0o111) != 0
        && exe_st.st_size > 0
}

fn strip_deleted_suffix(path: PathBuf) -> PathBuf {
    let bytes = path.as_os_str().as_bytes();
    if let Some(stripped) = bytes.strip_suffix(DELETED_SUFFIX.as_bytes()) {
        PathBuf::from(OsStr::from_bytes(stripped))
    } else {
        path
    }
}

fn is_vanished(err: &std::io::Error) -> bool {
    err.kind() == ErrorKind::NotFound || err.raw_os_error() == Some(libc::ESRCH)
}

struct InUseSnapshot {
    paths: Vec<PathBuf>,
    cmdlines: Vec<Vec<u8>>,
}

fn is_permission_denied(err: &std::io::Error) -> bool {
    err.kind() == ErrorKind::PermissionDenied
        || matches!(err.raw_os_error(), Some(libc::EACCES | libc::EPERM))
}

fn read_nondumpable_cmdline(pid_dir: &Path, cmdlines: &mut Vec<Vec<u8>>) -> bool {
    match read_proc_bytes(&pid_dir.join("cmdline")) {
        Ok(bytes) => {
            if !bytes.is_empty() {
                cmdlines.push(bytes);
            }
            true
        }
        Err(err) if is_vanished(&err) => true,
        Err(_) => false,
    }
}

/// Collect all paths referenced by running processes of `expected_uid` via
/// `exe`, `cwd`, open `fd/*`, and `maps`. Non-dumpable processes owned by the
/// same user (e.g. `gpg-agent`, `ssh-agent`, `sshd-session`, whose `exe`
/// returns `EACCES`/`EPERM`) are judged by their readable `cmdline` only; an
/// unreadable `cmdline` or unreadable `/proc` fails closed (keep everything).
///
/// Keeping everything while any process is unreadable would switch the cleanup
/// off: sandboxed browser processes, `gpg-agent` and `sshd-session` run on most
/// desktops. Okilum's only unreadable child is the GPU warm-up helper. It dies
/// with its readable parent and after 10 s at the latest, well before
/// [`DEFAULT_MIN_AGE`]. What remains is a foreign unreadable process that works
/// in a dead extraction by relative path.
fn collect_in_use_paths(proc_root: &Path, expected_uid: u32) -> Option<InUseSnapshot> {
    let entries = fs::read_dir(proc_root).ok()?;
    let mut paths = Vec::new();
    let mut cmdlines = Vec::new();
    if let Some(appdir) = std::env::var_os("APPDIR") {
        paths.push(PathBuf::from(appdir));
    }
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let name = entry.file_name();
        if !name.to_str().is_some_and(|s| s.parse::<u32>().is_ok()) {
            continue;
        }
        let pid_dir = entry.path();
        let meta = match fs::symlink_metadata(&pid_dir) {
            Ok(meta) => meta,
            Err(err) if is_vanished(&err) => continue,
            Err(_) => return None,
        };
        if meta.uid() != expected_uid {
            continue;
        }
        let mut nondumpable = false;
        for link_name in ["exe", "cwd"] {
            match fs::read_link(pid_dir.join(link_name)) {
                Ok(target) => paths.push(strip_deleted_suffix(target)),
                Err(err) if is_vanished(&err) => {}
                Err(err) if is_permission_denied(&err) => {
                    if !read_nondumpable_cmdline(&pid_dir, &mut cmdlines) {
                        return None;
                    }
                    nondumpable = true;
                    break;
                }
                Err(_) => return None,
            }
        }
        if nondumpable {
            continue;
        }
        match read_proc_dir(&pid_dir.join("fd")) {
            Ok(fds) => {
                for fd_entry in fds {
                    let Ok(fd_entry) = fd_entry else {
                        continue;
                    };
                    match fs::read_link(fd_entry.path()) {
                        Ok(target) => paths.push(strip_deleted_suffix(target)),
                        Err(err) if is_vanished(&err) => {}
                        Err(err) if is_permission_denied(&err) => {
                            if !read_nondumpable_cmdline(&pid_dir, &mut cmdlines) {
                                return None;
                            }
                            nondumpable = true;
                            break;
                        }
                        Err(_) => return None,
                    }
                }
            }
            Err(err) if is_vanished(&err) => {}
            Err(err) if is_permission_denied(&err) => {
                if !read_nondumpable_cmdline(&pid_dir, &mut cmdlines) {
                    return None;
                }
                nondumpable = true;
            }
            Err(_) => return None,
        }
        if nondumpable {
            continue;
        }
        match fs::read_to_string(pid_dir.join("maps")) {
            Ok(maps) => {
                for line in maps.lines() {
                    // Format: addr perms offset dev inode [pathname]
                    let mut fields = line.splitn(6, char::is_whitespace);
                    let Some(rest) = fields.nth(5) else {
                        continue;
                    };
                    let trimmed = rest.trim_start();
                    if trimmed.starts_with('/') {
                        paths.push(strip_deleted_suffix(PathBuf::from(trimmed)));
                    }
                }
            }
            Err(err) if is_vanished(&err) => {}
            Err(err) if is_permission_denied(&err) => {
                if !read_nondumpable_cmdline(&pid_dir, &mut cmdlines) {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
    Some(InUseSnapshot { paths, cmdlines })
}

fn bytes_contain(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

fn is_path_in_use(raw_path: &Path, canonical_path: Option<&Path>, in_use: &InUseSnapshot) -> bool {
    if in_use.paths.iter().any(|p| {
        p.starts_with(raw_path) || canonical_path.is_some_and(|canon| p.starts_with(canon))
    }) {
        return true;
    }
    let raw_bytes = raw_path.as_os_str().as_bytes();
    let canon_bytes = canonical_path.map(|c| c.as_os_str().as_bytes());
    in_use.cmdlines.iter().any(|cmd| {
        bytes_contain(cmd, raw_bytes) || canon_bytes.is_some_and(|cb| bytes_contain(cmd, cb))
    })
}

/// Unescape octal sequences (`\040`, `\011`, `\012`, `\134`, etc.) used in
/// `/proc/self/mountinfo` mount point paths.
fn unescape_mountinfo_path(raw: &str) -> PathBuf {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && (b'0'..=b'7').contains(&bytes[i + 1])
            && (b'0'..=b'7').contains(&bytes[i + 2])
            && (b'0'..=b'7').contains(&bytes[i + 3])
        {
            let val =
                ((bytes[i + 1] - b'0') << 6) | ((bytes[i + 2] - b'0') << 3) | (bytes[i + 3] - b'0');
            out.push(val);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    PathBuf::from(OsString::from_vec(out))
}

/// Read all mount point paths from `mountinfo_path` (`/proc/self/mountinfo`).
/// Returns `None` if the file cannot be read (fail closed: keep everything).
fn collect_mount_points(mountinfo_path: &Path) -> Option<Vec<PathBuf>> {
    let text = fs::read_to_string(mountinfo_path).ok()?;
    let mut mounts = Vec::new();
    for line in text.lines() {
        let Some(mount_point) = line.split_whitespace().nth(4) else {
            continue;
        };
        mounts.push(unescape_mountinfo_path(mount_point));
    }
    Some(mounts)
}

fn has_mount_at_or_under(
    raw_path: &Path,
    canonical_path: Option<&Path>,
    mounts: &[PathBuf],
) -> bool {
    mounts.iter().any(|m| {
        m.starts_with(raw_path) || canonical_path.is_some_and(|canon| m.starts_with(canon))
    })
}

fn list_dir_entries(dir_fd: RawFd) -> Option<Vec<CString>> {
    let dup_fd = unsafe { libc::fcntl(dir_fd, libc::F_DUPFD_CLOEXEC, 0) };
    if dup_fd < 0 {
        return None;
    }
    let dir_ptr = unsafe { libc::fdopendir(dup_fd) };
    if dir_ptr.is_null() {
        unsafe { libc::close(dup_fd) };
        return None;
    }
    unsafe { libc::rewinddir(dir_ptr) };
    let mut children = Vec::new();
    loop {
        let entry = unsafe { libc::readdir(dir_ptr) };
        if entry.is_null() {
            break;
        }
        let c_name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        if c_name == c"." || c_name == c".." {
            continue;
        }
        children.push(c_name.to_owned());
    }
    unsafe { libc::closedir(dir_ptr) };
    Some(children)
}

/// Walk the entire candidate tree BEFORE deleting anything (never following
/// symlinks). Every entry (directory, file, symlink, etc.) must belong to
/// `expected_uid` and reside on `expected_dev`. Any error or mismatch aborts
/// so nothing in the candidate is deleted.
fn verify_tree_before_delete(dir_fd: RawFd, expected_uid: u32, expected_dev: u64) -> bool {
    let Some(children) = list_dir_entries(dir_fd) else {
        return false;
    };
    for child in &children {
        let Ok(child_st) = stat_child_nofollow(dir_fd, child) else {
            return false;
        };
        if child_st.st_uid != expected_uid || child_st.st_dev != expected_dev {
            return false;
        }
        if (child_st.st_mode & libc::S_IFMT) == libc::S_IFDIR {
            let Some(sub_fd) = open_dir_nofollow(dir_fd, child) else {
                return false;
            };
            let Some(sub_st) = fstat_fd(sub_fd.as_raw_fd()) else {
                return false;
            };
            if sub_st.st_uid != expected_uid
                || sub_st.st_dev != expected_dev
                || sub_st.st_ino != child_st.st_ino
            {
                return false;
            }
            if !verify_tree_before_delete(sub_fd.as_raw_fd(), expected_uid, expected_dev) {
                return false;
            }
        }
    }
    true
}

/// Recursively remove directory `name` under `parent_fd` without ever
/// following symlinks or crossing devices/mountpoints or foreign owners.
fn remove_dir_tree_safe(
    parent_fd: RawFd,
    name: &CStr,
    expected_uid: u32,
    expected_dev: u64,
    expected_ino: Option<u64>,
) -> bool {
    let Some(dir_fd) = open_dir_nofollow(parent_fd, name) else {
        return false;
    };
    let Some(st) = fstat_fd(dir_fd.as_raw_fd()) else {
        return false;
    };
    if st.st_uid != expected_uid
        || st.st_dev != expected_dev
        || expected_ino.is_some_and(|ino| st.st_ino != ino)
    {
        return false;
    }
    let Some(children) = list_dir_entries(dir_fd.as_raw_fd()) else {
        return false;
    };

    for child in &children {
        let child_st = match stat_child_nofollow(dir_fd.as_raw_fd(), child) {
            Ok(st) => st,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(_) => return false,
        };
        if child_st.st_dev != expected_dev || child_st.st_uid != expected_uid {
            return false;
        }
        if (child_st.st_mode & libc::S_IFMT) == libc::S_IFDIR {
            if !remove_dir_tree_safe(
                dir_fd.as_raw_fd(),
                child,
                expected_uid,
                expected_dev,
                Some(child_st.st_ino),
            ) {
                return false;
            }
        } else if unsafe { libc::unlinkat(dir_fd.as_raw_fd(), child.as_ptr(), 0) } != 0
            && std::io::Error::last_os_error().kind() != ErrorKind::NotFound
        {
            return false;
        }
    }
    drop(dir_fd);
    unsafe { libc::unlinkat(parent_fd, name.as_ptr(), libc::AT_REMOVEDIR) == 0 }
}

#[cfg(test)]
pub(crate) fn cleanup_in_as_uid(
    temp_dir: &Path,
    proc_root: &Path,
    expected_uid: u32,
    now: SystemTime,
    min_age: Duration,
) -> usize {
    cleanup_in_as_uid_with_mountinfo(
        temp_dir,
        proc_root,
        Path::new("/proc/self/mountinfo"),
        expected_uid,
        now,
        min_age,
    )
}

pub(crate) fn cleanup_in_as_uid_with_mountinfo(
    temp_dir: &Path,
    proc_root: &Path,
    mountinfo_path: &Path,
    expected_uid: u32,
    now: SystemTime,
    min_age: Duration,
) -> usize {
    let Ok(c_temp) = CString::new(temp_dir.as_os_str().as_bytes()) else {
        return 0;
    };
    let raw_temp_fd = unsafe {
        libc::open(
            c_temp.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if raw_temp_fd < 0 {
        return 0;
    }
    let temp_fd = unsafe { OwnedFd::from_raw_fd(raw_temp_fd) };
    let Some(temp_st) = fstat_fd(temp_fd.as_raw_fd()) else {
        return 0;
    };
    let temp_dev = temp_st.st_dev;
    let Ok(entries) = fs::read_dir(temp_dir) else {
        return 0;
    };

    let mut candidates: Vec<(CString, PathBuf, u64)> = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let os_name = entry.file_name();
        let Some(name_str) = os_name.to_str() else {
            continue;
        };
        if !is_appimage_extracted_name(name_str, expected_uid) {
            continue;
        }
        let Ok(c_name) = CString::new(os_name.as_bytes()) else {
            continue;
        };
        let Some(cand_fd) = open_dir_nofollow(temp_fd.as_raw_fd(), &c_name) else {
            continue;
        };
        let Some(cand_st) = fstat_fd(cand_fd.as_raw_fd()) else {
            continue;
        };
        if cand_st.st_uid != expected_uid
            || cand_st.st_dev != temp_dev
            || !is_old_enough(&cand_st, now, min_age)
        {
            continue;
        }
        if !is_okilum_extraction(cand_fd.as_raw_fd(), expected_uid, temp_dev, now, min_age) {
            continue;
        }
        if !verify_tree_before_delete(cand_fd.as_raw_fd(), expected_uid, temp_dev) {
            continue;
        }
        candidates.push((c_name, temp_dir.join(&os_name), cand_st.st_ino));
    }
    if candidates.is_empty() {
        return 0;
    }
    let Some(in_use) = collect_in_use_paths(proc_root, expected_uid) else {
        return 0;
    };
    let Some(mounts) = collect_mount_points(mountinfo_path) else {
        return 0;
    };
    let canonical_temp = fs::canonicalize(temp_dir).ok();
    let mut removed = 0;
    for (c_name, raw_path, ino) in candidates {
        let canon_path = canonical_temp
            .as_ref()
            .and_then(|c| raw_path.file_name().map(|n| c.join(n)));
        if is_path_in_use(&raw_path, canon_path.as_deref(), &in_use) {
            continue;
        }
        if has_mount_at_or_under(&raw_path, canon_path.as_deref(), &mounts) {
            continue;
        }
        if remove_dir_tree_safe(
            temp_fd.as_raw_fd(),
            &c_name,
            expected_uid,
            temp_dev,
            Some(ino),
        ) {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{symlink, PermissionsExt},
        path::PathBuf,
    };

    const SAMPLE_DIGEST: &str = "0123456789abcdef0123456789abcdef";
    const SAMPLE_DESKTOP: &str = "\
[Desktop Entry]
Type=Application
Name=Okilum
Exec=okilum %u
StartupWMClass=okilum
";
    const SAMPLE_APPRUN: &str = "\
#!/bin/sh
set -eu
exec \"$APPDIR/usr/bin/okilum\" \"$@\"
";

    fn my_uid() -> u32 {
        unsafe { libc::geteuid() }
    }

    fn set_dir_mtime_ago(path: &Path, ago: Duration) {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap();
        let target = now.saturating_sub(ago);
        let ts = libc::timespec {
            tv_sec: target.as_secs() as libc::time_t,
            tv_nsec: 0,
        };
        let times = [ts, ts];
        let c_path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        assert_eq!(
            unsafe {
                libc::utimensat(
                    libc::AT_FDCWD,
                    c_path.as_ptr(),
                    times.as_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            },
            0
        );
    }

    fn set_dir_mtime_future(path: &Path, ahead: Duration) {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap();
        let target = now + ahead;
        let ts = libc::timespec {
            tv_sec: target.as_secs() as libc::time_t,
            tv_nsec: 0,
        };
        let times = [ts, ts];
        let c_path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        assert_eq!(
            unsafe {
                libc::utimensat(
                    libc::AT_FDCWD,
                    c_path.as_ptr(),
                    times.as_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            },
            0
        );
    }

    /// Build a fixture matching a real Okilum AppDir produced by
    /// `scripts/appimage/build.sh` (`linuxdeploy`): regular `AppRun`,
    /// `SOURCE_SHA`, `usr/share/applications/okilum.desktop`,
    /// `usr/share/icons/hicolor/scalable/apps/okilum.svg`, `usr/bin/okilum`,
    /// and root symlinks `okilum.desktop`, `okilum.svg`, and `.DirIcon`.
    fn create_okilum_extraction(parent: &Path, name: &str, age: Duration) -> PathBuf {
        let root = parent.join(name);
        let usr_bin = root.join("usr/bin");
        let usr_apps = root.join("usr/share/applications");
        let usr_icons = root.join("usr/share/icons/hicolor/scalable/apps");
        fs::create_dir_all(&usr_bin).unwrap();
        fs::create_dir_all(&usr_apps).unwrap();
        fs::create_dir_all(&usr_icons).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(usr_apps.join("okilum.desktop"), SAMPLE_DESKTOP).unwrap();
        fs::write(usr_icons.join("okilum.svg"), b"<svg/>").unwrap();
        fs::write(root.join("SOURCE_SHA"), format!("{}\n", "a".repeat(40))).unwrap();
        symlink(
            "usr/share/applications/okilum.desktop",
            root.join("okilum.desktop"),
        )
        .unwrap();
        symlink(
            "usr/share/icons/hicolor/scalable/apps/okilum.svg",
            root.join("okilum.svg"),
        )
        .unwrap();
        symlink("okilum.svg", root.join(".DirIcon")).unwrap();
        let apprun = root.join("AppRun");
        fs::write(&apprun, SAMPLE_APPRUN).unwrap();
        fs::set_permissions(&apprun, fs::Permissions::from_mode(0o755)).unwrap();
        let bin = usr_bin.join("okilum");
        fs::write(&bin, b"\x7fELFokilum-test-binary").unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        set_dir_mtime_ago(&usr_bin, age);
        set_dir_mtime_ago(&usr_apps, age);
        set_dir_mtime_ago(&root, age);
        root
    }

    fn valid_name(suffix: &str) -> String {
        format!("appimage_extracted_{}_{}_{suffix}", my_uid(), SAMPLE_DIGEST)
    }

    #[test]
    fn removes_stale_dead_okilum_extraction_per_user_form_only() {
        let dir = tempfile::tempdir().unwrap();
        let proc_dir = tempfile::tempdir().unwrap();
        let patched =
            create_okilum_extraction(dir.path(), &valid_name("Ab12Cd"), Duration::from_secs(3600));
        let legacy = create_okilum_extraction(
            dir.path(),
            &format!("appimage_extracted_{SAMPLE_DIGEST}"),
            Duration::from_secs(3600),
        );

        let removed = cleanup_in_as_uid(
            dir.path(),
            proc_dir.path(),
            my_uid(),
            SystemTime::now(),
            DEFAULT_MIN_AGE,
        );
        assert_eq!(
            removed, 1,
            "only the per-user random-suffix extraction form may be removed"
        );
        assert!(!patched.exists());
        assert!(
            legacy.is_dir(),
            "legacy content-only appimage_extracted_<32-hex> folder must be kept"
        );
    }

    #[test]
    fn keeps_non_matching_names() {
        let dir = tempfile::tempdir().unwrap();
        let proc_dir = tempfile::tempdir().unwrap();
        let age = Duration::from_secs(3600);
        let control = create_okilum_extraction(dir.path(), &valid_name("Ctrl01"), age);

        let other_uid = my_uid().wrapping_add(1);
        let bad_names = [
            "appimage_extracted_foo".to_string(),
            format!("appimage_extracted_{SAMPLE_DIGEST}"),
            format!("appimage_extracted_{other_uid}_{SAMPLE_DIGEST}_Ab12Cd"),
            format!("appimage_extracted_{SAMPLE_DIGEST}_extra"),
            format!("prefix_appimage_extracted_{SAMPLE_DIGEST}"),
            "appimage_extracted_shorthex".to_string(),
            format!("appimage_extracted_{}_{SAMPLE_DIGEST}_toolong7", my_uid()),
        ];
        let kept: Vec<_> = bad_names
            .iter()
            .map(|n| create_okilum_extraction(dir.path(), n, age))
            .collect();

        let removed = cleanup_in_as_uid(
            dir.path(),
            proc_dir.path(),
            my_uid(),
            SystemTime::now(),
            DEFAULT_MIN_AGE,
        );
        assert_eq!(
            removed, 1,
            "only the valid positive-control extraction may be removed"
        );
        assert!(!control.exists());
        for path in kept {
            assert!(
                path.is_dir(),
                "non-matching name must be kept: {}",
                path.display()
            );
        }
    }

    #[test]
    fn keeps_symlink_directory_and_never_follows_internal_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let proc_dir = tempfile::tempdir().unwrap();
        let age = Duration::from_secs(3600);

        // 1. Top-level symlink pointing to an outside Okilum-looking directory: must be kept.
        let outside_target = create_okilum_extraction(outside.path(), "real-target", age);
        let top_symlink = dir.path().join(valid_name("SymTop"));
        symlink(&outside_target, &top_symlink).unwrap();

        // 2. Removable extraction containing a symlink to an outside folder:
        //    extraction is removed, symlink is unlinked, outside folder & sentinel stay intact.
        let outside_victim = outside.path().join("do-not-delete");
        fs::create_dir(&outside_victim).unwrap();
        let sentinel = outside_victim.join("keep.txt");
        fs::write(&sentinel, b"precious").unwrap();
        let removable = create_okilum_extraction(dir.path(), &valid_name("RmSafe"), age);
        symlink(&outside_victim, removable.join("escape-link")).unwrap();
        set_dir_mtime_ago(&removable, age);

        let removed = cleanup_in_as_uid(
            dir.path(),
            proc_dir.path(),
            my_uid(),
            SystemTime::now(),
            DEFAULT_MIN_AGE,
        );
        assert_eq!(removed, 1);
        assert!(!removable.exists(), "safe extraction must be removed");
        assert!(
            fs::symlink_metadata(&top_symlink)
                .unwrap()
                .file_type()
                .is_symlink(),
            "top-level symlink must not be removed"
        );
        assert!(
            outside_target.is_dir()
                && outside_target
                    .join("usr/share/applications/okilum.desktop")
                    .is_file(),
            "top-level symlink target and its contents must stay intact"
        );
        assert_eq!(
            fs::read(&sentinel).unwrap(),
            b"precious",
            "internal symlink target must never be traversed or deleted"
        );
    }

    #[test]
    fn keeps_folder_owned_by_different_user() {
        let dir = tempfile::tempdir().unwrap();
        let proc_dir = tempfile::tempdir().unwrap();
        let age = Duration::from_secs(3600);

        // Positive control for our own uid.
        let control = create_okilum_extraction(dir.path(), &valid_name("Own001"), age);
        let removed_own = cleanup_in_as_uid(
            dir.path(),
            proc_dir.path(),
            my_uid(),
            SystemTime::now(),
            DEFAULT_MIN_AGE,
        );
        assert_eq!(removed_own, 1);
        assert!(!control.exists());

        // Now ask cleanup to act as a different uid on a directory owned by my_uid(): must keep.
        let other_uid = my_uid().wrapping_add(1);
        let foreign = create_okilum_extraction(
            dir.path(),
            &format!("appimage_extracted_{other_uid}_{SAMPLE_DIGEST}_For001"),
            age,
        );
        let removed_other = cleanup_in_as_uid(
            dir.path(),
            proc_dir.path(),
            other_uid,
            SystemTime::now(),
            DEFAULT_MIN_AGE,
        );
        assert_eq!(
            removed_other, 0,
            "directory owned by another user must never be removed"
        );
        assert!(foreign.is_dir());
    }

    #[test]
    fn keeps_non_okilum_appimage_and_symlinked_proof_files() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let proc_dir = tempfile::tempdir().unwrap();
        let age = Duration::from_secs(3600);
        let control = create_okilum_extraction(dir.path(), &valid_name("Okil01"), age);

        // Other AppImage (different desktop file).
        let other_app = create_okilum_extraction(dir.path(), &valid_name("Other1"), age);
        fs::write(
            other_app.join("usr/share/applications/okilum.desktop"),
            "[Desktop Entry]\nName=OtherApp\nExec=other\n",
        )
        .unwrap();
        set_dir_mtime_ago(&other_app, age);

        // Missing usr/share/applications/okilum.desktop, even if root okilum.desktop
        // symlink points to an outside Okilum desktop file (must not follow symlink).
        let outside_desktop = outside.path().join("okilum.desktop");
        fs::write(&outside_desktop, SAMPLE_DESKTOP).unwrap();
        let no_desktop = create_okilum_extraction(dir.path(), &valid_name("NoDsk1"), age);
        fs::remove_file(no_desktop.join("usr/share/applications/okilum.desktop")).unwrap();
        fs::remove_file(no_desktop.join("okilum.desktop")).unwrap();
        symlink(&outside_desktop, no_desktop.join("okilum.desktop")).unwrap();
        set_dir_mtime_ago(&no_desktop, age);

        // usr/share/applications/okilum.desktop itself is a symlink to outside.
        let sym_desktop = create_okilum_extraction(dir.path(), &valid_name("SymDsk"), age);
        fs::remove_file(sym_desktop.join("usr/share/applications/okilum.desktop")).unwrap();
        symlink(
            &outside_desktop,
            sym_desktop.join("usr/share/applications/okilum.desktop"),
        )
        .unwrap();
        set_dir_mtime_ago(&sym_desktop, age);

        // AppRun doesn't reference usr/bin/okilum.
        let bad_apprun = create_okilum_extraction(dir.path(), &valid_name("BadRun"), age);
        fs::write(bad_apprun.join("AppRun"), "#!/bin/sh\nexec /bin/true\n").unwrap();
        set_dir_mtime_ago(&bad_apprun, age);

        // usr/bin/okilum is a symlink to an outside file.
        let sym_bin = create_okilum_extraction(dir.path(), &valid_name("SymBin"), age);
        let real_bin = outside.path().join("okilum");
        fs::write(&real_bin, b"\x7fELFfake").unwrap();
        fs::set_permissions(&real_bin, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_file(sym_bin.join("usr/bin/okilum")).unwrap();
        symlink(&real_bin, sym_bin.join("usr/bin/okilum")).unwrap();
        set_dir_mtime_ago(&sym_bin.join("usr/bin"), age);
        set_dir_mtime_ago(&sym_bin, age);

        let removed = cleanup_in_as_uid(
            dir.path(),
            proc_dir.path(),
            my_uid(),
            SystemTime::now(),
            DEFAULT_MIN_AGE,
        );
        assert_eq!(removed, 1, "only genuine Okilum extraction may be removed");
        assert!(!control.exists());
        assert!(outside_desktop.is_file());
        for kept in [other_app, no_desktop, sym_desktop, bad_apprun, sym_bin] {
            assert!(
                kept.is_dir(),
                "unproven folder must be kept: {}",
                kept.display()
            );
        }
    }

    #[test]
    fn keeps_brand_new_and_future_mtime_extractions() {
        let dir = tempfile::tempdir().unwrap();
        let proc_dir = tempfile::tempdir().unwrap();
        let control =
            create_okilum_extraction(dir.path(), &valid_name("Old001"), Duration::from_secs(3600));
        let fresh =
            create_okilum_extraction(dir.path(), &valid_name("New001"), Duration::from_secs(30));
        let future =
            create_okilum_extraction(dir.path(), &valid_name("Fut001"), Duration::from_secs(0));
        set_dir_mtime_future(&future, Duration::from_secs(600));

        let removed = cleanup_in_as_uid(
            dir.path(),
            proc_dir.path(),
            my_uid(),
            SystemTime::now(),
            DEFAULT_MIN_AGE,
        );
        assert_eq!(removed, 1, "only old extraction may be removed");
        assert!(!control.exists());
        assert!(fresh.is_dir(), "brand new extraction must be kept");
        assert!(future.is_dir(), "future-mtime extraction must be kept");
    }

    #[test]
    fn keeps_extraction_used_by_running_process_exe_cwd_fd_or_maps() {
        let dir = tempfile::tempdir().unwrap();
        let proc_dir = tempfile::tempdir().unwrap();
        let age = Duration::from_secs(3600);

        let by_exe = create_okilum_extraction(dir.path(), &valid_name("UseExe"), age);
        let by_cwd = create_okilum_extraction(dir.path(), &valid_name("UseCwd"), age);
        let by_fd = create_okilum_extraction(dir.path(), &valid_name("UseFd1"), age);
        let by_maps = create_okilum_extraction(dir.path(), &valid_name("UseMap"), age);
        let unused = create_okilum_extraction(dir.path(), &valid_name("Dead01"), age);

        let make_pid = |pid: &str| {
            let p = proc_dir.path().join(pid);
            fs::create_dir_all(p.join("fd")).unwrap();
            fs::write(p.join("maps"), "").unwrap();
            p
        };

        // PID 101: executable inside by_exe
        let p101 = make_pid("101");
        symlink(by_exe.join("usr/bin/okilum"), p101.join("exe")).unwrap();
        symlink("/", p101.join("cwd")).unwrap();

        // PID 102: cwd inside by_cwd
        let p102 = make_pid("102");
        symlink("/usr/bin/true", p102.join("exe")).unwrap();
        symlink(&by_cwd, p102.join("cwd")).unwrap();

        // PID 103: open fd inside by_fd
        let p103 = make_pid("103");
        symlink("/usr/bin/true", p103.join("exe")).unwrap();
        symlink("/", p103.join("cwd")).unwrap();
        symlink(by_fd.join("okilum.desktop"), p103.join("fd/7")).unwrap();

        // PID 104: mapped library inside by_maps (with " (deleted)" suffix too)
        let p104 = make_pid("104");
        symlink("/usr/bin/true", p104.join("exe")).unwrap();
        symlink("/", p104.join("cwd")).unwrap();
        fs::write(
            p104.join("maps"),
            format!(
                "7f000000-7f001000 r-xp 00000000 00:1a 12345 {}/usr/lib/libfoo.so (deleted)\n",
                by_maps.display()
            ),
        )
        .unwrap();

        let removed = cleanup_in_as_uid(
            dir.path(),
            proc_dir.path(),
            my_uid(),
            SystemTime::now(),
            DEFAULT_MIN_AGE,
        );
        assert_eq!(
            removed, 1,
            "only the unreferenced dead extraction may be removed"
        );
        assert!(!unused.exists());
        assert!(by_exe.is_dir(), "in-use via exe must be kept");
        assert!(by_cwd.is_dir(), "in-use via cwd must be kept");
        assert!(by_fd.is_dir(), "in-use via open fd must be kept");
        assert!(by_maps.is_dir(), "in-use via mapped library must be kept");
    }

    #[test]
    fn keeps_all_when_proc_unreadable_or_missing() {
        let dir = tempfile::tempdir().unwrap();
        let proc_dir = tempfile::tempdir().unwrap();
        let age = Duration::from_secs(3600);
        let control = create_okilum_extraction(dir.path(), &valid_name("PrCtrl"), age);
        let candidate = create_okilum_extraction(dir.path(), &valid_name("PrKeep"), age);

        // With unreadable/missing /proc, nothing may be deleted.
        let missing_proc = dir.path().join("no-such-proc");
        assert_eq!(
            cleanup_in_as_uid(
                dir.path(),
                &missing_proc,
                my_uid(),
                SystemTime::now(),
                DEFAULT_MIN_AGE
            ),
            0
        );
        assert!(control.is_dir());
        assert!(candidate.is_dir());

        // Positive control: with readable /proc, both stale extractions are removed.
        assert_eq!(
            cleanup_in_as_uid(
                dir.path(),
                proc_dir.path(),
                my_uid(),
                SystemTime::now(),
                DEFAULT_MIN_AGE
            ),
            2
        );
        assert!(!control.exists());
        assert!(!candidate.exists());
    }

    #[test]
    fn keeps_extraction_with_foreign_owned_file_inside() {
        let dir = tempfile::tempdir().unwrap();
        let proc_dir = tempfile::tempdir().unwrap();
        let age = Duration::from_secs(3600);

        let with_foreign = create_okilum_extraction(dir.path(), &valid_name("ForIn1"), age);
        let share_dir = with_foreign.join("usr/share");
        fs::create_dir_all(&share_dir).unwrap();
        let foreign_leaf = share_dir.join("foreign-leaf.txt");
        fs::write(&foreign_leaf, b"owned by another user").unwrap();
        set_dir_mtime_ago(&share_dir, age);
        set_dir_mtime_ago(&with_foreign, age);

        let clean_sibling = create_okilum_extraction(dir.path(), &valid_name("Clean1"), age);

        FOREIGN_LEAF_SEAM.with(|s| *s.borrow_mut() = Some(c"foreign-leaf.txt".to_owned()));
        let removed = cleanup_in_as_uid_with_mountinfo(
            dir.path(),
            proc_dir.path(),
            Path::new("/proc/self/mountinfo"),
            my_uid(),
            SystemTime::now(),
            DEFAULT_MIN_AGE,
        );
        FOREIGN_LEAF_SEAM.with(|s| *s.borrow_mut() = None);

        assert_eq!(removed, 1, "clean sibling must be removed");
        assert!(!clean_sibling.exists());
        assert!(
            with_foreign.is_dir()
                && with_foreign
                    .join("usr/share/applications/okilum.desktop")
                    .is_file()
                && with_foreign.join("AppRun").is_file()
                && foreign_leaf.is_file(),
            "candidate with a foreign-owned leaf must be kept completely intact (nothing partially deleted)"
        );
    }

    #[test]
    fn keeps_extraction_with_mount_point_under_candidate_and_unescapes_mountinfo() {
        let dir = tempfile::tempdir().unwrap();
        let proc_dir = tempfile::tempdir().unwrap();
        let age = Duration::from_secs(3600);

        let with_bind_under = create_okilum_extraction(dir.path(), &valid_name("MntSub"), age);
        let bind_dir = with_bind_under.join("usr/share/bind dir");
        fs::create_dir_all(&bind_dir).unwrap();
        set_dir_mtime_ago(&with_bind_under, age);

        let with_mount_at = create_okilum_extraction(dir.path(), &valid_name("MntTop"), age);
        let unmounted = create_okilum_extraction(dir.path(), &valid_name("MntClr"), age);

        let escaped_bind = bind_dir.to_str().unwrap().replace(' ', r"\040");
        let mountinfo_file = dir.path().join("mountinfo");
        fs::write(
            &mountinfo_file,
            format!(
                "22 1 8:1 / / rw,relatime - ext4 /dev/sda1 rw\n\
                 99 22 8:1 /var/src {escaped_bind} rw,relatime - ext4 /dev/sda1 rw\n\
                 100 22 8:1 /var/src2 {} rw,relatime - ext4 /dev/sda1 rw\n",
                with_mount_at.display()
            ),
        )
        .unwrap();

        let removed = cleanup_in_as_uid_with_mountinfo(
            dir.path(),
            proc_dir.path(),
            &mountinfo_file,
            my_uid(),
            SystemTime::now(),
            DEFAULT_MIN_AGE,
        );
        assert_eq!(removed, 1, "only the unmounted candidate may be removed");
        assert!(!unmounted.exists());
        assert!(
            with_bind_under.is_dir()
                && with_bind_under
                    .join("usr/share/applications/okilum.desktop")
                    .is_file(),
            "candidate with a bind mount under it must be kept intact"
        );
        assert!(
            with_mount_at.is_dir()
                && with_mount_at
                    .join("usr/share/applications/okilum.desktop")
                    .is_file(),
            "candidate that is itself a mount point must be kept intact"
        );

        // Unreadable/missing mountinfo -> fail closed (keep everything).
        let unmounted2 = create_okilum_extraction(dir.path(), &valid_name("MntNoF"), age);
        let missing_mountinfo = dir.path().join("no-such-mountinfo");
        assert_eq!(
            cleanup_in_as_uid_with_mountinfo(
                dir.path(),
                proc_dir.path(),
                &missing_mountinfo,
                my_uid(),
                SystemTime::now(),
                DEFAULT_MIN_AGE,
            ),
            0
        );
        assert!(unmounted2.is_dir());
    }

    struct ProcEaccesGuard;

    impl ProcEaccesGuard {
        fn deny(paths: impl IntoIterator<Item = PathBuf>) -> Self {
            PROC_EACCES_SEAM.with(|seam| *seam.borrow_mut() = paths.into_iter().collect());
            Self
        }
    }

    impl Drop for ProcEaccesGuard {
        fn drop(&mut self) {
            PROC_EACCES_SEAM.with(|seam| seam.borrow_mut().clear());
        }
    }

    #[test]
    fn nondumpable_fake_proc_removes_dead_sibling_and_keeps_cmdline_match() {
        let dir = tempfile::tempdir().unwrap();
        let proc_dir = tempfile::tempdir().unwrap();
        let age = Duration::from_secs(3600);

        let named_in_cmd = create_okilum_extraction(dir.path(), &valid_name("NdKeep"), age);
        let dead_sibling = create_okilum_extraction(dir.path(), &valid_name("NdDead"), age);

        // Fake non-dumpable process (e.g. gpg-agent): fd returns EACCES via the
        // in-process seam (never mode 0o000 on disk, so a failed or killed test
        // cannot leave unreadable folders in a build slot; #4567), while cmdline
        // is readable and mentions `named_in_cmd`.
        let p201 = proc_dir.path().join("201");
        fs::create_dir_all(p201.join("fd")).unwrap();
        symlink("/usr/bin/gpg-agent", p201.join("exe")).unwrap();
        symlink("/", p201.join("cwd")).unwrap();
        fs::write(p201.join("maps"), "").unwrap();
        fs::write(
            p201.join("cmdline"),
            format!("/usr/bin/gpg-agent\0--dir={}\0", named_in_cmd.display()),
        )
        .unwrap();

        let _deny_fd = ProcEaccesGuard::deny([p201.join("fd")]);
        assert_ne!(
            fs::metadata(p201.join("fd")).unwrap().permissions().mode() & 0o700,
            0,
            "test must never leave mode 0o000 folders on disk"
        );

        let removed = cleanup_in_as_uid(
            dir.path(),
            proc_dir.path(),
            my_uid(),
            SystemTime::now(),
            DEFAULT_MIN_AGE,
        );
        assert_eq!(
            removed, 1,
            "non-dumpable process must not block dead sibling removal"
        );
        assert!(!dead_sibling.exists());
        assert!(
            named_in_cmd.is_dir(),
            "candidate named in non-dumpable process cmdline must be kept"
        );

        // If cmdline itself returns EACCES, fail closed and keep everything.
        let dead_sibling2 = create_okilum_extraction(dir.path(), &valid_name("NdFcl2"), age);
        let _deny_both = ProcEaccesGuard::deny([p201.join("fd"), p201.join("cmdline")]);
        let removed2 = cleanup_in_as_uid(
            dir.path(),
            proc_dir.path(),
            my_uid(),
            SystemTime::now(),
            DEFAULT_MIN_AGE,
        );
        assert_eq!(removed2, 0, "unreadable cmdline must fail closed");
        assert!(dead_sibling2.is_dir());
    }

    #[test]
    fn nondumpable_real_proc_child_does_not_block_cleanup_and_keeps_cmdline_match() {
        use std::process::{Command, Stdio};

        let dir = tempfile::tempdir().unwrap();
        let age = Duration::from_secs(3600);
        let named_in_cmd = create_okilum_extraction(dir.path(), &valid_name("RlKeep"), age);
        let dead_sibling = create_okilum_extraction(dir.path(), &valid_name("RlDead"), age);

        // Spawn a real child that sets PR_SET_DUMPABLE=0 (4) after exec,
        // mirroring gpg-agent/ssh-agent on a real Linux desktop.
        let mut child = Command::new("python3")
            .args([
                "-c",
                "import ctypes, time; ctypes.CDLL(None).prctl(4, 0, 0, 0, 0); time.sleep(30)",
            ])
            .arg(named_in_cmd.as_os_str())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let child_exe = PathBuf::from(format!("/proc/{}/exe", child.id()));
        // Positive control: wait until /proc/<pid>/exe returns EACCES/EPERM.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if let Err(err) = fs::read_link(&child_exe) {
                if is_permission_denied(&err) {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            fs::read_link(&child_exe).is_err_and(|e| is_permission_denied(&e)),
            "positive control: child /proc/<pid>/exe must return PermissionDenied"
        );

        let removed = cleanup_in_as_uid_with_mountinfo(
            dir.path(),
            Path::new("/proc"),
            Path::new("/proc/self/mountinfo"),
            my_uid(),
            SystemTime::now(),
            DEFAULT_MIN_AGE,
        );
        let _ = child.kill();
        let _ = child.wait();

        assert_eq!(
            removed, 1,
            "real non-dumpable child must not block dead sibling removal"
        );
        assert!(!dead_sibling.exists());
        assert!(
            named_in_cmd.is_dir(),
            "candidate named in real non-dumpable child cmdline must be kept"
        );
    }
}
