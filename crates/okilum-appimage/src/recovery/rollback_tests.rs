//! #4238: whatever interrupts or fails during an update, a rollback or a
//! manual restore, the next starts run the right build. Build 123 is installed
//! and has an unpacked tree; build 124 is the update. The real APPLY helper and
//! `okilum-launch` run under `/bin/sh` with every tool that changes the disk
//! wrapped, so a test can kill the script before any of them, or make it fail.
use super::*;
use crate::tests::retry_text_busy;
use std::{os::fd::AsRawFd, process::Child, sync::OnceLock};

const OLD: u64 = 123;
const NEW: u64 = 124;
const CHECKPOINT: &str = "OKILUM_TEST_CHECKPOINT";
/// Tools through which the scripts change the disk.
const WRITERS: [&str; 5] = ["mv", "rm", "sync", "mktemp", "mkdir"];

/// `OKILUM_TEST_CHECKPOINT` is `crash:<step>` or `fail:<step>`.
pub(super) fn checkpoint(step: &str) -> std::io::Result<()> {
    match std::env::var(CHECKPOINT).ok().as_deref() {
        Some(fault) if fault.strip_prefix("crash:") == Some(step) => unsafe { libc::_exit(99) },
        Some(fault) if fault.strip_prefix("fail:") == Some(step) => {
            Err(std::io::Error::from_raw_os_error(libc::EIO))
        }
        _ => Ok(()),
    }
}

const WRAPPER: &str = r#"#!/bin/sh
name=${0##*/}
n=0
[ ! -e "$OUT/calls" ] || read -r n < "$OUT/calls"
n=$((n+1))
[ -z "${COUNT:-}" ] || echo "$n" > "$OUT/calls"
echo "$name $*" >> "$OUT/trace" 2>/dev/null
if [ "$n" = "${CRASH_AT:-}" ]; then : > "$OUT/crashed"; exec /usr/bin/sleep 60; fi
if [ "$n" = "${RACE_AT:-}" ]; then
    # A complete manual restore between two commands of an ordinary start.
    env -u COUNT -u RACE_AT "$LAUNCHER" --restore-previous-update >/dev/null 2>&1
    /usr/bin/rm -f "$OUT"/ran-*
fi
[ "$n" != "${FAIL_AT:-}" ] || exit 1
case " ${FAILING:-} " in *" $name "*) [ ! -e "$OUT/armed" ] || exit 1 ;; esac
# A test cannot see durability, and hundreds of real syncs are slow.
[ "$name" != sync ] || exit 0
exec "/usr/bin/$name" "$@"
"#;

/// Written once per process, then copied by `cp`: a script this process has
/// just written can be busy for exec while another test thread forks.
fn template() -> &'static Path {
    static TEMPLATE: OnceLock<tempfile::TempDir> = OnceLock::new();
    TEMPLATE
        .get_or_init(|| {
            let dir = tempfile::tempdir().unwrap();
            let script = |path: PathBuf, text: String| {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, text).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            };
            let root = dir.path();
            let tree = |build: u64, rest: &str| {
                format!("#!/bin/sh\n: > \"$OUT/ran-unpacked-{build}\"\n{rest}exit 0\n")
            };
            let confirm = "if [ -n \"${OKILUM_APPIMAGE_UPDATE_RECEIPT:-}\" ]; then\n\
                 : > \"$OUT/armed\"\n\
                 while [ -n \"${HOLD:-}\" ] && [ ! -e \"$OUT/go\" ]; do /usr/bin/sleep 0.02; done\n\
                 [ -n \"${CONFIRM:-}\" ] || exit 42\n\
                 : > \"$OKILUM_APPIMAGE_UPDATE_RECEIPT/started\"\nfi\n";
            for (build, rest) in [(OLD, ""), (NEW, confirm)] {
                let runtime = tree(build, rest);
                script(
                    root.join(format!("tree-{build}/usr/bin/okilum")),
                    runtime.clone(),
                );
                script(
                    root.join(format!("image-{build}")),
                    format!(
                        "#!/bin/sh\nif [ \"$1\" = --appimage-extract ]; then\n\
                         /usr/bin/mkdir -p squashfs-root/usr/bin\n\
                         /usr/bin/cat > squashfs-root/usr/bin/okilum <<'APP'\n{runtime}APP\n\
                         /usr/bin/chmod 755 squashfs-root/usr/bin/okilum\nexit 0\nfi\n\
                         : > \"$OUT/ran-image-{build}\"\n"
                    ),
                );
            }
            // Only these tools exist for the scripts: no journal, no dialogs.
            for name in WRITERS {
                script(root.join("bin").join(name), WRAPPER.into());
                script(root.join("bin-all").join(name), WRAPPER.into());
            }
            for name in [
                "cat", "head", "tr", "id", "stat", "sha256sum", "base64", "flock",
                "dirname", "grep", "env", "python3",
            ] {
                std::os::unix::fs::symlink(
                    Path::new("/usr/bin").join(name),
                    root.join("bin").join(name),
                )
                .unwrap();
                script(root.join("bin-all").join(name), WRAPPER.into());
            }
            // The helper polls once a second; poll faster.
            script(
                root.join("bin/sleep"),
                "#!/bin/sh\n[ \"$1\" != 1 ] || set -- 0.2\nexec /usr/bin/sleep \"$1\"\n".into(),
            );
            // The type-2 magic for an image that is really a shell script.
            for bin in ["bin", "bin-all"] {
                script(
                    root.join(bin).join("dd"),
                    "#!/bin/sh\ncase \"$*\" in *skip=8*) printf 'AI\\002' ;; *) printf '\\177ELF' ;; esac\n"
                        .into(),
                );
            }
            dir
        })
        .path()
}

fn copy(from: &str, to: &Path) {
    let status = Command::new("cp")
        .args(["-a", "--"])
        .arg(template().join(from))
        .arg(to)
        .status()
        .unwrap();
    assert!(status.success());
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum How {
    Launcher,
    /// The installed AppImage itself, which enters through `enter_managed`.
    Rust,
}

/// What goes wrong while a script or a Rust start runs.
#[derive(Clone, Debug, Default)]
struct Fault {
    env: Vec<(&'static str, String)>,
    /// Every write fails, while creating, renaming and removing files works.
    full_disk: bool,
}
impl Fault {
    fn at(key: &'static str, step: usize) -> Self {
        Self {
            env: vec![(key, step.to_string()), ("COUNT", "1".into())],
            full_disk: false,
        }
    }
    fn failing(tools: &str, full_disk: bool) -> Self {
        Self {
            env: vec![("FAILING", tools.into())],
            full_disk,
        }
    }
    fn checkpoint(value: &str) -> Self {
        Self {
            env: vec![(CHECKPOINT, value.into())],
            full_disk: false,
        }
    }
    fn apply(&self, command: &mut Command) {
        command.envs(self.env.iter().map(|(k, v)| (k, v)));
        let full = self.full_disk;
        unsafe {
            command.pre_exec(move || {
                libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
                if full {
                    let none = libc::rlimit {
                        rlim_cur: 0,
                        rlim_max: 0,
                    };
                    libc::setrlimit(libc::RLIMIT_FSIZE, &none);
                }
                Ok(())
            });
        }
    }
}

struct Install {
    dir: tempfile::TempDir,
    image: PathBuf,
}
impl Install {
    /// Build 123, unpacked and active. `recorded`: with its bound build record.
    fn new(recorded: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("home/.local/share/okilum");
        fs::create_dir_all(data.join("unpacked")).unwrap();
        let image = data.join("Okilum.AppImage");
        copy(&format!("image-{OLD}"), &image);
        copy(
            &format!("tree-{OLD}"),
            &data.join(format!("unpacked/{OLD}")),
        );
        fs::write(data.join(".appimage-owner"), "Okilum managed AppImage v1\n").unwrap();
        if recorded {
            crate::installation::write_build_record(&data.join(".appimage-build"), OLD, &image)
                .unwrap();
        }
        crate::unpacked::write_active_record(&image, OLD).unwrap();
        write_launcher(&launcher_path(&image), &image).unwrap();
        Self { dir, image }
    }
    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }
    fn data(&self, name: &str) -> PathBuf {
        self.image.with_file_name(name)
    }
    fn active(&self) -> Option<u64> {
        crate::unpacked::read_active_build(&self.image).unwrap()
    }
    fn state(&self) -> PathBuf {
        apply_state_path(&self.image).unwrap()
    }
    /// The build whose bytes are installed.
    fn installed(&self) -> u64 {
        let bytes = fs::read(&self.image).unwrap();
        [OLD, NEW]
            .into_iter()
            .find(|b| fs::read(template().join(format!("image-{b}"))).unwrap() == bytes)
            .unwrap()
    }
    fn trace(&self) -> String {
        fs::read_to_string(self.dir.path().join("trace")).unwrap_or_default()
    }
    fn calls(&self) -> usize {
        self.trace().lines().count()
    }

    /// The stage as `Staged::arm` leaves it.
    fn arm(&self) -> PathBuf {
        let stage = crate::stage_directory(&self.image).unwrap().keep();
        copy(&format!("image-{NEW}"), &stage.join("new.AppImage"));
        crate::installation::note_incoming(&self.image, &stage.join("new.AppImage"), NEW).unwrap();
        fs::hard_link(&self.image, stage.join("previous.AppImage")).unwrap();
        let receipt = |name: &str, text: &str| {
            crate::atomic_receipt(&stage.join(name), text.as_bytes()).unwrap()
        };
        receipt(
            "expected-sha256",
            &crate::sha(&stage.join("new.AppImage")).unwrap(),
        );
        receipt("previous-sha256", &crate::sha(&self.image).unwrap());
        if crate::installation::recorded_build_for(&self.image).is_some() {
            crate::installation::write_build_record(
                &stage.join("previous-build-record"),
                OLD,
                &stage.join("previous.AppImage"),
            )
            .unwrap();
            receipt("previous-build", &OLD.to_string());
        }
        receipt("expected-build", &NEW.to_string());
        crate::unpacked::record_previous_unpacked_build(&stage, OLD).unwrap();
        stage
    }

    /// The helper was killed while the new build was starting. A helper from
    /// before #4238 had already selected it (`active`).
    fn swapped(&self, active: u64) -> PathBuf {
        let stage = self.arm();
        let (new_sha, old_sha) = (
            crate::sha(&stage.join("new.AppImage")).unwrap(),
            crate::sha(&self.image).unwrap(),
        );
        fs::rename(stage.join("new.AppImage"), &self.image).unwrap();
        copy(
            &format!("tree-{NEW}"),
            &self.data(&format!("unpacked/{NEW}")),
        );
        crate::unpacked::write_active_record(&self.image, active).unwrap();
        let name = stage.file_name().unwrap().to_str().unwrap();
        crate::atomic_receipt(
            &self.state(),
            format!(
                "version=1\nstage={name}\nnew_sha256={new_sha}\nold_sha256={old_sha}\n\
                 phase=probing\nprobe_pid=999999991\nprobe_start=12345\n"
            )
            .as_bytes(),
        )
        .unwrap();
        stage
    }

    /// ... and the rollback stopped right after its rename.
    fn restored(&self, active: u64) -> PathBuf {
        let stage = self.swapped(active);
        fs::rename(stage.join("previous.AppImage"), &self.image).unwrap();
        stage
    }

    /// An update that confirmed and committed.
    fn updated(&self) -> PathBuf {
        let stage = self.swapped(NEW);
        fs::write(stage.join("started"), "startup confirmed\n").unwrap();
        commit_and_clear_state(&stage, &self.image, self.image.parent().unwrap()).unwrap();
        assert_eq!((self.installed(), self.active()), (NEW, Some(NEW)));
        stage
    }

    fn ran(&self) -> Vec<String> {
        let mut ran: Vec<String> = fs::read_dir(self.dir.path())
            .unwrap()
            .flatten()
            .filter_map(|e| Some(e.file_name().to_str()?.strip_prefix("ran-")?.to_owned()))
            .collect();
        ran.sort();
        ran
    }
    fn reset(&self) {
        for name in self.ran() {
            fs::remove_file(self.dir.path().join(format!("ran-{name}"))).unwrap();
        }
        for name in ["calls", "trace", "crashed"] {
            fs::remove_file(self.dir.path().join(name)).ok();
        }
        fs::write(self.dir.path().join("armed"), "").unwrap();
    }

    /// Wait for the script. At a crash point it is killed with everything it
    /// started, as by a power loss. Returns whether that happened.
    fn finish(&self, mut child: Child) -> bool {
        let deadline = Instant::now() + Duration::from_secs(40);
        loop {
            if self.dir.path().join("crashed").exists() {
                let below = descendants_of(Path::new("/proc"), child.id());
                child.kill().unwrap();
                for &(pid, _) in &below {
                    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
                }
                child.wait().unwrap();
                // They hold the update lock until they are really gone.
                for (pid, start) in below {
                    while process_alive(pid, start) {
                        assert!(Instant::now() < deadline, "{pid} survived");
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
                return true;
            }
            if child.try_wait().unwrap().is_some() {
                return false;
            }
            assert!(Instant::now() < deadline, "stuck: {}", self.trace());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn command(&self, program: &Path, bin: &str, fault: &Fault) -> Command {
        let mut command = Command::new(program);
        command
            .env("OUT", self.dir.path())
            .env("LAUNCHER", launcher_path(&self.image))
            .env("PATH", template().join(bin))
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("APPIMAGE")
            .env_remove("APPDIR")
            .env_remove("OKILUM_APPIMAGE_UPDATE_RECEIPT")
            .env_remove(ROLLED_BACK_ENV)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        fault.apply(&mut command);
        command
    }

    /// One start. Returns what ran, or `None` if the fault killed it first.
    fn start(&self, how: How, args: &[&str], fault: &Fault) -> Option<Vec<String>> {
        self.reset();
        let mut command = match how {
            How::Launcher => self.command(&launcher_path(&self.image), "bin", fault),
            How::Rust => {
                let exe = std::env::current_exe().unwrap();
                let mut command = self.command(&exe, "bin", fault);
                command
                    .args(CHILD_ARGS)
                    .env(CHILD, self.home())
                    .env("APPIMAGE", &self.image)
                    .env("OKILUM_TEST_BUILD", self.installed().to_string());
                command
            }
        };
        command.args(args);
        let child = retry_text_busy(|| command.spawn()).unwrap();
        if self.finish(child) {
            return None;
        }
        let ran = self.ran();
        (!ran.is_empty()).then_some(ran)
    }

    /// Two consecutive starts, both ways of starting, run only `build`.
    fn assert_starts(&self, build: u64, fault: &Fault, context: &str) {
        for how in [How::Launcher, How::Rust, How::Launcher] {
            let ran = self.start(how, &[], fault).unwrap_or_default();
            let mut expected = vec![format!("unpacked-{build}")];
            if ran.first().is_some_and(|ran| ran.starts_with("continued")) {
                // The installed AppImage was started directly and is right.
                expected = vec![format!("continued-{build}")];
            }
            assert_eq!(
                ran,
                expected,
                "{context}, {how:?} start; installed {}, active {:?}, trace:\n{}",
                self.installed(),
                self.active(),
                self.trace()
            );
        }
    }

    /// Run the real APPLY helper. The new build confirms, or exits first.
    fn update(&self, confirm: bool, fault: &Fault) -> (PathBuf, bool) {
        let stage = self.arm();
        fs::remove_file(self.dir.path().join("armed")).ok();
        let lock = crate::update_lock(&self.image).unwrap();
        let log = File::create(stage.join("apply.log")).unwrap();
        let mut command = crate::helper_command(crate::apply_script());
        command
            .env("OUT", self.dir.path())
            .env("PATH", template().join("bin"))
            .env("CONFIRM", if confirm { "1" } else { "" })
            .env("HOLD", if fault.full_disk { "1" } else { "" })
            .arg("2147483647")
            .arg(&self.image)
            .arg(&stage)
            .arg(crate::sha(&stage.join("new.AppImage")).unwrap())
            .arg(crate::sha(&self.image).unwrap())
            .stdout(log.try_clone().unwrap())
            .stderr(log);
        // The disk fills up only once the new build runs.
        Fault {
            env: fault.env.clone(),
            full_disk: false,
        }
        .apply(&mut command);
        let (helper, _) = crate::start_helper(command, lock.as_raw_fd(), false).unwrap();
        drop(lock);
        if fault.full_disk {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !self.dir.path().join("armed").exists() {
                assert!(Instant::now() < deadline, "the new build never ran");
                std::thread::sleep(Duration::from_millis(5));
            }
            let none = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            let set = unsafe {
                libc::prlimit(
                    helper.id() as i32,
                    libc::RLIMIT_FSIZE,
                    &none,
                    std::ptr::null_mut(),
                )
            };
            assert_eq!(set, 0);
            fs::write(self.dir.path().join("go"), "").unwrap();
        }
        let crashed = self.finish(helper);
        (stage, crashed)
    }
}

const CHILD: &str = "OKILUM_TEST_ROLLBACK_HOME";
const CHILD_ARGS: [&str; 3] = [
    "--exact",
    "recovery::rollback_tests::child_process",
    "--nocapture",
];

/// Not a test of its own: the process that [`Install::start`] and the launcher
/// of an older build run as Okilum.
#[test]
fn child_process() {
    let Some(home) = std::env::var_os(CHILD).map(PathBuf::from) else {
        return;
    };
    let build: u64 = std::env::var("OKILUM_TEST_BUILD").unwrap().parse().unwrap();
    let out = PathBuf::from(std::env::var_os("OUT").unwrap());
    let image = PathBuf::from(std::env::var_os("APPIMAGE").unwrap());
    let ran = match std::env::var("OKILUM_TEST_ENTRY").as_deref() {
        Ok("restore") => match restore_previous_update(&image).map(|_| ()) {
            Ok(()) => return,
            Err(error) => format!("refused {error:#}").replace('/', "_"),
        },
        _ => match enter_managed(&home, &image, build) {
            EnterManaged::Continue(_) => format!("continued-{build}"),
            EnterManaged::Exit { message, .. } => format!("exit {message}").replace('/', "_"),
        },
    };
    File::create(out.join(format!("ran-{ran}"))).unwrap();
}

/// Run every case, several at a time: most of them wait for the helper's
/// one-second poll.
fn each<T: Sync>(cases: &[T], run: impl Fn(&T) + Sync) {
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| loop {
                let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(case) = cases.get(index) else {
                    return;
                };
                run(case);
            });
        }
    });
}

/// `(step, recorded)` for every disk-changing command of a clean run.
fn steps(clean: impl Fn(&Install)) -> Vec<(usize, bool)> {
    let install = Install::new(true);
    install.reset();
    clean(&install);
    let calls = install.calls();
    assert!(calls > 5, "{}", install.trace());
    (1..=calls)
        .flat_map(|step| [(step, true), (step, false)])
        .collect()
}

#[test]
fn a_failed_update_interrupted_at_any_step_never_runs_again() {
    let cases = steps(|install| {
        install.update(false, &Fault::default());
        assert_eq!(install.ran(), ["unpacked-123", "unpacked-124"]);
        assert_eq!((install.installed(), install.active()), (OLD, Some(OLD)));
        assert!(!install.state().exists());
    });
    each(&cases, |&(step, recorded)| {
        for key in ["CRASH_AT", "FAIL_AT"] {
            let install = Install::new(recorded);
            install.reset();
            install.update(false, &Fault::at(key, step));
            let context = format!("{key} {step}, recorded {recorded}: {}", install.trace());
            install.assert_starts(OLD, &Fault::default(), &context);
        }
    });
}

#[test]
fn a_confirmed_update_interrupted_at_any_step_keeps_running() {
    let cases = steps(|install| {
        install.update(true, &Fault::default());
        assert_eq!(install.ran(), ["unpacked-124"]);
        assert_eq!((install.installed(), install.active()), (NEW, Some(NEW)));
        assert!(!install.state().exists());
    });
    each(&cases, |&(step, recorded)| {
        for key in ["CRASH_AT", "FAIL_AT"] {
            let install = Install::new(recorded);
            install.reset();
            let (stage, _) = install.update(true, &Fault::at(key, step));
            let build = if stage.join("started").exists() {
                NEW
            } else {
                OLD
            };
            let context = format!("{key} {step}, recorded {recorded}: {}", install.trace());
            install.assert_starts(build, &Fault::default(), &context);
        }
    });
}

/// Failures that do not go away: the helper's own relaunch and every later
/// start still run the previous build.
#[test]
fn a_rollback_starts_the_previous_build_while_syncs_removals_or_writes_fail() {
    let mut cases = Vec::new();
    for recorded in [true, false] {
        for (tools, full) in [
            ("sync", false),
            ("rm", false),
            ("", true),
            ("sync rm", true),
        ] {
            cases.push((recorded, tools, full));
        }
    }
    each(&cases, |&(recorded, tools, full)| {
        let context = format!("failing {tools:?}, full {full}, recorded {recorded}");
        let fault = Fault::failing(tools, full);
        let install = Install::new(recorded);
        install.reset();
        install.update(false, &fault);
        assert_eq!(install.installed(), OLD, "{context}");
        assert_eq!(
            install.ran(),
            ["unpacked-123", "unpacked-124"],
            "{context}: the helper relaunches the previous build"
        );
        install.assert_starts(OLD, &fault, &context);
        assert_eq!(install.active(), Some(OLD), "{context}");
        // Repaired once the disk works again.
        install.assert_starts(OLD, &Fault::default(), &context);
        assert!(!install.state().exists(), "{context}");
    });
}

/// The defect of #4238 as a helper from before it leaves it: the previous
/// AppImage is back, the failed build is still selected.
#[test]
fn an_interrupted_rollback_of_an_older_helper_does_not_run_the_failed_build() {
    let mut cases = Vec::new();
    for first in [How::Launcher, How::Rust] {
        for recorded in [true, false] {
            for (tools, full) in [("", false), ("sync", false), ("rm", false), ("", true)] {
                cases.push((first, recorded, tools, full));
            }
        }
    }
    each(&cases, |&(first, recorded, tools, full)| {
        let context = format!("{first:?}, recorded {recorded}, failing {tools:?}, full {full}");
        let fault = Fault::failing(tools, full);
        let install = Install::new(recorded);
        install.restored(NEW);
        for _ in 0..2 {
            let ran = install.start(first, &[], &fault).unwrap_or_default();
            assert!(
                ran == ["unpacked-123"] || ran == ["continued-123"],
                "{context}: {ran:?}\n{}",
                install.trace()
            );
        }
    });
}

#[test]
fn a_launcher_restore_interrupted_at_any_step_starts_the_previous_build() {
    // `active`: 124 was selected by a helper from before #4238.
    let restore = |install: &Install, active: u64, fault: &Fault| {
        install.swapped(active);
        install.start(How::Launcher, &[], fault)
    };
    let cases = steps(|install| {
        let count = Fault {
            env: vec![("COUNT", "1".into())],
            full_disk: false,
        };
        assert_eq!(restore(install, NEW, &count).unwrap(), ["unpacked-123"]);
        assert_eq!((install.installed(), install.active()), (OLD, Some(OLD)));
        assert!(!install.state().exists());
    });
    each(&cases, |&(step, recorded)| {
        for active in [OLD, NEW] {
            for key in ["CRASH_AT", "FAIL_AT"] {
                let install = Install::new(recorded);
                let first = restore(&install, active, &Fault::at(key, step));
                let context = format!(
                    "{key} {step}, recorded {recorded}, active {active}: {}",
                    install.trace()
                );
                if let Some(ran) = first {
                    assert_eq!(ran, ["unpacked-123"], "{context}");
                }
                install.assert_starts(OLD, &Fault::default(), &context);
            }
        }
    });
}

/// Here the failed build itself is the process that restores the previous one.
#[test]
fn a_rust_restore_interrupted_at_any_step_starts_the_previous_build() {
    let mut cases = Vec::new();
    for fault in [
        "",
        "crash:sync",
        "crash:record",
        "crash:active",
        "crash:state",
        "fail:sync",
        "fail:state",
        "full",
    ] {
        for recorded in [true, false] {
            for active in [OLD, NEW] {
                cases.push((fault, recorded, active));
            }
        }
    }
    each(&cases, |&(name, recorded, active)| {
        let context = format!("{name}, recorded {recorded}, active {active}");
        let fault = if name == "full" {
            Fault::failing("", true)
        } else {
            Fault::checkpoint(name)
        };
        let install = Install::new(recorded);
        install.swapped(active);
        let first = install.start(How::Rust, &[], &fault);
        assert_eq!(install.installed(), OLD, "{context}");
        if name.starts_with("crash") {
            assert_eq!(first, None, "{context}");
        } else {
            assert_eq!(first.unwrap(), ["unpacked-123"], "{context}");
        }
        install.assert_starts(OLD, &Fault::default(), &context);
        assert!(!install.state().exists(), "{context}");
    });
}

/// The restored AppImage cannot be started: stop, never go on as the failed build.
#[test]
fn a_rust_restore_does_not_continue_as_the_failed_build() {
    let install = Install::new(false);
    install.swapped(NEW);
    fs::remove_dir_all(install.data(&format!("unpacked/{OLD}"))).unwrap();
    let stage = referenced_stage(&install.image).unwrap().unwrap();
    fs::set_permissions(
        stage.join("previous.AppImage"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let ran = install
        .start(How::Rust, &[], &Fault::default())
        .unwrap_or_default();
    assert_eq!(install.installed(), OLD);
    assert!(
        ran[0].starts_with("exit Cannot launch restored AppImage"),
        "{ran:?}"
    );
}

/// A user restores the previous version. Before the rename the confirmed
/// build runs, after it the restored one, in the launcher and in Rust.
#[test]
fn a_manual_restore_interrupted_at_any_step_starts_the_installed_build() {
    let restore =
        |install: &Install, fault: &Fault| install.start(How::Launcher, &[RESTORE_FLAG], fault);
    let mut cases: Vec<(Fault, bool)> = steps(|install| {
        install.updated();
        let count = Fault {
            env: vec![("COUNT", "1".into())],
            full_disk: false,
        };
        assert_eq!(restore(install, &count).unwrap(), ["unpacked-123"]);
        assert_eq!((install.installed(), install.active()), (OLD, Some(OLD)));
    })
    .into_iter()
    .flat_map(|(step, recorded)| {
        [
            (Fault::at("CRASH_AT", step), recorded),
            (Fault::at("FAIL_AT", step), recorded),
        ]
    })
    .collect();
    for step in [
        "",
        "crash:restore",
        "crash:sync",
        "fail:sync",
        "crash:record",
    ] {
        for recorded in [true, false] {
            cases.push((Fault::checkpoint(step), recorded));
        }
    }
    each(&cases, |(fault, recorded)| {
        let install = Install::new(*recorded);
        install.updated();
        if fault.env[0].0 == CHECKPOINT {
            let mut fault = fault.clone();
            fault.env.push(("OKILUM_TEST_ENTRY", "restore".into()));
            install.start(How::Rust, &[], &fault);
        } else if let Some(ran) = restore(&install, fault) {
            assert_eq!(ran, ["unpacked-123"], "{fault:?}");
        }
        let context = format!("{fault:?}, recorded {recorded}: {}", install.trace());
        install.assert_starts(install.installed(), &Fault::default(), &context);
    });
}

/// An ordinary start takes no lock. A manual restore that runs completely
/// between any two of its commands leaves it with one of the two builds that
/// were verified, never with a third outcome.
#[test]
fn an_ordinary_start_racing_a_manual_restore_runs_one_of_the_verified_builds() {
    let ordinary = |install: &Install, fault: &Fault| {
        install.reset();
        let mut command = install.command(&launcher_path(&install.image), "bin-all", fault);
        assert!(!install.finish(retry_text_busy(|| command.spawn()).unwrap()));
        install.ran()
    };
    for recorded in [true, false] {
        let install = Install::new(recorded);
        install.updated();
        assert_eq!(ordinary(&install, &Fault::default()), ["unpacked-124"]);
        let calls = install.calls();
        // No checksum and no change to the disk on the way.
        for line in install.trace().lines() {
            let tool = line.split(' ').next().unwrap();
            assert!(tool != "sha256sum" && !WRITERS.contains(&tool), "{line}");
        }
        for step in 1..=calls {
            let install = Install::new(recorded);
            install.updated();
            let ran = ordinary(&install, &Fault::at("RACE_AT", step));
            assert_eq!(install.installed(), OLD, "the restore ran");
            assert!(
                ran == ["unpacked-123"] || ran == ["unpacked-124"],
                "step {step}, recorded {recorded}: {ran:?}"
            );
        }
    }
}

/// `okilum-launch` as main wrote it before #4238.
fn older_launcher(install: &Install) -> PathBuf {
    let launcher = launcher_path(&install.image);
    let text = include_str!("okilum-launch-before-4238.txt").replace(
        "@TARGET@",
        &shell_single_quote(install.image.to_str().unwrap()),
    );
    fs::write(&launcher, text).unwrap();
    validate_owned_launcher(&launcher).unwrap();
    launcher
}

fn launcher_is_current(install: &Install) -> bool {
    fs::read_to_string(launcher_path(&install.image)).unwrap()
        == launcher_script(&install.image).unwrap()
}

/// The published build's helper holds the update lock while the new build
/// confirms, with the published launcher installed.
#[test]
fn confirming_under_the_old_helpers_lock_refreshes_its_launcher() {
    const NAME: &str =
        "recovery::rollback_tests::confirming_under_the_old_helpers_lock_refreshes_its_launcher";
    if std::env::var_os("OKILUM_TEST_CONFIRM").is_some() {
        assert!(crate::confirm_startup("5011", &"a".repeat(40)).unwrap());
        return;
    }
    let install = Install::new(true);
    let stage = install.swapped(NEW);
    older_launcher(&install);
    let release = serde_json::json!({
        "schema": 1, "platform": "linux-appimage", "channel": "beta",
        "build": 5011, "version": "0.1.5011", "source": "a".repeat(40),
        "filename": crate::IMAGE, "sha256": crate::sha(&install.image).unwrap(),
        "size": 100, "key": format!("okilum/linux/builds/5011/{}", crate::IMAGE),
        "fingerprint": crate::FINGERPRINT, "provenance_sha256": "c".repeat(64),
    });
    fs::write(stage.join("expected.json"), release.to_string()).unwrap();
    let lock = crate::update_lock(&install.image).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", NAME, "--nocapture"])
        .env("OKILUM_TEST_CONFIRM", "1")
        .env("APPIMAGE", &install.image)
        .env("OKILUM_APPIMAGE_UPDATE_RECEIPT", &stage)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stage.join("started").is_file());
    assert!(install.state().exists(), "the commit is the helper's");
    assert!(launcher_is_current(&install));
    drop(lock);
    install.assert_starts(NEW, &Fault::default(), "after the upgrade");
}

/// Arming the next update, in the session that confirmed the last one.
#[test]
fn arming_replaces_an_older_launcher_or_refuses() {
    let install = Install::new(true);
    let staged = || {
        // Another test's fork can hold the lock for a moment after its release.
        let lock = acquire_lock_wait(&install.image, Duration::from_secs(5));
        let directory = crate::stage_directory(&install.image).unwrap();
        copy(
            &format!("image-{NEW}"),
            &directory.path().join("new.AppImage"),
        );
        let release: crate::Release = serde_json::from_value(serde_json::json!({
            "schema": 1, "platform": "linux-appimage", "channel": "beta",
            "build": NEW, "version": "0.1.124", "source": "a".repeat(40),
            "filename": crate::IMAGE,
            "sha256": crate::sha(&directory.path().join("new.AppImage")).unwrap(),
            "size": 100, "key": format!("okilum/linux/builds/124/{}", crate::IMAGE),
            "fingerprint": crate::FINGERPRINT, "provenance_sha256": "c".repeat(64),
        }))
        .unwrap();
        crate::Staged {
            directory,
            target: crate::Target::open(&install.image).unwrap(),
            release,
            _lock: lock.unwrap().unwrap(),
        }
    };
    let launcher = older_launcher(&install);
    let before = fs::read(&launcher).unwrap();
    let busy = crate::installation::lock_install_if_managed(&install.image).unwrap();
    let error = staged().record_transaction().unwrap_err();
    assert!(format!("{error:#}").contains("launcher"), "{error:#}");
    assert_eq!(fs::read(&launcher).unwrap(), before);
    assert!(!install.data(".appimage-build-incoming").exists());
    drop(busy);

    let staged = staged();
    staged.record_transaction().unwrap();
    assert!(launcher_is_current(&install));
    let receipt = |name: &str| fs::read_to_string(staged.directory.path().join(name)).unwrap();
    assert_eq!(receipt("previous-unpacked-build"), "123");
    assert_eq!(receipt("expected-build"), "124");
}

/// The very first update to a build with #4238 fails: helper and launcher are
/// both older, so the launcher starts the failed build once more. That build
/// hands over to the installed one.
#[test]
fn a_failed_build_started_by_an_older_launcher_hands_over() {
    let install = Install::new(true);
    install.restored(NEW);
    older_launcher(&install);
    let failed = install.data(&format!("unpacked/{NEW}/usr/bin/okilum"));
    let status = Command::new("cp")
        .arg("-f")
        .arg(std::env::current_exe().unwrap())
        .arg(&failed)
        .status()
        .unwrap();
    assert!(status.success());
    let mut fault = Fault::default();
    fault
        .env
        .push((CHILD, install.home().display().to_string()));
    fault.env.push(("OKILUM_TEST_BUILD", NEW.to_string()));
    for _ in 0..2 {
        assert_eq!(
            install.start(How::Launcher, &CHILD_ARGS, &fault).unwrap(),
            ["unpacked-123"]
        );
    }
    // Only a committed record may do that: an unconfirmed update has none.
    let exe = install.data(&format!("unpacked/{OLD}/usr/bin/okilum"));
    assert!(is_replaced_runtime(&install.image, &failed));
    assert!(!is_replaced_runtime(&install.image, &exe));
    install.swapped(OLD);
    assert!(!is_replaced_runtime(&install.image, &exe));
}

/// The background unpack after a restore only repairs the selection.
#[test]
fn publishing_an_existing_tree_does_not_extract_again() {
    let install = Install::new(true);
    copy(&format!("image-{OLD}"), &install.data("x"));
    let mut magic = vec![0u8; 64];
    magic[..4].copy_from_slice(b"\x7fELF");
    magic[8..11].copy_from_slice(b"AI\x02");
    fs::write(&install.image, magic).unwrap();
    crate::installation::write_build_record(&install.data(".appimage-build"), OLD, &install.image)
        .unwrap();
    crate::unpacked::remove_active(&install.image).unwrap();
    // An extract would fail: this image cannot run.
    let published =
        crate::installation::publish_managed_unpacked(&install.home(), &install.image, OLD)
            .unwrap();
    assert_eq!(published, None);
    assert_eq!(install.active(), Some(OLD));
}
