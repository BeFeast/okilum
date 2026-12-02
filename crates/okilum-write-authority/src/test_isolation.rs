//! Per-process isolation of the account-wide writer state for test binaries.
//!
//! `account_directory()` is one account-wide location by design, so any test
//! that opens an editor or writes a note registers a vault in the *real*
//! per-user state directory. On pool hosts that leaked about 13,000 entries
//! (#3271); every admission scans all of them under one lock, so unrelated
//! timing tests went from milliseconds past their budget.
//!
//! The `test-isolation` feature, enabled only through `[dev-dependencies]`,
//! installs a constructor that runs before `main` of every test binary linking
//! this crate. It gives the process a private root and points the account state
//! variable and the temp directory into it. The root is deleted when the process
//! exits, so no test state and no stray temp directory outlives the run (#3271).
//! Child processes inherit the root and share it instead of making their own.
//! Release builds never enable the feature.
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

/// Names the private root; set by the first process, inherited by its children.
pub const ROOT_VARIABLE: &str = "OKILUM_TEST_ISOLATION_ROOT";

static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Whether this process (or the test process that spawned it) is isolated.
pub fn active() -> bool {
    ensure_linked();
    ACTIVE.load(Ordering::SeqCst)
}

/// Called from `account_directory`: it keeps this module, and the constructor in
/// it, in every binary that can reach the account state.
pub(crate) fn ensure_linked() {
    std::hint::black_box(&ACTIVE);
}

/// The environment variable `account_directory` reads on Unix platforms.
/// Windows keeps `LOCALAPPDATA` intact for scheduled-task and NTFS fixtures
/// and routes `account_directory()` through [`state_directory`] directly.
#[cfg(not(windows))]
fn state_variable() -> &'static str {
    if cfg!(target_os = "macos") {
        "HOME"
    } else {
        "XDG_STATE_HOME"
    }
}

#[ctor::ctor(unsafe)]
fn isolate_test_process() {
    if std::env::var_os(ROOT_VARIABLE).is_some() {
        ACTIVE.store(true, Ordering::SeqCst);
        return;
    }
    // A short name: sockets created under a temp directory have a path limit.
    let root = std::env::temp_dir().join(format!("ok-t{}", std::process::id()));
    // A stale root can only belong to an earlier process that had this pid.
    let _ = remove_tree(&root);
    create_private(&root)
        .unwrap_or_else(|error| panic!("test isolation root {}: {error}", root.display()));
    let state = root.join("state");
    create_private(&state)
        .unwrap_or_else(|error| panic!("test isolation state {}: {error}", state.display()));
    std::env::set_var(ROOT_VARIABLE, &root);
    #[cfg(not(windows))]
    std::env::set_var(state_variable(), &state);
    std::env::set_var("TMPDIR", &root);
    if cfg!(windows) {
        std::env::set_var("TEMP", &root);
        std::env::set_var("TMP", &root);
    }
    #[cfg(unix)]
    unix::remove_at_exit(root);
    ACTIVE.store(true, Ordering::SeqCst);
}

fn create_private(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        windows::create_private(path)
    }
    #[cfg(not(windows))]
    {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(path)
    }
}

/// Some tests leave read-only directories behind; make them removable first.
fn remove_tree(root: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    unix::make_writable(root);
    #[cfg(windows)]
    windows::make_writable(root);
    match fs::symlink_metadata(root) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(root),
        Ok(_) => fs::remove_file(root),
        Err(_) => Ok(()),
    }
}

#[cfg(windows)]
mod windows {
    use std::{
        ffi::OsStr,
        fs, io,
        os::windows::ffi::OsStrExt,
        path::{Component, Path, PathBuf, Prefix},
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, LocalFree, HANDLE},
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            },
            GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
            TOKEN_USER,
        },
        Storage::FileSystem::CreateDirectoryW,
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    pub(super) struct OwnedHandle(pub(super) HANDLE);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    pub(super) struct SecurityDescriptor(pub(super) PSECURITY_DESCRIPTOR);
    impl Drop for SecurityDescriptor {
        fn drop(&mut self) {
            unsafe {
                LocalFree(self.0);
            }
        }
    }

    pub(super) fn wide(text: &OsStr) -> io::Result<Vec<u16>> {
        let mut encoded: Vec<u16> = text.encode_wide().collect();
        if encoded.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path contains NUL",
            ));
        }
        encoded.push(0);
        Ok(encoded)
    }

    fn verbatim_if_long(path: &Path) -> io::Result<PathBuf> {
        let absolute = std::path::absolute(path)?;
        if absolute.as_os_str().encode_wide().count() < 248 {
            return Ok(absolute);
        }
        if let Some(Component::Prefix(prefix)) = absolute.components().next() {
            if matches!(prefix.kind(), Prefix::Disk(_)) {
                return Ok(PathBuf::from(format!(r"\\?\{}", absolute.display())));
            }
        }
        Ok(absolute)
    }

    pub(super) fn current_user_sid_string() -> io::Result<String> {
        let mut raw: HANDLE = std::ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle(raw);
        let mut size = 0;
        unsafe {
            GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut size);
        }
        if size == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0usize; (size as usize).div_ceil(std::mem::size_of::<usize>())];
        if unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                size,
                &mut size,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let user_sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        let mut sid_text: *mut u16 = std::ptr::null_mut();
        if unsafe { ConvertSidToStringSidW(user_sid, &mut sid_text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let text = unsafe {
            let mut len = 0;
            while *sid_text.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(sid_text, len);
            let converted = String::from_utf16(slice)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error));
            LocalFree(sid_text.cast());
            converted?
        };
        Ok(text)
    }

    pub(super) fn parse_sddl(sddl: &str) -> io::Result<SecurityDescriptor> {
        let wide_sddl = wide(OsStr::new(sddl))?;
        let mut raw: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide_sddl.as_ptr(),
                1,
                &mut raw,
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(SecurityDescriptor(raw))
    }

    /// Match a real per-user `%LOCALAPPDATA%` / `%TEMP%` DACL: grant the token's
    /// explicit user SID, Administrators and SYSTEM inheritable full control,
    /// protected from whatever ACL the runner's scratch volume has (for example
    /// freshly formatted ReFS or `D:\a\_temp` where only Administrators can write).
    /// Otherwise elevated tests populate `local-writers-v1` without a user-SID
    /// grant and later restricted-token tests (`owner.rs`) get `Access is denied`.
    pub(super) fn create_private(path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let sid = current_user_sid_string()?;
        let sddl = format!("O:{sid}D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)");
        let descriptor = parse_sddl(&sddl)?;
        let attrs = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: 0,
        };
        let target = verbatim_if_long(path)?;
        let wide_path = wide(target.as_os_str())?;
        if unsafe { CreateDirectoryW(wide_path.as_ptr(), &attrs) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[allow(
        clippy::permissions_set_readonly_false,
        reason = "Windows-only FILE_ATTRIBUTE_READONLY clear before recursive removal"
    )]
    pub(super) fn make_writable(path: &Path) {
        let Ok(meta) = fs::symlink_metadata(path) else {
            return;
        };
        let mut permissions = meta.permissions();
        if permissions.readonly() {
            permissions.set_readonly(false);
            let _ = fs::set_permissions(path, permissions);
        }
        if meta.is_dir() {
            if let Ok(entries) = fs::read_dir(path) {
                for entry in entries.flatten() {
                    make_writable(&entry.path());
                }
            }
        }
    }
}

#[cfg(unix)]
mod unix {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        sync::OnceLock,
    };

    static ROOT: OnceLock<(u32, PathBuf)> = OnceLock::new();

    extern "C" {
        fn atexit(callback: extern "C" fn()) -> i32;
    }

    extern "C" fn cleanup() {
        // A forked copy of this process must not delete its parent's root.
        if let Some((pid, root)) = ROOT.get() {
            if *pid == std::process::id() {
                let _ = super::remove_tree(root);
            }
        }
    }

    pub(super) fn remove_at_exit(root: PathBuf) {
        if ROOT.set((std::process::id(), root)).is_ok() {
            // Failure only means the root is left for the pool's own cleanup.
            let _ = unsafe { atexit(cleanup) };
        }
    }

    pub(super) fn make_writable(dir: &Path) {
        let Ok(meta) = fs::symlink_metadata(dir) else {
            return;
        };
        if !meta.is_dir() {
            return;
        }
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                make_writable(&entry.path());
            }
        }
    }
}

/// The private root of this test process, when isolated.
pub fn root() -> Option<PathBuf> {
    std::env::var_os(ROOT_VARIABLE).map(PathBuf::from)
}

#[cfg(windows)]
pub(crate) fn state_directory() -> Option<PathBuf> {
    root().map(|root| root.join("state"))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::{account_directory, Authority};

    #[test]
    fn test_process_never_touches_the_real_writer_state() {
        assert!(active(), "the constructor did not run in this test binary");
        let root = root().unwrap();
        let account = account_directory().unwrap();
        assert!(
            account.starts_with(&root),
            "{} is outside the test root {}",
            account.display(),
            root.display()
        );
        assert!(std::env::temp_dir().starts_with(&root));
        // The real directory is what an un-isolated process would have used.
        let real = std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join(".local/state/okilum/local-writers-v1"));
        let count = |dir: &Option<PathBuf>| {
            dir.as_ref()
                .and_then(|dir| fs::read_dir(dir).ok())
                .map_or(0, Iterator::count)
        };
        let before = count(&real);
        let vault = tempfile::tempdir().unwrap();
        Authority::for_root(vault.path()).unwrap();
        assert_eq!(count(&real), before, "a test leaked into the real state");
        assert!(account.read_dir().unwrap().count() > 0);
    }

    #[test]
    fn exiting_process_removes_its_root_and_every_temp_directory_in_it() {
        const CHILD: &str = "OKILUM_TEST_ISOLATION_CHILD";
        if std::env::var_os(CHILD).is_some() {
            // A leaked directory, as the shell tests used to leave behind.
            std::mem::forget(tempfile::tempdir().unwrap());
            let leaked = tempfile::tempdir().unwrap().keep();
            println!("ISOLATION-ROOT {}", root().unwrap().display());
            println!("ISOLATION-LEAK {}", leaked.display());
            return;
        }
        let scratch = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "test_isolation::tests::exiting_process_removes_its_root_and_every_temp_directory_in_it",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .env_remove(ROOT_VARIABLE)
            .env("TMPDIR", scratch.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{stdout}");
        let path = |tag: &str| {
            // libtest prints its own `test name ... ` prefix on the same line.
            let line = stdout
                .lines()
                .find_map(|line| line.split_once(tag).map(|(_, path)| path));
            PathBuf::from(
                line.unwrap_or_else(|| panic!("no {tag} in {stdout}"))
                    .trim(),
            )
        };
        let (root, leak) = (path("ISOLATION-ROOT "), path("ISOLATION-LEAK "));
        assert!(root.starts_with(scratch.path()), "{}", root.display());
        assert!(leak.starts_with(&root), "{}", leak.display());
        assert!(!root.exists() && !leak.exists());
        assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 0);
    }

    #[test]
    fn root_is_removed_with_read_only_directories_inside() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("tree");
        let locked = root.join("a/locked");
        fs::create_dir_all(&locked).unwrap();
        fs::write(locked.join("file"), "x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
        }
        remove_tree(&root).unwrap();
        assert!(!root.exists());
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::{windows::*, *};
    use crate::{account_directory, Authority};
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, ERROR_INVALID_OWNER, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
        },
        Security::{
            CreateRestrictedToken, CreateWellKnownSid, GetTokenInformation,
            ImpersonateLoggedOnUser, RevertToSelf, SetTokenInformation, TokenOwner, TokenUser,
            WinBuiltinAdministratorsSid, DISABLE_MAX_PRIVILEGE, SECURITY_ATTRIBUTES,
            SID_AND_ATTRIBUTES, TOKEN_ALL_ACCESS, TOKEN_OWNER, TOKEN_USER,
        },
        Storage::FileSystem::{CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    struct Impersonation;
    impl Drop for Impersonation {
        fn drop(&mut self) {
            if unsafe { RevertToSelf() } == 0 {
                std::process::abort();
            }
        }
    }

    #[test]
    fn windows_isolated_state_and_temp_remain_writable_under_restricted_token() {
        assert!(active(), "the constructor did not run in this test binary");
        let isolated_root = root().unwrap();
        let account = account_directory().unwrap();
        assert!(account.starts_with(&isolated_root));
        assert!(std::env::temp_dir().starts_with(&isolated_root));

        // Populate `local-writers-v1` and `registry.lock` under the ambient
        // (elevated on CI) token before impersonating a restricted user token.
        let before_vault = tempfile::tempdir().unwrap();
        Authority::for_root(before_vault.path()).unwrap();

        let mut raw_token = std::ptr::null_mut();
        assert_ne!(
            unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut raw_token) },
            0
        );
        let token = OwnedHandle(raw_token);
        let mut size = 0;
        unsafe {
            GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut size);
        }
        assert!(size > 0);
        let mut buffer = vec![0usize; (size as usize).div_ceil(std::mem::size_of::<usize>())];
        assert_ne!(
            unsafe {
                GetTokenInformation(
                    token.0,
                    TokenUser,
                    buffer.as_mut_ptr().cast(),
                    size,
                    &mut size,
                )
            },
            0
        );
        let user_sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        let sid = current_user_sid_string().unwrap();

        let mut admin = [0usize; 16];
        let mut admin_size = std::mem::size_of_val(&admin) as u32;
        assert_ne!(
            unsafe {
                CreateWellKnownSid(
                    WinBuiltinAdministratorsSid,
                    std::ptr::null_mut(),
                    admin.as_mut_ptr().cast(),
                    &mut admin_size,
                )
            },
            0
        );
        let disabled = SID_AND_ATTRIBUTES {
            Sid: admin.as_mut_ptr().cast(),
            Attributes: 0,
        };
        let mut restricted = std::ptr::null_mut();
        assert_ne!(
            unsafe {
                CreateRestrictedToken(
                    token.0,
                    DISABLE_MAX_PRIVILEGE,
                    1,
                    &disabled,
                    0,
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    &mut restricted,
                )
            },
            0
        );
        let limited = OwnedHandle(restricted);
        let owner = TOKEN_OWNER { Owner: user_sid };
        assert_ne!(
            unsafe {
                SetTokenInformation(
                    limited.0,
                    TokenOwner,
                    (&owner as *const TOKEN_OWNER).cast(),
                    std::mem::size_of::<TOKEN_OWNER>() as u32,
                )
            },
            0
        );

        let after_vault = {
            assert_ne!(unsafe { ImpersonateLoggedOnUser(limited.0) }, 0);
            let _impersonation = Impersonation;

            // Negative control: Administrators ownership must be refused.
            let probe = before_vault.path().join("owner-negative-control");
            let probe_sd = parse_sddl(&format!("O:BAD:P(A;;FA;;;{sid})")).unwrap();
            let attrs = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: probe_sd.0,
                bInheritHandle: 0,
            };
            let wide_probe = wide(probe.as_os_str()).unwrap();
            let raw_file = unsafe {
                CreateFileW(
                    wide_probe.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_READ,
                    &attrs,
                    CREATE_NEW,
                    FILE_ATTRIBUTE_NORMAL,
                    std::ptr::null_mut(),
                )
            };
            let error = std::io::Error::last_os_error();
            if raw_file != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(raw_file);
                }
            }
            assert_eq!(raw_file, INVALID_HANDLE_VALUE);
            assert_eq!(error.raw_os_error(), Some(ERROR_INVALID_OWNER as i32));

            let _existing_op = Authority::for_root(before_vault.path())
                .unwrap()
                .operation()
                .unwrap();
            let after_vault = tempfile::tempdir().unwrap();
            let _new_op = Authority::for_root(after_vault.path())
                .unwrap()
                .operation()
                .unwrap();
            after_vault
        };

        let _ambient_op = Authority::for_root(after_vault.path())
            .unwrap()
            .operation()
            .unwrap();
    }

    #[test]
    fn windows_root_is_removed_with_read_only_files_inside() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("tree");
        let nested = root.join("a\\locked");
        fs::create_dir_all(&nested).unwrap();
        let file = nested.join("file");
        fs::write(&file, "x").unwrap();
        let mut permissions = fs::metadata(&file).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&file, permissions).unwrap();
        remove_tree(&root).unwrap();
        assert!(!root.exists());
    }
}
