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
const LEGACY_LAST: u64 = 8784;
const SEALED_OLD: u64 = 8785;
const SEALED_NEW: u64 = 8786;
const CHECKPOINT: &str = "OKILUM_TEST_CHECKPOINT";
/// Tools through which the scripts change the disk.
const WRITERS: [&str; 5] = ["mv", "rm", "sync", "mktemp", "mkdir"];

/// `OKILUM_TEST_CHECKPOINT` is `crash:<step>` or `fail:<step>`.
pub(crate) fn checkpoint(step: &str) -> std::io::Result<()> {
    let fault = std::env::var(CHECKPOINT).unwrap_or_default();
    let Some((kind, _)) = fault.split_once(':').filter(|(_, at)| *at == step) else {
        return Ok(());
    };
    File::create(PathBuf::from(std::env::var_os("OUT").unwrap()).join("fired")).unwrap();
    if kind == "crash" {
        unsafe { libc::_exit(99) }
    }
    Err(std::io::Error::from_raw_os_error(libc::EIO))
}

const WRAPPER: &str = r#"#!/bin/sh
name=${0##*/}
n=0
[ ! -e "$OUT/calls" ] || read -r n < "$OUT/calls"
n=$((n+1))
[ -z "${COUNT:-}" ] || echo "$n" > "$OUT/calls"
echo "$name $*" >> "$OUT/trace" 2>/dev/null
case $n in "${CRASH_AT:-}"|"${RACE_AT:-}"|"${FAIL_AT:-}") : > "$OUT/fired" ;; esac
if [ "$n" = "${CRASH_AT:-}" ]; then : > "$OUT/crashed"; exec /usr/bin/sleep 60; fi
if [ "$n" = "${RACE_AT:-}" ]; then
    # A complete manual restore between two commands of an ordinary start.
    env -u COUNT -u RACE_AT "$LAUNCHER" --restore-previous-update >/dev/null 2>&1
    /usr/bin/rm -f "$OUT"/ran-*
fi
if [ "$n" = "${USER_AT:-}" ]; then
    # The user opens Okilum here, once or more. fd 9 is the helper's lock.
    : > "$OUT/fired"
    for _ in ${USERS:-1}; do
        env -u COUNT -u USER_AT "$LAUNCHER" >/dev/null 2>&1 </dev/null 9>&- &
        user=$!
        i=0
        while [ -z "${SLOW:-}" ] && [ ! -e "$OUT/owner-123" ] && [ "$i" -lt 20 ] &&
            kill -0 "$user" 2>/dev/null; do i=$((i+1)); /usr/bin/sleep 0.1; done
    done
fi
[ "$n" != "${FAIL_AT:-}" ] || exit 1
case "${FAIL_RESTORE:-}:$name:$*" in 1:mv:*/previous.AppImage*) : > "$OUT/fired"; exit 1 ;; esac
case " ${FAILING:-} " in *" $name "*)
    if [ -e "$OUT/armed" ]; then : > "$OUT/fired"; exit 1; fi ;;
esac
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
            // A build as the instance lock sees it: the owner stays open, any other
            // start hands its request over. The user's start can be slow.
            let instance = |build: u64| {
                format!(
                    "if [ -n \"${{INSTANCE:-}}\" ]; then\n\
                     update=${{OKILUM_APPIMAGE_UPDATE_RECEIPT:-}}\n\
                     [ -n \"$update\" ] || [ -z \"${{SLOW:-}}\" ] || /usr/bin/sleep \"$SLOW\"\n\
                     exec 7>\"$OUT/instance.lock\"\n\
                     if ! /usr/bin/flock -n 7; then\n\
                     echo {build} >> \"$OUT/handed-over\"\n\
                     [ -z \"$update\" ] || exit {}\nexit 0\nfi\n\
                     : > \"$OUT/owner-{build}\"\n\
                     [ -z \"$update\" ] || : > \"$update/started\"\n\
                     while [ ! -e \"$OUT/quit\" ]; do /usr/bin/sleep 0.3; done\n\
                     exit 0\nfi\n",
                    crate::HANDED_OVER_EXIT
                )
            };
            let confirm = "if [ -n \"${OKILUM_APPIMAGE_UPDATE_RECEIPT:-}\" ]; then\n\
                 : > \"$OUT/armed\"\n\
                 while [ -n \"${HOLD:-}\" ] && [ ! -e \"$OUT/go\" ]; do /usr/bin/sleep 0.02; done\n\
                 [ -n \"${CONFIRM:-}\" ] || exit 42\n\
                 : > \"$OKILUM_APPIMAGE_UPDATE_RECEIPT/started\"\nfi\n";
            for (build, rest) in [
                (OLD, "[ -z \"${OLD_STATUS:-}\" ] || exit \"$OLD_STATUS\"\n"),
                (NEW, confirm),
                (LEGACY_LAST, ""),
                (SEALED_OLD, ""),
                (SEALED_NEW, confirm),
            ] {
                let runtime = tree(build, &(instance(build) + rest));
                let tree = root.join(format!("tree-{build}"));
                script(tree.join("usr/bin/okilum"), runtime.clone());
                script(tree.join("usr/lib/libsample one.so"), "library".into());
                script(tree.join("usr/lib/okilum/helper"), "helper".into());
                script(tree.join("usr/share/doc/.hidden"), "doc".into());
                fs::write(tree.join(".DirIcon"), "").unwrap();
                std::os::unix::fs::symlink("usr/bin/okilum", tree.join("AppRun")).unwrap();
                crate::unpacked::seal_tree(&tree, build).unwrap();
                script(
                    root.join(format!("image-{build}")),
                    format!(
                        "#!/bin/sh\nif [ \"$1\" = --appimage-extract ]; then\n\
                         /usr/bin/mkdir -p squashfs-root/usr/bin squashfs-root/usr/lib/okilum squashfs-root/usr/share/doc\n\
                         printf helper > squashfs-root/usr/lib/okilum/helper\n\
                         printf doc > squashfs-root/usr/share/doc/.hidden\n\
                         printf library > 'squashfs-root/usr/lib/libsample one.so'\n\
                         : > squashfs-root/.DirIcon\n\
                         /usr/bin/ln -s usr/bin/okilum squashfs-root/AppRun\n\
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
            // Real df unless a test simulates a specific available-KiB count.
            for bin in ["bin", "bin-all"] {
                script(
                    root.join(bin).join("df"),
                    "#!/bin/sh\nif [ -n \"${FAKE_DF_UNREADABLE:-}\" ]; then\n\
                     : > \"$OUT/df-called\"\nprintf 'unreadable\\n'\nexit 0\nfi\n\
                     if [ -n \"${FAKE_DF_AVAIL_KIB:-}\" ]; then\n\
                     printf 'Filesystem 1024-blocks Used Available Capacity Mounted on\\n\
                     tmpfs 1048576 0 %s 1%% /tmp\\n' \"$FAKE_DF_AVAIL_KIB\"\n\
                     exit 0\nfi\nexec /usr/bin/df \"$@\"\n"
                        .into(),
                );
            }
            // A noexec mount needs root: without the mode bit the kernel answers alike.
            for bin in ["bin", "bin-all"] {
                script(
                    root.join(bin).join("chmod"),
                    "#!/bin/sh\n[ -z \"${FAKE_NOEXEC:-}\" ] || exit 0\nexec /usr/bin/chmod \"$@\"\n"
                        .into(),
                );
            }
            // Reached only by a test that sets DISPLAY.
            script(
                root.join("bin/notify-send"),
                "#!/bin/sh\necho \"$*\" >> \"$OUT/notice\"\n".into(),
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
    /// No fault, but the commands are counted.
    fn count() -> Self {
        Self::at("COUNT_ONLY", 0)
    }
    /// A fault at one place has to happen there; otherwise the case is empty.
    fn must_fire(&self) -> bool {
        self.env.iter().any(|(key, value)| {
            matches!(
                *key,
                "CRASH_AT" | "FAIL_AT" | "RACE_AT" | "USER_AT" | "FAIL_RESTORE"
            ) || *key == CHECKPOINT && !value.is_empty()
        })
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

/// How the installation came about.
#[derive(Clone, Copy, Debug, Default)]
struct Origin {
    /// Build 123 had no bound record when the update was armed.
    unrecorded: bool,
    /// After the update the installed file was replaced by an identical copy,
    /// as a backup does: same bytes and mtime, another inode.
    copied: bool,
    /// The trees were unpacked by builds that wrote no proof into them.
    unsealed: bool,
}
const RECORDED: Origin = Origin {
    unrecorded: false,
    copied: false,
    unsealed: false,
};
const UNRECORDED: Origin = Origin {
    unrecorded: true,
    ..RECORDED
};
const COPIED: Origin = Origin {
    copied: true,
    ..RECORDED
};
const UNSEALED: Origin = Origin {
    unsealed: true,
    ..RECORDED
};

struct Install {
    dir: tempfile::TempDir,
    image: PathBuf,
    origin: Origin,
    old: u64,
    new: u64,
}
impl Install {
    /// Build 123, unpacked and active.
    fn new(origin: Origin) -> Self {
        Self::with_builds(origin, OLD, NEW)
    }
    fn with_builds(origin: Origin, old: u64, new: u64) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("home/.local/share/okilum");
        fs::create_dir_all(data.join("unpacked")).unwrap();
        let image = data.join("Okilum.AppImage");
        copy(&format!("image-{old}"), &image);
        copy(
            &format!("tree-{old}"),
            &data.join(format!("unpacked/{old}")),
        );
        fs::write(data.join(".appimage-owner"), "Okilum managed AppImage v1\n").unwrap();
        if origin.unsealed {
            fs::remove_file(data.join(format!("unpacked/{old}/.okilum-tree"))).unwrap();
        }
        if !origin.unrecorded {
            crate::installation::write_build_record(&data.join(".appimage-build"), old, &image)
                .unwrap();
        }
        crate::unpacked::write_active_record(&image, old).unwrap();
        write_launcher(&launcher_path(&image), &image).unwrap();
        Self {
            dir,
            image,
            origin,
            old,
            new,
        }
    }
    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }
    fn data(&self, name: &str) -> PathBuf {
        self.image.with_file_name(name)
    }
    fn tree(&self, build: u64) -> PathBuf {
        self.data(&format!("unpacked/{build}"))
    }
    fn sealed(&self, build: u64) -> bool {
        self.tree(build).join(".okilum-tree").exists()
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
        [self.old, self.new]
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
        copy(&format!("image-{}", self.new), &stage.join("new.AppImage"));
        crate::installation::note_incoming(&self.image, &stage.join("new.AppImage"), self.new)
            .unwrap();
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
                self.old,
                &stage.join("previous.AppImage"),
            )
            .unwrap();
            receipt("previous-build", &self.old.to_string());
        }
        receipt("expected-build", &self.new.to_string());
        crate::unpacked::record_previous_unpacked_build(&stage, self.old).unwrap();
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
        if !self.tree(self.new).exists() {
            copy(&format!("tree-{}", self.new), &self.tree(self.new));
            // Its proof goes in when the build has confirmed.
            fs::remove_file(self.tree(self.new).join(".okilum-tree")).unwrap();
        }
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
        let stage = self.swapped(self.new);
        if !self.origin.unsealed {
            copy(
                &format!("tree-{}/.okilum-tree", self.new),
                &self.tree(self.new),
            );
        }
        fs::write(stage.join("started"), "startup confirmed\n").unwrap();
        commit_and_clear_state(&stage, &self.image, self.image.parent().unwrap()).unwrap();
        assert_eq!(
            (self.installed(), self.active()),
            (self.new, Some(self.new))
        );
        if self.origin.copied {
            let copied = self.data("copied");
            let status = Command::new("cp")
                .args(["-p", "--"])
                .args([&self.image, &copied])
                .status()
                .unwrap();
            assert!(status.success());
            fs::rename(&copied, &self.image).unwrap();
            assert_eq!(
                crate::installation::recorded_build_for(&self.image),
                None,
                "the copy has no bound record"
            );
        }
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
        for name in ["calls", "trace", "crashed", "fired"] {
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
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("stuck: {}", self.trace());
            }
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
        let said = File::create(self.dir.path().join("said")).unwrap();
        if !fault.full_disk {
            command.stderr(said);
        }
        let child = retry_text_busy(|| command.spawn()).unwrap();
        let crashed = self.finish(child);
        self.assert_fired(fault);
        if crashed {
            return None;
        }
        let ran = self.ran();
        (!ran.is_empty()).then_some(ran)
    }

    fn fired(&self) -> bool {
        self.dir.path().join("fired").exists()
    }
    fn assert_fired(&self, fault: &Fault) {
        assert!(
            !fault.must_fire() || self.fired(),
            "{fault:?} never happened: {}",
            self.trace()
        );
    }

    /// Consecutive starts, both ways of starting, run only `build`: from its
    /// tree, or as the AppImage itself if nothing proves the tree complete.
    fn assert_starts(&self, build: u64, fault: &Fault, context: &str) {
        for how in [How::Launcher, How::Rust, How::Launcher] {
            let proven = self.sealed(build) || self.active() == Some(build);
            let ran = self.start(how, &[], fault).unwrap_or_default();
            let mut expected = vec![format!("unpacked-{build}")];
            if !proven && ran == [format!("image-{build}")] {
                continue;
            }
            if ran.first().is_some_and(|ran| ran.starts_with("continued")) {
                // The installed AppImage was started directly and is right.
                expected = vec![format!("continued-{build}")];
            }
            assert_eq!(
                ran,
                expected,
                "{context}, {how:?} start; installed {}, active {:?}, said {:?}, trace:\n{}",
                self.installed(),
                self.active(),
                fs::read_to_string(self.dir.path().join("said")).unwrap_or_default(),
                self.trace()
            );
        }
    }

    /// Run the real APPLY helper. The new build confirms, or exits first.
    fn update(&self, confirm: bool, fault: &Fault) -> (PathBuf, bool) {
        self.reset();
        let stage = self.arm();
        fs::remove_file(self.dir.path().join("armed")).ok();
        // Another test's fork can hold the lock for a moment after its release.
        let lock = acquire_lock_wait(&self.image, Duration::from_secs(5))
            .unwrap()
            .unwrap();
        let log = File::create(stage.join("apply.log")).unwrap();
        let mut command = crate::helper_command(crate::apply_script());
        command
            .env("OUT", self.dir.path())
            .env("LAUNCHER", launcher_path(&self.image))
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
        self.assert_fired(fault);
        self.wait_for_probe();
        (stage, crashed)
    }

    /// The probe outlives a helper that failed until it looks for it again, and
    /// a killed one is there until it is reaped. A start in these milliseconds
    /// rightly says that the update has not opened a window yet, and starts
    /// nothing (#4445). These tests ask about the starts after that.
    fn wait_for_probe(&self) {
        let state = fs::read_to_string(self.state()).unwrap_or_default();
        let probe = state.lines().find_map(|l| l.strip_prefix("probe_pid="));
        let Some(probe) = probe.filter(|pid| *pid != "0") else {
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while Path::new("/proc").join(probe).exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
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
        Ok("image-command") => {
            use std::os::unix::process::CommandExt;
            panic!("{}", image_command(&image, &[], None).exec());
        }
        Ok("restore") => match restore_previous_update(&image).map(|_| ()) {
            Ok(()) => return,
            Err(error) => format!("refused {error:#}").replace('/', "_"),
        },
        _ => match enter_managed(&home, &image, build, None) {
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

/// Kill the run before each command that changes the disk, and let each fail.
/// The commands are counted for every case on its own, by a run without a fault.
fn sweep<C: Copy + std::fmt::Debug + Sync>(
    cases: &[C],
    prepare: impl Fn(C) -> Install + Sync,
    run: impl Fn(&Install, C, &Fault) + Sync,
    check: impl Fn(&Install, C, &str) + Sync,
) {
    let mut faults = Vec::new();
    for &case in cases {
        let install = prepare(case);
        run(&install, case, &Fault::count());
        let calls = install.calls();
        assert!(calls > 5, "{case:?}: {}", install.trace());
        check(&install, case, "no fault");
        for step in 1..=calls {
            faults.push((case, "CRASH_AT", step));
            faults.push((case, "FAIL_AT", step));
        }
    }
    each(&faults, |&(case, key, step)| {
        let install = prepare(case);
        run(&install, case, &Fault::at(key, step));
        let context = format!("{case:?}, {key} {step}: {}", install.trace());
        check(&install, case, &context);
    });
}

const NONE: Fault = Fault {
    env: Vec::new(),
    full_disk: false,
};

#[test]
fn a_failed_update_interrupted_at_any_step_never_runs_again() {
    // Each sweep forks from eight workers while other sweeps write launchers.
    // Keep their descriptor tables separate without serializing the cases.
    if crate::tests::run_in_child(
        "recovery::rollback_tests::a_failed_update_interrupted_at_any_step_never_runs_again",
    ) {
        return;
    }
    for origin in [RECORDED, UNSEALED] {
        let install = Install::new(origin);
        install.update(false, &NONE);
        assert_eq!(install.ran(), ["unpacked-123", "unpacked-124"]);
        assert_eq!((install.installed(), install.active()), (OLD, Some(OLD)));
        assert!(!install.state().exists());
        assert!(!install.sealed(NEW), "nothing vouches for a failed build");
    }
    sweep(
        &[RECORDED, UNRECORDED, UNSEALED],
        Install::new,
        |install, _, fault| {
            install.update(false, fault);
        },
        |install, _, context| install.assert_starts(OLD, &NONE, context),
    );
}

#[test]
fn a_confirmed_update_interrupted_at_any_step_keeps_running() {
    if crate::tests::run_in_child(
        "recovery::rollback_tests::a_confirmed_update_interrupted_at_any_step_keeps_running",
    ) {
        return;
    }
    let install = Install::new(RECORDED);
    install.update(true, &NONE);
    assert_eq!(install.ran(), ["unpacked-124"]);
    assert_eq!((install.installed(), install.active()), (NEW, Some(NEW)));
    assert!(!install.state().exists());
    // The proof that the shell wrote convinces Rust without the selection.
    crate::unpacked::remove_active(&install.image).unwrap();
    assert!(crate::unpacked::tree_ready(&install.image, NEW));
    install.assert_starts(NEW, &NONE, "sealed tree, no selection");

    sweep(
        &[RECORDED, UNRECORDED],
        Install::new,
        |install, _, fault| {
            install.update(true, fault);
        },
        |install, _, context| {
            let started = crate::owned_stages(&install.image)
                .unwrap()
                .iter()
                .any(|stage| stage.join("started").exists());
            install.assert_starts(if started { NEW } else { OLD }, &NONE, context);
        },
    );
}

/// The disk is full once the new build runs: it was unpacked, so it has to go
/// on starting from its tree.
#[test]
fn a_build_confirmed_on_a_full_disk_keeps_its_tree() {
    let install = Install::new(RECORDED);
    let full = Fault::failing("", true);
    install.update(true, &full);
    assert!(install.sealed(NEW));
    for _ in 0..2 {
        assert_eq!(
            install.start(How::Launcher, &[], &full).unwrap(),
            ["unpacked-124"]
        );
    }
    install.assert_starts(NEW, &NONE, "after a full disk");
}

/// Failures that do not go away: the helper's own relaunch and every later
/// start still run the previous build.
#[test]
fn a_rollback_starts_the_previous_build_while_syncs_removals_or_writes_fail() {
    let mut cases = Vec::new();
    for origin in [RECORDED, UNRECORDED, UNSEALED] {
        for (tools, full) in [
            ("sync", false),
            ("rm", false),
            ("", true),
            ("sync rm", true),
        ] {
            cases.push((origin, tools, full));
        }
    }
    each(&cases, |&(origin, tools, full)| {
        let context = format!("failing {tools:?}, full {full}, {origin:?}");
        let fault = Fault::failing(tools, full);
        let install = Install::new(origin);
        install.update(false, &fault);
        assert!(tools.is_empty() || install.fired(), "{context}");
        assert_eq!(install.installed(), OLD, "{context}");
        assert_eq!(
            install.ran(),
            ["unpacked-123", "unpacked-124"],
            "{context}: the helper relaunches the previous build"
        );
        install.assert_starts(OLD, &fault, &context);
        assert_eq!(install.active(), Some(OLD), "{context}");
        // Repaired once the disk works again.
        install.assert_starts(OLD, &NONE, &context);
        assert!(!install.state().exists(), "{context}");
    });
}

/// The defect of #4238 as a helper from before it leaves it: the previous
/// AppImage is back, the failed build is still selected.
#[test]
fn an_interrupted_rollback_of_an_older_helper_does_not_run_the_failed_build() {
    let mut cases = Vec::new();
    for first in [How::Launcher, How::Rust] {
        for origin in [RECORDED, UNRECORDED, UNSEALED] {
            for (tools, full) in [("", false), ("sync", false), ("rm", false), ("", true)] {
                cases.push((first, origin, tools, full));
            }
        }
    }
    each(&cases, |&(first, origin, tools, full)| {
        let context = format!("{first:?}, {origin:?}, failing {tools:?}, full {full}");
        let fault = Fault::failing(tools, full);
        let install = Install::new(origin);
        install.restored(NEW);
        for _ in 0..2 {
            let ran = install.start(first, &[], &fault).unwrap_or_default();
            assert!(
                ran == ["unpacked-123"] || ran == ["continued-123"],
                "{context}: {ran:?}\n{}",
                install.trace()
            );
            // Rust runs none of the tools.
            assert!(
                tools.is_empty() || first == How::Rust || install.fired(),
                "{context}"
            );
        }
    });
}

#[test]
fn a_launcher_restore_interrupted_at_any_step_starts_the_previous_build() {
    if crate::tests::run_in_child(
        "recovery::rollback_tests::a_launcher_restore_interrupted_at_any_step_starts_the_previous_build",
    ) {
        return;
    }
    // Selected: 124 by a helper from before #4238.
    let cases = [
        (RECORDED, OLD),
        (RECORDED, NEW),
        (UNRECORDED, OLD),
        (UNRECORDED, NEW),
        (UNSEALED, NEW),
    ];
    sweep(
        &cases,
        |(origin, active)| {
            let install = Install::new(origin);
            install.swapped(active);
            install
        },
        |install, _, fault| {
            if let Some(ran) = install.start(How::Launcher, &[], fault) {
                assert_eq!(ran, ["unpacked-123"], "{fault:?}: {}", install.trace());
            }
        },
        |install, _, context| {
            install.assert_starts(OLD, &NONE, context);
            assert!(!install.state().exists(), "{context}");
        },
    );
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
        for origin in [RECORDED, UNRECORDED, UNSEALED] {
            for active in [OLD, NEW] {
                cases.push((fault, origin, active));
            }
        }
    }
    each(&cases, |&(name, origin, active)| {
        let context = format!("{name}, {origin:?}, active {active}");
        let fault = if name == "full" {
            Fault::failing("", true)
        } else {
            Fault::checkpoint(name)
        };
        let install = Install::new(origin);
        install.swapped(active);
        let first = install.start(How::Rust, &[], &fault);
        assert_eq!(install.installed(), OLD, "{context}");
        if name.starts_with("crash") {
            assert_eq!(first, None, "{context}");
        } else {
            assert_eq!(first.unwrap(), ["unpacked-123"], "{context}");
        }
        install.assert_starts(OLD, &NONE, &context);
        assert!(!install.state().exists(), "{context}");
    });
}

/// The restored AppImage cannot be started: stop, never go on as the failed build.
#[test]
fn a_rust_restore_does_not_continue_as_the_failed_build() {
    let install = Install::new(UNRECORDED);
    install.swapped(NEW);
    fs::remove_dir_all(install.tree(OLD)).unwrap();
    let stage = referenced_stage(&install.image).unwrap().unwrap();
    fs::set_permissions(
        stage.join("previous.AppImage"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let ran = install.start(How::Rust, &[], &NONE).unwrap_or_default();
    assert_eq!(install.installed(), OLD);
    assert!(
        ran[0].starts_with("exit Cannot launch restored AppImage"),
        "{ran:?}"
    );
}

/// The installations a manual restore can meet.
const RESTORED_FROM: [Origin; 6] = [
    RECORDED,
    UNRECORDED,
    COPIED,
    UNSEALED,
    Origin {
        unrecorded: true,
        ..COPIED
    },
    Origin {
        unsealed: true,
        ..COPIED
    },
];

fn updated(origin: Origin) -> Install {
    let install = Install::new(origin);
    install.updated();
    install
}

/// A user restores the previous version. Before the rename the confirmed
/// build runs, after it the restored one.
#[test]
fn a_manual_launcher_restore_interrupted_at_any_step_starts_the_installed_build() {
    if crate::tests::run_in_child(
        "recovery::rollback_tests::a_manual_launcher_restore_interrupted_at_any_step_starts_the_installed_build",
    ) {
        return;
    }
    sweep(
        &RESTORED_FROM,
        updated,
        |install, _, fault| {
            if let Some(ran) = install.start(How::Launcher, &[RESTORE_FLAG], fault) {
                assert_eq!(ran, ["unpacked-123"], "{fault:?}: {}", install.trace());
                assert_eq!(install.installed(), OLD);
            }
        },
        |install, _, context| {
            if context == "no fault" {
                assert_eq!((install.installed(), install.active()), (OLD, Some(OLD)));
            }
            install.assert_starts(install.installed(), &NONE, context);
        },
    );
}

#[test]
fn a_manual_rust_restore_interrupted_at_any_step_starts_the_installed_build() {
    let mut cases = Vec::new();
    for origin in RESTORED_FROM {
        for (step, installed) in [
            ("", OLD),
            ("crash:bound", NEW),
            ("crash:restore", NEW),
            ("fail:restore", NEW),
            ("crash:sync", OLD),
            ("fail:sync", OLD),
            ("crash:record", OLD),
        ] {
            cases.push((origin, step, installed));
        }
    }
    each(&cases, |&(origin, step, installed)| {
        let install = updated(origin);
        let mut fault = Fault::checkpoint(step);
        fault.env.push(("OKILUM_TEST_ENTRY", "restore".into()));
        install.start(How::Rust, &[], &fault);
        let context = format!("{step}, {origin:?}");
        assert_eq!(install.installed(), installed, "{context}");
        install.assert_starts(installed, &NONE, &context);
    });
}

/// Receipts that name different builds: with the final rename failing as well,
/// the wrong one would stay bound to the installed file. The restore is refused
/// before it changes anything; receipts that agree still restore.
#[test]
fn a_manual_launcher_restore_with_contradictory_receipts_changes_nothing() {
    contradictory_receipts(How::Launcher);
}

#[test]
fn a_manual_rust_restore_with_contradictory_receipts_changes_nothing() {
    contradictory_receipts(How::Rust);
}

fn contradictory_receipts(how: How) {
    let write = |path: PathBuf, text: &str| fs::write(path, text).unwrap();
    let release = |install: &Install, stage: &Path, build: u64| {
        let json = serde_json::json!({
            "schema": 1, "platform": "linux-appimage", "channel": "beta",
            "build": build, "version": "0.1.124", "source": "a".repeat(40),
            "filename": crate::IMAGE, "sha256": crate::sha(&install.image).unwrap(),
            "size": 100, "key": format!("okilum/linux/builds/124/{}", crate::IMAGE),
            "fingerprint": crate::FINGERPRINT, "provenance_sha256": "c".repeat(64),
        });
        write(stage.join("expected.json"), &json.to_string());
    };
    let cases = [
        "expected-build",
        "expected.json",
        "record",
        "previous-build",
        "none",
    ];
    for origin in [RECORDED, COPIED] {
        for case in cases {
            let context = format!("{case}, {origin:?}, {how:?}");
            let install = Install::new(origin);
            let stage = install.updated();
            release(
                &install,
                &stage,
                if case == "expected.json" { OLD } else { NEW },
            );
            match case {
                "expected-build" => write(stage.join(case), "123"),
                "previous-build" => write(stage.join(case), "122"),
                "record" => crate::installation::write_build_record(
                    &install.data(".appimage-build"),
                    OLD,
                    &install.image,
                )
                .unwrap(),
                _ => {}
            }
            let records = || {
                [
                    ".appimage-build",
                    ".appimage-build-incoming",
                    ".unpacked-active",
                ]
                .map(|name| fs::read(install.data(name)).ok())
            };
            let before = records();
            let consistent = case == "none";
            // The control restores; the others would reach a failing rename.
            let mut fault = Fault::default();
            let mut command = match how {
                How::Launcher => {
                    if !consistent {
                        fault.env.push(("FAIL_RESTORE", "1".into()));
                    }
                    let launcher = launcher_path(&install.image);
                    let mut command = install.command(&launcher, "bin", &fault);
                    command.arg(RESTORE_FLAG);
                    command
                }
                How::Rust => {
                    fault.env.push(("OKILUM_TEST_ENTRY", "restore".into()));
                    fault.env.push(("OKILUM_TEST_BUILD", NEW.to_string()));
                    fault
                        .env
                        .push((CHILD, install.home().display().to_string()));
                    if !consistent {
                        fault.env.push((CHECKPOINT, "fail:restore".into()));
                    }
                    let exe = std::env::current_exe().unwrap();
                    let mut command = install.command(&exe, "bin", &fault);
                    command.args(CHILD_ARGS).env("APPIMAGE", &install.image);
                    command
                }
            };
            install.reset();
            command.stderr(Stdio::piped());
            let output = retry_text_busy(|| command.output()).unwrap();
            if consistent {
                assert_eq!(install.installed(), OLD, "{context}");
                install.assert_starts(OLD, &NONE, &context);
                continue;
            }
            assert_eq!(install.installed(), NEW, "{context}");
            assert_eq!(records(), before, "{context}");
            assert!(!install.fired(), "{context}: refused before the rename");
            let said = format!(
                "{}{:?}",
                String::from_utf8_lossy(&output.stderr),
                install.ran()
            );
            assert!(
                said.contains("disagree; nothing was changed"),
                "{context}: {said}"
            );
            if case != "record" {
                install.assert_starts(NEW, &NONE, &context);
            }
        }
    }
}

/// A malformed receipt counts as absent, never as the number it starts with:
/// the intact record next to it names the restored build.
#[test]
fn an_automatic_rollback_ignores_a_malformed_previous_build() {
    for how in [How::Rust, How::Launcher] {
        for malformed in ["124 123", "124\n123", "124x", "+124", ""] {
            let context = format!("{how:?}, {malformed:?}");
            let install = Install::new(RECORDED);
            let stage = install.swapped(OLD);
            // Both trees can run, so the record alone decides.
            copy(&format!("tree-{NEW}/.okilum-tree"), &install.tree(NEW));
            fs::write(stage.join("previous-build"), malformed).unwrap();
            let ran = install.start(how, &[], &NONE).unwrap();
            assert_eq!(ran, ["unpacked-123"], "{context}");
            assert_eq!(install.installed(), OLD, "{context}");
            assert_eq!(
                crate::installation::committed_build(&install.image),
                Some(OLD),
                "{context}"
            );
            install.assert_starts(OLD, &NONE, &context);
        }
    }
}

const BAD_IDENTITY: &str = "124 bad mtime nsec inode";

/// A record whose identity is not made of numbers counts as absent as well, and
/// it does not replace the record that the installation has.
#[test]
fn an_automatic_rollback_ignores_a_record_with_a_malformed_identity() {
    for how in [How::Rust, How::Launcher] {
        for recorded in [true, false] {
            let context = format!("{how:?}, recorded {recorded}");
            let install = Install::new(RECORDED);
            let stage = install.swapped(OLD);
            copy(&format!("tree-{NEW}/.okilum-tree"), &install.tree(NEW));
            fs::write(stage.join("previous-build-record"), BAD_IDENTITY).unwrap();
            if !recorded {
                fs::remove_file(install.data(".appimage-build")).unwrap();
            }
            let ran = install.start(how, &[], &NONE).unwrap();
            assert_eq!(ran, ["unpacked-123"], "{context}");
            if recorded {
                let committed = crate::installation::committed_build(&install.image);
                assert_eq!(committed, Some(OLD), "{context}");
            }
            install.assert_starts(OLD, &NONE, &context);
        }
    }
}

/// Reading a FIFO would block the start for ever; [`Install::finish`] limits it.
#[test]
fn an_automatic_rollback_does_not_read_a_receipt_that_is_no_regular_file() {
    let mut cases = Vec::new();
    for how in [How::Rust, How::Launcher] {
        for name in ["previous-build", "previous-build-record"] {
            cases.push((how, name));
        }
    }
    each(&cases, |&(how, name)| {
        let install = Install::new(RECORDED);
        let receipt = install.swapped(OLD).join(name);
        fs::remove_file(&receipt).unwrap();
        let made = Command::new("mkfifo").arg(&receipt).status().unwrap();
        assert!(made.success());
        let ran = install.start(how, &[], &NONE).unwrap();
        assert_eq!(ran, ["unpacked-123"], "{how:?}, {name}");
        install.assert_starts(OLD, &NONE, name);
    });
}

/// Two well-formed receipts name different builds. The record counts if it is
/// bound to the restored file; a record that the installation already has stays;
/// without either no build is known and the AppImage itself starts.
#[test]
fn an_automatic_rollback_with_contradictory_receipts_starts_the_restored_build() {
    for how in [How::Rust, How::Launcher] {
        for case in ["bound receipt", "bound installation", "nothing bound"] {
            for active in [OLD, NEW] {
                let context = format!("{how:?}, {case}, active {active}");
                let install = Install::new(RECORDED);
                let stage = install.swapped(active);
                copy(&format!("tree-{NEW}/.okilum-tree"), &install.tree(NEW));
                fs::write(stage.join("previous-build"), "124").unwrap();
                if case != "bound receipt" {
                    fs::write(stage.join("previous-build-record"), "123 1 2 3 4").unwrap();
                }
                if case == "nothing bound" {
                    fs::remove_file(install.data(".appimage-build")).unwrap();
                }
                let ran = install.start(how, &[], &NONE).unwrap();
                assert_eq!(install.installed(), OLD, "{context}");
                let recorded = crate::installation::recorded_build_for(&install.image);
                if case == "nothing bound" {
                    assert_eq!(ran, ["image-123"], "{context}");
                    assert_eq!((recorded, install.active()), (None, None), "{context}");
                } else {
                    assert_eq!(ran, ["unpacked-123"], "{context}");
                    assert_eq!(recorded, Some(OLD), "{context}");
                }
                assert!(!install.state().exists(), "{context}");
                if case != "nothing bound" {
                    install.assert_starts(OLD, &NONE, &context);
                    continue;
                }
                for _ in 0..2 {
                    let ran = install.start(How::Launcher, &[], &NONE).unwrap();
                    assert_eq!(ran, ["image-123"], "{context}");
                }
            }
        }
    }
}

/// The launcher removes a selection only if it is ours alone. Any other file
/// stays, and no start reads it.
#[test]
fn a_launcher_restore_leaves_a_selection_that_is_not_ours_alone() {
    for mode in [0o600, 0o644] {
        let install = Install::new(UNRECORDED);
        let stage = install.updated();
        // The previous build is unknown, so the restore has to deselect.
        fs::remove_file(stage.join("previous-unpacked-build")).unwrap();
        let active = install.data(".unpacked-active");
        fs::set_permissions(&active, fs::Permissions::from_mode(mode)).unwrap();
        for args in [&[RESTORE_FLAG][..], &[]] {
            let ran = install.start(How::Launcher, args, &NONE).unwrap();
            assert_eq!(ran, ["image-123"], "{mode:o}, {args:?}");
            assert_eq!(active.exists(), mode != 0o600, "{mode:o}, {args:?}");
        }
    }
}

/// What one side ignores cannot refuse the restore on the other.
#[test]
fn a_manual_restore_ignores_the_same_receipts_in_shell_and_rust() {
    for how in [How::Launcher, How::Rust] {
        for case in [
            "malformed",
            "malformed record",
            "malformed identity",
            "linked receipt",
            "readable receipt",
            "linked record",
        ] {
            let context = format!("{case}, {how:?}");
            let install = Install::new(RECORDED);
            let stage = install.updated();
            let elsewhere = install.dir.path().join("elsewhere");
            match case {
                "malformed" => fs::write(stage.join("previous-build"), "124 123").unwrap(),
                "malformed record" => {
                    fs::write(stage.join("previous-build-record"), "124").unwrap()
                }
                "readable receipt" => {
                    let receipt = stage.join("previous-build");
                    fs::write(&receipt, "124").unwrap();
                    fs::set_permissions(&receipt, fs::Permissions::from_mode(0o644)).unwrap();
                }
                "malformed identity" => {
                    fs::write(stage.join("previous-build-record"), BAD_IDENTITY).unwrap()
                }
                "linked receipt" => {
                    fs::write(&elsewhere, "124").unwrap();
                    fs::remove_file(stage.join("previous-build")).unwrap();
                    std::os::unix::fs::symlink(&elsewhere, stage.join("previous-build")).unwrap();
                }
                _ => {
                    crate::installation::write_build_record(&elsewhere, OLD, &install.image)
                        .unwrap();
                    let record = install.data(".appimage-build");
                    fs::remove_file(&record).unwrap();
                    std::os::unix::fs::symlink(&elsewhere, record).unwrap();
                }
            }
            match how {
                How::Launcher => {
                    install.start(how, &[RESTORE_FLAG], &NONE);
                }
                How::Rust => {
                    let mut fault = Fault::default();
                    fault.env.push(("OKILUM_TEST_ENTRY", "restore".into()));
                    install.start(how, &[], &fault);
                }
            }
            assert_eq!(install.installed(), OLD, "{context}: {:?}", install.ran());
            install.assert_starts(OLD, &NONE, &context);
        }
    }
}

/// A tree that cannot be replaced stays where it was.
#[test]
fn a_failed_replacement_puts_the_old_tree_back() {
    if crate::tests::run_in_child(
        "recovery::rollback_tests::a_failed_replacement_puts_the_old_tree_back",
    ) {
        return;
    }
    let _env = crate::unpacked::test_support::unpack_env_lock();
    let install = Install::new(RECORDED);
    fs::remove_file(install.tree(OLD).join("usr/lib/okilum/helper")).unwrap();
    let data = install.image.parent().unwrap();
    let staging = tempfile::tempdir_in(data).unwrap();
    copy(&format!("tree-{OLD}/."), staging.path());
    // Nothing can be renamed out of this directory; `unpacked` stays writable.
    fs::set_permissions(data, fs::Permissions::from_mode(0o555)).unwrap();
    let result = crate::unpacked::activate_staging(&install.image, staging, OLD);
    fs::set_permissions(data, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(result.is_err());
    assert!(install.tree(OLD).join("usr/bin/okilum").is_file());
}

/// A tree runs only with proof that it is complete; otherwise the AppImage does,
/// and the background unpack replaces the tree.
#[test]
fn an_incomplete_tree_is_never_started_and_gets_replaced() {
    type Damage = fn(&Install);
    let cases: [(&str, bool, Damage); 10] = [
        ("intact", true, |_| {}),
        ("no selection", true, |i| {
            crate::unpacked::remove_active(&i.image).unwrap()
        }),
        ("empty executable", false, |i| {
            File::create(i.tree(OLD).join("usr/bin/okilum")).unwrap();
        }),
        ("missing library", false, |i| {
            fs::remove_file(i.tree(OLD).join("usr/lib/libsample one.so")).unwrap()
        }),
        ("shortened library", false, |i| {
            fs::write(i.tree(OLD).join("usr/lib/libsample one.so"), "lib").unwrap()
        }),
        ("empty proof", false, |i| {
            File::create(i.tree(OLD).join(".okilum-tree")).unwrap();
        }),
        ("proof of another build", false, |i| {
            copy(&format!("tree-{NEW}/.okilum-tree"), &i.tree(OLD));
        }),
        ("no proof, selected", true, |i| {
            fs::remove_file(i.tree(OLD).join(".okilum-tree")).unwrap()
        }),
        ("no proof, not selected", false, |i| {
            fs::remove_file(i.tree(OLD).join(".okilum-tree")).unwrap();
            crate::unpacked::remove_active(&i.image).unwrap();
        }),
        ("no proof, selected, empty executable", false, |i| {
            fs::remove_file(i.tree(OLD).join(".okilum-tree")).unwrap();
            File::create(i.tree(OLD).join("usr/bin/okilum")).unwrap();
        }),
    ];
    let _env = crate::unpacked::test_support::unpack_env_lock();
    for (name, usable, damage) in cases {
        let install = Install::new(RECORDED);
        damage(&install);
        let expected = if usable { "unpacked-123" } else { "image-123" };
        for _ in 0..2 {
            assert_eq!(
                install.start(How::Launcher, &[], &NONE).unwrap_or_default(),
                [expected],
                "{name}: {}",
                install.trace()
            );
        }
        let program = image_command(&install.image, &[], None)
            .get_program()
            .to_owned();
        assert_eq!(program != install.image.as_os_str(), usable, "{name}, Rust");

        assert_eq!(publish(&install).is_some(), !usable, "{name}");
        assert_eq!(install.active(), Some(OLD), "{name}");
        assert!(crate::unpacked::tree_ready(&install.image, OLD), "{name}");
        if !usable {
            // Sealed by Rust, and accepted without the selection.
            crate::unpacked::remove_active(&install.image).unwrap();
            assert!(crate::unpacked::tree_ready(&install.image, OLD), "{name}");
        }
        assert_eq!(
            fs::read_dir(install.data("unpacked")).unwrap().count(),
            1,
            "{name}: nothing is left of the replaced tree"
        );
    }
}

fn type2(image: &Path) {
    let mut magic = vec![0u8; 64];
    magic[..4].copy_from_slice(b"\x7fELF");
    magic[8..11].copy_from_slice(b"AI\x02");
    fs::write(image, magic).unwrap();
}

/// The launcher checks only what a start needs. The rest is checked after the
/// first frame, and the tree is then replaced.
#[test]
fn the_background_unpack_replaces_a_tree_that_misses_other_files() {
    let _env = crate::unpacked::test_support::unpack_env_lock();
    let install = Install::new(RECORDED);
    let missing = install.tree(OLD).join("usr/lib/okilum/helper");
    fs::remove_file(&missing).unwrap();
    assert_eq!(
        install.start(How::Launcher, &[], &NONE).unwrap(),
        ["unpacked-123"]
    );
    assert!(!crate::unpacked::tree_ready(&install.image, OLD));
    assert!(publish(&install).is_some());
    assert!(missing.is_file());
    assert!(crate::unpacked::tree_ready(&install.image, OLD));
}

/// The background unpack of a running AppImage: a type-2 image whose contents
/// come from the test override. The caller holds `unpack_env_lock`.
fn publish(install: &Install) -> Option<PathBuf> {
    publish_build(install, install.old)
}

fn publish_build(install: &Install, build: u64) -> Option<PathBuf> {
    type2(&install.image);
    crate::installation::write_build_record(
        &install.data(".appimage-build"),
        build,
        &install.image,
    )
    .unwrap();
    let source = install.dir.path().join(format!("source-{build}"));
    if source.exists() {
        fs::remove_dir_all(&source).unwrap();
    }
    copy(&format!("tree-{build}"), &source);
    fs::remove_file(source.join(".okilum-tree")).unwrap();
    unsafe { std::env::set_var("OKILUM_TEST_UNPACK_ROOT", &source) };
    let published =
        crate::installation::publish_managed_unpacked(&install.home(), &install.image, build);
    unsafe { std::env::remove_var("OKILUM_TEST_UNPACK_ROOT") };
    published.unwrap()
}

/// A backup copy has another inode. With the owner marker still missing,
/// neither start can rely on a bound record, even after a restore (#4272).
fn partial_backup() -> (Install, PathBuf) {
    let origin = Origin {
        unrecorded: true,
        ..COPIED
    };
    let install = Install::with_builds(origin, SEALED_OLD, SEALED_NEW);
    let stage = install.updated();
    fs::remove_file(install.data(".appimage-owner")).unwrap();
    for build in [SEALED_OLD, SEALED_NEW] {
        fs::remove_file(install.tree(build).join(".okilum-tree")).unwrap();
        fs::remove_file(install.tree(build).join("usr/lib/libsample one.so")).unwrap();
    }
    assert_eq!(install.active(), Some(SEALED_NEW));
    assert_eq!(
        crate::unpacked::read_previous_unpacked_build(&stage),
        Some(SEALED_OLD)
    );
    (install, stage)
}

#[test]
fn partial_backup_selection_alone_cannot_start_the_tree() {
    let _env = crate::unpacked::test_support::unpack_env_lock();
    let (install, _) = partial_backup();
    assert_eq!(
        install.start(How::Launcher, &[], &NONE).unwrap(),
        [format!("image-{SEALED_NEW}")]
    );
    assert_eq!(
        image_command(&install.image, &[], None).get_program(),
        install.image.as_os_str()
    );
}

#[test]
fn partial_backup_stage_alone_cannot_reselect_the_tree() {
    let _env = crate::unpacked::test_support::unpack_env_lock();
    for how in [How::Launcher, How::Rust] {
        let (install, stage) = partial_backup();
        match how {
            How::Launcher => assert_eq!(
                install.start(how, &[RESTORE_FLAG], &NONE).unwrap(),
                [format!("image-{SEALED_OLD}")]
            ),
            How::Rust => {
                restore_previous_update(&install.image).unwrap();
                assert_eq!(
                    image_command(&install.image, &[], Some(&stage)).get_program(),
                    install.image.as_os_str()
                );
            }
        }
        assert_eq!(install.installed(), SEALED_OLD);
        assert_eq!(
            crate::installation::recorded_build_for(&install.image),
            None
        );
        assert_eq!(install.active(), None);
        assert_eq!(
            install.start(How::Launcher, &[], &NONE).unwrap(),
            [format!("image-{SEALED_OLD}")]
        );
    }
}

/// #4272: a build that seals its trees (>= 8785) is never started without
/// `.okilum-tree`, even when `.unpacked-active` names it. After a partial
/// backup copy (proof and a library missing together) both the launcher and
/// Rust fall back to the AppImage, background unpack replaces the tree, and
/// the next start uses it.
#[test]
fn partial_sealed_tree_without_proof_falls_back_and_gets_replaced() {
    type Damage = fn(&Install);
    let cases: [(&str, Damage); 2] = [
        ("proof and library missing", |i| {
            fs::remove_file(i.tree(SEALED_OLD).join(".okilum-tree")).unwrap();
            fs::remove_file(i.tree(SEALED_OLD).join("usr/lib/libsample one.so")).unwrap();
        }),
        ("proof missing alone (old helper install)", |i| {
            fs::remove_file(i.tree(SEALED_OLD).join(".okilum-tree")).unwrap();
        }),
    ];
    let _env = crate::unpacked::test_support::unpack_env_lock();
    for (name, damage) in cases {
        let install = Install::with_builds(RECORDED, SEALED_OLD, SEALED_NEW);
        damage(&install);
        assert_eq!(install.active(), Some(SEALED_OLD), "{name}");

        assert_eq!(
            install.start(How::Launcher, &[], &NONE).unwrap_or_default(),
            [format!("image-{SEALED_OLD}")],
            "{name}: shell launcher must not start unsealed build {SEALED_OLD}"
        );
        let program = image_command(&install.image, &[], None)
            .get_program()
            .to_owned();
        assert_eq!(
            program,
            install.image.as_os_str(),
            "{name}: Rust image_command must fall back to AppImage"
        );
        assert!(
            !crate::unpacked::tree_ready(&install.image, SEALED_OLD),
            "{name}: Rust tree_ready must reject unsealed build {SEALED_OLD}"
        );

        assert!(
            publish_build(&install, SEALED_OLD).is_some(),
            "{name}: background unpack must replace the tree"
        );
        assert!(install.sealed(SEALED_OLD), "{name}: replacement is sealed");
        assert!(
            install
                .tree(SEALED_OLD)
                .join("usr/lib/libsample one.so")
                .is_file(),
            "{name}: missing library restored"
        );
        assert!(
            crate::unpacked::tree_ready(&install.image, SEALED_OLD),
            "{name}: Rust tree_ready after replace"
        );
        // Restore executable stub after type2() so launcher execs the unpacked tree.
        copy(&format!("image-{SEALED_OLD}"), &install.image);
        crate::installation::write_build_record(
            &install.data(".appimage-build"),
            SEALED_OLD,
            &install.image,
        )
        .unwrap();
        assert_eq!(
            install.start(How::Launcher, &[], &NONE).unwrap_or_default(),
            [format!("unpacked-{SEALED_OLD}")],
            "{name}: next shell start must use replaced tree"
        );
        let program = image_command(&install.image, &[], None)
            .get_program()
            .to_owned();
        assert_eq!(
            program,
            crate::unpacked::runtime_binary(&install.tree(SEALED_OLD)).as_os_str(),
            "{name}: next Rust start must use replaced tree"
        );
    }
}

/// #4272: manual restore to a previous build (>= 8785) whose proof and a
/// library are missing together must fall back to the restored AppImage,
/// through both the shell launcher and Rust, then replace the tree.
#[test]
fn manual_restore_to_partial_sealed_tree_falls_back_and_gets_replaced() {
    let _env = crate::unpacked::test_support::unpack_env_lock();

    // 1. Shell launcher manual restore (`okilum-launch --restore-previous-update`).
    let install = Install::with_builds(RECORDED, SEALED_OLD, SEALED_NEW);
    let stage = install.updated();
    fs::remove_file(install.tree(SEALED_OLD).join(".okilum-tree")).unwrap();
    fs::remove_file(install.tree(SEALED_OLD).join("usr/lib/libsample one.so")).unwrap();

    let ran = install
        .start(How::Launcher, &[RESTORE_FLAG], &NONE)
        .unwrap_or_default();
    assert_eq!(
        ran,
        [format!("image-{SEALED_OLD}")],
        "Launcher manual restore must fall back to AppImage: {}",
        install.trace()
    );
    assert_eq!(install.installed(), SEALED_OLD);
    assert!(
        crate::unpacked::runtime_after_restore(&install.image, Some(&stage)).is_err(),
        "Rust runtime_after_restore must reject unsealed {SEALED_OLD}"
    );
    assert!(publish_build(&install, SEALED_OLD).is_some());
    assert!(install.sealed(SEALED_OLD));
    assert!(install
        .tree(SEALED_OLD)
        .join("usr/lib/libsample one.so")
        .is_file());
    copy(&format!("image-{SEALED_OLD}"), &install.image);
    crate::installation::write_build_record(
        &install.data(".appimage-build"),
        SEALED_OLD,
        &install.image,
    )
    .unwrap();
    assert_eq!(
        install.start(How::Launcher, &[], &NONE).unwrap_or_default(),
        [format!("unpacked-{SEALED_OLD}")],
        "Launcher: next start after background unpack uses replaced tree"
    );

    // 2. Rust manual restore (`restore_previous_update` + `image_command`).
    let install = Install::with_builds(RECORDED, SEALED_OLD, SEALED_NEW);
    let stage = install.updated();
    fs::remove_file(install.tree(SEALED_OLD).join(".okilum-tree")).unwrap();
    fs::remove_file(install.tree(SEALED_OLD).join("usr/lib/libsample one.so")).unwrap();

    let outcome = restore_previous_update(&install.image).unwrap();
    assert!(
        matches!(outcome, RecoveryOutcome::RestoredPrevious { .. }),
        "Rust restore outcome: {outcome:?}"
    );
    assert_eq!(install.installed(), SEALED_OLD);
    assert_eq!(
        install.active(),
        None,
        "Rust restore must not select unsealed {SEALED_OLD}"
    );
    assert!(
        crate::unpacked::runtime_after_restore(&install.image, Some(&stage)).is_err(),
        "Rust runtime_after_restore must reject unsealed {SEALED_OLD}"
    );
    assert_eq!(
        image_command(&install.image, &[], Some(&stage)).get_program(),
        install.image.as_os_str(),
        "Rust image_command after restore must fall back to AppImage"
    );
    assert!(publish_build(&install, SEALED_OLD).is_some());
    assert!(install.sealed(SEALED_OLD));
    assert_eq!(
        image_command(&install.image, &[], Some(&stage)).get_program(),
        crate::unpacked::runtime_binary(&install.tree(SEALED_OLD)).as_os_str(),
        "Rust image_command after background unpack uses replaced tree"
    );
}

/// #4272 control: an intact tree of an older build (< 8785, boundary 8784)
/// without `.okilum-tree` stays usable on ordinary start (including on a full
/// or read-only data folder) and on manual restore, in both shell and Rust.
#[test]
fn intact_legacy_tree_without_proof_starts_on_readonly_and_full_disk() {
    let install = Install::with_builds(UNSEALED, LEGACY_LAST, SEALED_OLD);
    assert!(!install.sealed(LEGACY_LAST));

    // Full disk (RLIMIT_FSIZE = 0): shell launcher and Rust both use the tree.
    let full = Fault {
        full_disk: true,
        ..NONE
    };
    assert_eq!(
        install.start(How::Launcher, &[], &full).unwrap_or_default(),
        [format!("unpacked-{LEGACY_LAST}")],
        "legacy tree on full disk (shell)"
    );
    assert!(
        crate::unpacked::tree_ready(&install.image, LEGACY_LAST),
        "legacy tree (Rust)"
    );
    assert_eq!(
        image_command(&install.image, &[], None).get_program(),
        crate::unpacked::runtime_binary(&install.tree(LEGACY_LAST)).as_os_str(),
        "legacy tree image_command (Rust)"
    );

    // Read-only data folder: shell launcher and Rust both use the tree.
    let data = install.image.parent().unwrap().to_path_buf();
    let unpacked_dir = install.data("unpacked");
    let tree_dir = install.tree(LEGACY_LAST);
    fs::set_permissions(&tree_dir, fs::Permissions::from_mode(0o555)).unwrap();
    fs::set_permissions(&unpacked_dir, fs::Permissions::from_mode(0o555)).unwrap();
    fs::set_permissions(&data, fs::Permissions::from_mode(0o555)).unwrap();
    let ro_shell = install.start(How::Launcher, &[], &NONE).unwrap_or_default();
    let ro_rust_ready = crate::unpacked::tree_ready(&install.image, LEGACY_LAST);
    let ro_rust_prog = image_command(&install.image, &[], None)
        .get_program()
        .to_owned();
    fs::set_permissions(&data, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&unpacked_dir, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&tree_dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        ro_shell,
        [format!("unpacked-{LEGACY_LAST}")],
        "legacy tree on read-only data folder (shell)"
    );
    assert!(ro_rust_ready, "legacy tree on read-only data folder (Rust)");
    assert_eq!(
        ro_rust_prog,
        crate::unpacked::runtime_binary(&tree_dir).as_os_str(),
        "legacy tree image_command on read-only data folder (Rust)"
    );

    // Manual restore from 8785 back to intact unsealed 8784: shell and Rust.
    let install = Install::with_builds(RECORDED, LEGACY_LAST, SEALED_OLD);
    fs::remove_file(install.tree(LEGACY_LAST).join(".okilum-tree")).unwrap();
    let stage = install.updated();
    assert_eq!(
        install
            .start(How::Launcher, &[RESTORE_FLAG], &NONE)
            .unwrap_or_default(),
        [format!("unpacked-{LEGACY_LAST}")],
        "Launcher: manual restore to intact legacy tree"
    );
    assert_eq!(
        image_command(&install.image, &[], Some(&stage)).get_program(),
        crate::unpacked::runtime_binary(&install.tree(LEGACY_LAST)).as_os_str(),
        "Launcher: Rust image_command after restore to intact legacy tree"
    );

    let install = Install::with_builds(RECORDED, LEGACY_LAST, SEALED_OLD);
    fs::remove_file(install.tree(LEGACY_LAST).join(".okilum-tree")).unwrap();
    let stage = install.updated();
    let outcome = restore_previous_update(&install.image).unwrap();
    assert!(matches!(outcome, RecoveryOutcome::RestoredPrevious { .. }));
    assert_eq!(install.active(), Some(LEGACY_LAST));
    assert_eq!(
        image_command(&install.image, &[], Some(&stage)).get_program(),
        crate::unpacked::runtime_binary(&install.tree(LEGACY_LAST)).as_os_str(),
        "Rust: image_command after restore to intact legacy tree"
    );
}

/// #4272 round 2: a process running from an unsealed `unpacked/<build>` tree
/// (started by an old helper or old launcher) must not replace or unlink its
/// own tree. `enter_managed` stays in that process and refreshes `okilum-launch`;
/// the next start falls back to the AppImage, repairs and seals the tree, and
/// the following start uses it.
#[test]
fn process_running_from_unsealed_tree_does_not_replace_it_and_next_start_repairs_it() {
    const NAME: &str = "recovery::rollback_tests::\
        process_running_from_unsealed_tree_does_not_replace_it_and_next_start_repairs_it";
    const SELF_UNPACK: &str = "OKILUM_TEST_SELF_UNPACK";
    if std::env::var_os(SELF_UNPACK).is_some() {
        let home = PathBuf::from(std::env::var_os(CHILD).unwrap());
        let image = PathBuf::from(std::env::var_os("APPIMAGE").unwrap());
        let build: u64 = std::env::var("OKILUM_TEST_BUILD").unwrap().parse().unwrap();
        let out = PathBuf::from(std::env::var_os("OUT").unwrap());
        let entered = enter_managed(&home, &image, build, None);
        assert!(
            matches!(entered, EnterManaged::Continue(_)),
            "enter_managed should stay in the unpacked process"
        );
        let published =
            crate::installation::publish_managed_unpacked(&home, &image, build).unwrap();
        let exe = fs::read_link("/proc/self/exe").unwrap();
        fs::write(
            out.join("self-unpack-result"),
            format!(
                "published={}\ndeleted={}\n",
                published.is_some(),
                exe.to_string_lossy().ends_with(" (deleted)")
            ),
        )
        .unwrap();
        return;
    }

    let _env = crate::unpacked::test_support::unpack_env_lock();
    let install = Install::with_builds(RECORDED, SEALED_OLD, SEALED_NEW);
    fs::remove_file(install.tree(SEALED_OLD).join(".okilum-tree")).unwrap();
    // Simulate an older launcher still on disk before this start.
    older_launcher(&install);
    assert!(
        !launcher_is_current(&install),
        "precondition: old launcher is on disk"
    );

    // Put the real test binary inside unpacked/8785 so /proc/self/exe lives there.
    let runtime = install.tree(SEALED_OLD).join("usr/bin/okilum");
    let status = Command::new("cp")
        .arg("-f")
        .arg(std::env::current_exe().unwrap())
        .arg(&runtime)
        .status()
        .unwrap();
    assert!(status.success());
    type2(&install.image);
    crate::installation::write_build_record(
        &install.data(".appimage-build"),
        SEALED_OLD,
        &install.image,
    )
    .unwrap();
    let source = install.dir.path().join("source-self-unpack");
    copy(&format!("tree-{SEALED_OLD}"), &source);
    fs::remove_file(source.join(".okilum-tree")).unwrap();
    let ino_before = fs::symlink_metadata(install.tree(SEALED_OLD))
        .unwrap()
        .ino();

    // Launch through the real older launcher script so the handoff is covered.
    let output = Command::new(launcher_path(&install.image))
        .args(["--exact", NAME, "--nocapture"])
        .env(SELF_UNPACK, "1")
        .env(CHILD, install.home())
        .env("OKILUM_TEST_BUILD", SEALED_OLD.to_string())
        .env("OUT", install.dir.path())
        .env("OKILUM_TEST_UNPACK_ROOT", &source)
        .env("HOME", install.home())
        .env("XDG_DATA_HOME", install.home().join(".local/share"))
        .env("PATH", template().join("bin"))
        .env_remove("APPIMAGE")
        .env_remove("APPDIR")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "child failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let report = fs::read_to_string(install.dir.path().join("self-unpack-result")).unwrap();
    assert_eq!(
        report, "published=false\ndeleted=false\n",
        "running from unsealed tree must not replace or unlink it"
    );
    assert_eq!(
        fs::symlink_metadata(install.tree(SEALED_OLD))
            .unwrap()
            .ino(),
        ino_before,
        "tree inode must stay unchanged while running from it"
    );
    assert!(
        !install.sealed(SEALED_OLD),
        "tree stays unsealed until next start"
    );
    assert!(
        launcher_is_current(&install),
        "enter_managed must refresh okilum-launch to the new launcher"
    );

    // Next start through the refreshed launcher falls back to the AppImage.
    copy(&format!("image-{SEALED_OLD}"), &install.image);
    crate::installation::write_build_record(
        &install.data(".appimage-build"),
        SEALED_OLD,
        &install.image,
    )
    .unwrap();
    assert_eq!(
        install.start(How::Launcher, &[], &NONE).unwrap_or_default(),
        [format!("image-{SEALED_OLD}")],
        "next start through refreshed launcher falls back to AppImage"
    );

    // Running from the AppImage (outside unpacked/8785) repairs and seals the tree.
    assert!(publish_build(&install, SEALED_OLD).is_some());
    assert!(install.sealed(SEALED_OLD));
    copy(&format!("image-{SEALED_OLD}"), &install.image);
    crate::installation::write_build_record(
        &install.data(".appimage-build"),
        SEALED_OLD,
        &install.image,
    )
    .unwrap();
    assert_eq!(
        install.start(How::Launcher, &[], &NONE).unwrap_or_default(),
        [format!("unpacked-{SEALED_OLD}")],
        "following start uses the repaired sealed tree"
    );
}

/// #4272 round 3: a selected/proven tree of build >= 8785 with no `.okilum-tree`
/// falls back to running the tree when the AppImage extraction directory
/// (`TMPDIR` or `/tmp`) is full or not writable, and starts the AppImage when
/// there is room. A present but mismatched proof still always rejects the tree.
#[test]
fn proofless_sealed_tree_starts_when_extract_dir_is_full_or_unwritable() {
    // It points TMPDIR of the whole process at a folder that it deletes at the
    // end, so other tests lost their temporary files. Run it in a process of its own.
    const ALONE: &str = "OKILUM_TEST_OWN_PROCESS";
    if std::env::var_os(ALONE).is_none() {
        let module = module_path!().split_once("::").unwrap().1;
        let name = format!(
            "{module}::proofless_sealed_tree_starts_when_extract_dir_is_full_or_unwritable"
        );
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--test-threads=1"])
            .env(ALONE, "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && text.contains("1 passed"),
            "{text}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let _env = crate::unpacked::test_support::unpack_env_lock();

    // 1. Ordinary start: intact 8785 without proof.
    let install = Install::with_builds(RECORDED, SEALED_OLD, SEALED_NEW);
    fs::remove_file(install.tree(SEALED_OLD).join(".okilum-tree")).unwrap();

    // 1a. Full extraction directory (< 512 MiB free): both shell and Rust start the tree.
    let tmp_ok = install.dir.path().join("tmp-writable");
    fs::create_dir(&tmp_ok).unwrap();
    let full_fault = Fault {
        env: vec![
            ("TMPDIR", tmp_ok.display().to_string()),
            ("FAKE_DF_AVAIL_KIB", "1024".into()),
        ],
        ..NONE
    };
    assert_eq!(
        install
            .start(How::Launcher, &[], &full_fault)
            .unwrap_or_default(),
        [format!("unpacked-{SEALED_OLD}")],
        "shell: proofless 8785 must start tree when TMPDIR is full"
    );
    let prev_tmpdir = std::env::var_os("TMPDIR");
    unsafe {
        std::env::set_var("TMPDIR", &tmp_ok);
        std::env::set_var("OKILUM_TEST_EXTRACT_FREE_KIB", "1024");
    }
    let rust_full_prog = image_command(&install.image, &[], None)
        .get_program()
        .to_owned();
    let rust_full_ready = crate::unpacked::tree_ready(&install.image, SEALED_OLD);
    unsafe {
        std::env::remove_var("OKILUM_TEST_EXTRACT_FREE_KIB");
    }
    assert_eq!(
        rust_full_prog,
        crate::unpacked::runtime_binary(&install.tree(SEALED_OLD)).as_os_str(),
        "Rust image_command: proofless 8785 must start tree when TMPDIR is full"
    );
    assert!(rust_full_ready, "Rust tree_ready when TMPDIR is full");

    // 1b. Unwritable extraction directory (real chmod 0555, no fake env): both start the tree.
    let tmp_ro = install.dir.path().join("tmp-readonly");
    fs::create_dir(&tmp_ro).unwrap();
    fs::set_permissions(&tmp_ro, fs::Permissions::from_mode(0o555)).unwrap();
    let ro_fault = Fault {
        env: vec![("TMPDIR", tmp_ro.display().to_string())],
        ..NONE
    };
    let ro_shell = install
        .start(How::Launcher, &[], &ro_fault)
        .unwrap_or_default();
    unsafe { std::env::set_var("TMPDIR", &tmp_ro) };
    let ro_rust_prog = image_command(&install.image, &[], None)
        .get_program()
        .to_owned();
    let ro_rust_ready = crate::unpacked::tree_ready(&install.image, SEALED_OLD);
    fs::set_permissions(&tmp_ro, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        ro_shell,
        [format!("unpacked-{SEALED_OLD}")],
        "shell: proofless 8785 must start tree when TMPDIR is not writable"
    );
    assert_eq!(
        ro_rust_prog,
        crate::unpacked::runtime_binary(&install.tree(SEALED_OLD)).as_os_str(),
        "Rust image_command: proofless 8785 must start tree when TMPDIR is not writable"
    );
    assert!(ro_rust_ready, "Rust tree_ready when TMPDIR is not writable");

    // 1b'. A noexec extraction directory with room: AppRun could not run there.
    let noexec = Fault {
        env: vec![
            ("TMPDIR", tmp_ok.display().to_string()),
            ("FAKE_DF_AVAIL_KIB", "1048576".into()),
            ("FAKE_NOEXEC", "1".into()),
        ],
        ..NONE
    };
    assert_eq!(
        install
            .start(How::Launcher, &[], &noexec)
            .unwrap_or_default(),
        [format!("unpacked-{SEALED_OLD}")],
        "shell: noexec TMPDIR"
    );
    unsafe {
        std::env::set_var("TMPDIR", &tmp_ok);
        std::env::set_var("OKILUM_TEST_EXTRACT_NOEXEC", "1");
    }
    let program = image_command(&install.image, &[], None)
        .get_program()
        .to_owned();
    unsafe { std::env::remove_var("OKILUM_TEST_EXTRACT_NOEXEC") };
    assert_eq!(
        program,
        crate::unpacked::runtime_binary(&install.tree(SEALED_OLD)).as_os_str(),
        "Rust: noexec TMPDIR"
    );

    // 1c. With room in TMPDIR: both shell and Rust still start the AppImage.
    let room_fault = Fault {
        env: vec![
            ("TMPDIR", tmp_ok.display().to_string()),
            ("FAKE_DF_AVAIL_KIB", "1048576".into()),
        ],
        ..NONE
    };
    assert_eq!(
        install
            .start(How::Launcher, &[], &room_fault)
            .unwrap_or_default(),
        [format!("image-{SEALED_OLD}")],
        "shell: proofless 8785 with room must start AppImage"
    );
    assert_eq!(
        fs::read_dir(&tmp_ok).unwrap().count(),
        0,
        "the probe is removed"
    );
    unsafe {
        std::env::set_var("TMPDIR", &tmp_ok);
        std::env::set_var("OKILUM_TEST_EXTRACT_FREE_KIB", "1048576");
    }
    let rust_room_prog = image_command(&install.image, &[], None)
        .get_program()
        .to_owned();
    unsafe { std::env::remove_var("OKILUM_TEST_EXTRACT_FREE_KIB") };
    assert_eq!(
        rust_room_prog,
        install.image.as_os_str(),
        "Rust image_command: proofless 8785 with room must start AppImage"
    );

    // 2. Manual restore to proofless 8785 when TMPDIR is full: both shell and Rust start the tree.
    let install = Install::with_builds(RECORDED, SEALED_OLD, SEALED_NEW);
    let stage = install.updated();
    fs::remove_file(install.tree(SEALED_OLD).join(".okilum-tree")).unwrap();
    let restore_tmp = install.dir.path().join("tmp-restore");
    fs::create_dir(&restore_tmp).unwrap();
    let restore_full = Fault {
        env: vec![
            ("TMPDIR", restore_tmp.display().to_string()),
            ("FAKE_DF_AVAIL_KIB", "1024".into()),
        ],
        ..NONE
    };
    assert_eq!(
        install
            .start(How::Launcher, &[RESTORE_FLAG], &restore_full)
            .unwrap_or_default(),
        [format!("unpacked-{SEALED_OLD}")],
        "shell manual restore: proofless 8785 must start tree when TMPDIR is full"
    );
    unsafe {
        std::env::set_var("TMPDIR", &restore_tmp);
        std::env::set_var("OKILUM_TEST_EXTRACT_FREE_KIB", "1024");
    }
    let rust_restore_prog = image_command(&install.image, &[], Some(&stage))
        .get_program()
        .to_owned();
    unsafe { std::env::remove_var("OKILUM_TEST_EXTRACT_FREE_KIB") };
    assert_eq!(
        rust_restore_prog,
        crate::unpacked::runtime_binary(&install.tree(SEALED_OLD)).as_os_str(),
        "Rust manual restore: proofless 8785 must start tree when TMPDIR is full"
    );

    // 3. Control: a present but mismatched proof still rejects the tree even when TMPDIR is full.
    fs::write(install.tree(SEALED_OLD).join(".okilum-tree"), "bad proof\n").unwrap();
    assert_eq!(
        install
            .start(How::Launcher, &[], &restore_full)
            .unwrap_or_default(),
        [format!("image-{SEALED_OLD}")],
        "shell: mismatched proof must still reject even when TMPDIR is full"
    );
    unsafe {
        std::env::set_var("TMPDIR", &restore_tmp);
        std::env::set_var("OKILUM_TEST_EXTRACT_FREE_KIB", "1024");
    }
    let rust_bad_prog = image_command(&install.image, &[], None)
        .get_program()
        .to_owned();
    unsafe {
        std::env::remove_var("OKILUM_TEST_EXTRACT_FREE_KIB");
        match prev_tmpdir {
            Some(v) => std::env::set_var("TMPDIR", v),
            None => std::env::remove_var("TMPDIR"),
        }
    }
    assert_eq!(
        rust_bad_prog,
        install.image.as_os_str(),
        "Rust: mismatched proof must still reject even when TMPDIR is full"
    );
}

#[test]
fn only_proofless_starts_probe_extraction_space() {
    let install = Install::with_builds(RECORDED, SEALED_OLD, SEALED_NEW);
    let temp = install.dir.path().join("extract");
    fs::create_dir(&temp).unwrap();
    let fault = Fault {
        env: vec![
            ("TMPDIR", temp.display().to_string()),
            ("FAKE_DF_UNREADABLE", "1".into()),
            ("OKILUM_TEST_ENTRY", "image-command".into()),
        ],
        ..NONE
    };
    let marker = install.dir.path().join("df-called");
    for has_proof in [true, false] {
        if !has_proof {
            fs::remove_file(install.tree(SEALED_OLD).join(".okilum-tree")).unwrap();
        }
        for how in [How::Launcher, How::Rust] {
            assert_eq!(
                install.start(how, &[], &fault).unwrap_or_default(),
                [format!("unpacked-{SEALED_OLD}")],
                "{how:?}, proof={has_proof}"
            );
            assert_ne!(marker.exists(), has_proof, "{how:?}");
            if !has_proof {
                fs::remove_file(&marker).unwrap();
            }
        }
    }
}

/// The running AppImage fills the extraction folder itself. The missing room
/// must not make the damaged tree look good to the background unpack (#4272).
#[test]
fn a_tree_without_proof_is_repaired_also_when_the_running_image_took_the_room() {
    let _env = crate::unpacked::test_support::unpack_env_lock();
    let install = Install::with_builds(RECORDED, SEALED_OLD, SEALED_NEW);
    let library = install.tree(SEALED_OLD).join("usr/lib/libsample one.so");
    fs::remove_file(install.tree(SEALED_OLD).join(".okilum-tree")).unwrap();
    fs::remove_file(&library).unwrap();
    unsafe { std::env::set_var("OKILUM_TEST_EXTRACT_FREE_KIB", "1024") };
    let startable = crate::unpacked::tree_ready(&install.image, SEALED_OLD);
    let published = publish_build(&install, SEALED_OLD);
    unsafe { std::env::remove_var("OKILUM_TEST_EXTRACT_FREE_KIB") };
    assert!(
        startable,
        "control: without room a start still takes the tree"
    );
    assert!(published.is_some(), "the tree is replaced");
    assert!(install.sealed(SEALED_OLD) && library.is_file());
}

/// Everybody who comes from main has trees without that proof. Nothing gets slower:
/// ordinary starts, a failed update, a good one and a manual restore all use them.
#[test]
fn trees_unpacked_by_older_builds_stay_in_use() {
    let install = Install::new(UNSEALED);
    install.assert_starts(OLD, &NONE, "before the update");
    install.update(false, &NONE);
    assert_eq!(install.ran(), ["unpacked-123", "unpacked-124"]);
    install.assert_starts(OLD, &NONE, "after a failed update");
    install.update(true, &NONE);
    assert_eq!(install.ran(), ["unpacked-124"]);
    install.assert_starts(NEW, &NONE, "after the update");
    for expected in [Some(RESTORE_FLAG), None] {
        let args: Vec<&str> = expected.into_iter().collect();
        assert_eq!(
            install.start(How::Launcher, &args, &NONE).unwrap(),
            ["unpacked-123"]
        );
    }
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
        install.assert_fired(fault);
        install.ran()
    };
    let mut cases = Vec::new();
    for origin in RESTORED_FROM {
        let install = updated(origin);
        assert_eq!(ordinary(&install, &Fault::count()), ["unpacked-124"]);
        // No checksum and no change to the disk on the way.
        for line in install.trace().lines() {
            let tool = line.split(' ').next().unwrap();
            assert!(tool != "sha256sum" && !WRITERS.contains(&tool), "{line}");
        }
        cases.extend((1..=install.calls()).map(|step| (origin, step)));
    }
    each(&cases, |&(origin, step)| {
        let install = updated(origin);
        let ran = ordinary(&install, &Fault::at("RACE_AT", step));
        assert_eq!(install.installed(), OLD, "the restore ran");
        assert!(
            ran == ["unpacked-123"]
                || ran == ["unpacked-124"]
                // Its proof, the selection, had just moved on.
                || origin.unsealed && (ran == ["image-123"]),
            "step {step}, {origin:?}: {ran:?}"
        );
    });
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
    if crate::tests::run_in_child(
        "recovery::rollback_tests::confirming_under_the_old_helpers_lock_refreshes_its_launcher",
    ) {
        return;
    }
    const NAME: &str =
        "recovery::rollback_tests::confirming_under_the_old_helpers_lock_refreshes_its_launcher";
    if std::env::var_os("OKILUM_TEST_CONFIRM").is_some() {
        assert!(crate::confirm_startup("5011", &"a".repeat(40), |_| ()).unwrap());
        return;
    }
    let install = Install::new(RECORDED);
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
    install.assert_starts(NEW, &NONE, "after the upgrade");
}

/// Arming the next update, in the session that confirmed the last one.
#[test]
fn arming_replaces_an_older_launcher_or_refuses() {
    let install = Install::new(RECORDED);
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
            lock: crate::UpdateLock::from_file(lock.unwrap().unwrap()),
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

    let first = staged();
    first.record_transaction().unwrap();
    assert!(launcher_is_current(&install));
    let receipt = |name: &str| fs::read_to_string(first.directory.path().join(name)).unwrap();
    assert_eq!(receipt("previous-unpacked-build"), "123");
    assert_eq!(receipt("expected-build"), "124");
    drop(first);

    // The helper waits for this process to end. Until then the lock is its
    // own: arming must not unlock what the two of them share (#4460).
    let stage = staged().arm_with(&[], false).unwrap();
    let second = crate::update_lock(&install.image).map(drop);
    let helper = armed_helper(&stage);
    unsafe {
        libc::kill(helper, libc::SIGKILL);
        libc::waitpid(helper, std::ptr::null_mut(), 0);
    }
    let error = second.expect_err("a second updater ran beside the helper");
    assert!(format!("{error:#}").contains("Another AppImage updater is active"));
    assert!(
        acquire_lock_wait(&install.image, Duration::from_secs(5))
            .unwrap()
            .is_some(),
        "the lock ends with the helper"
    );
}

/// The child of this process that applies `stage`.
fn armed_helper(stage: &Path) -> libc::pid_t {
    use std::os::unix::ffi::OsStrExt;
    let parent = format!("PPid:\t{}\n", std::process::id());
    fs::read_dir("/proc")
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .find(|pid: &libc::pid_t| {
            let read = |name: &str| fs::read(format!("/proc/{pid}/{name}")).unwrap_or_default();
            String::from_utf8_lossy(&read("status")).contains(&parent)
                && read("cmdline")
                    .split(|byte| *byte == 0)
                    .any(|arg| arg == stage.as_os_str().as_bytes())
        })
        .expect("the helper is waiting")
}

/// The very first update to a build with #4238 fails: helper and launcher are
/// both older, so the launcher starts the failed build once more. That build
/// hands over to the installed one.
#[test]
fn a_failed_build_started_by_an_older_launcher_hands_over() {
    let install = Install::new(RECORDED);
    install.restored(NEW);
    older_launcher(&install);
    let failed = install.tree(NEW).join("usr/bin/okilum");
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
    let exe = install.tree(OLD).join("usr/bin/okilum");
    assert!(is_replaced_runtime(&install.image, &failed));
    assert!(!is_replaced_runtime(&install.image, &exe));
    install.swapped(OLD);
    assert!(!is_replaced_runtime(&install.image, &exe));
}

/// The hand-over goes where the next start goes. Two records of the installed
/// file that disagree would otherwise start one build again and again.
#[test]
fn records_that_disagree_never_hand_over() {
    let install = Install::new(RECORDED);
    install.restored(NEW);
    crate::installation::note_incoming(&install.image, &install.image, NEW).unwrap();
    assert_eq!(
        crate::installation::committed_build(&install.image),
        Some(OLD)
    );
    assert_eq!(
        crate::installation::recorded_build_for(&install.image),
        Some(NEW)
    );
    for build in [OLD, NEW] {
        let exe = install.tree(build).join("usr/bin/okilum");
        assert!(!is_replaced_runtime(&install.image, &exe), "{build}");
    }
}

/// The background unpack after a restore only repairs the selection.
#[test]
fn publishing_an_existing_tree_does_not_extract_again() {
    let install = Install::new(RECORDED);
    type2(&install.image);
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

/// When the user opens Okilum during an update (#4252).
#[derive(Clone, Copy, Debug)]
struct Opened {
    /// Before the helper runs, or before its n-th command that changes the disk.
    at: usize,
    /// Seconds that this start needs to reach the instance lock.
    slow: &'static str,
    users: &'static str,
}

/// Returns the owner of the instance lock: the build whose window is open.
fn open_during_update(opened: Opened) -> u64 {
    let install = Install::new(RECORDED);
    let out = install.dir.path().to_owned();
    let mut fault = Fault::count();
    fault.env.extend([
        ("INSTANCE", "1".into()),
        ("SLOW", opened.slow.into()),
        ("USERS", opened.users.into()),
        ("DISPLAY", ":test".into()),
    ]);
    if opened.at > 0 {
        fault.env.push(("USER_AT", opened.at.to_string()));
    }
    let mut early = Vec::new();
    if opened.at == 0 {
        // The old process has gone, and the helper holds the update lock.
        let _lock = crate::update_lock(&install.image).unwrap();
        for _ in opened.users.split(' ') {
            let mut command = install.command(&launcher_path(&install.image), "bin", &fault);
            early.push(retry_text_busy(|| command.spawn()).unwrap());
            let deadline = Instant::now() + Duration::from_secs(10);
            while !out.join("owner-123").exists() {
                assert!(Instant::now() < deadline, "the user's start is stuck");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
    let (stage, _) = install.update(true, &fault);
    let context = format!("{opened:?}: {}", install.trace());
    let read = |name: &str| fs::read_to_string(out.join(name)).unwrap_or_default();
    let notice = read("notice");
    let log = fs::read_to_string(stage.join("apply.log")).unwrap_or_default();
    // Whoever owns the lock stays open; that is the installed build.
    let owner = [OLD, NEW].map(|build| out.join(format!("owner-{build}")).exists());
    assert!(owner[0] != owner[1], "{owner:?}, {context}");
    let owner = if owner[0] { OLD } else { NEW };
    assert_eq!(install.installed(), owner, "{context}");
    assert!(!install.state().exists(), "{context}");
    if owner == OLD {
        for text in [&notice, &log] {
            assert!(
                text.contains("Okilum was opened while the update was being installed"),
                "undone in silence, {context}\n{text}"
            );
        }
        // The helper starts nothing: this version is open.
        let handed: Vec<_> = read("handed-over").lines().map(str::to_owned).collect();
        let users = opened.users.split(' ').count();
        assert!(handed.contains(&NEW.to_string()), "{handed:?}, {context}");
        assert!(handed.len() <= users, "{handed:?}, {context}");
    } else {
        assert!(stage.join("completed").exists(), "{context}");
        assert!(!notice.contains("not installed"), "{notice}, {context}");
    }
    fs::write(out.join("quit"), "").unwrap();
    for mut early in early {
        early.wait().unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    let lock = File::open(out.join("instance.lock")).unwrap();
    while lock.try_lock().is_err() {
        assert!(Instant::now() < deadline, "still open, {context}");
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(lock);
    install.assert_starts(owner, &NONE, &context);
    owner
}

/// In whatever order: the update stays, or the user is told why it does not.
#[test]
fn opening_okilum_at_any_step_of_an_update_never_undoes_it_in_silence() {
    // In a process of its own: each of the many forks here would hold the locks
    // and the open files of tests that run beside it until its exec.
    const NAME: &str =
        "recovery::rollback_tests::opening_okilum_at_any_step_of_an_update_never_undoes_it_in_silence";
    const ALONE: &str = "OKILUM_TEST_ALONE";
    if std::env::var_os(ALONE).is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env(ALONE, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("test result: ok. 1 passed"),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let install = Install::new(RECORDED);
    install.update(true, &Fault::count());
    let calls = install.calls();
    let trace = install.trace();
    let swap = 1 + trace
        .lines()
        .position(|line| line.starts_with("mv ") && line.contains("/new.AppImage "))
        .unwrap();
    let mut cases = vec![(0, "", "1"), (0, "", "1 2")];
    for at in 1..=calls {
        cases.push((at, "", "1"));
        // Started now, but at the lock only later. After the swap that is no
        // different: `okilum-launch` itself refuses or hands over.
        if at <= swap {
            cases.push((at, "0.4", "1"));
        }
    }
    cases.extend([(swap, "", "1 2"), (swap, "0.4", "1 2"), (swap, "4", "1")]);
    let owners = std::sync::Mutex::new(Vec::new());
    each(&cases, |&(at, slow, users)| {
        let owner = open_during_update(Opened { at, slow, users });
        owners.lock().unwrap().push((at, slow, owner));
    });
    let owners = owners.into_inner().unwrap();
    let owner = |at, slow| owners.iter().find(|o| (o.0, o.1) == (at, slow)).unwrap().2;
    // Before the swap the user's start owns the lock ...
    assert_eq!([owner(0, ""), owner(swap, "")], [OLD, OLD]);
    // ... unless it gets there after the new build. After the swap `okilum-launch`
    // starts nothing until the new build has confirmed.
    assert_eq!([owner(swap, "4"), owner(swap + 1, "")], [NEW, NEW]);
}

/// A new build that crashes is rolled back and the previous one started, also
/// when the user opens Okilum afterwards.
#[test]
fn only_the_hand_over_status_skips_the_relaunch() {
    let handed_over = format!("handed_over={}\n", crate::HANDED_OVER_EXIT);
    assert!(crate::apply_script().contains(&handed_over));
    let install = Install::new(RECORDED);
    let mut fault = Fault::default();
    fault.env.push(("DISPLAY", ":test".into()));
    install.update(false, &fault);
    assert_eq!(install.ran(), ["unpacked-123", "unpacked-124"]);
    let notice = fs::read_to_string(install.dir.path().join("notice"));
    assert!(notice.is_err(), "{notice:?}");
}

/// From here on this process creates no file, as with no free inode or an
/// exhausted quota; it still renames and opens existing ones. A size limit does
/// not show that: empty files are still created.
fn refuse_new_files() -> std::io::Result<()> {
    let op = |code: u32, jt, jf, k: u32| libc::sock_filter {
        code: code as u16,
        jt,
        jf,
        k,
    };
    let filter = [
        // seccomp_data: the system call, then the low half of its third argument.
        op(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0, 0),
        op(
            libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K,
            0,
            3,
            libc::SYS_openat as u32,
        ),
        op(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0, 32),
        op(
            libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K,
            0,
            1,
            libc::O_CREAT as u32,
        ),
        op(
            libc::BPF_RET | libc::BPF_K,
            0,
            0,
            libc::SECCOMP_RET_ERRNO | libc::ENOSPC as u32,
        ),
        op(libc::BPF_RET | libc::BPF_K, 0, 0, libc::SECCOMP_RET_ALLOW),
    ];
    let program = libc::sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_ptr().cast_mut(),
    };
    let installed = unsafe {
        libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1u64, 0u64, 0u64, 0u64) == 0
            && libc::prctl(
                libc::PR_SET_SECCOMP,
                u64::from(libc::SECCOMP_MODE_FILTER),
                &raw const program,
            ) == 0
    };
    installed
        .then_some(())
        .ok_or_else(std::io::Error::last_os_error)
}

const CONFIRMING: &str = "OKILUM_TEST_CONFIRMING";

/// The receipt cannot be written at first (#4253). The new build stays open, the
/// helper has given up, and a later start still keeps the update.
#[test]
fn a_receipt_that_cannot_be_written_at_first_does_not_undo_the_update() {
    const NAME: &str =
        "recovery::rollback_tests::a_receipt_that_cannot_be_written_at_first_does_not_undo_the_update";
    if let Some(delayed) = std::env::var_os(CONFIRMING).map(PathBuf::from) {
        let stage = PathBuf::from(std::env::var_os("OKILUM_APPIMAGE_UPDATE_RECEIPT").unwrap());
        if std::env::var_os("OKILUM_TEST_NO_NEW_FILES").is_some() {
            refuse_new_files().unwrap();
            let refused = File::create(stage.join("control")).unwrap_err();
            assert_eq!(refused.raw_os_error(), Some(libc::ENOSPC));
        }
        let confirmed = crate::confirm_startup("124", &"a".repeat(40), |error| {
            // An empty file needs no space, but it needs an inode.
            File::create(delayed).unwrap_or_else(|_| panic!("not at once: {error:#}"));
            // The folder sync fails once; the receipt is there already.
            if std::env::var_os(CHECKPOINT).is_some() {
                assert!(stage.join("started").is_file());
                std::env::remove_var(CHECKPOINT);
            }
        });
        assert!(confirmed.unwrap());
        return;
    }
    // With the download's signature in the stage, as `Staged::prepare` leaves
    // it, the disk may stay full, even without a free inode. Without it the
    // write is repeated, and so is a failed sync of the folder.
    each(
        &["signature", "no inode", "no signature", "sync"],
        |&case| {
            let signature = case != "no signature";
            let install = Install::new(RECORDED);
            let stage = install.swapped(OLD);
            if signature {
                fs::write(stage.join("payload.sig"), "signature").unwrap();
            }
            let release = serde_json::json!({
                "schema": 1, "platform": "linux-appimage", "channel": "beta",
                "build": NEW, "version": "0.1.124", "source": "a".repeat(40),
                "filename": crate::IMAGE, "sha256": crate::sha(&install.image).unwrap(),
                "size": 100, "key": format!("okilum/linux/builds/124/{}", crate::IMAGE),
                "fingerprint": crate::FINGERPRINT, "provenance_sha256": "c".repeat(64),
            });
            fs::write(stage.join("expected.json"), release.to_string()).unwrap();
            let delayed = install.dir.path().join("delayed");
            // A soft limit, so that this test can lift it: `Fault` lowers both.
            let limit = |soft: Option<u64>, pid: i32| unsafe {
                let mut limit = std::mem::zeroed();
                libc::getrlimit(libc::RLIMIT_FSIZE, &mut limit);
                limit.rlim_cur = soft.unwrap_or(limit.rlim_max);
                libc::prlimit(pid, libc::RLIMIT_FSIZE, &limit, std::ptr::null_mut())
            };
            let mut command = install.command(&std::env::current_exe().unwrap(), "bin", &NONE);
            unsafe {
                command.pre_exec(move || match limit(Some(0), 0) {
                    0 => Ok(()),
                    _ => Err(std::io::Error::last_os_error()),
                });
            }
            command
                .args(["--exact", NAME, "--nocapture"])
                .env(CONFIRMING, &delayed)
                .env("APPIMAGE", &install.image)
                .env("OKILUM_APPIMAGE_UPDATE_RECEIPT", &stage);
            match case {
                "no inode" => command.env("OKILUM_TEST_NO_NEW_FILES", "1"),
                "sync" => command.env(CHECKPOINT, "fail:receipt-sync"),
                _ => &mut command,
            };
            let mut app = retry_text_busy(|| command.spawn()).unwrap();
            let wait = |what: &str, done: &mut dyn FnMut() -> bool| {
                let deadline = Instant::now() + Duration::from_secs(20);
                while !done() {
                    assert!(Instant::now() < deadline, "{what}, {case}");
                    std::thread::sleep(Duration::from_millis(10));
                }
            };
            if !signature {
                wait("no failure", &mut || delayed.exists());
                assert!(!stage.join("started").exists());
                assert_eq!(limit(None, app.id() as i32), 0);
            }
            wait("no receipt", &mut || app.try_wait().unwrap().is_some());
            assert!(app.wait().unwrap().success(), "{case}");
            assert_eq!(
                delayed.exists(),
                ["no signature", "sync"].contains(&case),
                "{case}"
            );
            assert!(stage.join("started").is_file());
            install.assert_starts(NEW, &NONE, "after the late receipt");
            assert!(!install.state().exists());
        },
    );
}

/// The restored version cannot start either. If its own window has said why and
/// the user closed it, a second dialog adds nothing. A crash is still reported,
/// and so is a refusal whose window did not open.
#[test]
fn a_restored_version_that_explained_its_refusal_is_no_failed_restore() {
    assert!(
        crate::apply_script().contains(&format!("\nrefusal_shown={}\n", crate::REFUSAL_SHOWN_EXIT))
    );
    for status in [crate::REFUSAL_SHOWN_EXIT, 1, 134] {
        let install = Install::new(RECORDED);
        let mut fault = Fault::default();
        fault.env.extend([
            ("DISPLAY", ":test".into()),
            ("OLD_STATUS", status.to_string()),
        ]);
        let (stage, _) = install.update(false, &fault);
        assert_eq!(install.ran(), ["unpacked-123", "unpacked-124"]);
        assert_eq!(install.installed(), OLD);
        let notice = fs::read_to_string(install.dir.path().join("notice")).unwrap_or_default();
        let log = fs::read_to_string(stage.join("apply.log")).unwrap();
        if status == crate::REFUSAL_SHOWN_EXIT {
            assert_eq!(notice, "", "a second message");
            assert!(log.contains("said so in its window (status 76)"), "{log}");
        } else {
            let failed =
                format!("The restored version of Okilum exited during restart (status {status})");
            assert!(notice.contains(&failed), "{status}: {notice}");
        }
    }
}
