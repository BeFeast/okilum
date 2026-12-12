use anyhow::{ensure, Result};
use std::sync::atomic::{AtomicBool, Ordering};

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

/// What answered on the agent's control socket.
pub enum Agent {
    Missing,
    Current {
        active: bool,
    },
    /// An agent started from another location, for example before the user
    /// moved Okilum.app. Its launches target a path that may be gone.
    Stale,
}

/// Bounds and resumes the recovery of a missing or stale agent.
struct Recovery {
    /// Set once a recovery ran, until this bundle's agent answers again.
    restarted: AtomicBool,
    /// Set after a recovery unregistered the old job and before its
    /// registration succeeded. A failed registration leaves the service
    /// Unregistered, which a probe otherwise reports as-is; this keeps the
    /// recovery owed so a later probe finishes it.
    pending: AtomicBool,
}

impl Recovery {
    const fn new() -> Self {
        Self {
            restarted: AtomicBool::new(false),
            pending: AtomicBool::new(false),
        }
    }
}

/// The service status and, when this bundle's agent answers, whether it holds
/// the shortcut.
///
/// launchd does not restart an agent that exited successfully, for example
/// one that saw its bundle moved, so `Enabled` can mean no agent runs. A
/// missing or stale agent is replaced by registering the service again from
/// this bundle. `restarted` bounds that to once until this bundle's agent
/// answers again, so an agent that cannot start is not restarted in a loop.
/// A registration that fails after the unregister stays `pending`; later
/// probes retry only the registration, which starts no agent until it works.
///
/// `wanted` reads the saved preference. Turn off and uninstall save it before
/// they unregister, so it is checked again right before registering: a
/// recovery never brings back a service the user turned off.
fn adopt(
    service: &impl Service,
    recovery: &Recovery,
    wanted: impl Fn() -> bool,
    query: impl FnOnce() -> Result<Agent>,
    retire: impl FnOnce() -> Result<()>,
) -> Result<(ServiceStatus, Option<bool>)> {
    let status = service.status()?;
    if recovery.pending.load(Ordering::SeqCst) {
        if status != ServiceStatus::Unregistered || !wanted() {
            // Registered by another path, or turned off: nothing is owed.
            recovery.pending.store(false, Ordering::SeqCst);
        } else {
            let status = reconcile(service, Some(true))?;
            recovery.pending.store(false, Ordering::SeqCst);
            // This registration completes the recovery: its agent is still
            // starting, so the next probe must not restart it again.
            recovery.restarted.store(true, Ordering::SeqCst);
            return Ok((status, None));
        }
    }
    if status != ServiceStatus::Enabled {
        return Ok((status, None));
    }
    let agent = query()?;
    if let Agent::Current { active } = agent {
        recovery.restarted.store(false, Ordering::SeqCst);
        return Ok((status, Some(active)));
    }
    if !wanted() || recovery.restarted.swap(true, Ordering::SeqCst) {
        return Ok((status, None));
    }
    if matches!(agent, Agent::Stale) {
        // The agent may already have exited on its own; registering again
        // still replaces it.
        let _ = retire();
    }
    let restart = (|| {
        service.unregister()?;
        if !wanted() {
            return service.status();
        }
        recovery.pending.store(true, Ordering::SeqCst);
        let status = reconcile(service, Some(true))?;
        recovery.pending.store(false, Ordering::SeqCst);
        Ok(status)
    })();
    if restart.is_err() {
        // A failed ServiceManagement call restarted nothing; the next probe
        // may try again.
        recovery.restarted.store(false, Ordering::SeqCst);
    }
    Ok((restart?, None))
}

#[cfg(target_os = "macos")]
pub use native::{adopt_agent, agent_available, set_service};

#[cfg(target_os = "macos")]
mod native {
    use super::*;
    use anyhow::bail;
    use objc2::rc::{autoreleasepool, Retained};
    use objc2_foundation::{NSProcessInfo, NSString};
    use objc2_service_management::{SMAppService, SMAppServiceStatus};
    use std::{
        path::Path,
        sync::{Mutex, PoisonError},
    };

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

    fn with_service<T>(unavailable: T, run: impl FnOnce(&Native) -> Result<T>) -> Result<T> {
        // Serializes a background recovery with Turn off and uninstall, so
        // the recovery's check of the saved preference and its registration
        // cannot straddle their unregister.
        static SERVICE: Mutex<()> = Mutex::new(());
        let _serial = SERVICE.lock().unwrap_or_else(PoisonError::into_inner);
        autoreleasepool(|_| {
            if !agent_available() {
                return Ok(unavailable);
            }
            // The fixed plist name is resolved by ServiceManagement in this app's bundle.
            let service =
                unsafe { SMAppService::agentServiceWithPlistName(&NSString::from_str(PLIST)) };
            run(&Native(service))
        })
    }

    pub fn set_service(enabled: Option<bool>) -> Result<ServiceStatus> {
        with_service(ServiceStatus::Unavailable, |service| {
            reconcile(service, enabled)
        })
    }

    pub fn adopt_agent(
        wanted: impl Fn() -> bool,
        query: impl FnOnce() -> Result<Agent>,
        retire: impl FnOnce() -> Result<()>,
    ) -> Result<(ServiceStatus, Option<bool>)> {
        // One restart per app process until its agent answers.
        static RECOVERY: Recovery = Recovery::new();
        with_service((ServiceStatus::Unavailable, None), |service| {
            adopt(service, &RECOVERY, wanted, query, retire)
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{ServiceStatus::*, *};
    use std::cell::Cell;

    struct Fake {
        status: Cell<ServiceStatus>,
        register_as: ServiceStatus,
        registrations: Cell<u8>,
        removals: Cell<u8>,
        failing_removals: Cell<u8>,
        failing_registrations: Cell<u8>,
    }

    impl Service for Fake {
        fn status(&self) -> Result<ServiceStatus> {
            Ok(self.status.get())
        }

        fn register(&self) -> Result<()> {
            if self.failing_registrations.get() > 0 {
                // A transient ServiceManagement error that registered nothing.
                self.failing_registrations
                    .set(self.failing_registrations.get() - 1);
                anyhow::bail!("ServiceManagement is busy");
            }
            self.registrations.set(self.registrations.get() + 1);
            self.status.set(self.register_as);
            ensure!(self.register_as != ApprovalRequired, "Approval required");
            Ok(())
        }

        fn unregister(&self) -> Result<()> {
            if self.failing_removals.get() > 0 {
                self.failing_removals.set(self.failing_removals.get() - 1);
                anyhow::bail!("ServiceManagement is busy");
            }
            self.removals.set(self.removals.get() + 1);
            self.status.set(Unregistered);
            Ok(())
        }
    }

    fn enabled() -> Fake {
        Fake {
            status: Cell::new(Enabled),
            register_as: Enabled,
            registrations: Cell::new(0),
            removals: Cell::new(0),
            failing_removals: Cell::new(0),
            failing_registrations: Cell::new(0),
        }
    }

    #[test]
    fn stale_agent_is_retired_and_the_service_registered_again() {
        let service = enabled();
        let retired = Cell::new(false);
        let probe = adopt(
            &service,
            &Recovery::new(),
            || true,
            || Ok(Agent::Stale),
            || {
                retired.set(true);
                anyhow::bail!("agent exited before replying")
            },
        )
        .unwrap();
        assert_eq!(probe, (Enabled, None), "a stale agent never owns the key");
        assert!(retired.get());
        assert_eq!(service.removals.get(), 1);
        assert_eq!(service.registrations.get(), 1);
    }

    #[test]
    fn enabled_service_without_agent_is_registered_again_once() {
        let service = enabled();
        let restarted = Recovery::new();
        let missing = || {
            adopt(
                &service,
                &restarted,
                || true,
                || Ok(Agent::Missing),
                || unreachable!(),
            )
        };
        // The old agent exited successfully after its bundle moved.
        assert_eq!(missing().unwrap(), (Enabled, None));
        assert_eq!(service.removals.get(), 1);
        assert_eq!(service.registrations.get(), 1);
        // Still missing: no restart loop.
        assert_eq!(missing().unwrap(), (Enabled, None));
        assert_eq!(service.registrations.get(), 1);
        // Once this bundle's agent has answered, a later exit is recovered too.
        let current = adopt(
            &service,
            &restarted,
            || true,
            || Ok(Agent::Current { active: true }),
            || unreachable!(),
        )
        .unwrap();
        assert_eq!(current, (Enabled, Some(true)));
        assert_eq!(service.registrations.get(), 1);
        missing().unwrap();
        assert_eq!(service.removals.get(), 2);
        assert_eq!(service.registrations.get(), 2);
    }

    #[test]
    fn turn_off_between_unregister_and_register_keeps_the_service_off() {
        let service = enabled();
        // Turn off saves the disabled preference while the recovery's
        // unregister runs, then finds nothing left to unregister.
        let wanted = || service.removals.get() == 0;
        let probe = adopt(
            &service,
            &Recovery::new(),
            wanted,
            || Ok(Agent::Missing),
            || unreachable!(),
        )
        .unwrap();
        assert_eq!(probe, (Unregistered, None));
        assert_eq!(service.registrations.get(), 0);
        assert_eq!(reconcile(&service, Some(false)).unwrap(), Unregistered);
        assert_eq!(service.status.get(), Unregistered);
    }

    #[test]
    fn disabled_preference_never_starts_a_recovery() {
        for agent in [Agent::Missing, Agent::Stale] {
            let service = enabled();
            let probe = adopt(
                &service,
                &Recovery::new(),
                || false,
                || Ok(agent),
                || panic!("retired while disabled"),
            )
            .unwrap();
            assert_eq!(probe, (Enabled, None));
            assert_eq!(service.removals.get(), 0);
            assert_eq!(service.registrations.get(), 0);
        }
    }

    #[test]
    fn failed_unregister_does_not_spend_the_recovery() {
        let service = enabled();
        service.failing_removals.set(1);
        let restarted = Recovery::new();
        let missing = || {
            adopt(
                &service,
                &restarted,
                || true,
                || Ok(Agent::Missing),
                || unreachable!(),
            )
        };
        assert!(missing().is_err());
        assert_eq!(service.registrations.get(), 0);
        assert_eq!(missing().unwrap(), (Enabled, None));
        assert_eq!(service.removals.get(), 1);
        assert_eq!(service.registrations.get(), 1);
        assert_eq!(missing().unwrap(), (Enabled, None));
        assert_eq!(service.registrations.get(), 1, "still bounded");
    }

    /// What the next app launch does with the saved intent: Settings
    /// reconciles the service with it.
    #[cfg(unix)]
    pub(crate) fn launch_with(wanted: bool) -> (ServiceStatus, u8) {
        let service = enabled();
        service.status.set(Unregistered);
        let status = reconcile(&service, Some(wanted)).unwrap();
        (status, service.registrations.get())
    }

    #[test]
    fn transient_register_failure_after_unregister_is_finished_by_a_later_poll() {
        let service = enabled();
        let recovery = Recovery::new();
        let wanted = Cell::new(true);
        let poll = |agent: fn() -> Agent| {
            adopt(
                &service,
                &recovery,
                || wanted.get(),
                || Ok(agent()),
                || Ok(()),
            )
        };
        // The moved app's old agent exited; recovery unregisters its job,
        // then one register call fails and registers nothing.
        service.failing_registrations.set(1);
        assert!(poll(|| Agent::Missing).is_err());
        assert_eq!(service.removals.get(), 1);
        assert_eq!(service.status.get(), Unregistered);
        // The next poll finishes the registration, without another
        // unregister and without asking an agent that cannot be running.
        assert_eq!(poll(|| panic!("queried")).unwrap(), (Enabled, None));
        assert_eq!(service.registrations.get(), 1);
        assert_eq!(service.removals.get(), 1);
        // Once registered, nothing more is owed.
        assert_eq!(
            poll(|| Agent::Current { active: true }).unwrap(),
            (Enabled, Some(true))
        );
        assert_eq!(service.registrations.get(), 1);
    }

    #[test]
    fn pending_registration_respects_turn_off() {
        let service = enabled();
        let recovery = Recovery::new();
        let wanted = Cell::new(true);
        service.failing_registrations.set(1);
        let poll = || {
            adopt(
                &service,
                &recovery,
                || wanted.get(),
                || Ok(Agent::Missing),
                || Ok(()),
            )
        };
        assert!(poll().is_err());
        // Turn off saved the disabled intent before the next poll.
        wanted.set(false);
        assert_eq!(poll().unwrap(), (Unregistered, None));
        assert_eq!(service.registrations.get(), 0);
        // Turning it back on later goes through Settings, not a stale debt.
        wanted.set(true);
        assert_eq!(poll().unwrap(), (Unregistered, None));
        assert_eq!(service.registrations.get(), 0);
    }

    #[test]
    fn pending_registration_retries_while_the_error_lasts() {
        let service = enabled();
        let recovery = Recovery::new();
        service.failing_registrations.set(2);
        let poll = || {
            adopt(
                &service,
                &recovery,
                || true,
                || Ok(Agent::Missing),
                || Ok(()),
            )
        };
        assert!(poll().is_err());
        assert!(poll().is_err());
        assert_eq!(poll().unwrap(), (Enabled, None));
        assert_eq!(service.removals.get(), 1, "one unregister for one recovery");
        assert_eq!(service.registrations.get(), 1);
    }

    #[test]
    fn current_agent_is_trusted_without_reregistering() {
        let service = enabled();
        let restarted = Recovery::new();
        for active in [true, false] {
            let probe = adopt(
                &service,
                &restarted,
                || true,
                || Ok(Agent::Current { active }),
                || panic!("current agent retired"),
            )
            .unwrap();
            assert_eq!(probe, (Enabled, Some(active)));
        }
        service.status.set(ApprovalRequired);
        let pending = adopt(
            &service,
            &restarted,
            || true,
            || panic!("queried"),
            || unreachable!(),
        )
        .unwrap();
        assert_eq!(pending, (ApprovalRequired, None));
        assert_eq!(service.removals.get(), 0);
        assert_eq!(service.registrations.get(), 0);
    }

    #[test]
    fn unavailable_service_never_dispatches() {
        let service = Fake {
            status: Cell::new(Unavailable),
            register_as: Enabled,
            registrations: Cell::new(0),
            removals: Cell::new(0),
            failing_removals: Cell::new(0),
            failing_registrations: Cell::new(0),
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
                failing_removals: Cell::new(0),
                failing_registrations: Cell::new(0),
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
