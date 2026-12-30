//! What the update helper tells the application it starts again (#4235).
//!
//! The reason travels in the environment of that one launch: it needs no file,
//! so it works on a full disk and outlives the removed update folder. The
//! application takes it out of its own environment at startup, before a
//! terminal, a helper or another program can inherit it.
use crate::recovery::ROLLED_BACK_ENV;
use std::{ffi::OsString, path::PathBuf};

/// Set by APPLY to a [`Refusal`] code when it starts the unchanged installed
/// version again after refusing an update before the swap.
pub const UPDATE_REFUSED_ENV: &str = "OKILUM_APPIMAGE_UPDATE_REFUSED";

/// Why an update was refused before the installed file was touched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    DiskFull,
    WriteFailed,
    DownloadDamaged,
    InstalledUnverified,
    UnsafeFiles,
    SlowClose,
    /// Also any code this build does not know.
    Unexpected,
}

impl Refusal {
    pub const ALL: [Self; 7] = [
        Self::DiskFull,
        Self::WriteFailed,
        Self::DownloadDamaged,
        Self::InstalledUnverified,
        Self::UnsafeFiles,
        Self::SlowClose,
        Self::Unexpected,
    ];

    /// The stable code APPLY passes; the log sentences may change freely.
    pub fn code(self) -> &'static str {
        match self {
            Self::DiskFull => "disk-full",
            Self::WriteFailed => "write-failed",
            Self::DownloadDamaged => "download-damaged",
            Self::InstalledUnverified => "installed-unverified",
            Self::UnsafeFiles => "unsafe-files",
            Self::SlowClose => "slow-close",
            Self::Unexpected => "unexpected",
        }
    }

    /// Parse a wire or environment refusal code. Unknown codes fall back to
    /// [`Self::Unexpected`], so displayed text is always static plain text.
    pub fn from_code(code: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|refusal| code == refusal.code())
            .unwrap_or(Self::Unexpected)
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::DiskFull => {
                "The update was not installed because there is no free disk space. \
                 Free some space, then check for updates again."
            }
            Self::WriteFailed => {
                "The update was not installed because Okilum could not write to the folder \
                 it is installed in. Make sure that folder is writable, then check for \
                 updates again."
            }
            Self::DownloadDamaged => {
                "The update was not installed because the downloaded file was missing or \
                 damaged. Check for updates to download it again."
            }
            Self::InstalledUnverified => {
                "The update was not installed because the installed Okilum file could not be \
                 verified. Check for updates to try again."
            }
            Self::UnsafeFiles => {
                "The update was not installed because Okilum found an unexpected file among \
                 its update files. Check for updates to try again."
            }
            Self::SlowClose => {
                "The update was not installed because Okilum took more than two minutes to \
                 close. Check for updates to try again."
            }
            Self::Unexpected => {
                "The update was not installed because of an unexpected problem. \
                 Check for updates to try again."
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchNotice {
    /// The previous version was put back after the update did not open.
    /// Carries the rolled-back stage path when supplied by the helper (#4314).
    RolledBack(Option<PathBuf>),
    /// The update was refused; the installed file never changed.
    Refused(Refusal),
}

impl LaunchNotice {
    pub fn refusal(&self) -> Option<Refusal> {
        match self {
            Self::Refused(refusal) => Some(*refusal),
            Self::RolledBack(_) => None,
        }
    }

    pub fn refusal_code(&self) -> Option<&'static str> {
        self.refusal().map(Refusal::code)
    }

    fn read(get: impl Fn(&str) -> Option<OsString>) -> Option<Self> {
        // A restored version is the stronger fact, whatever else is set.
        if let Some(stage) = get(ROLLED_BACK_ENV) {
            let stage = (!stage.is_empty()).then(|| PathBuf::from(stage));
            return Some(Self::RolledBack(stage));
        }
        let code = get(UPDATE_REFUSED_ENV).filter(|code| !code.is_empty())?;
        let refusal = code
            .to_str()
            .map_or(Refusal::Unexpected, Refusal::from_code);
        Some(Self::Refused(refusal))
    }
}

/// Read this launch's notice and remove it from the environment, so that no
/// child process inherits it. This must be the first thing the process does:
/// changing the environment is only sound while there is no other thread. The
/// managed-install handoff gets the notice as an argument instead
/// ([`crate::enter_managed`]).
pub fn take_launch_notice() -> Option<LaunchNotice> {
    let notice = LaunchNotice::read(|name| std::env::var_os(name));
    for name in [ROLLED_BACK_ENV, UPDATE_REFUSED_ENV] {
        if std::env::var_os(name).is_some() {
            std::env::remove_var(name);
        }
    }
    notice
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn read(vars: &[(&str, &str)]) -> Option<LaunchNotice> {
        LaunchNotice::read(|name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.into())
        })
    }

    #[test]
    fn each_code_has_its_own_plain_text_without_claiming_a_restoration() {
        let mut texts = std::collections::BTreeSet::new();
        for refusal in Refusal::ALL {
            assert_eq!(
                read(&[(UPDATE_REFUSED_ENV, refusal.code())]),
                Some(LaunchNotice::Refused(refusal))
            );
            let text = refusal.message();
            assert!(text.starts_with("The update was not installed"), "{text}");
            assert!(text.contains("heck for updates"), "no next step: {text}");
            for wrong in ["restored", "previous version", "apply", "  "] {
                assert!(!text.contains(wrong), "{wrong:?} in {text}");
            }
            assert!(texts.insert(text), "duplicate: {text}");
        }
        assert!(Refusal::DiskFull.message().contains("Free some space"));
        assert!(Refusal::DownloadDamaged
            .message()
            .contains("download it again"));
    }

    #[test]
    fn ordinary_start_has_no_notice_and_a_rollback_keeps_its_own() {
        assert_eq!(read(&[]), None);
        assert_eq!(read(&[(UPDATE_REFUSED_ENV, "")]), None);
        assert_eq!(
            read(&[(UPDATE_REFUSED_ENV, "from-a-later-helper")]),
            Some(LaunchNotice::Refused(Refusal::Unexpected))
        );
        assert_eq!(Refusal::from_code("disk-full"), Refusal::DiskFull);
        assert_eq!(
            Refusal::from_code("from-a-later-helper"),
            Refusal::Unexpected
        );
        assert_eq!(
            LaunchNotice::Refused(Refusal::DiskFull).refusal(),
            Some(Refusal::DiskFull)
        );
        assert_eq!(LaunchNotice::RolledBack(None).refusal(), None);
        assert_eq!(
            read(&[
                (ROLLED_BACK_ENV, "/stage"),
                (UPDATE_REFUSED_ENV, "disk-full")
            ]),
            Some(LaunchNotice::RolledBack(Some(PathBuf::from("/stage"))))
        );
        assert_eq!(
            read(&[(ROLLED_BACK_ENV, "")]),
            Some(LaunchNotice::RolledBack(None))
        );
    }

    /// In its own process: it changes the environment.
    #[test]
    fn taking_the_notice_hides_it_from_child_processes() {
        const TEST: &str = "launch_notice::tests::taking_the_notice_hides_it_from_child_processes";
        const CASE: &str = "OKILUM_TEST_LAUNCH_NOTICE_CASE";
        if std::env::var_os(CASE).is_none() {
            for name in [UPDATE_REFUSED_ENV, ROLLED_BACK_ENV] {
                let out = Command::new(std::env::current_exe().unwrap())
                    .args([TEST, "--exact", "--nocapture"])
                    .env_remove(ROLLED_BACK_ENV)
                    .env_remove(UPDATE_REFUSED_ENV)
                    .env(CASE, name)
                    .env(name, "disk-full")
                    .output()
                    .unwrap();
                let stdout = String::from_utf8_lossy(&out.stdout);
                assert!(
                    out.status.success() && stdout.contains("test result: ok. 1 passed"),
                    "{name}: {stdout}{}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
            return;
        }
        let name = std::env::var(CASE).unwrap();
        let seen = || {
            let out = Command::new("/bin/sh")
                .args(["-c", "env"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).contains(&format!("{name}="))
        };
        assert!(
            seen(),
            "control: a child inherits {name} before it is taken"
        );
        assert!(take_launch_notice().is_some());
        assert!(!seen(), "a child still inherits {name}");
        assert_eq!(take_launch_notice(), None, "one notice per start");
    }
}
