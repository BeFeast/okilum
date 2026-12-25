//! The check at app start, without a snapshot, against a scripted machine.
use super::super::start::*;
use super::{helper, UID};
use crate::sidecar::{authority::Envelope, macos::replaced::*, store::UnixStore, Binding, Intent};
use std::{cell::Cell, fs, os::unix::fs::PermissionsExt, path::PathBuf, rc::Rc, time::Instant};

const HELPER: &str = "org.example.okilum.sync";
const TEAM: &str = "ABCDE12345";

fn code(identifier: &str, build: u8) -> Code {
    Code {
        identifier: identifier.into(),
        team: Some(TEAM.into()),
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
    /// The code a kickstart starts when nothing runs (None: it starts nothing).
    on_kick: Option<(Image, Code)>,
    kick: Kick,
    /// Where the running helper was started from (None: this bundle, deleted).
    origin: Option<(PathBuf, bool)>,
    /// This bundle's helper path.
    installed_at: PathBuf,
    /// How long launchd takes to answer, and the shortest bound it was given.
    launchd_delay: Duration,
    shortest_budget: Duration,
    ignores_term: bool,
    code_unreadable: bool,
    process_unreadable: bool,
    origin_unreadable: bool,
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
            on_kick: None,
            kick: Kick::Started,
            origin: None,
            installed_at: PathBuf::new(),
            launchd_delay: Duration::ZERO,
            shortest_budget: Duration::MAX,
            ignores_term: false,
            code_unreadable: false,
            process_unreadable: false,
            origin_unreadable: false,
            launchd_failures: 0,
            reads: 0,
            events: vec![],
        }
    }
    /// Nothing runs under the job; a kickstart starts the installed helper.
    fn stopped() -> Self {
        let mut machine = Self::outdated();
        machine.job = None;
        machine.runtime = None;
        machine.on_kick = Some((Image::Current, code(HELPER, 2)));
        machine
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
    fn launchd_pid(&mut self, budget: Duration) -> Result<Option<u32>> {
        self.reads += 1;
        self.shortest_budget = self.shortest_budget.min(budget);
        if !self.launchd_delay.is_zero() {
            std::thread::sleep(self.launchd_delay.min(budget));
            ensure!(self.launchd_delay < budget, "launchd did not answer");
        }
        if self.launchd_failures > 0 {
            self.launchd_failures -= 1;
            anyhow::bail!("launchd observation failed");
        }
        Ok(self.job.as_ref().map(|job| job.0.pid))
    }
    fn process(&mut self, pid: u32) -> Result<Option<Process>> {
        ensure!(!self.process_unreadable, "process observation unavailable");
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
    fn origin(&mut self, _: u32) -> Result<Origin> {
        ensure!(!self.origin_unreadable, "process start path unavailable");
        let (path, exists) = self
            .origin
            .clone()
            .unwrap_or_else(|| (self.installed_at.clone(), false));
        Ok(Origin {
            path,
            program: FileId {
                device: 1,
                inode: 7,
            },
            exists,
        })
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
        if self.job.is_none() {
            self.job = self
                .on_kick
                .clone()
                .map(|(image, code)| (helper(30, 12), image, code));
        }
        self.kick.clone()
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
    fs::create_dir_all(executable.parent().unwrap()).unwrap();
    fs::write(&executable, b"installed helper").unwrap();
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
    confirm: Duration::from_millis(1),
};

impl Account {
    fn target(&self) -> Target<'_> {
        Target {
            state: &self.state,
            executable: &self.executable,
            uid: UID,
        }
    }
    fn switch_off(&self) {
        let store = UnixStore::open_existing(&self.state).unwrap();
        let mut tx = store
            .begin(Instant::now() + Duration::from_secs(5))
            .unwrap();
        let off = tx
            .current()
            .unwrap()
            .unwrap()
            .set_intent(Intent::Disabled)
            .unwrap();
        tx.commit(off).unwrap();
    }
}

fn start(os: &mut Machine, account: &Account, captured: Option<Process>) -> Result<Start> {
    os.installed_at = account.executable.clone();
    let stops = Cell::new(0);
    let stopped = os.runtime_stopped.clone();
    let result = at_start(
        os,
        &account.target(),
        captured,
        WAITS,
        || true,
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
    let notice = notice(result, false).expect("visible in Sync Settings");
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
    assert_eq!(notice(&next, false), None);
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
        assert_eq!(notice(&result, false), None);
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
    os.installed_at = account.executable.clone();
    let result = at_start(
        &mut os,
        &account.target(),
        None,
        WAITS,
        || true,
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
    first.installed_at = account.executable.clone();
    let second_result = Cell::new(None);
    at_start(
        &mut first,
        &account.target(),
        None,
        WAITS,
        || true,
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
    assert_eq!(notice(&Ok(second), false), None);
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
            &Target {
                state,
                executable,
                uid: UID,
            },
            None,
            WAITS,
            || true,
            || -> Result<()> { unreachable!() },
            |_| unreachable!(),
        );
        assert_eq!(result.as_ref().unwrap(), &Start::NotOurs);
        assert_eq!(notice(&result, false), None);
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

#[test]
fn the_helper_of_another_copy_is_never_stopped() {
    let account = account();
    let own = account.executable.clone();
    let other = PathBuf::from("/Applications/Okilum Beta.app/Contents/MacOS").join(HELPER_NAME);
    let mut unsigned = code(HELPER, 1);
    unsigned.team = None;
    let mut stranger = code(HELPER, 1);
    stranger.team = Some("ZZZZZ99999".into());
    for (origin, running, reason) in [
        // The journal names this app, launchd runs the other copy's intact helper.
        ((other.clone(), true), code(HELPER, 1), "another app"),
        // That other copy was deleted meanwhile: still not started from here.
        ((other, false), code(HELPER, 1), "another app"),
        // Started from this path, then its bundle was renamed: it is a live copy.
        ((own.clone(), true), code(HELPER, 1), "still exists"),
        // Started from this path and deleted, but not signed by our team.
        ((own.clone(), false), unsigned, "signature"),
        ((own, false), stranger, "signature"),
    ] {
        let mut os = Machine::running(Image::Other, running);
        os.origin = Some(origin);
        let result = start(&mut os, &account, None);
        assert!(!os.runtime_stopped.get(), "no shutdown: {reason}");
        assert!(os.events.is_empty(), "no signal: {reason}");
        let (message, attention) = text(&result);
        assert!(message.contains(reason), "{message}");
        assert!(attention && message.contains("left as it is"), "{message}");
        assert!(!pending(&account.state));
    }
}

#[test]
fn an_interrupted_restart_is_finished_by_the_next_start() {
    let account = account();
    // The app ends right after it asked the runtime to stop.
    let mut os = Machine::outdated();
    os.installed_at = account.executable.clone();
    let seen = Cell::new(false);
    at_start(
        &mut os,
        &account.target(),
        None,
        WAITS,
        || true,
        || Ok(()),
        |_: &()| {
            seen.set(pending(&account.state));
            anyhow::bail!("interrupted")
        },
    )
    .unwrap_err();
    assert!(seen.get(), "recorded before the first stopping step");
    // Next start: the helper is gone too.
    let mut os = Machine::stopped();
    let result = start(&mut os, &account, None);
    assert_eq!(os.events, ["kickstart"], "one start, no signal");
    assert!(matches!(
        result,
        Ok(Start::Started {
            now: Registered::Installed,
            ..
        })
    ));
    assert!(!pending(&account.state), "confirmed, so it is finished");
    let (message, attention) = text(&result);
    assert!(message.contains("running again"), "{message}");
    assert!(!attention);
    // Without the marker a stopped helper is not this check's business.
    let mut os = Machine::stopped();
    assert_eq!(start(&mut os, &account, None).unwrap(), Start::NotRunning);
    assert!(os.events.is_empty());
}

#[test]
fn a_failed_kickstart_stays_visible_until_the_helper_runs() {
    let account = account();
    let mut os = Machine::outdated();
    os.next = None;
    os.kick = Kick::Failed("Could not find service".into());
    let (message, _) = text(&start(&mut os, &account, None));
    assert!(message.contains("Could not find service"), "{message}");
    assert_eq!(os.events, ["TERM 10", "kickstart"]);
    assert!(pending(&account.state));
    // Second start: it still cannot be started. One attempt, still a warning.
    let mut os = Machine::stopped();
    os.on_kick = None;
    os.kick = Kick::Failed("Could not find service".into());
    let (message, attention) = text(&start(&mut os, &account, None));
    assert!(message.contains("could not be started"), "{message}");
    assert!(attention);
    assert_eq!(os.events, ["kickstart"]);
    // It does not run in the session either, then it does.
    let mut session = Machine::stopped();
    assert!(settle(&mut session, &account.target()));
    let mut session = Machine::running(Image::Current, code(HELPER, 2));
    assert!(!settle(&mut session, &account.target()));
    assert!(session.events.is_empty(), "settling only looks");
    assert!(!pending(&account.state));
}

#[test]
fn a_recovery_that_fails_its_checks_starts_nothing() {
    let account = account();
    let mut os = Machine::outdated();
    os.next = None;
    start(&mut os, &account, None).unwrap();
    let mut os = Machine::stopped();
    let result = at_start(
        &mut os,
        &account.target(),
        None,
        WAITS,
        || true,
        || -> Result<()> { anyhow::bail!("bundle verification failed") },
        |_| unreachable!(),
    );
    assert!(os.events.is_empty());
    assert!(text(&result).0.contains("bundle verification failed"));
    assert!(pending(&account.state));
}

#[test]
fn sync_switched_off_in_between_is_respected() {
    // In the account journal: nothing is started, now or later.
    let account = account();
    let mut os = Machine::outdated();
    os.next = None;
    start(&mut os, &account, None).unwrap();
    assert!(pending(&account.state));
    account.switch_off();
    let mut os = Machine::stopped();
    let result = start(&mut os, &account, None);
    assert_eq!(result.as_ref().unwrap(), &Start::NotOurs);
    assert!(os.events.is_empty() && os.reads == 0);
    assert!(!pending(&account.state));
    assert_eq!(notice(&result, false), None);
    // As a module of this app: not started, but not forgotten.
    let account = self::account();
    let mut os = Machine::outdated();
    os.next = None;
    start(&mut os, &account, None).unwrap();
    let mut os = Machine::stopped();
    let result = at_start(
        &mut os,
        &account.target(),
        None,
        WAITS,
        || false,
        || -> Result<()> { unreachable!() },
        |_| unreachable!(),
    );
    assert_eq!(result.as_ref().unwrap(), &Start::Off);
    assert!(os.events.is_empty());
    assert!(pending(&account.state));
    assert_eq!(
        notice(&result, true),
        None,
        "nothing is missing while Sync is off"
    );
}

#[test]
fn the_confirmation_has_one_absolute_deadline() {
    let account = account();
    let mut os = Machine::outdated();
    os.installed_at = account.executable.clone();
    os.next = None;
    os.launchd_delay = Duration::from_millis(30);
    let confirm = Duration::from_millis(200);
    let stopped = os.runtime_stopped.clone();
    let kicked = Instant::now();
    let result = at_start(
        &mut os,
        &account.target(),
        None,
        Waits { confirm, ..WAITS },
        || true,
        || Ok(()),
        |_: &()| {
            stopped.set(true);
            Ok(())
        },
    );
    assert!(matches!(
        result,
        Ok(Start::Attempted {
            now: Some(Registered::NotRunning),
            ..
        })
    ));
    // Four answers of 30 ms before the wait, then the wait itself.
    assert!(kicked.elapsed() < confirm + Duration::from_millis(600));
    assert!(
        os.shortest_budget <= confirm,
        "observations get only what is left"
    );
}

#[test]
fn a_failed_observation_is_not_a_failed_restart() {
    let account = account();
    // The captured helper cannot even be read: nothing was tried.
    let mut os = Machine::outdated();
    os.process_unreadable = true;
    let result = start(&mut os, &account, Some(helper(10, 5)));
    assert!(matches!(result, Ok(Start::Checked(Outcome::Unknown(_)))));
    let (message, _) = text(&result);
    assert!(message.contains("could not check"), "{message}");
    assert!(os.events.is_empty() && !pending(&account.state));
}

/// `at_start` with the app's own Sync switch.
fn start_if(
    os: &mut Machine,
    account: &Account,
    captured: Option<Process>,
    may_start: impl Fn() -> bool,
    prepared: impl Fn(),
    stopping: impl Fn(),
) -> Result<Start> {
    os.installed_at = account.executable.clone();
    let stopped = os.runtime_stopped.clone();
    at_start(
        os,
        &account.target(),
        captured,
        WAITS,
        may_start,
        || {
            prepared();
            Ok(())
        },
        |_: &()| {
            stopping();
            stopped.set(true);
            Ok(())
        },
    )
}

#[test]
fn an_outdated_helper_is_left_alone_while_sync_is_off_in_the_app() {
    let account = account();
    let mut os = Machine::outdated();
    let result = start_if(&mut os, &account, None, || false, || (), || ());
    assert!(!os.runtime_stopped.get(), "no shutdown");
    assert!(os.events.is_empty(), "no signal, no start");
    assert_eq!(result.as_ref().unwrap(), &Start::Off);
    assert!(!pending(&account.state));
    assert_eq!(notice(&result, false), None);
}

#[test]
fn an_update_restarts_its_captured_helper_while_sync_is_off_in_the_app() {
    // Unchanged by the switch, as before the check without a snapshot existed.
    let account = account();
    let mut os = Machine::outdated();
    let old = Some(helper(10, 5));
    let result = start_if(&mut os, &account, old, || false, || (), || ()).unwrap();
    assert_eq!(os.events, ["TERM 10", "kickstart"]);
    assert!(result.settled());
    assert!(!pending(&account.state));
}

#[test]
fn a_permission_withdrawn_on_the_way_stops_the_next_step() {
    let allowed = Cell::new(true);
    // During the signature checks: nothing was stopped yet.
    let account = account();
    let mut os = Machine::outdated();
    let withdraw = || allowed.set(false);
    let result = start_if(&mut os, &account, None, || allowed.get(), withdraw, || ());
    assert_eq!(result.as_ref().unwrap(), &Start::Off);
    assert!(os.events.is_empty() && !os.runtime_stopped.get());
    assert!(!pending(&account.state));
    // While the runtime stops: the helper is not started, and it is remembered.
    allowed.set(true);
    let mut os = Machine::outdated();
    os.next = None;
    let result = start_if(&mut os, &account, None, || allowed.get(), || (), withdraw);
    assert_eq!(os.events, ["TERM 10"], "no kickstart");
    assert!(pending(&account.state));
    assert_eq!(
        notice(&result, true),
        None,
        "no warning about a wanted state"
    );
    // The recovery at the next start asks twice as well.
    allowed.set(true);
    let mut os = Machine::stopped();
    let result = start_if(&mut os, &account, None, || allowed.get(), withdraw, || ());
    assert_eq!(result.as_ref().unwrap(), &Start::Off);
    assert!(os.events.is_empty() && pending(&account.state));
    // Switched on again: finished.
    let mut os = Machine::stopped();
    start(&mut os, &account, None).unwrap();
    assert_eq!(os.events, ["kickstart"]);
    assert!(!pending(&account.state));
}

#[test]
fn a_captured_helper_of_another_copy_is_not_stopped() {
    let account = account();
    let own = account.executable.clone();
    let other = own.with_file_name("other-copy");
    fs::write(&other, b"old helper").unwrap();
    let absent = PathBuf::from("/nonexistent/Okilum Beta.app/Contents/MacOS").join(HELPER_NAME);
    let mut stranger = code(HELPER, 1);
    stranger.team = Some("ZZZZZ99999".into());
    for (origin, running, reason) in [
        // A hard link in another bundle maps the file the snapshot saw.
        ((other, true), code(HELPER, 1), "another app"),
        ((absent, true), code(HELPER, 1), "another app"),
        ((own, false), stranger, "signature"),
    ] {
        let mut os = Machine::running(Image::Other, running);
        os.origin = Some(origin);
        let result = start(&mut os, &account, Some(helper(10, 5)));
        assert!(!os.runtime_stopped.get(), "no shutdown: {reason}");
        assert!(os.events.is_empty(), "no signal: {reason}");
        assert!(text(&result).0.contains(reason), "{result:?}");
    }
}

#[test]
fn an_ordinary_update_is_never_held_up_by_the_ownership_checks() {
    let account = account();
    let own = account.executable.clone();
    let alias = own.parent().unwrap().parent().unwrap().join("Linked");
    std::os::unix::fs::symlink(own.parent().unwrap(), &alias).unwrap();
    let mut no_team = code(HELPER, 1);
    no_team.team = None;
    for (origin, running, unreadable) in [
        // The old app still lies somewhere, for example in the Trash.
        ((own.clone(), true), code(HELPER, 1), false),
        // launchd used another spelling of this path.
        ((alias.join(HELPER_NAME), false), code(HELPER, 1), false),
        // The kernel names no team, or nothing can be read.
        ((own.clone(), false), no_team, false),
        ((own, false), code(HELPER, 1), true),
    ] {
        let mut os = Machine::running(Image::Other, running);
        os.origin = Some(origin.clone());
        os.code_unreadable = unreadable;
        os.origin_unreadable = unreadable;
        let result = start(&mut os, &account, Some(helper(10, 5)));
        assert_eq!(os.events, ["TERM 10", "kickstart"], "{origin:?} {result:?}");
    }
}
