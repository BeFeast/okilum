use okilum_shell::app_footprint_fixture::*;
use std::path::{Path, PathBuf};

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// #3307 through the Windows hook: a kept draft stays beside Sync's
/// identity in the state root; the detached cleanup, started before the
/// purge, gets the drafts folder to list, and when it cannot start the
/// hook shows the notice itself.
#[test]
fn windows_hook_keeps_an_unexported_draft_and_reports_it() {
    let fixture = tempfile::tempdir().unwrap();
    let host = FakeHost::new(fixture.path());
    // Native separators: the notice names the journal as listed on disk.
    let journal = host.state.join("editor-drafts").join("k.json");
    let text = serde_json::json!({
        "path": fixture.path().join("O’Brien.md"), "base": "", "text": "only"
    })
    .to_string();
    write(&journal, &text);
    write(&host.state.join("editor-drafts/k.lock"), "");
    write(&host.documents.join(DRAFT_EXPORT_FOLDER), "not a folder");
    let report = windows_hook(&host).unwrap();
    assert_eq!(std::fs::read_to_string(&journal).unwrap(), text);
    assert!(!host.state.join("settings.json").exists(), "{report:?}");
    assert!(!host.state.join("editor-drafts/k.lock").exists());
    assert!(host.sync.join("config/cert.pem").exists());
    assert_eq!(report.kept_drafts.len(), 1, "{report:?}");
    assert_eq!(report.kept_for_sync, vec![host.state.clone()]);
    assert_eq!(report.kept_for_drafts, vec![host.state.clone()]);
    assert!(
        host.drafts
            .borrow()
            .contains(&host.state.join("editor-drafts")),
        "{:?}",
        host.drafts.borrow()
    );
    assert_eq!(*host.notice.borrow(), None, "the cleanup lists them");
    // The cleanup cannot start: the hook shows the notice.
    let mut host = FakeHost::new(fixture.path());
    host.armed = false;
    let report = windows_hook(&host).unwrap();
    assert_eq!(report.kept_drafts.len(), 1, "{report:?}");
    let notice = host.notice.borrow().clone().unwrap();
    assert!(notice.contains(&journal.display().to_string()), "{notice}");
    assert!(notice.contains("O’Brien.md"), "{notice}");
    // Positive control: with the export working, the draft goes and no
    // notice is shown; Sync's identity still stays.
    std::fs::remove_file(host.documents.join(DRAFT_EXPORT_FOLDER)).unwrap();
    let mut host = FakeHost::new(fixture.path());
    host.armed = false;
    let report = windows_hook(&host).unwrap();
    assert!(report.kept_drafts.is_empty(), "{report:?}");
    assert_eq!(report.exported_drafts.len(), 1, "{report:?}");
    assert!(!host.state.join("editor-drafts").exists(), "{report:?}");
    assert!(host.sync.join("config/cert.pem").exists());
    assert_eq!(*host.notice.borrow(), None);
}

/// #3307: a slow read-only notice launch never delays the Sync stop or
/// the purge; its outcome is only awaited after them.
#[test]
fn a_slow_notice_launch_does_not_delay_the_stop_or_the_purge() {
    use std::sync::atomic::Ordering::SeqCst;
    let fixture = tempfile::tempdir().unwrap();
    let mut host = FakeHost::new(fixture.path());
    host.notice_launch = Some(std::time::Duration::from_secs(2));
    // The purge starts while the notice launch is still pending.
    let (done, purged) = (host.notice_done.clone(), host.purged.clone());
    let pending_at_purge = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let pending = pending_at_purge.clone();
    okilum_shell_platform::app_footprint_purge::set_purge_hook(Some(Box::new(
        move |event, _: &Path| match event {
            "guarded" => pending.store(!done.load(SeqCst), SeqCst),
            "purged" => purged.store(true, SeqCst),
            _ => {}
        },
    )));
    let started = std::time::Instant::now();
    let report = windows_hook(&host);
    okilum_shell_platform::app_footprint_purge::set_purge_hook(None);
    let report = report.unwrap();
    let stopped = host.stopped_at.get().unwrap();
    assert!(
        stopped.duration_since(started) < std::time::Duration::from_secs(1),
        "the stop waited for the launch"
    );
    assert!(
        pending_at_purge.load(SeqCst),
        "the purge waited for the launch"
    );
    assert!(
        host.notice_done.load(SeqCst),
        "the launch was awaited after"
    );
    assert!(!host.state.join("settings.json").exists(), "{report:?}");
    assert_eq!(
        host.events(),
        [
            "state",
            "notice",
            "registrations",
            "roots",
            "stop",
            "leftovers"
        ]
    );
}

/// #3307: Sync cannot be stopped, so the hook keeps app data. The drafts
/// notice was armed before the stop, and when it could not start the
/// hook names the journals that stay itself.
#[test]
fn windows_hook_names_the_drafts_that_stay_when_sync_cannot_be_stopped() {
    let fixture = tempfile::tempdir().unwrap();
    let mut host = FakeHost::new(fixture.path());
    // Native separators: the notice names the journal as listed on disk.
    let journal = host.state.join("editor-drafts").join("k.json");
    let text = serde_json::json!({"path": fixture.path().join("n.md"), "base": "", "text": "only"})
        .to_string();
    write(&journal, &text);
    host.stop = Err("Sync helper is not answering");
    assert!(windows_hook(&host).is_err());
    assert_eq!(
        host.events(),
        [
            "state",
            "notice",
            "registrations",
            "roots",
            "stop",
            "sync warning"
        ]
    );
    assert!(host
        .drafts
        .borrow()
        .contains(&host.state.join("editor-drafts")));
    assert_eq!(*host.notice.borrow(), None, "the armed helper lists them");
    let mut host = FakeHost::new(fixture.path());
    host.stop = Err("Sync helper is not answering");
    host.armed = false;
    assert!(windows_hook(&host).is_err());
    assert!(host.untouched());
    assert_eq!(std::fs::read_to_string(&journal).unwrap(), text);
    let notice = host.notice.borrow().clone().unwrap();
    assert!(notice.contains(&journal.display().to_string()), "{notice}");
    assert!(notice.contains("kept its app data"), "{notice}");
}

/// #4016: the drafts folder is offered as Okilum names it first, then as
/// resolved. The fallback notice and the Windows cleanup helper read the
/// first spelling that exists; sorting put `\\?\C:\…` (or here, a resolved
/// target that sorts earlier) ahead of the folder the app uses.
#[cfg(unix)]
#[test]
fn draft_spellings_keep_the_folder_as_named_first() {
    let fixture = tempfile::tempdir().unwrap();
    // The resolved target sorts before the named path.
    let real = fixture.path().join("a-real");
    write(&real.join("editor-drafts").join("k.json"), "{}");
    let state = fixture.path().join("z-state");
    std::os::unix::fs::symlink(&real, &state).unwrap();
    let named = state.join("editor-drafts");
    let spellings = draft_spellings(&state);
    // Control: the resolved spelling is offered too and differs.
    let resolved = std::fs::canonicalize(&named).unwrap();
    assert_ne!(resolved, named);
    assert!(spellings.contains(&resolved), "{spellings:?}");
    assert_eq!(spellings.first(), Some(&named), "{spellings:?}");
    let unique: std::collections::BTreeSet<_> = spellings.iter().collect();
    assert_eq!(unique.len(), spellings.len(), "{spellings:?}");
}

/// #3307: the post-quit macOS cleanup never removes a Library folder
/// that holds a state folder left for kept drafts.
#[cfg(unix)]
#[test]
fn macos_cleanup_keeps_a_library_folder_holding_kept_drafts() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().join("home");
    let lib = home.join("Library");
    let bin = fixture.path().join("bin");
    write(&bin.join("defaults"), "#!/bin/sh\nexit 0\n");
    std::fs::set_permissions(bin.join("defaults"), std::fs::Permissions::from_mode(0o755)).unwrap();
    write(&lib.join("Preferences/com.befeast.okilum.plist"), "x");
    let state = lib.join("Caches/com.befeast.okilum/state");
    write(&state.join("editor-drafts/k.json"), "draft");
    let exited = std::process::Command::new("true").spawn().unwrap();
    let pid = exited.id();
    let mut exited = exited;
    exited.wait().unwrap();
    let status = std::process::Command::new("/bin/sh")
        .args(["-c", MACOS_CLEANUP, "okilum-uninstall"])
        .arg("com.befeast.okilum")
        .arg(pid.to_string())
        .arg(&state)
        .env("HOME", &home)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        std::fs::read_to_string(state.join("editor-drafts/k.json")).unwrap(),
        "draft"
    );
    assert!(
        !lib.join("Preferences/com.befeast.okilum.plist").exists(),
        "positive control: other folders still go"
    );
    // A regular state folder whose drafts folder (passed resolved) lies
    // in the Caches folder: that folder stays too.
    let state = lib.join("Application Support/com.befeast.okilum");
    write(&state.join("settings.json"), "{}");
    let drafts = lib.join("Caches/com.befeast.okilum/linked-drafts");
    write(&drafts.join("k.json"), "linked draft");
    // A linked journal's target in another cleaned folder stays too.
    let target = lib.join("WebKit/com.befeast.okilum/k2.json");
    write(&target, "linked journal");
    let status = std::process::Command::new("/bin/sh")
        .args(["-c", MACOS_CLEANUP, "okilum-uninstall"])
        .arg("com.befeast.okilum")
        .arg(pid.to_string())
        .arg(&state)
        .arg(&drafts)
        .arg(&target)
        .env("HOME", &home)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        std::fs::read_to_string(drafts.join("k.json")).unwrap(),
        "linked draft"
    );
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "linked journal");
}

#[cfg(unix)]
#[test]
fn macos_cleanup_names_journals_written_after_settlement() {
    use std::io::Write as _;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::process::{Command, Stdio};

    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().to_path_buf();
    let state = base.join("state/okilum");
    let documents = base.join("Documents");
    let note = base.join("Notes/edited.md");
    write(&note, "saved text");
    write(
        &state.join("editor-drafts/k1.json"),
        &serde_json::json!({"path": note, "base": "saved text", "text": "only copy"}).to_string(),
    );
    let real_home = base.join("real home");
    let home = base.join("home");
    let cache = real_home.join("Library/Caches/com.befeast.okilum");
    let drafts = state.join("editor-drafts");
    std::fs::create_dir_all(&cache).unwrap();
    symlink(&real_home, &home).unwrap();
    std::fs::rename(&drafts, cache.join("journals")).unwrap();
    symlink(cache.join("journals"), &drafts).unwrap();
    let known = drafts.join("already-reported.json");
    write(&known, "unreadable draft");
    let plan = Plan::remove_all(std::slice::from_ref(&state)).leaving_drafts_folder();
    let report = purge_planned(&plan, Some(&state), &base.join("tmp"), &documents);
    assert_eq!(report.kept_drafts.len(), 1, "{report:?}");
    assert_eq!(report.kept_drafts[0].source, known);
    assert_eq!(report.exported_drafts.len(), 1, "{report:?}");

    let bin = base.join("bin");
    for (name, script) in [
        ("defaults", ":"),
        ("osascript", "printf '%s\\n' \"$@\" > \"$HOME/alert\""),
        (
            "sleep",
            "[ \"$1\" != 0.5 ] || touch \"$HOME/cleanup-waiting\"\nexec /bin/sleep \"$@\"",
        ),
    ] {
        let command = bin.join(name);
        write(&command, &format!("#!/bin/sh\n{script}\n"));
        std::fs::set_permissions(command, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let preferences = home.join("Library/Preferences/com.befeast.okilum.plist");
    write(&preferences, "preferences");
    write(&drafts.join("ignore.lock"), "bookkeeping");
    let journal = drafts.join("late draft.JSON");
    let interrupted = drafts.join(".tmpLate");
    let mut editor = Command::new("/bin/sh")
        .args([
            "-c",
            "read -r start; printf latest > \"$1\"; printf interrupted > \"$2\"",
            "editor",
        ])
        .arg(&journal)
        .arg(&interrupted)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut cleanup = Command::new("/bin/sh")
        .args(["-c", MACOS_CLEANUP, "okilum-uninstall"])
        .arg("com.befeast.okilum")
        .arg(editor.id().to_string())
        .arg(&state)
        .args(&report.drafts_left)
        .arg(format!("reported:{}", known.display()))
        .env("HOME", &home)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !home.join("cleanup-waiting").exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "cleanup must wait for the editor"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!journal.exists());
    writeln!(editor.stdin.take().unwrap(), "quit").unwrap();
    assert!(editor.wait().unwrap().success());
    assert!(cleanup.wait().unwrap().success());
    assert!(!preferences.exists(), "ordinary Library cleanup still runs");
    let alert = std::fs::read_to_string(home.join("alert"))
        .expect("post-quit cleanup must name the journals the purge did not see");
    assert!(alert.contains(&journal.display().to_string()), "{alert}");
    assert!(
        alert.contains(&interrupted.display().to_string()),
        "{alert}"
    );
    assert!(!alert.contains("ignore.lock"), "{alert}");
    assert!(!alert.contains("already-reported.json"), "{alert}");
    assert_eq!(std::fs::read_to_string(&journal).unwrap(), "latest");
    assert_eq!(
        std::fs::read_to_string(&interrupted).unwrap(),
        "interrupted"
    );
    assert_eq!(std::fs::read_to_string(&known).unwrap(), "unreadable draft");
}

/// Records what `windows_hook` asks of the machine, in order.
struct FakeHost {
    roots: Vec<PathBuf>,
    sync: PathBuf,
    state: PathBuf,
    documents: PathBuf,
    stop: Result<(), &'static str>,
    isolated: bool,
    events: std::cell::RefCell<Vec<&'static str>>,
    /// Whether the detached cleanup starts; the drafts folder it got.
    armed: bool,
    /// How long the read-only notice launch takes, if it runs on a thread.
    notice_launch: Option<std::time::Duration>,
    /// When the Sync stop was reached.
    stopped_at: std::cell::Cell<Option<std::time::Instant>>,
    /// Set when the notice launch thread has finished; checked by the
    /// removing launch, which must come after the purge (`purged`).
    notice_done: std::sync::Arc<std::sync::atomic::AtomicBool>,
    purged: std::sync::Arc<std::sync::atomic::AtomicBool>,
    drafts: std::cell::RefCell<Vec<PathBuf>>,
    /// What the hook showed itself when the cleanup could not start.
    notice: std::cell::RefCell<Option<String>>,
}
impl FakeHost {
    /// `%LOCALAPPDATA%\okilum` with Sync's identity inside it (Sync's own
    /// spelling `Okilum`) and `%APPDATA%\okilum` with config.
    fn new(fixture: &Path) -> Self {
        let local = fixture.join("Local");
        let state = local.join("okilum");
        write(&state.join("settings.json"), "{}");
        write(&state.join("reader/index.bin"), "index");
        write(&state.join("Sync/config/cert.pem"), "certificate");
        write(&state.join("Sync/sidecar.json"), "{}");
        write(&state.join("SyncDirect/direct.json"), "{}");
        let config = fixture.join("Roaming").join("okilum");
        write(&config.join("reader-layout.json"), "{}");
        let spelled = if IGNORE_CASE { "Okilum" } else { "okilum" };
        Self {
            roots: vec![state.clone(), config],
            sync: local.join(spelled).join("Sync"),
            state,
            documents: fixture.join("Documents"),
            stop: Ok(()),
            isolated: false,
            events: Default::default(),
            armed: true,
            notice_launch: None,
            stopped_at: Default::default(),
            notice_done: Default::default(),
            purged: Default::default(),
            drafts: Default::default(),
            notice: Default::default(),
        }
    }
    fn event(&self, name: &'static str) {
        self.events.borrow_mut().push(name);
    }
    fn events(&self) -> Vec<&'static str> {
        self.events.borrow().clone()
    }
    /// Nothing of the fixture was removed.
    fn untouched(&self) -> bool {
        self.state.join("settings.json").exists()
            && self.state.join("reader/index.bin").exists()
            && self.roots[1].join("reader-layout.json").exists()
            && self.state.join("Sync/config/cert.pem").exists()
    }
}
impl WindowsHost for FakeHost {
    fn roots(&self) -> Vec<PathBuf> {
        self.event("roots");
        self.roots.clone()
    }
    fn sync_state_directory(&self) -> anyhow::Result<PathBuf> {
        Ok(self.sync.clone())
    }
    fn stop_sync(&self) -> anyhow::Result<()> {
        self.event("stop");
        self.stopped_at.set(Some(std::time::Instant::now()));
        assert!(
            self.untouched(),
            "Sync is stopped before anything is removed"
        );
        self.stop.map_err(anyhow::Error::msg)
    }
}
impl HookHost for FakeHost {
    type Plan = Plan;
    type Report = Report;

    fn isolated_profile(&self) -> bool {
        self.isolated
    }
    fn remove_registrations(&self) {
        self.event("registrations");
    }
    fn state_directory(&self) -> Option<PathBuf> {
        self.event("state");
        Some(self.state.clone())
    }
    fn draft_paths(&self, state: &Path) -> Vec<PathBuf> {
        draft_spellings(state)
    }
    fn prepare_hook_purge(&self) -> anyhow::Result<Plan> {
        let plan = windows_retention_plan(self)?;
        stop_windows_sync(self)?;
        Ok(plan)
    }
    fn purge(
        &self,
        plan: Plan,
        state: Option<PathBuf>,
        _: std::time::Duration,
    ) -> anyhow::Result<Report> {
        Ok(purge_planned(
            &plan,
            state.as_deref(),
            &self.documents,
            &self.documents,
        ))
    }
    fn kept_drafts_notice(&self, report: &Report) -> Option<String> {
        kept_drafts_notice(report, NOTICE_DIALOG)
    }
    fn fallback_drafts_notice(&self, drafts: &[PathBuf]) -> Option<String> {
        drafts_stay_notice(drafts)
    }
    fn remove_leftovers(
        &self,
        drafts: &[PathBuf],
        remove: bool,
        notify: bool,
        sync_unverified: bool,
    ) -> Launch {
        self.event(match (remove, notify, sync_unverified) {
            (_, _, true) => "sync warning",
            (false, _, false) => "notice",
            (true, false, false) => "leftovers",
            (true, true, false) => "leftovers+notice",
        });
        *self.drafts.borrow_mut() = drafts.to_vec();
        if remove && self.notice_launch.is_some() {
            assert!(
                self.purged.load(std::sync::atomic::Ordering::SeqCst)
                    && !self.state.join("settings.json").exists(),
                "the removing cleanup is launched after the purge has finished"
            );
        }
        let armed = self.armed;
        match self.notice_launch {
            Some(delay) if !remove && !sync_unverified => {
                let done = self.notice_done.clone();
                Launch::Running(std::thread::spawn(move || {
                    std::thread::sleep(delay);
                    done.store(true, std::sync::atomic::Ordering::SeqCst);
                    armed
                }))
            }
            _ => Launch::Done(armed),
        }
    }
    fn show_notice(&self, notice: &str) {
        *self.notice.borrow_mut() = Some(notice.to_owned());
    }
}

/// The hook verifies the Sync stop before purging app data and keeps both
/// Sync identity folders inside the state root.
#[test]
fn windows_hook_stops_sync_first_and_keeps_its_identity_in_the_state_root() {
    let fixture = tempfile::tempdir().unwrap();
    let host = FakeHost::new(fixture.path());
    let report = windows_hook(&host).unwrap();
    assert_eq!(
        host.events(),
        [
            "state",
            "notice",
            "registrations",
            "roots",
            "stop",
            "leftovers"
        ]
    );
    assert!(!host.state.join("settings.json").exists(), "{report:?}");
    assert!(!host.state.join("reader").exists(), "{report:?}");
    assert!(!host.roots[1].exists(), "{report:?}");
    assert_eq!(
        std::fs::read_to_string(host.sync.join("config/cert.pem")).unwrap(),
        "certificate"
    );
    assert!(host.sync.join("sidecar.json").exists());
    assert!(host.state.join("SyncDirect/direct.json").exists());
    assert_eq!(report.kept_for_sync, vec![host.state.clone()]);
    assert!(report.removed.contains(&host.roots[1]), "{report:?}");
    assert!(report.failed.is_empty(), "{report:?}");
}

/// #3319: the hook cannot veto Velopack, so it removes shell entries
/// when stopping Sync fails, while keeping drafts and app data.
#[test]
fn windows_hook_removes_registrations_when_sync_cannot_be_stopped() {
    let fixture = tempfile::tempdir().unwrap();
    let mut host = FakeHost::new(fixture.path());
    host.stop = Err("Sync helper is not answering");
    let draft = host.state.join("editor-drafts/unsaved.json");
    write(&draft, "unsaved");
    let error = windows_hook(&host).unwrap_err();
    assert!(format!("{error:#}").contains("not answering"), "{error:#}");
    assert_eq!(
        host.events(),
        [
            "state",
            "notice",
            "registrations",
            "roots",
            "stop",
            "sync warning"
        ]
    );
    assert!(host.untouched());
    assert_eq!(std::fs::read_to_string(draft).unwrap(), "unsaved");
}

#[test]
fn windows_settings_preflight_refuses_failed_sync_stop() {
    let fixture = tempfile::tempdir().unwrap();
    let mut host = FakeHost::new(fixture.path());
    host.stop = Err("Task Scheduler unavailable");
    let update = fixture.path().join("BeFeast.Okilum/Update.exe");
    write(&update, "");
    let error = preflight_windows_uninstall(&host, &update).unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("could not stop and unregister Sync"));
    assert!(message.contains("Task Scheduler unavailable"));
    assert_eq!(host.events(), ["roots", "state", "stop"]);
    assert!(host.untouched());

    let host = FakeHost::new(fixture.path());
    assert!(preflight_windows_uninstall(&host, &update).is_ok());
    assert_eq!(host.events(), ["roots", "state", "stop"]);
    assert!(host.untouched());
}

#[test]
fn windows_settings_preflight_refuses_a_moved_install_over_retained_data() {
    let fixture = tempfile::tempdir().unwrap();
    let host = FakeHost::new(fixture.path());
    let moved_root = &host.state;
    let update = moved_root.join("Update.exe");
    write(&update, "uninstaller");
    write(&moved_root.join("current/sq.version"), "installed");
    let error = preflight_windows_uninstall(&host, &update).unwrap_err();
    assert!(error.to_string().contains("overlaps retained Sync data"));
    assert_eq!(host.events(), ["roots", "state"]);
    assert!(host.untouched());

    let mut host = FakeHost::new(fixture.path());
    host.state = fixture.path().join("Moved");
    let update = host.state.join("Update.exe");
    write(&update, "uninstaller");
    write(&host.state.join("editor-drafts/unsaved.json"), "unsaved");
    assert!(preflight_windows_uninstall(&host, &update).is_err());
    assert_eq!(host.events(), ["roots", "state"]);
}

/// An unresolvable kept path or root leaves Sync and app data alone.
#[test]
fn windows_hook_keeps_app_data_when_a_path_cannot_be_resolved() {
    let fixture = tempfile::tempdir().unwrap();
    let mut host = FakeHost::new(fixture.path());
    host.sync = PathBuf::from("Okilum").join("Sync");
    assert!(windows_hook(&host).is_err());
    assert_eq!(
        host.events(),
        ["state", "notice", "registrations", "roots", "sync warning"]
    );
    assert!(host.untouched());
    // A dangling link as the final component of a root (#3112 review).
    #[cfg(unix)]
    {
        let host = FakeHost::new(fixture.path());
        let config = host.roots[1].clone();
        std::fs::remove_dir_all(&config).unwrap();
        std::os::unix::fs::symlink(fixture.path().join("gone"), &config).unwrap();
        assert!(windows_hook(&host).is_err());
        assert_eq!(
            host.events(),
            ["state", "notice", "registrations", "roots", "sync warning"]
        );
        assert!(host.state.join("settings.json").exists());
        assert!(std::fs::symlink_metadata(&config).is_ok(), "link kept");
    }
}

/// An isolated Reader profile never touches the account's Sync task, and
/// still keeps its identity.
#[test]
fn windows_hook_in_an_isolated_profile_never_stops_sync() {
    let fixture = tempfile::tempdir().unwrap();
    let mut host = FakeHost::new(fixture.path());
    host.isolated = true;
    windows_hook(&host).unwrap();
    assert_eq!(
        host.events(),
        ["state", "notice", "registrations", "roots", "leftovers"]
    );
    assert!(host.sync.join("config/cert.pem").exists());
    assert!(!host.state.join("settings.json").exists());
}

/// `mklink /J`: junctions need no privilege, unlike directory symlinks.
#[cfg(windows)]
fn junction(link: &Path, target: &Path) {
    let status = std::process::Command::new("cmd")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(link)
        .arg(target)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "mklink /J {}", link.display());
    assert!(std::fs::symlink_metadata(link)
        .unwrap()
        .file_type()
        .is_symlink());
}

#[cfg(windows)]
fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink())
}

/// #3112 review: a dangling junction as the final component of a root
/// (`%APPDATA%\okilum`) refuses in the production hook before Sync is
/// stopped. App data and the junction stay.
#[cfg(windows)]
#[test]
fn windows_hook_refuses_a_dangling_junction_root() {
    let fixture = tempfile::tempdir().unwrap();
    let host = FakeHost::new(fixture.path());
    let config = host.roots[1].clone();
    std::fs::remove_dir_all(&config).unwrap();
    let gone = fixture.path().join("gone");
    std::fs::create_dir_all(&gone).unwrap();
    junction(&config, &gone);
    std::fs::remove_dir(&gone).unwrap();
    let error = windows_hook(&host).unwrap_err();
    assert!(format!("{error:#}").contains("cannot resolve"), "{error:#}");
    assert_eq!(
        host.events(),
        ["state", "notice", "registrations", "roots", "sync warning"]
    );
    assert!(host.state.join("settings.json").exists());
    assert!(host.state.join("Sync/config/cert.pem").exists());
    assert!(is_link(&config), "the junction stays");
}

/// #3109 FIX FIRST: 8.3 short names (CI temp is often `RUNNER~1`) and
/// long names spell the same folder.
#[cfg(windows)]
#[test]
fn windows_short_names_match_their_long_spelling() {
    use std::os::windows::process::CommandExt as _;
    let fixture = tempfile::tempdir().unwrap();
    let long = std::fs::canonicalize(fixture.path())
        .unwrap()
        .join("LongLocalAppData");
    let state = long.join("okilum");
    write(&state.join("Sync/config/cert.pem"), "certificate");
    let output = std::process::Command::new("cmd")
        .raw_arg(format!(
            "/C for %I in (\"{}\") do @echo %~sI",
            long.display().to_string().trim_start_matches(r"\\?\")
        ))
        .output()
        .unwrap();
    let short = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    // Where 8.3 names are disabled `short` is the long spelling.
    assert!(short.is_absolute() && short.exists(), "{output:?}");
    let documents = fixture.path().join("Documents");
    for (root_base, keep_base) in [(&short, &long), (&long, &short)] {
        write(&state.join("settings.json"), "{}");
        let root = root_base.join("okilum");
        let keep = vec![keep_base.join("Okilum").join("Sync")];
        let plan = Plan::keeping(std::slice::from_ref(&root), &keep).unwrap();
        let report = purge_planned(&plan, None, &documents, &documents);
        assert!(report.failed.is_empty(), "{report:?}");
        assert!(!state.join("settings.json").exists(), "{report:?}");
        assert_eq!(
            std::fs::read_to_string(state.join("Sync/config/cert.pem")).unwrap(),
            "certificate"
        );
    }
}

#[test]
fn a_refused_sync_stop_removes_nothing() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state/okilum");
    write(&state.join("settings.json"), "{}");
    let fixture_roots = vec![state.clone()];
    let documents = state.parent().unwrap().join("Documents");
    let mut stopped = false;
    let outcome = stop_then_remove(
        || -> anyhow::Result<()> {
            anyhow::bail!("recovery pending: Sync helper is not answering")
        },
        |()| purge(&fixture_roots, Some(&state), &documents, &documents),
    );
    assert!(outcome.is_err());
    assert!(state.join("settings.json").exists(), "nothing was purged");
    // Positive control: once Sync is stopped the same purge runs.
    let report = stop_then_remove(
        || {
            stopped = true;
            Ok(())
        },
        |()| purge(&fixture_roots, Some(&state), &documents, &documents),
    )
    .unwrap();
    assert!(stopped);
    assert_eq!(report.removed, vec![state.clone()]);
    assert!(!state.exists());
}

#[test]
fn macos_uninstall_purges_only_after_confirmed_trash_move() {
    for (refused, expected) in [
        (
            Some("trash"),
            &["preflight", "stop", "discover", "trash"][..],
        ),
        (Some("preflight"), &["preflight"][..]),
        (Some("stop"), &["preflight", "stop"][..]),
        (
            None,
            &["preflight", "stop", "discover", "trash", "purge"][..],
        ),
    ] {
        let fixture = tempfile::tempdir().unwrap();
        let app = fixture.path().join("Okilum.app");
        let trashed = fixture.path().join("trashed.app");
        let settings = fixture.path().join("state/settings.json");
        write(&app.join("Contents/Info.plist"), "plist");
        write(&settings, "{}");
        let calls = std::cell::RefCell::new(Vec::new());
        let effect = |step| -> anyhow::Result<()> {
            calls.borrow_mut().push(step);
            anyhow::ensure!(refused != Some(step), "{step} refused");
            Ok(())
        };
        let result = macos_uninstall(
            || {
                effect("preflight")?;
                Ok((app.clone(), "com.befeast.okilum".to_owned()))
            },
            || effect("stop"),
            || effect("discover").unwrap(),
            |path| {
                effect("trash")?;
                std::fs::rename(path, &trashed)?;
                Ok(())
            },
            |(), id, ()| {
                effect("purge").unwrap();
                assert_eq!(id, "com.befeast.okilum");
                std::fs::remove_file(&settings).unwrap();
            },
        );
        if refused.is_some() {
            assert_eq!(
                std::fs::read_to_string(&settings).ok().as_deref(),
                Some("{}"),
                "settings must survive a refused {refused:?}"
            );
            assert!(app.is_dir());
            let error = result.unwrap_err();
            if refused == Some("trash") {
                let message = format!("{error:#}");
                assert!(message.contains("Your data was kept."));
                assert!(message.contains("Sync was stopped"));
                assert!(message.contains("trash refused"));
            }
        } else {
            result.unwrap();
            assert!(!settings.exists());
            assert!(trashed.is_dir() && !app.exists());
        }
        assert_eq!(*calls.borrow(), expected, "refused stage: {refused:?}");
    }
}

#[cfg(unix)]
#[test]
fn macos_cleanup_waits_for_exit_and_removes_only_okilum() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = tempfile::tempdir().unwrap();
    let home = fixture.path().join("home");
    let lib = home.join("Library");
    let bin = fixture.path().join("bin");
    let calls = fixture.path().join("defaults.log");
    // A fake `defaults` records calls without touching the user's preferences.
    write(
        &bin.join("defaults"),
        &format!("#!/bin/sh\necho \"$@\" >> '{}'\nexit 0\n", calls.display()),
    );
    std::fs::set_permissions(bin.join("defaults"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let app = home.join(".Trash/Okilum.app");
    write(&app.join("Contents/Info.plist"), "plist");
    for path in [
        "Preferences/com.befeast.okilum.plist",
        "Saved Application State/com.befeast.okilum.savedState/data.data",
        "HTTPStorages/com.befeast.okilum/x",
        "Caches/com.befeast.okilum/org.sparkle-project.Sparkle/x",
        "Logs/DiagnosticReports/okilum-2026-10-10.ips",
        "Logs/DiagnosticReports/Other-2026.ips",
        "Preferences/com.other.app.plist",
    ] {
        write(&lib.join(path), "x");
    }
    // A pid that has already exited, so the wait loop returns at once.
    let exited = std::process::Command::new("true").spawn().unwrap();
    let pid = exited.id();
    let mut exited = exited;
    exited.wait().unwrap();
    // #1284: the quit line written after the purge.
    let state = lib.join("Application Support/com.befeast.okilum");
    write(
        &state.join("reader-diagnostic.log"),
        "{\"phase\":\"app_quit\"}\n",
    );
    let status = std::process::Command::new("/bin/sh")
        .args(["-c", MACOS_CLEANUP, "okilum-uninstall"])
        .arg("com.befeast.okilum")
        .arg(pid.to_string())
        .arg(&state)
        .env("HOME", &home)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .status()
        .unwrap();
    assert!(status.success());
    assert!(std::fs::read_to_string(&calls)
        .unwrap()
        .contains("delete com.befeast.okilum"));
    for gone in [
        "Preferences/com.befeast.okilum.plist",
        "Saved Application State/com.befeast.okilum.savedState",
        "HTTPStorages/com.befeast.okilum",
        "Caches/com.befeast.okilum",
        "Logs/DiagnosticReports/okilum-2026-10-10.ips",
    ] {
        assert!(!lib.join(gone).exists(), "{gone}");
    }
    assert!(
        lib.join("Logs/DiagnosticReports/Other-2026.ips").exists(),
        "positive control"
    );
    assert!(
        lib.join("Preferences/com.other.app.plist").exists(),
        "positive control"
    );
    assert!(!state.exists(), "the quit log and its now empty folder");
    assert!(
        app.join("Contents/Info.plist").exists(),
        "the bundle stays in Trash"
    );

    // A state folder holding anything besides the log keeps it (a vault
    // there is never touched); only the log goes.
    write(&state.join("reader-diagnostic.log"), "x");
    write(&state.join("Notes/note.md"), "keep");
    let status = std::process::Command::new("/bin/sh")
        .args(["-c", MACOS_CLEANUP, "okilum-uninstall"])
        .arg("com.befeast.okilum")
        .arg(pid.to_string())
        .arg(&state)
        .env("HOME", &home)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .status()
        .unwrap();
    assert!(status.success());
    assert!(!state.join("reader-diagnostic.log").exists());
    assert_eq!(
        std::fs::read_to_string(state.join("Notes/note.md")).unwrap(),
        "keep"
    );

    // A missing or foreign bundle ID must never clean the production domain.
    write(&lib.join("Preferences/com.befeast.okilum.plist"), "x");
    let status = std::process::Command::new("/bin/sh")
        .args(["-c", MACOS_CLEANUP, "okilum-uninstall"])
        .arg("com.other.app")
        .arg(pid.to_string())
        .env("HOME", &home)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .status()
        .unwrap();
    assert!(status.success());
    assert!(lib.join("Preferences/com.befeast.okilum.plist").exists());
}

/// Production code that computes a base directory, per source file. A new
/// site means the app may write somewhere the uninstaller does not know:
/// add it to docs/uninstall.md and `roots()` (or the OS-specific removal),
/// then update this list.
const BASE_DIRECTORY_SITES: &[(&str, usize)] = &[
    ("crates/okilum-shell/src/linux_sprint.rs", 5),
    // KDE's marked launcher is removed through the same backend that
    // writes it. Linux also looks up the installed AppImage launcher.
    ("crates/okilum-shell-platform/src/draft_shortcut_kde.rs", 1),
    (
        "crates/okilum-shell-platform/src/draft_shortcut_launcher.rs",
        1,
    ),
    // Hyprland's config folder: uninstall removes Okilum's binding file
    // and include block there (docs/uninstall.md, New draft shortcut).
    (
        "crates/okilum-shell-platform/src/draft_shortcut_hyprland.rs",
        2,
    ),
    // Explicit macOS Sync QA validates HOME inside its caller-owned profile;
    // it adds no account root. See the isolated QA inventory in uninstall.md.
    ("crates/okilum-shell/src/lib.rs", 1),
    // Roots, the Linux sync units,
    // the drafts export, the macOS home, and the places removed after the
    // purge that exports must avoid (macOS Library, Velopack's install
    // folder; all in the inventory).
    ("crates/okilum-shell/src/app_footprint.rs", 10),
    // Windows crash dumps and the Velopack log folder.
    ("crates/okilum-shell-platform/src/windows_uninstall.rs", 1),
    // The macOS terminal command is removed separately as an owned file.
    ("crates/okilum-shell-kit/src/macos_cli/mod.rs", 1),
    // Suggests ~/Downloads in the export dialog: the user picks the target.
    ("crates/okilum-shell-brain/src/brain/context_ui.rs", 1),
    // Brain outboxes and profile: all under the `~/.config/okilum` root.
    (
        "crates/okilum-shell-brain/src/brain/discussion_send_outbox.rs",
        2,
    ),
    ("crates/okilum-shell-brain/src/brain/editor_recovery.rs", 2),
    ("crates/okilum-shell-brain/src/brain/native_outbox.rs", 2),
    ("crates/okilum-shell-brain/src/brain/t3_route_outbox.rs", 2),
    ("crates/okilum-shell-brain/src/brain.rs", 2),
    // Looks for installed editors in ~/Applications; reads only.
    ("crates/okilum-shell-platform/src/open_in.rs", 1),
    // Looks for the Okilum PDF helper in ~/Applications on macOS; reads only.
    ("crates/okilum-shell-viewers/src/reader_pdf/tools.rs", 1),
    // Linux editor icons (#1400): reads desktop entries, icon themes and
    // the GTK/KDE icon-theme setting; writes nothing.
    (
        "crates/okilum-shell-platform/src/open_in/icons/desktop.rs",
        3,
    ),
    ("crates/okilum-shell-kit/src/reader_history.rs", 4),
    ("crates/okilum-shell-kit/src/reader_layout.rs", 3),
    // Derived cache base moved from reader_open.rs (#3824); covered by
    // `roots()` via `reader_open::cache_base()`.
    ("crates/okilum-shell-platform/src/reader_cache.rs", 4),
    // Create a new vault suggests ~/Documents in the save
    // dialog (#1357); the user picks the folder, it is theirs.
    ("crates/okilum-shell/src/reader_open.rs", 2),
    // Sync lives under the state root; its systemd unit is removed by
    // the sync controller (Linux part of #974).
    // Managed Sync units share a systemd base. Uninstall checks the same
    // producer path and refuses until the controller has removed its unit.
    (
        "crates/okilum-shell-sync/src/reader_settings_sync/linux_runtime.rs",
        2,
    ),
    // Records the managed AppImage build beside
    // ~/.local/share/okilum/Okilum.AppImage, removed by installation::remove.
    ("crates/okilum-shell/src/updater/appimage.rs", 1),
    // Reads HOME only to say whether the app is in ~/Applications (About,
    // version info); writes nothing there.
    ("crates/okilum-shell/src/version_info.rs", 1),
    // Windows: long-lived children start in the home folder, outside the
    // install folder Velopack renames (#3756); writes nothing there.
    ("crates/okilum-shell-platform/src/child_dir.rs", 1),
    // Moves notes to the system trash; not an app-owned location.
    ("crates/okilum-shell-platform/src/reader_trash_fs.rs", 2),
    // Reads the home folder only to suggest ~/Documents when a new untitled
    // file is saved (the user picks the folder) and to shorten paths to «~»
    // in Recent (#1528); drafts live under the state root.
    ("crates/okilum-shell-platform/src/reader_untitled.rs", 2),
    ("crates/okilum-shell-brain/src/workspace_profile.rs", 2),
    // Moved from okilum-shell by #3241 slice 28 (#3874).
    ("crates/okilum-shell-brain/src/workspace.rs", 1),
    // Agent write proposals and settings use the shared durable state root
    // (#3964), covered by `roots()` via `reader_history::state_directory()`.
    ("crates/okilum-core/src/agent_write.rs", 3),
];

/// Production code only: drop each `#[cfg(test)] mod … { … }` block, which
/// may sit anywhere in a file. Braces inside string, raw string and char
/// literals are skipped so `format!("{x}")` or `r#"{"a":1}"#` does not
/// unbalance the match.
fn strip_test_modules(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::new();
    let mut start = 0;
    while let Some(found) = text
        .get(start..)
        .and_then(|rest| rest.find("#[cfg(test)]\nmod "))
    {
        let module = start + found;
        out.push_str(&text[start..module]);
        // `#[cfg(test)] mod name;` loads a file and has no body here:
        // skip the declaration alone, not code up to the next `{`.
        let declaration = text[module..].find(';').map(|i| module + i);
        let open = text[module..].find('{').map(|i| module + i);
        if let Some(end) = declaration.filter(|&end| open.is_none_or(|open| end < open)) {
            start = end + 1;
            continue;
        }
        let Some(open) = open else {
            return out;
        };
        let (mut depth, mut at) = (0usize, open);
        while at < bytes.len() {
            match bytes[at] {
                // r"…", r#"…"#: no escapes; ends at a quote and as many #.
                b'r' if at == 0
                    || !(bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_') =>
                {
                    let hashes = bytes[at + 1..].iter().take_while(|&&b| b == b'#').count();
                    if bytes.get(at + 1 + hashes) == Some(&b'"') {
                        let close: Vec<u8> = std::iter::once(b'"')
                            .chain(std::iter::repeat_n(b'#', hashes))
                            .collect();
                        let body = at + 2 + hashes;
                        at = bytes[body..]
                            .windows(close.len())
                            .position(|w| w == close.as_slice())
                            .map_or(bytes.len(), |i| body + i + close.len() - 1);
                    }
                }
                b'"' => {
                    at += 1;
                    while at < bytes.len() && bytes[at] != b'"' {
                        at += if bytes[at] == b'\\' { 2 } else { 1 };
                    }
                }
                b'\'' if bytes.get(at + 2) == Some(&b'\'') => at += 2,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            at += 1;
        }
        start = at + 1;
    }
    out.push_str(&text[start.min(text.len())..]);
    out
}

#[test]
fn strip_test_modules_skips_braces_and_quotes_in_raw_strings() {
    let text = "a dirs::x\n#[cfg(test)]\nmod tests {\n const J: &str = r#\"{\"z\":1,\"a\":{}}\"#;\n const R: &str = r\"}\";\n fn f() { dirs::y }\n}\nb dirs::z\n";
    let production = strip_test_modules(text);
    assert_eq!(production.matches("dirs::").count(), 2, "{production}");
    assert!(production.contains("b dirs::z"), "{production}");
    // An unterminated module at the end must not slice out of bounds.
    let open = "x\n#[cfg(test)]\nmod t { r#\"";
    assert_eq!(strip_test_modules(open), "x\n");
}

#[test]
fn strip_test_modules_skips_only_an_out_of_line_test_module_declaration() {
    // main.rs declares `#[cfg(test)] mod x_tests;` (file module) before
    // production code; that code must still be scanned.
    let text = "#[cfg(test)]\nmod conformance_tests;\nmod a;\nfn f() { dirs::x }\n#[cfg(test)]\nmod t {\n fn g() { dirs::y }\n}\nfn h() { dirs::z }\n";
    let production = strip_test_modules(text);
    assert_eq!(production.matches("dirs::").count(), 2, "{production}");
    assert!(!production.contains("conformance_tests"), "{production}");
    assert!(production.contains("dirs::x") && production.contains("dirs::z"));
}

#[test]
fn strip_test_modules_keeps_code_after_a_mid_file_test_module() {
    let text = "a dirs::x\n#[cfg(test)]\nmod tests {\n fn f() { let _ = format!(\"{}\", '{'); dirs::y }\n}\nb dirs::z\n";
    let production = strip_test_modules(text);
    assert_eq!(production.matches("dirs::").count(), 2, "{production}");
    assert!(
        production.contains("b dirs::z"),
        "positive control: code after the module stays"
    );
}

/// #3308: exec denial must return to the running image and leave its launcher.
#[cfg(target_os = "linux")]
#[test]
fn exec_denial_continues_the_running_image() {
    use std::os::unix::fs::PermissionsExt;
    const NAME: &str = "app_footprint::tests::exec_denial_continues_the_running_image";
    let home = tempfile::tempdir().unwrap();
    let legacy = home.path().join("Applications/Okilum.AppImage");
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    std::fs::write(&legacy, b"legacy image").unwrap();
    std::fs::set_permissions(&legacy, std::fs::Permissions::from_mode(0o755)).unwrap();
    okilum_appimage::desktop::install(home.path(), &legacy).unwrap();
    let (desktop, _) = okilum_appimage::desktop::paths(home.path()).unwrap();
    let before = std::fs::read(&desktop).unwrap();
    if std::env::var_os("OKILUM_EXEC_DENIED").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([NAME, "--exact"])
            .env("OKILUM_EXEC_DENIED", "1")
            .env("HOME", home.path())
            .env("XDG_DATA_HOME", "")
            .env("APPIMAGE", &legacy)
            .status()
            .unwrap();
        assert!(status.success(), "{status}");
        assert_eq!(std::fs::read(&legacy).unwrap(), b"legacy image");
        assert_eq!(std::fs::read(&desktop).unwrap(), before);
        assert!(!okilum_appimage::installation::paths(home.path())
            .unwrap()
            .0
            .exists());
        return;
    }
    deny_execve_in_this_thread();
    enter_managed_appimage();
}

#[cfg(target_os = "linux")]
fn deny_execve_in_this_thread() {
    use libc::{sock_filter, sock_fprog};
    let mut filter = [
        sock_filter {
            code: (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16,
            jt: 0,
            jf: 0,
            k: 0,
        },
        sock_filter {
            code: (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16,
            jt: 2,
            jf: 0,
            k: libc::SYS_execve as u32,
        },
        sock_filter {
            code: (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16,
            jt: 1,
            jf: 0,
            k: libc::SYS_execveat as u32,
        },
        sock_filter {
            code: (libc::BPF_RET | libc::BPF_K) as u16,
            jt: 0,
            jf: 0,
            k: 0x7fff_0000,
        },
        sock_filter {
            code: (libc::BPF_RET | libc::BPF_K) as u16,
            jt: 0,
            jf: 0,
            k: 0x0005_0000 | (libc::EACCES as u32),
        },
    ];
    let prog = sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_mut_ptr(),
    };
    unsafe {
        assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
        assert_eq!(
            libc::prctl(
                libc::PR_SET_SECCOMP,
                libc::SECCOMP_MODE_FILTER,
                &prog as *const sock_fprog,
                0,
                0
            ),
            0
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn managed_appimage_uninstall_removes_installation_and_update_artifacts() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let download = home.path().join("download.AppImage");
    std::fs::write(&download, b"not executed").unwrap();
    std::fs::set_permissions(&download, std::fs::Permissions::from_mode(0o755)).unwrap();
    let image = okilum_appimage::installation::install(home.path(), &download, 7547).unwrap();
    let (_, command) = okilum_appimage::installation::paths(home.path()).unwrap();
    let (desktop, icon) = okilum_appimage::desktop::paths(home.path()).unwrap();
    let launcher = okilum_appimage::desktop::launcher(home.path()).unwrap();
    let dir = image.parent().unwrap();
    let sha = "ab19d21cafb723d7b0b5bdfb35fc84c7674924e85b21fdafad4e98f023da7601";
    let b64 = "T2tpbHVtLkFwcEltYWdl";
    let stage = dir.join(format!(".okilum-update-{sha}-x"));
    std::fs::create_dir(&stage).unwrap();
    std::fs::set_permissions(&stage, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(stage.join("previous.AppImage"), b"rollback").unwrap();
    let binding = stage.join("target.json");
    let meta = format!("{{\"schema\":1,\"name_b64\":\"{b64}\",\"name_sha256\":\"{sha}\"}}");
    std::fs::write(&binding, meta).unwrap();
    std::fs::set_permissions(&binding, std::fs::Permissions::from_mode(0o600)).unwrap();
    let expected = vec![desktop, icon, launcher, image.clone(), command];
    assert_eq!(desktop_payload(home.path()), expected);
    let mut report = Report::default();
    remove_appimage_desktop(home.path(), &mut report);
    assert_eq!(report.removed, expected);
    assert!(report.failed.is_empty());
    assert!(!dir.exists());
    assert!(download.exists());
}

#[cfg(target_os = "linux")]
#[test]
fn appimage_desktop_lifecycle_reports_exact_owned_files_and_keeps_foreign_payloads() {
    use std::os::unix::fs::PermissionsExt;
    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path().join("isolated-home");
    let image = sandbox.path().join("first image.AppImage");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(&image, b"not executed").unwrap();
    std::fs::set_permissions(&image, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (desktop, icon) = okilum_appimage::desktop::paths(&home).unwrap();
    let launcher = okilum_appimage::desktop::launcher(&home).unwrap();
    let peer = desktop.parent().unwrap().join("okilum.desktop");
    std::fs::create_dir_all(peer.parent().unwrap()).unwrap();
    std::fs::write(&peer, b"distribution launcher").unwrap();
    okilum_appimage::desktop::install(&home, &image).unwrap();
    let initial = std::fs::read(&desktop).unwrap();
    okilum_appimage::desktop::install(&home, &image).unwrap();
    assert_eq!(std::fs::read(&desktop).unwrap(), initial);
    assert_eq!(
        desktop_payload(&home),
        vec![desktop.clone(), icon.clone(), launcher.clone()]
    );
    let moved = sandbox.path().join("updated image.AppImage");
    std::fs::rename(&image, &moved).unwrap();
    okilum_appimage::desktop::install(&home, &moved).unwrap();
    let entry = std::fs::read_to_string(&desktop).unwrap();
    assert!(!entry.contains("updated image.AppImage"));
    assert!(!entry.contains("first image.AppImage"));
    assert_eq!(
        entry
            .matches(&launcher.to_string_lossy().to_string())
            .count(),
        4
    );
    assert!(entry.contains("--new-draft"));
    let script = std::fs::read_to_string(&launcher).unwrap();
    assert!(script.contains("updated image.AppImage"));
    assert!(!script.contains("first image.AppImage"));
    let mut report = Report::default();
    remove_appimage_desktop(&home, &mut report);
    assert_eq!(
        report.removed,
        vec![desktop.clone(), icon.clone(), launcher]
    );
    assert!(report.failed.is_empty());
    assert_eq!(std::fs::read(&peer).unwrap(), b"distribution launcher");
    let mut repeated = Report::default();
    remove_appimage_desktop(&home, &mut repeated);
    assert_eq!(repeated, Report::default());
    std::fs::write(&desktop, b"foreign launcher").unwrap();
    std::fs::write(&icon, b"foreign icon").unwrap();
    assert!(okilum_appimage::desktop::install(&home, &moved).is_err());
    let mut refused = Report::default();
    remove_appimage_desktop(&home, &mut refused);
    assert!(refused.removed.is_empty());
    assert_eq!(refused.failed.len(), 2);
    assert_eq!(std::fs::read(&desktop).unwrap(), b"foreign launcher");
    assert_eq!(std::fs::read(&icon).unwrap(), b"foreign icon");
}

/// #3329: install, detect and remove follow the process data root.
#[cfg(target_os = "linux")]
#[test]
fn appimage_paths_follow_the_process_xdg_data_home() {
    const CHILD: &str = "OKILUM_XDG_DATA_HOME_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let data = PathBuf::from(std::env::var_os("XDG_DATA_HOME").unwrap());
        let image = PathBuf::from(std::env::var_os("OKILUM_IMAGE").unwrap());
        okilum_appimage::desktop::install(&home, &image).unwrap();
        let (desktop, icon) = okilum_appimage::desktop::paths(&home).unwrap();
        assert_eq!(desktop, data.join("applications/okilum-appimage.desktop"));
        assert_eq!(
            icon,
            data.join("icons/hicolor/scalable/apps/okilum-appimage.svg")
        );
        assert!(desktop.is_file() && icon.is_file());
        assert!(!home
            .join(".local/share/applications/okilum-appimage.desktop")
            .exists());
        let (managed, command) = okilum_appimage::installation::paths(&home).unwrap();
        assert_eq!(managed, data.join("okilum/Okilum.AppImage"));
        assert_eq!(command, home.join(".local/bin/okilum"));
        let removed = desktop_payload(&home);
        assert!(removed
            .iter()
            .all(|path| path.starts_with(&data) || path == &command));
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path().join("home");
    let data = sandbox.path().join("data");
    std::fs::create_dir(&home).unwrap();
    let image = sandbox.path().join("Okilum.AppImage");
    std::fs::write(&image, b"not executed").unwrap();
    std::fs::set_permissions(&image, std::fs::Permissions::from_mode(0o755)).unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "app_footprint::tests::appimage_paths_follow_the_process_xdg_data_home",
            "--exact",
        ])
        .env(CHILD, "1")
        .env("HOME", &home)
        .env("XDG_DATA_HOME", &data)
        .env("OKILUM_IMAGE", &image)
        .status()
        .unwrap();
    assert!(status.success(), "{status}");
    assert!(data.join("applications/okilum-appimage.desktop").is_file());
    assert!(!home
        .join(".local/share/applications/okilum-appimage.desktop")
        .exists());
}

#[test]
fn every_base_directory_in_production_code_is_in_the_uninstall_inventory() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut found = Vec::new();
    // okilum-shell is being split into okilum-shell-* crates (#3241): scan
    // every one of them, so moving a module cannot hide a base directory.
    let mut crate_dirs = vec![root.join("crates/okilum-core/src")];
    for entry in std::fs::read_dir(root.join("crates")).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "okilum-shell" || name.starts_with("okilum-shell-") {
            crate_dirs.push(entry.path().join("src"));
        }
    }
    assert!(
        crate_dirs.len() >= 3,
        "okilum-shell and okilum-shell-kit are scanned"
    );
    for crate_dir in crate_dirs {
        let mut stack = vec![crate_dir];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let name = path.to_string_lossy();
                if !name.ends_with(".rs") || name.contains("/tests") || name.ends_with("tests.rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                let production = strip_test_modules(&text);
                let count = [
                    "dirs::",
                    "\"XDG_STATE_HOME\"",
                    "\"XDG_CONFIG_HOME\"",
                    "\"XDG_CACHE_HOME\"",
                    "\"XDG_DATA_HOME\"",
                    "var_os(\"HOME\")",
                ]
                .iter()
                .map(|needle| production.matches(needle).count())
                .sum::<usize>();
                if count > 0 {
                    let relative = path
                        .strip_prefix(&root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    found.push((relative, count));
                }
            }
        }
    }
    found.sort();
    let mut expected: Vec<(String, usize)> = BASE_DIRECTORY_SITES
        .iter()
        .map(|(path, count)| ((*path).to_owned(), *count))
        .collect();
    expected.sort();
    let only_in_code: Vec<_> = found.iter().filter(|s| !expected.contains(s)).collect();
    let only_in_list: Vec<_> = expected.iter().filter(|s| !found.contains(s)).collect();
    assert_eq!(
        found, expected,
        "in code, not in BASE_DIRECTORY_SITES: {only_in_code:?}; \
         in BASE_DIRECTORY_SITES, not in code: {only_in_list:?}. \
         A file moved between crates (#3241) only needs its path here; \
         a new base directory also needs docs/uninstall.md and roots()"
    );
}
