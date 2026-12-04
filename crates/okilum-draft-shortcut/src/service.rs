use anyhow::{ensure, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceStatus {
    Unavailable,
    Unregistered,
    ApprovalRequired,
    Enabled,
}

trait Service {
    fn status(&self) -> Result<ServiceStatus>;
    fn register(&self) -> Result<()>;
    fn unregister(&self) -> Result<()>;
}

fn reconcile(service: &impl Service, enabled: Option<bool>) -> Result<ServiceStatus> {
    use ServiceStatus::*;
    match (service.status()?, enabled) {
        (Unregistered, Some(true)) => {
            if let Err(error) = service.register() {
                if service.status()? != ApprovalRequired {
                    return Err(error);
                }
            }
            let status = service.status()?;
            ensure!(
                matches!(status, Enabled | ApprovalRequired),
                "Shortcut agent registration did not complete"
            );
            Ok(status)
        }
        (Enabled | ApprovalRequired, Some(false)) => {
            service.unregister()?;
            let status = service.status()?;
            ensure!(
                matches!(status, Unregistered | Unavailable),
                "Shortcut agent is still registered"
            );
            Ok(status)
        }
        (status, _) => Ok(status),
    }
}

#[cfg(target_os = "macos")]
pub use native::{agent_available, set_service};

#[cfg(target_os = "macos")]
mod native {
    use super::*;
    use anyhow::bail;
    use objc2::rc::{autoreleasepool, Retained};
    use objc2_foundation::{NSProcessInfo, NSString};
    use objc2_service_management::{SMAppService, SMAppServiceStatus};
    use std::path::Path;

    const PLIST: &str = "com.befeast.okilum.draft-shortcut.plist";

    struct Native(Retained<SMAppService>);

    impl Service for Native {
        fn status(&self) -> Result<ServiceStatus> {
            Ok(match unsafe { self.0.status() } {
                SMAppServiceStatus::NotFound => ServiceStatus::Unavailable,
                SMAppServiceStatus::NotRegistered => ServiceStatus::Unregistered,
                SMAppServiceStatus::RequiresApproval => ServiceStatus::ApprovalRequired,
                SMAppServiceStatus::Enabled => ServiceStatus::Enabled,
                _ => bail!("Unknown macOS shortcut agent status"),
            })
        }

        fn register(&self) -> Result<()> {
            unsafe { self.0.registerAndReturnError() }
                .map_err(|error| anyhow::anyhow!("Could not register the shortcut agent: {error}"))
        }

        fn unregister(&self) -> Result<()> {
            unsafe { self.0.unregisterAndReturnError() }.map_err(|error| {
                anyhow::anyhow!("Could not unregister the shortcut agent: {error}")
            })
        }
    }

    pub fn agent_available() -> bool {
        NSProcessInfo::processInfo()
            .operatingSystemVersion()
            .majorVersion
            >= 13
            && std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent()?.parent().map(Path::to_path_buf))
                .is_some_and(|contents| contents.join("Library/LaunchAgents").join(PLIST).is_file())
    }

    pub fn set_service(enabled: Option<bool>) -> Result<ServiceStatus> {
        autoreleasepool(|_| {
            if !agent_available() {
                return Ok(ServiceStatus::Unavailable);
            }
            // The fixed plist name is resolved by ServiceManagement in this app's bundle.
            let service =
                unsafe { SMAppService::agentServiceWithPlistName(&NSString::from_str(PLIST)) };
            reconcile(&Native(service), enabled)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{ServiceStatus::*, *};
    use std::cell::Cell;

    struct Fake {
        status: Cell<ServiceStatus>,
        register_as: ServiceStatus,
        registrations: Cell<u8>,
        removals: Cell<u8>,
    }

    impl Service for Fake {
        fn status(&self) -> Result<ServiceStatus> {
            Ok(self.status.get())
        }

        fn register(&self) -> Result<()> {
            self.registrations.set(self.registrations.get() + 1);
            self.status.set(self.register_as);
            ensure!(self.register_as != ApprovalRequired, "Approval required");
            Ok(())
        }

        fn unregister(&self) -> Result<()> {
            self.removals.set(self.removals.get() + 1);
            self.status.set(Unregistered);
            Ok(())
        }
    }

    #[test]
    fn unavailable_service_never_dispatches() {
        let service = Fake {
            status: Cell::new(Unavailable),
            register_as: Enabled,
            registrations: Cell::new(0),
            removals: Cell::new(0),
        };
        assert_eq!(reconcile(&service, Some(true)).unwrap(), Unavailable);
        assert_eq!(reconcile(&service, Some(false)).unwrap(), Unavailable);
        assert_eq!(service.registrations.get(), 0);
        assert_eq!(service.removals.get(), 0);
    }

    #[test]
    fn opt_in_registers_once_and_disable_removes_even_pending_service() {
        for registered in [Enabled, ApprovalRequired] {
            let service = Fake {
                status: Cell::new(Unregistered),
                register_as: registered,
                registrations: Cell::new(0),
                removals: Cell::new(0),
            };
            assert_eq!(reconcile(&service, Some(false)).unwrap(), Unregistered);
            assert_eq!(reconcile(&service, Some(true)).unwrap(), registered);
            assert_eq!(reconcile(&service, Some(true)).unwrap(), registered);
            assert_eq!(reconcile(&service, Some(false)).unwrap(), Unregistered);
            assert_eq!(reconcile(&service, Some(false)).unwrap(), Unregistered);
            assert_eq!(service.registrations.get(), 1);
            assert_eq!(service.removals.get(), 1);
        }
    }
}
