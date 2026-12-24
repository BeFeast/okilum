//! The check at app start, without a snapshot, against a scripted machine.
use super::super::start::*;
use super::{helper, UID};
use crate::sidecar::{authority::Envelope, macos::replaced::*, store::UnixStore, Binding, Intent};
use std::{cell::Cell, fs, os::unix::fs::PermissionsExt, path::PathBuf, rc::Rc, time::Instant};

const HELPER: &str = "org.example.okilum.sync";

fn code(identifier: &str, build: u8) -> Code {
    Code {
        identifier: identifier.into(),
        hash: vec![build; 20],
    }
}

/// One launchd job. Build 2 is installed; the running process has its own code.
struct Machine {
    job: Option<(Process, Image, Code)>,
    runtime: Option<Process>,
    /// Set by `stop_runtime`, which reaches the runtime outside this adapter.
    runtime_stopped: Rc<Cell<bool>>,
    /// The runtime never exits, whatever it is asked.
    runtime_hangs: bool,
    /// The code launchd starts after SIGTERM (None: nothing starts).
    next: Option<(Image, Code)>,
    ignores_term: bool,
    code_unreadable: bool,
    launchd_failures: u32,
    reads: u32,
    events: Vec<String>,
}
impl Machine {
    fn running(image: Image, code: Code) -> Self {
        Self {
            job: Some((helper(10, 5), image, code)),
            runtime: Some(helper(11, 6)),
            runtime_stopped: Rc::default(),
            runtime_hangs: false,
            next: Some((Image::Current, self::code(HELPER, 2))),
            ignores_term: false,
            code_unreadable: false,
            launchd_failures: 0,
            reads: 0,
            events: vec![],
        }
    }
    fn outdated() -> Self {
        Self::running(Image::Other, code(HELPER, 1))
    }
    fn runtime(&self) -> Option<Process> {
        self.runtime
            .filter(|_| self.runtime_hangs || !self.runtime_stopped.get())
    }
}
impl HelperOs for Machine {
    fn launchd_pid(&mut self) -> Result<Option<u32>> {
        self.reads += 1;
        if self.launchd_failures > 0 {
            self.launchd_failures -= 1;
            anyhow::bail!("launchd observation failed");
        }
        Ok(self.job.as_ref().map(|job| job.0.pid))
    }
    fn process(&mut self, pid: u32) -> Result<Option<Process>> {
        let job = self.job.as_ref().map(|job| job.0);
        Ok([job, self.runtime()]
            .into_iter()
            .flatten()
            .find(|process| process.pid == pid))
    }
    fn children(&mut self, _: u32) -> Result<Vec<Process>> {
        Ok(self.runtime().into_iter().collect())
    }
    fn image(&mut self, _: u32) -> Result<Image> {
        Ok(self.job.as_ref().unwrap().1.clone())
    }
    fn running_code(&mut self, _: u32) -> Result<Code> {
        ensure!(!self.code_unreadable, "process code identity unavailable");
        Ok(self.job.as_ref().unwrap().2.clone())
    }
    fn installed_code(&mut self) -> Result<Code> {
        Ok(code(HELPER, 2))
    }
    fn terminate(&mut self, pid: u32) -> Result<()> {
        assert!(self.runtime().is_none(), "SIGTERM while the runtime runs");
        self.events.push(format!("TERM {pid}"));
        if !self.ignores_term {
            self.runtime = None;
            self.job = self
                .next
                .clone()
                .map(|(image, code)| (helper(20, 9), image, code));
        }
        Ok(())
    }
    fn kickstart(&mut self) -> Kick {
        self.events.push("kickstart".into());
        Kick::Started
    }
    fn sleep(&mut self, _: Duration) {}
}

/// An account whose journal names `executable` as its helper.
struct Account {
    _dir: tempfile::TempDir,
    state: PathBuf,
    executable: PathBuf,
}
fn account() -> Account {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let state = root.join("Sync");
    fs::create_dir(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    let executable = root.join("Okilum.app/Contents/MacOS").join(HELPER_NAME);
    let store = UnixStore::open_existing(&state).unwrap();
    let first = Envelope::first_with_launch(Binding {
        installation: uuid::Uuid::new_v4(),
        instance: uuid::Uuid::new_v4(),
        owner: UID.to_string(),
        supervisor: executable.to_str().unwrap().into(),
        state_directory: state.to_str().unwrap().into(),
        device_identity: "retained-device".into(),
    });
    assert_eq!(first.intent(), Intent::Enabled);
    store
        .begin(Instant::now() + Duration::from_secs(5))
        .unwrap()
        .commit(first)
        .unwrap();
    Account {
        _dir: dir,
        state,
        executable,
    }
}

const WAITS: Waits = Waits {
    runtime: Duration::from_millis(1),
    exit: Duration::from_millis(1),
};

fn start(os: &mut Machine, account: &Account, captured: Option<Process>) -> Result<Start> {
    let stops = Cell::new(0);
    let stopped = os.runtime_stopped.clone();
    let result = at_start(
        os,
        &account.state,
        &account.executable,
        UID,
        captured,
        WAITS,
        || Ok(()),
        |_| {
            stops.set(stops.get() + 1);
            stopped.set(true);
            Ok(())
        },
    );
    assert!(stops.get() <= 1, "one attempt per start");
    result
}

fn text(result: &Result<Start>) -> (String, bool) {
    let notice = notice(result).expect("visible in Sync Settings");
    (notice.text, notice.attention)
}

#[test]
fn an_outdated_helper_without_a_snapshot_is_restarted_once_and_reported() {
    let account = account();
    let mut os = Machine::outdated();
    let result = start(&mut os, &account, None);
    assert_eq!(os.events, ["TERM 10", "kickstart"]);
    assert!(os.runtime_stopped.get(), "the runtime stopped first");
    assert!(matches!(
        result,
        Ok(Start::Attempted {
            outcome: Outcome::Restarted {
                signalled: true,
                ..
            },
            now: Some(Registered::Installed),
        })
    ));
    let (message, attention) = text(&result);
    assert!(message.contains("is up to date"), "{message}");
    assert!(!attention);
    // The next start finds the installed helper and does nothing.
    os.events.clear();
    let next = start(&mut os, &account, None);
    assert_eq!(next.as_ref().unwrap(), &Start::Checked(Outcome::Current));
    assert!(os.events.is_empty());
    assert_eq!(notice(&next), None);
}

#[test]
fn an_outdated_helper_behind_a_stale_snapshot_is_still_found() {
    let account = account();
    let mut os = Machine::outdated();
    // The captured process is gone; launchd started the old image again.
    let result = start(&mut os, &account, Some(helper(9, 1))).unwrap();
    assert_eq!(os.events, ["TERM 10", "kickstart"]);
    assert!(result.settled(), "the snapshot is no longer needed");
}

#[test]
fn a_captured_helper_gets_no_second_attempt_in_the_same_start() {
    let account = account();
    let mut os = Machine::outdated();
    os.runtime_hangs = true;
    let result = start(&mut os, &account, Some(helper(10, 5))).unwrap();
    assert!(matches!(
        result,
        Start::Attempted {
            outcome: Outcome::RuntimeRunning { .. },
            now: None
        }
    ));
    assert!(!result.settled(), "the snapshot stays for the next start");
    assert!(os.events.is_empty());
}

#[test]
fn the_same_image_is_left_alone() {
    let account = account();
    for (image, build) in [
        (Image::Current, 2),
        // The same build was installed again: another file, the same code.
        (Image::Other, 2),
    ] {
        let mut os = Machine::running(image, code(HELPER, build));
        let result = start(&mut os, &account, None);
        assert_eq!(result.as_ref().unwrap(), &Start::Checked(Outcome::Current));
        assert!(os.events.is_empty() && !os.runtime_stopped.get());
        assert_eq!(notice(&result), None);
    }
}

#[test]
fn an_unreadable_identity_changes_nothing_and_is_visible() {
    let account = account();
    let mut unreadable = Machine::outdated();
    unreadable.code_unreadable = true;
    let incomplete = Machine::running(Image::Unknown("walk incomplete".into()), code(HELPER, 1));
    // launchd's own xpcproxy runs under the job's PID until it execs the helper.
    let proxy = Machine::running(Image::Other, code("com.apple.xpc.proxy", 1));
    let mut silent = Machine::outdated();
    silent.launchd_failures = u32::MAX;
    for (mut os, reason) in [
        (unreadable, "code identity unavailable"),
        (incomplete, "walk incomplete"),
        (proxy, "com.apple.xpc.proxy"),
        (silent, "launchd observation failed"),
    ] {
        let result = start(&mut os, &account, None);
        assert!(matches!(result, Ok(Start::Checked(Outcome::Unknown(_)))));
        assert!(
            os.events.is_empty() && !os.runtime_stopped.get(),
            "{reason}"
        );
        let (message, attention) = text(&result);
        assert!(
            message.contains("could not check") && message.contains(reason),
            "{message}"
        );
        assert!(attention);
        assert!(!result.unwrap().settled());
    }
}

#[test]
fn a_transient_read_error_is_retried_before_giving_up() {
    let account = account();
    let mut os = Machine::outdated();
    os.launchd_failures = 2;
    start(&mut os, &account, None).unwrap();
    assert_eq!(os.events, ["TERM 10", "kickstart"]);
}

#[test]
fn a_failed_restart_is_visible_and_never_repeated_in_the_same_start() {
    let account = account();
    // The bundle or the runtime stop is refused: no signal at all.
    let mut os = Machine::outdated();
    let result = at_start(
        &mut os,
        &account.state,
        &account.executable,
        UID,
        None,
        WAITS,
        || -> Result<()> { anyhow::bail!("bundle verification failed") },
        |_| unreachable!(),
    );
    assert!(os.events.is_empty());
    let (message, attention) = text(&result);
    assert!(message.contains("bundle verification failed"), "{message}");
    assert!(attention);
    // The runtime does not stop in time.
    let mut os = Machine::outdated();
    os.runtime_hangs = true;
    let (message, _) = text(&start(&mut os, &account, None));
    assert!(message.contains("did not finish stopping"), "{message}");
    assert!(os.events.is_empty());
    // The helper ignores SIGTERM: one signal, no SIGKILL, no kickstart.
    let mut os = Machine::outdated();
    os.ignores_term = true;
    let (message, _) = text(&start(&mut os, &account, None));
    assert!(message.contains("did not exit"), "{message}");
    assert_eq!(os.events, ["TERM 10"]);
    // launchd starts an old helper again: reported, not restarted in a loop.
    let mut os = Machine::outdated();
    os.next = Some((Image::Other, code(HELPER, 1)));
    let (message, attention) = text(&start(&mut os, &account, None));
    assert!(message.contains("helper again"), "{message}");
    assert!(attention);
    assert_eq!(os.events, ["TERM 10", "kickstart"]);
    // Nothing starts.
    let mut os = Machine::outdated();
    os.next = None;
    let (message, attention) = text(&start(&mut os, &account, None));
    assert!(message.contains("not been seen running"), "{message}");
    assert!(attention);
}

#[test]
fn a_second_app_instance_never_touches_the_helper_during_a_restart() {
    let account = account();
    let mut first = Machine::outdated();
    let second_result = Cell::new(None);
    at_start(
        &mut first,
        &account.state,
        &account.executable,
        UID,
        None,
        WAITS,
        || {
            // The other instance starts while this one is about to restart.
            let mut second = Machine::outdated();
            second_result.set(Some(start(&mut second, &account, Some(helper(10, 5)))?));
            assert_eq!(second.reads, 0, "nothing is even observed");
            assert!(second.events.is_empty() && !second.runtime_stopped.get());
            anyhow::bail!("the first instance ends here")
        },
        |_: &()| unreachable!(),
    )
    .unwrap_err();
    let second = second_result.take().unwrap();
    assert_eq!(second, Start::Busy);
    assert!(!second.settled(), "its snapshot is kept");
    assert_eq!(notice(&Ok(second)), None);
    // The lock ends with the attempt: a later instance does the work once.
    let mut later = Machine::outdated();
    start(&mut later, &account, None).unwrap();
    assert_eq!(later.events, ["TERM 10", "kickstart"]);
}

#[test]
fn only_an_enabled_account_bound_to_this_bundle_is_checked() {
    let account = account();
    let mut os = Machine::outdated();
    let other = account.executable.with_file_name("other-copy");
    for (state, executable) in [
        (&account.state, &other),
        (&account.state.join("absent"), &account.executable),
    ] {
        let result = at_start(
            &mut os,
            state,
            executable,
            UID,
            None,
            WAITS,
            || -> Result<()> { unreachable!() },
            |_| unreachable!(),
        );
        assert_eq!(result.as_ref().unwrap(), &Start::NotOurs);
        assert_eq!(notice(&result), None);
    }
    assert_eq!(os.reads, 0);
    assert!(
        !account.state.join("native-upgrade").exists(),
        "no lifecycle marker without a helper of ours"
    );
    // A helper that is not running is not this check's business.
    os.job = None;
    assert_eq!(start(&mut os, &account, None).unwrap(), Start::NotRunning);
    // A foreign process under the job is never touched.
    let mut foreign = Machine::outdated();
    foreign.job.as_mut().unwrap().0.uid = 0;
    assert!(matches!(
        start(&mut foreign, &account, None).unwrap(),
        Start::Checked(Outcome::Unknown(_))
    ));
    assert!(foreign.events.is_empty());
}
