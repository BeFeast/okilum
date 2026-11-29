//! Windows uninstall handoff and Velopack hook cleanup.

use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;
use std::time::{Duration, Instant};

mod registrations;
#[cfg(windows)]
pub use registrations::remove_owned_registrations;

/// Protect edits before mutating Sync, then again after the background
/// preflight because Velopack can forcibly close windows with newer edits.
pub async fn settings_uninstall<C, T>(
    cx: &mut C,
    mut protect_editors: impl FnMut(&mut C) -> anyhow::Result<()>,
    preflight_and_stop_sync: impl AsyncFnOnce(&mut C) -> anyhow::Result<T>,
    launch: impl FnOnce(&mut C, T) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    use anyhow::Context as _;
    protect_editors(cx)?;
    let update = preflight_and_stop_sync(cx).await?;
    protect_editors(cx).and_then(|()| launch(cx, update)).context(
        "If Sync was set up on this computer, Sync was turned off. To turn it back on, open a vault and set up sharing in Settings → Sync.",
    )
}

/// Refuse an in-app handoff when Velopack's separate removal would consume
/// data that the application plans to retain.
pub fn ensure_retained_outside_install<'a>(
    update: &Path,
    kept: impl IntoIterator<Item = &'a PathBuf>,
) -> anyhow::Result<()> {
    use crate::path_resolution::{inside, resolved_forms};
    use anyhow::Context as _;

    let root = update.parent().context("Install root is unavailable")?;
    let updater = update
        .canonicalize()
        .context("Could not resolve Update.exe")?;
    let updater_root = updater.parent().context("Install root is unavailable")?;
    let roots = resolved_forms(root).context("Could not resolve the install root")?;
    for kept in kept {
        anyhow::ensure!(
            !roots.iter().map(PathBuf::as_path).chain([updater_root]).any(|root| {
                inside(kept, root, cfg!(windows)) || inside(root, kept, cfg!(windows))
            }),
            "The install folder overlaps retained Sync data or unsaved drafts. Move the installation away from that data before uninstalling."
        );
    }
    Ok(())
}

/// App-specific work used by the Windows uninstall callback.
pub trait HookHost {
    type Plan;
    type Report;

    fn state_directory(&self) -> Option<PathBuf>;
    fn draft_paths(&self, state: &Path) -> Vec<PathBuf>;
    fn isolated_profile(&self) -> bool;
    fn remove_registrations(&self);
    fn prepare_hook_purge(&self) -> anyhow::Result<Self::Plan>;
    fn purge(
        &self,
        plan: Self::Plan,
        state: Option<PathBuf>,
        limit: Duration,
    ) -> anyhow::Result<Self::Report>;
    fn kept_drafts_notice(&self, report: &Self::Report) -> Option<String>;
    fn fallback_drafts_notice(&self, drafts: &[PathBuf]) -> Option<String>;
    fn remove_leftovers(
        &self,
        drafts: &[PathBuf],
        remove: bool,
        notify_drafts: bool,
        sync_unverified: bool,
    ) -> Launch;
    fn show_notice(&self, notice: &str);
}

const WINDOWS_SYNC_UNVERIFIED: &str = "Okilum could not verify that Sync was stopped and unregistered. The Okilum-Sync task may still be registered and syncing. Reinstall Okilum and check Sync in Settings.";

pub fn windows_hook<H: HookHost>(host: &H) -> anyhow::Result<H::Report> {
    // Keep 16 seconds for the final helper, fallback lookup and warning.
    // A quick registry or Sync check leaves more time for the data purge.
    let work_deadline = Instant::now() + Duration::from_secs(41);
    // Arm the read-only drafts notice before cleanup (#3307).
    let state = host.state_directory();
    let drafts = state
        .as_deref()
        .map(|state| host.draft_paths(state))
        .unwrap_or_default();
    let notice = host.remove_leftovers(&drafts, false, true, false);
    host.remove_registrations();
    let prepared = host.prepare_hook_purge();
    let sync_unverified = prepared.is_err() && !host.isolated_profile();
    let outcome = prepared.and_then(|plan| {
        host.purge(
            plan,
            state,
            work_deadline.saturating_duration_since(Instant::now()),
        )
    });
    let notifying = notice.started();
    // After a verified purge, clean the records Velopack writes on exit.
    // A separate Sync notice is needed even when the drafts helper started.
    let remove = outcome.is_ok();
    let notify_drafts = !notifying;
    if remove || sync_unverified {
        let started = host
            .remove_leftovers(&drafts, remove, notify_drafts, sync_unverified)
            .started();
        if started {
            return outcome;
        }
    }

    let drafts_notice = if notify_drafts {
        match &outcome {
            Ok(report) => host.kept_drafts_notice(report),
            Err(_) => host.fallback_drafts_notice(&drafts),
        }
    } else {
        None
    };
    let notice = [
        sync_unverified.then_some(WINDOWS_SYNC_UNVERIFIED),
        drafts_notice.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("\n\n");
    if !notice.is_empty() {
        host.show_notice(&notice);
    }
    outcome
}

/// A fast hook exits the process on return. An OS call that has not
/// returned by its deadline cannot prevent the next independent step.
/// Reader state and draft paths (1s each), registrations (4s) and Sync
/// (29s) share 41s with the purge. The final helper (10s), fallback read
/// (1s) and warning (5s)
/// have their own time. The initial drafts launch overlaps the work.
pub fn hook_step<T: Send + 'static>(
    name: &str,
    limit: Duration,
    run: impl FnOnce() -> T + Send + 'static,
) -> anyhow::Result<T> {
    use anyhow::Context as _;
    anyhow::ensure!(!limit.is_zero(), "No time remains for {name}");
    let deadline = Instant::now() + limit;
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name(format!("uninstall-{name}"))
        .spawn(move || {
            let _ = send.send(run());
        })
        .with_context(|| format!("Could not start {name}"))?;
    receive
        .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
        .with_context(|| format!("Could not finish {name}"))
}

/// A detached-helper launch, done or still running on its own thread.
pub enum Launch {
    Done(bool),
    Running(std::thread::JoinHandle<bool>),
}
impl Launch {
    /// Whether the helper started (waits for a launch still running; each is
    /// bounded by the platform launcher).
    fn started(self) -> bool {
        match self {
            Self::Done(started) => started,
            Self::Running(launch) => launch.join().unwrap_or(false),
        }
    }
}

/// The rest of the uninstall (`windows_uninstall_cleanup.ps1`) has to wait
/// until Velopack's Update.exe exits: Velopack appends to its per-app log
/// after this hook returns, and Explorer records the shortcuts and
/// executables while they are removed. Velopack runs the hook in a job that
/// ends with it, which kills ordinary child processes, so the waiting
/// cleanup is created through WMI (`Win32_Process.Create`), outside that job.
#[cfg(windows)]
pub fn remove_leftovers_after_exit(
    root: &Path,
    updater: Option<u32>,
    drafts: &[PathBuf],
    remove: bool,
    notify: bool,
    sync_unverified: bool,
) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Some(local) = dirs::data_local_dir() else {
        return false;
    };
    // Exit status 0 only when WMI answers and reports the process created.
    let launch = format!(
        "try {{ $created = Invoke-CimMethod -ErrorAction Stop -OperationTimeoutSec 8 \
         -ClassName Win32_Process -MethodName Create -Arguments @{{CommandLine='powershell.exe -NoProfile \
         -NonInteractive -WindowStyle Hidden -EncodedCommand {}'}} }} catch {{ exit 1 }}; \
         if ($null -ne $created -and $created.ReturnValue -eq 0) {{ exit 0 }} else {{ exit 1 }}",
        encoded_command(&cleanup_script(root, updater, &local, drafts, remove, notify, sync_unverified.then_some(WINDOWS_SYNC_UNVERIFIED)))
    );
    let mut command = Command::new("powershell.exe");
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &launch,
        ])
        .creation_flags(CREATE_NO_WINDOW);
    // A launcher that hangs counts as not started; the hook never waits
    // on it before the Sync stop and the purge.
    run_bounded(&mut command, HELPER_LAUNCH_LIMIT)
}

/// How long the hook waits for one detached-helper launch (#3307).
#[cfg(windows)]
const HELPER_LAUNCH_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Run `command` to completion within `limit`: true only when it exited
/// successfully in time; one still running at the deadline is killed.
fn run_bounded(command: &mut std::process::Command, limit: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + limit;
    let Ok(mut child) = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return false;
    };
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(
                deadline
                    .saturating_duration_since(std::time::Instant::now())
                    .min(std::time::Duration::from_millis(50)),
            ),
            _ => {
                // Termination is asynchronous on Windows: never wait for it.
                let _ = child.kill();
                return false;
            }
        }
    }
}

/// The Velopack Update.exe that runs this hook, for the cleanup to wait on
/// (#3330): Velopack starts the hook as its own child.
#[cfg(windows)]
pub fn running_updater() -> Option<u32> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    let own = Pid::from_u32(std::process::id());
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[own]), ProcessRefreshKind::new());
    let parent = system.process(own)?.parent()?;
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[parent]),
        ProcessRefreshKind::new(),
    );
    updater_process(parent.as_u32(), system.process(parent).map(|p| p.name()))
}

/// `parent` when its executable is Velopack's `Update.exe`: a hook started
/// some other way has no verified updater identity for destructive cleanup.
#[cfg_attr(not(windows), allow(dead_code))]
fn updater_process(parent: u32, name: Option<&std::ffi::OsStr>) -> Option<u32> {
    name.is_some_and(|name| name.eq_ignore_ascii_case("Update.exe"))
        .then_some(parent)
}

/// `windows_uninstall_cleanup.ps1` with its install root, the running
/// Update.exe's process id (0: unknown), local app data and the drafts
/// folder whose remaining journals it lists (empty: none).
fn cleanup_script(
    root: &Path,
    updater: Option<u32>,
    local: &Path,
    drafts: &[PathBuf],
    remove: bool,
    notify: bool,
    sync_warning: Option<&str>,
) -> String {
    let drafts: Vec<String> = drafts.iter().map(|d| d.display().to_string()).collect();
    format!(
        "$Root={}\n$Updater={}\n$Local={}\n$Drafts={}\n$Remove=${remove}\n$Notify=${notify}\n$SyncWarning={}\n{}",
        powershell_string(&root.display().to_string()),
        updater.unwrap_or(0),
        powershell_string(&local.display().to_string()),
        powershell_string(&drafts.join("\n")),
        powershell_string(sync_warning.unwrap_or_default()),
        include_str!("windows_uninstall_cleanup.ps1")
    )
}

/// A PowerShell expression for `text`, carried as base64 UTF-8: PowerShell
/// also ends single-quoted strings at typographic quotes (`O’Brien`).
fn powershell_string(text: &str) -> String {
    format!(
        "[System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String('{}'))",
        base64_encode(text.as_bytes())
    )
}

/// PowerShell `-EncodedCommand`: base64 of the UTF-16LE script.
fn encoded_command(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64_encode(&bytes)
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                TABLE[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_settings_uninstall_protects_editors_before_stopping_sync() {
        let mut sync_stopped = false;
        let error = futures::executor::block_on(settings_uninstall(
            &mut sync_stopped,
            |_| anyhow::bail!("Could not save or journal the note"),
            async |stopped| {
                *stopped = true;
                Ok(())
            },
            |_, ()| panic!("must not launch after editor protection fails"),
        ))
        .unwrap_err();
        assert!(!sync_stopped, "editor failure must leave Sync running");
        assert_eq!(error.to_string(), "Could not save or journal the note");
    }

    #[test]
    fn windows_settings_uninstall_explains_failures_after_sync_stops() {
        for editor_changed in [false, true] {
            let mut events = Vec::new();
            let error = futures::executor::block_on(settings_uninstall(
                &mut events,
                |events| {
                    events.push("protect");
                    anyhow::ensure!(
                        !editor_changed || !events.contains(&"stop"),
                        "Could not save the latest edit"
                    );
                    Ok(())
                },
                async |events| {
                    events.push("stop");
                    Ok(())
                },
                |events, ()| {
                    events.push("launch");
                    anyhow::bail!("Update.exe could not start")
                },
            ))
            .unwrap_err();
            let message = format!("{error:#}");
            assert!(message.contains("Sync was turned off"), "{message}");
            assert!(message.contains("Settings → Sync"), "{message}");
            if editor_changed {
                assert_eq!(events, ["protect", "stop", "protect"]);
                assert!(message.contains("Could not save the latest edit"));
            } else {
                assert_eq!(events, ["protect", "stop", "protect", "launch"]);
                assert!(message.contains("Update.exe could not start"));
            }
        }
    }

    #[test]
    fn encoded_command_is_powershell_utf16le_base64() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        // Checked against Python: base64("ls 'a'".encode("utf-16-le")).
        assert_eq!(encoded_command("ls 'a'"), "bABzACAAJwBhACcA");
    }

    #[test]
    #[ignore = "run explicitly on a host with PowerShell"]
    fn windows_cleanup_powershell_behavior() {
        use std::process::{Command, Stdio};

        let temp = tempfile::tempdir().unwrap();
        let scratch = temp.path();
        std::fs::create_dir(scratch.join("velopack")).unwrap();
        let update = scratch.join("Update.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &update).unwrap();
        let mut updater = Command::new(update)
            .args([
                "--ignored",
                "--exact",
                "windows_uninstall::tests::windows_cleanup_updater_fixture",
            ])
            .env(
                "OKILUM_TEST_UPDATER_RELEASE",
                scratch.join("updater-release"),
            )
            .stdout(Stdio::null())
            .spawn()
            .unwrap();

        let updater_pid = updater.id();
        let reap = std::thread::spawn(move || updater.wait());
        let root = Path::new(r"D:\Moved Okilum");
        let cleanup = scratch.join("cleanup.ps1");
        std::fs::write(
            &cleanup,
            cleanup_script(root, Some(updater_pid), scratch, &[], true, false, None),
        )
        .unwrap();
        std::fs::write(
            scratch.join("cleanup.ps1.unknown"),
            cleanup_script(root, None, scratch, &[], true, false, None),
        )
        .unwrap();
        let harness = scratch.join("harness.ps1");
        std::fs::write(&harness, include_str!("windows_uninstall/cleanup_test.ps1")).unwrap();
        let result = Command::new("pwsh")
            .args(["-NoProfile", "-NonInteractive", "-File"])
            .arg(harness)
            .arg(cleanup)
            .arg(scratch)
            .arg(updater_pid.to_string())
            .env("TEMP", scratch)
            .env("TMP", scratch)
            .env("TMPDIR", scratch)
            .output();
        std::fs::write(scratch.join("updater-release"), []).unwrap();
        assert!(reap.join().unwrap().unwrap().success());

        let result = result.expect("start PowerShell");
        let stdout = String::from_utf8_lossy(&result.stdout);
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.success(), "{stdout}\n{stderr}");
        println!("{stdout}");
    }

    #[test]
    #[ignore = "process fixture for windows_cleanup_powershell_behavior"]
    fn windows_cleanup_updater_fixture() {
        let release = PathBuf::from(std::env::var_os("OKILUM_TEST_UPDATER_RELEASE").unwrap());
        let deadline = Instant::now() + Duration::from_secs(60);
        while !release.exists() {
            assert!(Instant::now() < deadline, "Update.exe fixture timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn windows_cleanup_script_carries_the_running_updater() {
        let local = Path::new(r"C:\Users\o\AppData\Local");
        let root = Path::new(r"D:\Apps\Okilum moved");
        let script = cleanup_script(root, Some(4242), local, &[], true, false, None);
        let mut lines = script.lines();
        assert_eq!(
            lines.next(),
            Some(format!("$Root={}", powershell_string(r"D:\Apps\Okilum moved")).as_str())
        );
        assert_eq!(lines.next(), Some("$Updater=4242"));
        assert!(!script.contains(&powershell_string(
            r"C:\Users\o\AppData\Local\BeFeast.Okilum"
        )));

        let update = std::ffi::OsStr::new("UPDATE.EXE");
        assert_eq!(updater_process(4242, Some(update)), Some(4242));
        assert_eq!(
            updater_process(4242, Some(std::ffi::OsStr::new("explorer.exe"))),
            None
        );
        assert_eq!(updater_process(4242, None), None);
    }

    #[test]
    fn windows_cleanup_script_quotes_its_paths_and_covers_shell_records() {
        // A typographic apostrophe ends a single-quoted PowerShell string too.
        let local = Path::new("C:\\Users\\o’brien\\AppData\\Local");
        let drafts = [
            local.join("okilum").join("editor-drafts"),
            PathBuf::from(r"D:\Okilum’s drafts"),
        ];
        let root = local.join("Moved [Okilum]");
        let script = cleanup_script(&root, None, local, &drafts, true, false, None);
        let root_text = root.display().to_string();
        let mut lines = script.lines();
        assert_eq!(
            lines.next(),
            Some(format!("$Root={}", powershell_string(&root_text)).as_str())
        );
        assert_eq!(lines.next(), Some("$Updater=0"));
        assert_eq!(
            lines.next(),
            Some(format!("$Local={}", powershell_string(&local.display().to_string())).as_str())
        );
        assert_eq!(
            lines.next(),
            Some(
                format!(
                    "$Drafts={}",
                    powershell_string(&format!("{}\n{}", drafts[0].display(), drafts[1].display()))
                )
                .as_str()
            )
        );
        // Only base64 sits between quotes: no apostrophe of any kind.
        let head: String = script.lines().take(4).collect();
        for quote in ['\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}', '"'] {
            assert!(!head.contains(quote), "{head}");
        }
        assert_eq!(head.matches('\'').count(), 6, "{head}");
        assert_eq!(
            powershell_string("O’Brien"),
            "[System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String('T+KAmUJyaWVu'))"
        );
        assert!(script.contains("Get-ChildItem -LiteralPath $folder"));
        assert!(script.contains("$Drafts -split"));
        assert!(script.contains("MessageBox]::Show($text"));
        assert!(script.contains("\n$Remove=$true\n$Notify=$false\n"));
        let notice_only = cleanup_script(&root, None, local, &[], false, true, None);
        assert!(notice_only.contains("FromBase64String(''))\n$Remove=$false\n$Notify=$true\n"));
        for wanted in [
            "velopack_BeFeast.Okilum.log",
            r"Shell\MuiCache",
            r"Compatibility Assistant\Store",
            "ApplicationAssociationToasts",
            r"Search\JumplistData",
            r"Start\TileProperties\W~$id",
            "UserAssist",
        ] {
            assert!(script.contains(wanted), "cleanup misses {wanted}");
        }
    }

    #[derive(Default)]
    struct HookFixture {
        events: std::cell::RefCell<Vec<&'static str>>,
        hang_registration: bool,
        hang_sync: bool,
        fail_launch: bool,
        fallback: std::cell::RefCell<Option<String>>,
    }

    impl HookHost for HookFixture {
        type Plan = ();
        type Report = ();

        fn state_directory(&self) -> Option<PathBuf> {
            None
        }
        fn draft_paths(&self, _: &Path) -> Vec<PathBuf> {
            unreachable!()
        }
        fn isolated_profile(&self) -> bool {
            false
        }
        fn remove_registrations(&self) {
            self.events.borrow_mut().push("registry");
            #[cfg(unix)]
            if self.hang_registration {
                use std::process::Command;
                use std::time::Duration;
                let started = std::time::Instant::now();
                let result = hook_step("registry", Duration::from_millis(100), || {
                    run_bounded(
                        Command::new("/bin/sh").args(["-c", "exec sleep 30"]),
                        Duration::from_secs(2),
                    )
                });
                assert!(result.is_err());
                assert!(started.elapsed() < Duration::from_secs(1));
            }
        }
        fn prepare_hook_purge(&self) -> anyhow::Result<()> {
            self.events.borrow_mut().push("Sync");
            if self.hang_sync {
                hook_step("Sync", std::time::Duration::from_millis(10), || {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                })?;
            }
            Ok(())
        }
        fn purge(&self, _: (), _: Option<PathBuf>, _: Duration) -> anyhow::Result<()> {
            self.events.borrow_mut().push("purge");
            Ok(())
        }
        fn kept_drafts_notice(&self, _: &()) -> Option<String> {
            None
        }
        fn fallback_drafts_notice(&self, _: &[PathBuf]) -> Option<String> {
            None
        }
        fn remove_leftovers(
            &self,
            drafts: &[PathBuf],
            remove: bool,
            _: bool,
            warn: bool,
        ) -> Launch {
            assert!(drafts.is_empty());
            self.events.borrow_mut().push(if warn {
                "Sync warning"
            } else if remove {
                "cleanup"
            } else {
                "draft notice"
            });
            Launch::Done(!self.fail_launch)
        }
        fn show_notice(&self, notice: &str) {
            self.fallback.replace(Some(notice.to_owned()));
        }
    }

    #[cfg(unix)]
    #[test]
    fn hung_registry_child_leaves_time_for_sync_and_cleanup() {
        let host = HookFixture {
            hang_registration: true,
            ..Default::default()
        };
        windows_hook(&host).unwrap();
        assert_eq!(
            *host.events.borrow(),
            ["draft notice", "registry", "Sync", "purge", "cleanup"]
        );
    }

    #[test]
    fn sync_timeout_warns_without_drafts_and_skips_the_purge() {
        for fail_launch in [false, true] {
            let host = HookFixture {
                hang_sync: true,
                fail_launch,
                ..Default::default()
            };
            assert!(windows_hook(&host).is_err());
            assert_eq!(
                *host.events.borrow(),
                ["draft notice", "registry", "Sync", "Sync warning"]
            );
            assert_eq!(
                host.fallback.borrow().as_deref(),
                fail_launch.then_some(WINDOWS_SYNC_UNVERIFIED)
            );
        }
    }

    #[test]
    fn sync_warning_is_independent_of_drafts() {
        let local = Path::new("Local");
        let warning = "The Sync task may still be registered and syncing.";
        let script = cleanup_script(local, None, local, &[], false, false, Some(warning));
        assert!(script.contains(&format!("$SyncWarning={}\n", powershell_string(warning))));
        assert!(script.contains("if ($SyncWarning) {"));
        assert!(script.contains("MessageBox]::Show($SyncWarning"));
    }

    /// #3307: a helper launch that never returns cannot hold the Windows
    /// hook past its budget; it counts as not started and is killed.
    #[cfg(unix)]
    #[test]
    fn a_hanging_helper_launch_is_bounded_and_counts_as_not_started() {
        let limit = std::time::Duration::from_millis(300);
        let started = std::time::Instant::now();
        assert!(!run_bounded(
            std::process::Command::new("/bin/sh").args(["-c", "exec sleep 30"]),
            limit
        ));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert!(!run_bounded(
            std::process::Command::new("/bin/sh").args(["-c", "exit 1"]),
            limit
        ));
        assert!(!run_bounded(
            &mut std::process::Command::new("/nonexistent/okilum-launcher"),
            limit
        ));
        // Positive control: a launch that succeeds in time.
        assert!(run_bounded(
            std::process::Command::new("/bin/sh").args(["-c", "exit 0"]),
            std::time::Duration::from_secs(5)
        ));
    }
}
