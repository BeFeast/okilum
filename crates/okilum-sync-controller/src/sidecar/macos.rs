//! SMAppService adapter for macOS 13+. No legacy LaunchAgent installation.
//! The native bridge must bind this handle to one signed installed .app and
//! verify its bundled plist/helper before reporting ownership.
use super::{
    authority::StopToken, safe_text, supervisor::ipc::Scope, xml, Binding, Platform, Registration,
};
use anyhow::{ensure, Result};
#[cfg(target_os = "macos")]
pub mod bootstrap;
#[cfg(unix)]
pub mod bundle;
#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
pub mod connect;
#[cfg(unix)]
pub mod connection;
#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
pub mod health;
#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
pub mod inventory;
#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
pub mod isolation;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod payload;
#[cfg(unix)]
pub mod preparation;
pub mod recovery;
#[cfg(unix)]
pub mod registration;
#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
pub mod relocation;
#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
pub mod replaced;
#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
mod retirement;
#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
pub use retirement::StopExitUnconfirmed;
#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
pub(crate) mod uninstall;
pub const PLIST: &str = "com.befeast.okilum.sync.plist";
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    NotRegistered,
    Enabled,
    RequiresApproval,
    NotFound,
}
pub trait SmApi {
    fn major_version(&self) -> u32;
    /// Check UID, installation identity, bundle path/signature, plist and helper.
    /// A copied/moved/changed bundle needs explicit recovery, never adoption.
    fn verify_bundle(&mut self, binding: &Binding, plist: &str) -> Result<()>;
    fn verify_payload(&mut self, binding: &Binding) -> Result<()>;
    fn status(&mut self, plist: &str) -> Result<Status>;
    fn running(&mut self, binding: &Binding) -> Result<bool>;
    fn register(&mut self, binding: &Binding, plist: &str) -> Result<()>;
    fn start_owned(&mut self, binding: &Binding) -> Result<()>;
    fn stop_owned(&mut self, binding: &Binding) -> Result<()>;
    /// Await SMAppService's unregister completion, not merely dispatch its call.
    fn unregister(&mut self, binding: &Binding, plist: &str) -> Result<()>;
    /// Live, authenticated supervisor generation, or None (see `discovery`). The
    /// default is None, which makes the controller stop natively under its own lock.
    fn supervisor_scope(&mut self, _: &Binding) -> Result<Option<Scope>> {
        Ok(None)
    }
    /// Send the journal's Stop token to the supervisor; Ok only once it reports
    /// `Stopped`. The default has no channel and refuses.
    fn stop_supervisor(&mut self, _: &Binding, _: &StopToken) -> Result<()> {
        anyhow::bail!("supervisor IPC is not wired on this port")
    }
}
pub struct SmAppService<A>(pub A);
/// Static bundle resource. Writing it at build time does not register an agent.
/// The supervisor locates owner-private Application Support state itself;
/// credentials and user-dependent state paths never enter the bundle plist.
pub fn bundled_plist(relative_supervisor: &str) -> Result<String> {
    safe_text(relative_supervisor)?;
    ensure!(
        relative_supervisor.starts_with("Contents/MacOS/")
            && !relative_supervisor
                .split('/')
                .any(|s| s == ".." || s == "." || s.is_empty()),
        "helper must be in the bundle code directory"
    );
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>Label</key><string>com.befeast.okilum.sync</string><key>BundleProgram</key><string>{}</string><key>RunAtLoad</key><true/><key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict><key>ThrottleInterval</key><integer>30</integer><key>ProcessType</key><string>Background</string></dict></plist>"#,
        xml(relative_supervisor)
    ))
}
impl<A: SmApi> SmAppService<A> {
    fn verify(&mut self, binding: &Binding) -> Result<()> {
        ensure!(
            self.0.major_version() >= 13,
            "Sync requires macOS 13 or later; Reader remains available"
        );
        safe_text(&binding.owner)?;
        ensure!(
            binding.owner.bytes().all(|b| b.is_ascii_digit()),
            "numeric owner UID required"
        );
        for path in [&binding.supervisor, &binding.state_directory] {
            safe_text(path)?;
            ensure!(
                path.starts_with('/') && !path.split('/').any(|part| part == "." || part == ".."),
                "absolute macOS path required"
            );
        }
        self.0.verify_bundle(binding, PLIST)
    }
}
impl<A: SmApi> Platform for SmAppService<A> {
    fn inspect(&mut self, binding: &Binding) -> Result<Registration> {
        self.verify(binding)?;
        Ok(match self.0.status(PLIST)? {
            Status::NotRegistered => Registration::Absent,
            Status::RequiresApproval => Registration::ApprovalRequired,
            Status::NotFound => anyhow::bail!("bundled Sync helper is unavailable"),
            Status::Enabled => {
                if self.0.running(binding)? {
                    Registration::Running
                } else {
                    Registration::Stopped
                }
            }
        })
    }
    fn verify_payload(&mut self, binding: &Binding) -> Result<()> {
        self.verify(binding)?;
        self.0.verify_payload(binding)
    }
    fn register(&mut self, binding: &Binding) -> Result<()> {
        ensure!(
            self.inspect(binding)? == Registration::Absent,
            "agent already registered"
        );
        self.0.register(binding, PLIST)
    }
    fn start(&mut self, binding: &Binding) -> Result<()> {
        ensure!(
            self.inspect(binding)? == Registration::Stopped,
            "agent is not ready to start"
        );
        self.0.start_owned(binding)
    }
    fn stop(&mut self, binding: &Binding) -> Result<()> {
        if self.inspect(binding)? != Registration::Absent {
            self.0.stop_owned(binding)?;
        }
        Ok(())
    }
    /// The bundle is verified first, then the port names the live generation.
    fn supervisor_scope(&mut self, binding: &Binding) -> Result<Option<Scope>> {
        // `inspect` verifies the bundle first. Only a registered, running agent can
        // have a supervisor to name; anything else is simply "none".
        if self.inspect(binding)? != Registration::Running {
            return Ok(None);
        }
        self.0.supervisor_scope(binding)
    }
    fn stop_supervisor(&mut self, binding: &Binding, token: &StopToken) -> Result<()> {
        ensure!(
            self.inspect(binding)? != Registration::Absent,
            "no registered agent to stop"
        );
        self.0.stop_supervisor(binding, token)
    }
    fn unregister(&mut self, binding: &Binding) -> Result<()> {
        let state = self.inspect(binding)?;
        if state == Registration::Absent {
            return Ok(());
        }
        ensure!(
            state != Registration::Running,
            "owned process must stop before unregister"
        );
        self.0.unregister(binding, PLIST)
    }
}

#[cfg(target_os = "macos")]
pub mod native;

/// One production authority root per account, independent of HOME and CLI flags.
#[cfg(target_os = "macos")]
pub fn account_state_directory() -> Result<std::path::PathBuf> {
    Ok(account_home()?.join("Library/Application Support/Okilum/Sync"))
}

/// This account's home directory from the user database, not HOME.
#[cfg(target_os = "macos")]
pub fn account_home() -> Result<std::path::PathBuf> {
    use std::{ffi::CStr, ffi::OsStr, os::unix::ffi::OsStrExt};
    let mut buffer = vec![0u8; 4096];
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    let status = unsafe {
        libc::getpwuid_r(
            libc::geteuid(),
            &mut entry,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut found,
        )
    };
    anyhow::ensure!(
        status == 0 && !found.is_null() && !entry.pw_dir.is_null(),
        "cannot determine the home directory"
    );
    let home = unsafe { CStr::from_ptr(entry.pw_dir) };
    Ok(std::path::PathBuf::from(OsStr::from_bytes(home.to_bytes())))
}

/// Normal launches always use the account root. Only explicit native QA launch
/// selection can redirect the complete Sync control plane.
#[cfg(target_os = "macos")]
pub fn active_state_directory() -> Result<std::path::PathBuf> {
    match isolation::selected()? {
        Some(profile) => Ok(profile.state()),
        None => account_state_directory(),
    }
}
