//! macOS Sparkle install-on-quit policy (#3805). Windows and Velopack/Linux
//! AppImage still require an explicit Restart now; only the macOS bridge arms
//! Sparkle's deferred install after a verified Ready `Dismiss` reply.

/// User-visible ready copy; the notice still offers an optional Restart now.
pub(super) const READY_MESSAGE: &str = "Update ready. The update installs when you quit Okilum.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) enum Phase {
    /// No verified package is waiting.
    #[default]
    Idle,
    /// Sparkle retained the installer; quitting (not cancelling) applies it.
    ArmedOnQuit,
    /// The user chose Restart now; installation may relaunch immediately.
    RestartNow,
}

#[derive(Default, Debug)]
pub(super) struct Policy {
    phase: Phase,
}

impl Policy {
    pub(super) fn phase(&self) -> Phase {
        self.phase
    }

    pub(super) fn observe_ready(&mut self, armed_on_quit: bool) {
        self.phase = if armed_on_quit {
            Phase::ArmedOnQuit
        } else {
            Phase::Idle
        };
    }

    pub(super) fn begin_restart_now(&mut self) -> bool {
        if self.phase != Phase::ArmedOnQuit {
            return false;
        }
        self.phase = Phase::RestartNow;
        true
    }

    pub(super) fn cancel(&mut self) {
        self.phase = Phase::Idle;
    }

    pub(super) fn finish_restart_now(&mut self) {
        if self.phase == Phase::RestartNow {
            self.phase = Phase::Idle;
        }
    }

    /// Ordinary quit while armed should run save guards, then terminate for install-on-quit.
    pub(super) fn quit_while_armed(&self) -> bool {
        self.phase == Phase::ArmedOnQuit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ready_arms_install_on_quit_without_a_blocking_restart_prompt() {
        let mut policy = Policy::default();
        assert_eq!(policy.phase(), Phase::Idle);
        policy.observe_ready(true);
        assert_eq!(policy.phase(), Phase::ArmedOnQuit);
        assert!(policy.quit_while_armed());
        assert!(policy.begin_restart_now());
        assert_eq!(policy.phase(), Phase::RestartNow);
        assert!(!policy.quit_while_armed());
    }

    #[test]
    fn cancel_and_restart_clear_armed_state() {
        let mut policy = Policy::default();
        policy.observe_ready(true);
        policy.cancel();
        assert_eq!(policy.phase(), Phase::Idle);
        policy.observe_ready(true);
        assert!(policy.begin_restart_now());
        policy.finish_restart_now();
        assert_eq!(policy.phase(), Phase::Idle);
    }
}
